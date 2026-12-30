use gpui::{App, KeyBinding};

use crate::app::actions::{
    ClearActiveLog, CloseActiveTab, CycleBuildProfile, DismissOverlay, NewProject, OpenProject,
    OpenSettings, Quit, RefreshDevices, RunProject, SaveFile, StopActiveTask, ToggleBottomPanel,
    ToggleCommandPalette, ToggleGoToSymbol, ToggleProjectSearch, ToggleSidebar,
    ToggleSplitEditor, ToggleSyslog, OpenGitModal,
};

pub fn register_default_keybindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("ctrl-j", ToggleBottomPanel, None),
        KeyBinding::new("ctrl-r", RunProject, None),
        KeyBinding::new("ctrl-.", StopActiveTask, None),
        KeyBinding::new("ctrl-shift-d", RefreshDevices, None),
        KeyBinding::new("ctrl-shift-l", ToggleSyslog, None),
        KeyBinding::new("ctrl-k", ClearActiveLog, None),
        KeyBinding::new("ctrl-shift-b", CycleBuildProfile, None),
        KeyBinding::new("ctrl-shift-n", NewProject, None),
        KeyBinding::new("ctrl-o", OpenProject, None),
        KeyBinding::new("ctrl-s", SaveFile, None),
        KeyBinding::new("ctrl-w", CloseActiveTab, None),
        KeyBinding::new("ctrl-p", ToggleCommandPalette, None),
        KeyBinding::new("ctrl-shift-p", ToggleCommandPalette, None),
        KeyBinding::new("ctrl-shift-f", ToggleProjectSearch, None),
        KeyBinding::new("ctrl-shift-o", ToggleGoToSymbol, None),
        KeyBinding::new("ctrl-shift-g", OpenGitModal, None),
        KeyBinding::new("ctrl-\\", ToggleSplitEditor, None),
        KeyBinding::new("escape", DismissOverlay, None),
    ]);
}
