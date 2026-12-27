use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::error::{KyoError, KyoResult};
use crate::types::HostPath;

/// Validates that an archive entry path stays strictly inside `dest_root`
/// (rejecting absolute paths, `..` traversal, and Windows drive prefixes).
pub fn safe_archive_join(dest_root: &Path, entry_name: &str) -> KyoResult<PathBuf> {
    let raw = Path::new(entry_name);
    if raw.is_absolute() || entry_name.starts_with('/') || entry_name.starts_with('\\') {
        return Err(KyoError::UnsafePath {
            code: "ZIP_SLIP_ABS",
            path: entry_name.to_owned(),
        });
    }
    let mut out = dest_root.to_path_buf();
    for component in raw.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(KyoError::UnsafePath {
                    code: "ZIP_SLIP_TRAVERSAL",
                    path: entry_name.to_owned(),
                });
            }
        }
    }
    Ok(out)
}

/// Safely extracts an `.ipa` zip archive into `dest_dir` while rejecting zip-slip and symlinks.
pub fn extract_ipa_safe(ipa_path: &HostPath, dest_dir: &Path) -> KyoResult<()> {
    let file = File::open(ipa_path.as_path())?;
    let mut archive = ZipArchive::new(file).map_err(|e| KyoError::Signing {
        code: "IPA_OPEN_FAILED",
        message: format!("{}: {e}", ipa_path.to_lossy_string()),
    })?;

    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx).map_err(|e| KyoError::Signing {
            code: "IPA_ENTRY_FAILED",
            message: e.to_string(),
        })?;
        // Reject symlink entries pointing outside the target directory.
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode()
            && (mode & 0o170000) == 0o120000
        {
            return Err(KyoError::UnsafePath {
                code: "ZIP_SYMLINK_REJECTED",
                path: entry.name().to_owned(),
            });
        }
        let target = safe_archive_join(dest_dir, entry.name())?;
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&target)?;
            std::io::copy(&mut entry, &mut out)?;
        }
    }
    Ok(())
}

/// Reads raw `Payload/<App>.app/Info.plist` bytes directly from an `.ipa` archive.
pub fn read_info_plist_bytes(ipa_path: &HostPath) -> KyoResult<Vec<u8>> {
    let file = File::open(ipa_path.as_path())?;
    let mut archive = ZipArchive::new(file).map_err(|e| KyoError::Signing {
        code: "IPA_OPEN_FAILED",
        message: format!("{}: {e}", ipa_path.to_lossy_string()),
    })?;

    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx).map_err(|e| KyoError::Signing {
            code: "IPA_ENTRY_FAILED",
            message: e.to_string(),
        })?;
        let name = entry.name().replace('\\', "/");
        let parts: Vec<&str> = name.split('/').collect();
        if parts.len() == 3
            && parts[0] == "Payload"
            && parts[1].ends_with(".app")
            && parts[2] == "Info.plist"
        {
            let mut bytes = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut bytes)?;
            return Ok(bytes);
        }
    }

    Err(KyoError::Signing {
        code: "IPA_NO_INFO_PLIST",
        message: format!("No Payload/*.app/Info.plist found in {}", ipa_path.to_lossy_string()),
    })
}

/// Packs an `.app` directory into an unsigned `.ipa` (`Payload/<AppName>.app/...`).
pub fn pack_app_bundle_to_ipa(
    app_dir: &HostPath,
    output_ipa: &HostPath,
    zip_level: u8,
) -> KyoResult<()> {
    let app_name = app_dir
        .as_path()
        .file_name()
        .ok_or_else(|| KyoError::Signing {
            code: "APP_BAD_NAME",
            message: app_dir.to_lossy_string(),
        })?
        .to_string_lossy()
        .into_owned();
    if let Some(parent) = output_ipa.as_path().parent() {
        fs::create_dir_all(parent)?;
    }

    let file = File::create(output_ipa.as_path())?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(if zip_level == 0 {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        })
        .compression_level(Some(i64::from(zip_level.min(9))));

    fn walk_dir(
        base: &Path,
        current: &Path,
        prefix: &str,
        writer: &mut ZipWriter<File>,
        options: SimpleFileOptions,
    ) -> KyoResult<()> {
        for entry in fs::read_dir(current)? {
            let entry = entry?;
            let path = entry.path();
            let rel = path.strip_prefix(base).map_err(|e| KyoError::Signing {
                code: "IPA_PACK_FAILED",
                message: e.to_string(),
            })?;
            let zip_path = format!("{prefix}/{}", rel.to_string_lossy().replace('\\', "/"));
            if path.is_dir() {
                writer
                    .add_directory(format!("{zip_path}/"), options)
                    .map_err(|e| KyoError::Signing {
                        code: "IPA_PACK_FAILED",
                        message: e.to_string(),
                    })?;
                walk_dir(base, &path, prefix, writer, options)?;
            } else {
                let mut opts = options;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = fs::metadata(&path)?.permissions().mode();
                    opts = opts.unix_permissions(mode);
                }
                writer.start_file(zip_path, opts).map_err(|e| KyoError::Signing {
                    code: "IPA_PACK_FAILED",
                    message: e.to_string(),
                })?;
                let mut src = File::open(&path)?;
                let mut buf = Vec::new();
                src.read_to_end(&mut buf)?;
                writer.write_all(&buf)?;
            }
        }
        Ok(())
    }

    let prefix = format!("Payload/{app_name}");
    walk_dir(app_dir.as_path(), app_dir.as_path(), &prefix, &mut writer, options)?;
    writer.finish().map_err(|e| KyoError::Signing {
        code: "IPA_PACK_FAILED",
        message: e.to_string(),
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zip_slip_paths() {
        let root = Path::new("/tmp/safe-root");
        assert!(safe_archive_join(root, "Payload/App.app/Info.plist").is_ok());
        assert!(safe_archive_join(root, "../../etc/passwd").is_err());
        assert!(safe_archive_join(root, "/etc/passwd").is_err());
        assert!(safe_archive_join(root, "Payload/../../escape").is_err());
    }
}
