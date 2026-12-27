use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::platform::environment::{BuildEnvironment, CommandSpec, EnvCapabilities};
use crate::vm::controller::KvmProbeResult;

/// Pure evaluator converting probed capabilities into a structured `KvmProbeResult`.
pub fn evaluate_kvm_capabilities(caps: &EnvCapabilities) -> KyoResult<KvmProbeResult> {
    if !caps.has_kvm {
        return Err(KyoError::Vm {
            code: "VM_NO_KVM",
            message: format!("/dev/kvm is missing in {}", caps.os_label),
        });
    }
    if !caps.kvm_writable {
        return Err(KyoError::Vm {
            code: "VM_KVM_PERMISSION",
            message: format!(
                "/dev/kvm exists in {} but is not read/write accessible",
                caps.os_label
            ),
        });
    }
    Ok(KvmProbeResult {
        has_kvm: true,
        kvm_writable: true,
        detail: format!("KVM ready in {}", caps.os_label),
        remediation: None,
    })
}

pub async fn probe_kvm(
    env: &dyn BuildEnvironment,
    cancel: CancellationToken,
) -> KyoResult<KvmProbeResult> {
    let caps = env.probe_capabilities(cancel.clone()).await?;
    let mut result = evaluate_kvm_capabilities(&caps)?;
    // Best-effort CPU feature check without failing if /proc/cpuinfo is unreadable.
    if let Ok((0, out, _)) = env
        .run_capture(
            CommandSpec::new("sh")
                .arg("-c")
                .arg("grep -m1 -oE 'vmx|svm' /proc/cpuinfo 2>/dev/null || true"),
            std::time::Duration::from_secs(3),
            cancel,
        )
        .await
    {
        let flag = out.trim();
        if !flag.is_empty() {
            result.detail = format!("{} ({flag})", result.detail);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_missing_readonly_and_ready_kvm() {
        let missing = EnvCapabilities {
            os_label: "linux-host".to_owned(),
            has_kvm: false,
            kvm_writable: false,
            ..Default::default()
        };
        let err = evaluate_kvm_capabilities(&missing).expect_err("must reject missing kvm");
        assert!(matches!(err, KyoError::Vm { code: "VM_NO_KVM", .. }));

        let ro = EnvCapabilities {
            os_label: "linux-host".to_owned(),
            has_kvm: true,
            kvm_writable: false,
            ..Default::default()
        };
        let err = evaluate_kvm_capabilities(&ro).expect_err("must reject read-only kvm");
        assert!(matches!(
            err,
            KyoError::Vm {
                code: "VM_KVM_PERMISSION",
                ..
            }
        ));

        let ok = EnvCapabilities {
            os_label: "linux-host".to_owned(),
            has_kvm: true,
            kvm_writable: true,
            ..Default::default()
        };
        let res = evaluate_kvm_capabilities(&ok).expect("kvm ready");
        assert!(res.has_kvm && res.kvm_writable);
    }
}
