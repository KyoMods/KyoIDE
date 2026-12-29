//! Automatic `compile_commands.json` discovery and synthesis for iOS/Theos C-family workspaces.
//!
//! When an Objective-C/C++/Logos project has no compilation database of its own, `clangd` falls
//! back to host Linux compiler flags and cannot resolve Apple frameworks such as `UIKit/UIKit.h`.
//! This module discovers an installed iOS SDK (project `.theos`, configured/env `THEOS`, or xtool's
//! Darwin Swift SDK), reads lightweight flags from `Makefile`, and writes a cached
//! `compile_commands.json` under KyoIDE's OS cache directory without touching the project repo.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::types::HostPath;

const MAX_WALK_DEPTH: usize = 8;
const MAX_SOURCE_FILES: usize = 2_000;
const MAX_INCLUDE_DIRS: usize = 200;
const DEFAULT_IOS_MIN_VERSION: &str = "16.0";
const DEFAULT_IOS_ARCH: &str = "arm64";

const SKIP_DIRS: &[&str] = &[
    ".git",
    ".theos",
    ".build",
    "build",
    "DerivedData",
    "node_modules",
    "target",
    ".kyoide",
    ".cache",
];

/// Result of locating or synthesizing a compilation database for a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileDbResolution {
    /// The workspace already provides its own `compile_commands.json` in `dir`.
    Existing { dir: HostPath },
    /// The workspace has a custom `.clangd` configuration; leave `clangd` untouched.
    UserClangdConfig,
    /// KyoIDE synthesized `compile_commands.json` in its cache directory.
    Synthesized {
        dir: HostPath,
        sdk_path: HostPath,
        target: String,
        entry_count: usize,
    },
}

impl CompileDbResolution {
    /// Returns the `--compile-commands-dir` argument target when one should be passed to `clangd`.
    pub fn clangd_dir(&self) -> Option<&HostPath> {
        match self {
            Self::Existing { dir } | Self::Synthesized { dir, .. } => Some(dir),
            Self::UserClangdConfig => None,
        }
    }
}

#[derive(Debug, Serialize)]
struct CompileCommand {
    directory: String,
    file: String,
    arguments: Vec<String>,
}

#[derive(Debug, Default)]
struct MakefileHints {
    target_arch: Option<String>,
    min_ios_version: Option<String>,
    theos_dir: Option<PathBuf>,
    enable_objc_arc: bool,
    extra_flags: Vec<String>,
    include_dirs: Vec<PathBuf>,
}

/// Resolves an existing compilation database or synthesizes one in KyoIDE's cache directory.
///
/// Returns `None` when no C/ObjC/Logos sources exist or no valid iOS SDK can be located.
pub fn prepare_compile_db(
    workspace_root: &HostPath,
    configured_theos_path: Option<&str>,
) -> Option<CompileDbResolution> {
    let root = workspace_root.as_path();
    if let Some(existing) = find_existing_compile_db(root) {
        return Some(existing);
    }

    let proj = ProjectDirs::from("com", "kyoide", "KyoIDE")?;
    let cache_root = proj.cache_dir().join("compile-db");
    prepare_compile_db_into(workspace_root, configured_theos_path, &cache_root, None)
}

