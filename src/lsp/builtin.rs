//! Built-in, zero-dependency in-process language intelligence provider.
//!
//! Acts as an immediate fallback whenever an external LSP binary is absent or
//! unavailable for a file's language (JSON, TOML, Logos, Swift, ObjC, Starlark,
//! Python, JS/TS, Go, Zig, Lua, Shell, YAML, Rust, C/C++).

use std::collections::BTreeSet;

use lsp_types::{
    CompletionItem, CompletionItemKind, DiagnosticSeverity, Hover, HoverContents, Location,
    MarkupContent, MarkupKind, Position, Range, TextEdit, Uri,
};

use crate::editor::syntax::LanguageId;
use crate::lsp::client::UiDiagnostic;
use crate::types::HostPath;

pub const BUILTIN_SERVER_ID: &str = "builtin";

const LOGOS_DIRECTIVES: &[(&str, &str)] = &[
    ("%hook", "Start hooking methods on an Objective-C class: `%hook ClassName`"),
    ("%hookf", "Hook a C function by symbol name: `%hookf(ret, func, args...)`"),
    ("%end", "Close the current `%hook`, `%group`, or `%subclass` block."),
    ("%orig", "Call the original hooked method or function implementation."),
    ("%new", "Add a new method to the hooked Objective-C class."),
    ("%group", "Group hooks together for conditional initialization via `%init(Group)`."),
    ("%init", "Activate hooked groups (defaults to `%init(_ungrouped)`)."),
    ("%ctor", "Logos constructor function executed when the dylib loads."),
    ("%dtor", "Logos destructor function executed when the dylib unloads."),
    ("%subclass", "Define a new Objective-C subclass dynamically at runtime."),
    ("%property", "Add an associated-object property to a hooked class."),
    ("%c", "Look up an Objective-C class dynamically: `%c(ClassName)`."),
    ("%log", "Log the hooked method name and arguments via `NSLog`."),
    ("%config", "Configure Logos preprocessor behavior (e.g. `generator=internal`)."),
];

const SWIFT_ITEMS: &[(&str, CompletionItemKind, &str)] = &[
    ("func", CompletionItemKind::KEYWORD, "Declare a function"),
    ("struct", CompletionItemKind::KEYWORD, "Declare a value type"),
    ("class", CompletionItemKind::KEYWORD, "Declare a reference type"),
    ("enum", CompletionItemKind::KEYWORD, "Declare an enumeration"),
    ("protocol", CompletionItemKind::KEYWORD, "Declare a protocol"),
    ("extension", CompletionItemKind::KEYWORD, "Extend an existing type"),
    ("guard", CompletionItemKind::KEYWORD, "Early-exit conditional check"),
    ("async", CompletionItemKind::KEYWORD, "Asynchronous function modifier"),
    ("await", CompletionItemKind::KEYWORD, "Suspend until async result"),
    ("@State", CompletionItemKind::PROPERTY, "SwiftUI view-owned mutable state"),
    ("@Binding", CompletionItemKind::PROPERTY, "SwiftUI two-way value binding"),
    ("@Observable", CompletionItemKind::KEYWORD, "Observation macro for model types"),
    ("VStack", CompletionItemKind::STRUCT, "SwiftUI vertical stack"),
    ("HStack", CompletionItemKind::STRUCT, "SwiftUI horizontal stack"),
    ("ZStack", CompletionItemKind::STRUCT, "SwiftUI depth-layered stack"),
    ("NavigationStack", CompletionItemKind::STRUCT, "SwiftUI navigation container"),
];

const BAZEL_ITEMS: &[(&str, CompletionItemKind, &str)] = &[
    ("ios_application", CompletionItemKind::FUNCTION, "rules_apple iOS app bundle target"),
    ("ios_unit_test", CompletionItemKind::FUNCTION, "rules_apple iOS unit test target"),
    ("swift_library", CompletionItemKind::FUNCTION, "rules_swift library target"),
    ("objc_library", CompletionItemKind::FUNCTION, "Objective-C static library target"),
    ("cc_library", CompletionItemKind::FUNCTION, "C/C++ library target"),
    ("load", CompletionItemKind::KEYWORD, "Import symbols from a `.bzl` file"),
    ("bazel_dep", CompletionItemKind::FUNCTION, "Declare a Bzlmod dependency"),
    ("module", CompletionItemKind::FUNCTION, "Declare the current Bazel module"),
];

