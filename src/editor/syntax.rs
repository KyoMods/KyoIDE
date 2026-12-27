use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

use tree_sitter::{InputEdit, Language, ParseOptions, Parser, Tree};

use crate::editor::buffer::RopeBuffer;
use crate::editor::logos::LogosScanner;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanguageId {
    Swift,
    ObjectiveC,
    ObjectiveCpp,
    C,
    Cpp,
    Logos,
    LogosCpp,
    Starlark,
    Json,
    Toml,
    PlistXml,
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
        if file_name == "module.bazel" || file_name == "build" || file_name == "build.bazel" || file_name == "workspace" {
            return Self::Starlark;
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
            Some("bzl") => Self::Starlark,
            Some("json") => Self::Json,
            Some("toml") => Self::Toml,
            Some("plist") | Some("entitlements") | Some("xml") => Self::PlistXml,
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
            Self::Starlark => "Starlark",
            Self::Json => "JSON",
            Self::Toml => "TOML",
            Self::PlistXml => "Plist / XML",
            Self::Makefile => "Makefile",
            Self::Shell => "Shell",
            Self::PlainText => "Plain text",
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
            Self::PlistXml | Self::Makefile | Self::PlainText => return None,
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
        let mut progress = |_: &tree_sitter::ParseState| {
            started.elapsed() > Duration::from_millis(8)
        };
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
    /// Fast, zero-copy for AST nodes + priority overlay for Logos directives.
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
        let child_hint = if is_call && (fn_field == Some(child.id()) || (fn_field.is_none() && idx == 0))
            && matches!(child.kind(), "identifier" | "simple_identifier")
        {
            Some(HighlightKind::Function)
        } else if is_fn_decl && name_field == Some(child.id()) {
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
        | "lambda" => Some(HighlightKind::Keyword),
        _ => None,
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
    }

    #[test]
    fn highlights_swift_and_logos() {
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
    }
}
