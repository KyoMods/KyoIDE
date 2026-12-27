use std::path::PathBuf;

use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, PathPromptOptions, Render, StatefulInteractiveElement, Styled,
    Window, div, px,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::app::app_state::AppState;
use crate::config::models::{ProvisioningProfileInfo, SigningIdentity};
use crate::signing::provisioning::parse_mobileprovision;
use crate::types::{CertId, HostPath};
use crate::ui::components::{Button, ButtonVariant, MetaPill, SectionLabel};
use crate::ui::icon::Icon;
use crate::ui::text_input::TextInput;

#[derive(Debug, Clone)]
pub enum SigningModalEvent {
    Close,
    Updated,
}

/// Manages `.p12` certificates (passwords saved strictly in OS Keyring via `SecretStore`),
/// `.mobileprovision` inspection, and per-session Bundle ID / display name overrides.
pub struct SigningModalView {
    p12_password_input: Entity<TextInput>,
    bundle_override_input: Entity<TextInput>,
    display_name_input: Entity<TextInput>,
    error_message: Option<String>,
    status_message: Option<String>,
}

impl SigningModalView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let p12_password_input =
            cx.new(|cx| TextInput::new("sign-p12-pwd", "", "Certificate password", cx));
        let bundle_override_input = cx.new(|cx| {
            TextInput::new("sign-bundle-id", "", "Optional override (e.g. com.example.app)", cx)
                .monospace()
        });
        let display_name_input =
            cx.new(|cx| TextInput::new("sign-display-name", "", "Optional display name", cx));
        Self {
            p12_password_input,
            bundle_override_input,
            display_name_input,
            error_message: None,
            status_message: None,
        }
    }

    pub fn bundle_id_override(&self, cx: &App) -> Option<String> {
        let v = self.bundle_override_input.read(cx).value().trim();
        (!v.is_empty()).then(|| v.to_owned())
    }

    pub fn display_name_override(&self, cx: &App) -> Option<String> {
        let v = self.display_name_input.read(cx).value().trim();
        (!v.is_empty()).then(|| v.to_owned())
    }

    fn import_p12(&mut self, cx: &mut Context<Self>) {
        let pwd = Zeroizing::new(self.p12_password_input.read(cx).value().to_owned());
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import .p12 certificate".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(path) = paths.pop()
            {
                let _ = this.update(cx, |modal, cx| {
                    let display_name = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Certificate".to_owned());
                    let id = CertId(Uuid::new_v4());
                    let secret_key = format!("cert:{}", id.0);
                    let store_res = cx.global::<AppState>().secret_store.set_secret(&secret_key, &pwd);
                    if let Err(err) = store_res {
                        modal.error_message = Some(format!("Keyring error: {err}"));
                        cx.notify();
                        return;
                    }
                    let state = cx.global_mut::<AppState>();
                    state.config.identities.push(SigningIdentity {
                        id,
                        display_name: display_name.clone(),
                        p12_path: HostPath(path),
                        team_id: None,
                        expires_at: None,
                    });
                    state.persist_config();
                    modal.p12_password_input.update(cx, |inp, cx| inp.set_value(String::new(), cx));
                    modal.error_message = None;
                    modal.status_message = Some(format!("Imported {display_name} (password saved to Keyring)"));
                    cx.emit(SigningModalEvent::Updated);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn import_profile(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import .mobileprovision".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(path) = paths.pop()
            {
                let bytes = std::fs::read(&path);
                let _ = this.update(cx, |modal, cx| match bytes {
                    Ok(raw) => match parse_mobileprovision(HostPath(PathBuf::from(&path)), &raw) {
                        Ok(info) => {
                            let label = info.name.clone();
                            let state = cx.global_mut::<AppState>();
                            state.config.profiles.push(info);
                            state.persist_config();
                            modal.error_message = None;
                            modal.status_message = Some(format!("Imported profile {label}"));
                            cx.emit(SigningModalEvent::Updated);
                            cx.notify();
                        }
                        Err(err) => {
                            modal.error_message = Some(err.to_string());
                            cx.notify();
                        }
                    },
                    Err(err) => {
                        modal.error_message = Some(err.to_string());
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }
}

impl EventEmitter<SigningModalEvent> for SigningModalView {}

impl Render for SigningModalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts, identities, profiles): (_, _, Vec<SigningIdentity>, Vec<ProvisioningProfileInfo>) = {
            let state = cx.global::<AppState>();
            (
                state.theme,
                state.fonts.clone(),
                state.config.identities.clone(),
                state.config.profiles.clone(),
            )
        };
        let entity = cx.entity().clone();

        div()
            .id("signing-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.bg_scrim)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                cx.emit(SigningModalEvent::Close);
            }))
            .child(
                div()
                    .id("signing-card")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .w(px(640.0))
                    .max_h(px(540.0))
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
                                    .child("Signing & provisioning"),
                            )
                            .child(
                                Button::new("sign-close")
                                    .variant(ButtonVariant::Ghost)
                                    .icon(Icon::Close)
                                    .on_click({
                                        let e = entity.clone();
                                        move |_, _, cx| {
                                            e.update(cx, |_, cx| cx.emit(SigningModalEvent::Close));
                                        }
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("sign-scroll")
                            .flex_1()
                            .p(px(20.0))
                            .flex()
                            .flex_col()
                            .gap(px(16.0))
                            .overflow_y_scroll()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(SectionLabel::new("Certificates (.p12)"))
                                            .child(
                                                Button::new("import-p12")
                                                    .variant(ButtonVariant::Secondary)
                                                    .icon(Icon::Plus)
                                                    .label("Import .p12")
                                                    .on_click({
                                                        let e = entity.clone();
                                                        move |_, _, cx| {
                                                            e.update(cx, |m, cx| m.import_p12(cx));
                                                        }
                                                    }),
                                            ),
                                    )
                                    .child(self.p12_password_input.clone())
                                    .when(identities.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(theme.text_muted)
                                                .child("No certificates imported"),
                                        )
                                    })
                                    .children(identities.into_iter().enumerate().map(|(i, id)| {
                                        div()
                                            .id(("cert-row", i))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .h(px(34.0))
                                            .px(px(8.0))
                                            .rounded(theme.radius_sm())
                                            .bg(theme.bg_inset)
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .text_color(theme.text_primary)
                                                    .child(id.display_name),
                                            )
                                            .child(MetaPill::new("Keyring"))
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .pt(px(8.0))
                                    .border_t_1()
                                    .border_color(theme.border_hairline)
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(SectionLabel::new("Provisioning profiles"))
                                            .child(
                                                Button::new("import-prov")
                                                    .variant(ButtonVariant::Secondary)
                                                    .icon(Icon::Plus)
                                                    .label("Import profile")
                                                    .on_click({
                                                        let e = entity.clone();
                                                        move |_, _, cx| {
                                                            e.update(cx, |m, cx| {
                                                                m.import_profile(cx)
                                                            });
                                                        }
                                                    }),
                                            ),
                                    )
                                    .when(profiles.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(theme.text_muted)
                                                .child("No provisioning profiles imported"),
                                        )
                                    })
                                    .children(profiles.into_iter().enumerate().map(|(i, p)| {
                                        div()
                                            .id(("prov-row", i))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .h(px(38.0))
                                            .px(px(8.0))
                                            .rounded(theme.radius_sm())
                                            .bg(theme.bg_inset)
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .text_size(px(12.0))
                                                            .text_color(theme.text_primary)
                                                            .child(p.name),
                                                    )
                                                    .child(
                                                        div()
                                                            .font(fonts.mono(FontWeight::NORMAL))
                                                            .text_size(px(10.5))
                                                            .text_color(theme.text_muted)
                                                            .child(p.app_id_pattern),
                                                    ),
                                            )
                                            .child(MetaPill::new(p.team_id))
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .pt(px(8.0))
                                    .border_t_1()
                                    .border_color(theme.border_hairline)
                                    .child(SectionLabel::new("Overrides before signing"))
                                    .child(self.bundle_override_input.clone())
                                    .child(self.display_name_input.clone()),
                            )
                            .when_some(self.error_message.clone(), |el, msg| {
                                el.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(theme.danger)
                                        .child(msg),
                                )
                            })
                            .when_some(self.status_message.clone(), |el, msg| {
                                el.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(theme.text_secondary)
                                        .child(msg),
                                )
                            }),
                    ),
            )
    }
}
