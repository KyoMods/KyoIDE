use gpui::{
    AppContext, Context, Entity, EventEmitter, Focusable, FontWeight, Hsla, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, Render, StatefulInteractiveElement,
    Styled, Subscription, Window, div, px, rgb,
};

use crate::app::app_state::AppState;
use crate::editor::syntax::LanguageId;
use crate::types::HostPath;
use crate::ui::components::Keycap;
use crate::ui::icon::{Icon, icon};
use crate::ui::text_input::{TextInput, TextInputEvent};

#[derive(Debug, Clone)]
pub enum CommandPaletteEvent {
    Dismiss,
    OpenFile(HostPath),
}

/// Instant (0ms, keyboard-first) Zed-style Quick Open (`Ctrl+P`) with Up/Down arrow
/// navigation, language-tinted file dots, focused border ring, and shortcut footer.
pub struct CommandPaletteView {
    query_input: Entity<TextInput>,
    files: Vec<HostPath>,
    project_root: Option<HostPath>,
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
        let query_input = cx.new(|cx| {
            TextInput::new("palette-query", "", "Search files in project…", cx)
                .with_icon(Icon::Magnifier)
        });
        let sub = cx.subscribe(&query_input, |this, _, ev: &TextInputEvent, cx| {
            if let TextInputEvent::Submitted(q) = ev {
                let hits = this.filtered(q);
                if let Some(target) = hits.get(this.selected_idx).or_else(|| hits.first()) {
                    cx.emit(CommandPaletteEvent::OpenFile(target.clone()));
                }
            } else {
                this.selected_idx = 0;
                cx.notify();
            }
        });
        Self {
            query_input,
            files,
            project_root,
            selected_idx: 0,
            needs_focus: true,
            _subscriptions: vec![sub],
        }
    }

    fn filtered(&self, query: &str) -> Vec<HostPath> {
        let q = query.trim().to_lowercase();
        self.files
            .iter()
            .filter(|p| q.is_empty() || p.to_lossy_string().to_lowercase().contains(&q))
            .take(50)
            .cloned()
            .collect()
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let count = self.filtered(self.query_input.read(cx).value()).len();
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
        let hits = self.filtered(&query);
        let selected = self.selected_idx.min(hits.len().saturating_sub(1));
        let hover: Hsla = theme.bg_hover.into();

        let rows: Vec<_> = if hits.is_empty() {
            vec![
                div()
                    .id("pal-empty")
                    .px(px(14.0))
                    .py(px(16.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .font(fonts.ui(FontWeight::NORMAL))
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child("No matching files")
                    .into_any_element(),
            ]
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
                    let open_path = path;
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
                            cx.emit(CommandPaletteEvent::OpenFile(open_path.clone()));
                        }))
                        .child(if lang != LanguageId::PlainText {
                            div()
                                .w(px(12.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .child(div().size(px(6.5)).rounded_full().bg(rgb(lang.file_tint())))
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
                    .w(px(560.0))
                    .max_h(px(440.0))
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
                                    .child(div().flex().items_center().gap(px(4.0)).child(Keycap::new("↑↓")).child("select"))
                                    .child(div().flex().items_center().gap(px(4.0)).child(Keycap::new("Enter")).child("open"))
                                    .child(div().flex().items_center().gap(px(4.0)).child(Keycap::new("Esc")).child("close")),
                            )
                            .child(format!("{} files", self.files.len())),
                    ),
            )
    }
}
