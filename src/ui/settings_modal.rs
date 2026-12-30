use std::collections::HashMap;

use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Context, ElementId, Entity, FocusHandle, Focusable, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div, px, rgb,
};

use crate::app::app_state::AppState;
use crate::app::fonts::{FontChoice, available_mono_families, is_bundled_mono};
use crate::app::theme::{ColorThemeId, Fonts, Theme};
use crate::config::models::AppConfig;
use crate::lsp::builtin::BUILTIN_SERVER_ID;
use crate::lsp::client::LspStatus;
use crate::lsp::registry::{LspAvailability, LspServerKind};
use crate::ui::components::{Button, ButtonVariant, Keycap, MetaRow, SectionLabel};
use crate::ui::icon::{Icon, icon};
use crate::ui::text_input::{TextInput, TextInputEvent};
use crate::ui::window_drag::start_window_drag;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    #[default]
    Appearance,
    Editor,
    Languages,
    Toolchains,
    AnathemaVm,
    Mcp,
}

impl SettingsSection {
    const ALL: [(Self, &'static str, &'static str); 6] = [
        (Self::Appearance, "Appearance", "Appearance Settings"),
        (Self::Editor, "Editor", "Editor Settings"),
        (Self::Languages, "Languages & Tools", "Language Server Settings"),
        (Self::Toolchains, "Toolchains", "Toolchain Paths"),
        (Self::AnathemaVm, "Anathema VM", "Headless macOS VM"),
        (Self::Mcp, "MCP Server", "Model Context Protocol"),
    ];

    fn title(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(s, _, _)| *s == self)
            .map_or("Appearance", |(_, t, _)| *t)
    }

    fn subtitle(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(s, _, _)| *s == self)
            .map_or("Appearance Settings", |(_, _, sub)| *sub)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DropdownKind {
    ColorTheme,
    UiFont,
    MonoFont,
    FontSize,
    LineHeight,
    TabSize,
}

#[derive(Debug, Clone)]
pub enum SettingsModalEvent {
    Close,
    ThemeChanged,
    LspConfigChanged,
    OpenConfigFile,
    CopyInstallCmd(String),
    VmAutoSetup,
    VmPickFirmware,
    VmPickDiskImage,
    VmBootInstaller,
    VmOpenWslWizard,
    CopyMcpConfig,
}

/// Dedicated Zed-style Settings window opened via `cx.open_window(...)`.
/// Matches Zed's quiet two-pane layout: minimal top close strip, chevron navbar
/// with search and `Ctrl-Shift-E` focus hint, `User` scope pill + `Edit in config.toml`,
/// ruled rows, compact switches, and dropdown selectors.
pub struct SettingsModalView {
    focus_handle: FocusHandle,
    pub section: SettingsSection,
    pub lsp_availability: Vec<LspAvailability>,
    pub lsp_statuses: HashMap<&'static str, LspStatus>,
    open_dropdown: Option<DropdownKind>,
    search_input: Entity<TextInput>,
    events_tx: flume::Sender<SettingsModalEvent>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsModalView {
    pub fn new(
        lsp_availability: Vec<LspAvailability>,
        lsp_statuses: HashMap<&'static str, LspStatus>,
        events_tx: flume::Sender<SettingsModalEvent>,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| {
            TextInput::new("settings-search", "", "Search settings...", cx).with_icon(Icon::Magnifier)
        });
        let sub = cx.subscribe(&search_input, |this, _, _: &TextInputEvent, cx| {
            this.open_dropdown = None;
            cx.notify();
        });
        Self {
            focus_handle: cx.focus_handle(),
            section: SettingsSection::Appearance,
            lsp_availability,
            lsp_statuses,
            open_dropdown: None,
            search_input,
            events_tx,
            _subscriptions: vec![sub],
        }
    }

    fn emit(&self, event: SettingsModalEvent) {
        let _ = self.events_tx.try_send(event);
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        if mods.control && mods.shift && key.eq_ignore_ascii_case("e") {
            let handle = self.search_input.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
            cx.stop_propagation();
            return;
        }
        if key == "escape" {
            if self.open_dropdown.take().is_some() {
                cx.notify();
            } else {
                self.emit(SettingsModalEvent::Close);
                window.remove_window();
            }
            cx.stop_propagation();
        }
    }

    fn toggle_dropdown(&mut self, kind: DropdownKind, cx: &mut Context<Self>) {
        self.open_dropdown = if self.open_dropdown == Some(kind) {
            None
        } else {
            Some(kind)
        };
        cx.notify();
    }
}

impl Focusable for SettingsModalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn matches_query(query: &str, keywords: &str) -> bool {
    query.is_empty() || keywords.to_ascii_lowercase().contains(query)
}

fn zed_switch(
    id: impl Into<ElementId>,
    enabled: bool,
    theme: Theme,
    on_toggle: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(34.0))
        .h(px(18.0))
        .p(px(2.0))
        .flex()
        .items_center()
        .when(enabled, |el| el.justify_end())
        .rounded_full()
        .bg(if enabled {
            theme.accent
        } else {
            theme.bg_inset
        })
        .border_1()
        .border_color(if enabled {
            theme.accent
        } else {
            theme.border_strong
        })
        .cursor_pointer()
        .active(|s| s.opacity(0.84))
        .on_click(move |_, _, cx| on_toggle(cx))
        .child(
            div()
                .size(px(12.0))
                .rounded_full()
                .bg(if enabled {
                    theme.text_primary
                } else {
                    theme.text_secondary
                }),
        )
}

fn zed_row(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    theme: Theme,
    fonts: &Fonts,
    control: impl IntoElement,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(24.0))
        .py(px(14.0))
        .border_b_1()
        .border_color(theme.border_hairline)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .font(fonts.ui(FontWeight::MEDIUM))
                        .text_size(px(13.0))
                        .text_color(theme.text_primary)
                        .child(title.into()),
                )
                .child(
                    div()
                        .font(fonts.ui(FontWeight::NORMAL))
                        .text_size(px(11.5))
                        .line_height(px(16.0))
                        .text_color(theme.text_muted)
                        .child(description.into()),
                ),
        )
        .child(div().flex_shrink_0().child(control))
}

