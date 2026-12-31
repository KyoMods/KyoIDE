//! Headless newline-delimited JSON-RPC 2.0 MCP server (`kyo-ide --mcp`) exposing
//! KyoIDE's build/sign/VM tooling, native `idevice` commands, and full live iPhone
//! touch/screen control over a reusable keep-alive WebDriverAgent session.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, mpsc};
use tokio_util::sync::CancellationToken;

use crate::build::backend::{BuildRequest, ProjectManifest, TheosDeployMode};
use crate::build::diagnostic_parser::strip_ansi_codes;
use crate::build::orchestrator::{BuildOrchestrator, RunPipelineRequest};
use crate::config::models::{ProjectConfig, WdaTransport};
use crate::config::secrets::{KeyringSecretStore, SecretStore};
use crate::config::store::ConfigStore;
use crate::device::commands::{
    DevicePowerAction, list_installed_apps, list_provisioning_profiles_count, send_power_action,
    uninstall_app,
};
use crate::device::idevice_manager::IdeviceManager;
use crate::device::manager::{DeviceManager, InstallProgress};
use crate::device::wda::{
    DEFAULT_WDA_PORT, TouchPoint, WdaEndpoint, WdaSession, decode_base64_bytes, parse_wifi_host,
};
use crate::platform::default_build_environment;
use crate::project::generator::{detect_project_kind, project_profile};
use crate::project::search::search_in_project;
use crate::runtime::build_log_file::{
    BuildProgress, global_build_log_path, parse_build_progress, project_build_log_path,
};
use crate::signing::default_signing_engine;
use crate::signing::engine::{DylibInjection, PatchOptions, SigningEngine};
use crate::types::{BuildConfiguration, BuildPhase, BuildProfile, DeviceId, HostPath, LogEntry, VmPath};
use crate::vm::auto_setup::is_local_port_open;
use crate::vm::controller::VmController;
use crate::vm::qemu_controller::{QemuAnathemaController, UnconfiguredVmController};
use crate::vm::ssh_client::SshBuildClient;
use crate::vm::ssh_terminal::{XcodeLicenseStatus, check_xcode_license_status};

pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const MAX_TRACKED_BUILD_JOBS: usize = 20;
const MAX_JOB_LOG_TAIL_LINES: usize = 250;
const MAX_JOB_DIAGNOSTICS: usize = 100;

#[derive(Default)]
struct McpWdaState {
    session: Option<(WdaEndpoint, u16, WdaSession)>,
}

fn wda_state() -> &'static Mutex<McpWdaState> {
    static STATE: OnceLock<Mutex<McpWdaState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(McpWdaState::default()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuildJobStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl BuildJobStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn is_terminal(self) -> bool {
        self != Self::Running
    }
}

struct BuildJobState {
    job_id: String,
    project_path: String,
    profile: String,
    target: Option<String>,
    log_path: String,
    status: BuildJobStatus,
    started_at: Instant,
    finished_elapsed_secs: Option<u64>,
    current_phase: String,
    phases: Vec<String>,
    progress: Option<BuildProgress>,
    cache_summary: Option<String>,
    diagnostics: Vec<Value>,
    log_tail: VecDeque<String>,
    error: Option<String>,
    cancel: CancellationToken,
    notify: Arc<Notify>,
}

impl BuildJobState {
    fn snapshot(&self, tail_lines: usize) -> Value {
        let elapsed_secs = self
            .finished_elapsed_secs
            .unwrap_or_else(|| self.started_at.elapsed().as_secs());
        let tail_start = self.log_tail.len().saturating_sub(tail_lines);
        let tail: Vec<&str> = self
            .log_tail
            .iter()
            .skip(tail_start)
            .map(String::as_str)
            .collect();
        let progress = self.progress.as_ref().map(|p| {
            json!({
                "current": p.current,
                "total": p.total,
                "percent": p.percent(),
                "detail": p.detail,
            })
        });
        json!({
            "job_id": self.job_id,
            "ok": self.status == BuildJobStatus::Succeeded,
            "status": self.status.as_str(),
            "project_path": self.project_path,
            "profile": self.profile,
            "target": self.target,
            "phase": self.current_phase,
            "phases": self.phases,
            "progress": progress,
            "elapsed_secs": elapsed_secs,
            "cache_summary": self.cache_summary,
            "diagnostics_count": self.diagnostics.len(),
            "diagnostics": self.diagnostics,
            "error": self.error,
            "log_path": self.log_path,
            "log_tail": tail.join("\n"),
        })
    }
}

#[derive(Default)]
struct BuildJobRegistry {
    jobs: BTreeMap<String, Arc<Mutex<BuildJobState>>>,
    order: VecDeque<String>,
    latest_job_id: Option<String>,
}

fn build_jobs() -> &'static Mutex<BuildJobRegistry> {
    static JOBS: OnceLock<Mutex<BuildJobRegistry>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(BuildJobRegistry::default()))
}

fn next_job_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = chrono::Utc::now().timestamp();
    format!("build-{n}-{ts}")
}

