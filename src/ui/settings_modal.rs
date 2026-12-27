use std::collections::HashMap;

use gpui::prelude::FluentBuilder;
use gpui::{
    Context, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, img, px, rgb, rgba,
};

use crate::app::app_state::AppState;
use crate::app::fonts::{FontChoice, available_mono_families};
use crate::app::theme::{ColorThemeId, Theme};
use crate::assets::APP_ICON_RESOURCE;
use crate::lsp::client::LspStatus;
use crate::lsp::registry::{LspAvailability, LspServerKind};
use crate::ui::components::{Button, ButtonVariant, MetaRow, SectionLabel};
use crate::ui::icon::Icon;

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
    const ALL: [(Self, &'static str); 6] = [
        (Self::Appearance, "Appearance"),
        (Self::Editor, "Editor"),
        (Self::Languages, "Languages & LSP"),
        (Self::Toolchains, "Toolchains"),
        (Self::AnathemaVm, "Anathema VM"),
        (Self::Mcp, "MCP server"),
    ];
}

#[derive(Debug, Clone)]
pub enum SettingsModalEvent {
    Close,
    ThemeChanged,
    LspConfigChanged,
    VmAutoSetup,
    VmPickFirmware,
    VmPickDiskImage,
    VmBootInstaller,
    VmOpenWslWizard,
    CopyMcpConfig,
}

pub struct SettingsModalView {
    pub section: SettingsSection,
    pub lsp_availability: Vec<LspAvailability>,
    pub lsp_statuses: HashMap<&'static str, LspStatus>,
}

impl Default for SettingsModalView {
    fn default() -> Self {
        Self::new(Vec::new(), HashMap::new())
    }
}

impl SettingsModalView {
    pub fn new(
        lsp_availability: Vec<LspAvailability>,
        lsp_statuses: HashMap<&'static str, LspStatus>,
    ) -> Self {
        Self {
            section: SettingsSection::Appearance,
            lsp_availability,
            lsp_statuses,
        }
    }
}

impl EventEmitter<SettingsModalEvent> for SettingsModalView {}

fn pill_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    active: bool,
    theme: Theme,
    font: gpui::Font,
    on_click: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let hover: Hsla = theme.bg_hover.into();
    div()
        .id(id)
        .h(px(26.0))
        .px(px(10.0))
        .flex()
        .items_center()
        .rounded(theme.radius_sm())
        .bg(if active {
            theme.bg_selected
        } else {
            theme.bg_badge
        })
        .border_1()
        .border_color(if active {
            theme.accent.into()
        } else {
            Hsla::transparent_black()
        })
        .hover(move |s| s.bg(hover))
        .font(font)
        .text_size(px(11.5))
        .text_color(if active {
            theme.text_primary
        } else {
            theme.text_secondary
        })
        .cursor_pointer()
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label.into())
}

fn toggle_row(
    id: impl Into<gpui::ElementId>,
    title: &'static str,
    subtitle: &'static str,
    enabled: bool,
    theme: Theme,
    fonts: &crate::app::theme::Fonts,
    on_toggle: impl Fn(&mut gpui::App) + 'static,
) -> impl IntoElement {
    let hover: Hsla = theme.bg_hover.into();
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .py(px(8.0))
        .px(px(8.0))
        .rounded(theme.radius_sm())
        .hover(move |s| s.bg(hover))
        .cursor_pointer()
        .on_click(move |_, _, cx| on_toggle(cx))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .child(
                    div()
                        .font(fonts.ui(FontWeight::MEDIUM))
                        .text_size(px(12.5))
                        .text_color(theme.text_primary)
                        .child(title),
                )
                .child(
                    div()
                        .font(fonts.ui(FontWeight::NORMAL))
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child(subtitle),
                ),
        )
        .child(
            div()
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
                    theme.border_strong
                })
                .child(
                    div()
                        .size(px(14.0))
                        .rounded_full()
                        .bg(if enabled {
                            theme.on_accent
                        } else {
                            theme.text_secondary
                        }),
                ),
        )
}

