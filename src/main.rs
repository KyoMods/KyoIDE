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

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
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

    init_tracing();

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
