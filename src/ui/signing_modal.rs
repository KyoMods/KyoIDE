use std::collections::HashSet;
use std::path::PathBuf;

use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, PathPromptOptions, Render, StatefulInteractiveElement,
    Styled, Subscription, Window, div, px,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::app::app_state::AppState;
use crate::config::models::{ProvisioningProfileInfo, SigningIdentity};
use crate::config::store::ConfigStore;
use crate::signing::provisioning::parse_mobileprovision;
use crate::types::{CertId, HostPath, ProfileId};
use crate::ui::components::{Button, ButtonVariant, MetaPill, SectionLabel};
use crate::ui::icon::{Icon, icon};
use crate::ui::text_input::{TextInput, TextInputEvent};

#[derive(Debug, Clone)]
pub enum SigningModalEvent {
    Close,
    Updated,
}

/// Manages `.p12` certificates (passwords saved in OS Keyring via `SecretStore`),
/// `.mobileprovision` profiles, active selection, and persisted Bundle ID / display name overrides.
pub struct SigningModalView {
    project_root: Option<HostPath>,
    selected_cert_id: Option<CertId>,
    selected_profile_id: Option<ProfileId>,
    certs_with_password: HashSet<CertId>,
    show_password: bool,
    p12_password_input: Entity<TextInput>,
    bundle_override_input: Entity<TextInput>,
    display_name_input: Entity<TextInput>,
    error_message: Option<String>,
    status_message: Option<String>,
    _subs: Vec<Subscription>,
}

