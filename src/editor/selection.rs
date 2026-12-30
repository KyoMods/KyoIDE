use std::ops::Range;

use smallvec::SmallVec;
use unicode_segmentation::UnicodeSegmentation;

use crate::editor::buffer::RopeBuffer;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn caret(pos: usize) -> Self {
        Self {
            anchor: pos,
            head: pos,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    pub fn range(&self) -> Range<usize> {
        if self.anchor <= self.head {
            self.anchor..self.head
        } else {
            self.head..self.anchor
        }
    }
}

#[derive(Debug, Clone)]
pub struct CursorSet {
    selections: SmallVec<[Selection; 4]>,
}

impl Default for CursorSet {
    fn default() -> Self {
        Self {
            selections: SmallVec::from_elem(Selection::caret(0), 1),
        }
    }
}

impl CursorSet {
    pub fn primary(&self) -> Selection {
        self.selections[0]
    }

    pub fn selections(&self) -> &[Selection] {
        &self.selections
    }

    pub fn is_multi(&self) -> bool {
        self.selections.len() > 1
    }

    pub fn set_primary(&mut self, sel: Selection) {
        self.selections.clear();
        self.selections.push(sel);
    }

    pub fn set_selections(&mut self, sels: SmallVec<[Selection; 4]>) {
        if sels.is_empty() {
            self.set_caret(0);
            return;
        }
        self.selections = sels;
        self.merge_overlapping();
    }

    pub fn add_selection(&mut self, sel: Selection) {
        self.selections.push(sel);
        self.merge_overlapping();
    }

    pub fn collapse_to_primary(&mut self) {
        let p = self.selections[0];
        self.set_primary(p);
    }

    /// Sorts selections by start offset and merges overlapping ranges (preserving identical carets once).
    pub fn merge_overlapping(&mut self) {
        if self.selections.len() <= 1 {
            return;
        }
        self.selections.sort_by_key(|s| (s.range().start, s.range().end));
        let mut merged: SmallVec<[Selection; 4]> = SmallVec::with_capacity(self.selections.len());
        for sel in self.selections.drain(..) {
            if let Some(prev) = merged.last_mut() {
                let pr = prev.range();
                let sr = sel.range();
                let overlaps = if prev.is_empty() && sel.is_empty() {
                    pr.start == sr.start
                } else {
                    sr.start < pr.end
                };
                if overlaps {
                    let start = pr.start.min(sr.start);
                    let end = pr.end.max(sr.end);
                    *prev = if sel.anchor <= sel.head {
                        Selection {
                            anchor: start,
                            head: end,
                        }
                    } else {
                        Selection {
                            anchor: end,
                            head: start,
                        }
                    };
                    continue;
                }
            }
            merged.push(sel);
        }
        self.selections = merged;
    }

    pub fn set_caret(&mut self, byte_pos: usize) {
        self.set_primary(Selection::caret(byte_pos));
    }

    /// Moves byte offset backward by one grapheme cluster safely inside UTF-8 text.
    pub fn prev_grapheme(buf: &RopeBuffer, byte_pos: usize) -> usize {
        if byte_pos == 0 {
            return 0;
        }
        let line = buf.byte_to_line(byte_pos);
        let line_start = buf.line_to_byte(line);
        if byte_pos == line_start {
            // Step before the previous line ending.
            let prev_line_text = buf.line_slice_str(line - 1);
            return buf.line_to_byte(line - 1) + prev_line_text.len();
        }
        let prefix = buf.slice_string(line_start..byte_pos);
        let last_len = prefix
            .graphemes(true)
            .next_back()
            .map_or(0, str::len);
        byte_pos.saturating_sub(last_len)
    }

    /// Moves byte offset forward by one grapheme cluster safely inside UTF-8 text.
    pub fn next_grapheme(buf: &RopeBuffer, byte_pos: usize) -> usize {
        if byte_pos >= buf.len_bytes() {
            return buf.len_bytes();
        }
        let line = buf.byte_to_line(byte_pos);
        let line_start = buf.line_to_byte(line);
        let line_text = buf.line_slice_str(line);
        let line_content_end = line_start + line_text.len();
        if byte_pos >= line_content_end {
            if line + 1 < buf.line_count() {
                return buf.line_to_byte(line + 1);
            }
            return buf.len_bytes();
        }
        let suffix = buf.slice_string(byte_pos..line_content_end);
        let first_len = suffix.graphemes(true).next().map_or(0, str::len);
        (byte_pos + first_len).min(buf.len_bytes())
    }
}
