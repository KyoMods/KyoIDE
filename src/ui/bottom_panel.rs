use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Context, Entity, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement,
    ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::app::app_state::AppState;
use crate::ui::diagnostics_view::DiagnosticsView;
use crate::ui::icon::{Icon, icon};
use crate::ui::log_console::LogConsoleView;
use crate::ui::ssh_console::SshConsoleView;

#[derive(Debug, Clone)]
pub enum BottomPanelEvent {
    TabSelected(BottomTab),
    CloseRequested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BottomTab {
    BuildLog,
    Syslog,
    Problems,
    VmConsole,
    VmSsh,
}

impl BottomTab {
    const ALL: [(BottomTab, &'static str); 5] = [
        (BottomTab::BuildLog, "Build log"),
        (BottomTab::Syslog, "Syslog"),
        (BottomTab::Problems, "Problems"),
        (BottomTab::VmConsole, "VM console"),
        (BottomTab::VmSsh, "Anathema SSH"),
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::BuildLog => "build_log",
            Self::Syslog => "syslog",
            Self::Problems => "problems",
            Self::VmConsole => "vm_console",
            Self::VmSsh => "vm_ssh",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id {
            "syslog" => Self::Syslog,
            "problems" => Self::Problems,
            "vm_console" => Self::VmConsole,
            "vm_ssh" => Self::VmSsh,
            _ => Self::BuildLog,
        }
    }
}

pub struct BottomPanelView {
    pub active_tab: BottomTab,
    pub syslog_console: Entity<LogConsoleView>,
    pub build_console: Entity<LogConsoleView>,
    pub diagnostics: Entity<DiagnosticsView>,
    pub vm_console: Entity<LogConsoleView>,
    pub ssh_console: Entity<SshConsoleView>,
}

impl EventEmitter<BottomPanelEvent> for BottomPanelView {}

impl BottomPanelView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            active_tab: BottomTab::BuildLog,
            syslog_console: cx.new(|cx| LogConsoleView::new("syslog-list", cx)),
            build_console: cx.new(|cx| LogConsoleView::new("build-list", cx)),
            diagnostics: cx.new(|_| DiagnosticsView::new()),
            vm_console: cx.new(|cx| LogConsoleView::new("vm-list", cx)),
            ssh_console: cx.new(SshConsoleView::new),
        }
    }

    pub fn active_console(&self) -> Option<&Entity<LogConsoleView>> {
        match self.active_tab {
            BottomTab::Syslog => Some(&self.syslog_console),
            BottomTab::BuildLog => Some(&self.build_console),
            BottomTab::VmConsole => Some(&self.vm_console),
            BottomTab::VmSsh | BottomTab::Problems => None,
        }
    }
}

impl Render for BottomPanelView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };
        let hover: Hsla = theme.bg_hover.into();
        let diag_count = self.diagnostics.read(cx).items.len();

        let tabs = BottomTab::ALL.into_iter().map(|(tab, label)| {
            let active = self.active_tab == tab;
            div()
                .id(("bottom-tab", tab as usize))
                .relative()
                .px(px(11.0))
                .h(px(30.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .font(fonts.ui(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                }))
                .text_size(px(12.0))
                .text_color(if active {
                    theme.text_primary
                } else {
                    theme.text_muted
                })
                .bg(if active {
                    theme.bg_canvas
                } else {
                    theme.bg_sidebar
                })
                .border_r_1()
                .border_color(theme.border_hairline)
                .when(!active, |el| {
                    el.hover(|s| s.text_color(theme.text_primary).bg(hover))
                })
                .when(active, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(1.5))
                            .bg(theme.accent),
                    )
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.active_tab = tab;
                    cx.emit(BottomPanelEvent::TabSelected(tab));
                    cx.notify();
                }))
                .child(label)
                .when(tab == BottomTab::Problems && diag_count > 0, |el| {
                    el.child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded_full()
                            .bg(theme.bg_badge)
                            .font(fonts.tabular(FontWeight::MEDIUM))
                            .text_size(px(10.0))
                            .text_color(theme.caution)
                            .child(format!("{diag_count}")),
                    )
                })
        });

        let content = match self.active_tab {
            BottomTab::Problems => self.diagnostics.clone().into_any_element(),
            BottomTab::Syslog => self.syslog_console.clone().into_any_element(),
            BottomTab::BuildLog => self.build_console.clone().into_any_element(),
            BottomTab::VmConsole => self.vm_console.clone().into_any_element(),
            BottomTab::VmSsh => self.ssh_console.clone().into_any_element(),
        };

        let can_clear = self.active_console().is_some()
            || matches!(self.active_tab, BottomTab::VmSsh | BottomTab::Problems);

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.bg_sidebar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(30.0))
                    .border_b_1()
                    .border_color(theme.border_hairline)
                    .child(div().flex().items_center().children(tabs))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .pr(px(6.0))
                            .when(can_clear, |el| {
                                el.child(
                                    div()
                                        .id("bottom-panel-clear")
                                        .size(px(22.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(4.0))
                                        .hover(move |s| s.bg(hover))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(c) = this.active_console() {
                                                c.update(cx, |log, cx| log.clear(cx));
                                            } else if this.active_tab == BottomTab::VmSsh {
                                                this.ssh_console.update(cx, |sc, cx| sc.clear(cx));
                                            } else {
                                                this.diagnostics.update(cx, |d, cx| d.clear(cx));
                                            }
                                        }))
                                        .child(icon(Icon::Trash, 12.0, theme.text_muted)),
                                )
                            })
                            .child(
                                div()
                                    .id("bottom-panel-close")
                                    .size(px(22.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.0))
                                    .hover(move |s| s.bg(hover))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(BottomPanelEvent::CloseRequested);
                                    }))
                                    .child(icon(Icon::Close, 12.0, theme.text_muted)),
                            ),
                    ),
            )
            .child(div().flex_1().overflow_hidden().child(content))
    }
}
