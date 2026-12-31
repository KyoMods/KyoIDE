use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Bounds, Context, Corners, DispatchPhase, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent, LineCap, LineJoin,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, PathBuilder,
    PathStyle, Pixels, Point, Render, ScrollDelta, ScrollEvent, StatefulInteractiveElement,
    StrokeOptions, Styled, Subscription, Window, canvas, div, fill, outline, point, px, size,
    uniform_list,
};
use image::{Frame, RgbaImage};
use smallvec::smallvec;
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

use crate::app::app_state::AppState;
use crate::app::tokio_bridge::GlobalTokio;
use crate::config::models::{AirPlayAudioMode, WdaTransport};
use crate::device::airplay::{
    DEFAULT_AIRPLAY_PORT, StreamSource, detected_firewall_command, is_uxplay_available,
    run_airplay_receiver,
};
use crate::device::commands::{
    DevicePowerAction, InstalledApp, list_installed_apps, list_provisioning_profiles_count,
    send_power_action, uninstall_app,
};
use crate::device::wda::{
    TouchPoint, WdaEndpoint, WdaSession, WdaStreamEvent, decode_png_to_bgra,
    effective_logical_size, parse_wifi_host, probe_usb_wifi_ip, resolve_device_wifi_ip,
    run_mjpeg_stream,
};
use crate::device::wda_setup::{WdaInstallResult, download_sign_and_install_wda};
use crate::runtime::cancellation::TaskSlot;
use crate::types::{DeviceId, HostPath, ToastKind, ToastMessage};
use crate::ui::components::{Button, ButtonVariant};
use crate::ui::icon::{Icon, icon};
use crate::ui::text_input::{TextInput, TextInputEvent};

const LONG_PRESS_ARM_MS: u64 = 380;
const LONG_PRESS_RING_START_MS: u64 = 90;
const RIGHT_CLICK_HOLD_MS: u64 = 650;
const DRAG_SLOP_LOGICAL: f32 = 7.0;
const SCROLL_COALESCE_IDLE_MS: u64 = 25;
const SCROLL_COALESCE_MAX_WAIT_MS: u64 = 60;
const KEY_COALESCE_IDLE_MS: u64 = 40;
const KEY_COALESCE_MAX_WAIT_MS: u64 = 120;
const KEY_COALESCE_MAX_CHARS: usize = 64;
const DOUBLE_TAP_COALESCE_RADIUS: f32 = 16.0;
const RIPPLE_TAP_MS: u64 = 240;
const RIPPLE_HOLD_MS: u64 = 380;
const MAX_TRAIL_POINTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WdaTab {
    Screen,
    Apps,
}

impl WdaTab {
    fn id(self) -> &'static str {
        match self {
            Self::Screen => "screen",
            Self::Apps => "apps",
        }
    }

    fn from_id(id: &str) -> Self {
        if id.eq_ignore_ascii_case("apps") {
            Self::Apps
        } else {
            Self::Screen
        }
    }
}

#[derive(Debug, Clone)]
pub enum WdaViewEvent {
    Close,
    PickAndInstallIpa,
    Toast(ToastMessage),
}

