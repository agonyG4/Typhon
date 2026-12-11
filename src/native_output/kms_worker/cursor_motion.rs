//! Latest reactor-authorized cursor state, independent of the commit queue.
//! Late motion is allowed only with an explicit submitted-ownership proof.
use super::motion_authority::{MotionAuthority, MotionPermit};
use crate::native_output::presentation::plane::CursorRevision;
use oblivion_one::native::kms::AtomicCursorVisualState;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering, fence};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CursorMotionPublication {
    pub(crate) output_id: u64,
    pub(crate) output_generation: u64,
    pub(crate) desired_epoch: u64,
    pub(crate) revision: CursorRevision,
    pub(crate) state: AtomicCursorVisualState,
}

/// Physical position override; the original logical owner stays immutable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LateCursorMotion {
    pub(crate) original_revision: CursorRevision,
    pub(crate) original_state: AtomicCursorVisualState,
    pub(crate) latest: CursorMotionPublication,
    pub(crate) early: bool,
}

impl LateCursorMotion {
    fn eligible(
        job: &super::KmsCommitJob,
        original_revision: CursorRevision,
        original: &AtomicCursorVisualState,
        latest: CursorMotionPublication,
        freshness: MotionFreshness,
    ) -> bool {
        use super::{KmsPrimaryCursorPresentation, KmsPrimaryUpdate, KmsTestOnlyPolicy};
        use crate::native_output::CursorPlaneAssignment;
        use crate::native_output::presentation::plane::PresentedCursorDelivery;
        use crate::native_output::presentation::plane_policy::{
            CursorGeometryClass, CursorGeometryInput, normalize_cursor_geometry,
        };
        use crate::native_output::runtime::AtomicCommitKind;
        let Some(owner) = job.owners.cursor() else {
            return false;
        };
        let CursorPlaneAssignment::Atomic { desired_epoch: cursor_epoch, state: Some(planned) } =
            owner.transaction.planes().cursor() else { return false; };
        let cursor_epoch = *cursor_epoch;
        if planned != original { return false; }
        // Combined latching is strictly limited to an already qualified
        // complete composited primary, independent hardware cursor and no
        // other plane writes. No extra test or provisional input authority.
        match job.kind {
            AtomicCommitKind::PlaneDelta { cursor_epoch: epoch, .. }
                if epoch == cursor_epoch && owner.sidecar_id.is_none()
                    && owner.transaction.id() == job.transaction_id
                    && job.owners.primary().is_none()
                    && matches!(job.primary, KmsPrimaryUpdate::Unchanged) => {}
            AtomicCommitKind::CompositedPrimary { .. }
                if job.primary_coverage.is_complete()
                    && job.primary_geometry.is_none()
                    && job.owners.primary().is_some_and(|primary| {
                        primary.transaction.id() == job.transaction_id
                            && if owner.sidecar_id.is_none() {
                                primary.transaction == owner.transaction
                            } else {
                                owner.transaction.id() != primary.transaction.id()
                                    && matches!(owner.transaction.content(),
                                        crate::native_output::OutputTransactionContent::PlaneDelta { .. })
                                    && matches!(owner.transaction.planes().primary(),
                                        crate::native_output::PrimaryPlaneAssignment::Unchanged)
                                    && owner.transaction.obligations().frame_batch_id().is_none()
                                    && owner.transaction.obligations().direct_surface_id().is_none()
                                    && owner.transaction.presentation_state_key() == primary.transaction.presentation_state_key()
                            }
                    })
                    && matches!(&job.primary, KmsPrimaryUpdate::Framebuffer { framebuffer, .. }
                        if Some(framebuffer.get()) != original.framebuffer_id)
                    && !job.owners.deferred_cursor()
                    && job.fixed_submit_window().is_some()
                    && job.presentation_mode() == oblivion_one::compositor::OutputPresentationMode::Vsync => {}
            _ => return false,
        }
        let Some(key) = owner.capability_key else {
            return false;
        };
        if job.cursor_pin.as_ref().is_some_and(|pin| pin.acquire_fence().is_some()
                || pin.client_source_identity().is_some())
            || job.owners.trace_reveal().is_some()
            || owner.transaction.output_id() != job.output_id
            || owner.transaction.output_generation() != job.output_epoch.get()
            || owner.transaction.reservation() != job.reservation
            || owner.transaction.client_cursor_presentation_key().is_some()
            || owner
                .transaction
                .obligations()
                .presentation_feedback_batch_id()
                .is_some()
            || owner.transaction.surface_damage().is_some()
            || job.owners.color().is_some()
            || job.owners.overlay().is_some()
            || !job.overlay.is_unchanged()
            || job.presentation_mode().is_async()
            || !matches!(
                job.primary_cursor_presentation,
                KmsPrimaryCursorPresentation::Preserve
            )
            || job.cursor_delivery != PresentedCursorDelivery::Hardware
            || job.test_policy.effective() != KmsTestOnlyPolicy::Skip
            || freshness != MotionFreshness::NewerPosition
            || latest.desired_epoch.checked_sub(cursor_epoch)
                != latest
                    .revision
                    .motion
                    .get()
                    .checked_sub(original_revision.motion.get())
            || latest.desired_epoch <= cursor_epoch
            || key.output_id != job.output_id
            || key.output_generation != job.output_epoch.get()
            || key.crtc_id != job.crtc_id
            || key.geometry_class != CursorGeometryClass::FullyVisible
            || key.cursor_width != original.width
            || key.cursor_height != original.height
            || original.framebuffer_id.is_none()
            || job
                .cursor_pin
                .as_ref()
                .is_none_or(|pin| Some(pin.framebuffer_id().get()) != original.framebuffer_id)
        {
            return false;
        }
        [*original, latest.state].into_iter().all(|state| {
            normalize_cursor_geometry(CursorGeometryInput {
                pointer_x: state.x,
                pointer_y: state.y,
                hotspot_x: state.hotspot_x,
                hotspot_y: state.hotspot_y,
                cursor_width: state.width,
                cursor_height: state.height,
                output_width: key.mode_width,
                output_height: key.mode_height,
            })
            .is_some_and(|geometry| {
                geometry.class == CursorGeometryClass::FullyVisible
                    && geometry.source.x == key.source_x
                    && geometry.source.y == key.source_y
                    && geometry.source.width == key.source_width
                    && geometry.source.height == key.source_height
                    && geometry.destination.width == key.destination_width
                    && geometry.destination.height == key.destination_height
            })
        })
    }

