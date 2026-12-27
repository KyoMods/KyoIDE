# KyoIDE — Project Guide

KyoIDE is a native, cross-platform (Linux & Windows) iOS IDE built in **Rust + GPUI** with zero Electron, WebView, JVM, or Python runtime dependencies. It targets fast iOS app development, jailbreak tweak engineering (`Theos` + `Logos`), signing/injection (`zsign`), native device communication (`idevice`), and headless macOS 27 builds via `QEMU + KVM + Anathema`.

See [`ARCHITECTURE.md`](ARCHITECTURE.md) for the complete technical specification, module contracts, data-flow diagrams, and implementation roadmap (Phases 1–5).

## Performance & Binary Budgets

- **Release binary:** ~30–50 MB (thin-LTO, `codegen-units = 1`, `panic = "abort"`, stripped).
- **Idle RAM:** ~60–100 MB (without a running QEMU VM).
- **UI frame budget:** 8.33 ms (120 FPS GPU rendering via GPUI).
- **Optional heavy features:** `simulator-vnc` is opt-in and disabled by default.

## Core Stack

- **UI & Rendering:** `gpui` (and `gpui_platform` if separated by the pinned Zed revision in `reference/zed_Cargo.toml`).
- **Async Runtime:** `tokio` isolated behind `GlobalTokio` (`src/app/tokio_bridge.rs`), bridged to the GPUI foreground executor via `flume` channels.
- **Editor Engine:** Custom GPUI view backed by `ropey`, incremental `tree-sitter` (Swift, ObjC, C/C++, Starlark, JSON, TOML, Bash), a two-layer `LogosScanner` overlay for `.x`/`.xm`/`.xi`/`.xmi` directives, and JSON-RPC `sourcekit-lsp` integration.
- **Native iOS Layer:** Pure-Rust `idevice` crate (`default-features = false`, `ring` TLS backend) for `usbmuxd`, `lockdownd`, iOS 17+ `CoreDeviceProxy`/`RsdHandshake` (RemoteXPC), `installation_proxy`, `syslog_relay`, `debug_proxy`, `house_arrest`, and `misagent`.
- **Signing & Injection:** Native `zsign` / `zsign.exe` subprocess wrapper, `plist` for `Info.plist` patching and `.mobileprovision` CMS XML inspection, `zip` with zip-slip checks.
- **Build Backends:** `xtool` (`xtool dev build --ipa`), `Theos` (`.deb` over SSH/port-forward and `.dylib` sideload injection via `zsign`), `AnathemaVm` (headless `QEMU + KVM` + QMP + `russh` `0.50.1`/`russh-sftp` + `xcodebuild CODE_SIGNING_REQUIRED=NO`), and `Bazel`.
- **Secrets:** `keyring` `4.2` (`default-features = false, features = ["v1"]`) + `zeroize::Zeroizing<String>`.

## Repository Layout

- `src/app/` — GPUI bootstrap, `GlobalTokio` bridge, `AppState`, actions, keymap, theme
- `src/runtime/` — `CancellationRegistry`, `LogRingBuffer` (50k cap), `EventCoalescer`
- `src/config/` — `AppConfig`, `ProjectConfig`, atomic `ConfigStore`, `KeyringSecretStore`
- `src/platform/` — `PathTranslator`, `BuildEnvironment` (`HostUnixEnvironment`, `WindowsWslEnvironment`), `ProcessSupervisor`, `WslBootstrapService`
- `src/project/` — `ProjectDetector`, `ProjectManifest`, virtualized `FileTreeIndex`, `notify` watcher
- `src/editor/` — `RopeBuffer`, `CursorSet`, `UndoStack`, `SyntaxEngine`, `LogosScanner`/`LogosSourceMap`, `EntityInputHandler`, virtualized `EditorView`
- `src/lsp/` — `SourceKitLspClient`, JSON-RPC `Content-Length` transport, `DiagnosticStore`, URI translation
- `src/build/` — `BuildBackend`, `BuildOrchestrator`, `DiagnosticParser`, and the 4 backends (`xtool`, `theos`, `anathema_vm`, `bazel`)
- `src/signing/` — `SigningEngine`, `ZsignEngine`, `IpaArchive`, `PlistPatcher`, `ProvisioningProfileInfo`
- `src/device/` — `DeviceManager`, `IdeviceManager`, `TunnelSession`, `PortForwardHandle`, `SshDebDeployer`
- `src/vm/` — `VmController`, `QemuAnathemaController`, `QmpClient`, `SharedDirTransport` (`VirtioFs` | `Plan9` | `SftpTarSync`), `SshBuildClient`, `KvmProbe`, optional `simulator_stream`
- `src/ui/` — GPUI views (`WorkspaceView`, `ToolbarView`, `SidebarTreeView`, `TabBarView`, `EditorPaneView`, `BottomPanelView`, `LogConsoleView`, modals, `StatusBarView`, `ToastHost`)
- `queries/` — Tree-sitter highlight queries
- `assets/app-icon/` — Original KyoIDE Apple Core icon (`kyoide.svg`, `kyoide-256.png`, `kyoide-512.png`)
- `scripts/wsl-exec-wrapper.sh` — POSIX wrapper for tracking and killing guest PGIDs inside WSL2
- `scripts/install-bazel-macos.sh` — Installs Bazel into `~/.local/bin/bazel` inside the Anathema macOS VM
- `scripts/install-bazel-ssh.sh` — Host helper running `install-bazel-macos.sh` over SSH
- `scripts/install-desktop-entry.sh` — Installs Linux hicolor icons and `dev.kyoide.app.desktop`
- `reference/` — Upstream reference snapshots (not compiled): `zed_Cargo.toml`, `idevice_README.md`, `zsign_help.txt`, `xtool_help.txt`, `anathema_notes.md`

