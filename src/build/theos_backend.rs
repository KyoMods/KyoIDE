use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;

use crate::build::backend::{
    BuildArtifact, BuildBackend, BuildContext, BuildRequest, TheosDeployMode,
};
use crate::build::diagnostic_parser::parse_compiler_line;
use crate::error::{KyoError, KyoResult};
use crate::platform::environment::{CommandSpec, OutputLine};
use crate::types::{BuildProfile, HostPath, LogEntry, LogLevel, LogStreamKind};

pub struct TheosBackend {
    theos_path: Option<String>,
    seq: AtomicU64,
}

impl Default for TheosBackend {
    fn default() -> Self {
        Self::new(None)
    }
}

impl TheosBackend {
    pub fn new(theos_path: Option<String>) -> Self {
        Self {
            theos_path: theos_path.filter(|s| !s.trim().is_empty()),
            seq: AtomicU64::new(1),
        }
    }

    fn parse_control_package_id(root: &Path) -> Option<String> {
        let content = fs::read_to_string(root.join("control")).ok()?;
        content
            .lines()
            .find_map(|line| line.strip_prefix("Package:").map(|v| v.trim().to_owned()))
    }

    fn find_newest_by_ext(dir: &Path, ext: &str) -> Option<HostPath> {
        let mut best: Option<(std::time::SystemTime, HostPath)> = None;
        fn walk(dir: &Path, ext: &str, depth: usize, best: &mut Option<(std::time::SystemTime, HostPath)>) {
            if depth > 6 {
                return;
            }
            let Ok(rd) = fs::read_dir(dir) else {
                return;
            };
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    walk(&p, ext, depth + 1, best);
                } else if p.extension().and_then(|e| e.to_str()) == Some(ext) {
                    let mtime = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::UNIX_EPOCH);
                    if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
                        *best = Some((mtime, HostPath(p)));
                    }
                }
            }
        }
        walk(dir, ext, 0, &mut best);
        best.map(|(_, p)| p)
    }

    fn has_local_theos(root: &Path) -> bool {
        root.join(".theos/makefiles/common.mk").exists()
    }

    fn parse_relative_data_dir(root: &Path) -> Option<String> {
        let raw = fs::read_to_string(root.join("Makefile")).ok()?;
        raw.lines().find_map(|line| {
            let trimmed = line.trim();
            let rest = trimmed.strip_prefix("_THEOS_RELATIVE_DATA_DIR")?;
            let val = rest
                .trim_start()
                .strip_prefix(":=")
                .or_else(|| rest.trim_start().strip_prefix('?').and_then(|s| s.strip_prefix('=')))
                .or_else(|| rest.trim_start().strip_prefix('='))?
                .trim();
            (!val.is_empty()).then(|| val.to_owned())
        })
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }
}

#[async_trait]
impl BuildBackend for TheosBackend {
    fn profile(&self) -> BuildProfile {
        BuildProfile::Theos
    }

