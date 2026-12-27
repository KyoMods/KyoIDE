use gpui::{
    AppContext, Context, Entity, EventEmitter, Focusable, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Render, StatefulInteractiveElement, Styled,
    Subscription, Window, div, px,
};

use crate::app::app_state::AppState;
use crate::types::HostPath;
use crate::ui::icon::{Icon, icon};
use crate::ui::text_input::{TextInput, TextInputEvent};

#[derive(Debug, Clone)]
pub enum CommandPaletteEvent {
    Dismiss,
    OpenFile(HostPath),
}

/// Instant (0ms, keyboard-first) Command Palette / Quick Open (`Ctrl+P`)
/// styled 1:1 after Scarlet's floating overlay card.
pub struct CommandPaletteView {
    query_input: Entity<TextInput>,
    files: Vec<HostPath>,
    project_root: Option<HostPath>,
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
            TextInput::new("palette-query", "", "Open file…", cx).with_icon(Icon::Magnifier)
        });
        let sub = cx.subscribe(&query_input, |this, _, ev: &TextInputEvent, cx| {
            if let TextInputEvent::Submitted(q) = ev {
                if let Some(first) = this.filtered(q).into_iter().next() {
                    cx.emit(CommandPaletteEvent::OpenFile(first));
                }
            } else {
                cx.notify();
            }
        });
        Self {
            query_input,
            files,
            project_root,
            needs_focus: true,
            _subscriptions: vec![sub],
        }
    }

    fn filtered(&self, query: &str) -> Vec<HostPath> {
        let q = query.trim().to_lowercase();
        self.files
            .iter()
            .filter(|p| q.is_empty() || p.to_lossy_string().to_lowercase().contains(&q))
            .take(40)
            .cloned()
            .collect()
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
        let hover: Hsla = theme.bg_hover.into();

        let rows: Vec<_> = if hits.is_empty() {
            vec![
                div()
                    .id("pal-empty")
                    .px(px(12.0))
                    .py(px(10.0))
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
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.to_lossy_string());
                    let is_first = idx == 0;
                    let open_path = path;
                    div()
                        .id(("pal-row", idx))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .h(px(34.0))
                        .px(px(10.0))
                        .rounded(theme.radius_sm())
                        .bg(if is_first {
                            theme.bg_selected.into()
                        } else {
                            Hsla::transparent_black()
                        })
                        .hover(move |s| s.bg(hover))
                        .cursor_pointer()
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(CommandPaletteEvent::OpenFile(open_path.clone()));
                        }))
                        .child(icon(Icon::File, 13.5, theme.text_muted))
                        .child(
                            div()
                                .font(fonts.ui(FontWeight::MEDIUM))
                                .text_size(px(12.5))
                                .text_color(theme.text_primary)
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
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .pt(px(46.0))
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
                    .w(px(520.0))
                    .max_h(px(440.0))
                    .rounded(theme.radius_lg())
                    .bg(theme.bg_overlay)
                    .border_1()
                    .border_color(theme.border_strong)
                    .shadow(theme.shadow_overlay())
                    .overflow_hidden()
                    .child(
                        div()
                            .p(px(10.0))
                            .border_b_1()
                            .border_color(theme.border_hairline)
                            .child(self.query_input.clone()),
                    )
                    .child(
                        div()
                            .id("palette-results")
                            .flex_1()
                            .min_h_0()
                            .p(px(6.0))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .children(rows),
                    ),
            )
    }
}
