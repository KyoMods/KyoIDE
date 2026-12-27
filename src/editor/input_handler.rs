use std::ops::Range;

use gpui::{Bounds, Context, EntityInputHandler, Pixels, Point, UTF16Selection, Window, point, px, size};

use crate::editor::buffer::RopeBuffer;
use crate::editor::selection::Selection;
use crate::editor::view::{EDITOR_LINE_HEIGHT, EditorView};

pub fn byte_to_utf16(buf: &RopeBuffer, byte_idx: usize) -> usize {
    let clamped = byte_idx.min(buf.len_bytes());
    let char_idx = buf.rope().byte_to_char(clamped);
    buf.rope().char_to_utf16_cu(char_idx)
}

pub fn utf16_to_byte(buf: &RopeBuffer, utf16_idx: usize) -> usize {
    let max_cu = buf.rope().len_utf16_cu();
    let clamped_cu = utf16_idx.min(max_cu);
    let char_idx = buf.rope().utf16_cu_to_char(clamped_cu);
    buf.rope().char_to_byte(char_idx)
}

pub fn utf16_range_to_byte_range(buf: &RopeBuffer, range: Range<usize>) -> Range<usize> {
    let s = utf16_to_byte(buf, range.start);
    let e = utf16_to_byte(buf, range.end);
    s.min(e)..s.max(e)
}

impl EntityInputHandler for EditorView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let doc = self.document().read(cx);
        let byte_range = utf16_range_to_byte_range(&doc.buffer, range_utf16);
        let s = byte_to_utf16(&doc.buffer, byte_range.start);
        let e = byte_to_utf16(&doc.buffer, byte_range.end);
        *adjusted_range = Some(s..e);
        Some(doc.buffer.slice_string(byte_range))
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let doc = self.document().read(cx);
        let sel = doc.cursors.primary();
        let range = sel.range();
        Some(UTF16Selection {
            range: byte_to_utf16(&doc.buffer, range.start)..byte_to_utf16(&doc.buffer, range.end),
            reversed: sel.head < sel.anchor,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let marked = self.marked_range.clone()?;
        let doc = self.document().read(cx);
        Some(byte_to_utf16(&doc.buffer, marked.start)..byte_to_utf16(&doc.buffer, marked.end))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let marked = self.marked_range.take();
        let change = self.document().update(cx, |doc, _| {
            let range = if let Some(r) = range_utf16 {
                utf16_range_to_byte_range(&doc.buffer, r)
            } else if let Some(marked) = marked {
                let len = doc.buffer.len_bytes();
                marked.start.min(len)..marked.end.min(len)
            } else {
                doc.cursors.primary().range()
            };
            doc.apply_edit(range, text)
        });
        self.notify_ime_edit(change, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let marked = self.marked_range.take();
        let (change, mark_end) = self.document().update(cx, |doc, _| {
            let range = if let Some(r) = range_utf16 {
                utf16_range_to_byte_range(&doc.buffer, r)
            } else if let Some(marked) = marked {
                let len = doc.buffer.len_bytes();
                marked.start.min(len)..marked.end.min(len)
            } else {
                doc.cursors.primary().range()
            };
            let start = range.start;
            let ch = doc.apply_edit(range, new_text);
            let end = (start + new_text.len()).min(doc.buffer.len_bytes());
            if let Some(sub) = new_selected_range_utf16 {
                let start_cu = byte_to_utf16(&doc.buffer, start);
                let sel_s = utf16_to_byte(&doc.buffer, start_cu + sub.start);
                let sel_e = utf16_to_byte(&doc.buffer, start_cu + sub.end);
                doc.cursors.set_primary(Selection {
                    anchor: sel_s,
                    head: sel_e,
                });
            }
            (ch, start..end)
        });
        self.marked_range = if new_text.is_empty() {
            None
        } else {
            Some(mark_end)
        };
        self.notify_ime_edit(change, cx);
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(Bounds::new(
            point(bounds.origin.x + px(68.0), bounds.origin.y + px(8.0)),
            size(px(2.0), px(EDITOR_LINE_HEIGHT)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_utf16_with_cyrillic_and_emoji() {
        let buf = RopeBuffer::from_str("let s = \"Привет 🚀\"");
        for byte_pos in [0, 4, 9, buf.len_bytes()] {
            if buf.rope().get_slice(..byte_pos).is_some() {
                let u16_pos = byte_to_utf16(&buf, byte_pos);
                assert_eq!(utf16_to_byte(&buf, u16_pos), byte_pos);
            }
        }
    }
}
