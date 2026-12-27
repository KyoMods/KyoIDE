use std::ops::Range;
use std::time::{Duration, Instant};

use crate::editor::buffer::TextEditDelta;

#[derive(Debug, Clone)]
pub struct UndoEntry {
    pub byte_range: Range<usize>,
    pub old_text: String,
    pub new_text: String,
    pub timestamp: Instant,
}

const GROUP_WINDOW: Duration = Duration::from_millis(650);
const MAX_HISTORY: usize = 512;

/// Bounded undo/redo stack with simple time-based typing coalescing.
#[derive(Default)]
pub struct UndoStack {
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
}

impl UndoStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, delta: &TextEditDelta) {
        self.redo.clear();
        let now = Instant::now();
        if let Some(last) = self.undo.last_mut() {
            let contiguous_insert = last.old_text.is_empty()
                && delta.old_text.is_empty()
                && delta.new_text.len() == 1
                && !delta.new_text.contains('\n')
                && last.byte_range.start + last.new_text.len() == delta.byte_range.start
                && now.duration_since(last.timestamp) <= GROUP_WINDOW;
            if contiguous_insert {
                last.new_text.push_str(&delta.new_text);
                last.timestamp = now;
                return;
            }
        }
        self.undo.push(UndoEntry {
            byte_range: delta.byte_range.clone(),
            old_text: delta.old_text.clone(),
            new_text: delta.new_text.clone(),
            timestamp: now,
        });
        if self.undo.len() > MAX_HISTORY {
            self.undo.remove(0);
        }
    }

    pub fn pop_undo(&mut self) -> Option<UndoEntry> {
        let entry = self.undo.pop()?;
        self.redo.push(entry.clone());
        Some(entry)
    }

    pub fn pop_redo(&mut self) -> Option<UndoEntry> {
        let entry = self.redo.pop()?;
        self.undo.push(entry.clone());
        Some(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::buffer::RopeBuffer;

    #[test]
    fn coalesces_contiguous_typing() {
        let mut buf = RopeBuffer::from_str("");
        let mut stack = UndoStack::new();
        let d1 = buf.replace_byte_range(0..0, "a");
        stack.push(&d1);
        let d2 = buf.replace_byte_range(1..1, "b");
        stack.push(&d2);
        let entry = stack.pop_undo().expect("undo entry");
        assert_eq!(entry.new_text, "ab");
    }
}
