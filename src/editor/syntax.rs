use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

use tree_sitter::{InputEdit, Language, ParseOptions, Parser, Tree};

use crate::editor::buffer::RopeBuffer;
use crate::editor::logos::LogosScanner;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LanguageId {
    Swift,
    ObjectiveC,
    ObjectiveCpp,
    C,
    Cpp,
    Logos,
    LogosCpp,
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Go,
    Zig,
    Lua,
    Starlark,
    Json,
    Toml,
    Yaml,
    PlistXml,
    Markdown,
    Makefile,
    Shell,
    PlainText,
}

impl LanguageId {
    pub fn from_path(path: &Path) -> Self {
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if file_name == "makefile" || file_name == "gnumakefile" {
            return Self::Makefile;
        }
        if matches!(
            file_name.as_str(),
            "module.bazel" | "build" | "build.bazel" | "workspace" | "workspace.bazel" | ".bazelrc"
        ) {
            return Self::Starlark;
        }
        if file_name == "cargo.lock" || file_name == "podfile" || file_name == "gemfile" {
            return match file_name.as_str() {
                "cargo.lock" => Self::Toml,
                _ => Self::PlainText,
            };
        }
        match path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .as_deref()
        {
            Some("swift") => Self::Swift,
            Some("m") => Self::ObjectiveC,
            Some("mm") => Self::ObjectiveCpp,
            Some("c") | Some("h") => Self::C,
            Some("cc") | Some("cpp") | Some("cxx") | Some("hpp") | Some("hh") => Self::Cpp,
            Some("x") | Some("xi") => Self::Logos,
            Some("xm") | Some("xmi") => Self::LogosCpp,
            Some("rs") => Self::Rust,
            Some("py") | Some("pyi") => Self::Python,
            Some("js") | Some("mjs") | Some("cjs") | Some("jsx") => Self::JavaScript,
            Some("ts") | Some("mts") | Some("cts") | Some("tsx") => Self::TypeScript,
            Some("go") => Self::Go,
            Some("zig") => Self::Zig,
            Some("lua") => Self::Lua,
            Some("bzl") | Some("star") => Self::Starlark,
            Some("json") | Some("jsonc") => Self::Json,
            Some("toml") => Self::Toml,
            Some("yml") | Some("yaml") => Self::Yaml,
            Some("plist") | Some("entitlements") | Some("xml") | Some("svg") => Self::PlistXml,
            Some("md") | Some("markdown") => Self::Markdown,
            Some("sh") | Some("bash") | Some("zsh") => Self::Shell,
            _ => Self::PlainText,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Swift => "Swift",
            Self::ObjectiveC => "Objective-C",
            Self::ObjectiveCpp => "Objective-C++",
            Self::C => "C",
            Self::Cpp => "C++",
            Self::Logos => "Logos",
            Self::LogosCpp => "Logos (C++)",
            Self::Rust => "Rust",
            Self::Python => "Python",
            Self::JavaScript => "JavaScript",
            Self::TypeScript => "TypeScript",
            Self::Go => "Go",
            Self::Zig => "Zig",
            Self::Lua => "Lua",
            Self::Starlark => "Starlark",
            Self::Json => "JSON",
            Self::Toml => "TOML",
            Self::Yaml => "YAML",
            Self::PlistXml => "Plist / XML",
            Self::Markdown => "Markdown",
            Self::Makefile => "Makefile",
            Self::Shell => "Shell",
            Self::PlainText => "Plain text",
        }
    }

