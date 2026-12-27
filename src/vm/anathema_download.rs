use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::platform::wsl_bootstrap::verify_file_sha256;
use crate::types::HostPath;

const RELEASES_API_URL: &str = "https://api.github.com/repos/summythq/anathema/releases/latest";
const FALLBACK_TAG: &str = "installer-v0.1.2";
const FALLBACK_ASSET: &str = "anathema-online-installer-0.1.2-x86_64.img.zst";

#[derive(Debug, Deserialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Deserialize)]
struct ReleaseMeta {
    tag_name: String,
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone)]
pub struct AnathemaInstallerAsset {
    pub tag: String,
    pub asset_name: String,
    pub download_url: String,
    pub sha256sums_url: String,
    pub size_bytes: u64,
}

/// Parses a `SHA256SUMS` file and returns the lowercase hex checksum matching `asset_name`.
pub fn parse_sha256sums(contents: &str, asset_name: &str) -> Option<String> {
    for line in contents.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let clean_name = name.trim_start_matches('*');
        if clean_name == asset_name
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

async fn resolve_latest_asset(cancel: &CancellationToken) -> AnathemaInstallerAsset {
    let fallback = AnathemaInstallerAsset {
        tag: FALLBACK_TAG.to_owned(),
        asset_name: FALLBACK_ASSET.to_owned(),
        download_url: format!(
            "https://github.com/summythq/anathema/releases/download/{FALLBACK_TAG}/{FALLBACK_ASSET}"
        ),
        sha256sums_url: format!(
            "https://github.com/summythq/anathema/releases/download/{FALLBACK_TAG}/SHA256SUMS"
        ),
        size_bytes: 133_588_582,
    };

    let output = tokio::select! {
        _ = cancel.cancelled() => return fallback,
        res = Command::new("curl")
            .args([
                "-fsSL",
                "--max-time",
                "12",
                "-H",
                "Accept: application/vnd.github+json",
                RELEASES_API_URL,
            ])
            .output() => res,
    };

    let Ok(out) = output else {
        return fallback;
    };
    if !out.status.success() {
        return fallback;
    }
    let Ok(meta) = serde_json::from_slice::<ReleaseMeta>(&out.stdout) else {
        return fallback;
    };
    let Some(img) = meta.assets.iter().find(|a| {
        a.name.starts_with("anathema-online-installer-")
            && a.name.ends_with("-x86_64.img.zst")
            && !a.name.contains("text")
    }) else {
        return fallback;
    };
    let Some(sums) = meta.assets.iter().find(|a| a.name == "SHA256SUMS") else {
        return fallback;
    };

    AnathemaInstallerAsset {
        tag: meta.tag_name,
        asset_name: img.name.clone(),
        download_url: img.browser_download_url.clone(),
        sha256sums_url: sums.browser_download_url.clone(),
        size_bytes: img.size,
    }
}

/// Downloads the official `summythq/anathema` online installer image (`~127 MB`),
/// verifies its SHA-256 against `SHA256SUMS`, and decompresses it with `zstd` into
/// `<vm_dir>/anathema-online-installer.img`.
pub async fn download_anathema_installer(
    vm_dir: &HostPath,
    progress_tx: flume::Sender<String>,
    cancel: CancellationToken,
) -> KyoResult<HostPath> {
    if cancel.is_cancelled() {
        return Err(KyoError::Cancelled);
    }
    fs::create_dir_all(vm_dir.as_path())?;

    let final_img = vm_dir.join("anathema-online-installer.img");
    if final_img.as_path().is_file() {
        let _ = progress_tx
            .send_async("Anathema installer image is already downloaded.".to_owned())
            .await;
        return Ok(final_img);
    }

    let _ = progress_tx
        .send_async("Checking latest summythq/anathema release...".to_owned())
        .await;
    let asset = resolve_latest_asset(&cancel).await;
    if cancel.is_cancelled() {
        return Err(KyoError::Cancelled);
    }

    let _ = progress_tx
        .send_async(format!("Fetching SHA256SUMS ({})...", asset.tag))
        .await;
    let sums_out = Command::new("curl")
        .args(["-fsSL", "--max-time", "15", &asset.sha256sums_url])
        .output()
        .await
        .map_err(|e| KyoError::Vm {
            code: "ANATHEMA_CURL_MISSING",
            message: format!("curl failed: {e}"),
        })?;
    if !sums_out.status.success() {
        return Err(KyoError::Vm {
            code: "ANATHEMA_SUMS_FAILED",
            message: format!("Failed to fetch SHA256SUMS from {}", asset.sha256sums_url),
        });
    }
    let sums_text = String::from_utf8_lossy(&sums_out.stdout);
    let expected_sha256 = parse_sha256sums(&sums_text, &asset.asset_name).ok_or_else(|| {
        KyoError::Vm {
            code: "ANATHEMA_SUM_MISSING",
            message: format!("No SHA-256 entry found for {}", asset.asset_name),
        }
    })?;

    let zst_part = vm_dir.join("anathema-online-installer.img.zst.part");
    let zst_final = vm_dir.join("anathema-online-installer.img.zst");
    let _ = fs::remove_file(zst_part.as_path());

    let total_mb = (asset.size_bytes as f64) / (1024.0 * 1024.0);
    let _ = progress_tx
        .send_async(format!(
            "Downloading {} ({total_mb:.1} MB)...",
            asset.asset_name
        ))
        .await;

    let mut child = Command::new("curl")
        .arg("-fSL")
        .arg("--retry")
        .arg("2")
        .arg("-o")
        .arg(zst_part.as_path())
        .arg(&asset.download_url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| KyoError::Vm {
            code: "ANATHEMA_DOWNLOAD_FAILED",
            message: format!("Failed to spawn curl: {e}"),
        })?;

    let mut ticker = tokio::time::interval(Duration::from_millis(450));
    let status = loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                let _ = fs::remove_file(zst_part.as_path());
                return Err(KyoError::Cancelled);
            }
            _ = ticker.tick() => {
                if let Ok(meta) = fs::metadata(zst_part.as_path()) {
                    let done_mb = (meta.len() as f64) / (1024.0 * 1024.0);
                    let pct = if asset.size_bytes > 0 {
                        ((meta.len() as f64 / asset.size_bytes as f64) * 100.0).min(100.0)
                    } else {
                        0.0
                    };
                    let _ = progress_tx
                        .send_async(format!(
                            "Downloading {} — {done_mb:.1} / {total_mb:.1} MB ({pct:.0}%)",
                            asset.tag
                        ))
                        .await;
                }
            }
            res = child.wait() => break res?,
        }
    };

    if !status.success() {
        let _ = fs::remove_file(zst_part.as_path());
        return Err(KyoError::Vm {
            code: "ANATHEMA_DOWNLOAD_FAILED",
            message: format!("curl exited with status {status}"),
        });
    }

    let _ = progress_tx
        .send_async("Verifying SHA-256 checksum...".to_owned())
        .await;
    let verify_path = zst_part.clone();
    let expected_owned = expected_sha256.clone();
    let verify_res = tokio::task::spawn_blocking(move || {
        verify_file_sha256(&verify_path, &expected_owned)
    })
    .await
    .map_err(|e| KyoError::Vm {
        code: "ANATHEMA_VERIFY_JOIN",
        message: e.to_string(),
    })?;
    if let Err(err) = verify_res {
        let _ = fs::remove_file(zst_part.as_path());
        return Err(err);
    }

    fs::rename(zst_part.as_path(), zst_final.as_path())?;

    let _ = progress_tx
        .send_async("Decompressing installer image (zstd)...".to_owned())
        .await;
    let img_part = vm_dir.join("anathema-online-installer.img.part");
    let _ = fs::remove_file(img_part.as_path());
    let zstd_status = tokio::select! {
        _ = cancel.cancelled() => {
            let _ = fs::remove_file(img_part.as_path());
            return Err(KyoError::Cancelled);
        }
        res = Command::new("zstd")
            .arg("-d")
            .arg("-f")
            .arg(zst_final.as_path())
            .arg("-o")
            .arg(img_part.as_path())
            .status() => res.map_err(|e| KyoError::Vm {
                code: "ANATHEMA_ZSTD_MISSING",
                message: format!("zstd failed: {e}"),
            })?,
    };
    if !zstd_status.success() {
        let _ = fs::remove_file(img_part.as_path());
        return Err(KyoError::Vm {
            code: "ANATHEMA_ZSTD_FAILED",
            message: format!("zstd exited with status {zstd_status}"),
        });
    }
    fs::rename(img_part.as_path(), final_img.as_path())?;
    let _ = fs::remove_file(zst_final.as_path());

    let _ = progress_tx
        .send_async(format!(
            "Anathema {} installer ready ({}).",
            asset.tag,
            final_img.to_lossy_string()
        ))
        .await;
    Ok(final_img)
}

pub fn ensure_writable_image_format(path: &str) -> &'static str {
    if Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("qcow2"))
    {
        "qcow2"
    } else {
        "raw"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sha256sums_entry_accurately() {
        let sums = "\
version: 0.1.2
6d3dac70a3ca387b44b15f7ac2203240164f7e1561dbdca46a3e503dbcb63d12  Anathema-linux-0.1.2.tar.gz
dc7cc05bbf0565b0c5a4b3a385131b77ff15444c0748b6dd3d91933e34cf2869  anathema-online-installer-0.1.2-x86_64.img.zst
";
        assert_eq!(
            parse_sha256sums(sums, FALLBACK_ASSET).as_deref(),
            Some("dc7cc05bbf0565b0c5a4b3a385131b77ff15444c0748b6dd3d91933e34cf2869")
        );
        assert!(parse_sha256sums(sums, "missing.zst").is_none());
    }
}
