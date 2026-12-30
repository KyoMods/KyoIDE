use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use tokio::process::Command;

use crate::error::{KyoError, KyoResult};
use crate::types::HostPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitFileStatus {
    Modified,
    Added,
    Deleted,
    Untracked,
    Renamed,
    Conflict,
}

impl GitFileStatus {
    #[must_use]
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Untracked => "?",
            Self::Renamed => "R",
            Self::Conflict => "U",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineDiffKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, Default)]
pub struct GitRepoStatus {
    pub branch: Option<String>,
    pub files: HashMap<HostPath, GitFileStatus>,
}

async fn run_git(root: &Path, args: &[&str]) -> KyoResult<(i32, String, String)> {
    let mut cmd = Command::new("git");
    cmd.current_dir(root).args(args);
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().await.map_err(|e| KyoError::Platform {
        code: "GIT_SPAWN_FAILED",
        message: format!("git {}: {e}", args.join(" ")),
    })?;
    Ok((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

/// Parses `git status --porcelain=v1` output into a map of absolute paths to status.
pub fn parse_porcelain_status(root: &Path, output: &str) -> HashMap<HostPath, GitFileStatus> {
    let mut map = HashMap::new();
    for line in output.lines() {
        if line.len() < 4 {
            continue;
        }
        let code = &line[..2];
        let rest = line[3..].trim();
        let rel = rest
            .split_once(" -> ")
            .map(|(_, dst)| dst)
            .unwrap_or(rest)
            .trim_matches('"');
        let status = if code == "??" {
            GitFileStatus::Untracked
        } else if code.contains('U') || code == "AA" || code == "DD" {
            GitFileStatus::Conflict
        } else if code.contains('R') {
            GitFileStatus::Renamed
        } else if code.contains('D') {
            GitFileStatus::Deleted
        } else if code.contains('A') {
            GitFileStatus::Added
        } else {
            GitFileStatus::Modified
        };
        map.insert(HostPath(root.join(rel)), status);
    }
    map
}

/// Parses `git diff --unified=0` hunk headers (`@@ -old_s[,old_c] +new_s[,new_c] @@`)
/// into 0-based line indices for editor gutter markers.
pub fn parse_unified_zero_diff(diff: &str) -> BTreeMap<u32, LineDiffKind> {
    let mut markers = BTreeMap::new();
    for line in diff.lines() {
        let Some(rest) = line.strip_prefix("@@ ") else {
            continue;
        };
        let Some((hunk, _)) = rest.split_once(" @@") else {
            continue;
        };
        let mut parts = hunk.split_whitespace();
        let Some(old_part) = parts.next().and_then(|s| s.strip_prefix('-')) else {
            continue;
        };
        let Some(new_part) = parts.next().and_then(|s| s.strip_prefix('+')) else {
            continue;
        };
        let parse_span = |s: &str| -> Option<(u32, u32)> {
            if let Some((a, b)) = s.split_once(',') {
                Some((a.parse().ok()?, b.parse().ok()?))
            } else {
                Some((s.parse().ok()?, 1))
            }
        };
        let (Some((_, old_count)), Some((new_start, new_count))) =
            (parse_span(old_part), parse_span(new_part))
        else {
            continue;
        };
        if new_count == 0 {
            let line0 = new_start.saturating_sub(1);
            markers.insert(line0, LineDiffKind::Deleted);
        } else {
            let kind = if old_count == 0 {
                LineDiffKind::Added
            } else {
                LineDiffKind::Modified
            };
            let start0 = new_start.saturating_sub(1);
            for l in start0..(start0 + new_count) {
                markers.insert(l, kind);
            }
        }
    }
    markers
}

pub async fn fetch_repo_status(root: &Path) -> GitRepoStatus {
    let Ok((rc, branch_out, _)) = run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"]).await else {
        return GitRepoStatus::default();
    };
    if rc != 0 {
        return GitRepoStatus::default();
    }
    let branch = branch_out.trim();
    let branch = (!branch.is_empty()).then(|| branch.to_owned());
    let files = match run_git(root, &["status", "--porcelain=v1", "-uall"]).await {
        Ok((0, out, _)) => parse_porcelain_status(root, &out),
        _ => HashMap::new(),
    };
    GitRepoStatus { branch, files }
}

pub async fn fetch_file_line_diff(root: &Path, file_path: &Path) -> BTreeMap<u32, LineDiffKind> {
    let Ok(rel) = file_path.strip_prefix(root) else {
        return BTreeMap::new();
    };
    let rel_str = rel.to_string_lossy();
    match run_git(root, &["diff", "--unified=0", "--no-color", "--", &rel_str]).await {
        Ok((0, out, _)) => parse_unified_zero_diff(&out),
        _ => BTreeMap::new(),
    }
}

pub async fn fetch_file_diff(root: &Path, file_path: &Path) -> KyoResult<String> {
    let rel = file_path.strip_prefix(root).unwrap_or(file_path);
    let rel_str = rel.to_string_lossy();
    let (rc, out, err) = run_git(root, &["diff", "--no-color", "--", &rel_str]).await?;
    if rc == 0 {
        if out.trim().is_empty() {
            Ok("(no unstaged diff — untracked or staged file)".to_owned())
        } else {
            Ok(out)
        }
    } else {
        Err(KyoError::Platform {
            code: "GIT_DIFF_FAILED",
            message: err.trim().to_owned(),
        })
    }
}

pub async fn stage_all_and_commit(root: &Path, message: &str) -> KyoResult<String> {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err(KyoError::Platform {
            code: "GIT_EMPTY_MSG",
            message: "Commit message cannot be empty.".to_owned(),
        });
    }
    let (add_rc, _, add_err) = run_git(root, &["add", "-A"]).await?;
    if add_rc != 0 {
        return Err(KyoError::Platform {
            code: "GIT_ADD_FAILED",
            message: add_err.trim().to_owned(),
        });
    }
    let (rc, out, err) = run_git(root, &["commit", "-m", trimmed]).await?;
    if rc != 0 {
        return Err(KyoError::Platform {
            code: "GIT_COMMIT_FAILED",
            message: if err.trim().is_empty() {
                out.trim().to_owned()
            } else {
                err.trim().to_owned()
            },
        });
    }
    Ok(out.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_and_unified_zero_diff() {
        let root = Path::new("/repo");
        let status = parse_porcelain_status(root, " M src/main.rs\n?? new.swift\nD  old.m\n");
        assert_eq!(status.get(&HostPath(root.join("src/main.rs"))), Some(&GitFileStatus::Modified));
        assert_eq!(status.get(&HostPath(root.join("new.swift"))), Some(&GitFileStatus::Untracked));
        assert_eq!(status.get(&HostPath(root.join("old.m"))), Some(&GitFileStatus::Deleted));

        let diff = "@@ -3,0 +4,2 @@\n+a\n+b\n@@ -10 +12 @@\n-old\n+new\n@@ -20,2 +22,0 @@\n";
        let markers = parse_unified_zero_diff(diff);
        assert_eq!(markers.get(&3), Some(&LineDiffKind::Added));
        assert_eq!(markers.get(&4), Some(&LineDiffKind::Added));
        assert_eq!(markers.get(&11), Some(&LineDiffKind::Modified));
        assert_eq!(markers.get(&21), Some(&LineDiffKind::Deleted));
    }
}