impl SigningModalView {
    pub fn new(project_root: Option<HostPath>, cx: &mut Context<Self>) -> Self {
        let (
            selected_cert_id,
            selected_profile_id,
            initial_bundle,
            initial_display,
            certs_with_password,
        ) = {
            let state = cx.global::<AppState>();
            let proj_cfg = project_root
                .as_ref()
                .and_then(|root| ConfigStore::from_dir(root.clone()).load_project(root).ok());
            let cert_id = proj_cfg
                .as_ref()
                .and_then(|c| c.selected_cert_id)
                .or_else(|| state.config.selected_identity().map(|c| c.id));
            let prof_id = proj_cfg
                .as_ref()
                .and_then(|c| c.selected_profile_id)
                .or_else(|| state.config.selected_profile().map(|p| p.id));
            let bundle = proj_cfg
                .as_ref()
                .and_then(|c| c.bundle_id_override.clone())
                .or_else(|| state.config.signing_bundle_id_override.clone())
                .unwrap_or_default();
            let display = proj_cfg
                .as_ref()
                .and_then(|c| c.display_name_override.clone())
                .or_else(|| state.config.signing_display_name_override.clone())
                .unwrap_or_default();
            let saved_pwds: HashSet<CertId> = state
                .config
                .identities
                .iter()
                .filter(|id| {
                    state
                        .secret_store
                        .get_secret(&format!("cert:{}", id.id.0))
                        .ok()
                        .flatten()
                        .is_some_and(|p| !p.is_empty())
                })
                .map(|id| id.id)
                .collect();
            (cert_id, prof_id, bundle, display, saved_pwds)
        };

        let p12_password_input = cx.new(|cx| {
            let mut inp = TextInput::new(
                "sign-p12-pwd",
                "",
                "Enter password to save / update Keyring",
                cx,
            );
            inp.set_masked(true, cx);
            inp
        });
        let bundle_override_input = cx.new(|cx| {
            TextInput::new(
                "sign-bundle-id",
                initial_bundle,
                "Optional override (e.g. com.example.app)",
                cx,
            )
            .monospace()
        });
        let display_name_input = cx.new(|cx| {
            TextInput::new(
                "sign-display-name",
                initial_display,
                "Optional display name",
                cx,
            )
        });

        let mut subs = Vec::new();
        for inp in [
            &p12_password_input,
            &bundle_override_input,
            &display_name_input,
        ] {
            subs.push(cx.subscribe(inp, |this, _, ev: &TextInputEvent, cx| {
                if let TextInputEvent::Submitted(_) = ev {
                    this.save_all(cx);
                }
            }));
        }

        Self {
            project_root,
            selected_cert_id,
            selected_profile_id,
            certs_with_password,
            show_password: false,
            p12_password_input,
            bundle_override_input,
            display_name_input,
            error_message: None,
            status_message: None,
            _subs: subs,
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

    fn verify_p12_if_supported(path: &std::path::Path, password: &Zeroizing<String>) -> Result<Option<String>, String> {
        #[cfg(all(unix, feature = "czsign"))]
        {
            let bytes = std::fs::read(path).map_err(|e| format!("Cannot read .p12: {e}"))?;
            crate::signing::czsign_engine::verify_p12(&bytes, password)
                .map_err(|e| e.to_string())
        }
        #[cfg(not(all(unix, feature = "czsign")))]
        {
            let _ = (path, password);
            Ok(None)
        }
    }

    fn save_all(&mut self, cx: &mut Context<Self>) {
        let bundle = self.bundle_id_override(cx);
        let display = self.display_name_override(cx);
        let entered_pwd = Zeroizing::new(self.p12_password_input.read(cx).value().to_owned());
        let selected_cert = self.selected_cert_id;
        let selected_profile = self.selected_profile_id;

        let mut notes: Vec<String> = Vec::new();
        let mut pwd_error: Option<String> = None;
        let mut detected_team: Option<String> = None;

        if !entered_pwd.is_empty() {
            if let Some(cert_id) = selected_cert {
                let p12_path = cx
                    .global::<AppState>()
                    .config
                    .identities
                    .iter()
                    .find(|c| c.id == cert_id)
                    .map(|c| c.p12_path.clone());
                let secret_key = format!("cert:{}", cert_id.0);
                if let Err(err) = cx
                    .global::<AppState>()
                    .secret_store
                    .set_secret(&secret_key, &entered_pwd)
                {
                    pwd_error = Some(format!("Keyring error: {err}"));
                } else {
                    self.certs_with_password.insert(cert_id);
                    self.p12_password_input
                        .update(cx, |inp, cx| inp.set_value(String::new(), cx));
                    if let Some(path) = p12_path {
                        match Self::verify_p12_if_supported(path.as_path(), &entered_pwd) {
                            Ok(Some(team)) => {
                                detected_team = Some(team.clone());
                                notes.push(format!("password saved & verified (Team {team})"));
                            }
                            Ok(None) => notes.push("password saved to Keyring".to_owned()),
                            Err(err) => {
                                pwd_error = Some(format!(
                                    "Password saved to Keyring, but .p12 check failed: {err}"
                                ));
                            }
                        }
                    } else {
                        notes.push("password saved to Keyring".to_owned());
                    }
                }
            } else {
                pwd_error = Some("Select or import a .p12 certificate first.".to_owned());
            }
        }

        let state = cx.global_mut::<AppState>();
        state.config.selected_cert_id = selected_cert;
        state.config.selected_profile_id = selected_profile;
        state.config.signing_bundle_id_override = bundle.clone();
        state.config.signing_display_name_override = display.clone();
        if let (Some(cert_id), Some(team)) = (selected_cert, detected_team)
            && let Some(ident) = state.config.identities.iter_mut().find(|c| c.id == cert_id)
        {
            ident.team_id = Some(team);
        }
        state.persist_config();

        if let Some(ref root) = self.project_root {
            let store = ConfigStore::from_dir(root.clone());
            let mut proj_cfg = store.load_project(root).unwrap_or_default();
            proj_cfg.selected_cert_id = selected_cert;
            proj_cfg.selected_profile_id = selected_profile;
            proj_cfg.bundle_id_override = bundle;
            proj_cfg.display_name_override = display;
            if let Err(err) = store.save_project(root, &proj_cfg) {
                self.error_message = Some(format!("Failed to save project config: {err}"));
                cx.notify();
                return;
            }
        }

        self.error_message = pwd_error;
        self.status_message = if self.error_message.is_none() {
            Some(if notes.is_empty() {
                "Saved signing settings.".to_owned()
            } else {
                format!("Saved — {}.", notes.join(", "))
            })
        } else {
            None
        };
        cx.emit(SigningModalEvent::Updated);
        cx.notify();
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
                let verify_res = Self::verify_p12_if_supported(&path, &pwd);
                let _ = this.update(cx, |modal, cx| {
                    let display_name = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Certificate".to_owned());
                    let id = CertId(Uuid::new_v4());
                    let secret_key = format!("cert:{}", id.0);
                    if !pwd.is_empty() {
                        if let Err(err) = cx
                            .global::<AppState>()
                            .secret_store
                            .set_secret(&secret_key, &pwd)
                        {
                            modal.error_message = Some(format!("Keyring error: {err}"));
                            cx.notify();
                            return;
                        }
                        modal.certs_with_password.insert(id);
                    }
                    let team_id = verify_res.as_ref().ok().cloned().flatten();
                    let state = cx.global_mut::<AppState>();
                    state.config.identities.push(SigningIdentity {
                        id,
                        display_name: display_name.clone(),
                        p12_path: HostPath(path),
                        team_id,
                        expires_at: None,
                    });
                    state.config.selected_cert_id = Some(id);
                    state.persist_config();
                    modal.selected_cert_id = Some(id);
                    modal
                        .p12_password_input
                        .update(cx, |inp, cx| inp.set_value(String::new(), cx));
                    match verify_res {
                        Ok(_) => {
                            modal.error_message = None;
                            modal.status_message = Some(if pwd.is_empty() {
                                format!("Imported {display_name} (empty password — enter below & Save if needed)")
                            } else {
                                format!("Imported {display_name} & verified password in Keyring")
                            });
                        }
                        Err(err) => {
                            modal.status_message = None;
                            modal.error_message = Some(format!(
                                "Imported {display_name}, but password check failed ({err}). Enter the right password and click Save."
                            ));
                        }
                    }
                    cx.emit(SigningModalEvent::Updated);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn delete_cert(&mut self, id: CertId, cx: &mut Context<Self>) {
        let _ = cx
            .global::<AppState>()
            .secret_store
            .delete_secret(&format!("cert:{}", id.0));
        self.certs_with_password.remove(&id);
        let state = cx.global_mut::<AppState>();
        state.config.identities.retain(|c| c.id != id);
        if state.config.selected_cert_id == Some(id) {
            state.config.selected_cert_id = state.config.identities.first().map(|c| c.id);
        }
        self.selected_cert_id = state.config.selected_cert_id;
        state.persist_config();
        self.status_message = Some("Removed certificate.".to_owned());
        self.error_message = None;
        cx.emit(SigningModalEvent::Updated);
        cx.notify();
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
                            let pid = info.id;
                            let state = cx.global_mut::<AppState>();
                            state.config.profiles.push(info);
                            state.config.selected_profile_id = Some(pid);
                            state.persist_config();
                            modal.selected_profile_id = Some(pid);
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

    fn delete_profile(&mut self, id: ProfileId, cx: &mut Context<Self>) {
        let state = cx.global_mut::<AppState>();
        state.config.profiles.retain(|p| p.id != id);
        if state.config.selected_profile_id == Some(id) {
            state.config.selected_profile_id = state.config.profiles.first().map(|p| p.id);
        }
        self.selected_profile_id = state.config.selected_profile_id;
        state.persist_config();
        self.status_message = Some("Removed provisioning profile.".to_owned());
        self.error_message = None;
        cx.emit(SigningModalEvent::Updated);
        cx.notify();
    }
}

impl EventEmitter<SigningModalEvent> for SigningModalView {}

impl Render for SigningModalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts, identities, profiles): (
            _,
            _,
            Vec<SigningIdentity>,
            Vec<ProvisioningProfileInfo>,
        ) = {
            let state = cx.global::<AppState>();
            (
                state.theme,
                state.fonts.clone(),
                state.config.identities.clone(),
                state.config.profiles.clone(),
            )
        };
        let entity = cx.entity().clone();
        let active_cert_id = self.selected_cert_id;
        let active_prof_id = self.selected_profile_id;
        let hover: Hsla = theme.bg_hover.into();

        div()
            .id("signing-scrim")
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
                    cx.emit(SigningModalEvent::Close);
                }),
            )
            .child(
                div()
                    .id("signing-card")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .w(px(640.0))
                    .max_h(px(580.0))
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
                                            e.update(cx, |_, cx| {
                                                cx.emit(SigningModalEvent::Close)
                                            });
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
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .child(self.p12_password_input.clone()),
                                            )
                                            .child(
                                                Button::new("sign-toggle-pwd")
                                                    .variant(ButtonVariant::Secondary)
                                                    .label(if self.show_password {
                                                        "Hide"
                                                    } else {
                                                        "Show"
                                                    })
                                                    .on_click({
                                                        let e = entity.clone();
                                                        move |_, _, cx| {
                                                            e.update(cx, |m, cx| {
                                                                m.show_password = !m.show_password;
                                                                let show = m.show_password;
                                                                m.p12_password_input.update(
                                                                    cx,
                                                                    |inp, cx| {
                                                                        inp.set_masked(!show, cx);
                                                                    },
                                                                );
                                                                cx.notify();
                                                            });
                                                        }
                                                    }),
                                            ),
                                    )
                                    .when(identities.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(theme.text_muted)
                                                .child("No certificates imported"),
                                        )
                                    })
                                    .children(identities.into_iter().enumerate().map(|(i, id)| {
                                        let cid = id.id;
                                        let selected = active_cert_id == Some(cid);
                                        let has_pwd = self.certs_with_password.contains(&cid);
                                        let e_sel = entity.clone();
                                        let e_del = entity.clone();
                                        div()
                                            .id(("cert-row", i))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .h(px(38.0))
                                            .px(px(10.0))
                                            .rounded(theme.radius_sm())
                                            .bg(if selected {
                                                theme.bg_selected
                                            } else {
                                                theme.bg_inset
                                            })
                                            .border_1()
                                            .border_color(if selected {
                                                theme.border_focused
                                            } else {
                                                theme.border_hairline
                                            })
                                            .cursor_pointer()
                                            .on_click(move |_, _, cx| {
                                                e_sel.update(cx, |m, cx| {
                                                    m.selected_cert_id = Some(cid);
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .min_w_0()
                                                    .child(
                                                        div()
                                                            .size(px(6.0))
                                                            .rounded_full()
                                                            .flex_shrink_0()
                                                            .bg(if selected {
                                                                theme.accent
                                                            } else {
                                                                theme.border_strong
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .text_size(px(12.0))
                                                            .text_color(theme.text_primary)
                                                            .child(id.display_name),
                                                    )
                                                    .when_some(id.team_id, |el, team| {
                                                        el.child(MetaPill::new(team))
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .flex_shrink_0()
                                                    .child(MetaPill::new(if has_pwd {
                                                        "Keyring: saved"
                                                    } else {
                                                        "Keyring: empty"
                                                    }))
                                                    .child(
                                                        div()
                                                            .id(("cert-del", i))
                                                            .size(px(22.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .rounded(px(4.0))
                                                            .hover(move |s| s.bg(hover))
                                                            .cursor_pointer()
                                                            .on_click(move |_, _, cx| {
                                                                cx.stop_propagation();
                                                                e_del.update(cx, |m, cx| {
                                                                    m.delete_cert(cid, cx);
                                                                });
                                                            })
                                                            .child(icon(
                                                                Icon::Close,
                                                                11.0,
                                                                theme.text_muted,
                                                            )),
                                                    ),
                                            )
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
                                        let pid = p.id;
                                        let selected = active_prof_id == Some(pid);
                                        let e_sel = entity.clone();
                                        let e_del = entity.clone();
                                        div()
                                            .id(("prov-row", i))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .h(px(42.0))
                                            .px(px(10.0))
                                            .rounded(theme.radius_sm())
                                            .bg(if selected {
                                                theme.bg_selected
                                            } else {
                                                theme.bg_inset
                                            })
                                            .border_1()
                                            .border_color(if selected {
                                                theme.border_focused
                                            } else {
                                                theme.border_hairline
                                            })
                                            .cursor_pointer()
                                            .on_click(move |_, _, cx| {
                                                e_sel.update(cx, |m, cx| {
                                                    m.selected_profile_id = Some(pid);
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .min_w_0()
                                                    .child(
                                                        div()
                                                            .size(px(6.0))
                                                            .rounded_full()
                                                            .flex_shrink_0()
                                                            .bg(if selected {
                                                                theme.accent
                                                            } else {
                                                                theme.border_strong
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .flex_col()
                                                            .min_w_0()
                                                            .child(
                                                                div()
                                                                    .truncate()
                                                                    .text_size(px(12.0))
                                                                    .text_color(theme.text_primary)
                                                                    .child(p.name),
                                                            )
                                                            .child(
                                                                div()
                                                                    .truncate()
                                                                    .font(fonts.mono(
                                                                        FontWeight::NORMAL,
                                                                    ))
                                                                    .text_size(px(10.5))
                                                                    .text_color(theme.text_muted)
                                                                    .child(p.app_id_pattern),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .flex_shrink_0()
                                                    .child(MetaPill::new(p.team_id))
                                                    .child(
                                                        div()
                                                            .id(("prov-del", i))
                                                            .size(px(22.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .rounded(px(4.0))
                                                            .hover(move |s| s.bg(hover))
                                                            .cursor_pointer()
                                                            .on_click(move |_, _, cx| {
                                                                cx.stop_propagation();
                                                                e_del.update(cx, |m, cx| {
                                                                    m.delete_profile(pid, cx);
                                                                });
                                                            })
                                                            .child(icon(
                                                                Icon::Close,
                                                                11.0,
                                                                theme.text_muted,
                                                            )),
                                                    ),
                                            )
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
                                        .text_color(theme.success)
                                        .child(msg),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.0))
                            .h(px(48.0))
                            .px(px(16.0))
                            .border_t_1()
                            .border_color(theme.border_hairline)
                            .child(
                                Button::new("sign-footer-close")
                                    .label("Close")
                                    .on_click({
                                        let e = entity.clone();
                                        move |_, _, cx| {
                                            e.update(cx, |_, cx| {
                                                cx.emit(SigningModalEvent::Close)
                                            });
                                        }
                                    }),
                            )
                            .child(
                                Button::new("sign-footer-save")
                                    .label("Save")
                                    .variant(ButtonVariant::Primary)
                                    .on_click({
                                        let e = entity;
                                        move |_, _, cx| {
                                            e.update(cx, |m, cx| m.save_all(cx));
                                        }
                                    }),
                            ),
                    ),
            )
    }
}
