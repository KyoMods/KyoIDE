use std::fs;
use std::path::Path;

use tokio_util::sync::CancellationToken;

use crate::types::HostPath;

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_HITS: usize = 500;
const SKIP_DIRS: &[&str] = &[".git", ".build", ".theos", "target", "node_modules", "DerivedData"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub path: HostPath,
    pub line: u32,
    pub column: u32,
    pub preview: String,
}

/// Performs a bounded case-insensitive substring search across files under `root`,
/// respecting `.gitignore` via `ignore::WalkBuilder`.
pub fn search_in_project(root: &Path, query: &str, cancel: &CancellationToken) -> Vec<SearchHit> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !SKIP_DIRS.contains(&name.as_ref()) && !name.starts_with("bazel-")
        })
        .build();

    for entry in walker.flatten() {
        if cancel.is_cancelled() || hits.len() >= MAX_HITS {
            break;
        }
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        if entry.metadata().is_ok_and(|m| m.len() > MAX_FILE_BYTES) {
            continue;
        }
        let Ok(bytes) = fs::read(path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        for (line_idx, line) in text.lines().enumerate() {
            if hits.len() >= MAX_HITS {
                break;
            }
            let lower = line.to_lowercase();
            if let Some(pos) = lower.find(&needle) {
                let preview = line.trim();
                let clipped = if preview.chars().count() > 140 {
                    preview.chars().take(140).collect()
                } else {
                    preview.to_owned()
                };
                hits.push(SearchHit {
                    path: HostPath(path.to_path_buf()),
                    line: (line_idx as u32) + 1,
                    column: (pos as u32) + 1,
                    preview: clipped,
                });
            }
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_case_insensitive_hits_and_skips_binary() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("App.swift"), "import SwiftUI\nlet greeting = \"Hello KyoIDE\"\n")
            .expect("write");
        fs::write(dir.path().join("blob.bin"), b"abc\0kyoide").expect("write bin");

        let hits = search_in_project(dir.path(), "kyoide", &CancellationToken::new());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 2);
        assert!(hits[0].preview.contains("Hello KyoIDE"));
    }
}