fn zed_dropdown_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    is_open: bool,
    theme: Theme,
    font: gpui::Font,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover: Hsla = theme.bg_hover.into();
    div()
        .id(id)
        .h(px(26.0))
        .min_w(px(124.0))
        .px(px(10.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .rounded(px(5.0))
        .bg(if is_open {
            theme.bg_selected
        } else {
            theme.bg_inset
        })
        .border_1()
        .border_color(if is_open {
            theme.accent
        } else {
            theme.border_strong
        })
        .hover(move |s| s.bg(hover))
        .cursor_pointer()
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(
            div()
                .font(font)
                .text_size(px(12.0))
                .text_color(theme.text_primary)
                .truncate()
                .child(label.into()),
        )
        .child(icon(Icon::AltArrowDown, 11.0, theme.text_muted))
}

fn dropdown_menu_tray(
    theme: Theme,
    children: impl IntoElement,
) -> impl IntoElement {
    div()
        .mt(px(6.0))
        .mb(px(8.0))
        .p(px(4.0))
        .flex()
        .flex_col()
        .gap(px(1.0))
        .rounded(px(6.0))
        .bg(theme.bg_overlay)
        .border_1()
        .border_color(theme.border_strong)
        .shadow(theme.shadow_overlay())
        .child(children)
}

struct DropdownStyle {
    theme: Theme,
    font: gpui::Font,
    ui_font: gpui::Font,
}

fn dropdown_option_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    badge: Option<&'static str>,
    active: bool,
    style: DropdownStyle,
    on_pick: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let DropdownStyle {
        theme,
        font,
        ui_font,
    } = style;
    let hover: Hsla = theme.bg_hover.into();
    div()
        .id(id)
        .h(px(28.0))
        .px(px(10.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .rounded(px(4.0))
        .bg(if active {
            theme.bg_selected.into()
        } else {
            Hsla::transparent_black()
        })
        .hover(move |s| s.bg(hover))
        .cursor_pointer()
        .on_click(move |_, window, cx| on_pick(window, cx))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .min_w_0()
                .child(
                    div()
                        .font(font)
                        .text_size(px(12.0))
                        .text_color(if active {
                            theme.text_primary
                        } else {
                            theme.text_secondary
                        })
                        .truncate()
                        .child(label.into()),
                )
                .when_some(badge, |el, text| {
                    el.child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .bg(theme.bg_badge)
                            .font(ui_font)
                            .text_size(px(9.5))
                            .text_color(theme.text_muted)
                            .child(text),
                    )
                }),
        )
        .when(active, |el| el.child(icon(Icon::Check, 12.0, theme.accent)))
}

fn theme_swatch_strip(
    tid: ColorThemeId,
    active_theme: Theme,
    fonts: &Fonts,
    events_tx: flume::Sender<SettingsModalEvent>,
    entity: Entity<SettingsModalView>,
) -> impl IntoElement {
    let p = Theme::from_id(tid);
    let active = active_theme.id == tid;
    let hover: Hsla = active_theme.bg_hover.into();
    div()
        .id(("theme-swatch", tid as usize))
        .w(px(120.0))
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(px(6.0))
        .bg(active_theme.bg_inset)
        .border_1()
        .border_color(if active {
            active_theme.accent
        } else {
            active_theme.border_hairline
        })
        .hover(move |s| s.bg(hover))
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            cx.global_mut::<AppState>().set_color_theme(tid);
            let _ = events_tx.try_send(SettingsModalEvent::ThemeChanged);
            entity.update(cx, |this, cx| {
                this.open_dropdown = None;
                cx.notify();
            });
        })
        .child(
            div()
                .h(px(32.0))
                .w_full()
                .flex()
                .child(div().w(px(26.0)).h_full().bg(p.bg_sidebar).border_r_1().border_color(p.border_hairline))
                .child(
                    div()
                        .flex_1()
                        .h_full()
                        .p(px(5.0))
                        .bg(p.bg_canvas)
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap(px(3.0))
                        .child(
                            div()
                                .flex()
                                .gap(px(3.0))
                                .child(div().w(px(16.0)).h(px(3.0)).rounded(px(1.5)).bg(p.syntax.keyword))
                                .child(div().w(px(26.0)).h(px(3.0)).rounded(px(1.5)).bg(p.syntax.function)),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(3.0))
                                .child(div().w(px(22.0)).h(px(3.0)).rounded(px(1.5)).bg(p.syntax.string))
                                .child(div().w(px(14.0)).h(px(3.0)).rounded(px(1.5)).bg(p.accent)),
                        ),
                ),
        )
        .child(
            div()
                .px(px(8.0))
                .py(px(5.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(4.0))
                .child(
                    div()
                        .truncate()
                        .font(fonts.ui(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        }))
                        .text_size(px(11.0))
                        .text_color(if active {
                            active_theme.text_primary
                        } else {
                            active_theme.text_secondary
                        })
                        .child(tid.label()),
                )
                .when(active, |el| {
                    el.child(div().size(px(6.0)).rounded_full().bg(active_theme.accent))
                }),
        )
}

