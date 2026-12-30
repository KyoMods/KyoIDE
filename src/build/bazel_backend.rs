use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use regex::Regex;

use crate::build::backend::{BuildArtifact, BuildBackend, BuildContext, BuildRequest};
use crate::build::diagnostic_parser::{parse_compiler_line, strip_ansi_codes};
use crate::error::{KyoError, KyoResult};
use crate::platform::environment::{CommandSpec, OutputLine};
use crate::types::{
    BuildConfiguration, BuildPhase, BuildProfile, HostPath, LogEntry, LogLevel, LogStreamKind,
    VmPath,
};
use crate::vm::controller::VmLifecycleState;
use crate::vm::ssh_client::shell_quote;

const MIN_GUEST_FREE_GIB: u64 = 15;

static LOCAL_PATH_OVERRIDE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)local_path_override\s*\([^)]*?module_name\s*=\s*"([^"]+)"[^)]*?path\s*=\s*"([^"]+)"[^)]*\)"#)
        .expect("valid local_path_override regex")
});

static IOS_APP_TARGET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)ios_application\s*\([^)]*?name\s*=\s*"([^"]+)""#)
        .expect("valid ios_application regex")
});

/// Bazel (`rules_apple` / custom cross-toolchain) backend supporting local execution
/// via `BuildEnvironment` or remote execution inside the Anathema macOS 27 VM.
pub struct BazelBackend {
    binary: String,
    seq: AtomicU64,
}

impl Default for BazelBackend {
    fn default() -> Self {
        Self::new(None)
    }
}

impl BazelBackend {
    pub fn new(configured_binary: Option<String>) -> Self {
        Self {
            binary: configured_binary
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "bazel".to_owned()),
            seq: AtomicU64::new(1),
        }
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    fn resolve_binary(&self) -> String {
        if self.binary == "bazel"
            && which::which("bazel").is_err()
            && which::which("bazelisk").is_ok()
        {
            "bazelisk".to_owned()
        } else {
            self.binary.clone()
        }
    }

    fn has_bazel_root(root: &HostPath) -> bool {
        root.join("MODULE.bazel").as_path().exists()
            || root.join("WORKSPACE").as_path().exists()
            || root.join("WORKSPACE.bazel").as_path().exists()
    }

    fn emit_log(&self, log_tx: &flume::Sender<LogEntry>, level: LogLevel, message: String) {
        let _ = log_tx.try_send(LogEntry {
            seq: self.next_seq(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            stream: LogStreamKind::BuildStdout,
            level,
            process: Some("bazel".to_owned()),
            message,
        });
    }
}

/// Scans `BUILD` / `BUILD.bazel` files at root and up to 2 directory levels deep for
/// `ios_application(name = "...")` targets and returns sorted Bazel labels.
pub fn list_bazel_ios_targets(root: &Path) -> Vec<String> {
    let mut labels = Vec::new();
    fn visit(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
        if depth > 2 {
            return;
        }
        for fname in ["BUILD", "BUILD.bazel"] {
            let p = dir.join(fname);
            if let Ok(content) = fs::read_to_string(&p) {
                let pkg = dir
                    .strip_prefix(root)
                    .ok()
                    .map(|r| r.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                for caps in IOS_APP_TARGET_RE.captures_iter(&content) {
                    if let Some(m) = caps.get(1) {
                        let name = m.as_str();
                        let label = if pkg.is_empty() {
                            format!("//:{name}")
                        } else {
                            format!("//{pkg}:{name}")
                        };
                        if !out.contains(&label) {
                            out.push(label);
                        }
                    }
                }
            }
        }
        if let Ok(rd) = fs::read_dir(dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') || name.starts_with("bazel-") || name == "target" {
                        continue;
                    }
                    visit(root, &path, depth + 1, out);
                }
            }
        }
    }
    visit(root, root, 0, &mut labels);
    labels.sort();
    labels
}

