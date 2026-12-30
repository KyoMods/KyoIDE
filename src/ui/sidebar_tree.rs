use std::collections::HashMap;

use gpui::prelude::FluentBuilder;
use gpui::{
    Context, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, UniformListScrollHandle, Window, div, px, rgb,
    uniform_list,
};

use crate::app::app_state::AppState;
use crate::editor::syntax::LanguageId;
use crate::project::file_tree::FileTreeIndex;
use crate::project::git::GitFileStatus;
use crate::types::HostPath;
use crate::ui::icon::{Icon, icon};

#[derive(Debug, Clone)]
pub enum SidebarTreeEvent {
    OpenFile(HostPath),
}

/// Virtualized Zed-style project file tree using GPUI `uniform_list`.
/// Compact 23px rows, vertical indent guides, distinct folder/file icons,
/// and language-colored file indicator dots.
pub struct SidebarTreeView {
    pub index: Option<FileTreeIndex>,
    pub selected: Option<HostPath>,
    pub git_status: HashMap<HostPath, GitFileStatus>,
    scroll_handle: UniformListScrollHandle,
}

impl Default for SidebarTreeView {
    fn default() -> Self {
        Self::new()
    }
}

impl SidebarTreeView {
    pub fn new() -> Self {
        Self {
            index: None,
            selected: None,
            git_status: HashMap::new(),
            scroll_handle: UniformListScrollHandle::new(),
        }
    }

    pub fn set_git_status(&mut self, status: HashMap<HostPath, GitFileStatus>, cx: &mut Context<Self>) {
        self.git_status = status;
        cx.notify();
    }

    pub fn set_root(&mut self, root: Option<HostPath>, cx: &mut Context<Self>) {
        self.index = root.map(FileTreeIndex::new);
        self.selected = None;
        cx.notify();
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(ref mut idx) = self.index {
            idx.rebuild();
            cx.notify();
        }
    }
}

impl EventEmitter<SidebarTreeEvent> for SidebarTreeView {}

impl Render for SidebarTreeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let len = self.index.as_ref().map_or(0, FileTreeIndex::len);
        if len == 0 {
            let state = cx.global::<AppState>();
            return div()
                .flex_1()
                .px(px(10.0))
                .py(px(12.0))
                .font(state.fonts.ui(FontWeight::NORMAL))
                .text_size(px(12.0))
                .text_color(state.theme.text_muted)
                .child("Empty folder")
                .into_any_element();
        }

        uniform_list(
            "project-tree-list",
            len,
            cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                let state = cx.global::<AppState>();
                let theme = state.theme;
                let font_regular = state.fonts.ui(FontWeight::NORMAL);
                let font_medium = state.fonts.ui(FontWeight::MEDIUM);
                let hover: Hsla = theme.bg_hover.into();
                let guide_color: Hsla = theme.syntax.indent_guide.into();
                let Some(index) = this.index.as_ref() else {
                    return Vec::new();
                };

                range
                    .filter_map(|i| index.get(i).map(|row| (i, row.clone())))
                    .map(|(i, row)| {
                        let is_sel = this.selected.as_ref() == Some(&row.path);
                        let bg: Hsla = if is_sel {
                            theme.bg_selected.into()
                        } else {
                            Hsla::transparent_black()
                        };
                        let row_hover: Hsla = if is_sel { bg } else { hover };
                        let path = row.path.clone();
                        let is_dir = row.is_dir;
                        let depth = row.depth;
                        let indent = (depth as f32) * 14.0 + 8.0;
                        let lang = (!is_dir).then(|| LanguageId::from_path(row.path.as_path()));
                        let file_dot = lang
                            .filter(|l| *l != LanguageId::PlainText)
                            .map(|l| rgb(l.file_tint()));
                        let git_badge = (!is_dir).then(|| this.git_status.get(&row.path).copied()).flatten();
                        let git_color = git_badge.map(|st| match st {
                            GitFileStatus::Added | GitFileStatus::Untracked => theme.success,
                            GitFileStatus::Modified | GitFileStatus::Renamed => theme.caution,
                            GitFileStatus::Deleted | GitFileStatus::Conflict => theme.danger,
                        });

                        let mut el = div()
                            .id(("tree-row", i))
                            .relative()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .h(px(23.0))
                            .pl(px(indent))
                            .pr(px(8.0))
                            .rounded(px(4.0))
                            .bg(bg)
                            .border_1()
                            .border_color(if is_sel {
                                theme.border_focused.into()
                            } else {
                                Hsla::transparent_black()
                            })
                            .hover(move |s| s.bg(row_hover))
                            .cursor_pointer()
                            .font(if is_sel {
                                font_medium.clone()
                            } else {
                                font_regular.clone()
                            })
                            .text_size(px(12.5))
                            .text_color(if is_sel || is_dir {
                                theme.text_primary
                            } else if let Some(gc) = git_color {
                                gc
                            } else {
                                theme.text_secondary
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected = Some(path.clone());
                                if is_dir {
                                    if let Some(ref mut idx) = this.index {
                                        idx.toggle_dir(&path);
                                    }
                                    cx.notify();
                                } else {
                                    cx.emit(SidebarTreeEvent::OpenFile(path.clone()));
                                    cx.notify();
                                }
                            }));

                        // Crisp Zed-style vertical indent guides for nested levels.
                        for lvl in 0..depth {
                            el = el.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(px((lvl as f32) * 14.0 + 13.0))
                                    .w(px(1.0))
                                    .bg(guide_color),
                            );
                        }

                        if is_dir {
                            el.child(icon(
                                if row.expanded {
                                    Icon::AltArrowDown
                                } else {
                                    Icon::ChevronRight
                                },
                                11.0,
                                theme.text_muted,
                            ))
                            .child(icon(
                                if row.expanded {
                                    Icon::FolderOpen
                                } else {
                                    Icon::Folder
                                },
                                13.5,
                                if is_sel {
                                    theme.accent
                                } else {
                                    theme.text_muted
                                },
                            ))
                            .child(div().truncate().child(row.name))
                        } else {
                            el.child(div().w(px(11.0)).flex_shrink_0())
                                .child(if let Some(tint) = file_dot {
                                    div()
                                        .w(px(13.5))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .flex_shrink_0()
                                        .child(div().size(px(6.5)).rounded_full().bg(tint))
                                        .into_any_element()
                                } else {
                                    icon(Icon::File, 13.0, theme.text_muted).into_any_element()
                                })
                                .child(div().flex_1().min_w_0().truncate().child(row.name))
                                .when_some(git_badge, |el, st| {
                                    let c = git_color.unwrap_or(theme.text_muted);
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .font(state.fonts.mono(FontWeight::MEDIUM))
                                            .text_size(px(10.0))
                                            .text_color(c)
                                            .child(st.short_label()),
                                    )
                                })
                        }
                    })
                    .collect()
            }),
        )
        .flex_1()
        .track_scroll(&self.scroll_handle)
        .into_any_element()
    }
}
