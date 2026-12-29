use std::collections::BTreeMap;
use std::path::Path;

use crate::editor::syntax::LanguageId;
use crate::platform::environment::BuildEnvironment;
use crate::types::EnvPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LspServerKind {
    SourceKit,
    Clangd,
    RustAnalyzer,
    Starlark,
    Bash,
    Taplo,
    Json,
    Yaml,
    Python,
    TypeScript,
    Go,
    Zig,
    Lua,
}

impl LspServerKind {
    pub const ALL: [Self; 13] = [
        Self::SourceKit,
        Self::Clangd,
        Self::RustAnalyzer,
        Self::Starlark,
        Self::Bash,
        Self::Taplo,
        Self::Json,
        Self::Yaml,
        Self::Python,
        Self::TypeScript,
        Self::Go,
        Self::Zig,
        Self::Lua,
    ];

    pub const fn spec(self) -> LspServerSpec {
        match self {
            Self::SourceKit => LspServerSpec {
                kind: self,
                id: "sourcekit-lsp",
                display_name: "sourcekit-lsp",
                binaries: &["sourcekit-lsp"],
                default_args: &[],
                languages_label: "Swift, ObjC, Logos, C/C++",
            },
            Self::Clangd => LspServerSpec {
                kind: self,
                id: "clangd",
                display_name: "clangd",
                binaries: &["clangd"],
                default_args: &["--background-index"],
                languages_label: "C, C++, ObjC fallback",
            },
            Self::RustAnalyzer => LspServerSpec {
                kind: self,
                id: "rust-analyzer",
                display_name: "rust-analyzer",
                binaries: &["rust-analyzer"],
                default_args: &[],
                languages_label: "Rust",
            },
            Self::Starlark => LspServerSpec {
                kind: self,
                id: "starpls",
                display_name: "starpls",
                binaries: &["starpls", "bazel-lsp"],
                default_args: &[],
                languages_label: "Starlark, Bazel",
            },
            Self::Bash => LspServerSpec {
                kind: self,
                id: "bash-language-server",
                display_name: "bash-language-server",
                binaries: &["bash-language-server"],
                default_args: &["start"],
                languages_label: "Shell (sh, bash, zsh)",
            },
            Self::Taplo => LspServerSpec {
                kind: self,
                id: "taplo",
                display_name: "taplo",
                binaries: &["taplo"],
                default_args: &["lsp", "stdio"],
                languages_label: "TOML",
            },
            Self::Json => LspServerSpec {
                kind: self,
                id: "vscode-json-language-server",
                display_name: "json-ls",
                binaries: &["vscode-json-language-server"],
                default_args: &["--stdio"],
                languages_label: "JSON",
            },
            Self::Yaml => LspServerSpec {
                kind: self,
                id: "yaml-language-server",
                display_name: "yaml-ls",
                binaries: &["yaml-language-server"],
                default_args: &["--stdio"],
                languages_label: "YAML",
            },
            Self::Python => LspServerSpec {
                kind: self,
                id: "pyright-langserver",
                display_name: "pyright / pylsp",
                binaries: &["pyright-langserver", "pylsp"],
                default_args: &["--stdio"],
                languages_label: "Python",
            },
            Self::TypeScript => LspServerSpec {
                kind: self,
                id: "typescript-language-server",
                display_name: "typescript-ls",
                binaries: &["typescript-language-server"],
                default_args: &["--stdio"],
                languages_label: "JavaScript, TypeScript",
            },
            Self::Go => LspServerSpec {
                kind: self,
                id: "gopls",
                display_name: "gopls",
                binaries: &["gopls"],
                default_args: &[],
                languages_label: "Go",
            },
            Self::Zig => LspServerSpec {
                kind: self,
                id: "zls",
                display_name: "zls",
                binaries: &["zls"],
                default_args: &[],
                languages_label: "Zig",
            },
            Self::Lua => LspServerSpec {
                kind: self,
                id: "lua-language-server",
                display_name: "lua-ls",
                binaries: &["lua-language-server"],
                default_args: &[],
                languages_label: "Lua",
            },
        }
    }