/// Runs fast structural and syntax diagnostics on `text`.
pub fn diagnose(path: &HostPath, language: LanguageId, text: &str) -> Vec<UiDiagnostic> {
    let mut diags = Vec::new();
    match language {
        LanguageId::Json => {
            if let Err(err) = serde_json::from_str::<serde_json::Value>(text) {
                let line = err.line().saturating_sub(1) as u32;
                let col = err.column().saturating_sub(1) as u32;
                diags.push(UiDiagnostic {
                    path: path.clone(),
                    range: Range::new(
                        Position::new(line, col),
                        Position::new(line, col.saturating_add(1)),
                    ),
                    severity: DiagnosticSeverity::ERROR,
                    source: Some(BUILTIN_SERVER_ID.to_owned()),
                    code: None,
                    message: err.to_string(),
                    suppressed_by_logos: false,
                });
            }
        }
        LanguageId::Toml => {
            if let Err(err) = toml::from_str::<toml::Value>(text) {
                let (line, col) = err
                    .span()
                    .map(|span| byte_offset_to_pos(text, span.start))
                    .unwrap_or((0, 0));
                diags.push(UiDiagnostic {
                    path: path.clone(),
                    range: Range::new(
                        Position::new(line, col),
                        Position::new(line, col.saturating_add(1)),
                    ),
                    severity: DiagnosticSeverity::ERROR,
                    source: Some(BUILTIN_SERVER_ID.to_owned()),
                    code: None,
                    message: err.message().to_owned(),
                    suppressed_by_logos: false,
                });
            }
        }
        LanguageId::Markdown | LanguageId::PlainText | LanguageId::PlistXml => {}
        _ => {
            if let Some(d) = check_unbalanced_delimiters(path, text) {
                diags.push(d);
            }
        }
    }
    diags
}

/// Provides keyword, domain snippet, and open-buffer identifier completions.
pub fn complete(language: LanguageId, text: &str, position: Position) -> Vec<CompletionItem> {
    let prefix = word_prefix_at(text, position);
    let prefix_lower = prefix.to_ascii_lowercase();
    let mut out = Vec::new();

    if matches!(language, LanguageId::Logos | LanguageId::LogosCpp) {
        for (dir, doc) in LOGOS_DIRECTIVES {
            if prefix.is_empty() || dir.starts_with(&prefix) || (prefix.starts_with('%') && dir.starts_with(&prefix)) {
                out.push(CompletionItem {
                    label: (*dir).to_owned(),
                    kind: Some(CompletionItemKind::KEYWORD),
                    detail: Some((*doc).to_owned()),
                    ..Default::default()
                });
            }
        }
    }

    if language == LanguageId::Swift {
        for (label, kind, doc) in SWIFT_ITEMS {
            if prefix_lower.is_empty() || label.to_ascii_lowercase().starts_with(&prefix_lower) {
                out.push(CompletionItem {
                    label: (*label).to_owned(),
                    kind: Some(*kind),
                    detail: Some((*doc).to_owned()),
                    ..Default::default()
                });
            }
        }
    }

    if language == LanguageId::Starlark {
        for (label, kind, doc) in BAZEL_ITEMS {
            if prefix_lower.is_empty() || label.to_ascii_lowercase().starts_with(&prefix_lower) {
                out.push(CompletionItem {
                    label: (*label).to_owned(),
                    kind: Some(*kind),
                    detail: Some((*doc).to_owned()),
                    ..Default::default()
                });
            }
        }
    }

    let mut seen: BTreeSet<String> = out.iter().map(|i| i.label.clone()).collect();
    for ident in collect_identifiers(text) {
        if ident.len() < 2 || ident == prefix || !seen.insert(ident.clone()) {
            continue;
        }
        if prefix_lower.is_empty() || ident.to_ascii_lowercase().starts_with(&prefix_lower) {
            out.push(CompletionItem {
                label: ident,
                kind: Some(CompletionItemKind::TEXT),
                detail: Some("buffer symbol".to_owned()),
                ..Default::default()
            });
            if out.len() >= 80 {
                break;
            }
        }
    }
    out
}

