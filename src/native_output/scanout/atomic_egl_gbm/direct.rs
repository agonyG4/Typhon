use super::*;
use oblivion_one::native::kms::AtomicPlaneGeometry;
use crate::native_output::kms_worker::KmsTestOnlyPolicy;
use crate::native_output::presentation::plane::CursorRevision;
use crate::native_output::presentation::transaction::{
    DirectContentDisposition, DirectPresentationStateDisposition, OutputPresentationStateKey,
    OutputProtocolObligations, OutputTransactionBuildError, classify_direct_content,
    classify_direct_presentation_state,
};
use crate::native_output::runtime::{
    discard_presentation_feedback_obligation, restore_presentation_feedback_obligation,
    take_client_cursor_presentation_feedback_batch,
};
use crate::native_output::scanout::direct_validation::first_qualified_direct_presentation_state;

fn overlay_client_probe_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_DIRECT_OVERLAY_PROBE").as_deref()
            == Some(std::ffi::OsStr::new("1"))
    })
}

// The scene's content generation advances on buffer/mapping commits. It
// cannot qualify the lifetime of the physical DRM output or its capabilities.
fn direct_output_generation_qualified(
    output_epoch: OutputEpochId,
    capability_generation: u64,
    confirmed_state: OutputPresentationStateKey,
) -> bool {
    let generation = output_epoch.get();
    capability_generation == generation && confirmed_state.output_generation == generation
}

struct DirectCandidatePresentationFlow {
    same_visual_assignment: bool,
    confirmed_state: OutputPresentationStateKey,
    requested_state: OutputPresentationStateKey,
    initial_state_disposition: Option<DirectPresentationStateDisposition>,
}

enum DirectPresentationQualification<F> {
    DeferUntilPageflip,
    PresentationRejected,
    AlreadyRepresented {
        state: OutputPresentationStateKey,
    },
    TransactionRequired {
        framebuffer: F,
        state: OutputPresentationStateKey,
        state_disposition: DirectPresentationStateDisposition,
    },
}

impl DirectCandidatePresentationFlow {
    #[allow(clippy::too_many_arguments)]
    fn new(
        candidate_key: DirectScanoutCandidateKey,
        presented_key: Option<DirectScanoutCandidateKey>,
        pending_key: Option<DirectScanoutCandidateKey>,
        confirmed_state: OutputPresentationStateKey,
        requested_state: OutputPresentationStateKey,
        pending_state: Option<OutputPresentationStateKey>,
        has_submitted_direct_assignment: bool,
    ) -> Self {
        let content_disposition =
            classify_direct_content(candidate_key, presented_key, pending_key);
        let same_visual_assignment = content_disposition != DirectContentDisposition::NewContent;
        let initial_state_disposition = same_visual_assignment.then(|| {
            if has_submitted_direct_assignment
                || (content_disposition == DirectContentDisposition::MatchesQueuedOrSubmitted
                    && pending_state.is_none())
            {
                DirectPresentationStateDisposition::DeferUntilPageflip
            } else {
                classify_direct_presentation_state(requested_state, confirmed_state, pending_state)
            }
        });

        Self {
            same_visual_assignment,
            confirmed_state,
            requested_state,
            initial_state_disposition,
        }
    }

    fn same_visual_assignment(&self) -> bool {
        self.same_visual_assignment
    }

    fn initial_state_disposition(&self) -> Option<DirectPresentationStateDisposition> {
        self.initial_state_disposition
    }

    #[cfg(test)]
    fn qualify<F, E>(
        &self,
        import_framebuffer: impl FnOnce() -> Result<F, E>,
        mut qualifies: impl FnMut(&F, OutputPresentationMode) -> bool,
    ) -> Result<DirectPresentationQualification<F>, E> {
        self.qualify_with_policy(import_framebuffer, |framebuffer, mode| {
            qualifies(framebuffer, mode).then_some(KmsTestOnlyPolicy::Skip)
        }).map(|(qualification, _)| qualification)
    }

    /// A cache miss is a request to test the frozen job, not evidence that
    /// its presentation state is already accepted by KMS.
    fn qualify_with_policy<F, E>(
        &self,
        import_framebuffer: impl FnOnce() -> Result<F, E>,
        mut policy_for_mode: impl FnMut(&F, OutputPresentationMode) -> Option<KmsTestOnlyPolicy>,
    ) -> Result<(DirectPresentationQualification<F>, KmsTestOnlyPolicy), E> {
        if self.initial_state_disposition
            == Some(DirectPresentationStateDisposition::DeferUntilPageflip)
        {
            return Ok((DirectPresentationQualification::DeferUntilPageflip, KmsTestOnlyPolicy::Skip));
        }

        let framebuffer = import_framebuffer()?;
        let mut selected_policy = KmsTestOnlyPolicy::Skip;
        let Some((state, state_disposition)) = first_qualified_direct_presentation_state(
            self.requested_state.mode,
            self.requested_state.content_type,
            self.requested_state.output_generation,
            self.confirmed_state,
            |mode| {
                let Some(policy) = policy_for_mode(&framebuffer, mode) else {
                    return false;
                };
                selected_policy = policy;
                true
            },
        ) else {
            return Ok((DirectPresentationQualification::PresentationRejected, KmsTestOnlyPolicy::Skip));
        };

        let qualification = if self.same_visual_assignment
            && state_disposition == DirectPresentationStateDisposition::AlreadyRepresented
            && selected_policy == KmsTestOnlyPolicy::Skip
        {
            DirectPresentationQualification::AlreadyRepresented { state }
        } else {
            DirectPresentationQualification::TransactionRequired {
                framebuffer,
                state,
                state_disposition,
            }
        };
        Ok((qualification, selected_policy))
    }
}

#[derive(Debug)]
enum DirectTransactionInsertError {
    Insert(OutputTransactionError),
}

fn insert_direct_transaction_and_reserve<A>(
    output_transactions: &mut OutputTransactionLedger,
    transaction: OutputTransaction,
    candidate_key: DirectScanoutCandidateKey,
    reserve: impl FnOnce(
        DirectScanoutCandidateKey,
    ) -> Result<A, crate::native_output::kms_worker::KmsWorkerAdmissionError>,
) -> Result<
    (
        Result<A, crate::native_output::kms_worker::KmsWorkerAdmissionError>,
        OutputProtocolObligations,
    ),
    DirectTransactionInsertError,
> {
    let transaction_id = transaction.id();
    output_transactions
        .insert(transaction)
        .map_err(DirectTransactionInsertError::Insert)?;
    let obligations = output_transactions
        .transaction(transaction_id)
        .expect("direct transaction was just inserted")
        .descriptor()
        .obligations();
    Ok((reserve(candidate_key), obligations))
}

#[allow(clippy::too_many_arguments)]
fn build_direct_output_transaction(
    output_id: OutputId,
    transaction_id: OutputTransactionId,
    output_generation: u64,
    created_at: MonotonicTimestampNs,
    reservation: FramePresentationReservation,
    pacing_mode: NativeOutputPacingMode,
    frame_id: u64,
    candidate_key: DirectScanoutCandidateKey,
    framebuffer_id: u32,
    cursor_assignment: Option<CursorPlaneAssignment>,
    protocol_batch_id: oblivion_one::compositor::CompositorFrameBatchId,
    direct_surface_id: u32,
    release: OutputReleasePlan,
    presentation_mode: OutputPresentationMode,
    content_type: DrmContentType,
) -> Result<OutputTransaction, OutputTransactionBuildError> {
    OutputTransaction::direct_with_bound_reservation(
        output_id,
        transaction_id,
        output_generation,
        created_at,
        reservation,
        pacing_mode,
        frame_id,
        candidate_key,
        framebuffer_id,
        cursor_assignment,
        protocol_batch_id,
        direct_surface_id,
        release,
    )
    .and_then(|transaction| transaction.with_presentation_state(presentation_mode, content_type))
}

#[allow(clippy::too_many_arguments)]
fn settle_no_visual_change_transaction(
    scanout: &mut AtomicEglGbmScanout,
    server: &mut OwnCompositorServer,
    output_transactions: &mut OutputTransactionLedger,
    output_generation: u64,
    reservation: FramePresentationReservation,
    pacing_mode: NativeOutputPacingMode,
    key: DirectScanoutCandidateKey,
    framebuffer_id: u32,
    cursor: Option<&AtomicCursorVisualState>,
    cursor_epoch: u64,
    direct_surface_id: u32,
    release: OutputReleasePlan,
    presentation_mode: OutputPresentationMode,
    content_type: DrmContentType,
) -> io::Result<bool> {
    let Some(frame_id) = server.prepared_frame_id() else {
        return Ok(true);
    };
    let frame_batch_id =
        server.take_frame_batch_for_render_with_presentation_samples(frame_id, std::iter::empty());
    let timing_safe = match reservation {
        FramePresentationReservation::Fixed(target) => server
            .commit_timing_submission_is_safe_for_batch(
                frame_batch_id,
                target.presentation_time,
                target.clock_generation,
            ),
        FramePresentationReservation::Variable(_) => {
            !server.frame_batch_has_commit_timing_claims(frame_batch_id)
        }
        _ => false,
    };
    if !timing_safe {
        server.restore_frame_batch_after_render_failure(frame_batch_id);
        return Ok(false);
    }
    let created_at = match monotonic_now_ns() {
        Ok(now) => MonotonicTimestampNs::new(now),
        Err(error) => {
            server.restore_frame_batch_after_render_failure(frame_batch_id);
            return Err(error);
        }
    };
    let transaction_id = match output_transactions.allocate_id() {
        Ok(transaction_id) => transaction_id,
        Err(error) => {
            server.restore_frame_batch_after_render_failure(frame_batch_id);
            return Err(io::Error::other(error));
        }
    };
    let transaction = match OutputTransaction::direct_with_bound_reservation(
        scanout.direct.output_id,
        transaction_id,
        output_generation,
        created_at,
        reservation,
        pacing_mode,
        frame_id,
        key,
        framebuffer_id,
        cursor.map(|state| CursorPlaneAssignment::Atomic {
            desired_epoch: cursor_epoch,
            state: Some(state.clone()),
        }),
        frame_batch_id,
        direct_surface_id,
        release,
    )
    .and_then(|transaction| transaction.with_presentation_state(presentation_mode, content_type))
    {
        Ok(transaction) => transaction,
        Err(error) => {
            server.restore_frame_batch_after_render_failure(frame_batch_id);
            return Err(io::Error::other(error));
        }
    };
    if let Err(error) = output_transactions.insert(transaction) {
        server.restore_frame_batch_after_render_failure(frame_batch_id);
        return Err(io::Error::other(error));
    }
    let obligations = output_transactions
        .transaction(transaction_id)
        .expect("direct no-visual-change transaction was just inserted")
        .descriptor()
        .obligations();
    let callback_owner_leaks = direct_terminal_callback_owner_leaks(
        server,
        transaction_id,
        obligations,
        DirectTerminalCallbackDisposition::NoVisualChange,
    );
    settle_no_visual_change_output_transaction(
        output_transactions,
        transaction_id,
        created_at,
        |obligations| {
            let batch_id = obligations.frame_batch_id().ok_or_else(|| {
                io::Error::other("no-visual-change transaction has no frame batch")
            })?;
            debug_assert_eq!(batch_id, frame_batch_id);
            server.complete_no_visual_change_frame_batch(batch_id);
            Ok(())
        },
    )
    .map_err(|error| io::Error::other(error.to_string()))?;
    scanout.note_direct_callback_owner_leaks(callback_owner_leaks);
    if callback_owner_leaks.leak_events > 0 {
        direct_scanout_debug(format_args!(
            "direct no-visual-change callback-owner leak transaction={} events={} callbacks={}",
            transaction_id.get(),
            callback_owner_leaks.leak_events,
            callback_owner_leaks.leaked_callbacks,
        ));
    }
    Ok(true)
}

impl FrozenOverlayPlan {
    #[cfg(test)]
    pub(crate) fn required_for_test(frame: OutputFrameIdentitySnapshot, required: crate::native_output::kms_worker::KmsOverlayUpdate) -> Box<Self> {
        Box::new(Self {
            output_id: frame.output_id, output_epoch: OutputEpochId::initial(),
            frame_id: frame.frame_id, transaction_id: frame.transaction_id,
            render_generation: frame.render_generation, scene_generation: 1,
            pool_generation: frame.pool_generation, framebuffer_id: frame.framebuffer_id.get(),
            candidates: Vec::new(), required: Some(required),
        })
    }

    pub(crate) fn release_required_if_complete(&mut self) {
        self.required = None;
    }

    pub(crate) fn required_epoch_matches(&self, epoch: OutputEpochId) -> bool {
        self.output_epoch == epoch
    }

    pub(crate) fn required_coverage_matches(&self, frame: OutputFrameIdentitySnapshot,
        coverage: &crate::egl_renderer::primary_coverage::PrimaryCoverage) -> bool {
        self.matches(frame, self.output_epoch, self.render_generation, self.scene_generation)
            && self.required.as_ref().is_some_and(|update|
                update.kms_updates().is_ok_and(|updates| coverage.covers_with(&updates)))
    }

    fn matches(&self, frame: OutputFrameIdentitySnapshot, epoch: OutputEpochId,
        live_render_generation: u64, live_scene_generation: u64) -> bool {
        self.output_id == frame.output_id && self.output_epoch == epoch
            && self.frame_id == frame.frame_id && self.transaction_id == frame.transaction_id
            && self.pool_generation == frame.pool_generation
            && self.framebuffer_id == frame.framebuffer_id.get()
            && self.render_generation == frame.render_generation
            && self.render_generation == live_render_generation
            && self.scene_generation == live_scene_generation
    }
}

fn full_surface_overlay_geometry(candidate: &oblivion_one::compositor::OverlayPromotionCandidate)
    -> Option<oblivion_one::native::kms::AtomicPlaneGeometry>
{
    if candidate.promoted != candidate.target || candidate.offload_geometry.is_some() { return None; }
    let target = candidate.target;
    oblivion_one::native::kms::AtomicPlaneGeometry::window_at(
        u32::try_from(target.x()).ok()?, u32::try_from(target.y()).ok()?,
        target.width(), target.height(),
    ).ok()
}

fn overlay_region_in_bounds(
    geometry: oblivion_one::native::kms::AtomicPlaneGeometry,
    buffer_width: u32, buffer_height: u32, output_width: u32, output_height: u32,
) -> bool {
    if !geometry.is_untransformed_one_to_one() { return false; }
    overlay_offload_region_in_bounds(geometry, buffer_width, buffer_height, output_width, output_height)
}

fn overlay_offload_region_in_bounds(
    geometry: AtomicPlaneGeometry, buffer_width: u32, buffer_height: u32,
    output_width: u32, output_height: u32,
) -> bool {
    // The scene already proved the mapping; independently bound the exact
    // source and destination before allowing the solver to use this edge.
    let fixed = |extent: u32| u64::from(extent) << 16;
    geometry.crtc_w != 0 && geometry.crtc_h != 0
        && geometry.has_integer_source()
        && geometry.with_rotation(geometry.rotation).is_ok()
        && geometry.src_x.checked_add(geometry.src_w).is_some_and(|end| end <= fixed(buffer_width))
        && geometry.src_y.checked_add(geometry.src_h).is_some_and(|end| end <= fixed(buffer_height))
        && geometry.crtc_x.checked_add(geometry.crtc_w).is_some_and(|end| end <= u64::from(output_width))
        && geometry.crtc_y.checked_add(geometry.crtc_h).is_some_and(|end| end <= u64::from(output_height))
}

#[test]
fn overlay_offload_bounds_validate_transformed_source_independent_of_destination() {
    let mut geometry = AtomicPlaneGeometry::cropped_source_to_output(640,480,40,20,320,240,160,200)
        .unwrap().with_rotation(8).unwrap();
    geometry.crtc_x = 100;
    geometry.crtc_y = 60;
    assert!(overlay_offload_region_in_bounds(geometry,640,480,260,260));
    assert!(!overlay_region_in_bounds(geometry,640,480,260,260));
    assert!(!overlay_offload_region_in_bounds(geometry,359,480,260,260));
    assert!(!overlay_offload_region_in_bounds(geometry,640,259,260,260));
    assert!(!overlay_offload_region_in_bounds(geometry,640,480,259,260));
    assert!(!overlay_offload_region_in_bounds(AtomicPlaneGeometry { src_w: geometry.src_w+1, ..geometry },640,480,260,260));
    assert!(!overlay_offload_region_in_bounds(AtomicPlaneGeometry { rotation: 0, ..geometry },640,480,260,260));
}

