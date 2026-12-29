use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, Window, div, ease_out_quint, px,
};

use crate::app::app_state::AppState;
use crate::types::{ToastKind, ToastMessage};
use crate::ui::icon::{Icon, icon};

pub struct ToastHost {
    toasts: Vec<ToastMessage>,
    next_id: u64,
}

impl Default for ToastHost {
    fn default() -> Self {
        Self::new()
    }
}

impl ToastHost {
    pub fn new() -> Self {
        Self {
            toasts: Vec::new(),
            next_id: 1,
        }
    }

    pub fn push(&mut self, mut toast: ToastMessage, cx: &mut Context<Self>) {
        toast.id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.toasts.push(toast);
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        cx.notify();
    }

    pub fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        self.toasts.retain(|t| t.id != id);
        cx.notify();
    }
}

impl Render for ToastHost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.toasts.is_empty() {
            return div();
        }
        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };
        let items: Vec<_> = self
            .toasts
            .iter()
            .map(|toast| {
                let id = toast.id;
                let indicator = match toast.kind {
                    ToastKind::Info => theme.accent,
                    ToastKind::Success => theme.success,
                    ToastKind::Warning => theme.caution,
                    ToastKind::Error => theme.danger,
                };
                div()
                    .id(("toast", id as usize))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .w(px(320.0))
                    .px(px(12.0))
                    .py(px(10.0))
                    .bg(theme.bg_overlay)
                    .border_1()
                    .border_color(theme.border_strong)
                    .rounded(px(8.0))
                    .shadow(theme.shadow_overlay())
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.dismiss(id, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .min_w_0()
                                    .child(div().w(px(2.5)).h(px(12.0)).rounded_full().bg(indicator))
                                    .child(
                                        div()
                                            .truncate()
                                            .font(fonts.ui(FontWeight::MEDIUM))
                                            .text_size(px(12.0))
                                            .text_color(theme.text_primary)
                                            .child(toast.title.clone()),
                                    ),
                            )
                            .child(icon(Icon::Close, 11.0, theme.text_muted)),
                    )
                    .when_some(toast.detail.clone(), |el, detail| {
                        el.child(
                            div()
                                .pl(px(10.0))
                                .font(fonts.ui(FontWeight::NORMAL))
                                .text_size(px(11.0))
                                .text_color(theme.text_secondary)
                                .child(detail),
                        )
                    })
                    .with_animation(
                        ("toast-in", id as usize),
                        Animation::new(Duration::from_millis(200)).with_easing(ease_out_quint()),
                        |el, t| el.opacity(t),
                    )
            })
            .collect();

        div().flex().flex_col().gap(px(6.0)).children(items)
    }
}
