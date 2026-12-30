use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt, Context, FontWeight, Hsla, InteractiveElement, IntoElement,
    ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, ease_out_quint, px,
    relative,
};

use crate::app::app_state::AppState;
use crate::types::{ToastKind, ToastMessage};
use crate::ui::icon::{Icon, icon};

const TOAST_LIFETIME: Duration = Duration::from_secs(5);
const TOAST_EXIT_DURATION: Duration = Duration::from_millis(240);
const TOAST_TICK_INTERVAL: Duration = Duration::from_millis(50);

struct ActiveToast {
    msg: ToastMessage,
    remaining: Duration,
    hovered: bool,
    exit_started_at: Option<Instant>,
}

/// Animated toast stack with 5-second auto-dismiss, hover-to-pause,
/// bottom progress indicator, and smooth enter/exit transitions.
pub struct ToastHost {
    toasts: Vec<ActiveToast>,
    next_id: u64,
    last_tick: Instant,
    tick_task: Option<gpui::Task<()>>,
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
            last_tick: Instant::now(),
            tick_task: None,
        }
    }

    pub fn push(&mut self, mut toast: ToastMessage, cx: &mut Context<Self>) {
        toast.id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.toasts.push(ActiveToast {
            msg: toast,
            remaining: TOAST_LIFETIME,
            hovered: false,
            exit_started_at: None,
        });
        if self.toasts.len() > 5 {
            self.toasts.remove(0);
        }
        self.last_tick = Instant::now();
        self.ensure_ticker(cx);
        cx.notify();
    }

    pub fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(t) = self.toasts.iter_mut().find(|t| t.msg.id == id)
            && t.exit_started_at.is_none()
        {
            t.exit_started_at = Some(Instant::now());
            self.ensure_ticker(cx);
            cx.notify();
        }
    }

    fn set_hovered(&mut self, id: u64, hovered: bool, cx: &mut Context<Self>) {
        if let Some(t) = self.toasts.iter_mut().find(|t| t.msg.id == id)
            && t.hovered != hovered
        {
            t.hovered = hovered;
            cx.notify();
        }
    }

    fn ensure_ticker(&mut self, cx: &mut Context<Self>) {
        if self.tick_task.is_some() || self.toasts.is_empty() {
            return;
        }
        self.tick_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TOAST_TICK_INTERVAL).await;
                let keep_running = this
                    .update(cx, |host, cx| {
                        let now = Instant::now();
                        let dt = now.saturating_duration_since(host.last_tick);
                        host.last_tick = now;

                        for t in &mut host.toasts {
                            if t.exit_started_at.is_none() && !t.hovered {
                                t.remaining = t.remaining.saturating_sub(dt);
                                if t.remaining.is_zero() {
                                    t.exit_started_at = Some(now);
                                }
                            }
                        }
                        host.toasts.retain(|t| {
                            t.exit_started_at
                                .is_none_or(|started| now.saturating_duration_since(started) < TOAST_EXIT_DURATION)
                        });
                        if host.toasts.is_empty() {
                            host.tick_task = None;
                            cx.notify();
                            false
                        } else {
                            cx.notify();
                            true
                        }
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        }));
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
        let now = Instant::now();
        let items: Vec<_> = self
            .toasts
            .iter()
            .map(|entry| {
                let id = entry.msg.id;
                let (accent_rgb, badge_glyph) = match entry.msg.kind {
                    ToastKind::Info => (theme.accent, Some(Icon::Activity)),
                    ToastKind::Success => (theme.success, Some(Icon::Check)),
                    ToastKind::Warning => (theme.caution, None),
                    ToastKind::Error => (theme.danger, Some(Icon::Close)),
                };
                let accent: Hsla = accent_rgb.into();
                let tint_bg = accent.opacity(0.14);
                let border_tint = if entry.hovered {
                    accent.opacity(0.55)
                } else {
                    Hsla::from(theme.border_strong)
                };
                let progress = (entry.remaining.as_secs_f32() / TOAST_LIFETIME.as_secs_f32())
                    .clamp(0.0, 1.0);
                let (exit_opacity, exit_shift) = if let Some(started) = entry.exit_started_at {
                    let t = (now.saturating_duration_since(started).as_secs_f32()
                        / TOAST_EXIT_DURATION.as_secs_f32())
                    .clamp(0.0, 1.0);
                    let eased = t * t;
                    (1.0 - eased, 18.0 * eased)
                } else {
                    (1.0, 0.0)
                };
                let close_hover = Hsla::from(theme.bg_hover);

                div()
                    .id(("toast", id as usize))
                    .relative()
                    .flex()
                    .flex_col()
                    .w(px(344.0))
                    .bg(Hsla::from(theme.bg_overlay).opacity(0.96))
                    .border_1()
                    .border_color(border_tint)
                    .rounded(px(10.0))
                    .shadow(theme.shadow_overlay())
                    .overflow_hidden()
                    .opacity(exit_opacity)
                    .left(px(exit_shift))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        this.set_hovered(id, *hovered, cx);
                    }))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.dismiss(id, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(10.0))
                            .px(px(12.0))
                            .py(px(10.0))
                            .child(
                                div()
                                    .size(px(22.0))
                                    .mt(px(1.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(tint_bg)
                                    .border_1()
                                    .border_color(accent.opacity(0.32))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(if let Some(glyph) = badge_glyph {
                                        icon(glyph, 11.5, accent).into_any_element()
                                    } else {
                                        div()
                                            .size(px(6.5))
                                            .rounded_full()
                                            .bg(accent)
                                            .into_any_element()
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .font(fonts.ui(FontWeight::SEMIBOLD))
                                            .text_size(px(12.5))
                                            .text_color(theme.text_primary)
                                            .child(entry.msg.title.clone()),
                                    )
                                    .when_some(entry.msg.detail.clone(), |el, detail| {
                                        el.child(
                                            div()
                                                .font(fonts.ui(FontWeight::NORMAL))
                                                .text_size(px(11.5))
                                                .text_color(theme.text_secondary)
                                                .child(detail),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .size(px(20.0))
                                    .flex_shrink_0()
                                    .rounded(px(5.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .hover(move |s| s.bg(close_hover))
                                    .child(icon(Icon::Close, 11.0, theme.text_muted)),
                            ),
                    )
                    // Subtle 5s auto-dismiss countdown bar (pauses while hovered)
                    .child(
                        div()
                            .h(px(2.0))
                            .w_full()
                            .bg(accent.opacity(0.12))
                            .child(div().h_full().w(relative(progress)).bg(accent.opacity(0.8))),
                    )
                    .with_animation(
                        ("toast-in", id as usize),
                        Animation::new(Duration::from_millis(240)).with_easing(ease_out_quint()),
                        move |el, t| {
                            el.opacity(t * exit_opacity)
                                .left(px((1.0 - t) * 20.0 + exit_shift))
                        },
                    )
            })
            .collect();

        div().flex().flex_col().gap(px(8.0)).children(items)
    }
}
