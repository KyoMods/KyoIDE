use std::io::Cursor;

use chrono::{DateTime, Utc};
use plist::Value;
use uuid::Uuid;

use crate::config::models::ProvisioningProfileInfo;
use crate::error::{KyoError, KyoResult};
use crate::types::{HostPath, ProfileId};

/// Extracts the embedded XML plist from a CMS-signed `.mobileprovision` file.
pub fn extract_cms_plist_xml(cms_bytes: &[u8]) -> KyoResult<&[u8]> {
    let start_marker = b"<?xml";
    let end_marker = b"</plist>";
    let start = cms_bytes
        .windows(start_marker.len())
        .position(|w| w == start_marker)
        .ok_or_else(|| KyoError::Signing {
            code: "PROV_NO_XML_START",
            message: "No <?xml marker found inside .mobileprovision".to_owned(),
        })?;
    let end_rel = cms_bytes[start..]
        .windows(end_marker.len())
        .position(|w| w == end_marker)
        .ok_or_else(|| KyoError::Signing {
            code: "PROV_NO_XML_END",
            message: "No </plist> marker found inside .mobileprovision".to_owned(),
        })?;
    let end = start + end_rel + end_marker.len();
    Ok(&cms_bytes[start..end])
}

/// Parses `.mobileprovision` bytes into a structured `ProvisioningProfileInfo`.
pub fn parse_mobileprovision(path: HostPath, cms_bytes: &[u8]) -> KyoResult<ProvisioningProfileInfo> {
    let xml = extract_cms_plist_xml(cms_bytes)?;
    let val = Value::from_reader_xml(Cursor::new(xml)).map_err(|e| KyoError::Signing {
        code: "PROV_PLIST_PARSE_FAILED",
        message: format!("{}: {e}", path.to_lossy_string()),
    })?;
    let dict = val.as_dictionary().ok_or_else(|| KyoError::Signing {
        code: "PROV_NOT_DICT",
        message: "Provisioning profile plist root must be a dictionary".to_owned(),
    })?;

    let name = dict
        .get("Name")
        .and_then(Value::as_string)
        .unwrap_or("Unnamed Profile")
        .to_owned();
    let uuid = dict
        .get("UUID")
        .and_then(Value::as_string)
        .unwrap_or_default()
        .to_owned();
    let team_id = dict
        .get("TeamIdentifier")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_string)
        .unwrap_or_default()
        .to_owned();

    let entitlements_dict = dict.get("Entitlements").and_then(Value::as_dictionary);
    let app_id_pattern = entitlements_dict
        .and_then(|d| d.get("application-identifier"))
        .and_then(Value::as_string)
        .unwrap_or_default()
        .to_owned();
    let is_wildcard = app_id_pattern.ends_with(".*") || app_id_pattern == "*";
    let has_get_task_allow = entitlements_dict
        .and_then(|d| d.get("get-task-allow"))
        .and_then(Value::as_boolean)
        .unwrap_or(false);

    let mut entitlements_xml = Vec::new();
    if let Some(ent) = dict.get("Entitlements") {
        let _ = ent.to_writer_xml(&mut entitlements_xml);
    }

    let provisioned_udids = dict
        .get("ProvisionedDevices")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_string)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let expires_at: DateTime<Utc> = dict
        .get("ExpirationDate")
        .and_then(Value::as_date)
        .map(|d| DateTime::<Utc>::from(std::time::SystemTime::from(d)))
        .unwrap_or_else(Utc::now);

    Ok(ProvisioningProfileInfo {
        id: ProfileId(Uuid::new_v4()),
        path,
        name,
        uuid,
        team_id,
        app_id_pattern,
        is_wildcard,
        expires_at,
        provisioned_udids,
        has_get_task_allow,
        entitlements_xml: String::from_utf8_lossy(&entitlements_xml).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn extracts_xml_from_synthetic_cms_blob() {
        let mut blob = vec![0x30, 0x82, 0x01, 0x00]; // fake DER prefix
        blob.extend_from_slice(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Name</key><string>Kyo Dev Profile</string>
<key>UUID</key><string>11111111-2222-3333-4444-555555555555</string>
<key>TeamIdentifier</key><array><string>ABCDE12345</string></array>
<key>Entitlements</key><dict>
  <key>application-identifier</key><string>ABCDE12345.com.kyo.*</string>
  <key>get-task-allow</key><true/>
</dict>
<key>ProvisionedDevices</key><array><string>00008101-TEST</string></array>
<key>ExpirationDate</key><date>2027-06-01T00:00:00Z</date>
</dict></plist>"#,
        );
        blob.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]); // fake DER signature suffix

        let info = parse_mobileprovision(HostPath(PathBuf::from("dev.mobileprovision")), &blob)
            .expect("parse profile");
        assert_eq!(info.name, "Kyo Dev Profile");
        assert_eq!(info.team_id, "ABCDE12345");
        assert!(info.is_wildcard);
        assert!(info.has_get_task_allow);
        assert_eq!(info.provisioned_udids, vec!["00008101-TEST"]);
    }
}
