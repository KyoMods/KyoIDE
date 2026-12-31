use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::runtime::coalescer::UiEvent;
use crate::types::{HostPath, LogEntry, LogLevel, LogStreamKind};

const TAIL_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// On initial attach to a large existing build log, seek back at most this many bytes.
const INITIAL_TAIL_WINDOW_BYTES: u64 = 512 * 1024;
const MAX_TAIL_BATCH: usize = 512;

/// Returns the shared latest build log path (`<data_local>/kyoide/logs/build-latest.log`).
#[must_use]
pub fn global_build_log_path() -> Option<HostPath> {
    directories::ProjectDirs::from("com", "kyoide", "KyoIDE")
        .map(|dirs| HostPath(dirs.data_local_dir().join("logs").join("build-latest.log")))
}

/// Returns the per-project build log path (`<project>/.kyoide/build.log`).
#[must_use]
pub fn project_build_log_path(project_root: &HostPath) -> HostPath {
    project_root.join(".kyoide").join("build.log")
}

/// Parsed Bazel-style action progress (`[5,176 / 7,707] Compiling ...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildProgress {
    pub current: u64,
    pub total: u64,
    pub detail: String,
}

impl BuildProgress {
    #[must_use]
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        (self.current as f32 / self.total as f32).clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn percent(&self) -> u32 {
        (self.fraction() * 100.0).round() as u32
    }

    #[must_use]
    pub fn short_status(&self) -> String {
        format!("{} / {} · {}%", self.current, self.total, self.percent())
    }
}

/// Extracts Bazel action progress from a single log line if present.
#[must_use]
pub fn parse_build_progress(line: &str) -> Option<BuildProgress> {
    let trimmed = line.trim_start();
    let rest = trimmed.strip_prefix('[')?;
    let end = rest.find(']')?;
    let counts = &rest[..end];
    let (lhs, rhs) = counts.split_once('/')?;
    let parse_u64 = |s: &str| s.trim().replace(',', "").parse::<u64>().ok();
    let current = parse_u64(lhs)?;
    let total = parse_u64(rhs)?;
    if total == 0 || current > total {
        return None;
    }
    let after = rest[end + 1..].trim();
    let detail = after
        .split(';')
        .next()
        .unwrap_or(after)
        .trim()
        .to_owned();
    Some(BuildProgress {
        current,
        total,
        detail,
    })
}

/// Formats a [`LogEntry`] as written to `build.log` / `build-latest.log`.
#[must_use]
pub fn format_build_log_entry(entry: &LogEntry) -> String {
    let proc_name = entry.process.as_deref().unwrap_or("-");
    format!("{}  {proc_name:<10}  {}", entry.level.short_label(), entry.message)
}

/// Parses a single line from `build.log` / `build-latest.log` into a [`LogEntry`].
#[must_use]
pub fn parse_build_log_line(seq: u64, line: &str) -> LogEntry {
    let now = chrono::Utc::now().timestamp_millis();
    if let Some(phase) = line
        .strip_prefix("=== PHASE: ")
        .and_then(|s| s.strip_suffix(" ==="))
    {
        return LogEntry {
            seq,
            timestamp_ms: now,
            stream: LogStreamKind::System,
            level: LogLevel::Info,
            process: Some("phase".to_owned()),
            message: phase.to_owned(),
        };
    }
    if let Some(rest) = line.strip_prefix("[DIAG ")
        && let Some((sev, msg)) = rest.split_once("] ")
    {
        let level = match sev {
            "Error" => LogLevel::Error,
            "Warning" => LogLevel::Warn,
            _ => LogLevel::Info,
        };
        return LogEntry {
            seq,
            timestamp_ms: now,
            stream: LogStreamKind::BuildStderr,
            level,
            process: Some("diag".to_owned()),
            message: msg.to_owned(),
        };
    }

    let parsed_prefix = line.get(..5).and_then(|p| {
        let lvl = match p.get(..3)? {
            "TRC" => LogLevel::Trace,
            "DBG" => LogLevel::Debug,
            "INF" => LogLevel::Info,
            "WRN" => LogLevel::Warn,
            "ERR" => LogLevel::Error,
            "FLT" => LogLevel::Fault,
            _ => return None,
        };
        if p.get(3..5) != Some("  ") {
            return None;
        }
        let rest = &line[5..];
        let (proc_raw, msg) = if rest.is_char_boundary(10)
            && rest.get(10..12) == Some("  ")
        {
            (&rest[..10], &rest[12..])
        } else {
            let (p, m) = rest.split_once("  ")?;
            (p, m.trim_start_matches(' '))
        };
        let proc_name = proc_raw.trim();
        Some((lvl, proc_name, msg))
    });

    if let Some((level, proc_name, msg)) = parsed_prefix {
        return LogEntry {
            seq,
            timestamp_ms: now,
            stream: if level >= LogLevel::Warn {
                LogStreamKind::BuildStderr
            } else {
                LogStreamKind::BuildStdout
            },
            level,
            process: (!proc_name.is_empty() && proc_name != "-").then(|| proc_name.to_owned()),
            message: msg.to_owned(),
        };
    }

    LogEntry {
        seq,
        timestamp_ms: now,
        stream: LogStreamKind::BuildStdout,
        level: LogLevel::Info,
        process: Some("build-log".to_owned()),
        message: line.to_owned(),
    }
}

