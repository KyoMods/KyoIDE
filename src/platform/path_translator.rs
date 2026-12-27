use std::path::PathBuf;

use crate::error::{KyoError, KyoResult};
use crate::types::{EnvPath, HostPath};

/// Deterministic bidirectional path conversion between host OS and `BuildEnvironment`.
/// - Linux host: identity (`/home/u/App` <-> `/home/u/App`).
/// - Windows host -> WSL2: `C:\Users\u\App` <-> `/mnt/c/Users/u/App`,
///   and `\\wsl.localhost\<distro>\home\...` <-> `/home/...`.
pub trait PathTranslator: Send + Sync {
    fn host_to_env(&self, host: &HostPath) -> KyoResult<EnvPath>;
    fn env_to_host(&self, env: &EnvPath) -> KyoResult<HostPath>;
    fn host_uri_to_env_uri(&self, host_uri: &url::Url) -> KyoResult<url::Url>;
    fn env_uri_to_host_uri(&self, env_uri: &url::Url) -> KyoResult<url::Url>;
}

#[derive(Debug, Default, Clone)]
pub struct IdentityTranslator;

impl PathTranslator for IdentityTranslator {
    fn host_to_env(&self, host: &HostPath) -> KyoResult<EnvPath> {
        let s = host.as_path().to_str().ok_or_else(|| KyoError::Platform {
            code: "PATH_NON_UTF8",
            message: host.to_lossy_string(),
        })?;
        Ok(EnvPath(s.to_owned()))
    }

    fn env_to_host(&self, env: &EnvPath) -> KyoResult<HostPath> {
        Ok(HostPath(PathBuf::from(env.as_str())))
    }

    fn host_uri_to_env_uri(&self, host_uri: &url::Url) -> KyoResult<url::Url> {
        Ok(host_uri.clone())
    }

    fn env_uri_to_host_uri(&self, env_uri: &url::Url) -> KyoResult<url::Url> {
        Ok(env_uri.clone())
    }
}

#[derive(Debug, Clone)]
pub struct WslPathTranslator {
    pub distro_name: String,
}

impl WslPathTranslator {
    pub fn new(distro_name: impl Into<String>) -> Self {
        Self {
            distro_name: distro_name.into(),
        }
    }

    fn translate_windows_str_to_wsl(&self, raw: &str) -> KyoResult<String> {
        let normalized = raw.replace('\\', "/");

        // UNC form: //wsl.localhost/<distro>/... or //wsl$/<distro>/...
        for prefix in ["//wsl.localhost/", "//wsl$/"] {
            if let Some(rest) = normalized
                .strip_prefix(prefix)
                .or_else(|| strip_prefix_ascii_ci(&normalized, prefix))
            {
                let mut parts = rest.splitn(2, '/');
                let _distro = parts.next();
                let tail = parts.next().unwrap_or("");
                return Ok(format!("/{tail}"));
            }
        }

        // Drive-letter form: C:/Users/... -> /mnt/c/Users/...
        let bytes = normalized.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let drive = (bytes[0] as char).to_ascii_lowercase();
            let rest = &normalized[2..];
            if rest.is_empty() {
                return Ok(format!("/mnt/{drive}"));
            }
            if let Some(tail) = rest.strip_prefix('/') {
                return Ok(format!("/mnt/{drive}/{tail}"));
            }
            return Err(KyoError::Platform {
                code: "PATH_RELATIVE_DRIVE",
                message: format!("Relative drive path is not supported in WSL translation: {raw}"),
            });
        }

        // Already a POSIX path.
        if normalized.starts_with('/') {
            return Ok(normalized);
        }

        Err(KyoError::Platform {
            code: "PATH_UNTRANSLATABLE",
            message: format!("Cannot translate host path to WSL path: {raw}"),
        })
    }

    fn translate_wsl_str_to_windows(&self, raw: &str) -> KyoResult<String> {
        if !raw.starts_with('/') {
            return Err(KyoError::Platform {
                code: "PATH_NOT_POSIX",
                message: format!("Expected absolute POSIX path from WSL: {raw}"),
            });
        }

        // /mnt/<single-letter>(/...)? -> <LETTER>:\...
        if let Some(after_mnt) = raw.strip_prefix("/mnt/") {
            let mut chars = after_mnt.chars();
            if let Some(drive) = chars.next()
                && drive.is_ascii_alphabetic()
            {
                let rest = chars.as_str();
                if rest.is_empty() {
                    return Ok(format!("{}:\\", drive.to_ascii_uppercase()));
                }
                if let Some(tail) = rest.strip_prefix('/') {
                    let win_tail = tail.replace('/', "\\");
                    return Ok(format!("{}:\\{win_tail}", drive.to_ascii_uppercase()));
                }
            }
        }

        // Distro-internal POSIX path -> \\wsl.localhost\<distro>\...
        let win_tail = raw.trim_start_matches('/').replace('/', "\\");
        Ok(format!(r"\\wsl.localhost\{}\{win_tail}", self.distro_name))
    }
}

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

