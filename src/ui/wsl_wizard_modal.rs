use gpui::prelude::FluentBuilder;
use gpui::{
    Context, EventEmitter, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, Styled, Window, div, px,
};

use crate::app::app_state::AppState;
use crate::platform::wsl_bootstrap::WslHealthReport;
use crate::ui::components::{Button, ButtonVariant, MetaRow, SectionLabel};
use crate::ui::icon::Icon;

#[derive(Debug, Clone)]
pub enum WslWizardEvent {
    Close,
    Inspect,
    ImportRootfs,
    PatchWslConfig,
    ShutdownWsl,
}

pub struct WslWizardModalView {
    pub report: Option<WslHealthReport>,
    pub message: Option<String>,
    pub busy: bool,
}

impl Default for WslWizardModalView {
    fn default() -> Self {
        Self::new()
    }
}

impl WslWizardModalView {
    pub fn new() -> Self {
        Self {
            report: None,
            message: None,
            busy: false,
        }
    }
}

impl EventEmitter<WslWizardEvent> for WslWizardModalView {}

impl Render for WslWizardModalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts, distro) = {
            let s = cx.global::<AppState>();
            (
                s.theme,
                s.fonts.clone(),
                s.config.wsl_distro_name.clone(),
            )
        };
        let entity = cx.entity().clone();
        let entity_inspect = entity.clone();
        let entity_import = entity.clone();
        let entity_patch = entity.clone();
        let entity_shutdown = entity.clone();

        let status_rows = if let Some(ref r) = self.report {
            div()
                .flex()
                .flex_col()
                .child(
                    MetaRow::new("WSL2 installed", if r.wsl_installed { "Yes" } else { "No (Linux host or missing)" })
                        .undivided(),
                )
                .child(MetaRow::new("Distro", format!("{} ({})", r.distro_name, if r.distro_present { "present" } else { "not imported" })))
                .child(MetaRow::new(
                    "nestedVirtualization",
                    if r.nested_virtualization_enabled {
                        "true"
                    } else {
                        "false"
                    },
                ))
                .child(MetaRow::new(
                    "localhostForwarding",
                    if r.localhost_forwarding_enabled {
                        "true"
                    } else {
                        "false"
                    },
                ))
                .child(MetaRow::new(
                    "/dev/kvm",
                    if r.kvm_writable_in_wsl {
                        "read/write"
                    } else if r.kvm_present_in_wsl {
                        "read-only"
                    } else {
                        "missing"
                    },
                ))
                .child(MetaRow::new(".wslconfig", r.wslconfig_path.to_lossy_string()))
                .into_any_element()
        } else {
            div()
                .font(fonts.ui(FontWeight::NORMAL))
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child(format!("Click Inspect to check WSL2 and distro \"{distro}\"."))
                .into_any_element()
        };

        div()
            .id("wsl-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.bg_scrim)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                cx.emit(WslWizardEvent::Close);
            }))
            .child(
                div()
                    .id("wsl-card")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .w(px(540.0))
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
                                    .font(fonts.ui(FontWeight::MEDIUM))
                                    .text_size(px(13.5))
                                    .text_color(theme.text_primary)
                                    .child("WSL2 bootstrap"),
                            )
                            .child(
                                Button::new("wsl-close")
                                    .variant(ButtonVariant::Ghost)
                                    .icon(Icon::Close)
                                    .on_click(move |_, _, cx| {
                                        entity.update(cx, |_, cx| cx.emit(WslWizardEvent::Close));
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .p(px(20.0))
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .child(SectionLabel::new("Health report"))
                            .child(status_rows)
                            .when_some(self.message.clone(), |el, msg| {
                                el.child(
                                    div()
                                        .font(fonts.mono(FontWeight::NORMAL))
                                        .text_size(px(11.0))
                                        .text_color(theme.text_secondary)
                                        .child(msg),
                                )
                            })
                            .child(
                                div()
                                    .pt(px(8.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .gap(px(8.0))
                                            .child(
                                                Button::new("wsl-inspect")
                                                    .label("Inspect")
                                                    .disabled(self.busy)
                                                    .on_click(move |_, _, cx| {
                                                        entity_inspect.update(cx, |_, cx| {
                                                            cx.emit(WslWizardEvent::Inspect);
                                                        });
                                                    }),
                                            )
                                            .child(
                                                Button::new("wsl-import")
                                                    .label(if self.busy {
                                                        "Importing"
                                                    } else {
                                                        "Import rootfs..."
                                                    })
                                                    .disabled(self.busy)
                                                    .on_click(move |_, _, cx| {
                                                        entity_import.update(cx, |_, cx| {
                                                            cx.emit(WslWizardEvent::ImportRootfs);
                                                        });
                                                    }),
                                            )
                                            .child(
                                                Button::new("wsl-shutdown")
                                                    .label("Shutdown WSL")
                                                    .disabled(self.busy)
                                                    .on_click(move |_, _, cx| {
                                                        entity_shutdown.update(cx, |_, cx| {
                                                            cx.emit(WslWizardEvent::ShutdownWsl);
                                                        });
                                                    }),
                                            ),
                                    )
                                    .child(
                                        Button::new("wsl-patch")
                                            .label("Patch .wslconfig")
                                            .variant(ButtonVariant::Primary)
                                            .on_click(move |_, _, cx| {
                                                entity_patch.update(cx, |_, cx| {
                                                    cx.emit(WslWizardEvent::PatchWslConfig);
                                                });
                                            }),
                                    ),
                            ),
                    ),
            )
    }
}
