use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Bounds, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Render, ShapedLine,
    SharedString, StatefulInteractiveElement, Styled, Subscription, TextAlign, TextRun,
    UniformListScrollHandle, Window, canvas, div, fill, point, px, size, uniform_list,
};

use crate::app::app_state::AppState;
use crate::runtime::build_log_file::{BuildProgress, parse_build_progress};
use crate::runtime::log_buffer::LogRingBuffer;
use crate::types::{LogEntry, LogLevel};
use crate::ui::icon::{Icon, icon};
use crate::ui::text_input::{TextInput, TextInputEvent};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogConsoleEvent {
    ToggleWatchFile,
    OpenLocation {
        path: String,
        line: u32,
        column: Option<u32>,
    },
}

/// Detects a compiler/Bazel file location token (`path/to/File.swift:42:10` or `File.m:12`)
/// inside a log line and returns `(byte_range_in_line, path, line, column)`.
pub fn find_file_location(line: &str) -> Option<(std::ops::Range<usize>, String, u32, Option<u32>)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b':' && i > 0 {
            let line_start = i + 1;
            let mut j = line_start;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > line_start {
                let Ok(line_num) = line[line_start..j].parse::<u32>() else {
                    i = j;
                    continue;
                };
                if line_num == 0 {
                    i = j;
                    continue;
                }
                let mut end = j;
                let mut col = None;
                if j < bytes.len() && bytes[j] == b':' {
                    let cs = j + 1;
                    let mut ce = cs;
                    while ce < bytes.len() && bytes[ce].is_ascii_digit() {
                        ce += 1;
                    }
                    if ce > cs
                        && let Ok(c) = line[cs..ce].parse::<u32>()
                    {
                        col = Some(c);
                        end = ce;
                    }
                }
                // Walk back to start of path token.
                let mut p_start = i;
                while p_start > 0 {
                    let b = bytes[p_start - 1];
                    if b.is_ascii_alphanumeric()
                        || matches!(b, b'/' | b'\\' | b'.' | b'_' | b'-' | b'+')
                    {
                        p_start -= 1;
                    } else {
                        break;
                    }
                }
                let path = &line[p_start..i];
                let after_scheme = line[..p_start].ends_with("://");
                let followed_by_slash = bytes.get(end) == Some(&b'/');
                let has_ext = path
                    .rsplit('/')
                    .next()
                    .is_some_and(|f| f.contains('.') && !f.starts_with('.') && f.len() > 2);
                if has_ext && !after_scheme && !followed_by_slash && !path.contains("://") {
                    return Some((p_start..end, path.to_owned(), line_num, col));
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    None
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
    search_open: bool,
    search_input: Entity<TextInput>,
    search_query: String,
    search_matches: Vec<usize>,
    search_cursor: usize,
    search_needs_focus: bool,
    line_hits: Rc<RefCell<HashMap<usize, LineShapeInfo>>>,
    scroll_handle: UniformListScrollHandle,
    _subs: Vec<Subscription>,
}

impl EventEmitter<LogConsoleEvent> for LogConsoleView {}

impl Focusable for LogConsoleView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl LogConsoleView {
    pub fn new(id: &'static str, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| {
            TextInput::new("log-search-input", "", "Filter / find in logs…", cx)
                .with_icon(Icon::Magnifier)
        });
        let sub = cx.subscribe(&search_input, |this, _, ev: &TextInputEvent, cx| match ev {
            TextInputEvent::Changed(q) => {
                this.search_query = q.trim().to_lowercase();
                this.recompute_search_matches();
                if let Some(&row) = this.search_matches.first() {
                    this.search_cursor = 0;
                    this.auto_scroll = false;
                    this.scroll_handle
                        .scroll_to_item(row, gpui::ScrollStrategy::Center);
                }
                cx.notify();
            }
            TextInputEvent::Submitted(_) => {
                this.jump_search_match(1, cx);
            }
        });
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
            search_open: false,
            search_input,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_cursor: 0,
            search_needs_focus: false,
            line_hits: Rc::new(RefCell::new(HashMap::new())),
            scroll_handle: UniformListScrollHandle::new(),
            _subs: vec![sub],
        }
    }

    fn recompute_search_matches(&mut self) {
        self.search_matches.clear();
        if self.search_query.is_empty() {
            return;
        }
        for (idx, entry) in self.buffer.iter().enumerate() {
            if entry.message.to_lowercase().contains(&self.search_query)
                || entry
                    .process
                    .as_deref()
                    .is_some_and(|p| p.to_lowercase().contains(&self.search_query))
            {
                self.search_matches.push(idx);
            }
        }
        if self.search_cursor >= self.search_matches.len() {
            self.search_cursor = 0;
        }
    }

    fn jump_search_match(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.search_matches.is_empty() {
            return;
        }
        let len = self.search_matches.len() as isize;
        self.search_cursor = ((self.search_cursor as isize + delta).rem_euclid(len)) as usize;
        if let Some(&row) = self.search_matches.get(self.search_cursor) {
            self.auto_scroll = false;
            self.scroll_handle
                .scroll_to_item(row, gpui::ScrollStrategy::Center);
        }
        cx.notify();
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
        if !self.search_query.is_empty() {
            self.recompute_search_matches();
        }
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
        if !self.search_query.is_empty() {
            self.recompute_search_matches();
        }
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
        self.search_matches.clear();
        self.search_cursor = 0;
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

    fn find_query_byte_range(haystack: &str, needle_lower: &str) -> Option<(usize, usize)> {
        if needle_lower.is_empty() {
            return None;
        }
        let hay_lower = haystack.to_lowercase();
        let start = hay_lower.find(needle_lower)?;
        if haystack.is_char_boundary(start)
            && haystack.is_char_boundary(start + needle_lower.len())
        {
            return Some((start, start + needle_lower.len()));
        }
        None
    }

    fn build_msg_runs(
        msg_len: usize,
        mono: &gpui::Font,
        base_color: Hsla,
        accent_color: Hsla,
        loc_range: Option<&std::ops::Range<usize>>,
    ) -> Vec<TextRun> {
        let Some(r) = loc_range.filter(|r| r.start < r.end && r.end <= msg_len) else {
            return vec![TextRun {
                len: msg_len,
                font: mono.clone(),
                color: base_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }];
        };
        let mut runs = Vec::with_capacity(3);
        if r.start > 0 {
            runs.push(TextRun {
                len: r.start,
                font: mono.clone(),
                color: base_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            });
        }
        runs.push(TextRun {
            len: r.end - r.start,
            font: mono.clone(),
            color: accent_color,
            background_color: None,
            underline: Some(gpui::UnderlineStyle {
                thickness: px(1.0),
                color: Some(accent_color.opacity(0.75)),
                wavy: false,
            }),
            strikethrough: None,
        });
        if r.end < msg_len {
            runs.push(TextRun {
                len: msg_len - r.end,
                font: mono.clone(),
                color: base_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            });
        }
        runs
    }
}

