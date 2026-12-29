use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    App, Bounds, Context, Corners, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement,
    ParentElement, Render, StatefulInteractiveElement, Styled, Window, canvas, div, point, px,
    size,
};
use image::{Frame, RgbaImage};
use smallvec::smallvec;
use tokio_util::sync::CancellationToken;

use crate::app::app_state::AppState;
use crate::app::tokio_bridge::GlobalTokio;
use crate::runtime::cancellation::TaskSlot;
use crate::types::{HostPath, ToastKind, ToastMessage};
use crate::ui::components::{Button, ButtonVariant};
use crate::ui::icon::{Icon, icon};
use crate::vm::controller::AnathemaVmConfig;
use crate::vm::simulator::{SimDevice, SimulatorEvent, SimulatorSession, run_simulator_stream};

const STREAM_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub enum SimulatorViewEvent {
    Close,
    OpenInteractiveVnc { udid: Option<String> },
    OpenVmPanel,
    Toast(ToastMessage),
}

/// Docked right-hand iOS Simulator pane mirroring the guest macOS VM's booted
/// `CoreSimulator` LCD screen over pooled SSH, with one-click handoff to full
/// interactive `Simulator.app` inside KyoIDE's VNC viewer.
pub struct SimulatorView {
    devices: Vec<SimDevice>,
    selected_idx: usize,
    vm_alive: bool,
    busy: bool,
    streaming: bool,
    status: String,
    error: Option<String>,
    fb_size: (u32, u32),
    current_image: Option<Arc<gpui::RenderImage>>,
    previous_image: Option<Arc<gpui::RenderImage>>,
    last_png: Option<Vec<u8>>,
    stream_cancel: Option<CancellationToken>,
    op_cancel: Option<CancellationToken>,
}

