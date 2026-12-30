use std::collections::BTreeMap;
use std::fs;
use std::ops::Range;

use lsp_types::TextDocumentContentChangeEvent;

use crate::editor::buffer::RopeBuffer;
use crate::editor::history::UndoStack;
use crate::editor::logos::LogosSourceMap;
use crate::editor::lsp_sync::{PositionEncoding, build_incremental_change};
use crate::editor::selection::CursorSet;
use crate::editor::syntax::{LanguageId, SyntaxEngine};
use crate::error::{KyoError, KyoResult};
use crate::lsp::client::UiDiagnostic;
use crate::project::git::LineDiffKind;
use crate::types::HostPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DocumentId(pub u64);

pub struct DocumentState {
    pub id: DocumentId,
    pub path: HostPath,
    pub title: String,
    pub language: LanguageId,
    pub buffer: RopeBuffer,
    pub cursors: CursorSet,
    pub history: UndoStack,
    pub syntax: SyntaxEngine,
    pub logos_map: Option<LogosSourceMap>,
    pub diagnostics: Vec<UiDiagnostic>,
    pub diagnostics_by_line: BTreeMap<u32, Vec<UiDiagnostic>>,
    pub git_diff: BTreeMap<u32, LineDiffKind>,
    pub pending_lsp_sync: Option<gpui::Task<()>>,
}

impl DocumentState {
    pub fn open(id: DocumentId, path: HostPath) -> KyoResult<Self> {
        let content = fs::read_to_string(path.as_path()).map_err(|e| KyoError::Platform {
            code: "DOC_READ_FAILED",
            message: format!("{}: {e}", path.to_lossy_string()),
        })?;
        let title = path
            .as_path()
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_lossy_string());
        let language = LanguageId::from_path(path.as_path());
        let buffer = RopeBuffer::from_str(&content);
        let mut syntax = SyntaxEngine::new(language);
        syntax.parse_full(&buffer);
        let logos_map = language
            .is_logos()
            .then(|| LogosSourceMap::from_text(&content));

