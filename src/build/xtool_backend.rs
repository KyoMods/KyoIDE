use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use crate::build::backend::{BuildArtifact, BuildBackend, BuildContext, BuildRequest};
use crate::build::diagnostic_parser::parse_compiler_line;
use crate::error::{KyoError, KyoResult};
use crate::platform::environment::{CommandSpec, OutputLine};
use crate::types::{BuildConfiguration, BuildProfile, HostPath, LogEntry, LogLevel, LogStreamKind};

#[derive(Debug, Deserialize)]
struct XtoolManifestYaml {
    #[serde(rename = "bundleID")]
    bundle_id: Option<String>,
}

pub struct XtoolBackend {
    binary: String,
    seq: AtomicU64,
}

impl Default for XtoolBackend {
    fn default() -> Self {
        Self::new(None)
    }
}

impl XtoolBackend {
    pub fn new(configured_binary: Option<String>) -> Self {
        Self {
            binary: configured_binary
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "xtool".to_owned()),
            seq: AtomicU64::new(1),
        }
    }

    fn read_bundle_id(project_root: &Path) -> Option<String> {
        let raw = fs::read_to_string(project_root.join("xtool.yml")).ok()?;
        let parsed: XtoolManifestYaml = yaml_serde::from_str(&raw).ok()?;
        parsed.bundle_id
    }

    fn find_built_ipa(project_root: &Path) -> Option<HostPath> {
        let xtool_dir = project_root.join("xtool");
        let entries = fs::read_dir(&xtool_dir).ok()?;
        let mut best: Option<(std::time::SystemTime, HostPath)> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("ipa") {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
                    best = Some((mtime, HostPath(path)));
                }
            }
        }
        best.map(|(_, p)| p)
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }
}

#[async_trait]
impl BuildBackend for XtoolBackend {
    fn profile(&self) -> BuildProfile {
        BuildProfile::Xtool
    }

    fn display_name(&self) -> &'static str {
        "xtool (Swift)"
    }

    async fn check_ready(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<()> {
        let caps = ctx.env.probe_capabilities(ctx.cancel.clone()).await?;
        if !caps.has_xtool && self.binary == "xtool" {
            return Err(KyoError::Build {
                code: "XTOOL_NOT_FOUND",
                message: "xtool is not installed in the build environment.".to_owned(),
                exit_code: None,
            });
        }
        if !req.manifest.root.join("xtool.yml").as_path().exists() {
            return Err(KyoError::Build {
                code: "XTOOL_NO_MANIFEST",
                message: "Missing xtool.yml in project root.".to_owned(),
                exit_code: None,
            });
        }
        Ok(())
    }

    async fn build(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<BuildArtifact> {
        let env_cwd = ctx.env.translator().host_to_env(&req.manifest.root)?;
        // Uses `xtool dev build --ipa` so signing & device deploy stay unified through zsign + idevice.
        let mut spec = CommandSpec::new(&self.binary)
            .arg("dev")
            .arg("build")
            .arg("--ipa");
        spec.cwd = Some(env_cwd);
        if matches!(req.configuration, BuildConfiguration::Release) {
            spec.args.push("-c".to_owned());
            spec.args.push("release".to_owned());
        }
        for extra in &req.extra_args {
            spec.args.push(extra.clone());
        }

        let _ = ctx.log_tx.try_send(LogEntry {
            seq: self.next_seq(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            stream: LogStreamKind::BuildStdout,
            level: LogLevel::Info,
            process: Some("xtool".to_owned()),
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
                process: Some("xtool".to_owned()),
                message: text,
            });
        }

        let summary = proc.wait_handle.await.map_err(|e| KyoError::Build {
            code: "XTOOL_JOIN_FAILED",
            message: e.to_string(),
            exit_code: None,
        })??;
        if summary.was_cancelled {
            return Err(KyoError::Cancelled);
        }
        if summary.exit_code != Some(0) {
            return Err(KyoError::Build {
                code: "XTOOL_BUILD_FAILED",
                message: format!("xtool exited with code {:?}", summary.exit_code),
                exit_code: summary.exit_code,
            });
        }

        let built_ipa = Self::find_built_ipa(req.manifest.root.as_path()).ok_or_else(|| {
            KyoError::Build {
                code: "XTOOL_NO_IPA",
                message: "xtool finished without producing an .ipa under ./xtool/".to_owned(),
                exit_code: Some(0),
            }
        })?;
        fs::create_dir_all(req.output_dir.as_path())?;
        let file_name = built_ipa
            .as_path()
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("app.ipa"));
        let dest = req.output_dir.join(file_name);
        if built_ipa.as_path() != dest.as_path() {
            fs::copy(built_ipa.as_path(), dest.as_path())?;
        }

        Ok(BuildArtifact::Ipa {
            path: dest,
            bundle_id: Self::read_bundle_id(req.manifest.root.as_path())
                .or_else(|| req.manifest.bundle_id.clone()),
        })
    }

    async fn clean(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<()> {
        let env_cwd = ctx.env.translator().host_to_env(&req.manifest.root)?;
        let mut spec = CommandSpec::new("swift").arg("package").arg("clean");
        spec.cwd = Some(env_cwd);
        let _ = ctx
            .env
            .run_capture(spec, Duration::from_secs(30), ctx.cancel.clone())
            .await?;
        Ok(())
    }
}