fn live_code_preview(theme: Theme, fonts: &Fonts, cfg: &AppConfig) -> impl IntoElement {
    let preview_size = cfg.editor_font_size.clamp(11.0, 18.0);
    let line_h = (preview_size * cfg.editor_line_height.clamp(1.25, 1.8)).round();
    let s = theme.syntax;
    let tok = |txt: &'static str, color: gpui::Rgba| {
        div()
            .font(fonts.mono(FontWeight::NORMAL))
            .text_size(px(preview_size))
            .text_color(color)
            .child(txt)
    };
    let line = |n: &'static str, body: gpui::AnyElement| {
        div()
            .flex()
            .items_center()
            .h(px(line_h))
            .px(px(12.0))
            .child(
                div()
                    .w(px(22.0))
                    .flex_shrink_0()
                    .font(fonts.mono(FontWeight::NORMAL))
                    .text_size(px((preview_size - 1.5).max(10.0)))
                    .text_color(theme.text_muted)
                    .child(n),
            )
            .child(body)
    };

    div()
        .my(px(12.0))
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(px(6.0))
        .bg(theme.bg_inset)
        .border_1()
        .border_color(theme.border_hairline)
        .child(
            div()
                .py(px(6.0))
                .flex()
                .flex_col()
                .child(line(
                    "1",
                    tok("// Привет, KyoIDE — -> != >= ===", s.comment).into_any_element(),
                ))
                .child(line(
                    "2",
                    div()
                        .flex()
                        .child(tok("func ", s.keyword))
                        .child(tok("greet", s.function))
                        .child(tok("(n: ", theme.text_primary))
                        .child(tok("Int", s.ty))
                        .child(tok(") -> ", s.operator))
                        .child(tok("Bool", s.ty))
                        .child(tok(" { n != ", theme.text_primary))
                        .child(tok("0", s.number))
                        .child(tok(" }", theme.text_primary))
                        .into_any_element(),
                )),
        )
}