fn parse_bazel_cache_summary_line(line: &str) -> Option<String> {
    let clean = strip_ansi_codes(line);
    let trimmed = clean.trim();
    if trimmed.starts_with("INFO:")
        && (trimmed.contains(" processes:") || trimmed.starts_with("INFO: Elapsed time:"))
    {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

enum ToolOutput {
    Json(Value),
    WithImage {
        base64_png: String,
        meta: Value,
    },
}

/// Returns a ready-to-paste MCP server configuration snippet for Antigravity,
/// Claude Code, Cursor, or Codex pointing at the running `kyo-ide` binary.
pub fn build_mcp_config_json(exe_path: &Path) -> String {
    let snippet = json!({
        "mcpServers": {
            "kyoide": {
                "command": exe_path.to_string_lossy(),
                "args": ["--mcp"]
            }
        }
    });
    serde_json::to_string_pretty(&snippet).unwrap_or_default()
}

pub fn list_tools() -> Value {
    json!({
        "tools": [
            {
                "name": "kyo_status",
                "description": "Inspect KyoIDE host toolchain capabilities (CZsign/zsign, KVM, QEMU, xtool, Theos, Bazel), Anathema VM status, and signing/WDA configuration.",
                "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
            },
            {
                "name": "kyo_list_recent_projects",
                "description": "List recent projects tracked by KyoIDE with detected project kind.",
                "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
            },
            {
                "name": "kyo_detect_project",
                "description": "Detect project type (xtool, theos, xcode, bazel) and list top-level files at a path.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Absolute path to project directory" }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_search_project",
                "description": "Fast case-insensitive text search across a project directory (respects .gitignore).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Absolute path to project directory" },
                        "query": { "type": "string", "description": "Substring to search for" },
                        "max_results": { "type": "integer", "description": "Maximum hits to return (default 50, max 200)" }
                    },
                    "required": ["path", "query"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_build_project",
                "description": "Start an iOS build via KyoIDE's BuildOrchestrator (xtool, theos, anathema_vm, or bazel). Defaults to asynchronous background mode (returns job_id immediately so long VM/Bazel builds never hit 3-minute MCP client timeouts). Poll with kyo_build_status and stop with kyo_build_cancel.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Absolute path to project directory" },
                        "profile": { "type": "string", "enum": ["xtool", "theos", "anathema_vm", "bazel"], "description": "Optional profile override" },
                        "configuration": { "type": "string", "enum": ["debug", "release"], "description": "Build configuration (default debug)" },
                        "target": { "type": "string", "description": "Optional Bazel/Xcode target override" },
                        "extra_args": { "type": "array", "items": { "type": "string" }, "description": "Optional extra build flags appended to project extra_build_args" },
                        "background": { "type": "boolean", "description": "Run asynchronously and return job_id immediately (default true). Set false to wait inline until finished." },
                        "timeout_secs": { "type": "integer", "description": "Build timeout in seconds (default 3600 for background, 600 for foreground; max 7200)" }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_build_status",
                "description": "Inspect status, live progress, cache summary, diagnostics, and trailing logs of an asynchronous kyo_build_project job. Supports optional wait_secs long-polling (up to 60s).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "job_id": { "type": "string", "description": "Job ID returned by kyo_build_project (omit for latest job, or pass \"all\" to list all jobs)" },
                        "tail_lines": { "type": "integer", "description": "Number of trailing log lines to return (default 80, max 250)" },
                        "wait_secs": { "type": "integer", "description": "Optional long-poll duration in seconds (default 0, max 60); returns immediately when the build finishes" }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_build_cancel",
                "description": "Cancel a running asynchronous kyo_build_project job and terminate its child/SSH build process.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "job_id": { "type": "string", "description": "Job ID to cancel (omit to cancel the latest running job)" }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_read_build_log",
                "description": "Read the tail of KyoIDE's latest build log or a specific project's .kyoide/build.log.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project_path": { "type": "string", "description": "Optional project root to read <project>/.kyoide/build.log" },
                        "lines": { "type": "integer", "description": "Number of trailing lines to return (default 120, max 1000)" }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_sign_ipa",
                "description": "Sign an .ipa (with optional .dylib tweak injection and Bundle ID/display name override) using KyoIDE's configured CZsign/zsign backend and Keyring identity/profile.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "input_path": { "type": "string", "description": "Absolute path to input .ipa or .app" },
                        "output_path": { "type": "string", "description": "Absolute path for signed output .ipa" },
                        "bundle_id": { "type": "string", "description": "Optional CFBundleIdentifier override" },
                        "display_name": { "type": "string", "description": "Optional CFBundleDisplayName override" },
                        "inject_dylib": { "type": "string", "description": "Optional absolute path to .dylib tweak to inject" },
                        "weak_load": { "type": "boolean", "description": "Use LC_LOAD_WEAK_DYLIB when injecting (default false)" }
                    },
                    "required": ["input_path", "output_path"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_list_devices",
                "description": "List connected physical iOS devices over USB/Wi-Fi using native pure-Rust idevice (no Python).",
                "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
            },
            {
                "name": "kyo_device_apps",
                "description": "List user-installed apps on an attached iPhone via installation_proxy and count installed provisioning profiles via misagent.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "udid": { "type": "string", "description": "Optional device UDID (defaults to first attached device)" }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_device_install_ipa",
                "description": "Install a signed .ipa onto a connected iPhone via native idevice.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "ipa_path": { "type": "string", "description": "Absolute path to signed .ipa file" },
                        "udid": { "type": "string", "description": "Optional device UDID (defaults to first attached device)" }
                    },
                    "required": ["ipa_path"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_device_uninstall_app",
                "description": "Uninstall an app by bundle_id from a connected iPhone via installation_proxy.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "bundle_id": { "type": "string", "description": "CFBundleIdentifier to uninstall" },
                        "udid": { "type": "string", "description": "Optional device UDID (defaults to first attached device)" }
                    },
                    "required": ["bundle_id"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_device_launch_app",
                "description": "Launch an installed app by bundle_id (uses WDA if host/WDA is available, otherwise idevice RemoteXPC appservice).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "bundle_id": { "type": "string", "description": "CFBundleIdentifier to launch" },
                        "udid": { "type": "string", "description": "Optional device UDID (defaults to first attached device)" },
                        "host": { "type": "string", "description": "Optional Wi-Fi WDA host (e.g. 192.168.0.188)" }
                    },
                    "required": ["bundle_id"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_device_syslog",
                "description": "Capture a short burst of live iOS syslog_relay lines from a connected iPhone.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "udid": { "type": "string", "description": "Optional device UDID (defaults to first attached device)" },
                        "process": { "type": "string", "description": "Optional case-insensitive process/message filter" },
                        "duration_secs": { "type": "integer", "description": "Capture window in seconds (default 3, max 15)" },
                        "max_lines": { "type": "integer", "description": "Max lines to return (default 120, max 500)" }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_device_power",
                "description": "Send sleep, restart, or shutdown to a connected iPhone via diagnostics_relay.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["sleep", "restart", "shutdown"] },
                        "udid": { "type": "string", "description": "Optional device UDID (defaults to first attached device)" }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_phone_status",
                "description": "Connect to WebDriverAgent (USB or Wi-Fi) and return readiness, iOS/WDA version, Wi-Fi IP, and logical screen size (points) for coordinate actions.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "udid": { "type": "string", "description": "Optional USB device UDID" },
                        "host": { "type": "string", "description": "Optional Wi-Fi WDA IP or host[:port]" }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_phone_screenshot",
                "description": "Capture a live PNG screenshot of the iPhone screen via WebDriverAgent. Returns an MCP image/png block so vision models can see the UI, plus logical screen dimensions.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "save_path": { "type": "string", "description": "Optional absolute file path to also save the PNG" },
                        "udid": { "type": "string", "description": "Optional USB device UDID" },
                        "host": { "type": "string", "description": "Optional Wi-Fi WDA IP or host[:port]" }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_phone_tap",
                "description": "Tap (or double-tap) on the iPhone screen via WebDriverAgent. Coordinates are iOS logical points by default (from kyo_phone_status), or 0..1 when normalized=true.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "x": { "type": "number" },
                        "y": { "type": "number" },
                        "double": { "type": "boolean", "description": "Perform a double-tap instead of single tap" },
                        "normalized": { "type": "boolean", "description": "Treat x, y as normalized 0.0..1.0 coordinates" },
                        "udid": { "type": "string" },
                        "host": { "type": "string" }
                    },
                    "required": ["x", "y"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_phone_long_press",
                "description": "Press and hold at (x, y) on the iPhone screen via WebDriverAgent (for context menus, edit mode, 2x playback, etc.).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "x": { "type": "number" },
                        "y": { "type": "number" },
                        "duration_ms": { "type": "integer", "description": "Hold duration in ms (default 700, range 450..5000)" },
                        "normalized": { "type": "boolean" },
                        "udid": { "type": "string" },
                        "host": { "type": "string" }
                    },
                    "required": ["x", "y"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_phone_swipe",
                "description": "Swipe or drag from (x1, y1) to (x2, y2) on the iPhone screen. Set hold_before_move_ms >= 400 to drag icons, sliders, or text handles.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "x1": { "type": "number" },
                        "y1": { "type": "number" },
                        "x2": { "type": "number" },
                        "y2": { "type": "number" },
                        "duration_ms": { "type": "integer", "description": "Swipe duration in ms (default 200, range 60..3000)" },
                        "hold_before_move_ms": { "type": "integer", "description": "Optional hold before moving in ms (for drag-and-drop)" },
                        "normalized": { "type": "boolean" },
                        "udid": { "type": "string" },
                        "host": { "type": "string" }
                    },
                    "required": ["x1", "y1", "x2", "y2"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_phone_scroll",
                "description": "Scroll the iPhone screen naturally in a direction (down reveals content below, up reveals content above, left/right pans horizontally).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "direction": { "type": "string", "enum": ["down", "up", "left", "right"] },
                        "amount": { "type": "number", "description": "Fraction of screen to scroll (default 0.45, range 0.1..0.85)" },
                        "x": { "type": "number", "description": "Optional anchor X (defaults to screen center)" },
                        "y": { "type": "number", "description": "Optional anchor Y (defaults to screen center)" },
                        "normalized": { "type": "boolean" },
                        "udid": { "type": "string" },
                        "host": { "type": "string" }
                    },
                    "required": ["direction"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_phone_type",
                "description": "Type UTF-8 text into the currently focused iOS input field (use \\n for Enter, \\b for Backspace).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "text": { "type": "string" },
                        "udid": { "type": "string" },
                        "host": { "type": "string" }
                    },
                    "required": ["text"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_phone_button",
                "description": "Trigger an iPhone system action/hardware button via WebDriverAgent (home, back, app_switcher, lock, unlock, volume_up, volume_down, launch_app, terminate_app).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["home", "back", "app_switcher", "lock", "unlock", "volume_up", "volume_down", "launch_app", "terminate_app"]
                        },
                        "bundle_id": { "type": "string", "description": "Required when action is launch_app or terminate_app" },
                        "udid": { "type": "string" },
                        "host": { "type": "string" }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_xcode_license_status",
                "description": "Check whether Xcode inside the Anathema macOS VM is installed and its license is accepted.",
                "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
            },
            {
                "name": "kyo_vm_exec",
                "description": "Execute a shell command inside the running Anathema macOS VM over SSH (e.g. xcodebuild -showsdks).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "POSIX command to execute inside macOS VM" },
                        "cwd": { "type": "string", "description": "Optional remote working directory" },
                        "timeout_secs": { "type": "integer", "description": "Timeout in seconds (default 60, max 600)" }
                    },
                    "required": ["command"],
                    "additionalProperties": false
                }
            }
        ]
    })
}

