use gpui::{
    App, AppContext, Bounds, Focusable, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowOptions, px, size,
};
use kyo_ide::app::app_state::AppState;
use kyo_ide::app::fonts;
use kyo_ide::app::keymap::register_default_keybindings;
use kyo_ide::app::tokio_bridge::GlobalTokio;
use kyo_ide::assets::Assets;
use kyo_ide::ui::workspace::WorkspaceView;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

fn init_tracing() -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let stderr_layer = tracing_subscriber::fmt::layer().with_target(false);

    let file_setup = directories::ProjectDirs::from("com", "kyoide", "KyoIDE").and_then(|dirs| {
        let log_dir = dirs.data_local_dir().join("logs");
        std::fs::create_dir_all(&log_dir).ok()?;
        let file_appender = tracing_appender::rolling::daily(log_dir, "kyo-ide.log");
        let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
        Some((non_blocking, guard))
    });

    if let Some((non_blocking, guard)) = file_setup {
        let file_layer = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_target(true)
            .with_writer(non_blocking);
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(stderr_layer)
            .with(file_layer)
            .try_init();
        Some(guard)
    } else {
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(stderr_layer)
            .try_init();
        None
    }
}

fn parse_cli_build_path() -> Option<std::path::PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--build" {
            return args.next().map(std::path::PathBuf::from);
        }
    }
    None
}

async fn run_cli_build(project_path: std::path::PathBuf) -> anyhow::Result<()> {
    use std::sync::Arc;

    use kyo_ide::build::backend::{BuildRequest, ProjectManifest, TheosDeployMode};
    use kyo_ide::build::orchestrator::{BuildOrchestrator, RunPipelineRequest};
    use kyo_ide::config::secrets::{KeyringSecretStore, SecretStore};
    use kyo_ide::config::store::ConfigStore;
    use kyo_ide::device::idevice_manager::IdeviceManager;
    use kyo_ide::device::manager::DeviceManager;
    use kyo_ide::platform::default_build_environment;
    use kyo_ide::project::generator::{detect_project_kind, project_profile};
    use kyo_ide::signing::default_signing_engine;
    use kyo_ide::signing::engine::{PatchOptions, SigningEngine};
    use kyo_ide::types::{BuildConfiguration, BuildPhase, BuildProfile, HostPath};
    use kyo_ide::vm::controller::VmController;
    use kyo_ide::vm::qemu_controller::{QemuAnathemaController, UnconfiguredVmController};
    use tokio_util::sync::CancellationToken;

    let root = HostPath(project_path.canonicalize()?);
    let config_store = ConfigStore::from_system_dirs()?;
    let cfg = config_store.load()?;
    let proj_cfg = match ConfigStore::from_dir(root.clone()).load_project(&root) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("warning: failed to parse .kyoide/project.toml: {err}");
            kyo_ide::config::models::ProjectConfig::default()
        }
    };
    let kind = detect_project_kind(root.as_path());
    let profile = if proj_cfg.active_profile != BuildProfile::default() {
        proj_cfg.active_profile
    } else {
        project_profile(kind)
    };
    let proj_name = root
        .as_path()
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "App".to_owned());

    let env = default_build_environment(&cfg.wsl_distro_name);
    let known_hosts = config_store.config_dir().join("known_hosts").0;
    let vm: Arc<dyn VmController> = if let Some(ref vm_cfg) = cfg.vm {
        Arc::new(QemuAnathemaController::new(
            vm_cfg.clone(),
            Arc::clone(&env),
            known_hosts,
        ))
    } else {
        Arc::new(UnconfiguredVmController::new(Arc::clone(&env)))
    };
    let signer: Arc<dyn SigningEngine> =
        default_signing_engine(cfg.signing_backend, cfg.zsign_path.clone());
    let secrets: Arc<dyn SecretStore> = Arc::new(KeyringSecretStore::default());
    let devices: Arc<dyn DeviceManager> = Arc::new(IdeviceManager::new());

    let orchestrator = BuildOrchestrator::new(
        env,
        vm,
        signer,
        secrets,
        devices,
        cfg.xtool_binary.clone(),
        cfg.theos_path.clone(),
        cfg.bazel_binary.clone(),
    );

    let has_control = root.join("control").as_path().exists();
    let req = RunPipelineRequest {
        build: BuildRequest {
            output_dir: root.join(".kyoide").join("out"),
            manifest: ProjectManifest {
                root,
                name: proj_name,
                kind,
                default_profile: profile,
                bundle_id: None,
                targets: Vec::new(),
                entry_file: None,
                has_storyboard_or_xib: false,
            },
            profile,
            configuration: BuildConfiguration::Debug,
            target: proj_cfg.bazel_target,
            theos_mode: (profile == BuildProfile::Theos).then(|| {
                if has_control {
                    TheosDeployMode::JailbrokenDeb {
                        use_rootless_scheme: true,
                        respring_command: Some("sbreload".to_owned()),
                    }
                } else {
                    TheosDeployMode::JailedSideloadInject {
                        target_ipa: HostPath(std::path::PathBuf::new()),
                        weak_load: false,
                        dylib_name_override: None,
                    }
                }
            }),
            bazel_remote_in_vm: profile == BuildProfile::Bazel && proj_cfg.bazel_remote_in_vm,
            extra_args: proj_cfg.extra_build_args,
        },
        device_id: None,
        device_name: None,
        identity: cfg.selected_identity().cloned(),
        profile: cfg.selected_profile().cloned(),
        patch_options: PatchOptions::default(),
        jailbreak_ssh: None,
    };

    let (log_tx, log_rx) = flume::bounded::<kyo_ide::types::LogEntry>(4096);
    let (diag_tx, diag_rx) =
        flume::bounded::<kyo_ide::build::backend::ParsedCompilerDiagnostic>(512);
    let (phase_tx, phase_rx) = flume::bounded::<BuildPhase>(64);

    let log_task = tokio::spawn(async move {
        while let Ok(entry) = log_rx.recv_async().await {
            let proc_name = entry.process.as_deref().unwrap_or("-");
            println!("{}  {proc_name:<10}  {}", entry.level.short_label(), entry.message);
        }
    });
    let diag_task = tokio::spawn(async move {
        while let Ok(diag) = diag_rx.recv_async().await {
            eprintln!("[DIAG {:?}] {}", diag.severity, diag.raw);
        }
    });
    let phase_task = tokio::spawn(async move {
        while let Ok(phase) = phase_rx.recv_async().await {
            println!("=== PHASE: {} ===", phase.label());
        }
    });

    let proj_log = kyo_ide::runtime::build_log_file::project_build_log_path(&req.build.manifest.root);
    println!("Build log: {}", proj_log.to_lossy_string());
    if let Some(global_log) = kyo_ide::runtime::build_log_file::global_build_log_path() {
        println!("Latest build log: {}", global_log.to_lossy_string());
    }

    let res = orchestrator
        .run(req, log_tx, diag_tx, phase_tx, CancellationToken::new())
        .await;
    let _ = log_task.await;
    let _ = diag_task.await;
    let _ = phase_task.await;
    Ok(res?)
}

