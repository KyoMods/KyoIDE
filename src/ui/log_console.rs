use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    Bounds, ClipboardItem, Context, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Render, ShapedLine,
    SharedString, StatefulInteractiveElement, Styled, TextAlign, TextRun, UniformListScrollHandle,
    Window, canvas, div, fill, point, px, size, uniform_list,
};

use crate::app::app_state::AppState;
use crate::runtime::build_log_file::{BuildProgress, parse_build_progress};
use crate::runtime::log_buffer::LogRingBuffer;
use crate::types::{LogEntry, LogLevel};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogConsoleEvent {
    ToggleWatchFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct LogPos {
    row: usize,
    /// UTF-8 byte offset within `entry.message`.
    col: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LogSelection {
    anchor: LogPos,
    head: LogPos,
}

impl LogSelection {
    fn ordered(self) -> (LogPos, LogPos) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    fn is_empty(self) -> bool {
        self.anchor == self.head
    }
}

struct LineShapeInfo {
    origin_x: Pixels,
    shaped: ShapedLine,
    msg_len: usize,
}

pub struct LogConsoleView {
    id: &'static str,
    focus_handle: FocusHandle,
    pub buffer: LogRingBuffer,
    last_evicted: u64,
    min_level: LogLevel,
    auto_scroll: bool,
    show_header: bool,
    selection: Option<LogSelection>,
    dragging_selection: bool,
    copied_label: Option<&'static str>,
    copied_task: Option<gpui::Task<()>>,
    watch_label: Option<String>,
    watch_enabled: bool,
    progress: Option<BuildProgress>,
    line_hits: Rc<RefCell<HashMap<usize, LineShapeInfo>>>,
    scroll_handle: UniformListScrollHandle,
}

impl EventEmitter<LogConsoleEvent> for LogConsoleView {}

impl Focusable for LogConsoleView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl LogConsoleView {
    pub fn new(id: &'static str, cx: &mut Context<Self>) -> Self {
        Self {
            id,
            focus_handle: cx.focus_handle(),
            buffer: LogRingBuffer::default(),
            last_evicted: 0,
            min_level: LogLevel::Debug,
            auto_scroll: true,
            show_header: true,
            selection: None,
            dragging_selection: false,
            copied_label: None,
            copied_task: None,
            watch_label: None,
            watch_enabled: false,
            progress: None,
            line_hits: Rc::new(RefCell::new(HashMap::new())),
            scroll_handle: UniformListScrollHandle::new(),
        }
    }

    pub fn set_watch_target(&mut self, label: Option<String>, cx: &mut Context<Self>) {
        if self.watch_label != label {
            self.watch_label = label;
            cx.notify();
        }
    }

    pub fn set_watch_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.watch_enabled != enabled {
            self.watch_enabled = enabled;
            cx.notify();
        }
    }

    pub fn progress(&self) -> Option<&BuildProgress> {
        self.progress.as_ref()
    }

    pub fn clear_progress(&mut self, cx: &mut Context<Self>) {
        if self.progress.take().is_some() {
            cx.notify();
        }
    }

    pub fn hide_header(mut self) -> Self {
        self.show_header = false;
        self
    }

    pub fn push_batch(&mut self, entries: Vec<LogEntry>, dropped: u64, cx: &mut Context<Self>) {
        if entries.is_empty() && dropped == 0 {
            return;
        }
        if self.watch_label.is_some() {
            for entry in &entries {
                if let Some(p) = parse_build_progress(&entry.message) {
                    self.progress = Some(p);
                } else if entry.process.as_deref() == Some("phase")
                    && (entry.message.starts_with("Succeeded")
                        || entry.message.starts_with("Failed")
                        || entry.message == "Cancelled")
                {
                    self.progress = None;
                }
            }
        }
        self.buffer.extend_batch(entries);
        if dropped > 0 {
            self.buffer.record_dropped(dropped);
        }
        self.adjust_selection_for_eviction();
        if self.auto_scroll && !self.dragging_selection && !self.buffer.is_empty() {
            self.scroll_handle
                .scroll_to_item(self.buffer.len() - 1, gpui::ScrollStrategy::Bottom);
        }
        cx.notify();
    }

    pub fn push_system(&mut self, level: LogLevel, msg: impl Into<String>, cx: &mut Context<Self>) {
        let next_seq = self.buffer.len() as u64 + self.buffer.evicted_count() + 1;
        self.buffer.push_system(next_seq, level, msg);
        self.adjust_selection_for_eviction();
        if self.auto_scroll && !self.dragging_selection && !self.buffer.is_empty() {
            self.scroll_handle
                .scroll_to_item(self.buffer.len() - 1, gpui::ScrollStrategy::Bottom);
        }
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.buffer.clear();
        self.last_evicted = 0;
        self.selection = None;
        self.dragging_selection = false;
        self.progress = None;
        self.line_hits.borrow_mut().clear();
        cx.notify();
    }

    fn adjust_selection_for_eviction(&mut self) {
        let evicted = self.buffer.evicted_count();
        let delta = evicted.saturating_sub(self.last_evicted);
        self.last_evicted = evicted;
        if delta == 0 {
            return;
        }
        let delta = delta as usize;
        if let Some(sel) = self.selection {
            if sel.anchor.row < delta && sel.head.row < delta {
                self.selection = None;
            } else {
                let shift = |pos: LogPos| {
                    if pos.row < delta {
                        LogPos { row: 0, col: 0 }
                    } else {
                        LogPos {
                            row: pos.row - delta,
                            col: pos.col,
                        }
                    }
                };
                self.selection = Some(LogSelection {
                    anchor: shift(sel.anchor),
                    head: shift(sel.head),
                });
            }
        }
    }

    fn format_entry_line(entry: &LogEntry) -> String {
        let proc_text = entry.process.as_deref().unwrap_or("-");
        format!("{}  {proc_text:<12}  {}", entry.level.short_label(), entry.message)
    }

    fn clamp_col(msg: &str, col: usize) -> usize {
        let mut c = col.min(msg.len());
        while c > 0 && !msg.is_char_boundary(c) {
            c -= 1;
        }
        c
    }

    fn word_bounds(msg: &str, col: usize) -> (usize, usize) {
        let is_word = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '-' || ch == '.' || ch == '/';
        let col = Self::clamp_col(msg, col);
        let start = msg[..col]
            .char_indices()
            .rev()
            .take_while(|(_, ch)| is_word(*ch))
            .last()
            .map(|(idx, _)| idx)
            .unwrap_or(col);
        let end = msg[col..]
            .char_indices()
            .take_while(|(_, ch)| is_word(*ch))
            .last()
            .map(|(idx, ch)| col + idx + ch.len_utf8())
            .unwrap_or(col);
        (start, end)
    }

    /// Extracts the full untruncated selected text (or empty string if nothing is selected).
    pub fn selected_text(&self) -> String {
        let Some(sel) = self.selection else {
            return String::new();
        };
        if sel.is_empty() || self.buffer.is_empty() {
            return String::new();
        }
        let (start, end) = sel.ordered();
        let last_row = self.buffer.len() - 1;
        let start_row = start.row.min(last_row);
        let end_row = end.row.min(last_row);
        if start_row == end_row {
            let Some(entry) = self.buffer.get(start_row) else {
                return String::new();
            };
            let s = Self::clamp_col(&entry.message, start.col);
            let e = Self::clamp_col(&entry.message, end.col);
            return entry.message[s..e].to_owned();
        }
        let mut out = String::new();
        for row in start_row..=end_row {
            let Some(entry) = self.buffer.get(row) else {
                continue;
            };
            if row > start_row {
                out.push('\n');
            }
            if row == start_row {
                let s = Self::clamp_col(&entry.message, start.col);
                if s == 0 {
                    out.push_str(&Self::format_entry_line(entry));
                } else {
                    out.push_str(&entry.message[s..]);
                }
            } else if row == end_row {
                let e = Self::clamp_col(&entry.message, end.col);
                let proc_text = entry.process.as_deref().unwrap_or("-");
                out.push_str(&format!(
                    "{}  {proc_text:<12}  {}",
                    entry.level.short_label(),
                    &entry.message[..e]
                ));
            } else {
                out.push_str(&Self::format_entry_line(entry));
            }
        }
        out
    }

    /// Formats every entry currently in the ring buffer without truncation.
    pub fn all_text(&self) -> String {
        let mut out = String::new();
        for (idx, entry) in self.buffer.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(&Self::format_entry_line(entry));
        }
        out
    }

    fn flash_copied(&mut self, label: &'static str, cx: &mut Context<Self>) {
        self.copied_label = Some(label);
        self.copied_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1400))
                .await;
            let _ = this.update(cx, |view, cx| {
                view.copied_label = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn copy_selected(&mut self, cx: &mut Context<Self>) {
        let text = self.selected_text();
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.flash_copied("sel", cx);
    }

    pub fn copy_all(&mut self, cx: &mut Context<Self>) {
        let text = self.all_text();
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.flash_copied("all", cx);
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        if self.buffer.is_empty() {
            return;
        }
        let last_row = self.buffer.len() - 1;
        let last_len = self
            .buffer
            .get(last_row)
            .map_or(0, |e| e.message.len());
        self.selection = Some(LogSelection {
            anchor: LogPos { row: 0, col: 0 },
            head: LogPos {
                row: last_row,
                col: last_len,
            },
        });
        cx.notify();
    }
}

impl Render for LogConsoleView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };
        let len = self.buffer.len();
        let dropped = self.buffer.dropped_count();
        let min_level = self.min_level;
        let list_id = self.id;
        let has_selection = self.selection.is_some_and(|s| !s.is_empty());
        let selection = self.selection;
        let stats = if dropped > 0 {
            format!("{len} lines  {dropped} dropped")
        } else {
            format!("{len} lines")
        };
        let line_hits = Rc::clone(&self.line_hits);
        self.line_hits.borrow_mut().clear();

        div()
            .id((list_id, 900usize))
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.bg_canvas)
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _window, cx| {
                let mods = ev.keystroke.modifiers;
                let cmd = mods.control || mods.platform;
                match (cmd, ev.keystroke.key.as_str()) {
                    (true, "c") => {
                        if this.selection.is_some_and(|s| !s.is_empty()) {
                            this.copy_selected(cx);
                            cx.stop_propagation();
                        }
                    }
                    (true, "a") => {
                        this.select_all(cx);
                        cx.stop_propagation();
                    }
                    (false, "escape") => {
                        if this.selection.take().is_some() {
                            this.dragging_selection = false;
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }
                    _ => {}
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.dragging_selection = false;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.dragging_selection = false;
                }),
            )
            .when(self.show_header, |el| {
                el.child(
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
                        .text_color(theme.text_muted)
                        .child(stats)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .when_some(self.watch_label.clone(), |row, label| {
                                    let active = self.watch_enabled;
                                    row.child(
                                        div()
                                            .id((list_id, 6usize))
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(if active {
                                                Hsla::from(theme.bg_badge)
                                            } else {
                                                Hsla::transparent_black()
                                            })
                                            .hover(|s| s.bg(theme.bg_hover))
                                            .cursor_pointer()
                                            .text_color(if active {
                                                theme.text_primary
                                            } else {
                                                theme.text_secondary
                                            })
                                            .on_click(cx.listener(|_, _, _, cx| {
                                                cx.emit(LogConsoleEvent::ToggleWatchFile);
                                            }))
                                            .child(
                                                div()
                                                    .size(px(5.0))
                                                    .rounded_full()
                                                    .bg(if active {
                                                        theme.success
                                                    } else {
                                                        theme.text_muted
                                                    }),
                                            )
                                            .child(if active {
                                                format!("Watching {label}")
                                            } else {
                                                format!("Watch {label}")
                                            }),
                                    )
                                })
                                .when(has_selection, |row| {
                                    row.child(
                                        div()
                                            .id((list_id, 4usize))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(4.0))
                                            .bg(theme.bg_badge)
                                            .hover(|s| s.bg(theme.bg_hover))
                                            .cursor_pointer()
                                            .text_color(if self.copied_label == Some("sel") {
                                                theme.success
                                            } else {
                                                theme.text_primary
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.copy_selected(cx);
                                            }))
                                            .child(if self.copied_label == Some("sel") {
                                                "Copied"
                                            } else {
                                                "Copy"
                                            }),
                                    )
                                })
                                .child(
                                    div()
                                        .id((list_id, 5usize))
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .when(len > 0, |btn| {
                                            btn.hover(|s| s.bg(theme.bg_hover))
                                                .cursor_pointer()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.copy_all(cx);
                                                }))
                                        })
                                        .text_color(if self.copied_label == Some("all") {
                                            theme.success
                                        } else if len > 0 {
                                            theme.text_secondary
                                        } else {
                                            theme.text_muted
                                        })
                                        .child(if self.copied_label == Some("all") {
                                            "Copied"
                                        } else {
                                            "Copy all"
                                        }),
                                )
                                .child(
                                    div()
                                        .id((list_id, 1usize))
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .hover(|s| s.bg(theme.bg_hover))
                                        .cursor_pointer()
                                        .text_color(if self.auto_scroll {
                                            theme.text_secondary
                                        } else {
                                            theme.text_muted
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.auto_scroll = !this.auto_scroll;
                                            cx.notify();
                                        }))
                                        .child(if self.auto_scroll {
                                            "Follow on"
                                        } else {
                                            "Follow off"
                                        }),
                                )
                                .child(
                                    div()
                                        .id((list_id, 2usize))
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .hover(|s| s.bg(theme.bg_hover))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.min_level = match this.min_level {
                                                LogLevel::Debug => LogLevel::Info,
                                                LogLevel::Info => LogLevel::Warn,
                                                LogLevel::Warn => LogLevel::Error,
                                                _ => LogLevel::Debug,
                                            };
                                            cx.notify();
                                        }))
                                        .child(format!("Level {}", min_level.short_label())),
                                )
                                .child(
                                    div()
                                        .id((list_id, 3usize))
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .hover(|s| s.bg(theme.bg_hover))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.clear(cx);
                                        }))
                                        .child("Clear"),
                                ),
                        ),
                )
            })
            .when_some(self.progress.clone(), |el, prog| {
                let pct = prog.fraction();
                let counts = prog.short_status();
                el.child(
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .h(px(22.0))
                        .px(px(12.0))
                        .bg(theme.bg_sidebar)
                        .border_b_1()
                        .border_color(theme.border_hairline)
                        .font(fonts.tabular(FontWeight::NORMAL))
                        .text_size(px(11.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(theme.text_primary)
                                .child(counts),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font(fonts.mono(FontWeight::NORMAL))
                                .text_size(px(10.5))
                                .text_color(theme.text_secondary)
                                .child(prog.detail),
                        )
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .bottom_0()
                                .h(px(2.0))
                                .w(gpui::relative(pct))
                                .bg(theme.accent),
                        ),
                )
            })
            .child(if len == 0 {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .font(fonts.ui(FontWeight::NORMAL))
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child("No log output")
                    .into_any_element()
            } else {
                uniform_list(
                    list_id,
                    len,
                    cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                        let state = cx.global::<AppState>();
                        let theme = state.theme;
                        let mono = state.fonts.mono(FontWeight::NORMAL);
                        let sel_bg: Hsla = Hsla::from(theme.accent).opacity(0.24);
                        let row_sel_bg: Hsla = Hsla::from(theme.bg_selected).opacity(0.55);
                        let msg_color: Hsla = theme.text_primary.into();
                        let focus_handle = this.focus_handle.clone();
                        let ent_down = cx.entity().clone();
                        let ent_move = cx.entity().clone();

                        range
                            .filter_map(|idx| this.buffer.get(idx).map(|e| (idx, e)))
                            .map(|(row_idx, entry)| {
                                let level_color = match entry.level {
                                    LogLevel::Trace | LogLevel::Debug => theme.text_muted,
                                    LogLevel::Info => theme.text_secondary,
                                    LogLevel::Warn => theme.caution,
                                    LogLevel::Error | LogLevel::Fault => theme.danger,
                                };
                                let proc_text =
                                    entry.process.clone().unwrap_or_else(|| "-".to_owned());
                                let dimmed = entry.level < min_level;
                                let msg_text = entry.message.clone();
                                let msg_len = msg_text.len();

                                let (row_tinted, msg_sel_span) = if let Some(sel) = selection
                                    && !sel.is_empty()
                                {
                                    let (s, e) = sel.ordered();
                                    if row_idx < s.row || row_idx > e.row {
                                        (false, None)
                                    } else if s.row == e.row {
                                        let sc = Self::clamp_col(&msg_text, s.col);
                                        let ec = Self::clamp_col(&msg_text, e.col);
                                        (false, (ec > sc).then_some((sc, ec)))
                                    } else if row_idx == s.row {
                                        let sc = Self::clamp_col(&msg_text, s.col);
                                        (sc == 0, (msg_len > sc).then_some((sc, msg_len)))
                                    } else if row_idx == e.row {
                                        let ec = Self::clamp_col(&msg_text, e.col);
                                        (true, (ec > 0).then_some((0, ec)))
                                    } else {
                                        (true, (msg_len > 0).then_some((0, msg_len)))
                                    }
                                } else {
                                    (false, None)
                                };

                                let runs = [TextRun {
                                    len: msg_len,
                                    font: mono.clone(),
                                    color: if dimmed {
                                        msg_color.opacity(0.4)
                                    } else {
                                        msg_color
                                    },
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                }];
                                let shaped = window.text_system().shape_line(
                                    SharedString::from(msg_text.clone()),
                                    px(11.5),
                                    &runs,
                                    None,
                                );

                                let hits_paint = Rc::clone(&line_hits);
                                let hits_down = Rc::clone(&line_hits);
                                let hits_move = Rc::clone(&line_hits);
                                let fh_down = focus_handle.clone();
                                let ed_down = ent_down.clone();
                                let ed_move = ent_move.clone();
                                let msg_for_clicks = msg_text;

                                div()
                                    .id((list_id, 10_000usize + row_idx))
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .h(px(20.0))
                                    .px(px(12.0))
                                    .font(mono.clone())
                                    .text_size(px(11.5))
                                    .bg(if row_tinted {
                                        row_sel_bg
                                    } else {
                                        Hsla::transparent_black()
                                    })
                                    .cursor_text()
                                    .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                                        window.focus(&fh_down, cx);
                                        let col = hits_down
                                            .borrow()
                                            .get(&row_idx)
                                            .map(|info| {
                                                if ev.position.x <= info.origin_x {
                                                    0
                                                } else {
                                                    let local_x = ev.position.x - info.origin_x;
                                                    info.shaped
                                                        .closest_index_for_x(local_x)
                                                        .min(info.msg_len)
                                                }
                                            })
                                            .unwrap_or(0);
                                        let clicks = ev.click_count;
                                        let extend = ev.modifiers.shift;
                                        ed_down.update(cx, |view, cx| {
                                            let clamped =
                                                Self::clamp_col(&msg_for_clicks, col);
                                            if clicks >= 3 {
                                                view.selection = Some(LogSelection {
                                                    anchor: LogPos {
                                                        row: row_idx,
                                                        col: 0,
                                                    },
                                                    head: LogPos {
                                                        row: row_idx,
                                                        col: msg_for_clicks.len(),
                                                    },
                                                });
                                                view.dragging_selection = false;
                                            } else if clicks == 2 {
                                                let (ws, we) =
                                                    Self::word_bounds(&msg_for_clicks, clamped);
                                                view.selection = Some(LogSelection {
                                                    anchor: LogPos {
                                                        row: row_idx,
                                                        col: ws,
                                                    },
                                                    head: LogPos {
                                                        row: row_idx,
                                                        col: we,
                                                    },
                                                });
                                                view.dragging_selection = false;
                                            } else if extend
                                                && let Some(prev) = view.selection
                                            {
                                                view.selection = Some(LogSelection {
                                                    anchor: prev.anchor,
                                                    head: LogPos {
                                                        row: row_idx,
                                                        col: clamped,
                                                    },
                                                });
                                                view.dragging_selection = true;
                                            } else {
                                                let pos = LogPos {
                                                    row: row_idx,
                                                    col: clamped,
                                                };
                                                view.selection = Some(LogSelection {
                                                    anchor: pos,
                                                    head: pos,
                                                });
                                                view.dragging_selection = true;
                                            }
                                            cx.notify();
                                        });
                                        cx.stop_propagation();
                                    })
                                    .on_mouse_move(move |ev, _, cx| {
                                        if !ed_move.read(cx).dragging_selection {
                                            return;
                                        }
                                        let col = hits_move
                                            .borrow()
                                            .get(&row_idx)
                                            .map(|info| {
                                                if ev.position.x <= info.origin_x {
                                                    0
                                                } else {
                                                    let local_x = ev.position.x - info.origin_x;
                                                    info.shaped
                                                        .closest_index_for_x(local_x)
                                                        .min(info.msg_len)
                                                }
                                            })
                                            .unwrap_or(0);
                                        ed_move.update(cx, |view, cx| {
                                            if let Some(ref mut sel) = view.selection {
                                                let next = LogPos {
                                                    row: row_idx,
                                                    col,
                                                };
                                                if sel.head != next {
                                                    sel.head = next;
                                                    cx.notify();
                                                }
                                            }
                                        });
                                    })
                                    .child(
                                        div()
                                            .w(px(30.0))
                                            .flex_shrink_0()
                                            .when(dimmed, |el| el.opacity(0.4))
                                            .text_color(level_color)
                                            .child(entry.level.short_label()),
                                    )
                                    .child(
                                        div()
                                            .w(px(128.0))
                                            .flex_shrink_0()
                                            .truncate()
                                            .when(dimmed, |el| el.opacity(0.4))
                                            .text_color(theme.text_muted)
                                            .child(proc_text),
                                    )
                                    .child(
                                        div().flex_1().h_full().min_w_0().overflow_hidden().child(
                                            canvas(
                                                |bounds, _, _| bounds,
                                                move |bounds: Bounds<Pixels>, _, window, cx| {
                                                    let origin = bounds.origin;
                                                    if let Some((sc, ec)) = msg_sel_span {
                                                        let sx =
                                                            origin.x + shaped.x_for_index(sc);
                                                        let ex =
                                                            origin.x + shaped.x_for_index(ec);
                                                        window.paint_quad(fill(
                                                            Bounds::new(
                                                                point(sx, origin.y + px(1.0)),
                                                                size(
                                                                    (ex - sx).max(px(3.0)),
                                                                    px(18.0),
                                                                ),
                                                            ),
                                                            sel_bg,
                                                        ));
                                                    }
                                                    let _ = shaped.paint(
                                                        origin,
                                                        px(20.0),
                                                        TextAlign::Left,
                                                        None,
                                                        window,
                                                        cx,
                                                    );
                                                    hits_paint.borrow_mut().insert(
                                                        row_idx,
                                                        LineShapeInfo {
                                                            origin_x: origin.x,
                                                            shaped,
                                                            msg_len,
                                                        },
                                                    );
                                                },
                                            )
                                            .size_full(),
                                        ),
                                    )
                            })
                            .collect()
                    }),
                )
                .flex_1()
                .track_scroll(&self.scroll_handle)
                .into_any_element()
            })
    }
}
