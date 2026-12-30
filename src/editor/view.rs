use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::FluentBuilder;
use gpui::{
    App, Bounds, Context, ElementInputHandler, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseUpEvent,
    ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement, Styled, TextAlign,
    TextRun, UnderlineStyle, UniformListScrollHandle, Window, canvas, div, fill, point, px, quad,
    size, uniform_list,
};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, DiagnosticSeverity, Hover,
    HoverContents, MarkedString, Position, TextDocumentContentChangeEvent, TextEdit,
};

use crate::app::app_state::AppState;
use crate::app::theme::SyntaxPalette;
use crate::editor::edit_ops::{
    auto_pair_closing, compute_enter_indent, find_all_matches, find_matching_bracket,
    is_closing_pair, leading_indent_columns, next_word_boundary, prev_word_boundary,
    shift_lines_indent, toggle_line_comments, word_bounds_at,
};
use crate::editor::logos::LogosSourceMap;
use crate::editor::lsp_sync::{PositionEncoding, byte_to_lsp_pos, lsp_pos_to_byte};
use crate::editor::selection::{CursorSet, Selection};
use crate::editor::state::{DocumentId, DocumentState};
use crate::editor::syntax::HighlightKind;
use crate::lsp::client::LspStatus;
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
    FormatRequested {
        path: HostPath,
        tab_size: u32,
    },
}

#[derive(Debug, Clone)]
struct AutocompleteState {
    items: Vec<CompletionItem>,
    selected: usize,
}

#[derive(Debug, Clone, Default)]
struct FindState {
    open: bool,
    query: String,
    case_sensitive: bool,
    matches: Vec<Range<usize>>,
    active_idx: usize,
}

pub fn editor_line_height(font_size: f32, ratio: f32) -> f32 {
    (font_size * ratio).round().max(16.0)
}

const EDITOR_TEXT_LEFT_PAD: f32 = 14.0;
const BREADCRUMB_HEIGHT: f32 = 26.0;

struct LineHitInfo {
    origin_x: Pixels,
    shaped: gpui::ShapedLine,
    vis_to_raw: Vec<usize>,
}

/// Zed-inspired virtualized GPUI code editor view:
/// single-pass HarfBuzz shaping (`shape_line`), overlaid caret quad (`0.00px` shift),
/// indent guides, matching bracket highlight, inline diagnostics that remain visible
/// on the selected line, cursor-anchored autocomplete & hover popovers, in-file Find
/// (`Ctrl+F`), smart Enter/pairs/comments, multi-line indent, and IME (`EntityInputHandler`).
pub struct EditorView {
    focus_handle: FocusHandle,
    document: Entity<DocumentState>,
    scroll_handle: UniformListScrollHandle,
    line_hits: Rc<RefCell<HashMap<usize, LineHitInfo>>>,
    caret_screen_pos: Rc<RefCell<Option<(Pixels, Pixels)>>>,
    editor_bounds: Rc<RefCell<Bounds<Pixels>>>,
    pub marked_range: Option<Range<usize>>,
    dragging_selection: bool,
    autocomplete: Option<AutocompleteState>,
    hover_text: Option<String>,
    hover_line: Option<usize>,
    hover_anchor: Option<(f32, f32)>,
    hover_target: Option<(usize, usize)>,
    hover_task: Option<gpui::Task<()>>,
    find: FindState,
    find_focused: bool,
    project_root: Option<HostPath>,
    active_lsp_label: Option<String>,
    active_lsp_status: LspStatus,
    last_line_height: f32,
}