#[test]
fn overlay_region_rejects_fractional_scaling_out_of_bounds_and_overflow() {
    use oblivion_one::native::kms::AtomicPlaneGeometry;
    let good = AtomicPlaneGeometry::window_region(8, 8, 10, 10, 100, 100).unwrap();
    assert!(overlay_region_in_bounds(good, 108, 108, 110, 110));
    assert!(!overlay_region_in_bounds(good, 107, 108, 110, 110));
    assert!(!overlay_region_in_bounds(good, 108, 108, 109, 110));
    assert!(!overlay_region_in_bounds(AtomicPlaneGeometry { src_x: good.src_x + 1, ..good }, 109, 108, 110, 110));
    assert!(!overlay_region_in_bounds(AtomicPlaneGeometry { crtc_w: 99, ..good }, 108, 108, 110, 110));
    assert!(!overlay_region_in_bounds(AtomicPlaneGeometry { crtc_x: u64::MAX, ..good }, 108, 108, 110, 110));
}

/// Bounded augmenting-path matching. Unlike greedy first-fit, a flexible
/// window can move to an alternative plane to make room for a constrained
/// window. Existing-plane preference is expressed by ordered edges.
fn assign_overlay_planes(
    eligible: &[&[u32]],
    preferred: &[Option<u32>],
) -> smallvec::SmallVec<[Option<u32>; 8]> {
    fn augment(index: usize, eligible: &[&[u32]], assigned: &mut [Option<u32>],
        visited: &mut smallvec::SmallVec<[u32; 16]>) -> bool {
        // First take a free compatible plane, preserving existing placements
        // wherever an augmentation is unnecessary.
        for &plane in eligible[index] {
            if !visited.contains(&plane) && !assigned.contains(&Some(plane)) {
                assigned[index] = Some(plane);
                return true;
            }
        }
        for &plane in eligible[index] {
            if visited.contains(&plane) { continue; }
            visited.push(plane);
            if let Some(owner) = assigned.iter().position(|assigned| *assigned == Some(plane))
                && augment(owner, eligible, assigned, visited)
            {
                assigned[index] = Some(plane);
                return true;
            }
        }
        false
    }
    let mut assigned: smallvec::SmallVec<[Option<u32>; 8]> =
        smallvec::smallvec![None; eligible.len()];
    // Seed compatible physically presented assignments before matching new
    // windows. Augmentation can still move them when necessary for maximum
    // cardinality; a new window cannot steal an otherwise stable free slot.
    for (index, plane) in preferred.iter().take(eligible.len()).enumerate() {
        if let Some(plane) = *plane
            && eligible[index].contains(&plane)
            && !assigned.contains(&Some(plane))
        {
            assigned[index] = Some(plane);
        }
    }
    for index in 0..eligible.len() {
        if assigned[index].is_none() {
            augment(index, eligible, &mut assigned, &mut smallvec::SmallVec::new());
        }
    }
    assigned
}

/// Cost proxies, not measured hardware resource consumption. Source pixels
/// estimate sampling work; axis-swapping rotations are not automatically
/// counted as scaling. Exact live evidence is a preference, not a test bypass.
#[derive(Debug, Clone, Copy, Default)]
struct OverlayCandidateCost {
    destination_pixels: u64,
    source_pixels: u64,
    scaling: bool,
    transformed: bool,
    confirmed_plane: Option<u32>,
    learned_plane: Option<u32>,
}

impl OverlayCandidateCost {
    fn from_geometry(geometry: AtomicPlaneGeometry, confirmed_plane: Option<u32>) -> Self {
        let (width, height) = (geometry.src_w >> 16, geometry.src_h >> 16);
        // DRM rotate-90/270 swap the destination axes (bit positions 1/3).
        let (mapped_width, mapped_height) = if geometry.rotation & (2 | 8) != 0 {
            (height, width)
        } else { (width, height) };
        Self {
            destination_pixels: geometry.crtc_w.saturating_mul(geometry.crtc_h),
            source_pixels: width.saturating_mul(height),
            scaling: mapped_width != geometry.crtc_w || mapped_height != geometry.crtc_h,
            transformed: geometry.rotation != 1,
            confirmed_plane,
            learned_plane: None,
        }
    }
}

type OverlayAssignmentScore = (usize, u128, std::cmp::Reverse<u8>,
    std::cmp::Reverse<u8>, std::cmp::Reverse<u128>, u8, u8, u8);

/// Exact lexicographic optimization over the bounded compatibility graph.
/// Preserve maximum cardinality and covered destination area. Then minimize
/// scaler users, transformed planes and sampled source area, maximize exact
/// live assignment evidence, and finally retain existing surface assignments.
/// Exact live evidence outranks learned contextual preferences, which in
/// turn outrank ordinary retention. Only those three depend on plane identity.
fn assign_overlay_planes_costed(
    eligible: &[&[u32]],
    preferred: &[Option<u32>],
    costs: &[OverlayCandidateCost],
) -> smallvec::SmallVec<[Option<u32>; 8]> {
    use std::cmp::Reverse;
    let count = eligible.len();
    if count == 0 || count > 8 || costs.len() != count {
        return assign_overlay_planes(eligible, preferred);
    }
    // A single candidate has no subset tradeoff. For an entirely retained
    // assignment, all subset costs and both edge objectives are already
    // optimal. Do not build an augmenting graph or score the baseline.
    if count == 1 {
        let edges = eligible[0];
        let plane = costs[0].confirmed_plane.filter(|p| edges.contains(p))
            .or_else(|| costs[0].learned_plane.filter(|p| edges.contains(p)))
            .or_else(|| preferred.first().copied().flatten().filter(|p| edges.contains(p)))
            .or_else(|| edges.first().copied());
        return smallvec::smallvec![plane];
    }
    if preferred.len() >= count {
        let mut retained = smallvec::SmallVec::<[Option<u32>; 8]>::new();
        for index in 0..count {
            let Some(plane) = preferred[index] else { break; };
            let edges = eligible[index];
            if !edges.contains(&plane) || retained.contains(&Some(plane))
                || costs[index].confirmed_plane.is_some_and(|p| p != plane && edges.contains(&p))
                || costs[index].learned_plane.is_some_and(|p| p != plane && edges.contains(&p))
            { break; }
            retained.push(Some(plane));
        }
        if retained.len() == count { return retained; }
    }
    let baseline = assign_overlay_planes(eligible, preferred);
    let edge_score = |index: usize, plane: u32| (
        u8::from(costs[index].confirmed_plane == Some(plane)),
        u8::from(costs[index].learned_plane == Some(plane)),
        u8::from(preferred.get(index).copied().flatten() == Some(plane)),
    );
    let mut base_mask = 0usize;
    let mut base_edges = (0u8, 0u8, 0u8);
    for (index, plane) in baseline.iter().enumerate() {
        if let Some(plane) = *plane {
            base_mask |= 1 << index;
            let edge = edge_score(index, plane);
            base_edges.0 += edge.0;
            base_edges.1 += edge.1;
            base_edges.2 += edge.2;
        }
    }
    // If all candidates are assigned, their subset costs are fixed. Prove
    // optimality against independent upper bounds before allocating DP state.
    if base_mask.count_ones() as usize == count {
        let mut upper = (0u8, 0u8, 0u8);
        for (index, edges) in eligible.iter().enumerate() {
            upper.0 += u8::from(costs[index].confirmed_plane.is_some_and(|p| edges.contains(&p)));
            upper.1 += u8::from(costs[index].learned_plane.is_some_and(|p| edges.contains(&p)));
            upper.2 += u8::from(preferred.get(index).copied().flatten().is_some_and(|p| edges.contains(&p)));
        }
        if base_edges == upper { return baseline; }
    }
    let mut planes = smallvec::SmallVec::<[u32; 16]>::new();
    for &plane in eligible.iter().flat_map(|edges| edges.iter()) {
        if !planes.contains(&plane) {
            if planes.len() == 16 { return baseline; }
            planes.push(plane);
        }
    }
    let score = |mask: usize, evidence: u8, learned: u8, retained: u8| -> OverlayAssignmentScore {
        let mut area = 0u128;
        let mut scaling = 0u8;
        let mut transformed = 0u8;
        let mut source = 0u128;
        let mut bits = mask;
        while bits != 0 {
            let index = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let cost = costs[index];
            area += u128::from(cost.destination_pixels);
            scaling += u8::from(cost.scaling);
            transformed += u8::from(cost.transformed);
            source += u128::from(cost.source_pixels);
        }
        (mask.count_ones() as usize, area, Reverse(scaling), Reverse(transformed),
            Reverse(source), evidence, learned, retained)
    };
    let mut best_score = score(base_mask, base_edges.0, base_edges.1, base_edges.2);
    // Each subset stores lexicographically best (confirmed, learned, retained)
    // as a base-nine rank: every component is at most eight. Descending masks
    // prevent a plane from being assigned twice in the same iteration.
    const UNREACHABLE: u16 = u16::MAX;
    let mut states = [(UNREACHABLE, 0u64); 256];
    states[0] = (0, 0);
    let limit = 1usize << count;
    for (plane_index, &plane) in planes.iter().enumerate() {
        let edges = eligible.iter().enumerate().fold(0usize, |mask, (index, edges)| {
            mask | (usize::from(edges.contains(&plane)) << index)
        });
        let mut edge_ranks = [0u16; 8];
        for (index, rank) in edge_ranks[..count].iter_mut().enumerate() {
            let (confirmed, learned, retained) = edge_score(index, plane);
            *rank = u16::from(confirmed) * 81 + u16::from(learned) * 9 + u16::from(retained);
        }
        for mask in (0..limit).rev() {
            let (rank, packed) = states[mask];
            if rank == UNREACHABLE { continue; }
            let mut available = edges & !mask;
            while available != 0 {
                let index = available.trailing_zeros() as usize;
                let bit = 1usize << index;
                available &= available - 1;
                let next = mask | bit;
                let next_rank = rank + edge_ranks[index];
                if states[next].0 == UNREACHABLE || next_rank > states[next].0 {
                    states[next] = (next_rank, packed | (((plane_index + 1) as u64) << (index * 5)));
                }
            }
        }
    }
    let mut best_packed = None;
    for (mask, &(rank, packed)) in states[..limit].iter().enumerate() {
        if rank == UNREACHABLE || (mask.count_ones() as usize) < best_score.0 { continue; }
        let candidate_score = score(mask, (rank / 81) as u8, ((rank / 9) % 9) as u8, (rank % 9) as u8);
        if candidate_score > best_score {
            best_score = candidate_score;
            best_packed = Some(packed);
        }
    }
    let Some(packed) = best_packed else { return baseline; };
    (0..count).map(|index| {
        let code = ((packed >> (index * 5)) & 31) as usize;
        code.checked_sub(1).map(|plane_index| planes[plane_index])
    }).collect()
}

#[cfg(test)]
fn assign_overlay_planes_weighted(
    eligible: &[&[u32]], preferred: &[Option<u32>], pixel_weights: &[u64],
) -> smallvec::SmallVec<[Option<u32>; 8]> {
    let costs = pixel_weights.iter().map(|&destination_pixels| OverlayCandidateCost {
        destination_pixels, ..Default::default()
    }).collect::<smallvec::SmallVec<[OverlayCandidateCost; 8]>>();
    assign_overlay_planes_costed(eligible, preferred, &costs)
}

#[test]
fn weighted_overlay_matching_prefers_larger_coverage_then_stability() {
    assert_eq!(
        assign_overlay_planes_weighted(&[&[8], &[8]], &[Some(8), None], &[10, 100]).as_slice(),
        &[None, Some(8)]
    );
    assert_eq!(
        assign_overlay_planes_weighted(&[&[8], &[8]], &[None, Some(8)], &[100, 100]).as_slice(),
        &[None, Some(8)]
    );
    // A larger flexible window must not displace a smaller constrained one
    // when a second compatible plane can be used.
    assert_eq!(
        assign_overlay_planes_weighted(&[&[8,9], &[8]], &[Some(8), None], &[100, 1]).as_slice(),
        &[Some(9), Some(8)]
    );
}

#[test]
fn weighted_overlay_matching_matches_exhaustive_cost_oracle() {
    fn optimum(edges: &[&[u32]], weights: &[u64], preferences: &[Option<u32>],
        index: usize, used: &mut Vec<u32>) -> (usize, u128, u8) {
        if index == edges.len() { return (0, 0, 0); }
        let mut best = optimum(edges, weights, preferences, index + 1, used);
        for &plane in edges[index] {
            if used.contains(&plane) { continue; }
            used.push(plane);
            let suffix = optimum(edges, weights, preferences, index + 1, used);
            used.pop();
            best = best.max((suffix.0 + 1, suffix.1 + u128::from(weights[index]),
                suffix.2 + u8::from(preferences[index] == Some(plane))));
        }
        best
    }
    for mask in 0u32..512 {
        let edges: Vec<Vec<u32>> = (0..3).map(|window|
            (0..3).filter(|plane| mask & (1 << (window * 3 + plane)) != 0)
                .map(|plane| plane + 8).collect()).collect();
        let eligible: Vec<_> = edges.iter().map(Vec::as_slice).collect();
        for weights in [[1,2,4], [4,2,1], [1,1,1]] {
            for preferences in [[None,None,None], [Some(8),Some(9),Some(10)], [Some(8),Some(8),Some(9)]] {
                let assigned = assign_overlay_planes_weighted(&eligible, &preferences, &weights);
                let mut used = Vec::new();
                let mut actual = (0,0u128,0);
                for (index, plane) in assigned.iter().enumerate() {
                    if let Some(plane) = *plane {
                        assert!(eligible[index].contains(&plane) && !used.contains(&plane));
                        used.push(plane);
                        actual.0 += 1;
                        actual.1 += u128::from(weights[index]);
                        actual.2 += u8::from(preferences[index] == Some(plane));
                    }
                }
                assert_eq!(actual, optimum(&eligible, &weights, &preferences, 0, &mut Vec::new()),
                    "mask={mask}, weights={weights:?}, preferences={preferences:?}");
            }
        }
    }
}

#[test]
fn costed_overlay_matching_prefers_lower_resource_pressure_and_exact_live_evidence() {
    let costs = [
        OverlayCandidateCost::from_geometry(AtomicPlaneGeometry::full_source_to_output(640,480,320,240).unwrap(), Some(8)),
        OverlayCandidateCost::from_geometry(AtomicPlaneGeometry::fullscreen(320,240).unwrap(), None),
    ];
    assert_eq!(assign_overlay_planes_costed(&[&[8],&[8]], &[Some(8),None], &costs).as_slice(), &[None,Some(8)]);
    let rotated = OverlayCandidateCost::from_geometry(
        AtomicPlaneGeometry::full_source_to_output(240,320,320,240).unwrap().with_rotation(2).unwrap(),None);
    assert!(!rotated.scaling);
    assert!(rotated.transformed);
    let costs = [
        OverlayCandidateCost { confirmed_plane: Some(9), ..costs[1] },
        OverlayCandidateCost { confirmed_plane: Some(8), ..costs[1] },
    ];
    assert_eq!(assign_overlay_planes_costed(&[&[8,9],&[8,9]], &[Some(8),Some(9)], &costs).as_slice(), &[Some(9),Some(8)]);
}

#[test]
fn learned_overlay_preference_changes_tie_but_never_displaces_live_proof_or_cardinality() {
    let mut costs = [OverlayCandidateCost {
        destination_pixels: 100, learned_plane: Some(9), ..Default::default()
    }; 2];
    assert_eq!(assign_overlay_planes_costed(&[&[8,9]], &[Some(8)], &costs[..1]).as_slice(), &[Some(9)]);
    costs[0].confirmed_plane = Some(8);
    assert_eq!(assign_overlay_planes_costed(&[&[8,9]], &[Some(8)], &costs[..1]).as_slice(), &[Some(8)]);
    costs[0].confirmed_plane = None;
    assert_eq!(assign_overlay_planes_costed(&[&[8,9],&[9]], &[None,None], &costs).as_slice(), &[Some(8),Some(9)]);
}

