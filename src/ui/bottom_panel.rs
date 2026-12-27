use gpui::{
    AppContext, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::app::app_state::AppState;
use crate::ui::diagnostics_view::DiagnosticsView;
use crate::ui::log_console::LogConsoleView;
use crate::ui::ssh_console::SshConsoleView;

#[derive(Debug, Clone)]
pub enum BottomPanelEvent {
    TabSelected(BottomTab),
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
            syslog_console: cx.new(|_| LogConsoleView::new("syslog-list")),
            build_console: cx.new(|_| LogConsoleView::new("build-list")),
            diagnostics: cx.new(|_| DiagnosticsView::new()),
            vm_console: cx.new(|_| LogConsoleView::new("vm-list")),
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
        let diag_count = self.diagnostics.read(cx).items.len();

        let tabs = BottomTab::ALL.into_iter().map(|(tab, label)| {
            let active = self.active_tab == tab;
            let text = if tab == BottomTab::Problems && diag_count > 0 {
                format!("{label} ({diag_count})")
            } else {
                label.to_owned()
            };
            div()
                .id(("bottom-tab", tab as usize))
                .px(px(12.0))
                .h(px(30.0))
                .flex()
                .items_center()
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
                .border_b_2()
                .border_color(if active {
                    theme.accent.into()
                } else {
                    gpui::Hsla::transparent_black()
                })
                .hover(|s| s.text_color(theme.text_primary))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.active_tab = tab;
                    cx.emit(BottomPanelEvent::TabSelected(tab));
                    cx.notify();
                }))
                .child(text)
        });

        let content = match self.active_tab {
            BottomTab::Problems => self.diagnostics.clone().into_any_element(),
            BottomTab::Syslog => self.syslog_console.clone().into_any_element(),
            BottomTab::BuildLog => self.build_console.clone().into_any_element(),
            BottomTab::VmConsole => self.vm_console.clone().into_any_element(),
            BottomTab::VmSsh => self.ssh_console.clone().into_any_element(),
        };

        div()
            .flex()
            .flex_col()
            .h(px(if self.active_tab == BottomTab::VmSsh {
                308.0
            } else {
                252.0
            }))
            .bg(theme.bg_sidebar)
            .border_t_1()
            .border_color(theme.border_hairline)
            .child(
                div()
                    .flex()
                    .items_center()
                    .px(px(4.0))
                    .border_b_1()
                    .border_color(theme.border_hairline)
                    .children(tabs),
            )
            .child(div().flex_1().overflow_hidden().child(content))
    }
}
