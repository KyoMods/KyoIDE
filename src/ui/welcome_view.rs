use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Context, Entity, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement,
    ParentElement, Render, StatefulInteractiveElement, Styled, Subscription, Window, div, img, px,
    rgba,
};

use crate::app::app_state::AppState;
use crate::app::fonts::FontChoice;
use crate::assets::APP_ICON_RESOURCE;
use crate::device::manager::DeviceInfo;
use crate::platform::environment::EnvCapabilities;
use crate::project::generator::{
    ProjectTemplate, detect_project_kind, project_monogram, project_profile,
};
use crate::types::{DeviceId, HostPath};
use crate::ui::components::{Button, ButtonVariant, Keycap, MetaPill, MetaRow, SectionLabel, Well};
use crate::ui::icon::{Icon, icon};
use crate::ui::text_input::{TextInput, TextInputEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WelcomeSection {
    Projects,
    Devices,
    Environment,
    Settings,
}

impl WelcomeSection {
    const ALL: [(Self, &'static str); 4] = [
        (Self::Projects, "Projects"),
        (Self::Devices, "Devices"),
        (Self::Environment, "Environment"),
        (Self::Settings, "Settings"),
    ];
}

#[derive(Debug, Clone)]
pub enum WelcomeEvent {
    NewProjectRequested(ProjectTemplate),
    OpenFolderRequested,
    OpenProject(HostPath),
    RemoveRecent(HostPath),
    StreamSyslog(DeviceId),
    RefreshDevices,
}

/// Flat cold-graphite Welcome screen following Scarlet's ruled-list grammar:
/// no greeting hero, no rainbow icon boxes, no nested card grids, no duplicate brand block.
pub struct WelcomeView {
    pub section: WelcomeSection,
    pub env_caps: EnvCapabilities,
    pub devices: Vec<DeviceInfo>,
    pub mux_error: Option<String>,
    search_input: Entity<TextInput>,
    _subscriptions: Vec<Subscription>,
}

impl WelcomeView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| {
            TextInput::new("welcome-search", "", "Search", cx).with_icon(Icon::Magnifier)
        });
        let sub = cx.subscribe(&search_input, |_, _, _: &TextInputEvent, cx| {
            cx.notify();
        });
        Self {
            section: WelcomeSection::Projects,
            env_caps: EnvCapabilities::default(),
            devices: Vec::new(),
            mux_error: None,
            search_input,
            _subscriptions: vec![sub],
        }
    }

    fn template_icon(tpl: ProjectTemplate) -> Icon {
        match tpl {
            ProjectTemplate::XtoolSwiftUI => Icon::Code,
            ProjectTemplate::XtoolUiKit => Icon::Smartphone,
            ProjectTemplate::TheosTweak => Icon::Terminal,
            ProjectTemplate::AnathemaXcode => Icon::Cpu,
            ProjectTemplate::BazelIos => Icon::Layers,
        }
    }
}

impl EventEmitter<WelcomeEvent> for WelcomeView {}

