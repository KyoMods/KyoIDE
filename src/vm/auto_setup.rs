use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{KyoError, KyoResult};
use crate::types::HostPath;
use crate::vm::controller::{
    AnathemaVmConfig, MIN_VM_CORES, MIN_VM_DISK_GB, MIN_VM_MEMORY_GB, RECOMMENDED_VM_DISK_GB,
    SharedDirTransport, VmBackendKind,
};

#[derive(Debug, Clone)]
pub struct AutoSetupReport {
    pub config: AnathemaVmConfig,
    pub found_qemu: bool,
    pub found_firmware: bool,
    pub found_disk_image: bool,
    pub generated_ssh_key: bool,
    pub ssh_pubkey: Option<String>,
    pub notes: Vec<String>,
}

pub fn vm_storage_dir(config_dir: &HostPath) -> HostPath {
    config_dir.join("vm")
}

/// Checks Anathema-specific firmware locations first, then standard system EDK2/OVMF paths.
pub fn detect_firmware_pair() -> Option<(PathBuf, Option<PathBuf>)> {
    let mut candidates: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    if let Some(user_dirs) = directories::UserDirs::new() {
        let home = user_dirs.home_dir();
        for rel in [
            ".local/share/kyoide/vm/anathema-xboot.fd",
            ".anthem/anathema-xboot.fd",
            "anathema/anathema-xboot.fd",
        ] {
            candidates.push((home.join(rel), None));
        }
    }
    candidates.extend([
        (
            PathBuf::from("/usr/share/edk2/x64/OVMF_CODE.4m.fd"),
            Some(PathBuf::from("/usr/share/edk2/x64/OVMF_VARS.4m.fd")),
        ),
        (
            PathBuf::from("/usr/share/edk2/OVMF_CODE_4M.fd"),
            Some(PathBuf::from("/usr/share/edk2/OVMF_VARS_4M.fd")),
        ),
        (
            PathBuf::from("/usr/share/OVMF/OVMF_CODE_4M.fd"),
            Some(PathBuf::from("/usr/share/OVMF/OVMF_VARS_4M.fd")),
        ),
        (
            PathBuf::from("/usr/share/OVMF/OVMF_CODE.fd"),
            Some(PathBuf::from("/usr/share/OVMF/OVMF_VARS.fd")),
        ),
        (PathBuf::from("/usr/share/qemu/OVMF.fd"), None),
    ]);

    for (code, vars) in candidates {
        if code.is_file() {
            let vars_ok = vars.filter(|p| p.is_file());
            return Some((code, vars_ok));
        }
    }
    None
}

/// Scans standard VM and download directories (depth <= 2) for a `.qcow2` disk image,
/// preferring filenames referencing `anathema` or `macos`.
pub fn detect_disk_image(config_dir: &HostPath) -> Option<PathBuf> {
    let mut roots = vec![vm_storage_dir(config_dir).0];
    if let Some(user_dirs) = directories::UserDirs::new() {
        let home = user_dirs.home_dir();
        for rel in [".anthem", "anathema", "VMs", "Downloads", "Загрузки"] {
            roots.push(home.join(rel));
        }
    }
    detect_disk_image_in_roots(&roots)
}

pub fn detect_disk_image_in_roots(roots: &[PathBuf]) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    for root in roots {
        scan_qcow2(root, 2, &mut found);
    }
    found.sort_by_key(|p| {
        let name = p
            .file_name()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let rank = if name.contains("anathema") || name.contains("macos") {
            0
        } else {
            1
        };
        (rank, name)
    });
    found.into_iter().next()
}