    pub(super) fn for_job(
        job: &super::KmsCommitJob,
        latest: CursorMotionPublication,
    ) -> Option<Self> {
        let super::KmsCursorUpdate::Set(original_state) = job.cursor else {
            return None;
        };
        let original_revision = job.owners.cursor()?.revision;
        let freshness = latest.classify(job.output_id.get(), job.output_epoch.get(),
            original_revision, &original_state);
        Self::for_classified_job(job, latest, original_revision, original_state, freshness)
    }

    // Only this module can construct a proof using preclassified evidence.
    // The submitted-payload verifier always classifies again independently.
    fn for_classified_job(job: &super::KmsCommitJob, latest: CursorMotionPublication,
        original_revision: CursorRevision, original_state: AtomicCursorVisualState,
        freshness: MotionFreshness) -> Option<Self> {
        if job.owners.late_motion().is_some()
            || !Self::eligible(job, original_revision, &original_state, latest, freshness)
        {
            return None;
        }
        Some(Self {
            original_revision,
            original_state,
            latest,
            early: false,
        })
    }

    pub(super) fn matches_job(self, job: &super::KmsCommitJob) -> bool {
        if self.early
            && (!matches!(job.kind,
            crate::native_output::runtime::AtomicCommitKind::PlaneDelta { cursor_epoch, .. }
                if cursor_epoch.checked_add(1) == Some(self.latest.desired_epoch))
                || self.original_revision.advance_motion() != self.latest.revision)
        {
            return false;
        }
        job.owners
            .cursor()
            .is_some_and(|owner| owner.revision == self.latest.revision)
            && matches!(job.cursor, super::KmsCursorUpdate::Set(state) if state == self.latest.state)
            && Self::eligible(
                job,
                self.original_revision,
                &self.original_state,
                self.latest,
                self.latest.classify(job.output_id.get(), job.output_epoch.get(),
                    self.original_revision, &self.original_state),
            )
    }
}

const WORDS: usize = 11;

#[derive(Debug, Default)]
pub(super) struct CursorMotionMailbox {
    sequence: AtomicU64,
    authority: MotionAuthority,
    // All fields are atomic: readers never access a concurrently mutated
    // non-atomic Rust object. No allocation, refcount or queue mutex.
    words: [AtomicU64; WORDS],
}

fn pack(x: u32, y: u32) -> u64 {
    u64::from(x) | (u64::from(y) << 32)
}

fn unpack(word: u64) -> (u32, u32) {
    (word as u32, (word >> 32) as u32)
}

impl CursorMotionPublication {
    fn encode(self) -> [u64; WORDS] {
        let s = self.state;
        [
            self.output_id,
            self.output_generation,
            self.revision.image.get(),
            self.revision.motion.get(),
            self.revision.visibility.get(),
            pack(s.x as u32, s.y as u32),
            pack(s.hotspot_x as u32, s.hotspot_y as u32),
            pack(s.width, s.height),
            pack(s.framebuffer_id.unwrap_or(0), u32::from(s.visible)),
            s.image_generation,
            self.desired_epoch,
        ]
    }

    fn decode(w: [u64; WORDS]) -> Option<Self> {
        use crate::native_output::presentation::plane::{
            CursorImageEpoch, CursorMotionEpoch, CursorVisibilityEpoch,
        };
        use std::num::NonZeroU64;
        if w[0] == 0 {
            return None;
        }
        let (x, y) = unpack(w[5]);
        let (hx, hy) = unpack(w[6]);
        let (width, height) = unpack(w[7]);
        let (fb, visible) = unpack(w[8]);
        Some(Self {
            output_id: w[0],
            output_generation: w[1],
            desired_epoch: w[10],
            revision: CursorRevision {
                image: CursorImageEpoch::new(NonZeroU64::new(w[2])?),
                motion: CursorMotionEpoch::new(NonZeroU64::new(w[3])?),
                visibility: CursorVisibilityEpoch::new(NonZeroU64::new(w[4])?),
            },
            state: AtomicCursorVisualState {
                x: x as i32,
                y: y as i32,
                hotspot_x: hx as i32,
                hotspot_y: hy as i32,
                width,
                height,
                visible: visible != 0,
                framebuffer_id: (fb != 0).then_some(fb),
                image_generation: w[9],
            },
        })
    }

