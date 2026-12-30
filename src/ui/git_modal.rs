use std::collections::HashMap;

use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Context, Entity, EventEmitter, Focusable, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Render, StatefulInteractiveElement, Styled,
    Subscription, Window, div, px,
};

use crate::app::app_state::AppState;
use crate::app::tokio_bridge::GlobalTokio;
use crate::project::git::{GitFileStatus, fetch_file_diff, fetch_repo_status, stage_all_and_commit};
use crate::types::{HostPath, ToastKind, ToastMessage};
use crate::ui::components::{Button, ButtonVariant};
use crate::ui::icon::{Icon, icon};
use crate::ui::text_input::{TextInput, TextInputEvent};

#[derive(Debug, Clone)]
pub enum GitModalEvent {
    Close,
    OpenFile(HostPath),
    RepoChanged,
    Toast(ToastMessage),
}

/// Zed-styled Git review & commit modal showing changed files, unified diff preview,
/// and a single-action stage-all & commit bar.
pub struct GitModalView {
    root: HostPath,
    branch: String,
    files: Vec<(HostPath, GitFileStatus)>,
    selected_idx: usize,
    diff_text: String,
    commit_input: Entity<TextInput>,
    busy: bool,
    needs_focus: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<GitModalEvent> for GitModalView {}

impl GitModalView {
    pub fn new(
        root: HostPath,
        branch: Option<String>,
        initial_status: HashMap<HostPath, GitFileStatus>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut files: Vec<(HostPath, GitFileStatus)> = initial_status.into_iter().collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        let commit_input = cx.new(|cx| TextInput::new("git-commit-msg", "", "Commit message…", cx));
        let sub = cx.subscribe(&commit_input, |this, _, ev: &TextInputEvent, cx| {
            if let TextInputEvent::Submitted(_) = ev {
                this.commit(cx);
            }
        });
        let mut this = Self {
            root,
            branch: branch.unwrap_or_else(|| "detached".to_owned()),
            files,
            selected_idx: 0,
            diff_text: String::new(),
            commit_input,
            busy: false,
            needs_focus: true,
            _subs: vec![sub],
        };
        if !this.files.is_empty() {
            this.load_selected_diff(cx);
        }
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let root = self.root.0.clone();
        let (tx, rx) = flume::bounded(1);
        GlobalTokio::spawn_detached(cx, async move {
            let st = fetch_repo_status(&root).await;
            let _ = tx.send_async(st).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(st) = rx.recv_async().await {
                let _ = this.update(cx, |view, cx| {
                    view.branch = st.branch.unwrap_or_else(|| "no repo".to_owned());
                    let mut list: Vec<_> = st.files.into_iter().collect();
                    list.sort_by(|a, b| a.0.cmp(&b.0));
                    view.files = list;
                    view.selected_idx = view.selected_idx.min(view.files.len().saturating_sub(1));
                    if !view.files.is_empty() {
                        view.load_selected_diff(cx);
                    } else {
                        view.diff_text.clear();
                    }
                    cx.emit(GitModalEvent::RepoChanged);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn load_selected_diff(&mut self, cx: &mut Context<Self>) {
        let Some((path, _)) = self.files.get(self.selected_idx).cloned() else {
            self.diff_text.clear();
            cx.notify();
            return;
        };
        let root = self.root.0.clone();
        let (tx, rx) = flume::bounded::<String>(1);
        GlobalTokio::spawn_detached(cx, async move {
            let text = fetch_file_diff(&root, path.as_path())
                .await
                .unwrap_or_else(|e| e.to_string());
            let _ = tx.send_async(text).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(text) = rx.recv_async().await {
                let _ = this.update(cx, |view, cx| {
                    view.diff_text = text;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        let msg = self.commit_input.read(cx).value().trim().to_owned();
        if msg.is_empty() || self.busy {
            return;
        }
        self.busy = true;
        let root = self.root.0.clone();
        let (tx, rx) = flume::bounded::<Result<String, String>>(1);
        GlobalTokio::spawn_detached(cx, async move {
            let res = stage_all_and_commit(&root, &msg)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send_async(res).await;
        });
        cx.spawn(async move |this, cx| {
            if let Ok(res) = rx.recv_async().await {
                let _ = this.update(cx, |view, cx| {
                    view.busy = false;
                    match res {
                        Ok(summary) => {
                            view.commit_input.update(cx, |inp, cx| inp.set_value(String::new(), cx));
                            cx.emit(GitModalEvent::Toast(ToastMessage {
                                id: 0,
                                kind: ToastKind::Success,
                                title: "Committed changes".to_owned(),
                                detail: summary.lines().next().map(ToOwned::to_owned),
                            }));
                            view.refresh(cx);
                        }
                        Err(err) => {
                            cx.emit(GitModalEvent::Toast(ToastMessage {
                                id: 0,
                                kind: ToastKind::Error,
                                title: "Commit failed".to_owned(),
                                detail: Some(err),
                            }));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

impl Render for GitModalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.needs_focus {
            self.needs_focus = false;
            let fh = self.commit_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        }
        let (theme, fonts) = {
            let s = cx.global::<AppState>();
            (s.theme, s.fonts.clone())
        };
        let hover: Hsla = theme.bg_hover.into();
        let root_path = self.root.0.clone();

        let file_rows: Vec<_> = if self.files.is_empty() {
            vec![
                div()
                    .p(px(14.0))
                    .font(fonts.ui(FontWeight::NORMAL))
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child("Working tree clean")
                    .into_any_element(),
            ]
        } else {
            self.files
                .iter()
                .enumerate()
                .map(|(idx, (path, status))| {
                    let is_sel = idx == self.selected_idx;
                    let rel = path
                        .as_path()
                        .strip_prefix(&root_path)
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|_| path.to_lossy_string());
                    let badge_color = match status {
                        GitFileStatus::Added | GitFileStatus::Untracked => theme.success,
                        GitFileStatus::Modified | GitFileStatus::Renamed => theme.caution,
                        GitFileStatus::Deleted | GitFileStatus::Conflict => theme.danger,
                    };
                    let open_path = path.clone();
                    div()
                        .id(("git-file-row", idx))
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(4.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .bg(if is_sel {
                            theme.bg_selected.into()
                        } else {
                            Hsla::transparent_black()
                        })
                        .hover(move |s| s.bg(hover))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                            if ev.click_count() >= 2 {
                                cx.emit(GitModalEvent::OpenFile(open_path.clone()));
                            } else {
                                this.selected_idx = idx;
                                this.load_selected_diff(cx);
                            }
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font(fonts.mono(FontWeight::NORMAL))
                                .text_size(px(11.0))
                                .text_color(if is_sel {
                                    theme.text_primary
                                } else {
                                    theme.text_secondary
                                })
                                .child(rel),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font(fonts.mono(FontWeight::SEMIBOLD))
                                .text_size(px(10.5))
                                .text_color(badge_color)
                                .child(status.short_label()),
                        )
                        .into_any_element()
                })
                .collect()
        };

        let diff_lines: Vec<_> = self
            .diff_text
            .lines()
            .take(400)
            .enumerate()
            .map(|(i, line)| {
                let (fg, bg): (Hsla, Hsla) = if line.starts_with('+') && !line.starts_with("+++") {
                    (theme.success.into(), Hsla::from(theme.success).opacity(0.08))
                } else if line.starts_with('-') && !line.starts_with("---") {
                    (theme.danger.into(), Hsla::from(theme.danger).opacity(0.08))
                } else if line.starts_with("@@") {
                    (theme.accent.into(), Hsla::from(theme.accent).opacity(0.08))
                } else {
                    (theme.text_secondary.into(), Hsla::transparent_black())
                };
                div()
                    .id(("git-diff-line", i))
                    .px(px(10.0))
                    .py(px(1.0))
                    .bg(bg)
                    .font(fonts.mono(FontWeight::NORMAL))
                    .text_size(px(11.0))
                    .text_color(fg)
                    .child(if line.is_empty() {
                        " ".to_owned()
                    } else {
                        line.to_owned()
                    })
            })
            .collect();

        div()
            .id("git-modal-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.bg_scrim)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                cx.emit(GitModalEvent::Close);
            }))
            .child(
                div()
                    .id("git-modal-card")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .w(px(860.0))
                    .h(px(540.0))
                    .flex()
                    .flex_col()
                    .rounded(px(10.0))
                    .bg(theme.bg_overlay)
                    .border_1()
                    .border_color(theme.border_strong)
                    .shadow(theme.shadow_overlay())
                    .overflow_hidden()
                    .child(
                        div()
                            .h(px(38.0))
                            .px(px(14.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .bg(theme.bg_window)
                            .border_b_1()
                            .border_color(theme.border_hairline)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(icon(Icon::Code, 13.0, theme.accent))
                                    .child(
                                        div()
                                            .font(fonts.ui(FontWeight::SEMIBOLD))
                                            .text_size(px(13.0))
                                            .text_color(theme.text_primary)
                                            .child("Git"),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(4.0))
                                            .bg(theme.bg_badge)
                                            .font(fonts.mono(FontWeight::NORMAL))
                                            .text_size(px(11.0))
                                            .text_color(theme.text_secondary)
                                            .child(self.branch.clone()),
                                    )
                                    .child(
                                        div()
                                            .font(fonts.tabular(FontWeight::NORMAL))
                                            .text_size(px(11.0))
                                            .text_color(theme.text_muted)
                                            .child(format!("{} changed", self.files.len())),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        Button::new("git-refresh")
                                            .label("Refresh")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.refresh(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("git-close")
                                            .variant(ButtonVariant::Ghost)
                                            .icon(Icon::Close)
                                            .on_click(cx.listener(|_, _, _, cx| {
                                                cx.emit(GitModalEvent::Close);
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .child(
                                div()
                                    .id("git-file-list")
                                    .w(px(270.0))
                                    .h_full()
                                    .flex_shrink_0()
                                    .border_r_1()
                                    .border_color(theme.border_hairline)
                                    .p(px(6.0))
                                    .overflow_y_scroll()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .children(file_rows),
                            )
                            .child(
                                div()
                                    .id("git-diff-scroll")
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .bg(theme.bg_canvas)
                                    .overflow_y_scroll()
                                    .py(px(6.0))
                                    .child(if self.diff_text.is_empty() {
                                        div()
                                            .p(px(16.0))
                                            .font(fonts.ui(FontWeight::NORMAL))
                                            .text_size(px(12.0))
                                            .text_color(theme.text_muted)
                                            .child("Select a changed file to preview its diff")
                                            .into_any_element()
                                    } else {
                                        div().flex().flex_col().children(diff_lines).into_any_element()
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .p(px(10.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .bg(theme.bg_window)
                            .border_t_1()
                            .border_color(theme.border_hairline)
                            .child(div().flex_1().child(self.commit_input.clone()))
                            .when(!self.files.is_empty(), |row| {
                                row.child(
                                    Button::new("git-commit-btn")
                                        .label(if self.busy {
                                            "Committing…"
                                        } else {
                                            "Stage & Commit"
                                        })
                                        .variant(ButtonVariant::Primary)
                                        .disabled(self.busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.commit(cx);
                                        })),
                                )
                            }),
                    ),
            )
    }
}
