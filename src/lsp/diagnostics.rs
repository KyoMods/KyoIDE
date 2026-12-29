use std::collections::HashMap;

use lsp_types::DiagnosticSeverity as LspSeverity;

use crate::build::backend::{DiagnosticSeverity, ParsedCompilerDiagnostic};
use crate::editor::logos::{LOGOS_DIRECTIVES, LogosSourceMap};
use crate::lsp::client::UiDiagnostic;
use crate::types::HostPath;

/// Per-workspace store for LSP diagnostics with Logos directive filtering.
#[derive(Debug, Default)]
pub struct DiagnosticStore {
    by_path: HashMap<HostPath, Vec<UiDiagnostic>>,
    logos_maps: HashMap<HostPath, LogosSourceMap>,
}

impl DiagnosticStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update_logos_map(&mut self, path: HostPath, map: LogosSourceMap) {
        self.logos_maps.insert(path, map);
    }

    pub fn remove_logos_map(&mut self, path: &HostPath) {
        self.logos_maps.remove(path);
    }

    /// Replaces diagnostics for `path`, suppressing bogus parser errors caused by
    /// Logos directives (`%hook`, `%orig`, `%end`, ...) when a `LogosSourceMap` exists.
    pub fn publish(&mut self, path: HostPath, mut items: Vec<UiDiagnostic>) -> Vec<UiDiagnostic> {
        if let Some(map) = self.logos_maps.get(&path) {
            for diag in &mut items {
                diag.suppressed_by_logos = is_suppressed_by_logos(map, &diag.range, &diag.message);
            }
        }
        items.sort_by_key(|d| {
            (
                d.suppressed_by_logos,
                is_meta_fatal_diagnostic(d),
                severity_rank(d.severity),
                d.range.start.line,
                d.range.start.character,
            )
        });
        if items.is_empty() {
            self.by_path.remove(&path);
            Vec::new()
        } else {
            self.by_path.insert(path, items.clone());
            items
        }
    }

    pub fn remove_file(&mut self, path: &HostPath) {
        self.by_path.remove(path);
        self.logos_maps.remove(path);
    }

    pub fn clear(&mut self) {
        self.by_path.clear();
    }

    pub fn for_path(&self, path: &HostPath) -> &[UiDiagnostic] {
        self.by_path.get(path).map_or(&[], Vec::as_slice)
    }

    /// Flattens all non-suppressed LSP diagnostics for the `Problems` panel.
    pub fn active_compiler_diagnostics(&self) -> Vec<ParsedCompilerDiagnostic> {
        let mut out = Vec::new();
        for (path, items) in &self.by_path {
            for diag in items {
                if diag.suppressed_by_logos {
                    continue;
                }
                out.push(ui_to_compiler_diagnostic(path, diag));
            }
        }
        out.sort_by(|a, b| {
            (
                compiler_rank(a.severity),
                a.path.as_ref(),
                a.line,
                a.column,
            )
                .cmp(&(
                    compiler_rank(b.severity),
                    b.path.as_ref(),
                    b.line,
                    b.column,
                ))
        });
        out
    }
}

/// Returns `true` for compiler meta-errors such as clang's `"Too many errors emitted, stopping now"`
/// that duplicate an earlier root-cause diagnostic and should never mask it on line 1.
pub fn is_meta_fatal_diagnostic(diag: &UiDiagnostic) -> bool {
    if diag.code.as_deref() == Some("fatal_too_many_errors") {
        return true;
    }
    diag.message
        .to_ascii_lowercase()
        .contains("too many errors emitted")
}

pub fn is_suppressed_by_logos(
    map: &LogosSourceMap,
    range: &lsp_types::Range,
    message: &str,
) -> bool {
    let start = range.start.line;
    let end = range.end.line.max(start);
    for line in start..=end {
        if map.is_directive_line(line) {
            return true;
        }
    }
    if LOGOS_DIRECTIVES.iter().any(|dir| message.contains(dir)) {
        return true;
    }
    let lower = message.to_ascii_lowercase();
    lower.contains("'%'") || lower.contains("unexpected '%'")
}

