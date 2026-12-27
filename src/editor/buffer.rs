use std::borrow::Cow;
use std::ops::Range;

use ropey::Rope;
use tree_sitter::{InputEdit, Point};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineEnding {
    #[default]
    Lf,
    CrLf,
}

#[derive(Debug, Clone)]
pub struct TextEditDelta {
    pub byte_range: Range<usize>,
    pub old_text: String,
    pub new_text: String,
    pub input_edit: InputEdit,
}

/// Fast text buffer backed by `ropey::Rope`.
/// All external offsets in KyoIDE's editor layer are UTF-8 byte indices.
pub struct RopeBuffer {
    rope: Rope,
    line_ending: LineEnding,
    version: i32,
    saved_version: i32,
}

impl Default for RopeBuffer {
    fn default() -> Self {
        Self::from_str("")
    }
}

impl RopeBuffer {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(text: &str) -> Self {
        let line_ending = if text.contains("\r\n") {
            LineEnding::CrLf
        } else {
            LineEnding::Lf
        };
        Self {
            rope: Rope::from_str(text),
            line_ending,
            version: 0,
            saved_version: 0,
        }
    }

    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub fn version(&self) -> i32 {
        self.version
    }

    pub fn is_dirty(&self) -> bool {
        self.version != self.saved_version
    }

    pub fn mark_saved(&mut self) {
        self.saved_version = self.version;
    }

    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    pub fn is_empty(&self) -> bool {
        self.rope.len_bytes() == 0
    }

    pub fn line_count(&self) -> usize {
        self.rope.len_lines().max(1)
    }

    pub fn byte_to_line(&self, byte_idx: usize) -> usize {
        let clamped = byte_idx.min(self.rope.len_bytes());
        self.rope.byte_to_line(clamped)
    }

    pub fn clamp_to_char_boundary(&self, byte_idx: usize) -> usize {
        let clamped = byte_idx.min(self.rope.len_bytes());
        let char_idx = self.rope.byte_to_char(clamped);
        self.rope.char_to_byte(char_idx)
    }

    pub fn line_to_byte(&self, line_idx: usize) -> usize {
        let clamped = line_idx.min(self.line_count().saturating_sub(1));
        self.rope.line_to_byte(clamped)
    }

    pub fn byte_to_point(&self, byte_idx: usize) -> Point {
        let clamped = byte_idx.min(self.rope.len_bytes());
        let row = self.rope.byte_to_line(clamped);
        let col = clamped - self.rope.line_to_byte(row);
        Point::new(row, col)
    }

    pub fn line_slice_str(&self, line_idx: usize) -> Cow<'_, str> {
        if line_idx >= self.rope.len_lines() {
            return Cow::Borrowed("");
        }
        let slice = self.rope.line(line_idx);
        let s: Cow<'_, str> = slice.into();
        match s {
            Cow::Borrowed(b) => Cow::Borrowed(b.trim_end_matches(['\r', '\n'])),
            Cow::Owned(mut o) => {
                while o.ends_with('\n') || o.ends_with('\r') {
                    o.pop();
                }
                Cow::Owned(o)
            }
        }
    }

    pub fn slice_string(&self, byte_range: Range<usize>) -> String {
        let start = byte_range.start.min(self.rope.len_bytes());
        let end = byte_range.end.min(self.rope.len_bytes()).max(start);
        self.rope.byte_slice(start..end).to_string()
    }

    pub fn full_string(&self) -> String {
        self.rope.to_string()
    }

    /// Replaces `byte_range` with `insert` and returns the exact `TextEditDelta`
    /// (including `tree_sitter::InputEdit`) for incremental reparsing and undo/redo.
    pub fn replace_byte_range(&mut self, byte_range: Range<usize>, insert: &str) -> TextEditDelta {
        let start_byte = byte_range.start.min(self.rope.len_bytes());
        let old_end_byte = byte_range.end.min(self.rope.len_bytes()).max(start_byte);

        let start_position = self.byte_to_point(start_byte);
        let old_end_position = self.byte_to_point(old_end_byte);

        let start_char = self.rope.byte_to_char(start_byte);
        let old_end_char = self.rope.byte_to_char(old_end_byte);
        let old_text = self.rope.slice(start_char..old_end_char).to_string();

        self.rope.remove(start_char..old_end_char);
        if !insert.is_empty() {
            self.rope.insert(start_char, insert);
        }

        let new_end_byte = start_byte + insert.len();
        let new_end_position = self.byte_to_point(new_end_byte);
        self.version = self.version.wrapping_add(1);

        TextEditDelta {
            byte_range: start_byte..old_end_byte,
            old_text,
            new_text: insert.to_owned(),
            input_edit: InputEdit {
                start_byte,
                old_end_byte,
                new_end_byte,
                start_position,
                old_end_position,
                new_end_position,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_text_and_tracks_dirty_state() {
        let mut buf = RopeBuffer::from_str("let a = 1\nlet b = 2\n");
        assert!(!buf.is_dirty());
        let delta = buf.replace_byte_range(4..5, "greeting");
        assert_eq!(delta.old_text, "a");
        assert_eq!(delta.new_text, "greeting");
        assert_eq!(buf.line_slice_str(0), "let greeting = 1");
        assert!(buf.is_dirty());
        buf.mark_saved();
        assert!(!buf.is_dirty());
    }
}