/// Runs the headless newline-delimited JSON-RPC 2.0 MCP server on stdin/stdout.
/// Requests execute concurrently on Tokio tasks so a long-running build or VM call
/// never blocks `kyo_read_build_log`, `kyo_build_status`, `kyo_vm_exec`, or
/// `notifications/cancelled`. Exiting stdin cancels all in-flight work cleanly.
/// Tracing MUST NOT write to stdout while this loop is active.
pub async fn run_stdio_mcp_server() -> anyhow::Result<()> {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_thread = std::thread::Builder::new()
        .name("kyo-mcp-stdout".to_owned())
        .spawn(move || {
            let mut stdout = std::io::stdout();
            while let Some(val) = out_rx.blocking_recv() {
                if let Ok(mut bytes) = serde_json::to_vec(&val) {
                    bytes.push(b'\n');
                    if stdout.write_all(&bytes).is_err() || stdout.flush().is_err() {
                        break;
                    }
                }
            }
        })?;

    let (in_tx, mut in_rx) = mpsc::unbounded_channel::<String>();
    let _reader_thread = std::thread::Builder::new()
        .name("kyo-mcp-stdin".to_owned())
        .spawn(move || {
            let stdin = std::io::stdin();
            let mut lock = stdin.lock();
            let mut line = String::new();
            loop {
                line.clear();
                match lock.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if in_tx.send(std::mem::take(&mut line)).is_err() {
                            break;
                        }
                    }
                }
            }
        })?;

    let in_flight: Arc<Mutex<HashMap<String, CancellationToken>>> =
        Arc::new(Mutex::new(HashMap::new()));

    while let Some(line) = in_rx.recv().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let _ = out_tx.send(json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                }));
                continue;
            }
        };

        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "notifications/cancelled" {
            if let Some(req_id) = req.pointer("/params/requestId") {
                let key = req_id.to_string();
                if let Some(tok) = in_flight.lock().await.remove(&key) {
                    tok.cancel();
                }
            }
            continue;
        }

        let Some(id_val) = req.get("id").cloned() else {
            continue;
        };
        let id_key = id_val.to_string();
        let req_cancel = CancellationToken::new();
        in_flight
            .lock()
            .await
            .insert(id_key.clone(), req_cancel.clone());

        let tx = out_tx.clone();
        let tracker = Arc::clone(&in_flight);
        tokio::spawn(async move {
            let resp = handle_jsonrpc_message_with_cancel(&req, req_cancel.clone()).await;
            tracker.lock().await.remove(&id_key);
            if !req_cancel.is_cancelled()
                && let Some(r) = resp
            {
                let _ = tx.send(r);
            }
        });
    }

    // Stdin closed: cancel all in-flight RPCs, running build jobs, and cached WDA session.
    {
        let mut active = in_flight.lock().await;
        for (_, tok) in active.drain() {
            tok.cancel();
        }
    }
    cancel_all_build_jobs().await;
    if let Some((_, _, mut s)) = wda_state().lock().await.session.take() {
        let _ = tokio::time::timeout(Duration::from_millis(500), s.close()).await;
    }
    drop(out_tx);
    let _ = tokio::task::spawn_blocking(move || {
        let _ = writer_thread.join();
    })
    .await;
    Ok(())
}

async fn cancel_all_build_jobs() {
    let jobs: Vec<Arc<Mutex<BuildJobState>>> = {
        let reg = build_jobs().lock().await;
        reg.jobs.values().cloned().collect()
    };
    for job in jobs {
        job.lock().await.cancel.cancel();
    }
}

pub async fn handle_jsonrpc_message(req: &Value) -> Option<Value> {
    handle_jsonrpc_message_with_cancel(req, CancellationToken::new()).await
}

pub async fn handle_jsonrpc_message_with_cancel(
    req: &Value,
    cancel: CancellationToken,
) -> Option<Value> {
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let id = req.get("id").cloned()?;
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "kyo-ide",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(list_tools()),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            Ok(call_tool(name, &args, cancel).await)
        }
        other => Err((-32601, format!("Method not found: {other}"))),
    };

    Some(match result {
        Ok(val) => json!({ "jsonrpc": "2.0", "id": id, "result": val }),
        Err((code, msg)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": msg }
        }),
    })
}

async fn call_tool(name: &str, args: &Value, cancel: CancellationToken) -> Value {
    let res = match name {
        "kyo_status" => tool_status().await.map(ToolOutput::Json),
        "kyo_list_recent_projects" => tool_list_recent_projects().map(ToolOutput::Json),
        "kyo_detect_project" => tool_detect_project(args).map(ToolOutput::Json),
        "kyo_search_project" => tool_search_project(args).map(ToolOutput::Json),
        "kyo_build_project" => tool_build_project(args, cancel).await.map(ToolOutput::Json),
        "kyo_build_status" => tool_build_status(args, cancel).await.map(ToolOutput::Json),
        "kyo_build_cancel" => tool_build_cancel(args).await.map(ToolOutput::Json),
        "kyo_read_build_log" => tool_read_build_log(args).map(ToolOutput::Json),
        "kyo_sign_ipa" => tool_sign_ipa(args, cancel).await.map(ToolOutput::Json),
        "kyo_list_devices" => tool_list_devices().await.map(ToolOutput::Json),
        "kyo_device_apps" => tool_device_apps(args).await.map(ToolOutput::Json),
        "kyo_device_install_ipa" => tool_device_install_ipa(args, cancel).await.map(ToolOutput::Json),
        "kyo_device_uninstall_app" => tool_device_uninstall_app(args).await.map(ToolOutput::Json),
        "kyo_device_launch_app" => tool_device_launch_app(args).await.map(ToolOutput::Json),
        "kyo_device_syslog" => tool_device_syslog(args, cancel).await.map(ToolOutput::Json),
        "kyo_device_power" => tool_device_power(args).await.map(ToolOutput::Json),
        "kyo_phone_status" => tool_phone_status(args).await.map(ToolOutput::Json),
        "kyo_phone_screenshot" => tool_phone_screenshot(args).await,
        "kyo_phone_tap" => tool_phone_tap(args).await.map(ToolOutput::Json),
        "kyo_phone_long_press" => tool_phone_long_press(args).await.map(ToolOutput::Json),
        "kyo_phone_swipe" => tool_phone_swipe(args).await.map(ToolOutput::Json),
        "kyo_phone_scroll" => tool_phone_scroll(args).await.map(ToolOutput::Json),
        "kyo_phone_type" => tool_phone_type(args).await.map(ToolOutput::Json),
        "kyo_phone_button" => tool_phone_button(args).await.map(ToolOutput::Json),
        "kyo_xcode_license_status" => tool_xcode_license_status().await.map(ToolOutput::Json),
        "kyo_vm_exec" => tool_vm_exec(args, cancel).await.map(ToolOutput::Json),
        other => Err(format!("Unknown tool: {other}")),
    };
    match res {
        Ok(ToolOutput::Json(payload)) => json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
            }],
            "isError": false
        }),
        Ok(ToolOutput::WithImage { base64_png, meta }) => json!({
            "content": [
                {
                    "type": "image",
                    "data": base64_png,
                    "mimeType": "image/png"
                },
                {
                    "type": "text",
                    "text": serde_json::to_string_pretty(&meta).unwrap_or_else(|_| meta.to_string())
                }
            ],
            "isError": false
        }),
        Err(err) => json!({
            "content": [{ "type": "text", "text": err }],
            "isError": true
        }),
    }
}

async fn resolve_target_udid(explicit: Option<&str>) -> Result<DeviceId, String> {
    if let Some(u) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(DeviceId(u.to_owned()));
    }
    let mgr = IdeviceManager::new();
    let devices = mgr
        .list_devices(CancellationToken::new())
        .await
        .map_err(|e| e.to_string())?;
    devices
        .into_iter()
        .next()
        .map(|d| d.udid)
        .ok_or_else(|| "No iOS device connected over USB/Wi-Fi.".to_owned())
}

async fn resolve_wda_endpoint(args: &Value) -> Result<(WdaEndpoint, u16), String> {
    let store = ConfigStore::from_system_dirs().map_err(|e| e.to_string())?;
    let cfg = store.load().unwrap_or_default();
    let default_port = if cfg.wda_port > 0 {
        cfg.wda_port
    } else {
        DEFAULT_WDA_PORT
    };

    if let Some(host_raw) = args.get("host").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        let (host, port) = parse_wifi_host(host_raw, default_port).map_err(|e| e.to_string())?;
        return Ok((WdaEndpoint::Wifi { host, udid: None }, port));
    }
    if let Some(udid_raw) = args.get("udid").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        return Ok((WdaEndpoint::Usb(DeviceId(udid_raw.to_owned())), default_port));
    }
    if cfg.wda_transport == WdaTransport::Wifi
        && let Some(ref host_raw) = cfg.wda_wifi_host
        && !host_raw.trim().is_empty()
    {
        let (host, port) = parse_wifi_host(host_raw, default_port).map_err(|e| e.to_string())?;
        return Ok((WdaEndpoint::Wifi { host, udid: None }, port));
    }
    // Prefer attached USB device; if none, fall back to saved Wi-Fi host if configured.
    if let Ok(udid) = resolve_target_udid(None).await {
        return Ok((WdaEndpoint::Usb(udid), default_port));
    }
    if let Some(ref host_raw) = cfg.wda_wifi_host
        && !host_raw.trim().is_empty()
    {
        let (host, port) = parse_wifi_host(host_raw, default_port).map_err(|e| e.to_string())?;
        return Ok((WdaEndpoint::Wifi { host, udid: None }, port));
    }
    Err("No iPhone connected and no wda_wifi_host configured.".to_owned())
}

