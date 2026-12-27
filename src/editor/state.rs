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
            pending_lsp_sync: None,
        })
    }

    pub fn lsp_language_id(&self) -> &'static str {
        match self.language {
            LanguageId::Swift => "swift",
            LanguageId::ObjectiveC | LanguageId::Logos => "objective-c",
            LanguageId::ObjectiveCpp | LanguageId::LogosCpp => "objective-cpp",
            LanguageId::C => "c",
            LanguageId::Cpp => "cpp",
            LanguageId::Starlark => "starlark",
            LanguageId::Json => "json",
            LanguageId::Toml => "toml",
            LanguageId::PlistXml => "xml",
            LanguageId::Makefile => "makefile",
            LanguageId::Shell => "shellscript",
            LanguageId::PlainText => "plaintext",
        }
    }

    pub fn supports_lsp(&self) -> bool {
        matches!(
            self.language,
            LanguageId::Swift
                | LanguageId::ObjectiveC
                | LanguageId::ObjectiveCpp
                | LanguageId::C
                | LanguageId::Cpp
                | LanguageId::Logos
                | LanguageId::LogosCpp
        )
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
        let text = self.buffer.full_string();
        fs::write(self.path.as_path(), text).map_err(|e| KyoError::Platform {
            code: "DOC_WRITE_FAILED",
            message: format!("{}: {e}", self.path.to_lossy_string()),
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