#[test]
fn costed_overlay_matching_matches_multidimensional_oracle() {
    use std::cmp::Reverse;
    fn score(assignment: &[Option<u32>], costs: &[OverlayCandidateCost], preferred: &[Option<u32>]) -> OverlayAssignmentScore {
        let mut score = (0,0,Reverse(0),Reverse(0),Reverse(0),0,0,0);
        for (i,&plane) in assignment.iter().enumerate() {
            if let Some(plane) = plane {
                score.0 += 1;
                score.1 += u128::from(costs[i].destination_pixels);
                score.2.0 += u8::from(costs[i].scaling);
                score.3.0 += u8::from(costs[i].transformed);
                score.4.0 += u128::from(costs[i].source_pixels);
                score.5 += u8::from(costs[i].confirmed_plane == Some(plane));
                score.6 += u8::from(costs[i].learned_plane == Some(plane));
                score.7 += u8::from(preferred[i] == Some(plane));
            }
        }
        score
    }
    fn optimum(edges: &[&[u32]], costs: &[OverlayCandidateCost], preferred: &[Option<u32>],
        assignment: &mut Vec<Option<u32>>) -> OverlayAssignmentScore {
        if assignment.len() == edges.len() { return score(assignment,costs,preferred); }
        let i = assignment.len();
        assignment.push(None);
        let mut best = optimum(edges,costs,preferred,assignment);
        assignment.pop();
        for &plane in edges[i] {
            if assignment.contains(&Some(plane)) { continue; }
            assignment.push(Some(plane));
            best = best.max(optimum(edges,costs,preferred,assignment));
            assignment.pop();
        }
        best
    }
    for mask in 0u32..512 {
        let edges: Vec<Vec<u32>> = (0..3).map(|i| (0..3)
            .filter(|j| mask & (1 << (i*3+j)) != 0).map(|j| j+8).collect()).collect();
        let eligible: Vec<_> = edges.iter().map(Vec::as_slice).collect();
        for variant in 0..8 {
            let costs = std::array::from_fn::<_,3,_>(|i| OverlayCandidateCost {
                destination_pixels: if variant & 1 == 0 { 100 } else { (i+1) as u64*100 },
                source_pixels: (3-i) as u64*100,
                scaling: variant & 2 != 0 && i == 0,
                transformed: variant & 4 != 0 && i == 1,
                confirmed_plane: Some(10-i as u32),
                learned_plane: (variant & 4 != 0).then_some(8+i as u32),
            });
            for preferred in [[None;3],[Some(8),Some(9),Some(10)],[Some(9),Some(9),Some(8)]] {
                let assigned = assign_overlay_planes_costed(&eligible,&preferred,&costs);
                let mut used = Vec::new();
                for (i,plane) in assigned.iter().enumerate() {
                    if let Some(plane) = plane {
                        assert!(eligible[i].contains(plane) && !used.contains(plane));
                        used.push(*plane);
                    }
                }
                assert_eq!(score(&assigned,&costs,&preferred),optimum(&eligible,&costs,&preferred,&mut Vec::new()),
                    "graph={mask}, variant={variant}, preferred={preferred:?}");
            }
        }
    }
}

#[test]
fn overlay_plane_matching_avoids_greedy_starvation() {
    assert_eq!(assign_overlay_planes(&[&[8,9], &[8]], &[]).as_slice(), &[Some(9), Some(8)]);
    assert_eq!(assign_overlay_planes(&[&[8,9], &[9,8]], &[]).as_slice(), &[Some(8), Some(9)]);
    assert_eq!(assign_overlay_planes(&[&[8], &[8], &[9]], &[]).as_slice(), &[Some(8), None, Some(9)]);
}

#[test]
fn overlay_matching_preserves_live_assignments_when_possible() {
    assert_eq!(
        assign_overlay_planes(&[&[8, 9], &[8, 9]], &[None, Some(8)]).as_slice(),
        &[Some(9), Some(8)]
    );
    assert_eq!(
        assign_overlay_planes(&[&[8], &[8, 9]], &[None, Some(8)]).as_slice(),
        &[Some(8), Some(9)]
    );
}