    fn display_name(&self) -> &'static str {
        "Theos (Tweak)"
    }

    async fn check_ready(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<()> {
        let caps = ctx.env.probe_capabilities(ctx.cancel.clone()).await?;
        let local_theos = Self::has_local_theos(req.manifest.root.as_path());
        if !caps.has_theos && self.theos_path.is_none() && !local_theos {
            return Err(KyoError::Build {
                code: "THEOS_NOT_FOUND",
                message: "Theos toolchain not found. Set THEOS path in Settings.".to_owned(),
                exit_code: None,
            });
        }
        if !req.manifest.root.join("Makefile").as_path().exists() {
            return Err(KyoError::Build {
                code: "THEOS_NO_MAKEFILE",
                message: "Missing Makefile in Theos project root.".to_owned(),
                exit_code: None,
            });
        }
        Ok(())
    }

    async fn build(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<BuildArtifact> {
        let mode = req.theos_mode.clone().unwrap_or(TheosDeployMode::JailbrokenDeb {
            use_rootless_scheme: true,
            respring_command: Some("sbreload".to_owned()),
        });
        let env_cwd = ctx.env.translator().host_to_env(&req.manifest.root)?;
        let mut spec = CommandSpec::new("make");
        let env_cwd_str = env_cwd.as_str().to_owned();
        spec.cwd = Some(env_cwd);
        if let Some(theos) = &self.theos_path {
            spec.env.insert("THEOS".to_owned(), theos.clone());
        } else if Self::has_local_theos(req.manifest.root.as_path()) {
            spec.env
                .insert("THEOS".to_owned(), format!("{env_cwd_str}/.theos"));
        }

        match &mode {
            TheosDeployMode::JailbrokenDeb {
                use_rootless_scheme, ..
            } => {
                if *use_rootless_scheme {
                    spec.arg_ref_push("THEOS_PACKAGE_SCHEME=rootless");
                }
                spec.args.push("package".to_owned());
                spec.args.push("FINALPACKAGE=1".to_owned());
            }
            TheosDeployMode::JailedSideloadInject { .. } => {
                spec.args.push("all".to_owned());
            }
        }
        for extra in &req.extra_args {
            spec.args.push(extra.clone());
        }

        let _ = ctx.log_tx.try_send(LogEntry {
            seq: self.next_seq(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            stream: LogStreamKind::BuildStdout,
            level: LogLevel::Info,
            process: Some("theos".to_owned()),
            message: format!("$ {}", spec.redacted_display()),
        });

        let mut proc = ctx.env.spawn_streaming(spec, ctx.cancel.clone()).await?;
        while let Some(line) = proc.output_rx.recv().await {
            let (stream, text, level) = match line {
                OutputLine::Stdout(s) => (LogStreamKind::BuildStdout, s, LogLevel::Info),
                OutputLine::Stderr(s) => (LogStreamKind::BuildStderr, s, LogLevel::Warn),
            };
            if let Some(diag) = parse_compiler_line(&text) {
                let _ = ctx.diag_tx.try_send(diag);
            }
            let _ = ctx.log_tx.try_send(LogEntry {
                seq: self.next_seq(),
                timestamp_ms: chrono::Utc::now().timestamp_millis(),
                stream,
                level,
                process: Some("theos".to_owned()),
                message: text,
            });
        }

        let summary = proc.wait_handle.await.map_err(|e| KyoError::Build {
            code: "THEOS_JOIN_FAILED",
            message: e.to_string(),
            exit_code: None,
        })??;
        if summary.was_cancelled {
            return Err(KyoError::Cancelled);
        }
        if summary.exit_code != Some(0) {
            return Err(KyoError::Build {
                code: "THEOS_BUILD_FAILED",
                message: format!("make exited with code {:?}", summary.exit_code),
                exit_code: summary.exit_code,
            });
        }

        fs::create_dir_all(req.output_dir.as_path())?;
        match mode {
            TheosDeployMode::JailbrokenDeb { .. } => {
                let deb = Self::find_newest_by_ext(
                    &req.manifest.root.as_path().join("packages"),
                    "deb",
                )
                .ok_or_else(|| KyoError::Build {
                    code: "THEOS_NO_DEB",
                    message: "No .deb artifact found under ./packages/".to_owned(),
                    exit_code: Some(0),
                })?;
                Ok(BuildArtifact::Deb {
                    path: deb,
                    package_id: Self::parse_control_package_id(req.manifest.root.as_path()),
                })
            }
            inject_plan @ TheosDeployMode::JailedSideloadInject { .. } => {
                let root = req.manifest.root.as_path();
                let mut search_dirs = Vec::with_capacity(2);
                if let Some(rel) = Self::parse_relative_data_dir(root) {
                    search_dirs.push(root.join(rel).join("obj"));
                }
                search_dirs.push(root.join(".theos").join("obj"));
                let dylib = search_dirs
                    .iter()
                    .find_map(|dir| Self::find_newest_by_ext(dir, "dylib"))
                    .ok_or_else(|| KyoError::Build {
                        code: "THEOS_NO_DYLIB",
                        message: "No .dylib artifact found under Theos obj/ directory.".to_owned(),
                        exit_code: Some(0),
                    })?;
                Ok(BuildArtifact::Dylib {
                    path: dylib,
                    inject_plan,
                })
            }
        }
    }

    async fn clean(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<()> {
        let env_cwd = ctx.env.translator().host_to_env(&req.manifest.root)?;
        let mut spec = CommandSpec::new("make").arg("clean");
        spec.cwd = Some(env_cwd);
        let _ = ctx
            .env
            .run_capture(spec, Duration::from_secs(30), ctx.cancel.clone())
            .await?;
        Ok(())
    }
}

trait PushExt {
    fn arg_ref_push(&mut self, value: &str);
}

impl PushExt for CommandSpec {
    fn arg_ref_push(&mut self, value: &str) {
        self.args.push(value.to_owned());
    }
}
