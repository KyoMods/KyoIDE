use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::types::{HostPath, LogEntry};
use crate::vm::ssh_client::SshBuildClient;

pub const XCODE_LICENSE_DONE_MARKER: &str = "__KYO_XCODE_OK__";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XcodeLicenseStatus {
    Accepted,
    Pending,
    NotInstalled,
    Unknown,
}

#[derive(Debug, Clone)]
pub enum SshTermEvent {
    Connecting { endpoint: String },
    Connected { endpoint: String },
    Bytes { data: Vec<u8>, license_completed: bool },
    Disconnected { reason: String },
}

#[derive(Debug, Clone)]
pub enum SshTermInput {
    Raw(Zeroizing<Vec<u8>>),
    Disconnect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TermColor {
    #[default]
    Default,
    Ansi(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermCell {
    pub ch: char,
    pub fg: TermColor,
    pub bold: bool,
    pub dim: bool,
}

impl Default for TermCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: TermColor::Default,
            bold: false,
            dim: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermSpan {
    pub text: String,
    pub fg: TermColor,
    pub bold: bool,
    pub dim: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VtState {
    Ground,
    Esc,
    Csi,
    Osc,
    OscEsc,
}

/// Minimal VT100/xterm screen buffer with bounded scrollback, proper `\r` / `CSI K`
/// handling (eliminating zsh `PROMPT_SP` artifacts), basic cursor motion, and SGR colors.
pub struct TermScreen {
    pub cols: usize,
    pub rows: usize,
    scrollback: VecDeque<Vec<TermCell>>,
    max_scrollback: usize,
    grid: Vec<Vec<TermCell>>,
    pub cur_row: usize,
    pub cur_col: usize,
    cur_fg: TermColor,
    cur_bold: bool,
    cur_dim: bool,
    state: VtState,
    csi_buf: Vec<u8>,
}

impl TermScreen {
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(20);
        let rows = rows.max(4);
        Self {
            cols,
            rows,
            scrollback: VecDeque::new(),
            max_scrollback: 2000,
            grid: vec![Vec::new(); rows],
            cur_row: 0,
            cur_col: 0,
            cur_fg: TermColor::Default,
            cur_bold: false,
            cur_dim: false,
            state: VtState::Ground,
            csi_buf: Vec::new(),
        }
    }

    pub fn clear(&mut self) {
        self.scrollback.clear();
        for row in &mut self.grid {
            row.clear();
        }
        self.cur_row = 0;
        self.cur_col = 0;
        self.state = VtState::Ground;
        self.csi_buf.clear();
    }

    pub fn feed_bytes(&mut self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        for ch in text.chars() {
            match self.state {
                VtState::Ground => self.handle_ground(ch),
                VtState::Esc => match ch {
                    '[' => {
                        self.csi_buf.clear();
                        self.state = VtState::Csi;
                    }
                    ']' => {
                        self.state = VtState::Osc;
                    }
                    _ => {
                        self.state = VtState::Ground;
                    }
                },
                VtState::Csi => {
                    let b = ch as u32;
                    if (0x40..=0x7e).contains(&b) {
                        let params = String::from_utf8_lossy(&self.csi_buf).into_owned();
                        self.handle_csi(&params, ch);
                        self.csi_buf.clear();
                        self.state = VtState::Ground;
                    } else if self.csi_buf.len() < 64 && ch.is_ascii() {
                        self.csi_buf.push(ch as u8);
                    }
                }
                VtState::Osc => {
                    if ch == '\x07' {
                        self.state = VtState::Ground;
                    } else if ch == '\x1b' {
                        self.state = VtState::OscEsc;
                    }
                }
                VtState::OscEsc => {
                    if ch == '\\' {
                        self.state = VtState::Ground;
                    } else if ch != '\x1b' {
                        self.state = VtState::Osc;
                    }
                }
            }
        }
    }

    fn handle_ground(&mut self, ch: char) {
        match ch {
            '\x1b' => self.state = VtState::Esc,
            '\r' => self.cur_col = 0,
            '\n' | '\x0b' | '\x0c' => self.line_feed(),
            '\x08' => self.cur_col = self.cur_col.saturating_sub(1),
            '\t' => {
                let next = ((self.cur_col / 8) + 1) * 8;
                self.cur_col = next.min(self.cols.saturating_sub(1));
            }
            '\x07' => {}
            c if !c.is_control() => {
                if self.cur_col >= self.cols {
                    self.cur_col = 0;
                    self.line_feed();
                }
                let cell = TermCell {
                    ch: c,
                    fg: self.cur_fg,
                    bold: self.cur_bold,
                    dim: self.cur_dim,
                };
                let row = &mut self.grid[self.cur_row];
                if self.cur_col >= row.len() {
                    row.resize(self.cur_col + 1, TermCell::default());
                }
                row[self.cur_col] = cell;
                self.cur_col += 1;
            }
            _ => {}
        }
    }

    fn line_feed(&mut self) {
        if self.cur_row + 1 < self.rows {
            self.cur_row += 1;
        } else {
            let evicted = self.grid.remove(0);
            self.scrollback.push_back(evicted);
            if self.scrollback.len() > self.max_scrollback {
                self.scrollback.pop_front();
            }
            self.grid.push(Vec::new());
        }
    }

    fn handle_csi(&mut self, raw_params: &str, final_ch: char) {
        if raw_params.starts_with('?') {
            return;
        }
        let nums: Vec<usize> = if raw_params.is_empty() {
            Vec::new()
        } else {
            raw_params
                .split(';')
                .map(|p| p.parse::<usize>().unwrap_or(0))
                .collect()
        };
        let p0 = nums.first().copied().unwrap_or(0);
        let p0_1 = if p0 == 0 { 1 } else { p0 };
        let p1_1 = nums.get(1).copied().filter(|&v| v > 0).unwrap_or(1);

        match final_ch {
            'A' => self.cur_row = self.cur_row.saturating_sub(p0_1),
            'B' => self.cur_row = (self.cur_row + p0_1).min(self.rows - 1),
            'C' => self.cur_col = (self.cur_col + p0_1).min(self.cols - 1),
            'D' => self.cur_col = self.cur_col.saturating_sub(p0_1),
            'G' => self.cur_col = p0_1.saturating_sub(1).min(self.cols - 1),
            'H' | 'f' => {
                self.cur_row = p0_1.saturating_sub(1).min(self.rows - 1);
                self.cur_col = p1_1.saturating_sub(1).min(self.cols - 1);
            }
            'K' => {
                let row = &mut self.grid[self.cur_row];
                match p0 {
                    0 => {
                        if self.cur_col < row.len() {
                            row.truncate(self.cur_col);
                        }
                    }
                    1 => {
                        let end = (self.cur_col + 1).min(row.len());
                        for c in &mut row[..end] {
                            *c = TermCell::default();
                        }
                    }
                    2 => row.clear(),
                    _ => {}
                }
            }
            'J' => match p0 {
                0 => {
                    if self.cur_col < self.grid[self.cur_row].len() {
                        self.grid[self.cur_row].truncate(self.cur_col);
                    }
                    for r in (self.cur_row + 1)..self.rows {
                        self.grid[r].clear();
                    }
                }
                1 => {
                    for r in 0..self.cur_row {
                        self.grid[r].clear();
                    }
                    let end = (self.cur_col + 1).min(self.grid[self.cur_row].len());
                    for c in &mut self.grid[self.cur_row][..end] {
                        *c = TermCell::default();
                    }
                }
                2 | 3 => {
                    if p0 == 3 {
                        self.scrollback.clear();
                    }
                    for row in &mut self.grid {
                        row.clear();
                    }
                    self.cur_row = 0;
                    self.cur_col = 0;
                }
                _ => {}
            },
            'P' => {
                let row = &mut self.grid[self.cur_row];
                if self.cur_col < row.len() {
                    let count = p0_1.min(row.len() - self.cur_col);
                    row.drain(self.cur_col..self.cur_col + count);
                }
            }
            '@' => {
                let row = &mut self.grid[self.cur_row];
                if self.cur_col < row.len() {
                    for _ in 0..p0_1 {
                        if row.len() >= self.cols {
                            break;
                        }
                        row.insert(self.cur_col, TermCell::default());
                    }
                }
            }
            'm' => self.apply_sgr(&nums),
            _ => {}
        }
    }

    fn apply_sgr(&mut self, nums: &[usize]) {
        if nums.is_empty() {
            self.cur_fg = TermColor::Default;
            self.cur_bold = false;
            self.cur_dim = false;
            return;
        }
        let mut i = 0;
        while i < nums.len() {
            match nums[i] {
                0 => {
                    self.cur_fg = TermColor::Default;
                    self.cur_bold = false;
                    self.cur_dim = false;
                }
                1 => self.cur_bold = true,
                2 => self.cur_dim = true,
                22 => {
                    self.cur_bold = false;
                    self.cur_dim = false;
                }
                30..=37 => self.cur_fg = TermColor::Ansi((nums[i] - 30) as u8),
                39 => self.cur_fg = TermColor::Default,
                90..=97 => self.cur_fg = TermColor::Ansi((nums[i] - 90 + 8) as u8),
                38 => {
                    if nums.get(i + 1) == Some(&5)
                        && let Some(&n) = nums.get(i + 2)
                    {
                        self.cur_fg = if n < 16 {
                            TermColor::Ansi(n as u8)
                        } else {
                            TermColor::Default
                        };
                        i += 2;
                    } else if nums.get(i + 1) == Some(&2) {
                        i += 4;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    /// Returns `(lines, cursor_abs_row, cursor_col)` with trailing empty grid rows trimmed
    /// below the cursor so the terminal looks crisp and anchored just like JetBrains Terminal.
    pub fn snapshot(&self) -> (Vec<Vec<TermCell>>, usize, usize) {
        let mut last_non_empty = self.cur_row;
        for (i, row) in self.grid.iter().enumerate() {
            if !row.is_empty() && i > last_non_empty {
                last_non_empty = i;
            }
        }
        let mut out = Vec::with_capacity(self.scrollback.len() + last_non_empty + 1);
        for row in &self.scrollback {
            out.push(row.clone());
        }
        let sb_len = out.len();
        for row in self.grid.iter().take(last_non_empty + 1) {
            out.push(row.clone());
        }
        (out, sb_len + self.cur_row, self.cur_col)
    }

    pub fn cells_to_spans(cells: &[TermCell]) -> Vec<TermSpan> {
        let mut spans: Vec<TermSpan> = Vec::new();
        for cell in cells {
            if let Some(last) = spans.last_mut()
                && last.fg == cell.fg
                && last.bold == cell.bold
                && last.dim == cell.dim
            {
                last.text.push(cell.ch);
            } else {
                spans.push(TermSpan {
                    text: cell.ch.to_string(),
                    fg: cell.fg,
                    bold: cell.bold,
                    dim: cell.dim,
                });
            }
        }
        spans
    }
}

/// Checks whether Xcode is installed and whether its license agreement has been accepted.
pub async fn check_xcode_license_status(ssh: &SshBuildClient) -> XcodeLicenseStatus {
    let cmd = "if [ ! -d /Applications/Xcode.app ]; then echo __KYO_NO_XCODE__; else /Applications/Xcode.app/Contents/Developer/usr/bin/xcodebuild -license check 2>&1; fi";
    let (log_tx, log_rx) = flume::bounded::<LogEntry>(256);
    let cancel = CancellationToken::new();
    let env = std::collections::BTreeMap::new();
    let res = match tokio::time::timeout(
        Duration::from_secs(10),
        ssh.exec_streaming(cmd, None, &env, log_tx, cancel),
    )
    .await
    {
        Ok(Ok(out)) => out,
        _ => return XcodeLicenseStatus::Unknown,
    };

    let mut combined = res.stdout_tail;
    while let Ok(entry) = log_rx.try_recv() {
        combined.push('\n');
        combined.push_str(&entry.message);
    }
    if combined.contains("__KYO_NO_XCODE__") {
        return XcodeLicenseStatus::NotInstalled;
    }
    let lower = combined.to_ascii_lowercase();
    if lower.contains("have not agreed") || lower.contains("xcodebuild -license") {
        return XcodeLicenseStatus::Pending;
    }
    if res.exit_code == 0 {
        return XcodeLicenseStatus::Accepted;
    }
    XcodeLicenseStatus::Unknown
}

/// Runs a raw interactive `ssh -tt` PTY session against the guest macOS VM.
/// Streams unprocessed PTY bytes directly to `TermScreen` and forwards raw
/// keystrokes straight to stdin (native `sudo` no-echo password entry).
#[allow(clippy::too_many_arguments)]
pub async fn run_ssh_terminal_session(
    host: String,
    port: u16,
    user: String,
    key_path: HostPath,
    known_hosts_path: PathBuf,
    input_rx: flume::Receiver<SshTermInput>,
    event_tx: flume::Sender<SshTermEvent>,
    cancel: CancellationToken,
) {
    let endpoint = format!("{user}@{host}:{port}");
    let _ = event_tx
        .send_async(SshTermEvent::Connecting {
            endpoint: endpoint.clone(),
        })
        .await;

    let Ok(ssh_bin) = which::which("ssh") else {
        let _ = event_tx
            .send_async(SshTermEvent::Disconnected {
                reason: "System ssh binary not found in PATH.".to_owned(),
            })
            .await;
        return;
    };

    let openssh_kh = known_hosts_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("openssh_known_hosts");
    if let Some(parent) = openssh_kh.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }

    let mut cmd = Command::new(ssh_bin);
    cmd.args([
        "-tt",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=4",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-o",
        "IdentitiesOnly=yes",
        "-o",
    ])
    .arg(format!("UserKnownHostsFile={}", openssh_kh.to_string_lossy()))
    .arg("-i")
    .arg(key_path.as_path())
    .arg("-p")
    .arg(port.to_string())
    .arg(format!("{user}@{host}"))
    .env("TERM", "xterm-256color")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = event_tx
                .send_async(SshTermEvent::Disconnected {
                    reason: format!("Failed to spawn ssh: {e}"),
                })
                .await;
            return;
        }
    };

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill().await;
        let _ = event_tx
            .send_async(SshTermEvent::Disconnected {
                reason: "ssh stdin unavailable".to_owned(),
            })
            .await;
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        let _ = event_tx
            .send_async(SshTermEvent::Disconnected {
                reason: "ssh stdout unavailable".to_owned(),
            })
            .await;
        return;
    };
    let stderr_opt = child.stderr.take();

    let (chunk_tx, chunk_rx) = flume::bounded::<Vec<u8>>(128);
    let out_tx = chunk_tx.clone();
    let out_task = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut buf).await {
            if n == 0 {
                break;
            }
            if out_tx.send_async(buf[..n].to_vec()).await.is_err() {
                break;
            }
        }
    });
    let err_task = stderr_opt.map(|mut stderr| {
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if chunk_tx.send_async(buf[..n].to_vec()).await.is_err() {
                    break;
                }
            }
        })
    });

    let _ = event_tx
        .send_async(SshTermEvent::Connected {
            endpoint: endpoint.clone(),
        })
        .await;

    let mut marker_tail = String::new();
    let reason = loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                break "Disconnected".to_owned();
            }
            inp = input_rx.recv_async() => {
                match inp {
                    Ok(SshTermInput::Raw(mut bytes)) => {
                        let res = async {
                            stdin.write_all(&bytes).await?;
                            stdin.flush().await
                        }.await;
                        bytes.clear();
                        if let Err(e) = res {
                            break format!("SSH write failed: {e}");
                        }
                    }
                    Ok(SshTermInput::Disconnect) | Err(_) => {
                        let _ = child.kill().await;
                        break "Disconnected".to_owned();
                    }
                }
            }
            chunk = chunk_rx.recv_async() => {
                match chunk {
                    Ok(data) => {
                        marker_tail.push_str(&String::from_utf8_lossy(&data));
                        let license_completed = marker_tail
                            .lines()
                            .any(|l| l.trim() == XCODE_LICENSE_DONE_MARKER);
                        if license_completed {
                            marker_tail.clear();
                        } else if marker_tail.len() > 256 {
                            let keep_from = marker_tail.len() - 128;
                            let aligned = (keep_from..marker_tail.len())
                                .find(|&i| marker_tail.is_char_boundary(i))
                                .unwrap_or(marker_tail.len());
                            marker_tail.drain(..aligned);
                        }
                        let _ = event_tx.send_async(SshTermEvent::Bytes {
                            data,
                            license_completed,
                        }).await;
                    }
                    Err(_) => {
                        let status = child.wait().await;
                        break match status {
                            Ok(st) => format!("Session closed ({st})"),
                            Err(e) => format!("Session closed ({e})"),
                        };
                    }
                }
            }
        }
    };

    out_task.abort();
    if let Some(t) = err_task {
        t.abort();
    }
    let _ = event_tx.send_async(SshTermEvent::Disconnected { reason }).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_zsh_prompt_sp_carriage_return_and_erase_line() {
        let mut term = TermScreen::new(80, 10);
        // Simulate zsh PROMPT_SP: `%`, spaces, `\r`, `CSI K`, then prompt.
        term.feed_bytes(b"Last login: Sun Dec 27\r\n%          \r\x1b[Knurssssky@Mac ~ % ");
        let (lines, cur_row, cur_col) = term.snapshot();
        assert_eq!(cur_row, 1);
        let row1: String = lines[1].iter().map(|c| c.ch).collect();
        assert_eq!(row1, "nurssssky@Mac ~ % ");
        assert_eq!(cur_col, row1.len());
    }

    #[test]
    fn parses_sgr_colors_and_delete_chars() {
        let mut term = TermScreen::new(80, 10);
        term.feed_bytes(b"\x1b[32mok\x1b[0m\r\x1b[1P");
        let (lines, _, _) = term.snapshot();
        let spans = TermScreen::cells_to_spans(&lines[0]);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].text, "k");
        assert_eq!(spans[0].fg, TermColor::Ansi(2));
    }

    #[test]
    fn ignores_osc_title_and_dec_private_modes() {
        let mut term = TermScreen::new(80, 10);
        term.feed_bytes(b"\x1b]0;user@mac:~\x07\x1b[?2004hhi");
        let (lines, _, _) = term.snapshot();
        let row0: String = lines[0].iter().map(|c| c.ch).collect();
        assert_eq!(row0, "hi");
    }
}
