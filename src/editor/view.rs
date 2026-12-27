use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::FluentBuilder;
use gpui::{
    App, Bounds, Context, ElementInputHandler, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseUpEvent,
    ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement, Styled, TextAlign,
    TextRun, UnderlineStyle, UniformListScrollHandle, Window, canvas, div, fill, point, px, rgb,
    rgba, size, uniform_list,
};
use lsp_types::{
    CompletionItem, CompletionTextEdit, DiagnosticSeverity, Hover, HoverContents, MarkedString,
    Position, TextDocumentContentChangeEvent,
};

use crate::app::app_state::AppState;
use crate::editor::logos::LogosSourceMap;
use crate::editor::lsp_sync::{PositionEncoding, byte_to_lsp_pos, lsp_pos_to_byte};
use crate::editor::selection::CursorSet;
use crate::editor::state::{DocumentId, DocumentState};
use crate::editor::syntax::HighlightKind;
use crate::types::HostPath;

#[derive(Debug, Clone)]
pub enum EditorViewEvent {
    DocumentChanged,
    CursorMoved {
        line: usize,
        col: usize,
        language: &'static str,
    },
    DocumentEdited {
        doc_id: DocumentId,
        path: HostPath,
        version: i32,
        change: TextDocumentContentChangeEvent,
        full_text: String,
        logos_map: Option<LogosSourceMap>,
    },
    SaveRequested,
    CompletionRequested {
        path: HostPath,
        position: Position,
    },
    HoverRequested {
        path: HostPath,
        position: Position,
    },
    GotoDefinitionRequested {
        path: HostPath,
        position: Position,
    },
}

#[derive(Debug, Clone)]
struct AutocompleteState {
    items: Vec<CompletionItem>,
    selected: usize,
}

const EDITOR_FONT_SIZE: f32 = 13.0;
pub const EDITOR_LINE_HEIGHT: f32 = 21.0;
const EDITOR_TEXT_LEFT_PAD: f32 = 14.0;
const TAB_WIDTH: usize = 4;

struct LineHitInfo {
    origin_x: Pixels,
    shaped: gpui::ShapedLine,
    vis_to_raw: Vec<usize>,
}

/// Virtualized GPUI code editor view using Zed-style single-pass line shaping
/// (`text_system().shape_line`), overlaid caret quad (0.00px shift), exact
/// click/drag selection, IME (`EntityInputHandler`), wavy diagnostic underlines,
/// and `ScrollStrategy::Nearest`.
pub struct EditorView {
    focus_handle: FocusHandle,
    document: Entity<DocumentState>,
    scroll_handle: UniformListScrollHandle,
    line_hits: Rc<RefCell<HashMap<usize, LineHitInfo>>>,
    pub marked_range: Option<Range<usize>>,
    dragging_selection: bool,
    autocomplete: Option<AutocompleteState>,
    hover_text: Option<String>,
}

