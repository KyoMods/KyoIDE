use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use directories::ProjectDirs;

use crate::config::models::{AppConfig, ProjectConfig};
use crate::error::{KyoError, KyoResult};
use crate::types::HostPath;

/// Atomic TOML configuration store (`tmp -> fsync -> rename`).
#[derive(Debug, Clone)]
pub struct ConfigStore {
    config_dir: HostPath,
    config_file: HostPath,
}

impl ConfigStore {
    pub fn from_system_dirs() -> KyoResult<Self> {
        let proj = ProjectDirs::from("com", "kyoide", "KyoIDE").ok_or_else(|| {
            KyoError::Config {
                code: "CFG_NO_HOME",
                message: "Unable to resolve OS config directory".to_owned(),
            }
        })?;
        let dir = proj.config_dir().to_path_buf();
        Ok(Self::from_dir(HostPath(dir)))
    }

    pub fn from_dir(config_dir: HostPath) -> Self {
        let config_file = config_dir.join("config.toml");
        Self {
            config_dir,
            config_file,
        }
    }

    pub fn config_dir(&self) -> &HostPath {
        &self.config_dir
    }

    pub fn config_file(&self) -> &HostPath {
        &self.config_file
    }

    pub fn load(&self) -> KyoResult<AppConfig> {
        if !self.config_file.as_path().exists() {
            return Ok(AppConfig::default());
        }
        let raw = fs::read_to_string(self.config_file.as_path()).map_err(|e| KyoError::Config {
            code: "CFG_READ_FAILED",
            message: format!("{}: {e}", self.config_file.to_lossy_string()),
        })?;
        toml::from_str(&raw).map_err(|e| KyoError::Config {
            code: "CFG_PARSE_FAILED",
            message: format!("{}: {e}", self.config_file.to_lossy_string()),
        })
    }

    pub fn save(&self, config: &AppConfig) -> KyoResult<()> {
        let encoded = toml::to_string_pretty(config).map_err(|e| KyoError::Config {
            code: "CFG_SERIALIZE_FAILED",
            message: e.to_string(),
        })?;
        write_atomic(self.config_file.as_path(), encoded.as_bytes())
    }

    pub fn load_project(&self, project_root: &HostPath) -> KyoResult<ProjectConfig> {
        let path = project_root.join(".kyoide").join("project.toml");
        if !path.as_path().exists() {
            return Ok(ProjectConfig::default());
        }
        let raw = fs::read_to_string(path.as_path()).map_err(|e| KyoError::Config {
            code: "CFG_PROJECT_READ_FAILED",
            message: format!("{}: {e}", path.to_lossy_string()),
        })?;
        toml::from_str(&raw).map_err(|e| KyoError::Config {
            code: "CFG_PROJECT_PARSE_FAILED",
            message: format!("{}: {e}", path.to_lossy_string()),
        })
    }

    pub fn save_project(&self, project_root: &HostPath, cfg: &ProjectConfig) -> KyoResult<()> {
        let path = project_root.join(".kyoide").join("project.toml");
        let encoded = toml::to_string_pretty(cfg).map_err(|e| KyoError::Config {
            code: "CFG_SERIALIZE_FAILED",
            message: e.to_string(),
        })?;
        write_atomic(path.as_path(), encoded.as_bytes())
    }
}

fn write_atomic(target: &Path, bytes: &[u8]) -> KyoResult<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = target.with_extension("toml.tmp");
    {
        let mut file = File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp_path, target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::BuildProfile;

    #[test]
    fn saves_and_loads_config_atomically() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ConfigStore::from_dir(HostPath(dir.path().to_path_buf()));

        let defaults = store.load().expect("default load");
        assert_eq!(defaults.schema_version, 1);

        let mut cfg = defaults;
        cfg.editor_font_size = 15.0;
        cfg.default_profile = BuildProfile::Theos;
        store.save(&cfg).expect("save");

        let loaded = store.load().expect("reload");
        assert_eq!(loaded.editor_font_size, 15.0);
        assert_eq!(loaded.default_profile, BuildProfile::Theos);
        assert!(!store.config_dir().join("config.toml.tmp").as_path().exists());
    }

    #[test]
    fn loads_minimal_project_config_with_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        let proj_dir = HostPath(dir.path().to_path_buf());
        let kyo_dir = dir.path().join(".kyoide");
        fs::create_dir_all(&kyo_dir).expect("mkdir");
        fs::write(kyo_dir.join("project.toml"), "active_profile = \"Theos\"\n").expect("write");

        let store = ConfigStore::from_dir(proj_dir.clone());
        let cfg = store.load_project(&proj_dir).expect("load minimal project.toml");
        assert_eq!(cfg.active_profile, BuildProfile::Theos);
        assert!(cfg.extra_build_args.is_empty());
    }

    #[test]
    fn loads_legacy_config_without_session_fields_and_round_trips_new_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ConfigStore::from_dir(HostPath(dir.path().to_path_buf()));
        let legacy = r#"
schema_version = 1
theme = "IBM Plex Sans"
editor_font_family = "Lilex"
editor_font_size = 14.0
tab_size = 4
wsl_distro_name = "KyoLinux"
default_profile = "Xtool"
identities = []
profiles = []
recent_projects = []
"#;
        fs::write(store.config_file().as_path(), legacy).expect("write legacy");
        let mut cfg = store.load().expect("load legacy");
        assert_eq!(cfg.session.bottom_panel_tab, "build_log");
        assert_eq!(cfg.session.wda_tab, "screen");
        assert!(!cfg.session.wda_auto_connect);
        assert!(!cfg.session.window_maximized);

        cfg.session.window_maximized = true;
        cfg.session.bottom_panel_tab = "syslog".to_owned();
        cfg.session.wda_tab = "apps".to_owned();
        cfg.session.wda_auto_connect = true;
        cfg.session.split_tab = Some(HostPath(dir.path().join("Split.swift")));
        store.save(&cfg).expect("save updated");

        let reloaded = store.load().expect("reload updated");
        assert!(reloaded.session.window_maximized);
        assert_eq!(reloaded.session.bottom_panel_tab, "syslog");
        assert_eq!(reloaded.session.wda_tab, "apps");
        assert!(reloaded.session.wda_auto_connect);
        assert_eq!(
            reloaded.session.split_tab,
            Some(HostPath(dir.path().join("Split.swift")))
        );
    }
}