async fn take_wda_session(args: &Value) -> Result<(WdaEndpoint, u16, WdaSession), String> {
    let (ep, port) = resolve_wda_endpoint(args).await?;
    let cached = {
        let mut state = wda_state().lock().await;
        state.session.take()
    };
    if let Some((cur_ep, cur_port, mut old)) = cached {
        if cur_ep == ep && cur_port == port {
            return Ok((cur_ep, cur_port, old));
        }
        old.shutdown();
    }
    let session = WdaSession::connect(ep.clone(), port, None)
        .await
        .map_err(|e| e.to_string())?;
    Ok((ep, port, session))
}

async fn finish_wda_session<T>(
    ep: WdaEndpoint,
    port: u16,
    mut session: WdaSession,
    res: Result<T, String>,
) -> Result<T, String> {
    if res.is_ok() {
        let mut state = wda_state().lock().await;
        if let Some((_, _, mut old)) = state.session.replace((ep, port, session)) {
            old.shutdown();
        }
    } else {
        session.shutdown();
    }
    res
}

fn map_coord(x: f64, y: f64, normalized: bool, logical: (f32, f32)) -> (f32, f32) {
    if normalized {
        (
            (x.clamp(0.0, 1.0) as f32) * logical.0,
            (y.clamp(0.0, 1.0) as f32) * logical.1,
        )
    } else {
        (x as f32, y as f32)
    }
}

async fn tool_status() -> Result<Value, String> {
    let store = ConfigStore::from_system_dirs().map_err(|e| e.to_string())?;
    let cfg = store.load().map_err(|e| e.to_string())?;
    let env = default_build_environment(&cfg.wsl_distro_name);
    let caps = env
        .probe_capabilities(CancellationToken::new())
        .await
        .map_err(|e| e.to_string())?;
    let vm_info = if let Some(ref vm) = cfg.vm {
        let port = vm.ssh_host_port;
        let running = tokio::task::spawn_blocking(move || {
            is_local_port_open(5900) || is_local_port_open(port)
        })
        .await
        .unwrap_or(false);
        json!({
            "configured": true,
            "running": running,
            "macos_installed": vm.macos_installed,
            "ssh_configured": vm.ssh_configured,
            "xcode_installed": vm.xcode_installed,
            "ssh_user": vm.ssh_user,
            "ssh_host_port": vm.ssh_host_port,
            "guest_workspace_root": vm.guest_workspace_root.as_str(),
            "cpu_cores": vm.cpu_cores,
            "memory_gb": vm.memory_gb,
        })
    } else {
        json!({ "configured": false, "running": false })
    };
    Ok(json!({
        "os_label": caps.os_label,
        "has_kvm": caps.has_kvm && caps.kvm_writable,
        "has_qemu": caps.has_qemu,
        "has_zsign": caps.has_zsign,
        "signing_backend": cfg.signing_backend.label(),
        "has_xtool": caps.has_xtool,
        "has_theos": caps.has_theos,
        "has_bazel": caps.has_bazel,
        "wda": {
            "transport": cfg.wda_transport.label(),
            "wifi_host": cfg.wda_wifi_host,
            "port": cfg.wda_port,
            "mjpeg_port": cfg.wda_mjpeg_port,
        },
        "airplay_audio_mode": cfg.airplay_audio_mode.label(),
        "vm": vm_info
    }))
}

fn tool_list_recent_projects() -> Result<Value, String> {
    let store = ConfigStore::from_system_dirs().map_err(|e| e.to_string())?;
    let cfg = store.load().map_err(|e| e.to_string())?;
    let projects: Vec<Value> = cfg
        .recent_projects
        .iter()
        .map(|p| {
            let kind = detect_project_kind(p.as_path());
            json!({
                "path": p.to_lossy_string(),
                "kind": format!("{kind:?}")
            })
        })
        .collect();
    Ok(json!({ "projects": projects }))
}

