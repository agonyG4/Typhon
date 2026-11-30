//! Exact compositor BufferId ownership across primary and overlay KMS leases.
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Debug, Clone, Default)]
pub struct KmsBufferOwners(Arc<OwnerIndex>);

#[derive(Debug, Default)]
struct OwnerIndex {
    owners: Mutex<HashMap<u64, usize>>,
    live: AtomicUsize,
}

impl KmsBufferOwners {
    pub fn acquire(&self, buffer_id: u64) -> KmsBufferUse {
        let mut owners = self.0.owners.lock().unwrap_or_else(|e| e.into_inner());
        let count = owners.entry(buffer_id).or_default();
        *count = count.checked_add(1).expect("KMS owner count overflow");
        self.0.live.fetch_add(1, Ordering::Release);
        KmsBufferUse {
            owners: self.clone(),
            buffer_id,
        }
    }

    pub fn holds(&self, buffer_id: u64) -> bool {
        if self.0.live.load(Ordering::Acquire) == 0 {
            return false;
        }
        // Poisoned state cannot prove absence of ownership.
        self.0
            .owners
            .lock()
            .map_or(true, |owners| owners.contains_key(&buffer_id))
    }

    pub fn buffer_count(&self) -> usize {
        self.0.owners.lock().map_or(0, |owners| owners.len())
    }
}

#[derive(Debug)]
pub struct KmsBufferUse {
    owners: KmsBufferOwners,
    buffer_id: u64,
}

impl Drop for KmsBufferUse {
    fn drop(&mut self) {
        let mut owners = self
            .owners
            .0
            .owners
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let count = owners
            .get_mut(&self.buffer_id)
            .expect("missing KMS buffer owner");
        *count -= 1;
        if *count == 0 {
            owners.remove(&self.buffer_id);
        }
        self.owners.0.live.fetch_sub(1, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn primary_and_overlay_hold_same_buffer_until_last_owner_drops() {
        let owners = KmsBufferOwners::default();
        let primary = owners.acquire(7);
        let overlay = owners.acquire(7);
        let unrelated = owners.acquire(8);
        assert_eq!(owners.buffer_count(), 2);
        drop(primary);
        assert!(owners.holds(7));
        drop(overlay);
        assert!(!owners.holds(7));
        assert!(owners.holds(8));
        drop(unrelated);
        assert_eq!(owners.buffer_count(), 0);
    }
}
