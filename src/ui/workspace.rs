use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Bounds, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, PathPromptOptions, Render,
    StatefulInteractiveElement, Styled, Subscription, TitlebarOptions, Window,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowHandle, WindowOptions,
    div, px, size,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResizeTarget {
    Sidebar,
    Bottom,
    Right,
}

use crate::app::actions::{
    BackToWelcome, ClearActiveLog, CloseActiveTab, CycleBuildProfile, DismissOverlay, NewProject,
    OpenGitModal, OpenProject, OpenSettings, Quit, RefreshDevices, RunProject, SaveFile,
    StopActiveTask, ToggleBottomPanel, ToggleCommandPalette, ToggleGoToSymbol,
    ToggleProjectSearch, ToggleSidebar, ToggleSplitEditor, ToggleSyslog,
};
use crate::app::app_state::AppState;
use crate::app::tokio_bridge::GlobalTokio;
use crate::build::backend::{BuildRequest, ProjectManifest, TheosDeployMode};
use crate::build::bazel_backend::list_bazel_ios_targets;
use crate::build::orchestrator::{BuildOrchestrator, RunPipelineRequest};
use crate::config::store::ConfigStore;
use crate::device::manager::DeviceWatchEvent;
use crate::editor::state::{DocumentId, DocumentState};
use crate::editor::symbols::extract_symbols;
use crate::editor::view::{EditorView, EditorViewEvent};
use crate::lsp::client::{LspStatus, UiDiagnostic};
use crate::lsp::coordinator::{
    LspCmd, LspCoordinatorConfig, LspCoordinatorHandle, spawn_lsp_coordinator,
};
use crate::lsp::diagnostics::ui_to_compiler_diagnostic;
use crate::platform::environment::EnvCapabilities;
use crate::platform::wsl_bootstrap::WslConfigPatch;
use crate::project::generator::{
    NewProjectSpec, ProjectTemplate, create_project, detect_project_kind, project_profile,
};
use crate::project::git::{GitFileStatus, fetch_file_line_diff, fetch_repo_status};
use crate::project::watcher::spawn_file_watcher;
use crate::runtime::build_log_file::{
    global_build_log_path, project_build_log_path, run_build_log_tailer,
};
use crate::runtime::cancellation::TaskSlot;
use crate::runtime::coalescer::{DEFAULT_BATCH_INTERVAL, UiEvent, run_log_batcher};
use crate::signing::engine::PatchOptions;
use crate::types::{
    BuildConfiguration, BuildPhase, BuildProfile, DeviceId, HostPath, LogEntry, LogLevel,
    LogStreamKind, ProjectKind, ToastKind, ToastMessage,
};
use crate::ui::bottom_panel::{BottomPanelEvent, BottomPanelView, BottomTab};
use crate::ui::command_palette::{CommandPaletteEvent, CommandPaletteView, PaletteMode};
use crate::ui::components::{Keycap, SectionLabel};
use crate::ui::device_picker::{DevicePickerEvent, DevicePickerView};
use crate::ui::diagnostics_view::DiagnosticsEvent;
use crate::ui::git_modal::{GitModalEvent, GitModalView};
use crate::ui::icon::{Icon, icon};
use crate::ui::log_console::LogConsoleEvent;
use crate::ui::new_project_modal::{NewProjectModal, NewProjectModalEvent};
use crate::ui::settings_modal::{SettingsModalEvent, SettingsModalView};
use crate::ui::sidebar_tree::{SidebarTreeEvent, SidebarTreeView};
use crate::ui::signing_modal::{SigningModalEvent, SigningModalView};
use crate::ui::simulator_view::{SimulatorView, SimulatorViewEvent};
use crate::ui::ssh_console::SshConsoleEvent;
use crate::ui::status_bar::{StatusBarEvent, StatusBarView};
use crate::ui::tab_bar::{TabBarEvent, TabBarView, TabItem};
use crate::ui::text_input::{TextInput, TextInputEvent};
use crate::ui::toast_host::ToastHost;
use crate::ui::toolbar::{ToolbarEvent, ToolbarView};
use crate::ui::vm_panel::{VmPanelEvent, VmPanelView};
use crate::ui::vnc_view::{VncView, VncViewEvent};
use crate::ui::wda_view::{WdaView, WdaViewEvent};
use crate::ui::welcome_view::{WelcomeEvent, WelcomeView};
use crate::ui::wsl_wizard_modal::{WslWizardEvent, WslWizardModalView};
use crate::vm::controller::VmLifecycleState;

pub struct WorkspaceView {
    focus_handle: FocusHandle,
    toolbar: Entity<ToolbarView>,
    device_picker: Entity<DevicePickerView>,
    welcome_view: Entity<WelcomeView>,
    sidebar_tree: Entity<SidebarTreeView>,
    tab_bar: Entity<TabBarView>,
    bottom_panel: Entity<BottomPanelView>,
    status_bar: Entity<StatusBarView>,
    toast_host: Entity<ToastHost>,
    new_project_modal: Option<Entity<NewProjectModal>>,
    command_palette: Option<Entity<CommandPaletteView>>,
    signing_modal: Option<Entity<SigningModalView>>,
    settings_window: Option<WindowHandle<SettingsModalView>>,
    vm_panel: Option<Entity<VmPanelView>>,
    simulator_view: Option<Entity<SimulatorView>>,
    wda_view: Option<Entity<WdaView>>,
    git_modal: Option<Entity<GitModalView>>,
    git_status: HashMap<HostPath, GitFileStatus>,
    git_branch: Option<String>,
    bazel_targets: Vec<String>,
    build_flags_modal_open: bool,
    build_flags_input: Option<Entity<TextInput>>,
    vnc_view: Option<Entity<VncView>>,
    xcode_xip_path: Option<HostPath>,
    wsl_wizard: Option<Entity<WslWizardModalView>>,
    vm_state: VmLifecycleState,
    vm_alive: bool,
    vm_ssh_ok: Option<bool>,
    vm_bazel_version: Option<String>,
    vm_busy: bool,
    vm_notice: Option<String>,
    vm_sdks_catalog: Option<crate::vm::xcode_setup::XcodeCatalog>,
    vm_sdks_loading: bool,
    vm_sdks_error: Option<String>,
    vm_sdks_installing: std::collections::HashSet<crate::vm::xcode_setup::XcodeComponentId>,
    xcode_license_pending: bool,
    ssh_term_tx: Option<flume::Sender<crate::vm::ssh_terminal::SshTermInput>>,
    ssh_term_cancel: Option<tokio_util::sync::CancellationToken>,
    quit_confirm_open: bool,
    force_quit: bool,
    stopping_for_quit: bool,
    window_close_hooked: bool,
    restoring_session: bool,
    last_window_bounds: Option<(f32, f32, bool)>,
    open_project: Option<HostPath>,
    active_project_kind: ProjectKind,
    documents: Vec<Entity<DocumentState>>,
    active_doc: Option<DocumentId>,
    editor_view: Option<Entity<EditorView>>,
    split_doc: Option<DocumentId>,
    split_editor_view: Option<Entity<EditorView>>,
    next_doc_id: u64,
    watcher_cancel: Option<tokio_util::sync::CancellationToken>,
    lsp: Option<LspCoordinatorHandle>,
    lsp_diagnostics: HashMap<HostPath, Vec<UiDiagnostic>>,
    lsp_doc_servers: HashMap<HostPath, &'static str>,
    lsp_availability: Vec<crate::lsp::registry::LspAvailability>,
    lsp_server_statuses: HashMap<&'static str, LspStatus>,
    bottom_panel_visible: bool,
    sidebar_visible: bool,
    sidebar_width: f32,
    bottom_panel_height: f32,
    right_panel_width: f32,
    resize_drag: Option<(ResizeTarget, f32, f32)>,
    welcome_syslog_open: bool,
    build_log_watch_active: bool,
    active_profile: BuildProfile,
    bazel_remote_in_vm: bool,
    env_caps: EnvCapabilities,
    syslog_device: Option<DeviceId>,
    _subscriptions: Vec<Subscription>,
}

