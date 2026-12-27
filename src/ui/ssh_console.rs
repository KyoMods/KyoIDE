use gpui::prelude::FluentBuilder;
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, Render, ScrollDelta, ScrollEvent,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use zeroize::Zeroizing;

use crate::app::app_state::AppState;
use crate::ui::components::{Button, ButtonVariant};
use crate::vm::ssh_terminal::{TermCell, TermColor, TermScreen};

#[derive(Debug, Clone)]
pub enum SshConsoleEvent {
    Connect,
    Disconnect,
    RawInput(Zeroizing<Vec<u8>>),
    ReviewLicense,
    AcceptLicense,
}

const ROW_HEIGHT: f32 = 17.5;
const VISIBLE_ROWS: usize = 14;

/// Native JetBrains-style interactive terminal for `Anathema SSH`.
/// Keystrokes go straight to the remote `ssh -tt` PTY so shells, editing,
/// and no-echo `sudo` password prompts behave exactly like a real terminal.
pub struct SshConsoleView {
    focus_handle: FocusHandle,
    screen: TermScreen,
    scroll_offset: usize,
    pub connected: bool,
    pub connecting: bool,
    pub endpoint: Option<String>,
    pub license_pending: bool,
    pub needs_focus: bool,
}

impl SshConsoleView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            screen: TermScreen::new(120, VISIBLE_ROWS),
            scroll_offset: 0,
            connected: false,
            connecting: false,
            endpoint: None,
            license_pending: false,
            needs_focus: false,
        }
    }

    pub fn feed_bytes(&mut self, data: &[u8], cx: &mut Context<Self>) {
        self.screen.feed_bytes(data);
        self.scroll_offset = 0;
        cx.notify();
    }

    pub fn push_status_line(&mut self, msg: impl AsRef<str>, cx: &mut Context<Self>) {
        let mut buf = Vec::with_capacity(msg.as_ref().len() + 2);
        buf.extend_from_slice(msg.as_ref().as_bytes());
        buf.extend_from_slice(b"\r\n");
        self.screen.feed_bytes(&buf);
        self.scroll_offset = 0;
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.screen.clear();
        self.scroll_offset = 0;
        cx.notify();
    }

    fn send_raw(&self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if !bytes.is_empty() {
            cx.emit(SshConsoleEvent::RawInput(Zeroizing::new(bytes)));
        }
    }

    fn handle_key_down(
        &mut self,
        ev: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.connected {
            return;
        }
        let key = ev.keystroke.key.as_str();
        let mods = &ev.keystroke.modifiers;

        if mods.control && key.eq_ignore_ascii_case("v") {
            if let Some(item) = cx.read_from_clipboard()
                && let Some(text) = item.text()
            {
                self.send_raw(text.into_bytes(), cx);
            }
            cx.stop_propagation();
            return;
        }
        if mods.control && !mods.alt && !mods.platform {
            if key.len() == 1 {
                let b = key.as_bytes()[0].to_ascii_lowercase();
                if (b'a'..=b'z').contains(&b) {
                    self.send_raw(vec![b - b'a' + 1], cx);
                    cx.stop_propagation();
                    return;
                }
            }
            match key {
                "[" => {
                    self.send_raw(vec![0x1b], cx);
                    cx.stop_propagation();
                    return;
                }
                "\\" => {
                    self.send_raw(vec![0x1c], cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        let seq: Option<&[u8]> = match key {
            "enter" => Some(b"\r"),
            "backspace" => Some(&[0x7f]),
            "tab" => Some(b"\t"),
            "escape" => Some(&[0x1b]),
            "space" => Some(b" "),
            "up" => Some(b"\x1b[A"),
            "down" => Some(b"\x1b[B"),
            "right" => Some(b"\x1b[C"),
            "left" => Some(b"\x1b[D"),
            "home" => Some(b"\x1b[H"),
            "end" => Some(b"\x1b[F"),
            "delete" => Some(b"\x1b[3~"),
            "pageup" => Some(b"\x1b[5~"),
            "pagedown" => Some(b"\x1b[6~"),
            _ => None,
        };
        if let Some(bytes) = seq {
            self.send_raw(bytes.to_vec(), cx);
            cx.stop_propagation();
            return;
        }
        if let Some(ref ch) = ev.keystroke.key_char {
            if !ch.is_empty() && !ch.chars().any(|c| c.is_control()) {
                self.send_raw(ch.as_bytes().to_vec(), cx);
                cx.stop_propagation();
            }
        } else if key.chars().count() == 1 && !key.chars().any(|c| c.is_control()) {
            let s = if mods.shift {
                key.to_uppercase()
            } else {
                key.to_owned()
            };
            self.send_raw(s.into_bytes(), cx);
            cx.stop_propagation();
        }
    }

    fn handle_scroll(&mut self, ev: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let dy = match ev.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / ROW_HEIGHT,
        };
        let (lines, _, _) = self.screen.snapshot();
        let max_off = lines.len().saturating_sub(VISIBLE_ROWS);
        if dy > 0.0 {
            self.scroll_offset = (self.scroll_offset + dy.ceil() as usize).min(max_off);
        } else if dy < 0.0 {
            self.scroll_offset = self
                .scroll_offset
                .saturating_sub((-dy).ceil() as usize);
        }
        cx.notify();
    }

    fn ansi_color(fg: TermColor, theme: &crate::app::theme::Theme) -> Hsla {
        match fg {
            TermColor::Default => theme.text_primary.into(),
            TermColor::Ansi(0) => theme.text_muted.into(),
            TermColor::Ansi(1) | TermColor::Ansi(9) => theme.danger.into(),
            TermColor::Ansi(2) | TermColor::Ansi(10) => gpui::rgb(0x7ca682).into(),
            TermColor::Ansi(3) | TermColor::Ansi(11) => theme.caution.into(),
            TermColor::Ansi(4) | TermColor::Ansi(12) => theme.accent.into(),
            TermColor::Ansi(5) | TermColor::Ansi(13) => gpui::rgb(0xc698e8).into(),
            TermColor::Ansi(6) | TermColor::Ansi(14) => gpui::rgb(0x6eb8c9).into(),
            TermColor::Ansi(7) | TermColor::Ansi(15) => theme.text_primary.into(),
            TermColor::Ansi(8) => theme.text_muted.into(),
            TermColor::Ansi(_) => theme.text_primary.into(),
        }
    }

    fn render_line(
        row_cells: &[TermCell],
        cursor_col: Option<usize>,
        focused: bool,
        theme: &crate::app::theme::Theme,
        mono: &gpui::Font,
    ) -> gpui::AnyElement {
        let mut children: Vec<gpui::AnyElement> = Vec::new();
        if let Some(col) = cursor_col {
            let before_end = col.min(row_cells.len());
            for span in TermScreen::cells_to_spans(&row_cells[..before_end]) {
                let mut el = div()
                    .text_color(Self::ansi_color(span.fg, theme))
                    .child(span.text);
                if span.dim {
                    el = el.opacity(0.6);
                }
                children.push(el.into_any_element());
            }
            if before_end < col {
                children.push(
                    div()
                        .child(" ".repeat(col - before_end))
                        .into_any_element(),
                );
            }
            let cursor_ch = row_cells
                .get(col)
                .map(|c| c.ch.to_string())
                .unwrap_or_else(|| " ".to_owned());
            let cursor_el = if focused {
                div()
                    .bg(theme.text_primary)
                    .text_color(theme.bg_canvas)
                    .child(cursor_ch)
            } else {
                div()
                    .border_1()
                    .border_color(theme.text_muted)
                    .child(cursor_ch)
            };
            children.push(cursor_el.into_any_element());

            if col + 1 < row_cells.len() {
                for span in TermScreen::cells_to_spans(&row_cells[col + 1..]) {
                    let mut el = div()
                        .text_color(Self::ansi_color(span.fg, theme))
                        .child(span.text);
                    if span.dim {
                        el = el.opacity(0.6);
                    }
                    children.push(el.into_any_element());
                }
            }
        } else {
            for span in TermScreen::cells_to_spans(row_cells) {
                let mut el = div()
                    .text_color(Self::ansi_color(span.fg, theme))
                    .child(span.text);
                if span.dim {
                    el = el.opacity(0.6);
                }
                children.push(el.into_any_element());
            }
        }

        div()
            .flex()
            .flex_row()
            .items_center()
            .h(px(ROW_HEIGHT))
            .w_full()
            .font(mono.clone())
            .text_size(px(12.0))
            .whitespace_nowrap()
            .children(children)
            .into_any_element()
    }
}

impl Focusable for SshConsoleView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<SshConsoleEvent> for SshConsoleView {}

impl Render for SshConsoleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.needs_focus {
            self.needs_focus = false;
            window.focus(&self.focus_handle, cx);
        }
        let focused = self.focus_handle.is_focused(window);
        let (theme, fonts) = {
            let s = cx.global::<AppState>();
            (s.theme, s.fonts.clone())
        };
        let mono = fonts.mono(FontWeight::NORMAL);
        let entity = cx.entity().clone();
        let ent_conn = entity.clone();
        let ent_clear = entity.clone();
        let ent_int = entity.clone();
        let ent_rev = entity.clone();
        let ent_acc = entity.clone();

        let status_text = if self.connected {
            format!(
                "Connected · {}",
                self.endpoint.as_deref().unwrap_or("127.0.0.1:2222")
            )
        } else if self.connecting {
            "Connecting...".to_owned()
        } else {
            "Disconnected".to_owned()
        };
        let connected = self.connected;
        let connecting = self.connecting;

        let (all_lines, cur_abs_row, cur_col) = self.screen.snapshot();
        let total = all_lines.len();
        let max_off = total.saturating_sub(VISIBLE_ROWS);
        let eff_off = self.scroll_offset.min(max_off);
        let end = total.saturating_sub(eff_off);
        let start = end.saturating_sub(VISIBLE_ROWS);

        let rendered_rows: Vec<_> = all_lines[start..end]
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let abs_idx = start + i;
                let cursor = (connected && abs_idx == cur_abs_row).then_some(cur_col);
                Self::render_line(row, cursor, focused, &theme, &mono)
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.bg_canvas)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(28.0))
                    .px(px(12.0))
                    .border_b_1()
                    .border_color(theme.border_hairline)
                    .font(fonts.tabular(FontWeight::NORMAL))
                    .text_size(px(11.0))
                    .text_color(if connected {
                        theme.text_secondary
                    } else {
                        theme.text_muted
                    })
                    .child(status_text)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .when(connected, |el| {
                                el.child(
                                    div()
                                        .id("ssh-term-ctrl-c")
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .hover(|s| s.bg(theme.bg_hover))
                                        .cursor_pointer()
                                        .text_color(theme.text_muted)
                                        .on_click(move |_, _, cx| {
                                            ent_int.update(cx, |this, cx| {
                                                this.send_raw(vec![0x03], cx);
                                            });
                                        })
                                        .child("Ctrl+C"),
                                )
                            })
                            .child(
                                div()
                                    .id("ssh-term-clear")
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .hover(|s| s.bg(theme.bg_hover))
                                    .cursor_pointer()
                                    .text_color(theme.text_muted)
                                    .on_click(move |_, _, cx| {
                                        ent_clear.update(cx, |this, cx| this.clear(cx));
                                    })
                                    .child("Clear"),
                            )
                            .child(
                                div()
                                    .id("ssh-term-conn")
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .hover(|s| s.bg(theme.bg_hover))
                                    .cursor_pointer()
                                    .text_color(theme.text_secondary)
                                    .on_click(move |_, _, cx| {
                                        ent_conn.update(cx, |this, cx| {
                                            if this.connected || this.connecting {
                                                cx.emit(SshConsoleEvent::Disconnect);
                                            } else {
                                                cx.emit(SshConsoleEvent::Connect);
                                            }
                                        });
                                    })
                                    .child(if connected || connecting {
                                        "Disconnect"
                                    } else {
                                        "Connect"
                                    }),
                            ),
                    ),
            )
            .when(self.license_pending, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .px(px(12.0))
                        .py(px(6.0))
                        .bg(theme.bg_inset)
                        .border_b_1()
                        .border_color(theme.border_hairline)
                        .child(
                            div()
                                .font(fonts.ui(FontWeight::NORMAL))
                                .text_size(px(11.5))
                                .text_color(theme.caution)
                                .child("Xcode license agreement required — type your macOS sudo password right in the terminal when prompted."),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    Button::new("ssh-lic-review")
                                        .label("Review license")
                                        .on_click(move |_, _, cx| {
                                            ent_rev.update(cx, |this, cx| {
                                                this.needs_focus = true;
                                                cx.emit(SshConsoleEvent::ReviewLicense);
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("ssh-lic-accept")
                                        .label("Accept & run")
                                        .variant(ButtonVariant::Primary)
                                        .on_click(move |_, _, cx| {
                                            ent_acc.update(cx, |this, cx| {
                                                this.needs_focus = true;
                                                cx.emit(SshConsoleEvent::AcceptLicense);
                                            });
                                        }),
                                ),
                        ),
                )
            })
            .child(
                div()
                    .id("ssh-term-surface")
                    .track_focus(&self.focus_handle)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .overflow_hidden()
                    .cursor_text()
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }))
                    .on_key_down(cx.listener(Self::handle_key_down))
                    .on_scroll(cx.listener(Self::handle_scroll))
                    .flex()
                    .flex_col()
                    .children(rendered_rows),
            )
    }
}