    pub(super) fn classify(
        self,
        output_id: u64,
        generation: u64,
        revision: CursorRevision,
        state: &AtomicCursorVisualState,
    ) -> MotionFreshness {
        if self.output_id != output_id || self.output_generation != generation {
            return MotionFreshness::Unknown;
        }
        let mut previous = *state;
        previous.x = self.state.x;
        previous.y = self.state.y;
        if !state.visible
            || !self.state.visible
            || previous != self.state
            || self.revision.image != revision.image
            || self.revision.visibility != revision.visibility
        {
            return MotionFreshness::Incompatible;
        }
        if self.revision.motion > revision.motion
            && (state.x, state.y) != (self.state.x, self.state.y)
        {
            MotionFreshness::NewerPosition
        } else if self.revision.motion == revision.motion && *state == self.state {
            MotionFreshness::Exact
        } else {
            MotionFreshness::Unknown
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MotionFreshness {
    Unknown,
    Exact,
    NewerPosition,
    Incompatible,
}

/// Outcome of the final authoritative observation. The preview path may
/// fill an absent/exact sample, but must never override newer authoritative
/// semantic evidence merely because its proof or permit could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AuthoritativeLatch {
    Absent,
    Exact,
    Incompatible,
    Unqualified,
    Revoked,
    Latched(LateCursorMotion),
}

impl AuthoritativeLatch {
    pub(super) const fn allows_preview(self) -> bool {
        matches!(self, Self::Absent | Self::Exact)
    }
}

impl CursorMotionMailbox {
    /// Classify once, prepare the proof, then claim the same permit. Keep
    /// reporting separate from the pre-ioctl path. A lost claim is never
    /// permission to select an older provisional state.
    pub(super) fn select_observed_motion(&self, job: &super::KmsCommitJob,
        observed: Option<(CursorMotionPublication, MotionPermit)>, allow_claim: bool)
        -> (Option<MotionFreshness>, AuthoritativeLatch)
    {
        let (Some(owner), super::KmsCursorUpdate::Set(original)) = (job.owners.cursor(), &job.cursor)
            else { return (None, AuthoritativeLatch::Unqualified); };
        if !original.visible { return (None, AuthoritativeLatch::Unqualified); }
        let Some((sample, permit)) = observed else {
            return (Some(MotionFreshness::Unknown), AuthoritativeLatch::Absent);
        };
        let freshness = sample.classify(job.output_id.get(), job.output_epoch.get(), owner.revision, original);
        let decision = match freshness {
            MotionFreshness::Exact if self.authority.available() == Some(permit) => AuthoritativeLatch::Exact,
            MotionFreshness::Exact => AuthoritativeLatch::Revoked,
            MotionFreshness::NewerPosition if allow_claim => {
                match LateCursorMotion::for_classified_job(job, sample, owner.revision, *original, freshness) {
                    Some(proof) if self.claim(permit) => AuthoritativeLatch::Latched(proof),
                    Some(_) => AuthoritativeLatch::Revoked,
                    None => AuthoritativeLatch::Unqualified,
                }
            }
            MotionFreshness::NewerPosition => AuthoritativeLatch::Unqualified,
            MotionFreshness::Incompatible | MotionFreshness::Unknown => AuthoritativeLatch::Incompatible,
        };
        (Some(freshness), decision)
    }

    #[cfg(test)]
    fn claim_observed_motion(&self, job: &super::KmsCommitJob,
        observed: Option<(CursorMotionPublication, MotionPermit)>) -> AuthoritativeLatch {
        self.select_observed_motion(job, observed, true).1
    }

    pub(super) fn publish(&self, value: Option<CursorMotionPublication>) {
        let Some(value) = value else {
            self.revoke();
            return;
        };
        let words = value.encode();
        if self.authority.available().is_some() && self.read_words() == Some(words) {
            return;
        }
        // Revoke before touching the payload. A later independent revocation
        // prevents this writer from rearming its now-obsolete publication.
        let reservation = self.authority.revoke();
        self.publish_reserved(words, reservation);
    }

    fn publish_reserved(&self, words: [u64; WORDS], reservation: u64) -> bool {
        // Reject concurrent writers rather than spinning or publishing a torn
        // sample. The reservation cannot be rearmed after revocation.
        let sequence = self.sequence.load(Ordering::Acquire);
        if sequence & 1 != 0 {
            return false;
        }
        if self
            .sequence
            .compare_exchange(
                sequence,
                sequence.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_err()
        {
            return false;
        }
        // A stale producer must not overwrite the words of a newer permit.
        // Check under the writer sequence and grant before releasing it.
        if !self.authority.is_reserved(reservation) {
            self.sequence
                .store(sequence.wrapping_add(2), Ordering::Release);
            return false;
        }
        // Pair with the reader's acquire fence: if any relaxed payload
        // load sees a new word, the odd sequence write happens-before
        // its final sequence check, even on weakly ordered CPUs.
        fence(Ordering::Release);
        for (slot, value) in self.words.iter().zip(words) {
            slot.store(value, Ordering::Relaxed);
        }
        let granted = self.authority.grant(reservation).is_some();
        self.sequence
            .store(sequence.wrapping_add(2), Ordering::Release);
        granted
    }

    pub(super) fn revoke(&self) {
        self.authority.revoke();
    }

    pub(super) fn claim(&self, permit: MotionPermit) -> bool {
        self.authority.claim(permit)
    }

    fn read_words(&self) -> Option<[u64; WORDS]> {
        // Bounded optimistic reader: never wait on a preempted producer.
        for _ in 0..2 {
            let before = self.sequence.load(Ordering::Acquire);
            if before & 1 != 0 {
                return None;
            }
            let words = std::array::from_fn(|i| self.words[i].load(Ordering::Relaxed));
            fence(Ordering::Acquire);
            if self.sequence.load(Ordering::Relaxed) == before {
                return Some(words);
            }
        }
        None
    }

    /// Distinguish a stable absent authority from an interrupted read.
    /// An interrupted read must not authorize a speculative fallback.
    pub(super) fn observe_for_latch(&self) -> Result<Option<(CursorMotionPublication, MotionPermit)>, ()> {
        let Some(permit) = self.authority.available() else {
            return if self.sequence.load(Ordering::Acquire) & 1 == 0
                && self.authority.available().is_none() { Ok(None) } else { Err(()) };
        };
        let sample = self.read_words().and_then(CursorMotionPublication::decode).ok_or(())?;
        if self.authority.available() == Some(permit) { Ok(Some((sample, permit))) }
        else { Err(()) }
    }

    pub(super) fn authorized_sample(&self) -> Option<(CursorMotionPublication, MotionPermit)> {
        self.observe_for_latch().ok().flatten()
    }

    pub(super) fn sample(&self) -> Option<CursorMotionPublication> {
        self.authorized_sample().map(|(sample, _)| sample)
    }
}

/// Input-thread producer for a single provisional publication. It cannot
/// access or arm the authoritative DRM mailbox.
#[derive(Debug)]
pub(crate) struct CursorPreviewPublisher {
    mailbox: Arc<CursorMotionMailbox>,
    reservation: u64,
    base: CursorMotionPublication,
}

impl CursorPreviewPublisher {
    pub(super) fn reserve(
        mailbox: &Arc<CursorMotionMailbox>,
        base: CursorMotionPublication,
    ) -> Self {
        let reservation = mailbox.authority.revoke();
        Self {
            mailbox: mailbox.clone(),
            reservation,
            base,
        }
    }

    pub(crate) fn publish(self, position: (f64, f64)) -> bool {
        if !position.0.is_finite()
            || !position.1.is_finite()
            || position.0.round() < f64::from(i32::MIN)
            || position.0.round() > f64::from(i32::MAX)
            || position.1.round() < f64::from(i32::MIN)
            || position.1.round() > f64::from(i32::MAX)
        {
            return false;
        }
        let mut next = self.base;
        let (x, y) = (position.0.round() as i32, position.1.round() as i32);
        if !next.state.visible
            || next.state.framebuffer_id.is_none()
            || (x, y) == (next.state.x, next.state.y)
        {
            return false;
        }
        let Some(epoch) = next.desired_epoch.checked_add(1) else {
            return false;
        };
        let revision = next.revision.advance_motion();
        if revision.motion <= next.revision.motion {
            return false;
        }
        next.state.x = x;
        next.state.y = y;
        next.desired_epoch = epoch;
        next.revision = revision;
        self.mailbox
            .publish_reserved(next.encode(), self.reservation)
    }
}

/// The compositor may authorize a single speculative submission only while
/// it is blocked in the reactor wait. Closing the window is fail-closed.
#[derive(Debug)]
pub(crate) struct CursorPreviewWindow {
    authority: Arc<MotionAuthority>,
}
impl CursorPreviewWindow {
    pub(super) fn open(authority: &Arc<MotionAuthority>) -> Self {
        let generation = authority.revoke();
        let _ = authority.grant(generation);
        Self {
            authority: authority.clone(),
        }
    }
}
impl Drop for CursorPreviewWindow {
    fn drop(&mut self) {
        self.authority.revoke();
    }
}

pub(super) fn claim_early_preview(
    window: &MotionAuthority,
    mailbox: &CursorMotionMailbox,
    job: &super::KmsCommitJob,
) -> Option<LateCursorMotion> {
    let idle_permit = window.available()?;
    let (sample, permit) = mailbox.authorized_sample()?;
    let mut proof = LateCursorMotion::for_job(job, sample)?;
    let crate::native_output::runtime::AtomicCommitKind::PlaneDelta { cursor_epoch, .. } = job.kind
    else {
        return None;
    };
    // Only one future semantic step from the exact frozen transaction.
    if cursor_epoch.checked_add(1) != Some(sample.desired_epoch)
        || proof.original_revision.advance_motion() != sample.revision
    {
        return None;
    }
    if !mailbox.claim(permit) || !window.claim(idle_permit) {
        return None;
    }
    proof.early = true;
    Some(proof)
}

pub(super) fn reconcile_preview(
    provisional: &CursorMotionMailbox,
    authoritative: &CursorMotionMailbox,
    actual: CursorMotionPublication,
) -> bool {
    let Some((candidate, permit)) = provisional.authorized_sample() else {
        return false;
    };
    if !provisional.claim(permit) {
        return false;
    }
    if candidate != actual {
        return false;
    }
    authoritative.publish(Some(candidate));
    true
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn sample(x: i32, rev: CursorRevision) -> CursorMotionPublication {
        CursorMotionPublication {
            output_id: 1,
            output_generation: 7,
            desired_epoch: rev.motion.get(),
            revision: rev,
            state: AtomicCursorVisualState {
                visible: true,
                x,
                y: -x,
                hotspot_x: -2,
                framebuffer_id: Some(42),
                image_generation: 9,
                ..AtomicCursorVisualState::hidden(64, 64)
            },
        }
    }

    pub(in crate::native_output::kms_worker) fn qualified_job() -> (super::super::KmsCommitJob, CursorMotionPublication) {
        use super::super::{
            KmsBundleOwners, KmsCommitTestPolicy, KmsCursorUpdate, KmsPrimaryUpdate,
            KmsTestOnlyPolicy,
        };
        use crate::native_output::presentation::plane::PresentedCursorDelivery;
        use crate::native_output::presentation::plane_policy::{
            CursorCapabilityKey, CursorGeometryClass,
        };
        use crate::native_output::runtime::AtomicCommitKind;
        use crate::native_output::{CursorFramebufferPin, OutputReleasePlan, OutputTransaction};
        use oblivion_one::native::scheduler::NativeOutputPacingMode;
        use std::sync::Arc;
        let mut job = super::super::tests::test_job(80);
        let revision = CursorRevision::initial();
        let original = AtomicCursorVisualState {
            visible: true,
            x: 100,
            y: 100,
            framebuffer_id: Some(42),
            image_generation: 1,
            ..AtomicCursorVisualState::hidden(32, 32)
        };
        job.kind = AtomicCommitKind::PlaneDelta {
            transaction_id: job.transaction_id,
            cursor_epoch: 80,
            framebuffer_id: Some(42),
        };
        let transaction = Arc::new(
            OutputTransaction::cursor_plane_delta(
                job.output_id,
                job.transaction_id,
                job.output_epoch.get(),
                job.queued_at,
                job.fixed_target().unwrap(),
                NativeOutputPacingMode::ReactiveDouble,
                80,
                Some(original),
                OutputReleasePlan::Pageflip,
            )
            .unwrap(),
        );
        let key = CursorCapabilityKey {
            output_id: job.output_id,
            output_generation: job.output_epoch.get(),
            crtc_id: job.crtc_id,
            plane_id: 4,
            mode_width: 1920,
            mode_height: 1080,
            output_transform: 0,
            output_scale_milli: 1000,
            format: u32::from_le_bytes(*b"AR24"),
            modifier: 0,
            cursor_width: 32,
            cursor_height: 32,
            hotspot_property_available: false,
            geometry_class: CursorGeometryClass::FullyVisible,
            source_x: 0,
            source_y: 0,
            source_width: 32 << 16,
            source_height: 32 << 16,
            destination_x: 0,
            destination_y: 0,
            destination_width: 32,
            destination_height: 32,
        };
        job.owners =
            KmsBundleOwners::for_transaction(job.kind, transaction, Some(revision), Some(key))
                .unwrap();
        job.primary = KmsPrimaryUpdate::Unchanged;
        job.cursor = KmsCursorUpdate::Set(original);
        job.cursor_pin = Some(CursorFramebufferPin::for_test(42, Arc::new(())));
        job.cursor_delivery = PresentedCursorDelivery::Hardware;
        job.test_policy = KmsCommitTestPolicy::from_cursor(KmsTestOnlyPolicy::Skip);
        let latest = CursorMotionPublication {
            output_id: job.output_id.get(),
            output_generation: job.output_epoch.get(),
            desired_epoch: 81,
            revision: revision.advance_motion(),
            state: AtomicCursorVisualState {
                x: 150,
                y: 170,
                ..original
            },
        };
        (job, latest)
    }

    #[test]
    fn late_cursor_motion_preserves_logical_owner_and_qualifies_physical_payload() {
        use super::super::KmsCursorUpdate;
        let (mut job, latest) = qualified_job();
        let owner = job.owners.cursor().unwrap().transaction.clone();
        let identity = job.identity();
        assert!(job.validate_against(&owner).is_ok());
        let proof = LateCursorMotion::for_job(&job, latest).unwrap();
        job.cursor = KmsCursorUpdate::Set(proof.latest.state);
        job.owners.apply_late_motion(proof);
        assert!(job.validate_against(&owner).is_err());
        assert!(job.validate_submitted_against(&owner).is_ok());
        assert_eq!(job.identity(), identity);
        assert_eq!(job.owners.cursor().unwrap().transaction, owner);
        assert_eq!(job.owners.cursor().unwrap().revision, latest.revision);
        assert_eq!(job.cursor, KmsCursorUpdate::Set(latest.state));

        // A rejected ioctl restores exact original ownership.
        let restored = job.owners.restore_late_motion().unwrap();
        job.cursor = KmsCursorUpdate::Set(restored.original_state);
        assert!(job.validate_against(&owner).is_ok());
        assert_eq!(
            job.owners.cursor().unwrap().revision,
            restored.original_revision
        );
        assert_eq!(job.identity(), identity);
    }

    fn combined_primary_fixture(sidecar: bool) -> (super::super::KmsCommitJob, CursorMotionPublication,
        Arc<crate::native_output::OutputTransaction>) {
        use super::super::{KmsBundleOwners, KmsPrimaryUpdate};
        use crate::native_output::{OutputTransaction, OutputTransactionId, OutputSlotId, CursorPlaneAssignment};
        use crate::native_output::runtime::AtomicCommitKind;
        use oblivion_one::native::scheduler::NativeOutputPacingMode;
        use std::num::NonZeroU64;
        let (mut job, latest) = qualified_job();
        let mut cursor_owner = job.owners.cursor().unwrap().clone();
        let primary_id = OutputTransactionId::new(NonZeroU64::new(900).unwrap());
        job.transaction_id = primary_id;
        job.kind = AtomicCommitKind::CompositedPrimary { transaction_id: primary_id, frame_id: 1, framebuffer_id: 43 };
        let descriptor = Arc::new(OutputTransaction::composited(job.output_id, primary_id,
            job.output_epoch.get(), job.queued_at, job.fixed_target().unwrap(),
            NativeOutputPacingMode::ReactiveDouble, 1, 1, 1, OutputSlotId::new(1).unwrap(), 43,
            (!sidecar).then(|| cursor_owner.transaction.planes().cursor().clone()),
            oblivion_one::compositor::CompositorFrameBatchId::new(NonZeroU64::new(1).unwrap())).unwrap());
        job.owners = KmsBundleOwners::for_transaction(job.kind, descriptor.clone(),
            (!sidecar).then_some(cursor_owner.revision),
            if sidecar { None } else { cursor_owner.capability_key }).unwrap();
        if sidecar {
            cursor_owner.sidecar_id = Some(crate::native_output::presentation::plane::CursorSidecarId::new(NonZeroU64::new(5).unwrap()));
            job.owners.replace_cursor(cursor_owner);
        }
        job.primary = KmsPrimaryUpdate::Framebuffer {
            framebuffer: oblivion_one::native::kms::FramebufferId::new(43).unwrap(),
            in_fence: Some(super::super::tests::test_input_fence()), request_out_fence: false,
        };
        (job, latest, descriptor)
    }

    #[test]
    fn combined_primary_motion_preserves_carrier_and_cursor_owner() {
        use super::super::{KmsCursorUpdate, KmsTestOnlyPolicy};
        for sidecar in [false, true] {
            let (mut job, latest, descriptor) = combined_primary_fixture(sidecar);
            let identity = job.identity();
            let original_owner = job.owners.cursor().unwrap().transaction.clone();
            assert!(job.validate_against(&descriptor).is_ok());
            let proof = LateCursorMotion::for_job(&job, latest).unwrap();
            job.cursor = KmsCursorUpdate::Set(proof.latest.state);
            job.owners.apply_late_motion(proof);
            assert!(job.validate_against(&descriptor).is_err());
            assert!(job.validate_submitted_against(&descriptor).is_ok());
            assert_eq!(job.identity(), identity);
            assert_eq!(job.owners.cursor().unwrap().transaction, original_owner);
            assert_eq!(job.owners.cursor().unwrap().revision, latest.revision);
            let restored = job.owners.restore_late_motion().unwrap();
            job.cursor = KmsCursorUpdate::Set(restored.original_state);
            assert!(job.validate_against(&descriptor).is_ok());
            job.test_policy.primary = KmsTestOnlyPolicy::Required;
            assert!(LateCursorMotion::for_job(&job, latest).is_none());
        }
    }

    #[test]
    fn late_cursor_motion_rejects_incompatible_changes() {
        use super::super::KmsTestOnlyPolicy;
        let (mut job, latest) = qualified_job();
        let mut invalid = latest;
        invalid.state.x = 1910;
        assert!(LateCursorMotion::for_job(&job, invalid).is_none());
        invalid = latest;
        invalid.state.visible = false;
        assert!(LateCursorMotion::for_job(&job, invalid).is_none());
        invalid = latest;
        invalid.state.framebuffer_id = Some(43);
        assert!(LateCursorMotion::for_job(&job, invalid).is_none());
        invalid = latest;
        invalid.revision = invalid.revision.advance_image();
        assert!(LateCursorMotion::for_job(&job, invalid).is_none());
        invalid = latest;
        invalid.desired_epoch += 1;
        assert!(LateCursorMotion::for_job(&job, invalid).is_none());
        invalid = latest;
        invalid.output_generation += 1;
        assert!(LateCursorMotion::for_job(&job, invalid).is_none());
        job.test_policy.cursor = KmsTestOnlyPolicy::Required;
        assert!(LateCursorMotion::for_job(&job, latest).is_none());
    }

    #[test]
    fn cursor_motion_mailbox_checks_domain_and_only_motion() {
        let mailbox = CursorMotionMailbox::default();
        assert!(mailbox.sample().is_none());
        let old = sample(-10, CursorRevision::initial());
        let new = sample(-20, old.revision.advance_motion());
        mailbox.publish(Some(old));
        assert_eq!(mailbox.sample(), Some(old));
        assert_eq!(
            old.classify(1, 7, old.revision, &old.state),
            MotionFreshness::Exact
        );
        mailbox.publish(Some(new));
        assert_eq!(mailbox.sample(), Some(new));
        assert_eq!(
            new.classify(1, 7, old.revision, &old.state),
            MotionFreshness::NewerPosition
        );
        assert_eq!(
            new.classify(1, 8, old.revision, &old.state),
            MotionFreshness::Unknown
        );
        let mut changed = new;
        changed.state.framebuffer_id = Some(43);
        assert_eq!(
            changed.classify(1, 7, old.revision, &old.state),
            MotionFreshness::Incompatible
        );
        changed = new;
        changed.state.visible = false;
        assert_eq!(
            changed.classify(1, 7, old.revision, &old.state),
            MotionFreshness::Incompatible
        );
        mailbox.publish(None);
        assert!(mailbox.sample().is_none());
    }

    #[test]
    fn cursor_motion_mailbox_never_returns_torn_coordinates() {
        let mailbox = CursorMotionMailbox::default();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut rev = CursorRevision::initial();
                for i in 1..50_000 {
                    rev = rev.advance_motion();
                    mailbox.publish(Some(sample(i, rev)));
                }
            });
            for _ in 0..50_000 {
                if let Some(value) = mailbox.sample() {
                    assert_eq!(value.state.x, -value.state.y);
                    assert_eq!(value.revision.motion.get(), value.state.x as u64 + 1);
                    assert_eq!(value.state.framebuffer_id, Some(42));
                }
            }
        });
    }

    #[test]
    fn final_motion_selection_uses_one_observation_and_fails_closed_on_revocation() {
        let (job, latest) = qualified_job();
        let mailbox = CursorMotionMailbox::default();
        assert!(mailbox.claim_observed_motion(&job, None).allows_preview());
        mailbox.publish(Some(latest));
        let observed = mailbox.authorized_sample();
        mailbox.revoke();
        let decision = mailbox.claim_observed_motion(&job, observed);
        assert_eq!(decision, AuthoritativeLatch::Revoked);
        assert!(!decision.allows_preview());
        mailbox.publish(Some(latest));
        let proof = mailbox.claim_observed_motion(&job, mailbox.authorized_sample());
        assert!(matches!(proof, AuthoritativeLatch::Latched(p) if p.latest == latest && !p.early));
        assert!(mailbox.authorized_sample().is_none());
        let mut incompatible = latest;
        incompatible.state.framebuffer_id = Some(99);
        mailbox.publish(Some(incompatible));
        let decision = mailbox.claim_observed_motion(&job, mailbox.authorized_sample());
        assert_eq!(decision, AuthoritativeLatch::Incompatible);
        assert!(!decision.allows_preview());
        let mut unqualified = latest;
        unqualified.state.x = 1910;
        mailbox.publish(Some(unqualified));
        let decision = mailbox.claim_observed_motion(&job, mailbox.authorized_sample());
        assert_eq!(decision, AuthoritativeLatch::Unqualified);
        assert!(!decision.allows_preview());
    }

    #[test]
    fn interrupted_observation_and_revoked_exact_sample_cannot_allow_preview() {
        let (job, mut latest) = qualified_job();
        let mailbox = CursorMotionMailbox::default();
        assert_eq!(mailbox.observe_for_latch(), Ok(None));
        let super::super::KmsCursorUpdate::Set(original) = job.cursor else { unreachable!() };
        latest.state = original;
        latest.desired_epoch = 80;
        latest.revision = job.owners.cursor().unwrap().revision;
        mailbox.publish(Some(latest));
        let exact = mailbox.observe_for_latch().unwrap();
        assert!(mailbox.select_observed_motion(&job, exact, true).1.allows_preview());
        mailbox.revoke();
        assert_eq!(mailbox.select_observed_motion(&job, exact, true).1, AuthoritativeLatch::Revoked);
        // Simulate a writer preempted between revocation and publication.
        mailbox.sequence.store(1, Ordering::Release);
        assert_eq!(mailbox.observe_for_latch(), Err(()));
        mailbox.sequence.store(2, Ordering::Release);
        assert_eq!(mailbox.observe_for_latch(), Ok(None));
    }

    #[test]
    fn observation_only_never_consumes_authoritative_permit() {
        let (job, latest) = qualified_job();
        let mailbox = CursorMotionMailbox::default();
        mailbox.publish(Some(latest));
        let observed = mailbox.authorized_sample();
        assert_eq!(mailbox.select_observed_motion(&job, observed, false),
            (Some(MotionFreshness::NewerPosition), AuthoritativeLatch::Unqualified));
        assert_eq!(mailbox.authorized_sample(), observed);
        let (freshness, decision) = mailbox.select_observed_motion(&job, observed, true);
        assert_eq!(freshness, Some(MotionFreshness::NewerPosition));
        assert!(matches!(decision, AuthoritativeLatch::Latched(proof) if proof.latest == latest));
        assert!(mailbox.authorized_sample().is_none());
    }

    #[test]
    fn early_preview_requires_live_idle_window_and_exact_next_revision() {
        let (job, latest) = qualified_job();
        let mailbox = CursorMotionMailbox::default();
        let window = Arc::new(MotionAuthority::default());
        mailbox.publish(Some(latest));
        assert!(claim_early_preview(&window, &mailbox, &job).is_none());

        let guard = CursorPreviewWindow::open(&window);
        let proof = claim_early_preview(&window, &mailbox, &job).unwrap();
        assert!(proof.early);
        assert_eq!(proof.latest, latest);
        assert!(claim_early_preview(&window, &mailbox, &job).is_none());
        drop(guard);

        let guard = CursorPreviewWindow::open(&window);
        mailbox.publish(Some(latest));
        drop(guard);
        assert!(claim_early_preview(&window, &mailbox, &job).is_none());

        let _guard = CursorPreviewWindow::open(&window);
        let mut skipped = latest;
        skipped.desired_epoch += 1;
        skipped.revision = skipped.revision.advance_motion();
        mailbox.publish(Some(skipped));
        assert!(claim_early_preview(&window, &mailbox, &job).is_none());
    }

    #[test]
    fn preview_publication_requires_exact_authoritative_reconciliation() {
        let provisional = Arc::new(CursorMotionMailbox::default());
        let authoritative = CursorMotionMailbox::default();
        let base = sample(20, CursorRevision::initial());
        let mut expected = base;
        expected.state.x = 31;
        expected.state.y = -25;
        expected.revision = base.revision.advance_motion();
        expected.desired_epoch += 1;
        let publisher = CursorPreviewPublisher::reserve(&provisional, base);
        assert!(publisher.publish((30.6, -24.6)));
        assert_eq!(provisional.sample(), Some(expected));
        assert!(authoritative.sample().is_none());
        let mut mismatch = expected;
        mismatch.state.framebuffer_id = Some(99);
        assert!(!reconcile_preview(&provisional, &authoritative, mismatch));
        assert!(authoritative.sample().is_none());
        assert!(!reconcile_preview(&provisional, &authoritative, expected));
        assert!(CursorPreviewPublisher::reserve(&provisional, base).publish((30.6, -24.6)));
        assert!(reconcile_preview(&provisional, &authoritative, expected));
        assert_eq!(authoritative.sample(), Some(expected));
        assert!(!reconcile_preview(&provisional, &authoritative, expected));
    }

    #[test]
    fn preview_stale_publisher_cannot_overwrite_newer_snapshot() {
        let provisional = Arc::new(CursorMotionMailbox::default());
        let base = sample(20, CursorRevision::initial());
        let stale = CursorPreviewPublisher::reserve(&provisional, base);
        let fresh = CursorPreviewPublisher::reserve(&provisional, base);
        assert!(fresh.publish((40.0, -40.0)));
        let expected = provisional.sample().unwrap();
        assert!(!stale.publish((30.0, -30.0)));
        assert_eq!(provisional.sample(), Some(expected));
        let revoked = CursorPreviewPublisher::reserve(&provisional, base);
        provisional.revoke();
        assert!(!revoked.publish((50.0, -50.0)));
        assert!(provisional.sample().is_none());
    }

    #[test]
    fn cursor_motion_mailbox_revocation_invalidates_retained_snapshot() {
        let mailbox = CursorMotionMailbox::default();
        let old = sample(20, CursorRevision::initial());
        mailbox.publish(Some(old));
        let (_, stale) = mailbox.authorized_sample().unwrap();
        mailbox.revoke();
        assert!(mailbox.sample().is_none());
        assert!(!mailbox.claim(stale));
        let newer = sample(30, old.revision.advance_motion());
        mailbox.publish(Some(newer));
        let (observed, permit) = mailbox.authorized_sample().unwrap();
        assert_eq!(observed, newer);
        assert!(!mailbox.claim(stale));
        assert!(mailbox.claim(permit));
        assert!(!mailbox.claim(permit));
        assert!(mailbox.sample().is_none());
    }

    #[test]
    fn cursor_motion_mailbox_does_not_wait_on_writer() {
        let mailbox = CursorMotionMailbox::default();
        mailbox.sequence.store(1, Ordering::Relaxed);
        assert!(mailbox.sample().is_none());
    }
}
