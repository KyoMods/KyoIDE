use gpui::{
    App, ClickEvent, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    RenderOnce, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::app::app_state::AppState;
use crate::ui::icon::{Icon, icon};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonVariant {
    Primary,
    Secondary,
    Ghost,
}

/// Shared control following Scarlet's quiet fill grammar:
/// secondary controls use borderless `badge` wash; the single accent stays
/// reserved for the primary action.
type ButtonClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: Option<SharedString>,
    glyph: Option<Icon>,
    variant: ButtonVariant,
    height: f32,
    disabled: bool,
    on_click: Option<ButtonClickHandler>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            label: None,
            glyph: None,
            variant: ButtonVariant::Secondary,
            height: 24.0,
            disabled: false,
            on_click: None,
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn icon(mut self, glyph: Icon) -> Self {
        self.glyph = Some(glyph);
        self
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = cx.global::<AppState>();
        let theme = state.theme;
        let font = state.fonts.ui(FontWeight::MEDIUM);
        let focus_ring: Hsla = theme.focus_ring().into();

        let (bg, hover_bg, fg, hover_fg): (Hsla, Hsla, Hsla, Hsla) = match self.variant {
            ButtonVariant::Primary => (
                theme.accent.into(),
                theme.accent_hover(),
                theme.on_accent.into(),
                theme.on_accent.into(),
            ),
            ButtonVariant::Secondary => (
                theme.bg_badge.into(),
                theme.bg_hover.into(),
                theme.text_secondary.into(),
                theme.text_primary.into(),
            ),
            ButtonVariant::Ghost => (
                Hsla::transparent_black(),
                theme.bg_hover.into(),
                theme.text_muted.into(),
                theme.text_secondary.into(),
            ),
        };

        let mut el = div()
            .id(self.id)
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .h(px(self.height))
            .px(px(if self.label.is_some() { 10.0 } else { 6.0 }))
            .flex_shrink_0()
            .rounded(theme.radius_sm())
            .bg(bg)
            // Always reserve the 1px border so focus never shifts layout.
            .border_1()
            .border_color(Hsla::transparent_black())
            .text_color(fg)
            .font(font)
            .text_size(px(12.0));

        if self.disabled {
            el = el.opacity(0.45);
        } else {
            el = el
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .active(|s| s.opacity(0.84))
                .focus(move |s| s.border_color(focus_ring));
            if let Some(handler) = self.on_click {
                el = el.on_click(handler);
            }
        }

        if let Some(glyph) = self.glyph {
            el = el.child(icon(glyph, 13.0, fg));
        }
        if let Some(label) = self.label {
            el = el.child(label);
        }
        el
    }
}

/// Matte square well matching Scarlet's `Artwork` slot — used for monochrome
/// template icons and project monograms so rows share one calm visual weight.
#[derive(IntoElement)]
pub struct Well {
    size: f32,
    glyph: Option<Icon>,
    text: Option<SharedString>,
    active: bool,
}

impl Well {
    pub fn icon(size: f32, glyph: Icon) -> Self {
        Self {
            size,
            glyph: Some(glyph),
            text: None,
            active: false,
        }
    }

    pub fn monogram(size: f32, text: impl Into<SharedString>) -> Self {
        Self {
            size,
            glyph: None,
            text: Some(text.into()),
            active: false,
        }
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }
}

impl RenderOnce for Well {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = cx.global::<AppState>();
        let theme = state.theme;
        let fg: Hsla = if self.active {
            theme.accent.into()
        } else {
            theme.text_muted.into()
        };

        let mut box_el = div()
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .w(px(self.size))
            .h(px(self.size))
            .rounded(px(5.0))
            .bg(theme.bg_inset)
            .border_1()
            .border_color(theme.border_inset);

        if let Some(glyph) = self.glyph {
            box_el = box_el.child(icon(glyph, 14.0, fg));
        } else if let Some(text) = self.text {
            box_el = box_el.child(
                div()
                    .font(state.fonts.ui(FontWeight::MEDIUM))
                    .text_size(px(11.0))
                    .text_color(if self.active {
                        theme.text_primary
                    } else {
                        theme.text_secondary
                    })
                    .child(text),
            );
        }
        box_el
    }
}

/// Sentence-case section caption (untracked, quiet muted ink).
#[derive(IntoElement)]
pub struct SectionLabel {
    label: SharedString,
}

impl SectionLabel {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
        }
    }
}

impl RenderOnce for SectionLabel {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = cx.global::<AppState>();
        div()
            .flex_shrink_0()
            .font(state.fonts.ui(FontWeight::MEDIUM))
            .text_size(px(11.0))
            .text_color(state.theme.text_muted)
            .child(self.label)
    }
}

/// Quiet shortcut keycap hint.
#[derive(IntoElement)]
pub struct Keycap {
    label: SharedString,
}

impl Keycap {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
        }
    }
}

impl RenderOnce for Keycap {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = cx.global::<AppState>();
        div()
            .px(px(5.0))
            .py(px(1.0))
            .rounded(px(4.0))
            .bg(state.theme.bg_badge)
            .font(state.fonts.tabular(FontWeight::NORMAL))
            .text_size(px(10.0))
            .text_color(state.theme.text_muted)
            .child(self.label)
    }
}

/// Quiet pill for non-interactive labels (e.g. build profile name).
#[derive(IntoElement)]
pub struct MetaPill {
    text: SharedString,
}

impl MetaPill {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self { text: text.into() }
    }
}

impl RenderOnce for MetaPill {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = cx.global::<AppState>();
        div()
            .px(px(6.0))
            .py(px(2.0))
            .rounded(px(4.0))
            .bg(state.theme.bg_badge)
            .font(state.fonts.tabular(FontWeight::NORMAL))
            .text_size(px(11.0))
            .text_color(state.theme.text_muted)
            .child(self.text)
    }
}

/// Scarlet-style ruled key/value table row.
#[derive(IntoElement)]
pub struct MetaRow {
    label: SharedString,
    value: SharedString,
    divided: bool,
}

impl MetaRow {
    pub fn new(label: impl Into<SharedString>, value: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            divided: true,
        }
    }

    pub fn undivided(mut self) -> Self {
        self.divided = false;
        self
    }
}

impl RenderOnce for MetaRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = cx.global::<AppState>();
        let theme = state.theme;
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .h(px(28.0))
            .flex_shrink_0();
        if self.divided {
            row = row.border_t_1().border_color(theme.border_hairline);
        }
        row.child(
            div()
                .flex_shrink_0()
                .font(state.fonts.ui(FontWeight::NORMAL))
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child(self.label),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .font(state.fonts.tabular(FontWeight::NORMAL))
                .text_size(px(12.0))
                .text_color(theme.text_secondary)
                .child(self.value),
        )
    }
}
