use std::sync::Arc;

use gpui::{App, Global};

use crate::app::fonts::FontChoice;
use crate::app::theme::{ColorThemeId, Fonts, Theme};
use crate::config::models::AppConfig;
use crate::config::secrets::{KeyringSecretStore, SecretStore};
use crate::config::store::ConfigStore;
use crate::device::idevice_manager::IdeviceManager;
use crate::device::manager::DeviceManager;
use crate::platform::default_build_environment;
use crate::platform::environment::BuildEnvironment;
use crate::platform::wsl_bootstrap::{DefaultWslBootstrapService, WslBootstrapService};
use crate::runtime::cancellation::CancellationRegistry;
use crate::runtime::coalescer::UiEvent;
use crate::signing::default_signing_engine;
use crate::signing::engine::SigningEngine;
use crate::types::HostPath;
use crate::vm::controller::VmController;
use crate::vm::qemu_controller::{QemuAnathemaController, UnconfiguredVmController};

/// Global service container owned by `gpui::App`.
/// Holds only stateless `Arc<dyn Trait>` I/O services, config, theme, fonts, and the
/// background->UI event channel. UI state lives exclusively inside `Entity<T>`.
pub struct AppState {
    pub theme: Theme,
    pub fonts: Fonts,
    pub config_store: Option<ConfigStore>,
    pub config: AppConfig,
    pub secret_store: Arc<dyn SecretStore>,
    pub build_env: Arc<dyn BuildEnvironment>,
    pub wsl_bootstrap: Arc<dyn WslBootstrapService>,
    pub vm_controller: Arc<dyn VmController>,
    pub signing_engine: Arc<dyn SigningEngine>,
    pub device_manager: Arc<dyn DeviceManager>,
    pub cancellations: Arc<CancellationRegistry>,
    pub ui_tx: flume::Sender<UiEvent>,
    pub ui_rx: Option<flume::Receiver<UiEvent>>,
}

impl Global for AppState {}

impl AppState {
    pub fn initialize(cx: &App) -> Self {
        let config_store = ConfigStore::from_system_dirs().ok();
        let config = config_store
            .as_ref()
            .and_then(|store| match store.load() {
                Ok(cfg) => Some(cfg),
                Err(err) => {
                    tracing::warn!(%err, "failed to load config.toml, falling back to defaults");
                    None
                }
            })
            .unwrap_or_default();

        let fonts = Fonts::detect(
            cx,
            &config.theme,
            &config.editor_font_family,
            config.font_ligatures,
        );
        let theme = Theme::from_id(ColorThemeId::from_id(&config.color_theme));
        let build_env = default_build_environment(&config.wsl_distro_name);
        let wsl_bootstrap: Arc<dyn WslBootstrapService> = Arc::new(DefaultWslBootstrapService::new());
        let known_hosts = config_store
            .as_ref()
            .map(|s| s.config_dir().join("known_hosts").0)
            .unwrap_or_else(|| std::path::PathBuf::from("known_hosts"));
        let vm_controller: Arc<dyn VmController> = if let Some(ref vm_cfg) = config.vm {
            Arc::new(QemuAnathemaController::new(
                vm_cfg.clone(),
                Arc::clone(&build_env),
                known_hosts,
            ))
        } else {
            Arc::new(UnconfiguredVmController::new(Arc::clone(&build_env)))
        };
        let signing_engine: Arc<dyn SigningEngine> =
            default_signing_engine(config.signing_backend, config.zsign_path.clone());
        let device_manager: Arc<dyn DeviceManager> = Arc::new(IdeviceManager::new());
        let secret_store: Arc<dyn SecretStore> = Arc::new(KeyringSecretStore::default());
        let cancellations = Arc::new(CancellationRegistry::new());
        let (ui_tx, ui_rx) = flume::bounded(2048);

        Self {
            theme,
            fonts,
            config_store,
            config,
            secret_store,
            build_env,
            wsl_bootstrap,
            vm_controller,
            signing_engine,
            device_manager,
            cancellations,
            ui_tx,
            ui_rx: Some(ui_rx),
        }
    }

