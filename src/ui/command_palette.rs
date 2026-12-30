use gpui::{
    AppContext, Context, Entity, EventEmitter, Focusable, FontWeight, Hsla, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, Render, StatefulInteractiveElement,
    Styled, Subscription, Window, div, px, rgb,
};
use tokio_util::sync::CancellationToken;

use crate::app::app_state::AppState;
use crate::app::tokio_bridge::GlobalTokio;
use crate::editor::symbols::DocumentSymbol;
use crate::editor::syntax::LanguageId;
use crate::project::search::{SearchHit, search_in_project};
use crate::types::HostPath;
use crate::ui::components::Keycap;
use crate::ui::icon::{Icon, icon};
use crate::ui::text_input::{TextInput, TextInputEvent};

#[derive(Debug, Clone)]
pub enum PaletteMode {
    Files { files: Vec<HostPath> },
    ProjectSearch,
    Symbols { path: HostPath, symbols: Vec<DocumentSymbol> },
}

#[derive(Debug, Clone)]
pub enum CommandPaletteEvent {
    Dismiss,
    OpenFile {
        path: HostPath,
        line: Option<u32>,
        column: Option<u32>,
    },
}

/// Unified Zed-style overlay supporting Quick Open (`Ctrl+P`), Project Search (`Ctrl+Shift+F`),
/// and Go to Symbol (`Ctrl+Shift+O`).
pub struct CommandPaletteView {
    mode: PaletteMode,
    query_input: Entity<TextInput>,
    project_root: Option<HostPath>,
    search_hits: Vec<SearchHit>,
    searching: bool,
    search_cancel: Option<CancellationToken>,
    selected_idx: usize,
    needs_focus: bool,
    _subscriptions: Vec<Subscription>,
}

impl CommandPaletteView {
    pub fn new(
        project_root: Option<HostPath>,
        files: Vec<HostPath>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_mode(project_root, PaletteMode::Files { files }, cx)
    }

    pub fn with_mode(
        project_root: Option<HostPath>,
        mode: PaletteMode,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = match mode {
            PaletteMode::Files { .. } => "Search files in project…",
            PaletteMode::ProjectSearch => "Search text across project…",
            PaletteMode::Symbols { .. } => "Go to symbol in current file…",
        };
        let query_input = cx.new(|cx| {
            TextInput::new("palette-query", "", placeholder, cx).with_icon(Icon::Magnifier)
        });
        let sub = cx.subscribe(&query_input, |this, _, ev: &TextInputEvent, cx| match ev {
            TextInputEvent::Submitted(q) => {
                this.activate_selected(q, cx);
            }
            TextInputEvent::Changed(q) => {
                this.selected_idx = 0;
                if matches!(this.mode, PaletteMode::ProjectSearch) {
                    this.run_project_search(q.clone(), cx);
                }
                cx.notify();
            }
        });
        Self {
            mode,
            query_input,
            project_root,
            search_hits: Vec::new(),
            searching: false,
            search_cancel: None,
            selected_idx: 0,
            needs_focus: true,
            _subscriptions: vec![sub],
        }
    }