        Ok(Self {
            id,
            path,
            title,
            language,
            buffer,
            cursors: CursorSet::default(),
            history: UndoStack::new(),
            syntax,
            logos_map,
            diagnostics: Vec::new(),
            diagnostics_by_line: BTreeMap::new(),
            git_diff: BTreeMap::new(),
            pending_lsp_sync: None,
        })
    }

    pub fn lsp_language_id(&self) -> &'static str {
        self.language.lsp_id()
    }

    pub fn supports_lsp(&self) -> bool {
        !crate::lsp::registry::LspServerKind::candidates_for_language(self.language).is_empty()
    }

    pub fn is_dirty(&self) -> bool {
        self.buffer.is_dirty()
    }

    pub fn version(&self) -> i32 {
        self.buffer.version()
    }

    pub fn apply_edit(
        &mut self,
        byte_range: Range<usize>,
        insert: &str,
    ) -> TextDocumentContentChangeEvent {
        let lsp_change = build_incremental_change(
            self.buffer.rope(),
            byte_range.clone(),
            insert,
            PositionEncoding::Utf16,
        );
        let delta = self.buffer.replace_byte_range(byte_range, insert);
        let new_caret = delta.input_edit.new_end_byte;
        self.syntax
            .update_incremental(&delta.input_edit, &self.buffer);
        self.history.push(&delta);
        self.cursors.set_caret(new_caret);
        if self.language.is_logos() {
            self.logos_map = Some(LogosSourceMap::from_text(&self.buffer.full_string()));
        }
        lsp_change
    }

    /// Replaces all active selections in reverse byte order and updates every caret position.
    pub fn apply_edit_all(&mut self, insert: &str) -> TextDocumentContentChangeEvent {
        if !self.cursors.is_multi() {
            return self.apply_edit(self.cursors.primary().range(), insert);
        }
        let mut ranges: Vec<Range<usize>> =
            self.cursors.selections().iter().map(|s| s.range()).collect();
        ranges.sort_by_key(|a| std::cmp::Reverse(a.start));
        let mut new_carets: Vec<usize> = Vec::with_capacity(ranges.len());
        let insert_len = insert.len();
        for range in ranges {
            let removed_len = range.end.saturating_sub(range.start);
            let delta_signed = insert_len as isize - removed_len as isize;
            let caret = range.start + insert_len;
            let edit = self.buffer.replace_byte_range(range, insert);
            self.syntax
                .update_incremental(&edit.input_edit, &self.buffer);
            self.history.push(&edit);
            for prev in &mut new_carets {
                *prev = (*prev as isize + delta_signed).max(0) as usize;
            }
            new_carets.push(caret);
        }
        let sels: smallvec::SmallVec<[crate::editor::selection::Selection; 4]> = new_carets
            .into_iter()
            .rev()
            .map(crate::editor::selection::Selection::caret)
            .collect();
        self.cursors.set_selections(sels);
        if self.language.is_logos() {
            self.logos_map = Some(LogosSourceMap::from_text(&self.buffer.full_string()));
        }
        TextDocumentContentChangeEvent {
            range: None,
            range_length: None,
            text: self.buffer.full_string(),
        }
    }

    /// Backspace across all active selections/carets in reverse byte order.
    pub fn delete_backward_all(&mut self) -> Option<TextDocumentContentChangeEvent> {
        if !self.cursors.is_multi() {
            let sel = self.cursors.primary();
            return if !sel.is_empty() {
                Some(self.apply_edit(sel.range(), ""))
            } else {
                let prev = CursorSet::prev_grapheme(&self.buffer, sel.head);
                (prev < sel.head).then(|| self.apply_edit(prev..sel.head, ""))
            };
        }
        let mut ranges: Vec<Range<usize>> = self
            .cursors
            .selections()
            .iter()
            .map(|s| {
                if !s.is_empty() {
                    s.range()
                } else {
                    let prev = CursorSet::prev_grapheme(&self.buffer, s.head);
                    prev..s.head
                }
            })
            .collect();
        ranges.sort_by_key(|a| std::cmp::Reverse(a.start));
        let mut new_carets: Vec<usize> = Vec::with_capacity(ranges.len());
        let mut changed = false;
        for range in ranges {
            let removed_len = range.end.saturating_sub(range.start);
            if removed_len > 0 {
                let edit = self.buffer.replace_byte_range(range.clone(), "");
                self.syntax
                    .update_incremental(&edit.input_edit, &self.buffer);
                self.history.push(&edit);
                changed = true;
                for prev in &mut new_carets {
                    *prev = prev.saturating_sub(removed_len);
                }
            }
            new_carets.push(range.start);
        }
        if !changed {
            return None;
        }
        let sels: smallvec::SmallVec<[crate::editor::selection::Selection; 4]> = new_carets
            .into_iter()
            .rev()
            .map(crate::editor::selection::Selection::caret)
            .collect();
        self.cursors.set_selections(sels);
        if self.language.is_logos() {
            self.logos_map = Some(LogosSourceMap::from_text(&self.buffer.full_string()));
        }
        Some(TextDocumentContentChangeEvent {
            range: None,
            range_length: None,
            text: self.buffer.full_string(),
        })
    }

    pub fn undo(&mut self) -> Option<TextDocumentContentChangeEvent> {
        let entry = self.history.pop_undo()?;
        let range = entry.byte_range.start..(entry.byte_range.start + entry.new_text.len());
        let lsp_change = build_incremental_change(
            self.buffer.rope(),
            range.clone(),
            &entry.old_text,
            PositionEncoding::Utf16,
        );
        let delta = self.buffer.replace_byte_range(range, &entry.old_text);
        self.syntax
            .update_incremental(&delta.input_edit, &self.buffer);
        self.cursors.set_caret(delta.input_edit.new_end_byte);
        if self.language.is_logos() {
            self.logos_map = Some(LogosSourceMap::from_text(&self.buffer.full_string()));
        }
        Some(lsp_change)
    }

    pub fn redo(&mut self) -> Option<TextDocumentContentChangeEvent> {
        let entry = self.history.pop_redo()?;
        let range = entry.byte_range.start..(entry.byte_range.start + entry.old_text.len());
        let lsp_change = build_incremental_change(
            self.buffer.rope(),
            range.clone(),
            &entry.new_text,
            PositionEncoding::Utf16,
        );
        let delta = self.buffer.replace_byte_range(range, &entry.new_text);
        self.syntax
            .update_incremental(&delta.input_edit, &self.buffer);
        self.cursors.set_caret(delta.input_edit.new_end_byte);
        if self.language.is_logos() {
            self.logos_map = Some(LogosSourceMap::from_text(&self.buffer.full_string()));
        }
        Some(lsp_change)
    }

    pub fn set_diagnostics(&mut self, items: Vec<UiDiagnostic>) {
        let mut by_line: BTreeMap<u32, Vec<UiDiagnostic>> = BTreeMap::new();
        for item in &items {
            if item.suppressed_by_logos {
                continue;
            }
            let start = item.range.start.line;
            let end = item.range.end.line.max(start).min(start + 20);
            for line in start..=end {
                by_line.entry(line).or_default().push(item.clone());
            }
        }
        self.diagnostics = items;
        self.diagnostics_by_line = by_line;
    }

    pub fn save(&mut self) -> KyoResult<()> {
        use std::io::Write;
        let path = self.path.as_path();
        let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
        let existing_perms = fs::metadata(path).ok().map(|m| m.permissions());
        let text = self.buffer.full_string();
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| KyoError::Platform {
            code: "DOC_WRITE_FAILED",
            message: format!("{}: {e}", self.path.to_lossy_string()),
        })?;
        tmp.write_all(text.as_bytes()).map_err(|e| KyoError::Platform {
            code: "DOC_WRITE_FAILED",
            message: format!("{}: {e}", self.path.to_lossy_string()),
        })?;
        tmp.as_file().sync_all().map_err(|e| KyoError::Platform {
            code: "DOC_WRITE_FAILED",
            message: format!("{}: {e}", self.path.to_lossy_string()),
        })?;
        if let Some(perms) = existing_perms {
            let _ = tmp.as_file().set_permissions(perms);
        }
        tmp.persist(path).map_err(|e| KyoError::Platform {
            code: "DOC_WRITE_FAILED",
            message: format!("{}: {}", self.path.to_lossy_string(), e.error),
        })?;
        self.buffer.mark_saved();
        Ok(())
    }

    pub fn cursor_line_col(&self) -> (usize, usize) {
        let byte_pos = self.cursors.primary().head;
        let line = self.buffer.byte_to_line(byte_pos);
        let col = byte_pos - self.buffer.line_to_byte(line);
        (line + 1, col + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_document_atomically_and_clears_dirty_flag() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file_path = HostPath(dir.path().join("Sample.swift"));
        fs::write(file_path.as_path(), "let x = 1\n").expect("seed");

        let mut doc = DocumentState::open(DocumentId(1), file_path.clone()).expect("open");
        assert!(!doc.is_dirty());
        doc.apply_edit(8..9, "42");
        assert!(doc.is_dirty());
        doc.save().expect("atomic save");
        assert!(!doc.is_dirty());
        assert_eq!(fs::read_to_string(file_path.as_path()).expect("read"), "let x = 42\n");
    }
}