    pub fn take_ui_rx(&mut self) -> Option<flume::Receiver<UiEvent>> {
        self.ui_rx.take()
    }

    pub fn set_ui_font(&mut self, choice: FontChoice) {
        self.fonts.set_ui_choice(choice);
        self.config.theme = choice.family().to_owned();
        self.persist_config();
    }

    pub fn set_color_theme(&mut self, id: ColorThemeId) {
        self.theme = Theme::from_id(id);
        self.config.color_theme = id.id().to_owned();
        self.persist_config();
    }

    pub fn set_editor_font_family(&mut self, family: impl Into<String>) {
        let fam = family.into();
        self.fonts.set_mono_family(fam.clone());
        self.config.editor_font_family = fam;
        self.persist_config();
    }

    pub fn set_editor_font_size(&mut self, size: f32) {
        self.config.editor_font_size = size.clamp(10.0, 26.0);
        self.persist_config();
    }

    pub fn set_editor_line_height(&mut self, ratio: f32) {
        self.config.editor_line_height = ratio.clamp(1.2, 2.0);
        self.persist_config();
    }

    pub fn set_tab_size(&mut self, size: u8) {
        self.config.tab_size = size.clamp(2, 8);
        self.persist_config();
    }

    pub fn set_font_ligatures(&mut self, enabled: bool) {
        self.fonts.ligatures = enabled;
        self.config.font_ligatures = enabled;
        self.persist_config();
    }

    pub fn record_recent_project(&mut self, path: HostPath) {
        self.config.recent_projects.retain(|p| p != &path);
        self.config.recent_projects.insert(0, path);
        self.config.recent_projects.truncate(20);
        self.persist_config();
    }

    pub fn remove_recent_project(&mut self, path: &HostPath) {
        self.config.recent_projects.retain(|p| p != path);
        self.persist_config();
    }

    pub fn set_signing_backend(&mut self, backend: crate::config::models::SigningBackend) {
        self.config.signing_backend = backend;
        self.signing_engine = default_signing_engine(backend, self.config.zsign_path.clone());
        self.persist_config();
    }

    pub fn set_wda_transport(&mut self, transport: crate::config::models::WdaTransport) {
        self.config.wda_transport = transport;
        self.persist_config();
    }

    pub fn set_wda_wifi_host(&mut self, host: Option<String>) {
        self.config.wda_wifi_host = host
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        self.persist_config();
    }

    pub fn set_airplay_audio_mode(&mut self, mode: crate::config::models::AirPlayAudioMode) {
        self.config.airplay_audio_mode = mode;
        self.persist_config();
    }

    pub fn update_session(
        &mut self,
        f: impl FnOnce(&mut crate::config::models::WorkspaceSession),
    ) {
        f(&mut self.config.session);
        self.persist_config();
    }

    pub fn set_vm_config(&mut self, vm_cfg: crate::vm::controller::AnathemaVmConfig) {
        let known_hosts = self
            .config_store
            .as_ref()
            .map(|s| s.config_dir().join("known_hosts").0)
            .unwrap_or_else(|| std::path::PathBuf::from("known_hosts"));
        self.vm_controller = Arc::new(QemuAnathemaController::new(
            vm_cfg.clone(),
            Arc::clone(&self.build_env),
            known_hosts,
        ));
        self.config.vm = Some(vm_cfg);
        self.persist_config();
    }

    pub fn config_dir(&self) -> HostPath {
        self.config_store
            .as_ref()
            .map(|s| s.config_dir().clone())
            .unwrap_or_else(|| HostPath(std::path::PathBuf::from(".")))
    }

    pub fn persist_config(&self) {
        if let Some(store) = &self.config_store
            && let Err(err) = store.save(&self.config)
        {
            tracing::warn!(%err, "failed to save config.toml");
        }
    }
}