    pub fn lsp_id(self) -> &'static str {
        match self {
            Self::Swift => "swift",
            Self::ObjectiveC | Self::Logos => "objective-c",
            Self::ObjectiveCpp | Self::LogosCpp => "objective-cpp",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Rust => "rust",
            Self::Python => "python",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Go => "go",
            Self::Zig => "zig",
            Self::Lua => "lua",
            Self::Starlark => "starlark",
            Self::Json => "json",
            Self::Toml => "toml",
            Self::Yaml => "yaml",
            Self::PlistXml => "xml",
            Self::Markdown => "markdown",
            Self::Makefile => "makefile",
            Self::Shell => "shellscript",
            Self::PlainText => "plaintext",
        }
    }

    pub fn line_comment(self) -> Option<&'static str> {
        match self {
            Self::Swift
            | Self::ObjectiveC
            | Self::ObjectiveCpp
            | Self::C
            | Self::Cpp
            | Self::Logos
            | Self::LogosCpp
            | Self::Rust
            | Self::JavaScript
            | Self::TypeScript
            | Self::Go
            | Self::Zig
            | Self::Json => Some("//"),
            Self::Python | Self::Starlark | Self::Toml | Self::Yaml | Self::Makefile | Self::Shell => {
                Some("#")
            }
            Self::Lua => Some("--"),
            Self::PlistXml | Self::Markdown | Self::PlainText => None,
        }
    }

    /// Subtle muted accent color used for file indicator dots in tabs (Zed style).
    pub fn file_tint(self) -> u32 {
        match self {
            Self::Swift => 0xF08B5A,
            Self::ObjectiveC | Self::ObjectiveCpp => 0x6AA6E8,
            Self::Logos | Self::LogosCpp => 0xD88EB8,
            Self::Rust => 0xD98B6A,
            Self::C | Self::Cpp => 0x7699D4,
            Self::Python => 0x6EB4BF,
            Self::JavaScript => 0xDEC184,
            Self::TypeScript => 0x73ADE9,
            Self::Go => 0x6EC0B8,
            Self::Zig => 0xE2A45A,
            Self::Lua => 0x8BA0E8,
            Self::Starlark => 0xA1C181,
            Self::Json | Self::Toml | Self::Yaml => 0xC9A76E,
            Self::PlistXml => 0xB495D6,
            Self::Markdown => 0x8FA3BF,
            Self::Makefile | Self::Shell => 0x95C487,
            Self::PlainText => 0x6E7686,
        }
    }

    pub fn is_logos(self) -> bool {
        matches!(self, Self::Logos | Self::LogosCpp)
    }

    fn tree_sitter_language(self) -> Option<Language> {
        Some(match self {
            Self::Swift => tree_sitter_swift::LANGUAGE.into(),
            Self::ObjectiveC | Self::Logos => tree_sitter_objc::LANGUAGE.into(),
            Self::ObjectiveCpp | Self::LogosCpp | Self::Cpp => tree_sitter_cpp::LANGUAGE.into(),
            Self::C => tree_sitter_c::LANGUAGE.into(),
            Self::Starlark => tree_sitter_starlark::LANGUAGE.into(),
            Self::Json => tree_sitter_json::LANGUAGE.into(),
            Self::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
            Self::Shell => tree_sitter_bash::LANGUAGE.into(),
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HighlightKind {
    Normal,
    Keyword,
    Type,
    Function,
    String,
    Number,
    Comment,
    Preprocessor,
    Attribute,
    Operator,
    LogosDirective,
    LogosClassName,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightSpan {
    pub byte_range: Range<usize>,
    pub kind: HighlightKind,
}

const MAX_FULL_PARSE_BYTES: usize = 2 * 1024 * 1024;

pub struct SyntaxEngine {
    language: LanguageId,
    parser: Option<Parser>,
    tree: Option<Tree>,
}

impl SyntaxEngine {
    pub fn new(language: LanguageId) -> Self {
        let parser = language.tree_sitter_language().and_then(|lang| {
            let mut p = Parser::new();
            p.set_language(&lang).ok()?;
            Some(p)
        });
        Self {
            language,
            parser,
            tree: None,
        }
    }

    pub fn parse_full(&mut self, buf: &RopeBuffer) {
        if buf.len_bytes() > MAX_FULL_PARSE_BYTES {
            self.tree = None;
            return;
        }
        let Some(parser) = self.parser.as_mut() else {
            return;
        };
        let rope = buf.rope();
        self.tree = parser.parse_with_options(
            &mut |byte_idx, _| {
                if byte_idx >= rope.len_bytes() {
                    return &[] as &[u8];
                }
                let (chunk, chunk_byte_idx, _, _) = rope.chunk_at_byte(byte_idx);
                let rel = byte_idx - chunk_byte_idx;
                &chunk.as_bytes()[rel..]
            },
            None,
            None,
        );
    }

    pub fn update_incremental(&mut self, edit: &InputEdit, buf: &RopeBuffer) {
        if buf.len_bytes() > MAX_FULL_PARSE_BYTES {
            self.tree = None;
            return;
        }
        if let Some(tree) = self.tree.as_mut() {
            tree.edit(edit);
        }
        let Some(parser) = self.parser.as_mut() else {
            return;
        };
        let rope = buf.rope();
        let old_tree = self.tree.as_ref();
        let started = Instant::now();
        let mut progress = |_: &tree_sitter::ParseState| started.elapsed() > Duration::from_millis(8);
        let opts = ParseOptions::new().progress_callback(&mut progress);
        let next = parser.parse_with_options(
            &mut |byte_idx, _| {
                if byte_idx >= rope.len_bytes() {
                    return &[] as &[u8];
                }
                let (chunk, chunk_byte_idx, _, _) = rope.chunk_at_byte(byte_idx);
                let rel = byte_idx - chunk_byte_idx;
                &chunk.as_bytes()[rel..]
            },
            old_tree,
            Some(opts),
        );
        if next.is_some() {
            self.tree = next;
        }
    }

    /// Computes highlight spans intersecting a single visible line (`line_text`, `line_start_byte`).
    /// Uses incremental tree-sitter AST nodes where grammars are bundled, a fast single-line
    /// lexer fallback for additional languages (Rust/Python/TS/JS/Go/Zig/YAML/MD/XML/Make/Lua),
    /// and overlays Logos directives with highest priority.
    pub fn highlight_line(
        &self,
        _line_idx: usize,
        line_text: &str,
        line_start_byte: usize,
    ) -> Vec<HighlightSpan> {
        let line_end_byte = line_start_byte + line_text.len();
        let mut spans = Vec::new();

        if let Some(tree) = self.tree.as_ref() {
            collect_node_spans(
                tree.root_node(),
                line_start_byte..line_end_byte,
                None,
                &mut spans,
            );
        } else if !matches!(self.language, LanguageId::PlainText) {
            lex_fallback_line(self.language, line_text, line_start_byte, &mut spans);
        }

        if self.language.is_logos() {
            LogosScanner::scan_line(line_text, line_start_byte, &mut spans);
        }

        spans
    }
}

fn collect_node_spans(
    node: tree_sitter::Node<'_>,
    line_range: Range<usize>,
    hint: Option<HighlightKind>,
    out: &mut Vec<HighlightSpan>,
) {
    let range = node.byte_range();
    if range.end <= line_range.start || range.start >= line_range.end {
        return;
    }

    let kind_name = node.kind();
    let mapped = hint.or_else(|| classify_node_kind(kind_name));
    if node.child_count() == 0 {
        if let Some(kind) = mapped {
            let s = range.start.max(line_range.start);
            let e = range.end.min(line_range.end);
            if s < e {
                out.push(HighlightSpan {
                    byte_range: s..e,
                    kind,
                });
            }
        }
        return;
    }

    if let Some(kind @ (HighlightKind::Comment | HighlightKind::String)) = mapped {
        let s = range.start.max(line_range.start);
        let e = range.end.min(line_range.end);
        if s < e {
            out.push(HighlightSpan {
                byte_range: s..e,
                kind,
            });
        }
        return;
    }

    let fn_field = node.child_by_field_name("function").map(|n| n.id());
    let name_field = node.child_by_field_name("name").map(|n| n.id());
    let key_field = node.child_by_field_name("key").map(|n| n.id());
    let is_call = matches!(kind_name, "call" | "call_expression" | "function_call");
    let is_kw_arg = matches!(kind_name, "keyword_argument" | "pair" | "bare_key");
    let is_fn_decl = matches!(
        kind_name,
        "function_declaration" | "function_definition" | "method_declaration"
    );

    let mut child_cursor = node.walk();
    for (idx, child) in node.children(&mut child_cursor).enumerate() {
        let cr = child.byte_range();
        if cr.end <= line_range.start {
            continue;
        }
        if cr.start >= line_range.end {
            break;
        }
        let child_hint = if (is_call
            && (fn_field == Some(child.id()) || (fn_field.is_none() && idx == 0))
            && matches!(child.kind(), "identifier" | "simple_identifier"))
            || (is_fn_decl && name_field == Some(child.id()))
        {
            Some(HighlightKind::Function)
        } else if is_kw_arg
            && (name_field == Some(child.id())
                || key_field == Some(child.id())
                || (name_field.is_none() && key_field.is_none() && idx == 0))
            && matches!(child.kind(), "identifier" | "bare_key" | "quoted_key" | "string")
        {
            Some(HighlightKind::Attribute)
        } else {
            None
        };
        collect_node_spans(child, line_range.clone(), child_hint, out);
    }
}

fn classify_node_kind(kind: &str) -> Option<HighlightKind> {
    if kind.contains("comment") {
        return Some(HighlightKind::Comment);
    }
    if kind.contains("string") || kind == "line_str_text" || kind == "char_literal" {
        return Some(HighlightKind::String);
    }
    if kind.contains("number") || kind.contains("integer") || kind.contains("float") {
        return Some(HighlightKind::Number);
    }
    if kind.starts_with("preproc") || kind == "#import" || kind == "#include" {
        return Some(HighlightKind::Preprocessor);
    }
    if kind.starts_with('@') || kind == "attribute" {
        return Some(HighlightKind::Attribute);
    }
    match kind {
        "->" | "=>" | "::" | "&&" | "||" | "==" | "!=" | "<=" | ">=" | "+=" | "-=" => {
            Some(HighlightKind::Operator)
        }
        "type_identifier" | "primitive_type" | "user_type" | "class_name" => {
            Some(HighlightKind::Type)
        }
        "import" | "func" | "struct" | "class" | "enum" | "protocol" | "extension" | "var"
        | "let" | "return" | "if" | "else" | "guard" | "switch" | "case" | "default" | "for"
        | "in" | "while" | "repeat" | "try" | "catch" | "throw" | "throws" | "async" | "await"
        | "public" | "private" | "internal" | "fileprivate" | "final" | "static" | "self"
        | "super" | "true" | "false" | "nil" | "def" | "load" | "const" | "fn" | "typedef"
        | "void" | "id" | "BOOL" | "YES" | "NO" | "NULL" | "nil_literal" | "some" | "any"
        | "boolean" | "none" | "True" | "False" | "None" | "and" | "or" | "not" | "pass"
        | "lambda" | "defer" | "where" | "as" | "is" => Some(HighlightKind::Keyword),
        _ => None,
    }
}

/// Fast, zero-dependency line tokenizer providing crisp syntax colors for languages
/// whose tree-sitter grammar crates are not bundled in the lean binary.
fn lex_fallback_line(
    lang: LanguageId,
    line: &str,
    line_start: usize,
    out: &mut Vec<HighlightSpan>,
) {
    if lang == LanguageId::Markdown {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            out.push(HighlightSpan {
                byte_range: line_start..(line_start + line.len()),
                kind: HighlightKind::Keyword,
            });
            return;
        }
        if trimmed.starts_with("```") {
            out.push(HighlightSpan {
                byte_range: line_start..(line_start + line.len()),
                kind: HighlightKind::Comment,
            });
            return;
        }
    }

    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let hash_comment = matches!(
        lang,
        LanguageId::Python | LanguageId::Yaml | LanguageId::Makefile | LanguageId::Starlark
    );
    let dash_comment = lang == LanguageId::Lua;
    let slash_comment = matches!(
        lang,
        LanguageId::Rust
            | LanguageId::JavaScript
            | LanguageId::TypeScript
            | LanguageId::Go
            | LanguageId::Zig
    );

    while i < len {
        let b = bytes[i];
        if hash_comment && b == b'#' {
            out.push(HighlightSpan {
                byte_range: (line_start + i)..(line_start + len),
                kind: HighlightKind::Comment,
            });
            break;
        }
        if slash_comment && b == b'/' && i + 1 < len && (bytes[i + 1] == b'/' || bytes[i + 1] == b'*') {
            out.push(HighlightSpan {
                byte_range: (line_start + i)..(line_start + len),
                kind: HighlightKind::Comment,
            });
            break;
        }
        if dash_comment && b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            out.push(HighlightSpan {
                byte_range: (line_start + i)..(line_start + len),
                kind: HighlightKind::Comment,
            });
            break;
        }
        if lang == LanguageId::PlistXml && b == b'<' {
            let start = i;
            let is_comment = line[i..].starts_with("<!--");
            let mut end = i + 1;
            while end < len && bytes[end] != b'>' {
                end += 1;
            }
            if end < len {
                end += 1;
            }
            out.push(HighlightSpan {
                byte_range: (line_start + start)..(line_start + end),
                kind: if is_comment {
                    HighlightKind::Comment
                } else {
                    HighlightKind::Keyword
                },
            });
            i = end;
            continue;
        }
        if b == b'"' || b == b'\'' || (b == b'`' && matches!(lang, LanguageId::JavaScript | LanguageId::TypeScript | LanguageId::Go)) {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(HighlightSpan {
                byte_range: (line_start + start)..(line_start + i),
                kind: HighlightKind::String,
            });
            continue;
        }
        if (b == b'@' || (lang == LanguageId::Rust && b == b'#')) && i + 1 < len && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'[') {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.' | b'[' | b']')) {
                i += 1;
            }
            out.push(HighlightSpan {
                byte_range: (line_start + start)..(line_start + i),
                kind: HighlightKind::Attribute,
            });
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_')) {
                i += 1;
            }
            out.push(HighlightSpan {
                byte_range: (line_start + start)..(line_start + i),
                kind: HighlightKind::Number,
            });
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            if lang == LanguageId::Yaml && bytes.get(i) == Some(&b':') {
                out.push(HighlightSpan {
                    byte_range: (line_start + start)..(line_start + i),
                    kind: HighlightKind::Attribute,
                });
            } else if is_fallback_keyword(lang, word) {
                out.push(HighlightSpan {
                    byte_range: (line_start + start)..(line_start + i),
                    kind: HighlightKind::Keyword,
                });
            } else if bytes.get(i) == Some(&b'(') {
                out.push(HighlightSpan {
                    byte_range: (line_start + start)..(line_start + i),
                    kind: HighlightKind::Function,
                });
            } else if word.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && !matches!(lang, LanguageId::Yaml | LanguageId::Markdown)
            {
                out.push(HighlightSpan {
                    byte_range: (line_start + start)..(line_start + i),
                    kind: HighlightKind::Type,
                });
            }
            continue;
        }
        i += 1;
    }
}