fn tool_detect_project(args: &Value) -> Result<Value, String> {
    let path_str = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: path".to_owned())?;
    let path = Path::new(path_str);
    if !path.is_dir() {
        return Err(format!("Directory does not exist: {path_str}"));
    }
    let kind = detect_project_kind(path);
    let mut entries = Vec::new();
    if let Ok(rd) = fs::read_dir(path) {
        for e in rd.flatten().take(60) {
            entries.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    entries.sort();
    Ok(json!({
        "path": path_str,
        "kind": format!("{kind:?}"),
        "entries": entries
    }))
}

fn tool_search_project(args: &Value) -> Result<Value, String> {
    let path_str = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: path".to_owned())?;
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: query".to_owned())?;
    let max_results = args
        .get("max_results")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 200) as usize;
    let path = Path::new(path_str);
    if !path.is_dir() {
        return Err(format!("Directory does not exist: {path_str}"));
    }
    let hits = search_in_project(path, query, &CancellationToken::new());
    let total = hits.len();
    let items: Vec<Value> = hits
        .into_iter()
        .take(max_results)
        .map(|h| {
            json!({
                "path": h.path.to_lossy_string(),
                "line": h.line,
                "column": h.column,
                "preview": h.preview,
            })
        })
        .collect();
    Ok(json!({ "total_hits": total, "hits": items }))
}

async fn tool_build_project(args: &Value, req_cancel: CancellationToken) -> Result<Value, String> {
    let path_str = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: path".to_owned())?;
    let background = args
        .get("background")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let default_timeout = if background { 3600 } else { 600 };
    let timeout_s = args
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .unwrap_or(default_timeout)
        .clamp(10, 7200);
    let root = HostPath(
        Path::new(path_str)
            .canonicalize()
            .map_err(|e| format!("Invalid project path {path_str}: {e}"))?,
    );
    let store = ConfigStore::from_system_dirs().map_err(|e| e.to_string())?;
    let cfg = store.load().map_err(|e| e.to_string())?;
    let proj_cfg = ConfigStore::from_dir(root.clone())
        .load_project(&root)
        .unwrap_or_else(|_| ProjectConfig::default());
    let kind = detect_project_kind(root.as_path());
    let profile = match args.get("profile").and_then(Value::as_str) {
        Some("xtool") => BuildProfile::Xtool,
        Some("theos") => BuildProfile::Theos,
        Some("anathema_vm") => BuildProfile::AnathemaVm,
        Some("bazel") => BuildProfile::Bazel,
        _ if proj_cfg.active_profile != BuildProfile::default() => proj_cfg.active_profile,
        _ => project_profile(kind),
    };
    let configuration = match args.get("configuration").and_then(Value::as_str) {
        Some("release") => BuildConfiguration::Release,
        _ => BuildConfiguration::Debug,
    };
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or(proj_cfg.bazel_target);
    let mut extra_args = proj_cfg.extra_build_args;
    if let Some(arr) = args.get("extra_args").and_then(Value::as_array) {
        for item in arr {
            if let Some(flag) = item.as_str() {
                extra_args.push(flag.to_owned());
            }
        }
    }
    let proj_name = root
        .as_path()
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "App".to_owned());

    let env = default_build_environment(&cfg.wsl_distro_name);
    let known_hosts = store.config_dir().join("known_hosts").0;
    let vm: Arc<dyn VmController> = if let Some(ref vm_cfg) = cfg.vm {
        Arc::new(QemuAnathemaController::new(
            vm_cfg.clone(),
            Arc::clone(&env),
            known_hosts,
        ))
    } else {
        Arc::new(UnconfiguredVmController::new(Arc::clone(&env)))
    };
    let signer: Arc<dyn SigningEngine> =
        default_signing_engine(cfg.signing_backend, cfg.zsign_path.clone());
    let secrets: Arc<dyn SecretStore> = Arc::new(KeyringSecretStore::default());
    let devices: Arc<dyn DeviceManager> = Arc::new(IdeviceManager::new());

    let orchestrator = BuildOrchestrator::new(
        env,
        vm,
        signer,
        secrets,
        devices,
        cfg.xtool_binary.clone(),
        cfg.theos_path.clone(),
        cfg.bazel_binary.clone(),
    );
    let has_control = root.join("control").as_path().exists();
    let req = RunPipelineRequest {
        build: BuildRequest {
            output_dir: root.join(".kyoide").join("out"),
            manifest: ProjectManifest {
                root: root.clone(),
                name: proj_name,
                kind,
                default_profile: profile,
                bundle_id: None,
                targets: Vec::new(),
                entry_file: None,
                has_storyboard_or_xib: false,
            },
            profile,
            configuration,
            target: target.clone(),
            theos_mode: (profile == BuildProfile::Theos).then(|| {
                if has_control {
                    TheosDeployMode::JailbrokenDeb {
                        use_rootless_scheme: proj_cfg.theos_rootless,
                        respring_command: Some("sbreload".to_owned()),
                    }
                } else {
                    TheosDeployMode::JailedSideloadInject {
                        target_ipa: HostPath(
                            proj_cfg.theos_target_ipa.unwrap_or_default().into(),
                        ),
                        weak_load: proj_cfg.theos_weak_load,
                        dylib_name_override: None,
                    }
                }
            }),
            bazel_remote_in_vm: profile == BuildProfile::Bazel && proj_cfg.bazel_remote_in_vm,
            extra_args,
        },
        device_id: None,
        device_name: None,
        identity: cfg.selected_identity().cloned(),
        profile: cfg.selected_profile().cloned(),
        patch_options: PatchOptions::default(),
        jailbreak_ssh: None,
    };

    let job_id = next_job_id();
    let log_path = project_build_log_path(&root).to_lossy_string();
    let job_cancel = CancellationToken::new();
    let notify = Arc::new(Notify::new());
    let state = Arc::new(Mutex::new(BuildJobState {
        job_id: job_id.clone(),
        project_path: root.to_lossy_string(),
        profile: format!("{profile:?}"),
        target: target.clone(),
        log_path: log_path.clone(),
        status: BuildJobStatus::Running,
        started_at: Instant::now(),
        finished_elapsed_secs: None,
        current_phase: "Starting...".to_owned(),
        phases: Vec::new(),
        progress: None,
        cache_summary: None,
        diagnostics: Vec::new(),
        log_tail: VecDeque::with_capacity(MAX_JOB_LOG_TAIL_LINES),
        error: None,
        cancel: job_cancel.clone(),
        notify: Arc::clone(&notify),
    }));

    {
        let mut reg = build_jobs().lock().await;
        reg.jobs.insert(job_id.clone(), Arc::clone(&state));
        reg.order.push_back(job_id.clone());
        reg.latest_job_id = Some(job_id.clone());
        while reg.order.len() > MAX_TRACKED_BUILD_JOBS {
            if let Some(oldest) = reg.order.front().cloned() {
                let removable = if let Some(j) = reg.jobs.get(&oldest) {
                    j.try_lock().is_ok_and(|g| g.status.is_terminal())
                } else {
                    true
                };
                if removable {
                    reg.order.pop_front();
                    reg.jobs.remove(&oldest);
                } else {
                    break;
                }
            }
        }
    }

    let bg_state = Arc::clone(&state);
    let bg_cancel = job_cancel.clone();
    let bg_notify = Arc::clone(&notify);
    tokio::spawn(async move {
        let (log_tx, log_rx) = flume::bounded::<LogEntry>(4096);
        let (diag_tx, diag_rx) =
            flume::bounded::<crate::build::backend::ParsedCompilerDiagnostic>(512);
        let (phase_tx, phase_rx) = flume::bounded::<BuildPhase>(64);

        // Drain all three channels concurrently so the build can never stall on bounded queues.
        let log_state = Arc::clone(&bg_state);
        let log_drainer = tokio::spawn(async move {
            while let Ok(entry) = log_rx.recv_async().await {
                let msg = entry.message;
                let parsed_prog = parse_build_progress(&msg);
                let parsed_cache = parse_bazel_cache_summary_line(&msg);
                let mut g = log_state.lock().await;
                if let Some(p) = parsed_prog {
                    g.progress = Some(p);
                }
                if let Some(cs) = parsed_cache {
                    if let Some(ref mut existing) = g.cache_summary {
                        if !existing.contains(&cs) {
                            existing.push_str(" | ");
                            existing.push_str(&cs);
                        }
                    } else {
                        g.cache_summary = Some(cs);
                    }
                }
                if g.log_tail.len() >= MAX_JOB_LOG_TAIL_LINES {
                    g.log_tail.pop_front();
                }
                g.log_tail.push_back(msg);
            }
        });
        let diag_state = Arc::clone(&bg_state);
        let diag_drainer = tokio::spawn(async move {
            while let Ok(d) = diag_rx.recv_async().await {
                let mut g = diag_state.lock().await;
                if g.diagnostics.len() >= MAX_JOB_DIAGNOSTICS {
                    g.diagnostics.remove(0);
                }
                g.diagnostics.push(json!({
                    "severity": format!("{:?}", d.severity),
                    "raw": d.raw
                }));
            }
        });
        let phase_state = Arc::clone(&bg_state);
        let phase_drainer = tokio::spawn(async move {
            while let Ok(p) = phase_rx.recv_async().await {
                let label = p.label().to_owned();
                let mut g = phase_state.lock().await;
                g.current_phase = label.clone();
                g.phases.push(label);
            }
        });

        let res = tokio::time::timeout(
            Duration::from_secs(timeout_s),
            orchestrator.run(req, log_tx, diag_tx, phase_tx, bg_cancel.clone()),
        )
        .await;
        if res.is_err() {
            bg_cancel.cancel();
        }
        let _ = log_drainer.await;
        let _ = diag_drainer.await;
        let _ = phase_drainer.await;

        let mut g = bg_state.lock().await;
        g.finished_elapsed_secs = Some(g.started_at.elapsed().as_secs());
        match res {
            Ok(Ok(())) => {
                g.status = BuildJobStatus::Succeeded;
                g.current_phase = "Succeeded".to_owned();
            }
            Ok(Err(err)) if err.is_cancelled() => {
                g.status = BuildJobStatus::Cancelled;
                g.current_phase = "Cancelled".to_owned();
                g.error = Some("Build cancelled.".to_owned());
            }
            Ok(Err(err)) => {
                g.status = BuildJobStatus::Failed;
                g.current_phase = "Failed".to_owned();
                g.error = Some(err.to_string());
            }
            Err(_) => {
                g.status = BuildJobStatus::Failed;
                g.current_phase = "Timed out".to_owned();
                g.error = Some(format!("Build timed out after {timeout_s}s"));
            }
        }
        drop(g);
        bg_notify.notify_waiters();
    });

    if background {
        return Ok(json!({
            "ok": true,
            "job_id": job_id,
            "status": "running",
            "profile": format!("{profile:?}"),
            "target": target,
            "log_path": log_path,
            "hint": "Poll progress with kyo_build_status(job_id, wait_secs=30) or stop with kyo_build_cancel(job_id)."
        }));
    }

    // Foreground wait mode: cancel the build if the MCP client cancels this request.
    loop {
        let notified = notify.notified();
        {
            let g = state.lock().await;
            if g.status.is_terminal() {
                return Ok(g.snapshot(120));
            }
        }
        tokio::select! {
            _ = req_cancel.cancelled() => {
                job_cancel.cancel();
                return Err("Build request cancelled by MCP client.".to_owned());
            }
            _ = notified => {}
        }
    }
}