impl EditorView {
    pub fn new(document: Entity<DocumentState>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            document,
            scroll_handle: UniformListScrollHandle::new(),
            line_hits: Rc::new(RefCell::new(HashMap::new())),
            caret_screen_pos: Rc::new(RefCell::new(None)),
            editor_bounds: Rc::new(RefCell::new(Bounds::default())),
            marked_range: None,
            dragging_selection: false,
            autocomplete: None,
            hover_text: None,
            hover_line: None,
            hover_anchor: None,
            hover_target: None,
            hover_task: None,
            find: FindState::default(),
            find_focused: false,
            project_root: None,
            active_lsp_label: None,
            active_lsp_status: LspStatus::Stopped,
            last_line_height: 22.0,
        }
    }

    pub fn set_context(
        &mut self,
        project_root: Option<HostPath>,
        lsp_label: Option<String>,
        lsp_status: LspStatus,
        cx: &mut Context<Self>,
    ) {
        self.project_root = project_root;
        self.active_lsp_label = lsp_label;
        self.active_lsp_status = lsp_status;
        cx.notify();
    }

    pub fn line_height_px(&self) -> f32 {
        self.last_line_height
    }

    pub fn notify_ime_edit(
        &mut self,
        change: TextDocumentContentChangeEvent,
        cx: &mut Context<Self>,
    ) {
        self.hover_text = None;
        self.autocomplete = None;
        self.refresh_find_matches(cx);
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
        self.hover_line = None;
        self.refresh_find_matches(cx);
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
        let target_line = self.hover_line.unwrap_or_else(|| {
            let doc = self.document.read(cx);
            doc.buffer.byte_to_line(doc.cursors.primary().head)
        });
        let mut sections = Vec::new();
        {
            let doc = self.document.read(cx);
            if let Some(diags) = doc.diagnostics_by_line.get(&(target_line as u32)) {
                for d in diags {
                    sections.push(d.message.clone());
                }
            }
        }
        if let Some(h) = hover {
            let txt = hover_to_plain_text(&h);
            if !txt.is_empty() {
                sections.push(txt);
            }
        }
        if sections.is_empty() {
            self.hover_text = None;
            self.hover_line = None;
            self.hover_anchor = None;
        } else {
            self.hover_text = Some(sections.join("\n\n"));
            self.hover_line = Some(target_line);
        }
        cx.notify();
    }

    fn schedule_mouse_hover(
        &mut self,
        line_idx: usize,
        raw_col: usize,
        local_x: f32,
        local_y: f32,
        cx: &mut Context<Self>,
    ) {
        if self.autocomplete.is_some() || self.dragging_selection {
            return;
        }
        let bucket = (line_idx, raw_col / 2);
        if self.hover_target == Some(bucket) {
            return;
        }
        self.hover_target = Some(bucket);
        self.hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(450))
                .await;
            let _ = this.update(cx, |ed, cx| {
                let (diag_text, lsp_req) = {
                    let doc = ed.document.read(cx);
                    let diags = doc
                        .diagnostics_by_line
                        .get(&(line_idx as u32))
                        .map(|ds| {
                            ds.iter()
                                .map(|d| d.message.clone())
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .filter(|s| !s.is_empty());
                    let req = doc.supports_lsp().then(|| {
                        let byte = doc.buffer.clamp_to_char_boundary(
                            doc.buffer.line_to_byte(line_idx) + raw_col,
                        );
                        let pos: Position =
                            byte_to_lsp_pos(doc.buffer.rope(), byte, PositionEncoding::Utf16)
                                .into();
                        (doc.path.clone(), pos)
                    });
                    (diags, req)
                };
                ed.hover_line = Some(line_idx);
                ed.hover_anchor = Some((local_x, local_y));
                if let Some(msg) = diag_text {
                    ed.hover_text = Some(msg);
                    cx.notify();
                } else {
                    ed.hover_text = None;
                }
                if let Some((path, position)) = lsp_req {
                    cx.emit(EditorViewEvent::HoverRequested { path, position });
                }
            });
        }));
    }

    pub fn apply_lsp_edits(&mut self, mut edits: Vec<TextEdit>, cx: &mut Context<Self>) {
        if edits.is_empty() {
            return;
        }
        // Apply from bottom to top so earlier LSP offsets stay valid.
        edits.sort_by(|a, b| {
            (b.range.start.line, b.range.start.character)
                .cmp(&(a.range.start.line, a.range.start.character))
        });
        let last_change = self.document.update(cx, |doc, _| {
            let mut last = None;
            for edit in edits {
                let s = lsp_pos_to_byte(
                    doc.buffer.rope(),
                    edit.range.start.into(),
                    PositionEncoding::Utf16,
                );
                let e = lsp_pos_to_byte(
                    doc.buffer.rope(),
                    edit.range.end.into(),
                    PositionEncoding::Utf16,
                );
                last = Some(doc.apply_edit(s.min(e)..s.max(e), &edit.new_text));
            }
            last
        });
        if let Some(change) = last_change {
            self.refresh_find_matches(cx);
            self.emit_edited(change, cx);
            cx.notify();
        }
    }

    pub fn dismiss_popups(&mut self, cx: &mut Context<Self>) -> bool {
        if self.find.open {
            self.find.open = false;
            self.find_focused = false;
            cx.notify();
            return true;
        }
        let had = self.autocomplete.take().is_some() || self.hover_text.take().is_some();
        self.hover_line = None;
        if had {
            cx.notify();
        }
        had
    }

    pub fn open_find(&mut self, cx: &mut Context<Self>) {
        let selected = {
            let doc = self.document.read(cx);
            let sel = doc.cursors.primary();
            if sel.is_empty() {
                None
            } else {
                let s = doc.buffer.slice_string(sel.range());
                (!s.contains('\n') && s.len() <= 80).then_some(s)
            }
        };
        if let Some(q) = selected {
            self.find.query = q;
        }
        self.find.open = true;
        self.find_focused = true;
        self.refresh_find_matches(cx);
        cx.notify();
    }

    fn refresh_find_matches(&mut self, cx: &App) {
        if !self.find.open || self.find.query.is_empty() {
            self.find.matches.clear();
            self.find.active_idx = 0;
            return;
        }
        let text = self.document.read(cx).buffer.full_string();
        self.find.matches = find_all_matches(&text, &self.find.query, self.find.case_sensitive);
        if self.find.active_idx >= self.find.matches.len() {
            self.find.active_idx = 0;
        }
    }

    fn step_find_match(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.find.matches.is_empty() {
            return;
        }
        let len = self.find.matches.len();
        self.find.active_idx = if forward {
            (self.find.active_idx + 1) % len
        } else {
            (self.find.active_idx + len - 1) % len
        };
        let range = self.find.matches[self.find.active_idx].clone();
        self.document.update(cx, |doc, _| {
            doc.cursors.set_primary(Selection {
                anchor: range.start,
                head: range.end,
            });
        });
        self.scroll_to_cursor(cx);
        self.emit_cursor_moved(cx);
        cx.notify();
    }

    pub fn jump_to_lsp_position(&mut self, pos: Position, cx: &mut Context<Self>) {
        let line_diag = self.document.update(cx, |doc, _| {
            let byte = lsp_pos_to_byte(doc.buffer.rope(), pos.into(), PositionEncoding::Utf16);
            doc.cursors.set_caret(byte);
            let line = doc.buffer.byte_to_line(byte);
            doc.diagnostics_by_line.get(&(line as u32)).map(|ds| {
                (
                    line,
                    ds.iter()
                        .map(|d| d.message.clone())
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            })
        });
        self.autocomplete = None;
        if let Some((line, msg)) = line_diag {
            self.hover_text = Some(msg);
            self.hover_line = Some(line);
        } else {
            self.hover_text = None;
            self.hover_line = None;
        }
        self.scroll_to_cursor(cx);
        self.emit_cursor_moved(cx);
        cx.notify();
    }

    fn syntax_color(kind: HighlightKind, pal: &SyntaxPalette, default_text: Hsla) -> Hsla {
        match kind {
            HighlightKind::Normal => default_text,
            HighlightKind::Keyword => pal.keyword.into(),
            HighlightKind::Type => pal.ty.into(),
            HighlightKind::Function => pal.function.into(),
            HighlightKind::String => pal.string.into(),
            HighlightKind::Number => pal.number.into(),
            HighlightKind::Comment => pal.comment.into(),
            HighlightKind::Preprocessor => pal.preprocessor.into(),
            HighlightKind::Attribute => pal.attribute.into(),
            HighlightKind::Operator => pal.operator.into(),
            HighlightKind::LogosDirective => pal.logos_directive.into(),
            HighlightKind::LogosClassName => pal.logos_class.into(),
        }
    }

    fn scroll_to_cursor(&mut self, cx: &App) {
        let doc = self.document.read(cx);
        let line = doc.buffer.byte_to_line(doc.cursors.primary().head);
        self.scroll_handle
            .scroll_to_item(line, gpui::ScrollStrategy::Nearest);
    }

    fn current_lsp_target(&self, cx: &App) -> (HostPath, Position) {
        let doc = self.document.read(cx);
        let pos: Position = byte_to_lsp_pos(
            doc.buffer.rope(),
            doc.cursors.primary().head,
            PositionEncoding::Utf16,
        )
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
        self.refresh_find_matches(cx);
        self.scroll_to_cursor(cx);
        self.emit_edited(change, cx);
        cx.notify();
    }

    fn handle_find_key_down(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.find.open || !self.find_focused {
            return false;
        }
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        match key {
            "escape" => {
                self.find.open = false;
                self.find_focused = false;
                cx.notify();
                true
            }
            "enter" => {
                self.step_find_match(!mods.shift, cx);
                true
            }
            "backspace" => {
                self.find.query.pop();
                self.refresh_find_matches(cx);
                cx.notify();
                true
            }
            _ if mods.control && key.eq_ignore_ascii_case("v") => {
                if let Some(item) = cx.read_from_clipboard()
                    && let Some(text) = item.text()
                {
                    let cleaned = text.lines().next().unwrap_or("");
                    self.find.query.push_str(cleaned);
                    self.refresh_find_matches(cx);
                    cx.notify();
                }
                true
            }
            _ if !mods.control && !mods.alt && !mods.platform => {
                if let Some(ref ch) = event.keystroke.key_char
                    && !ch.chars().any(char::is_control)
                {
                    self.find.query.push_str(ch);
                    self.refresh_find_matches(cx);
                    cx.notify();
                    return true;
                }
                if key == "space" {
                    self.find.query.push(' ');
                    self.refresh_find_matches(cx);
                    cx.notify();
                    return true;
                }
                if key.chars().count() == 1 && !key.chars().any(char::is_control) {
                    let ch = if mods.shift {
                        key.to_uppercase()
                    } else {
                        key.to_owned()
                    };
                    self.find.query.push_str(&ch);
                    self.refresh_find_matches(cx);
                    cx.notify();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.handle_find_key_down(event, cx) {
            cx.stop_propagation();
            return;
        }

        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        let (tab_size, auto_close_pairs) = {
            let cfg = &cx.global::<AppState>().config;
            (usize::from(cfg.tab_size.max(2)), cfg.auto_close_pairs)
        };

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

        if key == "escape" {
            let had_popup = self.hover_text.take().is_some() || self.find.open;
            if had_popup {
                self.hover_line = None;
                self.find.open = false;
                self.find_focused = false;
                cx.notify();
                cx.stop_propagation();
                return;
            }
            let collapsed = self.document.update(cx, |doc, _| {
                if doc.cursors.is_multi() {
                    doc.cursors.collapse_to_primary();
                    true
                } else {
                    false
                }
            });
            if collapsed {
                self.emit_cursor_moved(cx);
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }

        // Font zoom (Zed style: Ctrl+= / Ctrl+- / Ctrl+0)
        if mods.control && matches!(key, "=" | "+") {
            let cur = cx.global::<AppState>().config.editor_font_size;
            cx.global_mut::<AppState>().set_editor_font_size(cur + 1.0);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if mods.control && key == "-" {
            let cur = cx.global::<AppState>().config.editor_font_size;
            cx.global_mut::<AppState>().set_editor_font_size(cur - 1.0);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if mods.control && key == "0" {
            cx.global_mut::<AppState>().set_editor_font_size(14.0);
            cx.notify();
            cx.stop_propagation();
            return;
        }

        if mods.control && key.eq_ignore_ascii_case("f") {
            self.open_find(cx);
            cx.stop_propagation();
            return;
        }

        if mods.shift && mods.alt && key.eq_ignore_ascii_case("f") {
            let path = self.document.read(cx).path.clone();
            cx.emit(EditorViewEvent::FormatRequested {
                path,
                tab_size: tab_size as u32,
            });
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

        if mods.control && key == "/" {
            let prefix = self.document.read(cx).language.line_comment();
            if let Some(comment) = prefix {
                let change = self.document.update(cx, |doc, _| {
                    let r = doc.cursors.primary().range();
                    let (rep_range, rep_text) = toggle_line_comments(&doc.buffer, r, comment);
                    doc.apply_edit(rep_range, &rep_text)
                });
                self.refresh_find_matches(cx);
                self.emit_edited(change, cx);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        if mods.control && key.eq_ignore_ascii_case("d") {
            self.document.update(cx, |doc, _| {
                let primary = doc.cursors.primary();
                if primary.is_empty() {
                    let bounds = word_bounds_at(&doc.buffer, primary.head);
                    doc.cursors.set_primary(Selection {
                        anchor: bounds.start,
                        head: bounds.end,
                    });
                } else {
                    let needle = doc.buffer.slice_string(primary.range());
                    if !needle.is_empty() {
                        let haystack = doc.buffer.full_string();
                        let last_end = doc
                            .cursors
                            .selections()
                            .iter()
                            .map(|s| s.range().end)
                            .max()
                            .unwrap_or(0);
                        let existing: Vec<Range<usize>> = doc
                            .cursors
                            .selections()
                            .iter()
                            .map(|s| s.range())
                            .collect();
                        let mut found = haystack[last_end..]
                            .find(&needle)
                            .map(|rel| (last_end + rel)..(last_end + rel + needle.len()));
                        if found.is_none() || existing.iter().any(|r| Some(r) == found.as_ref()) {
                            let mut search_from = 0usize;
                            while let Some(rel) = haystack[search_from..].find(&needle) {
                                let cand = (search_from + rel)..(search_from + rel + needle.len());
                                if !existing.contains(&cand) {
                                    found = Some(cand);
                                    break;
                                }
                                search_from += rel + needle.len().max(1);
                            }
                        }
                        if let Some(next_range) = found {
                            doc.cursors.add_selection(Selection {
                                anchor: next_range.start,
                                head: next_range.end,
                            });
                        }
                    }
                }
            });
            self.scroll_to_cursor(cx);
            self.emit_cursor_moved(cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }

        if mods.control && key.eq_ignore_ascii_case("z") {
            let change = self.document.update(cx, |doc, _| {
                if mods.shift { doc.redo() } else { doc.undo() }
            });
            if let Some(ch) = change {
                self.hover_text = None;
                self.autocomplete = None;
                self.refresh_find_matches(cx);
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
                doc.cursors.set_primary(Selection {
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
                (!sel.is_empty()).then(|| doc.buffer.slice_string(sel.range()))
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
                self.refresh_find_matches(cx);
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
                self.refresh_find_matches(cx);
                self.scroll_to_cursor(cx);
                self.emit_edited(change, cx);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        // Ctrl word navigation & deletion / document jumps
        if mods.control && !mods.alt && !mods.platform {
            let extend = mods.shift;
            let mut moved = false;
            let mut change: Option<TextDocumentContentChangeEvent> = None;
            self.document.update(cx, |doc, _| {
                let sel = doc.cursors.primary();
                let pos = sel.head;
                let move_to = |doc: &mut DocumentState, target: usize| {
                    if extend {
                        doc.cursors.set_primary(Selection {
                            anchor: sel.anchor,
                            head: target,
                        });
                    } else {
                        doc.cursors.set_caret(target);
                    }
                };
                match key {
                    "left" => {
                        move_to(doc, prev_word_boundary(&doc.buffer, pos));
                        moved = true;
                    }
                    "right" => {
                        move_to(doc, next_word_boundary(&doc.buffer, pos));
                        moved = true;
                    }
                    "home" => {
                        move_to(doc, 0);
                        moved = true;
                    }
                    "end" => {
                        move_to(doc, doc.buffer.len_bytes());
                        moved = true;
                    }
                    "backspace" => {
                        let start = if !sel.is_empty() {
                            sel.range().start
                        } else {
                            prev_word_boundary(&doc.buffer, pos)
                        };
                        let end = if !sel.is_empty() {
                            sel.range().end
                        } else {
                            pos
                        };
                        if start < end {
                            change = Some(doc.apply_edit(start..end, ""));
                        }
                    }
                    "delete" => {
                        let start = if !sel.is_empty() {
                            sel.range().start
                        } else {
                            pos
                        };
                        let end = if !sel.is_empty() {
                            sel.range().end
                        } else {
                            next_word_boundary(&doc.buffer, pos)
                        };
                        if start < end {
                            change = Some(doc.apply_edit(start..end, ""));
                        }
                    }
                    _ => {}
                }
            });
            if let Some(ch) = change {
                self.refresh_find_matches(cx);
                self.scroll_to_cursor(cx);
                self.emit_edited(ch, cx);
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if moved {
                self.autocomplete = None;
                self.scroll_to_cursor(cx);
                self.emit_cursor_moved(cx);
                cx.notify();
                cx.stop_propagation();
                return;
            }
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
                    doc.cursors.set_primary(Selection {
                        anchor: sel.anchor,
                        head: target,
                    });
                } else {
                    doc.cursors.set_caret(target);
                }
            };
            match key {
                "backspace" => {
                    if doc.cursors.is_multi() {
                        edit_change = doc.delete_backward_all();
                    } else if !sel.is_empty() {
                        edit_change = Some(doc.apply_edit(replace_range, ""));
                    } else {
                        let prev = CursorSet::prev_grapheme(&doc.buffer, pos);
                        let next = CursorSet::next_grapheme(&doc.buffer, pos);
                        if prev < pos {
                            let del_end = if auto_close_pairs && next > pos {
                                let open = doc.buffer.slice_string(prev..pos).chars().next();
                                let close = doc.buffer.slice_string(pos..next).chars().next();
                                if let (Some(o), Some(c)) = (open, close)
                                    && is_closing_pair(o, c)
                                {
                                    next
                                } else {
                                    pos
                                }
                            } else {
                                pos
                            };
                            edit_change = Some(doc.apply_edit(prev..del_end, ""));
                        }
                    }
                }
                "delete" => {
                    if doc.cursors.is_multi() {
                        edit_change = Some(doc.apply_edit_all(""));
                    } else if !sel.is_empty() {
                        edit_change = Some(doc.apply_edit(replace_range, ""));
                    } else {
                        let next = CursorSet::next_grapheme(&doc.buffer, pos);
                        if next > pos {
                            edit_change = Some(doc.apply_edit(pos..next, ""));
                        }
                    }
                }
                "enter" => {
                    let line = doc.buffer.byte_to_line(replace_range.start);
                    let line_start = doc.buffer.line_to_byte(line);
                    let line_text = doc.buffer.line_slice_str(line).into_owned();
                    let col = replace_range.start.saturating_sub(line_start);
                    let (inserted, caret_delta) = compute_enter_indent(&line_text, col, tab_size);
                    let ch = doc.apply_edit(replace_range.clone(), &inserted);
                    doc.cursors.set_caret(replace_range.start + caret_delta);
                    edit_change = Some(ch);
                }
                "tab" => {
                    let spans_newline = !sel.is_empty()
                        && doc.buffer.slice_string(replace_range.clone()).contains('\n');
                    if mods.shift || spans_newline {
                        let (r, txt) =
                            shift_lines_indent(&doc.buffer, replace_range, tab_size, mods.shift);
                        edit_change = Some(doc.apply_edit(r, &txt));
                    } else {
                        edit_change = Some(doc.apply_edit(replace_range, &" ".repeat(tab_size)));
                    }
                }
                "space" => {
                    edit_change = Some(doc.apply_edit_all(" "));
                }
                "left" => {
                    move_to(doc, CursorSet::prev_grapheme(&doc.buffer, pos));
                    moved = true;
                }
                "right" => {
                    move_to(doc, CursorSet::next_grapheme(&doc.buffer, pos));
                    moved = true;
                }
                "up" | "pageup" => {
                    let step = if key == "pageup" { 20usize } else { 1usize };
                    let line = doc.buffer.byte_to_line(pos);
                    let target_line = line.saturating_sub(step);
                    let col = pos - doc.buffer.line_to_byte(line);
                    let t_len = doc.buffer.line_slice_str(target_line).len();
                    let target = doc
                        .buffer
                        .clamp_to_char_boundary(doc.buffer.line_to_byte(target_line) + col.min(t_len));
                    move_to(doc, target);
                    moved = true;
                }
                "down" | "pagedown" => {
                    let step = if key == "pagedown" { 20usize } else { 1usize };
                    let line = doc.buffer.byte_to_line(pos);
                    let last_line = doc.buffer.line_count().saturating_sub(1);
                    let target_line = (line + step).min(last_line);
                    let col = pos - doc.buffer.line_to_byte(line);
                    let t_len = doc.buffer.line_slice_str(target_line).len();
                    let target = doc
                        .buffer
                        .clamp_to_char_boundary(doc.buffer.line_to_byte(target_line) + col.min(t_len));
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
                    let text_opt = event
                        .keystroke
                        .key_char
                        .clone()
                        .filter(|ch| !ch.chars().any(char::is_control))
                        .or_else(|| {
                            (key.chars().count() == 1 && !key.chars().any(char::is_control)).then(
                                || {
                                    if mods.shift {
                                        key.to_uppercase()
                                    } else {
                                        key.to_owned()
                                    }
                                },
                            )
                        });
                    if let Some(ch_str) = text_opt {
                        trigger_completion = ch_str == "." || ch_str == ":";
                        if auto_close_pairs && ch_str.chars().count() == 1 && sel.is_empty()
                            && let Some(c) = ch_str.chars().next()
                        {
                            // Skip over existing closing delimiter instead of doubling it.
                            let next = CursorSet::next_grapheme(&doc.buffer, pos);
                            let next_ch = (next > pos)
                                .then(|| doc.buffer.slice_string(pos..next).chars().next())
                                .flatten();
                            if matches!(c, ')' | ']' | '}' | '"' | '\'') && next_ch == Some(c) {
                                doc.cursors.set_caret(next);
                                moved = true;
                            } else if let Some(closing) = auto_pair_closing(c) {
                                let pair = format!("{c}{closing}");
                                let ch = doc.apply_edit(replace_range.clone(), &pair);
                                doc.cursors.set_caret(replace_range.start + c.len_utf8());
                                edit_change = Some(ch);
                            } else {
                                edit_change = Some(doc.apply_edit(replace_range, &ch_str));
                            }
                        } else if doc.cursors.is_multi() {
                            edit_change = Some(doc.apply_edit_all(&ch_str));
                        } else {
                            edit_change = Some(doc.apply_edit(replace_range, &ch_str));
                        }
                    }
                }
            }
        });

        if let Some(ch) = edit_change {
            self.hover_text = None;
            self.hover_line = None;
            if !trigger_completion {
                self.autocomplete = None;
            }
            self.refresh_find_matches(cx);
            self.scroll_to_cursor(cx);
            self.emit_edited(ch, cx);
            if trigger_completion && self.document.read(cx).supports_lsp() {
                let (path, position) = self.current_lsp_target(cx);
                cx.emit(EditorViewEvent::CompletionRequested { path, position });
            }
            cx.notify();
            cx.stop_propagation();
        } else if moved {
            self.autocomplete = None;
            self.hover_text = None;
            self.hover_line = None;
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
        let (
            theme,
            fonts,
            font_size,
            line_height_ratio,
            tab_size,
            show_indent_guides,
            show_invisibles,
            inline_diagnostics,
        ) = {
            let state = cx.global::<AppState>();
            let cfg = &state.config;
            (
                state.theme,
                state.fonts.clone(),
                cfg.editor_font_size.clamp(10.0, 26.0),
                cfg.editor_line_height.clamp(1.2, 2.0),
                usize::from(cfg.tab_size.max(2)),
                cfg.show_indent_guides,
                cfg.show_invisibles,
                cfg.inline_diagnostics,
            )
        };
        let line_height = editor_line_height(font_size, line_height_ratio);
        self.last_line_height = line_height;
        let focused = self.focus_handle.is_focused(window);
        let (line_count, doc_path, doc_lang, bracket_pair) = {
            let doc = self.document.read(cx);
            let pair = find_matching_bracket(&doc.buffer, doc.cursors.primary().head);
            (doc.buffer.line_count(), doc.path.clone(), doc.language, pair)
        };
        let doc_entity = self.document.clone();
        let mono = fonts.mono(FontWeight::NORMAL);
        let ui = fonts.ui(FontWeight::NORMAL);
        let tabular = fonts.tabular(FontWeight::NORMAL);
        let gutter_width = if line_count >= 10_000 {
            72.0
        } else if line_count >= 1_000 {
            64.0
        } else {
            54.0
        };
        let line_hits = Rc::clone(&self.line_hits);
        line_hits.borrow_mut().clear();
        let caret_pos_cell = Rc::clone(&self.caret_screen_pos);
        *caret_pos_cell.borrow_mut() = None;

        let active_line_bg: Hsla = theme.syntax.active_line.into();
        let selection_bg: Hsla = theme.syntax.selection.into();
        let indent_guide_color: Hsla = theme.syntax.indent_guide.into();
        let bracket_bg: Hsla = theme.syntax.bracket_match_bg.into();
        let bracket_border: Hsla = theme.syntax.bracket_match_border.into();
        let search_bg: Hsla = theme.syntax.search_match.into();
        let search_active_bg: Hsla = theme.syntax.search_match_active.into();
        let gutter_rule: Hsla = theme.border_hairline.into();
        let caret_color: Hsla = theme.accent.into();
        let syntax_pal = theme.syntax;
        let find_matches = self.find.open.then(|| self.find.matches.clone());
        let find_active_idx = self.find.active_idx;

        // Breadcrumb bar (Zed style: relative path + language + active LSP server pill).
        let rel_path = self
            .project_root
            .as_ref()
            .and_then(|r| doc_path.as_path().strip_prefix(r.as_path()).ok())
            .map(|p| p.to_string_lossy().replace('/', " › "))
            .unwrap_or_else(|| doc_path.to_lossy_string());
        let lsp_badge = self.active_lsp_label.clone().map(|srv| {
            let dot_color = match self.active_lsp_status {
                LspStatus::Ready => theme.success,
                LspStatus::Starting => theme.caution,
                LspStatus::Crashed { .. } => theme.danger,
                _ => theme.text_muted,
            };
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .px(px(7.0))
                .h(px(18.0))
                .rounded(px(4.0))
                .bg(theme.bg_badge)
                .child(div().size(px(6.0)).rounded_full().bg(dot_color))
                .child(
                    div()
                        .font(tabular.clone())
                        .text_size(px(10.5))
                        .text_color(theme.text_secondary)
                        .child(format!("{srv} · {}", self.active_lsp_status.short_label())),
                )
        });
        let breadcrumb = div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(BREADCRUMB_HEIGHT))
            .px(px(14.0))
            .flex_shrink_0()
            .bg(theme.bg_canvas)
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
                            .size(px(7.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(gpui::rgb(doc_lang.file_tint())),
                    )
                    .child(
                        div()
                            .truncate()
                            .font(ui.clone())
                            .text_size(px(11.5))
                            .text_color(theme.text_secondary)
                            .child(rel_path),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .child(
                        div()
                            .font(tabular.clone())
                            .text_size(px(10.5))
                            .text_color(theme.text_muted)
                            .child(doc_lang.label()),
                    )
                    .when_some(lsp_badge, |el, badge| el.child(badge)),
            );

        // Find overlay bar (Zed top-right floating search strip).
        let find_overlay = self.find.open.then(|| {
            let count_label = if self.find.query.is_empty() {
                String::new()
            } else if self.find.matches.is_empty() {
                "0 / 0".to_owned()
            } else {
                format!("{}/{}", self.find.active_idx + 1, self.find.matches.len())
            };
            let case_on = self.find.case_sensitive;
            div()
                .id("editor-find-bar")
                .absolute()
                .right(px(14.0))
                .top(px(BREADCRUMB_HEIGHT + 8.0))
                .h(px(34.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .rounded(theme.radius_sm())
                .bg(theme.bg_overlay)
                .border_1()
                .border_color(if self.find_focused {
                    theme.accent
                } else {
                    theme.border_strong
                })
                .shadow(theme.shadow_overlay())
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                    this.find_focused = true;
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .w(px(180.0))
                        .truncate()
                        .font(mono.clone())
                        .text_size(px(12.0))
                        .text_color(if self.find.query.is_empty() {
                            theme.text_muted
                        } else {
                            theme.text_primary
                        })
                        .child(if self.find.query.is_empty() {
                            "Find in file...".to_owned()
                        } else {
                            self.find.query.clone()
                        }),
                )
                .when(!count_label.is_empty(), |el| {
                    el.child(
                        div()
                            .font(tabular.clone())
                            .text_size(px(10.5))
                            .text_color(theme.text_muted)
                            .child(count_label),
                    )
                })
                .child(
                    div()
                        .id("find-case-btn")
                        .px(px(5.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .rounded(px(4.0))
                        .bg(if case_on {
                            theme.bg_selected.into()
                        } else {
                            Hsla::transparent_black()
                        })
                        .hover(|s| s.bg(theme.bg_hover))
                        .font(tabular.clone())
                        .text_size(px(11.0))
                        .text_color(if case_on {
                            theme.accent
                        } else {
                            theme.text_muted
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.find.case_sensitive = !this.find.case_sensitive;
                            this.refresh_find_matches(cx);
                            cx.notify();
                        }))
                        .child("Aa"),
                )
                .child(
                    div()
                        .id("find-prev-btn")
                        .px(px(5.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .rounded(px(4.0))
                        .hover(|s| s.bg(theme.bg_hover))
                        .text_size(px(11.0))
                        .text_color(theme.text_secondary)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.step_find_match(false, cx);
                        }))
                        .child("↑"),
                )
                .child(
                    div()
                        .id("find-next-btn")
                        .px(px(5.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .rounded(px(4.0))
                        .hover(|s| s.bg(theme.bg_hover))
                        .text_size(px(11.0))
                        .text_color(theme.text_secondary)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.step_find_match(true, cx);
                        }))
                        .child("↓"),
                )
                .child(
                    div()
                        .id("find-close-btn")
                        .px(px(5.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .rounded(px(4.0))
                        .hover(|s| s.bg(theme.bg_hover))
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.find.open = false;
                            this.find_focused = false;
                            cx.notify();
                        }))
                        .child("×"),
                )
        });

        // Exact cursor-anchored autocomplete & hover popovers clamped inside the editor viewport.
        let (caret_line_num, caret_col_chars) = {
            let doc = self.document.read(cx);
            let pos = doc.cursors.primary().head;
            let line = doc.buffer.byte_to_line(pos);
            let start = doc.buffer.line_to_byte(line);
            let col = doc.buffer.slice_string(start..pos).chars().count();
            (line, col)
        };
        let ed_bounds = *self.editor_bounds.borrow();
        let ed_w: f32 = ed_bounds.size.width.into();
        let ed_h: f32 = ed_bounds.size.height.into();
        let (anchor_x, anchor_y) = if let Some((cx_pos, cy_pos)) = *self.caret_screen_pos.borrow() {
            let ox: f32 = ed_bounds.origin.x.into();
            let oy: f32 = ed_bounds.origin.y.into();
            let rx: f32 = f32::from(cx_pos) - ox;
            let ry: f32 = f32::from(cy_pos) - oy;
            (rx, ry)
        } else {
            let char_adv = font_size * 0.60;
            (
                gutter_width + EDITOR_TEXT_LEFT_PAD + (caret_col_chars as f32) * char_adv,
                44.0,
            )
        };
        let max_left = if ed_w > 420.0 {
            ed_w - 392.0
        } else {
            760.0
        };
        let ac_left = anchor_x.clamp(gutter_width + 4.0, max_left.max(gutter_width + 4.0));
        let ac_overlay = self.autocomplete.as_ref().map(|ac| {
            let max_visible = 9;
            let start = ac.selected.saturating_sub(max_visible - 1);
            let end = (start + max_visible).min(ac.items.len());
            let selected_idx = ac.selected;
            let est_h = ((end - start) as f32) * 24.0 + 10.0;
            let ac_top = if ed_h > 0.0 && anchor_y + line_height + est_h > ed_h {
                (anchor_y - est_h - 4.0).max(4.0)
            } else {
                anchor_y + line_height + 2.0
            };
            let hover_bg: Hsla = theme.bg_hover.into();
            let sel_bg: Hsla = theme.bg_selected.into();
            let items: Vec<(usize, &'static str, Hsla, String, Option<String>)> = ac.items
                [start..end]
                .iter()
                .enumerate()
                .map(|(offset, item)| {
                    let (tag, col) = completion_kind_badge(item.kind, &syntax_pal, theme.text_muted.into());
                    (
                        start + offset,
                        tag,
                        col,
                        item.label.clone(),
                        item.detail.clone(),
                    )
                })
                .collect();

            div()
                .absolute()
                .left(px(ac_left))
                .top(px(BREADCRUMB_HEIGHT + ac_top))
                .w(px(380.0))
                .py(px(4.0))
                .rounded(theme.radius_sm())
                .bg(theme.bg_overlay)
                .border_1()
                .border_color(theme.border_strong)
                .shadow(theme.shadow_overlay())
                .flex()
                .flex_col()
                .children(items.into_iter().map(|(idx, kind_tag, kind_color, label, detail)| {
                    let is_sel = idx == selected_idx;
                    div()
                        .id(("ac-item", idx))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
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
                                .w(px(24.0))
                                .flex_shrink_0()
                                .font(mono.clone())
                                .text_size(px(10.5))
                                .text_color(kind_color)
                                .child(kind_tag),
                        )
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
                                    .flex_1()
                                    .min_w_0()
                                    .text_right()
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
            let line_hint = self
                .hover_line
                .unwrap_or(caret_line_num)
                .saturating_add(1);
            let (hx, hy) = self.hover_anchor.unwrap_or((anchor_x, anchor_y));
            let h_max_left = if ed_w > 480.0 {
                ed_w - 472.0
            } else {
                640.0
            };
            let h_left = hx.clamp(gutter_width + 8.0, h_max_left.max(gutter_width + 8.0));
            let h_top = if ed_h > 0.0 && hy + line_height + 110.0 > ed_h {
                (hy - 96.0).max(8.0)
            } else {
                hy + line_height + 4.0
            };
            div()
                .absolute()
                .left(px(h_left))
                .top(px(BREADCRUMB_HEIGHT + h_top))
                .max_w(px(460.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(theme.radius_sm())
                .bg(theme.bg_overlay)
                .border_1()
                .border_color(theme.border_strong)
                .shadow(theme.shadow_overlay())
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .font(tabular.clone())
                        .text_size(px(10.0))
                        .text_color(theme.text_muted)
                        .child(format!("Line {line_hint}")),
                )
                .child(
                    div()
                        .font(mono.clone())
                        .text_size(px(11.5))
                        .text_color(theme.text_secondary)
                        .child(text.clone()),
                )
        });

        let view_entity = cx.entity().clone();
        let focus_for_ime = self.focus_handle.clone();
        let ed_bounds_cell = Rc::clone(&self.editor_bounds);
        let ed_bounds_for_hover = Rc::clone(&self.editor_bounds);
        let space_advance = window
            .text_system()
            .shape_line(
                SharedString::from(" "),
                px(font_size),
                &[TextRun {
                    len: 1,
                    font: mono.clone(),
                    color: theme.text_primary.into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
                None,
            )
            .width;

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
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| {
                    this.dragging_selection = false;
                }),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.find_focused = false;
                window.focus(&this.focus_handle, cx);
                cx.notify();
            }))
            .child(breadcrumb)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .child(
                        canvas(
                            |bounds, _, _| bounds,
                            move |bounds, _, window, cx| {
                                *ed_bounds_cell.borrow_mut() = bounds;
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
                            cx.processor(move |_this, range: Range<usize>, window, cx| {
                                let doc = doc_entity.read(cx);
                                let all_sels = doc.cursors.selections();
                                let primary_sel = doc.cursors.primary();
                                let caret = primary_sel.head;
                                let active_line = doc.buffer.byte_to_line(caret);
                                let default_text: Hsla = theme.text_primary.into();
                                let danger: Hsla = theme.danger.into();
                                let caution: Hsla = theme.caution.into();
                                let info: Hsla = syntax_pal.info.into();
                                let git_added: Hsla = theme.success.into();
                                let git_modified: Hsla = theme.accent.into();
                                let _muted: Hsla = theme.text_muted.into();

                                range
                                    .map(|line_idx| {
                                        let line_start = doc.buffer.line_to_byte(line_idx);
                                        let line_cow = doc.buffer.line_slice_str(line_idx);
                                        let line_text = line_cow.as_ref().trim_end_matches('\r');
                                        let line_end_byte = line_start + line_text.len();
                                        let spans = doc.syntax.highlight_line(
                                            line_idx,
                                            line_text,
                                            line_start,
                                        );
                                        let is_active = line_idx == active_line;

                                        let line_diags = doc
                                            .diagnostics_by_line
                                            .get(&(line_idx as u32))
                                            .map(Vec::as_slice)
                                            .unwrap_or(&[]);
                                        let gutter_dot =
                                            highest_severity_color(line_diags, danger, caution, info);
                                        let inline_diag = if inline_diagnostics {
                                            line_diags
                                                .iter()
                                                .find(|d| {
                                                    !crate::lsp::diagnostics::is_meta_fatal_diagnostic(d)
                                                })
                                                .or_else(|| {
                                                    (doc.diagnostics.len() <= 1)
                                                        .then(|| line_diags.first())
                                                        .flatten()
                                                })
                                                .map(|d| {
                                                    let col = severity_color(
                                                        d.severity, danger, caution, info,
                                                    );
                                                    let first_line = d
                                                        .message
                                                        .lines()
                                                        .next()
                                                        .unwrap_or("")
                                                        .trim();
                                                    (first_line.to_owned(), col)
                                                })
                                        } else {
                                            None
                                        };

                                        let (expanded, raw_to_vis, vis_to_raw) =
                                            expand_tabs_with_map(line_text, tab_size, show_invisibles);
                                        let indent_cols =
                                            leading_indent_columns(line_text, tab_size);

                                        let mut eol_diag_color: Option<Hsla> = None;
                                        let diag_ranges: Vec<(usize, usize, Hsla)> = line_diags
                                            .iter()
                                            .filter_map(|d| {
                                                let color = severity_color(
                                                    d.severity, danger, caution, info,
                                                );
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
                                                // Never let a zero-width diagnostic at EOL vanish.
                                                if s == line_text.len() && e == line_text.len() {
                                                    eol_diag_color = Some(color);
                                                    return None;
                                                }
                                                let vs = map_byte(&raw_to_vis, s, expanded.len());
                                                let ve_raw = e
                                                    .max(s.saturating_add(1).min(line_text.len()));
                                                let ve =
                                                    map_byte(&raw_to_vis, ve_raw, expanded.len());
                                                (ve > vs).then_some((vs, ve, color))
                                            })
                                            .collect();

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
                                            let c = Self::syntax_color(
                                                span.kind,
                                                &syntax_pal,
                                                default_text,
                                            );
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
                                            px(font_size),
                                            &runs,
                                            None,
                                        );

                                        // Compute search match spans intersecting this line.
                                        let mut match_spans: Vec<(usize, usize, bool)> = Vec::new();
                                        if let Some(ref all_hits) = find_matches {
                                            for (mi, mr) in all_hits.iter().enumerate() {
                                                if mr.end <= line_start {
                                                    continue;
                                                }
                                                if mr.start >= line_end_byte {
                                                    break;
                                                }
                                                let rs = mr.start.saturating_sub(line_start);
                                                let re = mr
                                                    .end
                                                    .saturating_sub(line_start)
                                                    .min(line_text.len());
                                                let vs = map_byte(&raw_to_vis, rs, shaped.len());
                                                let ve = map_byte(&raw_to_vis, re, shaped.len());
                                                if ve > vs {
                                                    match_spans.push((
                                                        vs,
                                                        ve,
                                                        mi == find_active_idx,
                                                    ));
                                                }
                                            }
                                        }

                                        // Compute matching bracket quads on this line.
                                        let mut bracket_spans: Vec<(usize, usize)> = Vec::new();
                                        if let Some((b_open, b_close)) = bracket_pair {
                                            for bp in [b_open, b_close] {
                                                if bp >= line_start && bp < line_end_byte {
                                                    let rs = bp - line_start;
                                                    let vs =
                                                        map_byte(&raw_to_vis, rs, shaped.len());
                                                    let ve = map_byte(
                                                        &raw_to_vis,
                                                        (rs + 1).min(line_text.len()),
                                                        shaped.len(),
                                                    );
                                                    if ve > vs {
                                                        bracket_spans.push((vs, ve));
                                                    }
                                                }
                                            }
                                        }

                                        let git_bar_color = doc
                                            .git_diff
                                            .get(&(line_idx as u32 + 1))
                                            .map(|kind| match kind {
                                                crate::project::git::LineDiffKind::Added => {
                                                    git_added
                                                }
                                                crate::project::git::LineDiffKind::Modified => {
                                                    git_modified
                                                }
                                                crate::project::git::LineDiffKind::Deleted => {
                                                    danger
                                                }
                                            });
                                        let mut caret_vis_cols: Vec<(usize, bool)> = Vec::new();
                                        if focused {
                                            for (si, sel) in all_sels.iter().enumerate() {
                                                if sel.head >= line_start && sel.head <= line_end_byte
                                                {
                                                    let raw_col = sel
                                                        .head
                                                        .saturating_sub(line_start)
                                                        .min(line_text.len());
                                                    caret_vis_cols.push((
                                                        map_byte(&raw_to_vis, raw_col, shaped.len()),
                                                        si == 0,
                                                    ));
                                                }
                                            }
                                        }
                                        let mut sel_vis_spans: Vec<(usize, usize)> = Vec::new();
                                        for sel in all_sels {
                                            let sr = sel.range();
                                            if !sel.is_empty()
                                                && sr.start < line_end_byte
                                                && sr.end > line_start
                                            {
                                                let rs = sr
                                                    .start
                                                    .saturating_sub(line_start)
                                                    .min(line_text.len());
                                                let re = sr
                                                    .end
                                                    .saturating_sub(line_start)
                                                    .min(line_text.len());
                                                let vs = map_byte(&raw_to_vis, rs, shaped.len());
                                                let ve = map_byte(&raw_to_vis, re, shaped.len());
                                                if ve > vs {
                                                    sel_vis_spans.push((vs, ve));
                                                }
                                            }
                                        }

                                        let hits_for_paint = Rc::clone(&line_hits);
                                        let hits_for_click = Rc::clone(&line_hits);
                                        let hits_for_move = Rc::clone(&line_hits);
                                        let caret_cell = Rc::clone(&caret_pos_cell);
                                        let shaped_for_paint = shaped;
                                        let row_entity_doc = doc_entity.clone();
                                        let row_entity_doc_move = doc_entity.clone();
                                        let view_self_down = _this.focus_handle.clone();
                                        let editor_ent_down = cx.entity().clone();
                                        let editor_ent_move = cx.entity().clone();
                                        let ed_bounds_hover = Rc::clone(&ed_bounds_for_hover);
                                        let mono_diag = mono.clone();

                                        div()
                                            .id(("ed-line", line_idx))
                                            .flex()
                                            .items_center()
                                            .w_full()
                                            .h(px(line_height))
                                            .bg(if is_active {
                                                active_line_bg
                                            } else {
                                                Hsla::transparent_black()
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                move |ev, window, cx| {
                                                    window.focus(&view_self_down, cx);
                                                    let raw_col = hits_for_click
                                                        .borrow()
                                                        .get(&line_idx)
                                                        .map(|info| {
                                                            let local_x =
                                                                (ev.position.x - info.origin_x)
                                                                    .max(px(0.0));
                                                            let vis_idx = info
                                                                .shaped
                                                                .closest_index_for_x(local_x);
                                                            info.vis_to_raw
                                                                .get(vis_idx)
                                                                .copied()
                                                                .unwrap_or_else(|| {
                                                                    info.vis_to_raw
                                                                        .last()
                                                                        .copied()
                                                                        .unwrap_or(0)
                                                                })
                                                        })
                                                        .unwrap_or(0);
                                                    let extend = ev.modifiers.shift;
                                                    let add_cursor = ev.modifiers.alt;
                                                    let clicks = ev.click_count;
                                                    row_entity_doc.update(cx, |d, _| {
                                                        let b = d.buffer.line_to_byte(line_idx);
                                                        let raw_line =
                                                            d.buffer.line_slice_str(line_idx);
                                                        let max_len =
                                                            raw_line.trim_end_matches('\r').len();
                                                        let mut col = raw_col.min(max_len);
                                                        while col > 0
                                                            && !raw_line.is_char_boundary(col)
                                                        {
                                                            col -= 1;
                                                        }
                                                        if add_cursor && clicks == 1 {
                                                            d.cursors.add_selection(
                                                                Selection::caret(b + col),
                                                            );
                                                        } else if clicks >= 3 {
                                                            d.cursors.set_primary(Selection {
                                                                anchor: b,
                                                                head: b + max_len,
                                                            });
                                                        } else if clicks == 2 {
                                                            let wb =
                                                                word_bounds_at(&d.buffer, b + col);
                                                            d.cursors.set_primary(Selection {
                                                                anchor: wb.start,
                                                                head: wb.end,
                                                            });
                                                        } else if extend {
                                                            let anchor =
                                                                d.cursors.primary().anchor;
                                                            d.cursors.set_primary(Selection {
                                                                anchor,
                                                                head: b + col,
                                                            });
                                                        } else {
                                                            d.cursors.set_caret(b + col);
                                                        }
                                                    });
                                                    editor_ent_down.update(cx, |ed, cx| {
                                                        ed.find_focused = false;
                                                        ed.dragging_selection = clicks == 1;
                                                        ed.emit_cursor_moved(cx);
                                                        cx.notify();
                                                    });
                                                    cx.stop_propagation();
                                                },
                                            )
                                            .on_mouse_move(move |ev, _, cx| {
                                                let raw_col = hits_for_move
                                                    .borrow()
                                                    .get(&line_idx)
                                                    .map(|info| {
                                                        let local_x =
                                                            (ev.position.x - info.origin_x)
                                                                .max(px(0.0));
                                                        let vis_idx = info
                                                            .shaped
                                                            .closest_index_for_x(local_x);
                                                        info.vis_to_raw
                                                            .get(vis_idx)
                                                            .copied()
                                                            .unwrap_or_else(|| {
                                                                info.vis_to_raw
                                                                    .last()
                                                                    .copied()
                                                                    .unwrap_or(0)
                                                            })
                                                    })
                                                    .unwrap_or(0);
                                                if !editor_ent_move.read(cx).dragging_selection {
                                                    let eb = *ed_bounds_hover.borrow();
                                                    let lx = f32::from(ev.position.x)
                                                        - f32::from(eb.origin.x);
                                                    let ly = f32::from(ev.position.y)
                                                        - f32::from(eb.origin.y);
                                                    editor_ent_move.update(cx, |ed, cx| {
                                                        ed.schedule_mouse_hover(
                                                            line_idx, raw_col, lx, ly, cx,
                                                        );
                                                    });
                                                    return;
                                                }
                                                row_entity_doc_move.update(cx, |d, _| {
                                                    let b = d.buffer.line_to_byte(line_idx);
                                                    let raw_line =
                                                        d.buffer.line_slice_str(line_idx);
                                                    let max_len =
                                                        raw_line.trim_end_matches('\r').len();
                                                    let mut col = raw_col.min(max_len);
                                                    while col > 0
                                                        && !raw_line.is_char_boundary(col)
                                                    {
                                                        col -= 1;
                                                    }
                                                    let anchor = d.cursors.primary().anchor;
                                                    d.cursors.set_primary(Selection {
                                                        anchor,
                                                        head: b + col,
                                                    });
                                                });
                                                cx.notify(editor_ent_move.entity_id());
                                            })
                                            .child(
                                                div()
                                                    .relative()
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
                                                    .when_some(git_bar_color, |g, col| {
                                                        g.child(
                                                            div()
                                                                .absolute()
                                                                .left_0()
                                                                .top_0()
                                                                .bottom_0()
                                                                .w(px(2.5))
                                                                .bg(col),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .size(px(6.0))
                                                            .rounded_full()
                                                            .bg(gutter_dot.unwrap_or(
                                                                Hsla::transparent_black(),
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .font(tabular.clone())
                                                            .text_size(px(
                                                                (font_size - 1.5).max(10.0),
                                                            ))
                                                            .text_color(if is_active {
                                                                theme.active_line_number.into()
                                                            } else {
                                                                Hsla::from(theme.line_number)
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
                                                                // Indent guides (Zed vertical hairlines).
                                                                if show_indent_guides
                                                                    && indent_cols >= tab_size
                                                                {
                                                                    let mut col = tab_size;
                                                                    while col <= indent_cols {
                                                                        let gx = origin.x
                                                                            + space_advance
                                                                                * (col as f32);
                                                                        window.paint_quad(fill(
                                                                            Bounds::new(
                                                                                point(gx, origin.y),
                                                                                size(
                                                                                    px(1.0),
                                                                                    px(line_height),
                                                                                ),
                                                                            ),
                                                                            indent_guide_color,
                                                                        ));
                                                                        col += tab_size;
                                                                    }
                                                                }
                                                                // Search match highlights.
                                                                for (vs, ve, is_cur) in match_spans {
                                                                    let sx = origin.x
                                                                        + shaped_for_paint
                                                                            .x_for_index(vs);
                                                                    let ex = origin.x
                                                                        + shaped_for_paint
                                                                            .x_for_index(ve);
                                                                    window.paint_quad(fill(
                                                                        Bounds::new(
                                                                            point(sx, origin.y + px(1.0)),
                                                                            size(
                                                                                (ex - sx).max(px(4.0)),
                                                                                px(line_height - 2.0),
                                                                            ),
                                                                        ),
                                                                        if is_cur {
                                                                            search_active_bg
                                                                        } else {
                                                                            search_bg
                                                                        },
                                                                    ));
                                                                }
                                                                // Selection highlights (primary + multi-cursor).
                                                                for (vs, ve) in sel_vis_spans {
                                                                    let sx = origin.x
                                                                        + shaped_for_paint
                                                                            .x_for_index(vs);
                                                                    let ex = origin.x
                                                                        + shaped_for_paint
                                                                            .x_for_index(ve);
                                                                    window.paint_quad(fill(
                                                                        Bounds::new(
                                                                            point(sx, origin.y),
                                                                            size(
                                                                                (ex - sx).max(px(4.0)),
                                                                                px(line_height),
                                                                            ),
                                                                        ),
                                                                        selection_bg,
                                                                    ));
                                                                }
                                                                // Matching bracket boxes.
                                                                for (vs, ve) in bracket_spans {
                                                                    let sx = origin.x
                                                                        + shaped_for_paint
                                                                            .x_for_index(vs);
                                                                    let ex = origin.x
                                                                        + shaped_for_paint
                                                                            .x_for_index(ve);
                                                                    let bb = Bounds::new(
                                                                        point(sx, origin.y + px(1.5)),
                                                                        size(
                                                                            (ex - sx).max(px(6.0)),
                                                                            px(line_height - 3.0),
                                                                        ),
                                                                    );
                                                                    window.paint_quad(quad(
                                                                        bb,
                                                                        px(2.0),
                                                                        bracket_bg,
                                                                        gpui::Edges::all(px(1.0)),
                                                                        bracket_border,
                                                                        gpui::BorderStyle::Solid,
                                                                    ));
                                                                }
                                                                let _ = shaped_for_paint.paint(
                                                                    origin,
                                                                    px(line_height),
                                                                    TextAlign::Left,
                                                                    None,
                                                                    window,
                                                                    cx,
                                                                );
                                                                // EOL diagnostic fallback marker so zero-width errors stay visible.
                                                                if let Some(ec) = eol_diag_color {
                                                                    let ex = origin.x
                                                                        + shaped_for_paint.width;
                                                                    window.paint_quad(fill(
                                                                        Bounds::new(
                                                                            point(
                                                                                ex,
                                                                                origin.y
                                                                                    + px(line_height - 3.0),
                                                                            ),
                                                                            size(px(8.0), px(2.0)),
                                                                        ),
                                                                        ec,
                                                                    ));
                                                                }
                                                                // Zed-style inline diagnostic message (kept visible on active/selected lines!).
                                                                if let Some((msg, col)) = inline_diag {
                                                                    let label =
                                                                        format!("   ● {msg}");
                                                                    let d_runs = [TextRun {
                                                                        len: label.len(),
                                                                        font: mono_diag,
                                                                        color: col.opacity(0.85),
                                                                        background_color: None,
                                                                        underline: None,
                                                                        strikethrough: None,
                                                                    }];
                                                                    let d_shaped = window
                                                                        .text_system()
                                                                        .shape_line(
                                                                            SharedString::from(label),
                                                                            px((font_size - 1.5).max(10.5)),
                                                                            &d_runs,
                                                                            None,
                                                                        );
                                                                    let dx = origin.x
                                                                        + shaped_for_paint.width
                                                                        + px(12.0);
                                                                    let _ = d_shaped.paint(
                                                                        point(dx, origin.y),
                                                                        px(line_height),
                                                                        TextAlign::Left,
                                                                        None,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                }
                                                                for (vis_col, is_primary) in
                                                                    caret_vis_cols
                                                                {
                                                                    let cx_pos = origin.x
                                                                        + shaped_for_paint
                                                                            .x_for_index(vis_col);
                                                                    let caret_bounds = Bounds::new(
                                                                        point(
                                                                            cx_pos,
                                                                            origin.y + px(2.5),
                                                                        ),
                                                                        size(
                                                                            px(2.0),
                                                                            px(line_height - 5.0),
                                                                        ),
                                                                    );
                                                                    window.paint_quad(fill(
                                                                        caret_bounds,
                                                                        caret_color,
                                                                    ));
                                                                    if is_primary {
                                                                        *caret_cell.borrow_mut() =
                                                                            Some((
                                                                                cx_pos, origin.y,
                                                                            ));
                                                                    }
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
                    ),
            )
            .when_some(find_overlay, |el, ov| el.child(ov))
            .when_some(ac_overlay, |el, ov| el.child(ov))
            .when_some(hover_overlay, |el, ov| el.child(ov))
    }
}

fn completion_kind_badge(
    kind: Option<CompletionItemKind>,
    pal: &SyntaxPalette,
    muted: Hsla,
) -> (&'static str, Hsla) {
    match kind {
        Some(CompletionItemKind::FUNCTION | CompletionItemKind::METHOD | CompletionItemKind::CONSTRUCTOR) => {
            ("fn", pal.function.into())
        }
        Some(CompletionItemKind::STRUCT | CompletionItemKind::CLASS | CompletionItemKind::INTERFACE | CompletionItemKind::ENUM | CompletionItemKind::TYPE_PARAMETER) => {
            ("ty", pal.ty.into())
        }
        Some(CompletionItemKind::VARIABLE | CompletionItemKind::CONSTANT | CompletionItemKind::ENUM_MEMBER) => {
            ("var", pal.number.into())
        }
        Some(CompletionItemKind::FIELD | CompletionItemKind::PROPERTY) => {
            ("fld", pal.attribute.into())
        }
        Some(CompletionItemKind::KEYWORD) => ("kw", pal.keyword.into()),
        Some(CompletionItemKind::MODULE) => ("mod", pal.operator.into()),
        Some(CompletionItemKind::SNIPPET) => ("snp", pal.string.into()),
        _ => ("·", muted),
    }
}

fn severity_color(sev: DiagnosticSeverity, danger: Hsla, caution: Hsla, info: Hsla) -> Hsla {
    match sev {
        DiagnosticSeverity::ERROR => danger,
        DiagnosticSeverity::WARNING => caution,
        _ => info,
    }
}

fn highest_severity_color(
    diags: &[crate::lsp::client::UiDiagnostic],
    danger: Hsla,
    caution: Hsla,
    info: Hsla,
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
    Some(info)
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

fn expand_tabs_with_map(
    raw: &str,
    tab_size: usize,
    show_invisibles: bool,
) -> (String, Vec<usize>, Vec<usize>) {
    let mut expanded = String::with_capacity(raw.len());
    let mut raw_to_vis = Vec::with_capacity(raw.len() + 1);
    let mut vis_to_raw = Vec::with_capacity(raw.len() + 1);
    let mut col = 0usize;
    let width = tab_size.max(2);

    for (raw_idx, ch) in raw.char_indices() {
        while raw_to_vis.len() <= raw_idx {
            raw_to_vis.push(expanded.len());
        }
        if ch == '\t' {
            let spaces = width - (col % width);
            for s_idx in 0..spaces {
                let sym = if show_invisibles && s_idx == 0 {
                    '→'
                } else {
                    ' '
                };
                let len = sym.len_utf8();
                for _ in 0..len {
                    vis_to_raw.push(raw_idx);
                }
                expanded.push(sym);
                col += 1;
            }
        } else if ch == ' ' && show_invisibles {
            let sym = '·';
            let len = sym.len_utf8();
            for _ in 0..len {
                vis_to_raw.push(raw_idx);
            }
            expanded.push(sym);
            col += 1;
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
        while end < expanded.len() && !expanded.is_char_boundary(end) {
            end += 1;
        }
        runs.push(TextRun {
            len: end - idx,
            font: mono.clone(),
            color,
            background_color: None,
            underline: underline_color.map(|c| UnderlineStyle {
                thickness: px(1.5),
                color: Some(c),
                wavy: true,
            }),
            strikethrough: None,
        });
        idx = end;
    }
    runs
}