#[test]
fn overlay_matching_is_maximal_for_every_three_by_three_graph() {
    // Exhaustive small bipartite graphs; compare to an independent
    // exhaustive assignment oracle, not to the greedy implementation.
    fn optimum(edges: &[Vec<u32>], index: usize, used: &mut Vec<u32>) -> usize {
        if index == edges.len() { return used.len(); }
        let mut best = optimum(edges, index + 1, used);
        for &plane in &edges[index] {
            if !used.contains(&plane) {
                used.push(plane);
                best = best.max(optimum(edges, index + 1, used));
                used.pop();
            }
        }
        best
    }
    for mask in 0u32..512 {
        let edges: Vec<Vec<u32>> = (0..3).map(|window|
            (0..3).filter(|plane| mask & (1 << (window * 3 + plane)) != 0)
                .map(|plane| plane + 8).collect()).collect();
        let eligible: Vec<_> = edges.iter().map(Vec::as_slice).collect();
        let expected = optimum(&edges, 0, &mut Vec::new());
        for p0 in [None, Some(8), Some(9), Some(10)] {
            for p1 in [None, Some(8), Some(9), Some(10)] {
                for p2 in [None, Some(8), Some(9), Some(10)] {
                    let assigned = assign_overlay_planes(&eligible, &[p0, p1, p2]);
                    let chosen: Vec<_> = assigned.iter().flatten().copied().collect();
                    assert_eq!(chosen.len(), expected, "mask={mask}");
                    for (index, plane) in assigned.iter().enumerate() {
                        if let Some(plane) = plane {
                            assert!(edges[index].contains(plane));
                            assert_eq!(chosen.iter().filter(|other| *other == plane).count(), 1);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn frozen_overlay_plan_matches_only_exact_ready_frame_and_live_generation() {
    use std::num::NonZeroU64;
    let output_id = oblivion_one::core::OutputId::from_raw(1).unwrap();
    let output_epoch = OutputEpochId::initial();
    let transaction_id = OutputTransactionId::new(NonZeroU64::new(7).unwrap());
    let plan = FrozenOverlayPlan {
        output_id, output_epoch, transaction_id, frame_id: 9, render_generation: 11,
        scene_generation: 13, pool_generation: 15, framebuffer_id: 42, candidates: Vec::new(), required: None,
    };
    let frame = OutputFrameIdentitySnapshot {
        output_id, transaction_id, frame_id: 9,
        protocol_batch_id: CompositorFrameBatchId::new(NonZeroU64::new(1).unwrap()),
        slot: OutputSlotId::new(0).unwrap(), framebuffer_id: FramebufferId::new(42).unwrap(),
        render_generation: 11, pool_generation: 15,
        reservation: crate::native_output::presentation::transaction::test_deferred_o1_reservation(),
    };
    assert!(plan.matches(frame, output_epoch, 11, 13));
    assert!(!plan.matches(frame, output_epoch, 12, 13));
    assert!(!plan.matches(frame, output_epoch, 11, 14));
    assert!(!plan.matches(OutputFrameIdentitySnapshot { frame_id: 10, ..frame }, output_epoch, 11, 13));
    assert!(!plan.matches(OutputFrameIdentitySnapshot { pool_generation: 16, ..frame }, output_epoch, 11, 13));
    assert!(!plan.matches(OutputFrameIdentitySnapshot { framebuffer_id: FramebufferId::new(43).unwrap(), ..frame }, output_epoch, 11, 13));
    assert!(!plan.matches(OutputFrameIdentitySnapshot { transaction_id: OutputTransactionId::new(NonZeroU64::new(8).unwrap()), ..frame }, output_epoch, 11, 13));
    assert!(!plan.matches(OutputFrameIdentitySnapshot { output_id: oblivion_one::core::OutputId::from_raw(2).unwrap(), ..frame }, output_epoch, 11, 13));
}

impl AtomicEglGbmScanout {
    pub(crate) fn prepare_cursor_dmabuf(
        &mut self, server: &OwnCompositorServer, surface: &RenderableSurface,
        key: crate::native_output::NativeCursorImageKey,
        candidate: crate::native_output::output::cursor_dmabuf::CursorDmabufCandidate,
    ) -> io::Result<crate::native_output::output::cursor_dmabuf_lease::PreparedCursorDmabuf> {
        crate::native_output::output::cursor_dmabuf_lease::PreparedCursorDmabuf::prepare(
            server, &mut self.direct.framebuffer_cache, surface, key, candidate)
    }

    #[allow(clippy::too_many_arguments)]
    /// The overlay change to carry with the next primary commit: attach the
    /// promotable window's client buffer, detach a previous attachment that
    /// no longer applies, or leave the plane alone.
    ///
    /// Never fails. Anything doubtful returns a detach (when something may be
    /// attached) or `Unchanged`, so the primary composition, which still draws
    /// every window, stays the source of truth.
    /// Select and pin overlay candidates against the same scene that will
    /// be rendered. No DRM ioctl is issued in this planning phase.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn freeze_overlay_plan(
        &mut self,
        kms: &KmsBackendSelection,
        server: &mut OwnCompositorServer,
        frame_id: u64,
        transaction_id: OutputTransactionId,
        output_epoch: OutputEpochId,
        render_generation: u64,
        pool_generation: u64,
        framebuffer_id: u32,
        presentation_mode: OutputPresentationMode,
        cursor_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery,
        rendered_scene: &crate::native_output::output::NativeSceneSnapshot,
    ) -> Option<Box<FrozenOverlayPlan>> {
        let atomic = kms.atomic()?;
        let overlays = &atomic.discovery().pipeline.overlay_planes;
        if !self.direct.overlay_promotion_enabled || overlays.is_empty() {
            return None;
        }
        let multi = super::super::atomic_direct::multi_overlay_enabled();
        if self.direct.overlay_promotion_switched_off()
            || std::env::var_os("TYPHON_VIRTUAL_RESOLUTION").is_some()
            || presentation_mode.is_async()
            || cursor_delivery == crate::native_output::presentation::plane::PresentedCursorDelivery::Software
            || render_generation != server.render_generation()
            || rendered_scene.natural_scale_presentation
            || !rendered_scene.external_overlay_surface_ids.is_empty()
            || !rendered_scene.presentation_effect_influences.is_empty()
        {
            self.direct.overlay_promotion_last = None;
            self.direct.overlay_multi_offers.clear();
            return None;
        }
        let scene_generation = server.scene_render_generation();
        let candidates = if multi {
            server.overlay_promotion_scene_candidates(8)
        } else {
            server.overlay_promotion_scene_decision().map(|candidate| vec![candidate])
        };
        let candidates = match candidates {
            Ok(candidates) => candidates,
            Err(rejection) => {
                direct_scanout_debug(format_args!("overlay promotion rejected={}", rejection.as_str()));
                self.direct.overlay_promotion_last = None;
                self.direct.overlay_multi_offers.clear();
                return None;
            }
        };
        let previous_offers = std::mem::take(&mut self.direct.overlay_multi_offers);
        let mut planned = Vec::new();
        for candidate in candidates {
            if candidate.render_generation != scene_generation { continue; }
            if let Some(candidate) = self.freeze_overlay_candidate(
                overlays, server, rendered_scene, candidate, multi, &previous_offers,
            ) {
                planned.push(candidate);
            }
        }
        // The scene planner checks visual stacking. Recheck the final
        // aligned hardware rectangles before matching, independently of zpos.
        let mut regions = smallvec::SmallVec::<[oblivion_one::native::kms::AtomicPlaneGeometry; 8]>::new();
        planned.retain(|candidate| {
            let geometry = candidate.geometry;
            let overlaps = regions.iter().any(|other| geometry.crtc_x < other.crtc_x.saturating_add(other.crtc_w)
                && other.crtc_x < geometry.crtc_x.saturating_add(geometry.crtc_w)
                && geometry.crtc_y < other.crtc_y.saturating_add(other.crtc_h)
                && other.crtc_y < geometry.crtc_y.saturating_add(geometry.crtc_h));
            if !overlaps { regions.push(geometry); }
            !overlaps
        });
        if planned.is_empty() { return None; }
        // Complete assignment before GPU submission. Unselected pins are
        // dropped now rather than occupying a READY frame unnecessarily.
        let assignments = {
            let eligible = planned.iter().map(|candidate|
                candidate.eligible_planes.as_slice()).collect::<smallvec::SmallVec<[&[u32]; 8]>>();
            let preferred = planned.iter().map(|candidate|
                candidate.preferred_plane).collect::<smallvec::SmallVec<[Option<u32>; 8]>>();
            let history_context = if !self.direct.overlay_learning.is_empty()
                && planned.iter().any(|candidate| candidate.eligible_planes.len() > 1)
            {
                oblivion_one::native::kms::color::managed_crtc_ctm_revision()
                    .map(|revision| (revision, Instant::now()))
            } else { None };
            let costs = planned.iter().map(|candidate| {
                let confirmed_plane = candidate.preferred_plane.filter(|&plane|
                    self.direct.overlay_ownership.presented_lease(plane).is_some_and(|lease|
                        lease.buffer_id() == candidate.candidate.buffer_identity.id().get()
                            && lease.geometry() == candidate.geometry));
                let mut cost = OverlayCandidateCost::from_geometry(candidate.geometry, confirmed_plane);
                if confirmed_plane.is_none()
                    && let Some((color_revision, now)) = history_context
                {
                    cost.learned_plane = self.direct.overlay_learning.preferred(
                        super::super::OverlayLearningKey {
                            output: self.direct.output_id, epoch: output_epoch.get(), color_revision,
                            plane: 0, buffer: candidate.candidate.buffer_identity.id().get(),
                            geometry: candidate.geometry,
                        }, &candidate.eligible_planes, candidate.preferred_plane, now);
                }
                cost
            }).collect::<smallvec::SmallVec<[OverlayCandidateCost; 8]>>();
            assign_overlay_planes_costed(&eligible, &preferred, &costs)
        };
        let candidates: Vec<_> = planned.into_iter().zip(assignments)
            .filter_map(|(candidate, plane)| plane.map(|plane| (candidate, plane))).collect();
        if candidates.is_empty() { return None; }
        Some(Box::new(FrozenOverlayPlan {
            output_id: self.direct.output_id, output_epoch, frame_id, transaction_id,
            render_generation, scene_generation, pool_generation, framebuffer_id, candidates, required: None,
        }))
    }

    /// Import every required attachment before rendering any incomplete
    /// primary. The plan, rather than the live scene, owns all its buffers.
    pub(crate) fn prepare_split_primary(
        &mut self,
        server: &OwnCompositorServer,
        plan: &mut FrozenOverlayPlan,
    ) -> Option<crate::egl_renderer::primary_coverage::PrimaryCoverage> {
        use crate::native_output::kms_worker::KmsOverlayUpdate;
        use crate::egl_renderer::primary_coverage::PrimaryCoverage;
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if self.direct.split_primary_inhibited
            || !*ENABLED.get_or_init(|| super::super::atomic_direct::overlay_flag_enabled(std::env::var_os("TYPHON_KMS_SPLIT_PRIMARY").as_deref()))
        {
            return None;
        }
        let mut attachments = KmsOverlayUpdate::Unchanged;
        for (frozen, plane_id) in &plan.candidates {
            let candidate = &frozen.candidate;
            let (framebuffer, _) = self.direct.framebuffer_cache.get_or_import_as(
                &candidate.buffer_identity, &candidate.buffer,
                candidate.opaque_alias.then_some(frozen.scanout_fourcc),
            ).ok()?;
            let framebuffer_id = FramebufferId::new(framebuffer.framebuffer.get())?;
            let lease = OverlayPlaneLease::new(*plane_id, candidate.surface_id, frozen.geometry,
                candidate.buffer.clone(), framebuffer,
                std::sync::Arc::clone(&self.direct.live_lease_count), server.kms_buffer_owners());
            attachments.try_push_leaf(KmsOverlayUpdate::Attach { framebuffer: framebuffer_id, geometry: frozen.geometry, lease }).ok()?;
        }
        let coverage = PrimaryCoverage::split_with_geometry(self.width, self.height,
            &attachments.kms_updates().ok()?, oblivion_one::compositor::direct_geometry_enabled())?;
        plan.required = Some(attachments);
        Some(coverage)
    }

    pub(crate) fn split_ready_can_submit(&mut self, output_epoch: OutputEpochId) -> bool {
        !self.direct.split_primary_inhibited && !self.direct.overlay_promotion_switched_off()
            && self.swapchain().is_ok_and(|swap| swap.split_ready_has_required_coverage(output_epoch))
    }

    pub(crate) fn inhibit_split_primary(&mut self) -> std::io::Result<()> {
        self.direct.split_primary_inhibited = true;
        self.queue_presented_damage_history_invalidation()
    }

    pub(crate) fn inhibit_overlay_refresh(&mut self) {
        self.direct.overlay_refresh_inhibited = true;
    }

    /// Consume only the exact rendered frame's frozen plan. Optional
    /// attachments may be discarded; split attachments retain frozen
    /// ownership even when a client publishes a later scene.
    pub(crate) fn finalize_overlay_plan(
        &mut self,
        server: &OwnCompositorServer,
        identity: OutputFrameIdentitySnapshot,
        output_epoch: OutputEpochId,
        primary_token: PageFlipToken,
        plan: Option<Box<FrozenOverlayPlan>>,
    ) -> crate::native_output::kms_worker::KmsOverlayUpdate {
        use crate::native_output::kms_worker::KmsOverlayUpdate;
        let mut plan = plan;
        if let Some(frozen) = plan.as_mut()
            && let Some(mut required) = frozen.required.take()
        {
            if frozen.matches(identity, output_epoch, frozen.render_generation, frozen.scene_generation) {
                let full_planes: smallvec::SmallVec<[u32; 4]> = frozen.candidates.iter()
                    .filter_map(|(candidate,plane)| (full_surface_overlay_geometry(&candidate.candidate)
                        == Some(candidate.geometry)).then_some(*plane)).collect();
                required.anchor_refresh_primary(primary_token,&full_planes);
                let chosen: smallvec::SmallVec<[u32; 4]> = required.kms_updates()
                    .expect("prevalidated required attachments").iter().map(|update| update.plane_id().get()).collect();
                let detaches = KmsOverlayUpdate::from_detach_planes(self.direct.overlay_planes_to_detach_except(&chosen))
                    .expect("distinct detach planes");
                self.direct.overlay_attached_plane = None;
                self.direct.overlay_multi_planned = chosen;
                return detaches.try_fuse_disjoint(required).expect("required and retired planes are disjoint");
            }
            // The caller's required-coverage contract will reject this
            // payload rather than expose the incomplete primary.
            return self.direct.take_overlay_detach("required overlay identity mismatch");
        }
        let Some(plan) = plan.filter(|plan| plan.matches(
            identity, output_epoch, server.render_generation(), server.scene_render_generation(),
        )) else {
            return self.direct.take_overlay_detach("no exact frozen overlay plan");
        };
        if self.direct.overlay_promotion_switched_off() {
            return self.overlay_detach_for_direct();
        }
        let mut chosen = smallvec::SmallVec::<[u32; 4]>::new();
        let mut attachments = KmsOverlayUpdate::Unchanged;
        for (frozen, plane_id) in plan.candidates {
            let candidate = frozen.candidate;
            if !server.surface_buffer_allocated_for_scanout(candidate.surface_id, candidate.buffer_identity.id().get()) {
                continue;
            }
            let Ok((framebuffer, _)) = self.direct.framebuffer_cache.get_or_import_as(
                &candidate.buffer_identity, &candidate.buffer,
                candidate.opaque_alias.then_some(frozen.scanout_fourcc),
            ) else { continue; };
            let Some(framebuffer_id) = FramebufferId::new(framebuffer.framebuffer.get()) else { continue; };
            let full_surface = full_surface_overlay_geometry(&candidate) == Some(frozen.geometry);
            let lease = OverlayPlaneLease::new(
                plane_id, candidate.surface_id, frozen.geometry, candidate.buffer, framebuffer,
                std::sync::Arc::clone(&self.direct.live_lease_count), server.kms_buffer_owners(),
            );
            // Only the stricter multi-window eligibility proof authorizes
            // independent retirement. Full primary composition is unchanged.
            let lease = if super::super::atomic_direct::multi_overlay_enabled()
                && candidate.offload_geometry.is_none() {
                lease.with_equivalent_primary(primary_token)
            } else { lease };
            let lease = if full_surface { lease.with_refresh_primary(primary_token) } else { lease };
            chosen.push(plane_id);
            attachments.try_push_leaf(KmsOverlayUpdate::Attach { framebuffer: framebuffer_id, geometry: frozen.geometry, lease })
                .expect("distinct attach planes");
        }
        let old_planes = self.direct.overlay_planes_to_detach_except(&chosen);
        self.direct.overlay_attached_plane = None;
        self.direct.overlay_multi_planned = chosen;
        let detaches = KmsOverlayUpdate::from_detach_planes(old_planes).expect("distinct detach planes");
        detaches.try_fuse_disjoint(attachments).expect("attach and detach sets are disjoint")
    }

    #[allow(clippy::too_many_arguments)]
    fn freeze_overlay_candidate(
        &mut self,
        overlays: &[oblivion_one::native::kms::AtomicOverlayPlaneProperties],
        server: &mut OwnCompositorServer,
        rendered_scene: &crate::native_output::output::NativeSceneSnapshot,
        candidate: oblivion_one::compositor::OverlayPromotionCandidate,
        multi: bool,
        previous_offers: &[super::super::atomic_direct::OverlayOffer],
    ) -> Option<FrozenOverlayCandidate> {
        // Every candidate must match a frozen, unmodified quad; do not
        // cover any shadow from another window or frozen external overlay.
        {
            let scene = rendered_scene;
            let target = candidate.promoted;
            if scene.shadows.iter().any(|shadow| shadow.root_surface_id != candidate.root_surface_id
                    && oblivion_one::compositor::SurfaceTargetRect::new(shadow.rect.x, shadow.rect.y, shadow.rect.width, shadow.rect.height).intersects(target))
            {
                return None;
            }
        }
        // The primary frame being queued was drawn from an earlier scene. The
        // overlay must sit exactly where that frame drew the window, or the
        // window shows twice (KWin decides layers and renders the primary in
        // one pass, so it cannot drift).
        let drawn_at = rendered_scene.surfaces.iter().find(|surface| {
                    surface.surface_id == candidate.surface_id
                        && surface.opaque_geometry_valid
                        && surface.dmabuf_buffer_id == Some(candidate.buffer_identity.id().get())
                        && surface.commit_sequence == candidate.commit_sequence.get()
                })
            .and_then(|surface| surface.bounds);
        let target = candidate.target;
        if drawn_at
            != Some(crate::native_output::output::NativeDamageRect {
                x: target.x(),
                y: target.y(),
                width: target.width(),
                height: target.height(),
            })
        {
            direct_scanout_debug(format_args!(
                "overlay promotion rejected=drawn_elsewhere drawn={drawn_at:?} now={}x{}+{}+{}",
                target.width(),
                target.height(),
                target.x(),
                target.y()
            ));
            return None;
        }
        // NVIDIA accepts TEST_ONLY for render-only buffers and then scans them
        // out corrupted, so only buffers the client allocated for scanout.
        if !server.surface_buffer_allocated_for_scanout(
            candidate.surface_id,
            candidate.buffer_identity.id().get(),
        ) {
            // Offer the client a scanout tranche so it reallocates, as the
            // direct path does for its candidate.
            server.activate_surface_scanout_hint(candidate.surface_id);
            direct_scanout_debug(format_args!(
                "overlay promotion deferred: surface={} buffer={} predates its scanout feedback",
                candidate.surface_id,
                candidate.buffer_identity.id().get(),
            ));
            return None;
        }
        let geometry = if let Some(geometry) = candidate.offload_geometry {
            // Never align a scaled or transformed crop in destination
            // coordinates: this would silently change its source sampling.
            if !overlay_offload_region_in_bounds(geometry, candidate.buffer_size.width,
                candidate.buffer_size.height, candidate.output_size.width, candidate.output_size.height)
            { return None; }
            geometry
        } else {
            let promoted = candidate.promoted;
            let src_x = u32::try_from(promoted.x().checked_sub(candidate.target.x())?).ok()?;
            let src_y = u32::try_from(promoted.y().checked_sub(candidate.target.y())?).ok()?;
            let (x, y, src_x, src_y, width, height) = align_overlay_crop(
                overlay_crop_alignment(), (candidate.target.x(), candidate.target.y()),
                (src_x, src_y), (promoted.width(), promoted.height()),
            )?;
            let geometry = AtomicPlaneGeometry::window_region(src_x, src_y, x, y, width, height).ok()?;
            if !overlay_region_in_bounds(geometry, candidate.buffer_size.width, candidate.buffer_size.height,
                candidate.output_size.width, candidate.output_size.height) { return None; }
            geometry
        };
        let (x, y, width, height) = (
            u32::try_from(geometry.crtc_x).ok()?, u32::try_from(geometry.crtc_y).ok()?,
            u32::try_from(geometry.crtc_w).ok()?, u32::try_from(geometry.crtc_h).ok()?,
        );
        let seen = (candidate.surface_id, x, y, width, height);
        let stable = if multi {
            let count = super::super::atomic_direct::next_overlay_offer_count(previous_offers, seen);
            self.direct.overlay_multi_offers.push((seen, count));
            count >= super::super::atomic_direct::OVERLAY_STABLE_OFFERS
        } else {
            self.direct.overlay_offer_is_stable(seen)
        };
        if !stable { return None; }
        let Some(modifier) = candidate
            .buffer
            .planes()
            .first()
            .map(|plane| plane.descriptor().modifier.0)
        else {
            return None;
        };
        // An ARGB buffer the client declared opaque is scanned out as XRGB.
        let scanout_fourcc = if candidate.opaque_alias {
            oblivion_one::render_backend::buffer::DrmFormat::XRGB8888_FOURCC
        } else {
            candidate.buffer.format().as_fourcc()
        };
        let previous = self.direct.overlay_ownership.presented_plane_ids().find(|id|
            self.direct.overlay_ownership.presented_lease(*id).is_some_and(|lease| lease.surface_id() == candidate.surface_id));
        let mut eligible_planes = smallvec::SmallVec::<[u32; 4]>::new();
        for overlay in overlays {
            if overlay.supports_geometry(scanout_fourcc, modifier, geometry) {
                if Some(overlay.plane_id.get()) == previous {
                    eligible_planes.insert(0, overlay.plane_id.get());
                } else {
                    eligible_planes.push(overlay.plane_id.get());
                }
            }
        }
        if eligible_planes.is_empty() { return None; }
        let buffer_use = server.kms_buffer_owners().acquire(candidate.buffer_identity.id().get());
        Some(FrozenOverlayCandidate { candidate, geometry, scanout_fourcc, eligible_planes, preferred_plane: previous, _buffer_use: buffer_use })
    }

    pub(crate) fn has_refreshable_overlay(&self, primary_token: PageFlipToken) -> bool {
        !self.direct.overlay_refresh_inhibited && !self.direct.split_primary_inhibited
            && self.direct.overlay_ownership.presented_plane_ids().any(|id|
                self.direct.overlay_ownership.presented_lease(id).is_some_and(|lease|
                    lease.refresh_matches(primary_token,lease.surface_id(),lease.geometry())))
    }

    /// Refresh exactly the same full opaque surface, on exactly its existing
    /// plane. Reject any geometry/format/identity change that needs a primary.
    pub(crate) fn prepare_overlay_refresh(
        &mut self,
        kms: &KmsBackendSelection,
        server: &OwnCompositorServer,
        primary_token: PageFlipToken,
        previous: &crate::native_output::output::NativeSceneSnapshot,
        next: &crate::native_output::output::NativeSceneSnapshot,
        changed: &[u32],
    ) -> Option<crate::native_output::kms_worker::KmsOverlayUpdate> {
        use crate::native_output::kms_worker::KmsOverlayUpdate;
        if self.direct.overlay_refresh_inhibited || self.direct.split_primary_inhibited
            || self.direct.overlay_promotion_switched_off()
            || changed.is_empty() || changed.len() > 8 || self.has_staged_gpu_screencopy()
        { return None; }
        let atomic = kms.atomic()?;
        let candidates = server.overlay_promotion_scene_candidates(8).ok()?;
        let mut attachments = KmsOverlayUpdate::Unchanged;
        for &surface_id in changed {
            let candidate = candidates.iter().find(|candidate| candidate.surface_id == surface_id)?;
            let geometry = full_surface_overlay_geometry(candidate)?;
            if !overlay_region_in_bounds(geometry, candidate.buffer_size.width, candidate.buffer_size.height,
                candidate.output_size.width, candidate.output_size.height) {
                return None;
            }
            let old = previous.surfaces.iter().find(|surface| surface.surface_id == surface_id)?;
            let new = next.surfaces.iter().find(|surface| surface.surface_id == surface_id)?;
            let bounds = crate::native_output::output::NativeDamageRect {
                x: candidate.target.x(), y: candidate.target.y(),
                width: candidate.target.width(), height: candidate.target.height(),
            };
            if old.bounds != Some(bounds) || new.bounds != Some(bounds)
                || new.dmabuf_buffer_id != Some(candidate.buffer_identity.id().get())
                || new.commit_sequence != candidate.commit_sequence.get()
                || !server.surface_buffer_allocated_for_scanout(surface_id,candidate.buffer_identity.id().get())
            { return None; }
            let plane_id = self.direct.overlay_ownership.presented_plane_ids().find(|id|
                self.direct.overlay_ownership.presented_lease(*id).is_some_and(|lease|
                    lease.refresh_matches(primary_token,surface_id,geometry)
                        && old.dmabuf_buffer_id == Some(lease.buffer_id())))?;
            let scanout_fourcc = if candidate.opaque_alias {
                oblivion_one::render_backend::buffer::DrmFormat::XRGB8888_FOURCC
            } else { candidate.buffer.format().as_fourcc() };
            let modifier = candidate.buffer.planes().first()?.descriptor().modifier.0;
            if !atomic.discovery().pipeline.overlay_planes.iter().any(|plane|
                plane.plane_id.get()==plane_id && plane.supports(scanout_fourcc,modifier))
            { return None; }
            let (fb,_) = self.direct.framebuffer_cache.get_or_import_as(&candidate.buffer_identity,
                &candidate.buffer,candidate.opaque_alias.then_some(scanout_fourcc)).ok()?;
            let framebuffer = FramebufferId::new(fb.framebuffer.get())?;
            let lease = OverlayPlaneLease::new(plane_id,surface_id,geometry,candidate.buffer.clone(),fb,
                std::sync::Arc::clone(&self.direct.live_lease_count),server.kms_buffer_owners())
                .with_refresh_primary(primary_token);
            attachments.try_push_leaf(KmsOverlayUpdate::Attach { framebuffer,geometry,lease }).ok()?;
        }
        Some(attachments)
    }

    /// Optional A/B switch retirement may use a plane-only commit even
    /// when no frame is dirty. The primary must be the proven equivalent
    /// frame for every visible overlay; otherwise normal composition wins.
    pub(crate) fn overlay_retirement_planes(&mut self, primary_token: PageFlipToken) -> Option<Vec<u32>> {
        if self.direct.overlay_ownership.presented_plane_ids().next().is_none()
            || !self.direct.overlay_promotion_switched_off()
        { return None; }
        self.direct.overlay_ownership.equivalent_retirement_planes(primary_token)
    }

    /// A split or refreshed plane cannot be detached to an older primary.
    /// The A/B switch must request a composed replacement instead.
    pub(crate) fn overlay_switch_requires_recomposition(&mut self, primary_token: PageFlipToken) -> bool {
        self.direct.overlay_ownership.presented_plane_ids().next().is_some()
            && self.direct.overlay_promotion_switched_off()
            && self.direct.overlay_ownership.equivalent_retirement_planes(primary_token).is_none()
    }

    pub(crate) fn forget_retired_overlay_plan(&mut self) {
        self.direct.overlay_attached_plane = None;
        self.direct.overlay_multi_planned.clear();
        self.direct.overlay_promotion_last = None;
        self.direct.overlay_multi_offers.clear();
    }

    /// Speculative registration only. No KMS queue permit, fence wait,
    /// sample, lease or Wayland obligation is acquired here.
    pub(crate) fn prepare_pending_direct(
        &mut self,
        server: &OwnCompositorServer,
        root: Option<u32>,
        width: u32,
        height: u32,
        published: Option<&oblivion_one::compositor::DirectScanoutSceneCandidate>,
        allow_new_preparation: bool,
        deadline: Option<std::time::Instant>,
    ) {
        if !allow_new_preparation && self.direct.pending_preparation.is_none() {
            return;
        }
        let now = std::time::Instant::now();
        let prep = root.and_then(|root| server.pending_direct_preparation(root, now));
        // A matching ready publication may consume the record in normal
        // admission later this cycle. Otherwise cancel stale evidence.
        let keep = self.direct.pending_preparation.as_ref().is_some_and(|record| {
            record.reservation.is_current(now, prep.as_ref().map(|p| p.reservation), published)
        });
        if keep { return; }
        if let Some(old) = self.direct.pending_preparation.take() {
            if old.framebuffer.is_some() {
                self.direct.preparation_predictor.observe_outcome(false, now);
            }
        }
        if !allow_new_preparation {
            return;
        }
        let (Some(root), Some(prep)) = (root, prep) else { return; };
        if !self.direct.allocation_stability.may_prepare(prep.reservation.owner()) {
            return;
        }
        let mut record = super::super::atomic_direct::PendingDirectPreparationRecord {
            reservation: prep.reservation,
            framebuffer: None,
        };
        let size = prep.buffer.size();
        if size.width == width && size.height == height
            && server.surface_buffer_allocated_for_scanout(root, prep.identity.id().get())
            && prep.buffer.planes().first().is_some_and(|plane| {
                self.dmabuf_scanout_capabilities.supports(
                    prep.buffer.format().as_fourcc(), plane.descriptor().modifier.0)
            })
        {
            let started = std::time::Instant::now();
            if !self.direct.preparation_predictor.permit(prep.reservation, started, deadline) {
                return;
            }
            match self.direct.framebuffer_cache.prepare_if_spare(prep.identity, prep.buffer) {
                Ok(Some(framebuffer)) => {
                    self.direct.preparation_predictor.observe_import(started.elapsed());
                    self.direct.counters.pending_prepare_imports = self.direct.counters.pending_prepare_imports.saturating_add(1);
                    record.framebuffer = Some(framebuffer);
                }
                Ok(None) => {}
                Err(error) => {
                    self.direct.preparation_predictor.observe_import(started.elapsed());
                    self.direct.preparation_predictor.observe_outcome(false, std::time::Instant::now());
                    self.direct.counters.pending_prepare_failures = self.direct.counters.pending_prepare_failures.saturating_add(1);
                    direct_scanout_debug(format_args!("pending direct preparation skipped: {error}"));
                }
            }
        }
        self.direct.pending_preparation = Some(record);
    }

    /// A direct primary commit replaces the composition the overlay sat on, so
    /// it must take any attached overlay away with it.
    pub(crate) fn overlay_detach_for_direct(
        &mut self,
    ) -> crate::native_output::kms_worker::KmsOverlayUpdate {
        self.direct.overlay_promotion_last = None;
        self.direct.overlay_multi_offers.clear();
        self.direct.take_overlay_detach("direct scanout")
    }

    pub(crate) fn note_overlay_rejection_hint(&mut self, hint: super::super::OverlayRejectionHint) {
        if hint.key.output == self.direct.output_id
            && hint.key.epoch == self.direct.output_epoch.get()
            && oblivion_one::native::kms::color::managed_crtc_ctm_revision() == Some(hint.key.color_revision)
        {
            self.direct.overlay_learning.observe(hint.key, false, hint.observed_at);
        }
    }

    /// A flip that changed an overlay plane completed; see
    /// `OverlayPlaneOwnership::present_completed`.
    pub(crate) fn complete_overlay_flip(
        &mut self,
        attached: Option<OverlayPlaneLease>,
        detached_plane: Option<u32>,
    ) -> smallvec::SmallVec<[OverlayPlaneLease; 2]> {
        if let Some(lease) = attached.as_ref()
            && let Some(color_revision) = oblivion_one::native::kms::color::managed_crtc_ctm_revision()
        {
            self.direct.overlay_learning.observe(super::super::OverlayLearningKey {
                output: self.direct.output_id, epoch: self.direct.output_epoch.get(), color_revision,
                plane: lease.plane_id(), buffer: lease.buffer_id(), geometry: lease.geometry(),
            }, true, Instant::now());
        }
        self.direct
            .overlay_ownership
            .present_completed(attached, detached_plane)
    }

    /// Diagnostic only: once per kind of client buffer, TEST_ONLY it on the
    /// overlay plane next to a primary plane showing the same framebuffer and
    /// log the verdict. Never commits and never changes the direct decision.
    fn probe_overlay_for_client_buffer(
        &mut self,
        kms: &KmsBackendSelection,
        candidate: &oblivion_one::compositor::DirectScanoutSceneCandidate,
        framebuffer: FramebufferId,
    ) {
        let Some(atomic) = kms.atomic() else {
            return;
        };
        let Some(overlay) = atomic.discovery().pipeline.overlay_planes.first() else {
            return;
        };
        let Some(modifier) = candidate
            .buffer
            .planes()
            .first()
            .map(|plane| plane.descriptor().modifier.0)
        else {
            return;
        };
        let fourcc = candidate.buffer.format().as_fourcc();
        let key = OverlayClientProbeKey {
            overlay_plane_id: overlay.plane_id.get(),
            fourcc,
            modifier,
            source_width: candidate.buffer_size.width,
            source_height: candidate.buffer_size.height,
            output_width: candidate.output_size.width,
            output_height: candidate.output_size.height,
            offset_x: 0,
            offset_y: 0,
        };
        let (result, first_observation) = self.direct.overlay_client_probe.observe(
            key,
            overlay.supports(fourcc, modifier),
            || {
                let geometry =
                    oblivion_one::native::kms::AtomicPlaneGeometry::full_source_to_output(
                        key.source_width,
                        key.source_height,
                        key.output_width,
                        key.output_height,
                    )
                    .map_err(|error| error.to_string())?;
                atomic
                    .commit_submitter()
                    .test_primary_with_overlay(framebuffer, 0, framebuffer, geometry)
                    .map_err(|error| error.to_string())
            },
        );
        if first_observation {
            println!(
                "native overlay probe: client buffer {} modifier={:#x} {}x{} -> {}x{}: {}",
                String::from_utf8_lossy(&fourcc.to_le_bytes()),
                modifier,
                key.source_width,
                key.source_height,
                key.output_width,
                key.output_height,
                result.describe(),
            );
        }
    }

    pub(crate) fn try_direct_scanout(
        &mut self,
        kms: &KmsBackendSelection,
        server: &mut OwnCompositorServer,
        output_transactions: &mut OutputTransactionLedger,
        inspected_candidate: Option<(oblivion_one::compositor::DirectScanoutSceneCandidate, u64)>,
        reservations: DirectReservationOptions,
        cursor: Option<&AtomicCursorVisualState>,
        cursor_source_key: Option<NativeCursorImageKey>,
        cursor_revision: Option<CursorRevision>,
        cursor_epoch: u64,
        pacing_mode: NativeOutputPacingMode,
        confirmed_presentation_state: OutputPresentationStateKey,
        worker: Option<&crate::native_output::kms_worker::KmsCommitWorkerHandle>,
        vrr_policy: VrrPolicy,
    ) -> io::Result<DirectScanoutAttempt> {
        self.direct.counters.candidate_checks += 1;
        let sync_readiness = DirectSyncReadiness::from_capabilities(
            // direct_scanout_scene_candidate() only exposes published
            // attachments, which means unresolved acquire work has already
            // been withheld by compositor publication ordering.
            true,
            true,
            kms.atomic().is_some(),
            kms.atomic()
                .is_some_and(|atomic| atomic.discovery().optional.in_fence_fd),
            kms.atomic()
                .is_some_and(|atomic| atomic.discovery().optional.out_fence_ptr),
            false,
        );
        match &sync_readiness {
            DirectSyncReadiness::Qualified {
                in_fence,
                release_mode,
            } => {
                debug_assert!(in_fence.is_none(), "publication still requires acquire readiness");
                direct_scanout_debug(format_args!(
                    "synchronization qualified release_mode={release_mode:?}"
                ));
            }
            DirectSyncReadiness::Unsupported(reason) => {
                direct_scanout_debug(format_args!("synchronization rejected: {reason}"));
                return Ok(DirectScanoutAttempt::Fallback(reason));
            }
        }
        // A positive scheduler decision is equivalent to full analysis for
        // an eligible source. Never reuse a negative decision, and never
        // carry this evidence across cycles or through mutating service.
        let decision = match inspected_candidate {
            Some((candidate, generation))
                if server.direct_scanout_candidate_still_current(&candidate, generation) =>
            {
                Ok(candidate)
            }
            _ => server.direct_scanout_scene_candidate(),
        };
        let candidate = match decision {
            Ok(candidate) => {
                let debug_key = (
                    candidate.surface_id,
                    candidate.buffer_identity.id().get(),
                    candidate.generation,
                    candidate.commit_sequence.get(),
                );
                if self.direct.last_debug_candidate != Some(debug_key) {
                    direct_scanout_debug(format_args!(
                        "candidate surface={} buffer={} generation={} commit={}",
                        candidate.surface_id,
                        candidate.buffer_identity.id().get(),
                        candidate.generation,
                        candidate.commit_sequence.get(),
                    ));
                    self.direct.last_debug_candidate = Some(debug_key);
                }
                candidate
            }
            Err(rejection) => {
                direct_scanout_debug(format_args!("candidate rejected={}", rejection.as_str()));
                return Ok(DirectScanoutAttempt::Rejected(rejection));
            }
        };
        // A plane accepting the format and modifier does not prove the client
        // allocated the buffer for scanout. Xwayland only asks GBM for a
        // scanout allocation after the surface's feedback offers a scanout
        // tranche, and NVIDIA passes TEST_ONLY for its render-only buffers
        // while scanning them out corrupted.
        let allocation_qualified = server.surface_buffer_allocated_for_scanout(
            candidate.surface_id,
            candidate.buffer_identity.id().get(),
        );
        let stable_allocation = self.direct.allocation_stability.allow(
            candidate.surface_id,
            candidate.surface_presentation_generation,
            candidate.buffer_identity.id().get(),
            candidate.content_epoch,
            allocation_qualified,
        );
        if !allocation_qualified {
            server.activate_surface_scanout_hint(candidate.surface_id);
            direct_scanout_debug(format_args!(
                "candidate deferred: surface={} buffer={} predates its scanout feedback",
                candidate.surface_id,
                candidate.buffer_identity.id().get(),
            ));
            return Ok(DirectScanoutAttempt::Fallback(
                "scanout_allocation_unproven",
            ));
        }
        if !stable_allocation {
            return Ok(DirectScanoutAttempt::Fallback(
                "scanout_allocation_pool_unstable",
            ));
        }
        let output_generation = self.direct.output_epoch.get();
        let output_generation_qualified = direct_output_generation_qualified(
            self.direct.output_epoch,
            self.async_output_generation,
            confirmed_presentation_state,
        );
        let fullscreen_metrics = server.fullscreen_render_plan_metrics();
        let solitary_fullscreen = fullscreen_metrics.fullscreen_composition_active
            && fullscreen_metrics.owner_root_surface_id == Some(candidate.root_surface_id)
            && fullscreen_metrics.solitary_tree_active;
        let (vrr_policy, vrr_owner) = server.vrr_scene_policy(vrr_policy, fullscreen_metrics);
        let effective_presentation = EffectivePresentation::decide(
            TearingPolicy::configured(),
            vrr_policy,
            candidate.presentation,
            AsyncEligibility {
                solitary_fullscreen,
                async_hint: candidate.presentation.hint.is_async() && !oblivion_one::compositor::direct_geometry_enabled(),
                backend_capable: kms
                    .atomic()
                    .is_some_and(|atomic| atomic.discovery().optional.async_page_flip),
                async_format_supported: candidate
                    .buffer
                    .planes()
                    .first()
                    .zip(kms.atomic())
                    .is_some_and(|(plane, atomic)| {
                        atomic.discovery().plane_async_scanout_formats.contains(
                            &oblivion_one::native::kms::DrmFormatModifierPair {
                                fourcc: candidate.buffer.format().as_fourcc(),
                                modifier: plane.descriptor().modifier.0,
                            },
                        )
                    }),
                output_generation_qualified,
                explicit_sync_ready: matches!(
                    &sync_readiness,
                    DirectSyncReadiness::Qualified { in_fence: None, .. }
                ),
                commit_timing_safe: self.direct.ownership.submitted.is_none(),
                kms_lane_free: self.direct.ownership.submitted.is_none(),
                async_test_only_accepted: kms.async_page_flip_capable(),
                cursor_visible: cursor.is_some_and(|state| state.visible),
                non_primary_plane_active: self.direct.overlay_planes_may_need_retirement(),
                modeset_required: kms
                    .resolved_content_type(candidate.presentation.content_type.drm_value())
                    != confirmed_presentation_state.content_type,
                ..AsyncEligibility::default()
            },
            VrrEligibility {
                auto_candidate: vrr_owner == Some(candidate.root_surface_id)
                    && solitary_fullscreen,
                backend_capable: kms.effective_kind()
                    == oblivion_one::native::kms::KmsBackendKind::Atomic,
                connector_capable: kms.atomic_connector_vrr_capable(),
                crtc_property_available: kms.atomic_crtc_vrr_property_available(),
                output_generation_qualified,
                exact_kms_qualified: !self.vrr_generation_rejected(output_generation),
                transition_supported: true,
                cadence_unstable: self.vrr_cadence_unstable,
            },
        );
        let mut presentation_mode = effective_presentation.mode;
        if oblivion_one::compositor::direct_geometry_enabled() && presentation_mode.is_async() {
            presentation_mode = OutputPresentationMode::Vsync;
        }
        let content_type =
            kms.resolved_content_type(effective_presentation.content_type.drm_value());
        self.direct.counters.candidates_accepted += 1;
        let Some(candidate_key) = direct_candidate_key(
            &candidate,
            self.direct.output_id,
            self.direct.output_epoch,
            cursor,
        ) else {
            return Ok(DirectScanoutAttempt::Fallback("candidate_key_invalid"));
        };
        let release = match &sync_readiness {
            DirectSyncReadiness::Qualified { release_mode, .. } => match release_mode {
                DirectReleaseMode::Pageflip => OutputReleasePlan::Pageflip,
                DirectReleaseMode::OutFence => OutputReleasePlan::OutFenceThenPageflip,
            },
            DirectSyncReadiness::Unsupported(_) => unreachable!("checked above"),
        };
        if output_transactions.has_queued_direct_candidate(candidate_key) {
            return Ok(DirectScanoutAttempt::TimingDeferred);
        }
        let presented_key = self
            .direct
            .ownership
            .presented
            .as_ref()
            .map(|frame| frame.lease.key());
        let submitted_key = self
            .direct
            .ownership
            .submitted
            .as_ref()
            .map(|frame| frame.lease.key());
        let pending_direct_state = output_transactions
            .pending_direct_presentation_state(candidate_key)
            .or_else(|| {
                self.direct
                    .ownership
                    .submitted
                    .as_ref()
                    .filter(|frame| frame.lease.key() == candidate_key)
                    .map(|frame| {
                        let validation = frame.lease.validation_key();
                        OutputPresentationStateKey {
                            mode: validation.presentation_mode,
                            content_type: validation.content_type,
                            output_generation: validation.output_generation,
                        }
                    })
            });
        let has_submitted_direct_assignment = output_transactions
            .submitted_direct_presentation_state()
            .is_some()
            || self.direct.ownership.submitted.is_some();
        let pending_key = pending_direct_state
            .map(|_| candidate_key)
            .or(submitted_key);
        let requested_state = OutputPresentationStateKey {
            mode: presentation_mode,
            content_type,
            output_generation: self.direct.output_epoch.get(),
        };
        let presentation_flow = DirectCandidatePresentationFlow::new(
            candidate_key,
            presented_key,
            pending_key,
            confirmed_presentation_state,
            requested_state,
            pending_direct_state,
            has_submitted_direct_assignment,
        );
        if presentation_flow.initial_state_disposition()
            == Some(DirectPresentationStateDisposition::DeferUntilPageflip)
        {
            return Ok(DirectScanoutAttempt::TimingDeferred);
        }
        if candidate.buffer.planes().is_empty() {
            return Ok(DirectScanoutAttempt::Fallback("candidate_plane_missing"));
        }
        let candidate_format = candidate.buffer.format().as_fourcc();
        let candidate_modifier = candidate.buffer.planes()[0].descriptor().modifier.0;
        if !self
            .dmabuf_scanout_capabilities
            .supports(candidate_format, candidate_modifier)
        {
            server.activate_surface_scanout_hint(candidate.surface_id);
            direct_scanout_debug(format_args!(
                "candidate rejected before import: primary plane {} does not support format={:#x} modifier={:#x}",
                self.dmabuf_scanout_capabilities.primary_plane_id,
                candidate_format,
                candidate_modifier,
            ));
            return Ok(DirectScanoutAttempt::Fallback(
                "primary_plane_format_modifier_unsupported",
            ));
        }
        let Some(worker) = worker else {
            self.note_direct_worker_admission_rejected(false);
            return Ok(DirectScanoutAttempt::Fallback("worker_unavailable"));
        };
        let atomic = kms
            .atomic()
            .expect("qualified direct scanout requires an Atomic backend");
        if candidate.primary_geometry.is_some_and(|geometry|
            !atomic.discovery().pipeline.plane_props.supports_rotation(geometry.rotation))
        {
            return Ok(DirectScanoutAttempt::Fallback("primary_plane_rotation_unsupported"));
        }
        let release_mode = match &sync_readiness {
            DirectSyncReadiness::Qualified { release_mode, .. } => *release_mode,
            DirectSyncReadiness::Unsupported(_) => unreachable!("checked above"),
        };
        let Some(color_revision) = oblivion_one::native::kms::color::managed_crtc_ctm_revision() else {
            return Ok(DirectScanoutAttempt::Fallback("direct_color_state_unstable"));
        };
        let validation_key = DirectPlaneValidationKey {
            output_id: self.direct.output_id,
            output_generation: self.direct.output_epoch.get(),
            crtc_id: atomic.discovery().pipeline.crtc.get(),
            primary_plane_id: atomic.discovery().pipeline.plane.get(),
            mode_width: self.width,
            mode_height: self.height,
            format: candidate_format,
            modifier: candidate_modifier,
            buffer_width: candidate.buffer.size().width,
            buffer_height: candidate.buffer.size().height,
            plane_layout_hash: plane_layout_hash(&candidate.buffer),
            primary_geometry: candidate.primary_geometry,
            color_revision,
            cursor_atomic_key: direct_cursor_atomic_validation_key(
                cursor,
                true,
                atomic
                    .discovery()
                    .cursor_plane
                    .as_ref()
                    .map(|plane| plane.plane_id),
            ),
            synchronization_key: synchronization_contract_key(
                matches!(
                    &sync_readiness,
                    DirectSyncReadiness::Qualified {
                        in_fence: Some(_),
                        ..
                    }
                ),
                matches!(release_mode, DirectReleaseMode::OutFence),
                match release_mode {
                    DirectReleaseMode::Pageflip => DirectValidationReleaseMode::Pageflip,
                    DirectReleaseMode::OutFence => DirectValidationReleaseMode::OutFence,
                },
            ),
            presentation_mode,
            content_type,
        };
        if candidate.viewport_identity_metadata_present
            && candidate.primary_geometry.is_none()
            && !self.direct.identity_viewport_metadata_logged
        {
            direct_scanout_debug(format_args!(
                "accepted identity viewport metadata surface={} buffer={}x{} output={}x{}",
                candidate.surface_id,
                candidate.buffer_size.width,
                candidate.buffer_size.height,
                candidate.output_size.width,
                candidate.output_size.height,
            ));
            self.direct.identity_viewport_metadata_logged = true;
        }
        let requested_presentation_mode = presentation_mode;
        let mut qualified_validation_key = None;
        // An overlay retirement changes the complete atomic assignment.
        // Even a positive primary-only cache entry cannot qualify that job.
        let overlay_assignment = !self.direct.overlay_ownership.is_empty()
            || self.direct.overlay_planes_may_need_retirement();
        let cache_eligible = !overlay_assignment && validation_key.synchronization_key & 1 == 0;
        let pending_record = self.direct.pending_preparation.take();
        let had_preparation = pending_record.as_ref().is_some_and(|r| r.framebuffer.is_some());
        let prepared_framebuffer = pending_record
            .and_then(|record| record.take_for_published(&candidate, std::time::Instant::now()));
        let mut prediction_reused = false;
        let pending_prepare_reuses = &mut self.direct.counters.pending_prepare_reuses;
        let import_attempts = &mut self.direct.counters.import_attempts;
        let import_failures = &mut self.direct.counters.import_failures;
        let import_cache_hits = &mut self.direct.counters.import_cache_hits;
        let framebuffer_cache = &mut self.direct.framebuffer_cache;
        let validation_cache_hits = &mut self.direct.counters.validation_cache_hits;
        let validation_cache_misses = &mut self.direct.counters.validation_cache_misses;
        let overlay_bypasses = &mut self.direct.counters.validation_overlay_bypasses;
        let in_fence_bypasses = &mut self.direct.counters.validation_in_fence_bypasses;
        let validation_cache = &mut self.direct.validation_cache;
        let rejection_cooldown_hits = &mut self.direct.counters.validation_rejection_cooldown_hits;
        let qualification = presentation_flow.qualify_with_policy(
            || {
                *import_attempts = import_attempts.saturating_add(1);
                match framebuffer_cache.get_or_import(&candidate.buffer_identity, &candidate.buffer)
                {
                    Ok((framebuffer, cache_hit)) => {
                        if cache_hit {
                            *import_cache_hits = import_cache_hits.saturating_add(1);
                            if prepared_framebuffer.as_ref().is_some_and(|prepared| {
                                prepared.as_ptr() == std::sync::Arc::as_ptr(&framebuffer)
                            }) {
                                *pending_prepare_reuses = pending_prepare_reuses.saturating_add(1);
                                prediction_reused = true;
                            }
                        }
                        direct_scanout_debug(if cache_hit {
                            "import cache hit"
                        } else {
                            "imported dma-buf framebuffer"
                        });
                        Ok(framebuffer)
                    }
                    Err(error) => {
                        *import_failures = import_failures.saturating_add(1);
                        Err(error)
                    }
                }
            },
            |framebuffer, mode| {
                let key = validation_key.with_presentation_state(mode, content_type);
                let policy = if cache_eligible && validation_cache.lookup(key) {
                    *validation_cache_hits = validation_cache_hits.saturating_add(1);
                    KmsTestOnlyPolicy::Skip
                } else {
                    *validation_cache_misses = validation_cache_misses.saturating_add(1);
                    // Count each bypass once, even when both constraints apply.
                    if overlay_assignment {
                        *overlay_bypasses = overlay_bypasses.saturating_add(1);
                    } else if !cache_eligible {
                        *in_fence_bypasses = in_fence_bypasses.saturating_add(1);
                    } else if validation_cache.has_rejection_cooldowns() {
                        let rejection_key = crate::native_output::scanout::direct_validation::DirectRejectionKey {
                            validation: key,
                            buffer_id: candidate.buffer_identity.id(),
                            framebuffer_id: framebuffer.framebuffer.get(),
                            confirmed: confirmed_presentation_state,
                        };
                        if validation_cache.rejection_in_cooldown(rejection_key, std::time::Instant::now()) {
                            *rejection_cooldown_hits = rejection_cooldown_hits.saturating_add(1);
                            return None;
                        }
                    }
                    KmsTestOnlyPolicy::Required
                };
                qualified_validation_key = Some(key);
                Some(policy)
            },
        );
        if had_preparation {
            self.direct.preparation_predictor.observe_outcome(prediction_reused, std::time::Instant::now());
        }
        let (framebuffer, qualified_state, qualified_state_disposition, test_only) = match qualification {
            Ok((DirectPresentationQualification::DeferUntilPageflip, _)) => {
                return Ok(DirectScanoutAttempt::TimingDeferred);
            }
            Ok((DirectPresentationQualification::PresentationRejected, _)) => {
                // Every mode is cooling down; no kernel rejection occurred
                // during this admission. Keep it separate in diagnostics.
                return Ok(DirectScanoutAttempt::Fallback("direct_validation_cooldown"));
            }
            Ok((DirectPresentationQualification::AlreadyRepresented { state }, _)) => {
                presentation_mode = state.mode;
                if presentation_mode != requested_presentation_mode {
                    direct_scanout_debug(format_args!(
                        "kept direct assignment with weaker presentation mode={}",
                        presentation_mode.as_str()
                    ));
                }
                self.direct.counters.same_buffer_suppressed = self
                    .direct
                    .counters
                    .same_buffer_suppressed
                    .saturating_add(1);
                let Some(reservation) = reservations.select(
                    state,
                    confirmed_presentation_state,
                    server.has_active_commit_timing_ownership(),
                    pacing_mode,
                ) else {
                    return Ok(DirectScanoutAttempt::Fallback(
                        "direct_no_change_reservation_unavailable",
                    ));
                };
                if !settle_no_visual_change_transaction(
                    self,
                    server,
                    output_transactions,
                    state.output_generation,
                    reservation,
                    pacing_mode,
                    candidate_key,
                    0,
                    cursor,
                    cursor_epoch,
                    candidate.surface_id,
                    release,
                    state.mode,
                    state.content_type,
                )? {
                    return Ok(DirectScanoutAttempt::TimingDeferred);
                }
                return Ok(DirectScanoutAttempt::Unchanged);
            }
            Ok((DirectPresentationQualification::TransactionRequired {
                framebuffer,
                state,
                state_disposition,
            }, test_only)) => (framebuffer, state, state_disposition, test_only),
            Err(error) => {
                eprintln!("direct scanout: dma-buf import rejected: {error}");
                return Ok(DirectScanoutAttempt::Fallback("import_failed"));
            }
        };
        presentation_mode = qualified_state.mode;
        let Some(reservation) = reservations.select(
            qualified_state,
            confirmed_presentation_state,
            server.has_active_commit_timing_ownership(),
            pacing_mode,
        ) else {
            return Ok(DirectScanoutAttempt::Fallback(
                "direct_qualified_reservation_unavailable",
            ));
        };
        if overlay_client_probe_enabled() {
            self.probe_overlay_for_client_buffer(kms, &candidate, framebuffer.framebuffer);
        }
        let validation_key = qualified_validation_key
            .expect("qualified direct presentation mode retains its exact validation key");
        // Recorded once the transaction is qualified: deferred and fallen-back
        // attempts retry and would count twice. A weaker qualified mode means
        // exact KMS validation rejected what policy allowed.
        let (vrr_blocker, async_blocker) = super::presentation_decisions::qualified_blockers(
            requested_presentation_mode,
            presentation_mode,
            effective_presentation.vrr_blocker,
            effective_presentation.async_blocker,
        );
        self.presentation_decisions
            .record(super::presentation_decisions::PresentationDecision {
                path: super::presentation_decisions::PresentationDecisionPath::Direct,
                mode: presentation_mode,
                content_type,
                fullscreen: fullscreen_metrics.fullscreen_composition_active,
                vrr_blocker,
                async_blocker,
            });
        if presentation_mode != requested_presentation_mode {
            direct_scanout_debug(format_args!(
                "kept direct assignment with weaker presentation mode={}",
                presentation_mode.as_str()
            ));
        }
        // Cache misses carry Required into the worker's immutable job.
        // Only a successful exact cache hit can bypass TEST_ONLY.

        let frame_id = self.swapchain()?.next_frame_id();
        let presentation_samples = server
            .presentation_commit_key_for_surface_commit_with_generation(
                candidate.surface_id,
                candidate.surface_presentation_generation,
                candidate.commit_sequence,
            );
        let client_cursor_presentation_key = cursor_source_key.and_then(|cursor_source_key| {
            server.presentation_commit_key_for_surface_commit(
                cursor_source_key.surface_id,
                oblivion_one::compositor::SurfaceCommitSequence(cursor_source_key.commit_sequence),
            )
        });
        let protocol_batch_id = server
            .take_frame_batch_for_render_with_presentation_samples(frame_id, presentation_samples);
        let sampled_surface_ids = std::iter::once(candidate.surface_id)
            .chain(cursor_source_key.map(|source_key| source_key.surface_id));
        let surface_damage = server.capture_surface_damage_presentation_for_surface_ids_and_commit(
            sampled_surface_ids,
            cursor_source_key.map(|source_key| {
                (
                    source_key.surface_id,
                    oblivion_one::compositor::SurfaceCommitSequence(source_key.commit_sequence),
                )
            }),
        );
        if let Some(source_key) = cursor_source_key
            && surface_damage.contains_surface_id(source_key.surface_id)
        {
            server.note_client_cursor_surface_sample(true);
        }
        let timing_safe = match reservation {
            FramePresentationReservation::Fixed(target) => server
                .commit_timing_submission_is_safe_for_batch(
                    protocol_batch_id,
                    target.presentation_time,
                    target.clock_generation,
                ),
            // A variable service bound is not a promise about client commit
            // timing. Restore the batch if it acquired any such obligation.
            FramePresentationReservation::Variable(_) => {
                !server.frame_batch_has_commit_timing_claims(protocol_batch_id)
            }
            _ => false,
        };
        if !timing_safe {
            server.restore_frame_batch_after_render_failure(protocol_batch_id);
            drop(surface_damage);
            return Ok(DirectScanoutAttempt::TimingDeferred);
        }
        let transaction_created_at = match monotonic_now_ns() {
            Ok(now) => MonotonicTimestampNs::new(now),
            Err(error) => {
                server.restore_frame_batch_after_render_failure(protocol_batch_id);
                return Err(error);
            }
        };
        let presentation_timing = match reservation {
            FramePresentationReservation::Fixed(_) => {
                KmsPresentationTiming::Fixed(reservations.fixed.expect("selected fixed option").1)
            }
            FramePresentationReservation::Variable(_) => {
                KmsPresentationTiming::variable(transaction_created_at.get())
            }
            _ => unreachable!("direct options only select bound reservations"),
        };
        let transaction_id = match output_transactions.allocate_id() {
            Ok(transaction_id) => transaction_id,
            Err(error) => {
                server.restore_frame_batch_after_render_failure(protocol_batch_id);
                drop(surface_damage);
                return Err(io::Error::other(error));
            }
        };
        let transaction = match build_direct_output_transaction(
            self.direct.output_id,
            transaction_id,
            self.direct.output_epoch.get(),
            transaction_created_at,
            reservation,
            pacing_mode,
            frame_id,
            candidate_key,
            framebuffer.framebuffer.get(),
            cursor.map(|state| CursorPlaneAssignment::Atomic {
                desired_epoch: cursor_epoch,
                state: Some(state.clone()),
            }),
            protocol_batch_id,
            candidate.surface_id,
            release,
            presentation_mode,
            content_type,
        )
        .map(|transaction| {
            transaction.with_client_cursor_presentation_key(client_cursor_presentation_key)
        }) {
            Ok(transaction) => transaction,
            Err(error) => {
                server.restore_frame_batch_after_render_failure(protocol_batch_id);
                drop(surface_damage);
                return Err(io::Error::other(error));
            }
        };
        let cursor_presentation_batch_id = take_client_cursor_presentation_feedback_batch(
            server,
            client_cursor_presentation_key,
            crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware,
            cursor.is_some_and(|state| state.visible),
        );
        let transaction = match cursor_presentation_batch_id {
            Some(batch_id) => match transaction.with_presentation_feedback_batch(batch_id) {
                Ok(transaction) => transaction,
                Err(error) => {
                    server.restore_frame_batch_after_render_failure(protocol_batch_id);
                    server.restore_presentation_feedback_batch_after_failure(batch_id);
                    drop(surface_damage);
                    return Err(io::Error::other(error));
                }
            },
            None => transaction,
        };
        let (admission, obligations) = match insert_direct_transaction_and_reserve(
            output_transactions,
            transaction,
            candidate_key,
            |key| worker.try_reserve_direct_admission(key),
        ) {
            Ok(admitted) => admitted,
            Err(DirectTransactionInsertError::Insert(error)) => {
                server.restore_frame_batch_after_render_failure(protocol_batch_id);
                if let Some(batch_id) = cursor_presentation_batch_id {
                    server.restore_presentation_feedback_batch_after_failure(batch_id);
                }
                drop(surface_damage);
                return Err(io::Error::other(error));
            }
        };
        let admission = match admission {
            Ok(admission) => admission,
            Err(crate::native_output::kms_worker::KmsWorkerAdmissionError::DuplicateCandidate) => {
                self.note_direct_worker_admission_rejected(false);
                self.note_direct_same_buffer_resubmission();
                if test_only == KmsTestOnlyPolicy::Required
                    || qualified_state_disposition
                        == DirectPresentationStateDisposition::TransitionRequired
                {
                    let callback_owner_leaks = direct_terminal_callback_owner_leaks(
                        server,
                        transaction_id,
                        obligations,
                        DirectTerminalCallbackDisposition::Retryable,
                    );
                    settle_failed_output_transaction(
                        output_transactions,
                        transaction_id,
                        OutputTransactionFailureStage::KmsSubmit,
                        MonotonicTimestampNs::new(monotonic_now_ns()?),
                        |obligations| {
                            restore_presentation_feedback_obligation(server, obligations);
                            let batch_id = obligations.frame_batch_id().ok_or_else(|| {
                                io::Error::other("deferred direct transaction has no frame batch")
                            })?;
                            server.restore_frame_batch_after_render_failure(batch_id);
                            Ok(())
                        },
                    )
                    .map_err(|error| io::Error::other(error.to_string()))?;
                    self.note_direct_callback_owner_leaks(callback_owner_leaks);
                    return Ok(DirectScanoutAttempt::TimingDeferred);
                }
                let callback_owner_leaks = direct_terminal_callback_owner_leaks(
                    server,
                    transaction_id,
                    obligations,
                    DirectTerminalCallbackDisposition::NoVisualChange,
                );
                settle_no_visual_change_output_transaction(
                    output_transactions,
                    transaction_id,
                    MonotonicTimestampNs::new(monotonic_now_ns()?),
                    |obligations| {
                        restore_presentation_feedback_obligation(server, obligations);
                        let batch_id = obligations.frame_batch_id().ok_or_else(|| {
                            io::Error::other("duplicate direct transaction has no frame batch")
                        })?;
                        server.complete_no_visual_change_frame_batch(batch_id);
                        Ok(())
                    },
                )
                .map_err(|error| io::Error::other(error.to_string()))?;
                self.note_direct_callback_owner_leaks(callback_owner_leaks);
                return Ok(DirectScanoutAttempt::Unchanged);
            }
            Err(error) => {
                self.note_direct_worker_admission_rejected(matches!(
                    error,
                    crate::native_output::kms_worker::KmsWorkerAdmissionError::QueueFull
                ));
                let callback_owner_leaks = direct_terminal_callback_owner_leaks(
                    server,
                    transaction_id,
                    obligations,
                    DirectTerminalCallbackDisposition::Retryable,
                );
                settle_failed_output_transaction(
                    output_transactions,
                    transaction_id,
                    OutputTransactionFailureStage::KmsSubmit,
                    MonotonicTimestampNs::new(monotonic_now_ns()?),
                    |obligations| {
                        discard_presentation_feedback_obligation(server, obligations);
                        let batch_id = obligations.frame_batch_id().ok_or_else(|| {
                            io::Error::other("rejected direct transaction has no frame batch")
                        })?;
                        server.restore_frame_batch_after_render_failure(batch_id);
                        Ok(())
                    },
                )
                .map_err(|error| io::Error::other(error.to_string()))?;
                self.note_direct_callback_owner_leaks(callback_owner_leaks);
                return Ok(DirectScanoutAttempt::AdmissionRejected {
                    transaction_id,
                    reason: error,
                });
            }
        };
        let token = PageFlipToken::new(allocate_native_page_flip_token())
            .expect("allocated native pageflip token is nonzero");
        let framebuffer_id = framebuffer.framebuffer.get();
        let direct_lease = DirectPrimaryLease::new(
            candidate,
            candidate_key,
            validation_key,
            framebuffer,
            surface_damage,
            std::sync::Arc::clone(&self.direct.live_lease_count),
            server.kms_buffer_owners(),
            match sync_readiness {
                DirectSyncReadiness::Qualified { in_fence, .. } => in_fence,
                DirectSyncReadiness::Unsupported(_) => unreachable!("checked above"),
            },
        );
        debug_assert_eq!(direct_lease.key(), candidate_key);
        debug_assert_eq!(direct_lease.surface_id(), candidate_key.content.surface_id);
        debug_assert_eq!(direct_lease.framebuffer_id(), framebuffer_id);
        debug_assert_eq!(direct_lease.validation_key(), validation_key);
        self.swapchain_mut()?.advance_external_frame_id(frame_id)?;
        Ok(DirectScanoutAttempt::WorkerQueued {
            transaction_id,
            token: token.get(),
            framebuffer_id,
            cursor_revision,
            lease: Box::new(direct_lease),
            admission,
            test_only,
            presentation_timing,
        })
    }

    pub(crate) fn complete_direct_pageflip(
        &mut self,
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
        presented_at: MonotonicTimestampNs,
    ) -> io::Result<DirectPageflipCompletion> {
        let prepared = self.prepare_direct_pageflip(transaction_id, token, presented_at)?;
        Ok(self.commit_prepared_direct_pageflip(prepared))
    }

    pub(crate) fn prepare_direct_pageflip(
        &self,
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
        presented_at: MonotonicTimestampNs,
    ) -> io::Result<PreparedDirectPageflip> {
        self.direct
            .ownership
            .prepare_pageflip(transaction_id, token, presented_at)
            .map_err(|error| error.error)
    }

    pub(crate) fn commit_prepared_direct_pageflip(
        &mut self,
        prepared: PreparedDirectPageflip,
    ) -> DirectPageflipCompletion {
        let presented_at = prepared.presented_at;
        let (
            frame_id,
            presented_transaction_id,
            presented_token,
            surface_id,
            root_surface_id,
            presented_window_rect,
            framebuffer_id,
            candidate_key,
            protocol_batch_id,
            reservation,
            submit_started_at,
            submit_returned_at,
            surface_damage,
            replaced,
        ) = {
            let (replaced, surface_damage) =
                self.direct.ownership.commit_prepared_pageflip(prepared);
            let presented = self
                .direct
                .ownership
                .presented
                .as_ref()
                .expect("presented ownership was just installed");
            (
                presented.frame_id,
                presented.transaction_id,
                presented.token,
                presented.lease.surface_id(),
                presented.lease.root_surface_id(),
                presented.lease.presented_window_rect(),
                presented.lease.framebuffer_id(),
                presented.lease.key(),
                presented.protocol_batch_id,
                presented.reservation,
                presented.submit_started_at,
                presented.submit_returned_at,
                surface_damage,
                replaced,
            )
        };
        direct_scanout_debug("direct pageflip presented");
        DirectPageflipCompletion {
            frame_id,
            transaction_id: presented_transaction_id,
            token: presented_token,
            surface_id,
            root_surface_id,
            presented_window_rect,
            framebuffer_id,
            candidate_key,
            protocol_batch_id,
            reservation,
            presented_at,
            submit_started_at,
            submit_returned_at,
            surface_damage,
            replaced,
        }
    }

    pub(crate) fn direct_pageflip_info(
        &self,
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
    ) -> io::Result<DirectPageflipInfo> {
        self.direct
            .ownership
            .submitted_pageflip_info(transaction_id, token)
            .map_err(|error| error.error)
    }

    pub(crate) fn note_direct_entry(&mut self) {
        self.direct.counters.entries = self.direct.counters.entries.saturating_add(1);
    }

    pub(crate) fn note_direct_presentation(&mut self) {
        self.direct.counters.presentations = self.direct.counters.presentations.saturating_add(1);
    }

    pub(crate) fn note_direct_fallback_cycles(&mut self, cycles: u64) {
        self.direct.counters.fallback_cycles_current = cycles;
    }

    pub(crate) fn note_direct_composited_fallback(&mut self, cycles: u64) {
        self.direct.counters.fallback_cycles_current = 0;
        self.direct.counters.fallback_cycles_last = cycles;
        self.direct.counters.fallback_cycles_max =
            self.direct.counters.fallback_cycles_max.max(cycles);
        self.direct.counters.fallback_cycles = cycles;
        self.direct.counters.composited_fallbacks =
            self.direct.counters.composited_fallbacks.saturating_add(1);
    }

    pub(crate) fn note_direct_replacement(&mut self) {
        self.direct.counters.direct_replacements =
            self.direct.counters.direct_replacements.saturating_add(1);
    }

    pub(crate) fn mark_composited_submission(&mut self) {
        if self.direct.ownership.presented.is_some() {
            self.direct.inhibit_until_composited_present = true;
        }
    }

    pub(crate) fn complete_composited_transition(
        &mut self,
        expected: ExpectedPresentedDirectPrimary,
        worker_content_keys: (
            Option<DirectScanoutCandidateKey>,
            Option<DirectScanoutCandidateKey>,
            Option<DirectScanoutCandidateKey>,
        ),
    ) -> CompositedTransitionResult {
        let worker_owns_current = self.worker_owns_presented(worker_content_keys);
        let result = self
            .direct
            .complete_composited_transition(expected, worker_owns_current);
        if let CompositedTransitionResult::Completed { released: Some(_) } = &result {
            direct_scanout_debug("exited direct scanout to composition");
            self.invalidate_presented_damage_history();
        }
        result
    }

    pub(crate) fn validate_composited_transition(
        &mut self,
        expected: ExpectedPresentedDirectPrimary,
        worker_content_keys: (
            Option<DirectScanoutCandidateKey>,
            Option<DirectScanoutCandidateKey>,
            Option<DirectScanoutCandidateKey>,
        ),
    ) -> Result<(), DirectReleaseViolation> {
        self.direct.validate_composited_transition(
            expected,
            self.worker_owns_presented(worker_content_keys),
        )
    }

    fn worker_owns_presented(
        &self,
        worker_content_keys: (
            Option<DirectScanoutCandidateKey>,
            Option<DirectScanoutCandidateKey>,
            Option<DirectScanoutCandidateKey>,
        ),
    ) -> bool {
        self.direct
            .ownership
            .presented
            .as_ref()
            .is_some_and(|presented| {
                worker_content_keys.0 == Some(presented.lease.key())
                    || worker_content_keys.1 == Some(presented.lease.key())
                    || worker_content_keys.2 == Some(presented.lease.key())
            })
    }

    pub(crate) fn direct_scanout_pending(&self) -> bool {
        self.direct.page_flip_pending()
    }

    pub(crate) fn direct_scanout_pending_token(&self) -> Option<PageFlipToken> {
        self.direct.pending_token()
    }

    pub(crate) fn direct_scanout_info(&self) -> Option<(u64, u32, u32, u64)> {
        self.direct
            .ownership
            .submitted
            .as_ref()
            .map(|frame| {
                (
                    frame.lease.key().content.buffer_id.get(),
                    frame.lease.framebuffer_id(),
                    frame.lease.key().content.format,
                    frame.lease.key().content.modifier,
                )
            })
            .or_else(|| {
                self.direct.ownership.presented.as_ref().map(|frame| {
                    (
                        frame.lease.key().content.buffer_id.get(),
                        frame.lease.framebuffer_id(),
                        frame.lease.key().content.format,
                        frame.lease.key().content.modifier,
                    )
                })
            })
    }

    pub(crate) fn direct_scanout_submitted_info(&self) -> Option<(u32, u64, u32, u64)> {
        self.direct.ownership.submitted.as_ref().map(|frame| {
            (
                frame.lease.surface_id(),
                frame.lease.key().content.buffer_id.get(),
                frame.lease.framebuffer_id(),
                frame.lease.key().content.content_epoch.get(),
            )
        })
    }

    pub(crate) fn direct_scanout_counters(&self) -> DirectScanoutCounters {
        let mut counters = self.direct.counters;
        counters.cleanup_failures = self.direct.framebuffer_cache.cleanup_failures();
        counters.live_leases = self
            .direct
            .live_lease_count
            .load(std::sync::atomic::Ordering::Acquire);
        counters
    }

    pub(crate) fn direct_scanout_inhibited(&self) -> bool {
        self.direct.inhibit_until_composited_present || self.direct.composited_only
    }

    pub(crate) fn set_composited_only(&mut self, composited_only: bool) {
        self.direct.composited_only = composited_only;
    }

    pub(crate) fn composited_only(&self) -> bool {
        self.direct.composited_only
    }

    pub(crate) fn note_composited_render_ahead_suppressed(&mut self) {
        self.direct.counters.composited_render_ahead_suppressed = self
            .direct
            .counters
            .composited_render_ahead_suppressed
            .saturating_add(1);
    }

    pub(crate) fn note_direct_rejection(&mut self, _test_only: bool, combined_cursor: bool) {
        if combined_cursor {
            self.direct.counters.combined_cursor_rejections = self
                .direct
                .counters
                .combined_cursor_rejections
                .saturating_add(1);
        }
    }

    pub(crate) fn note_direct_test_only(&mut self, duration_ns: u64, rejected: bool) {
        self.direct.counters.record_test_only(duration_ns, rejected);
    }

    pub(crate) fn note_direct_real_submit_attempt(&mut self, rejected: bool) {
        self.direct.counters.record_real_submit_attempt(rejected);
    }

    pub(crate) fn note_direct_same_buffer_resubmission(&mut self) {
        self.direct.counters.same_buffer_resubmissions = self
            .direct
            .counters
            .same_buffer_resubmissions
            .saturating_add(1);
    }

    pub(crate) fn note_direct_worker_admission_rejected(&mut self, queue_overflow: bool) {
        self.direct.counters.worker_admission_rejected = self
            .direct
            .counters
            .worker_admission_rejected
            .saturating_add(1);
        if queue_overflow {
            self.direct.counters.worker_queue_overflow =
                self.direct.counters.worker_queue_overflow.saturating_add(1);
        }
    }

    pub(crate) fn note_direct_callback_owner_leaks(&mut self, leaks: DirectCallbackLeakMetrics) {
        self.direct.counters.callback_owner_leak_events = self
            .direct
            .counters
            .callback_owner_leak_events
            .saturating_add(leaks.leak_events);
        self.direct.counters.callback_owner_leaked_callbacks = self
            .direct
            .counters
            .callback_owner_leaked_callbacks
            .saturating_add(leaks.leaked_callbacks);
    }

    pub(crate) fn note_direct_fallback_redraw(&mut self) {
        self.direct.counters.fallback_redraws =
            self.direct.counters.fallback_redraws.saturating_add(1);
    }

    pub(crate) fn note_direct_worker_submission(
        &mut self,
        test_only_was_required: bool,
        submit_started_at: u64,
        submit_returned_at: u64,
    ) {
        let elapsed_ns = submit_returned_at.saturating_sub(submit_started_at);
        let _ = test_only_was_required;
        self.direct.counters.real_submit_timing.record(elapsed_ns);
    }

    pub(crate) fn note_direct_blocker(&mut self, reason: &str) {
        record_direct_blocker(&mut self.direct.counters, reason);
    }

    pub(crate) fn note_direct_duplicate_feedback(&mut self) {
        self.direct.counters.duplicate_feedback =
            self.direct.counters.duplicate_feedback.saturating_add(1);
    }

    pub(crate) fn note_dmabuf_feedback_unchanged_rebuild(&mut self) {
        self.direct.counters.dmabuf_feedback_unchanged_rebuilds = self
            .direct
            .counters
            .dmabuf_feedback_unchanged_rebuilds
            .saturating_add(1);
    }

    pub(crate) fn direct_scanout_presented_info(&self) -> Option<(u32, u64, u32, u64)> {
        self.direct.ownership.presented.as_ref().map(|frame| {
            (
                frame.lease.surface_id(),
                frame.lease.key().content.buffer_id.get(),
                frame.lease.framebuffer_id(),
                frame.lease.key().content.content_epoch.get(),
            )
        })
    }

    pub(crate) fn direct_scanout_suspend(&mut self) -> io::Result<()> {
        self.direct.suspend()?;
        self.invalidate_presented_damage_history();
        Ok(())
    }
}

fn record_direct_blocker(counters: &mut DirectScanoutCounters, reason: &str) {
    let (name, bit) = direct_blocker(reason);
    counters.blocker_set |= bit;
    if counters.first_blocker.is_none() {
        counters.first_blocker = Some(name);
    }
    counters.last_blocker = Some(name);
}

#[cfg(test)]
mod tests {
    use super::{
        DirectCandidatePresentationFlow, DirectPresentationQualification, DirectScanoutCounters,
        insert_direct_transaction_and_reserve, record_direct_blocker,
    };
    use crate::native_output::kms_worker::KmsWorkerAdmissionError;
    use crate::native_output::presentation::ledger::{
        OutputTransactionLedger, OutputTransactionState,
    };
    use crate::native_output::presentation::transaction::{
        ContentEpochId, DirectPresentationStateDisposition, DirectScanoutCandidateKey,
        OutputContentKey, OutputPresentationStateKey, OutputTransaction, OutputTransactionContent,
        OutputTransactionId,
    };
    use crate::native_output::scanout::OutputReleasePlan;
    use oblivion_one::compositor::{DrmContentType, OutputPresentationMode};
    use oblivion_one::core::OutputId;
    use oblivion_one::native::presentation_deadline::{
        MonotonicTimestampNs, PresentationTarget, PresentationTargetReason, PrimaryRefreshClaim,
    };
    use oblivion_one::native::scheduler::NativeOutputPacingMode;
    use std::{num::NonZeroU64, time::Duration};

    fn candidate_key() -> DirectScanoutCandidateKey {
        DirectScanoutCandidateKey {
            primary_geometry: None,
            output_id: OutputId::from_raw(1).expect("nonzero output id"),
            content: OutputContentKey::new(
                7,
                NonZeroU64::new(1).expect("buffer id"),
                ContentEpochId::new(NonZeroU64::new(1).expect("content epoch")),
                1920,
                1080,
                0x3432_5241,
                0,
                0,
                1_000,
                0,
            ),
            output_generation: 1,
            cursor_content_key: None,
            color_epoch: 0,
        }
    }

    fn target() -> PresentationTarget {
        let now = MonotonicTimestampNs::new(10);
        PresentationTarget {
            sequence: 1,
            presentation_time: now,
            submit_not_before: now,
            render_start_deadline: now,
            refresh_interval: Duration::from_millis(16),
            reason: PresentationTargetReason::ReactiveDouble,
            clock_generation: 1,
            estimated: false,
            predicted_unreachable: false,
            physical_claim: PrimaryRefreshClaim {
                sequence: 1,
                presentation_time: now,
                clock_generation: 1,
            },
            selection_evidence: Default::default(),
        }
    }

    fn direct_transaction(
        id: OutputTransactionId,
        key: DirectScanoutCandidateKey,
        framebuffer_id: u32,
        state: OutputPresentationStateKey,
    ) -> OutputTransaction {
        super::build_direct_output_transaction(
            key.output_id,
            id,
            state.output_generation,
            MonotonicTimestampNs::new(11),
            crate::native_output::presentation::transaction::FramePresentationReservation::Fixed(
                target(),
            ),
            NativeOutputPacingMode::ReactiveDouble,
            id.get(),
            key,
            framebuffer_id,
            None,
            oblivion_one::compositor::CompositorFrameBatchId::new(
                NonZeroU64::new(id.get()).expect("frame batch id"),
            ),
            key.content.surface_id,
            OutputReleasePlan::Pageflip,
            state.mode,
            state.content_type,
        )
        .map(|transaction| transaction.with_client_cursor_presentation_key(None))
        .expect("direct transaction")
    }

    fn same_candidate_flow(
        key: DirectScanoutCandidateKey,
        confirmed: OutputPresentationMode,
        requested: OutputPresentationMode,
    ) -> DirectCandidatePresentationFlow {
        DirectCandidatePresentationFlow::new(
            key,
            Some(key),
            None,
            OutputPresentationStateKey {
                mode: confirmed,
                content_type: DrmContentType::Graphics,
                output_generation: key.output_generation,
            },
            OutputPresentationStateKey {
                mode: requested,
                content_type: DrmContentType::Graphics,
                output_generation: key.output_generation,
            },
            None,
            false,
        )
    }

    #[test]
    fn direct_vrr_qualification_uses_physical_output_epoch_not_content_generation() {
        use oblivion_one::compositor::{
            AsyncEligibility, EffectivePresentation, SurfacePresentationMetadata, TearingPolicy,
            VrrEligibility, VrrPolicy,
        };
        let epoch = crate::native_output::OutputEpochId::new(7).unwrap();
        let confirmed = OutputPresentationStateKey {
            mode: OutputPresentationMode::AdaptiveSync,
            content_type: DrmContentType::Graphics,
            output_generation: 7,
        };
        let qualify = |capability_generation, confirmed_state, exact_kms_qualified| {
            let output_generation_qualified = super::direct_output_generation_qualified(
                epoch,
                capability_generation,
                confirmed_state,
            );
            EffectivePresentation::decide(
                TearingPolicy::configured(),
                VrrPolicy::Auto,
                SurfacePresentationMetadata::default(),
                AsyncEligibility::default(),
                VrrEligibility {
                    auto_candidate: true,
                    backend_capable: true,
                    connector_capable: true,
                    crtc_property_available: true,
                    output_generation_qualified,
                    exact_kms_qualified,
                    transition_supported: true,
                    cadence_unstable: false,
                },
            )
            .mode
        };
        assert_eq!(
            qualify(7, confirmed, true),
            OutputPresentationMode::AdaptiveSync
        );
        assert_eq!(qualify(6, confirmed, true), OutputPresentationMode::Vsync);
        assert_eq!(
            qualify(
                7,
                OutputPresentationStateKey {
                    output_generation: 6,
                    ..confirmed
                },
                true
            ),
            OutputPresentationMode::Vsync
        );
        assert_eq!(qualify(7, confirmed, false), OutputPresentationMode::Vsync);
    }

    #[test]
    fn worker_required_validation_cannot_settle_unproven_same_content_as_noop() {
        use super::KmsTestOnlyPolicy;
        let flow = same_candidate_flow(candidate_key(), OutputPresentationMode::Vsync, OutputPresentationMode::Vsync);
        let (qualification, policy) = flow.qualify_with_policy(
            || Ok::<_, ()>(73u32), |_, _| Some(KmsTestOnlyPolicy::Required),
        ).unwrap();
        assert_eq!(policy, KmsTestOnlyPolicy::Required);
        assert!(matches!(qualification, DirectPresentationQualification::TransactionRequired { framebuffer: 73, .. }));
        let (qualification, policy) = flow.qualify_with_policy(
            || Ok::<_, ()>(73u32), |_, _| Some(KmsTestOnlyPolicy::Skip),
        ).unwrap();
        assert_eq!(policy, KmsTestOnlyPolicy::Skip);
        assert!(matches!(qualification, DirectPresentationQualification::AlreadyRepresented { .. }));
    }

    #[test]
    fn worker_validation_selects_weaker_mode_after_exact_cooldown() {
        use super::KmsTestOnlyPolicy;
        let flow = same_candidate_flow(candidate_key(), OutputPresentationMode::AdaptiveSync, OutputPresentationMode::AdaptiveSync);
        let (qualification, policy) = flow.qualify_with_policy(
            || Ok::<_, ()>(73u32),
            |_, mode| (mode == OutputPresentationMode::Vsync).then_some(KmsTestOnlyPolicy::Required),
        ).unwrap();
        assert_eq!(policy, KmsTestOnlyPolicy::Required);
        assert!(matches!(qualification, DirectPresentationQualification::TransactionRequired {
            state: OutputPresentationStateKey { mode: OutputPresentationMode::Vsync, .. }, ..
        }));
    }

    #[test]
    fn presented_adaptive_direct_candidate_requalifies_falls_back_and_is_admitted_zero_copy() {
        let key = candidate_key();
        let flow = same_candidate_flow(
            key,
            OutputPresentationMode::AdaptiveSync,
            OutputPresentationMode::AdaptiveSync,
        );
        assert!(flow.same_visual_assignment());
        assert_eq!(
            flow.initial_state_disposition(),
            Some(DirectPresentationStateDisposition::AlreadyRepresented)
        );

        let framebuffer_id = 73;
        let mut imported_framebuffer = None;
        let mut tested_modes = Vec::new();
        let qualification = flow
            .qualify(
                || {
                    let reused_framebuffer = framebuffer_id;
                    imported_framebuffer = Some(reused_framebuffer);
                    Ok::<_, ()>(reused_framebuffer)
                },
                |reused_framebuffer, mode| {
                    assert_eq!(*reused_framebuffer, framebuffer_id);
                    tested_modes.push(mode);
                    mode == OutputPresentationMode::Vsync
                },
            )
            .expect("framebuffer cache reuse");
        let DirectPresentationQualification::TransactionRequired {
            framebuffer,
            state,
            state_disposition,
        } = qualification
        else {
            panic!("Vsync fallback must require a direct KMS transaction");
        };
        assert_eq!(imported_framebuffer, Some(framebuffer_id));
        assert_eq!(framebuffer, framebuffer_id);
        assert_eq!(
            tested_modes,
            [
                OutputPresentationMode::AdaptiveSync,
                OutputPresentationMode::Vsync
            ]
        );
        assert_eq!(state.mode, OutputPresentationMode::Vsync);
        assert_eq!(
            state_disposition,
            DirectPresentationStateDisposition::TransitionRequired
        );

        let transaction_id = OutputTransactionId::new(NonZeroU64::new(9).unwrap());
        let transaction = direct_transaction(transaction_id, key, framebuffer, state);
        let mut ledger = OutputTransactionLedger::new();
        let mut worker_admissions = 0;
        let (admission, _obligations) =
            insert_direct_transaction_and_reserve(&mut ledger, transaction, key, |admitted_key| {
                assert_eq!(admitted_key, key);
                worker_admissions += 1;
                Ok::<_, KmsWorkerAdmissionError>(())
            })
            .expect("worker admission");

        assert_eq!(
            admission.expect("worker accepted the Direct assignment"),
            ()
        );
        assert_eq!(worker_admissions, 1);
        let record = ledger
            .transaction(transaction_id)
            .expect("active Direct transaction");
        assert_eq!(record.state(), OutputTransactionState::Built);
        assert_eq!(
            record.descriptor().presentation_mode(),
            OutputPresentationMode::Vsync
        );
        assert!(matches!(
            record.descriptor().content(),
            OutputTransactionContent::Direct {
                key: transaction_key,
                ..
            } if transaction_key == key
        ));
    }

    #[test]
    fn same_direct_state_is_no_visual_only_after_exact_qualification() {
        let flow = same_candidate_flow(
            candidate_key(),
            OutputPresentationMode::AdaptiveSync,
            OutputPresentationMode::AdaptiveSync,
        );
        assert_eq!(
            flow.initial_state_disposition(),
            Some(DirectPresentationStateDisposition::AlreadyRepresented)
        );

        let mut tested_modes = Vec::new();
        let qualification = flow
            .qualify(
                || Ok::<_, ()>(73_u32),
                |framebuffer_id, mode| {
                    assert_eq!(*framebuffer_id, 73);
                    tested_modes.push(mode);
                    true
                },
            )
            .expect("framebuffer cache reuse");

        assert_eq!(tested_modes, [OutputPresentationMode::AdaptiveSync]);
        assert!(matches!(
            qualification,
            DirectPresentationQualification::AlreadyRepresented { state }
                if state.mode == OutputPresentationMode::AdaptiveSync
        ));
    }

    #[test]
    fn submitted_adaptive_state_matching_request_defers_before_direct_side_effects() {
        let key = candidate_key();
        let confirmed_state = OutputPresentationStateKey {
            mode: OutputPresentationMode::Vsync,
            content_type: DrmContentType::Graphics,
            output_generation: key.output_generation,
        };
        let submitted_state = OutputPresentationStateKey {
            mode: OutputPresentationMode::AdaptiveSync,
            content_type: DrmContentType::Graphics,
            output_generation: key.output_generation,
        };
        let flow = DirectCandidatePresentationFlow::new(
            key,
            Some(key),
            Some(key),
            confirmed_state,
            submitted_state,
            Some(submitted_state),
            true,
        );
        assert!(flow.same_visual_assignment());
        assert_eq!(
            flow.initial_state_disposition(),
            Some(DirectPresentationStateDisposition::DeferUntilPageflip)
        );

        let mut import_count = 0;
        let mut exact_qualification_count = 0;
        let mut validation_cache_lookup_count = 0;
        let mut test_only_count = 0;
        let qualification = flow
            .qualify(
                || {
                    import_count += 1;
                    Ok::<_, ()>(73_u32)
                },
                |_, _| {
                    exact_qualification_count += 1;
                    validation_cache_lookup_count += 1;
                    test_only_count += 1;
                    true
                },
            )
            .expect("defer does not import or qualify");

        let mut transaction_build_count = 0;
        let mut obligation_transfer_count = 0;
        let mut worker_admission_count = 0;
        match qualification {
            DirectPresentationQualification::DeferUntilPageflip => {}
            DirectPresentationQualification::TransactionRequired { .. } => {
                transaction_build_count += 1;
                obligation_transfer_count += 1;
                worker_admission_count += 1;
            }
            DirectPresentationQualification::AlreadyRepresented { .. } => {
                transaction_build_count += 1;
                obligation_transfer_count += 1;
            }
            DirectPresentationQualification::PresentationRejected => {}
        }

        assert_eq!(import_count, 0);
        assert_eq!(exact_qualification_count, 0);
        assert_eq!(validation_cache_lookup_count, 0);
        assert_eq!(test_only_count, 0);
        assert_eq!(transaction_build_count, 0);
        assert_eq!(obligation_transfer_count, 0);
        assert_eq!(worker_admission_count, 0);
    }

    #[test]
    fn matching_pageflip_recomputes_direct_transition_from_confirmed_state() {
        let key = candidate_key();
        let confirmed_state = OutputPresentationStateKey {
            mode: OutputPresentationMode::AdaptiveSync,
            content_type: DrmContentType::Graphics,
            output_generation: key.output_generation,
        };
        let requested_state = OutputPresentationStateKey {
            mode: OutputPresentationMode::Vsync,
            content_type: DrmContentType::Graphics,
            output_generation: key.output_generation,
        };
        let flow = DirectCandidatePresentationFlow::new(
            key,
            Some(key),
            None,
            confirmed_state,
            requested_state,
            None,
            false,
        );
        assert_eq!(
            flow.initial_state_disposition(),
            Some(DirectPresentationStateDisposition::TransitionRequired)
        );

        let mut qualified_modes = Vec::new();
        let qualification = flow
            .qualify(
                || Ok::<_, ()>(73_u32),
                |_, mode| {
                    qualified_modes.push(mode);
                    true
                },
            )
            .expect("confirmed assignment can be requalified");
        let DirectPresentationQualification::TransactionRequired {
            state,
            state_disposition,
            ..
        } = qualification
        else {
            panic!("Vsync after Adaptive Sync pageflip must require a transition");
        };

        assert_eq!(qualified_modes, [OutputPresentationMode::Vsync]);
        assert_eq!(state, requested_state);
        assert_eq!(
            state_disposition,
            DirectPresentationStateDisposition::TransitionRequired
        );
    }

    #[test]
    fn vsync_direct_candidate_qualifies_adaptive_state_only_transition() {
        let key = candidate_key();
        let flow = same_candidate_flow(
            key,
            OutputPresentationMode::Vsync,
            OutputPresentationMode::AdaptiveSync,
        );
        let mut reused = 0;
        let qualification = flow
            .qualify(
                || {
                    reused += 1;
                    Ok::<_, ()>(73_u32)
                },
                |framebuffer_id, mode| {
                    *framebuffer_id == 73 && mode == OutputPresentationMode::AdaptiveSync
                },
            )
            .expect("framebuffer cache reuse");
        let DirectPresentationQualification::TransactionRequired {
            framebuffer,
            state,
            state_disposition,
        } = qualification
        else {
            panic!("accepted Adaptive Sync must create a direct transaction");
        };
        assert_eq!(reused, 1);
        assert_eq!(framebuffer, 73);
        assert!(flow.same_visual_assignment());
        assert_eq!(state.mode, OutputPresentationMode::AdaptiveSync);
        assert_eq!(
            state_disposition,
            DirectPresentationStateDisposition::TransitionRequired
        );

        let transaction_id = OutputTransactionId::new(NonZeroU64::new(10).unwrap());
        let transaction = direct_transaction(transaction_id, key, framebuffer, state);
        let mut ledger = OutputTransactionLedger::new();
        let mut worker_admissions = 0;
        let (admission, _obligations) =
            insert_direct_transaction_and_reserve(&mut ledger, transaction, key, |admitted_key| {
                assert_eq!(admitted_key, key);
                worker_admissions += 1;
                Ok::<_, KmsWorkerAdmissionError>(())
            })
            .expect("worker admission");

        admission.expect("worker accepted the state-only Direct transition");
        assert_eq!(worker_admissions, 1);
        let record = ledger
            .transaction(transaction_id)
            .expect("active Direct state-transition transaction");
        assert_eq!(record.state(), OutputTransactionState::Built);
        assert_eq!(
            record.descriptor().presentation_mode(),
            OutputPresentationMode::AdaptiveSync
        );
        assert!(matches!(
            record.descriptor().content(),
            OutputTransactionContent::Direct {
                key: transaction_key,
                ..
            } if transaction_key == key
        ));
    }

    #[test]
    fn note_direct_blocker_preserves_first_blocker() {
        let mut counters = DirectScanoutCounters::default();

        record_direct_blocker(&mut counters, "import_failed");
        record_direct_blocker(&mut counters, "test_only_rejected");

        assert_eq!(counters.first_blocker, Some("import_failed"));
    }

    #[test]
    fn later_direct_blocker_updates_latest_without_replacing_first() {
        let mut counters = DirectScanoutCounters::default();

        record_direct_blocker(&mut counters, "import_failed");
        record_direct_blocker(&mut counters, "test_only_rejected");

        assert_eq!(counters.first_blocker, Some("import_failed"));
        assert_eq!(counters.last_blocker, Some("test_only_rejected"));
        assert_eq!(counters.blocker_set, (1 << 6) | (1 << 8));
    }
}

/// Granularity, in pixels, the promoted crop is aligned to. The overlay shows
/// the window's interior; the primary keeps drawing everything the crop gives
/// up, so shrinking it is free. `TYPHON_OVERLAY_ALIGN=1` disables alignment.
fn overlay_crop_alignment() -> u32 {
    static ALIGN: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ALIGN.get_or_init(|| {
        std::env::var("TYPHON_OVERLAY_ALIGN")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|value| *value >= 1)
            .unwrap_or(16)
    })
}

/// Aligns the buffer-space crop `(src_x, src_y, width, height)` inward to
/// multiples of `align` and returns it with its output-space origin:
/// `(x, y, src_x, src_y, width, height)`. `None` when nothing is left.
fn align_overlay_crop(
    align: u32,
    target_origin: (i32, i32),
    (src_x, src_y): (u32, u32),
    (width, height): (u32, u32),
) -> Option<(u32, u32, u32, u32, u32, u32)> {
    let align = align.max(1);
    let up = |value: u32| value.div_ceil(align).checked_mul(align);
    let down = |value: u32| value / align * align;
    let left = up(src_x)?;
    let top = up(src_y)?;
    let right = down(src_x.checked_add(width)?);
    let bottom = down(src_y.checked_add(height)?);
    if right <= left || bottom <= top {
        return None;
    }
    let x = u32::try_from(i64::from(target_origin.0) + i64::from(left)).ok()?;
    let y = u32::try_from(i64::from(target_origin.1) + i64::from(top)).ok()?;
    Some((x, y, left, top, right - left, bottom - top))
}

#[cfg(test)]
mod overlay_crop_alignment_tests {
    use super::align_overlay_crop;

    #[test]
    fn the_crop_shrinks_inward_to_the_alignment() {
        // 773x685 buffer at 1041,158, interior inset 12 px: src 12,12 size 749x661.
        let (x, y, sx, sy, w, h) =
            align_overlay_crop(16, (1041, 158), (12, 12), (749, 661)).unwrap();
        assert_eq!((sx, sy), (16, 16));
        assert_eq!((x, y), (1057, 174));
        assert_eq!((w % 16, h % 16), (0, 0));
        // Stays inside the original crop.
        assert!(sx >= 12 && sy >= 12 && sx + w <= 12 + 749 && sy + h <= 12 + 661);
    }

    #[test]
    fn an_alignment_of_one_changes_nothing() {
        assert_eq!(
            align_overlay_crop(1, (10, 20), (3, 5), (7, 9)),
            Some((13, 25, 3, 5, 7, 9))
        );
    }

    #[test]
    fn a_crop_smaller_than_the_alignment_is_dropped() {
        assert_eq!(align_overlay_crop(16, (0, 0), (1, 1), (20, 20)), None);
    }
}
