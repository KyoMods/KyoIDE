use std::path::PathBuf;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt, AppContext, Context, Entity, EventEmitter, Focusable, FontWeight,
    Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement, PathPromptOptions, Render,
    StatefulInteractiveElement, Styled, Subscription, Window, div, ease_out_quint, px,
};

use crate::app::app_state::AppState;
use crate::project::generator::{
    NewProjectSpec, ProjectTemplate, TheosSchemeOption, default_projects_dir,
};
use crate::types::HostPath;
use crate::ui::components::{Button, ButtonVariant, MetaPill, SectionLabel, Well};
use crate::ui::icon::{Icon, icon};
use crate::ui::text_input::{TextInput, TextInputEvent};

#[derive(Debug, Clone)]
pub enum NewProjectModalEvent {
    Cancel,
    Create(NewProjectSpec),
}

/// JetBrains-style two-column New Project dialog rendered in Scarlet's overlay grammar.
/// Uses a gentle opacity-only entrance when opened by pointer; keyboard-triggered open is instant.
pub struct NewProjectModal {
    template: ProjectTemplate,
    name_input: Entity<TextInput>,
    location_input: Entity<TextInput>,
    org_input: Entity<TextInput>,
    tweak_bundle_input: Entity<TextInput>,
    min_ios: &'static str,
    theos_scheme: TheosSchemeOption,
    use_cocoapods: bool,
    bazel_bzlmod: bool,
    error_message: Option<String>,
    creating: bool,
    needs_focus: bool,
    animate_entrance: bool,
    _subscriptions: Vec<Subscription>,
}

impl NewProjectModal {
    pub fn new(
        initial_template: ProjectTemplate,
        animate_entrance: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let default_dir = default_projects_dir().to_lossy_string();
        let name_input = cx.new(|cx| TextInput::new("np-name", "MyApp", "Project name", cx));
        let location_input = cx.new(|cx| {
            TextInput::new("np-location", default_dir, "/path/to/Projects", cx).monospace()
        });
        let org_input = cx.new(|cx| {
            TextInput::new("np-org", "com.example", "com.example", cx).monospace()
        });
        let tweak_bundle_input = cx.new(|cx| {
            TextInput::new(
                "np-tweak-bundle",
                "com.apple.springboard",
                "Target bundle identifier",
                cx,
            )
            .monospace()
        });

        let mut subscriptions = Vec::new();
        for input in [&name_input, &location_input, &org_input, &tweak_bundle_input] {
            subscriptions.push(cx.subscribe(input, |this, _, ev: &TextInputEvent, cx| {
                this.error_message = None;
                if matches!(ev, TextInputEvent::Submitted(_)) {
                    this.try_submit(cx);
                } else {
                    cx.notify();
                }
            }));
        }

        Self {
            template: initial_template,
            name_input,
            location_input,
            org_input,
            tweak_bundle_input,
            min_ios: "17.0",
            theos_scheme: TheosSchemeOption::Rootless,
            use_cocoapods: false,
            bazel_bzlmod: true,
            error_message: None,
            creating: false,
            needs_focus: true,
            animate_entrance,
            _subscriptions: subscriptions,
        }
    }

