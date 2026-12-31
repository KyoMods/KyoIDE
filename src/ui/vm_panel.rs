use std::collections::HashSet;
use std::path::Path;

use gpui::prelude::FluentBuilder;
use gpui::{
    Context, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::app::app_state::AppState;
use crate::ui::components::{Button, ButtonVariant, MetaPill, MetaRow, SectionLabel};
use crate::ui::icon::{Icon, icon};
use crate::vm::auto_setup::{detect_host_hardware, vm_config_is_bootable};
use crate::vm::controller::{
    AnathemaVmConfig, MIN_VM_CORES, MIN_VM_DISK_GB, MIN_VM_MEMORY_GB, VmLifecycleState,
};
use crate::vm::xcode_setup::{
    MobileAssetStatus, XcodeCatalog, XcodeComponentId, XcodeInstallState,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum VmPanelMode {
    #[default]
    Overview,
    Sdks,
}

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
    OpenSdks,
    RefreshSdks,
    InstallSdks(Vec<XcodeComponentId>),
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
    mode: VmPanelMode,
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
    pub sdks_catalog: Option<XcodeCatalog>,
    pub sdks_loading: bool,
    pub sdks_error: Option<String>,
    pub sdks_selected: HashSet<XcodeComponentId>,
    pub sdks_installing: HashSet<XcodeComponentId>,
}

impl Default for VmPanelView {
    fn default() -> Self {
        Self::new(VmLifecycleState::Stopped, false, false)
    }
}

impl VmPanelView {
    pub fn new(state: VmLifecycleState, has_kvm: bool, vm_alive: bool) -> Self {
        Self {
            mode: VmPanelMode::Overview,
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
            sdks_catalog: None,
            sdks_loading: false,
            sdks_error: None,
            sdks_selected: HashSet::new(),
            sdks_installing: HashSet::new(),
        }
    }

    pub fn apply_sdks_catalog(&mut self, catalog: XcodeCatalog, cx: &mut Context<Self>) {
        if catalog.mobile_asset_status == MobileAssetStatus::DisabledInVm {
            self.sdks_selected.clear();
        } else {
            self.sdks_selected.retain(|id| {
                id.download_args().is_some()
                    && catalog
                        .items
                        .iter()
                        .find(|i| i.id == *id)
                        .is_some_and(|i| i.state.is_downloadable())
            });
        }
        self.sdks_catalog = Some(catalog);
        self.sdks_loading = false;
        self.sdks_error = None;
        cx.notify();
    }

    fn render_sdks_card(
        &self,
        theme: crate::app::theme::Theme,
        fonts: &crate::app::theme::Fonts,
        running: bool,
        ssh_ready: bool,
        entity: gpui::Entity<Self>,
    ) -> gpui::AnyElement {
        let hover: Hsla = theme.bg_hover.into();
        let mobile_asset_disabled = self
            .sdks_catalog
            .as_ref()
            .is_some_and(|c| c.mobile_asset_status == MobileAssetStatus::DisabledInVm);
        let can_install =
            running && ssh_ready && !self.license_pending && !self.busy && !mobile_asset_disabled;
        let can_refresh = running && ssh_ready && !self.sdks_loading && !self.busy;
        let selected_count = self.sdks_selected.len();
        let subtitle = self
            .sdks_catalog
            .as_ref()
            .and_then(|c| c.xcode_version.clone())
            .unwrap_or_else(|| "Choose only the SDKs and components you need".to_owned());

        let fallback_items: Vec<_> = XcodeComponentId::ALL
            .into_iter()
            .map(|id| crate::vm::xcode_setup::XcodeComponentStatus {
                id,
                state: XcodeInstallState::NotInstalled,
            })
            .collect();
        let items = self
            .sdks_catalog
            .as_ref()
            .map_or(fallback_items.as_slice(), |c| c.items.as_slice());
        let has_downloadable = self.sdks_catalog.is_some()
            && items
                .iter()
                .any(|i| i.id.download_args().is_some() && i.state.is_downloadable());
        let extra_sdks = self
            .sdks_catalog
            .as_ref()
            .map(|c| c.extra_sdks.as_slice())
            .unwrap_or(&[]);

        let entity_back_hdr = entity.clone();
        let entity_refresh = entity.clone();
        let entity_close = entity.clone();
        let entity_back_ftr = entity.clone();
        let entity_clear = entity.clone();
        let entity_sel_missing = entity.clone();
        let entity_install_sel = entity.clone();

        let status_notice = self.notice.clone().or_else(|| {
            if !running {
                Some("Start the Anathema VM to inspect and install Xcode SDKs.".to_owned())
            } else if !ssh_ready {
                Some("Verify SSH first to inspect and install Xcode SDKs.".to_owned())
            } else if self.license_pending {
                Some("Accept the Xcode license in Anathema SSH before downloading components.".to_owned())
            } else {
                None
            }
        });

        let rows = items.iter().enumerate().map(|(idx, entry)| {
            let id = entry.id;
            let is_installing = self.sdks_installing.contains(&id);
            let downloadable = self.sdks_catalog.is_some()
                && id.download_args().is_some()
                && entry.state.is_downloadable();
            let selectable = downloadable && !self.busy && !mobile_asset_disabled;
            let checked = selectable && self.sdks_selected.contains(&id);
            let (badge_text, badge_color): (String, gpui::Rgba) = if is_installing {
                ("Installing...".to_owned(), theme.accent)
            } else if self.sdks_catalog.is_none() {
                (
                    if self.sdks_loading {
                        "Checking..."
                    } else {
                        "Unknown"
                    }
                    .to_owned(),
                    theme.text_muted,
                )
            } else {
                match &entry.state {
                    XcodeInstallState::Installed { detail } => (detail.clone(), theme.success),
                    XcodeInstallState::SdkOnly { sdk_version } => {
                        (format!("SDK only · {sdk_version}"), theme.caution)
                    }
                    XcodeInstallState::NotInstalled => ("Not installed".to_owned(), theme.text_muted),
                }
            };
            let btn_label = if is_installing {
                "Installing"
            } else if matches!(entry.state, XcodeInstallState::SdkOnly { .. }) {
                "Install Sim"
            } else {
                "Install"
            };
            let ent_toggle = entity.clone();
            let ent_row_install = entity.clone();

            div()
                .id(("vm-sdk-row", idx))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(theme.border_hairline)
                .when(selectable, |row| {
                    row.cursor_pointer().on_click(move |_, _, cx| {
                        ent_toggle.update(cx, |v, cx| {
                            if !v.sdks_selected.insert(id) {
                                v.sdks_selected.remove(&id);
                            }
                            cx.notify();
                        });
                    })
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .min_w_0()
                        .flex_1()
                        .child(if downloadable && !mobile_asset_disabled {
                            div()
                                .size(px(16.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.0))
                                .bg(if checked {
                                    theme.accent
                                } else {
                                    theme.bg_inset
                                })
                                .border_1()
                                .border_color(if checked {
                                    theme.accent
                                } else {
                                    theme.border_strong
                                })
                                .when(checked, |cb| {
                                    cb.child(icon(Icon::Check, 10.5, theme.on_accent))
                                })
                                .into_any_element()
                        } else if matches!(entry.state, XcodeInstallState::Installed { .. }) {
                            div()
                                .size(px(16.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(Icon::Check, 13.0, theme.success))
                                .into_any_element()
                        } else {
                            div().size(px(16.0)).flex_shrink_0().into_any_element()
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .font(fonts.ui(FontWeight::MEDIUM))
                                                .text_size(px(12.5))
                                                .text_color(theme.text_primary)
                                                .child(id.label()),
                                        )
                                        .child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(4.0))
                                                .bg(theme.bg_badge)
                                                .font(fonts.tabular(FontWeight::NORMAL))
                                                .text_size(px(10.0))
                                                .text_color(badge_color)
                                                .truncate()
                                                .child(badge_text),
                                        ),
                                )
                                .child(
                                    div()
                                        .font(fonts.ui(FontWeight::NORMAL))
                                        .text_size(px(11.0))
                                        .text_color(theme.text_muted)
                                        .truncate()
                                        .child(id.subtitle()),
                                ),
                        ),
                )
                .child(
                    div().flex_shrink_0().child(
                        if downloadable {
                            Button::new(("vm-sdk-inst", idx))
                                .label(btn_label)
                                .height(24.0)
                                .disabled(!can_install || is_installing)
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    ent_row_install.update(cx, |_, cx| {
                                        cx.emit(VmPanelEvent::InstallSdks(vec![id]));
                                    });
                                })
                                .into_any_element()
                        } else if id == XcodeComponentId::MacOsSdk
                            && matches!(entry.state, XcodeInstallState::Installed { .. })
                        {
                            MetaPill::new("Bundled").into_any_element()
                        } else {
                            div().into_any_element()
                        },
                    ),
                )
        });

        let downloadable_ids: Vec<XcodeComponentId> = items
            .iter()
            .filter(|i| {
                self.sdks_catalog.is_some()
                    && i.id.download_args().is_some()
                    && i.state.is_downloadable()
            })
            .map(|i| i.id)
            .collect();
        let selected_ordered: Vec<XcodeComponentId> = XcodeComponentId::ALL
            .into_iter()
            .filter(|id| self.sdks_selected.contains(id))
            .collect();

        div()
            .id("vm-panel-card")
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .flex()
            .flex_col()
            .w(px(620.0))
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
                    .px(px(14.0))
                    .border_b_1()
                    .border_color(theme.border_hairline)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .min_w_0()
                            .child(
                                div()
                                    .id("vm-sdks-back-hdr")
                                    .size(px(24.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(theme.radius_sm())
                                    .hover(move |s| s.bg(hover))
                                    .cursor_pointer()
                                    .on_click(move |_, _, cx| {
                                        entity_back_hdr.update(cx, |v, cx| {
                                            v.mode = VmPanelMode::Overview;
                                            cx.notify();
                                        });
                                    })
                                    .child(icon(Icon::ChevronLeft, 13.0, theme.text_secondary)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .font(fonts.ui(FontWeight::MEDIUM))
                                            .text_size(px(13.5))
                                            .text_color(theme.text_primary)
                                            .child("SDKs & Components"),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .font(fonts.ui(FontWeight::NORMAL))
                                            .text_size(px(11.0))
                                            .text_color(theme.text_muted)
                                            .child(subtitle),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .flex_shrink_0()
                            .child(
                                Button::new("vm-sdks-refresh")
                                    .variant(ButtonVariant::Ghost)
                                    .icon(Icon::Refresh)
                                    .disabled(!can_refresh)
                                    .on_click(move |_, _, cx| {
                                        entity_refresh.update(cx, |_, cx| {
                                            cx.emit(VmPanelEvent::RefreshSdks);
                                        });
                                    }),
                            )
                            .child(
                                Button::new("vm-sdks-close")
                                    .variant(ButtonVariant::Ghost)
                                    .icon(Icon::Close)
                                    .on_click(move |_, _, cx| {
                                        entity_close.update(cx, |_, cx| {
                                            cx.emit(VmPanelEvent::Close);
                                        });
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .id("vm-sdks-scroll")
                    .max_h(px(390.0))
                    .overflow_y_scroll()
                    .px(px(20.0))
                    .py(px(12.0))
                    .flex()
                    .flex_col()
                    .when(mobile_asset_disabled, |el| {
                        el.child(
                            div()
                                .mb(px(8.0))
                                .p(px(10.0))
                                .rounded(theme.radius_sm())
                                .bg(theme.bg_inset)
                                .border_1()
                                .border_color(theme.caution)
                                .font(fonts.ui(FontWeight::NORMAL))
                                .text_size(px(11.5))
                                .text_color(theme.caution)
                                .child("Anathema disables macOS MobileAsset (com.apple.mobileassetd.plist.off), so xcodebuild cannot download components automatically. Installed toolchains and standalone .simruntime bundles still work."),
                        )
                    })
                    .when_some(self.sdks_error.clone(), |el, err| {
                        el.child(
                            div()
                                .mb(px(8.0))
                                .p(px(10.0))
                                .rounded(theme.radius_sm())
                                .bg(theme.bg_inset)
                                .border_1()
                                .border_color(theme.danger)
                                .font(fonts.ui(FontWeight::NORMAL))
                                .text_size(px(11.5))
                                .text_color(theme.danger)
                                .child(err),
                        )
                    })
                    .children(rows)
                    .when(!extra_sdks.is_empty(), |el| {
                        el.child(
                            div()
                                .pt(px(12.0))
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(SectionLabel::new("Other installed SDKs"))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap(px(6.0))
                                        .children(extra_sdks.iter().map(|s| {
                                            MetaPill::new(format!("{} ({})", s.name, s.identifier))
                                        })),
                                ),
                        )
                    }),
            )
            .when_some(status_notice, |el, msg| {
                el.child(
                    div()
                        .px(px(20.0))
                        .pt(px(8.0))
                        .font(fonts.ui(FontWeight::NORMAL))
                        .text_size(px(11.5))
                        .text_color(theme.text_muted)
                        .child(msg),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(20.0))
                    .py(px(14.0))
                    .border_t_1()
                    .border_color(theme.border_hairline)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Button::new("vm-sdks-back")
                                    .label("Back")
                                    .on_click(move |_, _, cx| {
                                        entity_back_ftr.update(cx, |v, cx| {
                                            v.mode = VmPanelMode::Overview;
                                            cx.notify();
                                        });
                                    }),
                            )
                            .when(selected_count > 0, |row| {
                                row.child(
                                    Button::new("vm-sdks-clear")
                                        .label("Clear")
                                        .disabled(self.busy)
                                        .on_click(move |_, _, cx| {
                                            entity_clear.update(cx, |v, cx| {
                                                v.sdks_selected.clear();
                                                cx.notify();
                                            });
                                        }),
                                )
                            })
                            .when(
                                has_downloadable
                                    && !mobile_asset_disabled
                                    && selected_count < downloadable_ids.len(),
                                |row| {
                                let ids = downloadable_ids.clone();
                                row.child(
                                    Button::new("vm-sdks-select-missing")
                                        .label("Select missing")
                                        .disabled(self.busy)
                                        .on_click(move |_, _, cx| {
                                            entity_sel_missing.update(cx, |v, cx| {
                                                v.sdks_selected.extend(ids.iter().copied());
                                                cx.notify();
                                            });
                                        }),
                                )
                            }),
                    )
                    .child(
                        Button::new("vm-sdks-install-selected")
                            .label(if self.busy && !self.sdks_installing.is_empty() {
                                "Installing...".to_owned()
                            } else if selected_count > 0 {
                                format!("Install selected ({selected_count})")
                            } else {
                                "Install selected".to_owned()
                            })
                            .variant(ButtonVariant::Primary)
                            .disabled(selected_count == 0 || !can_install)
                            .on_click(move |_, _, cx| {
                                let chosen = selected_ordered.clone();
                                entity_install_sel.update(cx, |_, cx| {
                                    cx.emit(VmPanelEvent::InstallSdks(chosen.clone()));
                                });
                            }),
                    ),
            )
            .into_any_element()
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
        let entity_open_sdks = entity.clone();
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

        let card = if self.mode == VmPanelMode::Sdks {
            self.render_sdks_card(theme, &fonts, running, ssh_ready, entity)
        } else {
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
                            .when(bootable && cfg_preview.xcode_installed, |el| {
                                let mobile_asset_disabled =
                                    self.sdks_catalog.as_ref().is_some_and(|c| {
                                        c.mobile_asset_status == MobileAssetStatus::DisabledInVm
                                    });
                                let missing_count = self
                                    .sdks_catalog
                                    .as_ref()
                                    .map(|c| {
                                        c.items
                                            .iter()
                                            .filter(|i| {
                                                i.id.download_args().is_some()
                                                    && i.state.is_downloadable()
                                            })
                                            .count()
                                    });
                                let label = match missing_count {
                                    Some(n) if n > 0 && !mobile_asset_disabled => {
                                        format!("Install SDKs ({n} available)")
                                    }
                                    Some(_) => "SDKs & Components".to_owned(),
                                    None => "Install SDKs".to_owned(),
                                };
                                el.child(
                                    div()
                                        .pt(px(2.0))
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            Button::new("vm-open-sdks")
                                                .label(label)
                                                .on_click(move |_, _, cx| {
                                                    entity_open_sdks.update(cx, |v, cx| {
                                                        v.mode = VmPanelMode::Sdks;
                                                        cx.emit(VmPanelEvent::OpenSdks);
                                                        cx.notify();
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
                    )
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
            .child(card)
    }
}
