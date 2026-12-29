use std::ops::Range;

use crate::editor::buffer::RopeBuffer;

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Returns the byte range of the identifier/word surrounding `byte_pos`.
pub fn word_bounds_at(buf: &RopeBuffer, byte_pos: usize) -> Range<usize> {
    let clamped = byte_pos.min(buf.len_bytes());
    let line = buf.byte_to_line(clamped);
    let line_start = buf.line_to_byte(line);
    let line_text = buf.line_slice_str(line);
    let rel = clamped.saturating_sub(line_start).min(line_text.len());
    if line_text.is_empty() {
        return clamped..clamped;
    }

    let mut chars: Vec<(usize, char)> = line_text.char_indices().collect();
    if chars.is_empty() {
        return clamped..clamped;
    }
    let idx = chars
        .iter()
        .position(|(off, _)| *off >= rel)
        .unwrap_or(chars.len());

    let anchor = if idx < chars.len() && is_word_char(chars[idx].1) {
        idx
    } else if idx > 0 && is_word_char(chars[idx - 1].1) {
        idx - 1
    } else if idx < chars.len() {
        let s = line_start + chars[idx].0;
        let e = s + chars[idx].1.len_utf8();
        return s..e;
    } else if let Some(last) = chars.pop() {
        let s = line_start + last.0;
        return s..(s + last.1.len_utf8());
    } else {
        return clamped..clamped;
    };

    let mut start_i = anchor;
    while start_i > 0 && is_word_char(chars[start_i - 1].1) {
        start_i -= 1;
    }
    let mut end_i = anchor + 1;
    while end_i < chars.len() && is_word_char(chars[end_i].1) {
        end_i += 1;
    }
    let s = line_start + chars[start_i].0;
    let e = if end_i < chars.len() {
        line_start + chars[end_i].0
    } else {
        line_start + line_text.len()
    };
    s..e
}

/// Steps backward to the start of the previous word (for `Ctrl+Left` / `Ctrl+Backspace`).
pub fn prev_word_boundary(buf: &RopeBuffer, byte_pos: usize) -> usize {
    if byte_pos == 0 {
        return 0;
    }
    let clamped = byte_pos.min(buf.len_bytes());
    let line = buf.byte_to_line(clamped);
    let line_start = buf.line_to_byte(line);
    if clamped == line_start {
        return line_start.saturating_sub(1);
    }
    let prefix = buf.slice_string(line_start..clamped);
    let mut chars: Vec<(usize, char)> = prefix.char_indices().collect();
    while let Some((_, ch)) = chars.last() {
        if !ch.is_whitespace() {
            break;
        }
        chars.pop();
    }
    if let Some((_, last)) = chars.last().copied() {
        let want_word = is_word_char(last);
        while let Some(&(off, ch)) = chars.last() {
            if is_word_char(ch) != want_word || ch.is_whitespace() {
                return line_start + off + ch.len_utf8();
            }
            chars.pop();
        }
    }
    line_start
}

/// Steps forward to the end of the next word (for `Ctrl+Right` / `Ctrl+Delete`).
pub fn next_word_boundary(buf: &RopeBuffer, byte_pos: usize) -> usize {
    let len = buf.len_bytes();
    if byte_pos >= len {
        return len;
    }
    let line = buf.byte_to_line(byte_pos);
    let line_start = buf.line_to_byte(line);
    let line_text = buf.line_slice_str(line);
    let line_end = line_start + line_text.len();
    if byte_pos >= line_end {
        return if line + 1 < buf.line_count() {
            buf.line_to_byte(line + 1)
        } else {
            len
        };
    }
    let suffix = buf.slice_string(byte_pos..line_end);
    let mut iter = suffix.char_indices().peekable();
    while let Some(&(_, ch)) = iter.peek() {
        if !ch.is_whitespace() {
            break;
        }
        iter.next();
    }
    if let Some(&(_, first)) = iter.peek() {
        let want_word = is_word_char(first);
        while let Some(&(off, ch)) = iter.peek() {
            if is_word_char(ch) != want_word || ch.is_whitespace() {
                return byte_pos + off;
            }
            iter.next();
        }
    }
    line_end
}

/// Returns the closing delimiter when typing an opening bracket or quote.
pub fn auto_pair_closing(ch: char) -> Option<char> {
    match ch {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '"' => Some('"'),
        '\'' => Some('\''),
        _ => None,
    }
}

pub fn is_closing_pair(open: char, close: char) -> bool {
    matches!(
        (open, close),
        ('(', ')') | ('[', ']') | ('{', '}') | ('"', '"') | ('\'', '\'')
    )
}