async fn tool_build_status(args: &Value, req_cancel: CancellationToken) -> Result<Value, String> {
    let tail_lines = args
        .get("tail_lines")
        .and_then(Value::as_u64)
        .unwrap_or(80)
        .clamp(1, MAX_JOB_LOG_TAIL_LINES as u64) as usize;
    let wait_secs = args
        .get("wait_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(60);
    let requested = args
        .get("job_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if requested == Some("all") {
        let jobs: Vec<Arc<Mutex<BuildJobState>>> = {
            let reg = build_jobs().lock().await;
            reg.order
                .iter()
                .filter_map(|id| reg.jobs.get(id).cloned())
                .collect()
        };
        let mut items = Vec::with_capacity(jobs.len());
        for job in jobs {
            let g = job.lock().await;
            items.push(json!({
                "job_id": g.job_id,
                "status": g.status.as_str(),
                "profile": g.profile,
                "project_path": g.project_path,
                "phase": g.current_phase,
                "elapsed_secs": g.finished_elapsed_secs.unwrap_or_else(|| g.started_at.elapsed().as_secs()),
            }));
        }
        return Ok(json!({ "jobs": items }));
    }

    let job = {
        let reg = build_jobs().lock().await;
        let id = requested
            .map(str::to_owned)
            .or_else(|| reg.latest_job_id.clone())
            .ok_or_else(|| "No build jobs have been started in this MCP session.".to_owned())?;
        reg.jobs
            .get(&id)
            .cloned()
            .ok_or_else(|| format!("Unknown build job_id: {id}"))?
    };

    if wait_secs > 0 {
        let notify = {
            let g = job.lock().await;
            if g.status.is_terminal() {
                return Ok(g.snapshot(tail_lines));
            }
            Arc::clone(&g.notify)
        };
        let deadline = Instant::now() + Duration::from_secs(wait_secs);
        loop {
            let notified = notify.notified();
            {
                let g = job.lock().await;
                if g.status.is_terminal() {
                    return Ok(g.snapshot(tail_lines));
                }
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            tokio::select! {
                _ = req_cancel.cancelled() => break,
                _ = notified => {}
                _ = tokio::time::sleep(rem) => break,
            }
        }
    }

    let g = job.lock().await;
    Ok(g.snapshot(tail_lines))
}

async fn tool_build_cancel(args: &Value) -> Result<Value, String> {
    let requested = args
        .get("job_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let job = {
        let reg = build_jobs().lock().await;
        let id = requested
            .map(str::to_owned)
            .or_else(|| reg.latest_job_id.clone())
            .ok_or_else(|| "No build jobs found to cancel.".to_owned())?;
        reg.jobs
            .get(&id)
            .cloned()
            .ok_or_else(|| format!("Unknown build job_id: {id}"))?
    };

    let (job_id, status_str) = {
        let g = job.lock().await;
        g.cancel.cancel();
        let st = if g.status.is_terminal() {
            g.status.as_str()
        } else {
            "cancelling"
        };
        (g.job_id.clone(), st)
    };
    Ok(json!({ "ok": true, "job_id": job_id, "status": status_str }))
}

fn tool_read_build_log(args: &Value) -> Result<Value, String> {
    let lines = args
        .get("lines")
        .and_then(Value::as_u64)
        .unwrap_or(120)
        .clamp(1, 1000) as usize;
    let path = if let Some(proj) = args.get("project_path").and_then(Value::as_str) {
        project_build_log_path(&HostPath(Path::new(proj).to_path_buf()))
    } else {
        global_build_log_path().ok_or_else(|| "Could not determine global build log path.".to_owned())?
    };
    let text = fs::read_to_string(path.as_path())
        .map_err(|e| format!("Failed to read {}: {e}", path.to_lossy_string()))?;
    let all: Vec<&str> = text.lines().collect();
    let start = all.len().saturating_sub(lines);
    Ok(json!({
        "log_path": path.to_lossy_string(),
        "total_lines": all.len(),
        "tail": all[start..].join("\n"),
    }))
}

async fn tool_sign_ipa(args: &Value, cancel: CancellationToken) -> Result<Value, String> {
    let input = args
        .get("input_path")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: input_path".to_owned())?;
    let output = args
        .get("output_path")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: output_path".to_owned())?;
    let store = ConfigStore::from_system_dirs().map_err(|e| e.to_string())?;
    let cfg = store.load().map_err(|e| e.to_string())?;
    let identity = cfg
        .selected_identity()
        .cloned()
        .ok_or_else(|| "No .p12 signing identity configured in KyoIDE.".to_owned())?;
    let profile = cfg
        .selected_profile()
        .cloned()
        .ok_or_else(|| "No .mobileprovision profile configured in KyoIDE.".to_owned())?;
    let secrets = KeyringSecretStore::default();
    let password = secrets
        .get_secret(&format!("cert:{}", identity.id.0))
        .map_err(|e| format!("Keyring error: {e}"))?
        .ok_or_else(|| "No .p12 password saved in Keyring. Save it in KyoIDE Signing first.".to_owned())?;
    let mut inject_dylibs = Vec::new();
    if let Some(dylib) = args.get("inject_dylib").and_then(Value::as_str) {
        inject_dylibs.push(DylibInjection {
            dylib_path: HostPath(Path::new(dylib).to_path_buf()),
            weak_load: args.get("weak_load").and_then(Value::as_bool).unwrap_or(false),
            target_name: None,
        });
    }
    let options = PatchOptions {
        bundle_id: args.get("bundle_id").and_then(Value::as_str).map(ToOwned::to_owned),
        display_name: args.get("display_name").and_then(Value::as_str).map(ToOwned::to_owned),
        inject_dylibs,
        ..PatchOptions::default()
    };
    let signer = default_signing_engine(cfg.signing_backend, cfg.zsign_path.clone());
    let artifact = signer
        .sign_and_patch(
            &HostPath(Path::new(input).to_path_buf()),
            &HostPath(Path::new(output).to_path_buf()),
            &identity,
            &password,
            &profile,
            &options,
            cancel,
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({
        "backend": cfg.signing_backend.label(),
        "ipa_path": artifact.ipa_path.to_lossy_string(),
        "bundle_id": artifact.effective_bundle_id,
        "display_name": artifact.effective_display_name,
        "injected_dylibs": artifact.injected_dylibs,
    }))
}

async fn tool_list_devices() -> Result<Value, String> {
    let mgr = IdeviceManager::new();
    let devices = mgr
        .list_devices(CancellationToken::new())
        .await
        .map_err(|e| e.to_string())?;
    let items: Vec<Value> = devices
        .into_iter()
        .map(|d| {
            json!({
                "udid": d.udid.as_str(),
                "name": d.name,
                "product_type": d.product_type,
                "ios_version": d.ios_version.to_string(),
                "connection": d.connection.label(),
                "paired": d.paired,
                "developer_mode": d.developer_mode_enabled,
                "requires_remote_xpc_tunnel": d.requires_remote_xpc_tunnel
            })
        })
        .collect();
    Ok(json!({ "devices": items }))
}

async fn tool_device_apps(args: &Value) -> Result<Value, String> {
    let udid = resolve_target_udid(args.get("udid").and_then(Value::as_str)).await?;
    let cancel = CancellationToken::new();
    let apps = list_installed_apps(&udid, cancel.clone())
        .await
        .map_err(|e| e.to_string())?;
    let profiles = list_provisioning_profiles_count(&udid, cancel).await.ok();
    let items: Vec<Value> = apps
        .into_iter()
        .map(|a| json!({ "bundle_id": a.bundle_id, "name": a.name, "version": a.version }))
        .collect();
    Ok(json!({
        "udid": udid.as_str(),
        "provisioning_profiles_count": profiles,
        "apps": items,
    }))
}

async fn tool_device_install_ipa(args: &Value, cancel: CancellationToken) -> Result<Value, String> {
    let ipa_path = args
        .get("ipa_path")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: ipa_path".to_owned())?;
    let udid = resolve_target_udid(args.get("udid").and_then(Value::as_str)).await?;
    let (tx, rx) = flume::bounded::<InstallProgress>(64);
    let mgr = IdeviceManager::new();
    mgr.install_ipa(
        &udid,
        &HostPath(Path::new(ipa_path).to_path_buf()),
        tx,
        cancel,
    )
    .await
    .map_err(|e| e.to_string())?;
    let mut last_status = "Installed".to_owned();
    while let Ok(p) = rx.try_recv() {
        last_status = format!("{}% {}", p.percent, p.status);
    }
    Ok(json!({ "ok": true, "udid": udid.as_str(), "ipa_path": ipa_path, "status": last_status }))
}

async fn tool_device_uninstall_app(args: &Value) -> Result<Value, String> {
    let bundle_id = args
        .get("bundle_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: bundle_id".to_owned())?;
    let udid = resolve_target_udid(args.get("udid").and_then(Value::as_str)).await?;
    uninstall_app(&udid, bundle_id, CancellationToken::new())
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({ "ok": true, "udid": udid.as_str(), "bundle_id": bundle_id }))
}

async fn tool_device_launch_app(args: &Value) -> Result<Value, String> {
    let bundle_id = args
        .get("bundle_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: bundle_id".to_owned())?
        .to_owned();
    if let Ok((ep, port, mut session)) = take_wda_session(args).await {
        let res = session.launch_app(&bundle_id).await.map_err(|e| e.to_string());
        if finish_wda_session(ep, port, session, res).await.is_ok() {
            return Ok(json!({ "ok": true, "bundle_id": bundle_id, "via": "wda" }));
        }
    }
    let udid = resolve_target_udid(args.get("udid").and_then(Value::as_str)).await?;
    let mgr = IdeviceManager::new();
    let pid = mgr
        .launch_app(&udid, &bundle_id, &[], CancellationToken::new())
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({ "ok": true, "udid": udid.as_str(), "bundle_id": bundle_id, "pid": pid, "via": "idevice" }))
}