    pub fn focus_name(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.name_input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    pub fn set_error(&mut self, msg: String, cx: &mut Context<Self>) {
        self.creating = false;
        self.error_message = Some(msg);
        cx.notify();
    }

    fn current_spec(&self, cx: &Context<Self>) -> NewProjectSpec {
        NewProjectSpec {
            template: self.template,
            name: self.name_input.read(cx).value().to_owned(),
            parent_dir: HostPath(PathBuf::from(self.location_input.read(cx).value().trim())),
            org_id: self.org_input.read(cx).value().to_owned(),
            min_ios: self.min_ios.to_owned(),
            theos_scheme: self.theos_scheme,
            tweak_target_bundle: self.tweak_bundle_input.read(cx).value().to_owned(),
            use_cocoapods: self.use_cocoapods,
            bazel_bzlmod: self.bazel_bzlmod,
        }
    }

    fn try_submit(&mut self, cx: &mut Context<Self>) {
        if self.creating {
            return;
        }
        let spec = self.current_spec(cx);
        if let Err(err) = spec.validate() {
            self.error_message = Some(err);
            cx.notify();
            return;
        }
        self.creating = true;
        self.error_message = None;
        cx.emit(NewProjectModalEvent::Create(spec));
        cx.notify();
    }

    fn browse_location(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select project folder".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(dir) = paths.pop()
            {
                let _ = this.update(cx, |modal, cx| {
                    modal.location_input.update(cx, |input, cx| {
                        input.set_value(dir.to_string_lossy().into_owned(), cx);
                    });
                    modal.error_message = None;
                    cx.notify();
                });
            }
        })
        .detach();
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

impl EventEmitter<NewProjectModalEvent> for NewProjectModal {}

impl Render for NewProjectModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.needs_focus {
            self.needs_focus = false;
            self.focus_name(window, cx);
        }
        let spec = self.current_spec(cx);
        let validation_err = self.error_message.clone().or_else(|| spec.validate().err());
        let can_create = validation_err.is_none() && !self.creating;
        let path_preview = spec.target_dir().to_lossy_string();
        let bundle_preview = spec.computed_bundle_id();

        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };
        let modal_entity = cx.entity().clone();
        let hover: Hsla = theme.bg_hover.into();

        let generator_rows: Vec<_> = ProjectTemplate::ALL
            .into_iter()
            .map(|tpl| {
                let active = self.template == tpl;
                let bg: Hsla = if active {
                    theme.bg_selected.into()
                } else {
                    Hsla::transparent_black()
                };
                let row_hover: Hsla = if active { bg } else { hover };
                div()
                    .id(("np-tpl", tpl as usize))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .h(px(44.0))
                    .px(px(8.0))
                    .rounded(theme.radius_sm())
                    .bg(bg)
                    .hover(move |s| s.bg(row_hover))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.template = tpl;
                        this.error_message = None;
                        cx.notify();
                    }))
                    .child(Well::icon(28.0, Self::template_icon(tpl)).active(active))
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
                                    .text_size(px(12.5))
                                    .text_color(if active {
                                        theme.text_primary
                                    } else {
                                        theme.text_secondary
                                    })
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
                    )
            })
            .collect();

        let segmented_ios = ["16.0", "17.0", "18.0"].into_iter().enumerate().map(|(idx, ver)| {
            let active = self.min_ios == ver;
            div()
                .id(("ios-ver", idx))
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
                .font(fonts.tabular(FontWeight::MEDIUM))
                .text_size(px(12.0))
                .text_color(if active {
                    theme.text_primary
                } else {
                    theme.text_muted
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.min_ios = ver;
                    cx.notify();
                }))
                .child(format!("iOS {ver}"))
        });

        let template_options = match self.template {
            ProjectTemplate::XtoolSwiftUI | ProjectTemplate::XtoolUiKit => div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(SectionLabel::new("Deployment target"))
                .child(div().flex().gap(px(6.0)).children(segmented_ios))
                .into_any_element(),
            ProjectTemplate::TheosTweak => {
                let schemes = TheosSchemeOption::ALL.into_iter().map(|scheme| {
                    let active = self.theos_scheme == scheme;
                    div()
                        .id(("theos-scheme", scheme as usize))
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
                            theme.text_muted
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.theos_scheme = scheme;
                            cx.notify();
                        }))
                        .child(scheme.label())
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(SectionLabel::new("Package scheme"))
                            .child(div().flex().gap(px(6.0)).children(schemes)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(SectionLabel::new("Target bundle filter"))
                            .child(self.tweak_bundle_input.clone()),
                    )
                    .into_any_element()
            }
            ProjectTemplate::AnathemaXcode => div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(SectionLabel::new("Deployment target"))
                        .child(div().flex().gap(px(6.0)).children(segmented_ios)),
                )
                .child(
                    div()
                        .id("np-cocoapods")
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.use_cocoapods = !this.use_cocoapods;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(16.0))
                                .rounded(px(4.0))
                                .bg(if self.use_cocoapods {
                                    theme.accent
                                } else {
                                    theme.bg_inset
                                })
                                .border_1()
                                .border_color(if self.use_cocoapods {
                                    theme.accent
                                } else {
                                    theme.border_inset
                                })
                                .when(self.use_cocoapods, |el| {
                                    el.child(icon(Icon::Check, 11.0, theme.on_accent))
                                }),
                        )
                        .child(
                            div()
                                .font(fonts.ui(FontWeight::NORMAL))
                                .text_size(px(12.0))
                                .text_color(theme.text_secondary)
                                .child("Include Podfile"),
                        ),
                )
                .into_any_element(),
            ProjectTemplate::BazelIos => div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(SectionLabel::new("Workspace format"))
                .child(div().flex().gap(px(6.0)).children(
                    [(true, "MODULE.bazel"), (false, "WORKSPACE")]
                        .into_iter()
                        .map(|(is_bzl, label)| {
                            let active = self.bazel_bzlmod == is_bzl;
                            div()
                                .id(("bazel-mode", is_bzl as usize))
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
                                .font(fonts.mono(FontWeight::NORMAL))
                                .text_size(px(11.5))
                                .text_color(if active {
                                    theme.text_primary
                                } else {
                                    theme.text_muted
                                })
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.bazel_bzlmod = is_bzl;
                                    cx.notify();
                                }))
                                .child(label)
                        }),
                ))
                .into_any_element(),
        };

        let card = div()
            .id("new-project-card")
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .flex()
            .flex_col()
            .w(px(820.0))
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
                    .border_b_1()
                    .border_color(theme.border_hairline)
                    .child(
                        div()
                            .font(fonts.ui(FontWeight::MEDIUM))
                            .text_size(px(13.5))
                            .text_color(theme.text_primary)
                            .child("New project"),
                    )
                    .child(
                        Button::new("np-close")
                            .variant(ButtonVariant::Ghost)
                            .icon(Icon::Close)
                            .height(24.0)
                            .on_click({
                                let entity = modal_entity.clone();
                                move |_, _, cx| {
                                    entity.update(cx, |_, cx| {
                                        cx.emit(NewProjectModalEvent::Cancel);
                                    });
                                }
                            }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .min_h_0()
                    .child(
                        div()
                            .w(px(240.0))
                            .h_full()
                            .bg(theme.bg_sidebar)
                            .border_r_1()
                            .border_color(theme.border_hairline)
                            .p(px(12.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .pl(px(8.0))
                                    .pb(px(6.0))
                                    .child(SectionLabel::new("Generators")),
                            )
                            .children(generator_rows),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .p(px(24.0))
                            .flex()
                            .flex_col()
                            .gap(px(16.0))
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .font(fonts.ui(FontWeight::SEMIBOLD))
                                            .text_size(px(15.0))
                                            .text_color(theme.text_primary)
                                            .child(self.template.title()),
                                    )
                                    .child(
                                        div()
                                            .font(fonts.ui(FontWeight::NORMAL))
                                            .text_size(px(12.0))
                                            .text_color(theme.text_muted)
                                            .child(self.template.subtitle()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(SectionLabel::new("Name"))
                                    .child(self.name_input.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(SectionLabel::new("Location"))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .child(self.location_input.clone()),
                                            )
                                            .child(
                                                Button::new("np-browse")
                                                    .variant(ButtonVariant::Secondary)
                                                    .icon(Icon::FolderOpen)
                                                    .label("Browse")
                                                    .height(28.0)
                                                    .on_click({
                                                        let entity = modal_entity.clone();
                                                        move |_, _, cx| {
                                                            entity.update(cx, |m, cx| {
                                                                m.browse_location(cx);
                                                            });
                                                        }
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .font(fonts.mono(FontWeight::NORMAL))
                                            .text_size(px(11.0))
                                            .text_color(theme.text_muted)
                                            .child(path_preview),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(SectionLabel::new(
                                        if self.template == ProjectTemplate::TheosTweak {
                                            "Package prefix"
                                        } else {
                                            "Organization ID"
                                        },
                                    ))
                                    .child(self.org_input.clone())
                                    .child(
                                        div()
                                            .truncate()
                                            .font(fonts.mono(FontWeight::NORMAL))
                                            .text_size(px(11.0))
                                            .text_color(theme.text_muted)
                                            .child(bundle_preview),
                                    ),
                            )
                            .child(template_options)
                            .when_some(validation_err, |el, msg| {
                                el.child(
                                    div()
                                        .font(fonts.ui(FontWeight::NORMAL))
                                        .text_size(px(11.5))
                                        .text_color(theme.danger)
                                        .child(msg),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(48.0))
                    .px(px(16.0))
                    .bg(theme.bg_window)
                    .border_t_1()
                    .border_color(theme.border_hairline)
                    .child(MetaPill::new(self.template.profile().label()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Button::new("np-cancel")
                                    .variant(ButtonVariant::Secondary)
                                    .label("Cancel")
                                    .height(28.0)
                                    .on_click({
                                        let entity = modal_entity.clone();
                                        move |_, _, cx| {
                                            entity.update(cx, |_, cx| {
                                                cx.emit(NewProjectModalEvent::Cancel);
                                            });
                                        }
                                    }),
                            )
                            .child(
                                Button::new("np-create")
                                    .variant(ButtonVariant::Primary)
                                    .label(if self.creating {
                                        "Creating"
                                    } else {
                                        "Create"
                                    })
                                    .height(28.0)
                                    .disabled(!can_create)
                                    .on_click(move |_, _, cx| {
                                        modal_entity.update(cx, |m, cx| m.try_submit(cx));
                                    }),
                            ),
                    ),
            );

        let scrim = div()
            .id("new-project-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.bg_scrim)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                cx.emit(NewProjectModalEvent::Cancel);
            }))
            .child(card);

        if self.animate_entrance {
            scrim
                .with_animation(
                    "new-project-enter",
                    Animation::new(Duration::from_millis(160)).with_easing(ease_out_quint()),
                    |el, t| el.opacity(t),
                )
                .into_any_element()
        } else {
            scrim.into_any_element()
        }
    }
}
