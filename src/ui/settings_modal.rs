use gpui::{
    Context, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, img, px, rgba,
};

use crate::app::app_state::AppState;
use crate::app::fonts::FontChoice;
use crate::assets::APP_ICON_RESOURCE;
use crate::ui::components::{Button, ButtonVariant, MetaRow, SectionLabel};
use crate::ui::icon::Icon;

#[derive(Debug, Clone)]
pub enum SettingsModalEvent {
    Close,
    VmAutoSetup,
    VmPickFirmware,
    VmPickDiskImage,
    VmBootInstaller,
    VmOpenWslWizard,
    CopyMcpConfig,
}

pub struct SettingsModalView;

impl EventEmitter<SettingsModalEvent> for SettingsModalView {}

impl Render for SettingsModalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts, cfg) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone(), state.config.clone())
        };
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

        let font_buttons = FontChoice::ALL.into_iter().map(|choice| {
            let active = fonts.choice == choice;
            div()
                .id(("settings-font", choice as usize))
                .px(px(10.0))
                .h(px(26.0))
                .flex()
                .items_center()
                .rounded(theme.radius_sm())
                .bg(if active {
                    theme.bg_selected
                } else {
                    theme.bg_badge
                })
                .hover(move |s| s.bg(hover))
                .font(fonts.ui(FontWeight::MEDIUM))
                .text_size(px(12.0))
                .text_color(if active {
                    theme.text_primary
                } else {
                    theme.text_secondary
                })
                .cursor_pointer()
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.global_mut::<AppState>().set_ui_font(choice);
                    cx.notify();
                }))
                .child(choice.family())
        });

        div()
            .id("settings-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.bg_scrim)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                cx.emit(SettingsModalEvent::Close);
            }))
            .child(
                div()
                    .id("settings-card")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .w(px(560.0))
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
                            .p(px(20.0))
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .child(SectionLabel::new("Typeface"))
                            .child(div().flex().gap(px(8.0)).children(font_buttons))
                            .child(div().pt(px(4.0)).child(SectionLabel::new("Toolchains")))
                            .child(MetaRow::new("Monospace", fonts.mono).undivided())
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
                            .child(div().pt(px(4.0)).child(SectionLabel::new("Anathema VM maintenance")))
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
                            .child(div().pt(px(4.0)).child(SectionLabel::new("MCP server")))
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
                            ),
                    ),
            )
    }
}