/// Returns concise documentation for Logos directives and common Swift/Bazel symbols.
pub fn hover(language: LanguageId, text: &str, position: Position) -> Option<Hover> {
    let word = word_at(text, position)?;
    let doc = if matches!(language, LanguageId::Logos | LanguageId::LogosCpp) {
        LOGOS_DIRECTIVES
            .iter()
            .find(|(k, _)| *k == word)
            .map(|(k, v)| format!("**`{k}`** — {v}"))
    } else if language == LanguageId::Swift {
        SWIFT_ITEMS
            .iter()
            .find(|(k, _, _)| *k == word)
            .map(|(k, _, v)| format!("**`{k}`** — {v}"))
    } else if language == LanguageId::Starlark {
        BAZEL_ITEMS
            .iter()
            .find(|(k, _, _)| *k == word)
            .map(|(k, _, v)| format!("**`{k}`** — {v}"))
    } else {
        None
    }?;

    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: doc,
        }),
        range: None,
    })
}

/// Performs lightweight single-file go-to-definition for common declaration keywords.
pub fn goto_definition(path: &HostPath, text: &str, position: Position) -> Vec<Location> {
    let Some(word) = word_at(text, position) else {
        return Vec::new();
    };
    if word.len() < 2 {
        return Vec::new();
    }
    let clean = word.trim_start_matches(['%', '@']);
    let uri_str = format!("file://{}", path.to_lossy_string());
    let Ok(uri) = uri_str.parse::<Uri>() else {
        return Vec::new();
    };
    let decl_prefixes = [
        "func ",
        "struct ",
        "class ",
        "enum ",
        "protocol ",
        "actor ",
        "fn ",
        "def ",
        "type ",
        "interface ",
        "const ",
        "function ",
        "let ",
        "var ",
    ];

    for (line_idx, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        let matches_decl = decl_prefixes.iter().any(|pfx| {
            trimmed.strip_prefix(pfx).is_some_and(|rest| {
                rest.starts_with(clean)
                    && rest[clean.len()..]
                        .chars()
                        .next()
                        .is_none_or(|c| !c.is_alphanumeric() && c != '_')
            })
        });
        if matches_decl {
            let col = line.find(clean).unwrap_or(0) as u32;
            let pos = Position::new(line_idx as u32, col);
            return vec![Location {
                uri,
                range: Range::new(pos, Position::new(line_idx as u32, col + clean.len() as u32)),
            }];
        }
    }
    Vec::new()
}

/// Formats JSON documents natively via `serde_json::to_string_pretty`.
pub fn format(language: LanguageId, text: &str) -> Vec<TextEdit> {
    if language != LanguageId::Json {
        return Vec::new();
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let Ok(mut pretty) = serde_json::to_string_pretty(&value) else {
        return Vec::new();
    };
    pretty.push('\n');
    if pretty == text {
        return Vec::new();
    }
    let end_line = text.lines().count().saturating_sub(1) as u32;
    let end_col = text
        .lines()
        .last()
        .map(|l| l.encode_utf16().count() as u32)
        .unwrap_or(0);
    let end_pos = if text.ends_with('\n') {
        Position::new(text.lines().count() as u32, 0)
    } else {
        Position::new(end_line, end_col)
    };
    vec![TextEdit {
        range: Range::new(Position::new(0, 0), end_pos),
        new_text: pretty,
    }]
}

fn byte_offset_to_pos(text: &str, offset: usize) -> (u32, u32) {
    let clamped = offset.min(text.len());
    let mut line = 0u32;
    let mut col = 0u32;
    for (idx, ch) in text.char_indices() {
        if idx >= clamped {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 0;
        } else {
            col += ch.len_utf16() as u32;
        }
    }
    (line, col)
}

fn check_unbalanced_delimiters(path: &HostPath, text: &str) -> Option<UiDiagnostic> {
    let mut stack: Vec<(char, u32, u32)> = Vec::new();
    let mut in_string: Option<char> = None;
    let mut escaped = false;
    let mut line = 0u32;
    let mut col = 0u32;

    for ch in text.chars() {
        if ch == '\n' {
            line += 1;
            col = 0;
            escaped = false;
            continue;
        }
        if let Some(quote) = in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == quote {
                in_string = None;
            }
            col += ch.len_utf16() as u32;
            continue;
        }
        match ch {
            '"' | '\'' => in_string = Some(ch),
            '(' | '[' | '{' => stack.push((ch, line, col)),
            ')' | ']' | '}' => {
                let expected = match ch {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                match stack.pop() {
                    Some((open, _, _)) if open == expected => {}
                    _ => {
                        return Some(UiDiagnostic {
                            path: path.clone(),
                            range: Range::new(
                                Position::new(line, col),
                                Position::new(line, col.saturating_add(1)),
                            ),
                            severity: DiagnosticSeverity::ERROR,
                            source: Some(BUILTIN_SERVER_ID.to_owned()),
                            code: None,
                            message: format!("Unmatched closing delimiter `{ch}`"),
                            suppressed_by_logos: false,
                        });
                    }
                }
            }
            _ => {}
        }
        col += ch.len_utf16() as u32;
    }

    stack.last().map(|(open, l, c)| UiDiagnostic {
        path: path.clone(),
        range: Range::new(Position::new(*l, *c), Position::new(*l, c.saturating_add(1))),
        severity: DiagnosticSeverity::WARNING,
        source: Some(BUILTIN_SERVER_ID.to_owned()),
        code: None,
        message: format!("Unclosed delimiter `{open}`"),
        suppressed_by_logos: false,
    })
}

fn is_ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '%' || ch == '@'
}

