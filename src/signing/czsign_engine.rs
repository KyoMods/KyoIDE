//! In-process C++17 `CZsign` signing bridge (vendored from KyoSign).
//! Eliminates `/proc/<pid>/cmdline` password exposure and uses lazy IPA streaming reuse.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::Write;
use std::path::PathBuf;
use std::ptr;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::config::models::{ProvisioningProfileInfo, SigningIdentity};
use crate::error::{KyoError, KyoResult};
use crate::signing::engine::{PatchOptions, SignedArtifact, SigningEngine};
use crate::signing::ipa_archive::read_info_plist_bytes;
use crate::signing::plist_patcher::parse_info_plist;
use crate::signing::provisioning::parse_mobileprovision;
use crate::signing::zsign_engine::ZsignEngine;
use crate::types::HostPath;

const CZSIGN_EVERYTHING: c_int = 0;

#[repr(C)]
struct CzsignOptions {
    bundle_version: *const c_char,
    display_name: *const c_char,
    min_os_version: *const c_char,
    dylibs: *const *const c_char,
    dylib_count: c_int,
    weak_inject: c_int,
    inject_extensions: c_int,
    enable_documents: c_int,
    remove_watch_app: c_int,
    remove_supported_devices: c_int,
}

unsafe extern "C" {
    fn czsign_extract(ipa: *const c_char, folder: *const c_char, part: c_int) -> c_int;
    fn czsign_read_app_file(
        ipa: *const c_char,
        name: *const c_char,
        out: *mut *mut c_void,
    ) -> libc::c_long;
    fn czsign_sign_with_options(
        ipa: *const c_char,
        folder: *const c_char,
        p12: *const c_char,
        password: *const c_char,
        profiles: *const *const c_char,
        profile_count: c_int,
        keep_extensions: c_int,
        bundle_id: *const c_char,
        options: *const CzsignOptions,
        output: *const c_char,
        plan: *mut *mut c_void,
        sign_seconds: *mut f64,
        pack_seconds: *mut f64,
    ) -> c_int;
    fn czsign_list_extensions(ipa: *const c_char, out: *mut *mut c_char) -> c_int;
    fn czsign_plan_size(plan: *const c_void) -> u64;
    fn czsign_plan_read(
        plan: *const c_void,
        offset: u64,
        buffer: *mut c_void,
        length: usize,
    ) -> i64;
    fn czsign_plan_free(plan: *mut c_void);
    fn czsign_verify_p12(
        data: *const u8,
        size: usize,
        password: *const c_char,
        team: *mut c_char,
        team_size: c_int,
    ) -> c_int;
}

struct PlanGuard(*mut c_void);

impl Drop for PlanGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `czsign_sign_with_options` and freed once here.
            unsafe { czsign_plan_free(self.0) };
        }
    }
}

struct MallocGuard(*mut c_void);

impl Drop for MallocGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `CZsign.h` specifies returned buffers are `malloc`-allocated.
            unsafe { libc::free(self.0) };
        }
    }
}

fn c_path(path: &std::path::Path) -> KyoResult<CString> {
    CString::new(path.to_string_lossy().as_bytes()).map_err(|_| KyoError::Signing {
        code: "CZSIGN_BAD_PATH",
        message: format!("Path contains interior NUL byte: {}", path.display()),
    })
}

/// Verifies a `.p12` buffer using OpenSSL (PBES2/AES-256 and legacy 3DES/RC2).
/// Returns the certificate's team ID (OU) when present.
pub fn verify_p12(data: &[u8], password: &Zeroizing<String>) -> KyoResult<Option<String>> {
    let pwd = CString::new(password.as_bytes()).map_err(|_| KyoError::Signing {
        code: "SIGN_BAD_PASSWORD",
        message: "Certificate password contains an interior NUL byte".to_owned(),
    })?;
    let mut team_buf = [0 as c_char; 128];
    // SAFETY: pointers are valid for the duration of this synchronous call; `team_buf` length is passed.
    let rc = unsafe {
        czsign_verify_p12(
            data.as_ptr(),
            data.len(),
            pwd.as_ptr(),
            team_buf.as_mut_ptr(),
            team_buf.len() as c_int,
        )
    };
    match rc {
        0 => {
            // SAFETY: `czsign_verify_p12` NUL-terminates `team_buf` on success.
            let team = unsafe { CStr::from_ptr(team_buf.as_ptr()) }
                .to_string_lossy()
                .trim()
                .to_owned();
            Ok((!team.is_empty()).then_some(team))
        }
        1 => Err(KyoError::Signing {
            code: "SIGN_P12_INVALID",
            message: "Invalid or corrupted .p12 certificate file".to_owned(),
        }),
        _ => Err(KyoError::Signing {
            code: "SIGN_P12_PASSWORD",
            message: "Wrong .p12 password or missing private key/certificate".to_owned(),
        }),
    }
}