fn prepare_compile_db_into(
    workspace_root: &HostPath,
    configured_theos_path: Option<&str>,
    cache_root: &Path,
    override_sdks: Option<&[PathBuf]>,
) -> Option<CompileDbResolution> {
    let root = workspace_root.as_path();
    if let Some(existing) = find_existing_compile_db(root) {
        return Some(existing);
    }

    let (sources, header_dirs) = scan_workspace_sources(root);
    if sources.is_empty() {
        return None;
    }

    let makefile_raw = fs::read_to_string(root.join("Makefile"))
        .or_else(|_| fs::read_to_string(root.join("GNUmakefile")))
        .ok();
    let hints = makefile_raw
        .as_deref()
        .map(|content| parse_makefile_hints(content, root, configured_theos_path))
        .unwrap_or_default();

    let sdk_path = match override_sdks {
        Some(list) => list.iter().find(|p| is_valid_ios_sdk(p)).cloned()?,
        None => discover_ios_sdk(root, configured_theos_path, hints.theos_dir.as_deref())?,
    };

    let has_objc = sources.iter().any(|p| is_objc_or_logos_path(p));
    let arch = hints
        .target_arch
        .as_deref()
        .unwrap_or(DEFAULT_IOS_ARCH);
    let min_ver = hints
        .min_ios_version
        .as_deref()
        .or_else(|| sdk_version_from_path(&sdk_path))
        .unwrap_or(DEFAULT_IOS_MIN_VERSION);
    let target = format!("{arch}-apple-ios{min_ver}");

    let mut include_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for dir in hints.include_dirs {
        if dir.is_dir() {
            include_dirs.insert(dir);
        }
    }
    if let Some(theos_dir) = resolve_theos_dir(root, configured_theos_path, hints.theos_dir.as_deref()) {
        for rel in ["include", "vendor/include"] {
            let candidate = theos_dir.join(rel);
            if candidate.is_dir() && dir_is_non_empty(&candidate) {
                include_dirs.insert(candidate);
            }
        }
    }
    for rel in ["Sources", "src"] {
        let candidate = root.join(rel);
        if candidate.is_dir() {
            include_dirs.insert(candidate);
        }
    }
    for dir in header_dirs {
        if include_dirs.len() >= MAX_INCLUDE_DIRS {
            break;
        }
        include_dirs.insert(dir);
    }

    let root_str = root.to_string_lossy().into_owned();
    let sdk_str = sdk_path.to_string_lossy().into_owned();
    let mut commands = Vec::with_capacity(sources.len());
    for file_path in &sources {
        let lang = clang_language_flag(file_path, has_objc)?;
        let file_str = file_path.to_string_lossy().into_owned();
        let mut arguments = Vec::with_capacity(16 + hints.extra_flags.len() + include_dirs.len());
        arguments.push("clang".to_owned());
        arguments.push("-x".to_owned());
        arguments.push(lang.to_owned());
        arguments.push("-target".to_owned());
        arguments.push(target.clone());
        arguments.push("-isysroot".to_owned());
        arguments.push(sdk_str.clone());
        arguments.push("-fblocks".to_owned());
        if hints.enable_objc_arc && lang.starts_with("objective-c") {
            arguments.push("-fobjc-arc".to_owned());
        }
        arguments.extend(hints.extra_flags.iter().cloned());
        for inc in &include_dirs {
            arguments.push(format!("-I{}", inc.to_string_lossy()));
        }
        arguments.push(file_str.clone());
        commands.push(CompileCommand {
            directory: root_str.clone(),
            file: file_str,
            arguments,
        });
    }

    if commands.is_empty() {
        return None;
    }

    let out_dir = workspace_cache_dir(cache_root, root);
    fs::create_dir_all(&out_dir).ok()?;
    let db_path = out_dir.join("compile_commands.json");
    let serialized = serde_json::to_vec_pretty(&commands).ok()?;

    let unchanged = fs::read(&db_path).is_ok_and(|existing| existing == serialized);
    if !unchanged {
        let tmp_path = out_dir.join(format!("compile_commands.{}.tmp", std::process::id()));
        if fs::write(&tmp_path, &serialized).is_err() {
            return None;
        }
        if fs::rename(&tmp_path, &db_path).is_err() {
            let _ = fs::remove_file(&tmp_path);
            return None;
        }
    }

    Some(CompileDbResolution::Synthesized {
        dir: HostPath(out_dir),
        sdk_path: HostPath(sdk_path),
        target,
        entry_count: commands.len(),
    })
}

fn find_existing_compile_db(root: &Path) -> Option<CompileDbResolution> {
    if root.join(".clangd").is_file() {
        return Some(CompileDbResolution::UserClangdConfig);
    }
    for rel in ["", "build", ".build"] {
        let dir = if rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(rel)
        };
        if dir.join("compile_commands.json").is_file() {
            return Some(CompileDbResolution::Existing { dir: HostPath(dir) });
        }
    }
    None
}

fn workspace_cache_dir(cache_root: &Path, workspace_root: &Path) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(workspace_root.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let short_hex = hex::encode(&digest[..8]);
    cache_root.join(short_hex)
}

fn resolve_theos_dir(
    root: &Path,
    configured_theos_path: Option<&str>,
    makefile_theos_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    candidates.push(root.join(".theos"));
    if let Some(dir) = makefile_theos_dir {
        candidates.push(dir.to_path_buf());
    }
    if let Some(cfg) = configured_theos_path.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(cfg));
    }
    if let Ok(env_theos) = std::env::var("THEOS")
        && !env_theos.trim().is_empty()
    {
        candidates.push(PathBuf::from(env_theos.trim()));
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join("theos"));
    }
    candidates.push(PathBuf::from("/opt/theos"));
    candidates.into_iter().find(|p| p.is_dir())
}