fn is_fallback_keyword(lang: LanguageId, word: &str) -> bool {
    match lang {
        LanguageId::Rust => matches!(
            word,
            "fn" | "let" | "mut" | "pub" | "struct" | "enum" | "impl" | "trait" | "for" | "in"
                | "while" | "loop" | "match" | "if" | "else" | "return" | "use" | "mod" | "crate"
                | "super" | "self" | "Self" | "where" | "async" | "await" | "move" | "ref"
                | "type" | "const" | "static" | "unsafe" | "extern" | "true" | "false" | "as"
                | "dyn" | "break" | "continue"
        ),
        LanguageId::Python => matches!(
            word,
            "def" | "class" | "import" | "from" | "as" | "return" | "if" | "elif" | "else"
                | "for" | "while" | "in" | "not" | "and" | "or" | "try" | "except" | "finally"
                | "with" | "pass" | "lambda" | "yield" | "async" | "await" | "True" | "False"
                | "None" | "raise" | "break" | "continue"
        ),
        LanguageId::JavaScript | LanguageId::TypeScript => matches!(
            word,
            "function" | "const" | "let" | "var" | "return" | "if" | "else" | "for" | "while"
                | "switch" | "case" | "default" | "import" | "export" | "from" | "class"
                | "interface" | "type" | "extends" | "implements" | "async" | "await" | "try"
                | "catch" | "finally" | "throw" | "new" | "this" | "true" | "false" | "null"
                | "undefined" | "enum" | "as"
        ),
        LanguageId::Go => matches!(
            word,
            "package" | "import" | "func" | "type" | "struct" | "interface" | "var" | "const"
                | "return" | "if" | "else" | "for" | "range" | "switch" | "case" | "default"
                | "go" | "defer" | "select" | "chan" | "map" | "true" | "false" | "nil"
        ),
        LanguageId::Zig => matches!(
            word,
            "const" | "var" | "fn" | "pub" | "struct" | "enum" | "union" | "error" | "return"
                | "if" | "else" | "while" | "for" | "switch" | "try" | "catch" | "defer"
                | "errdefer" | "comptime" | "true" | "false" | "null" | "undefined"
        ),
        LanguageId::Lua => matches!(
            word,
            "local" | "function" | "end" | "if" | "then" | "elseif" | "else" | "for" | "in"
                | "do" | "while" | "repeat" | "until" | "return" | "and" | "or" | "not" | "true"
                | "false" | "nil"
        ),
        LanguageId::Yaml => matches!(word, "true" | "false" | "null" | "yes" | "no"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_languages_from_path() {
        assert_eq!(LanguageId::from_path(Path::new("App.swift")), LanguageId::Swift);
        assert_eq!(LanguageId::from_path(Path::new("Tweak.x")), LanguageId::Logos);
        assert_eq!(LanguageId::from_path(Path::new("Tweak.xm")), LanguageId::LogosCpp);
        assert_eq!(LanguageId::from_path(Path::new("BUILD.bazel")), LanguageId::Starlark);
        assert_eq!(LanguageId::from_path(Path::new("main.rs")), LanguageId::Rust);
        assert_eq!(LanguageId::from_path(Path::new("index.ts")), LanguageId::TypeScript);
        assert_eq!(LanguageId::from_path(Path::new("script.py")), LanguageId::Python);
    }

    #[test]
    fn highlights_swift_logos_and_rust() {
        let swift = "import SwiftUI\nstruct AppView {}";
        let buf = RopeBuffer::from_str(swift);
        let mut engine = SyntaxEngine::new(LanguageId::Swift);
        engine.parse_full(&buf);
        let spans = engine.highlight_line(0, "import SwiftUI", 0);
        assert!(!spans.is_empty());

        let logos = "%hook SpringBoard";
        let lbuf = RopeBuffer::from_str(logos);
        let mut lengine = SyntaxEngine::new(LanguageId::Logos);
        lengine.parse_full(&lbuf);
        let lspans = lengine.highlight_line(0, logos, 0);
        assert!(lspans.iter().any(|s| s.kind == HighlightKind::LogosDirective));

        let rust = "pub fn hello() -> String { // hi";
        let rbuf = RopeBuffer::from_str(rust);
        let mut rengine = SyntaxEngine::new(LanguageId::Rust);
        rengine.parse_full(&rbuf);
        let rspans = rengine.highlight_line(0, rust, 0);
        assert!(rspans.iter().any(|s| s.kind == HighlightKind::Keyword));
        assert!(rspans.iter().any(|s| s.kind == HighlightKind::Function));
        assert!(rspans.iter().any(|s| s.kind == HighlightKind::Comment));
    }
}
