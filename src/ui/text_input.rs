use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px,
};

use crate::app::app_state::AppState;
use crate::ui::icon::{Icon, icon};

#[derive(Debug, Clone)]
pub enum TextInputEvent {
    Changed(String),
    Submitted(String),
}

/// Lightweight native single-line text input backed by GPUI focus & key events.
/// Supports UTF-8 / Cyrillic typing, Backspace/Delete, cursor arrows, Home/End,
/// Ctrl+V clipboard paste, and Ctrl+A clear-on-type.
pub struct TextInput {
    id: SharedString,
    focus_handle: FocusHandle,
    value: String,
    cursor_char: usize,
    select_all: bool,
    placeholder: SharedString,
    leading_icon: Option<Icon>,
    monospace: bool,
    masked: bool,
}

impl TextInput {
    pub fn new(
        id: impl Into<SharedString>,
        initial: impl Into<String>,
        placeholder: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let val = initial.into();
        let len = val.chars().count();
        Self {
            id: id.into(),
            focus_handle: cx.focus_handle(),
            value: val,
            cursor_char: len,
            select_all: false,
            placeholder: placeholder.into(),
            leading_icon: None,
            monospace: false,
            masked: false,
        }
    }

    pub fn set_masked(&mut self, masked: bool, cx: &mut Context<Self>) {
        if self.masked != masked {
            self.masked = masked;
            cx.notify();
        }
    }

    pub fn set_placeholder(&mut self, placeholder: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.placeholder = placeholder.into();
        cx.notify();
    }

    pub fn with_icon(mut self, glyph: Icon) -> Self {
        self.leading_icon = Some(glyph);
        self
    }

