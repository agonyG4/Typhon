//! Immutable color ownership and pageflip evidence for future modern jobs.
//! A legacy executor must reject these jobs; no physical color activation.
use super::KmsCommitBundleIdentity;
use oblivion_one::native::kms::color_session::{OwnedColorBatch, OwnedPlaneColorChange};
use std::sync::Arc;

/// One allocation/Arc per prepared set, not per frame or per plane flip.
/// The complete-primary contract replaces every previously active overlay.
#[derive(Clone)]
pub(crate) struct KmsColorProgram(Arc<OwnedColorBatch>);
impl std::fmt::Debug for KmsColorProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.changes().iter().map(|c| (c.scope(), c.kind)))
            .finish()
    }
}
impl KmsColorProgram {
    pub(crate) fn new(batch: OwnedColorBatch) -> Self {
        Self(Arc::new(batch))
    }
    pub(crate) fn batch(&self) -> &Arc<OwnedColorBatch> {
        &self.0
    }
    pub(crate) fn primary(&self) -> Option<&OwnedPlaneColorChange> {
        self.0.primary()
    }
    pub(crate) fn changes(&self) -> &[OwnedPlaneColorChange] {
        self.0.changes()
    }
}

/// Retain ownership on invalidation; invalidating evidence is not proof
/// that the hardware stopped using a program. Only an exact replacement
/// pageflip (including explicit restore) retires the previously confirmed pin.
#[derive(Debug)]
pub(crate) struct ColorFlipLedger<P = KmsColorProgram> {
    pending: Option<(KmsCommitBundleIdentity, Option<P>)>,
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
        self.pending = Some((bundle, Some(program)));
        self.pending_valid = true;
        self.evidence_valid = false;
    }
    pub(crate) fn submit_identity(&mut self, bundle: KmsCommitBundleIdentity) {
        assert!(
            self.pending.is_none(),
            "identity submission overlaps kernel ownership"
        );
        self.pending = Some((bundle, None));
        self.pending_valid = true;
        self.evidence_valid = false;
    }

    pub(crate) fn ack(&mut self, bundle: KmsCommitBundleIdentity) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(expected, _)| *expected == bundle)
        {
            self.current = self
                .pending
                .take()
                .and_then(|(bundle, program)| program.map(|p| (bundle, p)));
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
    /// The worker has joined; move both possibly displayed programs out.
    /// No acknowledgement, ioctl or release authority is implied.
    pub(crate) fn take_unproven(&mut self) -> smallvec::SmallVec<[P; 2]> {
        let mut pins = smallvec::SmallVec::new();
        if let Some((_, program)) = self.current.take() {
            pins.push(program);
        }
        if let Some((_, Some(program))) = self.pending.take() {
            pins.push(program);
        }
        self.invalidate();
        pins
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
    fn color_transport_whole_set_survives_cursor_ack_and_retires_on_primary_replacement() {
        let primary = Arc::new(1);
        let overlay = Arc::new(2);
        let replacement = Arc::new(3);
        let mut ledger = ColorFlipLedger::default();
        ledger.submit(bundle(1), vec![primary.clone(), overlay.clone()]);
        ledger.ack(bundle(1));
        assert_eq!(ledger.confirmed().unwrap().len(), 2);
        ledger.ack(bundle(2));
        assert_eq!(Arc::strong_count(&overlay), 2);
        ledger.submit(bundle(3), vec![replacement.clone()]);
        ledger.ack(bundle(2));
        assert_eq!(Arc::strong_count(&primary), 2);
        assert_eq!(Arc::strong_count(&overlay), 2);
        ledger.ack(bundle(3));
        assert_eq!(Arc::strong_count(&primary), 1);
        assert_eq!(Arc::strong_count(&overlay), 1);
        assert_eq!(ledger.confirmed().unwrap().len(), 1);
        assert_eq!(Arc::strong_count(&replacement), 2);
    }

    #[test]
    fn color_transport_join_handoff_keeps_both_uncertain_pins() {
        let a = Arc::new(1);
        let b = Arc::new(2);
        let mut ledger = ColorFlipLedger::default();
        ledger.submit(bundle(1), a.clone());
        ledger.ack(bundle(1));
        ledger.submit(bundle(2), b.clone());
        let quarantine = ledger.take_unproven();
        assert_eq!(quarantine.len(), 2);
        assert!(!ledger.owns_color());
        assert!(ledger.confirmed().is_none());
        drop(ledger);
        assert_eq!(Arc::strong_count(&a), 2);
        assert_eq!(Arc::strong_count(&b), 2);
        drop(quarantine);
        assert_eq!(Arc::strong_count(&a), 1);
        assert_eq!(Arc::strong_count(&b), 1);
    }

    #[test]
    fn color_transport_independent_flip_preserves_primary_pin_and_evidence() {
        let a = Arc::new(1);
        let mut ledger = ColorFlipLedger::default();
        ledger.submit(bundle(1), a.clone());
        ledger.ack(bundle(1));
        ledger.ack(bundle(2)); // independent cursor; no primary replacement
        assert_eq!(ledger.confirmed().map(|p| **p), Some(1));
        assert_eq!(Arc::strong_count(&a), 2);
        ledger.invalidate();
        ledger.ack(bundle(3));
        assert!(ledger.confirmed().is_none());
        assert!(ledger.owns_color());
        assert_eq!(Arc::strong_count(&a), 2);
    }

    #[test]
    fn color_transport_identity_retires_program_only_after_exact_ack() {
        let a = Arc::new(1);
        let mut ledger = ColorFlipLedger::default();
        ledger.submit(bundle(1), a.clone());
        ledger.ack(bundle(1));
        ledger.submit_identity(bundle(2));
        assert_eq!(Arc::strong_count(&a), 2);
        ledger.ack(bundle(3));
        assert!(ledger.owns_color());
        ledger.invalidate();
        ledger.ack(bundle(2));
        assert_eq!(Arc::strong_count(&a), 1);
        assert!(!ledger.owns_color());
        assert!(ledger.confirmed().is_none());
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
