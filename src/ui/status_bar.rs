use gpui::prelude::FluentBuilder;
use gpui::{Context, FontWeight, IntoElement, ParentElement, Render, Styled, Window, div, px};

use crate::app::app_state::AppState;
use crate::device::manager::DeviceInfo;
use crate::lsp::client::LspStatus;
use crate::types::BuildProfile;

pub struct StatusBarView {
    pub active_profile: BuildProfile,
    pub selected_device: Option<DeviceInfo>,
    pub mux_warning: Option<String>,
    pub env_label: String,
    pub syslog_active: bool,
    pub has_kvm: bool,
    pub lsp_status: LspStatus,
    pub lsp_server_name: Option<String>,
    pub cursor_pos: Option<(usize, usize)>,
    pub active_language: Option<&'static str>,
}

impl StatusBarView {
    pub fn new(env_label: String) -> Self {
        Self {
            active_profile: BuildProfile::Xtool,
            selected_device: None,
            mux_warning: None,
            env_label,
            syslog_active: false,
            has_kvm: false,
            lsp_status: LspStatus::Stopped,
            lsp_server_name: None,
            cursor_pos: None,
            active_language: None,
        }
    }
}

impl Render for StatusBarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };

        let left_items = if let Some(dev) = &self.selected_device {
            div()
                .flex()
                .items_center()
                .gap(px(14.0))
                .child(div().text_color(theme.text_secondary).child(dev.name.clone()))
                .child(
                    div()
                        .text_color(theme.text_muted)
                        .child(format!("iOS {}", dev.ios_version)),
                )
                .child(
                    div()
                        .text_color(theme.text_muted)
                        .child(dev.connection.label()),
                )
                .child(
                    div()
                        .text_color(if self.syslog_active {
                            theme.accent
                        } else {
                            theme.text_muted
                        })
                        .child(if self.syslog_active {
                            "Syslog live"
                        } else {
                            "Syslog idle"
                        }),
                )
                .into_any_element()
        } else if let Some(warn) = &self.mux_warning {
            div()
                .text_color(theme.caution)
                .child(format!("usbmuxd offline: {warn}"))
                .into_any_element()
        } else {
            div()
                .text_color(theme.text_muted)
                .child("No device")
                .into_any_element()
        };

        div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(theme.statusbar_height))
            .px(px(12.0))
            .flex_shrink_0()
            .bg(theme.bg_window)
            .border_t_1()
            .border_color(theme.border_hairline)
            .font(fonts.tabular(FontWeight::NORMAL))
            .text_size(px(11.0))
            .child(left_items)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.0))
                    .when_some(self.cursor_pos, |el, (line, col)| {
                        el.child(
                            div()
                                .text_color(theme.text_muted)
                                .child(format!("Ln {line}, Col {col}")),
                        )
                    })
                    .when_some(self.active_language, |el, lang| {
                        el.child(div().text_color(theme.text_muted).child(lang))
                    })
                    .child(
                        div()
                            .text_color(match self.lsp_status {
                                LspStatus::Ready => theme.text_secondary,
                                LspStatus::Crashed { .. } => theme.caution,
                                _ => theme.text_muted,
                            })
                            .child(
                                self.lsp_server_name
                                    .as_deref()
                                    .map(|srv| format!("{srv} · {}", self.lsp_status.short_label()))
                                    .unwrap_or_else(|| self.lsp_status.short_label().to_owned()),
                            ),
                    )
                    .child(
                        div()
                            .text_color(if self.has_kvm {
                                theme.text_secondary
                            } else {
                                theme.text_muted
                            })
                            .child(if self.has_kvm { "KVM" } else { "No KVM" }),
                    )
                    .child(
                        div()
                            .text_color(theme.text_muted)
                            .child(self.env_label.clone()),
                    )
                    .child(
                        div()
                            .text_color(theme.text_secondary)
                            .child(self.active_profile.label()),
                    ),
            )
    }
}