impl Render for LogConsoleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.search_needs_focus {
            self.search_needs_focus = false;
            let fh = self.search_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        }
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
        let search_open = self.search_open;
        let search_query = self.search_query.clone();
        let current_match_row = self.search_matches.get(self.search_cursor).copied();
        let match_count = self.search_matches.len();
        let match_pos_label = if search_query.is_empty() {
            String::new()
        } else if match_count == 0 {
            "0/0".to_owned()
        } else {
            format!("{}/{}", self.search_cursor + 1, match_count)
        };
        let match_set: std::collections::HashSet<usize> =
            self.search_matches.iter().copied().collect();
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
                    (true, "f") => {
                        this.search_open = true;
                        this.search_needs_focus = true;
                        cx.notify();
                        cx.stop_propagation();
                    }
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
                        if this.search_open {
                            this.search_open = false;
                            this.search_query.clear();
                            this.search_matches.clear();
                            this.search_cursor = 0;
                            cx.notify();
                            cx.stop_propagation();
                        } else if this.selection.take().is_some() {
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
                                        .id((list_id, 7usize))
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .bg(if search_open {
                                            Hsla::from(theme.bg_selected)
                                        } else {
                                            Hsla::transparent_black()
                                        })
                                        .hover(|s| s.bg(theme.bg_hover))
                                        .cursor_pointer()
                                        .text_color(if search_open {
                                            theme.text_primary
                                        } else {
                                            theme.text_secondary
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.search_open = !this.search_open;
                                            if this.search_open {
                                                this.search_needs_focus = true;
                                            } else {
                                                this.search_query.clear();
                                                this.search_matches.clear();
                                                this.search_cursor = 0;
                                            }
                                            cx.notify();
                                        }))
                                        .child(icon(Icon::Magnifier, 11.0, theme.text_muted))
                                        .child("Find"),
                                )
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
            .when(search_open, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .h(px(34.0))
                        .px(px(12.0))
                        .bg(theme.bg_sidebar)
                        .border_b_1()
                        .border_color(theme.border_hairline)
                        .child(div().w(px(260.0)).child(self.search_input.clone()))
                        .when(!match_pos_label.is_empty(), |row| {
                            row.child(
                                div()
                                    .font(fonts.tabular(FontWeight::NORMAL))
                                    .text_size(px(11.0))
                                    .text_color(if match_count == 0 {
                                        theme.danger
                                    } else {
                                        theme.text_muted
                                    })
                                    .child(match_pos_label.clone()),
                            )
                        })
                        .child(
                            div()
                                .id((list_id, 8usize))
                                .size(px(22.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.0))
                                .hover(|s| s.bg(theme.bg_hover))
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .text_color(theme.text_secondary)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.jump_search_match(-1, cx);
                                }))
                                .child("↑"),
                        )
                        .child(
                            div()
                                .id((list_id, 9usize))
                                .size(px(22.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.0))
                                .hover(|s| s.bg(theme.bg_hover))
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .text_color(theme.text_secondary)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.jump_search_match(1, cx);
                                }))
                                .child("↓"),
                        )
                        .child(
                            div()
                                .id((list_id, 10usize))
                                .size(px(22.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.0))
                                .hover(|s| s.bg(theme.bg_hover))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_open = false;
                                    this.search_query.clear();
                                    this.search_matches.clear();
                                    this.search_cursor = 0;
                                    cx.notify();
                                }))
                                .child(icon(Icon::Close, 11.0, theme.text_muted)),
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
                        let match_bg: Hsla = Hsla::from(theme.caution).opacity(0.26);
                        let active_match_bg: Hsla = Hsla::from(theme.caution).opacity(0.45);
                        let match_row_tint: Hsla = Hsla::from(theme.caution).opacity(0.08);
                        let row_sel_bg: Hsla = Hsla::from(theme.bg_selected).opacity(0.55);
                        let msg_color: Hsla = theme.text_primary.into();
                        let loc_accent: Hsla = theme.accent.into();
                        let search_q = search_query.clone();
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

                                let is_search_match = match_set.contains(&row_idx);
                                let is_current_match = current_match_row == Some(row_idx);
                                let query_span = if is_search_match {
                                    Self::find_query_byte_range(&msg_text, &search_q)
                                } else {
                                    None
                                };
                                let file_loc = find_file_location(&msg_text);
                                let loc_range = file_loc.as_ref().map(|(r, _, _, _)| r.clone());
                                let runs = Self::build_msg_runs(
                                    msg_len,
                                    &mono,
                                    if dimmed {
                                        msg_color.opacity(0.4)
                                    } else {
                                        msg_color
                                    },
                                    if dimmed {
                                        loc_accent.opacity(0.45)
                                    } else {
                                        loc_accent
                                    },
                                    loc_range.as_ref(),
                                );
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
                                let loc_for_click = file_loc;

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
                                    } else if is_current_match {
                                        match_row_tint.opacity(1.6)
                                    } else if is_search_match {
                                        match_row_tint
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
                                        let clicked_loc = if clicks == 1 && !extend {
                                            loc_for_click.as_ref().and_then(
                                                |(range, path, line, column)| {
                                                    (col >= range.start && col <= range.end).then(
                                                        || (path.clone(), *line, *column),
                                                    )
                                                },
                                            )
                                        } else {
                                            None
                                        };
                                        ed_down.update(cx, |view, cx| {
                                            if let Some((path, line, column)) = clicked_loc {
                                                cx.emit(LogConsoleEvent::OpenLocation {
                                                    path,
                                                    line,
                                                    column,
                                                });
                                                return;
                                            }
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
                                                    if let Some((qs, qe)) = query_span {
                                                        let sx =
                                                            origin.x + shaped.x_for_index(qs);
                                                        let ex =
                                                            origin.x + shaped.x_for_index(qe);
                                                        window.paint_quad(fill(
                                                            Bounds::new(
                                                                point(sx, origin.y + px(2.0)),
                                                                size(
                                                                    (ex - sx).max(px(3.0)),
                                                                    px(16.0),
                                                                ),
                                                            ),
                                                            if is_current_match {
                                                                active_match_bg
                                                            } else {
                                                                match_bg
                                                            },
                                                        ));
                                                    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_compiler_file_location_with_col() {
        let line = "ERROR: submodules/Foo/Bar.swift:42:13: error: cannot find 'x'";
        let (range, path, line_num, col) = find_file_location(line).expect("should match");
        assert_eq!(&line[range], "submodules/Foo/Bar.swift:42:13");
        assert_eq!(path, "submodules/Foo/Bar.swift");
        assert_eq!(line_num, 42);
        assert_eq!(col, Some(13));
    }

    #[test]
    fn ignores_urls_and_zero_lines() {
        assert!(find_file_location("see https://example.com:8080/app").is_none());
        assert!(find_file_location("Foo.swift:0:1 bad").is_none());
    }
}
