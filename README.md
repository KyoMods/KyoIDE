<p align="center">
  <img src="assets/app-icon/kyoide.svg" width="96" height="96" alt="KyoIDE Apple Core icon" />
</p>

<h1 align="center">KyoIDE</h1>

Native, cross-platform (Linux & Windows) iOS IDE built in **Rust + GPUI** without Electron, WebView, JVM, or Python runtime dependencies.

See [`ARCHITECTURE.md`](ARCHITECTURE.md) for module contracts and data-flow diagrams, and [`AGENTS.md`](AGENTS.md) for project invariants.

## What's Inside

- **GPUI code editor:** `ropey` buffer, incremental `tree-sitter` (Swift, ObjC, C/C++, Starlark, JSON, TOML, Bash), `LogosScanner` overlay for `.x`/`.xm`/`.xi`/`.xmi`, Zed-style single-pass line shaping, IME (`EntityInputHandler`), diagnostics, completion, hover, and go-to-definition via `sourcekit-lsp`.
- **Native iOS communication:** pure-Rust `idevice` (`ring` TLS) for USB/Wi-Fi detection, iOS 17+ RemoteXPC tunnels, `.ipa` install, app launch, port forwarding, and batched `syslog_relay`.
- **Signing & injection:** `zsign` wrapper, `Info.plist` patching, `.mobileprovision` inspection, Keyring password storage, and safe zip-slip-checked archive handling.
- **Build backends:** `xtool`, `Theos` (`.deb` over SSH and `.dylib` injection), headless **Anathema QEMU/KVM** macOS VM (`QMP`, `russh`, VNC setup viewer, interactive PTY SSH tab, Xcode `.xip` installer), and `Bazel` (local or remote in VM).
- **Headless MCP server:** `kyo-ide --mcp` (stdio JSON-RPC `2024-11-05`).

## Build & Run

```bash
cargo test
cargo check --features simulator-vnc
cargo build --release
./target/release/kyo-ide
```

## Linux Desktop Entry & Icon

Install the Apple Core SVG/PNG icons into `~/.local/share/icons/hicolor` and register `dev.kyoide.app.desktop`:

```bash
./scripts/install-desktop-entry.sh
```

## Install Bazel in the Anathema VM

```bash
./scripts/install-bazel-ssh.sh <ssh_user> 2222 ~/.config/kyoide/vm/id_ed25519
```

The same installer is available inside the IDE under **VM → Install Bazel** and **Copy Bazel cmd**.

## App Icon

The original **Apple Core** app icon is stored verbatim in [`assets/app-icon/kyoide.svg`](assets/app-icon/kyoide.svg) alongside rasterized `256×256` and `512×512` PNGs used for GPUI rendering and desktop integration.