fn discover_ios_sdk(
    root: &Path,
    configured_theos_path: Option<&str>,
    makefile_theos_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut search_roots = Vec::new();
    search_roots.push(root.join(".theos").join("sdks"));
    if let Some(dir) = makefile_theos_dir {
        search_roots.push(dir.join("sdks"));
    }
    if let Some(cfg) = configured_theos_path.map(str::trim).filter(|s| !s.is_empty()) {
        search_roots.push(PathBuf::from(cfg).join("sdks"));
    }
    if let Ok(env_theos) = std::env::var("THEOS")
        && !env_theos.trim().is_empty()
    {
        search_roots.push(PathBuf::from(env_theos.trim()).join("sdks"));
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        search_roots.push(home.join("theos").join("sdks"));
        search_roots.push(PathBuf::from("/opt/theos/sdks"));
        search_roots.push(
            home.join(".swiftpm/swift-sdks/darwin.artifactbundle/Developer/Platforms/iPhoneOS.platform/Developer/SDKs"),
        );
    } else {
        search_roots.push(PathBuf::from("/opt/theos/sdks"));
    }

    for sdk_root in search_roots {
        if let Some(found) = pick_best_sdk_in_dir(&sdk_root) {
            return Some(found);
        }
    }
    None
}

fn pick_best_sdk_in_dir(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut versioned: Vec<((u32, u32, u32), PathBuf)> = Vec::new();
    let mut unversioned: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("iPhoneOS") || !name.ends_with(".sdk") || !is_valid_ios_sdk(&path) {
            continue;
        }
        let ver_part = name
            .trim_start_matches("iPhoneOS")
            .trim_end_matches(".sdk");
        if ver_part.is_empty() {
            unversioned = Some(path);
        } else {
            versioned.push((parse_version_tuple(ver_part), path));
        }
    }
    versioned.sort_by_key(|a| std::cmp::Reverse(a.0));
    versioned
        .into_iter()
        .map(|(_, p)| p)
        .next()
        .or(unversioned)
}

fn is_valid_ios_sdk(path: &Path) -> bool {
    path.is_dir()
        && (path
            .join("System/Library/Frameworks/UIKit.framework/Headers/UIKit.h")
            .is_file()
            || path.join("usr/include/stdlib.h").is_file())
}

fn dir_is_non_empty(path: &Path) -> bool {
    fs::read_dir(path)
        .ok()
        .is_some_and(|mut rd| rd.any(|entry| {
            entry
                .ok()
                .is_some_and(|e| e.file_name() != ".keep")
        }))
}

fn parse_version_tuple(s: &str) -> (u32, u32, u32) {
    let mut it = s.split('.').filter_map(|p| p.parse::<u32>().ok());
    (
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
    )
}

fn sdk_version_from_path(sdk_path: &Path) -> Option<&str> {
    let name = sdk_path.file_name()?.to_str()?;
    let ver = name
        .strip_prefix("iPhoneOS")?
        .strip_suffix(".sdk")?;
    (!ver.is_empty() && ver.bytes().all(|b| b.is_ascii_digit() || b == b'.')).then_some(ver)
}

fn scan_workspace_sources(root: &Path) -> (Vec<PathBuf>, BTreeSet<PathBuf>) {
    let mut sources = Vec::new();
    let mut header_dirs = BTreeSet::new();
    walk_sources(root, 0, &mut sources, &mut header_dirs);
    sources.sort();
    (sources, header_dirs)
}

fn walk_sources(
    dir: &Path,
    depth: usize,
    sources: &mut Vec<PathBuf>,
    header_dirs: &mut BTreeSet<PathBuf>,
) {
    if depth > MAX_WALK_DEPTH || sources.len() >= MAX_SOURCE_FILES {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if sources.len() >= MAX_SOURCE_FILES {
            return;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            walk_sources(&path, depth + 1, sources, header_dirs);
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        if let Some(ref ext) = ext {
            if matches!(ext.as_str(), "h" | "hpp" | "hh" | "pch")
                && header_dirs.len() < MAX_INCLUDE_DIRS
            {
                header_dirs.insert(dir.to_path_buf());
            }
            if matches!(
                ext.as_str(),
                "m" | "mm" | "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" | "hh" | "x" | "xi" | "xm"
                    | "xmi"
            ) {
                sources.push(path);
            }
        }
    }
}

fn is_objc_or_logos_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "m" | "mm" | "x" | "xi" | "xm" | "xmi"
            )
        })
}

fn clang_language_flag(path: &Path, has_objc: bool) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "m" | "x" | "xi" => Some("objective-c"),
        "mm" | "xm" | "xmi" => Some("objective-c++"),
        "h" => Some(if has_objc {
            "objective-c-header"
        } else {
            "c-header"
        }),
        "hpp" | "hh" => Some("c++-header"),
        "cc" | "cpp" | "cxx" => Some("c++"),
        "c" => Some("c"),
        _ => None,
    }
}