impl WorkspaceView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let device_picker = cx.new(|_| DevicePickerView::new());
        let toolbar = cx.new(|_| ToolbarView::new(device_picker.clone()));
        let welcome_view = cx.new(WelcomeView::new);
        let sidebar_tree = cx.new(|_| SidebarTreeView::new());
        let tab_bar = cx.new(|_| TabBarView::new());
        let bottom_panel = cx.new(BottomPanelView::new);
        let initial_profile = cx.global::<AppState>().config.default_profile;
        let status_bar = cx.new(|_| StatusBarView::new("probing".to_owned()));
        let toast_host = cx.new(|_| ToastHost::new());

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe(&toolbar, |this, _, event: &ToolbarEvent, cx| {
            match event {
                ToolbarEvent::BackToWelcome => this.close_project(cx),
                ToolbarEvent::ToggleSidebar => this.toggle_sidebar(cx),
                ToolbarEvent::NewProject => {
                    this.open_new_project_modal(ProjectTemplate::XtoolSwiftUI, true, cx);
                }
                ToolbarEvent::SelectProfile(profile) => this.set_project_profile(*profile, cx),
                ToolbarEvent::SetBazelRemote(remote) => this.set_bazel_remote(*remote, cx),
                ToolbarEvent::SetTheosSideload(enabled) => this.set_theos_sideload(*enabled, cx),
                ToolbarEvent::PickTheosTargetIpa => this.pick_theos_target_ipa(cx),
                ToolbarEvent::CycleBazelTarget => this.cycle_bazel_target(cx),
                ToolbarEvent::EditBuildFlags => this.open_build_flags_modal(cx),
                ToolbarEvent::ToggleSyslog => this.toggle_syslog(cx),
                ToolbarEvent::ToggleWda => this.toggle_wda_view(cx),
                ToolbarEvent::OpenSigning => this.open_signing_modal(cx),
                ToolbarEvent::OpenVmPanel => this.open_vm_panel(cx),
                ToolbarEvent::ToggleSimulator => this.toggle_simulator_view(cx),
                ToolbarEvent::OpenSettings => this.open_settings_modal(cx),
                ToolbarEvent::RequestQuit => this.request_quit(cx),
                ToolbarEvent::RunClicked => this.handle_run_clicked(cx),
                ToolbarEvent::StopClicked => this.stop_active_tasks(cx),
            }
        }));
        subscriptions.push(cx.subscribe(
            &device_picker,
            |this, _, event: &DevicePickerEvent, cx| match event {
                DevicePickerEvent::Selected(udid) => {
                    this.sync_selected_device(cx);
                    if this.syslog_device.is_some() {
                        this.start_syslog(udid.clone(), cx);
                    }
                }
                DevicePickerEvent::RefreshRequested => this.refresh_devices(cx),
            },
        ));
        subscriptions.push(cx.subscribe(
            &welcome_view,
            |this, _, event: &WelcomeEvent, cx| match event {
                WelcomeEvent::NewProjectRequested(tpl) => {
                    this.open_new_project_modal(*tpl, true, cx);
                }
                WelcomeEvent::OpenFolderRequested => this.prompt_open_folder(cx),
                WelcomeEvent::OpenProject(path) => this.open_project_at(path.clone(), cx),
                WelcomeEvent::RemoveRecent(path) => {
                    cx.global_mut::<AppState>().remove_recent_project(path);
                    this.welcome_view.update(cx, |_, cx| cx.notify());
                }
                WelcomeEvent::StreamSyslog(udid) => {
                    this.device_picker.update(cx, |dp, cx| {
                        dp.selected = Some(udid.clone());
                        cx.notify();
                    });
                    this.sync_selected_device(cx);
                    this.start_syslog(udid.clone(), cx);
                    this.welcome_syslog_open = true;
                    this.bottom_panel_visible = true;
                    this.bottom_panel.update(cx, |bp, cx| {
                        bp.active_tab = BottomTab::Syslog;
                        cx.notify();
                    });
                    this.persist_layout_state(None, cx);
                    cx.notify();
                }
                WelcomeEvent::RefreshDevices => this.refresh_devices(cx),
                WelcomeEvent::OpenSettings => this.open_settings_modal(cx),
            },
        ));

        subscriptions.push(cx.subscribe(
            &sidebar_tree,
            |this, _, event: &SidebarTreeEvent, cx| match event {
                SidebarTreeEvent::OpenFile(path) => this.open_document(path.clone(), cx),
            },
        ));
        subscriptions.push(cx.subscribe(
            &tab_bar,
            |this, _, event: &TabBarEvent, cx| match event {
                TabBarEvent::Select(doc_id) => this.select_document(*doc_id, cx),
                TabBarEvent::Close(doc_id) => this.close_document(*doc_id, cx),
            },
        ));

        let diag_entity = bottom_panel.read(cx).diagnostics.clone();
        subscriptions.push(cx.subscribe(
            &diag_entity,
            |this, _, event: &DiagnosticsEvent, cx| match event {
                DiagnosticsEvent::JumpTo { path, line, column } => {
                    this.open_document(path.clone(), cx);
                    if let Some(target_line) = line {
                        let pos = lsp_types::Position::new(
                            target_line.saturating_sub(1),
                            column.unwrap_or(1).saturating_sub(1),
                        );
                        if let Some(ref ev) = this.editor_view {
                            ev.update(cx, |view, cx| view.jump_to_lsp_position(pos, cx));
                        }
                    }
                }
            },
        ));

        subscriptions.push(cx.subscribe(
            &bottom_panel,
            |this, _, event: &BottomPanelEvent, cx| match event {
                BottomPanelEvent::TabSelected(BottomTab::VmSsh) => {
                    this.bottom_panel.update(cx, |bp, cx| {
                        bp.ssh_console.update(cx, |sc, cx| {
                            sc.needs_focus = true;
                            cx.notify();
                        });
                    });
                    if this.vm_alive && this.ssh_term_tx.is_none() {
                        this.connect_ssh_terminal(None, cx);
                    }
                    if this.vm_alive
                        && cx
                            .global::<AppState>()
                            .config
                            .vm
                            .as_ref()
                            .is_some_and(|v| v.xcode_installed && v.ssh_configured)
                    {
                        this.check_xcode_license(false, cx);
                    }
                }
                BottomPanelEvent::TabSelected(tab) => {
                    if !this.restoring_session {
                        let tab_id = tab.id().to_owned();
                        cx.global_mut::<AppState>()
                            .update_session(|s| s.bottom_panel_tab = tab_id);
                    }
                }
                BottomPanelEvent::CloseRequested => {
                    this.bottom_panel_visible = false;
                    this.sync_status_bar_chrome(cx);
                    this.persist_layout_state(None, cx);
                    cx.notify();
                }
            },
        ));

        let build_console_entity = bottom_panel.read(cx).build_console.clone();
        subscriptions.push(cx.subscribe(
            &build_console_entity,
            |this, _, event: &LogConsoleEvent, cx| match event {
                LogConsoleEvent::ToggleWatchFile => this.toggle_build_log_watch(cx),
                LogConsoleEvent::OpenLocation { path, line, column } => {
                    this.open_log_location(path, *line, *column, cx);
                }
            },
        ));

        subscriptions.push(cx.subscribe(
            &status_bar,
            |this, _, event: &StatusBarEvent, cx| match event {
                StatusBarEvent::ToggleSidebar => this.toggle_sidebar(cx),
                StatusBarEvent::ToggleBottomPanel => {
                    this.bottom_panel_visible = !this.bottom_panel_visible;
                    if this.open_project.is_none() && this.bottom_panel_visible {
                        this.welcome_syslog_open = true;
                    }
                    this.sync_status_bar_chrome(cx);
                    this.persist_layout_state(None, cx);
                    cx.notify();
                }
                StatusBarEvent::OpenBuildLog => {
                    this.bottom_panel_visible = true;
                    if this.open_project.is_none() {
                        this.welcome_syslog_open = true;
                    }
                    this.bottom_panel.update(cx, |bp, cx| {
                        bp.active_tab = BottomTab::BuildLog;
                        cx.notify();
                    });
                    this.sync_status_bar_chrome(cx);
                    this.persist_layout_state(None, cx);
                    cx.notify();
                }
                StatusBarEvent::OpenProblems => {
                    this.bottom_panel_visible = true;
                    this.bottom_panel.update(cx, |bp, cx| {
                        bp.active_tab = BottomTab::Problems;
                        cx.notify();
                    });
                    this.sync_status_bar_chrome(cx);
                    this.persist_layout_state(None, cx);
                    cx.notify();
                }
                StatusBarEvent::OpenLspSettings => {
                    this.open_settings_modal(cx);
                }
                StatusBarEvent::ToggleSyslog => {
                    this.toggle_syslog(cx);
                }
                StatusBarEvent::OpenGitModal => {
                    this.open_git_modal(cx);
                }
            },
        ));

        let ssh_entity = bottom_panel.read(cx).ssh_console.clone();
        subscriptions.push(cx.subscribe(
            &ssh_entity,
            |this, _, event: &SshConsoleEvent, cx| match event {
                SshConsoleEvent::Connect => this.connect_ssh_terminal(None, cx),
                SshConsoleEvent::Disconnect => this.disconnect_ssh_terminal(cx),
                SshConsoleEvent::RawInput(bytes) => {
                    if let Some(ref tx) = this.ssh_term_tx {
                        let _ = tx.try_send(crate::vm::ssh_terminal::SshTermInput::Raw(
                            bytes.clone(),
                        ));
                    }
                }
                SshConsoleEvent::ReviewLicense => {
                    this.run_ssh_terminal_command(
                        "sudo /Applications/Xcode.app/Contents/Developer/usr/bin/xcodebuild -license",
                        cx,
                    );
                }
                SshConsoleEvent::AcceptLicense => {
                    // Split marker literal so PTY command echo never triggers early completion.
                    let cmd = "sudo /Applications/Xcode.app/Contents/Developer/usr/bin/xcodebuild -license accept && sudo /Applications/Xcode.app/Contents/Developer/usr/bin/xcodebuild -runFirstLaunch && echo __KYO_XCODE_\"\"OK__";
                    this.run_ssh_terminal_command(cmd, cx);
                }
            },
        ));

        let saved_session = cx.global::<AppState>().config.session.clone();
        let bottom_panel_visible = saved_session.bottom_panel_visible;
        let sidebar_visible = saved_session.sidebar_visible;
        let sidebar_width = saved_session.sidebar_width.clamp(160.0, 520.0);
        let bottom_panel_height = saved_session.bottom_panel_height.clamp(110.0, 620.0);
        let right_panel_width = saved_session.right_panel_width.clamp(240.0, 820.0);
        let saved_bottom_tab = BottomTab::from_id(&saved_session.bottom_panel_tab);
        bottom_panel.update(cx, |bp, cx| {
            bp.active_tab = saved_bottom_tab;
            cx.notify();
        });

        let mut this = Self {
            focus_handle: cx.focus_handle(),
            toolbar,
            device_picker,
            welcome_view,
            sidebar_tree,
            tab_bar,
            bottom_panel,
            status_bar,
            toast_host,
            new_project_modal: None,
            command_palette: None,
            signing_modal: None,
            settings_window: None,
            vm_panel: None,
            simulator_view: None,
            wda_view: None,
            git_modal: None,
            git_status: HashMap::new(),
            git_branch: None,
            bazel_targets: Vec::new(),
            build_flags_modal_open: false,
            build_flags_input: None,
            vnc_view: None,
            xcode_xip_path: None,
            wsl_wizard: None,
            vm_state: VmLifecycleState::Stopped,
            vm_alive: false,
            vm_ssh_ok: None,
            vm_bazel_version: None,
            vm_busy: false,
            vm_notice: None,
            vm_sdks_catalog: None,
            vm_sdks_loading: false,
            vm_sdks_error: None,
            vm_sdks_installing: std::collections::HashSet::new(),
            xcode_license_pending: false,
            ssh_term_tx: None,
            ssh_term_cancel: None,
            quit_confirm_open: false,
            force_quit: false,
            stopping_for_quit: false,
            window_close_hooked: false,
            restoring_session: true,
            last_window_bounds: None,
            open_project: None,
            active_project_kind: ProjectKind::Unknown,
            documents: Vec::new(),
            active_doc: None,
            editor_view: None,
            split_doc: None,
            split_editor_view: None,
            next_doc_id: 1,
            watcher_cancel: None,
            lsp: None,
            lsp_diagnostics: HashMap::new(),
            lsp_doc_servers: HashMap::new(),
            lsp_availability: Vec::new(),
            lsp_server_statuses: HashMap::new(),
            bottom_panel_visible,
            sidebar_visible,
            sidebar_width,
            bottom_panel_height,
            right_panel_width,
            resize_drag: None,
            welcome_syslog_open: false,
            build_log_watch_active: false,
            active_profile: initial_profile,
            bazel_remote_in_vm: false,
            env_caps: EnvCapabilities::default(),
            syslog_device: None,
            _subscriptions: subscriptions,
        };

        this.toolbar.update(cx, |tb, cx| {
            tb.active_profile = initial_profile;
            tb.sidebar_visible = sidebar_visible;
            cx.notify();
        });
        this.status_bar.update(cx, |sb, cx| {
            sb.active_profile = initial_profile;
            sb.sidebar_visible = sidebar_visible;
            sb.bottom_panel_visible = bottom_panel_visible;
            cx.notify();
        });
        this.sync_build_log_watch_target(cx);

        // Restore previous project, open tabs, active tab, split pane, and Phone panel seamlessly
        // without rewriting config.toml once per restored tab.
        if let Some(last_proj) = saved_session.last_open_project
            && last_proj.as_path().is_dir()
        {
            let saved_tabs = saved_session.open_tabs;
            let saved_active = saved_session.active_tab;
            let saved_split = saved_session.split_tab;
            this.open_project_at(last_proj, cx);
            let mut active_id = None;
            let mut split_id = None;
            for tab_path in saved_tabs {
                if tab_path.as_path().is_file() {
                    this.open_document(tab_path.clone(), cx);
                    if saved_active.as_ref() == Some(&tab_path) {
                        active_id = this.active_doc;
                    }
                    if saved_split.as_ref() == Some(&tab_path) {
                        split_id = this.active_doc;
                    }
                }
            }
            if let Some(id) = active_id {
                this.select_document(id, cx);
            }
            if let Some(id) = split_id {
                this.open_split_for_doc(id, cx);
            }
        }
        this.restoring_session = false;
        if saved_session.wda_panel_open {
            this.toggle_wda_view(cx);
            if let Some(ref wda) = this.wda_view {
                wda.update(cx, |v, cx| v.maybe_auto_connect(cx));
            }
        }

        this.start_ui_event_pump(cx);
        this.start_background_services(cx);
        this
    }

    fn open_new_project_modal(
        &mut self,
        template: ProjectTemplate,
        animate_entrance: bool,
        cx: &mut Context<Self>,
    ) {
        let modal = cx.new(|cx| NewProjectModal::new(template, animate_entrance, cx));
        let sub = cx.subscribe(&modal, |this, _, ev: &NewProjectModalEvent, cx| match ev {
            NewProjectModalEvent::Cancel => {
                this.new_project_modal = None;
                cx.notify();
            }
            NewProjectModalEvent::Create(spec) => {
                this.spawn_create_project(spec.clone(), cx);
            }
        });
        self._subscriptions.push(sub);
        self.new_project_modal = Some(modal);
        cx.notify();
    }

    fn spawn_create_project(&mut self, spec: NewProjectSpec, cx: &mut Context<Self>) {
        let name = spec.name.trim().to_owned();
        let task = GlobalTokio::spawn(cx, async move { create_project(spec).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |ws, cx| match result {
                Ok(Ok(root)) => {
                    ws.new_project_modal = None;
                    ws.open_project_at(root, cx);
                    ws.toast_host.update(cx, |host, cx| {
                        host.push(
                            ToastMessage {
                                id: 0,
                                kind: ToastKind::Success,
                                title: format!("Created {name}"),
                                detail: None,
                            },
                            cx,
                        );
                    });
                }
                Ok(Err(err)) => {
                    if let Some(modal) = &ws.new_project_modal {
                        modal.update(cx, |m, cx| m.set_error(err.to_string(), cx));
                    }
                }
                Err(join_err) => {
                    if let Some(modal) = &ws.new_project_modal {
                        modal.update(cx, |m, cx| m.set_error(join_err.to_string(), cx));
                    }
                }
            });
        })
        .detach();
    }

    fn prompt_open_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open project folder".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(dir) = paths.pop()
            {
                let _ = this.update(cx, |ws, cx| {
                    ws.open_project_at(HostPath(dir), cx);
                });
            }
        })
        .detach();
    }

    fn open_project_at(&mut self, path: HostPath, cx: &mut Context<Self>) {
        let kind = detect_project_kind(path.as_path());
        let saved_cfg = ConfigStore::from_dir(path.clone())
            .load_project(&path)
            .ok();
        let saved_profile = saved_cfg.as_ref().map(|c| c.active_profile);
        let saved_bazel_remote = saved_cfg
            .as_ref()
            .map(|c| c.bazel_remote_in_vm)
            .unwrap_or_else(|| {
                kind == ProjectKind::Bazel
                    && !self.env_caps.has_bazel
                    && cx.global::<AppState>().config.vm.is_some()
            });
        let profile = match kind {
            ProjectKind::Xtool | ProjectKind::Xcode | ProjectKind::Unknown => match saved_profile {
                Some(p @ (BuildProfile::Xtool | BuildProfile::AnathemaVm)) => p,
                _ => project_profile(kind),
            },
            ProjectKind::Theos => BuildProfile::Theos,
            ProjectKind::Bazel => BuildProfile::Bazel,
        };
        let proj_name = path
            .as_path()
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_lossy_string());

        cx.global_mut::<AppState>().record_recent_project(path.clone());
        if !self.restoring_session {
            let persist_proj = path.clone();
            cx.global_mut::<AppState>().update_session(|s| {
                s.last_open_project = Some(persist_proj);
                s.open_tabs.clear();
                s.active_tab = None;
                s.split_tab = None;
            });
        }
        self.active_project_kind = kind;
        self.active_profile = profile;
        self.bazel_remote_in_vm = saved_bazel_remote;
        self.open_project = Some(path.clone());
        self.documents.clear();
        self.active_doc = None;
        self.editor_view = None;
        self.split_doc = None;
        self.split_editor_view = None;
        self.bazel_targets = if kind == ProjectKind::Bazel {
            list_bazel_ios_targets(path.as_path())
        } else {
            Vec::new()
        };
        let theos_sideload = saved_cfg.as_ref().is_some_and(|c| c.theos_sideload);
        let theos_ipa_name = saved_cfg
            .as_ref()
            .and_then(|c| c.theos_target_ipa.as_deref())
            .and_then(|p| std::path::Path::new(p).file_name())
            .map(|s| s.to_string_lossy().into_owned());
        let bazel_target_label = saved_cfg
            .as_ref()
            .and_then(|c| c.bazel_target.clone())
            .map(|t| t.rsplit(':').next().unwrap_or(&t).to_owned());
        self.sync_tab_bar(cx);
        self.sidebar_tree.update(cx, |st, cx| st.set_root(Some(path.clone()), cx));
        self.refresh_git_status(cx);

        // Restart file watcher for the newly opened project.
        if let Some(prev) = self.watcher_cancel.take() {
            prev.cancel();
        }
        let watch_tok = cx.global::<AppState>().cancellations.app_token().child_token();
        let ui_tx = cx.global::<AppState>().ui_tx.clone();
        if let Err(err) = spawn_file_watcher(path.clone(), ui_tx.clone(), watch_tok.clone()) {
            tracing::warn!(%err, "failed to attach file watcher");
        }
        self.watcher_cancel = Some(watch_tok);

        // Restart sourcekit-lsp coordinator for the newly opened workspace.
        if let Some(prev_lsp) = self.lsp.take() {
            prev_lsp.shutdown();
        }
        self.lsp_diagnostics.clear();
        self.lsp_doc_servers.clear();
        self.sync_lsp_problems_panel(cx);
        let (build_env, cancels, lsp_binary, theos_path, lsp_enabled, lsp_overrides) = {
            let state = cx.global::<AppState>();
            (
                Arc::clone(&state.build_env),
                Arc::clone(&state.cancellations),
                state.config.sourcekit_lsp_binary.clone(),
                state.config.theos_path.clone(),
                state.config.lsp_enabled,
                state.config.lsp_overrides.clone(),
            )
        };
        let (_, lsp_cancel) = cancels.replace_slot(TaskSlot::LspServer);
        let tokio_handle = GlobalTokio::handle(cx);
        let _guard = tokio_handle.enter();
        self.lsp = Some(spawn_lsp_coordinator(LspCoordinatorConfig {
            workspace_root: path.clone(),
            env: build_env,
            legacy_sourcekit_binary: lsp_binary,
            theos_path,
            enabled: lsp_enabled,
            overrides: lsp_overrides,
            ui_tx,
            cancel: lsp_cancel,
        }));

        self.toolbar.update(cx, |tb, cx| {
            tb.active_project_name = Some(proj_name.clone());
            tb.active_project_kind = kind;
            tb.active_profile = profile;
            tb.bazel_remote_in_vm = saved_bazel_remote;
            tb.bazel_target_label = bazel_target_label;
            tb.theos_sideload = theos_sideload;
            tb.theos_target_ipa_name = theos_ipa_name;
            cx.notify();
        });
        self.status_bar.update(cx, |sb, cx| {
            sb.active_profile = profile;
            sb.in_project = true;
            sb.sidebar_visible = self.sidebar_visible;
            sb.bottom_panel_visible = self.bottom_panel_visible;
            cx.notify();
        });
        self.bottom_panel.update(cx, |bp, cx| {
            bp.build_console.update(cx, |console, cx| {
                console.push_system(
                    LogLevel::Info,
                    format!("Opened {proj_name} ({})", path.to_lossy_string()),
                    cx,
                );
            });
        });
        self.sync_build_log_watch_target(cx);
        if self.build_log_watch_active {
            self.start_build_log_watch(cx);
        }
        cx.notify();
    }

    fn close_project(&mut self, cx: &mut Context<Self>) {
        if let Some(prev) = self.watcher_cancel.take() {
            prev.cancel();
        }
        if let Some(prev_lsp) = self.lsp.take() {
            prev_lsp.shutdown();
        }
        cx.global::<AppState>()
            .cancellations
            .cancel_slot(&TaskSlot::LspServer);
        self.lsp_diagnostics.clear();
        self.lsp_doc_servers.clear();
        self.sync_lsp_problems_panel(cx);
        self.status_bar.update(cx, |sb, cx| {
            sb.lsp_status = LspStatus::Stopped;
            cx.notify();
        });
        self.open_project = None;
        cx.global_mut::<AppState>().update_session(|s| {
            s.last_open_project = None;
            s.open_tabs.clear();
            s.active_tab = None;
            s.split_tab = None;
        });
        self.active_project_kind = ProjectKind::Unknown;
        self.documents.clear();
        self.active_doc = None;
        self.editor_view = None;
        self.split_doc = None;
        self.split_editor_view = None;
        self.status_bar.update(cx, |sb, cx| {
            sb.cursor_pos = None;
            sb.active_language = None;
            sb.in_project = false;
            sb.problem_count = 0;
            cx.notify();
        });
        self.command_palette = None;
        self.sidebar_tree.update(cx, |st, cx| st.set_root(None, cx));
        self.sync_tab_bar(cx);
        self.toolbar.update(cx, |tb, cx| {
            tb.active_project_name = None;
            tb.active_project_kind = ProjectKind::Unknown;
            cx.notify();
        });
        self.sync_build_log_watch_target(cx);
        if self.build_log_watch_active {
            self.start_build_log_watch(cx);
        }
        cx.notify();
    }

    fn open_document(&mut self, path: HostPath, cx: &mut Context<Self>) {
        if let Some(existing) = self
            .documents
            .iter()
            .find(|d| d.read(cx).path == path)
            .map(|d| d.read(cx).id)
        {
            self.select_document(existing, cx);
            return;
        }
        let id = DocumentId(self.next_doc_id);
        self.next_doc_id += 1;
        match DocumentState::open(id, path.clone()) {
            Ok(mut doc) => {
                if let Some(existing_diags) = self.lsp_diagnostics.get(&path) {
                    doc.set_diagnostics(existing_diags.clone());
                }
                let lsp_open = if doc.supports_lsp() {
                    Some((
                        doc.path.clone(),
                        doc.language,
                        doc.lsp_language_id().to_owned(),
                        doc.version(),
                        doc.buffer.full_string(),
                        doc.logos_map.clone(),
                    ))
                } else {
                    None
                };
                let entity = cx.new(|_| doc);
                self.documents.push(entity);
                if let Some((p, language, lang, ver, text, logos_map)) = lsp_open
                    && let Some(ref lsp) = self.lsp
                {
                    lsp.send(LspCmd::DidOpen {
                        path: p,
                        language,
                        language_id: lang,
                        version: ver,
                        text,
                        logos_map,
                    });
                }
                self.select_document(id, cx);
            }
            Err(err) => {
                self.toast_host.update(cx, |host, cx| {
                    host.push(
                        ToastMessage {
                            id: 0,
                            kind: ToastKind::Error,
                            title: "Cannot open file".to_owned(),
                            detail: Some(err.to_string()),
                        },
                        cx,
                    );
                });
            }
        }
    }

    fn select_document(&mut self, id: DocumentId, cx: &mut Context<Self>) {
        let Some(doc_entity) = self
            .documents
            .iter()
            .find(|d| d.read(cx).id == id)
            .cloned()
        else {
            return;
        };
        self.active_doc = Some(id);
        let (line, col, lang) = {
            let d = doc_entity.read(cx);
            let (l, c) = d.cursor_line_col();
            (l, c, d.language.label())
        };
        self.status_bar.update(cx, |sb, cx| {
            sb.cursor_pos = Some((line, col));
            sb.active_language = Some(lang);
            cx.notify();
        });
        if let Some(ref ev) = self.editor_view {
            ev.update(cx, |view, cx| view.set_document(doc_entity, cx));
        } else {
            let view = cx.new(|cx| EditorView::new(doc_entity, cx));
            let sub = cx.subscribe(&view, |this, _, event: &EditorViewEvent, cx| match event {
                EditorViewEvent::DocumentChanged => this.sync_tab_bar(cx),
                EditorViewEvent::CursorMoved {
                    line,
                    col,
                    language,
                } => {
                    this.status_bar.update(cx, |sb, cx| {
                        sb.cursor_pos = Some((*line, *col));
                        sb.active_language = Some(*language);
                        cx.notify();
                    });
                }
                EditorViewEvent::DocumentEdited {
                    doc_id,
                    path,
                    version,
                    change,
                    full_text,
                    logos_map,
                } => this.schedule_lsp_did_change(
                    *doc_id,
                    path.clone(),
                    *version,
                    change.clone(),
                    full_text.clone(),
                    logos_map.clone(),
                    cx,
                ),
                EditorViewEvent::SaveRequested => this.save_active_document(cx),
                EditorViewEvent::CompletionRequested { path, position } => {
                    this.request_lsp_completion(path.clone(), *position, cx);
                }
                EditorViewEvent::HoverRequested { path, position } => {
                    this.request_lsp_hover(path.clone(), *position, cx);
                }
                EditorViewEvent::GotoDefinitionRequested { path, position } => {
                    this.request_lsp_goto_def(path.clone(), *position, cx);
                }
                EditorViewEvent::FormatRequested { path, tab_size } => {
                    this.request_lsp_format(path.clone(), *tab_size, cx);
                }
            });
            self._subscriptions.push(sub);
            self.editor_view = Some(view);
        }
        self.sync_active_lsp_indicator(cx);
        self.refresh_active_doc_git_diff(cx);
        self.sync_tab_bar(cx);
        cx.notify();
    }

    fn close_document(&mut self, id: DocumentId, cx: &mut Context<Self>) {
        let Some(pos) = self.documents.iter().position(|d| d.read(cx).id == id) else {
            return;
        };
        let removed = self.documents.remove(pos);
        let (closed_path, notify_lsp) = {
            let d = removed.read(cx);
            (d.path.clone(), d.supports_lsp())
        };
        if notify_lsp && let Some(ref lsp) = self.lsp {
            lsp.send(LspCmd::DidClose { path: closed_path });
        }
        if self.split_doc == Some(id) {
            self.split_doc = None;
            self.split_editor_view = None;
        }
        if self.active_doc == Some(id) {
            if let Some(next) = self.documents.get(pos.min(self.documents.len().saturating_sub(1)))
            {
                let next_id = next.read(cx).id;
                self.select_document(next_id, cx);
            } else {
                self.active_doc = None;
                self.editor_view = None;
                self.status_bar.update(cx, |sb, cx| {
                    sb.cursor_pos = None;
                    sb.active_language = None;
                    cx.notify();
                });
            }
        }
        self.sync_tab_bar(cx);
        cx.notify();
    }

    fn save_active_document(&mut self, cx: &mut Context<Self>) {
        let Some(active_id) = self.active_doc else {
            return;
        };
        let Some(doc) = self
            .documents
            .iter()
            .find(|d| d.read(cx).id == active_id)
            .cloned()
        else {
            return;
        };
        let (format_on_save, tab_size) = {
            let cfg = &cx.global::<AppState>().config;
            (cfg.format_on_save, u32::from(cfg.tab_size.max(2)))
        };
        let (path, supports_lsp) = {
            let d = doc.read(cx);
            (d.path.clone(), d.supports_lsp())
        };
        if format_on_save && supports_lsp && let Some(lsp) = self.lsp.clone() {
            let (reply_tx, reply_rx) = flume::bounded(1);
            lsp.send(LspCmd::Format {
                path,
                tab_size,
                reply: reply_tx,
            });
            cx.spawn(async move |this, cx| {
                let edits = {
                    let timer = cx.background_executor().timer(Duration::from_millis(1200));
                    futures_util::future::select(
                        Box::pin(reply_rx.recv_async()),
                        Box::pin(timer),
                    )
                    .await
                };
                let _ = this.update(cx, |ws, cx| {
                    if let futures_util::future::Either::Left((Ok(list), _)) = edits
                        && !list.is_empty()
                        && let Some(ref ev) = ws.editor_view
                    {
                        ev.update(cx, |v, cx| v.apply_lsp_edits(list, cx));
                    }
                    ws.commit_save_document(active_id, cx);
                });
            })
            .detach();
            return;
        }
        self.commit_save_document(active_id, cx);
    }

    fn commit_save_document(&mut self, doc_id: DocumentId, cx: &mut Context<Self>) {
        let Some(doc) = self
            .documents
            .iter()
            .find(|d| d.read(cx).id == doc_id)
            .cloned()
        else {
            return;
        };
        let result = doc.update(cx, |d, _| {
            let res = d.save();
            (d.title.clone(), d.path.clone(), d.supports_lsp(), res)
        });
        match result {
            (title, path, supports_lsp, Ok(())) => {
                if supports_lsp && let Some(ref lsp) = self.lsp {
                    lsp.send(LspCmd::DidSave { path });
                }
                self.refresh_git_status(cx);
                self.sync_tab_bar(cx);
                self.toast_host.update(cx, |host, cx| {
                    host.push(
                        ToastMessage {
                            id: 0,
                            kind: ToastKind::Success,
                            title: format!("Saved {title}"),
                            detail: None,
                        },
                        cx,
                    );
                });
            }
            (_, _, _, Err(err)) => {
                self.toast_host.update(cx, |host, cx| {
                    host.push(
                        ToastMessage {
                            id: 0,
                            kind: ToastKind::Error,
                            title: "Save failed".to_owned(),
                            detail: Some(err.to_string()),
                        },
                        cx,
                    );
                });
            }
        }
    }

    fn sync_tab_bar(&mut self, cx: &mut Context<Self>) {
        let tabs: Vec<TabItem> = self
            .documents
            .iter()
            .map(|d| {
                let doc = d.read(cx);
                TabItem {
                    doc_id: doc.id,
                    title: doc.title.clone(),
                    dirty: doc.is_dirty(),
                    tint_rgb: doc.language.file_tint(),
                }
            })
            .collect();
        let active = self.active_doc;
        if !self.restoring_session && self.open_project.is_some() {
            let tab_paths: Vec<HostPath> = self
                .documents
                .iter()
                .map(|d| d.read(cx).path.clone())
                .collect();
            let active_path = active.and_then(|id| {
                self.documents
                    .iter()
                    .find(|d| d.read(cx).id == id)
                    .map(|d| d.read(cx).path.clone())
            });
            let split_path = self.split_doc.and_then(|id| {
                self.documents
                    .iter()
                    .find(|d| d.read(cx).id == id)
                    .map(|d| d.read(cx).path.clone())
            });
            cx.global_mut::<AppState>().update_session(|s| {
                s.open_tabs = tab_paths;
                s.active_tab = active_path;
                s.split_tab = split_path;
            });
        }
        self.tab_bar.update(cx, |tb, cx| {
            tb.tabs = tabs;
            tb.active = active;
            cx.notify();
        });
    }

    fn toggle_command_palette(&mut self, cx: &mut Context<Self>) {
        if self.command_palette.take().is_some() {
            cx.notify();
            return;
        }
        let files = self
            .sidebar_tree
            .read(cx)
            .index
            .as_ref()
            .map(|idx| idx.collect_all_files(1000))
            .unwrap_or_default();
        self.open_palette_with_mode(PaletteMode::Files { files }, cx);
    }

    fn open_project_search_palette(&mut self, cx: &mut Context<Self>) {
        self.command_palette = None;
        self.open_palette_with_mode(PaletteMode::ProjectSearch, cx);
    }

    fn open_symbols_palette(&mut self, cx: &mut Context<Self>) {
        let Some(active_id) = self.active_doc else {
            return;
        };
        let Some(doc) = self.documents.iter().find(|d| d.read(cx).id == active_id) else {
            return;
        };
        let (path, lang, text) = {
            let d = doc.read(cx);
            (d.path.clone(), d.language, d.buffer.full_string())
        };
        let symbols = extract_symbols(&text, lang);
        self.command_palette = None;
        self.open_palette_with_mode(PaletteMode::Symbols { path, symbols }, cx);
    }

    fn open_palette_with_mode(&mut self, mode: PaletteMode, cx: &mut Context<Self>) {
        let root = self.open_project.clone();
        let palette = cx.new(|cx| CommandPaletteView::with_mode(root, mode, cx));
        let sub = cx.subscribe(&palette, |this, _, ev: &CommandPaletteEvent, cx| match ev {
            CommandPaletteEvent::Dismiss => {
                this.command_palette = None;
                cx.notify();
            }
            CommandPaletteEvent::OpenFile { path, line, column } => {
                this.command_palette = None;
                this.open_document(path.clone(), cx);
                if let Some(target_line) = line {
                    let pos = lsp_types::Position::new(
                        target_line.saturating_sub(1),
                        column.unwrap_or(1).saturating_sub(1),
                    );
                    if let Some(ref ev) = this.editor_view {
                        ev.update(cx, |view, cx| view.jump_to_lsp_position(pos, cx));
                    }
                }
            }
        });
        self._subscriptions.push(sub);
        self.command_palette = Some(palette);
        cx.notify();
    }

    fn open_log_location(
        &mut self,
        raw_path: &str,
        line: u32,
        column: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let candidate = std::path::PathBuf::from(raw_path);
        let full = if candidate.is_absolute() {
            candidate
        } else if let Some(ref root) = self.open_project {
            root.as_path().join(candidate)
        } else {
            return;
        };
        if !full.is_file() {
            return;
        }
        self.open_document(HostPath(full), cx);
        let pos = lsp_types::Position::new(
            line.saturating_sub(1),
            column.unwrap_or(1).saturating_sub(1),
        );
        if let Some(ref ev) = self.editor_view {
            ev.update(cx, |view, cx| view.jump_to_lsp_position(pos, cx));
        }
    }

    fn toggle_split_editor(&mut self, cx: &mut Context<Self>) {
        if self.split_editor_view.take().is_some() {
            self.split_doc = None;
            cx.global_mut::<AppState>()
                .update_session(|s| s.split_tab = None);
            cx.notify();
            return;
        }
        let Some(active_id) = self.active_doc else {
            return;
        };
        self.open_split_for_doc(active_id, cx);
        if !self.restoring_session {
            let split_path = self
                .documents
                .iter()
                .find(|d| d.read(cx).id == active_id)
                .map(|d| d.read(cx).path.clone());
            cx.global_mut::<AppState>()
                .update_session(|s| s.split_tab = split_path);
        }
    }

    fn open_split_for_doc(&mut self, doc_id: DocumentId, cx: &mut Context<Self>) {
        let Some(doc_entity) = self
            .documents
            .iter()
            .find(|d| d.read(cx).id == doc_id)
            .cloned()
        else {
            return;
        };
        let view = cx.new(|cx| EditorView::new(doc_entity, cx));
        let sub = cx.subscribe(&view, |this, _, event: &EditorViewEvent, cx| match event {
            EditorViewEvent::DocumentChanged => this.sync_tab_bar(cx),
            EditorViewEvent::SaveRequested => this.save_active_document(cx),
            EditorViewEvent::CompletionRequested { path, position } => {
                this.request_lsp_completion(path.clone(), *position, cx);
            }
            EditorViewEvent::HoverRequested { path, position } => {
                this.request_lsp_hover(path.clone(), *position, cx);
            }
            EditorViewEvent::GotoDefinitionRequested { path, position } => {
                this.request_lsp_goto_def(path.clone(), *position, cx);
            }
            EditorViewEvent::FormatRequested { path, tab_size } => {
                this.request_lsp_format(path.clone(), *tab_size, cx);
            }
            EditorViewEvent::DocumentEdited {
                doc_id,
                path,
                version,
                change,
                full_text,
                logos_map,
            } => this.schedule_lsp_did_change(
                *doc_id,
                path.clone(),
                *version,
                change.clone(),
                full_text.clone(),
                logos_map.clone(),
                cx,
            ),
            EditorViewEvent::CursorMoved { .. } => {}
        });
        self._subscriptions.push(sub);
        self.split_doc = Some(doc_id);
        self.split_editor_view = Some(view);
        cx.notify();
    }

    fn refresh_git_status(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.open_project.clone() else {
            return;
        };
        let (tx, rx) = flume::bounded(1);
        GlobalTokio::spawn_detached(cx, async move {
            let status = fetch_repo_status(root.as_path()).await;
            let _ = tx.try_send(status);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(repo) = rx.recv_async().await {
                let _ = this.update(cx, |ws, cx| {
                    let changed = repo.files.len();
                    ws.git_branch = repo.branch.clone();
                    ws.git_status = repo.files.clone();
                    ws.sidebar_tree.update(cx, |st, cx| {
                        st.set_git_status(repo.files, cx);
                    });
                    ws.status_bar.update(cx, |sb, cx| {
                        sb.git_branch = repo.branch;
                        sb.git_changed = changed;
                        cx.notify();
                    });
                    ws.refresh_active_doc_git_diff(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn refresh_active_doc_git_diff(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.open_project.clone() else {
            return;
        };
        let Some(active_id) = self.active_doc else {
            return;
        };
        let Some(doc) = self
            .documents
            .iter()
            .find(|d| d.read(cx).id == active_id)
            .cloned()
        else {
            return;
        };
        let path = doc.read(cx).path.clone();
        let (tx, rx) = flume::bounded(1);
        GlobalTokio::spawn_detached(cx, async move {
            let diff = fetch_file_line_diff(root.as_path(), path.as_path()).await;
            let _ = tx.try_send(diff);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(diff) = rx.recv_async().await {
                let _ = this.update(cx, |ws, cx| {
                    doc.update(cx, |d, _| {
                        d.git_diff = diff;
                    });
                    if let Some(ref ev) = ws.editor_view {
                        ev.update(cx, |_, cx| cx.notify());
                    }
                });
            }
        })
        .detach();
    }

    fn open_git_modal(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.open_project.clone() else {
            return;
        };
        if self.git_modal.take().is_some() {
            cx.notify();
            return;
        }
        let branch = self.git_branch.clone();
        let status = self.git_status.clone();
        let modal = cx.new(|cx| GitModalView::new(root, branch, status, cx));
        let sub = cx.subscribe(&modal, |this, _, ev: &GitModalEvent, cx| match ev {
            GitModalEvent::Close => {
                this.git_modal = None;
                cx.notify();
            }
            GitModalEvent::OpenFile(path) => {
                this.git_modal = None;
                this.open_document(path.clone(), cx);
            }
            GitModalEvent::RepoChanged => {
                this.refresh_git_status(cx);
            }
            GitModalEvent::Toast(toast) => {
                this.toast_host.update(cx, |h, cx| h.push(toast.clone(), cx));
            }
        });
        self._subscriptions.push(sub);
        self.git_modal = Some(modal);
        cx.notify();
    }

    fn toggle_wda_view(&mut self, cx: &mut Context<Self>) {
        if self.wda_view.take().is_some() {
            self.toolbar.update(cx, |tb, cx| {
                tb.wda_open = false;
                cx.notify();
            });
            cx.global_mut::<AppState>().update_session(|s| s.wda_panel_open = false);
            cx.notify();
            return;
        }
        let selected = self.device_picker.read(cx).selected_device().cloned();
        let dev_id = selected.as_ref().map(|d| d.udid.clone());
        let dev_name = selected
            .as_ref()
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "No device".to_owned());
        let view = cx.new(|cx| WdaView::new(dev_id, dev_name, cx));
        let sub = cx.subscribe(&view, |this, _, ev: &WdaViewEvent, cx| match ev {
            WdaViewEvent::Close => {
                this.wda_view = None;
                this.toolbar.update(cx, |tb, cx| {
                    tb.wda_open = false;
                    cx.notify();
                });
                cx.global_mut::<AppState>().update_session(|s| s.wda_panel_open = false);
                cx.notify();
            }
            WdaViewEvent::PickAndInstallIpa => {
                this.pick_and_install_ipa_on_device(cx);
            }
            WdaViewEvent::Toast(toast) => {
                this.toast_host.update(cx, |h, cx| h.push(toast.clone(), cx));
            }
        });
        self._subscriptions.push(sub);
        self.wda_view = Some(view);
        self.toolbar.update(cx, |tb, cx| {
            tb.wda_open = true;
            cx.notify();
        });
        cx.global_mut::<AppState>().update_session(|s| s.wda_panel_open = true);
        cx.notify();
    }

    fn pick_and_install_ipa_on_device(&mut self, cx: &mut Context<Self>) {
        let Some(dev) = self.device_picker.read(cx).selected_device().cloned() else {
            self.toast_host.update(cx, |h, cx| {
                h.push(
                    ToastMessage {
                        id: 0,
                        kind: ToastKind::Warning,
                        title: "Select an iPhone first".to_owned(),
                        detail: None,
                    },
                    cx,
                );
            });
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select .ipa to install".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |ws, cx| {
                let devices = Arc::clone(&cx.global::<AppState>().device_manager);
                let ui_tx = cx.global::<AppState>().ui_tx.clone();
                let cancel = tokio_util::sync::CancellationToken::new();
                let udid = dev.udid.clone();
                let ipa = HostPath(path);
                let name = ipa
                    .as_path()
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "app.ipa".to_owned());
                GlobalTokio::spawn_detached(cx, async move {
                    let (ptx, _prx) = flume::bounded(16);
                    let res = devices.install_ipa(&udid, &ipa, ptx, cancel).await;
                    let toast = match res {
                        Ok(()) => ToastMessage {
                            id: 0,
                            kind: ToastKind::Success,
                            title: format!("Installed {name}"),
                            detail: None,
                        },
                        Err(err) => ToastMessage {
                            id: 0,
                            kind: ToastKind::Error,
                            title: "IPA install failed".to_owned(),
                            detail: Some(err.to_string()),
                        },
                    };
                    let _ = ui_tx.try_send(UiEvent::Toast(toast));
                });
                let _ = ws;
            });
        })
        .detach();
    }

    fn set_theos_sideload(&mut self, sideload: bool, cx: &mut Context<Self>) {
        if let Some(ref root) = self.open_project {
            let store = ConfigStore::from_dir(root.clone());
            let mut cfg = store.load_project(root).unwrap_or_default();
            cfg.theos_sideload = sideload;
            let _ = store.save_project(root, &cfg);
        }
        self.toolbar.update(cx, |tb, cx| {
            tb.theos_sideload = sideload;
            cx.notify();
        });
    }

    fn pick_theos_target_ipa(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.open_project.clone() else {
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select target .ipa for dylib injection".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |ws, cx| {
                let store = ConfigStore::from_dir(root.clone());
                let mut cfg = store.load_project(&root).unwrap_or_default();
                let label = path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned());
                cfg.theos_sideload = true;
                cfg.theos_target_ipa = Some(path.to_string_lossy().into_owned());
                let _ = store.save_project(&root, &cfg);
                ws.toolbar.update(cx, |tb, cx| {
                    tb.theos_sideload = true;
                    tb.theos_target_ipa_name = label;
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn cycle_bazel_target(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.open_project.clone() else {
            return;
        };
        if self.bazel_targets.is_empty() {
            self.bazel_targets = list_bazel_ios_targets(root.as_path());
        }
        if self.bazel_targets.is_empty() {
            self.toast_host.update(cx, |h, cx| {
                h.push(
                    ToastMessage {
                        id: 0,
                        kind: ToastKind::Info,
                        title: "No ios_application targets detected".to_owned(),
                        detail: None,
                    },
                    cx,
                );
            });
            return;
        }
        let store = ConfigStore::from_dir(root.clone());
        let mut cfg = store.load_project(&root).unwrap_or_default();
        let next = match cfg.bazel_target.as_deref() {
            None => Some(self.bazel_targets[0].clone()),
            Some(cur) => {
                let pos = self.bazel_targets.iter().position(|t| t == cur);
                match pos {
                    Some(i) if i + 1 < self.bazel_targets.len() => {
                        Some(self.bazel_targets[i + 1].clone())
                    }
                    _ => None,
                }
            }
        };
        let label = next
            .as_deref()
            .map(|t| t.rsplit(':').next().unwrap_or(t).to_owned());
        cfg.bazel_target = next;
        let _ = store.save_project(&root, &cfg);
        self.toolbar.update(cx, |tb, cx| {
            tb.bazel_target_label = label;
            cx.notify();
        });
    }

    fn open_build_flags_modal(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.open_project.clone() else {
            return;
        };
        let initial = ConfigStore::from_dir(root.clone())
            .load_project(&root)
            .map(|c| c.extra_build_args.join(" "))
            .unwrap_or_default();
        let input = cx.new(|cx| {
            TextInput::new(
                "build-flags-input",
                initial,
                "--config=opt --define=FOO=1",
                cx,
            )
            .monospace()
        });
        let sub = cx.subscribe(&input, |this, _, ev: &TextInputEvent, cx| {
            if let TextInputEvent::Submitted(_) = ev {
                this.save_build_flags_modal(cx);
            }
        });
        self._subscriptions.push(sub);
        self.build_flags_input = Some(input);
        self.build_flags_modal_open = true;
        cx.notify();
    }

    fn save_build_flags_modal(&mut self, cx: &mut Context<Self>) {
        if let Some(ref root) = self.open_project
            && let Some(ref input) = self.build_flags_input
        {
            let raw = input.read(cx).value().to_owned();
            let args: Vec<String> = raw
                .split_whitespace()
                .map(str::to_owned)
                .collect();
            let store = ConfigStore::from_dir(root.clone());
            let mut cfg = store.load_project(root).unwrap_or_default();
            cfg.extra_build_args = args;
            let _ = store.save_project(root, &cfg);
            self.toast_host.update(cx, |h, cx| {
                h.push(
                    ToastMessage {
                        id: 0,
                        kind: ToastKind::Success,
                        title: "Saved build args".to_owned(),
                        detail: None,
                    },
                    cx,
                );
            });
        }
        self.build_flags_modal_open = false;
        self.build_flags_input = None;
        cx.notify();
    }

    fn start_ui_event_pump(&mut self, cx: &mut Context<Self>) {
        let Some(rx) = cx.global_mut::<AppState>().take_ui_rx() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv_async().await {
                let mut batch = Vec::with_capacity(64);
                batch.push(first);
                while batch.len() < 512 {
                    match rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }
                if this
                    .update(cx, |workspace, cx| workspace.apply_ui_events(batch, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn start_background_services(&mut self, cx: &mut Context<Self>) {
        let (build_env, device_mgr, cancels, ui_tx) = {
            let state = cx.global::<AppState>();
            (
                Arc::clone(&state.build_env),
                Arc::clone(&state.device_manager),
                Arc::clone(&state.cancellations),
                state.ui_tx.clone(),
            )
        };

        let probe_tx = ui_tx.clone();
        let probe_cancel = cancels.app_token();
        GlobalTokio::spawn_detached(cx, async move {
            match build_env.probe_capabilities(probe_cancel).await {
                Ok(caps) => {
                    let _ = probe_tx
                        .send_async(UiEvent::EnvCapabilitiesUpdated(caps))
                        .await;
                }
                Err(err) if !err.is_cancelled() => {
                    let _ = probe_tx
                        .send_async(UiEvent::Toast(ToastMessage {
                            id: 0,
                            kind: ToastKind::Warning,
                            title: "Environment probe failed".to_owned(),
                            detail: Some(err.to_string()),
                        }))
                        .await;
                }
                Err(_) => {}
            }
        });

        let (_, watch_cancel) = cancels.replace_slot(TaskSlot::DeviceWatch);
        let (dev_tx, dev_rx) = flume::bounded::<DeviceWatchEvent>(128);
        let watch_ui_tx = ui_tx;
        GlobalTokio::spawn_detached(cx, async move {
            while let Ok(ev) = dev_rx.recv_async().await {
                if watch_ui_tx.send_async(UiEvent::DeviceEvent(ev)).await.is_err() {
                    break;
                }
            }
        });
        GlobalTokio::spawn_detached(cx, async move {
            let _ = device_mgr.watch_devices(dev_tx, watch_cancel).await;
        });
        self.probe_vm_alive(cx);
    }

    fn probe_vm_alive(&mut self, cx: &mut Context<Self>) {
        let ssh_port = cx
            .global::<AppState>()
            .config
            .vm
            .as_ref()
            .map(|c| c.ssh_host_port);
        let task = GlobalTokio::spawn(cx, async move {
            tokio::task::spawn_blocking(move || {
                crate::vm::auto_setup::is_local_port_open(5900)
                    || ssh_port.is_some_and(crate::vm::auto_setup::is_local_port_open)
            })
            .await
            .unwrap_or(false)
        });
        cx.spawn(async move |this, cx| {
            if let Ok(alive) = task.await {
                let _ = this.update(cx, |ws, cx| {
                    if ws.vm_alive != alive {
                        ws.vm_alive = alive;
                        if !alive {
                            ws.vm_ssh_ok = None;
                        }
                        if let Some(ref panel) = ws.vm_panel {
                            let ssh_ok = ws.vm_ssh_ok;
                            panel.update(cx, |p, cx| {
                                p.vm_alive = alive;
                                if !alive {
                                    p.ssh_ok = ssh_ok;
                                }
                                cx.notify();
                            });
                        }
                        cx.notify();
                    }
                    if alive
                        && cx
                            .global::<AppState>()
                            .config
                            .vm
                            .as_ref()
                            .is_some_and(|v| v.xcode_installed && v.ssh_configured)
                    {
                        ws.check_xcode_license(false, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn apply_ui_events(&mut self, events: Vec<UiEvent>, cx: &mut Context<Self>) {
        for ev in events {
            match ev {
                UiEvent::EnvCapabilitiesUpdated(caps) => {
                    self.status_bar.update(cx, |sb, cx| {
                        sb.env_label = caps.os_label.clone();
                        sb.has_kvm = caps.has_kvm && caps.kvm_writable;
                        cx.notify();
                    });
                    self.welcome_view.update(cx, |wv, cx| {
                        wv.env_caps = caps.clone();
                        cx.notify();
                    });
                    self.env_caps = caps;
                    cx.notify();
                }
                UiEvent::DeviceEvent(dev_ev) => {
                    match dev_ev {
                        DeviceWatchEvent::Attached(info) | DeviceWatchEvent::Updated(info) => {
                            self.device_picker.update(cx, |dp, cx| {
                                dp.upsert_device(info);
                                cx.notify();
                            });
                        }
                        DeviceWatchEvent::Detached(udid) => {
                            if self.syslog_device.as_ref() == Some(&udid) {
                                self.stop_syslog(cx);
                            }
                            self.device_picker.update(cx, |dp, cx| {
                                dp.remove_device(&udid);
                                cx.notify();
                            });
                        }
                        DeviceWatchEvent::MuxUnavailable { reason } => {
                            self.device_picker.update(cx, |dp, cx| {
                                dp.mux_error = Some(reason.clone());
                                cx.notify();
                            });
                            self.status_bar.update(cx, |sb, cx| {
                                sb.mux_warning = Some(reason);
                                cx.notify();
                            });
                        }
                    }
                    self.sync_selected_device(cx);
                }
                UiEvent::SyslogBatch { entries, dropped } => {
                    self.bottom_panel.update(cx, |bp, cx| {
                        bp.syslog_console.update(cx, |console, cx| {
                            console.push_batch(entries, dropped, cx);
                        });
                    });
                }
                UiEvent::BuildLogBatch { entries, dropped } => {
                    let progress_status = self.bottom_panel.update(cx, |bp, cx| {
                        bp.build_console.update(cx, |console, cx| {
                            console.push_batch(entries, dropped, cx);
                            console.progress().map(|p| p.short_status())
                        })
                    });
                    if let Some(status) = progress_status {
                        self.set_build_status(Some(status), cx);
                    } else if self.build_log_watch_active {
                        self.set_build_status(Some("Watching log".to_owned()), cx);
                    }
                }
                UiEvent::VmLogBatch { entries, dropped } => {
                    self.bottom_panel.update(cx, |bp, cx| {
                        bp.vm_console.update(cx, |console, cx| {
                            console.push_batch(entries, dropped, cx);
                        });
                    });
                }
                UiEvent::VmStateChanged(st) => {
                    match &st {
                        VmLifecycleState::StartingQemu { .. }
                        | VmLifecycleState::WaitingForSsh { .. }
                        | VmLifecycleState::Running { .. } => {
                            self.vm_alive = true;
                        }
                        VmLifecycleState::Stopped | VmLifecycleState::Failed { .. } => {
                            self.vm_alive = false;
                            self.vm_ssh_ok = None;
                            self.disconnect_ssh_terminal(cx);
                        }
                        VmLifecycleState::ProbingKvm | VmLifecycleState::Stopping => {}
                    }
                    self.vm_state = st.clone();
                    if let Some(ref panel) = self.vm_panel {
                        let alive = self.vm_alive;
                        let ssh_ok = self.vm_ssh_ok;
                        panel.update(cx, |p, cx| {
                            p.state = st;
                            p.vm_alive = alive;
                            if !alive {
                                p.ssh_ok = ssh_ok;
                            }
                            cx.notify();
                        });
                    }
                    if let Some(ref sim) = self.simulator_view {
                        let alive = self.vm_alive;
                        sim.update(cx, |s, cx| s.set_vm_alive(alive, cx));
                    }
                    cx.notify();
                }
                UiEvent::BuildStateChanged(phase) => {
                    if let BuildPhase::Failed { ref message } = phase
                        && (message.contains("XCODE_LICENSE_REQUIRED")
                            || message.contains("Xcode license"))
                    {
                        self.open_xcode_license_in_ssh(cx);
                    }
                    let next_status = match &phase {
                        BuildPhase::Idle
                        | BuildPhase::Succeeded { .. }
                        | BuildPhase::Failed { .. }
                        | BuildPhase::Cancelled => None,
                        _ => Some(phase.label()),
                    };
                    self.set_build_status(next_status, cx);
                    self.bottom_panel.update(cx, |bp, cx| {
                        bp.build_console.update(cx, |console, cx| {
                            if matches!(
                                phase,
                                BuildPhase::Succeeded { .. }
                                    | BuildPhase::Failed { .. }
                                    | BuildPhase::Cancelled
                            ) {
                                console.clear_progress(cx);
                            }
                            console.push_system(LogLevel::Info, phase.label(), cx);
                        });
                    });
                }
                UiEvent::CompilerDiagnostic(diag) => {
                    self.bottom_panel.update(cx, |bp, cx| {
                        bp.diagnostics.update(cx, |d, cx| d.push(diag, cx));
                    });
                }
                UiEvent::LspStatusChanged(status) => {
                    self.status_bar.update(cx, |sb, cx| {
                        sb.lsp_status = status;
                        cx.notify();
                    });
                    self.sync_active_lsp_indicator(cx);
                }
                UiEvent::LspServerStatusChanged { server_id, status } => {
                    self.lsp_server_statuses.insert(server_id, status);
                    if let Some(ref sw) = self.settings_window {
                        let statuses = self.lsp_server_statuses.clone();
                        let _ = sw.update(cx, |m, _, cx| {
                            m.lsp_statuses = statuses;
                            cx.notify();
                        });
                    }
                    self.sync_active_lsp_indicator(cx);
                }
                UiEvent::LspDocumentServerChanged { path, server_id } => {
                    if let Some(id) = server_id {
                        self.lsp_doc_servers.insert(path, id);
                    } else {
                        self.lsp_doc_servers.remove(&path);
                    }
                    self.sync_active_lsp_indicator(cx);
                }
                UiEvent::LspServersProbed(list) => {
                    self.lsp_availability = list.clone();
                    if let Some(ref sw) = self.settings_window {
                        let _ = sw.update(cx, |m, _, cx| {
                            m.lsp_availability = list;
                            cx.notify();
                        });
                    }
                    self.sync_active_lsp_indicator(cx);
                }
                UiEvent::LspDiagnosticsUpdated { path, diagnostics } => {
                    if diagnostics.is_empty() {
                        self.lsp_diagnostics.remove(&path);
                    } else {
                        self.lsp_diagnostics.insert(path.clone(), diagnostics.clone());
                    }
                    if let Some(doc_entity) = self
                        .documents
                        .iter()
                        .find(|d| d.read(cx).path == path)
                        .cloned()
                    {
                        doc_entity.update(cx, |d, cx| {
                            d.set_diagnostics(diagnostics);
                            cx.notify();
                        });
                        if let Some(ref ev) = self.editor_view {
                            ev.update(cx, |_, cx| cx.notify());
                        }
                    }
                    self.sync_lsp_problems_panel(cx);
                }
                UiEvent::FileTreeChanged(_) => {
                    self.sidebar_tree.update(cx, |st, cx| st.refresh(cx));
                    self.refresh_git_status(cx);
                }
                UiEvent::Toast(toast) => {
                    self.toast_host.update(cx, |host, cx| host.push(toast, cx));
                }
            }
        }
    }

    fn sync_selected_device(&mut self, cx: &mut Context<Self>) {
        let (devices, selected, mux_error) = {
            let dp = self.device_picker.read(cx);
            (
                dp.devices.clone(),
                dp.selected_device().cloned(),
                dp.mux_error.clone(),
            )
        };
        self.status_bar.update(cx, |sb, cx| {
            if selected.is_some() {
                sb.mux_warning = None;
            }
            sb.selected_device = selected.clone();
            cx.notify();
        });
        if let Some(ref wda) = self.wda_view {
            let id = selected.as_ref().map(|d| d.udid.clone());
            let name = selected
                .as_ref()
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "No device".to_owned());
            wda.update(cx, |view, cx| view.set_device(id, name, cx));
        }
        self.welcome_view.update(cx, |wv, cx| {
            wv.devices = devices;
            wv.mux_error = mux_error;
            cx.notify();
        });
    }

    fn set_project_profile(&mut self, profile: BuildProfile, cx: &mut Context<Self>) {
        // Only Swift/Xcode apps can switch between xtool and Xcode (Anathema VM).
        let allowed = match self.active_project_kind {
            ProjectKind::Xtool | ProjectKind::Xcode | ProjectKind::Unknown => {
                matches!(profile, BuildProfile::Xtool | BuildProfile::AnathemaVm)
            }
            ProjectKind::Theos => profile == BuildProfile::Theos,
            ProjectKind::Bazel => profile == BuildProfile::Bazel,
        };
        if !allowed {
            return;
        }
        self.active_profile = profile;
        if let Some(ref root) = self.open_project {
            let store = ConfigStore::from_dir(root.clone());
            let mut cfg = store.load_project(root).unwrap_or_default();
            cfg.active_profile = profile;
            let _ = store.save_project(root, &cfg);
        }
        self.toolbar.update(cx, |tb, cx| {
            tb.active_profile = profile;
            cx.notify();
        });
        self.status_bar.update(cx, |sb, cx| {
            sb.active_profile = profile;
            sb.in_project = true;
            sb.sidebar_visible = self.sidebar_visible;
            sb.bottom_panel_visible = self.bottom_panel_visible;
            cx.notify();
        });
        cx.notify();
    }

    fn set_bazel_remote(&mut self, remote: bool, cx: &mut Context<Self>) {
        self.bazel_remote_in_vm = remote;
        if let Some(ref root) = self.open_project {
            let store = ConfigStore::from_dir(root.clone());
            let mut cfg = store.load_project(root).unwrap_or_default();
            cfg.active_profile = BuildProfile::Bazel;
            cfg.bazel_remote_in_vm = remote;
            let _ = store.save_project(root, &cfg);
        }
        self.toolbar.update(cx, |tb, cx| {
            tb.bazel_remote_in_vm = remote;
            cx.notify();
        });
        cx.notify();
    }

    fn cycle_profile(&mut self, cx: &mut Context<Self>) {
        if !matches!(
            self.active_project_kind,
            ProjectKind::Xtool | ProjectKind::Xcode | ProjectKind::Unknown
        ) {
            return;
        }
        let next = if self.active_profile == BuildProfile::Xtool {
            BuildProfile::AnathemaVm
        } else {
            BuildProfile::Xtool
        };
        self.set_project_profile(next, cx);
    }

    fn toggle_syslog(&mut self, cx: &mut Context<Self>) {
        if self.syslog_device.is_some() {
            self.stop_syslog(cx);
            return;
        }
        let Some(dev) = self.device_picker.read(cx).selected_device().cloned() else {
            self.toast_host.update(cx, |host, cx| {
                host.push(
                    ToastMessage {
                        id: 0,
                        kind: ToastKind::Warning,
                        title: "No device selected".to_owned(),
                        detail: Some("Connect an iPhone over USB or Wi-Fi".to_owned()),
                    },
                    cx,
                );
            });
            return;
        };
        self.start_syslog(dev.udid, cx);
    }

    fn start_syslog(&mut self, udid: DeviceId, cx: &mut Context<Self>) {
        let (device_mgr, cancels, ui_tx) = {
            let state = cx.global::<AppState>();
            (
                Arc::clone(&state.device_manager),
                Arc::clone(&state.cancellations),
                state.ui_tx.clone(),
            )
        };

        if let Some(prev) = self.syslog_device.replace(udid.clone()) {
            cancels.cancel_slot(&TaskSlot::Syslog(prev));
        }

        let (_, token) = cancels.replace_slot(TaskSlot::Syslog(udid.clone()));
        let (log_tx, log_rx) = flume::bounded::<LogEntry>(2048);
        self.welcome_syslog_open = true;
        self.bottom_panel_visible = true;
        self.bottom_panel.update(cx, |bp, cx| {
            bp.active_tab = BottomTab::Syslog;
            bp.syslog_console.update(cx, |c, cx| {
                c.push_batch(
                    vec![LogEntry {
                        seq: 0,
                        timestamp_ms: chrono::Utc::now().timestamp_millis(),
                        stream: LogStreamKind::Syslog,
                        level: LogLevel::Info,
                        process: Some("kyo-ide".to_owned()),
                        message: format!("Starting syslog stream for {}...", udid.as_str()),
                    }],
                    0,
                    cx,
                );
            });
            cx.notify();
        });

        let batch_cancel = token.clone();
        let batch_ui_tx = ui_tx.clone();
        GlobalTokio::spawn_detached(cx, async move {
            run_log_batcher(
                log_rx,
                batch_ui_tx,
                DEFAULT_BATCH_INTERVAL,
                batch_cancel,
                |entries, dropped| UiEvent::SyslogBatch { entries, dropped },
            )
            .await;
        });

        let stream_udid = udid.clone();
        GlobalTokio::spawn_detached(cx, async move {
            if let Err(err) = device_mgr
                .stream_syslog(&stream_udid, None, log_tx, token)
                .await
                && !err.is_cancelled()
            {
                let _ = ui_tx
                    .send_async(UiEvent::SyslogBatch {
                        entries: vec![LogEntry {
                            seq: 0,
                            timestamp_ms: chrono::Utc::now().timestamp_millis(),
                            stream: LogStreamKind::Syslog,
                            level: LogLevel::Error,
                            process: Some("syslog".to_owned()),
                            message: format!("Syslog failed: {err}"),
                        }],
                        dropped: 0,
                    })
                    .await;
                let _ = ui_tx
                    .send_async(UiEvent::Toast(ToastMessage {
                        id: 0,
                        kind: ToastKind::Error,
                        title: "Syslog stopped".to_owned(),
                        detail: Some(err.to_string()),
                    }))
                    .await;
            }
        });

        self.set_syslog_ui_active(true, cx);
    }

    fn stop_syslog(&mut self, cx: &mut Context<Self>) {
        if let Some(udid) = self.syslog_device.take() {
            cx.global::<AppState>()
                .cancellations
                .cancel_slot(&TaskSlot::Syslog(udid));
        }
        self.set_syslog_ui_active(false, cx);
    }

    fn set_syslog_ui_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.toolbar.update(cx, |tb, cx| {
            tb.syslog_active = active;
            cx.notify();
        });
        self.status_bar.update(cx, |sb, cx| {
            sb.syslog_active = active;
            cx.notify();
        });
    }

    fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        let (device_mgr, cancels, ui_tx) = {
            let state = cx.global::<AppState>();
            (
                Arc::clone(&state.device_manager),
                Arc::clone(&state.cancellations),
                state.ui_tx.clone(),
            )
        };
        let cancel = cancels.app_token();
        GlobalTokio::spawn_detached(cx, async move {
            match device_mgr.list_devices(cancel).await {
                Ok(devices) => {
                    for dev in devices {
                        let _ = ui_tx
                            .send_async(UiEvent::DeviceEvent(DeviceWatchEvent::Attached(dev)))
                            .await;
                    }
                }
                Err(err) if !err.is_cancelled() => {
                    let _ = ui_tx
                        .send_async(UiEvent::DeviceEvent(DeviceWatchEvent::MuxUnavailable {
                            reason: err.to_string(),
                        }))
                        .await;
                }
                Err(_) => {}
            }
        });
    }

    fn open_signing_modal(&mut self, cx: &mut Context<Self>) {
        let project_root = self.open_project.clone();
        let modal = cx.new(|cx| SigningModalView::new(project_root, cx));
        let sub = cx.subscribe(&modal, |this, _, ev: &SigningModalEvent, cx| match ev {
            SigningModalEvent::Close => {
                this.signing_modal = None;
                cx.notify();
            }
            SigningModalEvent::Updated => cx.notify(),
        });
        self._subscriptions.push(sub);
        self.signing_modal = Some(modal);
        cx.notify();
    }

    fn sync_status_bar_chrome(&mut self, cx: &mut Context<Self>) {
        let in_project = self.open_project.is_some();
        let sb_vis = self.sidebar_visible;
        let bp_vis = self.bottom_panel_visible;
        self.status_bar.update(cx, |sb, cx| {
            sb.in_project = in_project;
            sb.sidebar_visible = sb_vis;
            sb.bottom_panel_visible = bp_vis;
            cx.notify();
        });
    }

    fn set_build_status(&mut self, status: Option<String>, cx: &mut Context<Self>) {
        self.status_bar.update(cx, |sb, cx| {
            if sb.build_status != status {
                sb.build_status = status;
                cx.notify();
            }
        });
    }

    fn preferred_build_log_path(&self) -> Option<(HostPath, String)> {
        if let Some(global_log) = global_build_log_path() {
            return Some((global_log, "build-latest.log".to_owned()));
        }
        self.open_project
            .as_ref()
            .map(|root| (project_build_log_path(root), "build.log".to_owned()))
    }

    fn sync_build_log_watch_target(&mut self, cx: &mut Context<Self>) {
        let label = self.preferred_build_log_path().map(|(_, lbl)| lbl);
        self.bottom_panel.update(cx, |bp, cx| {
            bp.build_console.update(cx, |console, cx| {
                console.set_watch_target(label, cx);
            });
        });
    }

    fn start_build_log_watch(&mut self, cx: &mut Context<Self>) {
        let Some((path, label)) = self.preferred_build_log_path() else {
            return;
        };
        let ui_tx = cx.global::<AppState>().ui_tx.clone();
        let (_, cancel) = cx
            .global::<AppState>()
            .cancellations
            .replace_slot(TaskSlot::BuildLogWatch);
        self.build_log_watch_active = true;
        self.bottom_panel_visible = true;
        if self.open_project.is_none() {
            self.welcome_syslog_open = true;
        }
        self.bottom_panel.update(cx, |bp, cx| {
            bp.active_tab = BottomTab::BuildLog;
            bp.build_console.update(cx, |console, cx| {
                console.clear(cx);
                console.set_watch_target(Some(label.clone()), cx);
                console.set_watch_enabled(true, cx);
                console.push_system(
                    LogLevel::Info,
                    format!("Watching {}", path.to_lossy_string()),
                    cx,
                );
            });
            cx.notify();
        });
        self.set_build_status(Some(format!("Watching {label}")), cx);
        self.sync_status_bar_chrome(cx);
        GlobalTokio::spawn_detached(cx, async move {
            run_build_log_tailer(path, ui_tx, cancel).await;
        });
        cx.notify();
    }

    fn stop_build_log_watch(&mut self, cx: &mut Context<Self>) {
        cx.global::<AppState>()
            .cancellations
            .cancel_slot(&TaskSlot::BuildLogWatch);
        if self.build_log_watch_active {
            self.build_log_watch_active = false;
            self.bottom_panel.update(cx, |bp, cx| {
                bp.build_console.update(cx, |console, cx| {
                    console.set_watch_enabled(false, cx);
                });
            });
            self.set_build_status(None, cx);
            cx.notify();
        }
    }

    fn toggle_build_log_watch(&mut self, cx: &mut Context<Self>) {
        if self.build_log_watch_active {
            self.stop_build_log_watch(cx);
        } else {
            self.start_build_log_watch(cx);
        }
    }

    fn persist_layout_state(&self, win_state: Option<(f32, f32, bool)>, cx: &mut App) {
        let sb_vis = self.sidebar_visible;
        let sb_w = self.sidebar_width;
        let bp_vis = self.bottom_panel_visible;
        let bp_h = self.bottom_panel_height;
        let bp_tab = self.bottom_panel.read(cx).active_tab.id().to_owned();
        let rp_w = self.right_panel_width;
        let wda_open = self.wda_view.is_some();
        let resolved_win = win_state.or(self.last_window_bounds);
        cx.global_mut::<AppState>().update_session(|s| {
            s.sidebar_visible = sb_vis;
            s.sidebar_width = sb_w;
            s.bottom_panel_visible = bp_vis;
            s.bottom_panel_height = bp_h;
            s.bottom_panel_tab = bp_tab;
            s.right_panel_width = rp_w;
            s.wda_panel_open = wda_open;
            if let Some((w, h, maximized)) = resolved_win {
                if !maximized {
                    s.window_width = Some(w.clamp(800.0, 3840.0));
                    s.window_height = Some(h.clamp(560.0, 2160.0));
                }
                s.window_maximized = maximized;
            }
        });
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        let visible = self.sidebar_visible;
        self.toolbar.update(cx, |tb, cx| {
            tb.sidebar_visible = visible;
            cx.notify();
        });
        self.sync_status_bar_chrome(cx);
        self.persist_layout_state(None, cx);
        cx.notify();
    }

    fn open_settings_modal(&mut self, cx: &mut Context<Self>) {
        if let Some(existing) = self.settings_window {
            if existing.update(cx, |_, window, _| window.activate_window()).is_ok() {
                return;
            }
            self.settings_window = None;
        }

        let (events_tx, events_rx) = flume::unbounded::<SettingsModalEvent>();
        let lsp_avail = self.lsp_availability.clone();
        let lsp_statuses = self.lsp_server_statuses.clone();

        let bounds = Bounds::centered(None, size(px(900.0), px(620.0)), cx);
        let options = WindowOptions {
            window_background: WindowBackgroundAppearance::Opaque,
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Settings".into()),
                appears_transparent: true,
                traffic_light_position: None,
            }),
            app_id: Some("dev.kyoide.app.settings".into()),
            window_decorations: Some(WindowDecorations::Client),
            icon: crate::assets::load_window_icon(),
            ..Default::default()
        };

        let open_task = cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| SettingsModalView::new(lsp_avail, lsp_statuses, events_tx, cx));
            let handle = view.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
            view
        });

        cx.spawn(async move |this, cx| {
            let handle = match open_task.await {
                Ok(h) => h,
                Err(err) => {
                    tracing::error!(%err, "failed to open Settings window");
                    return;
                }
            };
            let _ = this.update(cx, |ws, _| {
                ws.settings_window = Some(handle);
            });
            while let Ok(ev) = events_rx.recv_async().await {
                let mut closed = false;
                let res = this.update(cx, |ws, cx| match ev {
                    SettingsModalEvent::Close => {
                        ws.settings_window = None;
                        closed = true;
                        cx.notify();
                    }
                    SettingsModalEvent::ThemeChanged => {
                        cx.refresh_windows();
                        cx.notify();
                    }
                    SettingsModalEvent::LspConfigChanged => {
                        let (enabled, overrides) = {
                            let cfg = &cx.global::<AppState>().config;
                            (cfg.lsp_enabled, cfg.lsp_overrides.clone())
                        };
                        if let Some(ref lsp) = ws.lsp {
                            lsp.send(LspCmd::ReloadConfig { enabled, overrides });
                        }
                        ws.sync_active_lsp_indicator(cx);
                        cx.refresh_windows();
                        cx.notify();
                    }
                    SettingsModalEvent::OpenConfigFile => {
                        let cfg_path = {
                            let state = cx.global::<AppState>();
                            state.persist_config();
                            state.config_store.as_ref().map(|s| s.config_file().clone())
                        };
                        if let Some(path) = cfg_path {
                            if ws.open_project.is_some() {
                                ws.open_document(path, cx);
                            } else {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    path.to_lossy_string(),
                                ));
                                ws.toast_host.update(cx, |h, cx| {
                                    h.push(
                                        ToastMessage {
                                            id: 0,
                                            kind: ToastKind::Info,
                                            title: "Config path copied".to_owned(),
                                            detail: Some(path.to_lossy_string()),
                                        },
                                        cx,
                                    );
                                });
                            }
                        }
                    }
                    SettingsModalEvent::CopyInstallCmd(cmd) => {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(cmd.clone()));
                        ws.toast_host.update(cx, |h, cx| {
                            h.push(
                                ToastMessage {
                                    id: 0,
                                    kind: ToastKind::Success,
                                    title: "Install command copied".to_owned(),
                                    detail: Some(cmd),
                                },
                                cx,
                            );
                        });
                    }
                    SettingsModalEvent::VmAutoSetup => ws.auto_setup_vm(cx),
                    SettingsModalEvent::VmPickFirmware => ws.pick_vm_file(false, cx),
                    SettingsModalEvent::VmPickDiskImage => ws.pick_vm_file(true, cx),
                    SettingsModalEvent::VmBootInstaller => {
                        if let Some(sw) = ws.settings_window.take() {
                            let _ = sw.update(cx, |_, win, _| win.remove_window());
                        }
                        closed = true;
                        ws.boot_anathema_qemu(true, cx);
                    }
                    SettingsModalEvent::VmOpenWslWizard => {
                        if let Some(sw) = ws.settings_window.take() {
                            let _ = sw.update(cx, |_, win, _| win.remove_window());
                        }
                        closed = true;
                        ws.open_wsl_wizard(cx);
                    }
                    SettingsModalEvent::CopyMcpConfig => {
                        let exe = std::env::current_exe()
                            .unwrap_or_else(|_| std::path::PathBuf::from("kyo-ide"));
                        let snippet = crate::mcp::build_mcp_config_json(&exe);
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(snippet));
                        ws.toast_host.update(cx, |h, cx| {
                            h.push(
                                ToastMessage {
                                    id: 0,
                                    kind: ToastKind::Success,
                                    title: "MCP config copied".to_owned(),
                                    detail: Some(format!("{} --mcp", exe.to_string_lossy())),
                                },
                                cx,
                            );
                        });
                    }
                });
                if closed || res.is_err() {
                    break;
                }
            }
            let _ = this.update(cx, |ws, _| {
                ws.settings_window = None;
            });
        })
        .detach();
    }

    fn open_vm_panel(&mut self, cx: &mut Context<Self>) {
        let has_kvm = self.env_caps.has_kvm && self.env_caps.kvm_writable;
        let state = self.vm_state.clone();
        let vm_alive = self.vm_alive;
        let vm_ssh_ok = self.vm_ssh_ok;
        let vm_busy = self.vm_busy;
        let vm_notice = self.vm_notice.clone();
        let vm_bazel_version = self.vm_bazel_version.clone();
        let license_pending = self.xcode_license_pending;
        let sdks_catalog = self.vm_sdks_catalog.clone();
        let sdks_loading = self.vm_sdks_loading;
        let sdks_error = self.vm_sdks_error.clone();
        let sdks_installing = self.vm_sdks_installing.clone();
        let detected = self.xcode_xip_path.clone().or_else(|| {
            let dirs = crate::vm::xcode_setup::default_download_dirs();
            crate::vm::xcode_setup::find_downloaded_xcode_xip(&dirs)
        });
        if let Some(ref p) = detected {
            self.xcode_xip_path = Some(p.clone());
        }
        let detected_name = detected.as_ref().and_then(|p| {
            p.as_path()
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
        });
        let panel = cx.new(|_| {
            let mut v = VmPanelView::new(state, has_kvm, vm_alive);
            v.ssh_ok = vm_ssh_ok;
            v.busy = vm_busy;
            v.notice = vm_notice;
            v.license_pending = license_pending;
            v.detected_xip = detected_name;
            v.bazel_version = vm_bazel_version;
            v.sdks_catalog = sdks_catalog;
            v.sdks_loading = sdks_loading;
            v.sdks_error = sdks_error;
            v.sdks_installing = sdks_installing;
            v
        });
        let sub = cx.subscribe(&panel, |this, _, ev: &VmPanelEvent, cx| match ev {
            VmPanelEvent::Close => {
                this.vm_panel = None;
                cx.notify();
            }
            VmPanelEvent::DownloadAnathema => this.download_anathema(cx),
            VmPanelEvent::AutoSetup => this.auto_setup_vm(cx),
            VmPanelEvent::BootVnc => this.boot_anathema_qemu(false, cx),
            VmPanelEvent::OpenScreen => {
                this.vm_panel = None;
                this.open_vnc_view(cx);
            }
            VmPanelEvent::OpenSimulator => {
                this.vm_panel = None;
                this.open_simulator_view(cx);
            }
            VmPanelEvent::OpenSsh => {
                this.vm_panel = None;
                this.open_anathema_ssh_tab(cx);
            }
            VmPanelEvent::ConfirmMacosInstalled => this.confirm_macos_installed(cx),
            VmPanelEvent::CopySshCommand => this.copy_guest_ssh_command(cx),
            VmPanelEvent::CheckSsh => this.check_vm_ssh(cx),
            VmPanelEvent::PickXcodeXip => this.pick_xcode_xip(cx),
            VmPanelEvent::InstallXcode => this.install_xcode_into_vm(cx),
            VmPanelEvent::OpenSdks => {
                if this.vm_alive && !this.vm_sdks_loading {
                    this.probe_vm_xcode_sdks(cx);
                }
            }
            VmPanelEvent::RefreshSdks => this.probe_vm_xcode_sdks(cx),
            VmPanelEvent::InstallSdks(ids) => this.install_xcode_components(ids.clone(), cx),
            VmPanelEvent::CopyBazelCommand => this.copy_guest_bazel_command(cx),
            VmPanelEvent::InstallBazel => this.install_bazel_into_vm(cx),
            VmPanelEvent::CreateDiskImage => this.create_vm_disk_image(cx),
            VmPanelEvent::SetCores(c) => this.update_vm_hardware(Some(*c), None, None, cx),
            VmPanelEvent::SetMemoryGb(gb) => this.update_vm_hardware(None, Some(*gb), None, cx),
            VmPanelEvent::SetDiskSizeGb(gb) => this.update_vm_hardware(None, None, Some(*gb), cx),
            VmPanelEvent::StartVm => this.start_vm(cx),
            VmPanelEvent::StopVm => this.stop_vm(cx),
            VmPanelEvent::ProbeKvm => this.probe_vm_kvm(cx),
        });
        self._subscriptions.push(sub);
        self.vm_panel = Some(panel);
        self.probe_vm_alive(cx);
        if vm_alive
            && self.vm_bazel_version.is_none()
            && cx
                .global::<AppState>()
                .config
                .vm
                .as_ref()
                .is_some_and(|c| c.ssh_configured)
        {
            self.check_vm_bazel(cx);
        }
        cx.notify();
    }

    fn set_vm_notice(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        let text = msg.into();
        self.vm_notice = Some(text.clone());
        if let Some(ref panel) = self.vm_panel {
            panel.update(cx, |p, cx| {
                p.notice = Some(text);
                cx.notify();
            });
        }
    }

    fn set_vm_busy_notice(&mut self, busy: bool, msg: impl Into<String>, cx: &mut Context<Self>) {
        let text = msg.into();
        self.vm_busy = busy;
        self.vm_notice = Some(text.clone());
        if let Some(ref panel) = self.vm_panel {
            panel.update(cx, |p, cx| {
                p.busy = busy;
                p.notice = Some(text);
                cx.notify();
            });
        }
    }

    fn download_anathema(&mut self, cx: &mut Context<Self>) {
        self.set_vm_busy_notice(true, "Starting Anathema download...", cx);
        let (cfg_dir, existing, cancels) = {
            let s = cx.global::<AppState>();
            (
                s.config_dir(),
                s.config.vm.clone(),
                Arc::clone(&s.cancellations),
            )
        };
        let vm_dir = crate::vm::auto_setup::vm_storage_dir(&cfg_dir);
        let (_, cancel) = cancels.replace_slot(TaskSlot::VmLifecycle);
        let (prog_tx, prog_rx) = flume::bounded::<String>(64);

        cx.spawn(async move |this, cx| {
            while let Ok(msg) = prog_rx.recv_async().await {
                let alive = this.update(cx, |ws, cx| {
                    ws.set_vm_notice(msg, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        let task = GlobalTokio::spawn(cx, async move {
            let installer_path = crate::vm::anathema_download::download_anathema_installer(
                &vm_dir, prog_tx, cancel,
            )
            .await?;
            let mut report = tokio::task::spawn_blocking(move || {
                crate::vm::auto_setup::run_auto_setup(&cfg_dir, existing.as_ref())
            })
            .await
            .map_err(|e| crate::error::KyoError::Vm {
                code: "VM_SETUP_JOIN",
                message: e.to_string(),
            })??;
            report.config.installer_image_path = Some(installer_path.to_lossy_string());
            if report.config.disk_image_path.is_empty() {
                let sz = report.config.disk_size_gb;
                let disk_dir = vm_dir.clone();
                if let Ok(Ok(disk_path)) = tokio::task::spawn_blocking(move || {
                    crate::vm::auto_setup::create_qcow2_image(&disk_dir, sz)
                })
                .await
                {
                    report.config.disk_image_path = disk_path.to_lossy_string();
                }
            }
            Ok::<_, crate::error::KyoError>(report)
        });

        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |ws, cx| match res {
                Ok(Ok(report)) => {
                    let msg = "Anathema installer downloaded, SHA-256 verified, OVMF + SSH key + sparse disk ready. Open Settings -> Anathema VM maintenance -> Boot installer.".to_owned();
                    cx.global_mut::<AppState>().set_vm_config(report.config);
                    if let Some(ref sw) = ws.settings_window {
                        let _ = sw.update(cx, |_, _, cx| cx.notify());
                    }
                    ws.set_vm_busy_notice(false, msg.clone(), cx);
                    ws.toast_host.update(cx, |h, cx| {
                        h.push(
                            ToastMessage {
                                id: 0,
                                kind: ToastKind::Success,
                                title: "Anathema ready".to_owned(),
                                detail: Some(msg),
                            },
                            cx,
                        );
                    });
                    cx.notify();
                }
                Ok(Err(err)) => {
                    ws.set_vm_busy_notice(false, err.to_string(), cx);
                }
                Err(err) => {
                    ws.set_vm_busy_notice(false, err.to_string(), cx);
                }
            });
        })
        .detach();
    }

    fn boot_anathema_qemu(&mut self, with_installer: bool, cx: &mut Context<Self>) {
        let (env, cfg_opt, cfg_dir, cancels, ui_tx) = {
            let s = cx.global::<AppState>();
            (
                Arc::clone(&s.build_env),
                s.config.vm.clone(),
                s.config_dir(),
                Arc::clone(&s.cancellations),
                s.ui_tx.clone(),
            )
        };
        let Some(cfg) = cfg_opt else {
            return;
        };
        let known_hosts = cfg_dir.join("known_hosts").0;
        let ctrl = crate::vm::qemu_controller::QemuAnathemaController::new(
            cfg,
            Arc::clone(&env),
            known_hosts,
        );
        let spec = if with_installer {
            match ctrl.build_installer_qemu_spec("127.0.0.1") {
                Ok(s) => s,
                Err(err) => {
                    self.set_vm_notice(err.to_string(), cx);
                    return;
                }
            }
        } else {
            ctrl.build_vnc_boot_spec("127.0.0.1")
        };
        let label = if with_installer {
            "anathema-installer"
        } else {
            "anathema"
        };
        let notice = if with_installer {
            "Installer booted (q35 + AHCI) — connect VNC to 127.0.0.1:5900 or watch VM console."
        } else {
            "macOS 27 VM booted (q35 + AHCI) — connect VNC to 127.0.0.1:5900 or watch VM console."
        };
        let (_, token) = cancels.replace_slot(TaskSlot::VmLifecycle);
        let (log_tx, log_rx) = flume::bounded::<LogEntry>(2048);
        let batch_ui_tx = ui_tx.clone();
        let batch_cancel = token.clone();
        GlobalTokio::spawn_detached(cx, async move {
            run_log_batcher(
                log_rx,
                batch_ui_tx,
                DEFAULT_BATCH_INTERVAL,
                batch_cancel,
                |entries, dropped| UiEvent::VmLogBatch { entries, dropped },
            )
            .await;
        });

        self.bottom_panel_visible = true;
        self.bottom_panel.update(cx, |bp, cx| {
            bp.active_tab = BottomTab::VmConsole;
            cx.notify();
        });
        self.set_vm_notice(notice, cx);

        self.vm_alive = true;
        self.vm_ssh_ok = None;
        self.vm_panel = None;
        self.open_vnc_view(cx);

        GlobalTokio::spawn_detached(cx, async move {
            match env.spawn_streaming(spec, token).await {
                Ok(mut proc) => {
                    let mut seq = 1u64;
                    while let Some(line) = proc.output_rx.recv().await {
                        let (level, msg) = match line {
                            crate::platform::environment::OutputLine::Stdout(s) => {
                                (LogLevel::Info, s)
                            }
                            crate::platform::environment::OutputLine::Stderr(s) => {
                                (LogLevel::Warn, s)
                            }
                        };
                        let _ = log_tx.try_send(LogEntry {
                            seq,
                            timestamp_ms: chrono::Utc::now().timestamp_millis(),
                            stream: crate::types::LogStreamKind::VmSerial,
                            level,
                            process: Some(label.to_owned()),
                            message: msg,
                        });
                        seq += 1;
                    }
                    let still_up = tokio::task::spawn_blocking(|| {
                        crate::vm::auto_setup::is_local_port_open(5900)
                    })
                    .await
                    .unwrap_or(false);
                    if !still_up {
                        let _ = ui_tx
                            .send_async(UiEvent::VmStateChanged(VmLifecycleState::Stopped))
                            .await;
                    }
                }
                Err(err) if !err.is_cancelled() => {
                    let _ = ui_tx
                        .send_async(UiEvent::VmStateChanged(VmLifecycleState::Stopped))
                        .await;
                    let _ = ui_tx
                        .send_async(UiEvent::Toast(ToastMessage {
                            id: 0,
                            kind: ToastKind::Error,
                            title: if with_installer {
                                "Installer boot failed"
                            } else {
                                "VM boot failed"
                            }
                            .to_owned(),
                            detail: Some(err.to_string()),
                        }))
                        .await;
                }
                Err(_) => {}
            }
        });
    }

    fn confirm_macos_installed(&mut self, cx: &mut Context<Self>) {
        let mut cfg = cx
            .global::<AppState>()
            .config
            .vm
            .clone()
            .unwrap_or_default();
        cfg.macos_installed = true;
        cx.global_mut::<AppState>().set_vm_config(cfg);
        self.copy_guest_ssh_command(cx);
        self.set_vm_notice(
            "macOS confirmed. SSH command copied — open Terminal in macOS, click Paste in the screen header, press Enter, then click Check SSH.",
            cx,
        );
    }

    fn copy_guest_ssh_command(&mut self, cx: &mut Context<Self>) {
        let cfg_dir = cx.global::<AppState>().config_dir();
        let pub_path = crate::vm::auto_setup::vm_storage_dir(&cfg_dir).join("id_ed25519.pub");
        let pubkey = match std::fs::read_to_string(pub_path.as_path()) {
            Ok(s) => s,
            Err(_) => {
                self.set_vm_notice(
                    "Run Settings -> Auto setup first to generate id_ed25519.pub.",
                    cx,
                );
                return;
            }
        };
        let cmd = crate::vm::xcode_setup::build_guest_ssh_bootstrap_command(&pubkey);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(cmd));
        let detail = "Open Terminal in macOS, click Paste in the screen header, press Enter, then click Check SSH.";
        self.set_vm_notice(format!("SSH command copied. {detail}"), cx);
        self.toast_host.update(cx, |h, cx| {
            h.push(
                ToastMessage {
                    id: 0,
                    kind: ToastKind::Success,
                    title: "SSH command copied".to_owned(),
                    detail: Some(detail.to_owned()),
                },
                cx,
            );
        });
    }

    fn check_vm_ssh(&mut self, cx: &mut Context<Self>) {
        let (cfg_opt, cfg_dir) = {
            let s = cx.global::<AppState>();
            (s.config.vm.clone(), s.config_dir())
        };
        let Some(cfg) = cfg_opt else {
            return;
        };
        self.set_vm_notice(
            format!(
                "Checking SSH on {}@127.0.0.1:{}...",
                cfg.ssh_user, cfg.ssh_host_port
            ),
            cx,
        );
        let known_hosts = cfg_dir.join("known_hosts").0;
        let user = cfg.ssh_user.clone();
        let port = cfg.ssh_host_port;
        let key_path = cfg.ssh_key_host_path;
        let task = GlobalTokio::spawn(cx, async move {
            let ssh = crate::vm::ssh_client::SshBuildClient::new(
                "127.0.0.1",
                port,
                user.clone(),
                key_path,
                known_hosts,
            );
            let res = tokio::time::timeout(Duration::from_secs(5), ssh.probe_connect()).await;
            ssh.disconnect().await;
            match res {
                Ok(Ok(())) => Ok(format!("{user}@127.0.0.1:{port}")),
                Ok(Err(err)) => Err(err.to_string()),
                Err(_) => Err(format!("Timed out connecting to 127.0.0.1:{port}")),
            }
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |ws, cx| match res {
                Ok(Ok(ep)) => {
                    ws.vm_ssh_ok = Some(true);
                    let mut cfg = cx
                        .global::<AppState>()
                        .config
                        .vm
                        .clone()
                        .unwrap_or_default();
                    if !cfg.ssh_configured || crate::vm::auto_setup::normalize_guest_workspace_root(&mut cfg) {
                        cfg.ssh_configured = true;
                        cx.global_mut::<AppState>().set_vm_config(cfg.clone());
                    }
                    ws.set_vm_notice(format!("SSH connected to {ep}. Ready."), cx);
                    if let Some(ref panel) = ws.vm_panel {
                        panel.update(cx, |p, cx| {
                            p.ssh_ok = Some(true);
                            cx.notify();
                        });
                    }
                    if cfg.xcode_installed {
                        ws.check_xcode_license(true, cx);
                    }
                    ws.check_vm_bazel(cx);
                    ws.toast_host.update(cx, |h, cx| {
                        h.push(
                            ToastMessage {
                                id: 0,
                                kind: ToastKind::Success,
                                title: "SSH connected".to_owned(),
                                detail: Some(ep),
                            },
                            cx,
                        );
                    });
                }
                Ok(Err(err)) => {
                    ws.vm_ssh_ok = Some(false);
                    let hint = if err.contains("Unknown server key") {
                        format!(
                            "{err} — remove ~/.config/kyoide/known_hosts and click Check SSH."
                        )
                    } else {
                        format!("{err} — copy SSH cmd, paste into macOS Terminal, press Enter.")
                    };
                    ws.set_vm_notice(hint, cx);
                    if let Some(ref panel) = ws.vm_panel {
                        panel.update(cx, |p, cx| {
                            p.ssh_ok = Some(false);
                            cx.notify();
                        });
                    }
                }
                Err(err) => {
                    ws.vm_ssh_ok = Some(false);
                    ws.set_vm_notice(err.to_string(), cx);
                    if let Some(ref panel) = ws.vm_panel {
                        panel.update(cx, |p, cx| {
                            p.ssh_ok = Some(false);
                            cx.notify();
                        });
                    }
                }
            });
        })
        .detach();
    }

    fn pick_xcode_xip(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select Xcode_*.xip".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(chosen) = paths.pop()
            {
                let _ = this.update(cx, |ws, cx| {
                    let name = chosen
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| chosen.to_string_lossy().into_owned());
                    ws.xcode_xip_path = Some(HostPath(chosen));
                    ws.set_vm_notice(format!("Selected {name}. Click Install Xcode."), cx);
                    if let Some(ref panel) = ws.vm_panel {
                        panel.update(cx, |p, cx| {
                            p.detected_xip = Some(name.clone());
                            cx.notify();
                        });
                    }
                });
            }
        })
        .detach();
    }

    fn install_xcode_into_vm(&mut self, cx: &mut Context<Self>) {
        let Some(xip_path) = self.xcode_xip_path.clone() else {
            return;
        };
        let (cfg_opt, cfg_dir, cancels, ui_tx) = {
            let s = cx.global::<AppState>();
            (
                s.config.vm.clone(),
                s.config_dir(),
                Arc::clone(&s.cancellations),
                s.ui_tx.clone(),
            )
        };
        let Some(cfg) = cfg_opt else {
            return;
        };
        self.set_vm_busy_notice(true, "Starting Xcode upload & installation...", cx);
        self.bottom_panel_visible = true;
        self.bottom_panel.update(cx, |bp, cx| {
            bp.active_tab = BottomTab::VmConsole;
            cx.notify();
        });

        let (_, cancel) = cancels.replace_slot(TaskSlot::VmLifecycle);
        let (prog_tx, prog_rx) = flume::bounded::<String>(64);
        let (log_tx, log_rx) = flume::bounded::<LogEntry>(2048);

        let batch_ui_tx = ui_tx.clone();
        let batch_cancel = cancel.clone();
        GlobalTokio::spawn_detached(cx, async move {
            run_log_batcher(
                log_rx,
                batch_ui_tx,
                DEFAULT_BATCH_INTERVAL,
                batch_cancel,
                |entries, dropped| UiEvent::VmLogBatch { entries, dropped },
            )
            .await;
        });

        cx.spawn(async move |this, cx| {
            while let Ok(msg) = prog_rx.recv_async().await {
                let alive = this.update(cx, |ws, cx| {
                    ws.set_vm_notice(msg, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        let known_hosts = cfg_dir.join("known_hosts").0;
        let ssh_user = cfg.ssh_user.clone();
        let task = GlobalTokio::spawn(cx, async move {
            let ssh = crate::vm::ssh_client::SshBuildClient::new(
                "127.0.0.1",
                cfg.ssh_host_port,
                ssh_user.clone(),
                cfg.ssh_key_host_path,
                known_hosts,
            );
            crate::vm::xcode_setup::install_xcode_xip_in_vm(
                &ssh,
                &xip_path,
                &ssh_user,
                prog_tx,
                log_tx,
                cancel,
            )
            .await
        });

        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |ws, cx| match res {
                Ok(Ok(version)) => {
                    let mut cfg = cx
                        .global::<AppState>()
                        .config
                        .vm
                        .clone()
                        .unwrap_or_default();
                    cfg.ssh_configured = true;
                    cfg.xcode_installed = true;
                    cx.global_mut::<AppState>().set_vm_config(cfg);
                    ws.set_vm_busy_notice(
                        false,
                        format!("{version} installed in /Applications/Xcode.app."),
                        cx,
                    );
                    ws.toast_host.update(cx, |h, cx| {
                        h.push(
                            ToastMessage {
                                id: 0,
                                kind: ToastKind::Success,
                                title: "Xcode installed".to_owned(),
                                detail: Some(version),
                            },
                            cx,
                        );
                    });
                    ws.check_xcode_license(true, cx);
                }
                Ok(Err(err)) => {
                    ws.set_vm_busy_notice(false, err.to_string(), cx);
                }
                Err(err) => {
                    ws.set_vm_busy_notice(false, err.to_string(), cx);
                }
            });
        })
        .detach();
    }

    fn probe_vm_xcode_sdks(&mut self, cx: &mut Context<Self>) {
        let (cfg_opt, cfg_dir, cancel) = {
            let s = cx.global::<AppState>();
            (
                s.config.vm.clone(),
                s.config_dir(),
                s.cancellations.app_token().child_token(),
            )
        };
        let Some(cfg) = cfg_opt else {
            return;
        };
        if !self.vm_alive || (!cfg.ssh_configured && self.vm_ssh_ok != Some(true)) {
            let msg = "Start the VM and verify SSH to inspect Xcode SDKs.".to_owned();
            self.vm_sdks_error = Some(msg.clone());
            self.vm_sdks_loading = false;
            if let Some(ref panel) = self.vm_panel {
                panel.update(cx, |p, cx| {
                    p.sdks_loading = false;
                    p.sdks_error = Some(msg);
                    cx.notify();
                });
            }
            return;
        }
        self.vm_sdks_loading = true;
        self.vm_sdks_error = None;
        if let Some(ref panel) = self.vm_panel {
            panel.update(cx, |p, cx| {
                p.sdks_loading = true;
                p.sdks_error = None;
                cx.notify();
            });
        }
        let known_hosts = cfg_dir.join("known_hosts").0;
        let task = GlobalTokio::spawn(cx, async move {
            let ssh = crate::vm::ssh_client::SshBuildClient::new(
                "127.0.0.1",
                cfg.ssh_host_port,
                cfg.ssh_user,
                cfg.ssh_key_host_path,
                known_hosts,
            );
            let res = tokio::time::timeout(
                Duration::from_secs(15),
                crate::vm::xcode_setup::probe_xcode_components(&ssh, cancel),
            )
            .await;
            ssh.disconnect().await;
            match res {
                Ok(inner) => inner.map_err(|e| e.to_string()),
                Err(_) => Err("Timed out querying Xcode SDKs in the macOS VM.".to_owned()),
            }
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |ws, cx| match res {
                Ok(Ok(catalog)) => {
                    ws.vm_sdks_catalog = Some(catalog.clone());
                    ws.vm_sdks_loading = false;
                    ws.vm_sdks_error = None;
                    if let Some(ref panel) = ws.vm_panel {
                        panel.update(cx, |p, cx| p.apply_sdks_catalog(catalog, cx));
                    }
                }
                Ok(Err(err)) => {
                    ws.vm_sdks_loading = false;
                    ws.vm_sdks_error = Some(err.clone());
                    if let Some(ref panel) = ws.vm_panel {
                        panel.update(cx, |p, cx| {
                            p.sdks_loading = false;
                            p.sdks_error = Some(err);
                            cx.notify();
                        });
                    }
                }
                Err(err) => {
                    let msg = err.to_string();
                    ws.vm_sdks_loading = false;
                    ws.vm_sdks_error = Some(msg.clone());
                    if let Some(ref panel) = ws.vm_panel {
                        panel.update(cx, |p, cx| {
                            p.sdks_loading = false;
                            p.sdks_error = Some(msg);
                            cx.notify();
                        });
                    }
                }
            });
        })
        .detach();
    }

    fn install_xcode_components(
        &mut self,
        components: Vec<crate::vm::xcode_setup::XcodeComponentId>,
        cx: &mut Context<Self>,
    ) {
        if self.vm_busy || components.is_empty() {
            return;
        }
        let (cfg_opt, cfg_dir, cancels, ui_tx) = {
            let s = cx.global::<AppState>();
            (
                s.config.vm.clone(),
                s.config_dir(),
                Arc::clone(&s.cancellations),
                s.ui_tx.clone(),
            )
        };
        let Some(cfg) = cfg_opt else {
            return;
        };
        let installing_set: std::collections::HashSet<_> = components.iter().copied().collect();
        self.vm_sdks_installing = installing_set.clone();
        self.vm_sdks_error = None;
        if let Some(ref panel) = self.vm_panel {
            panel.update(cx, |p, cx| {
                p.sdks_installing = installing_set;
                p.sdks_error = None;
                cx.notify();
            });
        }
        let names = components
            .iter()
            .map(|id| id.label())
            .collect::<Vec<_>>()
            .join(", ");
        self.set_vm_busy_notice(true, format!("Installing {names}..."), cx);
        self.bottom_panel_visible = true;
        self.bottom_panel.update(cx, |bp, cx| {
            bp.active_tab = BottomTab::VmConsole;
            cx.notify();
        });

        let (_, cancel) = cancels.replace_slot(TaskSlot::VmLifecycle);
        let (prog_tx, prog_rx) = flume::bounded::<String>(64);
        let (log_tx, log_rx) = flume::bounded::<LogEntry>(2048);

        let batch_ui_tx = ui_tx.clone();
        let batch_cancel = cancel.clone();
        GlobalTokio::spawn_detached(cx, async move {
            run_log_batcher(
                log_rx,
                batch_ui_tx,
                DEFAULT_BATCH_INTERVAL,
                batch_cancel,
                |entries, dropped| UiEvent::VmLogBatch { entries, dropped },
            )
            .await;
        });

        cx.spawn(async move |this, cx| {
            while let Ok(msg) = prog_rx.recv_async().await {
                let alive = this.update(cx, |ws, cx| {
                    ws.set_vm_notice(msg, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        let known_hosts = cfg_dir.join("known_hosts").0;
        let task = GlobalTokio::spawn(cx, async move {
            let ssh = crate::vm::ssh_client::SshBuildClient::new(
                "127.0.0.1",
                cfg.ssh_host_port,
                cfg.ssh_user,
                cfg.ssh_key_host_path,
                known_hosts,
            );
            let res = crate::vm::xcode_setup::install_xcode_components_in_vm(
                &ssh, &components, prog_tx, log_tx, cancel,
            )
            .await;
            ssh.disconnect().await;
            res
        });

        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |ws, cx| {
                ws.vm_sdks_installing.clear();
                if let Some(ref panel) = ws.vm_panel {
                    panel.update(cx, |p, cx| {
                        p.sdks_installing.clear();
                        cx.notify();
                    });
                }
                match res {
                    Ok(Ok(done)) => {
                        let summary = done
                            .iter()
                            .map(|id| id.label())
                            .collect::<Vec<_>>()
                            .join(", ");
                        let msg = format!("Installed: {summary}.");
                        ws.set_vm_busy_notice(false, msg.clone(), cx);
                        ws.toast_host.update(cx, |h, cx| {
                            h.push(
                                ToastMessage {
                                    id: 0,
                                    kind: ToastKind::Success,
                                    title: "SDKs & components installed".to_owned(),
                                    detail: Some(msg),
                                },
                                cx,
                            );
                        });
                        ws.probe_vm_xcode_sdks(cx);
                    }
                    Ok(Err(err)) => {
                        if matches!(
                            err,
                            crate::error::KyoError::Vm {
                                code: "XCODE_LICENSE_REQUIRED",
                                ..
                            }
                        ) {
                            ws.set_xcode_license_pending(true, cx);
                        }
                        let msg = err.to_string();
                        ws.vm_sdks_error = Some(msg.clone());
                        if let Some(ref panel) = ws.vm_panel {
                            panel.update(cx, |p, cx| {
                                p.sdks_error = Some(msg.clone());
                                cx.notify();
                            });
                        }
                        ws.set_vm_busy_notice(false, msg.clone(), cx);
                        ws.toast_host.update(cx, |h, cx| {
                            h.push(
                                ToastMessage {
                                    id: 0,
                                    kind: ToastKind::Error,
                                    title: "SDK install failed".to_owned(),
                                    detail: Some(msg),
                                },
                                cx,
                            );
                        });
                        ws.probe_vm_xcode_sdks(cx);
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        ws.vm_sdks_error = Some(msg.clone());
                        if let Some(ref panel) = ws.vm_panel {
                            panel.update(cx, |p, cx| {
                                p.sdks_error = Some(msg.clone());
                                cx.notify();
                            });
                        }
                        ws.set_vm_busy_notice(false, msg, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn copy_guest_bazel_command(&mut self, cx: &mut Context<Self>) {
        let spec = crate::vm::bazel_setup::resolve_bazel_spec(self.open_project.as_ref());
        let cmd = crate::vm::bazel_setup::build_guest_bazel_install_command(&spec);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(cmd));
        let detail = format!(
            "Copied Bazel {} ({}) install script. Paste it into Anathema SSH or macOS Terminal.",
            spec.version, spec.arch
        );
        self.set_vm_notice(detail.clone(), cx);
        self.toast_host.update(cx, |h, cx| {
            h.push(
                ToastMessage {
                    id: 0,
                    kind: ToastKind::Success,
                    title: "Bazel SSH script copied".to_owned(),
                    detail: Some(detail),
                },
                cx,
            );
        });
    }

    fn check_vm_bazel(&mut self, cx: &mut Context<Self>) {
        let (cfg_opt, cfg_dir) = {
            let s = cx.global::<AppState>();
            (s.config.vm.clone(), s.config_dir())
        };
        let Some(cfg) = cfg_opt else {
            return;
        };
        let known_hosts = cfg_dir.join("known_hosts").0;
        let (log_tx, _log_rx) = flume::bounded::<LogEntry>(64);
        let cancel = cx
            .global::<AppState>()
            .cancellations
            .app_token()
            .child_token();
        let task = GlobalTokio::spawn(cx, async move {
            let ssh = crate::vm::ssh_client::SshBuildClient::new(
                "127.0.0.1",
                cfg.ssh_host_port,
                cfg.ssh_user,
                cfg.ssh_key_host_path,
                known_hosts,
            );
            let res = tokio::time::timeout(
                Duration::from_secs(6),
                crate::vm::bazel_setup::check_bazel_in_vm(&ssh, log_tx, cancel),
            )
            .await;
            ssh.disconnect().await;
            res.ok().and_then(|r| r.ok()).flatten()
        });
        cx.spawn(async move |this, cx| {
            let version = task.await.ok().flatten();
            let _ = this.update(cx, |ws, cx| {
                ws.vm_bazel_version = version.clone();
                if let Some(ref panel) = ws.vm_panel {
                    panel.update(cx, |p, cx| {
                        p.bazel_version = version;
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn install_bazel_into_vm(&mut self, cx: &mut Context<Self>) {
        let (cfg_opt, cfg_dir, cancels, ui_tx) = {
            let s = cx.global::<AppState>();
            (
                s.config.vm.clone(),
                s.config_dir(),
                Arc::clone(&s.cancellations),
                s.ui_tx.clone(),
            )
        };
        let Some(cfg) = cfg_opt else {
            return;
        };
        let spec = crate::vm::bazel_setup::resolve_bazel_spec(self.open_project.as_ref());
        self.set_vm_busy_notice(
            true,
            format!(
                "Installing Bazel {} ({}) into macOS VM over SSH...",
                spec.version, spec.arch
            ),
            cx,
        );
        self.bottom_panel_visible = true;
        self.bottom_panel.update(cx, |bp, cx| {
            bp.active_tab = BottomTab::VmConsole;
            cx.notify();
        });

        let (_, cancel) = cancels.replace_slot(TaskSlot::VmLifecycle);
        let (prog_tx, prog_rx) = flume::bounded::<String>(64);
        let (log_tx, log_rx) = flume::bounded::<LogEntry>(2048);

        let batch_ui_tx = ui_tx.clone();
        let batch_cancel = cancel.clone();
        GlobalTokio::spawn_detached(cx, async move {
            run_log_batcher(
                log_rx,
                batch_ui_tx,
                DEFAULT_BATCH_INTERVAL,
                batch_cancel,
                |entries, dropped| UiEvent::VmLogBatch { entries, dropped },
            )
            .await;
        });

        cx.spawn(async move |this, cx| {
            while let Ok(msg) = prog_rx.recv_async().await {
                let alive = this.update(cx, |ws, cx| {
                    ws.set_vm_notice(msg, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        let known_hosts = cfg_dir.join("known_hosts").0;
        let task = GlobalTokio::spawn(cx, async move {
            let ssh = crate::vm::ssh_client::SshBuildClient::new(
                "127.0.0.1",
                cfg.ssh_host_port,
                cfg.ssh_user,
                cfg.ssh_key_host_path,
                known_hosts,
            );
            let res = crate::vm::bazel_setup::install_bazel_in_vm(
                &ssh, &spec, prog_tx, log_tx, cancel,
            )
            .await;
            ssh.disconnect().await;
            res
        });

        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |ws, cx| match res {
                Ok(Ok(version)) => {
                    ws.vm_bazel_version = Some(version.clone());
                    if let Some(ref panel) = ws.vm_panel {
                        panel.update(cx, |p, cx| {
                            p.bazel_version = Some(version.clone());
                            cx.notify();
                        });
                    }
                    ws.set_vm_busy_notice(
                        false,
                        format!("Installed {version} in ~/.local/bin/bazel."),
                        cx,
                    );
                    ws.toast_host.update(cx, |h, cx| {
                        h.push(
                            ToastMessage {
                                id: 0,
                                kind: ToastKind::Success,
                                title: "Bazel installed in VM".to_owned(),
                                detail: Some(version),
                            },
                            cx,
                        );
                    });
                }
                Ok(Err(err)) => {
                    ws.set_vm_busy_notice(false, err.to_string(), cx);
                }
                Err(err) => {
                    ws.set_vm_busy_notice(false, err.to_string(), cx);
                }
            });
        })
        .detach();
    }

    fn set_xcode_license_pending(&mut self, pending: bool, cx: &mut Context<Self>) {
        self.xcode_license_pending = pending;
        if let Some(ref panel) = self.vm_panel {
            panel.update(cx, |p, cx| {
                p.license_pending = pending;
                cx.notify();
            });
        }
        self.bottom_panel.update(cx, |bp, cx| {
            bp.ssh_console.update(cx, |sc, cx| {
                sc.license_pending = pending;
                cx.notify();
            });
        });
    }

    fn check_xcode_license(&mut self, open_tab: bool, cx: &mut Context<Self>) {
        let (cfg_opt, cfg_dir) = {
            let s = cx.global::<AppState>();
            (s.config.vm.clone(), s.config_dir())
        };
        let Some(cfg) = cfg_opt else {
            return;
        };
        let known_hosts = cfg_dir.join("known_hosts").0;
        let task = GlobalTokio::spawn(cx, async move {
            let ssh = crate::vm::ssh_client::SshBuildClient::new(
                "127.0.0.1",
                cfg.ssh_host_port,
                cfg.ssh_user,
                cfg.ssh_key_host_path,
                known_hosts,
            );
            let status = crate::vm::ssh_terminal::check_xcode_license_status(&ssh).await;
            ssh.disconnect().await;
            status
        });
        cx.spawn(async move |this, cx| {
            if let Ok(status) = task.await {
                let _ = this.update(cx, |ws, cx| match status {
                    crate::vm::ssh_terminal::XcodeLicenseStatus::Pending => {
                        let was_pending = ws.xcode_license_pending;
                        ws.set_xcode_license_pending(true, cx);
                        if open_tab {
                            ws.open_anathema_ssh_tab(cx);
                        }
                        if !was_pending || open_tab {
                            ws.toast_host.update(cx, |h, cx| {
                                h.push(
                                    ToastMessage {
                                        id: 0,
                                        kind: ToastKind::Warning,
                                        title: "Xcode license required".to_owned(),
                                        detail: Some(
                                            "Open Anathema SSH to review and accept.".to_owned(),
                                        ),
                                    },
                                    cx,
                                );
                            });
                        }
                    }
                    crate::vm::ssh_terminal::XcodeLicenseStatus::Accepted => {
                        ws.set_xcode_license_pending(false, cx);
                    }
                    _ => {}
                });
            }
        })
        .detach();
    }

    fn open_xcode_license_in_ssh(&mut self, cx: &mut Context<Self>) {
        self.set_xcode_license_pending(true, cx);
        self.open_anathema_ssh_tab(cx);
    }

    fn open_anathema_ssh_tab(&mut self, cx: &mut Context<Self>) {
        self.bottom_panel_visible = true;
        self.bottom_panel.update(cx, |bp, cx| {
            bp.active_tab = BottomTab::VmSsh;
            bp.ssh_console.update(cx, |sc, cx| {
                sc.needs_focus = true;
                cx.notify();
            });
            cx.notify();
        });
        if self.ssh_term_tx.is_none() {
            self.connect_ssh_terminal(None, cx);
        }
        cx.notify();
    }

    fn connect_ssh_terminal(&mut self, initial_cmd: Option<String>, cx: &mut Context<Self>) {
        let (cfg_opt, cfg_dir) = {
            let s = cx.global::<AppState>();
            (s.config.vm.clone(), s.config_dir())
        };
        let Some(cfg) = cfg_opt else {
            self.bottom_panel.update(cx, |bp, cx| {
                bp.ssh_console.update(cx, |sc, cx| {
                    sc.push_status_line("Configure Anathema VM before connecting SSH.", cx);
                });
            });
            return;
        };
        self.disconnect_ssh_terminal(cx);

        let (in_tx, in_rx) = flume::bounded::<crate::vm::ssh_terminal::SshTermInput>(64);
        let (ev_tx, ev_rx) = flume::bounded::<crate::vm::ssh_terminal::SshTermEvent>(128);
        let cancel = tokio_util::sync::CancellationToken::new();
        self.ssh_term_tx = Some(in_tx.clone());
        self.ssh_term_cancel = Some(cancel.clone());
        self.bottom_panel.update(cx, |bp, cx| {
            bp.ssh_console.update(cx, |sc, cx| {
                sc.connecting = true;
                sc.connected = false;
                sc.needs_focus = true;
                cx.notify();
            });
        });

        let known_hosts = cfg_dir.join("known_hosts").0;
        let user = cfg.ssh_user;
        let port = cfg.ssh_host_port;
        let key_path = cfg.ssh_key_host_path;
        GlobalTokio::spawn_detached(cx, async move {
            crate::vm::ssh_terminal::run_ssh_terminal_session(
                "127.0.0.1".to_owned(),
                port,
                user,
                key_path,
                known_hosts,
                in_rx,
                ev_tx,
                cancel,
            )
            .await;
        });

        cx.spawn(async move |this, cx| {
            let mut pending_cmd = initial_cmd;
            while let Ok(ev) = ev_rx.recv_async().await {
                let alive = this.update(cx, |ws, cx| match ev {
                    crate::vm::ssh_terminal::SshTermEvent::Connecting { endpoint } => {
                        ws.bottom_panel.update(cx, |bp, cx| {
                            bp.ssh_console.update(cx, |sc, cx| {
                                sc.connecting = true;
                                sc.endpoint = Some(endpoint);
                                cx.notify();
                            });
                        });
                    }
                    crate::vm::ssh_terminal::SshTermEvent::Connected { endpoint } => {
                        ws.bottom_panel.update(cx, |bp, cx| {
                            bp.ssh_console.update(cx, |sc, cx| {
                                sc.connecting = false;
                                sc.connected = true;
                                sc.endpoint = Some(endpoint);
                                sc.needs_focus = true;
                                cx.notify();
                            });
                        });
                        if let Some(cmd) = pending_cmd.take() {
                            let mut raw = cmd.into_bytes();
                            raw.push(b'\r');
                            if let Some(ref tx) = ws.ssh_term_tx {
                                let _ = tx.try_send(crate::vm::ssh_terminal::SshTermInput::Raw(
                                    zeroize::Zeroizing::new(raw),
                                ));
                            }
                        }
                    }
                    crate::vm::ssh_terminal::SshTermEvent::Bytes {
                        data,
                        license_completed,
                    } => {
                        ws.bottom_panel.update(cx, |bp, cx| {
                            bp.ssh_console.update(cx, |sc, cx| {
                                sc.feed_bytes(&data, cx);
                            });
                        });
                        if license_completed {
                            ws.set_xcode_license_pending(false, cx);
                            ws.toast_host.update(cx, |h, cx| {
                                h.push(
                                    ToastMessage {
                                        id: 0,
                                        kind: ToastKind::Success,
                                        title: "Xcode license accepted".to_owned(),
                                        detail: Some("Xcode is ready for builds.".to_owned()),
                                    },
                                    cx,
                                );
                            });
                        }
                    }
                    crate::vm::ssh_terminal::SshTermEvent::Disconnected { reason } => {
                        ws.ssh_term_tx = None;
                        ws.ssh_term_cancel = None;
                        ws.bottom_panel.update(cx, |bp, cx| {
                            bp.ssh_console.update(cx, |sc, cx| {
                                sc.connecting = false;
                                sc.connected = false;
                                sc.push_status_line(reason, cx);
                            });
                        });
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn disconnect_ssh_terminal(&mut self, cx: &mut Context<Self>) {
        if let Some(tx) = self.ssh_term_tx.take() {
            let _ = tx.try_send(crate::vm::ssh_terminal::SshTermInput::Disconnect);
        }
        if let Some(cancel) = self.ssh_term_cancel.take() {
            cancel.cancel();
        }
        self.bottom_panel.update(cx, |bp, cx| {
            bp.ssh_console.update(cx, |sc, cx| {
                sc.connecting = false;
                sc.connected = false;
                cx.notify();
            });
        });
    }

    fn run_ssh_terminal_command(&mut self, cmd: &str, cx: &mut Context<Self>) {
        if let Some(ref tx) = self.ssh_term_tx {
            let mut raw = cmd.as_bytes().to_vec();
            raw.push(b'\r');
            let _ = tx.try_send(crate::vm::ssh_terminal::SshTermInput::Raw(
                zeroize::Zeroizing::new(raw),
            ));
        } else {
            self.connect_ssh_terminal(Some(cmd.to_owned()), cx);
        }
    }

    fn should_allow_close(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let win_sz = window.bounds().size;
        let maximized = window.is_maximized();
        let state = (f32::from(win_sz.width), f32::from(win_sz.height), maximized);
        self.last_window_bounds = Some(state);
        self.persist_layout_state(Some(state), cx);
        if self.force_quit || !self.vm_alive {
            if let Some(sw) = self.settings_window.take() {
                let _ = sw.update(cx, |_, win, _| win.remove_window());
            }
            cx.global::<AppState>().cancellations.cancel_all();
            crate::device::airplay::shutdown_all_airplay_processes();
            return true;
        }
        self.quit_confirm_open = true;
        cx.notify();
        false
    }

    fn request_quit(&mut self, cx: &mut Context<Self>) {
        self.persist_layout_state(None, cx);
        if self.force_quit || !self.vm_alive {
            if let Some(sw) = self.settings_window.take() {
                let _ = sw.update(cx, |_, win, _| win.remove_window());
            }
            cx.global::<AppState>().cancellations.cancel_all();
            crate::device::airplay::shutdown_all_airplay_processes();
            cx.quit();
            return;
        }
        self.quit_confirm_open = true;
        cx.notify();
    }

    fn quit_keeping_vm(&mut self, cx: &mut Context<Self>) {
        self.persist_layout_state(None, cx);
        self.force_quit = true;
        self.quit_confirm_open = false;
        cx.global::<AppState>().cancellations.cancel_all();
        crate::device::airplay::shutdown_all_airplay_processes();
        cx.quit();
    }

    fn shutdown_vm_and_quit(&mut self, cx: &mut Context<Self>) {
        if self.stopping_for_quit {
            return;
        }
        self.stopping_for_quit = true;
        cx.notify();
        let (vm, vm_cfg) = {
            let s = cx.global::<AppState>();
            (Arc::clone(&s.vm_controller), s.config.vm.clone())
        };
        let (st_tx, _st_rx) = flume::bounded::<VmLifecycleState>(8);
        let task = GlobalTokio::spawn(cx, async move {
            let _ = vm.stop_graceful(st_tx).await;
            if let Some(cfg) = vm_cfg {
                let ssh_port = cfg.ssh_host_port;
                let still_open = tokio::task::spawn_blocking(move || {
                    crate::vm::auto_setup::is_local_port_open(5900)
                        || crate::vm::auto_setup::is_local_port_open(ssh_port)
                })
                .await
                .unwrap_or(false);
                if still_open {
                    let qmp = crate::vm::qmp_client::QmpClient::new(&cfg.qmp_socket_path);
                    if qmp.system_powerdown().await.is_ok() {
                        for _ in 0..24 {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            let up = tokio::task::spawn_blocking(move || {
                                crate::vm::auto_setup::is_local_port_open(5900)
                                    || crate::vm::auto_setup::is_local_port_open(ssh_port)
                            })
                            .await
                            .unwrap_or(false);
                            if !up {
                                break;
                            }
                        }
                        let still_up = tokio::task::spawn_blocking(move || {
                            crate::vm::auto_setup::is_local_port_open(5900)
                                || crate::vm::auto_setup::is_local_port_open(ssh_port)
                        })
                        .await
                        .unwrap_or(false);
                        if still_up {
                            let _ = qmp.quit().await;
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                    }
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let _ = task.await;
            let _ = this.update(cx, |ws, cx| {
                ws.vm_alive = false;
                ws.force_quit = true;
                ws.quit_confirm_open = false;
                cx.global::<AppState>().cancellations.cancel_all();
                cx.quit();
            });
        })
        .detach();
    }

    fn open_simulator_view(&mut self, cx: &mut Context<Self>) {
        if let Some(ref existing) = self.simulator_view {
            let alive = self.vm_alive;
            existing.update(cx, |sim, cx| {
                sim.set_vm_alive(alive, cx);
                if alive {
                    sim.refresh_devices(cx);
                }
            });
            self.toolbar.update(cx, |tb, cx| {
                tb.simulator_open = true;
                cx.notify();
            });
            cx.notify();
            return;
        }
        let alive = self.vm_alive;
        let view = cx.new(|cx| SimulatorView::new(alive, cx));
        let sub = cx.subscribe(&view, |this, _, ev: &SimulatorViewEvent, cx| match ev {
            SimulatorViewEvent::Close => {
                this.simulator_view = None;
                this.toolbar.update(cx, |tb, cx| {
                    tb.simulator_open = false;
                    cx.notify();
                });
                cx.notify();
            }
            SimulatorViewEvent::OpenInteractiveVnc { udid } => {
                this.open_vnc_for_simulator(udid.clone(), cx);
            }
            SimulatorViewEvent::OpenVmPanel => {
                this.open_vm_panel(cx);
            }
            SimulatorViewEvent::Toast(toast) => {
                let ui_tx = cx.global::<AppState>().ui_tx.clone();
                let _ = ui_tx.try_send(UiEvent::Toast(toast.clone()));
            }
        });
        self._subscriptions.push(sub);
        self.simulator_view = Some(view);
        self.toolbar.update(cx, |tb, cx| {
            tb.simulator_open = true;
            cx.notify();
        });
        cx.notify();
    }

    fn toggle_simulator_view(&mut self, cx: &mut Context<Self>) {
        if self.simulator_view.take().is_some() {
            self.toolbar.update(cx, |tb, cx| {
                tb.simulator_open = false;
                cx.notify();
            });
            cx.notify();
        } else {
            self.open_simulator_view(cx);
        }
    }

    fn open_vnc_for_simulator(&mut self, udid: Option<String>, cx: &mut Context<Self>) {
        if self.vm_alive {
            let state = cx.global::<AppState>();
            if let Some(cfg) = state.config.vm.clone()
                && let Some(store) = state.config_store.as_ref()
            {
                let known_hosts = store.config_dir().join("known_hosts").0;
                let ui_tx = state.ui_tx.clone();
                let session = crate::vm::simulator::SimulatorSession::from_vm_config(&cfg, known_hosts);
                let cancel = tokio_util::sync::CancellationToken::new();
                GlobalTokio::spawn_detached(cx, async move {
                    if let Err(err) = session.open_simulator_gui(udid.as_deref(), cancel).await {
                        let _ = ui_tx.try_send(UiEvent::Toast(ToastMessage {
                            id: 0,
                            kind: ToastKind::Warning,
                            title: "Could not launch Simulator.app".to_owned(),
                            detail: Some(err.to_string()),
                        }));
                    }
                });
            }
        }
        self.open_vnc_view(cx);
    }

    fn open_vnc_view(&mut self, cx: &mut Context<Self>) {
        if let Some(ref existing) = self.vnc_view {
            existing.update(cx, |v, cx| v.connect(cx));
            cx.notify();
            return;
        }
        let port = cx
            .global::<AppState>()
            .config
            .vm
            .as_ref()
            .and_then(|v| v.vnc_port)
            .unwrap_or(5900);
        let view = cx.new(|cx| VncView::new("127.0.0.1".to_owned(), port, cx));
        let sub = cx.subscribe(&view, |this, _, ev: &VncViewEvent, cx| match ev {
            VncViewEvent::Close => {
                this.vnc_view = None;
                cx.notify();
            }
        });
        self._subscriptions.push(sub);
        self.vnc_view = Some(view);
        cx.notify();
    }

    fn auto_setup_vm(&mut self, cx: &mut Context<Self>) {
        self.set_vm_busy_notice(
            true,
            "Detecting QEMU, firmware, disk image, and generating SSH key...",
            cx,
        );
        let (cfg_dir, existing) = {
            let s = cx.global::<AppState>();
            (s.config_dir(), s.config.vm.clone())
        };
        let task = GlobalTokio::spawn(cx, async move {
            tokio::task::spawn_blocking(move || {
                crate::vm::auto_setup::run_auto_setup(&cfg_dir, existing.as_ref())
            })
            .await
            .map_err(|e| crate::error::KyoError::Vm {
                code: "VM_SETUP_JOIN",
                message: e.to_string(),
            })?
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |ws, cx| {
                match res {
                    Ok(Ok(report)) => {
                        let summary = if report.found_disk_image {
                            "Auto setup complete — ready to boot.".to_owned()
                        } else {
                            report.notes.join(" ")
                        };
                        let ok_kind = if report.found_disk_image {
                            ToastKind::Success
                        } else {
                            ToastKind::Info
                        };
                        cx.global_mut::<AppState>().set_vm_config(report.config);
                        if let Some(ref sw) = ws.settings_window {
                            let _ = sw.update(cx, |_, _, cx| cx.notify());
                        }
                        ws.set_vm_busy_notice(false, summary.clone(), cx);
                        ws.toast_host.update(cx, |h, cx| {
                            h.push(
                                ToastMessage {
                                    id: 0,
                                    kind: ok_kind,
                                    title: "VM auto setup finished".to_owned(),
                                    detail: Some(summary),
                                },
                                cx,
                            );
                        });
                        cx.notify();
                    }
                    Ok(Err(err)) => {
                        ws.set_vm_busy_notice(false, err.to_string(), cx);
                    }
                    Err(err) => {
                        ws.set_vm_busy_notice(false, err.to_string(), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn update_vm_hardware(
        &mut self,
        cores: Option<u32>,
        memory_gb: Option<u32>,
        disk_size_gb: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let mut cfg = cx
            .global::<AppState>()
            .config
            .vm
            .clone()
            .unwrap_or_default();
        if let Some(c) = cores {
            cfg.cpu_cores = c.max(crate::vm::controller::MIN_VM_CORES);
        }
        if let Some(m) = memory_gb {
            cfg.memory_gb = m.max(crate::vm::controller::MIN_VM_MEMORY_GB);
        }
        if let Some(d) = disk_size_gb {
            cfg.disk_size_gb = d.max(crate::vm::controller::MIN_VM_DISK_GB);
        }
        cx.global_mut::<AppState>().set_vm_config(cfg);
        if let Some(ref panel) = self.vm_panel {
            panel.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    fn create_vm_disk_image(&mut self, cx: &mut Context<Self>) {
        let (cfg_dir, size_gb) = {
            let s = cx.global::<AppState>();
            let sz = s
                .config
                .vm
                .as_ref()
                .map(|c| c.disk_size_gb)
                .unwrap_or(crate::vm::controller::RECOMMENDED_VM_DISK_GB);
            (s.config_dir(), sz)
        };
        let vm_dir = crate::vm::auto_setup::vm_storage_dir(&cfg_dir);
        let task = GlobalTokio::spawn(cx, async move {
            tokio::task::spawn_blocking(move || {
                crate::vm::auto_setup::create_qcow2_image(&vm_dir, size_gb)
            })
            .await
            .map_err(|e| crate::error::KyoError::Vm {
                code: "VM_DISK_JOIN",
                message: e.to_string(),
            })?
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |ws, cx| match res {
                Ok(Ok(img_path)) => {
                    let mut cfg = cx
                        .global::<AppState>()
                        .config
                        .vm
                        .clone()
                        .unwrap_or_default();
                    cfg.disk_image_path = img_path.to_lossy_string();
                    cfg.disk_size_gb = size_gb;
                    cx.global_mut::<AppState>().set_vm_config(cfg);
                    ws.set_vm_notice(
                        format!(
                            "Created {} ({size_gb} GB sparse qcow2).",
                            img_path.to_lossy_string()
                        ),
                        cx,
                    );
                    cx.notify();
                }
                Ok(Err(err)) => {
                    ws.set_vm_notice(err.to_string(), cx);
                }
                Err(err) => {
                    ws.set_vm_notice(err.to_string(), cx);
                }
            });
        })
        .detach();
    }

    fn pick_vm_file(&mut self, is_disk: bool, cx: &mut Context<Self>) {
        let prompt = if is_disk {
            "Select Anathema macOS 27 disk image (.qcow2)"
        } else {
            "Select UEFI firmware (.fd)"
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(chosen) = paths.pop()
            {
                let _ = this.update(cx, |ws, cx| {
                    let mut cfg = cx
                        .global::<AppState>()
                        .config
                        .vm
                        .clone()
                        .unwrap_or_default();
                    let val = chosen.to_string_lossy().into_owned();
                    if is_disk {
                        cfg.disk_image_path = val;
                    } else {
                        cfg.uefi_firmware_path = val;
                    }
                    cx.global_mut::<AppState>().set_vm_config(cfg);
                    if let Some(ref sw) = ws.settings_window {
                        let _ = sw.update(cx, |_, _, cx| cx.notify());
                    }
                    ws.set_vm_notice(format!("Saved {}", chosen.to_string_lossy()), cx);
                    ws.toast_host.update(cx, |h, cx| {
                        h.push(
                            ToastMessage {
                                id: 0,
                                kind: ToastKind::Success,
                                title: if is_disk {
                                    "VM disk image saved"
                                } else {
                                    "UEFI firmware saved"
                                }
                                .to_owned(),
                                detail: Some(chosen.to_string_lossy().into_owned()),
                            },
                            cx,
                        );
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn open_wsl_wizard(&mut self, cx: &mut Context<Self>) {
        let modal = cx.new(|_| WslWizardModalView::new());
        let sub = cx.subscribe(&modal, |this, _, ev: &WslWizardEvent, cx| match ev {
            WslWizardEvent::Close => {
                this.wsl_wizard = None;
                cx.notify();
            }
            WslWizardEvent::Inspect => this.inspect_wsl(cx),
            WslWizardEvent::ImportRootfs => this.import_wsl_rootfs(cx),
            WslWizardEvent::PatchWslConfig => this.patch_wslconfig(cx),
            WslWizardEvent::ShutdownWsl => this.shutdown_wsl(cx),
        });
        self._subscriptions.push(sub);
        self.wsl_wizard = Some(modal);
        cx.notify();
    }

    fn start_vm(&mut self, cx: &mut Context<Self>) {
        let (vm, vm_cfg, cancels, ui_tx) = {
            let s = cx.global::<AppState>();
            (
                Arc::clone(&s.vm_controller),
                s.config.vm.clone(),
                Arc::clone(&s.cancellations),
                s.ui_tx.clone(),
            )
        };
        if vm_cfg
            .as_ref()
            .is_some_and(|c| !c.ssh_configured && !c.xcode_installed)
        {
            self.set_vm_notice(
                "Set up SSH first — click Boot with screen and paste the SSH command in macOS Terminal.",
                cx,
            );
            return;
        }
        let (_, token) = cancels.replace_slot(TaskSlot::VmLifecycle);
        let (log_tx, log_rx) = flume::bounded::<LogEntry>(2048);
        let (st_tx, st_rx) = flume::bounded::<VmLifecycleState>(32);

        let batch_ui_tx = ui_tx.clone();
        let batch_cancel = token.clone();
        GlobalTokio::spawn_detached(cx, async move {
            run_log_batcher(
                log_rx,
                batch_ui_tx,
                DEFAULT_BATCH_INTERVAL,
                batch_cancel,
                |entries, dropped| UiEvent::VmLogBatch { entries, dropped },
            )
            .await;
        });

        let st_ui_tx = ui_tx.clone();
        GlobalTokio::spawn_detached(cx, async move {
            while let Ok(st) = st_rx.recv_async().await {
                if st_ui_tx.send_async(UiEvent::VmStateChanged(st)).await.is_err() {
                    break;
                }
            }
        });

        GlobalTokio::spawn_detached(cx, async move {
            if let Err(err) = vm.ensure_running(log_tx, st_tx, token).await
                && !err.is_cancelled()
            {
                let _ = ui_tx
                    .send_async(UiEvent::Toast(ToastMessage {
                        id: 0,
                        kind: ToastKind::Error,
                        title: "VM start failed".to_owned(),
                        detail: Some(err.to_string()),
                    }))
                    .await;
            }
        });
    }

    fn stop_vm(&mut self, cx: &mut Context<Self>) {
        let (vm, vm_cfg, ui_tx) = {
            let s = cx.global::<AppState>();
            (
                Arc::clone(&s.vm_controller),
                s.config.vm.clone(),
                s.ui_tx.clone(),
            )
        };
        let (st_tx, st_rx) = flume::bounded::<VmLifecycleState>(16);
        let st_ui_tx = ui_tx.clone();
        GlobalTokio::spawn_detached(cx, async move {
            while let Ok(st) = st_rx.recv_async().await {
                if matches!(st, VmLifecycleState::Stopped) {
                    continue;
                }
                if st_ui_tx.send_async(UiEvent::VmStateChanged(st)).await.is_err() {
                    break;
                }
            }
        });
        let powerdown_tx = ui_tx;
        GlobalTokio::spawn_detached(cx, async move {
            let _ = vm.stop_graceful(st_tx).await;
            let ssh_port = vm_cfg.as_ref().map(|c| c.ssh_host_port);
            let still_open = tokio::task::spawn_blocking(move || {
                crate::vm::auto_setup::is_local_port_open(5900)
                    || ssh_port.is_some_and(crate::vm::auto_setup::is_local_port_open)
            })
            .await
            .unwrap_or(false);
            if !still_open {
                let _ = powerdown_tx
                    .send_async(UiEvent::VmStateChanged(VmLifecycleState::Stopped))
                    .await;
                return;
            }
            let Some(cfg) = vm_cfg else {
                return;
            };
            let ssh_port = cfg.ssh_host_port;
            // Detached QEMU process survived an IDE restart: stop gracefully via QMP.
            let _ = powerdown_tx
                .send_async(UiEvent::VmStateChanged(VmLifecycleState::Stopping))
                .await;
            let qmp = crate::vm::qmp_client::QmpClient::new(&cfg.qmp_socket_path);
            let qmp_res = qmp.system_powerdown().await;
            let mut closed = false;
            if qmp_res.is_ok() {
                for _ in 0..20 {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    let up = tokio::task::spawn_blocking(move || {
                        crate::vm::auto_setup::is_local_port_open(5900)
                            || crate::vm::auto_setup::is_local_port_open(ssh_port)
                    })
                    .await
                    .unwrap_or(false);
                    if !up {
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    let _ = qmp.quit().await;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    closed = !tokio::task::spawn_blocking(move || {
                        crate::vm::auto_setup::is_local_port_open(5900)
                            || crate::vm::auto_setup::is_local_port_open(ssh_port)
                    })
                    .await
                    .unwrap_or(false);
                }
            }
            if closed {
                let _ = powerdown_tx
                    .send_async(UiEvent::VmStateChanged(VmLifecycleState::Stopped))
                    .await;
                let _ = powerdown_tx
                    .send_async(UiEvent::Toast(ToastMessage {
                        id: 0,
                        kind: ToastKind::Success,
                        title: "VM stopped".to_owned(),
                        detail: None,
                    }))
                    .await;
            } else {
                let detail = match qmp_res {
                    Err(e) => e.to_string(),
                    Ok(()) => "VM is still shutting down; check the VNC screen.".to_owned(),
                };
                let _ = powerdown_tx
                    .send_async(UiEvent::Toast(ToastMessage {
                        id: 0,
                        kind: ToastKind::Warning,
                        title: "Stop VM incomplete".to_owned(),
                        detail: Some(detail),
                    }))
                    .await;
            }
        });
    }

    fn probe_vm_kvm(&mut self, cx: &mut Context<Self>) {
        let (vm, cancels) = {
            let s = cx.global::<AppState>();
            (Arc::clone(&s.vm_controller), Arc::clone(&s.cancellations))
        };
        let token = cancels.app_token();
        let task = GlobalTokio::spawn(cx, async move { vm.probe_kvm(token).await });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |ws, cx| {
                if let Some(ref panel) = ws.vm_panel {
                    panel.update(cx, |p, cx| {
                        match res {
                            Ok(Ok(info)) => {
                                p.has_kvm = info.has_kvm && info.kvm_writable;
                                p.kvm_summary = Some(info.detail);
                            }
                            Ok(Err(err)) => {
                                p.has_kvm = false;
                                p.kvm_summary = Some(err.to_string());
                            }
                            Err(err) => {
                                p.kvm_summary = Some(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn inspect_wsl(&mut self, cx: &mut Context<Self>) {
        let (svc, distro) = {
            let s = cx.global::<AppState>();
            (Arc::clone(&s.wsl_bootstrap), s.config.wsl_distro_name.clone())
        };
        let task = GlobalTokio::spawn(cx, async move { svc.inspect(&distro).await });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |ws, cx| {
                if let Some(ref modal) = ws.wsl_wizard {
                    modal.update(cx, |m, cx| {
                        match res {
                            Ok(Ok(report)) => {
                                m.report = Some(report);
                                m.message = None;
                            }
                            Ok(Err(err)) => m.message = Some(err.to_string()),
                            Err(err) => m.message = Some(err.to_string()),
                        }
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn import_wsl_rootfs(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select WSL2 rootfs archive (.tar / .tar.gz / .tar.zst)".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = rx.await else {
                return;
            };
            let Some(archive_path) = paths.pop() else {
                return;
            };
            let setup = this.update(cx, |ws, cx| {
                if let Some(ref modal) = ws.wsl_wizard {
                    modal.update(cx, |m, cx| {
                        m.busy = true;
                        m.message = Some("Starting rootfs import...".to_owned());
                        cx.notify();
                    });
                }
                let s = cx.global::<AppState>();
                let install_dir = s
                    .config
                    .wsl_rootfs_dir
                    .clone()
                    .unwrap_or_else(|| s.config_dir().join("wsl").join(&s.config.wsl_distro_name));
                (
                    Arc::clone(&s.wsl_bootstrap),
                    s.config.wsl_distro_name.clone(),
                    install_dir,
                    Arc::clone(&s.cancellations),
                )
            });
            let Ok((svc, distro, install_dir, cancels)) = setup else {
                return;
            };
            let (_, cancel) = cancels.replace_slot(TaskSlot::WslBootstrap);
            let (prog_tx, prog_rx) = flume::bounded::<String>(32);

            let this_prog = this.clone();
            let mut prog_cx = cx.clone();
            let prog_task = cx.spawn(async move |_| {
                while let Ok(msg) = prog_rx.recv_async().await {
                    let alive = this_prog.update(&mut prog_cx, |ws, cx| {
                        if let Some(ref modal) = ws.wsl_wizard {
                            modal.update(cx, |m, cx| {
                                m.message = Some(msg);
                                cx.notify();
                            });
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            });

            let archive = HostPath(archive_path);
            let task = cx.update(|cx| {
                GlobalTokio::spawn(cx, async move {
                    svc.import_distro(&distro, &install_dir, &archive, None, prog_tx, cancel)
                        .await
                })
            });
            let outcome = task.await;
            drop(prog_task);
            let _ = this.update(cx, |ws, cx| {
                if let Some(ref modal) = ws.wsl_wizard {
                    modal.update(cx, |m, cx| {
                        m.busy = false;
                        m.message = Some(match outcome {
                            Ok(Ok(())) => "WSL2 rootfs import completed.".to_owned(),
                            Ok(Err(err)) => err.to_string(),
                            Err(err) => err.to_string(),
                        });
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn patch_wslconfig(&mut self, cx: &mut Context<Self>) {
        let svc = Arc::clone(&cx.global::<AppState>().wsl_bootstrap);
        let patch = WslConfigPatch {
            nested_virtualization: true,
            localhost_forwarding: true,
            memory_gb: Some(12),
            processors: Some(6),
        };
        let task = GlobalTokio::spawn(cx, async move { svc.patch_wslconfig(&patch).await });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |ws, cx| {
                if let Some(ref modal) = ws.wsl_wizard {
                    modal.update(cx, |m, cx| {
                        m.message = Some(match res {
                            Ok(Ok(path)) => format!("Patched {}", path.to_lossy_string()),
                            Ok(Err(err)) => err.to_string(),
                            Err(err) => err.to_string(),
                        });
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn shutdown_wsl(&mut self, cx: &mut Context<Self>) {
        let svc = Arc::clone(&cx.global::<AppState>().wsl_bootstrap);
        let task = GlobalTokio::spawn(cx, async move { svc.shutdown_wsl().await });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |ws, cx| {
                if let Some(ref modal) = ws.wsl_wizard {
                    modal.update(cx, |m, cx| {
                        m.message = Some(match res {
                            Ok(Ok(())) => "WSL shutdown requested.".to_owned(),
                            Ok(Err(err)) => err.to_string(),
                            Err(err) => err.to_string(),
                        });
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn handle_run_clicked(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.open_project.clone() else {
            self.toast_host.update(cx, |host, cx| {
                host.push(
                    ToastMessage {
                        id: 0,
                        kind: ToastKind::Warning,
                        title: "Open a project first".to_owned(),
                        detail: None,
                    },
                    cx,
                );
            });
            return;
        };

        let (env, vm, signer, secrets, devices, cancels, ui_tx, xtool_bin, theos_path, bazel_bin, identity, profile) = {
            let state = cx.global::<AppState>();
            (
                Arc::clone(&state.build_env),
                Arc::clone(&state.vm_controller),
                Arc::clone(&state.signing_engine),
                Arc::clone(&state.secret_store),
                Arc::clone(&state.device_manager),
                Arc::clone(&state.cancellations),
                state.ui_tx.clone(),
                state.config.xtool_binary.clone(),
                state.config.theos_path.clone(),
                state.config.bazel_binary.clone(),
                state.config.selected_identity().cloned(),
                state.config.selected_profile().cloned(),
            )
        };

        let selected_dev = self.device_picker.read(cx).selected_device().cloned();
        let proj_name = root
            .as_path()
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "App".to_owned());
        let kind = detect_project_kind(root.as_path());
        let output_dir = root.join(".kyoide").join("out");

        let (saved_bundle, saved_display) = {
            let s = cx.global::<AppState>();
            (
                s.config.signing_bundle_id_override.clone(),
                s.config.signing_display_name_override.clone(),
            )
        };
        let saved_proj_cfg = ConfigStore::from_dir(root.clone())
            .load_project(&root)
            .ok();
        let (bundle_override, display_override) = self
            .signing_modal
            .as_ref()
            .map(|m| {
                let r = m.read(cx);
                (r.bundle_id_override(cx), r.display_name_override(cx))
            })
            .unwrap_or_else(|| {
                (
                    saved_proj_cfg
                        .as_ref()
                        .and_then(|c| c.bundle_id_override.clone())
                        .or(saved_bundle),
                    saved_proj_cfg
                        .as_ref()
                        .and_then(|c| c.display_name_override.clone())
                        .or(saved_display),
                )
            });
        let theos_mode = (self.active_profile == BuildProfile::Theos).then(|| {
            if let Some(cfg) = saved_proj_cfg.as_ref()
                && cfg.theos_sideload
            {
                let target = cfg
                    .theos_target_ipa
                    .as_deref()
                    .map(std::path::PathBuf::from)
                    .unwrap_or_default();
                TheosDeployMode::JailedSideloadInject {
                    target_ipa: HostPath(target),
                    weak_load: cfg.theos_weak_load,
                    dylib_name_override: None,
                }
            } else {
                TheosDeployMode::JailbrokenDeb {
                    use_rootless_scheme: saved_proj_cfg
                        .as_ref()
                        .is_none_or(|c| c.theos_rootless),
                    respring_command: Some("sbreload".to_owned()),
                }
            }
        });
        let req = RunPipelineRequest {
            build: BuildRequest {
                manifest: ProjectManifest {
                    root,
                    name: proj_name,
                    kind,
                    default_profile: self.active_profile,
                    bundle_id: bundle_override.clone(),
                    targets: Vec::new(),
                    entry_file: None,
                    has_storyboard_or_xib: false,
                },
                profile: self.active_profile,
                configuration: BuildConfiguration::Debug,
                target: saved_proj_cfg.as_ref().and_then(|c| c.bazel_target.clone()),
                output_dir,
                theos_mode,
                bazel_remote_in_vm: self.active_profile == BuildProfile::Bazel
                    && self.bazel_remote_in_vm,
                extra_args: saved_proj_cfg
                    .map(|c| c.extra_build_args)
                    .unwrap_or_default(),
            },
            device_id: selected_dev.as_ref().map(|d| d.udid.clone()),
            device_name: selected_dev.map(|d| d.name),
            identity,
            profile,
            patch_options: PatchOptions {
                bundle_id: bundle_override,
                display_name: display_override,
                ..PatchOptions::default()
            },
            jailbreak_ssh: None,
        };

        self.stop_build_log_watch(cx);
        self.bottom_panel_visible = true;
        self.bottom_panel.update(cx, |bp, cx| {
            bp.active_tab = BottomTab::BuildLog;
            bp.diagnostics.update(cx, |d, cx| d.clear(cx));
            cx.notify();
        });

        let (task_id, token) = cancels.replace_slot(TaskSlot::ActiveBuild);
        let (log_tx, log_rx) = flume::bounded::<LogEntry>(2048);
        let (diag_tx, diag_rx) = flume::bounded(256);
        let (phase_tx, phase_rx) = flume::bounded::<BuildPhase>(64);

        let batch_ui_tx = ui_tx.clone();
        let batch_cancel = token.clone();
        GlobalTokio::spawn_detached(cx, async move {
            run_log_batcher(
                log_rx,
                batch_ui_tx,
                DEFAULT_BATCH_INTERVAL,
                batch_cancel,
                |entries, dropped| UiEvent::BuildLogBatch { entries, dropped },
            )
            .await;
        });

        let diag_ui_tx = ui_tx.clone();
        GlobalTokio::spawn_detached(cx, async move {
            while let Ok(d) = diag_rx.recv_async().await {
                if diag_ui_tx
                    .send_async(UiEvent::CompilerDiagnostic(d))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        let phase_ui_tx = ui_tx.clone();
        GlobalTokio::spawn_detached(cx, async move {
            while let Ok(p) = phase_rx.recv_async().await {
                if phase_ui_tx
                    .send_async(UiEvent::BuildStateChanged(p))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        let orchestrator = BuildOrchestrator::new(
            env, vm, signer, secrets, devices, xtool_bin, theos_path, bazel_bin,
        );
        GlobalTokio::spawn_detached(cx, async move {
            let res = orchestrator
                .run(req, log_tx, diag_tx, phase_tx.clone(), token)
                .await;
            cancels.finish_slot(&TaskSlot::ActiveBuild, task_id);
            match res {
                Ok(()) => {
                    let _ = ui_tx
                        .send_async(UiEvent::Toast(ToastMessage {
                            id: 0,
                            kind: ToastKind::Success,
                            title: "Run finished".to_owned(),
                            detail: None,
                        }))
                        .await;
                }
                Err(err) if err.is_cancelled() => {
                    let _ = phase_tx.send_async(BuildPhase::Cancelled).await;
                }
                Err(err) => {
                    let msg = err.to_string();
                    let _ = phase_tx
                        .send_async(BuildPhase::Failed {
                            message: msg.clone(),
                        })
                        .await;
                    let _ = ui_tx
                        .send_async(UiEvent::Toast(ToastMessage {
                            id: 0,
                            kind: ToastKind::Error,
                            title: "Run failed".to_owned(),
                            detail: Some(msg),
                        }))
                        .await;
                }
            }
        });
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn schedule_lsp_did_change(
        &mut self,
        doc_id: DocumentId,
        path: HostPath,
        version: i32,
        change: lsp_types::TextDocumentContentChangeEvent,
        full_text: String,
        logos_map: Option<crate::editor::logos::LogosSourceMap>,
        cx: &mut Context<Self>,
    ) {
        let Some(lsp) = self.lsp.clone() else {
            return;
        };
        let Some(doc) = self
            .documents
            .iter()
            .find(|d| d.read(cx).id == doc_id)
            .cloned()
        else {
            return;
        };
        let task = cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            lsp.send(LspCmd::DidChange {
                path,
                version,
                incremental: vec![change],
                full_text,
                logos_map,
            });
        });
        doc.update(cx, |d, _| d.pending_lsp_sync = Some(task));
    }

    fn request_lsp_completion(
        &mut self,
        path: HostPath,
        position: lsp_types::Position,
        cx: &mut Context<Self>,
    ) {
        let Some(lsp) = self.lsp.clone() else {
            return;
        };
        let (reply_tx, reply_rx) = flume::bounded(1);
        lsp.send(LspCmd::Completion {
            path,
            position,
            reply: reply_tx,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(items) = reply_rx.recv_async().await {
                let _ = this.update(cx, |ws, cx| {
                    if let Some(ref ev) = ws.editor_view {
                        ev.update(cx, |v, cx| v.set_completions(items, cx));
                    }
                });
            }
        })
        .detach();
    }

    fn request_lsp_hover(
        &mut self,
        path: HostPath,
        position: lsp_types::Position,
        cx: &mut Context<Self>,
    ) {
        let Some(lsp) = self.lsp.clone() else {
            return;
        };
        let (reply_tx, reply_rx) = flume::bounded(1);
        lsp.send(LspCmd::Hover {
            path,
            position,
            reply: reply_tx,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(hover) = reply_rx.recv_async().await {
                let _ = this.update(cx, |ws, cx| {
                    if let Some(ref ev) = ws.editor_view {
                        ev.update(cx, |v, cx| v.set_hover(hover, cx));
                    }
                });
            }
        })
        .detach();
    }

    fn request_lsp_goto_def(
        &mut self,
        path: HostPath,
        position: lsp_types::Position,
        cx: &mut Context<Self>,
    ) {
        let Some(lsp) = self.lsp.clone() else {
            return;
        };
        let (reply_tx, reply_rx) = flume::bounded(1);
        lsp.send(LspCmd::GotoDefinition {
            path,
            position,
            reply: reply_tx,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(locs) = reply_rx.recv_async().await
                && let Some(loc) = locs.into_iter().next()
                && let Ok(url) = url::Url::parse(loc.uri.as_str())
                && let Ok(target_path) = url.to_file_path()
            {
                let _ = this.update(cx, |ws, cx| {
                    ws.open_document(HostPath(target_path), cx);
                    if let Some(ref ev) = ws.editor_view {
                        ev.update(cx, |v, cx| v.jump_to_lsp_position(loc.range.start, cx));
                    }
                });
            }
        })
        .detach();
    }

    fn request_lsp_format(
        &mut self,
        path: HostPath,
        tab_size: u32,
        cx: &mut Context<Self>,
    ) {
        let Some(lsp) = self.lsp.clone() else {
            return;
        };
        let (reply_tx, reply_rx) = flume::bounded(1);
        lsp.send(LspCmd::Format {
            path,
            tab_size,
            reply: reply_tx,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(edits) = reply_rx.recv_async().await
                && !edits.is_empty()
            {
                let _ = this.update(cx, |ws, cx| {
                    if let Some(ref ev) = ws.editor_view {
                        ev.update(cx, |v, cx| v.apply_lsp_edits(edits, cx));
                    }
                });
            }
        })
        .detach();
    }

    fn sync_active_lsp_indicator(&mut self, cx: &mut Context<Self>) {
        let active_doc = self
            .active_doc
            .and_then(|id| self.documents.iter().find(|d| d.read(cx).id == id))
            .map(|d| {
                let doc = d.read(cx);
                (doc.path.clone(), doc.language)
            });
        let lsp_enabled = cx.global::<AppState>().config.lsp_enabled;
        let (srv_label, status) = match active_doc {
            Some((doc_path, lang)) if lsp_enabled => {
                if let Some(&assigned_id) = self.lsp_doc_servers.get(&doc_path) {
                    if assigned_id == crate::lsp::builtin::BUILTIN_SERVER_ID {
                        let st = self
                            .lsp_server_statuses
                            .get(assigned_id)
                            .copied()
                            .unwrap_or(LspStatus::Ready);
                        (Some("kyo-builtin-lsp".to_owned()), st)
                    } else if let Some(kind) = crate::lsp::registry::LspServerKind::from_id(assigned_id) {
                        let spec = kind.spec();
                        let st = self
                            .lsp_server_statuses
                            .get(spec.id)
                            .copied()
                            .unwrap_or(LspStatus::Stopped);
                        (Some(spec.display_name.to_owned()), st)
                    } else {
                        (Some(assigned_id.to_owned()), LspStatus::Stopped)
                    }
                } else if let Some((kind, _)) =
                    crate::lsp::registry::select_server_for_language(lang, &self.lsp_availability)
                {
                    let spec = kind.spec();
                    let st = self
                        .lsp_server_statuses
                        .get(spec.id)
                        .copied()
                        .unwrap_or(LspStatus::Stopped);
                    (Some(spec.display_name.to_owned()), st)
                } else {
                    let st = self
                        .lsp_server_statuses
                        .get(crate::lsp::builtin::BUILTIN_SERVER_ID)
                        .copied()
                        .unwrap_or(LspStatus::Ready);
                    (Some("kyo-builtin-lsp".to_owned()), st)
                }
            }
            Some(_) => (None, LspStatus::Stopped),
            None => (None, LspStatus::Stopped),
        };
        let root = self.open_project.clone();
        self.status_bar.update(cx, |sb, cx| {
            sb.lsp_server_name = srv_label.clone();
            sb.lsp_status = status;
            cx.notify();
        });
        if let Some(ref ev) = self.editor_view {
            ev.update(cx, |v, cx| v.set_context(root, srv_label, status, cx));
        }
    }

    fn sync_lsp_problems_panel(&mut self, cx: &mut Context<Self>) {
        let mut flat = Vec::new();
        for (path, items) in &self.lsp_diagnostics {
            let has_real_diag = items
                .iter()
                .any(|d| !d.suppressed_by_logos && !crate::lsp::diagnostics::is_meta_fatal_diagnostic(d));
            for diag in items {
                if diag.suppressed_by_logos {
                    continue;
                }
                if has_real_diag && crate::lsp::diagnostics::is_meta_fatal_diagnostic(diag) {
                    continue;
                }
                flat.push(ui_to_compiler_diagnostic(path, diag));
            }
        }
        let problem_count = flat.len();
        self.bottom_panel.update(cx, |bp, cx| {
            bp.diagnostics.update(cx, |d, cx| d.set_lsp_items(flat, cx));
        });
        self.status_bar.update(cx, |sb, cx| {
            sb.problem_count = problem_count;
            cx.notify();
        });
    }

    fn stop_active_tasks(&mut self, cx: &mut Context<Self>) {
        let cancels = Arc::clone(&cx.global::<AppState>().cancellations);
        cancels.cancel_slot(&TaskSlot::ActiveBuild);
        cancels.cancel_slot(&TaskSlot::ActiveDeploy);
        self.stop_syslog(cx);
    }

    fn capability_row(
        theme: &crate::app::theme::Theme,
        fonts: &crate::app::theme::Fonts,
        label: &'static str,
        detail: &'static str,
        available: bool,
    ) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(22.0))
            .font(fonts.ui(FontWeight::NORMAL))
            .text_size(px(11.5))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .size(px(5.5))
                            .rounded_full()
                            .bg(if available {
                                theme.success
                            } else {
                                theme.text_muted
                            }),
                    )
                    .child(
                        div()
                            .text_color(if available {
                                theme.text_secondary
                            } else {
                                theme.text_muted
                            })
                            .child(label),
                    ),
            )
            .child(
                div()
                    .font(fonts.tabular(FontWeight::NORMAL))
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child(detail),
            )
    }
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.window_close_hooked {
            self.window_close_hooked = true;
            let ws = cx.entity().clone();
            window.on_window_should_close(cx, move |window, cx| {
                ws.update(cx, |this, cx| this.should_allow_close(window, cx))
            });
        }
        // Cache latest geometry in memory so Ctrl+Q and titlebar close save exact size/state.
        let cur_sz = window.bounds().size;
        let cur_max = window.is_maximized();
        let (prev_w, prev_h) = self
            .last_window_bounds
            .map_or((f32::from(cur_sz.width), f32::from(cur_sz.height)), |(w, h, _)| (w, h));
        self.last_window_bounds = Some(if cur_max {
            (prev_w, prev_h, true)
        } else {
            (f32::from(cur_sz.width), f32::from(cur_sz.height), false)
        });
        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };
        let caps = &self.env_caps;

        let body = if let Some(proj_path) = self.open_project.clone() {
            let proj_name = proj_path
                .as_path()
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| proj_path.to_lossy_string());

            div()
                .flex_1()
                .flex()
                .min_h_0()
                .overflow_hidden()
                .when(self.sidebar_visible, |el| {
                    el.child(
                        div()
                            .w(px(self.sidebar_width))
                            .h_full()
                            .flex_shrink_0()
                            .bg(theme.bg_sidebar)
                            .p(px(theme.padding))
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .h(px(26.0))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .border_b_1()
                                            .border_color(theme.border_hairline)
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font(fonts.ui(FontWeight::SEMIBOLD))
                                                    .text_size(px(12.5))
                                                    .text_color(theme.text_primary)
                                                    .child(proj_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .id("sidebar-refresh-btn")
                                                    .size(px(22.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded(px(4.0))
                                                    .hover(move |s| s.bg(theme.bg_hover))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.sidebar_tree
                                                            .update(cx, |st, cx| st.refresh(cx));
                                                    }))
                                                    .child(icon(
                                                        Icon::Refresh,
                                                        12.0,
                                                        theme.text_muted,
                                                    )),
                                            ),
                                    )
                                    .child(self.sidebar_tree.clone()),
                            )
                            .child(
                                div()
                                    .pt(px(10.0))
                                    .px(px(8.0))
                                    .border_t_1()
                                    .border_color(theme.border_hairline)
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(div().pb(px(4.0)).child(SectionLabel::new("Environment")))
                                    .child({
                                        use crate::config::models::SigningBackend;
                                        let active_backend =
                                            cx.global::<AppState>().config.signing_backend;
                                        let cz_compiled = crate::signing::is_czsign_compiled();
                                        let effective_backend = if cz_compiled {
                                            active_backend
                                        } else {
                                            SigningBackend::Zsign
                                        };
                                        let ready = match effective_backend {
                                            SigningBackend::Czsign => true,
                                            SigningBackend::Zsign => caps.has_zsign,
                                        };
                                        let dot = if ready {
                                            theme.success
                                        } else {
                                            theme.text_muted
                                        };
                                        let hover = theme.bg_hover;
                                        let has_zsign = caps.has_zsign;
                                        let pill = if cz_compiled {
                                            let cz_on = effective_backend == SigningBackend::Czsign;
                                            let z_on = effective_backend == SigningBackend::Zsign;
                                            div()
                                                .flex()
                                                .items_center()
                                                .h(px(22.0))
                                                .p(px(2.0))
                                                .gap(px(2.0))
                                                .rounded(theme.radius_sm())
                                                .bg(theme.bg_badge)
                                                .child(
                                                    div()
                                                        .id("env-signer-czsign")
                                                        .h(px(18.0))
                                                        .px(px(7.0))
                                                        .flex()
                                                        .items_center()
                                                        .rounded(px(4.0))
                                                        .bg(if cz_on {
                                                            theme.bg_selected.into()
                                                        } else {
                                                            gpui::Hsla::transparent_black()
                                                        })
                                                        .hover(move |s| s.bg(hover))
                                                        .font(fonts.ui(FontWeight::MEDIUM))
                                                        .text_size(px(10.5))
                                                        .text_color(if cz_on {
                                                            theme.text_primary
                                                        } else {
                                                            theme.text_muted
                                                        })
                                                        .cursor_pointer()
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            cx.global_mut::<AppState>()
                                                                .set_signing_backend(
                                                                    SigningBackend::Czsign,
                                                                );
                                                            this.toast_host.update(cx, |h, cx| {
                                                                h.push(
                                                                    ToastMessage {
                                                                        id: 0,
                                                                        kind: ToastKind::Info,
                                                                        title: "Signer: CZsign"
                                                                            .to_owned(),
                                                                        detail: Some(
                                                                            "In-process C++17 bridge"
                                                                                .to_owned(),
                                                                        ),
                                                                    },
                                                                    cx,
                                                                );
                                                            });
                                                            cx.notify();
                                                        }))
                                                        .child("CZsign"),
                                                )
                                                .child(
                                                    div()
                                                        .id("env-signer-zsign")
                                                        .h(px(18.0))
                                                        .px(px(7.0))
                                                        .flex()
                                                        .items_center()
                                                        .rounded(px(4.0))
                                                        .bg(if z_on {
                                                            theme.bg_selected.into()
                                                        } else {
                                                            gpui::Hsla::transparent_black()
                                                        })
                                                        .hover(move |s| s.bg(hover))
                                                        .font(fonts.ui(FontWeight::MEDIUM))
                                                        .text_size(px(10.5))
                                                        .text_color(if z_on {
                                                            if has_zsign {
                                                                theme.text_primary
                                                            } else {
                                                                theme.caution
                                                            }
                                                        } else {
                                                            theme.text_muted
                                                        })
                                                        .cursor_pointer()
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                cx.global_mut::<AppState>()
                                                                    .set_signing_backend(
                                                                        SigningBackend::Zsign,
                                                                    );
                                                                this.toast_host.update(
                                                                    cx,
                                                                    |h, cx| {
                                                                        h.push(
                                                                            ToastMessage {
                                                                                id: 0,
                                                                                kind: if has_zsign {
                                                                                    ToastKind::Info
                                                                                } else {
                                                                                    ToastKind::Warning
                                                                                },
                                                                                title: "Signer: zsign"
                                                                                    .to_owned(),
                                                                                detail: Some(
                                                                                    if has_zsign {
                                                                                        "External zsign CLI"
                                                                                    } else {
                                                                                        "zsign binary not found in PATH"
                                                                                    }
                                                                                    .to_owned(),
                                                                                ),
                                                                            },
                                                                            cx,
                                                                        );
                                                                    },
                                                                );
                                                                cx.notify();
                                                            },
                                                        ))
                                                        .child("zsign"),
                                                )
                                                .into_any_element()
                                        } else {
                                            div()
                                                .font(fonts.mono(FontWeight::NORMAL))
                                                .text_size(px(11.0))
                                                .text_color(theme.text_muted)
                                                .child(if has_zsign { "ready" } else { "missing" })
                                                .into_any_element()
                                        };

                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .h(px(26.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(7.0))
                                                    .child(
                                                        div().size(px(5.0)).rounded_full().bg(dot),
                                                    )
                                                    .child(
                                                        div()
                                                            .font(fonts.ui(FontWeight::NORMAL))
                                                            .text_size(px(12.0))
                                                            .text_color(theme.text_secondary)
                                                            .child("Signer"),
                                                    ),
                                            )
                                            .child(pill)
                                    })
                                    .child(Self::capability_row(
                                        &theme,
                                        &fonts,
                                        "KVM",
                                        if caps.kvm_writable { "rw" } else { "none" },
                                        caps.has_kvm && caps.kvm_writable,
                                    ))
                                    .child(Self::capability_row(
                                        &theme,
                                        &fonts,
                                        "QEMU",
                                        if caps.has_qemu { "ready" } else { "missing" },
                                        caps.has_qemu,
                                    ))
                                    .child(Self::capability_row(
                                        &theme,
                                        &fonts,
                                        "xtool",
                                        if caps.has_xtool { "ready" } else { "absent" },
                                        caps.has_xtool,
                                    ))
                                    .child(Self::capability_row(
                                        &theme,
                                        &fonts,
                                        "Theos",
                                        if caps.has_theos { "ready" } else { "absent" },
                                        caps.has_theos,
                                    ))
                                    .child(Self::capability_row(
                                        &theme,
                                        &fonts,
                                        "Bazel",
                                        if caps.has_bazel { "ready" } else { "absent" },
                                        caps.has_bazel,
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id("resize-sidebar")
                            .w(px(5.0))
                            .h_full()
                            .flex_shrink_0()
                            .cursor_col_resize()
                            .flex()
                            .justify_center()
                            .hover(|s| s.bg(gpui::Hsla::from(theme.accent).opacity(0.28)))
                            .bg(if self.resize_drag.is_some_and(|(t, _, _)| t == ResizeTarget::Sidebar) {
                                gpui::Hsla::from(theme.accent).opacity(0.55)
                            } else {
                                gpui::Hsla::transparent_black()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                                    this.resize_drag = Some((
                                        ResizeTarget::Sidebar,
                                        f32::from(ev.position.x),
                                        this.sidebar_width,
                                    ));
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            )
                            .child(div().w(px(1.0)).h_full().bg(theme.border_hairline)),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .overflow_hidden()
                        .child(self.tab_bar.clone())
                        .child(if let Some(ref editor) = self.editor_view {
                            if let Some(ref split) = self.split_editor_view {
                                div()
                                    .flex_1()
                                    .flex()
                                    .min_h_0()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_h_0()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .child(editor.clone()),
                                    )
                                    .child(
                                        div()
                                            .w(px(1.0))
                                            .h_full()
                                            .flex_shrink_0()
                                            .bg(theme.border_hairline),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_h_0()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .child(split.clone()),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_hidden()
                                    .child(editor.clone())
                                    .into_any_element()
                            }
                        } else {
                            let hint_row = |label: &'static str, keys: &'static str| {
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .w(px(240.0))
                                    .h(px(26.0))
                                    .child(
                                        div()
                                            .font(fonts.ui(FontWeight::NORMAL))
                                            .text_size(px(12.0))
                                            .text_color(theme.text_muted)
                                            .child(label),
                                    )
                                    .child(Keycap::new(keys))
                            };
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(16.0))
                                .bg(theme.bg_canvas)
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .size(px(40.0))
                                                .rounded(px(9.0))
                                                .overflow_hidden()
                                                .opacity(0.85)
                                                .child(
                                                    gpui::img(crate::assets::APP_ICON_RESOURCE)
                                                        .size_full(),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .font(fonts.ui(FontWeight::MEDIUM))
                                                .text_size(px(14.5))
                                                .text_color(theme.text_primary)
                                                .child(proj_name),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(hint_row("Open file", "Ctrl+P"))
                                        .child(hint_row("Toggle sidebar", "Ctrl+B"))
                                        .child(hint_row("Toggle panel", "Ctrl+J"))
                                        .child(hint_row("Run project", "Ctrl+R"))
                                        .child(hint_row("Settings", "Ctrl+,")),
                                )
                                .into_any_element()
                        })
                        .when(self.bottom_panel_visible, |el| {
                            let bp_h = self.bottom_panel_height;
                            let active = self.resize_drag.is_some_and(|(t, _, _)| t == ResizeTarget::Bottom);
                            el.child(
                                div()
                                    .id("resize-bottom-proj")
                                    .h(px(5.0))
                                    .w_full()
                                    .flex_shrink_0()
                                    .cursor_row_resize()
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .hover(|s| s.bg(gpui::Hsla::from(theme.accent).opacity(0.28)))
                                    .bg(if active {
                                        gpui::Hsla::from(theme.accent).opacity(0.55)
                                    } else {
                                        gpui::Hsla::transparent_black()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                                            this.resize_drag = Some((
                                                ResizeTarget::Bottom,
                                                f32::from(ev.position.y),
                                                this.bottom_panel_height,
                                            ));
                                            cx.notify();
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .child(div().h(px(1.0)).w_full().bg(theme.border_strong)),
                            )
                            .child(
                                div()
                                    .h(px(bp_h))
                                    .w_full()
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .child(self.bottom_panel.clone()),
                            )
                        }),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .min_h_0()
                .overflow_hidden()
                .child(self.welcome_view.clone())
                .when(self.welcome_syslog_open && self.bottom_panel_visible, |el| {
                    let bp_h = self.bottom_panel_height;
                    let active = self.resize_drag.is_some_and(|(t, _, _)| t == ResizeTarget::Bottom);
                    el.child(
                        div()
                            .id("resize-bottom-welcome")
                            .h(px(5.0))
                            .w_full()
                            .flex_shrink_0()
                            .cursor_row_resize()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .hover(|s| s.bg(gpui::Hsla::from(theme.accent).opacity(0.28)))
                            .bg(if active {
                                gpui::Hsla::from(theme.accent).opacity(0.55)
                            } else {
                                gpui::Hsla::transparent_black()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                                    this.resize_drag = Some((
                                        ResizeTarget::Bottom,
                                        f32::from(ev.position.y),
                                        this.bottom_panel_height,
                                    ));
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            )
                            .child(div().h(px(1.0)).w_full().bg(theme.border_strong)),
                    )
                    .child(
                        div()
                            .h(px(bp_h))
                            .w_full()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child(self.bottom_panel.clone()),
                    )
                })
                .into_any_element()
        };

        div()
            .track_focus(&self.focus_handle)
            .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, _, cx| {
                let Some((target, start_pos, start_size)) = this.resize_drag else {
                    return;
                };
                match target {
                    ResizeTarget::Sidebar => {
                        let delta = f32::from(ev.position.x) - start_pos;
                        this.sidebar_width = (start_size + delta).clamp(160.0, 520.0);
                    }
                    ResizeTarget::Bottom => {
                        let delta = start_pos - f32::from(ev.position.y);
                        this.bottom_panel_height = (start_size + delta).clamp(110.0, 620.0);
                    }
                    ResizeTarget::Right => {
                        let delta = start_pos - f32::from(ev.position.x);
                        this.right_panel_width = (start_size + delta).clamp(240.0, 820.0);
                    }
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.resize_drag.take().is_some() {
                        this.persist_layout_state(None, cx);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.resize_drag.take().is_some() {
                        this.persist_layout_state(None, cx);
                        cx.notify();
                    }
                }),
            )
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.bg_canvas)
            .font(fonts.ui(FontWeight::NORMAL))
            .text_color(theme.text_primary)
            .on_action(cx.listener(|this, _: &Quit, _, cx| {
                this.request_quit(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleBottomPanel, _, cx| {
                this.bottom_panel_visible = !this.bottom_panel_visible;
                if this.open_project.is_none() && this.bottom_panel_visible {
                    this.welcome_syslog_open = true;
                }
                this.sync_status_bar_chrome(cx);
                this.persist_layout_state(None, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.toggle_sidebar(cx);
            }))
            .on_action(cx.listener(|this, _: &CycleBuildProfile, _, cx| {
                this.cycle_profile(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSyslog, _, cx| {
                this.toggle_syslog(cx);
            }))
            .on_action(cx.listener(|this, _: &RefreshDevices, _, cx| {
                this.refresh_devices(cx);
            }))
            .on_action(cx.listener(|this, _: &RunProject, _, cx| {
                this.handle_run_clicked(cx);
            }))
            .on_action(cx.listener(|this, _: &StopActiveTask, _, cx| {
                this.stop_active_tasks(cx);
            }))
            .on_action(cx.listener(|this, _: &ClearActiveLog, _, cx| {
                this.bottom_panel.update(cx, |bp, cx| {
                    if let Some(console) = bp.active_console() {
                        console.update(cx, |c, cx| c.clear(cx));
                    } else if bp.active_tab == BottomTab::VmSsh {
                        bp.ssh_console.update(cx, |sc, cx| sc.clear(cx));
                    } else {
                        bp.diagnostics.update(cx, |d, cx| d.clear(cx));
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
                this.open_settings_modal(cx);
            }))
            .on_action(cx.listener(|this, _: &NewProject, _, cx| {
                // Keyboard-triggered overlay opens instantaneously (zero animation delay).
                this.open_new_project_modal(ProjectTemplate::XtoolSwiftUI, false, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenProject, _, cx| {
                this.prompt_open_folder(cx);
            }))
            .on_action(cx.listener(|this, _: &BackToWelcome, _, cx| {
                this.close_project(cx);
            }))
            .on_action(cx.listener(|this, _: &SaveFile, _, cx| {
                this.save_active_document(cx);
            }))
            .on_action(cx.listener(|this, _: &CloseActiveTab, _, cx| {
                if let Some(id) = this.active_doc {
                    this.close_document(id, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleCommandPalette, _, cx| {
                this.toggle_command_palette(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleProjectSearch, _, cx| {
                this.open_project_search_palette(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleGoToSymbol, _, cx| {
                this.open_symbols_palette(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenGitModal, _, cx| {
                this.open_git_modal(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSplitEditor, _, cx| {
                this.toggle_split_editor(cx);
            }))
            .on_action(cx.listener(|this, _: &DismissOverlay, _, cx| {
                // Keep Escape forwarded to macOS while the embedded VNC screen is open.
                if this.vnc_view.is_some() {
                    return;
                }
                let dismissed_editor = this
                    .editor_view
                    .as_ref()
                    .is_some_and(|ev| ev.update(cx, |v, cx| v.dismiss_popups(cx)));
                if dismissed_editor {
                    return;
                }
                if this.quit_confirm_open && !this.stopping_for_quit {
                    this.quit_confirm_open = false;
                    cx.notify();
                    return;
                }
                if this.build_flags_modal_open {
                    this.build_flags_modal_open = false;
                    this.build_flags_input = None;
                    cx.notify();
                    return;
                }
                if this.command_palette.take().is_some()
                    || this.git_modal.take().is_some()
                    || this.signing_modal.take().is_some()
                    || this.vm_panel.take().is_some()
                    || this.wsl_wizard.take().is_some()
                    || this.new_project_modal.take().is_some()
                {
                    cx.notify();
                } else {
                    this.device_picker.update(cx, |dp, cx| {
                        if dp.open {
                            dp.open = false;
                            cx.notify();
                        }
                    });
                }
            }))
            .child(self.toolbar.clone())
            .child(
                div()
                    .flex_1()
                    .flex()
                    .min_h_0()
                    .overflow_hidden()
                    .child(body)
                    .when_some(self.simulator_view.clone(), |el, sim| {
                        let rw = self.right_panel_width;
                        let active = self.resize_drag.is_some_and(|(t, _, _)| t == ResizeTarget::Right);
                        el.child(
                            div()
                                .id("resize-right-sim")
                                .w(px(5.0))
                                .h_full()
                                .flex_shrink_0()
                                .cursor_col_resize()
                                .flex()
                                .justify_center()
                                .hover(|s| s.bg(gpui::Hsla::from(theme.accent).opacity(0.28)))
                                .bg(if active {
                                    gpui::Hsla::from(theme.accent).opacity(0.55)
                                } else {
                                    gpui::Hsla::transparent_black()
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                                        this.resize_drag = Some((
                                            ResizeTarget::Right,
                                            f32::from(ev.position.x),
                                            this.right_panel_width,
                                        ));
                                        cx.notify();
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(div().w(px(1.0)).h_full().bg(theme.border_hairline)),
                        )
                        .child(
                            div()
                                .w(px(rw))
                                .h_full()
                                .flex_shrink_0()
                                .overflow_hidden()
                                .child(sim),
                        )
                    })
                    .when_some(self.wda_view.clone(), |el, wda| {
                        let rw = self.right_panel_width;
                        let active = self.resize_drag.is_some_and(|(t, _, _)| t == ResizeTarget::Right);
                        el.child(
                            div()
                                .id("resize-right-wda")
                                .w(px(5.0))
                                .h_full()
                                .flex_shrink_0()
                                .cursor_col_resize()
                                .flex()
                                .justify_center()
                                .hover(|s| s.bg(gpui::Hsla::from(theme.accent).opacity(0.28)))
                                .bg(if active {
                                    gpui::Hsla::from(theme.accent).opacity(0.55)
                                } else {
                                    gpui::Hsla::transparent_black()
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                                        this.resize_drag = Some((
                                            ResizeTarget::Right,
                                            f32::from(ev.position.x),
                                            this.right_panel_width,
                                        ));
                                        cx.notify();
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(div().w(px(1.0)).h_full().bg(theme.border_hairline)),
                        )
                        .child(
                            div()
                                .w(px(rw))
                                .h_full()
                                .flex_shrink_0()
                                .overflow_hidden()
                                .child(wda),
                        )
                    }),
            )
            .child(self.status_bar.clone())
            .when_some(self.new_project_modal.clone(), |el, modal| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(modal),
                )
            })
            .when_some(self.signing_modal.clone(), |el, modal| el.child(modal))
            .when_some(self.vm_panel.clone(), |el, panel| el.child(panel))
            .when_some(self.vnc_view.clone(), |el, view| el.child(view))
            .when_some(self.wsl_wizard.clone(), |el, modal| el.child(modal))
            .when_some(self.command_palette.clone(), |el, pal| el.child(pal))
            .when_some(self.git_modal.clone(), |el, modal| el.child(modal))
            .when(self.build_flags_modal_open, |el| {
                let ws_cancel = cx.entity().clone();
                let ws_save = cx.entity().clone();
                let input = self.build_flags_input.clone();
                el.child(
                    div()
                        .id("build-flags-scrim")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(theme.bg_scrim)
                        .child(
                            div()
                                .id("build-flags-card")
                                .occlude()
                                .flex()
                                .flex_col()
                                .w(px(460.0))
                                .p(px(18.0))
                                .gap(px(12.0))
                                .rounded(theme.radius_lg())
                                .bg(theme.bg_overlay)
                                .border_1()
                                .border_color(theme.border_strong)
                                .shadow(theme.shadow_overlay())
                                .child(
                                    div()
                                        .font(fonts.ui(FontWeight::MEDIUM))
                                        .text_size(px(13.5))
                                        .text_color(theme.text_primary)
                                        .child("Extra Build Arguments"),
                                )
                                .child(
                                    div()
                                        .font(fonts.ui(FontWeight::NORMAL))
                                        .text_size(px(11.5))
                                        .text_color(theme.text_muted)
                                        .child("Space-separated flags saved to .kyoide/project.toml."),
                                )
                                .when_some(input, |card, inp| card.child(inp))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .gap(px(8.0))
                                        .child(
                                            crate::ui::components::Button::new("flags-cancel")
                                                .label("Cancel")
                                                .on_click(move |_, _, cx| {
                                                    ws_cancel.update(cx, |ws, cx| {
                                                        ws.build_flags_modal_open = false;
                                                        ws.build_flags_input = None;
                                                        cx.notify();
                                                    });
                                                }),
                                        )
                                        .child(
                                            crate::ui::components::Button::new("flags-save")
                                                .label("Save")
                                                .variant(
                                                    crate::ui::components::ButtonVariant::Primary,
                                                )
                                                .on_click(move |_, _, cx| {
                                                    ws_save.update(cx, |ws, cx| {
                                                        ws.save_build_flags_modal(cx);
                                                    });
                                                }),
                                        ),
                                ),
                        ),
                )
            })
            .when(self.quit_confirm_open, |el| {
                let stopping = self.stopping_for_quit;
                let ws_cancel = cx.entity().clone();
                let ws_keep = cx.entity().clone();
                let ws_stop = cx.entity().clone();
                el.child(
                    div()
                        .id("quit-confirm-scrim")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(theme.bg_scrim)
                        .child(
                            div()
                                .id("quit-confirm-card")
                                .occlude()
                                .flex()
                                .flex_col()
                                .w(px(440.0))
                                .p(px(20.0))
                                .gap(px(14.0))
                                .rounded(theme.radius_lg())
                                .bg(theme.bg_overlay)
                                .border_1()
                                .border_color(theme.border_strong)
                                .shadow(theme.shadow_overlay())
                                .child(
                                    div()
                                        .font(fonts.ui(FontWeight::MEDIUM))
                                        .text_size(px(14.0))
                                        .text_color(theme.text_primary)
                                        .child("Quit KyoIDE"),
                                )
                                .child(
                                    div()
                                        .font(fonts.ui(FontWeight::NORMAL))
                                        .text_size(px(12.5))
                                        .text_color(theme.text_secondary)
                                        .child(if stopping {
                                            "Shutting down macOS VM cleanly before exiting..."
                                        } else {
                                            "Anathema macOS VM is still running. Shut it down cleanly or keep it running in the background?"
                                        }),
                                )
                                .child(
                                    div()
                                        .pt(px(4.0))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.0))
                                        .child(
                                            crate::ui::components::Button::new("quit-cancel")
                                                .label("Cancel")
                                                .disabled(stopping)
                                                .on_click(move |_, _, cx| {
                                                    ws_cancel.update(cx, |ws, cx| {
                                                        ws.quit_confirm_open = false;
                                                        cx.notify();
                                                    });
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .gap(px(8.0))
                                                .child(
                                                    crate::ui::components::Button::new("quit-keep")
                                                        .label("Keep running")
                                                        .disabled(stopping)
                                                        .on_click(move |_, _, cx| {
                                                            ws_keep.update(cx, |ws, cx| {
                                                                ws.quit_keeping_vm(cx);
                                                            });
                                                        }),
                                                )
                                                .child(
                                                    crate::ui::components::Button::new("quit-stop-vm")
                                                        .label(if stopping {
                                                            "Shutting down"
                                                        } else {
                                                            "Shut down VM"
                                                        })
                                                        .variant(
                                                            crate::ui::components::ButtonVariant::Primary,
                                                        )
                                                        .disabled(stopping)
                                                        .on_click(move |_, _, cx| {
                                                            ws_stop.update(cx, |ws, cx| {
                                                                ws.shutdown_vm_and_quit(cx);
                                                            });
                                                        }),
                                                ),
                                        ),
                                ),
                        ),
                )
            })
            .child(
                div()
                    .absolute()
                    .right(px(14.0))
                    .bottom(px(34.0))
                    .child(self.toast_host.clone()),
            )
    }
}