impl EditorView {
    pub fn new(document: Entity<DocumentState>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            document,
            scroll_handle: UniformListScrollHandle::new(),
            line_hits: Rc::new(RefCell::new(HashMap::new())),
            marked_range: None,
            dragging_selection: false,
            autocomplete: None,
            hover_text: None,
        }
    }

    pub fn notify_ime_edit(
        &mut self,
        change: TextDocumentContentChangeEvent,
        cx: &mut Context<Self>,
    ) {
        self.hover_text = None;
        self.autocomplete = None;
        self.scroll_to_cursor(cx);
        self.emit_edited(change, cx);
        cx.notify();
    }

    pub fn document(&self) -> &Entity<DocumentState> {
        &self.document
    }

    pub fn set_document(&mut self, document: Entity<DocumentState>, cx: &mut Context<Self>) {
        self.document = document;
        self.autocomplete = None;
        self.hover_text = None;
        cx.notify();
    }

    pub fn set_completions(&mut self, items: Vec<CompletionItem>, cx: &mut Context<Self>) {
        if items.is_empty() {
            self.autocomplete = None;
        } else {
            self.autocomplete = Some(AutocompleteState { items, selected: 0 });
        }
        cx.notify();
    }

    pub fn set_hover(&mut self, hover: Option<Hover>, cx: &mut Context<Self>) {
        self.hover_text = hover.map(|h| hover_to_plain_text(&h)).filter(|s| !s.is_empty());
        cx.notify();
    }

    pub fn dismiss_popups(&mut self, cx: &mut Context<Self>) -> bool {
        let had = self.autocomplete.take().is_some() || self.hover_text.take().is_some();
        if had {
            cx.notify();
        }
        had
    }

    pub fn jump_to_lsp_position(&mut self, pos: Position, cx: &mut Context<Self>) {
        self.document.update(cx, |doc, _| {
            let byte = lsp_pos_to_byte(doc.buffer.rope(), pos.into(), PositionEncoding::Utf16);
            doc.cursors.set_caret(byte);
        });
        self.hover_text = None;
        self.autocomplete = None;
        self.scroll_to_cursor(cx);
        cx.notify();
    }

    fn syntax_color(kind: HighlightKind, default_text: Hsla) -> Hsla {
        // Zed One Dark-inspired syntax palette tuned to Scarlet's #0F0F11 cold graphite canvas.
        match kind {
            HighlightKind::Normal => default_text,
            HighlightKind::Keyword => rgb(0xA0A8F0).into(),
            HighlightKind::Type => rgb(0x6EC0B8).into(),
            HighlightKind::Function => rgb(0x7AAEE8).into(),
            HighlightKind::String => rgb(0x95C487).into(),
            HighlightKind::Number => rgb(0xD1A06F).into(),
            HighlightKind::Comment => rgb(0x616472).into(),
            HighlightKind::Preprocessor => rgb(0xC492C8).into(),
            HighlightKind::Attribute => rgb(0xC492C8).into(),
            HighlightKind::LogosDirective => rgb(0xD48BB4).into(),
            HighlightKind::LogosClassName => rgb(0x6EC0B8).into(),
        }
    }

    fn scroll_to_cursor(&mut self, cx: &App) {
        let doc = self.document.read(cx);
        let line = doc.buffer.byte_to_line(doc.cursors.primary().head);
        // Never re-center the viewport on every keypress (matches Zed's steady scrolling).
        self.scroll_handle
            .scroll_to_item(line, gpui::ScrollStrategy::Nearest);
    }

    fn current_lsp_target(&self, cx: &App) -> (HostPath, Position) {
        let doc = self.document.read(cx);
        let pos: Position =
            byte_to_lsp_pos(doc.buffer.rope(), doc.cursors.primary().head, PositionEncoding::Utf16)
                .into();
        (doc.path.clone(), pos)
    }

    fn emit_cursor_moved(&self, cx: &mut Context<Self>) {
        let doc = self.document.read(cx);
        let (line, col) = doc.cursor_line_col();
        let language = doc.language.label();
        cx.emit(EditorViewEvent::CursorMoved {
            line,
            col,
            language,
        });
    }

    fn emit_edited(&mut self, change: TextDocumentContentChangeEvent, cx: &mut Context<Self>) {
        let (doc_id, path, version, full_text, logos_map, supports_lsp) = {
            let doc = self.document.read(cx);
            (
                doc.id,
                doc.path.clone(),
                doc.version(),
                doc.buffer.full_string(),
                doc.logos_map.clone(),
                doc.supports_lsp(),
            )
        };
        cx.emit(EditorViewEvent::DocumentChanged);
        self.emit_cursor_moved(cx);
        if supports_lsp {
            cx.emit(EditorViewEvent::DocumentEdited {
                doc_id,
                path,
                version,
                change,
                full_text,
                logos_map,
            });
        }
    }

    fn accept_completion(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(state) = self.autocomplete.take() else {
            return;
        };
        let Some(item) = state.items.get(idx) else {
            return;
        };
        let (range_opt, insert_text) = extract_completion_edit(item);
        let change = self.document.update(cx, |doc, _| {
            let range = if let Some(lsp_range) = range_opt {
                let start = lsp_pos_to_byte(
                    doc.buffer.rope(),
                    lsp_range.start.into(),
                    PositionEncoding::Utf16,
                );
                let end = lsp_pos_to_byte(
                    doc.buffer.rope(),
                    lsp_range.end.into(),
                    PositionEncoding::Utf16,
                );
                start.min(end)..start.max(end)
            } else {
                let pos = doc.cursors.primary().head;
                pos..pos
            };
            doc.apply_edit(range, &insert_text)
        });
        self.scroll_to_cursor(cx);
        self.emit_edited(change, cx);
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;

        // Autocomplete popup owns Up/Down/Enter/Tab/Escape when visible.
        if self.autocomplete.is_some() {
            match key {
                "escape" => {
                    self.autocomplete = None;
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "down" => {
                    if let Some(ref mut ac) = self.autocomplete {
                        ac.selected = (ac.selected + 1).min(ac.items.len().saturating_sub(1));
                    }
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "up" => {
                    if let Some(ref mut ac) = self.autocomplete {
                        ac.selected = ac.selected.saturating_sub(1);
                    }
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "enter" | "tab" => {
                    let sel = self.autocomplete.as_ref().map_or(0, |ac| ac.selected);
                    self.accept_completion(sel, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        if key == "escape" && self.hover_text.take().is_some() {
            cx.notify();
            cx.stop_propagation();
            return;
        }

        if key.eq_ignore_ascii_case("f12") {
            let (path, position) = self.current_lsp_target(cx);
            cx.emit(EditorViewEvent::GotoDefinitionRequested { path, position });
            cx.stop_propagation();
            return;
        }

        if mods.control && key == "space" {
            let (path, position) = self.current_lsp_target(cx);
            cx.emit(EditorViewEvent::CompletionRequested { path, position });
            cx.stop_propagation();
            return;
        }

        if mods.control && mods.shift && key.eq_ignore_ascii_case("i") {
            let (path, position) = self.current_lsp_target(cx);
            cx.emit(EditorViewEvent::HoverRequested { path, position });
            cx.stop_propagation();
            return;
        }

        if mods.control && key.eq_ignore_ascii_case("s") {
            cx.emit(EditorViewEvent::SaveRequested);
            cx.stop_propagation();
            return;
        }
        if mods.control && key.eq_ignore_ascii_case("z") {
            let change = self.document.update(cx, |doc, _| {
                if mods.shift {
                    doc.redo()
                } else {
                    doc.undo()
                }
            });
            if let Some(ch) = change {
                self.hover_text = None;
                self.autocomplete = None;
                self.scroll_to_cursor(cx);
                self.emit_edited(ch, cx);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if mods.control && key.eq_ignore_ascii_case("a") {
            self.document.update(cx, |doc, _| {
                let len = doc.buffer.len_bytes();
                doc.cursors
                    .set_primary(crate::editor::selection::Selection {
                        anchor: 0,
                        head: len,
                    });
            });
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if mods.control && key.eq_ignore_ascii_case("c") {
            let selected = {
                let doc = self.document.read(cx);
                let sel = doc.cursors.primary();
                if sel.is_empty() {
                    None
                } else {
                    Some(doc.buffer.slice_string(sel.range()))
                }
            };
            if let Some(text) = selected {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            }
            cx.stop_propagation();
            return;
        }
        if mods.control && key.eq_ignore_ascii_case("x") {
            let cut = self.document.update(cx, |doc, _| {
                let sel = doc.cursors.primary();
                if sel.is_empty() {
                    None
                } else {
                    let r = sel.range();
                    let text = doc.buffer.slice_string(r.clone());
                    let change = doc.apply_edit(r, "");
                    Some((text, change))
                }
            });
            if let Some((text, change)) = cut {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                self.hover_text = None;
                self.autocomplete = None;
                self.scroll_to_cursor(cx);
                self.emit_edited(change, cx);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if mods.control && key.eq_ignore_ascii_case("v") {
            if let Some(item) = cx.read_from_clipboard()
                && let Some(text) = item.text()
            {
                let change = self.document.update(cx, |doc, _| {
                    let r = doc.cursors.primary().range();
                    doc.apply_edit(r, &text)
                });
                self.hover_text = None;
                self.autocomplete = None;
                self.scroll_to_cursor(cx);
                self.emit_edited(change, cx);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if mods.control || mods.alt || mods.platform {
            return;
        }

        let mut edit_change: Option<TextDocumentContentChangeEvent> = None;
        let mut trigger_completion = false;
        let mut moved = false;
        let extend_sel = mods.shift;

        self.document.update(cx, |doc, _| {
            let sel = doc.cursors.primary();
            let pos = sel.head;
            let replace_range = sel.range();
            let move_to = |doc: &mut DocumentState, target: usize| {
                if extend_sel {
                    doc.cursors
                        .set_primary(crate::editor::selection::Selection {
                            anchor: sel.anchor,
                            head: target,
                        });
                } else {
                    doc.cursors.set_caret(target);
                }
            };
            match key {
                "backspace" => {
                    if !sel.is_empty() {
                        edit_change = Some(doc.apply_edit(replace_range, ""));
                    } else {
                        let prev = CursorSet::prev_grapheme(&doc.buffer, pos);
                        if prev < pos {
                            edit_change = Some(doc.apply_edit(prev..pos, ""));
                        }
                    }
                }
                "delete" => {
                    if !sel.is_empty() {
                        edit_change = Some(doc.apply_edit(replace_range, ""));
                    } else {
                        let next = CursorSet::next_grapheme(&doc.buffer, pos);
                        if next > pos {
                            edit_change = Some(doc.apply_edit(pos..next, ""));
                        }
                    }
                }
                "enter" => {
                    edit_change = Some(doc.apply_edit(replace_range, "\n"));
                }
                "tab" => {
                    edit_change = Some(doc.apply_edit(replace_range, "    "));
                }
                "space" => {
                    edit_change = Some(doc.apply_edit(replace_range, " "));
                }
                "left" => {
                    let prev = CursorSet::prev_grapheme(&doc.buffer, pos);
                    move_to(doc, prev);
                    moved = true;
                }
                "right" => {
                    let next = CursorSet::next_grapheme(&doc.buffer, pos);
                    move_to(doc, next);
                    moved = true;
                }
                "up" => {
                    let line = doc.buffer.byte_to_line(pos);
                    let target = if line > 0 {
                        let col = pos - doc.buffer.line_to_byte(line);
                        let prev_len = doc.buffer.line_slice_str(line - 1).len();
                        doc.buffer.line_to_byte(line - 1) + col.min(prev_len)
                    } else {
                        0
                    };
                    move_to(doc, target);
                    moved = true;
                }
                "down" => {
                    let line = doc.buffer.byte_to_line(pos);
                    let target = if line + 1 < doc.buffer.line_count() {
                        let col = pos - doc.buffer.line_to_byte(line);
                        let next_len = doc.buffer.line_slice_str(line + 1).len();
                        doc.buffer.line_to_byte(line + 1) + col.min(next_len)
                    } else {
                        doc.buffer.len_bytes()
                    };
                    move_to(doc, target);
                    moved = true;
                }
                "home" => {
                    let line = doc.buffer.byte_to_line(pos);
                    move_to(doc, doc.buffer.line_to_byte(line));
                    moved = true;
                }
                "end" => {
                    let line = doc.buffer.byte_to_line(pos);
                    let len = doc.buffer.line_slice_str(line).len();
                    move_to(doc, doc.buffer.line_to_byte(line) + len);
                    moved = true;
                }
                _ => {
                    if let Some(ref ch) = event.keystroke.key_char {
                        if !ch.chars().any(|c| c.is_control()) {
                            trigger_completion = ch == "." || ch == ":";
                            edit_change = Some(doc.apply_edit(replace_range, ch));
                        }
                    } else if key.chars().count() == 1 && !key.chars().any(|c| c.is_control()) {
                        let ch = if mods.shift {
                            key.to_uppercase()
                        } else {
                            key.to_owned()
                        };
                        trigger_completion = ch == "." || ch == ":";
                        edit_change = Some(doc.apply_edit(replace_range, &ch));
                    }
                }
            }
        });

        if let Some(ch) = edit_change {
            self.hover_text = None;
            if !trigger_completion {
                self.autocomplete = None;
            }
            self.scroll_to_cursor(cx);
            self.emit_edited(ch, cx);
            if trigger_completion && self.document.read(cx).supports_lsp() {
                let (path, position) = self.current_lsp_target(cx);
                cx.emit(EditorViewEvent::CompletionRequested { path, position });
            }
            cx.notify();
            cx.stop_propagation();
        } else if moved {
            self.hover_text = None;
            self.autocomplete = None;
            self.scroll_to_cursor(cx);
            self.emit_cursor_moved(cx);
            cx.notify();
            cx.stop_propagation();
        }
    }
}

impl Focusable for EditorView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<EditorViewEvent> for EditorView {}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, fonts) = {
            let state = cx.global::<AppState>();
            (state.theme, state.fonts.clone())
        };
        let focused = self.focus_handle.is_focused(window);
        let line_count = self.document.read(cx).buffer.line_count();
        let doc_entity = self.document.clone();
        let mono = fonts.mono(FontWeight::NORMAL);
        let tabular = fonts.tabular(FontWeight::NORMAL);
        let gutter_width = if line_count >= 10_000 {
            70.0
        } else if line_count >= 1_000 {
            62.0
        } else {
            54.0
        };
        let line_hits = Rc::clone(&self.line_hits);
        line_hits.borrow_mut().clear();
        let active_line_bg: Hsla = rgba(0xFFFFFF07).into();
        let selection_bg: Hsla = rgba(0x606ACC44).into();
        let gutter_rule: Hsla = theme.border_hairline.into();
        let caret_color: Hsla = theme.accent.into();

        let ac_overlay = self.autocomplete.as_ref().map(|ac| {
            let max_visible = 8;
            let start = ac.selected.saturating_sub(max_visible - 1);
            let end = (start + max_visible).min(ac.items.len());
            let selected_idx = ac.selected;
            let hover_bg: Hsla = theme.bg_hover.into();
            let sel_bg: Hsla = theme.bg_selected.into();
            let items: Vec<(usize, String, Option<String>)> = ac.items[start..end]
                .iter()
                .enumerate()
                .map(|(offset, item)| (start + offset, item.label.clone(), item.detail.clone()))
                .collect();

            div()
                .absolute()
                .left(px(gutter_width + 12.0))
                .bottom(px(12.0))
                .w(px(340.0))
                .py(px(4.0))
                .rounded(theme.radius_sm())
                .bg(theme.bg_overlay)
                .border_1()
                .border_color(theme.border_strong)
                .shadow(theme.shadow_overlay())
                .flex()
                .flex_col()
                .children(items.into_iter().map(|(idx, label, detail)| {
                    let is_sel = idx == selected_idx;
                    div()
                        .id(("ac-item", idx))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .h(px(24.0))
                        .px(px(10.0))
                        .cursor_pointer()
                        .bg(if is_sel {
                            sel_bg
                        } else {
                            Hsla::transparent_black()
                        })
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.accept_completion(idx, cx);
                        }))
                        .child(
                            div()
                                .font(mono.clone())
                                .text_size(px(12.0))
                                .text_color(if is_sel {
                                    theme.text_primary
                                } else {
                                    theme.text_secondary
                                })
                                .truncate()
                                .child(label),
                        )
                        .when_some(detail, |el, det| {
                            el.child(
                                div()
                                    .font(mono.clone())
                                    .text_size(px(10.5))
                                    .text_color(theme.text_muted)
                                    .truncate()
                                    .child(det),
                            )
                        })
                }))
        });

        let hover_overlay = self.hover_text.as_ref().map(|text| {
            div()
                .absolute()
                .right(px(16.0))
                .top(px(12.0))
                .max_w(px(440.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(theme.radius_sm())
                .bg(theme.bg_overlay)
                .border_1()
                .border_color(theme.border_strong)
                .shadow(theme.shadow_overlay())
                .font(mono.clone())
                .text_size(px(11.5))
                .text_color(theme.text_secondary)
                .child(text.clone())
        });

        let view_entity = cx.entity().clone();
        let focus_for_ime = self.focus_handle.clone();
        div()
            .id("kyo-editor")
            .track_focus(&self.focus_handle)
            .relative()
            .flex_1()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(theme.bg_canvas)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, _| {
                this.dragging_selection = false;
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus_handle, cx);
                cx.notify();
            }))
            .child(
                canvas(
                    |bounds, _, _| bounds,
                    move |bounds, _, window, cx| {
                        window.handle_input(
                            &focus_for_ime,
                            ElementInputHandler::new(bounds, view_entity),
                            cx,
                        );
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(
                uniform_list(
                    "editor-lines",
                    line_count,
                    cx.processor(move |_this, range: std::ops::Range<usize>, window, cx| {
                        let doc = doc_entity.read(cx);
                        let primary_sel = doc.cursors.primary();
                        let caret = primary_sel.head;
                        let sel_range = primary_sel.range();
                        let active_line = doc.buffer.byte_to_line(caret);
                        let default_text: Hsla = theme.text_primary.into();
                        let danger: Hsla = theme.danger.into();
                        let caution: Hsla = theme.caution.into();
                        let muted: Hsla = theme.text_muted.into();

                        range
                            .map(|line_idx| {
                                let line_start = doc.buffer.line_to_byte(line_idx);
                                let line_cow = doc.buffer.line_slice_str(line_idx);
                                let line_text = line_cow.as_ref().trim_end_matches('\r');
                                let spans =
                                    doc.syntax.highlight_line(line_idx, line_text, line_start);
                                let is_active = line_idx == active_line;

                                let line_diags = doc
                                    .diagnostics_by_line
                                    .get(&(line_idx as u32))
                                    .map(Vec::as_slice)
                                    .unwrap_or(&[]);
                                let gutter_dot =
                                    highest_severity_color(line_diags, danger, caution, muted);

                                // Expand tabs cleanly so shaped HarfBuzz runs keep steady alignment.
                                let (expanded, raw_to_vis, vis_to_raw) =
                                    expand_tabs_with_map(line_text);

                                let diag_ranges: Vec<(usize, usize, Hsla)> = line_diags
                                    .iter()
                                    .map(|d| {
                                        let color =
                                            severity_color(d.severity, danger, caution, muted);
                                        let s = if d.range.start.line < line_idx as u32 {
                                            0
                                        } else {
                                            lsp_pos_to_byte(
                                                doc.buffer.rope(),
                                                d.range.start.into(),
                                                PositionEncoding::Utf16,
                                            )
                                            .saturating_sub(line_start)
                                            .min(line_text.len())
                                        };
                                        let e = if d.range.end.line > line_idx as u32 {
                                            line_text.len()
                                        } else {
                                            lsp_pos_to_byte(
                                                doc.buffer.rope(),
                                                d.range.end.into(),
                                                PositionEncoding::Utf16,
                                            )
                                            .saturating_sub(line_start)
                                            .min(line_text.len())
                                        };
                                        let vs = map_byte(&raw_to_vis, s, expanded.len());
                                        let ve = map_byte(
                                            &raw_to_vis,
                                            e.max(s.saturating_add(1).min(line_text.len())),
                                            expanded.len(),
                                        );
                                        (vs, ve, color)
                                    })
                                    .collect();

                                // Build single-pass `TextRun` array covering 100% of `expanded`.
                                let mut color_at_vis = vec![default_text; expanded.len()];
                                for span in &spans {
                                    let rs = span
                                        .byte_range
                                        .start
                                        .saturating_sub(line_start)
                                        .min(line_text.len());
                                    let re = span
                                        .byte_range
                                        .end
                                        .saturating_sub(line_start)
                                        .min(line_text.len());
                                    let vs = map_byte(&raw_to_vis, rs, expanded.len());
                                    let ve = map_byte(&raw_to_vis, re, expanded.len());
                                    let c = Self::syntax_color(span.kind, default_text);
                                    for slot in &mut color_at_vis[vs..ve] {
                                        *slot = c;
                                    }
                                }

                                let runs = build_text_runs(
                                    &expanded,
                                    &color_at_vis,
                                    &diag_ranges,
                                    &mono,
                                    default_text,
                                );
                                let shaped = window.text_system().shape_line(
                                    SharedString::from(expanded),
                                    px(EDITOR_FONT_SIZE),
                                    &runs,
                                    None,
                                );
                                let caret_vis_col = if is_active && focused {
                                    let raw_col =
                                        caret.saturating_sub(line_start).min(line_text.len());
                                    Some(map_byte(&raw_to_vis, raw_col, shaped.len()))
                                } else {
                                    None
                                };
                                let line_end_byte = line_start + line_text.len();
                                let sel_vis_span = if !primary_sel.is_empty()
                                    && sel_range.start < line_end_byte
                                    && sel_range.end > line_start
                                {
                                    let rs = sel_range.start.saturating_sub(line_start).min(line_text.len());
                                    let re = sel_range.end.saturating_sub(line_start).min(line_text.len());
                                    Some((
                                        map_byte(&raw_to_vis, rs, shaped.len()),
                                        map_byte(&raw_to_vis, re, shaped.len()),
                                    ))
                                } else {
                                    None
                                };

                                let hits_for_paint = Rc::clone(&line_hits);
                                let hits_for_click = Rc::clone(&line_hits);
                                let hits_for_move = Rc::clone(&line_hits);
                                let shaped_for_paint = shaped;
                                let row_entity_doc = doc_entity.clone();
                                let row_entity_doc_move = doc_entity.clone();
                                let view_self_down = _this.focus_handle.clone();
                                let editor_ent_down = cx.entity().clone();
                                let editor_ent_move = cx.entity().clone();

                                div()
                                    .id(("ed-line", line_idx))
                                    .flex()
                                    .items_center()
                                    .w_full()
                                    .h(px(EDITOR_LINE_HEIGHT))
                                    .bg(if is_active {
                                        active_line_bg
                                    } else {
                                        Hsla::transparent_black()
                                    })
                                    .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                                        window.focus(&view_self_down, cx);
                                        let raw_col = hits_for_click
                                            .borrow()
                                            .get(&line_idx)
                                            .map(|info| {
                                                let local_x =
                                                    (ev.position.x - info.origin_x).max(px(0.0));
                                                let vis_idx =
                                                    info.shaped.closest_index_for_x(local_x);
                                                info.vis_to_raw
                                                    .get(vis_idx)
                                                    .copied()
                                                    .unwrap_or_else(|| {
                                                        info.vis_to_raw.last().copied().unwrap_or(0)
                                                    })
                                            })
                                            .unwrap_or(0);
                                        let extend = ev.modifiers.shift;
                                        row_entity_doc.update(cx, |d, _| {
                                            let b = d.buffer.line_to_byte(line_idx);
                                            let raw_line = d.buffer.line_slice_str(line_idx);
                                            let max_len = raw_line.trim_end_matches('\r').len();
                                            let mut col = raw_col.min(max_len);
                                            while col > 0 && !raw_line.is_char_boundary(col) {
                                                col -= 1;
                                            }
                                            if extend {
                                                let anchor = d.cursors.primary().anchor;
                                                d.cursors.set_primary(
                                                    crate::editor::selection::Selection {
                                                        anchor,
                                                        head: b + col,
                                                    },
                                                );
                                            } else {
                                                d.cursors.set_caret(b + col);
                                            }
                                        });
                                        editor_ent_down.update(cx, |ed, cx| {
                                            ed.dragging_selection = true;
                                            ed.emit_cursor_moved(cx);
                                            cx.notify();
                                        });
                                        cx.stop_propagation();
                                    })
                                    .on_mouse_move(move |ev, _, cx| {
                                        if !editor_ent_move.read(cx).dragging_selection {
                                            return;
                                        }
                                        let raw_col = hits_for_move
                                            .borrow()
                                            .get(&line_idx)
                                            .map(|info| {
                                                let local_x =
                                                    (ev.position.x - info.origin_x).max(px(0.0));
                                                let vis_idx =
                                                    info.shaped.closest_index_for_x(local_x);
                                                info.vis_to_raw
                                                    .get(vis_idx)
                                                    .copied()
                                                    .unwrap_or_else(|| {
                                                        info.vis_to_raw.last().copied().unwrap_or(0)
                                                    })
                                            })
                                            .unwrap_or(0);
                                        row_entity_doc_move.update(cx, |d, _| {
                                            let b = d.buffer.line_to_byte(line_idx);
                                            let raw_line = d.buffer.line_slice_str(line_idx);
                                            let max_len = raw_line.trim_end_matches('\r').len();
                                            let mut col = raw_col.min(max_len);
                                            while col > 0 && !raw_line.is_char_boundary(col) {
                                                col -= 1;
                                            }
                                            let anchor = d.cursors.primary().anchor;
                                            d.cursors.set_primary(
                                                crate::editor::selection::Selection {
                                                    anchor,
                                                    head: b + col,
                                                },
                                            );
                                        });
                                        cx.notify(editor_ent_move.entity_id());
                                    })
                                    .child(
                                        div()
                                            .w(px(gutter_width))
                                            .h_full()
                                            .pr(px(12.0))
                                            .pl(px(8.0))
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .border_r_1()
                                            .border_color(gutter_rule)
                                            .child(
                                                div().w(px(5.0)).h(px(5.0)).rounded_full().bg(
                                                    gutter_dot.unwrap_or(Hsla::transparent_black()),
                                                ),
                                            )
                                            .child(
                                                div()
                                                    .font(tabular.clone())
                                                    .text_size(px(11.5))
                                                    .text_color(if is_active {
                                                        theme.text_primary
                                                    } else {
                                                        theme.text_muted
                                                    })
                                                    .child(format!("{}", line_idx + 1)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .h_full()
                                            .min_w_0()
                                            .pl(px(EDITOR_TEXT_LEFT_PAD))
                                            .overflow_hidden()
                                            .cursor_text()
                                            .child(
                                                canvas(
                                                    |bounds, _, _| bounds,
                                                    move |bounds, _, window, cx| {
                                                        let origin = bounds.origin;
                                                        if let Some((vs, ve)) = sel_vis_span
                                                            && ve > vs
                                                        {
                                                            let sx = origin.x
                                                                + shaped_for_paint.x_for_index(vs);
                                                            let ex = origin.x
                                                                + shaped_for_paint.x_for_index(ve);
                                                            let sb = Bounds::new(
                                                                point(sx, origin.y),
                                                                size(
                                                                    (ex - sx).max(px(4.0)),
                                                                    px(EDITOR_LINE_HEIGHT),
                                                                ),
                                                            );
                                                            window.paint_quad(fill(
                                                                sb,
                                                                selection_bg,
                                                            ));
                                                        }
                                                        let _ = shaped_for_paint.paint(
                                                            origin,
                                                            px(EDITOR_LINE_HEIGHT),
                                                            TextAlign::Left,
                                                            None,
                                                            window,
                                                            cx,
                                                        );
                                                        if let Some(vis_col) = caret_vis_col {
                                                            let cx_pos = origin.x
                                                                + shaped_for_paint
                                                                    .x_for_index(vis_col);
                                                            let caret_bounds = Bounds::new(
                                                                point(cx_pos, origin.y + px(2.5)),
                                                                size(
                                                                    px(2.0),
                                                                    px(EDITOR_LINE_HEIGHT - 5.0),
                                                                ),
                                                            );
                                                            window.paint_quad(fill(
                                                                caret_bounds,
                                                                caret_color,
                                                            ));
                                                        }
                                                        hits_for_paint.borrow_mut().insert(
                                                            line_idx,
                                                            LineHitInfo {
                                                                origin_x: origin.x,
                                                                shaped: shaped_for_paint,
                                                                vis_to_raw,
                                                            },
                                                        );
                                                    },
                                                )
                                                .size_full(),
                                            ),
                                    )
                            })
                            .collect()
                    }),
                )
                .flex_1()
                .track_scroll(&self.scroll_handle),
            )
            .when_some(ac_overlay, |el, ov| el.child(ov))
            .when_some(hover_overlay, |el, ov| el.child(ov))
    }
}

fn severity_color(sev: DiagnosticSeverity, danger: Hsla, caution: Hsla, muted: Hsla) -> Hsla {
    match sev {
        DiagnosticSeverity::ERROR => danger,
        DiagnosticSeverity::WARNING => caution,
        _ => muted,
    }
}

fn highest_severity_color(
    diags: &[crate::lsp::client::UiDiagnostic],
    danger: Hsla,
    caution: Hsla,
    muted: Hsla,
) -> Option<Hsla> {
    if diags.is_empty() {
        return None;
    }
    if diags.iter().any(|d| d.severity == DiagnosticSeverity::ERROR) {
        return Some(danger);
    }
    if diags
        .iter()
        .any(|d| d.severity == DiagnosticSeverity::WARNING)
    {
        return Some(caution);
    }
    Some(muted)
}

fn extract_completion_edit(item: &CompletionItem) -> (Option<lsp_types::Range>, String) {
    if let Some(ref edit) = item.text_edit {
        match edit {
            CompletionTextEdit::Edit(te) => return (Some(te.range), te.new_text.clone()),
            CompletionTextEdit::InsertAndReplace(ir) => {
                return (Some(ir.replace), ir.new_text.clone());
            }
        }
    }
    let text = item
        .insert_text
        .clone()
        .unwrap_or_else(|| item.label.clone());
    (None, text)
}

fn hover_to_plain_text(hover: &Hover) -> String {
    match &hover.contents {
        HoverContents::Scalar(ms) => marked_string_to_text(ms),
        HoverContents::Array(arr) => arr
            .iter()
            .map(marked_string_to_text)
            .collect::<Vec<_>>()
            .join("\n\n"),
        HoverContents::Markup(m) => m.value.trim().to_owned(),
    }
}

fn marked_string_to_text(ms: &MarkedString) -> String {
    match ms {
        MarkedString::String(s) => s.trim().to_owned(),
        MarkedString::LanguageString(ls) => ls.value.trim().to_owned(),
    }
}

fn expand_tabs_with_map(raw: &str) -> (String, Vec<usize>, Vec<usize>) {
    let mut expanded = String::with_capacity(raw.len());
    let mut raw_to_vis = Vec::with_capacity(raw.len() + 1);
    let mut vis_to_raw = Vec::with_capacity(raw.len() + 1);
    let mut col = 0usize;

    for (raw_idx, ch) in raw.char_indices() {
        while raw_to_vis.len() <= raw_idx {
            raw_to_vis.push(expanded.len());
        }
        if ch == '\t' {
            let spaces = TAB_WIDTH - (col % TAB_WIDTH);
            for _ in 0..spaces {
                vis_to_raw.push(raw_idx);
                expanded.push(' ');
                col += 1;
            }
        } else {
            let len = ch.len_utf8();
            for _ in 0..len {
                vis_to_raw.push(raw_idx);
            }
            expanded.push(ch);
            col += 1;
        }
    }
    while raw_to_vis.len() <= raw.len() {
        raw_to_vis.push(expanded.len());
    }
    vis_to_raw.push(raw.len());
    (expanded, raw_to_vis, vis_to_raw)
}

fn map_byte(raw_to_vis: &[usize], raw_idx: usize, expanded_len: usize) -> usize {
    raw_to_vis
        .get(raw_idx)
        .copied()
        .unwrap_or(expanded_len)
        .min(expanded_len)
}

fn build_text_runs(
    expanded: &str,
    colors: &[Hsla],
    diags: &[(usize, usize, Hsla)],
    mono: &gpui::Font,
    default_text: Hsla,
) -> Vec<TextRun> {
    if expanded.is_empty() {
        return vec![TextRun {
            len: 0,
            font: mono.clone(),
            color: default_text,
            background_color: None,
            underline: None,
            strikethrough: None,
        }];
    }

    let mut runs: Vec<TextRun> = Vec::new();
    let mut idx = 0usize;
    while idx < expanded.len() {
        let color = colors[idx];
        let underline_color = diags
            .iter()
            .find(|(s, e, _)| idx >= *s && idx < *e)
            .map(|(_, _, c)| *c);
        let mut end = idx + 1;
        while end < expanded.len() {
            let next_u = diags
                .iter()
                .find(|(s, e, _)| end >= *s && end < *e)
                .map(|(_, _, c)| *c);
            if colors[end] != color || next_u != underline_color {
                break;
            }
            end += 1;
        }
        // Align run end to UTF-8 char boundary just in case.
        while end < expanded.len() && !expanded.is_char_boundary(end) {
            end += 1;
        }
        runs.push(TextRun {
            len: end - idx,
            font: mono.clone(),
            color,
            background_color: None,
            underline: underline_color.map(|c| UnderlineStyle {
                thickness: px(1.0),
                color: Some(c),
                wavy: true,
            }),
            strikethrough: None,
        });
        idx = end;
    }
    runs
}