fn join_makefile_continuations(content: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for raw in content.lines() {
        let trimmed_end = raw.trim_end();
        if let Some(prefix) = trimmed_end.strip_suffix('\\') {
            current.push_str(prefix);
            current.push(' ');
        } else {
            current.push_str(trimmed_end);
            lines.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn split_make_assignment(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    for op in [":=", "?=", "+=", "="] {
        if let Some((lhs, rhs)) = trimmed.split_once(op) {
            return Some((lhs.trim(), rhs.trim()));
        }
    }
    None
}

fn parse_makefile_hints(
    content: &str,
    root: &Path,
    configured_theos_path: Option<&str>,
) -> MakefileHints {
    let mut hints = MakefileHints::default();
    let root_str = root.to_string_lossy();
    let lines = join_makefile_continuations(content);

    // First pass: resolve THEOS path if declared in Makefile.
    for line in &lines {
        if let Some((lhs, rhs)) = split_make_assignment(line)
            && lhs == "THEOS"
        {
            let expanded = rhs.replace("$(CURDIR)", &root_str);
            if !expanded.contains("$(") && !expanded.is_empty() {
                hints.theos_dir = Some(PathBuf::from(expanded));
                break;
            }
        }
    }

    let resolved_theos_str = resolve_theos_dir(root, configured_theos_path, hints.theos_dir.as_deref())
        .map(|p| p.to_string_lossy().into_owned());

    let mut cflags_arc_override: Option<bool> = None;
    for line in &lines {
        let Some((lhs, rhs)) = split_make_assignment(line) else {
            continue;
        };
        if lhs == "TARGET" {
            let parts: Vec<&str> = rhs.split(':').map(str::trim).collect();
            let min_part = parts.get(3).copied().or_else(|| parts.get(2).copied());
            if let Some(ver) = min_part
                && !ver.is_empty()
                && ver.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            {
                hints.min_ios_version = Some(ver.to_owned());
            }
        } else if lhs == "ARCHS" {
            if let Some(arch) = rhs
                .split_whitespace()
                .find(|a| matches!(*a, "arm64" | "arm64e" | "x86_64"))
            {
                hints.target_arch = Some(arch.to_owned());
            }
        } else if lhs.ends_with("CFLAGS") || lhs.ends_with("OBJCFLAGS") {
            let tokens: Vec<&str> = rhs.split_whitespace().collect();
            let mut idx = 0;
            while idx < tokens.len() {
                let raw_tok = tokens[idx];
                let tok = expand_make_vars(raw_tok, &root_str, resolved_theos_str.as_deref());
                if tok == "-fobjc-arc" {
                    cflags_arc_override = Some(true);
                } else if tok == "-fno-objc-arc" {
                    cflags_arc_override = Some(false);
                } else if tok == "-I" || tok == "-isystem" {
                    if let Some(next_raw) = tokens.get(idx + 1) {
                        let next = expand_make_vars(next_raw, &root_str, resolved_theos_str.as_deref());
                        if !next.contains("$(") && !next.contains('`') {
                            let p = resolve_rel_path(root, &next);
                            if tok == "-I" {
                                hints.include_dirs.push(p);
                            } else {
                                hints.extra_flags.push("-isystem".to_owned());
                                hints.extra_flags.push(p.to_string_lossy().into_owned());
                            }
                        }
                        idx += 1;
                    }
                } else if let Some(inc) = tok.strip_prefix("-I")
                    && !inc.is_empty()
                    && !inc.contains("$(")
                    && !inc.contains('`')
                {
                    hints.include_dirs.push(resolve_rel_path(root, inc));
                } else if (tok.starts_with("-D") || tok.starts_with("-std="))
                    && !tok.contains("$(")
                    && !tok.contains('`')
                {
                    hints.extra_flags.push(tok);
                }
                idx += 1;
            }
        }
    }

    hints.enable_objc_arc = cflags_arc_override.unwrap_or(false);
    hints
}

fn expand_make_vars(token: &str, root: &str, theos: Option<&str>) -> String {
    let mut out = token.replace("$(CURDIR)", root);
    if let Some(t) = theos {
        out = out.replace("$(THEOS)", t);
    }
    out
}

fn resolve_rel_path(root: &Path, value: &str) -> PathBuf {
    let p = PathBuf::from(value);
    if p.is_absolute() { p } else { root.join(p) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_fake_sdk(root: &Path, name: &str) -> PathBuf {
        let sdk = root.join(name);
        let uikit = sdk.join("System/Library/Frameworks/UIKit.framework/Headers");
        fs::create_dir_all(&uikit).expect("create fake sdk");
        fs::write(uikit.join("UIKit.h"), "// stub\n").expect("write UIKit.h");
        sdk
    }

    #[test]
    fn parses_theos_makefile_hints_with_continuations() {
        let root = Path::new("/work/KyoSC");
        let makefile = "\
TARGET := iphone:clang:16.5:16.0
ARCHS := arm64 arm64e
THEOS ?= $(CURDIR)/.theos
KyoSC_CFLAGS := \\
    -fobjc-arc \\
    -DDEBUG=1 \\
    -std=gnu11 \\
    -ISources \\
    -ISources/Core
";
        let hints = parse_makefile_hints(makefile, root, None);
        assert_eq!(hints.min_ios_version.as_deref(), Some("16.0"));
        assert_eq!(hints.target_arch.as_deref(), Some("arm64"));
        assert_eq!(hints.theos_dir, Some(PathBuf::from("/work/KyoSC/.theos")));
        assert!(hints.enable_objc_arc);
        assert!(hints.extra_flags.contains(&"-DDEBUG=1".to_owned()));
        assert!(hints.extra_flags.contains(&"-std=gnu11".to_owned()));
        assert!(hints.include_dirs.contains(&PathBuf::from("/work/KyoSC/Sources/Core")));
    }

    #[test]
    fn synthesizes_compile_db_into_cache_without_touching_workspace() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ws = tmp.path().join("KyoDemo");
        let src_dir = ws.join("Sources/Core");
        fs::create_dir_all(&src_dir).expect("create src");
        fs::write(src_dir.join("Demo.h"), "#import <UIKit/UIKit.h>\n").expect("write header");
        fs::write(src_dir.join("Demo.m"), "#import \"Demo.h\"\n").expect("write m");
        fs::write(
            ws.join("Makefile"),
            "TARGET := iphone:clang:16.5:16.0\nARCHS := arm64\nDemo_CFLAGS := -fobjc-arc -ISources/Core\n",
        )
        .expect("write Makefile");

        let sdk_parent = tmp.path().join("sdks");
        let sdk = create_fake_sdk(&sdk_parent, "iPhoneOS16.5.sdk");
        let cache_root = tmp.path().join("cache");

        let res = prepare_compile_db_into(
            &HostPath(ws.clone()),
            None,
            &cache_root,
            Some(std::slice::from_ref(&sdk)),
        )
        .expect("synthesized compile db");

        let CompileDbResolution::Synthesized {
            dir,
            sdk_path,
            target,
            entry_count,
        } = res
        else {
            panic!("expected Synthesized resolution, got {res:?}");
        };
        assert_eq!(sdk_path, HostPath(sdk));
        assert_eq!(target, "arm64-apple-ios16.0");
        assert_eq!(entry_count, 2);
        assert!(!ws.join("compile_commands.json").exists());

        let db_text = fs::read_to_string(dir.as_path().join("compile_commands.json")).expect("read db");
        assert!(db_text.contains("objective-c-header"), "{db_text}");
        assert!(db_text.contains("-fobjc-arc"), "{db_text}");
        assert!(db_text.contains("-isysroot"), "{db_text}");
    }

    #[test]
    fn respects_existing_workspace_clangd_and_compile_commands() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ws = tmp.path().join("proj");
        fs::create_dir_all(&ws).expect("create ws");
        fs::write(ws.join(".clangd"), "CompileFlags:\n  Add: [-Wall]\n").expect("write .clangd");
        assert_eq!(
            find_existing_compile_db(&ws),
            Some(CompileDbResolution::UserClangdConfig)
        );

        fs::remove_file(ws.join(".clangd")).expect("remove .clangd");
        let build_dir = ws.join(".build");
        fs::create_dir_all(&build_dir).expect("create .build");
        fs::write(build_dir.join("compile_commands.json"), "[]").expect("write db");
        assert_eq!(
            find_existing_compile_db(&ws),
            Some(CompileDbResolution::Existing {
                dir: HostPath(build_dir),
            })
        );
    }

    #[test]
    fn picks_highest_ios_sdk_version() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let _old = create_fake_sdk(tmp.path(), "iPhoneOS15.6.sdk");
        let new = create_fake_sdk(tmp.path(), "iPhoneOS17.2.sdk");
        let _fallback = create_fake_sdk(tmp.path(), "iPhoneOS.sdk");
        assert_eq!(pick_best_sdk_in_dir(tmp.path()), Some(new));
    }
}
