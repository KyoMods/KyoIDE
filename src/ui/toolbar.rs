use gpui::{
    Context, Entity, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, img, px, rgba,
};

use crate::app::app_state::AppState;
use crate::assets::APP_ICON_RESOURCE;
use crate::types::{BuildProfile, ProjectKind};
use crate::ui::device_picker::DevicePickerView;
use crate::ui::icon::{Icon, icon};
use crate::ui::window_drag::start_window_drag;

#[derive(Debug, Clone)]
pub enum ToolbarEvent {
    BackToWelcome,
    ToggleSidebar,
    NewProject,
    SelectProfile(BuildProfile),
    SetBazelRemote(bool),
    SetTheosSideload(bool),
    PickTheosTargetIpa,
    CycleBazelTarget,
    EditBuildFlags,
    ToggleSyslog,
    ToggleWda,
    OpenSigning,
    OpenVmPanel,
    ToggleSimulator,
    OpenSettings,
    RequestQuit,
    RunClicked,
    StopClicked,
}

/// Custom 34px Zed-style client-side titlebar with crisp layered framing.
pub struct ToolbarView {
    pub active_project_name: Option<String>,
    pub active_project_kind: ProjectKind,
    pub active_profile: BuildProfile,
    pub bazel_remote_in_vm: bool,
    pub bazel_target_label: Option<String>,
    pub theos_sideload: bool,
    pub theos_target_ipa_name: Option<String>,
    pub syslog_active: bool,
    pub simulator_open: bool,
    pub wda_open: bool,
    pub sidebar_visible: bool,
    pub device_picker: Entity<DevicePickerView>,
}

impl ToolbarView {
    pub fn new(device_picker: Entity<DevicePickerView>) -> Self {
        Self {
            active_project_name: None,
            active_project_kind: ProjectKind::Unknown,
            active_profile: BuildProfile::Xtool,
            bazel_remote_in_vm: false,
            bazel_target_label: None,
            theos_sideload: false,
            theos_target_ipa_name: None,
            syslog_active: false,
            simulator_open: false,
            wda_open: false,
            sidebar_visible: true,
            device_picker,
        }
    }
}

impl EventEmitter<ToolbarEvent> for ToolbarView {}

