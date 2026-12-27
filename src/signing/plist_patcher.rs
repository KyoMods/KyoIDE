use std::io::Cursor;

use plist::{Dictionary, Value};

use crate::error::{KyoError, KyoResult};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppInfoMetadata {
    pub bundle_id: String,
    pub display_name: String,
    pub short_version: Option<String>,
    pub bundle_version: Option<String>,
}

/// Parses an XML or binary `Info.plist` buffer using the pure-Rust `plist` crate.
pub fn parse_info_plist(bytes: &[u8]) -> KyoResult<AppInfoMetadata> {
    let val = Value::from_reader(Cursor::new(bytes)).map_err(|e| KyoError::Signing {
        code: "PLIST_PARSE_FAILED",
        message: e.to_string(),
    })?;
    let dict = val.as_dictionary().ok_or_else(|| KyoError::Signing {
        code: "PLIST_NOT_DICT",
        message: "Info.plist root must be a dictionary".to_owned(),
    })?;
    Ok(metadata_from_dict(dict))
}

/// Patches `CFBundleIdentifier`, `CFBundleDisplayName` / `CFBundleName`, and
/// `CFBundleShortVersionString` / `CFBundleVersion` into XML plist bytes.
pub fn patch_info_plist_xml(
    bytes: &[u8],
    bundle_id: Option<&str>,
    display_name: Option<&str>,
    bundle_version: Option<&str>,
) -> KyoResult<(Vec<u8>, AppInfoMetadata)> {
    let mut val = Value::from_reader(Cursor::new(bytes)).map_err(|e| KyoError::Signing {
        code: "PLIST_PARSE_FAILED",
        message: e.to_string(),
    })?;
    let dict = val.as_dictionary_mut().ok_or_else(|| KyoError::Signing {
        code: "PLIST_NOT_DICT",
        message: "Info.plist root must be a dictionary".to_owned(),
    })?;

    if let Some(id) = bundle_id.map(str::trim).filter(|s| !s.is_empty()) {
        dict.insert("CFBundleIdentifier".to_owned(), Value::String(id.to_owned()));
    }
    if let Some(name) = display_name.map(str::trim).filter(|s| !s.is_empty()) {
        dict.insert("CFBundleDisplayName".to_owned(), Value::String(name.to_owned()));
        dict.insert("CFBundleName".to_owned(), Value::String(name.to_owned()));
    }
    if let Some(ver) = bundle_version.map(str::trim).filter(|s| !s.is_empty()) {
        dict.insert("CFBundleShortVersionString".to_owned(), Value::String(ver.to_owned()));
        dict.insert("CFBundleVersion".to_owned(), Value::String(ver.to_owned()));
    }

    let meta = metadata_from_dict(dict);
    let mut out = Vec::new();
    val.to_writer_xml(&mut out).map_err(|e| KyoError::Signing {
        code: "PLIST_WRITE_FAILED",
        message: e.to_string(),
    })?;
    Ok((out, meta))
}

fn metadata_from_dict(dict: &Dictionary) -> AppInfoMetadata {
    let bundle_id = dict
        .get("CFBundleIdentifier")
        .and_then(Value::as_string)
        .unwrap_or_default()
        .to_owned();
    let display_name = dict
        .get("CFBundleDisplayName")
        .or_else(|| dict.get("CFBundleName"))
        .and_then(Value::as_string)
        .unwrap_or_default()
        .to_owned();
    let short_version = dict
        .get("CFBundleShortVersionString")
        .and_then(Value::as_string)
        .map(ToOwned::to_owned);
    let bundle_version = dict
        .get("CFBundleVersion")
        .and_then(Value::as_string)
        .map(ToOwned::to_owned);
    AppInfoMetadata {
        bundle_id,
        display_name,
        short_version,
        bundle_version,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_bundle_id_and_display_name() {
        let sample = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.old.app</string>
<key>CFBundleName</key><string>Old</string>
</dict></plist>"#;
        let (patched, meta) = patch_info_plist_xml(
            sample,
            Some("com.new.app"),
            Some("NewApp"),
            Some("2.0"),
        )
        .expect("patch");
        assert_eq!(meta.bundle_id, "com.new.app");
        assert_eq!(meta.display_name, "NewApp");
        let reparsed = parse_info_plist(&patched).expect("reparse");
        assert_eq!(reparsed.short_version.as_deref(), Some("2.0"));
    }
}
