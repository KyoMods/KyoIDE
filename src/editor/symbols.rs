use crate::editor::syntax::LanguageId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSymbol {
    pub name: String,
    pub kind: &'static str,
    /// 0-based line number inside the document.
    pub line: u32,
}

/// Extracts top-level declarations and Logos hooks quickly without blocking on LSP.
pub fn extract_symbols(text: &str, language: LanguageId) -> Vec<DocumentSymbol> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }
        let line0 = idx as u32;
        match language {
            LanguageId::Swift => {
                for (kw, kind) in [
                    ("func ", "fn"),
                    ("struct ", "struct"),
                    ("class ", "class"),
                    ("enum ", "enum"),
                    ("protocol ", "proto"),
                    ("actor ", "actor"),
                    ("extension ", "ext"),
                ] {
                    let stripped = trimmed
                        .trim_start_matches("public ")
                        .trim_start_matches("private ")
                        .trim_start_matches("internal ")
                        .trim_start_matches("fileprivate ")
                        .trim_start_matches("open ")
                        .trim_start_matches("final ")
                        .trim_start_matches("static ");
                    if let Some(rest) = stripped.strip_prefix(kw)
                        && let Some(name) = first_ident(rest)
                    {
                        out.push(DocumentSymbol { name, kind, line: line0 });
                        break;
                    }
                }
            }
            LanguageId::Logos
            | LanguageId::LogosCpp
            | LanguageId::ObjectiveC
            | LanguageId::ObjectiveCpp => {
                if let Some(rest) = trimmed.strip_prefix("%hook ") {
                    if let Some(name) = first_ident(rest) {
                        out.push(DocumentSymbol {
                            name: format!("%hook {name}"),
                            kind: "hook",
                            line: line0,
                        });
                    }
                } else if let Some(rest) = trimmed.strip_prefix("%group ") {
                    if let Some(name) = first_ident(rest) {
                        out.push(DocumentSymbol {
                            name: format!("%group {name}"),
                            kind: "group",
                            line: line0,
                        });
                    }
                } else if trimmed == "%ctor" || trimmed.starts_with("%ctor ") || trimmed.starts_with("%ctor{") {
                    out.push(DocumentSymbol {
                        name: "%ctor".to_owned(),
                        kind: "ctor",
                        line: line0,
                    });
                } else if let Some(rest) = trimmed.strip_prefix("@implementation ") {
                    if let Some(name) = first_ident(rest) {
                        out.push(DocumentSymbol { name, kind: "impl", line: line0 });
                    }
                } else if let Some(rest) = trimmed.strip_prefix("@interface ") {
                    if let Some(name) = first_ident(rest) {
                        out.push(DocumentSymbol { name, kind: "iface", line: line0 });
                    }
                } else if (trimmed.starts_with("- (") || trimmed.starts_with("+ (") || trimmed.starts_with("-(") || trimmed.starts_with("+("))
                    && let Some(after) = trimmed.find(')').map(|p| trimmed[p + 1..].trim())
                    && let Some(name) = first_selector(after)
                {
                    out.push(DocumentSymbol {
                        name,
                        kind: if trimmed.starts_with('+') { "class fn" } else { "method" },
                        line: line0,
                    });
                }
            }
            LanguageId::Rust => {
                let stripped = trimmed
                    .trim_start_matches("pub(crate) ")
                    .trim_start_matches("pub(super) ")
                    .trim_start_matches("pub ")
                    .trim_start_matches("async ")
                    .trim_start_matches("const ")
                    .trim_start_matches("unsafe ");
                for (kw, kind) in [
                    ("fn ", "fn"),
                    ("struct ", "struct"),
                    ("enum ", "enum"),
                    ("trait ", "trait"),
                    ("impl ", "impl"),
                    ("mod ", "mod"),
                ] {
                    if let Some(rest) = stripped.strip_prefix(kw)
                        && let Some(name) = first_ident(rest)
                    {
                        out.push(DocumentSymbol { name, kind, line: line0 });
                        break;
                    }
                }
            }
            LanguageId::Starlark => {
                if let Some(rest) = trimmed.strip_prefix("def ")
                    && let Some(name) = first_ident(rest)
                {
                    out.push(DocumentSymbol { name, kind: "def", line: line0 });
                } else if let Some(rest) = trimmed.strip_prefix("name = \"")
                    && let Some((name, _)) = rest.split_once('"')
                {
                    out.push(DocumentSymbol {
                        name: name.to_owned(),
                        kind: "target",
                        line: line0,
                    });
                }
            }
            LanguageId::C | LanguageId::Cpp => {
                for (kw, kind) in [("class ", "class"), ("struct ", "struct"), ("enum ", "enum")] {
                    if let Some(rest) = trimmed.strip_prefix(kw)
                        && let Some(name) = first_ident(rest)
                    {
                        out.push(DocumentSymbol { name, kind, line: line0 });
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn first_ident(s: &str) -> Option<String> {
    let ident: String = s
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    (!ident.is_empty()).then_some(ident)
}

fn first_selector(s: &str) -> Option<String> {
    let sel: String = s
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':')
        .collect();
    (!sel.is_empty()).then_some(sel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_swift_and_logos_symbols() {
        let swift = "public struct Foo {\n    func bar() {}\n}\n";
        let syms = extract_symbols(swift, LanguageId::Swift);
        assert_eq!(syms.len(), 2);
        assert_eq!(syms[0].name, "Foo");
        assert_eq!(syms[1].name, "bar");

        let logos = "%hook SpringBoard\n- (void)applicationDidFinishLaunching:(id)a {}\n%end\n%ctor {}\n";
        let lsyms = extract_symbols(logos, LanguageId::Logos);
        assert_eq!(lsyms.len(), 3);
        assert_eq!(lsyms[0].name, "%hook SpringBoard");
        assert_eq!(lsyms[1].name, "applicationDidFinishLaunching:");
        assert_eq!(lsyms[2].name, "%ctor");
    }
}
