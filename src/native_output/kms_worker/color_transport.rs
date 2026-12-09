//! Immutable color ownership and pageflip evidence for future modern jobs.
//! A legacy executor must reject these jobs; no physical color activation.
use super::KmsCommitBundleIdentity;
use oblivion_one::native::kms::color_session::OwnedColorTransition;
use oblivion_one::native::kms::color_transaction::{ColorProgramScope, ColorTransitionKind};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct KmsColorProgram {
    transition: Arc<OwnedColorTransition>,
    kind: ColorTransitionKind,
}
impl std::fmt::Debug for KmsColorProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KmsColorProgram")
            .field("scope", &self.scope())
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}
impl KmsColorProgram {
    pub(crate) fn new(transition: Arc<OwnedColorTransition>, kind: ColorTransitionKind) -> Self {
        Self { transition, kind }
    }
    pub(crate) fn scope(&self) -> ColorProgramScope {
        self.transition.scope_for(self.kind)
    }
    pub(crate) fn kind(&self) -> ColorTransitionKind {
        self.kind
    }
    pub(crate) fn transition_pin(&self) -> &Arc<OwnedColorTransition> {
        &self.transition
    }
    pub(crate) fn transition(&self) -> &OwnedColorTransition {
        &self.transition
    }
}

/// Retain ownership on invalidation; invalidating evidence is not proof
/// that the hardware stopped using a program. Only an exact replacement
/// pageflip (including explicit restore) retires the previously confirmed pin.
#[derive(Debug)]
pub(crate) struct ColorFlipLedger<P = KmsColorProgram> {
    pending: Option<(KmsCommitBundleIdentity, P)>,
    current: Option<(KmsCommitBundleIdentity, P)>,
    evidence_valid: bool,
    pending_valid: bool,
}
impl<P> Default for ColorFlipLedger<P> {
    fn default() -> Self {
        Self {
            pending: None,
            current: None,
            evidence_valid: false,
            pending_valid: false,
        }
    }
}
impl<P> ColorFlipLedger<P> {
    pub(crate) fn submit(&mut self, bundle: KmsCommitBundleIdentity, program: P) {
        // Existing worker admission guarantees at most one accepted ioctl.
        assert!(
            self.pending.is_none(),
            "color submission overlaps kernel ownership"
        );
        self.pending = Some((bundle, program));
        self.pending_valid = true;
        self.evidence_valid = false;
    }
    pub(crate) fn ack(&mut self, bundle: KmsCommitBundleIdentity) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(expected, _)| *expected == bundle)
        {
            self.current = self.pending.take();
            self.evidence_valid = self.pending_valid;
            self.pending_valid = false;
        }
    }
    pub(crate) fn invalidate(&mut self) {
        self.evidence_valid = false;
        self.pending_valid = false;
    }
    pub(crate) fn confirmed(&self) -> Option<&P> {
        self.evidence_valid
            .then_some(self.current.as_ref())
            .flatten()
            .map(|(_, p)| p)
    }
    pub(crate) fn owns_color(&self) -> bool {
        self.current.is_some() || self.pending.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_output::presentation::plane::KmsCommitBundleId;
    use oblivion_one::{core::OutputId, native::kms::PageFlipToken};
    fn bundle(n: u64) -> KmsCommitBundleIdentity {
        KmsCommitBundleIdentity {
            id: KmsCommitBundleId::from_pageflip_token(PageFlipToken::new(n).unwrap()),
            token: PageFlipToken::new(n).unwrap(),
            output_id: OutputId::from_raw(1).unwrap(),
            output_generation: 1,
            crtc_id: 42,
            primary_transaction_id: None,
            cursor_transaction_id: None,
            overlay_transaction_id: None,
        }
    }
    #[test]
    fn color_transport_only_exact_pageflip_confirms_and_retires_pins() {
        let a = Arc::new(1);
        let b = Arc::new(2);
        let mut ledger = ColorFlipLedger::default();
        ledger.submit(bundle(1), a.clone());
        assert!(ledger.confirmed().is_none());
        ledger.ack(bundle(2));
        assert!(ledger.confirmed().is_none());
        ledger.ack(bundle(1));
        assert_eq!(ledger.confirmed().map(|p| **p), Some(1));
        ledger.submit(bundle(2), b.clone());
        assert_eq!(Arc::strong_count(&a), 2);
        ledger.invalidate();
        ledger.ack(bundle(2));
        assert!(ledger.confirmed().is_none());
        assert_eq!(Arc::strong_count(&a), 1);
        assert_eq!(Arc::strong_count(&b), 2);
        assert!(ledger.owns_color());
        ledger.submit(bundle(3), a.clone());
        ledger.ack(bundle(3));
        assert_eq!(ledger.confirmed().map(|p| **p), Some(1));
        assert_eq!(Arc::strong_count(&b), 1);
    }
}