## Architectural Invariants

1. **GPUI thread owns UI state:** Store UI state exclusively in `Entity<T>`. Never wrap UI state in `Arc<Mutex<...>>` or `Arc<RwLock<...>>`. Child views emit events (`EventEmitter`) instead of holding strong refs to parents.
2. **No blocking I/O on the UI thread:** Run filesystem I/O, processes, SSH, QMP, `idevice`, `zsign`, and archive operations on `GlobalTokio`. Never call Tokio-bound async primitives directly inside GPUI's `cx.spawn`; consume `flume` channels instead.
3. **Strict path domains:** Always use `HostPath`, `EnvPath`, and `VmPath` newtypes instead of raw strings. Translate `file://` URIs at the LSP boundary on Windows (`file:///C:/...` <-> `file:///mnt/c/...`).
4. **Windows USB stays native:** On Windows, `idevice` and `zsign.exe` run natively on the Windows host (talking to Apple Mobile Device Service on `127.0.0.1:27015`). Only build toolchains (`xtool`, `Theos`, `Bazel`, `sourcekit-lsp`, `qemu-system-x86_64`) run inside WSL2. No `usbipd`.
5. **Batched logs & virtualized lists:** Coalesce high-frequency streams (`syslog_relay`, compiler stdout/stderr, VM serial) every 16–33 ms (max 512 entries per batch) into bounded ring buffers. Render only the visible row range in the editor, file tree, and consoles.
6. **Clean cancellation & process trees:** Propagate `CancellationToken` through every long-running task. Kill Unix/Linux trees via `setsid` + `killpg`; kill Windows host trees via Win32 Job Objects (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) and WSL2 guest trees via `wsl-exec-wrapper.sh` + guest PGID signal. Stop QEMU gracefully via QMP (`system_powerdown` -> `quit` -> kill PGID).
7. **Secrets & safe archives:** Wrap `.p12` passwords in `zeroize::Zeroizing<String>`, store them only via `SecretStore`, redact `secret_arg_indices` in logs, and validate archive entries against zip-slip and symlink escapes. Never build shell commands by interpolating unescaped paths with `format!`.
8. **Shared dir fallback for macOS 27 VM:** Default `SharedDirTransport` to `SftpTarSync` over `russh` unless guest `virtiofs` / `9p` support is explicitly verified.
9. **Dependency hygiene:** Prefer `yaml_serde` (not archived `serde_yaml`), `russh::keys` built into `russh >= 0.50` (not `russh-keys`), `idevice` with `ring` (not `openssl`), and `keyring` `4.2` `v1` feature (not v3 feature names). Keep `src/ui/` free of direct `idevice`, `russh`, `zip`, `nix`, or `windows` imports.
10. **Error handling:** Use `KyoError` / `KyoResult<T>` (`thiserror`). Avoid `.unwrap()` / `.expect()` outside tests and initial runtime/app bootstrap.

## Platform Notes

- **Linux:** Native `/bin/sh` execution, `/dev/kvm`, `usbmuxd` socket (`/var/run/usbmuxd`), Secret Service via D-Bus.
- **Windows 11:** Headless `wsl.exe` with `CREATE_NO_WINDOW`, `.wslconfig` with `nestedVirtualization=true` and `localhostForwarding=true`, native `idevice` + `zsign.exe`, Windows Credential Manager.
- **Platform `#[cfg]` isolation:** Confine OS-specific code to `src/platform/` and `src/config/secrets.rs`.

## Development Phases

Follow the sequential phases defined in [`ARCHITECTURE.md`](ARCHITECTURE.md#9-дорожная-карта-реализации-phases-15), ensuring every phase ends with a compiling and tested binary:

1. **Phase 1:** GPUI shell, `GlobalTokio`, config/secrets, `BuildEnvironment`, `idevice` USB/Wi-Fi detection, batched `syslog_relay`
2. **Phase 2:** Custom editor (`ropey`, `tree-sitter`, `LogosScanner`), tabs, project tree, `notify` watcher, command palette
3. **Phase 3:** `zsign` signing/dylib injection, Keyring manager, `XtoolBackend`, `TheosBackend`, full `Run` pipeline & cancellation
4. **Phase 4:** `sourcekit-lsp` JSON-RPC client, URI translation, diagnostics/squiggles, completion, hover, go-to-def, `LogosSourceMap`
5. **Phase 5:** Headless Anathema QEMU/KVM VM (`QMP`, `russh`, `SharedDirTransport`), `BazelBackend`, Windows WSL2 wizard, optional `simulator-vnc`, release hardening

## Verification Commands

Once `Cargo.toml` is initialized (Phase 1+):

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo check --features simulator-vnc
cargo build --release
```

Before starting Phase 1, place upstream snapshots in `reference/` (`zed_Cargo.toml`, `idevice_README.md`, `zsign_help.txt`, `xtool_help.txt`, `anathema_notes.md`) to lock exact crate revisions, feature names, and CLI flags.
