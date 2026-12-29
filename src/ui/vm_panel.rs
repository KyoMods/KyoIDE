use std::path::Path;

use gpui::prelude::FluentBuilder;
use gpui::{
    Context, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::app::app_state::AppState;
use crate::ui::components::{Button, ButtonVariant, MetaRow, SectionLabel};
use crate::ui::icon::Icon;
use crate::vm::auto_setup::{detect_host_hardware, vm_config_is_bootable};
use crate::vm::controller::{
    AnathemaVmConfig, MIN_VM_CORES, MIN_VM_DISK_GB, MIN_VM_MEMORY_GB, VmLifecycleState,
};

#[derive(Debug, Clone)]
pub enum VmPanelEvent {
    Close,
    DownloadAnathema,
    AutoSetup,
    BootVnc,
    OpenScreen,
    OpenSimulator,
    OpenSsh,
    ConfirmMacosInstalled,
    CopySshCommand,
    CheckSsh,
    PickXcodeXip,
    InstallXcode,
    CopyBazelCommand,
    InstallBazel,
    CreateDiskImage,
    SetCores(u32),
    SetMemoryGb(u32),
    SetDiskSizeGb(u32),
    StartVm,
    StopVm,
    ProbeKvm,
}

const CORE_PRESETS: [u32; 4] = [4, 6, 8, 12];
const RAM_PRESETS: [u32; 5] = [8, 12, 16, 24, 32];
const DISK_PRESETS: [u32; 5] = [120, 128, 160, 200, 256];

pub struct VmPanelView {
    pub state: VmLifecycleState,
    pub kvm_summary: Option<String>,
    pub has_kvm: bool,
    pub vm_alive: bool,
    pub ssh_ok: Option<bool>,
    pub license_pending: bool,
    pub notice: Option<String>,
    pub detected_xip: Option<String>,
    pub bazel_version: Option<String>,
    pub busy: bool,
}

impl Default for VmPanelView {
    fn default() -> Self {
        Self::new(VmLifecycleState::Stopped, false, false)
    }
}

impl VmPanelView {
    pub fn new(state: VmLifecycleState, has_kvm: bool, vm_alive: bool) -> Self {
        Self {
            state,
            kvm_summary: None,
            has_kvm,
            vm_alive,
            ssh_ok: None,
            license_pending: false,
            notice: None,
            detected_xip: None,
            bazel_version: None,
            busy: false,
        }
    }
}

impl EventEmitter<VmPanelEvent> for VmPanelView {}

impl Render for VmPanelView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts, vm_cfg) = {
            let s = cx.global::<AppState>();
            (s.theme, s.fonts.clone(), s.config.vm.clone())
        };
        let host = detect_host_hardware();
        let hover: Hsla = theme.bg_hover.into();

        let entity = cx.entity().clone();
        let entity_dl = entity.clone();
        let entity_auto = entity.clone();
        let entity_boot_vnc = entity.clone();
        let entity_screen = entity.clone();
        let entity_sim = entity.clone();
        let entity_open_ssh = entity.clone();
        let entity_confirm = entity.clone();
        let entity_copy_ssh = entity.clone();
        let entity_check_ssh = entity.clone();
        let entity_pick_xip = entity.clone();
        let entity_inst_xcode = entity.clone();
        let entity_copy_bazel = entity.clone();
        let entity_inst_bazel = entity.clone();
        let entity_mkdisk = entity.clone();
        let entity_start = entity.clone();
        let entity_stop = entity.clone();
        let entity_probe = entity.clone();

        let cfg_preview = vm_cfg.clone().unwrap_or_else(AnathemaVmConfig::default);
        let bootable = vm_cfg.as_ref().is_some_and(vm_config_is_bootable);
        let has_installer = cfg_preview
            .installer_image_path
            .as_deref()
            .is_some_and(|p| Path::new(p).is_file());
        let running = self.vm_alive
            || matches!(
                self.state,
                VmLifecycleState::Running { .. }
                    | VmLifecycleState::WaitingForSsh { .. }
                    | VmLifecycleState::StartingQemu { .. }
            );
        let status_label = if self.vm_alive && matches!(self.state, VmLifecycleState::Stopped) {
            "Running (VNC :5900)".to_owned()
        } else {
            self.state.label()
        };
        let kvm_label = self.kvm_summary.clone().unwrap_or_else(|| {
            if self.has_kvm {
                "/dev/kvm ready".to_owned()
            } else {
                "Unavailable".to_owned()
            }
        });
        let xcode_value = if cfg_preview.xcode_installed {
            "Installed".to_owned()
        } else if let Some(ref xip) = self.detected_xip {
            format!("Selected ({xip})")
        } else {
            "Not installed".to_owned()
        };
        let bazel_installed = self.bazel_version.is_some();
        let bazel_value = self
            .bazel_version
            .clone()
            .unwrap_or_else(|| "Not installed".to_owned());
        let macos_installed = cfg_preview.macos_installed;
        let has_xip = self.detected_xip.is_some();
        let ssh_verified = self.ssh_ok == Some(true);
        let ssh_ready = cfg_preview.ssh_configured
            || cfg_preview.xcode_installed
            || ssh_verified;
        let disk_display_gb = if bootable {
            std::fs::metadata(&cfg_preview.disk_image_path)
                .ok()
                .map(|m| (m.len() / (1024 * 1024 * 1024)) as u32)
                .filter(|&gb| gb > 0)
                .unwrap_or(cfg_preview.disk_size_gb)
        } else {
            cfg_preview.disk_size_gb
        };
        let ssh_status = match self.ssh_ok {
            Some(true) => format!("Connected ({})", cfg_preview.ssh_user),
            Some(false) => "Offline — paste SSH cmd in macOS Terminal".to_owned(),
            None if ssh_ready => format!("Configured ({})", cfg_preview.ssh_user),
            None => format!("Not configured ({})", cfg_preview.ssh_user),
        };
        let notice_text = self.notice.clone().or_else(|| {
            if bootable && !running && !ssh_ready {
                Some(
                    "SSH is not set up yet. Click Boot with screen, copy the SSH command, paste it in macOS Terminal, then click Check SSH."
                        .to_owned(),
                )
            } else if bootable && running && !cfg_preview.xcode_installed && !ssh_verified {
                Some(
                    "Click Check SSH to unlock Xcode .xip selection and install."
                        .to_owned(),
                )
            } else {
                None
            }
        });

        let hardware_section = if running {
            div()
                .flex()
                .flex_col()
                .child(
                    MetaRow::new(
                        "Allocated",
                        format!(
                            "{} vCPU · {} GB RAM · {} GB disk",
                            cfg_preview.cpu_cores, cfg_preview.memory_gb, disk_display_gb
                        ),
                    )
                    .undivided(),
                )
                .into_any_element()
        } else {
            let core_pills: Vec<_> = CORE_PRESETS
                .into_iter()
                .map(|c| {
                    let active = cfg_preview.cpu_cores == c;
                    let over_host = c > host.cpu_cores;
                    let ent = entity.clone();
                    div()
                        .id(("vm-cores", c as usize))
                        .h(px(26.0))
                        .px(px(10.0))
                        .flex()
                        .items_center()
                        .rounded(theme.radius_sm())
                        .bg(if active {
                            theme.bg_selected
                        } else {
                            theme.bg_badge
                        })
                        .hover(move |s| s.bg(hover))
                        .font(fonts.tabular(FontWeight::MEDIUM))
                        .text_size(px(11.5))
                        .text_color(if active {
                            theme.text_primary
                        } else if over_host {
                            theme.caution
                        } else {
                            theme.text_muted
                        })
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            ent.update(cx, |_, cx| cx.emit(VmPanelEvent::SetCores(c)));
                        })
                        .child(format!("{c} vCPU"))
                })
                .collect();

            let ram_pills: Vec<_> = RAM_PRESETS
                .into_iter()
                .map(|gb| {
                    let active = cfg_preview.memory_gb == gb;
                    let over_host = gb >= host.memory_gb;
                    let ent = entity.clone();
                    div()
                        .id(("vm-ram", gb as usize))
                        .h(px(26.0))
                        .px(px(10.0))
                        .flex()
                        .items_center()
                        .rounded(theme.radius_sm())
                        .bg(if active {
                            theme.bg_selected
                        } else {
                            theme.bg_badge
                        })
                        .hover(move |s| s.bg(hover))
                        .font(fonts.tabular(FontWeight::MEDIUM))
                        .text_size(px(11.5))
                        .text_color(if active {
                            theme.text_primary
                        } else if over_host {
                            theme.caution
                        } else {
                            theme.text_muted
                        })
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            ent.update(cx, |_, cx| cx.emit(VmPanelEvent::SetMemoryGb(gb)));
                        })
                        .child(format!("{gb} GB"))
                })
                .collect();

            let disk_pills: Vec<_> = DISK_PRESETS
                .into_iter()
                .map(|gb| {
                    let active = cfg_preview.disk_size_gb == gb;
                    let ent = entity.clone();
                    div()
                        .id(("vm-disk-sz", gb as usize))
                        .h(px(26.0))
                        .px(px(10.0))
                        .flex()
                        .items_center()
                        .rounded(theme.radius_sm())
                        .bg(if active {
                            theme.bg_selected
                        } else {
                            theme.bg_badge
                        })
                        .hover(move |s| s.bg(hover))
                        .font(fonts.tabular(FontWeight::MEDIUM))
                        .text_size(px(11.5))
                        .text_color(if active {
                            theme.text_primary
                        } else {
                            theme.text_muted
                        })
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            ent.update(cx, |_, cx| cx.emit(VmPanelEvent::SetDiskSizeGb(gb)));
                        })
                        .child(format!("{gb} GB"))
                })
                .collect();

            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(SectionLabel::new("Hardware"))
                        .child(
                            div()
                                .font(fonts.tabular(FontWeight::NORMAL))
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .child(format!(
                                    "Host {} cores · {} GB · min {MIN_VM_CORES} vCPU / {MIN_VM_MEMORY_GB} GB / {MIN_VM_DISK_GB} GB",
                                    host.cpu_cores, host.memory_gb
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            div()
                                .w(px(46.0))
                                .font(fonts.ui(FontWeight::NORMAL))
                                .text_size(px(12.0))
                                .text_color(theme.text_muted)
                                .child("CPU"),
                        )
                        .child(div().flex().gap(px(6.0)).children(core_pills)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            div()
                                .w(px(46.0))
                                .font(fonts.ui(FontWeight::NORMAL))
                                .text_size(px(12.0))
                                .text_color(theme.text_muted)
                                .child("RAM"),
                        )
                        .child(div().flex().gap(px(6.0)).children(ram_pills)),
                )
                .when(!bootable, |el| {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .w(px(46.0))
                                    .font(fonts.ui(FontWeight::NORMAL))
                                    .text_size(px(12.0))
                                    .text_color(theme.text_muted)
                                    .child("Disk"),
                            )
                            .child(div().flex().gap(px(6.0)).children(disk_pills)),
                    )
                })
                .when(bootable, |el| {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .w(px(46.0))
                                    .font(fonts.ui(FontWeight::NORMAL))
                                    .text_size(px(12.0))
                                    .text_color(theme.text_muted)
                                    .child("Disk"),
                            )
                            .child(
                                div()
                                    .font(fonts.tabular(FontWeight::NORMAL))
                                    .text_size(px(12.0))
                                    .text_color(theme.text_secondary)
                                    .child(format!("{disk_display_gb} GB (sparse image)")),
                            ),
                    )
                })
                .into_any_element()
        };

        let footer_buttons = if running {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    Button::new("vm-open-ssh")
                        .label(if self.license_pending {
                            "Accept license in SSH"
                        } else {
                            "Anathema SSH"
                        })
                        .disabled(!ssh_ready)
                        .on_click(move |_, _, cx| {
                            entity_open_ssh.update(cx, |_, cx| cx.emit(VmPanelEvent::OpenSsh));
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Button::new("vm-stop")
                                .label("Stop VM")
                                .on_click(move |_, _, cx| {
                                    entity_stop.update(cx, |_, cx| cx.emit(VmPanelEvent::StopVm));
                                }),
                        )
                        .child(
                            Button::new("vm-open-sim")
                                .label("Simulator")
                                .on_click(move |_, _, cx| {
                                    entity_sim
                                        .update(cx, |_, cx| cx.emit(VmPanelEvent::OpenSimulator));
                                }),
                        )
                        .child(
                            Button::new("vm-open-screen")
                                .label("Open screen")
                                .variant(ButtonVariant::Primary)
                                .on_click(move |_, _, cx| {
                                    entity_screen
                                        .update(cx, |_, cx| cx.emit(VmPanelEvent::OpenScreen));
                                }),
                        ),
                )
                .into_any_element()
        } else if !bootable {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .gap(px(8.0))
                        .child(
                            Button::new("vm-auto-setup")
                                .label("Auto setup")
                                .disabled(self.busy)
                                .on_click(move |_, _, cx| {
                                    entity_auto.update(cx, |_, cx| {
                                        cx.emit(VmPanelEvent::AutoSetup);
                                    });
                                }),
                        )
                        .child(
                            Button::new("vm-create-disk")
                                .label(format!("New {} GB disk", cfg_preview.disk_size_gb))
                                .on_click(move |_, _, cx| {
                                    entity_mkdisk.update(cx, |_, cx| {
                                        cx.emit(VmPanelEvent::CreateDiskImage);
                                    });
                                }),
                        ),
                )
                .child(
                    Button::new("vm-download-anathema")
                        .label(if self.busy {
                            "Downloading"
                        } else if has_installer {
                            "Open Settings to install"
                        } else {
                            "Download Anathema"
                        })
                        .variant(ButtonVariant::Primary)
                        .disabled(self.busy || has_installer)
                        .on_click(move |_, _, cx| {
                            entity_dl.update(cx, |_, cx| {
                                cx.emit(VmPanelEvent::DownloadAnathema);
                            });
                        }),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    Button::new("vm-probe")
                        .label("Probe KVM")
                        .on_click(move |_, _, cx| {
                            entity_probe.update(cx, |_, cx| cx.emit(VmPanelEvent::ProbeKvm));
                        }),
                )
                .child(if ssh_ready {
                    div()
                        .flex()
                        .gap(px(8.0))
                        .child(
                            Button::new("vm-boot-vnc")
                                .label("Boot with screen")
                                .on_click(move |_, _, cx| {
                                    entity_boot_vnc.update(cx, |_, cx| {
                                        cx.emit(VmPanelEvent::BootVnc);
                                    });
                                }),
                        )
                        .child(
                            Button::new("vm-start")
                                .label("Start headless")
                                .variant(ButtonVariant::Primary)
                                .on_click(move |_, _, cx| {
                                    entity_start.update(cx, |_, cx| {
                                        cx.emit(VmPanelEvent::StartVm);
                                    });
                                }),
                        )
                        .into_any_element()
                } else {
                    Button::new("vm-boot-vnc-primary")
                        .label("Boot with screen")
                        .variant(ButtonVariant::Primary)
                        .on_click(move |_, _, cx| {
                            entity_boot_vnc.update(cx, |_, cx| {
                                cx.emit(VmPanelEvent::BootVnc);
                            });
                        })
                        .into_any_element()
                })
                .into_any_element()
        };

        div()
            .id("vm-panel-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.bg_scrim)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                cx.emit(VmPanelEvent::Close);
            }))
            .child(
                div()
                    .id("vm-panel-card")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .w(px(580.0))
                    .rounded(theme.radius_lg())
                    .bg(theme.bg_overlay)
                    .border_1()
                    .border_color(theme.border_strong)
                    .shadow(theme.shadow_overlay())
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .h(px(48.0))
                            .px(px(16.0))
                            .border_b_1()
                            .border_color(theme.border_hairline)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .font(fonts.ui(FontWeight::MEDIUM))
                                            .text_size(px(13.5))
                                            .text_color(theme.text_primary)
                                            .child("Anathema VM"),
                                    )
                                    .child(
                                        div()
                                            .font(fonts.ui(FontWeight::NORMAL))
                                            .text_size(px(11.0))
                                            .text_color(theme.text_muted)
                                            .child("Shared across all projects · installer lives in Settings"),
                                    ),
                            )
                            .child(
                                Button::new("vm-close")
                                    .variant(ButtonVariant::Ghost)
                                    .icon(Icon::Close)
                                    .on_click(move |_, _, cx| {
                                        entity.update(cx, |_, cx| cx.emit(VmPanelEvent::Close));
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .p(px(20.0))
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .child(hardware_section)
                            .child(div().pt(px(2.0)).child(SectionLabel::new("Status")))
                            .child(MetaRow::new("VM", status_label).undivided())
                            .child(MetaRow::new("KVM", kvm_label))
                            .when(bootable, |el| el.child(MetaRow::new("SSH", ssh_status)))
                            .when(bootable, |el| el.child(MetaRow::new("Xcode", xcode_value)))
                            .when(bootable, |el| el.child(MetaRow::new("Bazel", bazel_value)))
                            .when(bootable && !cfg_preview.xcode_installed, |el| {
                                el.child(
                                    div()
                                        .pt(px(2.0))
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(8.0))
                                        .when(!macos_installed, |row| {
                                            row.child(
                                                Button::new("vm-confirm-macos")
                                                    .label("macOS installed")
                                                    .on_click(move |_, _, cx| {
                                                        entity_confirm.update(cx, |_, cx| {
                                                            cx.emit(
                                                                VmPanelEvent::ConfirmMacosInstalled,
                                                            );
                                                        });
                                                    }),
                                            )
                                        })
                                        .child(
                                            Button::new("vm-copy-ssh")
                                                .label("Copy SSH cmd")
                                                .on_click(move |_, _, cx| {
                                                    entity_copy_ssh.update(cx, |_, cx| {
                                                        cx.emit(VmPanelEvent::CopySshCommand);
                                                    });
                                                }),
                                        )
                                        .when(running, |row| {
                                            row.child(
                                                Button::new("vm-check-ssh")
                                                    .label("Check SSH")
                                                    .on_click(move |_, _, cx| {
                                                        entity_check_ssh.update(cx, |_, cx| {
                                                            cx.emit(VmPanelEvent::CheckSsh);
                                                        });
                                                    }),
                                            )
                                        })
                                        .child(
                                            Button::new("vm-pick-xip")
                                                .label("Select .xip...")
                                                .disabled(!ssh_verified || self.busy)
                                                .on_click(move |_, _, cx| {
                                                    entity_pick_xip.update(cx, |_, cx| {
                                                        cx.emit(VmPanelEvent::PickXcodeXip);
                                                    });
                                                }),
                                        )
                                        .child(
                                            Button::new("vm-inst-xcode")
                                                .label(if self.busy {
                                                    "Installing"
                                                } else {
                                                    "Install Xcode"
                                                })
                                                .disabled(
                                                    !ssh_verified
                                                        || !has_xip
                                                        || !running
                                                        || self.busy,
                                                )
                                                .on_click(move |_, _, cx| {
                                                    entity_inst_xcode.update(cx, |_, cx| {
                                                        cx.emit(VmPanelEvent::InstallXcode);
                                                    });
                                                }),
                                        ),
                                )
                            })
                            .when(bootable && !bazel_installed, |el| {
                                el.child(
                                    div()
                                        .pt(px(2.0))
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            Button::new("vm-copy-bazel")
                                                .label("Copy Bazel cmd")
                                                .on_click(move |_, _, cx| {
                                                    entity_copy_bazel.update(cx, |_, cx| {
                                                        cx.emit(VmPanelEvent::CopyBazelCommand);
                                                    });
                                                }),
                                        )
                                        .child(
                                            Button::new("vm-inst-bazel")
                                                .label(if self.busy {
                                                    "Installing"
                                                } else {
                                                    "Install Bazel"
                                                })
                                                .disabled(!ssh_ready || !running || self.busy)
                                                .on_click(move |_, _, cx| {
                                                    entity_inst_bazel.update(cx, |_, cx| {
                                                        cx.emit(VmPanelEvent::InstallBazel);
                                                    });
                                                }),
                                        ),
                                )
                            })
                            .when_some(notice_text, |el, msg| {
                                el.child(
                                    div()
                                        .font(fonts.ui(FontWeight::NORMAL))
                                        .text_size(px(11.5))
                                        .text_color(theme.text_muted)
                                        .child(msg),
                                )
                            })
                            .child(div().pt(px(6.0)).child(footer_buttons)),
                    ),
            )
    }
}
