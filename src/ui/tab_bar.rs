use gpui::prelude::FluentBuilder;
use gpui::{
    Context, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, Window, div, px, rgb,
};

use crate::app::app_state::AppState;
use crate::editor::state::DocumentId;
use crate::ui::icon::{Icon, icon};

#[derive(Debug, Clone)]
pub struct TabItem {
    pub doc_id: DocumentId,
    pub title: String,
    pub dirty: bool,
    pub tint_rgb: u32,
}

#[derive(Debug, Clone)]
pub enum TabBarEvent {
    Select(DocumentId),
    Close(DocumentId),
}

pub struct TabBarView {
    pub tabs: Vec<TabItem>,
    pub active: Option<DocumentId>,
}

impl Default for TabBarView {
    fn default() -> Self {
        Self::new()
    }
}

impl TabBarView {
    pub fn new() -> Self {
        Self {
            tabs: Vec::new(),
            active: None,
        }
    }
}

impl EventEmitter<TabBarEvent> for TabBarView {}

impl Render for TabBarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.tabs.is_empty() {
            return div();
        }
        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };
        let hover: Hsla = theme.bg_hover.into();

        let items = self.tabs.iter().enumerate().map(|(idx, tab)| {
            let is_active = self.active == Some(tab.doc_id);
            let doc_id = tab.doc_id;
            let close_id = tab.doc_id;
            div()
                .id(("tab", idx))
                .relative()
                .flex()
                .items_center()
                .gap(px(8.0))
                .h(px(34.0))
                .px(px(12.0))
                .bg(if is_active {
                    theme.bg_canvas
                } else {
                    theme.bg_sidebar
                })
                .border_r_1()
                .border_color(theme.border_hairline)
                .hover(move |s| s.bg(hover))
                .cursor_pointer()
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(TabBarEvent::Select(doc_id));
                }))
                // Top accent line matching Zed's active tab indicator without clobbering right border color.
                .when(is_active, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(2.0))
                            .bg(theme.accent),
                    )
                })
                .child(div().size(px(6.0)).rounded_full().bg(rgb(tab.tint_rgb)))
                .child(
                    div()
                        .font(fonts.ui(if is_active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        }))
                        .text_size(px(12.0))
                        .text_color(if is_active {
                            theme.text_primary
                        } else {
                            theme.text_muted
                        })
                        .child(tab.title.clone()),
                )
                .when(tab.dirty, |el| {
                    el.child(div().size(px(5.0)).rounded_full().bg(theme.accent))
                })
                .child(
                    div()
                        .id(("tab-close", idx))
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(16.0))
                        .rounded(px(3.0))
                        .hover(move |s| s.bg(theme.bg_selected))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            cx.emit(TabBarEvent::Close(close_id));
                        }))
                        .child(icon(Icon::Close, 10.0, theme.text_muted)),
                )
        });

        div()
            .flex()
            .items_center()
            .h(px(34.0))
            .w_full()
            .flex_shrink_0()
            .bg(theme.bg_sidebar)
            .border_b_1()
            .border_color(theme.border_hairline)
            .overflow_hidden()
            .children(items)
    }
}
