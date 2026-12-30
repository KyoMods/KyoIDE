use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use crate::types::{DeviceId, TaskId};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TaskSlot {
    ActiveBuild,
    ActiveDeploy,
    BuildLogWatch,
    DeviceWatch,
    SimulatorStream,
    Syslog(DeviceId),
    WdaStream,
    VmLifecycle,
    LspServer,
    WslBootstrap,
}

/// Hierarchical cancellation registry rooted at `app_root`.
/// Replacing a slot cancels its previous token automatically.
pub struct CancellationRegistry {
    app_root: CancellationToken,
    slots: Mutex<HashMap<TaskSlot, (TaskId, CancellationToken)>>,
    next_id: AtomicU64,
}

impl Default for CancellationRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationRegistry {
    pub fn new() -> Self {
        Self {
            app_root: CancellationToken::new(),
            slots: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn app_token(&self) -> CancellationToken {
        self.app_root.clone()
    }

    pub fn replace_slot(&self, slot: TaskSlot) -> (TaskId, CancellationToken) {
        let id = TaskId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let token = self.app_root.child_token();
        if let Some((_, prev)) = self.slots.lock().insert(slot, (id, token.clone())) {
            prev.cancel();
        }
        (id, token)
    }

    pub fn cancel_slot(&self, slot: &TaskSlot) -> bool {
        if let Some((_, token)) = self.slots.lock().remove(slot) {
            token.cancel();
            return true;
        }
        false
    }

    pub fn finish_slot(&self, slot: &TaskSlot, task_id: TaskId) {
        let mut guard = self.slots.lock();
        if let Some((current_id, _)) = guard.get(slot)
            && *current_id == task_id
        {
            guard.remove(slot);
        }
    }

    pub fn cancel_all(&self) {
        self.app_root.cancel();
        let drained: Vec<_> = self.slots.lock().drain().collect();
        for (_, (_, token)) in drained {
            token.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_slot_cancels_previous_token() {
        let reg = CancellationRegistry::new();
        let (id1, tok1) = reg.replace_slot(TaskSlot::ActiveBuild);
        assert!(!tok1.is_cancelled());

        let (id2, tok2) = reg.replace_slot(TaskSlot::ActiveBuild);
        assert_ne!(id1, id2);
        assert!(tok1.is_cancelled());
        assert!(!tok2.is_cancelled());

        // Finishing stale task id must not remove the new slot owner.
        reg.finish_slot(&TaskSlot::ActiveBuild, id1);
        assert!(reg.cancel_slot(&TaskSlot::ActiveBuild));
        assert!(tok2.is_cancelled());
    }

    #[test]
    fn cancel_all_propagates_to_children() {
        let reg = CancellationRegistry::new();
        let (_, tok1) = reg.replace_slot(TaskSlot::DeviceWatch);
        let (_, tok2) = reg.replace_slot(TaskSlot::Syslog(DeviceId("abc".into())));
        reg.cancel_all();
        assert!(tok1.is_cancelled());
        assert!(tok2.is_cancelled());
        assert!(reg.app_token().is_cancelled());
    }
}