    pub const fn install_hint(self) -> &'static str {
        match self {
            Self::SourceKit => "Install Swift toolchain (includes sourcekit-lsp)",
            Self::Clangd => "sudo pacman -S clang  # or apt install clangd",
            Self::RustAnalyzer => "rustup component add rust-analyzer",
            Self::Starlark => "cargo install --git https://github.com/withered-magic/starpls starpls",
            Self::Bash => "npm i -g bash-language-server",
            Self::Taplo => "cargo install taplo-cli --locked",
            Self::Json => "npm i -g vscode-langservers-extracted",
            Self::Yaml => "npm i -g yaml-language-server",
            Self::Python => "npm i -g pyright  # or pip install python-lsp-server",
            Self::TypeScript => "npm i -g typescript-language-server typescript",
            Self::Go => "go install golang.org/x/tools/gopls@latest",
            Self::Zig => "sudo pacman -S zls",
            Self::Lua => "sudo pacman -S lua-language-server",
        }
    }

    pub const fn candidates_for_language(lang: LanguageId) -> &'static [Self] {
        match lang {
            LanguageId::Swift => &[Self::SourceKit],
            LanguageId::ObjectiveC
            | LanguageId::ObjectiveCpp
            | LanguageId::Logos
            | LanguageId::LogosCpp => &[Self::SourceKit, Self::Clangd],
            LanguageId::C | LanguageId::Cpp => &[Self::Clangd, Self::SourceKit],
            LanguageId::Rust => &[Self::RustAnalyzer],
            LanguageId::Starlark => &[Self::Starlark],
            LanguageId::Shell => &[Self::Bash],
            LanguageId::Toml => &[Self::Taplo],
            LanguageId::Json => &[Self::Json],
            LanguageId::Yaml => &[Self::Yaml],
            LanguageId::Python => &[Self::Python],
            LanguageId::JavaScript | LanguageId::TypeScript => &[Self::TypeScript],
            LanguageId::Go => &[Self::Go],
            LanguageId::Zig => &[Self::Zig],
            LanguageId::Lua => &[Self::Lua],
            LanguageId::PlistXml | LanguageId::Markdown | LanguageId::Makefile | LanguageId::PlainText => &[],
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.spec().id == id)
    }

    pub fn args_for_binary(self, binary: &str) -> &'static [&'static str] {
        if self == Self::Python
            && Path::new(binary)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains("pylsp"))
        {
            return &[];
        }
        self.spec().default_args
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LspServerSpec {
    pub kind: LspServerKind,
    pub id: &'static str,
    pub display_name: &'static str,
    pub binaries: &'static [&'static str],
    pub default_args: &'static [&'static str],
    pub languages_label: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspAvailability {
    pub kind: LspServerKind,
    pub resolved_binary: Option<String>,
}

/// Resolves the executable path for `kind` in the active build environment.
pub fn resolve_binary_host(
    kind: LspServerKind,
    overrides: &BTreeMap<String, String>,
    legacy_sourcekit_override: Option<&str>,
) -> Option<String> {
    let spec = kind.spec();
    if let Some(custom) = overrides.get(spec.id).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        return Some(custom.to_owned());
    }
    if kind == LspServerKind::SourceKit
        && let Some(legacy) = legacy_sourcekit_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return Some(legacy.to_owned());
    }
    for bin in spec.binaries {
        if which::which(bin).is_ok() {
            return Some((*bin).to_owned());
        }
    }
    None
}

