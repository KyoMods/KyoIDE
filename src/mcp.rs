use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use std::io::{BufRead, Write};
use tokio_util::sync::CancellationToken;

use crate::config::store::ConfigStore;
use crate::device::idevice_manager::IdeviceManager;
use crate::device::manager::DeviceManager;
use crate::platform::default_build_environment;
use crate::project::generator::detect_project_kind;
use crate::types::{LogEntry, VmPath};
use crate::vm::auto_setup::is_local_port_open;
use crate::vm::ssh_client::SshBuildClient;
use crate::vm::ssh_terminal::{XcodeLicenseStatus, check_xcode_license_status};

pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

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
                "description": "Inspect KyoIDE host toolchain capabilities (zsign, KVM, QEMU, xtool, Theos, Bazel), Anathema VM status, and config.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_list_devices",
                "description": "List connected physical iOS devices over USB/Wi-Fi using native pure-Rust idevice (no Python).",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            },
            {
                "name": "kyo_list_recent_projects",
                "description": "List recent projects tracked by KyoIDE.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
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
                "name": "kyo_xcode_license_status",
                "description": "Check whether Xcode inside the Anathema macOS VM is installed and its license is accepted.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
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
/// Tracing MUST NOT write to stdout while this loop is active.
pub async fn run_stdio_mcp_server() -> anyhow::Result<()> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut line = String::new();

    loop {
        line.clear();
        let n = {
            let mut lock = stdin.lock();
            lock.read_line(&mut line)?
        };
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                write_json_line(&mut stdout, &err_resp)?;
                continue;
            }
        };
        if let Some(resp) = handle_jsonrpc_message(&req).await {
            write_json_line(&mut stdout, &resp)?;
        }
    }
    Ok(())
}

fn write_json_line(stdout: &mut std::io::Stdout, value: &Value) -> anyhow::Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    stdout.write_all(&bytes)?;
    stdout.flush()?;
    Ok(())
}

pub async fn handle_jsonrpc_message(req: &Value) -> Option<Value> {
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
            Ok(call_tool(name, &args).await)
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

async fn call_tool(name: &str, args: &Value) -> Value {
    let res = match name {
        "kyo_status" => tool_status().await,
        "kyo_list_devices" => tool_list_devices().await,
        "kyo_list_recent_projects" => tool_list_recent_projects(),
        "kyo_detect_project" => tool_detect_project(args),
        "kyo_xcode_license_status" => tool_xcode_license_status().await,
        "kyo_vm_exec" => tool_vm_exec(args).await,
        other => Err(format!("Unknown tool: {other}")),
    };
    match res {
        Ok(payload) => json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
            }],
            "isError": false
        }),
        Err(err) => json!({
            "content": [{ "type": "text", "text": err }],
            "isError": true
        }),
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
        "has_xtool": caps.has_xtool,
        "has_theos": caps.has_theos,
        "has_bazel": caps.has_bazel,
        "vm": vm_info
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

async fn tool_vm_exec(args: &Value) -> Result<Value, String> {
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
    let (log_tx, log_rx) = flume::bounded::<LogEntry>(1024);
    let cancel = CancellationToken::new();
    let env = BTreeMap::new();

    let res = tokio::time::timeout(
        Duration::from_secs(timeout_s),
        ssh.exec_streaming(command, cwd.as_ref(), &env, log_tx, cancel.clone()),
    )
    .await;
    ssh.disconnect().await;

    let out = match res {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Err(e.to_string()),
        Err(_) => {
            cancel.cancel();
            return Err(format!("Command timed out after {timeout_s}s"));
        }
    };

    let mut lines = Vec::new();
    while let Ok(entry) = log_rx.try_recv() {
        lines.push(entry.message);
    }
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
        assert!(tools.iter().any(|t| t["name"] == "kyo_vm_exec"));
        assert!(tools.iter().any(|t| t["name"] == "kyo_list_devices"));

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
    fn builds_valid_mcp_config_snippet() {
        let cfg = build_mcp_config_json(Path::new("/usr/local/bin/kyo-ide"));
        let parsed: Value = serde_json::from_str(&cfg).expect("json");
        assert_eq!(parsed["mcpServers"]["kyoide"]["args"][0], "--mcp");
    }
}