impl Render for ToolbarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };
        let in_project = self.active_project_name.is_some();
        let maximized = window.is_maximized();
        let hover: Hsla = theme.bg_hover.into();

        div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(theme.header_height))
            .pl(px(12.0))
            .pr(px(4.0))
            .flex_shrink_0()
            .bg(theme.bg_window)
            .border_b_1()
            .border_color(theme.border_hairline)
            // Left: Apple Core app mark + wordmark + project breadcrumb
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("title-brand")
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .px(px(4.0))
                            .py(px(2.0))
                            .rounded(theme.radius_sm())
                            .hover(move |s| s.bg(hover))
                            .cursor_pointer()
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ToolbarEvent::BackToWelcome);
                            }))
                            .child(
                                div()
                                    .size(px(18.0))
                                    .flex_shrink_0()
                                    .rounded(px(4.0))
                                    .overflow_hidden()
                                    .border_1()
                                    .border_color(rgba(0xFFFFFF14))
                                    .child(img(APP_ICON_RESOURCE).size_full()),
                            )
                            .child(
                                div()
                                    .font(fonts.ui(FontWeight::SEMIBOLD))
                                    .text_size(px(12.5))
                                    .text_color(theme.text_primary)
                                    .child("KyoIDE"),
                            ),
                    )
                    .child(if let Some(proj_name) = &self.active_project_name {
                        let sb_on = self.sidebar_visible;
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(icon(Icon::ChevronRight, 12.0, theme.text_muted))
                            .child(
                                div()
                                    .id("title-proj-btn")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .flex()
                                    .items_center()
                                    .rounded(theme.radius_sm())
                                    .bg(theme.bg_badge)
                                    .hover(move |s| s.bg(hover))
                                    .font(fonts.ui(FontWeight::MEDIUM))
                                    .text_size(px(12.0))
                                    .text_color(theme.text_primary)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ToolbarEvent::BackToWelcome);
                                    }))
                                    .child(proj_name.clone()),
                            )
                            .child(
                                div()
                                    .id("title-sidebar-toggle")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(24.0))
                                    .rounded(theme.radius_sm())
                                    .bg(if sb_on {
                                        theme.bg_selected.into()
                                    } else {
                                        Hsla::transparent_black()
                                    })
                                    .hover(move |s| s.bg(hover))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ToolbarEvent::ToggleSidebar);
                                    }))
                                    .child(icon(
                                        Icon::PanelLeft,
                                        14.0,
                                        if sb_on {
                                            theme.text_primary
                                        } else {
                                            theme.text_muted
                                        },
                                    )),
                            )
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(
                        div()
                            .id("title-new-btn")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(24.0))
                            .rounded(theme.radius_sm())
                            .hover(move |s| s.bg(hover))
                            .cursor_pointer()
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ToolbarEvent::NewProject);
                            }))
                            .child(icon(Icon::Plus, 14.0, theme.text_muted)),
                    ),
            )
            // Drag region
            .child(
                div()
                    .id("titlebar-drag-region")
                    .flex_1()
                    .h_full()
                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                        start_window_drag(window);
                    }),
            )
            // Right: quiet borderless controls + window buttons
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(if in_project {
                        let is_swift_app = matches!(
                            self.active_project_kind,
                            ProjectKind::Xtool | ProjectKind::Xcode | ProjectKind::Unknown
                        );
                        let is_bazel = self.active_project_kind == ProjectKind::Bazel;
                        let is_vm_active = self.active_profile == BuildProfile::AnathemaVm
                            || (is_bazel && self.bazel_remote_in_vm);
                        let profile_control = if is_swift_app {
                            let xtool_on = self.active_profile == BuildProfile::Xtool;
                            let xcode_on = self.active_profile == BuildProfile::AnathemaVm;
                            div()
                                .flex()
                                .items_center()
                                .h(px(24.0))
                                .p(px(2.0))
                                .gap(px(2.0))
                                .rounded(theme.radius_sm())
                                .bg(theme.bg_badge)
                                .child(
                                    div()
                                        .id("prof-xtool-btn")
                                        .h(px(20.0))
                                        .px(px(8.0))
                                        .flex()
                                        .items_center()
                                        .rounded(px(4.0))
                                        .bg(if xtool_on {
                                            theme.bg_selected.into()
                                        } else {
                                            Hsla::transparent_black()
                                        })
                                        .hover(move |s| s.bg(hover))
                                        .font(fonts.ui(FontWeight::MEDIUM))
                                        .text_size(px(11.0))
                                        .text_color(if xtool_on {
                                            theme.text_primary
                                        } else {
                                            theme.text_muted
                                        })
                                        .cursor_pointer()
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(ToolbarEvent::SelectProfile(
                                                BuildProfile::Xtool,
                                            ));
                                        }))
                                        .child("xtool"),
                                )
                                .child(
                                    div()
                                        .id("prof-anathema-btn")
                                        .h(px(20.0))
                                        .px(px(8.0))
                                        .flex()
                                        .items_center()
                                        .rounded(px(4.0))
                                        .bg(if xcode_on {
                                            theme.bg_selected.into()
                                        } else {
                                            Hsla::transparent_black()
                                        })
                                        .hover(move |s| s.bg(hover))
                                        .font(fonts.ui(FontWeight::MEDIUM))
                                        .text_size(px(11.0))
                                        .text_color(if xcode_on {
                                            theme.text_primary
                                        } else {
                                            theme.text_muted
                                        })
                                        .cursor_pointer()
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(ToolbarEvent::SelectProfile(
                                                BuildProfile::AnathemaVm,
                                            ));
                                        }))
                                        .child("Xcode (VM)"),
                                )
                                .into_any_element()
                        } else if self.active_project_kind == ProjectKind::Theos {
                            let ipa_on = self.theos_sideload;
                            let ipa_label = self
                                .theos_target_ipa_name
                                .clone()
                                .unwrap_or_else(|| "Pick .ipa".to_owned());
                            let mut group = div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .h(px(24.0))
                                        .p(px(2.0))
                                        .gap(px(2.0))
                                        .rounded(theme.radius_sm())
                                        .bg(theme.bg_badge)
                                        .child(
                                            div()
                                                .id("theos-mode-deb")
                                                .h(px(20.0))
                                                .px(px(7.0))
                                                .flex()
                                                .items_center()
                                                .rounded(px(4.0))
                                                .bg(if !ipa_on {
                                                    theme.bg_selected.into()
                                                } else {
                                                    Hsla::transparent_black()
                                                })
                                                .hover(move |s| s.bg(hover))
                                                .font(fonts.ui(FontWeight::MEDIUM))
                                                .text_size(px(11.0))
                                                .text_color(if !ipa_on {
                                                    theme.text_primary
                                                } else {
                                                    theme.text_muted
                                                })
                                                .cursor_pointer()
                                                .on_click(cx.listener(|_, _, _, cx| {
                                                    cx.emit(ToolbarEvent::SetTheosSideload(false));
                                                }))
                                                .child("DEB"),
                                        )
                                        .child(
                                            div()
                                                .id("theos-mode-ipa")
                                                .h(px(20.0))
                                                .px(px(7.0))
                                                .flex()
                                                .items_center()
                                                .rounded(px(4.0))
                                                .bg(if ipa_on {
                                                    theme.bg_selected.into()
                                                } else {
                                                    Hsla::transparent_black()
                                                })
                                                .hover(move |s| s.bg(hover))
                                                .font(fonts.ui(FontWeight::MEDIUM))
                                                .text_size(px(11.0))
                                                .text_color(if ipa_on {
                                                    theme.text_primary
                                                } else {
                                                    theme.text_muted
                                                })
                                                .cursor_pointer()
                                                .on_click(cx.listener(|_, _, _, cx| {
                                                    cx.emit(ToolbarEvent::SetTheosSideload(true));
                                                }))
                                                .child("IPA"),
                                        ),
                                );
                            if ipa_on {
                                group = group.child(
                                    div()
                                        .id("theos-pick-ipa-btn")
                                        .h(px(24.0))
                                        .px(px(8.0))
                                        .max_w(px(130.0))
                                        .flex()
                                        .items_center()
                                        .truncate()
                                        .bg(theme.bg_badge)
                                        .hover(move |s| s.bg(hover))
                                        .rounded(theme.radius_sm())
                                        .font(fonts.mono(FontWeight::NORMAL))
                                        .text_size(px(10.5))
                                        .text_color(theme.text_secondary)
                                        .cursor_pointer()
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(ToolbarEvent::PickTheosTargetIpa);
                                        }))
                                        .child(ipa_label),
                                );
                            }
                            group.into_any_element()
                        } else if is_bazel {
                            let remote_on = self.bazel_remote_in_vm;
                            let target_label = self
                                .bazel_target_label
                                .clone()
                                .unwrap_or_else(|| "Auto".to_owned());
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .h(px(24.0))
                                        .p(px(2.0))
                                        .gap(px(2.0))
                                        .rounded(theme.radius_sm())
                                        .bg(theme.bg_badge)
                                        .child(
                                            div()
                                                .id("prof-bazel-local-btn")
                                                .h(px(20.0))
                                                .px(px(8.0))
                                                .flex()
                                                .items_center()
                                                .rounded(px(4.0))
                                                .bg(if !remote_on {
                                                    theme.bg_selected.into()
                                                } else {
                                                    Hsla::transparent_black()
                                                })
                                                .hover(move |s| s.bg(hover))
                                                .font(fonts.ui(FontWeight::MEDIUM))
                                                .text_size(px(11.0))
                                                .text_color(if !remote_on {
                                                    theme.text_primary
                                                } else {
                                                    theme.text_muted
                                                })
                                                .cursor_pointer()
                                                .on_click(cx.listener(|_, _, _, cx| {
                                                    cx.emit(ToolbarEvent::SetBazelRemote(false));
                                                }))
                                                .child("Bazel"),
                                        )
                                        .child(
                                            div()
                                                .id("prof-bazel-vm-btn")
                                                .h(px(20.0))
                                                .px(px(8.0))
                                                .flex()
                                                .items_center()
                                                .rounded(px(4.0))
                                                .bg(if remote_on {
                                                    theme.bg_selected.into()
                                                } else {
                                                    Hsla::transparent_black()
                                                })
                                                .hover(move |s| s.bg(hover))
                                                .font(fonts.ui(FontWeight::MEDIUM))
                                                .text_size(px(11.0))
                                                .text_color(if remote_on {
                                                    theme.text_primary
                                                } else {
                                                    theme.text_muted
                                                })
                                                .cursor_pointer()
                                                .on_click(cx.listener(|_, _, _, cx| {
                                                    cx.emit(ToolbarEvent::SetBazelRemote(true));
                                                }))
                                                .child("Bazel (VM)"),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("bazel-target-btn")
                                        .h(px(24.0))
                                        .px(px(8.0))
                                        .max_w(px(140.0))
                                        .flex()
                                        .items_center()
                                        .truncate()
                                        .bg(theme.bg_badge)
                                        .hover(move |s| s.bg(hover))
                                        .rounded(theme.radius_sm())
                                        .font(fonts.mono(FontWeight::NORMAL))
                                        .text_size(px(10.5))
                                        .text_color(theme.text_secondary)
                                        .cursor_pointer()
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(ToolbarEvent::CycleBazelTarget);
                                        }))
                                        .child(target_label),
                                )
                                .into_any_element()
                        } else {
                            div()
                                .h(px(24.0))
                                .px(px(8.0))
                                .flex()
                                .items_center()
                                .bg(theme.bg_badge)
                                .rounded(theme.radius_sm())
                                .font(fonts.ui(FontWeight::MEDIUM))
                                .text_size(px(11.5))
                                .text_color(theme.text_muted)
                                .child(self.active_profile.label())
                                .into_any_element()
                        };

                        let mut row = div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(profile_control)
                            .child(
                                div()
                                    .id("build-args-btn")
                                    .h(px(24.0))
                                    .px(px(7.0))
                                    .flex()
                                    .items_center()
                                    .bg(theme.bg_badge)
                                    .hover(move |s| s.bg(hover))
                                    .rounded(theme.radius_sm())
                                    .font(fonts.mono(FontWeight::NORMAL))
                                    .text_size(px(10.5))
                                    .text_color(theme.text_muted)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ToolbarEvent::EditBuildFlags);
                                    }))
                                    .child("Args"),
                            )
                            .child(self.device_picker.clone());

                        if is_vm_active {
                            row = row.child(
                                div()
                                    .id("vm-btn")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .bg(theme.bg_badge)
                                    .hover(move |s| s.bg(hover))
                                    .rounded(theme.radius_sm())
                                    .font(fonts.ui(FontWeight::MEDIUM))
                                    .text_size(px(11.5))
                                    .text_color(theme.text_secondary)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ToolbarEvent::OpenVmPanel);
                                    }))
                                    .child(icon(Icon::Cpu, 12.0, theme.text_muted))
                                    .child("VM"),
                            );
                        }

                        row.child(
                                div()
                                    .id("wda-toggle-btn")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .bg(if self.wda_open {
                                        theme.bg_selected
                                    } else {
                                        theme.bg_badge
                                    })
                                    .hover(move |s| s.bg(hover))
                                    .rounded(theme.radius_sm())
                                    .font(fonts.ui(FontWeight::MEDIUM))
                                    .text_size(px(11.5))
                                    .text_color(if self.wda_open {
                                        theme.text_primary
                                    } else {
                                        theme.text_secondary
                                    })
                                    .cursor_pointer()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ToolbarEvent::ToggleWda);
                                    }))
                                    .child(icon(
                                        Icon::Smartphone,
                                        12.0,
                                        if self.wda_open {
                                            theme.success
                                        } else {
                                            theme.text_muted
                                        },
                                    ))
                                    .child("Phone"),
                            )
                            .child(
                                div()
                                    .id("sim-toggle-btn")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .bg(if self.simulator_open {
                                        theme.bg_selected
                                    } else {
                                        theme.bg_badge
                                    })
                                    .hover(move |s| s.bg(hover))
                                    .rounded(theme.radius_sm())
                                    .font(fonts.ui(FontWeight::MEDIUM))
                                    .text_size(px(11.5))
                                    .text_color(if self.simulator_open {
                                        theme.text_primary
                                    } else {
                                        theme.text_secondary
                                    })
                                    .cursor_pointer()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ToolbarEvent::ToggleSimulator);
                                    }))
                                    .child(icon(
                                        Icon::Smartphone,
                                        12.0,
                                        if self.simulator_open {
                                            theme.accent
                                        } else {
                                            theme.text_muted
                                        },
                                    ))
                                    .child("Sim"),
                            )
                            .child(
                                div()
                                    .id("signing-btn")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .flex()
                                    .items_center()
                                    .bg(theme.bg_badge)
                                    .hover(move |s| s.bg(hover))
                                    .rounded(theme.radius_sm())
                                    .font(fonts.ui(FontWeight::MEDIUM))
                                    .text_size(px(11.5))
                                    .text_color(theme.text_secondary)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ToolbarEvent::OpenSigning);
                                    }))
                                    .child("Signing"),
                            )
                            .child(
                                div()
                                    .id("syslog-toggle-btn")
                                    .h(px(24.0))
                                    .px(px(8.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .bg(if self.syslog_active {
                                        theme.bg_selected
                                    } else {
                                        theme.bg_badge
                                    })
                                    .hover(move |s| s.bg(hover))
                                    .rounded(theme.radius_sm())
                                    .font(fonts.ui(FontWeight::MEDIUM))
                                    .text_size(px(11.5))
                                    .text_color(if self.syslog_active {
                                        theme.accent
                                    } else {
                                        theme.text_secondary
                                    })
                                    .cursor_pointer()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ToolbarEvent::ToggleSyslog);
                                    }))
                                    .child(icon(
                                        Icon::Activity,
                                        12.0,
                                        if self.syslog_active {
                                            theme.accent
                                        } else {
                                            theme.text_muted
                                        },
                                    ))
                                    .child("Syslog"),
                            )
                            .child(
                                div()
                                    .id("run-btn")
                                    .h(px(24.0))
                                    .px(px(10.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .bg(theme.accent)
                                    .hover(move |s| s.bg(theme.accent_hover()))
                                    .active(|s| s.opacity(0.84))
                                    .rounded(theme.radius_sm())
                                    .font(fonts.ui(FontWeight::MEDIUM))
                                    .text_size(px(12.0))
                                    .text_color(theme.on_accent)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ToolbarEvent::RunClicked);
                                    }))
                                    .child(icon(Icon::Play, 10.5, theme.on_accent))
                                    .child("Run"),
                            )
                            .child(
                                div()
                                    .id("stop-btn")
                                    .size(px(24.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(theme.bg_badge)
                                    .hover(move |s| s.bg(hover))
                                    .active(|s| s.opacity(0.84))
                                    .rounded(theme.radius_sm())
                                    .cursor_pointer()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ToolbarEvent::StopClicked);
                                    }))
                                    .child(icon(Icon::Stop, 10.0, theme.text_secondary)),
                            )
                            .into_any_element()
                    } else {
                        self.device_picker.clone().into_any_element()
                    })
                    .child(
                        div()
                            .id("toolbar-settings-btn")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(24.0))
                            .rounded(theme.radius_sm())
                            .hover(move |s| s.bg(hover))
                            .cursor_pointer()
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ToolbarEvent::OpenSettings);
                            }))
                            .child(icon(Icon::Settings, 13.0, theme.text_muted)),
                    )
                    .child(
                        div()
                            .mx(px(4.0))
                            .w(px(1.0))
                            .h(px(14.0))
                            .bg(theme.border_hairline),
                    )
                    .child(
                        div()
                            .id("win-min")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(28.0))
                            .h(px(26.0))
                            .rounded(px(5.0))
                            .hover(move |s| s.bg(hover))
                            .cursor_pointer()
                            .on_click(|_, window, _| window.minimize_window())
                            .child(icon(Icon::Minus, 13.0, theme.text_muted)),
                    )
                    .child(
                        div()
                            .id("win-max")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(28.0))
                            .h(px(26.0))
                            .rounded(px(5.0))
                            .hover(move |s| s.bg(hover))
                            .cursor_pointer()
                            .on_click(|_, window, _| window.zoom_window())
                            .child(icon(
                                Icon::Square,
                                if maximized { 10.0 } else { 11.0 },
                                theme.text_muted,
                            )),
                    )
                    .child(
                        div()
                            .id("win-close")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(28.0))
                            .h(px(26.0))
                            .rounded(px(5.0))
                            .hover(move |s| s.bg(theme.danger).text_color(theme.on_accent))
                            .cursor_pointer()
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ToolbarEvent::RequestQuit);
                            }))
                            .child(icon(Icon::Close, 13.0, theme.text_muted)),
                    ),
            )
    }
}