/// Probes every registered LSP server in the active environment (host or WSL2).
pub async fn probe_all_servers(
    env: &dyn BuildEnvironment,
    overrides: &BTreeMap<String, String>,
    legacy_sourcekit_override: Option<&str>,
    cancel: tokio_util::sync::CancellationToken,
) -> Vec<LspAvailability> {
    let mut out = Vec::with_capacity(LspServerKind::ALL.len());
    for kind in LspServerKind::ALL {
        let mut resolved = if !env.is_wsl() {
            resolve_binary_host(kind, overrides, legacy_sourcekit_override)
        } else {
            let spec = kind.spec();
            overrides
                .get(spec.id)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        if resolved.is_none() && env.is_wsl() {
            for bin in kind.spec().binaries {
                let probe = crate::platform::environment::CommandSpec::new("command")
                    .arg("-v")
                    .arg(*bin);
                if let Ok((0, stdout, _)) = env
                    .run_capture(probe, std::time::Duration::from_secs(2), cancel.clone())
                    .await
                {
                    let trimmed = stdout.trim();
                    if !trimmed.is_empty() {
                        resolved = Some(trimmed.to_owned());
                        break;
                    }
                }
                if env
                    .file_exists(&EnvPath(format!("/usr/bin/{bin}")), cancel.clone())
                    .await
                    .unwrap_or(false)
                {
                    resolved = Some(format!("/usr/bin/{bin}"));
                    break;
                }
            }
        }
        out.push(LspAvailability {
            kind,
            resolved_binary: resolved,
        });
    }
    out
}

/// Picks the best available LSP server for `lang`, checking candidates in priority order.
pub fn select_server_for_language(
    lang: LanguageId,
    available: &[LspAvailability],
) -> Option<(LspServerKind, String)> {
    for candidate in LspServerKind::candidates_for_language(lang) {
        if let Some(found) = available
            .iter()
            .find(|a| a.kind == *candidate && a.resolved_binary.is_some())
            && let Some(bin) = found.resolved_binary.clone()
        {
            return Some((*candidate, bin));
        }
    }
    None
}

/// Picks `clangd` ahead of `sourcekit-lsp` for Objective-C/Logos/C-family files when a
/// `compile_commands.json` is active, since `sourcekit-lsp` ignores `-Xclangd --compile-commands-dir`.
pub fn select_server_for_compile_db(
    lang: LanguageId,
    available: &[LspAvailability],
) -> Option<(LspServerKind, String)> {
    if matches!(
        lang,
        LanguageId::ObjectiveC
            | LanguageId::ObjectiveCpp
            | LanguageId::Logos
            | LanguageId::LogosCpp
            | LanguageId::C
            | LanguageId::Cpp
    ) && let Some(found) = available
        .iter()
        .find(|a| a.kind == LspServerKind::Clangd && a.resolved_binary.is_some())
        && let Some(bin) = found.resolved_binary.clone()
    {
        return Some((LspServerKind::Clangd, bin));
    }
    select_server_for_language(lang, available)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_languages_to_expected_lsp_candidates() {
        assert_eq!(
            LspServerKind::candidates_for_language(LanguageId::Swift),
            &[LspServerKind::SourceKit]
        );
        assert_eq!(
            LspServerKind::candidates_for_language(LanguageId::Rust),
            &[LspServerKind::RustAnalyzer]
        );
        assert_eq!(
            LspServerKind::candidates_for_language(LanguageId::Cpp),
            &[LspServerKind::Clangd, LspServerKind::SourceKit]
        );
        assert_eq!(
            LspServerKind::Python.args_for_binary("pylsp"),
            &[] as &[&str]
        );
        assert_eq!(
            LspServerKind::Python.args_for_binary("pyright-langserver"),
            &["--stdio"]
        );
    }

    #[test]
    fn respects_user_override_and_fallback() {
        let mut overrides = BTreeMap::new();
        overrides.insert("starpls".to_owned(), "/opt/bin/starpls".to_owned());
        assert_eq!(
            resolve_binary_host(LspServerKind::Starlark, &overrides, None).as_deref(),
            Some("/opt/bin/starpls")
        );

        let avail = vec![LspAvailability {
            kind: LspServerKind::SourceKit,
            resolved_binary: Some("sourcekit-lsp".to_owned()),
        }];
        assert_eq!(
            select_server_for_language(LanguageId::Cpp, &avail),
            Some((LspServerKind::SourceKit, "sourcekit-lsp".to_owned()))
        );
    }

    #[test]
    fn prefers_clangd_for_objc_and_logos_when_compile_db_is_active() {
        let avail = vec![
            LspAvailability {
                kind: LspServerKind::SourceKit,
                resolved_binary: Some("sourcekit-lsp".to_owned()),
            },
            LspAvailability {
                kind: LspServerKind::Clangd,
                resolved_binary: Some("clangd".to_owned()),
            },
        ];
        assert_eq!(
            select_server_for_compile_db(LanguageId::ObjectiveC, &avail),
            Some((LspServerKind::Clangd, "clangd".to_owned()))
        );
        assert_eq!(
            select_server_for_compile_db(LanguageId::Logos, &avail),
            Some((LspServerKind::Clangd, "clangd".to_owned()))
        );
        assert_eq!(
            select_server_for_compile_db(LanguageId::Swift, &avail),
            Some((LspServerKind::SourceKit, "sourcekit-lsp".to_owned()))
        );
    }
}
