use gpui::{Hsla, IntoElement, Styled, px, svg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Activity,
    AltArrowDown,
    Camera,
    Check,
    ChevronLeft,
    ChevronRight,
    Close,
    Code,
    Cpu,
    File,
    Folder,
    FolderOpen,
    Home,
    Layers,
    Lock,
    Magnifier,
    Minus,
    PanelBottom,
    PanelLeft,
    Play,
    Plus,
    Refresh,
    Settings,
    Smartphone,
    Square,
    Stop,
    Terminal,
    Trash,
    Usb,
    Volume,
    VolumeMute,
    Wifi,
}

impl Icon {
    pub fn path(self) -> &'static str {
        match self {
            Icon::Activity => "icons/activity.svg",
            Icon::AltArrowDown => "icons/alt-arrow-down.svg",
            Icon::Camera => "icons/camera.svg",
            Icon::Check => "icons/check.svg",
            Icon::ChevronLeft => "icons/chevron-left.svg",
            Icon::ChevronRight => "icons/chevron-right.svg",
            Icon::Close => "icons/close.svg",
            Icon::Code => "icons/code.svg",
            Icon::Cpu => "icons/cpu.svg",
            Icon::File => "icons/file.svg",
            Icon::Folder => "icons/folder.svg",
            Icon::FolderOpen => "icons/folder-open.svg",
            Icon::Home => "icons/home.svg",
            Icon::Layers => "icons/layers.svg",
            Icon::Lock => "icons/lock.svg",
            Icon::Magnifier => "icons/magnifier.svg",
            Icon::Minus => "icons/minus.svg",
            Icon::PanelBottom => "icons/panel-bottom.svg",
            Icon::PanelLeft => "icons/panel-left.svg",
            Icon::Play => "icons/play.svg",
            Icon::Plus => "icons/plus.svg",
            Icon::Refresh => "icons/refresh.svg",
            Icon::Settings => "icons/settings.svg",
            Icon::Smartphone => "icons/smartphone.svg",
            Icon::Square => "icons/square.svg",
            Icon::Stop => "icons/stop.svg",
            Icon::Terminal => "icons/terminal.svg",
            Icon::Trash => "icons/trash.svg",
            Icon::Usb => "icons/usb.svg",
            Icon::Volume => "icons/volume.svg",
            Icon::VolumeMute => "icons/volume-mute.svg",
            Icon::Wifi => "icons/wifi.svg",
        }
    }
}

pub fn icon(glyph: Icon, size: f32, color: impl Into<Hsla>) -> impl IntoElement {
    svg()
        .path(glyph.path())
        .flex_shrink_0()
        .size(px(size))
        .text_color(color.into())
}
