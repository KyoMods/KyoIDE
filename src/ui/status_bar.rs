use gpui::prelude::FluentBuilder;
use gpui::{
    Context, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::app::app_state::AppState;
use crate::device::manager::DeviceInfo;
use crate::lsp::client::LspStatus;
use crate::types::BuildProfile;
use crate::ui::icon::{Icon, icon};

#[derive(Debug, Clone)]
pub enum StatusBarEvent {
    ToggleSidebar,
    ToggleBottomPanel,
    OpenBuildLog,
    OpenProblems,
    OpenGitModal,
    OpenLspSettings,
    ToggleSyslog,
}

/// Zed-style 26px bottom status bar with dock toggle buttons on the left,
/// live device indicator, clickable problem counts, cursor position, language,
/// LSP server status dot, KVM badge, and active build profile.
pub struct StatusBarView {
    pub active_profile: BuildProfile,
    pub selected_device: Option<DeviceInfo>,
    pub mux_warning: Option<String>,
    pub env_label: String,
    pub syslog_active: bool,
    pub sidebar_visible: bool,
    pub bottom_panel_visible: bool,
    pub in_project: bool,
    pub problem_count: usize,
    pub has_kvm: bool,
    pub build_status: Option<String>,
    pub git_branch: Option<String>,
    pub git_changed: usize,
    pub lsp_status: LspStatus,
    pub lsp_server_name: Option<String>,
    pub cursor_pos: Option<(usize, usize)>,
    pub active_language: Option<&'static str>,
}

impl EventEmitter<StatusBarEvent> for StatusBarView {}

impl StatusBarView {
    pub fn new(env_label: String) -> Self {
        Self {
            active_profile: BuildProfile::Xtool,
            selected_device: None,
            mux_warning: None,
            env_label,
            syslog_active: false,
            sidebar_visible: true,
            bottom_panel_visible: true,
            in_project: false,
            problem_count: 0,
            has_kvm: false,
            build_status: None,
            git_branch: None,
            git_changed: 0,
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
        let hover: Hsla = theme.bg_hover.into();

        let status_item = |id: &'static str, color: Hsla, text: String, ev: Option<StatusBarEvent>| {
            let mut el = div()
                .id(id)
                .h(px(20.0))
                .px(px(6.0))
                .flex()
                .items_center()
                .gap(px(5.0))
                .rounded(px(4.0))
                .text_color(color)
                .child(text);
            if let Some(event) = ev {
                el = el
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(event.clone());
                    }));
            }
            el
        };

        let left_device = if let Some(dev) = &self.selected_device {
            let dot = if self.syslog_active {
                theme.accent
            } else {
                theme.success
            };
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id("sb-device")
                        .h(px(20.0))
                        .px(px(6.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .rounded(px(4.0))
                        .hover(move |s| s.bg(hover))
                        .cursor_pointer()
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(StatusBarEvent::ToggleSyslog);
                        }))
                        .child(div().size(px(6.0)).rounded_full().bg(dot))
                        .child(div().text_color(theme.text_primary).child(dev.name.clone()))
                        .child(
                            div()
                                .text_color(theme.text_secondary)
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
                                    "· syslog live"
                                } else {
                                    "· syslog idle"
                                }),
                        ),
                )
                .into_any_element()
        } else if let Some(warn) = &self.mux_warning {
            div()
                .px(px(6.0))
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_color(theme.caution)
                .child(div().size(px(6.0)).rounded_full().bg(theme.caution))
                .child(format!("usbmuxd offline: {warn}"))
                .into_any_element()
        } else {
            div()
                .px(px(6.0))
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_color(theme.text_muted)
                .child(div().size(px(6.0)).rounded_full().bg(theme.text_muted))
                .child("No device")
                .into_any_element()
        };

        let lsp_dot = match self.lsp_status {
            LspStatus::Ready => theme.success,
            LspStatus::Starting => theme.caution,
            LspStatus::Crashed { .. } => theme.danger,
            _ => theme.text_muted,
        };
        let lsp_text = self
            .lsp_server_name
            .as_deref()
            .map(|srv| format!("{srv} · {}", self.lsp_status.short_label()))
            .unwrap_or_else(|| self.lsp_status.short_label().to_owned());

        div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(theme.statusbar_height))
            .px(px(6.0))
            .flex_shrink_0()
            .bg(theme.bg_window)
            .border_t_1()
            .border_color(theme.border_hairline)
            .font(fonts.tabular(FontWeight::NORMAL))
            .text_size(px(11.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .when(self.in_project, |el| {
                        el.child(
                            div()
                                .id("sb-toggle-sidebar")
                                .size(px(20.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.0))
                                .hover(move |s| s.bg(hover))
                                .cursor_pointer()
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(StatusBarEvent::ToggleSidebar);
                                }))
                                .child(icon(
                                    Icon::PanelLeft,
                                    13.0,
                                    if self.sidebar_visible {
                                        theme.text_primary
                                    } else {
                                        theme.text_muted
                                    },
                                )),
                        )
                    })
                    .child(
                        div()
                            .id("sb-toggle-bottom")
                            .size(px(20.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.0))
                            .hover(move |s| s.bg(hover))
                            .cursor_pointer()
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(StatusBarEvent::ToggleBottomPanel);
                            }))
                            .child(icon(
                                Icon::PanelBottom,
                                13.0,
                                if self.bottom_panel_visible {
                                    theme.text_primary
                                } else {
                                    theme.text_muted
                                },
                            )),
                    )
                    .child(
                        div()
                            .mx(px(4.0))
                            .w(px(1.0))
                            .h(px(12.0))
                            .bg(theme.border_hairline),
                    )
                    .when_some(self.git_branch.clone(), |el, branch| {
                        let label = if self.git_changed > 0 {
                            format!("{branch} · {}", self.git_changed)
                        } else {
                            branch
                        };
                        el.child(status_item(
                            "sb-git-branch",
                            if self.git_changed > 0 {
                                theme.caution.into()
                            } else {
                                theme.text_secondary.into()
                            },
                            label,
                            Some(StatusBarEvent::OpenGitModal),
                        ))
                    })
                    .when_some(self.build_status.clone(), |el, text| {
                        el.child(status_item(
                            "sb-build-status",
                            theme.accent.into(),
                            text,
                            Some(StatusBarEvent::OpenBuildLog),
                        ))
                    })
                    .when(self.problem_count > 0, |el| {
                        el.child(status_item(
                            "sb-problems",
                            theme.caution.into(),
                            format!("{} problems", self.problem_count),
                            Some(StatusBarEvent::OpenProblems),
                        ))
                    })
                    .child(left_device),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .when_some(self.cursor_pos, |el, (line, col)| {
                        el.child(
                            div()
                                .px(px(6.0))
                                .text_color(theme.text_secondary)
                                .child(format!("{line}:{col}")),
                        )
                    })
                    .when_some(self.active_language, |el, lang| {
                        el.child(div().px(px(6.0)).text_color(theme.text_secondary).child(lang))
                    })
                    .child(
                        div()
                            .id("sb-lsp")
                            .h(px(20.0))
                            .px(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .rounded(px(4.0))
                            .hover(move |s| s.bg(hover))
                            .cursor_pointer()
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(StatusBarEvent::OpenLspSettings);
                            }))
                            .child(div().size(px(6.0)).rounded_full().bg(lsp_dot))
                            .child(
                                div()
                                    .text_color(match self.lsp_status {
                                        LspStatus::Ready => theme.text_primary,
                                        LspStatus::Crashed { .. } => theme.danger,
                                        _ => theme.text_secondary,
                                    })
                                    .child(lsp_text),
                            ),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_color(if self.has_kvm {
                                theme.text_secondary
                            } else {
                                theme.text_muted
                            })
                            .child(
                                div()
                                    .size(px(5.0))
                                    .rounded_full()
                                    .bg(if self.has_kvm {
                                        theme.success
                                    } else {
                                        theme.text_muted
                                    }),
                            )
                            .child(if self.has_kvm { "KVM" } else { "No KVM" }),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .text_color(theme.text_muted)
                            .child(self.env_label.clone()),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .text_color(theme.text_primary)
                            .child(self.active_profile.label()),
                    ),
            )
    }
}
