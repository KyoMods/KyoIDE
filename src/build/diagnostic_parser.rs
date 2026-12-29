use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;

use crate::build::backend::{DiagnosticSeverity, ParsedCompilerDiagnostic};
use crate::types::HostPath;

// Matches Swift / Clang / GCC style:
// `/path/to/File.swift:42:13: error: cannot find 'foo' in scope`
static COMPILER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(.+?):(\d+):(?:(\d+):)?\s*(error|warning|note):\s*(.+)$")
        .expect("valid compiler diagnostic regex")
});

// Matches Bazel lines like:
// `ERROR: /path/to/BUILD:12:5: no such package ...` or `ERROR: ...`
static BAZEL_LOC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(ERROR|WARNING):\s+(.+?):(\d+):(?:(\d+):)?\s*(.+)$")
        .expect("valid bazel diagnostic regex")
});

// Matches generic tool errors: `error: ...` or `make: *** ...`
static GENERIC_ERR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:error|fatal error):\s*(.+)$").expect("valid generic error regex")
});

/// Strips common ANSI CSI escape sequences from compiler/Bazel output.
pub fn strip_ansi_codes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// Parses a single stdout/stderr line from Swift, Clang, Make, xcodebuild, or Bazel.
pub fn parse_compiler_line(line: &str) -> Option<ParsedCompilerDiagnostic> {
    let clean = strip_ansi_codes(line);
    let trimmed = clean.trim();
    if let Some(caps) = BAZEL_LOC_RE.captures(trimmed) {
        let severity = if caps.get(1)?.as_str() == "ERROR" {
            DiagnosticSeverity::Error
        } else {
            DiagnosticSeverity::Warning
        };
        let path_str = caps.get(2)?.as_str();
        let line_no = caps.get(3).and_then(|m| m.as_str().parse::<u32>().ok());
        let col_no = caps.get(4).and_then(|m| m.as_str().parse::<u32>().ok());
        let message = caps.get(5)?.as_str().to_owned();
        return Some(ParsedCompilerDiagnostic {
            path: Some(HostPath(PathBuf::from(path_str))),
            line: line_no,
            column: col_no,
            severity,
            message,
            raw: trimmed.to_owned(),
        });
    }
    if let Some(rest) = trimmed.strip_prefix("ERROR:") {
        let msg = rest.trim();
        if !msg.is_empty() {
            return Some(ParsedCompilerDiagnostic {
                path: None,
                line: None,
                column: None,
                severity: DiagnosticSeverity::Error,
                message: msg.to_owned(),
                raw: trimmed.to_owned(),
            });
        }
    }
    if let Some(caps) = COMPILER_RE.captures(trimmed) {
        let severity = match caps.get(4)?.as_str() {
            "error" => DiagnosticSeverity::Error,
            "warning" => DiagnosticSeverity::Warning,
            _ => DiagnosticSeverity::Note,
        };
        let path_str = caps.get(1)?.as_str();
        let line_no = caps.get(2).and_then(|m| m.as_str().parse::<u32>().ok());
        let col_no = caps.get(3).and_then(|m| m.as_str().parse::<u32>().ok());
        let message = caps.get(5)?.as_str().to_owned();
        return Some(ParsedCompilerDiagnostic {
            path: Some(HostPath(PathBuf::from(path_str))),
            line: line_no,
            column: col_no,
            severity,
            message,
            raw: trimmed.to_owned(),
        });
    }
    if let Some(caps) = GENERIC_ERR_RE.captures(trimmed) {
        return Some(ParsedCompilerDiagnostic {
            path: None,
            line: None,
            column: None,
            severity: DiagnosticSeverity::Error,
            message: caps.get(1)?.as_str().to_owned(),
            raw: trimmed.to_owned(),
        });
    }
    if trimmed.starts_with("make: ***") || trimmed.starts_with("make[") && trimmed.contains("***") {
        return Some(ParsedCompilerDiagnostic {
            path: None,
            line: None,
            column: None,
            severity: DiagnosticSeverity::Error,
            message: trimmed.to_owned(),
            raw: trimmed.to_owned(),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_swift_and_clang_diagnostics() {
        let line = "/home/u/App/Sources/App.swift:12:5: error: expected '}' in struct";
        let diag = parse_compiler_line(line).expect("parsed");
        assert_eq!(diag.severity, DiagnosticSeverity::Error);
        assert_eq!(diag.line, Some(12));
        assert_eq!(diag.column, Some(5));
        assert_eq!(diag.message, "expected '}' in struct");

        let warn = "Tweak.x:8: warning: unused variable 'x'";
        let wdiag = parse_compiler_line(warn).expect("parsed warn");
        assert_eq!(wdiag.severity, DiagnosticSeverity::Warning);
        assert_eq!(wdiag.line, Some(8));
        assert_eq!(wdiag.column, None);
    }

    #[test]
    fn parses_make_error() {
        let line = "make: *** [Makefile:12: internal-all] Error 2";
        let diag = parse_compiler_line(line).expect("make error");
        assert_eq!(diag.severity, DiagnosticSeverity::Error);
    }

    #[test]
    fn parses_bazel_error_with_and_without_ansi() {
        let line = "\u{1b}[31mERROR:\u{1b}[0m /work/Telegram/BUILD:42:1: Target '//Telegram:Telegram' failed";
        let diag = parse_compiler_line(line).expect("bazel error");
        assert_eq!(diag.severity, DiagnosticSeverity::Error);
        assert_eq!(diag.line, Some(42));
        assert_eq!(diag.column, Some(1));
        assert!(diag.message.contains("Telegram"));

        let plain = "ERROR: Error computing the main repository mapping: missing repo";
        let pdiag = parse_compiler_line(plain).expect("plain bazel error");
        assert_eq!(pdiag.severity, DiagnosticSeverity::Error);
        assert!(pdiag.path.is_none());
    }
}