fn scan_qcow2(dir: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if name.contains("installer") {
                continue;
            }
            let is_disk = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("qcow2"))
                || name == "macos27.img";
            if is_disk {
                out.push(path);
            }
        } else if depth > 0 && path.is_dir() {
            scan_qcow2(&path, depth - 1, out);
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HostHardware {
    pub cpu_cores: u32,
    pub memory_gb: u32,
}

pub fn detect_host_hardware() -> HostHardware {
    let cpu_cores = std::thread::available_parallelism().map_or(4, |n| n.get() as u32);
    let mut memory_gb = 16u32;
    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo")
        && let Some(line) = meminfo.lines().find(|l| l.starts_with("MemTotal:"))
        && let Some(kb_str) = line.split_whitespace().nth(1)
        && let Ok(kb) = kb_str.parse::<u64>()
    {
        memory_gb = ((kb / (1024 * 1024)) as u32).max(1);
    }
    HostHardware {
        cpu_cores,
        memory_gb,
    }
}

/// Returns recommended `(cpu_cores, memory_gb, disk_gb)` respecting Anathema + Xcode minimums
/// (`4 vCPU`, `8 GB RAM`, `64 GB disk`; recommended `6–8 vCPU`, `16 GB RAM`, `100 GB disk`).
pub fn recommended_cpu_ram() -> (u32, u32) {
    let host = detect_host_hardware();
    let cores = (host.cpu_cores / 2).clamp(MIN_VM_CORES.min(host.cpu_cores), 8);
    let mem_gb = (host.memory_gb / 2).clamp(MIN_VM_MEMORY_GB, 16);
    (cores, mem_gb)
}

/// Creates a sparse target disk image at `<vm_dir>/macos27.qcow2` (via `qemu-img` if installed)
/// or a pure-Rust sparse raw disk `<vm_dir>/macos27.img` (takes 0 bytes on disk immediately).
pub fn create_qcow2_image(vm_dir: &HostPath, size_gb: u32) -> KyoResult<HostPath> {
    let effective_gb = size_gb.max(MIN_VM_DISK_GB);
    fs::create_dir_all(vm_dir.as_path())?;
    if which::which("qemu-img").is_ok() {
        let image_path = vm_dir.join("macos27.qcow2");
        let status = Command::new("qemu-img")
            .arg("create")
            .arg("-f")
            .arg("qcow2")
            .arg(image_path.as_path())
            .arg(format!("{effective_gb}G"))
            .status()
            .map_err(|e| KyoError::Vm {
                code: "VM_QEMU_IMG_FAILED",
                message: format!("qemu-img failed: {e}"),
            })?;
        if !status.success() {
            return Err(KyoError::Vm {
                code: "VM_QEMU_IMG_FAILED",
                message: format!("qemu-img exited with status {status}"),
            });
        }
        return Ok(image_path);
    }

    // Fallback without qemu-img: sparse raw disk image (allocates blocks lazily).
    let raw_path = vm_dir.join("macos27.img");
    if raw_path.as_path().exists() {
        return Ok(raw_path);
    }
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(raw_path.as_path())?;
    let bytes = u64::from(effective_gb) * 1024 * 1024 * 1024;
    file.set_len(bytes)?;
    Ok(raw_path)
}

/// Ensures an Ed25519 SSH keypair exists under `vm_dir` without prompting or overwriting.
pub fn ensure_ed25519_keypair(vm_dir: &HostPath) -> KyoResult<(HostPath, Option<String>, bool)> {
    fs::create_dir_all(vm_dir.as_path())?;
    let key_path = vm_dir.join("id_ed25519");
    let pub_path = vm_dir.join("id_ed25519.pub");

    if key_path.as_path().is_file() {
        let pubkey = fs::read_to_string(pub_path.as_path())
            .ok()
            .map(|s| s.trim().to_owned());
        return Ok((key_path, pubkey, false));
    }

    let status = Command::new("ssh-keygen")
        .arg("-q")
        .arg("-t")
        .arg("ed25519")
        .arg("-N")
        .arg("")
        .arg("-C")
        .arg("kyoide-anathema")
        .arg("-f")
        .arg(key_path.as_path())
        .status()
        .map_err(|e| KyoError::Vm {
            code: "VM_SSH_KEYGEN_FAILED",
            message: format!("ssh-keygen failed: {e}"),
        })?;
    if !status.success() {
        return Err(KyoError::Vm {
            code: "VM_SSH_KEYGEN_FAILED",
            message: format!("ssh-keygen exited with status {status}"),
        });
    }
    let pubkey = fs::read_to_string(pub_path.as_path())
        .ok()
        .map(|s| s.trim().to_owned());
    Ok((key_path, pubkey, true))
}

/// Automatically discovers QEMU, UEFI firmware (+ writable VARS copy), disk image,
/// and provisions an Ed25519 SSH keypair inside `<config_dir>/vm`.
pub fn run_auto_setup(
    config_dir: &HostPath,
    existing: Option<&AnathemaVmConfig>,
) -> KyoResult<AutoSetupReport> {
    let vm_dir = vm_storage_dir(config_dir);
    fs::create_dir_all(vm_dir.as_path())?;

    let (rec_cores, rec_ram) = recommended_cpu_ram();
    let mut cfg = existing.cloned().unwrap_or_default();
    let mut notes = Vec::new();
    normalize_guest_workspace_root(&mut cfg);

    cfg.backend = VmBackendKind::AnathemaX86_64Kvm;
    cfg.shared_dir_transport = SharedDirTransport::SftpTarSync;
    if existing.is_none() {
        cfg.cpu_cores = rec_cores;
        cfg.memory_gb = rec_ram;
        cfg.disk_size_gb = RECOMMENDED_VM_DISK_GB;
    } else {
        cfg.cpu_cores = cfg.cpu_cores.max(MIN_VM_CORES);
        cfg.memory_gb = cfg.memory_gb.max(MIN_VM_MEMORY_GB);
        cfg.disk_size_gb = cfg.disk_size_gb.max(MIN_VM_DISK_GB);
    }

    let found_qemu = if which::which("anthem-qemu").is_ok() {
        cfg.qemu_binary = "anthem-qemu".to_owned();
        true
    } else if which::which(&cfg.qemu_binary).is_ok() {
        true
    } else if which::which("qemu-system-x86_64").is_ok() {
        cfg.qemu_binary = "qemu-system-x86_64".to_owned();
        true
    } else {
        notes.push("qemu-system-x86_64 not found in PATH.".to_owned());
        false
    };

    let mut found_firmware =
        !cfg.uefi_firmware_path.is_empty() && Path::new(&cfg.uefi_firmware_path).is_file();
    if !found_firmware
        && let Some((code, vars_opt)) = detect_firmware_pair()
    {
        cfg.uefi_firmware_path = code.to_string_lossy().into_owned();
        found_firmware = true;
        if let Some(vars_src) = vars_opt {
            let vars_dst = vm_dir.join("OVMF_VARS.fd");
            if !vars_dst.as_path().exists() {
                let _ = fs::copy(&vars_src, vars_dst.as_path());
            }
            if vars_dst.as_path().is_file() {
                cfg.efi_vars_path = Some(vars_dst.to_lossy_string());
            }
        }
        notes.push(format!("Firmware: {}", cfg.uefi_firmware_path));
    } else if !found_firmware {
        notes.push("No OVMF or anathema-xboot.fd firmware found.".to_owned());
    }

    let mut found_disk_image =
        !cfg.disk_image_path.is_empty() && Path::new(&cfg.disk_image_path).is_file();
    if !found_disk_image
        && let Some(img) = detect_disk_image(config_dir)
    {
        cfg.disk_image_path = img.to_string_lossy().into_owned();
        found_disk_image = true;
        notes.push(format!("Disk image: {}", cfg.disk_image_path));
    } else if !found_disk_image {
        notes.push("No target disk image yet — click Download Anathema or Create image.".to_owned());
    }

    let existing_installer = vm_dir.join("anathema-online-installer.img");
    if cfg.installer_image_path.is_none() && existing_installer.as_path().is_file() {
        cfg.installer_image_path = Some(existing_installer.to_lossy_string());
    }

    let (ssh_key, ssh_pubkey, generated_ssh_key) = match ensure_ed25519_keypair(&vm_dir) {
        Ok(res) => res,
        Err(err) => {
            notes.push(err.to_string());
            (cfg.ssh_key_host_path.clone(), None, false)
        }
    };
    cfg.ssh_key_host_path = ssh_key;
    if generated_ssh_key {
        notes.push("Generated Ed25519 SSH keypair.".to_owned());
    }

    Ok(AutoSetupReport {
        config: cfg,
        found_qemu,
        found_firmware,
        found_disk_image,
        generated_ssh_key,
        ssh_pubkey,
        notes,
    })
}

pub fn normalize_guest_workspace_root(cfg: &mut AnathemaVmConfig) -> bool {
    let user = cfg.ssh_user.trim();
    if user.is_empty() || user == "builder" {
        return false;
    }
    if cfg.guest_workspace_root.as_str() == "/Users/builder/KyoWorkspace" {
        cfg.guest_workspace_root = crate::types::VmPath(format!("/Users/{user}/KyoWorkspace"));
        return true;
    }
    false
}

pub fn vm_config_is_bootable(cfg: &AnathemaVmConfig) -> bool {
    !cfg.uefi_firmware_path.trim().is_empty()
        && Path::new(&cfg.uefi_firmware_path).is_file()
        && !cfg.disk_image_path.trim().is_empty()
        && Path::new(&cfg.disk_image_path).is_file()
        && !cfg.ssh_key_host_path.as_path().as_os_str().is_empty()
        && cfg.ssh_key_host_path.as_path().is_file()
}

/// Fast non-blocking check whether a QEMU VM process is currently listening
/// on its local VNC or SSH forwarded port (survives IDE restarts).
pub fn is_local_port_open(port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_anathema_or_macos_qcow2_image() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = dir.path().join("ubuntu.qcow2");
        let b = dir.path().join("macos27-anathema.qcow2");
        fs::write(&a, b"").expect("write");
        fs::write(&b, b"").expect("write");

        let picked = detect_disk_image_in_roots(&[dir.path().to_path_buf()]).expect("found");
        assert_eq!(picked, b);
    }

    #[test]
    fn recommended_resources_stay_within_sane_bounds() {
        let (cores, ram) = recommended_cpu_ram();
        assert!((2..=8).contains(&cores));
        assert!((MIN_VM_MEMORY_GB..=16).contains(&ram));
        const { assert!(RECOMMENDED_VM_DISK_GB >= MIN_VM_DISK_GB) };
    }
}