/// Lists app extension relative paths (e.g. `PlugIns/Widget.appex`) inside an IPA without unpacking.
pub fn list_extensions(ipa_path: &HostPath) -> KyoResult<Vec<String>> {
    let c_ipa = c_path(ipa_path.as_path())?;
    let mut raw: *mut c_char = ptr::null_mut();
    // SAFETY: `c_ipa` is valid NUL-terminated UTF-8 and `raw` is freed by `MallocGuard`.
    let count = unsafe { czsign_list_extensions(c_ipa.as_ptr(), &mut raw) };
    let _guard = MallocGuard(raw.cast());
    if count < 0 {
        return Err(KyoError::Signing {
            code: "CZSIGN_LIST_EXT_FAILED",
            message: format!("Failed to read extensions from {}", ipa_path.to_lossy_string()),
        });
    }
    if count == 0 || raw.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `czsign_list_extensions` returns a NUL-terminated newline-separated string.
    let text = unsafe { CStr::from_ptr(raw) }.to_string_lossy();
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Reads `Payload/<App>.app/<name>` straight from an IPA archive without full extraction.
pub fn read_app_file(ipa_path: &HostPath, name: &str) -> KyoResult<Vec<u8>> {
    let c_ipa = c_path(ipa_path.as_path())?;
    let c_name = CString::new(name).map_err(|_| KyoError::Signing {
        code: "CZSIGN_BAD_NAME",
        message: "Archive member name contains interior NUL byte".to_owned(),
    })?;
    let mut out: *mut c_void = ptr::null_mut();
    // SAFETY: `c_ipa` and `c_name` are valid C strings; returned buffer is freed by `MallocGuard`.
    let len = unsafe { czsign_read_app_file(c_ipa.as_ptr(), c_name.as_ptr(), &mut out) };
    let _guard = MallocGuard(out);
    if len < 0 {
        return Err(KyoError::Signing {
            code: "CZSIGN_READ_FAILED",
            message: format!("Could not read {name} from {}", ipa_path.to_lossy_string()),
        });
    }
    if len == 0 || out.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `out` contains `len` initialized bytes returned by `czsign_read_app_file`.
    let slice = unsafe { std::slice::from_raw_parts(out.cast::<u8>(), len as usize) };
    Ok(slice.to_vec())
}

/// Native in-process signing engine backed by `CZsign` (from KyoSign).
/// Falls back to `ZsignEngine` when an explicit `zsign_path` override is configured,
/// when signing a raw `.app` directory, or when `custom_entitlements` is provided.
pub struct CzsignEngine {
    fallback: ZsignEngine,
}

impl Default for CzsignEngine {
    fn default() -> Self {
        Self::new(None)
    }
}

struct SignIpaJob {
    input_ipa: PathBuf,
    output_ipa: PathBuf,
    p12_path: PathBuf,
    password: Zeroizing<String>,
    profile_path: PathBuf,
    keep_extensions: bool,
    options: PatchOptions,
    cancel: CancellationToken,
}

impl CzsignEngine {
    pub fn new(configured_zsign_path: Option<HostPath>) -> Self {
        Self {
            fallback: ZsignEngine::new(configured_zsign_path),
        }
    }

    fn sign_ipa_blocking(job: SignIpaJob) -> KyoResult<(f64, f64)> {
        let SignIpaJob {
            input_ipa,
            output_ipa,
            p12_path,
            password,
            profile_path,
            keep_extensions,
            options,
            cancel,
        } = job;
        if cancel.is_cancelled() {
            return Err(KyoError::Cancelled);
        }
        let work_dir = tempfile::Builder::new()
            .prefix("kyoide-czsign-")
            .tempdir()?;
        let c_ipa = c_path(&input_ipa)?;
        let c_work = c_path(work_dir.path())?;
        let c_p12 = c_path(&p12_path)?;
        let c_profile = c_path(&profile_path)?;
        let mut pwd_bytes = Zeroizing::new(password.as_bytes().to_vec());
        pwd_bytes.push(0);
        let c_pwd = CStr::from_bytes_with_nul(&pwd_bytes).map_err(|_| KyoError::Signing {
            code: "SIGN_BAD_PASSWORD",
            message: "Certificate password contains an interior NUL byte".to_owned(),
        })?;

        // SAFETY: `c_ipa` and `c_work` are valid NUL-terminated paths.
        let extract_rc = unsafe { czsign_extract(c_ipa.as_ptr(), c_work.as_ptr(), CZSIGN_EVERYTHING) };
        if extract_rc != 0 {
            return Err(KyoError::Signing {
                code: "CZSIGN_EXTRACT_FAILED",
                message: format!("czsign_extract failed with code {extract_rc}"),
            });
        }
        if cancel.is_cancelled() {
            return Err(KyoError::Cancelled);
        }

        let parent = output_ipa
            .parent()
            .ok_or_else(|| KyoError::Signing {
                code: "CZSIGN_BAD_OUTPUT",
                message: "Output IPA path has no parent directory".to_owned(),
            })?;
        std::fs::create_dir_all(parent)?;
        let tmp_output = parent.join(format!(
            ".{}.czsign.tmp",
            output_ipa
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "signed.ipa".to_owned())
        ));
        let c_out = c_path(&tmp_output)?;

        let c_bundle_id = options
            .bundle_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(CString::new)
            .transpose()
            .map_err(|_| KyoError::Signing {
                code: "CZSIGN_BAD_ARG",
                message: "Bundle ID contains interior NUL byte".to_owned(),
            })?;
        let c_version = options
            .bundle_version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(CString::new)
            .transpose()
            .map_err(|_| KyoError::Signing {
                code: "CZSIGN_BAD_ARG",
                message: "Bundle version contains interior NUL byte".to_owned(),
            })?;
        let c_display = options
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(CString::new)
            .transpose()
            .map_err(|_| KyoError::Signing {
                code: "CZSIGN_BAD_ARG",
                message: "Display name contains interior NUL byte".to_owned(),
            })?;
        let c_dylibs: Vec<CString> = options
            .inject_dylibs
            .iter()
            .map(|d| c_path(d.dylib_path.as_path()))
            .collect::<KyoResult<_>>()?;
        let dylib_ptrs: Vec<*const c_char> = c_dylibs.iter().map(|s| s.as_ptr()).collect();
        let any_weak = options.inject_dylibs.iter().any(|d| d.weak_load);

        let opts = CzsignOptions {
            bundle_version: c_version.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            display_name: c_display.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            min_os_version: ptr::null(),
            dylibs: if dylib_ptrs.is_empty() {
                ptr::null()
            } else {
                dylib_ptrs.as_ptr()
            },
            dylib_count: dylib_ptrs.len() as c_int,
            weak_inject: c_int::from(any_weak),
            inject_extensions: 0,
            enable_documents: 0,
            remove_watch_app: 0,
            remove_supported_devices: 0,
        };

        let profiles = [c_profile.as_ptr()];
        let mut plan_ptr: *mut c_void = ptr::null_mut();
        let mut sign_seconds = 0.0f64;
        let mut pack_seconds = 0.0f64;

        // SAFETY: all string/slice pointers stay alive for the synchronous call; `plan_ptr` is
        // immediately owned by `PlanGuard`.
        let rc = unsafe {
            czsign_sign_with_options(
                c_ipa.as_ptr(),
                c_work.as_ptr(),
                c_p12.as_ptr(),
                c_pwd.as_ptr(),
                profiles.as_ptr(),
                profiles.len() as c_int,
                c_int::from(keep_extensions),
                c_bundle_id.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                &opts,
                c_out.as_ptr(),
                &mut plan_ptr,
                &mut sign_seconds,
                &mut pack_seconds,
            )
        };
        let _plan_guard = PlanGuard(plan_ptr);
        if rc != 0 {
            let _ = std::fs::remove_file(&tmp_output);
            return Err(KyoError::Signing {
                code: "CZSIGN_FAILED",
                message: format!("czsign_sign_with_options failed with code {rc}"),
            });
        }

        if !plan_ptr.is_null() {
            // Stream the lazy ZIP plan into `tmp_output` while original `input_ipa` and `work_dir` stay alive.
            // SAFETY: `plan_ptr` is valid and guarded by `_plan_guard`.
            let total = unsafe { czsign_plan_size(plan_ptr) };
            let mut file = std::fs::File::create(&tmp_output)?;
            let mut buf = vec![0u8; 4 * 1024 * 1024];
            let mut offset = 0u64;
            while offset < total {
                if cancel.is_cancelled() {
                    drop(file);
                    let _ = std::fs::remove_file(&tmp_output);
                    return Err(KyoError::Cancelled);
                }
                let want = (total - offset).min(buf.len() as u64) as usize;
                // SAFETY: `plan_ptr` and `buf[..want]` are valid.
                let got = unsafe {
                    czsign_plan_read(plan_ptr, offset, buf.as_mut_ptr().cast(), want)
                };
                if got <= 0 {
                    drop(file);
                    let _ = std::fs::remove_file(&tmp_output);
                    return Err(KyoError::Signing {
                        code: "CZSIGN_PLAN_READ_FAILED",
                        message: format!("czsign_plan_read returned {got} at offset {offset}"),
                    });
                }
                file.write_all(&buf[..got as usize])?;
                offset += got as u64;
            }
            file.flush()?;
        }

        std::fs::rename(&tmp_output, &output_ipa)?;
        Ok((sign_seconds, pack_seconds))
    }
}

