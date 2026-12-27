use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, Bounds, Context, Corners, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent, Modifiers, ModifiersChangedEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point,
    Render, ScrollDelta, ScrollEvent, Styled, Window, canvas, div, point, px, size,
};
use image::{Frame, RgbaImage};
use smallvec::smallvec;
use tokio_util::sync::CancellationToken;

use crate::app::app_state::AppState;
use crate::app::tokio_bridge::GlobalTokio;
use crate::ui::components::{Button, ButtonVariant};
use crate::ui::icon::Icon;
use crate::vm::vnc_client::{VncEvent, VncInput, map_key_to_keysym, run_vnc_session};

#[derive(Debug, Clone)]
pub enum VncViewEvent {
    Close,
}

/// Embedded pure-Rust RFB `003.008` VNC viewer rendered directly as a GPUI GPU texture
/// (`RenderImage`, zero-copy BGRA) with 1:1 mouse, keyboard, and scroll forwarding.
pub struct VncView {
    focus_handle: FocusHandle,
    host: String,
    port: u16,
    status: String,
    connected: bool,
    typing: bool,
    fb_size: (u16, u16),
    current_image: Option<Arc<gpui::RenderImage>>,
    previous_image: Option<Arc<gpui::RenderImage>>,
    input_tx: Option<flume::Sender<VncInput>>,
    cancel: Option<CancellationToken>,
    button_mask: u8,
    held_mods: Modifiers,
    fit_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    blur_sub: Option<gpui::Subscription>,
    needs_focus: bool,
}

