use gpui::actions;

actions!(
    kyo_ide,
    [
        Quit,
        RefreshDevices,
        ToggleSyslog,
        ClearActiveLog,
        ToggleBottomPanel,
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
    ]
);