impl SimulatorView {
    pub fn new(vm_alive: bool, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            devices: Vec::new(),
            selected_idx: 0,
            vm_alive,
            busy: false,
            streaming: false,
            status: if vm_alive {
                "Loading devices...".to_owned()
            } else {
                "VM stopped".to_owned()
            },
            error: None,
            fb_size: (0, 0),
            current_image: None,
            previous_image: None,
            last_png: None,
            stream_cancel: None,
            op_cancel: None,
        };
        if vm_alive {
            this.refresh_devices(cx);
        }
        this
    }

    pub fn set_vm_alive(&mut self, alive: bool, cx: &mut Context<Self>) {
        if self.vm_alive == alive {
            return;
        }
        self.vm_alive = alive;
        if alive {
            self.error = None;
            self.refresh_devices(cx);
        } else {
            self.stop_stream(cx);
            self.devices.clear();
            self.selected_idx = 0;
            self.fb_size = (0, 0);
            self.last_png = None;
            if let Some(old) = self.current_image.take() {
                self.previous_image = Some(old);
            }
            self.status = "VM stopped".to_owned();
            cx.notify();
        }
    }

    pub fn selected_device(&self) -> Option<&SimDevice> {
        self.devices.get(self.selected_idx)
    }

    fn session(cx: &App) -> Option<Arc<SimulatorSession>> {
        let state = cx.global::<AppState>();
        let cfg: AnathemaVmConfig = state.config.vm.clone()?;
        let known_hosts = state
            .config_store
            .as_ref()?
            .config_dir()
            .join("known_hosts")
            .0;
        Some(Arc::new(SimulatorSession::from_vm_config(&cfg, known_hosts)))
    }

    pub fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        let Some(session) = Self::session(cx) else {
            self.error = Some("Configure Anathema VM first.".to_owned());
            self.status = "VM unconfigured".to_owned();
            cx.notify();
            return;
        };
        if let Some(prev) = self.op_cancel.take() {
            prev.cancel();
        }
        let cancel = CancellationToken::new();
        self.op_cancel = Some(cancel.clone());
        self.busy = true;
        self.error = None;
        self.status = "Querying simctl...".to_owned();
        cx.notify();

        let (tx, rx) = flume::bounded::<Result<Vec<SimDevice>, String>>(1);
        GlobalTokio::spawn_detached(cx, async move {
            let res = session
                .list_devices(cancel)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send_async(res).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(res) = rx.recv_async().await {
                let _ = this.update(cx, |view, cx| {
                    view.busy = false;
                    match res {
                        Ok(list) => {
                            let prev_udid = view.selected_device().map(|d| d.udid.clone());
                            view.devices = list;
                            if let Some(prev) = prev_udid
                                && let Some(idx) = view.devices.iter().position(|d| d.udid == prev)
                            {
                                view.selected_idx = idx;
                            } else {
                                view.selected_idx = 0;
                            }
                            if let Some(dev) = view.selected_device().cloned() {
                                view.status = dev.state.clone();
                                view.error = None;
                                if dev.is_booted() && !view.streaming {
                                    view.start_stream(cx);
                                }
                            } else {
                                view.status = "No simulators".to_owned();
                                view.error = Some(
                                    "No available simulator runtimes found inside the VM."
                                        .to_owned(),
                                );
                            }
                        }
                        Err(msg) => {
                            view.status = "Error".to_owned();
                            view.error = Some(msg);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn boot_selected(&mut self, cx: &mut Context<Self>) {
        let Some(dev) = self.selected_device().cloned() else {
            return;
        };
        let Some(session) = Self::session(cx) else {
            return;
        };
        self.busy = true;
        self.error = None;
        self.status = format!("Booting {}...", dev.name);
        cx.notify();

        let udid = dev.udid;
        let (tx, rx) = flume::bounded::<Result<(), String>>(1);
        let cancel = CancellationToken::new();
        self.op_cancel = Some(cancel.clone());
        GlobalTokio::spawn_detached(cx, async move {
            let res = session.boot(&udid, cancel).await.map_err(|e| e.to_string());
            let _ = tx.send_async(res).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(res) = rx.recv_async().await {
                let _ = this.update(cx, |view, cx| {
                    view.busy = false;
                    match res {
                        Ok(()) => {
                            if let Some(d) = view.devices.get_mut(view.selected_idx) {
                                d.state = "Booted".to_owned();
                            }
                            view.status = "Booted".to_owned();
                            view.start_stream(cx);
                        }
                        Err(msg) => {
                            view.status = "Boot failed".to_owned();
                            view.error = Some(msg);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn shutdown_selected(&mut self, cx: &mut Context<Self>) {
        let Some(dev) = self.selected_device().cloned() else {
            return;
        };
        let Some(session) = Self::session(cx) else {
            return;
        };
        self.stop_stream(cx);
        self.busy = true;
        self.status = format!("Stopping {}...", dev.name);
        cx.notify();

        let udid = dev.udid;
        let (tx, rx) = flume::bounded::<Result<(), String>>(1);
        let cancel = CancellationToken::new();
        self.op_cancel = Some(cancel.clone());
        GlobalTokio::spawn_detached(cx, async move {
            let res = session
                .shutdown(&udid, cancel)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send_async(res).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(res) = rx.recv_async().await {
                let _ = this.update(cx, |view, cx| {
                    view.busy = false;
                    match res {
                        Ok(()) => {
                            if let Some(d) = view.devices.get_mut(view.selected_idx) {
                                d.state = "Shutdown".to_owned();
                            }
                            view.fb_size = (0, 0);
                            view.last_png = None;
                            if let Some(old) = view.current_image.take() {
                                view.previous_image = Some(old);
                            }
                            view.status = "Shutdown".to_owned();
                        }
                        Err(msg) => {
                            view.error = Some(msg);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn start_stream(&mut self, cx: &mut Context<Self>) {
        let Some(dev) = self.selected_device().cloned() else {
            return;
        };
        let Some(session) = Self::session(cx) else {
            return;
        };
        if let Some(prev) = self.stream_cancel.take() {
            prev.cancel();
        }
        let (_, cancel) = cx
            .global::<AppState>()
            .cancellations
            .replace_slot(TaskSlot::SimulatorStream);
        self.stream_cancel = Some(cancel.clone());
        self.streaming = true;
        self.error = None;
        self.status = "Streaming...".to_owned();
        cx.notify();

        let (ev_tx, ev_rx) = flume::bounded::<SimulatorEvent>(2);
        GlobalTokio::spawn_detached(cx, async move {
            run_simulator_stream(session, dev.udid, STREAM_INTERVAL, ev_tx, cancel).await;
        });
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = ev_rx.recv_async().await {
                let alive = this.update(cx, |view, cx| match ev {
                    SimulatorEvent::Frame {
                        width,
                        height,
                        png_bytes,
                        bgra,
                    } => {
                        if let Some(buf) = RgbaImage::from_raw(width, height, bgra) {
                            let img = Arc::new(gpui::RenderImage::new(smallvec![Frame::new(buf)]));
                            if let Some(old) = view.current_image.replace(img) {
                                view.previous_image = Some(old);
                            }
                            view.fb_size = (width, height);
                            view.last_png = Some(png_bytes);
                            view.status = format!("{width}×{height}");
                            view.error = None;
                            cx.notify();
                        }
                    }
                    SimulatorEvent::Error(msg) => {
                        view.error = Some(msg);
                        cx.notify();
                    }
                    SimulatorEvent::Stopped => {
                        view.streaming = false;
                        if view.error.is_none() {
                            view.status = view
                                .selected_device()
                                .map(|d| d.state.clone())
                                .unwrap_or_else(|| "Paused".to_owned());
                        }
                        cx.notify();
                    }
                    SimulatorEvent::Devices(_) | SimulatorEvent::Status(_) => {}
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn stop_stream(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.stream_cancel.take() {
            cancel.cancel();
        }
        if self.streaming {
            self.streaming = false;
            self.status = self
                .selected_device()
                .map(|d| d.state.clone())
                .unwrap_or_else(|| "Paused".to_owned());
            cx.notify();
        }
    }

    fn cycle_device(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.devices.is_empty() {
            return;
        }
        self.stop_stream(cx);
        let len = self.devices.len() as isize;
        self.selected_idx = ((self.selected_idx as isize + delta).rem_euclid(len)) as usize;
        self.fb_size = (0, 0);
        self.last_png = None;
        if let Some(old) = self.current_image.take() {
            self.previous_image = Some(old);
        }
        self.error = None;
        if let Some(dev) = self.selected_device().cloned() {
            self.status = dev.state.clone();
            if dev.is_booted() {
                self.start_stream(cx);
            }
        }
        cx.notify();
    }

    fn save_screenshot(&mut self, cx: &mut Context<Self>) {
        let Some(png) = self.last_png.clone() else {
            return;
        };
        let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let dir = directories::UserDirs::new()
            .and_then(|u| u.picture_dir().map(|p| HostPath(p.to_path_buf())))
            .or_else(|| directories::UserDirs::new().map(|u| HostPath(u.home_dir().to_path_buf())))
            .unwrap_or_else(|| HostPath(std::path::PathBuf::from(".")));
        let dest = dir.join(format!("KyoIDE-sim-{ts}.png"));
        let (tx, rx) = flume::bounded::<Result<HostPath, String>>(1);
        GlobalTokio::spawn_detached(cx, async move {
            let res = tokio::task::spawn_blocking(move || {
                if let Some(parent) = dest.as_path().parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::write(dest.as_path(), &png).map_err(|e| e.to_string())?;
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
                        Ok(path) => ToastMessage {
                            id: 0,
                            kind: ToastKind::Success,
                            title: "Screenshot saved".to_owned(),
                            detail: Some(path.to_lossy_string()),
                        },
                        Err(err) => ToastMessage {
                            id: 0,
                            kind: ToastKind::Error,
                            title: "Screenshot failed".to_owned(),
                            detail: Some(err),
                        },
                    };
                    cx.emit(SimulatorViewEvent::Toast(toast));
                });
            }
        })
        .detach();
    }

    pub fn shutdown_tasks(&mut self) {
        if let Some(cancel) = self.stream_cancel.take() {
            cancel.cancel();
        }
        if let Some(cancel) = self.op_cancel.take() {
            cancel.cancel();
        }
    }
}

impl Drop for SimulatorView {
    fn drop(&mut self) {
        self.shutdown_tasks();
    }
}

impl EventEmitter<SimulatorViewEvent> for SimulatorView {}

impl Render for SimulatorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(old) = self.previous_image.take() {
            cx.drop_image(old, Some(window));
        }

        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };
        let hover: Hsla = theme.bg_hover.into();
        let selected = self.selected_device().cloned();
        let is_booted = selected.as_ref().is_some_and(SimDevice::is_booted);
        let status_dot = if self.streaming && self.error.is_none() {
            theme.success
        } else if self.busy || is_booted {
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
        let entity_vnc = cx.entity().clone();
        let entity_vm = cx.entity().clone();
        let entity_boot = cx.entity().clone();
        let udid_for_vnc = selected.as_ref().map(|d| d.udid.clone());

        div()
            .id("simulator-pane")
            .w(px(336.0))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(theme.bg_sidebar)
            .border_l_1()
            .border_color(theme.border_hairline)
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
                            .child(icon(Icon::Smartphone, 13.0, theme.text_secondary))
                            .child(
                                div()
                                    .font(fonts.ui(FontWeight::MEDIUM))
                                    .text_size(px(12.0))
                                    .text_color(theme.text_primary)
                                    .child("Simulator"),
                            )
                            .child(div().size(px(6.0)).rounded_full().bg(status_dot)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .id("sim-open-vnc")
                                    .h(px(22.0))
                                    .px(px(7.0))
                                    .flex()
                                    .items_center()
                                    .rounded(px(4.0))
                                    .bg(theme.bg_badge)
                                    .hover(move |s| s.bg(hover))
                                    .cursor_pointer()
                                    .font(fonts.ui(FontWeight::MEDIUM))
                                    .text_size(px(11.0))
                                    .text_color(theme.text_secondary)
                                    .on_click(move |_, _, cx| {
                                        let udid = udid_for_vnc.clone();
                                        entity_vnc.update(cx, |_, cx| {
                                            cx.emit(SimulatorViewEvent::OpenInteractiveVnc {
                                                udid,
                                            });
                                        });
                                    })
                                    .child("Full VNC"),
                            )
                            .child(
                                div()
                                    .id("sim-close")
                                    .size(px(22.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.0))
                                    .hover(move |s| s.bg(hover))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.shutdown_tasks();
                                        cx.emit(SimulatorViewEvent::Close);
                                    }))
                                    .child(icon(Icon::Close, 12.0, theme.text_muted)),
                            ),
                    ),
            )
            // Device selector & power controls
            .child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .flex_shrink_0()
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
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .id("sim-prev")
                                    .size(px(20.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.0))
                                    .hover(move |s| s.bg(hover))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cycle_device(-1, cx);
                                    }))
                                    .child(icon(Icon::ChevronLeft, 12.0, theme.text_muted)),
                            )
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
                                            .child(
                                                selected
                                                    .as_ref()
                                                    .map(|d| d.name.clone())
                                                    .unwrap_or_else(|| "No simulator".to_owned()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .font(fonts.tabular(FontWeight::NORMAL))
                                            .text_size(px(10.5))
                                            .text_color(theme.text_muted)
                                            .child(
                                                selected
                                                    .as_ref()
                                                    .map(|d| format!("{} · {}", d.runtime, d.state))
                                                    .unwrap_or_else(|| self.status.clone()),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .id("sim-next")
                                    .size(px(20.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.0))
                                    .hover(move |s| s.bg(hover))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cycle_device(1, cx);
                                    }))
                                    .child(icon(Icon::ChevronRight, 12.0, theme.text_muted)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("sim-refresh")
                                    .size(px(22.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.0))
                                    .hover(move |s| s.bg(hover))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_devices(cx);
                                    }))
                                    .child(icon(Icon::Refresh, 12.0, theme.text_muted)),
                            )
                            .when(self.vm_alive && selected.is_some(), |el| {
                                el.child(if is_booted {
                                    Button::new("sim-stop")
                                        .label("Stop")
                                        .disabled(self.busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.shutdown_selected(cx);
                                        }))
                                        .into_any_element()
                                } else {
                                    Button::new("sim-boot")
                                        .label("Boot")
                                        .variant(ButtonVariant::Primary)
                                        .disabled(self.busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.boot_selected(cx);
                                        }))
                                        .into_any_element()
                                })
                            }),
                    ),
            )
            // Viewport
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p(px(12.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .bg(theme.bg_canvas)
                    .child(if has_image {
                        div()
                            .size_full()
                            .rounded(px(18.0))
                            .border_1()
                            .border_color(theme.border_strong)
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
                                        let fx = f32::from(bounds.origin.x) + (bw - fw) * 0.5;
                                        let fy = f32::from(bounds.origin.y) + (bh - fh) * 0.5;
                                        Bounds::new(point(px(fx), px(fy)), size(px(fw), px(fh)))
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
                                    },
                                )
                                .size_full(),
                            )
                            .into_any_element()
                    } else if !self.vm_alive {
                        div()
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
                                    .child("Anathema VM is stopped"),
                            )
                            .child(
                                div()
                                    .text_center()
                                    .font(fonts.ui(FontWeight::NORMAL))
                                    .text_size(px(11.5))
                                    .text_color(theme.text_muted)
                                    .child("Start the macOS VM to mirror the iOS Simulator or open it over interactive VNC."),
                            )
                            .child(
                                Button::new("sim-open-vm")
                                    .label("Open VM panel")
                                    .variant(ButtonVariant::Primary)
                                    .on_click(move |_, _, cx| {
                                        entity_vm.update(cx, |_, cx| {
                                            cx.emit(SimulatorViewEvent::OpenVmPanel);
                                        });
                                    }),
                            )
                            .into_any_element()
                    } else if let Some(err) = self.error.clone() {
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(8.0))
                            .p(px(16.0))
                            .child(
                                div()
                                    .font(fonts.ui(FontWeight::MEDIUM))
                                    .text_size(px(12.0))
                                    .text_color(theme.danger)
                                    .child("Simulator stream unavailable"),
                            )
                            .child(
                                div()
                                    .max_w(px(280.0))
                                    .font(fonts.mono(FontWeight::NORMAL))
                                    .text_size(px(10.5))
                                    .text_color(theme.text_secondary)
                                    .child(err),
                            )
                            .child(
                                Button::new("sim-retry")
                                    .label("Retry")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.selected_device().is_some_and(SimDevice::is_booted) {
                                            this.start_stream(cx);
                                        } else {
                                            this.refresh_devices(cx);
                                        }
                                    })),
                            )
                            .into_any_element()
                    } else {
                        let title = selected
                            .as_ref()
                            .map(|d| d.name.clone())
                            .unwrap_or_else(|| "Simulator".to_owned());
                        div()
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
                                    .child(if is_booted {
                                        "Waiting for frame..."
                                    } else {
                                        "Simulator shut down"
                                    }),
                            )
                            .child(
                                div()
                                    .text_center()
                                    .font(fonts.ui(FontWeight::NORMAL))
                                    .text_size(px(11.5))
                                    .text_color(theme.text_muted)
                                    .child(if is_booted {
                                        format!("Connecting LCD stream for {title}")
                                    } else {
                                        format!("Boot {title} to mirror its LCD screen here, or click Full VNC for mouse & keyboard control.")
                                    }),
                            )
                            .when(selected.is_some() && !is_booted, |el| {
                                el.child(
                                    Button::new("sim-boot-empty")
                                        .label("Boot simulator")
                                        .variant(ButtonVariant::Primary)
                                        .disabled(self.busy)
                                        .on_click(move |_, _, cx| {
                                            entity_boot.update(cx, |v, cx| v.boot_selected(cx));
                                        }),
                                )
                            })
                            .into_any_element()
                    }),
            )
            // Footer
            .child(
                div()
                    .h(px(30.0))
                    .px(px(10.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(theme.border_hairline)
                    .font(fonts.tabular(FontWeight::NORMAL))
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child(self.status.clone())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .when(self.vm_alive && is_booted, |row| {
                                row.child(
                                    div()
                                        .id("sim-stream-toggle")
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .hover(move |s| s.bg(hover))
                                        .cursor_pointer()
                                        .text_color(if self.streaming {
                                            theme.success
                                        } else {
                                            theme.text_secondary
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if this.streaming {
                                                this.stop_stream(cx);
                                            } else {
                                                this.start_stream(cx);
                                            }
                                        }))
                                        .child(if self.streaming { "Live" } else { "Stream" }),
                                )
                            })
                            .when(has_image, |row| {
                                row.child(
                                    div()
                                        .id("sim-save-shot")
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .hover(move |s| s.bg(hover))
                                        .cursor_pointer()
                                        .text_color(theme.text_secondary)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_screenshot(cx);
                                        }))
                                        .child("Shot"),
                                )
                            }),
                    ),
            )
    }
}