impl VncView {
    pub fn new(host: String, port: u16, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            host,
            port,
            status: "Connecting...".to_owned(),
            connected: false,
            typing: false,
            fb_size: (1280, 800),
            current_image: None,
            previous_image: None,
            input_tx: None,
            cancel: None,
            button_mask: 0,
            held_mods: Modifiers::default(),
            fit_bounds: Rc::new(Cell::new(None)),
            blur_sub: None,
            needs_focus: true,
        };
        this.connect(cx);
        this
    }

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        if let Some(prev) = self.cancel.take() {
            prev.cancel();
        }
        let cancel = CancellationToken::new();
        self.cancel = Some(cancel.clone());
        let (in_tx, in_rx) = flume::bounded::<VncInput>(128);
        let (ev_tx, ev_rx) = flume::bounded::<VncEvent>(2);
        self.input_tx = Some(in_tx);
        self.status = format!("Connecting to {}:{}...", self.host, self.port);
        self.connected = false;

        let host = self.host.clone();
        let port = self.port;
        GlobalTokio::spawn_detached(cx, async move {
            run_vnc_session(host, port, in_rx, ev_tx, cancel).await;
        });

        cx.spawn(async move |this, cx| {
            while let Ok(ev) = ev_rx.recv_async().await {
                let alive = this.update(cx, |view, cx| match ev {
                    VncEvent::Connecting { endpoint } => {
                        view.status = format!("Connecting to {endpoint}...");
                        view.connected = false;
                        cx.notify();
                    }
                    VncEvent::Connected {
                        width,
                        height,
                        name: _,
                    } => {
                        view.fb_size = (width, height);
                        view.connected = true;
                        view.typing = false;
                        view.status = format!("{width}×{height}");
                        cx.notify();
                    }
                    VncEvent::Typing { active } => {
                        view.typing = active;
                        view.status = if active {
                            "Typing...".to_owned()
                        } else {
                            format!("{}×{}", view.fb_size.0, view.fb_size.1)
                        };
                        cx.notify();
                    }
                    VncEvent::Frame {
                        width,
                        height,
                        bgra,
                    } => {
                        if let Some(buf) = RgbaImage::from_raw(u32::from(width), u32::from(height), bgra) {
                            let img = Arc::new(gpui::RenderImage::new(smallvec![Frame::new(buf)]));
                            if let Some(old) = view.current_image.replace(img) {
                                view.previous_image = Some(old);
                            }
                            view.fb_size = (width, height);
                            view.connected = true;
                            cx.notify();
                        }
                    }
                    VncEvent::Disconnected { reason } => {
                        view.connected = false;
                        view.typing = false;
                        view.status = reason;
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

    pub fn shutdown(&mut self) {
        self.send_input(VncInput::ReleaseAll);
        self.held_mods = Modifiers::default();
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }

    fn map_pointer(&self, pos: Point<Pixels>) -> Option<(u16, u16)> {
        let fit = self.fit_bounds.get()?;
        let w = f32::from(fit.size.width);
        let h = f32::from(fit.size.height);
        if w <= 1.0 || h <= 1.0 {
            return None;
        }
        let rel_x = ((f32::from(pos.x) - f32::from(fit.origin.x)) / w).clamp(0.0, 1.0);
        let rel_y = ((f32::from(pos.y) - f32::from(fit.origin.y)) / h).clamp(0.0, 1.0);
        let gx = (rel_x * f32::from(self.fb_size.0.saturating_sub(1))).round() as u16;
        let gy = (rel_y * f32::from(self.fb_size.1.saturating_sub(1))).round() as u16;
        Some((gx, gy))
    }

    fn send_input(&self, inp: VncInput) {
        if let Some(ref tx) = self.input_tx {
            let _ = tx.try_send(inp);
        }
    }

    fn button_bit(button: MouseButton) -> u8 {
        match button {
            MouseButton::Left => 1,
            MouseButton::Middle => 2,
            MouseButton::Right => 4,
            _ => 0,
        }
    }

    fn handle_mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, _: &mut Context<Self>) {
        if let Some((x, y)) = self.map_pointer(ev.position) {
            self.send_input(VncInput::Pointer {
                x,
                y,
                button_mask: self.button_mask,
            });
        }
    }

    fn handle_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.button_mask |= Self::button_bit(ev.button);
        if let Some((x, y)) = self.map_pointer(ev.position) {
            self.send_input(VncInput::Pointer {
                x,
                y,
                button_mask: self.button_mask,
            });
        }
    }

    fn handle_mouse_up(&mut self, ev: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.button_mask &= !Self::button_bit(ev.button);
        if let Some((x, y)) = self.map_pointer(ev.position) {
            self.send_input(VncInput::Pointer {
                x,
                y,
                button_mask: self.button_mask,
            });
        }
    }

    fn handle_scroll(&mut self, ev: &ScrollEvent, _: &mut Window, _: &mut Context<Self>) {
        let Some((x, y)) = self.map_pointer(ev.position) else {
            return;
        };
        let dy = match ev.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / 16.0,
        };
        let bit = if dy > 0.0 {
            8 // scroll up
        } else if dy < 0.0 {
            16 // scroll down
        } else {
            return;
        };
        self.send_input(VncInput::Pointer {
            x,
            y,
            button_mask: self.button_mask | bit,
        });
        self.send_input(VncInput::Pointer {
            x,
            y,
            button_mask: self.button_mask,
        });
    }

    fn paste_clipboard(&mut self, cx: &App) {
        if let Some(item) = cx.read_from_clipboard()
            && let Some(text) = item.text()
            && !text.is_empty()
        {
            self.send_input(VncInput::TypeText(text));
        }
    }

    fn sync_modifiers(&mut self, new_mods: &Modifiers) {
        for (was, now, ks) in [
            (self.held_mods.shift, new_mods.shift, 0xffe1u32),
            (self.held_mods.control, new_mods.control, 0xffe3u32),
            (self.held_mods.alt, new_mods.alt, 0xffe9u32),
            (self.held_mods.platform, new_mods.platform, 0xffebu32),
        ] {
            if was != now {
                self.send_input(VncInput::Key {
                    keysym: ks,
                    down: now,
                });
            }
        }
        self.held_mods = *new_mods;
    }

    fn handle_modifiers_changed(
        &mut self,
        ev: &ModifiersChangedEvent,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.sync_modifiers(&ev.modifiers);
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let mods = &ev.keystroke.modifiers;
        if mods.control && mods.shift && key.eq_ignore_ascii_case("q") {
            cx.emit(VncViewEvent::Close);
            cx.stop_propagation();
            return;
        }
        // Type host clipboard directly into guest macOS so paste works without any guest agent.
        if (mods.control || mods.platform) && key.eq_ignore_ascii_case("v") {
            // Release held modifiers synchronously so `d` in pasted text never triggers Ctrl+D EOF.
            let cleared = Modifiers {
                shift: false,
                control: false,
                alt: false,
                platform: false,
                ..Modifiers::default()
            };
            self.sync_modifiers(&cleared);
            self.paste_clipboard(cx);
            cx.stop_propagation();
            return;
        }
        self.sync_modifiers(mods);
        if let Some(keysym) =
            map_key_to_keysym(key, ev.keystroke.key_char.as_deref(), mods.shift)
        {
            self.send_input(VncInput::Key { keysym, down: true });
            cx.stop_propagation();
        }
    }

    fn handle_key_up(&mut self, ev: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mods = &ev.keystroke.modifiers;
        if (mods.control || mods.platform) && ev.keystroke.key.eq_ignore_ascii_case("v") {
            cx.stop_propagation();
            return;
        }
        if let Some(keysym) = map_key_to_keysym(
            ev.keystroke.key.as_str(),
            ev.keystroke.key_char.as_deref(),
            mods.shift,
        ) {
            self.send_input(VncInput::Key {
                keysym,
                down: false,
            });
            cx.stop_propagation();
        }
        self.sync_modifiers(mods);
    }
}

impl Drop for VncView {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Focusable for VncView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<VncViewEvent> for VncView {}

impl Render for VncView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(old) = self.previous_image.take() {
            cx.drop_image(old, Some(window));
        }
        if self.blur_sub.is_none() {
            // Release all held keys/modifiers when leaving the VNC view (e.g. Alt+Tab / Super)
            // so macOS never gets stuck with Command/Option/Shift held down.
            self.blur_sub = Some(cx.on_blur(&self.focus_handle, window, |view, _, _| {
                if !view.typing {
                    view.send_input(VncInput::ReleaseAll);
                }
                view.held_mods = Modifiers::default();
            }));
        }
        if self.needs_focus {
            self.needs_focus = false;
            window.focus(&self.focus_handle, cx);
        }

        let (theme, fonts) = {
            let s = cx.global::<AppState>();
            (s.theme, s.fonts.clone())
        };
        let entity_close = cx.entity().clone();
        let entity_reconn = cx.entity().clone();
        let entity_paste = cx.entity().clone();
        let typing = self.typing;
        let image_opt = self.current_image.clone();
        let fb_w = f32::from(self.fb_size.0.max(1));
        let fb_h = f32::from(self.fb_size.1.max(1));
        let fit_cell = Rc::clone(&self.fit_bounds);

        div()
            .id("vnc-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .bg(theme.bg_scrim)
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.0))
            .child(
                div()
                    .id("vnc-card")
                    .track_focus(&self.focus_handle)
                    .occlude()
                    .on_key_down(cx.listener(Self::handle_key_down))
                    .on_key_up(cx.listener(Self::handle_key_up))
                    .on_modifiers_changed(cx.listener(Self::handle_modifiers_changed))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .size_full()
                    .rounded(theme.radius_lg())
                    .bg(theme.bg_canvas)
                    .border_1()
                    .border_color(theme.border_strong)
                    .shadow(theme.shadow_overlay())
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .h(px(38.0))
                            .px(px(14.0))
                            .flex_shrink_0()
                            .bg(theme.bg_window)
                            .border_b_1()
                            .border_color(theme.border_hairline)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .font(fonts.ui(FontWeight::MEDIUM))
                                            .text_size(px(12.5))
                                            .text_color(theme.text_primary)
                                            .child("Anathema screen"),
                                    )
                                    .child(
                                        div()
                                            .font(fonts.tabular(FontWeight::NORMAL))
                                            .text_size(px(11.0))
                                            .text_color(if self.connected {
                                                theme.text_secondary
                                            } else {
                                                theme.text_muted
                                            })
                                            .child(self.status.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(if typing {
                                        Button::new("vnc-stop-typing")
                                            .label("Stop")
                                            .on_click(move |_, _, cx| {
                                                entity_paste.update(cx, |v, cx| {
                                                    v.send_input(VncInput::ReleaseAll);
                                                    v.typing = false;
                                                    v.status = format!(
                                                        "{}×{}",
                                                        v.fb_size.0, v.fb_size.1
                                                    );
                                                    cx.notify();
                                                });
                                            })
                                            .into_any_element()
                                    } else {
                                        Button::new("vnc-paste")
                                            .label("Paste")
                                            .on_click(move |_, window, cx| {
                                                entity_paste.update(cx, |v, cx| {
                                                    window.focus(&v.focus_handle, cx);
                                                    v.paste_clipboard(cx);
                                                });
                                            })
                                            .into_any_element()
                                    })
                                    .child(
                                        Button::new("vnc-reconnect")
                                            .label("Reconnect")
                                            .on_click(move |_, _, cx| {
                                                entity_reconn.update(cx, |v, cx| v.connect(cx));
                                            }),
                                    )
                                    .child(
                                        Button::new("vnc-close")
                                            .variant(ButtonVariant::Ghost)
                                            .icon(Icon::Close)
                                            .on_click(move |_, _, cx| {
                                                entity_close.update(cx, |v, cx| {
                                                    v.shutdown();
                                                    cx.emit(VncViewEvent::Close);
                                                });
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("vnc-canvas-wrap")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .bg(theme.bg_canvas)
                            .on_mouse_move(cx.listener(Self::handle_mouse_move))
                            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
                            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
                            .on_mouse_down(MouseButton::Right, cx.listener(Self::handle_mouse_down))
                            .on_mouse_up(MouseButton::Right, cx.listener(Self::handle_mouse_up))
                            .on_mouse_down(MouseButton::Middle, cx.listener(Self::handle_mouse_down))
                            .on_mouse_up(MouseButton::Middle, cx.listener(Self::handle_mouse_up))
                            .on_scroll(cx.listener(Self::handle_scroll))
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
                                    },
                                )
                                .size_full(),
                            ),
                    ),
            )
    }
}
