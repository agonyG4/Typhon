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

// Negative evidence is deliberately separate from successful TEST_ONLY
// evidence. A hit merely selects full composition, never authorizes a commit.
const REJECTION_LIMIT: usize = 4;
const REJECTION_NS: u64 = 80_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OverlayRejectionKey {
    scope: Scope,
    base_framebuffer: u32,
    target_framebuffer: u32,
    base_geometry: Option<oblivion_one::native::kms::AtomicPlaneGeometry>,
    base_values: (OutputPresentationMode, DrmContentType),
    target_mode: OutputPresentationMode,
    target_cursor: KmsCursorUpdate,
    target_fence: bool,
    target_out_fence: bool,
    writes: smallvec::SmallVec<[(AtomicOverlayUpdate, Option<u64>); 8]>,
}

impl OverlayRejectionKey {
    pub(super) fn for_job(job: &KmsCommitJob, state: &WorkerState,
        updates: &[AtomicOverlayUpdate], color_revision: Option<u64>) -> Option<Self>
    {
        if job.owners.color().is_some() || state.color.owns_color() || !state.property_deltas_enabled
            || !job.primary_coverage.is_complete()
            || !matches!(job.kind, AtomicCommitKind::CompositedPrimary { .. })
            || job.presentation_mode().is_async()
            || job.owners.cursor().is_some() || job.cursor_pin.is_some()
            || !matches!(job.primary_cursor_presentation, KmsPrimaryCursorPresentation::Preserve)
            || !matches!(job.cursor, KmsCursorUpdate::Unchanged)
            || updates.len() > 8 || state.confirmed_overlays.len() > 4
            || !updates.iter().any(|update| matches!(update, AtomicOverlayUpdate::Attach { .. }))
        { return None; }
        let KmsValidationBase::Presented { snapshot, .. } = job.validation_base else { return None; };
        let PresentedPrimaryState::Composed { token, framebuffer_id: base_framebuffer, pool_generation, .. } = snapshot.primary? else { return None; };
        let OutputTransactionContent::Composited { pool_generation: pool, .. } = job.owners.primary()?.transaction.content() else { return None; };
        let KmsPrimaryUpdate::Framebuffer { framebuffer, in_fence, request_out_fence } = &job.primary else { return None; };
        let proof = state.confirmed_presentation?;
        if pool != pool_generation || proof.bundle.token != token
            || proof.bundle.output_id != job.output_id
            || proof.bundle.output_generation != job.output_epoch.get()
            || proof.bundle.crtc_id != job.crtc_id
            || job.cursor_delivery != snapshot.cursor.delivery
        { return None; }
        let mut writes = smallvec::SmallVec::<[(AtomicOverlayUpdate, Option<u64>); 8]>::new();
        for &update in updates {
            let identity = match update {
                AtomicOverlayUpdate::Attach { plane_id, .. } => Some(job.overlay.attachment_buffer_id(plane_id.get())?),
                AtomicOverlayUpdate::Detach { .. } => None,
            };
            writes.push((update, identity));
        }
        writes.sort_unstable_by_key(|(update,_)| update.plane_id().get());
        let mut overlays = state.confirmed_overlays.clone();
        overlays.sort_unstable_by_key(|update| update.plane_id().get());
        Some(Self {
            scope: Scope { output: job.output_id, generation: job.output_epoch.get(),
                crtc: job.crtc_id, pool, clock: job.fixed_target()?.clock_generation,
                color_revision: color_revision?, primary_geometry: job.primary_geometry,
                content: job.content_type(), cursor: snapshot.cursor, overlays },
            base_framebuffer, target_framebuffer: framebuffer.get(),
            base_geometry: proof.primary_geometry, base_values: proof.values,
            target_mode: job.presentation_mode(), target_cursor: job.cursor.clone(),
            target_fence: in_fence.is_some(), target_out_fence: *request_out_fence, writes,
        })
    }

