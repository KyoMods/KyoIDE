use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;

use crate::build::backend::{BuildArtifact, BuildBackend, BuildContext, BuildRequest};
use crate::build::diagnostic_parser::parse_compiler_line;
use crate::error::{KyoError, KyoResult};
use crate::platform::environment::{CommandSpec, OutputLine};
use crate::types::{BuildConfiguration, BuildPhase, BuildProfile, HostPath, LogEntry, LogLevel, LogStreamKind, VmPath};
use crate::vm::controller::VmLifecycleState;
use crate::vm::ssh_client::shell_quote;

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
}

/// Extracts built `.ipa` or `.app` paths printed by `bazel build --show_result=10`.
pub fn parse_bazel_artifact_paths(output: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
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
        let target = req
            .target
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("//...");
        let compilation_mode = match req.configuration {
            BuildConfiguration::Debug => "dbg",
            BuildConfiguration::Release => "opt",
        };

        if req.bazel_remote_in_vm {
            let _ = ctx.phase_tx.send_async(BuildPhase::EnsuringVm).await;
            let (state_tx, _state_rx) = flume::bounded::<VmLifecycleState>(16);
            ctx.vm
                .ensure_running(ctx.log_tx.clone(), state_tx, ctx.cancel.clone())
                .await?;
            let _ = ctx.phase_tx.send_async(BuildPhase::SyncingProjectToVm).await;
            let guest_root = ctx
                .vm
                .sync_project_to_guest(&req.manifest.root, &req.manifest.name, ctx.cancel.clone())
                .await?;
            let bin_expr = if self.binary == "bazel" {
                "BIN=$(command -v bazel || command -v bazelisk || true); if [ -z \"$BIN\" ]; then echo 'bazel not found in VM' >&2; exit 127; fi; \"$BIN\"".to_owned()
            } else {
                shell_quote(&self.binary)
            };
            let mut cmd = format!(
                "{}; {bin_expr} build --show_result=10 -c {compilation_mode} {}",
                crate::vm::bazel_setup::GUEST_PATH_PREFIX,
                shell_quote(target)
            );
            for extra in &req.extra_args {
                cmd.push(' ');
                cmd.push_str(&shell_quote(extra));
            }
            let env = BTreeMap::new();
            let out = ctx
                .vm
                .exec_streaming(&cmd, Some(&guest_root), &env, ctx.log_tx.clone(), ctx.cancel.clone())
                .await?;
            if out.exit_code == 127 {
                return Err(KyoError::Build {
                    code: "BAZEL_NOT_FOUND_IN_VM",
                    message: "bazel is not installed in the Anathema macOS VM. Open VM -> Install Bazel (or run scripts/install-bazel-ssh.sh).".to_owned(),
                    exit_code: Some(127),
                });
            }
            if out.exit_code != 0 {
                return Err(KyoError::Build {
                    code: "BAZEL_BUILD_FAILED",
                    message: format!("bazel exited with code {}", out.exit_code),
                    exit_code: Some(out.exit_code),
                });
            }
            let rel = parse_bazel_artifact_paths(&out.stdout_tail)
                .into_iter()
                .next()
                .ok_or_else(|| KyoError::Build {
                    code: "BAZEL_NO_ARTIFACT",
                    message: "bazel finished without emitting an .ipa or .app path".to_owned(),
                    exit_code: Some(0),
                })?;
            let guest_art = VmPath(format!(
                "{}/{}",
                guest_root.as_str().trim_end_matches('/'),
                rel.trim_start_matches('/')
            ));
            fs::create_dir_all(req.output_dir.as_path())?;
            let file_name = std::path::Path::new(&rel)
                .file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("bazel-app.ipa"));
            let dest = req.output_dir.join(file_name);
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
            .arg(target);
        spec.cwd = Some(env_cwd);
        for extra in &req.extra_args {
            spec.args.push(extra.clone());
        }

        let _ = ctx.log_tx.try_send(LogEntry {
            seq: self.next_seq(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            stream: LogStreamKind::BuildStdout,
            level: LogLevel::Info,
            process: Some("bazel".to_owned()),
            message: format!("$ {}", spec.redacted_display()),
        });

        let mut proc = ctx.env.spawn_streaming(spec, ctx.cancel.clone()).await?;
        let mut collected = String::new();
        while let Some(line) = proc.output_rx.recv().await {
            let (stream, text, level) = match line {
                OutputLine::Stdout(s) => (LogStreamKind::BuildStdout, s, LogLevel::Info),
                OutputLine::Stderr(s) => (LogStreamKind::BuildStderr, s, LogLevel::Warn),
            };
            collected.push_str(&text);
            collected.push('\n');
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
            return Err(KyoError::Build {
                code: "BAZEL_BUILD_FAILED",
                message: format!("bazel exited with code {:?}", summary.exit_code),
                exit_code: summary.exit_code,
            });
        }

        let rel = parse_bazel_artifact_paths(&collected)
            .into_iter()
            .next()
            .ok_or_else(|| KyoError::Build {
                code: "BAZEL_NO_ARTIFACT",
                message: "bazel finished without emitting an .ipa or .app path".to_owned(),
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
    fn parses_bazel_ipa_and_app_outputs() {
        let out = "\
INFO: Build completed successfully, 12 total actions
Target //App:MyApp up-to-date:
  bazel-bin/App/MyApp.ipa
  bazel-bin/App/Other.app
";
        let paths = parse_bazel_artifact_paths(out);
        assert_eq!(
            paths,
            vec!["bazel-bin/App/MyApp.ipa", "bazel-bin/App/Other.app"]
        );
    }
}
