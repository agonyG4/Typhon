use std::{
    collections::HashSet,
    fs, io, iter,
    os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
    os::unix::fs::MetadataExt,
    time::Instant,
};

use oblivion_one::compositor::{
    CompositorFrameBatchId, DirectScanoutFeedbackCapabilities, DirectScanoutFormatCapability,
    DmabufKmsPreferredState, DrmContentType, FrameBatchDiscardReason, OwnCompositorServer,
    SurfaceDamagePresentation, SurfacePipelineEvent,
};
use oblivion_one::native::adaptive_buffering::{
    DeferredO1BindingOrigin, DeferredO1BindingTimingEvidence,
};
use oblivion_one::native::buffering::O1AdmissionObservation;
use oblivion_one::native::buffering::PresentationOpportunity;
use oblivion_one::native::kms::{AtomicDiscovery, DrmFormatModifierPair, FramebufferId};
use oblivion_one::native::presentation_deadline::{
    MonotonicTimestampNs, PresentationTarget, PrimaryRefreshClaim,
};
use oblivion_one::render_backend::{
    buffer::{DrmFormat, DrmModifier},
    egl_gles::EglGlesDmabufFormat,
};

use crate::egl_renderer::native_fence::NativeRenderFence;
use crate::egl_renderer::{
    EglSceneFrameCommit, FrameSkipReason, GlesSceneFrameStats, OutputDamage,
};
use crate::native_output::runtime::take_client_cursor_presentation_feedback_batch;
use crate::native_output::runtime::{
    DirectCallbackLeakMetrics, DirectTerminalCallbackDisposition, DmabufGpuReleaseSafety,
    FrozenNativeRenderFrame, ResolvedNativeFrameScene, direct_terminal_callback_owner_leaks,
    discard_presentation_feedback_obligation, restore_presentation_feedback_obligation,
    settle_failed_output_transaction, settle_no_visual_change_output_transaction,
};
use oblivion_one::window_lifecycle_animation::LifecycleRenderFallbacks;

use super::atomic_direct::{direct_candidate_key, direct_scanout_debug};
use super::atomic_render_domain::{
    AtomicRenderDomain, AtomicRenderDomainBootstrap, AtomicRenderDomainInfo,
};
pub(crate) use super::atomic_render_domain::{AtomicRenderedFrameParts, AtomicSlotRenderOutcome};
#[cfg(test)]
use super::render_worker::validate_render_control_batch;
use super::render_worker::{
    AtomicRenderCandidateIdentity, AtomicRenderCandidateJob, AtomicRenderControl,
    AtomicRenderTransportKind, AtomicRenderWorkerCapture, AtomicRenderWorkerEffectReload,
    AtomicRenderWorkerEvent, AtomicRenderWorkerFailureReason, AtomicRenderWorkerHandle,
    AtomicRenderWorkerIdentity, AtomicRenderWorkerInitialFrame, AtomicRenderWorkerJob,
    AtomicRenderWorkerPolicy, AtomicRenderWorkerReleaseFence, AtomicRenderWorkerStartup,
    RenderWorkerJobId, SequencedRenderControl, apply_render_control,
};
use super::*;
use crate::native_output::output::OutputColorDepth;
use crate::native_output::presentation::async_validation::CompositedPresentationValidationKey;
use crate::native_output::presentation::kms_timing::{KmsPresentationTiming, KmsSubmitWindow};
use crate::native_output::presentation::transaction::{
    FramePresentationReservation, O1PrepareIntent, OutputPresentationStateKey,
    VariablePresentationReservation, kms_presentation_state_is_represented,
};
use oblivion_one::native::presentation_deadline::PresentationDeadlinePlanner;
use oblivion_one::native::presentation_timing::PresentationTiming;
use oblivion_one::native::vrr_window::{VrrWindowPlanInput, VrrWindowPlanner};