async fn tool_device_syslog(args: &Value, req_cancel: CancellationToken) -> Result<Value, String> {
    let udid = resolve_target_udid(args.get("udid").and_then(Value::as_str)).await?;
    let filter = args.get("process").and_then(Value::as_str).map(ToOwned::to_owned);
    let secs = args
        .get("duration_secs")
        .and_then(Value::as_u64)
        .unwrap_or(3)
        .clamp(1, 15);
    let max_lines = args
        .get("max_lines")
        .and_then(Value::as_u64)
        .unwrap_or(120)
        .clamp(1, 500) as usize;
    let (tx, rx) = flume::bounded::<LogEntry>(max_lines.max(64));
    let cancel = req_cancel.child_token();
    let task_cancel = cancel.clone();
    let task_udid = udid.clone();
    let handle = tokio::spawn(async move {
        let mgr = IdeviceManager::new();
        let _ = mgr.stream_syslog(&task_udid, filter, tx, task_cancel).await;
    });
    tokio::select! {
        _ = req_cancel.cancelled() => {}
        _ = tokio::time::sleep(Duration::from_secs(secs)) => {}
    }
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_millis(500), handle).await;
    let mut lines = Vec::new();
    while let Ok(entry) = rx.try_recv() {
        lines.push(entry.message);
        if lines.len() >= max_lines {
            break;
        }
    }
    Ok(json!({ "udid": udid.as_str(), "count": lines.len(), "lines": lines }))
}

async fn tool_device_power(args: &Value) -> Result<Value, String> {
    let action_str = args
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: action".to_owned())?;
    let action = match action_str {
        "sleep" => DevicePowerAction::Sleep,
        "restart" => DevicePowerAction::Restart,
        "shutdown" => DevicePowerAction::Shutdown,
        other => return Err(format!("Unsupported power action: {other}")),
    };
    let udid = resolve_target_udid(args.get("udid").and_then(Value::as_str)).await?;
    send_power_action(&udid, action, CancellationToken::new())
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({ "ok": true, "udid": udid.as_str(), "action": action_str }))
}

async fn tool_phone_status(args: &Value) -> Result<Value, String> {
    let (ep, port, mut s) = take_wda_session(args).await?;
    let res = match s.status().await {
        Ok(st) => Ok(json!({
            "ready": st.pointer("/value/ready").and_then(Value::as_bool).unwrap_or(true),
            "wda_version": st.pointer("/value/build/version").and_then(Value::as_str),
            "ios_version": st.pointer("/value/os/version").and_then(Value::as_str),
            "wifi_ip": s.detected_wifi_ip.clone(),
            "transport": if s.is_wifi() { "wifi" } else { "usb" },
            "host": s.host().to_owned(),
            "port": s.device_port(),
            "logical_size": {
                "width": s.logical_size.0,
                "height": s.logical_size.1,
            }
        })),
        Err(e) => Err(e.to_string()),
    };
    finish_wda_session(ep, port, s, res).await
}

async fn tool_phone_screenshot(args: &Value) -> Result<ToolOutput, String> {
    let save_path = args.get("save_path").and_then(Value::as_str).map(ToOwned::to_owned);
    let (ep, port, mut s) = take_wda_session(args).await?;
    let logical = s.logical_size;
    let res = s.screenshot_base64().await.map_err(|e| e.to_string());
    let base64_png = finish_wda_session(ep, port, s, res).await?;

    let mut saved_path: Option<String> = None;
    let mut byte_len: Option<usize> = None;
    if let Some(ref p_str) = save_path {
        let bytes = decode_base64_bytes(&base64_png)
            .ok_or_else(|| "Invalid base64 PNG received from WDA.".to_owned())?;
        byte_len = Some(bytes.len());
        let path = Path::new(p_str);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(path, &bytes).map_err(|e| e.to_string())?;
        saved_path = Some(p_str.clone());
    }
    Ok(ToolOutput::WithImage {
        base64_png,
        meta: json!({
            "logical_size": { "width": logical.0, "height": logical.1 },
            "saved_path": saved_path,
            "byte_len": byte_len,
        }),
    })
}

async fn tool_phone_tap(args: &Value) -> Result<Value, String> {
    let raw_x = args.get("x").and_then(Value::as_f64).ok_or_else(|| "Missing argument: x".to_owned())?;
    let raw_y = args.get("y").and_then(Value::as_f64).ok_or_else(|| "Missing argument: y".to_owned())?;
    let is_double = args.get("double").and_then(Value::as_bool).unwrap_or(false);
    let normalized = args.get("normalized").and_then(Value::as_bool).unwrap_or(false);
    let (ep, port, mut s) = take_wda_session(args).await?;
    let (x, y) = map_coord(raw_x, raw_y, normalized, s.logical_size);
    let res = if is_double {
        s.double_tap(x, y).await
    } else {
        s.tap(x, y).await
    }
    .map(|()| json!({ "ok": true, "x": x, "y": y, "double": is_double }))
    .map_err(|e| e.to_string());
    finish_wda_session(ep, port, s, res).await
}

async fn tool_phone_long_press(args: &Value) -> Result<Value, String> {
    let raw_x = args.get("x").and_then(Value::as_f64).ok_or_else(|| "Missing argument: x".to_owned())?;
    let raw_y = args.get("y").and_then(Value::as_f64).ok_or_else(|| "Missing argument: y".to_owned())?;
    let duration_ms = args.get("duration_ms").and_then(Value::as_u64).unwrap_or(700).clamp(450, 5000);
    let normalized = args.get("normalized").and_then(Value::as_bool).unwrap_or(false);
    let (ep, port, mut s) = take_wda_session(args).await?;
    let (x, y) = map_coord(raw_x, raw_y, normalized, s.logical_size);
    let res = s
        .long_press(x, y, duration_ms)
        .await
        .map(|()| json!({ "ok": true, "x": x, "y": y, "duration_ms": duration_ms }))
        .map_err(|e| e.to_string());
    finish_wda_session(ep, port, s, res).await
}

async fn tool_phone_swipe(args: &Value) -> Result<Value, String> {
    let rx1 = args.get("x1").and_then(Value::as_f64).ok_or_else(|| "Missing argument: x1".to_owned())?;
    let ry1 = args.get("y1").and_then(Value::as_f64).ok_or_else(|| "Missing argument: y1".to_owned())?;
    let rx2 = args.get("x2").and_then(Value::as_f64).ok_or_else(|| "Missing argument: x2".to_owned())?;
    let ry2 = args.get("y2").and_then(Value::as_f64).ok_or_else(|| "Missing argument: y2".to_owned())?;
    let duration_ms = args.get("duration_ms").and_then(Value::as_u64).unwrap_or(200).clamp(60, 3000);
    let hold_ms = args.get("hold_before_move_ms").and_then(Value::as_u64).unwrap_or(0).min(4000);
    let normalized = args.get("normalized").and_then(Value::as_bool).unwrap_or(false);
    let (ep, port, mut s) = take_wda_session(args).await?;
    let (x1, y1) = map_coord(rx1, ry1, normalized, s.logical_size);
    let (x2, y2) = map_coord(rx2, ry2, normalized, s.logical_size);
    let action_res = if hold_ms >= 180 {
        s.gesture_path(
            &[
                TouchPoint { x: x1, y: y1, t_ms: 0 },
                TouchPoint { x: x2, y: y2, t_ms: duration_ms },
            ],
            hold_ms,
        )
        .await
    } else {
        s.swipe(x1, y1, x2, y2, duration_ms as u32).await
    };
    let res = action_res
        .map(|()| {
            json!({
                "ok": true,
                "from": { "x": x1, "y": y1 },
                "to": { "x": x2, "y": y2 },
                "duration_ms": duration_ms,
                "hold_before_move_ms": hold_ms,
            })
        })
        .map_err(|e| e.to_string());
    finish_wda_session(ep, port, s, res).await
}

