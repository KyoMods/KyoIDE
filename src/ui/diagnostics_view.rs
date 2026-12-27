use gpui::{
    Context, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, UniformListScrollHandle, Window, div, px,
    uniform_list,
};

use crate::app::app_state::AppState;
use crate::build::backend::{DiagnosticSeverity, ParsedCompilerDiagnostic};
use crate::types::HostPath;

#[derive(Debug, Clone)]
pub enum DiagnosticsEvent {
    JumpTo {
        path: HostPath,
        line: Option<u32>,
        column: Option<u32>,
    },
}

/// Virtualized `Problems` panel displaying compiler and LSP diagnostics.
pub struct DiagnosticsView {
    compiler_items: Vec<ParsedCompilerDiagnostic>,
    lsp_items: Vec<ParsedCompilerDiagnostic>,
    pub items: Vec<ParsedCompilerDiagnostic>,
    scroll_handle: UniformListScrollHandle,
}

impl Default for DiagnosticsView {
    fn default() -> Self {
        Self::new()
    }
}

impl DiagnosticsView {
    pub fn new() -> Self {
        Self {
            compiler_items: Vec::new(),
            lsp_items: Vec::new(),
            items: Vec::new(),
            scroll_handle: UniformListScrollHandle::new(),
        }
    }

    pub fn push(&mut self, diag: ParsedCompilerDiagnostic, cx: &mut Context<Self>) {
        self.compiler_items.push(diag);
        if self.compiler_items.len() > 2_000 {
            self.compiler_items.remove(0);
        }
        self.rebuild_items();
        cx.notify();
    }

    pub fn set_lsp_items(&mut self, items: Vec<ParsedCompilerDiagnostic>, cx: &mut Context<Self>) {
        self.lsp_items = items;
        self.rebuild_items();
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.compiler_items.clear();
        self.rebuild_items();
        cx.notify();
    }

    fn rebuild_items(&mut self) {
        self.items.clear();
        self.items.extend(self.compiler_items.iter().cloned());
        self.items.extend(self.lsp_items.iter().cloned());
    }
}

impl EventEmitter<DiagnosticsEvent> for DiagnosticsView {}

impl Render for DiagnosticsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };
        let len = self.items.len();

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
                    .text_color(theme.text_muted)
                    .child(format!("{len} problems"))
                    .child(
                        div()
                            .id("diag-clear")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .hover(|s| s.bg(theme.bg_hover))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.clear(cx)))
                            .child("Clear"),
                    ),
            )
            .child(if len == 0 {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .font(fonts.ui(FontWeight::NORMAL))
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child("No problems")
                    .into_any_element()
            } else {
                uniform_list(
                    "diagnostics-list",
                    len,
                    cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                        let state = cx.global::<AppState>();
                        let theme = state.theme;
                        let mono = state.fonts.mono(FontWeight::NORMAL);
                        let hover: Hsla = theme.bg_hover.into();

                        range
                            .filter_map(|idx| this.items.get(idx).map(|d| (idx, d.clone())))
                            .map(|(idx, diag)| {
                                let (tag, color) = match diag.severity {
                                    DiagnosticSeverity::Error => ("ERR", theme.danger),
                                    DiagnosticSeverity::Warning => ("WRN", theme.caution),
                                    DiagnosticSeverity::Note => ("NOTE", theme.text_muted),
                                };
                                let loc = match (&diag.path, diag.line) {
                                    (Some(p), Some(l)) => {
                                        let name = p
                                            .as_path()
                                            .file_name()
                                            .map(|s| s.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| p.to_lossy_string());
                                        format!("{name}:{l}")
                                    }
                                    (Some(p), None) => p.to_lossy_string(),
                                    _ => "-".to_owned(),
                                };
                                let path_opt = diag.path.clone();
                                let line_opt = diag.line;
                                let col_opt = diag.column;

                                div()
                                    .id(("diag-row", idx))
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .h(px(22.0))
                                    .px(px(12.0))
                                    .hover(move |s| s.bg(hover))
                                    .cursor_pointer()
                                    .font(mono.clone())
                                    .text_size(px(11.5))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        if let Some(ref p) = path_opt {
                                            cx.emit(DiagnosticsEvent::JumpTo {
                                                path: p.clone(),
                                                line: line_opt,
                                                column: col_opt,
                                            });
                                        }
                                    }))
                                    .child(div().w(px(34.0)).text_color(color).child(tag))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(theme.text_primary)
                                            .child(diag.message),
                                    )
                                    .child(
                                        div()
                                            .w(px(140.0))
                                            .truncate()
                                            .text_right()
                                            .text_color(theme.text_muted)
                                            .child(loc),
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