/// Computes the inserted newline + indentation string when pressing Enter.
pub fn compute_enter_indent(line_text: &str, col_bytes: usize, tab_size: usize) -> (String, usize) {
    let col = col_bytes.min(line_text.len());
    let before = &line_text[..col];
    let after = line_text[col..].trim_start();
    let base_ws: String = line_text
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let trimmed_before = before.trim_end();
    let opens_block = trimmed_before.ends_with('{')
        || trimmed_before.ends_with('[')
        || trimmed_before.ends_with('(')
        || trimmed_before.ends_with(':');
    let indent_unit = " ".repeat(tab_size.max(2));

    if opens_block
        && ((trimmed_before.ends_with('{') && after.starts_with('}'))
            || (trimmed_before.ends_with('[') && after.starts_with(']'))
            || (trimmed_before.ends_with('(') && after.starts_with(')')))
    {
        let inner = format!("\n{base_ws}{indent_unit}");
        let closing = format!("\n{base_ws}");
        let caret_delta = inner.len();
        return (format!("{inner}{closing}"), caret_delta);
    }

    let inserted = if opens_block {
        format!("\n{base_ws}{indent_unit}")
    } else {
        format!("\n{base_ws}")
    };
    let delta = inserted.len();
    (inserted, delta)
}

/// Finds the matching delimiter `(open_byte, close_byte)` adjacent to `caret`
/// (bounded to 4000 bytes around `caret` so giant files stay O(1)).
pub fn find_matching_bracket(buf: &RopeBuffer, caret: usize) -> Option<(usize, usize)> {
    let len = buf.len_bytes();
    if len == 0 {
        return None;
    }
    let window_start = buf.clamp_to_char_boundary(caret.saturating_sub(4000));
    let window_end = buf.clamp_to_char_boundary((caret + 4000).min(len));
    let start = window_start;
    let end = window_end.max(start);
    let slice = buf.slice_string(start..end);
    let bytes = slice.as_bytes();
    let rel_caret = caret.saturating_sub(start).min(bytes.len());

    let probe_positions = [rel_caret, rel_caret.saturating_sub(1)];
    for pos in probe_positions {
        if pos >= bytes.len() {
            continue;
        }
        let b = bytes[pos];
        if let Some(close) = match b {
            b'(' => Some(b')'),
            b'[' => Some(b']'),
            b'{' => Some(b'}'),
            _ => None,
        } {
            let mut depth = 0i32;
            for (idx, &cur) in bytes.iter().enumerate().skip(pos) {
                if cur == b {
                    depth += 1;
                } else if cur == close {
                    depth -= 1;
                    if depth == 0 {
                        return Some((start + pos, start + idx));
                    }
                }
            }
        } else if let Some(open) = match b {
            b')' => Some(b'('),
            b']' => Some(b'['),
            b'}' => Some(b'{'),
            _ => None,
        } {
            let mut depth = 0i32;
            for (idx, &cur) in bytes[..=pos].iter().enumerate().rev() {
                if cur == b {
                    depth += 1;
                } else if cur == open {
                    depth -= 1;
                    if depth == 0 {
                        return Some((start + idx, start + pos));
                    }
                }
            }
        }
    }
    None
}

/// Toggles `comment_prefix` (e.g. `"//"`, `"#"`, `"--"`) across all lines touched by `sel_range`.
pub fn toggle_line_comments(
    buf: &RopeBuffer,
    sel_range: Range<usize>,
    comment_prefix: &str,
) -> (Range<usize>, String) {
    let start_line = buf.byte_to_line(sel_range.start);
    let mut end_line = buf.byte_to_line(sel_range.end);
    if sel_range.end > sel_range.start && sel_range.end == buf.line_to_byte(end_line) && end_line > start_line {
        end_line -= 1;
    }

    let replace_start = buf.line_to_byte(start_line);
    let replace_end = buf.line_to_byte(end_line) + buf.line_slice_str(end_line).len();
    let lines: Vec<String> = (start_line..=end_line)
        .map(|l| buf.line_slice_str(l).into_owned())
        .collect();
    let all_commented = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .all(|l| l.trim_start().starts_with(comment_prefix));
    let with_space = format!("{comment_prefix} ");

    let updated: Vec<String> = lines
        .into_iter()
        .map(|line| {
            if line.trim().is_empty() {
                return line;
            }
            if all_commented {
                let ws_len = line.len() - line.trim_start().len();
                let rest = &line[ws_len..];
                let stripped = rest
                    .strip_prefix(&with_space)
                    .or_else(|| rest.strip_prefix(comment_prefix))
                    .unwrap_or(rest);
                format!("{}{stripped}", &line[..ws_len])
            } else {
                format!("{comment_prefix} {line}")
            }
        })
        .collect();

    (replace_start..replace_end, updated.join("\n"))
}