fn word_prefix_at(text: &str, position: Position) -> String {
    let Some(line) = text.lines().nth(position.line as usize) else {
        return String::new();
    };
    let mut utf16 = 0u32;
    let mut byte_end = line.len();
    for (idx, ch) in line.char_indices() {
        if utf16 >= position.character {
            byte_end = idx;
            break;
        }
        utf16 += ch.len_utf16() as u32;
    }
    let before = &line[..byte_end];
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_ident_char(*c))
        .last()
        .map_or(byte_end, |(i, _)| i);
    before[start..].to_owned()
}

fn word_at(text: &str, position: Position) -> Option<String> {
    let line = text.lines().nth(position.line as usize)?;
    let mut utf16 = 0u32;
    let mut byte_mid = line.len();
    for (idx, ch) in line.char_indices() {
        if utf16 >= position.character {
            byte_mid = idx;
            break;
        }
        utf16 += ch.len_utf16() as u32;
    }
    let before = &line[..byte_mid];
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_ident_char(*c))
        .last()
        .map_or(byte_mid, |(i, _)| i);
    let after = &line[byte_mid..];
    let end_rel = after
        .char_indices()
        .take_while(|(_, c)| is_ident_char(*c))
        .last()
        .map_or(0, |(i, c)| i + c.len_utf8());
    let word = &line[start..byte_mid + end_rel];
    (!word.is_empty()).then(|| word.to_owned())
}

fn collect_identifiers(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else if !cur.is_empty() {
            if cur.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.starts_with(|c: char| c.is_alphabetic() || c == '_') {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnoses_invalid_json_and_formats_valid_json() {
        let p = HostPath(std::path::PathBuf::from("/tmp/config.json"));
        let bad = diagnose(&p, LanguageId::Json, "{\n  \"a\": \n}");
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].severity, DiagnosticSeverity::ERROR);

        let edits = format(LanguageId::Json, "{\"a\":1}");
        assert_eq!(edits.len(), 1);
        assert!(edits[0].new_text.contains("\n  \"a\": 1\n"));
    }

    #[test]
    fn completes_and_hovers_logos_directives() {
        let items = complete(LanguageId::Logos, "%ho", Position::new(0, 3));
        assert!(items.iter().any(|i| i.label == "%hook"));
        let hov = hover(LanguageId::Logos, "%hook SpringBoard", Position::new(0, 2));
        assert!(hov.is_some());
    }

    #[test]
    fn finds_in_file_swift_definition() {
        let src = "func helloWorld() {\n}\nlet x = helloWorld()\n";
        let locs = goto_definition(
            &HostPath(std::path::PathBuf::from("/tmp/Demo.swift")),
            src,
            Position::new(2, 10),
        );
        assert_eq!(locs.len(), 1);
        assert_eq!(locs[0].range.start.line, 0);
    }
}