impl SettingsModalView {
    fn render_appearance(
        &self,
        theme: Theme,
        fonts: &Fonts,
        cfg: &AppConfig,
        mono_choices: Vec<SharedString>,
        entity: Entity<Self>,
    ) -> gpui::AnyElement {
        let tx = self.events_tx.clone();
        let ent_dd_theme = entity.clone();
        let ent_dd_ui = entity.clone();
        let ent_dd_mono = entity.clone();
        let ent_dd_size = entity.clone();
        let ent_dd_lh = entity.clone();
        let ent_lig = entity.clone();

        let swatches = ColorThemeId::ALL
            .into_iter()
            .map(|tid| theme_swatch_strip(tid, theme, fonts, tx.clone(), entity.clone()));

        let theme_menu = (self.open_dropdown == Some(DropdownKind::ColorTheme)).then(|| {
            let rows = ColorThemeId::ALL.into_iter().map(|tid| {
                let ent = entity.clone();
                let tx_in = tx.clone();
                dropdown_option_row(
                    ("dd-theme", tid as usize),
                    tid.label(),
                    Some(tid.description()),
                    theme.id == tid,
                    DropdownStyle {
                        theme,
                        font: fonts.ui(FontWeight::NORMAL),
                        ui_font: fonts.ui(FontWeight::NORMAL),
                    },
                    move |_, cx| {
                        cx.global_mut::<AppState>().set_color_theme(tid);
                        let _ = tx_in.try_send(SettingsModalEvent::ThemeChanged);
                        ent.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                )
            });
            dropdown_menu_tray(theme, div().flex().flex_col().children(rows))
        });

        let ui_font_menu = (self.open_dropdown == Some(DropdownKind::UiFont)).then(|| {
            let rows = FontChoice::ALL.into_iter().map(|choice| {
                let ent = entity.clone();
                let tx_in = tx.clone();
                dropdown_option_row(
                    ("dd-ui-font", choice as usize),
                    choice.family(),
                    Some(choice.note()),
                    fonts.choice == choice,
                    DropdownStyle {
                        theme,
                        font: Fonts::ui_for(choice, FontWeight::NORMAL),
                        ui_font: fonts.ui(FontWeight::NORMAL),
                    },
                    move |_, cx| {
                        cx.global_mut::<AppState>().set_ui_font(choice);
                        let _ = tx_in.try_send(SettingsModalEvent::ThemeChanged);
                        ent.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                )
            });
            dropdown_menu_tray(theme, div().flex().flex_col().children(rows))
        });

        let mono_font_menu = (self.open_dropdown == Some(DropdownKind::MonoFont)).then(|| {
            let rows = mono_choices.into_iter().enumerate().map(|(idx, fam)| {
                let badge = if fam.as_ref() == "Lilex" {
                    Some("Zed default")
                } else if is_bundled_mono(fam.as_ref()) {
                    Some("Bundled")
                } else {
                    None
                };
                let ent = entity.clone();
                let tx_in = tx.clone();
                let set_fam = fam.clone();
                let active = fonts.mono == fam;
                dropdown_option_row(
                    ("dd-mono-font", idx),
                    fam.clone(),
                    badge,
                    active,
                    DropdownStyle {
                        theme,
                        font: fonts.mono_for(fam, FontWeight::NORMAL),
                        ui_font: fonts.ui(FontWeight::NORMAL),
                    },
                    move |_, cx| {
                        cx.global_mut::<AppState>()
                            .set_editor_font_family(set_fam.to_string());
                        let _ = tx_in.try_send(SettingsModalEvent::ThemeChanged);
                        ent.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                )
            });
            dropdown_menu_tray(theme, div().flex().flex_col().children(rows))
        });

        let size_menu = (self.open_dropdown == Some(DropdownKind::FontSize)).then(|| {
            let rows = [11.0f32, 12.0, 13.0, 14.0, 15.0, 16.0, 18.0, 20.0]
                .into_iter()
                .enumerate()
                .map(|(idx, sz)| {
                    let ent = entity.clone();
                    let tx_in = tx.clone();
                    dropdown_option_row(
                        ("dd-font-size", idx),
                        format!("{sz:.0} px"),
                        None,
                        (cfg.editor_font_size - sz).abs() < 0.25,
                        DropdownStyle {
                            theme,
                            font: fonts.tabular(FontWeight::NORMAL),
                            ui_font: fonts.ui(FontWeight::NORMAL),
                        },
                        move |_, cx| {
                            cx.global_mut::<AppState>().set_editor_font_size(sz);
                            let _ = tx_in.try_send(SettingsModalEvent::ThemeChanged);
                            ent.update(cx, |this, cx| {
                                this.open_dropdown = None;
                                cx.notify();
                            });
                        },
                    )
                });
            dropdown_menu_tray(theme, div().flex().flex_col().children(rows))
        });

        let lh_menu = (self.open_dropdown == Some(DropdownKind::LineHeight)).then(|| {
            let rows = [1.25f32, 1.35, 1.45, 1.55, 1.7]
                .into_iter()
                .enumerate()
                .map(|(idx, lh)| {
                    let ent = entity.clone();
                    let tx_in = tx.clone();
                    dropdown_option_row(
                        ("dd-lh", idx),
                        format!("{lh:.2}×"),
                        None,
                        (cfg.editor_line_height - lh).abs() < 0.03,
                        DropdownStyle {
                            theme,
                            font: fonts.tabular(FontWeight::NORMAL),
                            ui_font: fonts.ui(FontWeight::NORMAL),
                        },
                        move |_, cx| {
                            cx.global_mut::<AppState>().set_editor_line_height(lh);
                            let _ = tx_in.try_send(SettingsModalEvent::ThemeChanged);
                            ent.update(cx, |this, cx| {
                                this.open_dropdown = None;
                                cx.notify();
                            });
                        },
                    )
                });
            dropdown_menu_tray(theme, div().flex().flex_col().children(rows))
        });

        div()
            .flex()
            .flex_col()
            .child(zed_row(
                "Theme",
                "Color palette used across workspace chrome and syntax highlighting.",
                theme,
                fonts,
                zed_dropdown_button(
                    "btn-dd-theme",
                    theme.id.label(),
                    self.open_dropdown == Some(DropdownKind::ColorTheme),
                    theme,
                    fonts.ui(FontWeight::NORMAL),
                    move |_, cx| {
                        ent_dd_theme.update(cx, |this, cx| {
                            this.toggle_dropdown(DropdownKind::ColorTheme, cx);
                        });
                    },
                ),
            ))
            .when_some(theme_menu, |el, m| el.child(m))
            .child(
                div()
                    .py(px(12.0))
                    .border_b_1()
                    .border_color(theme.border_hairline)
                    .flex()
                    .flex_wrap()
                    .gap(px(8.0))
                    .children(swatches),
            )
            .child(zed_row(
                "UI Font Family",
                "Embedded sans-serif typeface for windows, menus, and panels (Latin + Cyrillic).",
                theme,
                fonts,
                zed_dropdown_button(
                    "btn-dd-ui-font",
                    fonts.choice.family(),
                    self.open_dropdown == Some(DropdownKind::UiFont),
                    theme,
                    fonts.ui(FontWeight::NORMAL),
                    move |_, cx| {
                        ent_dd_ui.update(cx, |this, cx| {
                            this.toggle_dropdown(DropdownKind::UiFont, cx);
                        });
                    },
                ),
            ))
            .when_some(ui_font_menu, |el, m| el.child(m))
            .child(zed_row(
                "Buffer Font Family",
                "Monospace font for code editor and consoles. Lilex and Adwaita Mono are bundled.",
                theme,
                fonts,
                zed_dropdown_button(
                    "btn-dd-mono-font",
                    fonts.mono.clone(),
                    self.open_dropdown == Some(DropdownKind::MonoFont),
                    theme,
                    fonts.mono(FontWeight::NORMAL),
                    move |_, cx| {
                        ent_dd_mono.update(cx, |this, cx| {
                            this.toggle_dropdown(DropdownKind::MonoFont, cx);
                        });
                    },
                ),
            ))
            .when_some(mono_font_menu, |el, m| el.child(m))
            .child(zed_row(
                "Buffer Font Size",
                "Editor font size in pixels. Also adjustable via Ctrl+= / Ctrl+- / Ctrl+0.",
                theme,
                fonts,
                zed_dropdown_button(
                    "btn-dd-font-size",
                    format!("{:.0} px", cfg.editor_font_size),
                    self.open_dropdown == Some(DropdownKind::FontSize),
                    theme,
                    fonts.tabular(FontWeight::NORMAL),
                    move |_, cx| {
                        ent_dd_size.update(cx, |this, cx| {
                            this.toggle_dropdown(DropdownKind::FontSize, cx);
                        });
                    },
                ),
            ))
            .when_some(size_menu, |el, m| el.child(m))
            .child(zed_row(
                "Buffer Line Height",
                "Vertical spacing multiplier between lines of code.",
                theme,
                fonts,
                zed_dropdown_button(
                    "btn-dd-lh",
                    format!("{:.2}×", cfg.editor_line_height),
                    self.open_dropdown == Some(DropdownKind::LineHeight),
                    theme,
                    fonts.tabular(FontWeight::NORMAL),
                    move |_, cx| {
                        ent_dd_lh.update(cx, |this, cx| {
                            this.toggle_dropdown(DropdownKind::LineHeight, cx);
                        });
                    },
                ),
            ))
            .when_some(lh_menu, |el, m| el.child(m))
            .child(zed_row(
                "Font Ligatures",
                "Enable OpenType calt/liga ligatures (e.g. ->, !=, >=) when supported by the font.",
                theme,
                fonts,
                zed_switch("sw-ligatures", cfg.font_ligatures, theme, move |cx| {
                    let next = !cx.global::<AppState>().config.font_ligatures;
                    cx.global_mut::<AppState>().set_font_ligatures(next);
                    let _ = tx.try_send(SettingsModalEvent::ThemeChanged);
                    ent_lig.update(cx, |_, cx| cx.notify());
                }),
            ))
            .child(live_code_preview(theme, fonts, cfg))
            .into_any_element()
    }

    fn render_editor(
        &self,
        theme: Theme,
        fonts: &Fonts,
        cfg: &AppConfig,
        entity: Entity<Self>,
    ) -> gpui::AnyElement {
        let tx = self.events_tx.clone();
        let ent_tab = entity.clone();
        let tab_menu = (self.open_dropdown == Some(DropdownKind::TabSize)).then(|| {
            let rows = [2u8, 4, 8].into_iter().map(|sz| {
                let ent = entity.clone();
                let tx_in = tx.clone();
                dropdown_option_row(
                    ("dd-tab", sz as usize),
                    format!("{sz} spaces"),
                    None,
                    cfg.tab_size == sz,
                    DropdownStyle {
                        theme,
                        font: fonts.tabular(FontWeight::NORMAL),
                        ui_font: fonts.ui(FontWeight::NORMAL),
                    },
                    move |_, cx| {
                        cx.global_mut::<AppState>().set_tab_size(sz);
                        let _ = tx_in.try_send(SettingsModalEvent::ThemeChanged);
                        ent.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                )
            });
            dropdown_menu_tray(theme, div().flex().flex_col().children(rows))
        });

        let toggle_item = |id: &'static str,
                           title: &'static str,
                           desc: &'static str,
                           val: bool,
                           apply: fn(&mut AppConfig, bool)| {
            let tx_in = tx.clone();
            let ent_in = entity.clone();
            zed_row(
                title,
                desc,
                theme,
                fonts,
                zed_switch(id, val, theme, move |cx| {
                    let s = cx.global_mut::<AppState>();
                    apply(&mut s.config, !val);
                    s.persist_config();
                    let _ = tx_in.try_send(SettingsModalEvent::ThemeChanged);
                    ent_in.update(cx, |_, cx| cx.notify());
                }),
            )
        };

        div()
            .flex()
            .flex_col()
            .child(zed_row(
                "Tab Size",
                "Number of columns per indentation level when pressing Tab.",
                theme,
                fonts,
                zed_dropdown_button(
                    "btn-dd-tab",
                    format!("{} spaces", cfg.tab_size),
                    self.open_dropdown == Some(DropdownKind::TabSize),
                    theme,
                    fonts.tabular(FontWeight::NORMAL),
                    move |_, cx| {
                        ent_tab.update(cx, |this, cx| {
                            this.toggle_dropdown(DropdownKind::TabSize, cx);
                        });
                    },
                ),
            ))
            .when_some(tab_menu, |el, m| el.child(m))
            .child(toggle_item(
                "sw-inline-diag",
                "Inline Diagnostics",
                "Display LSP errors and warnings inline after lines, including the selected line.",
                cfg.inline_diagnostics,
                |c, v| c.inline_diagnostics = v,
            ))
            .child(toggle_item(
                "sw-indent-guides",
                "Indent Guides",
                "Render subtle vertical lines along indentation columns.",
                cfg.show_indent_guides,
                |c, v| c.show_indent_guides = v,
            ))
            .child(toggle_item(
                "sw-invisibles",
                "Show Whitespace",
                "Show spaces as middle dots and tabs as arrow glyphs.",
                cfg.show_invisibles,
                |c, v| c.show_invisibles = v,
            ))
            .child(toggle_item(
                "sw-auto-pairs",
                "Auto-Close Pairs",
                "Automatically insert closing brackets and quotes while typing.",
                cfg.auto_close_pairs,
                |c, v| c.auto_close_pairs = v,
            ))
            .child(toggle_item(
                "sw-format-save",
                "Format On Save",
                "Ask the active language server to format before saving (1.2 s timeout).",
                cfg.format_on_save,
                |c, v| c.format_on_save = v,
            ))
            .child(
                div()
                    .pt(px(18.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(SectionLabel::new("Shortcuts"))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .children(
                                [
                                    ("Toggle sidebar", "Ctrl+B"),
                                    ("Toggle bottom panel", "Ctrl+J"),
                                    ("Open settings", "Ctrl+,"),
                                    ("Find in file", "Ctrl+F"),
                                    ("Toggle comment", "Ctrl+/"),
                                    ("Select word", "Ctrl+D"),
                                    ("Autocomplete", "Ctrl+Space"),
                                    ("Go to definition", "F12"),
                                    ("Format document", "Shift+Alt+F"),
                                ]
                                .into_iter()
                                .enumerate()
                                .map(|(idx, (act, key))| {
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .h(px(28.0))
                                        .when(idx > 0, |el| {
                                            el.border_t_1().border_color(theme.border_hairline)
                                        })
                                        .child(
                                            div()
                                                .font(fonts.ui(FontWeight::NORMAL))
                                                .text_size(px(12.0))
                                                .text_color(theme.text_secondary)
                                                .child(act),
                                        )
                                        .child(Keycap::new(key))
                                }),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_languages(
        &self,
        theme: Theme,
        fonts: &Fonts,
        cfg: &AppConfig,
        entity: Entity<Self>,
    ) -> gpui::AnyElement {
        let tx = self.events_tx.clone();
        let tx_toggle = tx.clone();
        let builtin_live = self.lsp_statuses.get(BUILTIN_SERVER_ID).copied();
        let builtin_status: (&'static str, Hsla) = match builtin_live {
            Some(LspStatus::Ready) => ("active", rgb(0x98C379).into()),
            _ => ("built-in", theme.text_secondary.into()),
        };

        let server_rows = LspServerKind::ALL.into_iter().enumerate().map(|(idx, kind)| {
            let spec = kind.spec();
            let found = self
                .lsp_availability
                .iter()
                .find(|a| a.kind == kind)
                .and_then(|a| a.resolved_binary.as_deref());
            let live = self.lsp_statuses.get(spec.id).copied();
            let (status_text, status_color): (&'static str, Hsla) = match live {
                Some(LspStatus::Ready) => ("running", rgb(0x98C379).into()),
                Some(LspStatus::Starting) => ("starting", theme.caution.into()),
                Some(LspStatus::Crashed { .. }) => ("crashed", theme.danger.into()),
                _ if found.is_some() => ("installed", theme.text_secondary.into()),
                _ => ("missing", theme.text_muted.into()),
            };
            let hint = kind.install_hint().to_owned();
            let tx_copy = tx.clone();
            div()
                .id(("lsp-row", idx))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(theme.border_hairline)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            div()
                                .font(fonts.mono(FontWeight::NORMAL))
                                .text_size(px(12.0))
                                .text_color(if found.is_some() {
                                    theme.text_primary
                                } else {
                                    theme.text_muted
                                })
                                .child(spec.display_name),
                        )
                        .child(
                            div()
                                .font(fonts.ui(FontWeight::NORMAL))
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .truncate()
                                .child(match found {
                                    Some(bin) => format!("{} · {bin}", spec.languages_label),
                                    None => format!("{} · {}", spec.languages_label, kind.install_hint()),
                                }),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .when(found.is_none(), |el| {
                            el.child(
                                Button::new(("lsp-copy-cmd", idx))
                                    .variant(ButtonVariant::Secondary)
                                    .label("Copy install")
                                    .height(22.0)
                                    .on_click(move |_, _, _| {
                                        let _ = tx_copy.try_send(SettingsModalEvent::CopyInstallCmd(
                                            hint.clone(),
                                        ));
                                    }),
                            )
                        })
                        .child(div().size(px(6.0)).rounded_full().bg(status_color))
                        .child(
                            div()
                                .font(fonts.tabular(FontWeight::NORMAL))
                                .text_size(px(11.0))
                                .text_color(status_color)
                                .child(status_text),
                        ),
                )
        });

        div()
            .flex()
            .flex_col()
            .child(zed_row(
                "Enable Language Servers",
                "Uses external LSP binaries when installed and falls back to KyoIDE's built-in LSP automatically.",
                theme,
                fonts,
                zed_switch("sw-lsp-enabled", cfg.lsp_enabled, theme, move |cx| {
                    let s = cx.global_mut::<AppState>();
                    s.config.lsp_enabled = !s.config.lsp_enabled;
                    s.persist_config();
                    let _ = tx_toggle.try_send(SettingsModalEvent::LspConfigChanged);
                    entity.update(cx, |_, cx| cx.notify());
                }),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(theme.border_hairline)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .font(fonts.mono(FontWeight::MEDIUM))
                                    .text_size(px(12.0))
                                    .text_color(theme.text_primary)
                                    .child("kyo-builtin-lsp"),
                            )
                            .child(
                                div()
                                    .font(fonts.ui(FontWeight::NORMAL))
                                    .text_size(px(11.0))
                                    .text_color(theme.text_muted)
                                    .child("Embedded diagnostics (JSON/TOML/delimiters), Logos/Swift/Bazel completion, hover & local go-to-def"),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(div().size(px(6.0)).rounded_full().bg(builtin_status.1))
                            .child(
                                div()
                                    .font(fonts.tabular(FontWeight::NORMAL))
                                    .text_size(px(11.0))
                                    .text_color(builtin_status.1)
                                    .child(builtin_status.0),
                            ),
                    ),
            )
            .children(server_rows)
            .child(
                div()
                    .pt(px(12.0))
                    .font(fonts.ui(FontWeight::NORMAL))
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child("Override any binary path under [lsp_overrides] in config.toml."),
            )
            .into_any_element()
    }

    fn render_toolchains(
        &self,
        fonts: &Fonts,
        cfg: &AppConfig,
    ) -> gpui::AnyElement {
        div()
            .flex()
            .flex_col()
            .child(MetaRow::new("UI typeface", fonts.sans.clone()).undivided())
            .child(MetaRow::new("Buffer font", fonts.mono.clone()))
            .child(MetaRow::new(
                "zsign",
                cfg.zsign_path
                    .as_ref()
                    .map(|p| p.to_lossy_string())
                    .unwrap_or_else(|| "PATH lookup".to_owned()),
            ))
            .child(MetaRow::new(
                "xtool",
                cfg.xtool_binary
                    .clone()
                    .unwrap_or_else(|| "PATH lookup".to_owned()),
            ))
            .child(MetaRow::new(
                "Theos",
                cfg.theos_path
                    .clone()
                    .unwrap_or_else(|| "$THEOS / ~/theos".to_owned()),
            ))
            .child(MetaRow::new(
                "Bazel",
                cfg.bazel_binary
                    .clone()
                    .unwrap_or_else(|| "bazel / bazelisk lookup".to_owned()),
            ))
            .child(MetaRow::new("WSL distro", cfg.wsl_distro_name.clone()))
            .into_any_element()
    }

    fn render_vm(
        &self,
        theme: Theme,
        fonts: &Fonts,
        cfg: &AppConfig,
        entity_for_vm_port: Entity<Self>,
    ) -> gpui::AnyElement {
        let tx = self.events_tx.clone();
        let has_installer = cfg
            .vm
            .as_ref()
            .and_then(|v| v.installer_image_path.as_deref())
            .is_some_and(|p| std::path::Path::new(p).is_file());

        let vnc_port = cfg.vm.as_ref().and_then(|v| v.vnc_port);
        let ent_vnc_off = entity_for_vm_port.clone();
        let ent_vnc_5900 = entity_for_vm_port.clone();
        let ent_vnc_5901 = entity_for_vm_port;
        let vnc_pills = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(
                div()
                    .id("set-vm-vnc-off")
                    .h(px(24.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .rounded(px(4.0))
                    .bg(if vnc_port.is_none() {
                        theme.bg_selected
                    } else {
                        theme.bg_badge
                    })
                    .hover(|s| s.bg(theme.bg_hover))
                    .font(fonts.tabular(FontWeight::MEDIUM))
                    .text_size(px(11.0))
                    .text_color(if vnc_port.is_none() {
                        theme.text_primary
                    } else {
                        theme.text_muted
                    })
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        ent_vnc_off.update(cx, |_, cx| {
                            let s = cx.global_mut::<AppState>();
                            if let Some(ref mut vm) = s.config.vm {
                                vm.vnc_port = None;
                                s.persist_config();
                            }
                            cx.notify();
                        });
                    })
                    .child("Off"),
            )
            .child(
                div()
                    .id("set-vm-vnc-5900")
                    .h(px(24.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .rounded(px(4.0))
                    .bg(if vnc_port == Some(5900) {
                        theme.bg_selected
                    } else {
                        theme.bg_badge
                    })
                    .hover(|s| s.bg(theme.bg_hover))
                    .font(fonts.tabular(FontWeight::MEDIUM))
                    .text_size(px(11.0))
                    .text_color(if vnc_port == Some(5900) {
                        theme.text_primary
                    } else {
                        theme.text_muted
                    })
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        ent_vnc_5900.update(cx, |_, cx| {
                            let s = cx.global_mut::<AppState>();
                            if let Some(ref mut vm) = s.config.vm {
                                vm.vnc_port = Some(5900);
                                s.persist_config();
                            }
                            cx.notify();
                        });
                    })
                    .child(":5900"),
            )
            .child(
                div()
                    .id("set-vm-vnc-5901")
                    .h(px(24.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .rounded(px(4.0))
                    .bg(if vnc_port == Some(5901) {
                        theme.bg_selected
                    } else {
                        theme.bg_badge
                    })
                    .hover(|s| s.bg(theme.bg_hover))
                    .font(fonts.tabular(FontWeight::MEDIUM))
                    .text_size(px(11.0))
                    .text_color(if vnc_port == Some(5901) {
                        theme.text_primary
                    } else {
                        theme.text_muted
                    })
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        ent_vnc_5901.update(cx, |_, cx| {
                            let s = cx.global_mut::<AppState>();
                            if let Some(ref mut vm) = s.config.vm {
                                vm.vnc_port = Some(5901);
                                s.persist_config();
                            }
                            cx.notify();
                        });
                    })
                    .child(":5901"),
            );

        div()
            .flex()
            .flex_col()
            .child(
                MetaRow::new(
                    "Guest SSH user",
                    cfg.vm
                        .as_ref()
                        .map(|v| v.ssh_user.clone())
                        .unwrap_or_else(|| "builder".to_owned()),
                )
                .undivided(),
            )
            .child(MetaRow::new(
                "Installer image",
                cfg.vm
                    .as_ref()
                    .and_then(|v| v.installer_image_path.clone())
                    .unwrap_or_else(|| "Not set".to_owned()),
            ))
            .child(zed_row(
                "VNC port",
                "Expose QEMU framebuffer on localhost for embedded screen and Simulator VNC.",
                theme,
                fonts,
                vnc_pills,
            ))
            .child(zed_row(
                "Maintenance",
                "Manage Anathema firmware, disk image, installer boot, and WSL2 host setup.",
                theme,
                fonts,
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(6.0))
                    .child(Button::new("set-vm-auto").label("Auto setup").on_click({
                        let t = tx.clone();
                        move |_, _, _| {
                            let _ = t.try_send(SettingsModalEvent::VmAutoSetup);
                        }
                    }))
                    .child(Button::new("set-vm-fw").label("Firmware...").on_click({
                        let t = tx.clone();
                        move |_, _, _| {
                            let _ = t.try_send(SettingsModalEvent::VmPickFirmware);
                        }
                    }))
                    .child(Button::new("set-vm-disk").label("Image...").on_click({
                        let t = tx.clone();
                        move |_, _, _| {
                            let _ = t.try_send(SettingsModalEvent::VmPickDiskImage);
                        }
                    }))
                    .child(
                        Button::new("set-vm-installer")
                            .label("Boot installer")
                            .disabled(!has_installer)
                            .on_click({
                                let t = tx.clone();
                                move |_, _, _| {
                                    let _ = t.try_send(SettingsModalEvent::VmBootInstaller);
                                }
                            }),
                    )
                    .child(Button::new("set-vm-wsl").label("WSL2 setup").on_click(move |_, _, _| {
                        let _ = tx.try_send(SettingsModalEvent::VmOpenWslWizard);
                    })),
            ))
            .into_any_element()
    }

    fn render_mcp(&self, theme: Theme, fonts: &Fonts) -> gpui::AnyElement {
        let tx = self.events_tx.clone();
        let exe_cmd = std::env::current_exe()
            .map(|p| format!("{} --mcp", p.to_string_lossy()))
            .unwrap_or_else(|_| "kyo-ide --mcp".to_owned());
        zed_row(
            "Stdio MCP Server",
            exe_cmd,
            theme,
            fonts,
            Button::new("set-mcp-copy")
                .label("Copy JSON config")
                .on_click(move |_, _, _| {
                    let _ = tx.try_send(SettingsModalEvent::CopyMcpConfig);
                }),
        )
        .into_any_element()
    }

    fn render_search_results(
        &self,
        query: &str,
        theme: Theme,
        fonts: &Fonts,
        cfg: &AppConfig,
        mono_choices: Vec<SharedString>,
        entity: Entity<Self>,
    ) -> gpui::AnyElement {
        let mut out: Vec<gpui::AnyElement> = Vec::new();
        if matches_query(query, "theme color dark zed linear ayu tokyo gruvbox font ui buffer mono lilex adwaita onest ibm plex size line height ligatures appearance") {
            out.push(self.render_appearance(theme, fonts, cfg, mono_choices, entity.clone()));
        }
        if matches_query(query, "tab indent whitespace invisible diagnostics pairs format save shortcuts editor") {
            out.push(self.render_editor(theme, fonts, cfg, entity.clone()));
        }
        if matches_query(query, "lsp language builtin sourcekit clangd rust analyzer starpls python typescript go zig lua") {
            out.push(self.render_languages(theme, fonts, cfg, entity.clone()));
        }
        if matches_query(query, "toolchain zsign xtool theos bazel wsl") {
            out.push(self.render_toolchains(fonts, cfg));
        }
        if matches_query(query, "vm anathema qemu kvm firmware installer ssh macos vnc port") {
            out.push(self.render_vm(theme, fonts, cfg, entity));
        }
        if matches_query(query, "mcp server json stdio") {
            out.push(self.render_mcp(theme, fonts));
        }
        if out.is_empty() {
            return div()
                .py(px(40.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .font(fonts.ui(FontWeight::MEDIUM))
                        .text_size(px(13.0))
                        .text_color(theme.text_secondary)
                        .child("No matching settings"),
                )
                .child(
                    div()
                        .font(fonts.ui(FontWeight::NORMAL))
                        .text_size(px(11.5))
                        .text_color(theme.text_muted)
                        .child(format!("Nothing matched \"{query}\"")),
                )
                .into_any_element();
        }
        div().flex().flex_col().gap(px(12.0)).children(out).into_any_element()
    }
}

impl Render for SettingsModalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts, cfg) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone(), state.config.clone())
        };
        let mono_choices = available_mono_families(cx);
        let entity = cx.entity().clone();
        let hover: Hsla = theme.bg_hover.into();
        let query = self.search_input.read(cx).value().trim().to_ascii_lowercase();
        let searching = !query.is_empty();
        let tx_close = self.events_tx.clone();
        let tx_open_cfg = self.events_tx.clone();

        let nav_rows = SettingsSection::ALL.into_iter().map(|(sec, label, _)| {
            let active = !searching && self.section == sec;
            let row_bg: Hsla = if active {
                theme.bg_selected.into()
            } else {
                Hsla::transparent_black()
            };
            div()
                .id(("zed-set-nav", sec as usize))
                .h(px(28.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .gap(px(7.0))
                .rounded(px(5.0))
                .bg(row_bg)
                .hover(move |s| s.bg(if active { row_bg } else { hover }))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.search_input
                        .update(cx, |inp, cx| inp.set_value(String::new(), cx));
                    this.open_dropdown = None;
                    this.section = sec;
                    cx.notify();
                }))
                .child(icon(
                    if active {
                        Icon::AltArrowDown
                    } else {
                        Icon::ChevronRight
                    },
                    10.5,
                    if active {
                        theme.text_secondary
                    } else {
                        theme.text_muted
                    },
                ))
                .child(
                    div()
                        .font(fonts.ui(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        }))
                        .text_size(px(12.5))
                        .text_color(if active {
                            theme.text_primary
                        } else {
                            theme.text_secondary
                        })
                        .child(label),
                )
        });

        let (header_title, header_subtitle) = if searching {
            ("Search", "Matching Settings")
        } else {
            (self.section.title(), self.section.subtitle())
        };

        let body_content = if searching {
            self.render_search_results(&query, theme, &fonts, &cfg, mono_choices, entity.clone())
        } else {
            match self.section {
                SettingsSection::Appearance => {
                    self.render_appearance(theme, &fonts, &cfg, mono_choices, entity.clone())
                }
                SettingsSection::Editor => self.render_editor(theme, &fonts, &cfg, entity.clone()),
                SettingsSection::Languages => {
                    self.render_languages(theme, &fonts, &cfg, entity.clone())
                }
                SettingsSection::Toolchains => self.render_toolchains(&fonts, &cfg),
                SettingsSection::AnathemaVm => self.render_vm(theme, &fonts, &cfg, entity.clone()),
                SettingsSection::Mcp => self.render_mcp(theme, &fonts),
            }
        };

        div()
            .id("settings-window-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.bg_canvas)
            .font(fonts.ui(FontWeight::NORMAL))
            .text_color(theme.text_primary)
            .child(
                // Minimal Zed-style top window bar: draggable strip + close button only
                div()
                    .h(px(32.0))
                    .flex_shrink_0()
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(theme.bg_sidebar)
                    .border_b_1()
                    .border_color(theme.border_hairline)
                    .child(
                        div()
                            .id("settings-drag")
                            .flex_1()
                            .h_full()
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                start_window_drag(window);
                            }),
                    )
                    .child(
                        div()
                            .id("settings-win-close")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(22.0))
                            .rounded(px(4.0))
                            .hover(move |s| s.bg(hover))
                            .cursor_pointer()
                            .on_click(move |_, window, _| {
                                let _ = tx_close.try_send(SettingsModalEvent::Close);
                                window.remove_window();
                            })
                            .child(icon(Icon::Close, 12.0, theme.text_secondary)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        // Left Zed-style navbar
                        div()
                            .w(px(212.0))
                            .flex_shrink_0()
                            .bg(theme.bg_sidebar)
                            .border_r_1()
                            .border_color(theme.border_hairline)
                            .p(px(12.0))
                            .flex()
                            .flex_col()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(12.0))
                                    .child(self.search_input.clone())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .children(nav_rows),
                                    ),
                            )
                            .child(
                                div()
                                    .pt(px(8.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(Keycap::new("Ctrl-Shift-E"))
                                    .child(
                                        div()
                                            .font(fonts.ui(FontWeight::NORMAL))
                                            .text_size(px(11.0))
                                            .text_color(theme.text_muted)
                                            .child("Focus Navbar"),
                                    ),
                            ),
                    )
                    .child(
                        // Right Zed-style scrollable settings pane
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(
                                // Scope pill + Edit in config.toml header
                                div()
                                    .px(px(32.0))
                                    .pt(px(18.0))
                                    .pb(px(14.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(4.0))
                                            .bg(theme.bg_selected)
                                            .font(fonts.ui(FontWeight::MEDIUM))
                                            .text_size(px(11.5))
                                            .text_color(theme.accent)
                                            .child("User"),
                                    )
                                    .child(
                                        Button::new("settings-edit-config")
                                            .variant(ButtonVariant::Secondary)
                                            .label("Edit in config.toml")
                                            .height(26.0)
                                            .on_click(move |_, _, _| {
                                                let _ = tx_open_cfg
                                                    .try_send(SettingsModalEvent::OpenConfigFile);
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("settings-scroll-pane")
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .px(px(32.0))
                                    .pb(px(28.0))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .pb(px(10.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(4.0))
                                            .border_b_1()
                                            .border_color(theme.border_hairline)
                                            .child(
                                                div()
                                                    .font(fonts.ui(FontWeight::MEDIUM))
                                                    .text_size(px(15.0))
                                                    .text_color(theme.text_primary)
                                                    .child(header_title),
                                            )
                                            .child(
                                                div()
                                                    .font(fonts.mono(FontWeight::NORMAL))
                                                    .text_size(px(11.5))
                                                    .text_color(theme.text_muted)
                                                    .child(header_subtitle),
                                            ),
                                    )
                                    .child(body_content),
                            ),
                    ),
            )
    }
}
