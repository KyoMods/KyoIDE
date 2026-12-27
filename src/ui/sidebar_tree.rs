use gpui::{
    Context, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, UniformListScrollHandle, Window, div, px,
    uniform_list,
};

use crate::app::app_state::AppState;
use crate::project::file_tree::FileTreeIndex;
use crate::types::HostPath;
use crate::ui::icon::{Icon, icon};

#[derive(Debug, Clone)]
pub enum SidebarTreeEvent {
    OpenFile(HostPath),
}

/// Virtualized project file tree using GPUI `uniform_list`.
pub struct SidebarTreeView {
    pub index: Option<FileTreeIndex>,
    pub selected: Option<HostPath>,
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
            scroll_handle: UniformListScrollHandle::new(),
        }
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
                .px(px(8.0))
                .py(px(8.0))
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
                let font = state.fonts.ui(FontWeight::NORMAL);
                let hover: Hsla = theme.bg_hover.into();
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
                        let indent = (row.depth as f32) * 14.0 + 8.0;

                        div()
                            .id(("tree-row", i))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .h(px(26.0))
                            .pl(px(indent))
                            .pr(px(8.0))
                            .rounded(theme.radius_sm())
                            .bg(bg)
                            .hover(move |s| s.bg(row_hover))
                            .cursor_pointer()
                            .font(font.clone())
                            .text_size(px(12.5))
                            .text_color(if is_sel {
                                theme.text_primary
                            } else if is_dir {
                                theme.text_primary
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
                            }))
                            .child(icon(
                                if is_dir {
                                    if row.expanded {
                                        Icon::AltArrowDown
                                    } else {
                                        Icon::ChevronRight
                                    }
                                } else {
                                    Icon::File
                                },
                                13.0,
                                theme.text_muted,
                            ))
                            .child(div().truncate().child(row.name))
                    })
                    .collect()
            }),
        )
        .flex_1()
        .track_scroll(&self.scroll_handle)
        .into_any_element()
    }
}