    /// Do not blame individual planes for failures of a shared-resource
    /// batch. Even an isolated attachment is only a contextual ranking hint.
    pub(super) fn isolated_rejection_hint(&self) -> Option<crate::native_output::scanout::OverlayRejectionHint> {
        use crate::native_output::scanout::{OverlayLearningKey, OverlayRejectionHint};
        if !self.scope.overlays.is_empty() { return None; }
        let mut attachments = self.writes.iter().filter_map(|(update, identity)| match update {
            AtomicOverlayUpdate::Attach { plane_id, geometry, .. } =>
                Some((plane_id.get(), *geometry, (*identity)?)),
            _ => None,
        });
        let (plane, geometry, buffer) = attachments.next()?;
        if attachments.next().is_some() { return None; }
        Some(OverlayRejectionHint {
            key: OverlayLearningKey { output: self.scope.output, epoch: self.scope.generation,
                color_revision: self.scope.color_revision, plane, buffer, geometry },
            observed_at: std::time::Instant::now(),
        })
    }

    pub(super) fn context_matches(&self, color_revision: Option<u64>) -> bool {
        color_revision == Some(self.scope.color_revision)
    }
}

#[derive(Default)]
pub(super) struct OverlayRejectionCache {
    entries: smallvec::SmallVec<[(OverlayRejectionKey, u64); REJECTION_LIMIT]>,
}

impl OverlayRejectionCache {
    pub(super) fn clear(&mut self) { self.entries.clear(); }
    pub(super) fn lookup(&mut self, key: &OverlayRejectionKey, now: u64) -> bool {
        self.entries.retain(|(_, until)| now < *until);
        self.entries.iter().any(|(entry,_)| entry == key)
    }
    pub(super) fn record(&mut self, key: OverlayRejectionKey, now: u64) {
        self.entries.retain(|(entry, until)| now < *until && *entry != key);
        if self.entries.len() == REJECTION_LIMIT { self.entries.remove(0); }
        self.entries.push((key, now.saturating_add(REJECTION_NS)));
    }
}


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
        if job.owners.color().is_some() || state.color.owns_color() || !state.property_deltas_enabled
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
    fn rejection_cooldown_is_bounded_exact_and_nonrenewing() {
        let scope = key(41,42,1).scope;
        let original = OverlayRejectionKey {
            scope, base_framebuffer: 41, target_framebuffer: 42,
            base_geometry: None, base_values: (OutputPresentationMode::Vsync,DrmContentType::Graphics),
            target_mode: OutputPresentationMode::Vsync, target_cursor: KmsCursorUpdate::Unchanged,
            target_fence: true, target_out_fence: false,
            writes: smallvec::smallvec![(AtomicOverlayUpdate::Attach {
                plane_id: PlaneId::new(8).unwrap(), framebuffer: FramebufferId::new(70).unwrap(),
                geometry: AtomicPlaneGeometry::window_at(10,10,20,20).unwrap(),
            }, Some(19))],
        };
        assert!(original.isolated_rejection_hint().is_none());
        let mut isolated = original.clone();
        isolated.scope.overlays.clear();
        let hint = isolated.isolated_rejection_hint().unwrap();
        assert_eq!(hint.key.plane,8);
        assert_eq!(hint.key.buffer,19);
        isolated.writes.push((AtomicOverlayUpdate::Attach {
            plane_id: PlaneId::new(9).unwrap(), framebuffer: FramebufferId::new(71).unwrap(),
            geometry: AtomicPlaneGeometry::window_at(40,10,20,20).unwrap(),
        },Some(20)));
        assert!(isolated.isolated_rejection_hint().is_none());
        let mut cache = OverlayRejectionCache::default();
        cache.record(original.clone(), 100);
        for changed in [
            OverlayRejectionKey { target_framebuffer: 43, ..original.clone() },
            OverlayRejectionKey { target_cursor: KmsCursorUpdate::Disable, ..original.clone() },
            OverlayRejectionKey { target_fence: false, ..original.clone() },
        ] { assert!(!cache.lookup(&changed, 101)); }
        let mut changed = original.clone();
        changed.scope.generation += 1;
        assert!(!cache.lookup(&changed, 101));
        changed = original.clone();
        changed.writes[0].1 = Some(20);
        assert!(!cache.lookup(&changed, 101));
        assert!(cache.lookup(&original, 100 + REJECTION_NS - 1));
        assert!(!cache.lookup(&original, 100 + REJECTION_NS));
        for fb in 42..47 {
            cache.record(OverlayRejectionKey { target_framebuffer: fb, ..original.clone() }, 200);
        }
        assert_eq!(cache.entries.len(), REJECTION_LIMIT);
        assert!(!cache.entries.spilled());
        assert!(!cache.lookup(&original, 201));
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