/// Indents or outdents every line intersecting `sel_range`.
pub fn shift_lines_indent(
    buf: &RopeBuffer,
    sel_range: Range<usize>,
    tab_size: usize,
    outdent: bool,
) -> (Range<usize>, String) {
    let start_line = buf.byte_to_line(sel_range.start);
    let mut end_line = buf.byte_to_line(sel_range.end);
    if sel_range.end > sel_range.start && sel_range.end == buf.line_to_byte(end_line) && end_line > start_line {
        end_line -= 1;
    }
    let replace_start = buf.line_to_byte(start_line);
    let replace_end = buf.line_to_byte(end_line) + buf.line_slice_str(end_line).len();
    let unit = " ".repeat(tab_size.max(2));
    let updated: Vec<String> = (start_line..=end_line)
        .map(|l| {
            let line = buf.line_slice_str(l);
            if outdent {
                if let Some(rest) = line.strip_prefix(&unit) {
                    rest.to_owned()
                } else if let Some(rest) = line.strip_prefix('\t') {
                    rest.to_owned()
                } else {
                    let leading = line.bytes().take_while(|b| *b == b' ').count();
                    line[leading.min(tab_size)..].to_owned()
                }
            } else {
                format!("{unit}{line}")
            }
        })
        .collect();
    (replace_start..replace_end, updated.join("\n"))
}

/// Finds all byte ranges matching `query` inside `text` (capped at 5_000 hits for UI responsiveness).
pub fn find_all_matches(text: &str, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    if case_sensitive {
        for (idx, _) in text.match_indices(query) {
            matches.push(idx..(idx + query.len()));
            if matches.len() >= 5_000 {
                break;
            }
        }
    } else {
        let hay = text.to_lowercase();
        let needle = query.to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        // Only compute matches directly if byte lengths align; otherwise fall back to char-level.
        if hay.len() == text.len() {
            for (idx, _) in hay.match_indices(&needle) {
                matches.push(idx..(idx + needle.len()));
                if matches.len() >= 5_000 {
                    break;
                }
            }
        } else {
            let q_chars: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
            let q_len = q_chars.len();
            let indexed: Vec<(usize, char)> = text.char_indices().collect();
            for i in 0..indexed.len() {
                if i + q_len > indexed.len() {
                    break;
                }
                let ok = indexed[i..i + q_len]
                    .iter()
                    .zip(&q_chars)
                    .all(|((_, a), b)| a.to_lowercase().next() == Some(*b));
                if ok {
                    let s = indexed[i].0;
                    let e = if i + q_len < indexed.len() {
                        indexed[i + q_len].0
                    } else {
                        text.len()
                    };
                    matches.push(s..e);
                    if matches.len() >= 5_000 {
                        break;
                    }
                }
            }
        }
    }
    matches
}

/// Counts leading spaces (with tabs expanded to `tab_size`) for indent-guide rendering.
pub fn leading_indent_columns(line_text: &str, tab_size: usize) -> usize {
    let mut cols = 0usize;
    let width = tab_size.max(2);
    for ch in line_text.chars() {
        if ch == ' ' {
            cols += 1;
        } else if ch == '\t' {
            cols += width - (cols % width);
        } else {
            break;
        }
    }
    cols
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_and_navigates_words() {
        let buf = RopeBuffer::from_str("let hello_world = 42;");
        assert_eq!(word_bounds_at(&buf, 7), 4..15);
        assert_eq!(prev_word_boundary(&buf, 15), 4);
        assert_eq!(next_word_boundary(&buf, 4), 15);
    }

    #[test]
    fn matches_nested_brackets() {
        let buf = RopeBuffer::from_str("fn f(a: [i32]) { return (1 + 2); }");
        assert_eq!(find_matching_bracket(&buf, 4), Some((4, 13)));
        assert_eq!(find_matching_bracket(&buf, 15), Some((15, 33)));
        assert_eq!(find_matching_bracket(&buf, 33), Some((15, 33)));
    }

    #[test]
    fn toggles_comments_and_computes_enter_indent() {
        let buf = RopeBuffer::from_str("let a = 1\nlet b = 2");
        let (r, commented) = toggle_line_comments(&buf, 0..15, "//");
        assert_eq!(r, 0..19);
        assert_eq!(commented, "// let a = 1\n// let b = 2");

        let mut cbuf = RopeBuffer::from_str(&commented);
        let (_, uncommented) = toggle_line_comments(&cbuf, 0..20, "//");
        assert_eq!(uncommented, "let a = 1\nlet b = 2");

        let (ins, delta) = compute_enter_indent("    if x {}", 10, 4);
        assert_eq!(ins, "\n        \n    ");
        assert_eq!(delta, 9);
        cbuf.replace_byte_range(0..0, "");
    }

    #[test]
    fn finds_case_insensitive_matches() {
        let hits = find_all_matches("Foo foo FOO bar", "foo", false);
        assert_eq!(hits.len(), 3);
        let exact = find_all_matches("Foo foo FOO bar", "foo", true);
        assert_eq!(exact, vec![4..7]);
    }
}