impl Render for SettingsModalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts, cfg) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone(), state.config.clone())
        };
        let mono_choices = available_mono_families(cx);
        let entity = cx.entity().clone();
        let ent_auto = entity.clone();
        let ent_fw = entity.clone();
        let ent_disk = entity.clone();
        let ent_inst = entity.clone();
        let ent_wsl = entity.clone();
        let ent_mcp = entity.clone();
        let exe_cmd = std::env::current_exe()
            .map(|p| format!("{} --mcp", p.to_string_lossy()))
            .unwrap_or_else(|_| "kyo-ide --mcp".to_owned());
        let hover: Hsla = theme.bg_hover.into();

        let has_installer = cfg
            .vm
            .as_ref()
            .and_then(|v| v.installer_image_path.as_deref())
            .is_some_and(|p| std::path::Path::new(p).is_file());

        let nav = SettingsSection::ALL.into_iter().map(|(sec, label)| {
            let active = self.section == sec;
            let row_bg: Hsla = if active {
                theme.bg_selected.into()
            } else {
                Hsla::transparent_black()
            };
            div()
                .id(("settings-nav", sec as usize))
                .h(px(28.0))
                .px(px(10.0))
                .flex()
                .items_center()
                .rounded(theme.radius_sm())
                .bg(row_bg)
                .hover(move |s| s.bg(if active { row_bg } else { hover }))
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
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.section = sec;
                    cx.notify();
                }))
                .child(label)
        });

        let content = match self.section {
            SettingsSection::Appearance => {
                let theme_cards = ColorThemeId::ALL.into_iter().map(|tid| {
                    let preview = Theme::from_id(tid);
                    let active = theme.id == tid;
                    let ent = entity.clone();
                    div()
                        .id(("theme-card", tid as usize))
                        .w(px(154.0))
                        .p(px(8.0))
                        .rounded(theme.radius_sm())
                        .bg(theme.bg_badge)
                        .border_1()
                        .border_color(if active {
                            theme.accent
                        } else {
                            theme.border_hairline
                        })
                        .hover(move |s| s.bg(hover))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            cx.global_mut::<AppState>().set_color_theme(tid);
                            ent.update(cx, |_, cx| {
                                cx.emit(SettingsModalEvent::ThemeChanged);
                                cx.notify();
                            });
                        })
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .h(px(24.0))
                                .rounded(px(4.0))
                                .overflow_hidden()
                                .flex()
                                .border_1()
                                .border_color(rgba(0xFFFFFF14))
                                .child(div().flex_1().h_full().bg(preview.bg_sidebar))
                                .child(div().flex_1().h_full().bg(preview.bg_canvas))
                                .child(div().w(px(14.0)).h_full().bg(preview.syntax.keyword))
                                .child(div().w(px(14.0)).h_full().bg(preview.syntax.function))
                                .child(div().w(px(14.0)).h_full().bg(preview.syntax.string))
                                .child(div().w(px(12.0)).h_full().bg(preview.accent)),
                        )
                        .child(
                            div()
                                .font(fonts.ui(if active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                }))
                                .text_size(px(11.5))
                                .text_color(if active {
                                    theme.text_primary
                                } else {
                                    theme.text_secondary
                                })
                                .child(tid.label()),
                        )
                });

                let ui_font_btns = FontChoice::ALL.into_iter().map(|choice| {
                    let active = fonts.choice == choice;
                    let ent = entity.clone();
                    pill_button(
                        ("settings-ui-font", choice as usize),
                        choice.family(),
                        active,
                        theme,
                        fonts.ui(FontWeight::MEDIUM),
                        move |_, cx| {
                            cx.global_mut::<AppState>().set_ui_font(choice);
                            ent.update(cx, |_, cx| {
                                cx.emit(SettingsModalEvent::ThemeChanged);
                                cx.notify();
                            });
                        },
                    )
                });

                let mono_btns = mono_choices.into_iter().enumerate().map(|(idx, fam)| {
                    let active = fonts.mono == fam;
                    let fam_set = fam.clone();
                    let ent = entity.clone();
                    pill_button(
                        ("settings-mono-font", idx),
                        fam,
                        active,
                        theme,
                        fonts.mono(FontWeight::NORMAL),
                        move |_, cx| {
                            cx.global_mut::<AppState>()
                                .set_editor_font_family(fam_set.to_string());
                            ent.update(cx, |_, cx| {
                                cx.emit(SettingsModalEvent::ThemeChanged);
                                cx.notify();
                            });
                        },
                    )
                });

                let line_heights = [1.35f32, 1.45, 1.55, 1.7].into_iter().enumerate().map(|(idx, lh)| {
                    let active = (cfg.editor_line_height - lh).abs() < 0.03;
                    let ent = entity.clone();
                    pill_button(
                        ("settings-lh", idx),
                        format!("{lh:.2}"),
                        active,
                        theme,
                        fonts.tabular(FontWeight::MEDIUM),
                        move |_, cx| {
                            cx.global_mut::<AppState>().set_editor_line_height(lh);
                            ent.update(cx, |_, cx| {
                                cx.emit(SettingsModalEvent::ThemeChanged);
                                cx.notify();
                            });
                        },
                    )
                });

                let ent_minus = entity.clone();
                let ent_plus = entity.clone();
                let ent_lig = entity.clone();
                let cur_size = cfg.editor_font_size;
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .child(SectionLabel::new("Color theme"))
                    .child(div().flex().flex_wrap().gap(px(8.0)).children(theme_cards))
                    .child(div().pt(px(2.0)).child(SectionLabel::new("UI typeface")))
                    .child(div().flex().flex_wrap().gap(px(8.0)).children(ui_font_btns))
                    .child(div().pt(px(2.0)).child(SectionLabel::new("Editor monospace font")))
                    .child(div().flex().flex_wrap().gap(px(6.0)).children(mono_btns))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(SectionLabel::new("Font size"))
                                    .child(pill_button(
                                        "settings-font-dec",
                                        "−",
                                        false,
                                        theme,
                                        fonts.tabular(FontWeight::MEDIUM),
                                        move |_, cx| {
                                            cx.global_mut::<AppState>()
                                                .set_editor_font_size(cur_size - 1.0);
                                            ent_minus.update(cx, |_, cx| {
                                                cx.emit(SettingsModalEvent::ThemeChanged);
                                                cx.notify();
                                            });
                                        },
                                    ))
                                    .child(
                                        div()
                                            .w(px(42.0))
                                            .text_center()
                                            .font(fonts.tabular(FontWeight::MEDIUM))
                                            .text_size(px(12.0))
                                            .text_color(theme.text_primary)
                                            .child(format!("{cur_size:.0} px")),
                                    )
                                    .child(pill_button(
                                        "settings-font-inc",
                                        "+",
                                        false,
                                        theme,
                                        fonts.tabular(FontWeight::MEDIUM),
                                        move |_, cx| {
                                            cx.global_mut::<AppState>()
                                                .set_editor_font_size(cur_size + 1.0);
                                            ent_plus.update(cx, |_, cx| {
                                                cx.emit(SettingsModalEvent::ThemeChanged);
                                                cx.notify();
                                            });
                                        },
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(SectionLabel::new("Line height"))
                            .children(line_heights),
                    )
                    .child(toggle_row(
                        "settings-ligatures",
                        "Font ligatures",
                        "Enable calt/liga programming ligatures in code editor",
                        cfg.font_ligatures,
                        theme,
                        &fonts,
                        move |cx| {
                            let next = !cx.global::<AppState>().config.font_ligatures;
                            cx.global_mut::<AppState>().set_font_ligatures(next);
                            ent_lig.update(cx, |_, cx| {
                                cx.emit(SettingsModalEvent::ThemeChanged);
                                cx.notify();
                            });
                        },
                    ))
                    .into_any_element()
            }
            SettingsSection::Editor => {
                let tab_btns = [2u8, 4, 8].into_iter().map(|sz| {
                    let active = cfg.tab_size == sz;
                    let ent = entity.clone();
                    pill_button(
                        ("settings-tab", sz as usize),
                        format!("{sz} spaces"),
                        active,
                        theme,
                        fonts.tabular(FontWeight::MEDIUM),
                        move |_, cx| {
                            cx.global_mut::<AppState>().set_tab_size(sz);
                            ent.update(cx, |_, cx| {
                                cx.emit(SettingsModalEvent::ThemeChanged);
                                cx.notify();
                            });
                        },
                    )
                });
                let ent_diag = entity.clone();
                let ent_guides = entity.clone();
                let ent_inv = entity.clone();
                let ent_pair = entity.clone();
                let ent_fmt = entity.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(SectionLabel::new("Indentation"))
                    .child(div().flex().gap(px(8.0)).children(tab_btns))
                    .child(div().pt(px(6.0)).child(SectionLabel::new("Behavior & visuals")))
                    .child(toggle_row(
                        "set-inline-diag",
                        "Inline diagnostics",
                        "Show error and warning messages inline after each line (including active line)",
                        cfg.inline_diagnostics,
                        theme,
                        &fonts,
                        move |cx| {
                            let s = cx.global_mut::<AppState>();
                            s.config.inline_diagnostics = !s.config.inline_diagnostics;
                            s.persist_config();
                            ent_diag.update(cx, |_, cx| {
                                cx.emit(SettingsModalEvent::ThemeChanged);
                                cx.notify();
                            });
                        },
                    ))
                    .child(toggle_row(
                        "set-indent-guides",
                        "Indent guides",
                        "Render vertical hairlines aligned to indentation columns",
                        cfg.show_indent_guides,
                        theme,
                        &fonts,
                        move |cx| {
                            let s = cx.global_mut::<AppState>();
                            s.config.show_indent_guides = !s.config.show_indent_guides;
                            s.persist_config();
                            ent_guides.update(cx, |_, cx| {
                                cx.emit(SettingsModalEvent::ThemeChanged);
                                cx.notify();
                            });
                        },
                    ))
                    .child(toggle_row(
                        "set-invisibles",
                        "Show whitespace",
                        "Render spaces as middle dots and tabs as arrows",
                        cfg.show_invisibles,
                        theme,
                        &fonts,
                        move |cx| {
                            let s = cx.global_mut::<AppState>();
                            s.config.show_invisibles = !s.config.show_invisibles;
                            s.persist_config();
                            ent_inv.update(cx, |_, cx| {
                                cx.emit(SettingsModalEvent::ThemeChanged);
                                cx.notify();
                            });
                        },
                    ))
                    .child(toggle_row(
                        "set-auto-pairs",
                        "Auto-close pairs",
                        "Automatically close (), [], {}, \"\", and '' while typing",
                        cfg.auto_close_pairs,
                        theme,
                        &fonts,
                        move |cx| {
                            let s = cx.global_mut::<AppState>();
                            s.config.auto_close_pairs = !s.config.auto_close_pairs;
                            s.persist_config();
                            ent_pair.update(cx, |_, cx| {
                                cx.emit(SettingsModalEvent::ThemeChanged);
                                cx.notify();
                            });
                        },
                    ))
                    .child(toggle_row(
                        "set-format-save",
                        "Format on save",
                        "Ask the active language server to format the file before saving",
                        cfg.format_on_save,
                        theme,
                        &fonts,
                        move |cx| {
                            let s = cx.global_mut::<AppState>();
                            s.config.format_on_save = !s.config.format_on_save;
                            s.persist_config();
                            ent_fmt.update(cx, |_, cx| {
                                cx.emit(SettingsModalEvent::ThemeChanged);
                                cx.notify();
                            });
                        },
                    ))
                    .child(
                        div()
                            .pt(px(8.0))
                            .font(fonts.ui(FontWeight::NORMAL))
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .child("Shortcuts: Ctrl+F Find · Ctrl+/ Comment · Ctrl+D Word · Ctrl+Space Complete · F12 Go to Def · Shift+Alt+F Format · Ctrl+=/- Zoom"),
                    )
                    .into_any_element()
            }
            SettingsSection::Languages => {
                let ent_lsp = entity.clone();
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
                    div()
                        .id(("lsp-srv", idx))
                        .flex()
                        .items_center()
                        .justify_between()
                        .h(px(30.0))
                        .px(px(8.0))
                        .when(idx > 0, |el| el.border_t_1().border_color(theme.border_hairline))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .child(
                                    div()
                                        .font(fonts.mono(FontWeight::NORMAL))
                                        .text_size(px(11.5))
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
                                        .text_size(px(10.0))
                                        .text_color(theme.text_muted)
                                        .child(spec.languages_label),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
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
                    .gap(px(10.0))
                    .child(toggle_row(
                        "set-lsp-enabled",
                        "Enable Language Servers (LSP)",
                        "Servers launch lazily per language when you open a matching file",
                        cfg.lsp_enabled,
                        theme,
                        &fonts,
                        move |cx| {
                            let s = cx.global_mut::<AppState>();
                            s.config.lsp_enabled = !s.config.lsp_enabled;
                            s.persist_config();
                            ent_lsp.update(cx, |_, cx| {
                                cx.emit(SettingsModalEvent::LspConfigChanged);
                                cx.notify();
                            });
                        },
                    ))
                    .child(SectionLabel::new("Registered servers"))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .rounded(theme.radius_sm())
                            .border_1()
                            .border_color(theme.border_hairline)
                            .children(server_rows),
                    )
                    .child(
                        div()
                            .font(fonts.ui(FontWeight::NORMAL))
                            .text_size(px(10.5))
                            .text_color(theme.text_muted)
                            .child("Override any server binary path via [lsp_overrides] in config.toml."),
                    )
                    .into_any_element()
            }
            SettingsSection::Toolchains => div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(SectionLabel::new("Toolchains"))
                .child(MetaRow::new("Monospace", fonts.mono.clone()).undivided())
                .child(MetaRow::new(
                    "zsign",
                    cfg.zsign_path
                        .map(|p| p.to_lossy_string())
                        .unwrap_or_else(|| "PATH lookup".to_owned()),
                ))
                .child(MetaRow::new(
                    "xtool",
                    cfg.xtool_binary.unwrap_or_else(|| "PATH lookup".to_owned()),
                ))
                .child(MetaRow::new(
                    "Theos",
                    cfg.theos_path.unwrap_or_else(|| "$THEOS / ~/theos".to_owned()),
                ))
                .child(MetaRow::new(
                    "Bazel",
                    cfg.bazel_binary
                        .unwrap_or_else(|| "bazel / bazelisk lookup".to_owned()),
                ))
                .child(MetaRow::new("WSL distro", cfg.wsl_distro_name))
                .into_any_element(),
            SettingsSection::AnathemaVm => div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(SectionLabel::new("Anathema VM maintenance"))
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
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(
                            Button::new("set-vm-auto")
                                .label("Auto setup")
                                .on_click(move |_, _, cx| {
                                    ent_auto.update(cx, |_, cx| {
                                        cx.emit(SettingsModalEvent::VmAutoSetup);
                                    });
                                }),
                        )
                        .child(
                            Button::new("set-vm-fw")
                                .label("Firmware...")
                                .on_click(move |_, _, cx| {
                                    ent_fw.update(cx, |_, cx| {
                                        cx.emit(SettingsModalEvent::VmPickFirmware);
                                    });
                                }),
                        )
                        .child(
                            Button::new("set-vm-disk")
                                .label("Image...")
                                .on_click(move |_, _, cx| {
                                    ent_disk.update(cx, |_, cx| {
                                        cx.emit(SettingsModalEvent::VmPickDiskImage);
                                    });
                                }),
                        )
                        .child(
                            Button::new("set-vm-installer")
                                .label("Boot installer")
                                .disabled(!has_installer)
                                .on_click(move |_, _, cx| {
                                    ent_inst.update(cx, |_, cx| {
                                        cx.emit(SettingsModalEvent::VmBootInstaller);
                                    });
                                }),
                        )
                        .child(
                            Button::new("set-vm-wsl")
                                .label("WSL2 setup")
                                .on_click(move |_, _, cx| {
                                    ent_wsl.update(cx, |_, cx| {
                                        cx.emit(SettingsModalEvent::VmOpenWslWizard);
                                    });
                                }),
                        ),
                )
                .into_any_element(),
            SettingsSection::Mcp => div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(SectionLabel::new("MCP server"))
                .child(MetaRow::new("Stdio command", exe_cmd).undivided())
                .child(
                    div().flex().gap(px(8.0)).child(
                        Button::new("set-mcp-copy")
                            .label("Copy MCP config")
                            .on_click(move |_, _, cx| {
                                ent_mcp.update(cx, |_, cx| {
                                    cx.emit(SettingsModalEvent::CopyMcpConfig);
                                });
                            }),
                    ),
                )
                .into_any_element(),
        };

        div()
            .id("settings-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.bg_scrim)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    cx.emit(SettingsModalEvent::Close);
                }),
            )
            .child(
                div()
                    .id("settings-card")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .w(px(740.0))
                    .h(px(540.0))
                    .rounded(theme.radius_lg())
                    .bg(theme.bg_overlay)
                    .border_1()
                    .border_color(theme.border_strong)
                    .shadow(theme.shadow_overlay())
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .h(px(44.0))
                            .px(px(16.0))
                            .flex_shrink_0()
                            .border_b_1()
                            .border_color(theme.border_hairline)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .size(px(22.0))
                                            .flex_shrink_0()
                                            .rounded(px(5.0))
                                            .overflow_hidden()
                                            .border_1()
                                            .border_color(rgba(0xFFFFFF16))
                                            .child(img(APP_ICON_RESOURCE).size_full()),
                                    )
                                    .child(
                                        div()
                                            .font(fonts.ui(FontWeight::MEDIUM))
                                            .text_size(px(13.5))
                                            .text_color(theme.text_primary)
                                            .child("Settings"),
                                    ),
                            )
                            .child(
                                Button::new("settings-close")
                                    .variant(ButtonVariant::Ghost)
                                    .icon(Icon::Close)
                                    .on_click(move |_, _, cx| {
                                        entity.update(cx, |_, cx| {
                                            cx.emit(SettingsModalEvent::Close);
                                        });
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .w(px(176.0))
                                    .flex_shrink_0()
                                    .bg(theme.bg_sidebar)
                                    .border_r_1()
                                    .border_color(theme.border_hairline)
                                    .p(px(10.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .children(nav),
                            )
                            .child(
                                div()
                                    .id("settings-scroll-pane")
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .p(px(20.0))
                                    .child(content),
                            ),
                    ),
            )
    }
}