async fn tool_phone_scroll(args: &Value) -> Result<Value, String> {
    let direction = args
        .get("direction")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing argument: direction".to_owned())?
        .to_owned();
    let amount = args
        .get("amount")
        .and_then(Value::as_f64)
        .unwrap_or(0.45)
        .clamp(0.1, 0.85) as f32;
    let normalized = args.get("normalized").and_then(Value::as_bool).unwrap_or(false);
    let opt_x = args.get("x").and_then(Value::as_f64);
    let opt_y = args.get("y").and_then(Value::as_f64);

    let (ep, port, mut s) = take_wda_session(args).await?;
    let (lw, lh) = s.logical_size;
    let (ax, ay) = match (opt_x, opt_y) {
        (Some(x), Some(y)) => map_coord(x, y, normalized, (lw, lh)),
        _ => (lw * 0.5, lh * 0.5),
    };
    let delta = match direction.as_str() {
        "down" => Ok((0.0, -(lh * amount))),
        "up" => Ok((0.0, lh * amount)),
        "left" => Ok((lw * amount, 0.0)),
        "right" => Ok((-(lw * amount), 0.0)),
        other => Err(format!("Invalid direction: {other}")),
    };
    let res = match delta {
        Ok((dx, dy)) => s
            .scroll_swipe(ax, ay, dx, dy, (lw, lh))
            .await
            .map(|()| json!({ "ok": true, "direction": direction, "amount": amount }))
            .map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    finish_wda_session(ep, port, s, res).await
}

async fn tool_phone_type(args: &Value) -> Result<Value, String> {
    let text = args
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing argument: text".to_owned())?
        .to_owned();
    let (ep, port, mut s) = take_wda_session(args).await?;
    let res = s
        .send_keys(&text)
        .await
        .map(|()| json!({ "ok": true, "chars": text.chars().count() }))
        .map_err(|e| e.to_string());
    finish_wda_session(ep, port, s, res).await
}

async fn tool_phone_button(args: &Value) -> Result<Value, String> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing argument: action".to_owned())?
        .to_owned();
    let bundle_id = args.get("bundle_id").and_then(Value::as_str).map(ToOwned::to_owned);
    let (ep, port, mut s) = take_wda_session(args).await?;
    let logical = s.logical_size;
    let action_res = match action.as_str() {
        "home" => s.home().await.map_err(|e| e.to_string()),
        "back" => s.edge_back(logical).await.map_err(|e| e.to_string()),
        "app_switcher" => s.app_switcher(logical).await.map_err(|e| e.to_string()),
        "lock" => s.lock().await.map_err(|e| e.to_string()),
        "unlock" => s.unlock().await.map_err(|e| e.to_string()),
        "volume_up" => s.press_button("volumeUp").await.map_err(|e| e.to_string()),
        "volume_down" => s.press_button("volumeDown").await.map_err(|e| e.to_string()),
        "launch_app" => match bundle_id.as_deref() {
            Some(bid) => s.launch_app(bid).await.map_err(|e| e.to_string()),
            None => Err("Missing required argument: bundle_id".to_owned()),
        },
        "terminate_app" => match bundle_id.as_deref() {
            Some(bid) => s.terminate_app(bid).await.map_err(|e| e.to_string()),
            None => Err("Missing required argument: bundle_id".to_owned()),
        },
        other => Err(format!("Unsupported button action: {other}")),
    };
    let res = action_res.map(|()| json!({ "ok": true, "action": action }));
    finish_wda_session(ep, port, s, res).await
}

fn build_vm_ssh_client() -> Result<(SshBuildClient, VmPath), String> {
    let store = ConfigStore::from_system_dirs().map_err(|e| e.to_string())?;
    let cfg = store.load().map_err(|e| e.to_string())?;
    let vm = cfg
        .vm
        .ok_or_else(|| "Anathema VM is not configured.".to_owned())?;
    let known_hosts = store.config_dir().join("known_hosts").0;
    let client = SshBuildClient::new(
        "127.0.0.1",
        vm.ssh_host_port,
        vm.ssh_user,
        vm.ssh_key_host_path,
        known_hosts,
    );
    Ok((client, vm.guest_workspace_root))
}

async fn tool_xcode_license_status() -> Result<Value, String> {
    let (ssh, _) = build_vm_ssh_client()?;
    let status = check_xcode_license_status(&ssh).await;
    ssh.disconnect().await;
    let label = match status {
        XcodeLicenseStatus::Accepted => "accepted",
        XcodeLicenseStatus::Pending => "pending",
        XcodeLicenseStatus::NotInstalled => "not_installed",
        XcodeLicenseStatus::Unknown => "unknown",
    };
    Ok(json!({ "status": label }))
}

async fn tool_vm_exec(args: &Value, req_cancel: CancellationToken) -> Result<Value, String> {
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: command".to_owned())?;
    let cwd = args.get("cwd").and_then(Value::as_str).map(|s| VmPath(s.to_owned()));
    let timeout_s = args
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .unwrap_or(60)
        .clamp(1, 600);

    let (ssh, _) = build_vm_ssh_client()?;
    let (log_tx, log_rx) = flume::bounded::<LogEntry>(2048);
    let cancel = req_cancel.child_token();
    let env = BTreeMap::new();

    // Drain log_rx concurrently so verbose VM commands never fill the bounded channel.
    let drainer = tokio::spawn(async move {
        let mut lines = VecDeque::with_capacity(512);
        while let Ok(entry) = log_rx.recv_async().await {
            if lines.len() >= 2000 {
                lines.pop_front();
            }
            lines.push_back(entry.message);
        }
        lines.into_iter().collect::<Vec<_>>()
    });

    let res = tokio::time::timeout(
        Duration::from_secs(timeout_s),
        ssh.exec_streaming(command, cwd.as_ref(), &env, log_tx, cancel.clone()),
    )
    .await;
    ssh.disconnect().await;

    let out = match res {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            let _ = drainer.await;
            return Err(e.to_string());
        }
        Err(_) => {
            cancel.cancel();
            let _ = drainer.await;
            return Err(format!("Command timed out after {timeout_s}s"));
        }
    };

    let lines = drainer.await.unwrap_or_default();
    let output = if lines.is_empty() {
        out.stdout_tail
    } else {
        lines.join("\n")
    };
    Ok(json!({
        "exit_code": out.exit_code,
        "output": output
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn handles_initialize_tools_list_and_unknown_method() {
        let init = handle_jsonrpc_message(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        }))
        .await
        .expect("reply");
        assert_eq!(init["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        assert_eq!(init["result"]["serverInfo"]["name"], "kyo-ide");

        let list = handle_jsonrpc_message(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }))
        .await
        .expect("reply");
        let tools = list["result"]["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), 26);
        for required in [
            "kyo_vm_exec",
            "kyo_list_devices",
            "kyo_phone_screenshot",
            "kyo_phone_tap",
            "kyo_phone_long_press",
            "kyo_phone_swipe",
            "kyo_phone_scroll",
            "kyo_phone_type",
            "kyo_phone_button",
            "kyo_build_project",
            "kyo_build_status",
            "kyo_build_cancel",
            "kyo_sign_ipa",
            "kyo_device_syslog",
            "kyo_search_project",
        ] {
            assert!(tools.iter().any(|t| t["name"] == required), "missing {required}");
        }

        let notif = handle_jsonrpc_message(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .await;
        assert!(notif.is_none());

        let unknown = handle_jsonrpc_message(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "nope"
        }))
        .await
        .expect("reply");
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn maps_logical_and_normalized_coordinates() {
        assert_eq!(map_coord(100.0, 200.0, false, (393.0, 852.0)), (100.0, 200.0));
        assert_eq!(map_coord(0.5, 0.5, true, (400.0, 800.0)), (200.0, 400.0));
        assert_eq!(map_coord(2.0, -1.0, true, (400.0, 800.0)), (400.0, 0.0));
    }

    #[test]
    fn builds_valid_mcp_config_snippet() {
        let cfg = build_mcp_config_json(Path::new("/usr/local/bin/kyo-ide"));
        let parsed: Value = serde_json::from_str(&cfg).expect("json");
        assert_eq!(parsed["mcpServers"]["kyoide"]["args"][0], "--mcp");
    }

    #[test]
    fn parses_bazel_cache_summary_lines() {
        assert!(parse_bazel_cache_summary_line("INFO: 12186 processes: 9400 disk cache hit, 2786 local.").is_some());
        assert!(parse_bazel_cache_summary_line("\u{1b}[32mINFO:\u{1b}[0m Elapsed time: 184.210s").is_some());
        assert!(parse_bazel_cache_summary_line("[12 / 100] Compiling Foo.swift").is_none());
    }

    #[tokio::test]
    async fn build_status_all_returns_jobs_list_without_hanging() {
        let resp = handle_jsonrpc_message(&json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "kyo_build_status",
                "arguments": { "job_id": "all" }
            }
        }))
        .await
        .expect("reply");
        assert_eq!(resp["result"]["isError"], false);
        let text = resp["result"]["content"][0]["text"].as_str().expect("text");
        assert!(text.contains("\"jobs\""), "{text}");
    }
}
