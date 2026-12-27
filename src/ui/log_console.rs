use gpui::prelude::FluentBuilder;
use gpui::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, UniformListScrollHandle, Window, div, px, uniform_list,
};

use crate::app::app_state::AppState;
use crate::runtime::log_buffer::LogRingBuffer;
use crate::types::{LogEntry, LogLevel};

pub struct LogConsoleView {
    id: &'static str,
    pub buffer: LogRingBuffer,
    min_level: LogLevel,
    auto_scroll: bool,
    show_header: bool,
    scroll_handle: UniformListScrollHandle,
}

impl LogConsoleView {
    pub fn new(id: &'static str) -> Self {
        Self {
            id,
            buffer: LogRingBuffer::default(),
            min_level: LogLevel::Debug,
            auto_scroll: true,
            show_header: true,
            scroll_handle: UniformListScrollHandle::new(),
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
        self.buffer.extend_batch(entries);
        if dropped > 0 {
            self.buffer.record_dropped(dropped);
        }
        if self.auto_scroll && !self.buffer.is_empty() {
            self.scroll_handle
                .scroll_to_item(self.buffer.len() - 1, gpui::ScrollStrategy::Bottom);
        }
        cx.notify();
    }

    pub fn push_system(&mut self, level: LogLevel, msg: impl Into<String>, cx: &mut Context<Self>) {
        let next_seq = self.buffer.len() as u64 + self.buffer.evicted_count() + 1;
        self.buffer.push_system(next_seq, level, msg);
        if self.auto_scroll && !self.buffer.is_empty() {
            self.scroll_handle
                .scroll_to_item(self.buffer.len() - 1, gpui::ScrollStrategy::Bottom);
        }
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.buffer.clear();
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
        let stats = if dropped > 0 {
            format!("{len} lines  {dropped} dropped")
        } else {
            format!("{len} lines")
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.bg_canvas)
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
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        let state = cx.global::<AppState>();
                        let theme = state.theme;
                        let mono = state.fonts.mono(FontWeight::NORMAL);
                        range
                            .filter_map(|idx| this.buffer.get(idx))
                            .map(|entry| {
                                let level_color = match entry.level {
                                    LogLevel::Trace | LogLevel::Debug => theme.text_muted,
                                    LogLevel::Info => theme.text_secondary,
                                    LogLevel::Warn => theme.caution,
                                    LogLevel::Error | LogLevel::Fault => theme.danger,
                                };
                                let proc_text =
                                    entry.process.clone().unwrap_or_else(|| "-".to_owned());
                                let dimmed = entry.level < min_level;
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .h(px(20.0))
                                    .px(px(12.0))
                                    .font(mono.clone())
                                    .text_size(px(11.5))
                                    .when(dimmed, |el| el.opacity(0.4))
                                    .child(
                                        div()
                                            .w(px(30.0))
                                            .text_color(level_color)
                                            .child(entry.level.short_label()),
                                    )
                                    .child(
                                        div()
                                            .w(px(128.0))
                                            .truncate()
                                            .text_color(theme.text_muted)
                                            .child(proc_text),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .truncate()
                                            .text_color(theme.text_primary)
                                            .child(entry.message.clone()),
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
