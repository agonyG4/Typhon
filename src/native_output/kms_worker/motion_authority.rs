//! Revocable, one-use authorization for a cursor motion publication.
//! The successful claim is the admission linearization point, not a
//! cancellation mechanism for a DRM ioctl already admitted.
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MotionPermit(u64);

#[derive(Debug, Default)]
pub(super) struct MotionAuthority {
    // Even: revoked/consumed. Odd: available. Saturation permanently
    // disarms the authority instead of risking an ABA after wraparound.
    generation: AtomicU64,
}

impl MotionAuthority {
    pub(super) fn revoke(&self) -> u64 {
        self.generation
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
                Some(old.saturating_add(2) & !1)
            })
            .map(|old| old.saturating_add(2) & !1)
            .unwrap()
    }

    // A producer may publish only against the generation it reserved
    // before constructing the snapshot. A concurrent revocation wins.
    pub(super) fn grant(&self, revoked_generation: u64) -> Option<MotionPermit> {
        if revoked_generation & 1 != 0 || revoked_generation >= u64::MAX - 1 {
            return None;
        }
        let active = revoked_generation + 1;
        self.generation
            .compare_exchange(
                revoked_generation,
                active,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()
            .map(|_| MotionPermit(active))
    }

    pub(super) fn is_reserved(&self, generation: u64) -> bool {
        generation & 1 == 0 && self.generation.load(Ordering::Acquire) == generation
    }

    pub(super) fn available(&self) -> Option<MotionPermit> {
        let generation = self.generation.load(Ordering::Acquire);
        (generation & 1 != 0).then_some(MotionPermit(generation))
    }

    pub(super) fn claim(&self, permit: MotionPermit) -> bool {
        self.generation
            .compare_exchange(permit.0, permit.0 + 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revoked_permit_cannot_be_reused_or_rearmed_by_stale_writer() {
        let authority = MotionAuthority::default();
        let generation = authority.revoke();
        let permit = authority.grant(generation).unwrap();
        assert_eq!(authority.available(), Some(permit));
        let newer = authority.revoke();
        assert!(!authority.claim(permit));
        assert!(authority.grant(generation).is_none());
        let fresh = authority.grant(newer).unwrap();
        assert!(authority.claim(fresh));
        assert!(!authority.claim(fresh));
        assert!(authority.available().is_none());
    }

    #[test]
    fn only_one_consumer_can_claim_a_publication() {
        let authority = MotionAuthority::default();
        let permit = authority.grant(authority.revoke()).unwrap();
        std::thread::scope(|s| {
            let a = s.spawn(|| authority.claim(permit));
            let b = s.spawn(|| authority.claim(permit));
            assert_ne!(a.join().unwrap(), b.join().unwrap());
        });
    }

    #[test]
    fn exhausted_generation_fails_closed() {
        let authority = MotionAuthority::default();
        authority.generation.store(u64::MAX - 3, Ordering::Relaxed);
        let generation = authority.revoke();
        assert_eq!(generation, u64::MAX - 1);
        assert!(authority.grant(generation).is_none());
        assert_eq!(authority.revoke(), generation);
        assert!(authority.available().is_none());
    }
}
