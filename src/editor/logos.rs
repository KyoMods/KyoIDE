use std::collections::HashSet;
use std::ops::Range;

use crate::editor::syntax::{HighlightKind, HighlightSpan};

pub const LOGOS_DIRECTIVES: &[&str] = &[
    "%hookf",
    "%hook",
    "%end",
    "%orig",
    "%new",
    "%group",
    "%init",
    "%ctor",
    "%dtor",
    "%subclass",
    "%config",
    "%property",
    "%log",
    "%c",
];

/// Lightweight overlay scanner for Logos directives (`.x`, `.xm`, `.xi`, `.xmi`).
/// Runs on top of `tree-sitter-objc` / `tree-sitter-cpp` so `%hook`/`%orig`/`%new`
/// highlight cleanly without requiring a custom compiled grammar.
pub struct LogosScanner;

impl LogosScanner {
    pub fn scan_line(line: &str, line_start_byte: usize, out: &mut Vec<HighlightSpan>) {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                let tail = &line[i..];
                if let Some(dir) = LOGOS_DIRECTIVES.iter().find(|d| {
                    if let Some(rest) = tail.strip_prefix(**d) {
                        rest.is_empty()
                            || !rest
                                .chars()
                                .next()
                                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                    } else {
                        false
                    }
                }) {
                    let start = line_start_byte + i;
                    let end = start + dir.len();
                    out.push(HighlightSpan {
                        byte_range: start..end,
                        kind: HighlightKind::LogosDirective,
                    });
                    i += dir.len();

                    // Highlight the target class identifier immediately after %hook / %subclass.
                    if *dir == "%hook" || *dir == "%subclass" {
                        let after = &line[i..];
                        let ws = after.len() - after.trim_start().len();
                        let ident_start = i + ws;
                        let ident_len = line[ident_start..]
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                            .map(char::len_utf8)
                            .sum::<usize>();
                        if ident_len > 0 {
                            out.push(HighlightSpan {
                                byte_range: (line_start_byte + ident_start)
                                    ..(line_start_byte + ident_start + ident_len),
                                kind: HighlightKind::LogosClassName,
                            });
                            i = ident_start + ident_len;
                        }
                    }
                    continue;
                }
            }
            i += 1;
        }
    }

    pub fn scan_range(text: &str, range: Range<usize>) -> Vec<HighlightSpan> {
        let mut spans = Vec::new();
        let mut offset = range.start;
        for line in text.split('\n') {
            Self::scan_line(line, offset, &mut spans);
            offset += line.len() + 1;
        }
        spans
    }
}

/// Tracks lines containing Logos directives so Phase 4's `sourcekit-lsp` integration
/// can suppress bogus parser errors caused by `%hook` / `%orig` / `%end`.
#[derive(Debug, Default, Clone)]
pub struct LogosSourceMap {
    directive_lines: HashSet<u32>,
}

impl LogosSourceMap {
    pub fn from_text(text: &str) -> Self {
        let mut directive_lines = HashSet::new();
        let mut spans = Vec::new();
        for (idx, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            spans.clear();
            LogosScanner::scan_line(line, 0, &mut spans);
            if spans
                .iter()
                .any(|span| span.kind == HighlightKind::LogosDirective)
            {
                directive_lines.insert(idx as u32);
            }
        }
        Self { directive_lines }
    }

    pub fn is_directive_line(&self, line_0_based: u32) -> bool {
        self.directive_lines.contains(&line_0_based)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_hook_and_class_name() {
        let mut spans = Vec::new();
        LogosScanner::scan_line("%hook SpringBoard", 0, &mut spans);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].kind, HighlightKind::LogosDirective);
        assert_eq!(spans[0].byte_range, 0..5);
        assert_eq!(spans[1].kind, HighlightKind::LogosClassName);
        assert_eq!(spans[1].byte_range, 6..17);
    }

    #[test]
    fn source_map_tracks_directive_lines() {
        let src = "#import <UIKit/UIKit.h>\n%hook SpringBoard\n- (void)foo { %orig; }\n%end\n";
        let map = LogosSourceMap::from_text(src);
        assert!(!map.is_directive_line(0));
        assert!(map.is_directive_line(1));
        assert!(map.is_directive_line(2));
        assert!(map.is_directive_line(3));
    }
}