    pub fn monospace(mut self) -> Self {
        self.monospace = true;
        self
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn set_value(&mut self, value: String, cx: &mut Context<Self>) {
        self.cursor_char = value.chars().count();
        self.select_all = false;
        self.value = value;
        cx.notify();
    }

    fn char_to_byte(&self, char_idx: usize) -> usize {
        self.value
            .char_indices()
            .nth(char_idx)
            .map_or(self.value.len(), |(b, _)| b)
    }

    fn insert_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let sanitized: String = text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
        if sanitized.is_empty() {
            return;
        }
        if self.select_all {
            self.value.clear();
            self.cursor_char = 0;
            self.select_all = false;
        }
        let byte_idx = self.char_to_byte(self.cursor_char);
        self.value.insert_str(byte_idx, &sanitized);
        self.cursor_char += sanitized.chars().count();
        cx.emit(TextInputEvent::Changed(self.value.clone()));
        cx.notify();
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;

        if mods.control && key.eq_ignore_ascii_case("a") {
            self.select_all = !self.value.is_empty();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if mods.control && key.eq_ignore_ascii_case("v") {
            if let Some(item) = cx.read_from_clipboard()
                && let Some(text) = item.text()
            {
                self.insert_text(&text, cx);
            }
            cx.stop_propagation();
            return;
        }
        if mods.control || mods.alt || mods.platform {
            return;
        }

        let char_len = self.value.chars().count();
        match key {
            "backspace" => {
                if self.select_all {
                    self.value.clear();
                    self.cursor_char = 0;
                    self.select_all = false;
                    cx.emit(TextInputEvent::Changed(self.value.clone()));
                } else if self.cursor_char > 0 {
                    let start = self.char_to_byte(self.cursor_char - 1);
                    let end = self.char_to_byte(self.cursor_char);
                    self.value.replace_range(start..end, "");
                    self.cursor_char -= 1;
                    cx.emit(TextInputEvent::Changed(self.value.clone()));
                }
                cx.notify();
                cx.stop_propagation();
            }
            "delete" => {
                if self.select_all {
                    self.value.clear();
                    self.cursor_char = 0;
                    self.select_all = false;
                    cx.emit(TextInputEvent::Changed(self.value.clone()));
                } else if self.cursor_char < char_len {
                    let start = self.char_to_byte(self.cursor_char);
                    let end = self.char_to_byte(self.cursor_char + 1);
                    self.value.replace_range(start..end, "");
                    cx.emit(TextInputEvent::Changed(self.value.clone()));
                }
                cx.notify();
                cx.stop_propagation();
            }
            "left" => {
                self.select_all = false;
                self.cursor_char = self.cursor_char.saturating_sub(1);
                cx.notify();
                cx.stop_propagation();
            }
            "right" => {
                self.select_all = false;
                self.cursor_char = (self.cursor_char + 1).min(char_len);
                cx.notify();
                cx.stop_propagation();
            }
            "home" => {
                self.select_all = false;
                self.cursor_char = 0;
                cx.notify();
                cx.stop_propagation();
            }
            "end" => {
                self.select_all = false;
                self.cursor_char = char_len;
                cx.notify();
                cx.stop_propagation();
            }
            "enter" => {
                cx.emit(TextInputEvent::Submitted(self.value.clone()));
                cx.stop_propagation();
            }
            "space" => {
                self.insert_text(" ", cx);
                cx.stop_propagation();
            }
            _ => {
                if let Some(ref ch) = event.keystroke.key_char {
                    if !ch.chars().any(|c| c.is_control()) {
                        self.insert_text(ch, cx);
                        cx.stop_propagation();
                    }
                } else if key.chars().count() == 1 && !key.chars().any(|c| c.is_control()) {
                    let ch = if mods.shift {
                        key.to_uppercase()
                    } else {
                        key.to_owned()
                    };
                    self.insert_text(&ch, cx);
                    cx.stop_propagation();
                }
            }
        }
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<TextInputEvent> for TextInput {}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = cx.global::<AppState>();
        let theme = state.theme;
        let font = if self.monospace {
            state.fonts.mono(FontWeight::NORMAL)
        } else {
            state.fonts.ui(FontWeight::NORMAL)
        };
        let focused = self.focus_handle.is_focused(window);
        let border: gpui::Hsla = if focused {
            theme.border_focused.into()
        } else {
            theme.border_hairline.into()
        };

        let display_value = if self.masked {
            "•".repeat(self.value.chars().count())
        } else {
            self.value.clone()
        };
        let split_chars = self.cursor_char;
        let (before, after) = if self.masked {
            let b = "•".repeat(split_chars);
            let a = "•".repeat(self.value.chars().count().saturating_sub(split_chars));
            (b, a)
        } else {
            let split = self.char_to_byte(split_chars);
            (
                self.value[..split].to_owned(),
                self.value[split..].to_owned(),
            )
        };
        let is_empty = self.value.is_empty();

        let content = if is_empty {
            div()
                .flex()
                .items_center()
                .child(if focused {
                    div()
                        .w(px(1.5))
                        .h(px(14.0))
                        .mr(px(1.0))
                        .bg(theme.accent)
                } else {
                    div()
                })
                .child(
                    div()
                        .text_color(theme.text_muted)
                        .child(self.placeholder.clone()),
                )
        } else if self.select_all && focused {
            div()
                .flex()
                .items_center()
                .px(px(2.0))
                .rounded(px(3.0))
                .bg(theme.accent)
                .text_color(theme.on_accent)
                .child(display_value)
        } else {
            div()
                .flex()
                .items_center()
                .text_color(theme.text_primary)
                .child(before)
                .child(if focused {
                    div().w(px(1.5)).h(px(14.0)).bg(theme.accent)
                } else {
                    div()
                })
                .child(after)
        };

        let mut row = div()
            .id(self.id.clone())
            .track_focus(&self.focus_handle)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .h(px(28.0))
            .w_full()
            .px(px(8.0))
            .rounded(theme.radius_sm())
            .bg(theme.bg_inset)
            .border_1()
            .border_color(border)
            .font(font)
            .text_size(px(12.0))
            .cursor_text()
            .overflow_hidden()
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus_handle, cx);
                cx.notify();
            }));

        if let Some(glyph) = self.leading_icon {
            row = row.child(icon(glyph, 14.0, theme.text_muted));
        }
        row.child(div().flex_1().min_w_0().overflow_hidden().child(content))
    }
}