fn main() {
    if std::env::args().any(|a| a == "--mcp") {
        // Stdout is reserved strictly for MCP JSON-RPC frames.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed to build tokio runtime for MCP");
        if let Err(err) = rt.block_on(kyo_ide::mcp::run_stdio_mcp_server()) {
            eprintln!("kyo-ide --mcp error: {err}");
            std::process::exit(1);
        }
        return;
    }

    if let Some(build_path) = parse_cli_build_path() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed to build tokio runtime for CLI build");
        if let Err(err) = rt.block_on(run_cli_build(build_path)) {
            eprintln!("kyo-ide --build error: {err}");
            std::process::exit(1);
        }
        return;
    }

    let _log_guard = init_tracing();

    gpui_platform::application()
        .with_assets(Assets)
        .run(|cx: &mut App| {
            fonts::install(cx);
            GlobalTokio::init(cx);
            let app_state = AppState::initialize(cx);
            cx.set_global(app_state);
            register_default_keybindings(cx);

            cx.on_app_quit(|cx| {
                cx.global::<AppState>().cancellations.cancel_all();
                kyo_ide::device::airplay::shutdown_all_airplay_processes();
                cx.global_mut::<GlobalTokio>().shutdown();
                async {}
            })
            .detach();

            let (win_w, win_h, win_max) = {
                let s = &cx.global::<AppState>().config.session;
                (
                    s.window_width.unwrap_or(1240.0).clamp(800.0, 3840.0),
                    s.window_height.unwrap_or(790.0).clamp(560.0, 2160.0),
                    s.window_maximized,
                )
            };
            let bounds = Bounds::centered(None, size(px(win_w), px(win_h)), cx);
            let window_bounds = if win_max {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            };
            let options = WindowOptions {
                window_background: WindowBackgroundAppearance::Opaque,
                window_bounds: Some(window_bounds),
                titlebar: Some(TitlebarOptions {
                    title: Some("KyoIDE".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                app_id: Some("dev.kyoide.app".into()),
                window_decorations: Some(WindowDecorations::Client),
                icon: kyo_ide::assets::load_window_icon(),
                ..Default::default()
            };

            let open_task = cx.open_window(options, |window, cx| {
                let view = cx.new(WorkspaceView::new);
                let handle = view.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
                view
            });
            cx.spawn(async move |_cx| {
                if let Err(err) = open_task.await {
                    tracing::error!(%err, "failed to open KyoIDE main window");
                }
            })
            .detach();
            cx.activate(true);
        });

    kyo_ide::device::airplay::shutdown_all_airplay_processes();
}
