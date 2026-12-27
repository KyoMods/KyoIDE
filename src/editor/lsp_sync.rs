use lsp_types::{Position, Range, TextDocumentContentChangeEvent};
use ropey::Rope;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PositionEncoding {
    #[default]
    Utf16,
    Utf8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LspPosition {
    pub line: u32,
    pub character: u32,
}

impl From<LspPosition> for Position {
    fn from(p: LspPosition) -> Self {
        Self::new(p.line, p.character)
    }
}

impl From<Position> for LspPosition {
    fn from(p: Position) -> Self {
        Self {
            line: p.line,
            character: p.character,
        }
    }
}

/// Converts a UTF-8 byte offset in `rope` to an LSP position (`line`, `character`).
pub fn byte_to_lsp_pos(rope: &Rope, byte_idx: usize, encoding: PositionEncoding) -> LspPosition {
    let clamped = byte_idx.min(rope.len_bytes());
    let line = rope.byte_to_line(clamped);
    let line_start_byte = rope.line_to_byte(line);
    let character = match encoding {
        PositionEncoding::Utf8 => clamped - line_start_byte,
        PositionEncoding::Utf16 => {
            let line_start_char = rope.line_to_char(line);
            let target_char = rope.byte_to_char(clamped);
            rope.char_to_utf16_cu(target_char) - rope.char_to_utf16_cu(line_start_char)
        }
    };
    LspPosition {
        line: line as u32,
        character: character as u32,
    }
}

/// Converts an LSP position (`line`, `character`) to a clamped UTF-8 byte offset in `rope`.
pub fn lsp_pos_to_byte(rope: &Rope, pos: LspPosition, encoding: PositionEncoding) -> usize {
    if rope.len_lines() == 0 {
        return 0;
    }
    let line = (pos.line as usize).min(rope.len_lines().saturating_sub(1));
    let line_start_byte = rope.line_to_byte(line);
    let line_len_bytes = rope.line(line).len_bytes();
    match encoding {
        PositionEncoding::Utf8 => {
            (line_start_byte + pos.character as usize).min(line_start_byte + line_len_bytes)
        }
        PositionEncoding::Utf16 => {
            let line_start_char = rope.line_to_char(line);
            let line_start_cu = rope.char_to_utf16_cu(line_start_char);
            let line_end_cu = line_start_cu + rope.line(line).len_utf16_cu();
            let target_cu = (line_start_cu + pos.character as usize).min(line_end_cu);
            let target_char = rope.utf16_cu_to_char(target_cu);
            rope.char_to_byte(target_char)
        }
    }
}

/// Builds an incremental `TextDocumentContentChangeEvent` from the rope state
/// immediately *before* applying `byte_range -> insert`.
pub fn build_incremental_change(
    rope_before: &Rope,
    byte_range: std::ops::Range<usize>,
    insert: &str,
    encoding: PositionEncoding,
) -> TextDocumentContentChangeEvent {
    let start: Position = byte_to_lsp_pos(rope_before, byte_range.start, encoding).into();
    let end: Position = byte_to_lsp_pos(rope_before, byte_range.end, encoding).into();
    TextDocumentContentChangeEvent {
        range: Some(Range::new(start, end)),
        range_length: None,
        text: insert.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_utf16_with_cyrillic_and_emoji() {
        let rope = Rope::from_str("let s = \"Привет 🚀\"\n");
        let emoji_end = rope.len_bytes() - 2; // right after 🚀
        let pos = byte_to_lsp_pos(&rope, emoji_end, PositionEncoding::Utf16);
        assert_eq!(pos.line, 0);
        let back = lsp_pos_to_byte(&rope, pos, PositionEncoding::Utf16);
        assert_eq!(back, emoji_end);
    }

    #[test]
    fn builds_incremental_utf16_change_before_mutation() {
        let rope = Rope::from_str("let s = \"Привет 🚀\"\nlet x = 1\n");
        let start = rope.line_to_byte(0) + "let s = \"".len();
        let end = start + "Привет 🚀".len();
        let change = build_incremental_change(&rope, start..end, "ok", PositionEncoding::Utf16);
        let range = change.range.expect("incremental range");
        assert_eq!(range.start, Position::new(0, 9));
        // "Привет " (7 UTF-16 CU) + 🚀 (2 UTF-16 CU) = 9
        assert_eq!(range.end, Position::new(0, 18));
        assert_eq!(change.text, "ok");
    }
}