/// Writes build log lines simultaneously to one or more log files (truncated on start).
pub struct BuildLogWriter {
    files: Vec<BufWriter<File>>,
}

impl BuildLogWriter {
    #[must_use]
    pub fn open_truncated(paths: &[HostPath]) -> Self {
        let mut files = Vec::with_capacity(paths.len());
        for path in paths {
            if let Some(parent) = path.as_path().parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(file) = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(path.as_path())
            {
                files.push(BufWriter::new(file));
            }
        }
        Self { files }
    }

    pub fn write_line(&mut self, line: &str) {
        self.write_line_buffered(line);
        self.flush();
    }

    pub fn write_line_buffered(&mut self, line: &str) {
        for writer in &mut self.files {
            let _ = writeln!(writer, "{line}");
        }
    }

    pub fn flush(&mut self) {
        for writer in &mut self.files {
            let _ = writer.flush();
        }
    }
}

/// Reads newly appended complete UTF-8 lines from `path`, starting at `*offset`.
/// Detects file truncation (`len < *offset`) and reports it via the returned bool.
fn read_new_lines(
    path: &Path,
    offset: &mut u64,
    initial: bool,
) -> std::io::Result<(Vec<String>, bool)> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut truncated = false;

    if initial {
        if len > INITIAL_TAIL_WINDOW_BYTES {
            let start = len - INITIAL_TAIL_WINDOW_BYTES;
            file.seek(SeekFrom::Start(start))?;
            let mut probe = Vec::new();
            file.read_to_end(&mut probe)?;
            if let Some(nl) = probe.iter().position(|&b| b == b'\n') {
                *offset = start + nl as u64 + 1;
                let slice = &probe[nl + 1..];
                return Ok((split_complete_lines(slice, offset), false));
            }
            *offset = len;
            return Ok((Vec::new(), false));
        }
        *offset = 0;
    } else if len < *offset {
        *offset = 0;
        truncated = true;
    }

    if len == *offset {
        return Ok((Vec::new(), truncated));
    }

    file.seek(SeekFrom::Start(*offset))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    let lines = split_complete_lines(&buf, offset);
    Ok((lines, truncated))
}

fn split_complete_lines(buf: &[u8], offset: &mut u64) -> Vec<String> {
    let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') else {
        return Vec::new();
    };
    let complete = &buf[..=last_nl];
    *offset += complete.len() as u64;
    let text = String::from_utf8_lossy(complete);
    text.lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
        .collect()
}