impl PathTranslator for WslPathTranslator {
    fn host_to_env(&self, host: &HostPath) -> KyoResult<EnvPath> {
        let raw = host.to_lossy_string();
        Ok(EnvPath(self.translate_windows_str_to_wsl(&raw)?))
    }

    fn env_to_host(&self, env: &EnvPath) -> KyoResult<HostPath> {
        Ok(HostPath(PathBuf::from(
            self.translate_wsl_str_to_windows(env.as_str())?,
        )))
    }

    fn host_uri_to_env_uri(&self, host_uri: &url::Url) -> KyoResult<url::Url> {
        if host_uri.scheme() != "file" {
            return Ok(host_uri.clone());
        }
        let path_part = host_uri.path();
        // file:///C:/Users/... has leading slash before drive letter.
        let candidate = if path_part.len() >= 3
            && path_part.as_bytes()[0] == b'/'
            && path_part.as_bytes()[1].is_ascii_alphabetic()
            && path_part.as_bytes()[2] == b':'
        {
            &path_part[1..]
        } else {
            path_part
        };
        let env_path = self.translate_windows_str_to_wsl(candidate)?;
        let mut out = url::Url::parse("file:///").map_err(|e| KyoError::Platform {
            code: "URI_BUILD_FAILED",
            message: e.to_string(),
        })?;
        out.set_path(&env_path);
        Ok(out)
    }

    fn env_uri_to_host_uri(&self, env_uri: &url::Url) -> KyoResult<url::Url> {
        if env_uri.scheme() != "file" {
            return Ok(env_uri.clone());
        }
        let win_path = self.translate_wsl_str_to_windows(env_uri.path())?;
        let uri_path = if let Some(rest) = win_path.strip_prefix(r"\\wsl.localhost\") {
            format!("file://wsl.localhost/{}", rest.replace('\\', "/"))
        } else {
            format!("file:///{}", win_path.replace('\\', "/"))
        };
        url::Url::parse(&uri_path).map_err(|e| KyoError::Platform {
            code: "URI_BUILD_FAILED",
            message: format!("{uri_path}: {e}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_translator_roundtrip() {
        let tr = IdentityTranslator;
        let host = HostPath(PathBuf::from("/home/dev/MyApp"));
        let env = tr.host_to_env(&host).expect("host_to_env");
        assert_eq!(env.as_str(), "/home/dev/MyApp");
        assert_eq!(tr.env_to_host(&env).expect("env_to_host"), host);
    }

    #[test]
    fn wsl_translator_drive_and_unc_paths() {
        let tr = WslPathTranslator::new("KyoLinux");

        let env = tr
            .host_to_env(&HostPath(PathBuf::from(r"C:\Users\dev\My App")))
            .expect("drive to wsl");
        assert_eq!(env.as_str(), "/mnt/c/Users/dev/My App");

        let host = tr.env_to_host(&env).expect("wsl to drive");
        assert_eq!(host.to_lossy_string(), r"C:\Users\dev\My App");

        let unc = HostPath(PathBuf::from(r"\\wsl.localhost\KyoLinux\home\kyo\proj"));
        assert_eq!(
            tr.host_to_env(&unc).expect("unc to wsl").as_str(),
            "/home/kyo/proj"
        );
        assert_eq!(
            tr.env_to_host(&EnvPath("/home/kyo/proj".into()))
                .expect("wsl to unc")
                .to_lossy_string(),
            r"\\wsl.localhost\KyoLinux\home\kyo\proj"
        );
    }

    #[test]
    fn wsl_translator_file_uri_roundtrip() {
        let tr = WslPathTranslator::new("KyoLinux");
        let host_uri = url::Url::parse("file:///C:/Users/dev/Sources/App.swift").expect("uri");
        let env_uri = tr.host_uri_to_env_uri(&host_uri).expect("to env uri");
        assert_eq!(env_uri.as_str(), "file:///mnt/c/Users/dev/Sources/App.swift");

        let back = tr.env_uri_to_host_uri(&env_uri).expect("to host uri");
        assert_eq!(back.as_str(), "file:///C:/Users/dev/Sources/App.swift");
    }
}
