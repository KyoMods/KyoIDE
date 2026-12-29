use gpui::prelude::FluentBuilder;
use gpui::{
    Context, EventEmitter, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::app::app_state::AppState;
use crate::device::manager::DeviceInfo;
use crate::types::DeviceId;
use crate::ui::icon::{Icon, icon};

#[derive(Debug, Clone)]
pub enum DevicePickerEvent {
    Selected(DeviceId),
    RefreshRequested,
}

pub struct DevicePickerView {
    pub devices: Vec<DeviceInfo>,
    pub selected: Option<DeviceId>,
    pub open: bool,
    pub mux_error: Option<String>,
}

impl Default for DevicePickerView {
    fn default() -> Self {
        Self::new()
    }
}

impl DevicePickerView {
    pub fn new() -> Self {
        Self {
            devices: Vec::new(),
            selected: None,
            open: false,
            mux_error: None,
        }
    }

    pub fn selected_device(&self) -> Option<&DeviceInfo> {
        let id = self.selected.as_ref()?;
        self.devices.iter().find(|d| &d.udid == id)
    }

    pub fn upsert_device(&mut self, info: DeviceInfo) {
        self.mux_error = None;
        if let Some(existing) = self.devices.iter_mut().find(|d| d.udid == info.udid) {
            *existing = info;
        } else {
            let first = self.selected.is_none();
            let id = info.udid.clone();
            self.devices.push(info);
            if first {
                self.selected = Some(id);
            }
        }
    }

    pub fn remove_device(&mut self, udid: &DeviceId) {
        self.devices.retain(|d| &d.udid != udid);
        if self.selected.as_ref() == Some(udid) {
            self.selected = self.devices.first().map(|d| d.udid.clone());
        }
    }
}

impl EventEmitter<DevicePickerEvent> for DevicePickerView {}

impl Render for DevicePickerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };
        let label = match self.selected_device() {
            Some(dev) => dev.name.clone(),
            None if self.mux_error.is_some() => "usbmuxd offline".to_owned(),
            None => "No device".to_owned(),
        };
        let hover: Hsla = theme.bg_hover.into();
        let glyph_color = if self.selected_device().is_some() {
            theme.text_secondary
        } else {
            theme.text_muted
        };

        let _ = glyph_color;
        div()
            .relative()
            .child(
                div()
                    .id("device-picker-btn")
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(24.0))
                    .px(px(8.0))
                    .bg(theme.bg_badge)
                    .hover(move |s| s.bg(hover))
                    .active(|s| s.opacity(0.84))
                    .rounded(theme.radius_sm())
                    .font(fonts.ui(FontWeight::MEDIUM))
                    .text_size(px(12.0))
                    .text_color(if self.selected_device().is_some() {
                        theme.text_primary
                    } else {
                        theme.text_muted
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open = !this.open;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .size(px(6.0))
                            .rounded_full()
                            .bg(if self.selected_device().is_some() {
                                theme.success
                            } else if self.mux_error.is_some() {
                                theme.caution
                            } else {
                                theme.text_muted
                            }),
                    )
                    .child(label)
                    .child(icon(Icon::AltArrowDown, 11.0, theme.text_muted)),
            )
            .when(self.open, |el| {
                let rows: Vec<_> = if self.devices.is_empty() {
                    vec![
                        div()
                            .id("device-empty")
                            .px(px(12.0))
                            .py(px(8.0))
                            .font(fonts.ui(FontWeight::NORMAL))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(
                                self.mux_error
                                    .clone()
                                    .unwrap_or_else(|| "No device connected".to_owned()),
                            )
                            .into_any_element(),
                    ]
                } else {
                    self.devices
                        .iter()
                        .enumerate()
                        .map(|(idx, dev)| {
                            let is_sel = self.selected.as_ref() == Some(&dev.udid);
                            let udid = dev.udid.clone();
                            let bg: Hsla = if is_sel {
                                theme.bg_selected.into()
                            } else {
                                Hsla::transparent_black()
                            };
                            div()
                                .id(("dev-row", idx))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .mx(px(4.0))
                                .px(px(8.0))
                                .h(px(36.0))
                                .rounded(px(4.0))
                                .bg(bg)
                                .hover(move |s| s.bg(hover))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.selected = Some(udid.clone());
                                    this.open = false;
                                    cx.emit(DevicePickerEvent::Selected(udid.clone()));
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .min_w_0()
                                        .child(icon(
                                            Icon::Smartphone,
                                            14.0,
                                            if is_sel {
                                                theme.accent
                                            } else {
                                                theme.text_muted
                                            },
                                        ))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .min_w_0()
                                                .gap(px(1.0))
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .font(fonts.ui(FontWeight::MEDIUM))
                                                        .text_size(px(12.5))
                                                        .text_color(theme.text_primary)
                                                        .child(dev.name.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .font(fonts.tabular(FontWeight::NORMAL))
                                                        .text_size(px(11.0))
                                                        .text_color(theme.text_muted)
                                                        .child(format!(
                                                            "{}  iOS {}",
                                                            dev.product_type, dev.ios_version
                                                        )),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .font(fonts.tabular(FontWeight::NORMAL))
                                        .text_size(px(10.5))
                                        .text_color(theme.text_muted)
                                        .child(dev.connection.label()),
                                )
                                .into_any_element()
                        })
                        .collect()
                };

                el.child(gpui::deferred(
                    div()
                        .absolute()
                        .top(px(30.0))
                        .right_0()
                        .w(px(272.0))
                        .bg(theme.bg_overlay)
                        .border_1()
                        .border_color(theme.border_strong)
                        .rounded(px(8.0))
                        .shadow(theme.shadow_overlay())
                        .py(px(4.0))
                        .children(rows)
                        .child(
                            div()
                                .id("device-refresh-btn")
                                .mt(px(4.0))
                                .pt(px(6.0))
                                .px(px(12.0))
                                .pb(px(4.0))
                                .border_t_1()
                                .border_color(theme.border_hairline)
                                .hover(move |s| s.bg(hover))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .font(fonts.ui(FontWeight::MEDIUM))
                                .text_size(px(11.5))
                                .text_color(theme.text_secondary)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open = false;
                                    cx.emit(DevicePickerEvent::RefreshRequested);
                                    cx.notify();
                                }))
                                .child(icon(Icon::Refresh, 12.0, theme.text_muted))
                                .child("Refresh"),
                        ),
                ))
            })
    }
}