#[async_trait]
impl SigningEngine for CzsignEngine {
    async fn inspect_profile(&self, path: &HostPath) -> KyoResult<ProvisioningProfileInfo> {
        let bytes = tokio::fs::read(path.as_path()).await?;
        parse_mobileprovision(path.clone(), &bytes)
    }

    async fn validate_signing_pair(
        &self,
        identity: &SigningIdentity,
        p12_password: &Zeroizing<String>,
        profile: &ProvisioningProfileInfo,
        target_udid: Option<&str>,
    ) -> KyoResult<Vec<String>> {
        let warnings = self
            .fallback
            .validate_signing_pair(identity, p12_password, profile, target_udid)
            .await?;
        let p12_bytes = tokio::fs::read(identity.p12_path.as_path()).await?;
        let pwd = p12_password.clone();
        let _team = tokio::task::spawn_blocking(move || verify_p12(&p12_bytes, &pwd))
            .await
            .map_err(|e| KyoError::Signing {
                code: "CZSIGN_JOIN_ERROR",
                message: e.to_string(),
            })??;
        Ok(warnings)
    }

    async fn sign_and_patch(
        &self,
        input_path: &HostPath,
        output_ipa: &HostPath,
        identity: &SigningIdentity,
        p12_password: &Zeroizing<String>,
        profile: &ProvisioningProfileInfo,
        options: &PatchOptions,
        cancel: CancellationToken,
    ) -> KyoResult<SignedArtifact> {
        if self.fallback.has_configured_override()
            || options.custom_entitlements.is_some()
            || !input_path.as_path().is_file()
        {
            return self
                .fallback
                .sign_and_patch(
                    input_path,
                    output_ipa,
                    identity,
                    p12_password,
                    profile,
                    options,
                    cancel,
                )
                .await;
        }

        let prov = profile.path.as_path().to_path_buf();
        // Keep `PlugIns/` when an IPA has no `.appex` extensions (e.g. WebDriverAgent `.xctest`
        // runners), because `ZBundle::m_bRemoveExtensions` deletes the entire `PlugIns/` directory.
        let keep_ext = profile.is_wildcard
            || list_extensions(input_path)
                .map(|exts| exts.is_empty())
                .unwrap_or(false);
        let job = SignIpaJob {
            input_ipa: input_path.as_path().to_path_buf(),
            output_ipa: output_ipa.as_path().to_path_buf(),
            p12_path: identity.p12_path.as_path().to_path_buf(),
            password: p12_password.clone(),
            profile_path: prov,
            keep_extensions: keep_ext,
            options: options.clone(),
            cancel: cancel.clone(),
        };

        let (sign_s, pack_s) = tokio::task::spawn_blocking(move || Self::sign_ipa_blocking(job))
        .await
        .map_err(|e| KyoError::Signing {
            code: "CZSIGN_JOIN_ERROR",
            message: e.to_string(),
        })??;
        tracing::info!(
            sign_s = format!("{sign_s:.2}"),
            pack_s = format!("{pack_s:.2}"),
            "CZsign finished signing IPA"
        );

        let (mut effective_bundle_id, mut effective_display_name) =
            match read_info_plist_bytes(output_ipa).and_then(|bytes| parse_info_plist(&bytes)) {
                Ok(meta) => (meta.bundle_id, meta.display_name),
                Err(_) => (
                    options.bundle_id.clone().unwrap_or_default(),
                    options.display_name.clone().unwrap_or_default(),
                ),
            };
        if let Some(bid) = &options.bundle_id {
            effective_bundle_id = bid.clone();
        }
        if let Some(name) = &options.display_name {
            effective_display_name = name.clone();
        }

        Ok(SignedArtifact {
            ipa_path: output_ipa.clone(),
            effective_bundle_id,
            effective_display_name,
            injected_dylibs: options
                .inject_dylibs
                .iter()
                .map(|d| {
                    d.target_name.clone().unwrap_or_else(|| {
                        d.dylib_path
                            .as_path()
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    })
                })
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_p12_rejects_garbage_bytes() {
        let pwd = Zeroizing::new("pass".to_owned());
        let err = verify_p12(b"not a valid p12", &pwd).expect_err("garbage must fail");
        assert!(err.to_string().contains("SIGN_P12_INVALID"));
    }
}
