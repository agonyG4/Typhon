//! Bounded proof cache for optional overlay validation. A real atomic
//! commit remains authoritative; no format-only or hash-only equivalence.
use super::{
    KmsCommitJob, KmsCursorUpdate, KmsPrimaryCursorPresentation, KmsPrimaryUpdate,
    KmsTestOnlyPolicy, KmsValidationBase,
    queue::{ConfirmedOverlayAssignments, WorkerState},
};
use crate::native_output::{
    presentation::{pipeline::PresentedPrimaryState, plane::PresentedCursorState,
        transaction::OutputTransactionContent},
    runtime::AtomicCommitKind,
};
use oblivion_one::{compositor::{DrmContentType, OutputPresentationMode},
    core::OutputId, native::kms::{AtomicOverlayUpdate, PageFlipToken}};

const MAX_TRANSITIONS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Scope {
    output: OutputId,
    generation: u64,
    crtc: u32,
    pool: u64,
    clock: u64,
    color_revision: u64,
    primary_geometry: Option<oblivion_one::native::kms::AtomicPlaneGeometry>,
    content: DrmContentType,
    cursor: PresentedCursorState,
    overlays: ConfirmedOverlayAssignments,
}

#[derive(Debug, Clone)]
pub(super) struct OptionalOverlayTestKey {
    scope: Scope,
    from: u32,
    to: u32,
    base_token: PageFlipToken,
}

impl OptionalOverlayTestKey {
    pub(super) fn context_matches(&self, revision: Option<u64>) -> bool {
        revision == Some(self.scope.color_revision)
    }

    pub(super) fn confirmation_still_matches(&self, state: &WorkerState, revision: Option<u64>) -> bool {
        self.context_matches(revision) && state.property_deltas_enabled
            && state.confirmed_presentation.is_some_and(|proof|
                proof.bundle.token == self.base_token
                    && proof.bundle.output_id == self.scope.output
                    && proof.bundle.output_generation == self.scope.generation
                    && proof.bundle.crtc_id == self.scope.crtc
                    && proof.primary_geometry == self.scope.primary_geometry
                    && proof.values == (OutputPresentationMode::Vsync, self.scope.content))
            && state.confirmed_overlays.len() == self.scope.overlays.len()
            && self.scope.overlays.iter().all(|update| state.confirmed_overlays.contains(update))
    }

    pub(super) fn for_job(job: &KmsCommitJob, state: &WorkerState, overlays: &[AtomicOverlayUpdate], color_revision: Option<u64>) -> Option<Self> {
        if !state.property_deltas_enabled
            || !job.primary_coverage.is_complete()
            || !matches!(job.kind, AtomicCommitKind::CompositedPrimary { .. })
            || job.presentation_mode() != OutputPresentationMode::Vsync
            || !matches!(job.cursor, KmsCursorUpdate::Unchanged)
            || !matches!(job.primary_cursor_presentation, KmsPrimaryCursorPresentation::Preserve)
            || job.owners.cursor().is_some() || job.cursor_pin.is_some()
            || job.test_policy.effective() != KmsTestOnlyPolicy::Skip
        { return None; }
        let target = job.fixed_target().filter(|t| t.is_binding() && !t.estimated)?;
        let KmsValidationBase::Presented { snapshot, .. } = job.validation_base else { return None; };
        let PresentedPrimaryState::Composed { token, framebuffer_id: from, pool_generation, .. } = snapshot.primary? else { return None; };
        let OutputTransactionContent::Composited { pool_generation: pool, equivalent_direct_key: None, .. } =
            job.owners.primary()?.transaction.content() else { return None; };
        let KmsPrimaryUpdate::Framebuffer { framebuffer, .. } = &job.primary else { return None; };
        let confirmed = state.confirmed_presentation?;
        if pool != pool_generation || !confirmed.exact_overlay_domain(job)
            || confirmed.bundle.token != token || job.cursor_delivery != snapshot.cursor.delivery
            || confirmed.primary_geometry != job.primary_geometry
        { return None; }
        if overlays.is_empty() || overlays.len() != state.confirmed_overlays.len()
            || overlays.iter().any(|u| !matches!(u, AtomicOverlayUpdate::Attach { .. })
                || !state.confirmed_overlays.contains(u))
        { return None; }
        let mut overlays: ConfirmedOverlayAssignments = overlays.iter().copied().collect();
        overlays.sort_unstable_by_key(|u| u.plane_id().get());
        Some(Self { scope: Scope { output: job.output_id, generation: job.output_epoch.get(),
            crtc: job.crtc_id, pool, clock: target.clock_generation, color_revision: color_revision?, content: job.content_type(),
            primary_geometry: job.primary_geometry, cursor: snapshot.cursor, overlays }, from, to: framebuffer.get(), base_token: token })
    }
}

