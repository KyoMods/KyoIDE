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
                cx.global_mut::<GlobalTokio>().shutdown();
                async {}
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(1240.0), px(790.0)), cx);
            let options = WindowOptions {
                window_background: WindowBackgroundAppearance::Opaque,
                window_bounds: Some(WindowBounds::Windowed(bounds)),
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
}