pub fn ui_to_compiler_diagnostic(path: &HostPath, diag: &UiDiagnostic) -> ParsedCompilerDiagnostic {
    let severity = match diag.severity {
        LspSeverity::ERROR => DiagnosticSeverity::Error,
        LspSeverity::WARNING => DiagnosticSeverity::Warning,
        _ => DiagnosticSeverity::Note,
    };
    ParsedCompilerDiagnostic {
        path: Some(path.clone()),
        line: Some(diag.range.start.line + 1),
        column: Some(diag.range.start.character + 1),
        severity,
        message: diag.message.clone(),
        raw: diag
            .source
            .as_deref()
            .map(|s| format!("[{s}] {}", diag.message))
            .unwrap_or_else(|| diag.message.clone()),
    }
}

fn severity_rank(s: LspSeverity) -> u8 {
    match s {
        LspSeverity::ERROR => 0,
        LspSeverity::WARNING => 1,
        LspSeverity::INFORMATION => 2,
        LspSeverity::HINT => 3,
        _ => 4,
    }
}

fn compiler_rank(s: DiagnosticSeverity) -> u8 {
    match s {
        DiagnosticSeverity::Error => 0,
        DiagnosticSeverity::Warning => 1,
        DiagnosticSeverity::Note => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{Position, Range};
    use std::path::PathBuf;

    fn diag(line: u32, severity: LspSeverity, message: &str) -> UiDiagnostic {
        UiDiagnostic {
            path: HostPath(PathBuf::from("/tmp/Tweak.x")),
            range: Range::new(Position::new(line, 0), Position::new(line, 5)),
            severity,
            source: Some("sourcekit-lsp".to_owned()),
            code: None,
            message: message.to_owned(),
            suppressed_by_logos: false,
        }
    }

    #[test]
    fn suppresses_logos_directive_errors_but_keeps_real_objc_errors() {
        let src = "#import <UIKit/UIKit.h>\n%hook SpringBoard\nint x = bad();\n%end\n";
        let path = HostPath(PathBuf::from("/tmp/Tweak.x"));
        let mut store = DiagnosticStore::new();
        store.update_logos_map(path.clone(), LogosSourceMap::from_text(src));

        let published = store.publish(
            path.clone(),
            vec![
                diag(1, LspSeverity::ERROR, "expected unqualified-id"),
                diag(2, LspSeverity::ERROR, "use of undeclared identifier 'bad'"),
                diag(0, LspSeverity::WARNING, "unused '%' token"),
            ],
        );
        assert_eq!(published.len(), 3);
        // Unsuppressed real error sorts first.
        assert!(!published[0].suppressed_by_logos);
        assert_eq!(published[0].range.start.line, 2);
        assert!(published[1].suppressed_by_logos);
        assert!(published[2].suppressed_by_logos);

        let visible = store.active_compiler_diagnostics();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].line, Some(3));
    }

    #[test]
    fn sorts_meta_fatal_too_many_errors_after_root_cause() {
        let path = HostPath(PathBuf::from("/tmp/Demo.m"));
        let mut store = DiagnosticStore::new();
        let meta = UiDiagnostic {
            path: path.clone(),
            range: Range::new(Position::new(0, 0), Position::new(0, 1)),
            severity: LspSeverity::ERROR,
            source: Some("clang".to_owned()),
            code: Some("fatal_too_many_errors".to_owned()),
            message: "Too many errors emitted, stopping now".to_owned(),
            suppressed_by_logos: false,
        };
        let root_cause = UiDiagnostic {
            path: path.clone(),
            range: Range::new(Position::new(0, 8), Position::new(0, 20)),
            severity: LspSeverity::ERROR,
            source: Some("clang".to_owned()),
            code: Some("pp_file_not_found".to_owned()),
            message: "In included file: 'UIKit/UIKit.h' file not found".to_owned(),
            suppressed_by_logos: false,
        };
        let published = store.publish(path, vec![meta, root_cause]);
        assert_eq!(published.len(), 2);
        assert_eq!(published[0].code.as_deref(), Some("pp_file_not_found"));
        assert!(is_meta_fatal_diagnostic(&published[1]));
    }
}
