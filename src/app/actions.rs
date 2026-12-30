use gpui::actions;

actions!(
    kyo_ide,
    [
        Quit,
        RefreshDevices,
        ToggleSyslog,
        ClearActiveLog,
        ToggleBottomPanel,
        ToggleSidebar,
        CycleBuildProfile,
        RunProject,
        StopActiveTask,
        OpenSettings,
        NewProject,
        OpenProject,
        BackToWelcome,
        DismissOverlay,
        SaveFile,
        CloseActiveTab,
        ToggleCommandPalette,
        ToggleProjectSearch,
        ToggleGoToSymbol,
        ToggleSplitEditor,
        OpenGitModal,
    ]
);