/// Polls `path` on `GlobalTokio` and streams newly appended lines into `ui_tx`.
pub async fn run_build_log_tailer(
    path: HostPath,
    ui_tx: flume::Sender<UiEvent>,
    cancel: CancellationToken,
) {
    let mut offset: u64 = 0;
    let mut initial = true;
    let mut seq: u64 = 1;
    let mut waiting_notified = false;

    loop {
        let p = path.0.clone();
        let cur_offset = offset;
        let is_initial = initial;
        let res = tokio::task::spawn_blocking(move || {
            let mut off = cur_offset;
            let r = read_new_lines(&p, &mut off, is_initial);
            (off, r)
        })
        .await;

        match res {
            Ok((next_offset, Ok((lines, truncated)))) => {
                offset = next_offset;
                initial = false;
                waiting_notified = false;

                let mut entries = Vec::with_capacity(lines.len() + usize::from(truncated));
                if truncated {
                    entries.push(LogEntry {
                        seq,
                        timestamp_ms: chrono::Utc::now().timestamp_millis(),
                        stream: LogStreamKind::System,
                        level: LogLevel::Info,
                        process: Some("watch".to_owned()),
                        message: format!("Build log restarted: {}", path.to_lossy_string()),
                    });
                    seq += 1;
                }
                for line in lines {
                    entries.push(parse_build_log_line(seq, &line));
                    seq += 1;
                    if entries.len() >= MAX_TAIL_BATCH {
                        let batch = std::mem::take(&mut entries);
                        if ui_tx
                            .send_async(UiEvent::BuildLogBatch {
                                entries: batch,
                                dropped: 0,
                            })
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                if !entries.is_empty()
                    && ui_tx
                        .send_async(UiEvent::BuildLogBatch {
                            entries,
                            dropped: 0,
                        })
                        .await
                        .is_err()
                {
                    return;
                }
            }
            Ok((_, Err(err))) if err.kind() == std::io::ErrorKind::NotFound => {
                if !waiting_notified {
                    waiting_notified = true;
                    let entry = LogEntry {
                        seq,
                        timestamp_ms: chrono::Utc::now().timestamp_millis(),
                        stream: LogStreamKind::System,
                        level: LogLevel::Info,
                        process: Some("watch".to_owned()),
                        message: format!("Waiting for build log: {}", path.to_lossy_string()),
                    };
                    seq += 1;
                    if ui_tx
                        .send_async(UiEvent::BuildLogBatch {
                            entries: vec![entry],
                            dropped: 0,
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
            Ok((_, Err(_))) | Err(_) => {}
        }

        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(TAIL_POLL_INTERVAL) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bazel_progress_with_commas() {
        let line = "[5,176 / 7,707] Compiling Swift module //submodules/Display:Display; 65s disk-cache, worker ...";
        let p = parse_build_progress(line).expect("should parse progress");
        assert_eq!(p.current, 5176);
        assert_eq!(p.total, 7707);
        assert_eq!(p.percent(), 67);
        assert_eq!(p.detail, "Compiling Swift module //submodules/Display:Display");
        assert!(parse_build_progress("[0 / 0] empty").is_none());
        assert!(parse_build_progress("plain text").is_none());
    }

    #[test]
    fn parses_formatted_build_log_lines() {
        let phase = parse_build_log_line(1, "=== PHASE: Building (Bazel) ===");
        assert_eq!(phase.stream, LogStreamKind::System);
        assert_eq!(phase.process.as_deref(), Some("phase"));
        assert_eq!(phase.message, "Building (Bazel)");

        let wrn = parse_build_log_line(2, "WRN  anathema    [12 / 100] Compiling foo.swift; 1s");
        assert_eq!(wrn.level, LogLevel::Warn);
        assert_eq!(wrn.process.as_deref(), Some("anathema"));
        assert_eq!(wrn.message, "[12 / 100] Compiling foo.swift; 1s");

        let diag = parse_build_log_line(3, "[DIAG Error] foo.swift:1:2: error: oops");
        assert_eq!(diag.level, LogLevel::Error);
        assert_eq!(diag.process.as_deref(), Some("diag"));
    }

    #[test]
    fn tailer_reads_complete_lines_and_handles_truncation() {
        let dir = std::env::temp_dir().join(format!("kyoide-tail-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("build.log");
        fs::write(&file, "INF  bazel       first\npartial").expect("write initial");

        let mut offset = 0u64;
        let (lines, trunc) = read_new_lines(&file, &mut offset, true).expect("first read");
        assert!(!trunc);
        assert_eq!(lines, vec!["INF  bazel       first"]);

        let mut f = OpenOptions::new().append(true).open(&file).expect("open append");
        writeln!(f, " line").expect("append");
        drop(f);
        let (lines, trunc) = read_new_lines(&file, &mut offset, false).expect("second read");
        assert!(!trunc);
        assert_eq!(lines, vec!["partial line"]);

        fs::write(&file, "=== PHASE: Checking env... ===\n").expect("truncate");
        let (lines, trunc) = read_new_lines(&file, &mut offset, false).expect("truncated read");
        assert!(trunc);
        assert_eq!(lines, vec!["=== PHASE: Checking env... ==="]);

        let _ = fs::remove_dir_all(&dir);
    }
}
