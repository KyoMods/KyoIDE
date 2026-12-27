use std::collections::HashSet;
use std::fs;
use std::path::Path;

use crate::types::HostPath;

#[derive(Debug, Clone)]
pub struct FileTreeRow {
    pub path: HostPath,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
}

/// Virtualizable flat index of a project directory tree.
/// Only expanded directories are traversed, keeping refreshes fast even on large repos.
pub struct FileTreeIndex {
    root: HostPath,
    expanded: HashSet<HostPath>,
    rows: Vec<FileTreeRow>,
}

const SKIP_DIRS: &[&str] = &[".git", ".build", ".theos", "target", "node_modules", "DerivedData"];

impl FileTreeIndex {
    pub fn new(root: HostPath) -> Self {
        let mut expanded = HashSet::new();
        expanded.insert(root.clone());
        let mut index = Self {
            root,
            expanded,
            rows: Vec::new(),
        };
        index.rebuild();
        index
    }

    pub fn root(&self) -> &HostPath {
        &self.root
    }

    pub fn rows(&self) -> &[FileTreeRow] {
        &self.rows
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn get(&self, idx: usize) -> Option<&FileTreeRow> {
        self.rows.get(idx)
    }

    pub fn toggle_dir(&mut self, path: &HostPath) -> bool {
        if self.expanded.contains(path) {
            self.expanded.remove(path);
        } else {
            self.expanded.insert(path.clone());
        }
        self.rebuild();
        self.expanded.contains(path)
    }

    pub fn rebuild(&mut self) {
        self.rows.clear();
        let root = self.root.clone();
        self.visit_dir(root.as_path(), 0);
    }

    fn visit_dir(&mut self, dir: &Path, depth: usize) {
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<(String, HostPath, bool)> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.is_empty() || SKIP_DIRS.contains(&name.as_str()) {
                    return None;
                }
                let path = HostPath(e.path());
                let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
                Some((name, path, is_dir))
            })
            .collect();

        entries.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));

        for (name, path, is_dir) in entries {
            let expanded = is_dir && self.expanded.contains(&path);
            self.rows.push(FileTreeRow {
                path: path.clone(),
                name,
                depth,
                is_dir,
                expanded,
            });
            if expanded && depth < 16 {
                self.visit_dir(path.as_path(), depth + 1);
            }
        }
    }

    /// Collects all files under `root` (respecting `.gitignore` via `ignore::WalkBuilder`)
    /// for quick-open in the Command Palette (`Ctrl+P`).
    pub fn collect_all_files(&self, limit: usize) -> Vec<HostPath> {
        let mut files = Vec::new();
        let walker = ignore::WalkBuilder::new(self.root.as_path())
            .hidden(false)
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                !SKIP_DIRS.contains(&name.as_ref())
            })
            .build();
        for entry in walker.flatten() {
            if entry.file_type().is_some_and(|t| t.is_file()) {
                files.push(HostPath(entry.into_path()));
                if files.len() >= limit {
                    break;
                }
            }
        }
        files.sort();
        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_toggles_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("Sources");
        fs::create_dir_all(&sub).expect("mkdir");
        fs::write(dir.path().join("Package.swift"), "// pkg").expect("write");
        fs::write(sub.join("App.swift"), "// app").expect("write");

        let mut tree = FileTreeIndex::new(HostPath(dir.path().to_path_buf()));
        assert_eq!(tree.len(), 2);
        assert!(tree.get(0).expect("row 0").is_dir);
        assert_eq!(tree.get(0).expect("row 0").name, "Sources");

        tree.toggle_dir(&HostPath(sub.clone()));
        assert_eq!(tree.len(), 3);
        assert_eq!(tree.get(1).expect("row 1").name, "App.swift");
        assert_eq!(tree.get(1).expect("row 1").depth, 1);

        tree.toggle_dir(&HostPath(sub));
        assert_eq!(tree.len(), 2);
    }
}