#[derive(Debug, Default)]
pub(super) struct OptionalOverlayTestCache {
    scope: Option<Scope>,
    last_submitted: Option<PageFlipToken>,
    transitions: smallvec::SmallVec<[(u32,u32); MAX_TRANSITIONS]>,
}

impl OptionalOverlayTestCache {
    pub(super) fn clear(&mut self) { *self = Self::default(); }

    /// Chain continuity is proved by the exact confirmed base token in key.
    /// Only successful real submissions can extend the chain.
    pub(super) fn lookup(&mut self, key: &OptionalOverlayTestKey) -> bool {
        if self.scope.as_ref() != Some(&key.scope) || self.last_submitted != Some(key.base_token) {
            self.clear();
            return false;
        }
        self.transitions.contains(&(key.from,key.to))
    }

    pub(super) fn record_submission(&mut self, key: OptionalOverlayTestKey, token: PageFlipToken) {
        if self.scope.as_ref() != Some(&key.scope) || self.last_submitted != Some(key.base_token) {
            self.clear();
            self.scope = Some(key.scope);
        }
        let pair = (key.from,key.to);
        if !self.transitions.contains(&pair) {
            if self.transitions.len() == MAX_TRANSITIONS { self.transitions.remove(0); }
            self.transitions.push(pair);
        }
        self.last_submitted = Some(token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::native::kms::{AtomicPlaneGeometry, FramebufferId, PlaneId};
    fn token(id: u64) -> PageFlipToken { PageFlipToken::new(id).unwrap() }
    fn key(from: u32,to: u32,base: u64) -> OptionalOverlayTestKey {
        OptionalOverlayTestKey { scope: Scope { output: OutputId::from_raw(1).unwrap(),
            generation: 1, crtc: 7, pool: 2, clock: 1, color_revision: 0, content: DrmContentType::Graphics,
            primary_geometry: None, cursor: PresentedCursorState::hidden(), overlays: smallvec::smallvec![AtomicOverlayUpdate::Attach {
                plane_id: PlaneId::new(8).unwrap(), framebuffer: FramebufferId::new(70).unwrap(),
                geometry: AtomicPlaneGeometry::window_at(10,10,20,20).unwrap(),
            }] }, from,to,base_token:token(base) }
    }

    #[test]
    fn repeated_transition_requires_confirmed_chain_and_exact_scope() {
        let mut cache = OptionalOverlayTestCache::default();
        assert!(!cache.lookup(&key(41,42,1)));
        cache.record_submission(key(41,42,1),token(2));
        assert!(!cache.lookup(&key(42,41,2)));
        cache.record_submission(key(42,41,2),token(3));
        assert!(cache.lookup(&key(41,42,3)));
        cache.record_submission(key(41,42,3),token(4));
        assert!(cache.lookup(&key(42,41,4)));
        let mut changed = key(42,41,4);
        changed.scope.pool += 1;
        assert!(!cache.lookup(&changed));
        assert!(!cache.lookup(&key(42,41,4)));
        cache.record_submission(key(42,41,4),token(5));
        assert!(!cache.lookup(&key(42,41,6)));
    }

    #[test]
    fn cache_rejects_changed_primary_or_overlay_transform() {
        let mut cache = OptionalOverlayTestCache::default();
        cache.record_submission(key(41,42,1),token(2));
        cache.record_submission(key(42,41,2),token(3));
        assert!(cache.lookup(&key(41,42,3)));
        let mut changed = key(41,42,3);
        changed.scope.primary_geometry = Some(AtomicPlaneGeometry::fullscreen(1920,1080).unwrap());
        assert!(!cache.lookup(&changed));
        cache.record_submission(key(41,42,3),token(4));
        cache.record_submission(key(42,41,4),token(5));
        let mut changed = key(41,42,5);
        let AtomicOverlayUpdate::Attach { geometry, .. } = &mut changed.scope.overlays[0] else { panic!() };
        geometry.rotation = 8;
        assert!(!cache.lookup(&changed));
    }

    #[test]
    fn cache_is_bounded_and_never_reuses_other_geometry_or_clock() {
        let mut cache = OptionalOverlayTestCache::default();
        for i in 0..12 {
            let k = key(i+1,i+2,u64::from(i)+1);
            assert!(!cache.lookup(&k));
            cache.record_submission(k,token(u64::from(i)+2));
        }
        assert_eq!(cache.transitions.len(),MAX_TRANSITIONS);
        assert!(!cache.transitions.spilled());
        assert!(!cache.lookup(&key(1,2,13)));
        let mut changed = key(12,13,13);
        changed.scope.clock += 1;
        assert!(!cache.lookup(&changed));
        let k = key(12,13,13);
        assert!(k.context_matches(Some(0)));
        assert!(!k.context_matches(None));
        assert!(!k.context_matches(Some(2)));
        cache.record_submission(k,token(14));
        let mut changed = key(12,13,14);
        changed.scope.color_revision = 2;
        assert!(!cache.lookup(&changed));
    }
}