enum WdaCmd {
    Tap(f32, f32),
    DoubleTap(f32, f32),
    LongPress {
        x: f32,
        y: f32,
        duration_ms: u64,
    },
    GesturePath {
        points: Vec<TouchPoint>,
        hold_before_move_ms: u64,
    },
    Scroll {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    EdgeBack,
    AppSwitcher,
    Home,
    Lock,
    Unlock,
    PressButton(&'static str),
    SendKeys(String),
    LaunchApp(String),
    TerminateApp(String),
}

struct ActiveTouch {
    started_at: Instant,
    origin_log: (f32, f32),
    current_win: Point<Pixels>,
    trail_win: Vec<Point<Pixels>>,
    trail_log: Vec<TouchPoint>,
    moved_past_slop: bool,
    hold_before_move_ms: Option<u64>,
}

struct TouchRipple {
    pos_win: Point<Pixels>,
    started_at: Instant,
    is_long_press: bool,
    duration: Duration,
}

#[derive(Clone)]
struct TouchOverlayState {
    fit: Bounds<Pixels>,
    hover_pos: Option<Point<Pixels>>,
    active_current_win: Option<Point<Pixels>>,
    trail_win: Vec<Point<Pixels>>,
    active_elapsed_ms: u64,
    moved_past_slop: bool,
    ripples: Vec<(Point<Pixels>, f32, bool)>,
    accent: Hsla,
}

struct ConnectMeta {
    control: Option<(f32, f32, WdaTransport)>,
    detected_wifi_ip: Option<String>,
    control_warning: Option<String>,
}

/// Docked right-hand real-iPhone control pane backed by WebDriverAgent (USB or direct Wi-Fi)
/// and optional AirPlay (`uxplay`) screen mirroring with live audio mute/routing.
pub struct WdaView {
    focus_handle: FocusHandle,
    tab: WdaTab,
    device_id: Option<DeviceId>,
    device_name: String,
    transport: WdaTransport,
    active_control_transport: Option<WdaTransport>,
    wifi_input: Entity<TextInput>,
    wda_port: u16,
    mjpeg_port: u16,
    connected: bool,
    control_ready: bool,
    connecting: bool,
    installing_wda: bool,
    stream_source: StreamSource,
    airplay_audio_mode: AirPlayAudioMode,
    airplay_mute_tx: Option<watch::Sender<bool>>,
    status: String,
    error: Option<String>,
    command_error: Option<String>,
    last_error_toast_at: Option<Instant>,
    pending_auto_connect: bool,
    logical_size: (f32, f32),
    fb_size: (u32, u32),
    current_image: Option<Arc<gpui::RenderImage>>,
    previous_image: Option<Arc<gpui::RenderImage>>,
    last_frame_bytes: Option<(Vec<u8>, bool)>,
    fit_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    hover_pos: Option<Point<Pixels>>,
    active_touch: Option<ActiveTouch>,
    ripples: Vec<TouchRipple>,
    cmd_tx: Option<flume::Sender<WdaCmd>>,
    session_cancel: Option<CancellationToken>,
    apps: Vec<InstalledApp>,
    apps_loading: bool,
    profile_count: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for WdaView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<WdaViewEvent> for WdaView {}

impl WdaView {
    pub fn new(device_id: Option<DeviceId>, device_name: String, cx: &mut Context<Self>) -> Self {
        let (
            transport,
            wifi_host,
            wda_port,
            mjpeg_port,
            airplay_audio_mode,
            stream_source,
            initial_tab,
            auto_connect,
        ) = {
            let cfg = &cx.global::<AppState>().config;
            (
                cfg.wda_transport,
                cfg.wda_wifi_host.clone().unwrap_or_default(),
                cfg.wda_port,
                cfg.wda_mjpeg_port,
                cfg.airplay_audio_mode,
                StreamSource::from_id(&cfg.session.wda_stream_source),
                WdaTab::from_id(&cfg.session.wda_tab),
                cfg.session.wda_auto_connect,
            )
        };
        let wifi_input = cx.new(|cx| {
            TextInput::new(
                "wda-wifi-host",
                wifi_host,
                "192.168.1.42 or iphone.local",
                cx,
            )
            .with_icon(Icon::Wifi)
            .monospace()
        });
        let sub = cx.subscribe(&wifi_input, |this, _, ev: &TextInputEvent, cx| match ev {
            TextInputEvent::Changed(val) => {
                cx.global_mut::<AppState>()
                    .set_wda_wifi_host(Some(val.clone()));
            }
            TextInputEvent::Submitted(val) => {
                cx.global_mut::<AppState>()
                    .set_wda_wifi_host(Some(val.clone()));
                if !this.connecting {
                    this.connect(cx);
                }
            }
        });

        let mut this = Self {
            focus_handle: cx.focus_handle(),
            tab: initial_tab,
            device_id,
            device_name,
            transport,
            active_control_transport: None,
            wifi_input,
            wda_port,
            mjpeg_port,
            connected: false,
            control_ready: false,
            connecting: false,
            installing_wda: false,
            stream_source,
            airplay_audio_mode,
            airplay_mute_tx: None,
            status: "Disconnected".to_owned(),
            error: None,
            command_error: None,
            last_error_toast_at: None,
            pending_auto_connect: auto_connect,
            logical_size: (393.0, 852.0),
            fb_size: (0, 0),
            current_image: None,
            previous_image: None,
            last_frame_bytes: None,
            fit_bounds: Rc::new(Cell::new(None)),
            hover_pos: None,
            active_touch: None,
            ripples: Vec::new(),
            cmd_tx: None,
            session_cancel: None,
            apps: Vec::new(),
            apps_loading: false,
            profile_count: None,
            _subscriptions: vec![sub],
        };
        if this.device_id.is_some() || this.transport == WdaTransport::Wifi {
            this.status = "Ready to connect".to_owned();
        }
        if this.transport == WdaTransport::Wifi {
            this.autofill_wifi_ip_if_empty(cx);
        }
        this
    }

    pub fn set_device(
        &mut self,
        device_id: Option<DeviceId>,
        device_name: String,
        cx: &mut Context<Self>,
    ) {
        if self.device_id == device_id {
            return;
        }
        let keep_active_session =
            (self.transport == WdaTransport::Wifi || self.stream_source == StreamSource::AirPlay)
                && (self.connected || self.connecting);
        if !keep_active_session {
            self.disconnect_internal(cx);
        }
        self.device_id = device_id;
        self.device_name = device_name;
        self.apps.clear();
        self.profile_count = None;
        if !keep_active_session {
            self.status = if self.device_id.is_some() || self.transport == WdaTransport::Wifi {
                "Ready to connect".to_owned()
            } else {
                "No device".to_owned()
            };
        }
        if self.transport == WdaTransport::Wifi {
            self.autofill_wifi_ip_if_empty(cx);
        }
        if self.pending_auto_connect && self.device_id.is_some() && !self.connected && !self.connecting {
            self.pending_auto_connect = false;
            self.connect(cx);
            return;
        }
        if self.tab == WdaTab::Apps && self.device_id.is_some() && self.apps.is_empty() {
            self.refresh_apps(cx);
        }
        cx.notify();
    }

    /// Reconnects automatically on startup if the last session was connected and its
    /// endpoint is already available (USB connects once `set_device` receives the phone).
    pub fn maybe_auto_connect(&mut self, cx: &mut Context<Self>) {
        if !self.pending_auto_connect || self.connected || self.connecting {
            return;
        }
        let wifi_ready = self.transport == WdaTransport::Wifi
            && !self.wifi_input.read(cx).value().trim().is_empty();
        let can_connect_now = self.device_id.is_some()
            || wifi_ready
            || self.stream_source == StreamSource::AirPlay;
        if can_connect_now {
            self.pending_auto_connect = false;
            self.connect(cx);
        }
    }

    pub fn set_transport(&mut self, transport: WdaTransport, cx: &mut Context<Self>) {
        if self.transport == transport {
            return;
        }
        let was_active = self.connected || self.connecting;
        self.transport = transport;
        self.error = None;
        cx.global_mut::<AppState>().set_wda_transport(transport);
        if transport == WdaTransport::Wifi {
            self.autofill_wifi_ip_if_empty(cx);
        }
        if was_active {
            self.disconnect_internal(cx);
            if transport == WdaTransport::Usb && self.device_id.is_some() {
                self.connect(cx);
            }
        } else {
            self.status = if self.device_id.is_some() || transport == WdaTransport::Wifi {
                "Ready to connect".to_owned()
            } else {
                "No device".to_owned()
            };
            cx.notify();
        }
    }

    fn autofill_wifi_ip_if_empty(&self, cx: &mut Context<Self>) {
        if !self.wifi_input.read(cx).value().trim().is_empty() {
            return;
        }
        let Some(udid) = self.device_id.clone() else {
            return;
        };
        let wda_port = self.wda_port;
        let (tx, rx) = flume::bounded::<Option<String>>(1);
        GlobalTokio::spawn_detached(cx, async move {
            let ip = match resolve_device_wifi_ip(&udid).await {
                Some(ip) => Some(ip),
                None => probe_usb_wifi_ip(&udid, wda_port).await,
            };
            let _ = tx.send_async(ip).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Some(ip)) = rx.recv_async().await {
                let _ = this.update(cx, |view, cx| {
                    if view.wifi_input.read(cx).value().trim().is_empty() {
                        view.wifi_input
                            .update(cx, |inp, cx| inp.set_value(ip.clone(), cx));
                        cx.global_mut::<AppState>().set_wda_wifi_host(Some(ip));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn set_stream_source(&mut self, source: StreamSource, cx: &mut Context<Self>) {
        if self.stream_source == source {
            return;
        }
        let was_active = self.connected || self.connecting;
        self.stream_source = source;
        cx.global_mut::<AppState>()
            .update_session(|s| s.wda_stream_source = source.id().to_owned());
        self.error = None;
        self.current_image = None;
        self.last_frame_bytes = None;
        if was_active {
            self.disconnect_internal(cx);
            self.connect(cx);
        } else {
            cx.notify();
        }
    }

    /// Changes AirPlay audio routing. Switching `IDE` <-> `Mute` updates the live
    /// PulseAudio/PipeWire stream immediately with zero reconnect or video interruption.
    pub fn set_airplay_audio_mode(&mut self, mode: AirPlayAudioMode, cx: &mut Context<Self>) {
        let prev = self.airplay_audio_mode;
        if prev == mode {
            return;
        }
        self.airplay_audio_mode = mode;
        cx.global_mut::<AppState>().set_airplay_audio_mode(mode);

        let airplay_live =
            (self.connected || self.connecting) && self.stream_source == StreamSource::AirPlay;
        if !airplay_live {
            cx.notify();
            return;
        }

        let live_mute_flip = prev != AirPlayAudioMode::Iphone && mode != AirPlayAudioMode::Iphone;
        if live_mute_flip && let Some(ref tx) = self.airplay_mute_tx {
            let muted = mode == AirPlayAudioMode::Mute;
            let _ = tx.send(muted);
            cx.emit(WdaViewEvent::Toast(ToastMessage {
                id: 0,
                kind: ToastKind::Info,
                title: if muted {
                    "AirPlay audio muted"
                } else {
                    "AirPlay audio unmuted"
                }
                .to_owned(),
                detail: None,
            }));
            cx.notify();
            return;
        }

        if mode == AirPlayAudioMode::Iphone {
            cx.emit(WdaViewEvent::Toast(ToastMessage {
                id: 0,
                kind: ToastKind::Info,
                title: "Audio switched to video-only".to_owned(),
                detail: Some(
                    "If iOS still routes audio to AirPlay, pick iPhone in Control Center -> AirPlay."
                        .to_owned(),
                ),
            }));
        }
        self.disconnect_internal(cx);
        self.connect(cx);
    }

    fn resolve_wda_endpoint(&self, cx: &App) -> Result<(WdaEndpoint, u16, u16), String> {
        let cfg = &cx.global::<AppState>().config;
        let wda_port = cfg.wda_port;
        let mjpeg_port = cfg.wda_mjpeg_port;
        match self.transport {
            WdaTransport::Usb => {
                let udid = self
                    .device_id
                    .clone()
                    .ok_or_else(|| "Connect an iPhone via USB first, or switch to Wi-Fi.".to_owned())?;
                Ok((WdaEndpoint::Usb(udid), wda_port, mjpeg_port))
            }
            WdaTransport::Wifi => {
                let raw = self.wifi_input.read(cx).value().trim().to_owned();
                let (host, parsed_port) =
                    parse_wifi_host(&raw, wda_port).map_err(|e| e.to_string())?;
                Ok((
                    WdaEndpoint::Wifi {
                        host,
                        udid: self.device_id.clone(),
                    },
                    parsed_port,
                    mjpeg_port,
                ))
            }
        }
    }

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        let source = self.stream_source;
        let audio_mode = self.airplay_audio_mode;
        if source == StreamSource::AirPlay && !is_uxplay_available() {
            self.error = Some(
                "uxplay is not installed. Install uxplay and GStreamer plugins first.".to_owned(),
            );
            cx.notify();
            return;
        }

        let endpoint_res = self.resolve_wda_endpoint(cx);
        let fallback_usb = self
            .device_id
            .clone()
            .map(|u| (WdaEndpoint::Usb(u), self.wda_port));
        let fallback_wifi = {
            let raw = cx
                .global::<AppState>()
                .config
                .wda_wifi_host
                .clone()
                .unwrap_or_default();
            parse_wifi_host(&raw, self.wda_port).ok().map(|(host, port)| {
                (
                    WdaEndpoint::Wifi {
                        host,
                        udid: self.device_id.clone(),
                    },
                    port,
                )
            })
        };
        let endpoint_pair = match (source, endpoint_res) {
            (StreamSource::Wda, Err(err)) => {
                self.error = Some(err);
                cx.notify();
                return;
            }
            (_, Ok(pair)) => Some(pair),
            (StreamSource::AirPlay, Err(_)) => None,
        };
        let primary_transport = self.transport;

        self.disconnect_internal(cx);
        self.pending_auto_connect = false;
        let (_, cancel) = cx
            .global::<AppState>()
            .cancellations
            .replace_slot(TaskSlot::WdaStream);
        self.session_cancel = Some(cancel.clone());
        self.connecting = true;
        self.error = None;
        self.command_error = None;
        self.status = match source {
            StreamSource::Wda => match self.transport {
                WdaTransport::Usb => "Connecting WDA (USB)...".to_owned(),
                WdaTransport::Wifi => "Connecting WDA (Wi-Fi)...".to_owned(),
            },
            StreamSource::AirPlay => "Waiting for AirPlay \"KyoIDE\"...".to_owned(),
        };
        cx.notify();

        let (cmd_tx, cmd_rx) = flume::bounded::<WdaCmd>(128);
        let (ev_tx, ev_rx) = flume::bounded::<WdaStreamEvent>(4);
        let (ctrl_tx, ctrl_rx) = flume::bounded::<Result<(), String>>(8);
        let (meta_tx, meta_rx) = flume::bounded::<Result<ConnectMeta, String>>(1);
        let (mute_tx, mute_rx) = watch::channel(audio_mode == AirPlayAudioMode::Mute);
        self.cmd_tx = Some(cmd_tx);
        self.airplay_mute_tx = Some(mute_tx);

        GlobalTokio::spawn_detached(cx, async move {
            if source == StreamSource::AirPlay {
                let ap_tx = ev_tx.clone();
                let ap_cancel = cancel.clone();
                let airplay_handle = tokio::spawn(async move {
                    if let Err(err) = run_airplay_receiver(
                        "KyoIDE",
                        DEFAULT_AIRPLAY_PORT,
                        audio_mode,
                        mute_rx,
                        ap_tx.clone(),
                        ap_cancel,
                    )
                    .await
                    {
                        let _ = ap_tx.try_send(WdaStreamEvent::Error(err.to_string()));
                    }
                    let _ = ap_tx.try_send(WdaStreamEvent::Stopped);
                });

                // Try preferred WDA endpoint in control-only mode; fall back symmetrically
                // between Wi-Fi and USB so AirPlay stays interactive whenever either works.
                let mut used_transport = primary_transport;
                let mut warning: Option<String> = None;
                let mut session_opt: Option<WdaSession> = None;
                if let Some((ep, wda_port, _)) = endpoint_pair {
                    match WdaSession::connect(ep, wda_port, None).await {
                        Ok(s) => session_opt = Some(s),
                        Err(err) => warning = Some(err.to_string()),
                    }
                }
                if session_opt.is_none()
                    && primary_transport == WdaTransport::Wifi
                    && let Some((usb_ep, usb_port)) = fallback_usb
                {
                    match WdaSession::connect(usb_ep, usb_port, None).await {
                        Ok(s) => {
                            used_transport = WdaTransport::Usb;
                            warning = None;
                            session_opt = Some(s);
                        }
                        Err(err) => {
                            warning = Some(err.to_string());
                        }
                    }
                } else if session_opt.is_none()
                    && primary_transport == WdaTransport::Usb
                    && let Some((wifi_ep, wifi_port)) = fallback_wifi
                {
                    match WdaSession::connect(wifi_ep, wifi_port, None).await {
                        Ok(s) => {
                            used_transport = WdaTransport::Wifi;
                            warning = None;
                            session_opt = Some(s);
                        }
                        Err(err) => {
                            warning = Some(err.to_string());
                        }
                    }
                }

                let meta = ConnectMeta {
                    control: session_opt
                        .as_ref()
                        .map(|s| (s.logical_size.0, s.logical_size.1, used_transport)),
                    detected_wifi_ip: session_opt
                        .as_ref()
                        .and_then(|s| s.detected_wifi_ip.clone()),
                    control_warning: if session_opt.is_none() {
                        warning.or_else(|| {
                            Some("No WDA endpoint configured (set Wi-Fi IP or connect USB).".to_owned())
                        })
                    } else {
                        None
                    },
                };
                let _ = meta_tx.send_async(Ok(meta)).await;

                if let Some(session) = session_opt {
                    let shared = Arc::new(Mutex::new(session));
                    run_command_loop(&shared, &cmd_rx, &ctrl_tx, &cancel).await;
                    shared.lock().await.close().await;
                } else {
                    cancel.cancelled().await;
                }
                let _ = airplay_handle.await;
                return;
            }

            let Some((endpoint, wda_port, mjpeg_port)) = endpoint_pair else {
                let _ = meta_tx.send_async(Err("Missing WDA endpoint.".to_owned())).await;
                return;
            };
            let session = match WdaSession::connect(endpoint, wda_port, Some(mjpeg_port)).await {
                Ok(s) => s,
                Err(e) => {
                    let _ = meta_tx.send_async(Err(e.to_string())).await;
                    return;
                }
            };
            let logical = session.logical_size;
            let detected_wifi_ip = session.detected_wifi_ip.clone();
            let mjpeg_ep = session.mjpeg_endpoint();
            let shot_target = session.screenshot_target();
            let _ = meta_tx
                .send_async(Ok(ConnectMeta {
                    control: Some((logical.0, logical.1, primary_transport)),
                    detected_wifi_ip,
                    control_warning: None,
                }))
                .await;

            let shared = Arc::new(Mutex::new(session));
            let mjpeg_saw_frame = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mjpeg_unavailable = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mjpeg_handle = mjpeg_ep.map(|(m_host, m_port)| {
                let stream_cancel = cancel.clone();
                let stream_ev_tx = ev_tx.clone();
                let saw_flag = Arc::clone(&mjpeg_saw_frame);
                let unavail_flag = Arc::clone(&mjpeg_unavailable);
                tokio::spawn(async move {
                    let (inner_tx, inner_rx) = flume::bounded::<WdaStreamEvent>(2);
                    let reader = tokio::spawn(async move {
                        run_mjpeg_stream(&m_host, m_port, inner_tx, stream_cancel).await;
                    });
                    while let Ok(ev) = inner_rx.recv_async().await {
                        match &ev {
                            WdaStreamEvent::Frame { .. } => {
                                saw_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                            WdaStreamEvent::MjpegUnavailable(_) => {
                                unavail_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                            _ => {}
                        }
                        let _ = stream_ev_tx.try_send(ev);
                    }
                    let _ = reader.await;
                })
            });

            // Fallback screenshot poller stays completely idle once MJPEG has delivered frames
            // so static screens never trigger `GET /screenshot` bursts that block touch input.
            let poll_cancel = cancel.clone();
            let poll_ev_tx = ev_tx.clone();
            let poll_saw = Arc::clone(&mjpeg_saw_frame);
            let poll_unavail = Arc::clone(&mjpeg_unavailable);
            let poll_handle = tokio::spawn(async move {
                tokio::select! {
                    _ = poll_cancel.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                }
                let mut last_png = Vec::new();
                while !poll_cancel.is_cancelled() {
                    let need_fallback = poll_unavail.load(std::sync::atomic::Ordering::Relaxed)
                        || !poll_saw.load(std::sync::atomic::Ordering::Relaxed);
                    if need_fallback
                        && let Ok(png) = WdaSession::screenshot_png_at(&shot_target).await
                        && png != last_png
                    {
                        let copy = png.clone();
                        if let Ok(Ok((w, h, bgra))) =
                            tokio::task::spawn_blocking(move || decode_png_to_bgra(&copy)).await
                        {
                            last_png = png.clone();
                            let _ = poll_ev_tx.try_send(WdaStreamEvent::Frame {
                                width: w,
                                height: h,
                                png_or_jpeg: png,
                                is_png: true,
                                bgra,
                            });
                        }
                    }
                    tokio::select! {
                        _ = poll_cancel.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_millis(750)) => {}
                    }
                }
            });

            run_command_loop(&shared, &cmd_rx, &ctrl_tx, &cancel).await;

            if let Some(h) = mjpeg_handle {
                h.abort();
            }
            poll_handle.abort();
            shared.lock().await.close().await;
            let _ = ev_tx.try_send(WdaStreamEvent::Stopped);
        });

        cx.spawn(async move |this, cx| {
            if let Ok(meta) = meta_rx.recv_async().await {
                let ok = this.update(cx, |view, cx| {
                    view.connecting = false;
                    match meta {
                        Ok(info) => {
                            cx.global_mut::<AppState>()
                                .update_session(|s| s.wda_auto_connect = true);
                            if let Some(ip) = info.detected_wifi_ip
                                && view.wifi_input.read(cx).value().trim().is_empty()
                            {
                                view.wifi_input
                                    .update(cx, |inp, cx| inp.set_value(ip.clone(), cx));
                                cx.global_mut::<AppState>().set_wda_wifi_host(Some(ip));
                            }
                            if let Some((lw, lh, used_transport)) = info.control {
                                view.connected = true;
                                view.control_ready = true;
                                view.active_control_transport = Some(used_transport);
                                view.logical_size = (lw, lh);
                                view.status = if view.stream_source == StreamSource::AirPlay {
                                    "Mirror to \"KyoIDE\"".to_owned()
                                } else {
                                    format!("Live ({}×{})", lw as i32, lh as i32)
                                };
                            } else {
                                view.connected = true;
                                view.control_ready = false;
                                view.active_control_transport = None;
                                view.status = "Mirror to \"KyoIDE\" (video only)".to_owned();
                                if let Some(warn) = info.control_warning {
                                    cx.emit(WdaViewEvent::Toast(ToastMessage {
                                        id: 0,
                                        kind: ToastKind::Warning,
                                        title: "AirPlay video only (WDA offline)".to_owned(),
                                        detail: Some(warn),
                                    }));
                                }
                            }
                        }
                        Err(err) => {
                            view.connected = false;
                            view.control_ready = false;
                            view.active_control_transport = None;
                            view.status = "Failed".to_owned();
                            view.error = Some(err);
                        }
                    }
                    cx.notify();
                });
                if ok.is_err() {
                    return;
                }
            }
            let ctrl_this = this.clone();
            let ctrl_task = cx.spawn(async move |cx| {
                while let Ok(res) = ctrl_rx.recv_async().await {
                    let alive = ctrl_this.update(cx, |view, cx| match res {
                        Ok(()) => {
                            if view.command_error.take().is_some() {
                                cx.notify();
                            }
                        }
                        Err(msg) => {
                            view.command_error = Some(msg.clone());
                            view.status = format!("Error: {msg}");
                            let should_toast = view
                                .last_error_toast_at
                                .is_none_or(|t| t.elapsed() >= Duration::from_secs(4));
                            if should_toast {
                                view.last_error_toast_at = Some(Instant::now());
                                cx.emit(WdaViewEvent::Toast(ToastMessage {
                                    id: 0,
                                    kind: ToastKind::Warning,
                                    title: "WDA command failed".to_owned(),
                                    detail: Some(msg),
                                }));
                            }
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            });
            ctrl_task.detach();

            while let Ok(first_ev) = ev_rx.recv_async().await {
                // Drain queued frames so GPUI only uploads & renders the freshest framebuffer
                // while preserving every non-Frame control/error event in order.
                let mut latest_frame: Option<WdaStreamEvent> = None;
                let mut non_frames: Vec<WdaStreamEvent> = Vec::new();
                let mut push_ev = |ev: WdaStreamEvent| {
                    if matches!(ev, WdaStreamEvent::Frame { .. }) {
                        latest_frame = Some(ev);
                    } else {
                        non_frames.push(ev);
                    }
                };
                push_ev(first_ev);
                while let Ok(more) = ev_rx.try_recv() {
                    push_ev(more);
                }

                let mut batch: Vec<WdaStreamEvent> = Vec::with_capacity(non_frames.len() + 1);
                if let Some(frame) = latest_frame {
                    batch.push(frame);
                }
                batch.extend(non_frames);

                let alive = this.update(cx, |view, cx| {
                    for ev in batch {
                        match ev {
                            WdaStreamEvent::Frame {
                                width,
                                height,
                                png_or_jpeg,
                                is_png,
                                bgra,
                            } => {
                                if let Some(buf) = RgbaImage::from_raw(width, height, bgra) {
                                    let img =
                                        Arc::new(gpui::RenderImage::new(smallvec![Frame::new(buf)]));
                                    if let Some(old) = view.current_image.replace(img) {
                                        view.previous_image = Some(old);
                                    }
                                    view.fb_size = (width, height);
                                    if !png_or_jpeg.is_empty() {
                                        view.last_frame_bytes = Some((png_or_jpeg, is_png));
                                    }
                                    view.connected = true;
                                    view.error = None;
                                    if view.command_error.is_none() {
                                        view.status = format!("{width}×{height}");
                                    }
                                }
                            }
                            WdaStreamEvent::MjpegUnavailable(_) => {
                                if view.current_image.is_none() {
                                    view.status = "PNG fallback".to_owned();
                                }
                            }
                            WdaStreamEvent::Error(msg) => {
                                view.command_error = Some(msg.clone());
                                if !view.connected {
                                    view.error = Some(msg.clone());
                                } else {
                                    view.status = format!("Error: {msg}");
                                    let should_toast = view
                                        .last_error_toast_at
                                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(4));
                                    if should_toast {
                                        view.last_error_toast_at = Some(Instant::now());
                                        cx.emit(WdaViewEvent::Toast(ToastMessage {
                                            id: 0,
                                            kind: ToastKind::Warning,
                                            title: "WDA command failed".to_owned(),
                                            detail: Some(msg),
                                        }));
                                    }
                                }
                            }
                            WdaStreamEvent::Stopped => {
                                view.connected = false;
                                view.control_ready = false;
                                view.active_control_transport = None;
                                view.connecting = false;
                                view.airplay_mute_tx = None;
                                view.command_error = None;
                                if view.error.is_none() {
                                    view.status = "Disconnected".to_owned();
                                }
                            }
                        }
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn install_wda_from_github(&mut self, cx: &mut Context<Self>) {
        if self.installing_wda {
            return;
        }
        let Some(udid) = self.device_id.clone() else {
            cx.emit(WdaViewEvent::Toast(ToastMessage {
                id: 0,
                kind: ToastKind::Warning,
                title: "Connect an iPhone first".to_owned(),
                detail: None,
            }));
            return;
        };
        let (identity, profile, backend, signer, secrets, devices, cancel) = {
            let state = cx.global::<AppState>();
            let id = state.config.selected_identity().cloned();
            let prof = state.config.selected_profile().cloned();
            let (Some(id), Some(prof)) = (id, prof) else {
                cx.emit(WdaViewEvent::Toast(ToastMessage {
                    id: 0,
                    kind: ToastKind::Warning,
                    title: "Configure Signing first".to_owned(),
                    detail: Some(
                        "Add a .p12 certificate and .mobileprovision profile in Signing."
                            .to_owned(),
                    ),
                }));
                return;
            };
            (
                id,
                prof,
                state.config.signing_backend,
                Arc::clone(&state.signing_engine),
                Arc::clone(&state.secret_store),
                Arc::clone(&state.device_manager),
                state.cancellations.replace_slot(TaskSlot::WdaStream).1,
            )
        };

        self.installing_wda = true;
        self.error = None;
        self.status = "Fetching latest WDA...".to_owned();
        cx.notify();

        enum Ev {
            Status(String),
            Done(Result<WdaInstallResult, String>),
        }
        let (ev_tx, ev_rx) = flume::bounded::<Ev>(16);
        let (status_tx, status_rx) = flume::bounded::<String>(16);
        let fwd_tx = ev_tx.clone();
        GlobalTokio::spawn_detached(cx, async move {
            while let Ok(s) = status_rx.recv_async().await {
                let _ = fwd_tx.try_send(Ev::Status(s));
            }
        });
        GlobalTokio::spawn_detached(cx, async move {
            let res = download_sign_and_install_wda(
                udid,
                identity,
                profile,
                backend,
                signer,
                secrets,
                devices,
                status_tx,
                cancel,
            )
            .await
            .map_err(|e| e.to_string());
            let _ = ev_tx.send_async(Ev::Done(res)).await;
        });

        cx.spawn(async move |this, cx| {
            while let Ok(ev) = ev_rx.recv_async().await {
                let alive = this.update(cx, |v, cx| match ev {
                    Ev::Status(s) => {
                        v.status = s;
                        cx.notify();
                    }
                    Ev::Done(Ok(info)) => {
                        v.installing_wda = false;
                        v.error = None;
                        v.status = format!("Installed {} ({})", info.tag, info.backend.label());
                        cx.emit(WdaViewEvent::Toast(ToastMessage {
                            id: 0,
                            kind: ToastKind::Success,
                            title: format!("Installed WDA {}", info.tag),
                            detail: Some(format!(
                                "Signed with {} as {} — launch WDA runner on iPhone, then click Connect.",
                                info.backend.label(),
                                info.bundle_id
                            )),
                        }));
                        cx.notify();
                    }
                    Ev::Done(Err(err)) => {
                        v.installing_wda = false;
                        v.status = "Install failed".to_owned();
                        v.error = Some(err.clone());
                        cx.emit(WdaViewEvent::Toast(ToastMessage {
                            id: 0,
                            kind: ToastKind::Error,
                            title: "WDA install failed".to_owned(),
                            detail: Some(err),
                        }));
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.pending_auto_connect = false;
        cx.global_mut::<AppState>()
            .update_session(|s| s.wda_auto_connect = false);
        self.disconnect_internal(cx);
    }

    fn disconnect_internal(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.session_cancel.take() {
            cancel.cancel();
        }
        self.cmd_tx = None;
        self.airplay_mute_tx = None;
        self.connected = false;
        self.control_ready = false;
        self.active_control_transport = None;
        self.connecting = false;
        self.command_error = None;
        self.active_touch = None;
        self.hover_pos = None;
        self.status = "Disconnected".to_owned();
        cx.notify();
    }

    pub fn refresh_apps(&mut self, cx: &mut Context<Self>) {
        let Some(udid) = self.device_id.clone() else {
            self.error = Some("Connect an iPhone first.".to_owned());
            cx.notify();
            return;
        };
        self.apps_loading = true;
        self.error = None;
        cx.notify();

        let (tx, rx) = flume::bounded::<(Result<Vec<InstalledApp>, String>, Option<usize>)>(1);
        GlobalTokio::spawn_detached(cx, async move {
            let cancel = CancellationToken::new();
            let apps = list_installed_apps(&udid, cancel.clone())
                .await
                .map_err(|e| e.to_string());
            let profiles = list_provisioning_profiles_count(&udid, cancel).await.ok();
            let _ = tx.send_async((apps, profiles)).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok((apps_res, profs)) = rx.recv_async().await {
                let _ = this.update(cx, |view, cx| {
                    view.apps_loading = false;
                    view.profile_count = profs;
                    match apps_res {
                        Ok(list) => view.apps = list,
                        Err(err) => view.error = Some(err),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn launch_bundle(&mut self, bundle_id: String, cx: &mut Context<Self>) {
        if let Some(ref tx) = self.cmd_tx
            && self.control_ready
        {
            let _ = tx.try_send(WdaCmd::LaunchApp(bundle_id.clone()));
            cx.emit(WdaViewEvent::Toast(ToastMessage {
                id: 0,
                kind: ToastKind::Info,
                title: format!("Launching {bundle_id}"),
                detail: Some("via WDA".to_owned()),
            }));
            return;
        }
        let Some(udid) = self.device_id.clone() else {
            return;
        };
        let devices = Arc::clone(&cx.global::<AppState>().device_manager);
        let (tx, rx) = flume::bounded::<Result<Option<u32>, String>>(1);
        GlobalTokio::spawn_detached(cx, async move {
            let res = devices
                .launch_app(&udid, &bundle_id, &[], CancellationToken::new())
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send_async(res).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(res) = rx.recv_async().await {
                let _ = this.update(cx, |_, cx| {
                    let toast = match res {
                        Ok(pid) => ToastMessage {
                            id: 0,
                            kind: ToastKind::Success,
                            title: "App launched".to_owned(),
                            detail: pid.map(|p| format!("pid {p}")),
                        },
                        Err(err) => ToastMessage {
                            id: 0,
                            kind: ToastKind::Error,
                            title: "Launch failed".to_owned(),
                            detail: Some(err),
                        },
                    };
                    cx.emit(WdaViewEvent::Toast(toast));
                });
            }
        })
        .detach();
    }

    fn uninstall_bundle(&mut self, bundle_id: String, cx: &mut Context<Self>) {
        let Some(udid) = self.device_id.clone() else {
            return;
        };
        let (tx, rx) = flume::bounded::<Result<(), String>>(1);
        let bid = bundle_id.clone();
        GlobalTokio::spawn_detached(cx, async move {
            let res = uninstall_app(&udid, &bid, CancellationToken::new())
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send_async(res).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(res) = rx.recv_async().await {
                let _ = this.update(cx, |view, cx| {
                    match res {
                        Ok(()) => {
                            view.apps.retain(|a| a.bundle_id != bundle_id);
                            cx.emit(WdaViewEvent::Toast(ToastMessage {
                                id: 0,
                                kind: ToastKind::Success,
                                title: format!("Uninstalled {bundle_id}"),
                                detail: None,
                            }));
                        }
                        Err(err) => {
                            cx.emit(WdaViewEvent::Toast(ToastMessage {
                                id: 0,
                                kind: ToastKind::Error,
                                title: "Uninstall failed".to_owned(),
                                detail: Some(err),
                            }));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn power(&mut self, action: DevicePowerAction, cx: &mut Context<Self>) {
        let Some(udid) = self.device_id.clone() else {
            return;
        };
        let label = match action {
            DevicePowerAction::Restart => "Restart",
            DevicePowerAction::Shutdown => "Shutdown",
            DevicePowerAction::Sleep => "Sleep",
        };
        let (tx, rx) = flume::bounded::<Result<(), String>>(1);
        GlobalTokio::spawn_detached(cx, async move {
            let res = send_power_action(&udid, action, CancellationToken::new())
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send_async(res).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(res) = rx.recv_async().await {
                let _ = this.update(cx, |_, cx| {
                    let toast = match res {
                        Ok(()) => ToastMessage {
                            id: 0,
                            kind: ToastKind::Success,
                            title: format!("{label} sent"),
                            detail: None,
                        },
                        Err(err) => ToastMessage {
                            id: 0,
                            kind: ToastKind::Error,
                            title: format!("{label} failed"),
                            detail: Some(err),
                        },
                    };
                    cx.emit(WdaViewEvent::Toast(toast));
                });
            }
        })
        .detach();
    }

    fn save_screenshot(&mut self, cx: &mut Context<Self>) {
        let Some((bytes, is_png)) = self.last_frame_bytes.clone() else {
            return;
        };
        let ext = if is_png { "png" } else { "jpg" };
        let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let dir = directories::UserDirs::new()
            .and_then(|u| u.picture_dir().map(|p| HostPath(p.to_path_buf())))
            .or_else(|| directories::UserDirs::new().map(|u| HostPath(u.home_dir().to_path_buf())))
            .unwrap_or_else(|| HostPath(std::path::PathBuf::from(".")));
        let dest = dir.join(format!("KyoIDE-iphone-{ts}.{ext}"));
        let (tx, rx) = flume::bounded::<Result<HostPath, String>>(1);
        GlobalTokio::spawn_detached(cx, async move {
            let res = tokio::task::spawn_blocking(move || {
                if let Some(parent) = dest.as_path().parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::write(dest.as_path(), &bytes).map_err(|e| e.to_string())?;
                Ok::<_, String>(dest)
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
            let _ = tx.send_async(res).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(res) = rx.recv_async().await {
                let _ = this.update(cx, |_, cx| {
                    let toast = match res {
                        Ok(p) => ToastMessage {
                            id: 0,
                            kind: ToastKind::Success,
                            title: "iPhone screenshot saved".to_owned(),
                            detail: Some(p.to_lossy_string()),
                        },
                        Err(e) => ToastMessage {
                            id: 0,
                            kind: ToastKind::Error,
                            title: "Screenshot failed".to_owned(),
                            detail: Some(e),
                        },
                    };
                    cx.emit(WdaViewEvent::Toast(toast));
                });
            }
        })
        .detach();
    }

    fn send(&self, cmd: WdaCmd) {
        if let Some(ref tx) = self.cmd_tx {
            let _ = tx.try_send(cmd);
        }
    }

    fn current_logical(&self) -> (f32, f32) {
        effective_logical_size(self.logical_size, self.fb_size)
    }

    fn map_to_logical_clamped(&self, pos: Point<Pixels>) -> Option<(f32, f32)> {
        let fit = self.fit_bounds.get()?;
        let w = f32::from(fit.size.width);
        let h = f32::from(fit.size.height);
        if w <= 1.0 || h <= 1.0 {
            return None;
        }
        let rx = ((f32::from(pos.x) - f32::from(fit.origin.x)) / w).clamp(0.0, 1.0);
        let ry = ((f32::from(pos.y) - f32::from(fit.origin.y)) / h).clamp(0.0, 1.0);
        let (lw, lh) = self.current_logical();
        Some((rx * lw, ry * lh))
    }

    fn clamp_to_fit(&self, pos: Point<Pixels>) -> Option<Point<Pixels>> {
        let fit = self.fit_bounds.get()?;
        let min_x = f32::from(fit.origin.x);
        let max_x = min_x + f32::from(fit.size.width);
        let min_y = f32::from(fit.origin.y);
        let max_y = min_y + f32::from(fit.size.height);
        Some(point(
            px(f32::from(pos.x).clamp(min_x, max_x)),
            px(f32::from(pos.y).clamp(min_y, max_y)),
        ))
    }

    fn is_inside_fit(&self, pos: Point<Pixels>) -> bool {
        self.fit_bounds.get().is_some_and(|fit| fit.contains(&pos))
    }

    fn push_ripple(&mut self, pos_win: Point<Pixels>, is_long_press: bool) {
        self.ripples.push(TouchRipple {
            pos_win,
            started_at: Instant::now(),
            is_long_press,
            duration: Duration::from_millis(if is_long_press {
                RIPPLE_HOLD_MS
            } else {
                RIPPLE_TAP_MS
            }),
        });
        if self.ripples.len() > 6 {
            self.ripples.remove(0);
        }
    }

    fn handle_left_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if !self.control_ready || !self.is_inside_fit(ev.position) {
            return;
        }
        let Some(origin_log) = self.map_to_logical_clamped(ev.position) else {
            return;
        };
        let pos = ev.position;
        self.hover_pos = Some(pos);
        self.active_touch = Some(ActiveTouch {
            started_at: Instant::now(),
            origin_log,
            current_win: pos,
            trail_win: vec![pos],
            trail_log: vec![TouchPoint {
                x: origin_log.0,
                y: origin_log.1,
                t_ms: 0,
            }],
            moved_past_slop: false,
            hold_before_move_ms: None,
        });
        cx.notify();
    }

    fn handle_right_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if !self.control_ready || !self.is_inside_fit(ev.position) {
            return;
        }
        if let Some((x, y)) = self.map_to_logical_clamped(ev.position) {
            self.push_ripple(ev.position, true);
            self.send(WdaCmd::LongPress {
                x,
                y,
                duration_ms: RIGHT_CLICK_HOLD_MS,
            });
            self.status = "Long press".to_owned();
            cx.notify();
        }
    }

    fn handle_middle_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if !self.control_ready || !self.is_inside_fit(ev.position) {
            return;
        }
        self.send(WdaCmd::Home);
        self.status = "Home".to_owned();
        cx.notify();
    }

    fn handle_window_mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !self.control_ready {
            if self.hover_pos.take().is_some() {
                cx.notify();
            }
            return;
        }
        if self.active_touch.is_some() {
            let clamped_opt = self.clamp_to_fit(ev.position);
            let log_pos = self.map_to_logical_clamped(ev.position);
            if let Some(ref mut touch) = self.active_touch {
                if let Some(clamped) = clamped_opt {
                    touch.current_win = clamped;
                    if let Some(last) = touch.trail_win.last().copied() {
                        let dist_px = (f32::from(clamped.x) - f32::from(last.x))
                            .hypot(f32::from(clamped.y) - f32::from(last.y));
                        if dist_px >= 2.5 && touch.trail_win.len() < MAX_TRAIL_POINTS {
                            touch.trail_win.push(clamped);
                        }
                    }
                }
                if let Some((lx, ly)) = log_pos {
                    let elapsed = touch.started_at.elapsed().as_millis() as u64;
                    let dist_log = (lx - touch.origin_log.0).hypot(ly - touch.origin_log.1);
                    if !touch.moved_past_slop && dist_log >= DRAG_SLOP_LOGICAL {
                        touch.moved_past_slop = true;
                        touch.hold_before_move_ms = Some(elapsed);
                    }
                    let should_push = touch.trail_log.last().is_none_or(|prev| {
                        elapsed.saturating_sub(prev.t_ms) >= 12
                            || (lx - prev.x).hypot(ly - prev.y) >= 3.0
                    });
                    if should_push && touch.trail_log.len() < MAX_TRAIL_POINTS {
                        touch.trail_log.push(TouchPoint {
                            x: lx,
                            y: ly,
                            t_ms: elapsed,
                        });
                    }
                }
            }
            cx.notify();
            return;
        }

        let inside = self.is_inside_fit(ev.position);
        let next_hover = inside.then_some(ev.position);
        if self.hover_pos != next_hover {
            self.hover_pos = next_hover;
            cx.notify();
        }
    }

    fn handle_window_mouse_up(&mut self, ev: &MouseUpEvent, cx: &mut Context<Self>) {
        if ev.button != MouseButton::Left {
            return;
        }
        let Some(mut touch) = self.active_touch.take() else {
            return;
        };
        let elapsed = touch.started_at.elapsed().as_millis() as u64;
        let end_log = self
            .map_to_logical_clamped(ev.position)
            .unwrap_or(touch.origin_log);
        let end_win = self.clamp_to_fit(ev.position).unwrap_or(touch.current_win);

        if !touch.moved_past_slop {
            if elapsed >= LONG_PRESS_ARM_MS {
                let duration_ms = elapsed.max(500);
                self.push_ripple(end_win, true);
                self.send(WdaCmd::LongPress {
                    x: end_log.0,
                    y: end_log.1,
                    duration_ms,
                });
                self.status = format!("Hold {:.1}s", duration_ms as f32 / 1000.0);
            } else {
                // Send single `Tap` on every click; if click 2 lands while click 1 is still
                // queued, `run_command_loop` coalesces the pair into one W3C `DoubleTap`
                // instead of emitting 3 total taps.
                self.push_ripple(end_win, false);
                self.send(WdaCmd::Tap(end_log.0, end_log.1));
            }
        } else {
            let needs_final = touch
                .trail_log
                .last()
                .is_none_or(|p| (p.x - end_log.0).hypot(p.y - end_log.1) > 0.5);
            if needs_final {
                touch.trail_log.push(TouchPoint {
                    x: end_log.0,
                    y: end_log.1,
                    t_ms: elapsed,
                });
            }
            let hold = touch.hold_before_move_ms.unwrap_or(0);
            self.push_ripple(end_win, hold >= LONG_PRESS_ARM_MS);
            self.send(WdaCmd::GesturePath {
                points: touch.trail_log,
                hold_before_move_ms: hold,
            });
            self.status = if hold >= LONG_PRESS_ARM_MS {
                "Hold & drag".to_owned()
            } else {
                "Swipe".to_owned()
            };
        }
        cx.notify();
    }

    fn handle_scroll(&mut self, ev: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.control_ready || !self.is_inside_fit(ev.position) {
            return;
        }
        let Some((ax, ay)) = self.map_to_logical_clamped(ev.position) else {
            return;
        };
        let (dx, dy) = match ev.delta {
            ScrollDelta::Lines(p) => (p.x * 110.0, p.y * 110.0),
            ScrollDelta::Pixels(p) => (f32::from(p.x) * 1.4, f32::from(p.y) * 1.4),
        };
        if dx.hypot(dy) >= 2.0 {
            self.send(WdaCmd::Scroll {
                x: ax,
                y: ay,
                dx,
                dy,
            });
        }
        cx.stop_propagation();
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.control_ready {
            return;
        }
        let mods = ev.keystroke.modifiers;
        let key = ev.keystroke.key.as_str();
        if (mods.control || mods.platform) && key.eq_ignore_ascii_case("v") {
            if let Some(item) = cx.read_from_clipboard()
                && let Some(text) = item.text()
                && !text.is_empty()
            {
                self.send(WdaCmd::SendKeys(text));
                cx.stop_propagation();
            }
            return;
        }
        let mapped = match key {
            "enter" => Some("\n".to_owned()),
            "backspace" => Some("\u{0008}".to_owned()),
            "space" => Some(" ".to_owned()),
            _ if !mods.control && !mods.alt && !mods.platform => ev
                .keystroke
                .key_char
                .clone()
                .filter(|ch| !ch.chars().any(char::is_control))
                .or_else(|| {
                    (key.chars().count() == 1 && !key.chars().any(char::is_control)).then(|| {
                        if mods.shift {
                            key.to_uppercase()
                        } else {
                            key.to_owned()
                        }
                    })
                }),
            _ => None,
        };
        if let Some(text) = mapped {
            self.send(WdaCmd::SendKeys(text));
            cx.stop_propagation();
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(cancel) = self.session_cancel.take() {
            cancel.cancel();
        }
        self.cmd_tx = None;
        self.airplay_mute_tx = None;
    }
}

impl Drop for WdaView {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn run_command_loop(
    shared: &Arc<Mutex<WdaSession>>,
    cmd_rx: &flume::Receiver<WdaCmd>,
    ctrl_tx: &flume::Sender<Result<(), String>>,
    cancel: &CancellationToken,
) {
    let mut deferred: Option<WdaCmd> = None;
    loop {
        let cmd = if let Some(next) = deferred.take() {
            next
        } else {
            match tokio::select! {
                _ = cancel.cancelled() => Err(flume::RecvError::Disconnected),
                r = cmd_rx.recv_async() => r,
            } {
                Ok(c) => c,
                Err(_) => break,
            }
        };
        // Coalesce rapid wheel bursts, paired taps, stale swipe backlogs, and keystrokes
        // so WDA never builds multi-second input lag behind the user's cursor.
        let cmd = match cmd {
            WdaCmd::Tap(x, y) => match cmd_rx.try_recv() {
                Ok(WdaCmd::Tap(x2, y2))
                    if (x2 - x).hypot(y2 - y) <= DOUBLE_TAP_COALESCE_RADIUS =>
                {
                    WdaCmd::DoubleTap(x2, y2)
                }
                Ok(other) => {
                    deferred = Some(other);
                    WdaCmd::Tap(x, y)
                }
                Err(_) => WdaCmd::Tap(x, y),
            },
            WdaCmd::GesturePath {
                mut points,
                mut hold_before_move_ms,
            } => {
                // If multiple drags queued up while WDA was busy, keep only the latest drag
                // so the phone doesn't keep swiping seconds after the user stops.
                while hold_before_move_ms < LONG_PRESS_ARM_MS {
                    match cmd_rx.try_recv() {
                        Ok(WdaCmd::GesturePath {
                            points: next_pts,
                            hold_before_move_ms: next_hold,
                        }) if next_hold < LONG_PRESS_ARM_MS => {
                            points = next_pts;
                            hold_before_move_ms = next_hold;
                        }
                        Ok(other) => {
                            deferred = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                WdaCmd::GesturePath {
                    points,
                    hold_before_move_ms,
                }
            }
            WdaCmd::Scroll {
                mut x,
                mut y,
                mut dx,
                mut dy,
            } => {
                let start = Instant::now();
                loop {
                    match cmd_rx.try_recv() {
                        Ok(WdaCmd::Scroll {
                            x: ex,
                            y: ey,
                            dx: edx,
                            dy: edy,
                        }) => {
                            x = ex;
                            y = ey;
                            dx += edx;
                            dy += edy;
                        }
                        Ok(other) => {
                            deferred = Some(other);
                            break;
                        }
                        Err(flume::TryRecvError::Empty) => {
                            let elapsed = start.elapsed().as_millis() as u64;
                            if elapsed >= SCROLL_COALESCE_MAX_WAIT_MS {
                                break;
                            }
                            let wait = Duration::from_millis(
                                SCROLL_COALESCE_IDLE_MS
                                    .min(SCROLL_COALESCE_MAX_WAIT_MS - elapsed),
                            );
                            let next = tokio::select! {
                                _ = cancel.cancelled() => return,
                                r = tokio::time::timeout(wait, cmd_rx.recv_async()) => r,
                            };
                            match next {
                                Ok(Ok(WdaCmd::Scroll {
                                    x: ex,
                                    y: ey,
                                    dx: edx,
                                    dy: edy,
                                })) => {
                                    x = ex;
                                    y = ey;
                                    dx += edx;
                                    dy += edy;
                                }
                                Ok(Ok(other)) => {
                                    deferred = Some(other);
                                    break;
                                }
                                Ok(Err(_)) | Err(_) => break,
                            }
                        }
                        Err(flume::TryRecvError::Disconnected) => break,
                    }
                }
                WdaCmd::Scroll { x, y, dx, dy }
            }
            WdaCmd::SendKeys(mut text) => {
                let start = Instant::now();
                let mut flush_now = text.contains('\n');
                while !flush_now && text.chars().count() < KEY_COALESCE_MAX_CHARS {
                    match cmd_rx.try_recv() {
                        Ok(WdaCmd::SendKeys(more)) => {
                            if more.contains('\n') {
                                flush_now = true;
                            }
                            text.push_str(&more);
                        }
                        Ok(other) => {
                            deferred = Some(other);
                            break;
                        }
                        Err(flume::TryRecvError::Empty) => {
                            let elapsed = start.elapsed().as_millis() as u64;
                            if elapsed >= KEY_COALESCE_MAX_WAIT_MS {
                                break;
                            }
                            let wait = Duration::from_millis(
                                KEY_COALESCE_IDLE_MS.min(KEY_COALESCE_MAX_WAIT_MS - elapsed),
                            );
                            let next = tokio::select! {
                                _ = cancel.cancelled() => return,
                                r = tokio::time::timeout(wait, cmd_rx.recv_async()) => r,
                            };
                            match next {
                                Ok(Ok(WdaCmd::SendKeys(more))) => {
                                    if more.contains('\n') {
                                        flush_now = true;
                                    }
                                    text.push_str(&more);
                                }
                                Ok(Ok(other)) => {
                                    deferred = Some(other);
                                    break;
                                }
                                Ok(Err(_)) | Err(_) => break,
                            }
                        }
                        Err(flume::TryRecvError::Disconnected) => break,
                    }
                }
                WdaCmd::SendKeys(text)
            }
            other => other,
        };

        let mut guard = shared.lock().await;
        let logical = guard.logical_size;
        let res = match cmd {
            WdaCmd::Tap(x, y) => guard.tap(x, y).await,
            WdaCmd::DoubleTap(x, y) => guard.double_tap(x, y).await,
            WdaCmd::LongPress { x, y, duration_ms } => guard.long_press(x, y, duration_ms).await,
            WdaCmd::GesturePath {
                points,
                hold_before_move_ms,
            } => guard.gesture_path(&points, hold_before_move_ms).await,
            WdaCmd::Scroll { x, y, dx, dy } => {
                let max_dx = logical.0.max(100.0) * 0.45;
                let max_dy = logical.1.max(100.0) * 0.42;
                guard
                    .scroll_swipe(x, y, dx.clamp(-max_dx, max_dx), dy.clamp(-max_dy, max_dy), logical)
                    .await
            }
            WdaCmd::EdgeBack => guard.edge_back(logical).await,
            WdaCmd::AppSwitcher => guard.app_switcher(logical).await,
            WdaCmd::Home => guard.home().await,
            WdaCmd::Lock => guard.lock().await,
            WdaCmd::Unlock => guard.unlock().await,
            WdaCmd::PressButton(btn) => guard.press_button(btn).await,
            WdaCmd::SendKeys(text) => guard.send_keys(&text).await,
            WdaCmd::LaunchApp(bid) => guard.launch_app(&bid).await,
            WdaCmd::TerminateApp(bid) => guard.terminate_app(&bid).await,
        };
        match res {
            Ok(()) => {
                let _ = ctrl_tx.try_send(Ok(()));
            }
            Err(err) => {
                let _ = ctrl_tx.try_send(Err(err.to_string()));
            }
        }
    }
}

fn build_arc_path(
    center: Point<Pixels>,
    radius: f32,
    start_rad: f32,
    sweep_rad: f32,
    stroke_width: f32,
) -> Option<gpui::Path> {
    if sweep_rad <= 0.02 {
        return None;
    }
    let steps = ((sweep_rad / std::f32::consts::TAU) * 32.0).ceil().max(6.0) as usize;
    let mut builder = PathBuilder::stroke(px(stroke_width)).with_style(PathStyle::Stroke(
        StrokeOptions {
            line_width: stroke_width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        },
    ));
    let cx = f32::from(center.x);
    let cy = f32::from(center.y);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let angle = start_rad + sweep_rad * t;
        let pt = point(px(cx + radius * angle.cos()), px(cy + radius * angle.sin()));
        if i == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
    builder.build().ok()
}

fn build_trail_path(points: &[Point<Pixels>], stroke_width: f32) -> Option<gpui::Path> {
    if points.len() < 2 {
        return None;
    }
    let mut builder = PathBuilder::stroke(px(stroke_width)).with_style(PathStyle::Stroke(
        StrokeOptions {
            line_width: stroke_width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        },
    ));
    for (i, pt) in points.iter().enumerate() {
        if i == 0 {
            builder.move_to(*pt);
        } else {
            builder.line_to(*pt);
        }
    }
    builder.build().ok()
}

fn paint_touch_overlay(overlay: &TouchOverlayState, window: &mut Window) {
    let white = Hsla {
        h: 0.0,
        s: 0.0,
        l: 1.0,
        a: 1.0,
    };
    let dark = Hsla {
        h: 0.0,
        s: 0.0,
        l: 0.0,
        a: 1.0,
    };

    // Tap & long-press expanding ripples.
    for &(pos, progress, is_long) in &overlay.ripples {
        let ease = 1.0 - (1.0 - progress).powi(3);
        let radius = if is_long {
            10.0 + ease * 26.0
        } else {
            6.0 + ease * 18.0
        };
        let alpha = (1.0 - progress) * if is_long { 0.72 } else { 0.55 };
        let color = if is_long { overlay.accent } else { white };
        let mut q = outline(
            Bounds::new(
                point(pos.x - px(radius), pos.y - px(radius)),
                size(px(radius * 2.0), px(radius * 2.0)),
            ),
            color.opacity(alpha),
            gpui::BorderStyle::Solid,
        );
        q.corner_radii = Corners::all(px(radius));
        q.border_widths = gpui::Edges::all(px(if is_long { 2.4 } else { 1.8 }));
        window.paint_quad(q);
    }

    // Active drag trail.
    if overlay.moved_past_slop && overlay.trail_win.len() >= 2 {
        if let Some(shadow) = build_trail_path(&overlay.trail_win, 6.0) {
            window.paint_path(shadow, dark.opacity(0.28));
        }
        if let Some(path) = build_trail_path(&overlay.trail_win, 3.0) {
            window.paint_path(path, overlay.accent.opacity(0.85));
        }
    }

    // Active pressed finger dot + radial long-press progress ring.
    if let Some(cur) = overlay.active_current_win {
        let dot_r = 9.0;
        let mut outer = fill(
            Bounds::new(
                point(cur.x - px(dot_r + 1.5), cur.y - px(dot_r + 1.5)),
                size(px((dot_r + 1.5) * 2.0), px((dot_r + 1.5) * 2.0)),
            ),
            dark.opacity(0.32),
        );
        outer.corner_radii = Corners::all(px(dot_r + 1.5));
        window.paint_quad(outer);

        let armed = !overlay.moved_past_slop && overlay.active_elapsed_ms >= LONG_PRESS_ARM_MS;
        let fill_color = if armed {
            overlay.accent.opacity(0.9)
        } else {
            white.opacity(0.82)
        };
        let mut dot = fill(
            Bounds::new(
                point(cur.x - px(dot_r), cur.y - px(dot_r)),
                size(px(dot_r * 2.0), px(dot_r * 2.0)),
            ),
            fill_color,
        );
        dot.corner_radii = Corners::all(px(dot_r));
        window.paint_quad(dot);

        if !overlay.moved_past_slop && overlay.active_elapsed_ms >= LONG_PRESS_RING_START_MS {
            let span = (LONG_PRESS_ARM_MS - LONG_PRESS_RING_START_MS) as f32;
            let progress = ((overlay.active_elapsed_ms - LONG_PRESS_RING_START_MS) as f32 / span)
                .clamp(0.0, 1.0);
            let ring_r = if armed { 22.0 } else { 19.0 };
            if let Some(bg_ring) = build_arc_path(
                cur,
                ring_r,
                -std::f32::consts::FRAC_PI_2,
                std::f32::consts::TAU,
                2.5,
            ) {
                window.paint_path(bg_ring, dark.opacity(0.35));
            }
            if let Some(arc) = build_arc_path(
                cur,
                ring_r,
                -std::f32::consts::FRAC_PI_2,
                std::f32::consts::TAU * progress,
                3.0,
            ) {
                window.paint_path(arc, overlay.accent.opacity(if armed { 1.0 } else { 0.92 }));
            }
        }
        return;
    }

    // Idle hover touch cursor inside phone bounds.
    if let Some(pos) = overlay.hover_pos
        && overlay.fit.contains(&pos)
    {
        let r = 9.0;
        let mut halo = outline(
            Bounds::new(
                point(pos.x - px(r + 1.0), pos.y - px(r + 1.0)),
                size(px((r + 1.0) * 2.0), px((r + 1.0) * 2.0)),
            ),
            dark.opacity(0.35),
            gpui::BorderStyle::Solid,
        );
        halo.corner_radii = Corners::all(px(r + 1.0));
        halo.border_widths = gpui::Edges::all(px(2.5));
        window.paint_quad(halo);

        let mut ring = outline(
            Bounds::new(
                point(pos.x - px(r), pos.y - px(r)),
                size(px(r * 2.0), px(r * 2.0)),
            ),
            white.opacity(0.72),
            gpui::BorderStyle::Solid,
        );
        ring.corner_radii = Corners::all(px(r));
        ring.border_widths = gpui::Edges::all(px(1.5));
        window.paint_quad(ring);
    }
}

impl Render for WdaView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(old) = self.previous_image.take() {
            cx.drop_image(old, Some(window));
        }
        // Expire finished ripples and drive animations only while active.
        self.ripples.retain(|r| r.started_at.elapsed() < r.duration);
        let animating = self.active_touch.is_some() || !self.ripples.is_empty();
        if animating {
            window.request_animation_frame();
        }

        let (theme, fonts) = {
            let s = cx.global::<AppState>();
            (s.theme, s.fonts.clone())
        };
        let hover: Hsla = theme.bg_hover.into();
        let accent: Hsla = theme.accent.into();
        let dot = if self.command_error.is_some() {
            theme.danger
        } else if self.connected {
            theme.success
        } else if self.connecting {
            theme.caution
        } else if self.error.is_some() {
            theme.danger
        } else {
            theme.text_muted
        };
        let image_opt = self.current_image.clone();
        let has_image = image_opt.is_some();
        let fb_w = self.fb_size.0.max(1) as f32;
        let fb_h = self.fb_size.1.max(1) as f32;
        let fit_cell = Rc::clone(&self.fit_bounds);
        let weak_move = cx.entity().downgrade();
        let weak_up = cx.entity().downgrade();
        let can_connect = self.device_id.is_some() || self.transport == WdaTransport::Wifi;
        let control_ready = self.control_ready;
        let active_elapsed_ms = self
            .active_touch
            .as_ref()
            .map_or(0, |t| t.started_at.elapsed().as_millis() as u64);
        let hold_badge = self.active_touch.as_ref().and_then(|t| {
            (!t.moved_past_slop && active_elapsed_ms >= LONG_PRESS_ARM_MS)
                .then(|| (t.current_win, format!("Hold {:.1}s", active_elapsed_ms as f32 / 1000.0)))
        });
        let ripples_snap: Vec<(Point<Pixels>, f32, bool)> = self
            .ripples
            .iter()
            .map(|r| {
                let p = (r.started_at.elapsed().as_secs_f32() / r.duration.as_secs_f32())
                    .clamp(0.0, 1.0);
                (r.pos_win, p, r.is_long_press)
            })
            .collect();
        let active_current_win = self.active_touch.as_ref().map(|t| t.current_win);
        let trail_win = self
            .active_touch
            .as_ref()
            .map_or_else(Vec::new, |t| t.trail_win.clone());
        let moved_past_slop = self
            .active_touch
            .as_ref()
            .is_some_and(|t| t.moved_past_slop);
        let hover_pos = self.hover_pos;

        let body = match self.tab {
            WdaTab::Screen => div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("wda-viewport")
                        .flex_1()
                        .min_h_0()
                        .p(px(12.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(theme.bg_canvas)
                        .when(control_ready && has_image, |el| el.cursor_pointer())
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_left_down))
                        .on_mouse_down(MouseButton::Right, cx.listener(Self::handle_right_down))
                        .on_mouse_down(MouseButton::Middle, cx.listener(Self::handle_middle_down))
                        .on_scroll(cx.listener(Self::handle_scroll))
                        .child(if has_image {
                            div()
                                .relative()
                                .size_full()
                                .rounded(px(24.0))
                                .p(px(4.0))
                                .border_1()
                                .border_color(theme.border_strong)
                                .bg(theme.bg_window)
                                .shadow_md()
                                .child(
                                    div()
                                        .size_full()
                                        .rounded(px(20.0))
                                        .overflow_hidden()
                                        .bg(theme.bg_window)
                                        .child(
                                            canvas(
                                                move |bounds, _, _| {
                                                    let bw = f32::from(bounds.size.width);
                                                    let bh = f32::from(bounds.size.height);
                                                    let scale = (bw / fb_w).min(bh / fb_h).max(0.0);
                                                    let fw = fb_w * scale;
                                                    let fh = fb_h * scale;
                                                    let fx = f32::from(bounds.origin.x)
                                                        + (bw - fw) * 0.5;
                                                    let fy = f32::from(bounds.origin.y)
                                                        + (bh - fh) * 0.5;
                                                    let fit = Bounds::new(
                                                        point(px(fx), px(fy)),
                                                        size(px(fw), px(fh)),
                                                    );
                                                    fit_cell.set(Some(fit));
                                                    fit
                                                },
                                                move |_bounds, fit, window, _| {
                                                    if let Some(img) = image_opt {
                                                        let _ = window.paint_image(
                                                            fit,
                                                            fit,
                                                            Corners::default(),
                                                            img,
                                                            0,
                                                            false,
                                                        );
                                                    }
                                                    if control_ready {
                                                        let overlay = TouchOverlayState {
                                                            fit,
                                                            hover_pos,
                                                            active_current_win,
                                                            trail_win,
                                                            active_elapsed_ms,
                                                            moved_past_slop,
                                                            ripples: ripples_snap,
                                                            accent,
                                                        };
                                                        paint_touch_overlay(&overlay, window);
                                                    }
                                                    // Track pointer moves & releases window-wide so
                                                    // edge swipes never drop when leaving the bezel.
                                                    let w_move = weak_move.clone();
                                                    window.on_mouse_event(
                                                        move |ev: &MouseMoveEvent, phase, _, cx| {
                                                            if phase == DispatchPhase::Bubble {
                                                                let _ = w_move.update(
                                                                    cx,
                                                                    |v, cx| {
                                                                        v.handle_window_mouse_move(
                                                                            ev, cx,
                                                                        );
                                                                    },
                                                                );
                                                            }
                                                        },
                                                    );
                                                    let w_up = weak_up.clone();
                                                    window.on_mouse_event(
                                                        move |ev: &MouseUpEvent, phase, _, cx| {
                                                            if phase == DispatchPhase::Capture {
                                                                let _ = w_up.update(
                                                                    cx,
                                                                    |v, cx| {
                                                                        v.handle_window_mouse_up(
                                                                            ev, cx,
                                                                        );
                                                                    },
                                                                );
                                                            }
                                                        },
                                                    );
                                                },
                                            )
                                            .size_full(),
                                        ),
                                )
                                .when_some(hold_badge, |el, (_pos, label)| {
                                    el.child(
                                        div()
                                            .absolute()
                                            .top(px(12.0))
                                            .left_0()
                                            .right_0()
                                            .flex()
                                            .justify_center()
                                            .child(
                                                div()
                                                    .px(px(8.0))
                                                    .py(px(3.0))
                                                    .rounded_full()
                                                    .bg(theme.bg_overlay)
                                                    .border_1()
                                                    .border_color(theme.accent)
                                                    .font(fonts.tabular(FontWeight::MEDIUM))
                                                    .text_size(px(10.5))
                                                    .text_color(theme.text_primary)
                                                    .child(label),
                                            ),
                                    )
                                })
                                .into_any_element()
                        } else {
                            div()
                                .w_full()
                                .max_w(px(310.0))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(10.0))
                                .p(px(16.0))
                                .child(icon(Icon::Smartphone, 26.0, theme.text_muted))
                                .child(
                                    div()
                                        .font(fonts.ui(FontWeight::MEDIUM))
                                        .text_size(px(12.5))
                                        .text_color(theme.text_primary)
                                        .child(if !can_connect {
                                            "No iPhone connected"
                                        } else if self.installing_wda {
                                            "Installing WebDriverAgent..."
                                        } else if self.connecting {
                                            match self.stream_source {
                                                StreamSource::Wda => "Connecting to WDA...",
                                                StreamSource::AirPlay => "Starting AirPlay...",
                                            }
                                        } else if self.connected
                                            && self.stream_source == StreamSource::AirPlay
                                        {
                                            "Waiting for AirPlay"
                                        } else {
                                            "iPhone Screen"
                                        }),
                                )
                                .child(
                                    div()
                                        .max_w(px(280.0))
                                        .text_center()
                                        .font(fonts.ui(FontWeight::NORMAL))
                                        .text_size(px(11.0))
                                        .text_color(if self.error.is_some() {
                                            theme.danger
                                        } else {
                                            theme.text_muted
                                        })
                                        .child(self.error.clone().unwrap_or_else(|| {
                                            match self.stream_source {
                                                StreamSource::Wda => match self.transport {
                                                    WdaTransport::Usb => "Start WebDriverAgent on your iPhone, then click Connect.".to_owned(),
                                                    WdaTransport::Wifi => "Enter the iPhone Wi-Fi IP with WebDriverAgent running — no cable needed.".to_owned(),
                                                },
                                                StreamSource::AirPlay => "Open Control Center -> Screen Mirroring -> KyoIDE.".to_owned(),
                                            }
                                        })),
                                )
                                // Connection segmented toggle (USB | Wi-Fi)
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .font(fonts.ui(FontWeight::NORMAL))
                                                .text_size(px(10.5))
                                                .text_color(theme.text_muted)
                                                .child("Connection"),
                                        )
                                        .child({
                                            let usb_on = self.transport == WdaTransport::Usb;
                                            let wifi_on = self.transport == WdaTransport::Wifi;
                                            div()
                                                .flex()
                                                .items_center()
                                                .h(px(24.0))
                                                .p(px(2.0))
                                                .gap(px(2.0))
                                                .rounded(theme.radius_sm())
                                                .bg(theme.bg_badge)
                                                .child(seg_icon_btn(
                                                    "wda-transport-usb",
                                                    Icon::Usb,
                                                    "USB",
                                                    usb_on,
                                                    &theme,
                                                    &fonts,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.set_transport(WdaTransport::Usb, cx);
                                                    }),
                                                ))
                                                .child(seg_icon_btn(
                                                    "wda-transport-wifi",
                                                    Icon::Wifi,
                                                    "Wi-Fi",
                                                    wifi_on,
                                                    &theme,
                                                    &fonts,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.set_transport(WdaTransport::Wifi, cx);
                                                    }),
                                                ))
                                        }),
                                )
                                // Inline Wi-Fi IP / host field when Wi-Fi transport selected
                                .when(self.transport == WdaTransport::Wifi, |el| {
                                    el.child(div().w_full().max_w(px(240.0)).child(self.wifi_input.clone()))
                                })
                                // Stream segmented toggle (WDA | AirPlay)
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .font(fonts.ui(FontWeight::NORMAL))
                                                .text_size(px(10.5))
                                                .text_color(theme.text_muted)
                                                .child("Stream"),
                                        )
                                        .child({
                                            let wda_on = self.stream_source == StreamSource::Wda;
                                            let ap_on = self.stream_source == StreamSource::AirPlay;
                                            div()
                                                .flex()
                                                .items_center()
                                                .h(px(24.0))
                                                .p(px(2.0))
                                                .gap(px(2.0))
                                                .rounded(theme.radius_sm())
                                                .bg(theme.bg_badge)
                                                .child(seg_btn(
                                                    "stream-src-wda",
                                                    "WDA",
                                                    wda_on,
                                                    &theme,
                                                    &fonts,
                                                    hover,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.set_stream_source(StreamSource::Wda, cx);
                                                    }),
                                                ))
                                                .child(seg_btn(
                                                    "stream-src-airplay",
                                                    "AirPlay",
                                                    ap_on,
                                                    &theme,
                                                    &fonts,
                                                    hover,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.set_stream_source(
                                                            StreamSource::AirPlay,
                                                            cx,
                                                        );
                                                    }),
                                                ))
                                        }),
                                )
                                // AirPlay Audio segmented toggle (IDE | Mute | iPhone)
                                .when(self.stream_source == StreamSource::AirPlay, |el| {
                                    let mode = self.airplay_audio_mode;
                                    el.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .items_center()
                                            .gap(px(5.0))
                                            .child(
                                                div()
                                                    .font(fonts.ui(FontWeight::NORMAL))
                                                    .text_size(px(10.5))
                                                    .text_color(theme.text_muted)
                                                    .child("Audio"),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .h(px(24.0))
                                                    .p(px(2.0))
                                                    .gap(px(2.0))
                                                    .rounded(theme.radius_sm())
                                                    .bg(theme.bg_badge)
                                                    .child(seg_icon_btn(
                                                        "airplay-audio-ide",
                                                        Icon::Volume,
                                                        "IDE",
                                                        mode == AirPlayAudioMode::Ide,
                                                        &theme,
                                                        &fonts,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.set_airplay_audio_mode(
                                                                AirPlayAudioMode::Ide,
                                                                cx,
                                                            );
                                                        }),
                                                    ))
                                                    .child(seg_icon_btn(
                                                        "airplay-audio-mute",
                                                        Icon::VolumeMute,
                                                        "Mute",
                                                        mode == AirPlayAudioMode::Mute,
                                                        &theme,
                                                        &fonts,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.set_airplay_audio_mode(
                                                                AirPlayAudioMode::Mute,
                                                                cx,
                                                            );
                                                        }),
                                                    ))
                                                    .child(seg_icon_btn(
                                                        "airplay-audio-iphone",
                                                        Icon::Smartphone,
                                                        "iPhone",
                                                        mode == AirPlayAudioMode::Iphone,
                                                        &theme,
                                                        &fonts,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.set_airplay_audio_mode(
                                                                AirPlayAudioMode::Iphone,
                                                                cx,
                                                            );
                                                        }),
                                                    )),
                                            ),
                                    )
                                })
                                .when(can_connect && !self.connecting && !self.installing_wda, |el| {
                                    el.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                Button::new("wda-connect-empty")
                                                    .label(if self.connected {
                                                        "Reconnect"
                                                    } else {
                                                        "Connect"
                                                    })
                                                    .variant(ButtonVariant::Primary)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.connect(cx);
                                                    })),
                                            )
                                            .when(self.device_id.is_some(), |col| {
                                                col.child(
                                                    Button::new("wda-install-gh")
                                                        .label("Download & sign WDA")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.install_wda_from_github(cx);
                                                        })),
                                                )
                                            })
                                            .when(self.stream_source == StreamSource::AirPlay, |col| {
                                                let (fw_name, fw_cmd) =
                                                    detected_firewall_command(DEFAULT_AIRPLAY_PORT);
                                                col.child(
                                                    div()
                                                        .pt(px(2.0))
                                                        .font(fonts.tabular(FontWeight::NORMAL))
                                                        .text_size(px(10.0))
                                                        .text_color(theme.text_muted)
                                                        .child(format!(
                                                            "Open {DEFAULT_AIRPLAY_PORT}-{} TCP/UDP + 5353/udp",
                                                            DEFAULT_AIRPLAY_PORT + 2
                                                        )),
                                                )
                                                .child(
                                                    Button::new("airplay-copy-fw")
                                                        .label(format!("Copy {fw_name} command"))
                                                        .on_click(cx.listener(
                                                            move |_, _, _, cx| {
                                                                cx.write_to_clipboard(
                                                                    gpui::ClipboardItem::new_string(
                                                                        fw_cmd.clone(),
                                                                    ),
                                                                );
                                                                cx.emit(WdaViewEvent::Toast(
                                                                    ToastMessage {
                                                                        id: 0,
                                                                        kind: ToastKind::Success,
                                                                        title: format!(
                                                                            "Copied {fw_name} command"
                                                                        ),
                                                                        detail: Some(
                                                                            fw_cmd.clone(),
                                                                        ),
                                                                    },
                                                                ));
                                                            },
                                                        )),
                                                )
                                            })
                                            .when(self.error.is_some() && self.device_id.is_some(), |col| {
                                                col.child(
                                                    Button::new("wda-open-apps-empty")
                                                        .label("Open Apps & idevice")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.tab = WdaTab::Apps;
                                                            if this.apps.is_empty() {
                                                                this.refresh_apps(cx);
                                                            }
                                                            cx.notify();
                                                        })),
                                                )
                                            }),
                                    )
                                })
                                .child(
                                    div()
                                        .pt(px(4.0))
                                        .text_center()
                                        .font(fonts.ui(FontWeight::NORMAL))
                                        .text_size(px(10.0))
                                        .text_color(theme.text_muted)
                                        .child("Click tap · Hold 0.4s press · Right-click menu · Wheel scroll"),
                                )
                                .into_any_element()
                        }),
                )
                // Live AirPlay audio quick bar (instant Mute/Unmute & hand-off to iPhone)
                .when(self.stream_source == StreamSource::AirPlay && has_image, |el| {
                    let mode = self.airplay_audio_mode;
                    let is_muted = mode == AirPlayAudioMode::Mute;
                    let is_iphone = mode == AirPlayAudioMode::Iphone;
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .px(px(10.0))
                            .py(px(5.0))
                            .border_t_1()
                            .border_color(theme.border_hairline)
                            .bg(theme.bg_window)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .font(fonts.ui(FontWeight::NORMAL))
                                    .text_size(px(10.5))
                                    .text_color(theme.text_muted)
                                    .child(icon(
                                        if is_muted || is_iphone {
                                            Icon::VolumeMute
                                        } else {
                                            Icon::Volume
                                        },
                                        12.0,
                                        if is_muted {
                                            theme.caution
                                        } else if is_iphone {
                                            theme.text_muted
                                        } else {
                                            theme.success
                                        },
                                    ))
                                    .child(match mode {
                                        AirPlayAudioMode::Ide => "Audio: IDE",
                                        AirPlayAudioMode::Mute => "Audio: Muted",
                                        AirPlayAudioMode::Iphone => "Audio: iPhone",
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .h(px(22.0))
                                    .p(px(2.0))
                                    .gap(px(2.0))
                                    .rounded(theme.radius_sm())
                                    .bg(theme.bg_badge)
                                    .child(seg_btn(
                                        "live-audio-ide",
                                        "IDE",
                                        mode == AirPlayAudioMode::Ide,
                                        &theme,
                                        &fonts,
                                        hover,
                                        cx.listener(|this, _, _, cx| {
                                            this.set_airplay_audio_mode(AirPlayAudioMode::Ide, cx);
                                        }),
                                    ))
                                    .child(seg_btn(
                                        "live-audio-mute",
                                        "Mute",
                                        is_muted,
                                        &theme,
                                        &fonts,
                                        hover,
                                        cx.listener(|this, _, _, cx| {
                                            this.set_airplay_audio_mode(AirPlayAudioMode::Mute, cx);
                                        }),
                                    ))
                                    .child(seg_btn(
                                        "live-audio-iphone",
                                        "iPhone",
                                        is_iphone,
                                        &theme,
                                        &fonts,
                                        hover,
                                        cx.listener(|this, _, _, cx| {
                                            this.set_airplay_audio_mode(
                                                AirPlayAudioMode::Iphone,
                                                cx,
                                            );
                                        }),
                                    )),
                            ),
                    )
                })
                // Navigation & hardware quick actions dock
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(3.0))
                        .px(px(8.0))
                        .py(px(6.0))
                        .border_t_1()
                        .border_color(theme.border_hairline)
                        .child(quick_icon_btn("wda-back", Icon::ChevronLeft, "Back", control_ready, hover, theme.text_secondary, cx.listener(|this, _, _, cx| {
                            this.status = "Back".to_owned();
                            this.send(WdaCmd::EdgeBack);
                            cx.notify();
                        })))
                        .child(quick_icon_btn("wda-home", Icon::Home, "Home", control_ready, hover, theme.text_secondary, cx.listener(|this, _, _, cx| {
                            this.status = "Home".to_owned();
                            this.send(WdaCmd::Home);
                            cx.notify();
                        })))
                        .child(quick_icon_btn("wda-switch", Icon::Layers, "Apps", control_ready, hover, theme.text_secondary, cx.listener(|this, _, _, cx| {
                            this.status = "App switcher".to_owned();
                            this.send(WdaCmd::AppSwitcher);
                            cx.notify();
                        })))
                        .child(quick_icon_btn("wda-lock", Icon::Lock, "Lock", control_ready, hover, theme.text_secondary, cx.listener(|this, _, _, cx| {
                            this.status = "Lock".to_owned();
                            this.send(WdaCmd::Lock);
                            cx.notify();
                        })))
                        .child(quick_btn("wda-unlock", "Unlock", control_ready, hover, theme.text_secondary, cx.listener(|this, _, _, cx| {
                            this.status = "Unlock".to_owned();
                            this.send(WdaCmd::Unlock);
                            cx.notify();
                        })))
                        .child(quick_btn("wda-vol-up", "Vol+", control_ready, hover, theme.text_secondary, cx.listener(|this, _, _, cx| {
                            this.status = "Vol+".to_owned();
                            this.send(WdaCmd::PressButton("volumeUp"));
                            cx.notify();
                        })))
                        .child(quick_btn("wda-vol-dn", "Vol-", control_ready, hover, theme.text_secondary, cx.listener(|this, _, _, cx| {
                            this.status = "Vol-".to_owned();
                            this.send(WdaCmd::PressButton("volumeDown"));
                            cx.notify();
                        })))
                        .when(has_image && self.last_frame_bytes.is_some(), |row| {
                            row.child(quick_icon_btn("wda-shot", Icon::Camera, "Shot", true, hover, theme.text_secondary, cx.listener(|this, _, _, cx| this.save_screenshot(cx))))
                        }),
                )
                .into_any_element(),
            WdaTab::Apps => {
                let apps_count = self.apps.len();
                let prof_text = self
                    .profile_count
                    .map(|n| format!("{n} profiles"))
                    .unwrap_or_else(|| "Profiles: -".to_owned());
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.0))
                            .px(px(10.0))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(theme.border_hairline)
                            .child(quick_btn("dev-apps-refresh", if self.apps_loading { "Loading..." } else { "Refresh" }, self.device_id.is_some() && !self.apps_loading, hover, theme.text_secondary, cx.listener(|this, _, _, cx| this.refresh_apps(cx))))
                            .child(quick_btn("dev-install-ipa", "Install .ipa", self.device_id.is_some(), hover, theme.accent, cx.listener(|_, _, _, cx| cx.emit(WdaViewEvent::PickAndInstallIpa))))
                            .child(quick_btn("dev-sleep", "Sleep", self.device_id.is_some(), hover, theme.text_secondary, cx.listener(|this, _, _, cx| this.power(DevicePowerAction::Sleep, cx))))
                            .child(quick_btn("dev-restart", "Restart", self.device_id.is_some(), hover, theme.caution, cx.listener(|this, _, _, cx| this.power(DevicePowerAction::Restart, cx))))
                            .child(quick_btn("dev-shutdown", "Shutdown", self.device_id.is_some(), hover, theme.danger, cx.listener(|this, _, _, cx| this.power(DevicePowerAction::Shutdown, cx))))
                            .child(
                                div()
                                    .ml_auto()
                                    .font(fonts.tabular(FontWeight::NORMAL))
                                    .text_size(px(10.5))
                                    .text_color(theme.text_muted)
                                    .child(prof_text),
                            ),
                    )
                    .child(if apps_count == 0 {
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .p(px(16.0))
                            .font(fonts.ui(FontWeight::NORMAL))
                            .text_size(px(11.5))
                            .text_color(theme.text_muted)
                            .child(if self.apps_loading {
                                "Querying installation_proxy...".to_owned()
                            } else if let Some(ref err) = self.error {
                                err.clone()
                            } else {
                                "Click Refresh to list installed user apps".to_owned()
                            })
                            .into_any_element()
                    } else {
                        uniform_list(
                            "wda-apps-list",
                            apps_count,
                            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                                let state = cx.global::<AppState>();
                                let theme = state.theme;
                                let fonts = state.fonts.clone();
                                let hover: Hsla = theme.bg_hover.into();
                                let wda_on = this.control_ready;
                                range
                                    .filter_map(|i| this.apps.get(i).cloned().map(|a| (i, a)))
                                    .map(|(idx, app)| {
                                        let bid_run = app.bundle_id.clone();
                                        let bid_kill = app.bundle_id.clone();
                                        let bid_rm = app.bundle_id.clone();
                                        div()
                                            .id(("wda-app-row", idx))
                                            .w_full()
                                            .h(px(44.0))
                                            .px(px(10.0))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(6.0))
                                            .border_b_1()
                                            .border_color(theme.border_hairline)
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .font(fonts.ui(FontWeight::MEDIUM))
                                                            .text_size(px(11.5))
                                                            .text_color(theme.text_primary)
                                                            .child(if app.version.is_empty() {
                                                                app.name
                                                            } else {
                                                                format!("{} ({})", app.name, app.version)
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .font(fonts.mono(FontWeight::NORMAL))
                                                            .text_size(px(10.0))
                                                            .text_color(theme.text_muted)
                                                            .child(app.bundle_id),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(3.0))
                                                    .flex_shrink_0()
                                                    .child(
                                                        div()
                                                            .id(("wda-app-run", idx))
                                                            .px(px(6.0))
                                                            .py(px(2.0))
                                                            .rounded(px(4.0))
                                                            .bg(theme.bg_badge)
                                                            .hover(move |s| s.bg(hover))
                                                            .cursor_pointer()
                                                            .text_size(px(10.5))
                                                            .text_color(theme.success)
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                this.launch_bundle(bid_run.clone(), cx);
                                                            }))
                                                            .child("Run"),
                                                    )
                                                    .when(wda_on, |r| {
                                                        r.child(
                                                            div()
                                                                .id(("wda-app-kill", idx))
                                                                .px(px(6.0))
                                                                .py(px(2.0))
                                                                .rounded(px(4.0))
                                                                .bg(theme.bg_badge)
                                                                .hover(move |s| s.bg(hover))
                                                                .cursor_pointer()
                                                                .text_size(px(10.5))
                                                                .text_color(theme.caution)
                                                                .on_click(cx.listener(move |this, _, _, _| {
                                                                    this.send(WdaCmd::TerminateApp(bid_kill.clone()));
                                                                }))
                                                                .child("Kill"),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .id(("wda-app-rm", idx))
                                                            .px(px(6.0))
                                                            .py(px(2.0))
                                                            .rounded(px(4.0))
                                                            .bg(theme.bg_badge)
                                                            .hover(move |s| s.bg(hover))
                                                            .cursor_pointer()
                                                            .text_size(px(10.5))
                                                            .text_color(theme.danger)
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                this.uninstall_bundle(bid_rm.clone(), cx);
                                                            }))
                                                            .child("Del"),
                                                    ),
                                            )
                                    })
                                    .collect()
                            }),
                        )
                        .flex_1()
                        .into_any_element()
                    })
                    .into_any_element()
            }
        };

        let footer_right = match self.stream_source {
            StreamSource::Wda => match self.transport {
                WdaTransport::Usb => format!("USB :{} / :{}", self.wda_port, self.mjpeg_port),
                WdaTransport::Wifi => {
                    let host = self.wifi_input.read(cx).value();
                    if host.trim().is_empty() {
                        "Wi-Fi".to_owned()
                    } else {
                        format!("Wi-Fi {}", host.trim())
                    }
                }
            },
            StreamSource::AirPlay => {
                if let Some(t) = self.active_control_transport {
                    format!("AirPlay · WDA {}", t.label())
                } else {
                    "AirPlay · video only".to_owned()
                }
            }
        };

        div()
            .id("wda-pane")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_sidebar)
            // Header
            .child(
                div()
                    .h(px(34.0))
                    .px(px(10.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border_hairline)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .min_w_0()
                            .child(icon(Icon::Smartphone, 13.0, theme.text_secondary))
                            .child(
                                div()
                                    .truncate()
                                    .font(fonts.ui(FontWeight::MEDIUM))
                                    .text_size(px(12.0))
                                    .text_color(theme.text_primary)
                                    .child(if self.device_name.is_empty() {
                                        "Phone / WDA".to_owned()
                                    } else {
                                        self.device_name.clone()
                                    }),
                            )
                            .child(div().size(px(6.0)).rounded_full().bg(dot)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .flex_shrink_0()
                            .when(can_connect || self.connected, |r| {
                                r.child(if self.connected {
                                    quick_btn("wda-disconnect", "Disconnect", true, hover, theme.text_secondary, cx.listener(|this, _, _, cx| this.disconnect(cx))).into_any_element()
                                } else {
                                    quick_btn("wda-connect", "Connect", !self.connecting, hover, theme.accent, cx.listener(|this, _, _, cx| this.connect(cx))).into_any_element()
                                })
                            })
                            .child(
                                div()
                                    .id("wda-close")
                                    .size(px(22.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.0))
                                    .hover(move |s| s.bg(hover))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.shutdown();
                                        cx.emit(WdaViewEvent::Close);
                                    }))
                                    .child(icon(Icon::Close, 12.0, theme.text_muted)),
                            ),
                    ),
            )
            // Tabs
            .child(
                div()
                    .h(px(28.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border_hairline)
                    .child(tab_btn("wda-tab-screen", "Screen", self.tab == WdaTab::Screen, &theme, &fonts, cx.listener(|this, _, _, cx| {
                        this.tab = WdaTab::Screen;
                        cx.global_mut::<AppState>()
                            .update_session(|s| s.wda_tab = WdaTab::Screen.id().to_owned());
                        cx.notify();
                    })))
                    .child(tab_btn("wda-tab-apps", "Apps & idevice", self.tab == WdaTab::Apps, &theme, &fonts, cx.listener(|this, _, _, cx| {
                        this.tab = WdaTab::Apps;
                        cx.global_mut::<AppState>()
                            .update_session(|s| s.wda_tab = WdaTab::Apps.id().to_owned());
                        if this.apps.is_empty() && this.device_id.is_some() {
                            this.refresh_apps(cx);
                        }
                        cx.notify();
                    }))),
            )
            .child(body)
            .child(
                div()
                    .h(px(26.0))
                    .px(px(10.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .border_t_1()
                    .border_color(theme.border_hairline)
                    .font(fonts.tabular(FontWeight::NORMAL))
                    .text_size(px(10.5))
                    .text_color(if self.command_error.is_some() {
                        theme.danger
                    } else {
                        theme.text_muted
                    })
                    .child(div().truncate().child(self.status.clone()))
                    .child(div().flex_shrink_0().child(footer_right)),
            )
    }
}

fn seg_btn(
    id: &'static str,
    label: &'static str,
    active: bool,
    theme: &crate::app::theme::Theme,
    fonts: &crate::app::theme::Fonts,
    hover: Hsla,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .h(px(18.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .rounded(px(4.0))
        .bg(if active {
            theme.bg_selected.into()
        } else {
            Hsla::transparent_black()
        })
        .hover(move |s| s.bg(hover))
        .font(fonts.ui(FontWeight::MEDIUM))
        .text_size(px(10.5))
        .text_color(if active {
            theme.text_primary
        } else {
            theme.text_muted
        })
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
}

fn seg_icon_btn(
    id: &'static str,
    glyph: Icon,
    label: &'static str,
    active: bool,
    theme: &crate::app::theme::Theme,
    fonts: &crate::app::theme::Fonts,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover: Hsla = theme.bg_hover.into();
    let fg = if active {
        theme.text_primary
    } else {
        theme.text_muted
    };
    div()
        .id(id)
        .h(px(20.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .rounded(px(4.0))
        .bg(if active {
            theme.bg_selected.into()
        } else {
            Hsla::transparent_black()
        })
        .hover(move |s| s.bg(hover))
        .font(fonts.ui(FontWeight::MEDIUM))
        .text_size(px(10.5))
        .text_color(fg)
        .cursor_pointer()
        .on_click(on_click)
        .child(icon(glyph, 11.5, fg))
        .child(label)
}

fn tab_btn(
    id: &'static str,
    label: &'static str,
    active: bool,
    theme: &crate::app::theme::Theme,
    fonts: &crate::app::theme::Fonts,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover: Hsla = theme.bg_hover.into();
    div()
        .id(id)
        .flex_1()
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .font(fonts.ui(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        }))
        .text_size(px(11.5))
        .text_color(if active {
            theme.text_primary
        } else {
            theme.text_muted
        })
        .bg(if active {
            theme.bg_canvas
        } else {
            theme.bg_sidebar
        })
        .border_b_2()
        .border_color(if active {
            theme.accent.into()
        } else {
            Hsla::transparent_black()
        })
        .hover(move |s| s.bg(hover))
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
}

fn quick_btn(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    hover: Hsla,
    color: gpui::Rgba,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px(px(7.0))
        .py(px(3.0))
        .rounded(px(4.0))
        .text_size(px(11.0))
        .text_color(if enabled {
            Hsla::from(color)
        } else {
            Hsla::from(color).opacity(0.4)
        })
        .when(enabled, |el| {
            el.hover(move |s| s.bg(hover))
                .cursor_pointer()
                .on_click(on_click)
        })
        .child(label)
}

fn quick_icon_btn(
    id: &'static str,
    glyph: Icon,
    label: &'static str,
    enabled: bool,
    hover: Hsla,
    color: gpui::Rgba,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let fg = if enabled {
        Hsla::from(color)
    } else {
        Hsla::from(color).opacity(0.4)
    };
    div()
        .id(id)
        .px(px(6.0))
        .py(px(3.0))
        .rounded(px(4.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(10.5))
        .text_color(fg)
        .when(enabled, |el| {
            el.hover(move |s| s.bg(hover))
                .cursor_pointer()
                .on_click(on_click)
        })
        .child(icon(glyph, 11.5, fg))
        .child(label)
}