    fn run_project_search(&mut self, query: String, cx: &mut Context<Self>) {
        if let Some(prev) = self.search_cancel.take() {
            prev.cancel();
        }
        let Some(root) = self.project_root.clone() else {
            return;
        };
        if query.trim().len() < 2 {
            self.search_hits.clear();
            self.searching = false;
            return;
        }
        let cancel = CancellationToken::new();
        self.search_cancel = Some(cancel.clone());
        self.searching = true;
        let (tx, rx) = flume::bounded::<Vec<SearchHit>>(1);
        GlobalTokio::spawn_detached(cx, async move {
            let root_buf = root.0;
            let q = query;
            let c = cancel;
            let hits = tokio::task::spawn_blocking(move || search_in_project(&root_buf, &q, &c))
                .await
                .unwrap_or_default();
            let _ = tx.send_async(hits).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(hits) = rx.recv_async().await {
                let _ = this.update(cx, |view, cx| {
                    view.searching = false;
                    view.search_hits = hits;
                    view.selected_idx = 0;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn visible_count(&self, query: &str) -> usize {
        let q = query.trim().to_lowercase();
        match &self.mode {
            PaletteMode::Files { files } => files
                .iter()
                .filter(|p| q.is_empty() || p.to_lossy_string().to_lowercase().contains(&q))
                .take(50)
                .count(),
            PaletteMode::ProjectSearch => self.search_hits.len().min(80),
            PaletteMode::Symbols { symbols, .. } => symbols
                .iter()
                .filter(|s| q.is_empty() || s.name.to_lowercase().contains(&q))
                .take(60)
                .count(),
        }
    }

    fn activate_selected(&self, query: &str, cx: &mut Context<Self>) {
        let q = query.trim().to_lowercase();
        match &self.mode {
            PaletteMode::Files { files } => {
                let hits: Vec<_> = files
                    .iter()
                    .filter(|p| q.is_empty() || p.to_lossy_string().to_lowercase().contains(&q))
                    .take(50)
                    .collect();
                if let Some(target) = hits.get(self.selected_idx).or_else(|| hits.first()) {
                    cx.emit(CommandPaletteEvent::OpenFile {
                        path: (*target).clone(),
                        line: None,
                        column: None,
                    });
                }
            }
            PaletteMode::ProjectSearch => {
                if let Some(hit) = self
                    .search_hits
                    .get(self.selected_idx)
                    .or_else(|| self.search_hits.first())
                {
                    cx.emit(CommandPaletteEvent::OpenFile {
                        path: hit.path.clone(),
                        line: Some(hit.line),
                        column: Some(hit.column),
                    });
                }
            }
            PaletteMode::Symbols { path, symbols } => {
                let hits: Vec<_> = symbols
                    .iter()
                    .filter(|s| q.is_empty() || s.name.to_lowercase().contains(&q))
                    .take(60)
                    .collect();
                if let Some(sym) = hits.get(self.selected_idx).or_else(|| hits.first()) {
                    cx.emit(CommandPaletteEvent::OpenFile {
                        path: path.clone(),
                        line: Some(sym.line + 1),
                        column: Some(1),
                    });
                }
            }
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let count = self.visible_count(self.query_input.read(cx).value());
        match key {
            "down" if count > 0 => {
                self.selected_idx = (self.selected_idx + 1).min(count - 1);
                cx.notify();
                cx.stop_propagation();
            }
            "up" if count > 0 => {
                self.selected_idx = self.selected_idx.saturating_sub(1);
                cx.notify();
                cx.stop_propagation();
            }
            _ => {}
        }
    }
}

impl Drop for CommandPaletteView {
    fn drop(&mut self) {
        if let Some(c) = self.search_cancel.take() {
            c.cancel();
        }
    }
}

impl EventEmitter<CommandPaletteEvent> for CommandPaletteView {}

impl Render for CommandPaletteView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.needs_focus {
            self.needs_focus = false;
            let h = self.query_input.read(cx).focus_handle(cx);
            window.focus(&h, cx);
        }
        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };
        let query = self.query_input.read(cx).value().to_owned();
        let q_lower = query.trim().to_lowercase();
        let hover: Hsla = theme.bg_hover.into();
        let count = self.visible_count(&query);
        let selected = self.selected_idx.min(count.saturating_sub(1));

        let (rows, footer_right): (Vec<_>, String) = match &self.mode {
            PaletteMode::Files { files } => {
                let hits: Vec<_> = files
                    .iter()
                    .filter(|p| q_lower.is_empty() || p.to_lossy_string().to_lowercase().contains(&q_lower))
                    .take(50)
                    .cloned()
                    .collect();
                let list = if hits.is_empty() {
                    vec![empty_row("No matching files", &theme, &fonts)]
                } else {
                    hits.into_iter()
                        .enumerate()
                        .map(|(idx, path)| {
                            let name = path
                                .as_path()
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.to_lossy_string());
                            let rel = self
                                .project_root
                                .as_ref()
                                .and_then(|r| path.as_path().strip_prefix(r.as_path()).ok())
                                .and_then(|p| p.parent())
                                .map(|p| p.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            let lang = LanguageId::from_path(path.as_path());
                            let is_sel = idx == selected;
                            div()
                                .id(("pal-row", idx))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .h(px(30.0))
                                .px(px(10.0))
                                .rounded(px(4.0))
                                .bg(if is_sel {
                                    theme.bg_selected.into()
                                } else {
                                    Hsla::transparent_black()
                                })
                                .hover(move |s| s.bg(hover))
                                .cursor_pointer()
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(CommandPaletteEvent::OpenFile {
                                        path: path.clone(),
                                        line: None,
                                        column: None,
                                    });
                                }))
                                .child(if lang != LanguageId::PlainText {
                                    div()
                                        .w(px(12.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .flex_shrink_0()
                                        .child(
                                            div()
                                                .size(px(6.5))
                                                .rounded_full()
                                                .bg(rgb(lang.file_tint())),
                                        )
                                        .into_any_element()
                                } else {
                                    icon(Icon::File, 12.5, theme.text_muted).into_any_element()
                                })
                                .child(
                                    div()
                                        .font(fonts.ui(if is_sel {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        }))
                                        .text_size(px(12.5))
                                        .text_color(if is_sel {
                                            theme.text_primary
                                        } else {
                                            theme.text_secondary
                                        })
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font(fonts.mono(FontWeight::NORMAL))
                                        .text_size(px(11.0))
                                        .text_color(theme.text_muted)
                                        .child(rel),
                                )
                                .into_any_element()
                        })
                        .collect()
                };
                (list, format!("{} files", files.len()))
            }
            PaletteMode::ProjectSearch => {
                let list = if self.searching {
                    vec![empty_row("Searching project…", &theme, &fonts)]
                } else if q_lower.len() < 2 {
                    vec![empty_row("Type at least 2 characters to search", &theme, &fonts)]
                } else if self.search_hits.is_empty() {
                    vec![empty_row("No matches found", &theme, &fonts)]
                } else {
                    self.search_hits
                        .iter()
                        .take(80)
                        .enumerate()
                        .map(|(idx, hit)| {
                            let is_sel = idx == selected;
                            let rel = self
                                .project_root
                                .as_ref()
                                .and_then(|r| hit.path.as_path().strip_prefix(r.as_path()).ok())
                                .map(|p| p.to_string_lossy().into_owned())
                                .unwrap_or_else(|| hit.path.to_lossy_string());
                            let path = hit.path.clone();
                            let line = hit.line;
                            let col = hit.column;
                            div()
                                .id(("pal-search-row", idx))
                                .flex()
                                .flex_col()
                                .justify_center()
                                .h(px(40.0))
                                .px(px(10.0))
                                .rounded(px(4.0))
                                .bg(if is_sel {
                                    theme.bg_selected.into()
                                } else {
                                    Hsla::transparent_black()
                                })
                                .hover(move |s| s.bg(hover))
                                .cursor_pointer()
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(CommandPaletteEvent::OpenFile {
                                        path: path.clone(),
                                        line: Some(line),
                                        column: Some(col),
                                    });
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .truncate()
                                                .font(fonts.ui(FontWeight::MEDIUM))
                                                .text_size(px(11.5))
                                                .text_color(theme.text_primary)
                                                .child(rel),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .font(fonts.tabular(FontWeight::NORMAL))
                                                .text_size(px(10.5))
                                                .text_color(theme.accent)
                                                .child(format!("{line}:{col}")),
                                        ),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .font(fonts.mono(FontWeight::NORMAL))
                                        .text_size(px(10.5))
                                        .text_color(theme.text_muted)
                                        .child(hit.preview.clone()),
                                )
                                .into_any_element()
                        })
                        .collect()
                };
                (list, format!("{} matches", self.search_hits.len()))
            }
            PaletteMode::Symbols { path, symbols } => {
                let hits: Vec<_> = symbols
                    .iter()
                    .filter(|s| q_lower.is_empty() || s.name.to_lowercase().contains(&q_lower))
                    .take(60)
                    .cloned()
                    .collect();
                let list = if hits.is_empty() {
                    vec![empty_row("No symbols found", &theme, &fonts)]
                } else {
                    hits.into_iter()
                        .enumerate()
                        .map(|(idx, sym)| {
                            let is_sel = idx == selected;
                            let target_path = path.clone();
                            let target_line = sym.line + 1;
                            div()
                                .id(("pal-sym-row", idx))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .h(px(28.0))
                                .px(px(10.0))
                                .rounded(px(4.0))
                                .bg(if is_sel {
                                    theme.bg_selected.into()
                                } else {
                                    Hsla::transparent_black()
                                })
                                .hover(move |s| s.bg(hover))
                                .cursor_pointer()
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(CommandPaletteEvent::OpenFile {
                                        path: target_path.clone(),
                                        line: Some(target_line),
                                        column: Some(1),
                                    });
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .px(px(5.0))
                                                .py(px(1.0))
                                                .rounded(px(3.0))
                                                .bg(theme.bg_badge)
                                                .font(fonts.mono(FontWeight::MEDIUM))
                                                .text_size(px(9.5))
                                                .text_color(theme.accent)
                                                .child(sym.kind),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .font(fonts.mono(FontWeight::NORMAL))
                                                .text_size(px(12.0))
                                                .text_color(theme.text_primary)
                                                .child(sym.name),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font(fonts.tabular(FontWeight::NORMAL))
                                        .text_size(px(10.5))
                                        .text_color(theme.text_muted)
                                        .child(format!(":{target_line}")),
                                )
                                .into_any_element()
                        })
                        .collect()
                };
                (list, format!("{} symbols", symbols.len()))
            }
        };

        div()
            .id("palette-scrim")
            .on_key_down(cx.listener(Self::handle_key_down))
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .pt(px(52.0))
            .bg(theme.bg_scrim)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                cx.emit(CommandPaletteEvent::Dismiss);
            }))
            .child(
                div()
                    .id("palette-card")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .w(px(620.0))
                    .max_h(px(460.0))
                    .rounded(px(8.0))
                    .bg(theme.bg_overlay)
                    .border_1()
                    .border_color(theme.border_strong)
                    .shadow(theme.shadow_overlay())
                    .overflow_hidden()
                    .child(
                        div()
                            .p(px(8.0))
                            .border_b_1()
                            .border_color(theme.border_hairline)
                            .child(self.query_input.clone()),
                    )
                    .child(
                        div()
                            .id("palette-results")
                            .flex_1()
                            .min_h_0()
                            .p(px(5.0))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .children(rows),
                    )
                    .child(
                        div()
                            .h(px(28.0))
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .bg(theme.bg_window)
                            .border_t_1()
                            .border_color(theme.border_hairline)
                            .font(fonts.ui(FontWeight::NORMAL))
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(Keycap::new("↑↓"))
                                            .child("select"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(Keycap::new("Enter"))
                                            .child("open"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(Keycap::new("Esc"))
                                            .child("close"),
                                    ),
                            )
                            .child(footer_right),
                    ),
            )
    }
}

fn empty_row(
    label: &'static str,
    theme: &crate::app::theme::Theme,
    fonts: &crate::app::theme::Fonts,
) -> gpui::AnyElement {
    div()
        .id(gpui::SharedString::from(format!("pal-empty-{label}")))
        .px(px(14.0))
        .py(px(16.0))
        .flex()
        .items_center()
        .justify_center()
        .font(fonts.ui(FontWeight::NORMAL))
        .text_size(px(12.0))
        .text_color(theme.text_muted)
        .child(label)
        .into_any_element()
}