/// Extracts built `.ipa` or `.app` paths printed by `bazel build --show_result=10`.
pub fn parse_bazel_artifact_paths(output: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in output.lines() {
        let clean = strip_ansi_codes(line);
        let trimmed = clean.trim();
        if (trimmed.ends_with(".ipa") || trimmed.ends_with(".app"))
            && (trimmed.starts_with("bazel-bin/")
                || trimmed.starts_with('/')
                || trimmed.contains("/bazel-bin/"))
        {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Extracts `(module_name, path)` pairs from `local_path_override(...)` calls in `MODULE.bazel`.
pub fn extract_local_path_overrides(module_bazel: &str) -> Vec<(String, String)> {
    LOCAL_PATH_OVERRIDE_RE
        .captures_iter(module_bazel)
        .filter_map(|caps| {
            let name = caps.get(1)?.as_str().to_owned();
            let path = caps.get(2)?.as_str().to_owned();
            Some((name, path))
        })
        .collect()
}

/// Returns a concise human-readable meaning for common Bazel exit codes.
pub fn explain_bazel_exit_code(code: i32) -> &'static str {
    match code {
        1 => "build failed",
        2 => "command line or flag error",
        3 => "build succeeded, but some tests failed",
        4 => "command succeeded, no targets found",
        7 => "command failed during analysis",
        8 => "build interrupted",
        9 => "server lock acquisition failed",
        32 => "external environment failure",
        33 => "out of memory",
        34 | 36 => "Bazel internal error or crash",
        37 => "local environmental error (missing local repo/SDK or server error)",
        _ => "build failed",
    }
}

/// Picks the most informative `ERROR:` / `FATAL:` line from Bazel output streams.
pub fn extract_bazel_error_summary(stdout: &str, stderr: &str) -> Option<String> {
    let mut fallback_error: Option<String> = None;
    for text in [stderr, stdout] {
        for raw in text.lines() {
            let clean = strip_ansi_codes(raw);
            let trimmed = clean.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with("FATAL:") {
                return Some(truncate_summary(trimmed, 240));
            }
            if let Some(rest) = trimmed.strip_prefix("ERROR:") {
                let body = rest.trim();
                // Prefer root-cause repository/target errors over generic trailing summaries.
                if !body.starts_with("Build did NOT complete successfully")
                    && !body.starts_with("Command ")
                    && !body.is_empty()
                {
                    return Some(truncate_summary(trimmed, 240));
                }
                if fallback_error.is_none() {
                    fallback_error = Some(truncate_summary(trimmed, 240));
                }
            }
        }
    }
    fallback_error
}

fn truncate_summary(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn dir_has_real_entries(dir: &Path) -> bool {
    fs::read_dir(dir).ok().is_some_and(|mut rd| {
        rd.any(|entry| {
            entry.ok().is_some_and(|e| {
                let name = e.file_name();
                name != ".git" && name != ".DS_Store"
            })
        })
    })
}

fn validate_local_overrides(root: &Path) -> KyoResult<()> {
    let module_path = root.join("MODULE.bazel");
    let Ok(content) = fs::read_to_string(&module_path) else {
        return Ok(());
    };
    let overrides = extract_local_path_overrides(&content);
    if overrides.is_empty() {
        return Ok(());
    }
    let has_gitmodules = root.join(".gitmodules").is_file();
    let mut missing = Vec::new();
    for (name, rel_path) in overrides {
        let candidate = PathBuf::from(&rel_path);
        let full = if candidate.is_absolute() {
            candidate
        } else {
            root.join(candidate)
        };
        if !full.is_dir() || !dir_has_real_entries(&full) {
            missing.push(format!("{name} ({rel_path})"));
        }
    }
    if !missing.is_empty() {
        let hint = if has_gitmodules {
            " Restore submodules (`git submodule update --init --recursive`) or generate missing local configuration files."
        } else {
            " Create or configure the missing local repository directories before running Bazel."
        };
        return Err(KyoError::Build {
            code: "BAZEL_MISSING_LOCAL_REPO",
            message: format!(
                "Missing or empty MODULE.bazel local_path_override: {}.{}",
                missing.join(", "),
                hint
            ),
            exit_code: None,
        });
    }
    Ok(())
}

/// Resolves the Bazel target to build: uses `configured` if set, otherwise looks for an
/// `ios_application(name = "...")` target in root or top-level subpackages before falling back to `//...`.
pub fn resolve_bazel_target(root: &HostPath, configured: Option<&str>) -> String {
    if let Some(t) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        return t.to_owned();
    }
    let root_path = root.as_path();
    let project_name = root_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();

    let mut candidates: Vec<(String, String)> = Vec::new();
    collect_ios_app_targets(root_path, "", &mut candidates);

    if let Ok(entries) = fs::read_dir(root_path) {
        let mut subdirs: Vec<_> = entries
            .flatten()
            .filter(|e| {
                let ft = e.file_type().ok();
                ft.is_some_and(|t| t.is_dir())
                    && !matches!(
                        e.file_name().to_string_lossy().as_ref(),
                        ".git" | ".kyoide" | "build-input" | "third-party" | "submodules"
                            | "Tests" | "docs" | "tools" | "build-system" | "buildbox"
                    )
            })
            .collect();
        subdirs.sort_by_key(|e| e.file_name());
        for entry in subdirs {
            let pkg = entry.file_name().to_string_lossy().into_owned();
            collect_ios_app_targets(&entry.path(), &pkg, &mut candidates);
        }
    }

    if let Some((pkg, name)) = candidates
        .iter()
        .find(|(pkg, name)| name == project_name || pkg == project_name || name == "Telegram")
        .or_else(|| candidates.first())
    {
        if pkg.is_empty() {
            format!("//:{name}")
        } else {
            format!("//{pkg}:{name}")
        }
    } else {
        "//...".to_owned()
    }
}

fn collect_ios_app_targets(dir: &Path, pkg: &str, out: &mut Vec<(String, String)>) {
    for filename in ["BUILD.bazel", "BUILD"] {
        let build_file = dir.join(filename);
        let Ok(content) = fs::read_to_string(&build_file) else {
            continue;
        };
        for caps in IOS_APP_TARGET_RE.captures_iter(&content) {
            if let Some(name) = caps.get(1) {
                out.push((pkg.to_owned(), name.as_str().to_owned()));
            }
        }
    }
}

fn has_flag_prefix(extra_args: &[String], flag: &str) -> bool {
    let prefix = format!("{flag}=");
    extra_args
        .iter()
        .any(|a| a == flag || a.starts_with(&prefix))
}

fn format_bazel_failure(exit_code: i32, stdout: &str, stderr: &str) -> KyoError {
    let combined = format!("{stderr}\n{stdout}");
    let lower = combined.to_ascii_lowercase();
    if lower.contains("have not agreed to the xcode license")
        || lower.contains("xcodebuild -license")
    {
        return KyoError::Build {
            code: "XCODE_LICENSE_REQUIRED",
            message: "Xcode license agreement required — open Anathema SSH to review and accept."
                .to_owned(),
            exit_code: Some(exit_code),
        };
    }
    if lower.contains("missing metal toolchain") {
        return KyoError::Build {
            code: "XCODE_METAL_TOOLCHAIN_MISSING",
            message: "Metal Toolchain component is missing in Xcode — run `xcodebuild -downloadComponent MetalToolchain` inside the macOS VM."
                .to_owned(),
            exit_code: Some(exit_code),
        };
    }
    if lower.contains("klsapplicationnotfounderr") || lower.contains("xcode-locator failed") {
        return KyoError::Build {
            code: "BAZEL_XCODE_LOCATOR_FAILED",
            message: "Bazel xcode-locator could not find Xcode via LaunchServices (common on macOS 27 + Xcode 26). Set DEVELOPER_DIR and pass --xcode_version_config / --xcode_version."
                .to_owned(),
            exit_code: Some(exit_code),
        };
    }
    let reason = explain_bazel_exit_code(exit_code);
    let message = match extract_bazel_error_summary(stdout, stderr) {
        Some(detail) => format!("bazel exited with code {exit_code} ({reason}): {detail}"),
        None => format!("bazel exited with code {exit_code} ({reason})"),
    };
    KyoError::Build {
        code: "BAZEL_BUILD_FAILED",
        message,
        exit_code: Some(exit_code),
    }
}

#[async_trait]
impl BuildBackend for BazelBackend {
    fn profile(&self) -> BuildProfile {
        BuildProfile::Bazel
    }

    fn display_name(&self) -> &'static str {
        "Bazel"
    }

    async fn check_ready(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<()> {
        if !Self::has_bazel_root(&req.manifest.root) {
            return Err(KyoError::Build {
                code: "BAZEL_NO_ROOT",
                message: "Missing MODULE.bazel or WORKSPACE in project root.".to_owned(),
                exit_code: None,
            });
        }
        validate_local_overrides(req.manifest.root.as_path())?;
        if req.bazel_remote_in_vm {
            let _ = ctx.vm.probe_kvm(ctx.cancel.clone()).await?;
            return Ok(());
        }
        let caps = ctx.env.probe_capabilities(ctx.cancel.clone()).await?;
        if !caps.has_bazel && self.binary == "bazel" {
            return Err(KyoError::Build {
                code: "BAZEL_NOT_FOUND",
                message: "Neither bazel nor bazelisk is installed in PATH. Install bazelisk/bazel or set bazel_binary in config.toml.".to_owned(),
                exit_code: None,
            });
        }
        Ok(())
    }

    async fn build(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<BuildArtifact> {
        let target = resolve_bazel_target(&req.manifest.root, req.target.as_deref());
        let compilation_mode = match req.configuration {
            BuildConfiguration::Debug => "dbg",
            BuildConfiguration::Release => "opt",
        };
        if req.target.as_deref().is_none_or(|s| s.trim().is_empty()) {
            self.emit_log(
                &ctx.log_tx,
                LogLevel::Info,
                format!("Auto-selected Bazel target: {target}"),
            );
        }

        if req.bazel_remote_in_vm {
            let _ = ctx.phase_tx.send_async(BuildPhase::EnsuringVm).await;
            let (state_tx, _state_rx) = flume::bounded::<VmLifecycleState>(16);
            ctx.vm
                .ensure_running(ctx.log_tx.clone(), state_tx, ctx.cancel.clone())
                .await?;

            let _ = ctx.phase_tx.send_async(BuildPhase::SyncingProjectToVm).await;
            self.emit_log(
                &ctx.log_tx,
                LogLevel::Info,
                format!("Syncing {} to Anathema macOS VM...", req.manifest.name),
            );
            let guest_root = ctx
                .vm
                .sync_project_to_guest(&req.manifest.root, &req.manifest.name, ctx.cancel.clone())
                .await?;
            self.emit_log(
                &ctx.log_tx,
                LogLevel::Info,
                format!("Synced workspace to {}", guest_root.as_str()),
            );

            // Check guest free disk space before launching heavy Bazel actions.
            let env = BTreeMap::new();
            if let Ok(df_out) = ctx
                .vm
                .exec_streaming(
                    "df -Pk \"$HOME\" | awk 'NR==2 {print int($4/1048576)}'",
                    None,
                    &env,
                    flume::bounded(4).0,
                    ctx.cancel.clone(),
                )
                .await
                && let Ok(free_gib) = df_out.stdout_tail.trim().parse::<u64>()
                && free_gib < MIN_GUEST_FREE_GIB
            {
                self.emit_log(
                    &ctx.log_tx,
                    LogLevel::Warn,
                    format!(
                        "Low disk space in macOS VM: {free_gib} GiB free (recommended >= {MIN_GUEST_FREE_GIB} GiB for Bazel iOS builds)."
                    ),
                );
            }

            let bin_expr = if self.binary == "bazel" {
                "BIN=$(command -v bazel || command -v bazelisk || true); if [ -z \"$BIN\" ]; then echo 'bazel not found in VM' >&2; exit 127; fi; \"$BIN\"".to_owned()
            } else {
                shell_quote(&self.binary)
            };
            let cache_flag = if has_flag_prefix(&req.extra_args, "--disk_cache") {
                String::new()
            } else {
                " --disk_cache=\"$HOME/kyo-bazel-cache\"".to_owned()
            };
            // Pass DEVELOPER_DIR explicitly so Bazel skips xcode-locator LaunchServices lookups,
            // which fail with -10814 on macOS 27.3 + Xcode 26.6 (`version-too-low`).
            let mut dev_flags = String::new();
            if !has_flag_prefix(&req.extra_args, "--action_env=DEVELOPER_DIR")
                && !req
                    .extra_args
                    .iter()
                    .any(|a| a.starts_with("--action_env=DEVELOPER_DIR="))
            {
                dev_flags.push_str(" --action_env=\"DEVELOPER_DIR=$KYO_DEV_DIR\"");
            }
            if !req
                .extra_args
                .iter()
                .any(|a| a.starts_with("--host_action_env=DEVELOPER_DIR="))
            {
                dev_flags.push_str(" --host_action_env=\"DEVELOPER_DIR=$KYO_DEV_DIR\"");
            }
            let mut cmd = format!(
                "{}; KYO_DEV_DIR=\"${{DEVELOPER_DIR:-$(xcode-select -p 2>/dev/null || echo /Applications/Xcode.app/Contents/Developer)}}\"; export DEVELOPER_DIR=\"$KYO_DEV_DIR\"; {bin_expr} build --show_result=10 -c {compilation_mode}{cache_flag}{dev_flags} {}",
                crate::vm::bazel_setup::GUEST_PATH_PREFIX,
                shell_quote(&target)
            );
            for extra in &req.extra_args {
                cmd.push(' ');
                cmd.push_str(&shell_quote(extra));
            }
            self.emit_log(&ctx.log_tx, LogLevel::Info, format!("$ {cmd}"));

            // Mirror remote lines into `diag_tx` so the Problems panel captures Bazel/Clang/Swift errors.
            let (fwd_tx, fwd_rx) = flume::bounded::<LogEntry>(2048);
            let out_log_tx = ctx.log_tx.clone();
            let out_diag_tx = ctx.diag_tx.clone();
            let fwd_task = tokio::spawn(async move {
                while let Ok(entry) = fwd_rx.recv_async().await {
                    if let Some(diag) = parse_compiler_line(&entry.message) {
                        let _ = out_diag_tx.try_send(diag);
                    }
                    let _ = out_log_tx.try_send(entry);
                }
            });

            let out = ctx
                .vm
                .exec_streaming(&cmd, Some(&guest_root), &env, fwd_tx, ctx.cancel.clone())
                .await;
            let _ = fwd_task.await;
            let out = out?;

            if out.exit_code == 127 {
                return Err(KyoError::Build {
                    code: "BAZEL_NOT_FOUND_IN_VM",
                    message: "bazel is not installed in the Anathema macOS VM. Open VM -> Install Bazel (or run scripts/install-bazel-ssh.sh).".to_owned(),
                    exit_code: Some(127),
                });
            }
            if out.exit_code != 0 {
                return Err(format_bazel_failure(
                    out.exit_code,
                    &out.stdout_tail,
                    &out.stderr_tail,
                ));
            }
            let rel = parse_bazel_artifact_paths(&out.stdout_tail)
                .into_iter()
                .chain(parse_bazel_artifact_paths(&out.stderr_tail))
                .next()
                .ok_or_else(|| KyoError::Build {
                    code: "BAZEL_NO_ARTIFACT",
                    message: format!(
                        "bazel finished targeting {target} without emitting an .ipa or .app path"
                    ),
                    exit_code: Some(0),
                })?;
            let guest_art = VmPath(format!(
                "{}/{}",
                guest_root.as_str().trim_end_matches('/'),
                rel.trim_start_matches('/')
            ));
            fs::create_dir_all(req.output_dir.as_path())?;
            let file_name = Path::new(&rel)
                .file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("bazel-app.ipa"));
            let dest = req.output_dir.join(file_name);
            self.emit_log(
                &ctx.log_tx,
                LogLevel::Info,
                format!("Pulling artifact {} -> {}", guest_art.as_str(), dest.to_lossy_string()),
            );
            ctx.vm
                .pull_artifact(&guest_art, &dest, ctx.cancel.clone())
                .await?;
            return Ok(if rel.ends_with(".app") {
                BuildArtifact::AppBundle {
                    path: dest,
                    bundle_id: req.manifest.bundle_id.clone(),
                }
            } else {
                BuildArtifact::Ipa {
                    path: dest,
                    bundle_id: req.manifest.bundle_id.clone(),
                }
            });
        }

        let bin = self.resolve_binary();
        let env_cwd = ctx.env.translator().host_to_env(&req.manifest.root)?;
        let mut spec = CommandSpec::new(&bin)
            .arg("build")
            .arg("--show_result=10")
            .arg("-c")
            .arg(compilation_mode)
            .arg(&target);
        spec.cwd = Some(env_cwd);
        for extra in &req.extra_args {
            spec.args.push(extra.clone());
        }

        self.emit_log(&ctx.log_tx, LogLevel::Info, format!("$ {}", spec.redacted_display()));

        let mut proc = ctx.env.spawn_streaming(spec, ctx.cancel.clone()).await?;
        let mut collected_out = String::new();
        let mut collected_err = String::new();
        while let Some(line) = proc.output_rx.recv().await {
            let (stream, text, level) = match line {
                OutputLine::Stdout(s) => {
                    collected_out.push_str(&s);
                    collected_out.push('\n');
                    (LogStreamKind::BuildStdout, s, LogLevel::Info)
                }
                OutputLine::Stderr(s) => {
                    collected_err.push_str(&s);
                    collected_err.push('\n');
                    (LogStreamKind::BuildStderr, s, LogLevel::Warn)
                }
            };
            if let Some(diag) = parse_compiler_line(&text) {
                let _ = ctx.diag_tx.try_send(diag);
            }
            let _ = ctx.log_tx.try_send(LogEntry {
                seq: self.next_seq(),
                timestamp_ms: chrono::Utc::now().timestamp_millis(),
                stream,
                level,
                process: Some("bazel".to_owned()),
                message: text,
            });
        }
        let summary = proc.wait_handle.await.map_err(|e| KyoError::Build {
            code: "BAZEL_JOIN_FAILED",
            message: e.to_string(),
            exit_code: None,
        })??;
        if summary.was_cancelled {
            return Err(KyoError::Cancelled);
        }
        if summary.exit_code != Some(0) {
            return Err(format_bazel_failure(
                summary.exit_code.unwrap_or(-1),
                &collected_out,
                &collected_err,
            ));
        }

        let rel = parse_bazel_artifact_paths(&collected_out)
            .into_iter()
            .chain(parse_bazel_artifact_paths(&collected_err))
            .next()
            .ok_or_else(|| KyoError::Build {
                code: "BAZEL_NO_ARTIFACT",
                message: format!(
                    "bazel finished targeting {target} without emitting an .ipa or .app path"
                ),
                exit_code: Some(0),
            })?;
        let built = req.manifest.root.join(&rel);
        Ok(if rel.ends_with(".app") {
            BuildArtifact::AppBundle {
                path: built,
                bundle_id: req.manifest.bundle_id.clone(),
            }
        } else {
            BuildArtifact::Ipa {
                path: built,
                bundle_id: req.manifest.bundle_id.clone(),
            }
        })
    }

    async fn clean(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<()> {
        if req.bazel_remote_in_vm {
            let (state_tx, _state_rx) = flume::bounded::<VmLifecycleState>(8);
            ctx.vm
                .ensure_running(ctx.log_tx.clone(), state_tx, ctx.cancel.clone())
                .await?;
            let guest_root = ctx
                .vm
                .sync_project_to_guest(&req.manifest.root, &req.manifest.name, ctx.cancel.clone())
                .await?;
            let cmd = format!("{}; bazel clean", crate::vm::bazel_setup::GUEST_PATH_PREFIX);
            let env = BTreeMap::new();
            let _ = ctx
                .vm
                .exec_streaming(&cmd, Some(&guest_root), &env, ctx.log_tx.clone(), ctx.cancel.clone())
                .await?;
            return Ok(());
        }
        let bin = self.resolve_binary();
        let env_cwd = ctx.env.translator().host_to_env(&req.manifest.root)?;
        let mut spec = CommandSpec::new(&bin).arg("clean");
        spec.cwd = Some(env_cwd);
        let _ = ctx
            .env
            .run_capture(spec, Duration::from_secs(30), ctx.cancel.clone())
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bazel_ipa_and_app_outputs_with_ansi() {
        let out = "\
INFO: Build completed successfully, 12 total actions
Target //App:MyApp up-to-date:
  \u{1b}[32mbazel-bin/App/MyApp.ipa\u{1b}[0m
  bazel-bin/App/Other.app
";
        let paths = parse_bazel_artifact_paths(out);
        assert_eq!(
            paths,
            vec!["bazel-bin/App/MyApp.ipa", "bazel-bin/App/Other.app"]
        );
    }

    #[test]
    fn extracts_local_path_overrides_and_validates_missing_dirs() {
        let module = r#"
bazel_dep(name = "rules_apple", repo_name = "build_bazel_rules_apple")
local_path_override(
    module_name = "rules_apple",
    path = "./build-system/bazel-rules/rules_apple",
)
local_path_override(
    module_name = "build_configuration",
    path = "./build-input/configuration-repository",
)
"#;
        let parsed = extract_local_path_overrides(module);
        assert_eq!(
            parsed,
            vec![
                ("rules_apple".to_owned(), "./build-system/bazel-rules/rules_apple".to_owned()),
                ("build_configuration".to_owned(), "./build-input/configuration-repository".to_owned()),
            ]
        );

        let tmp = tempfile::tempdir().expect("tempdir");
        fs::write(tmp.path().join("MODULE.bazel"), module).expect("write MODULE.bazel");
        fs::write(tmp.path().join(".gitmodules"), "").expect("write .gitmodules");
        // Leave submodule dir containing only `.git` pointer file to simulate empty checkout.
        let rules_dir = tmp.path().join("build-system/bazel-rules/rules_apple");
        fs::create_dir_all(&rules_dir).expect("mkdir");
        fs::write(rules_dir.join(".git"), "gitdir: ../../../.git/modules/rules_apple").expect("git");

        let err = validate_local_overrides(tmp.path()).expect_err("should fail");
        let msg = err.to_string();
        assert!(msg.contains("rules_apple"), "{msg}");
        assert!(msg.contains("build_configuration"), "{msg}");
        assert!(msg.contains("git submodule update"), "{msg}");
    }

    #[test]
    fn auto_detects_ios_application_target() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tg = tmp.path().join("Telegram");
        fs::create_dir_all(&tg).expect("mkdir");
        fs::write(
            tg.join("BUILD"),
            "ios_application(\n    name = \"Telegram\",\n    bundle_id = \"org.example\",\n)\n",
        )
        .expect("write BUILD");
        let target = resolve_bazel_target(&HostPath(tmp.path().to_path_buf()), None);
        assert_eq!(target, "//Telegram:Telegram");
        assert_eq!(
            resolve_bazel_target(&HostPath(tmp.path().to_path_buf()), Some("//Custom:App")),
            "//Custom:App"
        );
    }

    #[test]
    fn summarizes_bazel_exit_code_and_root_error() {
        assert!(explain_bazel_exit_code(37).contains("environmental"));
        let stderr = "\
\u{1b}[31mERROR:\u{1b}[0m The repository's path is \"./build-system/bazel-rules/rules_xcodeproj\" but it does not exist.
ERROR: Build did NOT complete successfully
";
        let summary = extract_bazel_error_summary("", stderr).expect("summary");
        assert!(summary.contains("rules_xcodeproj"), "{summary}");
    }
}