impl Render for WelcomeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts, recent_projects) = {
            let state = cx.global::<AppState>();
            (
                state.theme,
                state.fonts.clone(),
                state.config.recent_projects.clone(),
            )
        };
        let self_entity = cx.entity().clone();
        let hover: Hsla = theme.bg_hover.into();
        let query = self.search_input.read(cx).value().trim().to_lowercase();
        let recent_count = recent_projects.len();

        let nav_rows: Vec<_> = WelcomeSection::ALL
            .into_iter()
            .map(|(sec, label)| {
                let active = self.section == sec;
                let bg: Hsla = if active {
                    theme.bg_selected.into()
                } else {
                    Hsla::transparent_black()
                };
                let row_hover: Hsla = if active { bg } else { hover };
                let fg = if active {
                    theme.text_primary
                } else {
                    theme.text_secondary
                };
                let count = match sec {
                    WelcomeSection::Projects if recent_count > 0 => Some(recent_count),
                    WelcomeSection::Devices if !self.devices.is_empty() => Some(self.devices.len()),
                    _ => None,
                };
                div()
                    .id(("welcome-nav", sec as usize))
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded(theme.radius_sm())
                    .bg(bg)
                    .hover(move |s| s.bg(row_hover))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = sec;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .font(fonts.ui(FontWeight::NORMAL))
                            .text_size(px(13.0))
                            .text_color(fg)
                            .child(label),
                    )
                    .when_some(count, |el, n| {
                        el.child(
                            div()
                                .font(fonts.tabular(FontWeight::NORMAL))
                                .text_size(px(11.0))
                                .text_color(if active {
                                    theme.text_secondary
                                } else {
                                    theme.text_muted
                                })
                                .child(format!("{n}")),
                        )
                    })
            })
            .collect();

        let main_content = match self.section {
            WelcomeSection::Projects => {
                let filtered_recent: Vec<HostPath> = recent_projects
                    .into_iter()
                    .filter(|p| {
                        query.is_empty() || p.to_lossy_string().to_lowercase().contains(&query)
                    })
                    .collect();

                let filtered_templates: Vec<ProjectTemplate> = ProjectTemplate::ALL
                    .into_iter()
                    .filter(|tpl| {
                        query.is_empty()
                            || tpl.title().to_lowercase().contains(&query)
                            || tpl.subtitle().to_lowercase().contains(&query)
                    })
                    .collect();

                let recent_section = (!filtered_recent.is_empty()).then(|| {
                    let rows = filtered_recent.into_iter().enumerate().map(|(idx, path)| {
                        let name = path
                            .as_path()
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.to_lossy_string());
                        let kind = detect_project_kind(path.as_path());
                        let profile = project_profile(kind);
                        let path_str = path.to_lossy_string();
                        let open_path = path.clone();
                        let rm_path = path;
                        let open_entity = self_entity.clone();
                        let rm_entity = self_entity.clone();
                        div()
                            .id(("recent-proj", idx))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .h(px(44.0))
                            .px(px(8.0))
                            .rounded(theme.radius_sm())
                            .when(idx > 0, |el| {
                                el.border_t_1().border_color(theme.border_hairline)
                            })
                            .hover(move |s| s.bg(hover))
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                open_entity.update(cx, |_, cx| {
                                    cx.emit(WelcomeEvent::OpenProject(open_path.clone()));
                                });
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .min_w_0()
                                    .flex_1()
                                    .child(Well::monogram(28.0, project_monogram(kind)))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .min_w_0()
                                            .gap(px(1.0))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .font(fonts.ui(FontWeight::MEDIUM))
                                                    .text_size(px(13.0))
                                                    .text_color(theme.text_primary)
                                                    .child(name),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .font(fonts.mono(FontWeight::NORMAL))
                                                    .text_size(px(11.0))
                                                    .text_color(theme.text_muted)
                                                    .child(path_str),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .flex_shrink_0()
                                    .child(
                                        div()
                                            .font(fonts.tabular(FontWeight::NORMAL))
                                            .text_size(px(11.0))
                                            .text_color(theme.text_muted)
                                            .child(profile.label()),
                                    )
                                    .child(
                                        Button::new(("rm-recent", idx))
                                            .variant(ButtonVariant::Ghost)
                                            .icon(Icon::Close)
                                            .height(24.0)
                                            .on_click(move |_, _, cx| {
                                                cx.stop_propagation();
                                                rm_entity.update(cx, |_, cx| {
                                                    cx.emit(WelcomeEvent::RemoveRecent(
                                                        rm_path.clone(),
                                                    ));
                                                });
                                            }),
                                    ),
                            )
                    });

                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(div().px(px(8.0)).child(SectionLabel::new("Recent")))
                        .child(div().flex().flex_col().children(rows))
                });

                let template_rows = filtered_templates.into_iter().enumerate().map(|(idx, tpl)| {
                    let entity = self_entity.clone();
                    div()
                        .id(("tpl-row", idx))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .h(px(44.0))
                        .px(px(8.0))
                        .rounded(theme.radius_sm())
                        .when(idx > 0, |el| {
                            el.border_t_1().border_color(theme.border_hairline)
                        })
                        .hover(move |s| s.bg(hover))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            entity.update(cx, |_, cx| {
                                cx.emit(WelcomeEvent::NewProjectRequested(tpl));
                            });
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .min_w_0()
                                .flex_1()
                                .child(Well::icon(28.0, Self::template_icon(tpl)))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .min_w_0()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .truncate()
                                                .font(fonts.ui(FontWeight::MEDIUM))
                                                .text_size(px(13.0))
                                                .text_color(theme.text_primary)
                                                .child(tpl.title()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .font(fonts.ui(FontWeight::NORMAL))
                                                .text_size(px(11.0))
                                                .text_color(theme.text_muted)
                                                .child(tpl.subtitle()),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .flex_shrink_0()
                                .child(MetaPill::new(tpl.profile().label()))
                                .child(icon(Icon::ChevronRight, 13.0, theme.text_muted)),
                        )
                });

                div()
                    .id("welcome-projects-scroll")
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(24.0))
                    .p(px(24.0))
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .max_w(px(760.0))
                            .child(
                                div()
                                    .font(fonts.ui(FontWeight::SEMIBOLD))
                                    .text_size(px(18.0))
                                    .text_color(theme.text_primary)
                                    .child("Projects"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        Button::new("welcome-open")
                                            .variant(ButtonVariant::Secondary)
                                            .icon(Icon::FolderOpen)
                                            .label("Open")
                                            .height(28.0)
                                            .on_click({
                                                let entity = self_entity.clone();
                                                move |_, _, cx| {
                                                    entity.update(cx, |_, cx| {
                                                        cx.emit(WelcomeEvent::OpenFolderRequested);
                                                    });
                                                }
                                            }),
                                    )
                                    .child(
                                        Button::new("welcome-new")
                                            .variant(ButtonVariant::Primary)
                                            .icon(Icon::Plus)
                                            .label("New project")
                                            .height(28.0)
                                            .on_click({
                                                let entity = self_entity.clone();
                                                move |_, _, cx| {
                                                    entity.update(cx, |_, cx| {
                                                        cx.emit(
                                                            WelcomeEvent::NewProjectRequested(
                                                                ProjectTemplate::XtoolSwiftUI,
                                                            ),
                                                        );
                                                    });
                                                }
                                            }),
                                    ),
                            ),
                    )
                    .when_some(recent_section, |el, section| {
                        el.child(div().max_w(px(760.0)).child(section))
                    })
                    .child(
                        div()
                            .max_w(px(760.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(div().px(px(8.0)).child(SectionLabel::new("Templates")))
                            .child(div().flex().flex_col().children(template_rows)),
                    )
                    .into_any_element()
            }
            WelcomeSection::Devices => {
                let body = if self.devices.is_empty() {
                    div()
                        .py(px(16.0))
                        .px(px(8.0))
                        .border_t_1()
                        .border_color(theme.border_hairline)
                        .font(fonts.ui(FontWeight::NORMAL))
                        .text_size(px(13.0))
                        .text_color(theme.text_muted)
                        .child(
                            self.mux_error
                                .clone()
                                .unwrap_or_else(|| "No iOS device connected".to_owned()),
                        )
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .children(self.devices.iter().enumerate().map(|(idx, dev)| {
                            let udid = dev.udid.clone();
                            let entity = self_entity.clone();
                            div()
                                .id(("wel-dev-row", idx))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .h(px(48.0))
                                .px(px(8.0))
                                .rounded(theme.radius_sm())
                                .when(idx > 0, |el| {
                                    el.border_t_1().border_color(theme.border_hairline)
                                })
                                .hover(move |s| s.bg(hover))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(10.0))
                                        .min_w_0()
                                        .child(Well::icon(28.0, Icon::Smartphone).active(true))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .min_w_0()
                                                .gap(px(1.0))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(8.0))
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .font(fonts.ui(FontWeight::MEDIUM))
                                                                .text_size(px(13.0))
                                                                .text_color(theme.text_primary)
                                                                .child(dev.name.clone()),
                                                        )
                                                        .child(MetaPill::new(
                                                            dev.connection.label(),
                                                        ))
                                                        .when(
                                                            dev.requires_remote_xpc_tunnel,
                                                            |el| el.child(MetaPill::new("RSD")),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .font(fonts.mono(FontWeight::NORMAL))
                                                        .text_size(px(11.0))
                                                        .text_color(theme.text_muted)
                                                        .child(format!(
                                                            "{}  iOS {}  {}",
                                                            dev.product_type,
                                                            dev.ios_version,
                                                            dev.udid.as_str()
                                                        )),
                                                ),
                                        ),
                                )
                                .child(
                                    Button::new(("dev-syslog", idx))
                                        .variant(ButtonVariant::Secondary)
                                        .icon(Icon::Activity)
                                        .label("Syslog")
                                        .height(26.0)
                                        .on_click(move |_, _, cx| {
                                            entity.update(cx, |_, cx| {
                                                cx.emit(WelcomeEvent::StreamSyslog(udid.clone()));
                                            });
                                        }),
                                )
                        }))
                        .into_any_element()
                };

                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    .p(px(24.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .max_w(px(760.0))
                            .child(
                                div()
                                    .font(fonts.ui(FontWeight::SEMIBOLD))
                                    .text_size(px(18.0))
                                    .text_color(theme.text_primary)
                                    .child("Devices"),
                            )
                            .child(
                                Button::new("welcome-refresh-dev")
                                    .variant(ButtonVariant::Secondary)
                                    .icon(Icon::Refresh)
                                    .label("Refresh")
                                    .height(28.0)
                                    .on_click({
                                        let entity = self_entity.clone();
                                        move |_, _, cx| {
                                            entity.update(cx, |_, cx| {
                                                cx.emit(WelcomeEvent::RefreshDevices);
                                            });
                                        }
                                    }),
                            ),
                    )
                    .child(div().max_w(px(760.0)).child(body))
                    .into_any_element()
            }
            WelcomeSection::Environment => {
                let caps = &self.env_caps;
                let items = [
                    ("Environment", caps.os_label.clone()),
                    (
                        "KVM",
                        if caps.kvm_writable {
                            "/dev/kvm ready".to_owned()
                        } else if caps.has_kvm {
                            "No write permission".to_owned()
                        } else {
                            "Unavailable".to_owned()
                        },
                    ),
                    (
                        "zsign",
                        if caps.has_zsign {
                            "Installed".to_owned()
                        } else {
                            "Missing".to_owned()
                        },
                    ),
                    (
                        "QEMU",
                        if caps.has_qemu {
                            "Installed".to_owned()
                        } else {
                            "Missing".to_owned()
                        },
                    ),
                    (
                        "xtool",
                        if caps.has_xtool {
                            "Installed".to_owned()
                        } else {
                            "Not installed".to_owned()
                        },
                    ),
                    (
                        "Theos",
                        if caps.has_theos {
                            "Installed".to_owned()
                        } else {
                            "Not installed".to_owned()
                        },
                    ),
                    (
                        "sourcekit-lsp",
                        if caps.has_sourcekit_lsp {
                            "Installed".to_owned()
                        } else {
                            "Not installed".to_owned()
                        },
                    ),
                    (
                        "Bazel",
                        if caps.has_bazel {
                            "Installed".to_owned()
                        } else {
                            "Not installed".to_owned()
                        },
                    ),
                ];

                let rows = items.into_iter().enumerate().map(|(idx, (name, value))| {
                    let row = MetaRow::new(name, value);
                    if idx == 0 { row.undivided() } else { row }
                });

                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    .p(px(24.0))
                    .child(
                        div()
                            .font(fonts.ui(FontWeight::SEMIBOLD))
                            .text_size(px(18.0))
                            .text_color(theme.text_primary)
                            .child("Environment"),
                    )
                    .child(div().max_w(px(520.0)).children(rows))
                    .into_any_element()
            }
            WelcomeSection::Settings => {
                let current_font = fonts.choice;
                let font_buttons = FontChoice::ALL.into_iter().map(|choice| {
                    let active = current_font == choice;
                    let bg: Hsla = if active {
                        theme.bg_selected.into()
                    } else {
                        theme.bg_badge.into()
                    };
                    div()
                        .id(("font-choice", choice as usize))
                        .px(px(10.0))
                        .h(px(26.0))
                        .flex()
                        .items_center()
                        .rounded(theme.radius_sm())
                        .bg(bg)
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
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    .p(px(24.0))
                    .child(
                        div()
                            .font(fonts.ui(FontWeight::SEMIBOLD))
                            .text_size(px(18.0))
                            .text_color(theme.text_primary)
                            .child("Settings"),
                    )
                    .child(
                        div()
                            .max_w(px(520.0))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(12.0))
                                    .pb(px(12.0))
                                    .border_b_1()
                                    .border_color(theme.border_hairline)
                                    .child(
                                        div()
                                            .size(px(44.0))
                                            .flex_shrink_0()
                                            .rounded(px(10.0))
                                            .overflow_hidden()
                                            .border_1()
                                            .border_color(rgba(0xFFFFFF18))
                                            .child(img(APP_ICON_RESOURCE).size_full()),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .font(fonts.ui(FontWeight::SEMIBOLD))
                                                    .text_size(px(14.0))
                                                    .text_color(theme.text_primary)
                                                    .child("KyoIDE"),
                                            )
                                            .child(
                                                div()
                                                    .font(fonts.ui(FontWeight::NORMAL))
                                                    .text_size(px(11.5))
                                                    .text_color(theme.text_muted)
                                                    .child("Native iOS IDE"),
                                            ),
                                    ),
                            )
                            .child(div().pt(px(4.0)).child(SectionLabel::new("Typeface")))
                            .child(div().flex().gap(px(8.0)).children(font_buttons))
                            .child(div().h(px(8.0)))
                            .child(MetaRow::new("Monospace", fonts.mono.clone()).undivided())
                            .child(MetaRow::new("Version", "0.1.0")),
                    )
                    .into_any_element()
            }
        };

        div()
            .flex_1()
            .flex()
            .min_h_0()
            .bg(theme.bg_canvas)
            .child(
                // Flat 220px Scarlet-style sidebar (starts straight with Search + rows, no duplicate logo)
                div()
                    .w(px(theme.sidebar_width))
                    .h_full()
                    .flex_shrink_0()
                    .bg(theme.bg_sidebar)
                    .border_r_1()
                    .border_color(theme.border_hairline)
                    .p(px(theme.padding))
                    .flex()
                    .flex_col()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(16.0))
                            .child(self.search_input.clone())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(div().pl(px(8.0)).pb(px(4.0)).child(SectionLabel::new("Workspace")))
                                    .children(nav_rows),
                            ),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .pt(px(10.0))
                            .border_t_1()
                            .border_color(theme.border_hairline)
                            .flex()
                            .items_center()
                            .justify_between()
                            .font(fonts.ui(FontWeight::NORMAL))
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .child("New project")
                            .child(Keycap::new("Ctrl+Shift+N")),
                    ),
            )
            .child(main_content)
    }
}
