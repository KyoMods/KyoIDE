<p align="center">
  <img src="assets/app-icon/kyoide.svg" width="96" height="96" alt="KyoIDE Apple Core icon" />
</p>

<h1 align="center">KyoIDE</h1>

Native, cross-platform (Linux & Windows) iOS IDE built in **Rust + GPUI** without Electron, WebView, JVM, or Python runtime dependencies.

See [`ARCHITECTURE.md`](ARCHITECTURE.md) for module contracts and data-flow diagrams, and [`AGENTS.md`](AGENTS.md) for project invariants.

## Features

- **Zed-inspired GPUI workspace:** layered One Dark chrome (`#3B414D` / `#2F343E` / `#282C33`), 5 built-in dark themes (`Zed One Dark`, `Linear`, `Ayu Dark`, `Tokyo Night`, `Gruvbox Dark`), seamless active tabs, compact `23px` virtualized file tree with indent guides and language-tinted dots, keyboard-navigable Quick Open (`Ctrl+P`), collapsible sidebar (`Ctrl+B`) and bottom dock (`Ctrl+J`), and a dedicated **Settings** window (`Ctrl+,`).
- **Bundled typography (Latin + Cyrillic, SIL OFL 1.1):** **IBM Plex Sans** (Zed `.ZedSans` default), **Lilex** (Zed `.ZedMono` default with `calt`/`liga` ligatures), **Onest**, **Adwaita Sans**, and **Adwaita Mono** — no external font install required.
- **Custom code editor:** `ropey` buffer, incremental `tree-sitter` (Swift, ObjC, C/C++, Starlark, JSON, TOML, Bash), `LogosScanner` overlay for `.x`/`.xm`/`.xi`/`.xmi`, IME (`EntityInputHandler`), persistent inline diagnostics, wavy underlines, cursor-anchored completion, debounced mouse hover, `Ctrl+F` find, `Ctrl+/` comment toggle, `Shift+Alt+F` format, and `format_on_save`.
- **Hybrid LSP engine:** zero-dependency built-in fallback (`kyo-builtin-lsp`) for JSON/TOML/delimiter diagnostics, Logos/Swift/Bazel completion, hover, and in-file go-to-definition, plus lazy spawning of 13 external language servers (`sourcekit-lsp`, `clangd`, `rust-analyzer`, `starpls`, `bash-language-server`, `taplo`, `vscode-json-language-server`, `yaml-language-server`, `pyright`/`pylsp`, `typescript-language-server`, `gopls`, `zls`, `lua-language-server`).
- **Native iOS communication:** pure-Rust `idevice` (`ring` TLS) for USB/Wi-Fi detection, iOS 17+ RemoteXPC tunnels, `.ipa` install, app launch, port forwarding, and batched `syslog_relay` (accessible from both the project dock and the Welcome Devices screen).
- **Signing & injection:** `zsign` wrapper, `Info.plist` patching, `.mobileprovision` inspection, OS Keyring password storage (`zeroize::Zeroizing<String>`), and zip-slip-checked archive handling.
- **Build backends:** `xtool`, `Theos` (`.deb` over SSH and `.dylib` sideload injection), headless **Anathema QEMU/KVM** macOS VM (`QMP`, `russh`, VNC setup viewer, interactive PTY SSH tab, Xcode `.xip` installer), and `Bazel` (local or remote in VM).
- **Headless MCP server:** `kyo-ide --mcp` (stdio JSON-RPC `2024-11-05`).

## Keybindings

| Shortcut | Action |
| --- | --- |
| `Ctrl+P` / `Ctrl+Shift+P` | Quick Open files (`↑↓`, `Enter`, `Esc`) |
| `Ctrl+B` | Toggle project sidebar |
| `Ctrl+J` | Toggle bottom dock |
| `Ctrl+,` | Open dedicated Settings window |
| `Ctrl+R` / `Ctrl+.` | Run / Stop active build or deploy |
| `Ctrl+S` | Save file (with optional `format_on_save`) |
| `Ctrl+Shift+L` | Toggle iPhone `syslog_relay` |
| `Ctrl+Shift+N` / `Ctrl+O` | New project / Open folder |
| `Ctrl+F` / `Ctrl+/` / `Ctrl+D` | Find / Toggle comment / Select word |
| `F12` / `Shift+Alt+F` | Go to definition / Format document |

## Build & Run

```bash
cargo clippy --all-targets -- -D warnings
cargo check --features simulator-vnc
cargo test
cargo build --release
./target/release/kyo-ide
```

### Platform Status

- **Linux (`x86_64`):** actively built and tested with Vulkan/Wayland/X11, `/dev/kvm`, `usbmuxd`, and `zsign`.
- **Windows (`x86_64`):** WSL2 backend, Job Objects, `zsign.exe`, and native `idevice` code paths are implemented behind `#[cfg(windows)]`, but Windows builds have not yet been verified on CI or Windows 11 hardware.

## Linux Desktop Entry & Icon

```bash
./scripts/install-desktop-entry.sh
```

## Install Bazel in the Anathema VM

```bash
./scripts/install-bazel-ssh.sh <ssh_user> 2222 ~/.config/kyoide/vm/id_ed25519
```

The same installer is available inside the IDE under **VM → Install Bazel** and **Copy Bazel cmd**.

## License

Licensed under the **GNU Affero General Public License v3.0** ([`LICENSE`](LICENSE)). Third-party bundled font licenses remain in [`assets/fonts/`](assets/fonts/) and vendored `zsign` keeps its MIT license in [`vendor/czsign/zsign/LICENSE`](vendor/czsign/zsign/LICENSE).