fn elapsed_nanos(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoalescibleRenderControl {
    CursorImage,
    MaterialGeneration,
    PresentedDamageInvalidation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingRenderControlFailure {
    Overflow,
    EpochExhausted,
    SequenceCorrupt,
}

impl PendingRenderControlFailure {
    const fn worker_reason(self) -> AtomicRenderWorkerFailureReason {
        match self {
            Self::Overflow => AtomicRenderWorkerFailureReason::PendingControlOverflow,
            Self::EpochExhausted => AtomicRenderWorkerFailureReason::ControlEpochExhausted,
            Self::SequenceCorrupt => AtomicRenderWorkerFailureReason::PendingControlSequenceCorrupt,
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::Overflow => {
                "bounded renderer-control lane is full; refusing to drop renderer state"
            }
            Self::EpochExhausted => "renderer control epoch exhausted",
            Self::SequenceCorrupt => "renderer-control pending suffix is not contiguous",
        }
    }
}

#[derive(Default)]
struct PendingRenderControlKindCounts {
    commit_presented: usize,
    discard_rendered: usize,
    damage_invalidation: usize,
    material_generation: usize,
    effect_registry_generation: usize,
    cursor_image: usize,
    pool_rebind: usize,
    finish_render_work: usize,
    other: usize,
}

impl PendingRenderControlKindCounts {
    fn record(&mut self, control: &AtomicRenderControl) {
        match control {
            AtomicRenderControl::CommitPresented { .. } => self.commit_presented += 1,
            AtomicRenderControl::DiscardRendered { .. } => self.discard_rendered += 1,
            AtomicRenderControl::InvalidatePresentedDamageHistory => {
                self.damage_invalidation += 1;
            }
            AtomicRenderControl::PublishMaterialEffectGeneration(_) => {
                self.material_generation += 1;
            }
            AtomicRenderControl::PublishEffectRegistryGeneration(_) => {
                self.effect_registry_generation += 1;
            }
            AtomicRenderControl::SetCursorImage(_) => self.cursor_image += 1,
            AtomicRenderControl::RebindPoolGeneration(_) => self.pool_rebind += 1,
            AtomicRenderControl::FinishRenderWork => self.finish_render_work += 1,
            AtomicRenderControl::FrameSwapFailed => self.other += 1,
        }
    }
}

fn render_control_kind(control: &AtomicRenderControl) -> &'static str {
    match control {
        AtomicRenderControl::CommitPresented { .. } => "commit_presented",
        AtomicRenderControl::DiscardRendered { .. } => "discard_rendered",
        AtomicRenderControl::InvalidatePresentedDamageHistory => "damage_invalidation",
        AtomicRenderControl::FrameSwapFailed => "other",
        AtomicRenderControl::PublishMaterialEffectGeneration(_) => "material_generation",
        AtomicRenderControl::PublishEffectRegistryGeneration(_) => "effect_registry_generation",
        AtomicRenderControl::SetCursorImage(_) => "cursor_image",
        AtomicRenderControl::RebindPoolGeneration(_) => "pool_rebind",
        AtomicRenderControl::FinishRenderWork => "finish_render_work",
    }
}

fn coalescible_render_control(control: &AtomicRenderControl) -> Option<CoalescibleRenderControl> {
    match control {
        AtomicRenderControl::SetCursorImage(_) => Some(CoalescibleRenderControl::CursorImage),
        AtomicRenderControl::PublishMaterialEffectGeneration(_) => {
            Some(CoalescibleRenderControl::MaterialGeneration)
        }
        AtomicRenderControl::InvalidatePresentedDamageHistory => {
            Some(CoalescibleRenderControl::PresentedDamageInvalidation)
        }
        _ => None,
    }
}

/// Mutates only the reactor-owned, worker-unobserved suffix. Any control not
/// listed above is an ordered revision barrier.
fn enqueue_pending_render_control(
    pending_render_controls: &mut Vec<SequencedRenderControl>,
    render_control_epoch: &mut u64,
    coalesced_revision_count: &mut u64,
    peak_pending_depth: &mut usize,
    control: AtomicRenderControl,
) -> Result<(), PendingRenderControlFailure> {
    let observed_base_epoch = if let Some(first) = pending_render_controls.first() {
        let base_epoch = first
            .epoch
            .checked_sub(1)
            .ok_or(PendingRenderControlFailure::SequenceCorrupt)?;
        let last_epoch = base_epoch
            .checked_add(pending_render_controls.len() as u64)
            .ok_or(PendingRenderControlFailure::SequenceCorrupt)?;
        if last_epoch != *render_control_epoch
            || pending_render_controls
                .iter()
                .enumerate()
                .any(|(index, pending)| pending.epoch != base_epoch + index as u64 + 1)
        {
            return Err(PendingRenderControlFailure::SequenceCorrupt);
        }
        base_epoch
    } else {
        *render_control_epoch
    };

    let incoming_class = coalescible_render_control(&control);
    let latest_segment_start = pending_render_controls
        .iter()
        .rposition(|pending| coalescible_render_control(&pending.control).is_none())
        .map_or(0, |barrier_index| barrier_index + 1);
    let replacement_index = incoming_class.and_then(|incoming_class| {
        (latest_segment_start..pending_render_controls.len())
            .rev()
            .find(|&index| {
                coalescible_render_control(&pending_render_controls[index].control)
                    == Some(incoming_class)
            })
    });
    let replacement = replacement_index.is_some();
    let new_pending_len = if replacement {
        pending_render_controls.len()
    } else {
        pending_render_controls
            .len()
            .checked_add(1)
            .ok_or(PendingRenderControlFailure::Overflow)?
    };
    if new_pending_len > MAX_PENDING_RENDER_CONTROLS {
        return Err(PendingRenderControlFailure::Overflow);
    }
    let new_high_water_epoch = observed_base_epoch
        .checked_add(new_pending_len as u64)
        .ok_or(PendingRenderControlFailure::EpochExhausted)?;
    if new_high_water_epoch < *render_control_epoch {
        return Err(PendingRenderControlFailure::SequenceCorrupt);
    }

    if let Some(replacement_index) = replacement_index {
        pending_render_controls.remove(replacement_index);
        *coalesced_revision_count = coalesced_revision_count.saturating_add(1);
    }
    pending_render_controls.push(SequencedRenderControl { epoch: 0, control });
    let mut next_epoch = observed_base_epoch;
    for pending in pending_render_controls.iter_mut() {
        next_epoch = next_epoch
            .checked_add(1)
            .expect("pending epochs were prevalidated before mutation");
        pending.epoch = next_epoch;
    }
    *render_control_epoch = (*render_control_epoch).max(new_high_water_epoch);
    *peak_pending_depth = (*peak_pending_depth).max(pending_render_controls.len());
    Ok(())
}

fn log_pending_render_control_failure(
    failure: PendingRenderControlFailure,
    pending_render_controls: &[SequencedRenderControl],
    render_control_epoch: u64,
    incoming_control_kind: &'static str,
    coalesced_revision_count: u64,
    peak_pending_depth: usize,
) {
    let mut counts = PendingRenderControlKindCounts::default();
    for pending in pending_render_controls {
        counts.record(&pending.control);
    }
    let oldest_pending_epoch = pending_render_controls
        .first()
        .map_or(0, |control| control.epoch);
    let newest_pending_epoch = pending_render_controls
        .last()
        .map_or(0, |control| control.epoch);
    eprintln!(
        "native render worker: renderer-control lane failure: failure_reason={} pending_control_count={} capacity={} render_control_epoch={} oldest_pending_epoch={} newest_pending_epoch={} incoming_control_kind={} commit_presented={} discard_rendered={} damage_invalidation={} material_generation={} effect_registry_generation={} cursor_image={} pool_rebind={} finish_render_work={} other={} coalesced_revisions={} peak_pending_depth={}",
        failure.worker_reason().as_str(),
        pending_render_controls.len(),
        MAX_PENDING_RENDER_CONTROLS,
        render_control_epoch,
        oldest_pending_epoch,
        newest_pending_epoch,
        incoming_control_kind,
        counts.commit_presented,
        counts.discard_rendered,
        counts.damage_invalidation,
        counts.material_generation,
        counts.effect_registry_generation,
        counts.cursor_image,
        counts.pool_rebind,
        counts.finish_render_work,
        counts.other,
        coalesced_revision_count,
        peak_pending_depth,
    );
}

fn queue_render_control_parts(
    render_transport: &mut AtomicRenderTransport,
    pending_render_controls: &mut Vec<SequencedRenderControl>,
    render_control_epoch: &mut u64,
    render_control_overflowed: &mut bool,
    coalesced_revision_count: &mut u64,
    peak_pending_depth: &mut usize,
    control: AtomicRenderControl,
) -> io::Result<()> {
    match render_transport {
        AtomicRenderTransport::Synchronous(domain) => apply_render_control(domain, control),
        AtomicRenderTransport::Worker(worker) => {
            if pending_render_controls.capacity() == 0 {
                *pending_render_controls = worker.take_control_storage();
            }
            let incoming_control_kind = render_control_kind(&control);
            match enqueue_pending_render_control(
                pending_render_controls,
                render_control_epoch,
                coalesced_revision_count,
                peak_pending_depth,
                control,
            ) {
                Ok(()) => Ok(()),
                Err(failure) => {
                    *render_control_overflowed = true;
                    log_pending_render_control_failure(
                        failure,
                        pending_render_controls,
                        *render_control_epoch,
                        incoming_control_kind,
                        *coalesced_revision_count,
                        *peak_pending_depth,
                    );
                    worker.fail_control_lane(failure.worker_reason());
                    Err(io::Error::other(failure.message()))
                }
            }
        }
    }
}

fn take_pending_render_controls_for_job(
    pending_render_controls: &mut Vec<SequencedRenderControl>,
    render_control_epoch: u64,
    render_control_overflowed: bool,
) -> io::Result<(Vec<SequencedRenderControl>, u64)> {
    if render_control_overflowed {
        return Err(io::Error::other(
            "renderer-control lane failed before worker admission",
        ));
    }
    // Moving this suffix into a worker command is the observation boundary;
    // later updates start a fresh segment at `render_control_epoch`.
    Ok((
        std::mem::take(pending_render_controls),
        render_control_epoch,
    ))
}

fn teardown_render_before_physical(
    destroy_render_domain: impl FnOnce(),
    release_physical_pool: impl FnOnce(),
) {
    destroy_render_domain();
    release_physical_pool();
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct AtomicRenderPhaseDurations {
    pub(crate) egl_context_activation_ns: u64,
    pub(crate) render_target_preparation_ns: u64,
    pub(crate) render_snapshot_freeze_ns: u64,
    pub(crate) scene_drawing_ns: u64,
    pub(crate) native_render_fence_export_ns: u64,
}

/// Lower-bound violations needed inside `VARIABLE_VIOLATION_WINDOW_NS` before
/// VRR is rejected for an output generation. A driver that ignores the VRR
/// lower bound violates it on every flip; NVIDIA timestamp noise produces an
/// isolated sample now and then (one 1.04 ms outlier in ~10k flips), which
/// must not disable VRR for the rest of the session.
const VARIABLE_VIOLATION_STRIKES: usize = 3;
const VARIABLE_VIOLATION_WINDOW_NS: u64 = 5_000_000_000;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct VariablePageflipQualification {
    rejected_output_generation: Option<u64>,
    strike_generation: u64,
    recent_violations_ns: [Option<u64>; VARIABLE_VIOLATION_STRIKES],
}

impl VariablePageflipQualification {
    /// Records one lower-bound violation and returns whether it rejected VRR
    /// for `output_generation`.
    fn note_violation(&mut self, output_generation: u64, observed_at_ns: u64) -> bool {
        if self.strike_generation != output_generation {
            self.strike_generation = output_generation;
            self.recent_violations_ns = [None; VARIABLE_VIOLATION_STRIKES];
        }
        self.recent_violations_ns.rotate_left(1);
        self.recent_violations_ns[VARIABLE_VIOLATION_STRIKES - 1] = Some(observed_at_ns);
        let rejected = self.recent_violations_ns[0].is_some_and(|oldest| {
            observed_at_ns.saturating_sub(oldest) <= VARIABLE_VIOLATION_WINDOW_NS
        });
        if rejected {
            self.reject_generation(output_generation);
        }
        rejected
    }

    fn reject_generation(&mut self, output_generation: u64) {
        self.rejected_output_generation = Some(output_generation);
    }

    fn rejects_mode(self, mode: OutputPresentationMode, output_generation: u64) -> bool {
        mode.uses_vrr() && self.rejected_output_generation == Some(output_generation)
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod variable_pageflip_qualification_tests {
    use super::*;

    #[test]
    fn early_variable_pageflip_rejects_vrr_for_its_output_generation() {
        let mut qualification = VariablePageflipQualification::default();
        qualification.reject_generation(7);

        assert!(qualification.rejects_mode(OutputPresentationMode::AdaptiveSync, 7));
        assert!(qualification.rejects_mode(OutputPresentationMode::AdaptiveAsync, 7));
        assert!(!qualification.rejects_mode(OutputPresentationMode::AdaptiveSync, 8));
        assert!(!qualification.rejects_mode(OutputPresentationMode::Vsync, 7));

        qualification.clear();
        assert!(!qualification.rejects_mode(OutputPresentationMode::AdaptiveSync, 7));
    }

    #[test]
    fn isolated_violations_keep_vrr_but_a_burst_rejects_it() {
        let second = 1_000_000_000;
        let mut qualification = VariablePageflipQualification::default();
        assert!(!qualification.note_violation(7, 10 * second));
        assert!(!qualification.note_violation(7, 20 * second));
        assert!(!qualification.note_violation(7, 30 * second));
        assert!(!qualification.rejects_mode(OutputPresentationMode::AdaptiveSync, 7));

        // A new generation starts with no strikes.
        assert!(!qualification.note_violation(8, 30 * second + 1));
        assert!(!qualification.note_violation(8, 31 * second));
        assert!(!qualification.rejects_mode(OutputPresentationMode::AdaptiveSync, 8));

        assert!(qualification.note_violation(8, 32 * second));
        assert!(qualification.rejects_mode(OutputPresentationMode::AdaptiveSync, 8));
    }
}

#[cfg(test)]
mod confirmed_pageflip_tests;
mod direct;
mod worker;

#[path = "atomic_egl_gbm_transactions.rs"]
mod atomic_egl_gbm_transactions;
pub(crate) use atomic_egl_gbm_transactions::{
    AtomicReadySubmissionOutcome, VariableRetryRejection,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReusableAtomicCompositorFramebuffer {
    pub(crate) framebuffer: FramebufferId,
    pub(crate) slot: OutputSlotId,
    pub(crate) pool_generation: u64,
    pub(crate) swapchain_pool_generation: u64,
    pub(crate) framebuffer_sidecar: Option<FramebufferId>,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReusableStorageUnavailableReason {
    PhysicalPoolUnavailable,
    SwapchainUnavailable,
    GenericStorageUnavailable,
}

impl ReusableStorageUnavailableReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::PhysicalPoolUnavailable => "physical_pool_unavailable",
            Self::SwapchainUnavailable => "swapchain_unavailable",
            Self::GenericStorageUnavailable => "generic_storage_unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReusableAtomicCompositorFramebufferLookup {
    Proven(ReusableAtomicCompositorFramebuffer),
    Unavailable(ReusableStorageUnavailableReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReusableStorageAvailability {
    Available,
    Unavailable(ReusableStorageUnavailableReason),
}

fn reusable_storage_availability(
    physical_pool_available: bool,
    swapchain_available: bool,
) -> io::Result<ReusableStorageAvailability> {
    match (physical_pool_available, swapchain_available) {
        (true, true) => Ok(ReusableStorageAvailability::Available),
        (false, false) => Ok(ReusableStorageAvailability::Unavailable(
            ReusableStorageUnavailableReason::PhysicalPoolUnavailable,
        )),
        (true, false) => Ok(ReusableStorageAvailability::Unavailable(
            ReusableStorageUnavailableReason::SwapchainUnavailable,
        )),
        (false, true) => Err(io::Error::other(
            "active Atomic swapchain has no physical output pool",
        )),
    }
}

fn prove_reusable_compositor_framebuffer(
    physical_slot_identities: &[(OutputSlotId, u64)],
    render_slot_identities: &[(OutputSlotId, u64)],
    pool_generation: u64,
    swapchain_pool_generation: u64,
    current_slot: OutputSlotId,
    current_slot_is_owned: bool,
    framebuffer: FramebufferId,
    framebuffer_sidecar: Option<FramebufferId>,
    width: u32,
    height: u32,
) -> io::Result<ReusableAtomicCompositorFramebuffer> {
    if swapchain_pool_generation != pool_generation {
        return Err(io::Error::other(
            "active Atomic swapchain and physical pool generations differ",
        ));
    }
    if !current_slot_is_owned {
        return Err(io::Error::other(
            "active Atomic swapchain current slot is outside its slot set",
        ));
    }
    validate_split_slot_pairing(
        physical_slot_identities,
        render_slot_identities,
        pool_generation,
    )?;
    if !physical_slot_identities.contains(&(current_slot, pool_generation)) {
        return Err(io::Error::other(
            "current compositor slot is not present in the active physical pool",
        ));
    }
    if framebuffer_sidecar.is_some_and(|sidecar| sidecar != framebuffer) {
        return Err(io::Error::other(
            "current compositor framebuffer disagrees with the swapchain sidecar",
        ));
    }
    Ok(ReusableAtomicCompositorFramebuffer {
        framebuffer,
        slot: current_slot,
        pool_generation,
        swapchain_pool_generation,
        framebuffer_sidecar,
        width,
        height,
    })
}

/// Fixed-size post-render GPU tail journal. The absolute completion estimate
/// is advisory, never proof of fence signal or authority to release a buffer.
#[derive(Debug, Default)]
struct FenceTailHistory {
    samples: [u64; 16],
    count: usize,
    next: usize,
    risk_ns: u64,
    last_signal_ns: u64,
}

impl FenceTailHistory {
    fn record(&mut self, rendered_ns: u64, signal_ns: u64, observed_ns: u64,
        quality: oblivion_one::native::adaptive_buffering::FenceTimestampQuality) {
        use oblivion_one::native::adaptive_buffering::FenceTimestampQuality;
        if quality != FenceTimestampQuality::ExactSyncFile || signal_ns == 0
            || signal_ns > observed_ns || rendered_ns > observed_ns
            || signal_ns <= self.last_signal_ns
        { return; }
        if self.last_signal_ns != 0 && signal_ns - self.last_signal_ns > 1_000_000_000 {
            *self = Self::default();
        }
        let residual = signal_ns.saturating_sub(rendered_ns);
        self.samples[self.next] = residual;
        self.next = (self.next + 1) % self.samples.len();
        self.count = (self.count + 1).min(self.samples.len());
        self.last_signal_ns = signal_ns;
        let mut ranked = self.samples;
        ranked[..self.count].sort_unstable();
        let p90 = ranked[(self.count * 9).div_ceil(10) - 1];
        self.risk_ns = p90.max(residual).saturating_add(50_000);
    }

    fn predict(&self, rendered_ns: u64, now_ns: u64) -> Option<u64> {
        if self.count < 4 || rendered_ns > now_ns || now_ns < self.last_signal_ns
            || now_ns - self.last_signal_ns > 1_000_000_000
        { return None; }
        Some(rendered_ns.saturating_add(self.risk_ns))
    }
}

pub(crate) struct AtomicEglGbmScanout {
    _physical_device: Option<gbm::Device<std::os::fd::OwnedFd>>,
    physical_pool: Option<AtomicPhysicalOutputPool>,
    render_transport: AtomicRenderTransport,
    pending_render_controls: Vec<SequencedRenderControl>,
    render_control_epoch: u64,
    render_control_overflowed: bool,
    coalesced_render_control_revisions: u64,
    peak_pending_render_control_depth: usize,
    render_slot_identities: Vec<(OutputSlotId, u64)>,
    lifecycle_animation_available: bool,
    squash_animation_available: bool,
    swapchain: Option<AtomicOutputSwapchain>,
    direct: DirectScanoutControl,
    cursor_gpu_pool: Option<crate::native_output::output::cursor_gpu_pool::CursorGpuPool>,
    width: u32,
    height: u32,
    renderable_dmabuf_formats: Vec<EglGlesDmabufFormat>,
    dmabuf_feedback: EglGlesDmabufFeedback,
    dmabuf_main_device: Option<u64>,
    dmabuf_main_device_path: Option<String>,
    dmabuf_egl_vendor: String,
    dmabuf_scanout_capabilities: DirectScanoutFeedbackCapabilities,
    dmabuf_kms_preferred_state: DmabufKmsPreferredState,
    pub(crate) format_modifier: DrmFormatModifierPair,
    /// Whether this plane, renderer and allocator can drive a 10-bit swapchain.
    ten_bit_output_capable: bool,
    drm_cleanup_armed: bool,
    deadline_hints_enabled: bool,
    fence_tail: FenceTailHistory,
    last_ready_deadline_hint: Option<(super::output_swapchain::OutputFrameKey, u64)>,
    counters: ExplicitOutputCounters,
    async_page_flip_capable: bool,
    async_format_capable: bool,
    vrr_connector_capable: bool,
    vrr_crtc_property_available: bool,
    /// Desktop cadence gate from the VRR cadence recorder; see
    /// `DesktopCadenceGate`. Starts closed: desktop VRR waits for evidence.
    vrr_cadence_unstable: bool,
    connector_content_types: HashSet<DrmContentType>,
    async_crtc_id: u32,
    async_primary_plane_id: u32,
    async_output_generation: u64,
    presentation_validation_accepted: HashSet<CompositedPresentationValidationKey>,
    presentation_validation_rejected: HashSet<CompositedPresentationValidationKey>,
    variable_pageflip_qualification: VariablePageflipQualification,
    presentation_decisions: presentation_decisions::PresentationDecisionRecorder,
    /// DMA-BUF screencopy targets waiting for the next composited frame.
    staged_screencopy_targets: Vec<crate::native_output::gpu_screencopy::GpuScreencopyTarget>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AtomicAsyncPolicyInputs {
    pub(crate) cursor_transition_pending: bool,
    pub(crate) kms_lane_free: bool,
    pub(crate) confirmed_presentation_state: OutputPresentationStateKey,
    pub(crate) pending_presentation_state: Option<OutputPresentationStateKey>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PreparedCompositedPresentationState {
    /// A dominant fullscreen tree was active when the mode was decided.
    fullscreen: bool,
    pub(crate) mode: OutputPresentationMode,
    pub(crate) content_type: DrmContentType,
    pub(crate) validation_key: Option<CompositedPresentationValidationKey>,
    pub(crate) validation_accepted: bool,
    pub(crate) confirmed_state_matches: bool,
    pub(crate) presentation_state_transition_required: bool,
    vrr_blocker: Option<VrrBlocker>,
    async_blocker: Option<AsyncBlocker>,
    combination_blocker: Option<&'static str>,
    acquire_strategy: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreparedCompositedReservation {
    Fixed {
        target: PresentationTarget,
        submit_window: KmsSubmitWindow,
    },
    Variable {
        reservation: VariablePresentationReservation,
    },
    DeferredVrr {
        intent: oblivion_one::native::vrr_window::VrrOverlapIntent,
    },
}

impl PreparedCompositedReservation {
    pub(crate) const fn frame_reservation(self) -> FramePresentationReservation {
        match self {
            Self::Fixed { target, .. } => FramePresentationReservation::Fixed(target),
            Self::Variable { reservation } => FramePresentationReservation::Variable(reservation),
            Self::DeferredVrr { intent } => FramePresentationReservation::DeferredVrr(intent),
        }
    }

    pub(crate) const fn presentation_timing(
        self,
        rendered_at: MonotonicTimestampNs,
    ) -> KmsPresentationTiming {
        match self {
            Self::Fixed { submit_window, .. } => KmsPresentationTiming::Fixed(submit_window),
            Self::Variable { .. } | Self::DeferredVrr { .. } => {
                KmsPresentationTiming::variable(rendered_at.get())
            }
        }
    }

    pub(crate) const fn fixed_target(self) -> Option<PresentationTarget> {
        match self {
            Self::Fixed { target, .. } => Some(target),
            Self::Variable { .. } | Self::DeferredVrr { .. } => None,
        }
    }

    pub(crate) const fn fixed_submit_window(self) -> Option<KmsSubmitWindow> {
        match self {
            Self::Fixed { submit_window, .. } => Some(submit_window),
            Self::Variable { .. } | Self::DeferredVrr { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VariableCompositedAdmission {
    pub(crate) reactive_double: bool,
    pub(crate) desired_credit_one: bool,
    pub(crate) render_ahead: bool,
    pub(crate) fixed_target_owned: bool,
    pub(crate) commit_timing_applies: bool,
    pub(crate) deferred_o1: bool,
}

/// Why an AdaptiveSync composited frame took a Fixed reservation instead of
/// a VRR window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VariableReservationFallback {
    /// The output is not in steady AdaptiveSync; not a VRR fallback.
    NotAdaptiveSync,
    ValidationPending,
    ConfirmedStateMismatch,
    StateTransitionRequired,
    NotReactiveDouble,
    CreditAboveOne,
    RenderAhead,
    FixedTargetOwned,
    CommitTiming,
    DeferredO1,
    NoPhysicalAnchor,
    OpportunityExhausted,
    WindowUnplannable,
}

impl VariableReservationFallback {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::NotAdaptiveSync => "not_adaptive_sync",
            Self::ValidationPending => "validation_pending",
            Self::ConfirmedStateMismatch => "confirmed_state_mismatch",
            Self::StateTransitionRequired => "state_transition_required",
            Self::NotReactiveDouble => "not_reactive_double",
            Self::CreditAboveOne => "credit_above_one",
            Self::RenderAhead => "render_ahead",
            Self::FixedTargetOwned => "fixed_target_owned",
            Self::CommitTiming => "commit_timing",
            Self::DeferredO1 => "deferred_o1",
            Self::NoPhysicalAnchor => "no_physical_anchor",
            Self::OpportunityExhausted => "opportunity_exhausted",
            Self::WindowUnplannable => "window_unplannable",
        }
    }
}

pub(crate) fn plan_composited_variable_reservation(
    state: PreparedCompositedPresentationState,
    admission: VariableCompositedAdmission,
    deadline: &PresentationDeadlinePlanner,
    anchor: Option<MonotonicTimestampNs>,
    now: MonotonicTimestampNs,
    shortest_interval: Duration,
    longest_interval: Option<Duration>,
) -> Result<VariablePresentationReservation, VariableReservationFallback> {
    use VariableReservationFallback as Fallback;
    let blocker = if state.mode != OutputPresentationMode::AdaptiveSync {
        Some(Fallback::NotAdaptiveSync)
    } else if state.validation_key.is_none() || !state.validation_accepted {
        Some(Fallback::ValidationPending)
    } else if !state.confirmed_state_matches {
        Some(Fallback::ConfirmedStateMismatch)
    } else if state.presentation_state_transition_required {
        Some(Fallback::StateTransitionRequired)
    } else if !admission.reactive_double {
        Some(Fallback::NotReactiveDouble)
    } else if !admission.desired_credit_one {
        Some(Fallback::CreditAboveOne)
    } else if admission.render_ahead {
        Some(Fallback::RenderAhead)
    } else if admission.fixed_target_owned {
        Some(Fallback::FixedTargetOwned)
    } else if admission.commit_timing_applies {
        Some(Fallback::CommitTiming)
    } else if admission.deferred_o1 {
        Some(Fallback::DeferredO1)
    } else {
        None
    };
    if let Some(blocker) = blocker {
        return Err(blocker);
    }
    let anchor = anchor.ok_or(Fallback::NoPhysicalAnchor)?;
    let opportunity_id = deadline
        .next_variable_opportunity_id()
        .ok_or(Fallback::OpportunityExhausted)?;
    let timing = VrrWindowPlanner::plan(VrrWindowPlanInput {
        anchor,
        now,
        not_before: None,
        shortest_interval,
        longest_interval,
    })
    .filter(|timing| matches!(timing, PresentationTiming::VrrWindow { .. }))
    .ok_or(Fallback::WindowUnplannable)?;
    VariablePresentationReservation::try_new(
        PresentationOpportunity::new(opportunity_id, timing),
        oblivion_one::native::presentation_deadline::PresentationTargetReason::ReactiveDouble,
    )
    .ok_or(Fallback::WindowUnplannable)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeferredO1BindingResult {
    NotReady,
    WaitingForPredecessor,
    Bound { advanced_intervals: u64 },
    Stale(DeferredO1BindingFailure),
}

fn damage_for_physical_presentation_state(
    damage: &crate::native_output::NativeOutputDamage,
    presentation_state_transition_required: bool,
    output_width: u32,
    output_height: u32,
) -> crate::native_output::NativeOutputDamage {
    if damage.is_empty() && presentation_state_transition_required {
        crate::native_output::NativeOutputDamage::full_output(output_width, output_height)
    } else {
        damage.clone()
    }
}

impl AtomicAsyncPolicyInputs {
    pub(crate) const fn new(
        cursor_transition_pending: bool,
        kms_lane_free: bool,
        confirmed_presentation_state: OutputPresentationStateKey,
        pending_presentation_state: Option<OutputPresentationStateKey>,
    ) -> Self {
        Self {
            cursor_transition_pending,
            kms_lane_free,
            confirmed_presentation_state,
            pending_presentation_state,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ExplicitOutputCounters {
    pub(crate) sync_file_deadline_hints_applied: u64,
    pub(crate) sync_file_deadline_hints_unsupported: u64,
    pub(crate) sync_file_deadline_hints_failed: u64,
    pub(crate) atomic_submissions: u64,
    pub(crate) atomic_in_fence_submissions: u64,
    pub(crate) async_userspace_fence_submissions: u64,
    pub(crate) atomic_out_fences_received: u64,
    pub(crate) atomic_out_fence_missing: u64,
    pub(crate) render_fence_timing_unavailable: u64,
}

impl ExplicitOutputCounters {
    pub(crate) fn note_atomic_submission(
        &mut self,
        presentation_mode: oblivion_one::compositor::OutputPresentationMode,
    ) {
        self.atomic_submissions += 1;
        if presentation_mode.is_async() {
            self.async_userspace_fence_submissions += 1;
        } else {
            self.atomic_in_fence_submissions += 1;
        }
    }
}

enum AtomicRenderTransport {
    Synchronous(AtomicRenderDomain),
    Worker(AtomicRenderWorkerHandle),
}

fn reactor_scratch_maintenance_deadline(
    transport: AtomicRenderTransportKind,
    synchronous_deadline: Option<Instant>,
) -> Option<Instant> {
    match transport {
        AtomicRenderTransportKind::Synchronous => synchronous_deadline,
        AtomicRenderTransportKind::Worker => None,
    }
}

/// Reactor-owned physical half of an output-configuration candidate. Its BOs
/// remain alive until the render worker acknowledges candidate destruction or
/// promotion of the matching render domain.
pub(crate) struct AtomicOutputConfigurationCandidate {
    identity: AtomicRenderCandidateIdentity,
    physical_device: Option<gbm::Device<OwnedFd>>,
    physical_pool: Option<AtomicPhysicalOutputPool>,
    discovery: Option<AtomicDiscovery>,
    render_domain_may_own: bool,
    drm_rdev: u64,
    format_modifier: DrmFormatModifierPair,
    width: u32,
    height: u32,
}

impl AtomicOutputConfigurationCandidate {
    pub(crate) const fn identity(&self) -> AtomicRenderCandidateIdentity {
        self.identity
    }

    pub(crate) const fn pool_generation(&self) -> u64 {
        self.identity.pool_generation
    }

    pub(crate) fn worker_domain_destroyed(&mut self) {
        self.render_domain_may_own = false;
    }

    pub(crate) fn framebuffer(&self, slot: OutputSlotId) -> io::Result<FramebufferId> {
        self.physical_pool
            .as_ref()
            .ok_or_else(|| io::Error::other("candidate physical pool is unavailable"))?
            .physical_slot(slot)
            .map(|slot| slot.framebuffer)
    }

    fn take_parts(
        &mut self,
    ) -> io::Result<(
        gbm::Device<OwnedFd>,
        AtomicPhysicalOutputPool,
        AtomicDiscovery,
        u64,
        DrmFormatModifierPair,
        u32,
        u32,
    )> {
        if self.physical_device.is_none()
            || self.physical_pool.is_none()
            || self.discovery.is_none()
        {
            return Err(io::Error::other(
                "candidate physical ownership was already transferred",
            ));
        }
        Ok((
            self.physical_device
                .take()
                .expect("candidate device checked"),
            self.physical_pool.take().expect("candidate pool checked"),
            self.discovery.take().expect("candidate discovery checked"),
            self.drm_rdev,
            self.format_modifier,
            self.width,
            self.height,
        ))
    }
}

impl Drop for AtomicOutputConfigurationCandidate {
    fn drop(&mut self) {
        if self.render_domain_may_own {
            // The worker may still have an EGLImage referencing this BO. A
            // fatal path retains it until process exit rather than risking GPU
            // use-after-free.
            if let Some(pool) = self.physical_pool.take() {
                std::mem::forget(pool);
            }
            if let Some(device) = self.physical_device.take() {
                std::mem::forget(device);
            }
        } else {
            if let (Some(pool), Some(device)) =
                (self.physical_pool.take(), self.physical_device.as_ref())
            {
                pool.teardown(device.as_fd(), true);
            }
            self.physical_device.take();
        }
    }
}

const MAX_PENDING_RENDER_CONTROLS: usize = 16;

fn complete_confirmed_pageflip_with_timing<T>(
    timing: io::Result<Option<T>>,
    complete_ownership: impl FnOnce(),
) -> (Option<T>, Option<io::Error>) {
    complete_ownership();
    match timing {
        Ok(timing) => (timing, None),
        Err(error) => (None, Some(error)),
    }
}

#[expect(
    clippy::large_enum_variant,
    reason = "the rendered result carries the complete scene identity and repaint evidence"
)]
pub(crate) enum AtomicFrameRenderOutcome {
    WorkerDispatched {
        identity: AtomicRenderWorkerIdentity,
        context: AtomicRenderSettlementContext,
    },
    Rendered {
        frame_id: u64,
        transaction_id: OutputTransactionId,
        protocol_batch_id: CompositorFrameBatchId,
        render_us: u64,
        repaint_stats: GlesSceneFrameStats,
        resolved_snapshot: NativeSceneSnapshot,
        resolved_scene_signature: u64,
        render_damage_signature: u64,
        repair_damage_signature: u64,
        framebuffer_slot: u8,
        deferred_o1_binding_advanced_intervals: Option<u64>,
        deferred_o1_binding_failure: Option<DeferredO1BindingFailure>,
        lifecycle_snapshot: oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot,
    },
    Skipped {
        reason: FrameSkipReason,
        render_us: u64,
        dmabuf_gpu_release: Option<(
            oblivion_one::compositor::DmabufGpuReleaseLeaseId,
            NativeRenderFence,
        )>,
    },
    RetryPresentationState {
        render_us: u64,
    },
    LifecycleFallback {
        fallbacks: LifecycleRenderFallbacks,
        render_us: u64,
    },
}

/// Immutable render-side overlay intent. The client-use pins protect the
/// exact buffers across asynchronous rendering, READY and submission.
#[derive(Debug)]
pub(crate) struct FrozenOverlayPlan {
    output_id: oblivion_one::core::OutputId,
    output_epoch: oblivion_one::native::OutputEpochId,
    frame_id: u64,
    transaction_id: OutputTransactionId,
    render_generation: u64,
    scene_generation: u64,
    pool_generation: u64,
    framebuffer_id: u32,
    candidates: Vec<(FrozenOverlayCandidate, u32)>,
    required: Option<crate::native_output::kms_worker::KmsOverlayUpdate>,
}

#[derive(Debug)]
struct FrozenOverlayCandidate {
    candidate: oblivion_one::compositor::OverlayPromotionCandidate,
    geometry: oblivion_one::native::kms::AtomicPlaneGeometry,
    scanout_fourcc: u32,
    eligible_planes: smallvec::SmallVec<[u32; 4]>,
    preferred_plane: Option<u32>,
    _buffer_use: oblivion_one::native::kms_buffer_ownership::KmsBufferUse,
}

/// Reactor-owned evidence needed after the renderer returns. This contains no
/// references to live compositor, input, transaction-ledger, or swapchain
/// state, so it can be parked across an asynchronous render command.
#[allow(dead_code, reason = "Phase 2B.2 reactor continuation boundary")]
pub(crate) struct AtomicRenderSettlementContext {
    pub(crate) overlay_plan: Option<Box<FrozenOverlayPlan>>,
    pub(crate) slot: OutputSlotId,
    pub(crate) framebuffer_id: u32,
    pub(crate) frame_id: u64,
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) protocol_batch_id: CompositorFrameBatchId,
    pub(crate) output_epoch: oblivion_one::native::OutputEpochId,
    pub(crate) render_generation: u64,
    pub(crate) pool_generation: u64,
    pub(crate) reservation: PreparedCompositedReservation,
    pub(crate) prepare_intent: Option<O1PrepareIntent>,
    pub(crate) o1_admission: Option<O1AdmissionObservation>,
    pub(crate) surface_damage: SurfaceDamagePresentation,
    pub(crate) composite_started_at: MonotonicTimestampNs,
    pub(crate) callback_timing: Option<oblivion_one::compositor::FrameCallbackTimingEvidence>,
    pub(crate) hardware_cursor_surface_id: Option<u32>,
    pub(crate) frozen_cursor_plan:
        crate::native_output::presentation::plane::FrozenPrimaryCursorPlan,
    pub(crate) frozen_cursor_plane_owner: Option<FrozenCursorPlaneOwner>,
    pub(crate) frozen_cursor_trace_reveal:
        Option<crate::native_output::presentation::plane::CursorRevealTraceSnapshot>,
    pub(crate) resolved_snapshot: NativeSceneSnapshot,
    pub(crate) resolved_scene_signature: u64,
    pub(crate) presentation_state_transition_required: bool,
    pub(crate) dmabuf_gpu_release_safety: DmabufGpuReleaseSafety,
    pub(crate) dmabuf_gpu_release_lease_id:
        Option<oblivion_one::compositor::DmabufGpuReleaseLeaseId>,
    pub(crate) render_target: Option<RenderTargetRequest>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PendingFenceTiming {
    pub(crate) frame_id: u64,
    pub(crate) reservation: FramePresentationReservation,
    pub(crate) presentation_timing: KmsPresentationTiming,
    pub(crate) composite_started_at: MonotonicTimestampNs,
    pub(crate) signaled_at: MonotonicTimestampNs,
    pub(crate) quality: FenceTimestampQuality,
}

#[derive(Debug)]
pub(crate) struct CompositedPageflipCompletion {
    pub(crate) presented: PresentedOutputFrame,
    pub(crate) protocol_batch_id: CompositorFrameBatchId,
    pub(crate) surface_damage: SurfaceDamagePresentation,
}

#[derive(Debug)]
pub(crate) struct PresentedOutputFrame {
    pub(crate) frame_id: u64,
    pub(crate) physical_identity: OutputFrameIdentitySnapshot,
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) reservation: FramePresentationReservation,
    pub(crate) presentation_timing: KmsPresentationTiming,
    pub(crate) composite_started_at: MonotonicTimestampNs,
    pub(crate) rendered_at: MonotonicTimestampNs,
    pub(crate) deferred_o1_binding_timing: Option<DeferredO1BindingTimingEvidence>,
    pub(crate) worker_queued_at: Option<MonotonicTimestampNs>,
    pub(crate) submit_started_at: MonotonicTimestampNs,
    pub(crate) submit_returned_at: MonotonicTimestampNs,
    pub(crate) client_commit_ns: Option<u64>,
    pub(crate) callback_reaction_ns: Option<u64>,
    pub(crate) callback_admission_ns: Option<u64>,
    pub(crate) callback_surface_id: Option<u32>,
    pub(crate) callback_surface_is_exclusive: bool,
    pub(crate) fence_signal: Option<(MonotonicTimestampNs, FenceTimestampQuality)>,
    pub(crate) fence_timing_accounted: bool,
    pub(crate) o1_admission: Option<O1AdmissionObservation>,
}

impl AtomicRenderedFrameParts {
    pub(crate) fn paint_stats(&self, format: u32, width: u32, height: u32) -> NativePaintStats {
        NativePaintStats {
            backend: NativeScanoutKind::AtomicEglGbmExplicit,
            scanout_format: Some(format),
            width,
            height,
            bytes: 0,
            copy_bytes: 0,
            write_bytes: 0,
            gpu_draw_us: self.render_us,
            egl_swap_us: 0,
            shm_upload_bytes: self.stats.shm_upload_bytes,
            dmabuf_imports: self.stats.dmabuf_imports,
            dmabuf_reuses: self.stats.dmabuf_reuses,
            dmabuf_import_failures: self.stats.dmabuf_import_failures,
            dmabuf_cache_entries: self.stats.dmabuf_cache_entries,
            dmabuf_cache_peak_entries: self.stats.dmabuf_cache_peak_entries,
            dmabuf_cache_evictions: self.stats.dmabuf_cache_evictions,
            dmabuf_current_resource_reuses: self.stats.dmabuf_current_resource_reuses,
            dmabuf_cache_hits: self.stats.dmabuf_cache_hits,
            dmabuf_cache_misses: self.stats.dmabuf_cache_misses,
            dmabuf_cache_insertions: self.stats.dmabuf_cache_insertions,
            dmabuf_cache_evictions_dead: self.stats.dmabuf_cache_evictions_dead,
            dmabuf_cache_evictions_surface_bound: self.stats.dmabuf_cache_evictions_surface_bound,
            dmabuf_cache_evictions_surface_destroyed: self
                .stats
                .dmabuf_cache_evictions_surface_destroyed,
            dmabuf_cache_max_entries_for_one_surface: self
                .stats
                .dmabuf_cache_max_entries_for_one_surface,
            surface_resource_candidates: self.stats.surface_resource_candidates,
            surface_resource_consumers: self.stats.surface_resource_consumers,
            surface_resource_deferred: self.stats.surface_resource_deferred,
            shm_full_resyncs: self.stats.shm_full_resyncs,
            scene_rebuild: if self.stats.scene_rebuilt {
                DesktopSceneRebuildKind::Full
            } else {
                DesktopSceneRebuildKind::None
            },
            frame_copy: DesktopFrameCopyKind::None,
            total_us: self.render_us,
            render_us: self.render_us,
            copy_us: 0,
            write_us: 0,
            gles_repaint: Some(self.stats),
            swap_with_damage_used: false,
        }
    }
}

impl Drop for AtomicEglGbmScanout {
    fn drop(&mut self) {
        let render_domain_destroyed = match &mut self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => domain.teardown(),
            AtomicRenderTransport::Worker(worker) => worker.shutdown_and_join().is_ok(),
        };
        if render_domain_destroyed {
            if let (Some(pool), Some(device)) =
                (self.physical_pool.take(), self._physical_device.as_ref())
            {
                // Revoked DRM skips rm_fb but still drops all GBM BOs. Render
                // imports have already been destroyed or acknowledged above.
                pool.teardown(device.as_fd(), self.drm_cleanup_armed);
            }
            self._physical_device.take();
        } else {
            // A failed worker join leaves GPU ownership uncertain. Retain the
            // BO and DRM device until process exit rather than risking reuse.
            if let Some(pool) = self.physical_pool.take() {
                std::mem::forget(pool);
            }
            if let Some(device) = self._physical_device.take() {
                std::mem::forget(device);
            }
        }
    }
}

/// `OBLIVION_ONE_DEBUG_SPECIAL=1` logs every rendered frame while a special
/// workspace motion is in flight and for a tail of frames after it settles.
fn special_workspace_frame_debug_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("OBLIVION_ONE_DEBUG_SPECIAL").is_some_and(|value| value != "0")
    })
}

const SPECIAL_WORKSPACE_DEBUG_TAIL_FRAMES: u32 = 600;

fn log_special_workspace_frame(
    server: &OwnCompositorServer,
    frame_id: u64,
    scene: &ResolvedNativeFrameScene<'_>,
    plan: &str,
    retired: bool,
) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static TAIL: AtomicU32 = AtomicU32::new(0);
    if scene.special_workspace_presentation.is_some() {
        TAIL.store(SPECIAL_WORKSPACE_DEBUG_TAIL_FRAMES, Ordering::Relaxed);
    } else if TAIL
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |tail| {
            tail.checked_sub(1)
        })
        .is_err()
    {
        return;
    }
    let tracks = scene
        .special_workspace_presentation
        .as_ref()
        .map(|sample| {
            sample
                .tracks
                .iter()
                .map(|track| {
                    format!(
                        "{:?}:{:.4}->{:.1}{}",
                        track.kind,
                        track.progress,
                        track.target_progress,
                        if track.mathematically_settled {
                            "*"
                        } else {
                            ""
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    let surfaces = scene
        .surfaces
        .iter()
        .zip(scene.presentation_owner_root_surface_ids.iter())
        .map(|(surface, owner)| {
            let opacity = scene
                .presentation
                .opacities
                .iter()
                .find(|entry| entry.root_surface_id == *owner)
                .map_or(1.0, |entry| entry.opacity.get());
            format!(
                "{}@{}[{}]({},{} {}x{} a{:.3})",
                surface.surface_id,
                owner,
                server.debug_surface_identity(*owner),
                surface.x,
                surface.y,
                surface.width,
                surface.height,
                opacity
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    let decorations = scene
        .decorations
        .iter()
        .map(|decoration| decoration.root_surface_id().to_string())
        .collect::<Vec<_>>()
        .join(",");
    eprintln!(
        "typhon.special_debug frame={frame_id} tracks=[{tracks}] retired={retired} dim={:.4}@{:?} effects={} generation={} {plan} decorations=[{decorations}] surfaces=[{surfaces}]",
        scene.special_workspace_dim.alpha(),
        scene.special_workspace_dim.anchor_surface_id(),
        scene.effects.instances.len(),
        scene.render_generation,
    );
}

mod pool_setup;
use pool_setup::*;
mod capture;
mod deferred_binding;
mod frame_render;
mod frame_resources;
mod output_access;
mod output_candidate;
mod output_epoch;
mod pageflip;
mod pool_creation;
mod presentation_decisions;
mod presentation_policy;
mod render_settlement;
mod render_transport;
mod session_recovery;

#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn residual_fence_history_requires_fresh_exact_samples_and_is_bounded() {
    use oblivion_one::native::adaptive_buffering::FenceTimestampQuality::*;
    let mut h = FenceTailHistory::default();
    h.record(1, 2, 3, ObservedApproximate);
    assert_eq!(h.count, 0);
    for i in 1..=4 {
        h.record(i * 1_000_000, i * 1_000_000 + 100_000, i * 1_000_000 + 200_000, ExactSyncFile);
    }
    assert_eq!(h.predict(5_000_000, 5_000_001), Some(5_150_000));
    h.record(5_000_000, 5_900_000, 5_800_000, ExactSyncFile);
    assert_eq!(h.count, 4);
    h.record(5_000_000, 5_900_000, 6_000_000, ExactSyncFile);
    assert_eq!(h.predict(6_000_000, 6_000_000), Some(6_950_000));
    for i in 6..=30 {
        h.record(i * 1_000_000, i * 1_000_000 + 10, i * 1_000_000 + 100, ExactSyncFile);
    }
    assert_eq!(h.count, 16);
    assert_eq!(h.predict(31_000_000, 31_000_001), Some(31_050_010));
    assert!(h.predict(2_000_000_000, 2_000_000_000).is_none());
    h.record(2_000_000_000, 2_000_000_100, 2_000_000_200, ExactSyncFile);
    assert_eq!(h.count, 1);
}
