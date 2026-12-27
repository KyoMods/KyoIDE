# Anathema / macOS 27 QEMU+KVM Notes

Snapshot reference notes for Phase 5 (`src/vm/`).

- **Project:** Anathema (`summythq/anathema`) — boots the x86_64 kernel shipped inside macOS 27 Kernel Debug Kits (KDK) using the Rust UEFI bootloader `anathema-xboot`, with userspace built from the Rosetta x86_64 cryptex shared cache and AOT-recompiled binaries (`m27aot`).
- **Companion QEMU manager:** `destinal/anthem` / `anthem-qemu`.
- **Headless invocation (baseline contract):**
  - `-enable-kvm`
  - `-display none`
  - `-serial stdio`
  - `-qmp unix:<qmp_socket_path>,server,nowait`
  - `-m <memory_gb>G -smp <cpu_cores>`
  - `-nic user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:<ssh_port>-:22` (on Windows WSL2, bind `0.0.0.0` or resolve WSL2 eth0 IP if `localhostForwarding=true` is not active)
- **Shared directory transport:** Default to `SftpTarSync` over `russh` unless the guest kernel is explicitly confirmed to have a working `virtiofs` or `9p` kext.
- **Build invocation inside guest:**
  - `xcodebuild ... -sdk iphoneos CODE_SIGNING_REQUIRED=NO CODE_SIGNING_ALLOWED=NO CODE_SIGN_IDENTITY="" CONFIGURATION_BUILD_DIR=<vm_out> build`
  - Pull `.app` back to the host, pack into unsigned `.ipa`, sign on host via native `zsign`, and deploy via native `idevice`.
- **Stambha (`arm64e`):** Tracked as a future `VmBackendKind::StambhaArm64e` variant; not yet implemented.
