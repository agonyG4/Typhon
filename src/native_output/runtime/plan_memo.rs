//! Reuse of a presentation plan that decided nothing.
//!
//! While a frame is on its way to the screen the reactor keeps waking for
//! client commits, fences and worker acknowledgements. Each admitted wake
//! plans the frame again, and nearly every one of those plans ends with
//! "wait for the flip". A plan is a function of the state in `PlanKey` and of
//! time, and the reactor already sleeps through time until its armed deadline.
//! So before that deadline, the same key gives the same answer.
//!
//! Reuse needs an owned lane: a render, queued commit or submitted flip whose
//! completion always plans in full. An input missing from the key can then
//! delay a decision by one completion, never lose it.

use super::*;
use std::sync::atomic::{AtomicU8, Ordering};

use oblivion_one::native::event_loop::NativeWakeup;
use oblivion_one::native::scheduler::NativeFrameScheduler;

use super::atomic_commit::PendingAtomicCommit;
use super::work_domains::NativeRuntimeState;

/// One reuse in this many still runs the planner and checks the answer.
const AUDIT_INTERVAL: u32 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum PlanReuseMode {
    Off,
    /// Always plan, but count when reuse would have been wrong.
    Verify,
    On,
}

impl PlanReuseMode {
    pub(super) fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "verify" => Some(Self::Verify),
            "on" => Some(Self::On),
            _ => None,
        }
    }

    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Verify => "verify",
            Self::On => "on",
        }
    }
}

const UNSET: u8 = u8::MAX;
static MODE: AtomicU8 = AtomicU8::new(UNSET);

pub(super) fn plan_reuse_mode() -> PlanReuseMode {
    match MODE.load(Ordering::Relaxed) {
        0 => PlanReuseMode::Off,
        1 => PlanReuseMode::Verify,
        2 => PlanReuseMode::On,
        _ => {
            let mode = std::env::var("TYPHON_PLAN_REUSE")
                .ok()
                .and_then(|value| PlanReuseMode::parse(&value))
                .unwrap_or(PlanReuseMode::Off);
            set_plan_reuse_mode(mode);
            mode
        }
    }
}

pub(super) fn set_plan_reuse_mode(mode: PlanReuseMode) {
    MODE.store(mode as u8, Ordering::Relaxed);
}

/// Who holds the output, and every input that can change what may start next.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PlanOwners {
    output_epoch: u64,
    scheduler: NativeFrameScheduler,
    targets: [Option<PresentationTarget>; 2],
    worker_queued: Option<PendingAtomicCommit>,
    kernel_submitted: Option<PendingAtomicCommit>,
    render_identity_pending: bool,
    render_completion_pending: bool,
    render_admission_stopped: bool,
    render_worker_busy: bool,
    render_in_progress: bool,
    ready_frame_queued: bool,
    render_target_available: bool,
    direct_recovery: bool,
    direct_retry_deadline_ns: Option<u64>,
    worker_admission_available: bool,
    queue_pressure: u8,
    render_samples: usize,
    desired_credit: u8,
    presented_planes: crate::native_output::presentation::plane::PresentedPlaneSnapshot,
    composited_only: bool,
    capture_staged: bool,
    queued_redraw: bool,
    interactive_work: bool,
    client_led_resize: bool,
    cursor_epochs: [u64; 2],
    cursor_generations: [u64; 2],
    cursor_position: [u64; 2],
    cursor_mode: NativeCursorRenderMode,
    cursor_shape: oblivion_one::cursor_theme::CompositorCursorShape,
    client_cursor: [bool; 4],
}

impl PlanOwners {
    /// Worker threads move these on their own, so a change during a plan is
    /// not something the plan did.
    fn with_worker_state_of(self, other: &Self) -> Self {
        Self {
            worker_admission_available: other.worker_admission_available,
            queue_pressure: other.queue_pressure,
            ..self
        }
    }
}

/// What clients published. Irrelevant while the lane is saturated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlanScene {
    render_generation: u64,
    scene_generation: u64,
    rendered_scene_generation: u64,
    visibility_epoch: u64,
    commit_timing_generation: u64,
    unowned_work: bool,
    callbacks_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PlanKey {
    owners: PlanOwners,
    scene: PlanScene,
}

impl PlanKey {
    fn lane_owned(&self) -> bool {
        let owners = &self.owners;
        owners.worker_queued.is_some()
            || owners.kernel_submitted.is_some()
            || owners.render_worker_busy
            || owners.render_in_progress
    }

    /// The next frame is already queued and may not start before the current
    /// owner finishes, so newer client content joins it instead of changing
    /// the decision.
    fn saturated(&self) -> bool {
        let owners = &self.owners;
        self.lane_owned()
            && owners.scheduler.visual_work_queued()
            && owners.desired_credit <= 1
            && owners.targets == [None, None]
            && owners.direct_retry_deadline_ns.is_none()
            && !owners.ready_frame_queued
            && !owners.direct_recovery
            && !owners.interactive_work
            && !owners.capture_staged
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanReuse {
    /// Nothing the planner reads changed.
    Unchanged,
    /// Only client content changed, behind a saturated lane.
    Saturated,
}

/// The last plan that decided nothing, and how reuse has gone so far.
#[derive(Debug, Default)]
pub(super) struct PlanMemo {
    key: Option<PlanKey>,
    since_audit: u32,
    pub(super) unchanged: u64,
    pub(super) saturated: u64,
    pub(super) missed: u64,
    pub(super) ineligible: u64,
    pub(super) audits: u64,
    pub(super) mismatches: u64,
}

impl PlanMemo {
    fn lookup(&self, key: &PlanKey) -> Option<PlanReuse> {
        let known = self.key.as_ref()?;
        if !key.lane_owned() || known.owners != key.owners {
            return None;
        }
        if known.scene == key.scene {
            Some(PlanReuse::Unchanged)
        } else {
            known.saturated().then_some(PlanReuse::Saturated)
        }
    }

    pub(super) fn note_ineligible(&mut self) {
        self.ineligible = self.ineligible.saturating_add(1);
    }

    /// The reuse this wake allows, counted once.
    pub(super) fn admit(&mut self, key: &PlanKey) -> Option<PlanReuse> {
        let reuse = self.lookup(key);
        let counter = match reuse {
            Some(PlanReuse::Unchanged) => &mut self.unchanged,
            Some(PlanReuse::Saturated) => &mut self.saturated,
            None => &mut self.missed,
        };
        *counter = counter.saturating_add(1);
        reuse
    }

    /// Whether this reuse must run the planner anyway.
    pub(super) fn audit_due(&mut self, mode: PlanReuseMode) -> bool {
        self.since_audit += 1;
        if mode == PlanReuseMode::On && self.since_audit < AUDIT_INTERVAL {
            return false;
        }
        self.since_audit = 0;
        true
    }

    /// Compare an audited plan with the promise that it would decide nothing.
    pub(super) fn settle_audit(&mut self, before: &PlanKey, idle: bool, after: &PlanKey) -> bool {
        self.audits = self.audits.saturating_add(1);
        let kept = idle && before.owners == after.owners.with_worker_state_of(&before.owners);
        if !kept {
            self.mismatches = self.mismatches.saturating_add(1);
        }
        kept
    }

    /// Remember a plan only when it decided nothing.
    pub(super) fn remember(&mut self, key: Option<PlanKey>) {
        self.key = key.filter(PlanKey::lane_owned);
    }
}

/// Wakes that carry no presentation demand beyond what the key records.
/// Anything else, including sources added later, plans in full.
pub(super) fn wake_allows_plan_reuse(wakeup: &NativeWakeup) -> bool {
    let reasons = wakeup.reasons;
    let known = [
        reasons.kms_commit_worker(),
        reasons.render_worker(),
        reasons.output_render_fence(),
        reasons.explicit_sync_acquire(),
        reasons.dmabuf_gpu_release(),
        reasons.wayland_clients(),
        reasons.input(),
    ];
    let known = known.into_iter().map(u32::from).sum::<u32>();
    known > 0 && reasons.bits().count_ones() == known && wakeup.continuation.is_empty()
}

/// Work that is due now belongs to a full plan.
pub(super) fn state_allows_plan_reuse(state: &NativeRuntimeState) -> bool {
    !(state.visual_work_deadline_due
        || state.cursor_only_due
        || state.screen_capture_pending
        || state.astrea_publication_due
        || state.commit_timing_planning_due
        || state.pacing_due
        || state.xwayland_generation_changed
        || state.xwayland_backend_commands_pending
        || state.recovery_required
        || state.shutdown_requested
        || state.input_backlog_pending
        || state.keyboard_repeat_due
        || state.hot_corner_due)
}

impl NativeRuntime {
    /// The key for this wake, or `None` when the plan must run in full.
    pub(super) fn plan_reuse_key(
        &mut self,
        cycle: &NativeCycleState,
        now_ns: u64,
    ) -> Option<PlanKey> {
        if !wake_allows_plan_reuse(&cycle.wakeup)
            || cycle.redraw_requested
            || cycle.frame_completed
            || cycle.frame_rendered
            || cycle.frame_submitted
            || cycle.pageflip_completed
            || cycle.accepted != 0
            || self
                .event_loop
                .armed_deadline_ns()
                .is_some_and(|deadline| deadline <= now_ns)
            || !self.plan_reuse_supported()
            || !state_allows_plan_reuse(&self.native_runtime_state(cycle, now_ns))
        {
            return None;
        }
        self.plan_key()
    }

    /// Modes whose planner also advances on time or on state outside the key.
    fn plan_reuse_supported(&self) -> bool {
        self.shutdown.is_running()
            && self.session.permits_output()
            && self.parked_head_count() == 0
            && self.head.pending_output_configuration.is_none()
            && !self.head.cursor_render_mode.is_software()
            && !self.head.cursor_output_arbitration.pending()
            && !self
                .head
                .confirmed_kms_presentation
                .vrr_request_confirmed_for(self.head.output_epoch.get())
            && !self.head.vrr_cadence.secondary_hold().held()
            && !self.server.workspace_overview_active()
            && !self.server.workspace_presentation_active()
            // Each plan refreshes the lead a client-led resize aims at.
            && !self.server.client_led_resize_active()
    }

    pub(super) fn plan_key(&mut self) -> Option<PlanKey> {
        let unowned_work = self.server.has_unowned_frame_work();
        let head = &self.head;
        let worker = head.kms_commit_worker.as_ref()?;
        let cursor = head.atomic_cursor.as_ref()?;
        let position = self.input_state.cursor_position_f64();
        let epoch = head.output_epoch.get();
        Some(PlanKey {
            owners: PlanOwners {
                output_epoch: epoch,
                scheduler: head.frame_scheduler,
                targets: [head.scheduled_presentation_target, head.render_latch_target],
                worker_queued: head.atomic_commit_arbiter.worker_queued_commit(),
                kernel_submitted: head.atomic_commit_arbiter.kernel_submitted_commit(),
                render_identity_pending: head.pending_render_worker_identity.is_some(),
                render_completion_pending: head.pending_render_worker_completion.is_some(),
                render_admission_stopped: head.render_worker_admission_stopped,
                render_worker_busy: head.scanout.render_worker_busy(),
                render_in_progress: head.scanout.output_render_in_progress(),
                ready_frame_queued: head.scanout.ready_frame_queued(),
                render_target_available: head.scanout.render_target_available(),
                direct_recovery: head.direct_fallback_tracker.is_some()
                    || head.scanout.direct_must_yield(),
                direct_retry_deadline_ns: head.direct_render_retry_deadline_ns,
                worker_admission_available: worker.admission_available(),
                queue_pressure: worker.queue_pressure_phase(epoch),
                render_samples: head.render_journal.render_sample_count(),
                desired_credit: head.adaptive_buffering.desired_credit(),
                presented_planes: head.presented_planes,
                composited_only: head.scanout.composited_only(),
                capture_staged: head.scanout.has_staged_gpu_screencopy(),
                queued_redraw: self.queued_redraw_requested,
                interactive_work: self.server.has_pending_interactive_visual_work(),
                client_led_resize: self.server.client_led_resize_active(),
                cursor_epochs: [cursor.desired_epoch(), head.last_submitted_cursor_epoch],
                cursor_generations: [
                    self.server.cursor_generation(),
                    self.cursor_manager.generation(),
                ],
                cursor_position: [position.x.to_bits(), position.y.to_bits()],
                cursor_mode: head.cursor_render_mode,
                cursor_shape: self.server.compositor_cursor_shape(),
                client_cursor: [
                    self.server.client_cursor_request_active(),
                    self.server.client_cursor_surface_active(),
                    self.server.interaction_cursor_override_active(),
                    self.server.wayland_pointer_dnd_cursor_active(),
                ],
            },
            scene: PlanScene {
                render_generation: self.server.render_generation(),
                scene_generation: self.server.scene_render_generation(),
                rendered_scene_generation: head.last_rendered_scene_generation,
                visibility_epoch: self.server.frame_visibility_epoch(),
                commit_timing_generation: self.server.commit_timing_planning_generation(),
                unowned_work,
                callbacks_only: self.server.has_only_pending_surface_frame_callbacks(),
            },
        })
    }

    /// A failed audit means an input is missing from the key. Stop reusing
    /// plans for the rest of the session; verify mode keeps counting.
    pub(super) fn settle_plan_audit(&mut self, before: &PlanKey, idle: bool, reuse: PlanReuse) {
        let Some(after) = self.plan_key() else {
            return;
        };
        if self.head.plan_memo.settle_audit(before, idle, &after) {
            return;
        }
        if plan_reuse_mode() == PlanReuseMode::On {
            set_plan_reuse_mode(PlanReuseMode::Off);
            eprintln!(
                "presentation plan reuse disabled: a reused plan would have acted ({reuse:?})"
            );
        }
        self.perf.log("native.plan_reuse_mismatch", || {
            vec![
                NativePerfField::str("reuse", format!("{reuse:?}")),
                NativePerfField::bool("idle", idle),
                NativePerfField::str("before", format!("{before:?}")),
                NativePerfField::str("after", format!("{after:?}")),
            ]
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::native::event_loop::{NativeContinuationReason, WakeReasons};

    /// A frame is rendering and the next one is already queued behind it.
    fn busy_key() -> PlanKey {
        let mut scheduler = NativeFrameScheduler::new(165, 0);
        scheduler.queue_visual_work();
        PlanKey {
            owners: PlanOwners {
                output_epoch: 1,
                scheduler,
                targets: [None, None],
                worker_queued: None,
                kernel_submitted: None,
                render_identity_pending: true,
                render_completion_pending: false,
                render_admission_stopped: false,
                render_worker_busy: true,
                render_in_progress: true,
                ready_frame_queued: false,
                render_target_available: false,
                direct_recovery: false,
                direct_retry_deadline_ns: None,
                worker_admission_available: true,
                queue_pressure: 0,
                render_samples: 4,
                desired_credit: 1,
                presented_planes:
                    crate::native_output::presentation::plane::PresentedPlaneSnapshot::legacy(None),
                composited_only: false,
                capture_staged: false,
                queued_redraw: false,
                interactive_work: false,
                client_led_resize: false,
                cursor_epochs: [3, 3],
                cursor_generations: [1, 1],
                cursor_position: [0, 0],
                cursor_mode: NativeCursorRenderMode::Hardware,
                cursor_shape: oblivion_one::cursor_theme::CompositorCursorShape::Pointer,
                client_cursor: [false; 4],
            },
            scene: PlanScene {
                render_generation: 10,
                scene_generation: 10,
                rendered_scene_generation: 9,
                visibility_epoch: 1,
                commit_timing_generation: 1,
                unowned_work: true,
                callbacks_only: false,
            },
        }
    }

    fn memo_of(key: PlanKey) -> PlanMemo {
        let mut memo = PlanMemo::default();
        memo.remember(Some(key));
        memo
    }

    fn with_owners(change: impl FnOnce(&mut PlanOwners)) -> PlanKey {
        let mut key = busy_key();
        change(&mut key.owners);
        key
    }

    fn newer_content(mut key: PlanKey) -> PlanKey {
        key.scene.render_generation += 1;
        key.scene.scene_generation += 1;
        key
    }

    #[test]
    fn an_unchanged_key_reuses_the_idle_plan() {
        let mut memo = memo_of(busy_key());
        assert_eq!(memo.admit(&busy_key()), Some(PlanReuse::Unchanged));
        assert_eq!((memo.unchanged, memo.missed), (1, 0));
        memo.remember(None);
        assert_eq!(memo.admit(&busy_key()), None);
        assert_eq!(memo.missed, 1);
    }

    #[test]
    fn new_content_is_deferred_only_behind_a_saturated_lane() {
        assert_eq!(
            memo_of(busy_key()).admit(&newer_content(busy_key())),
            Some(PlanReuse::Saturated)
        );
        let not_saturated: [fn(&mut PlanOwners); 7] = [
            |o| o.scheduler.consume_visual_work(),
            |o| o.desired_credit = 2,
            |o| o.direct_retry_deadline_ns = Some(5),
            |o| o.ready_frame_queued = true,
            |o| o.direct_recovery = true,
            |o| o.interactive_work = true,
            |o| o.capture_staged = true,
        ];
        for change in not_saturated {
            let key = with_owners(change);
            assert_eq!(memo_of(key).admit(&key), Some(PlanReuse::Unchanged));
            assert_eq!(memo_of(key).admit(&newer_content(key)), None);
        }
    }

    #[test]
    fn any_owner_change_plans_again() {
        let changes: [fn(&mut PlanOwners); 9] = [
            |o| o.output_epoch += 1,
            |o| o.render_in_progress = false,
            |o| o.render_completion_pending = true,
            |o| o.render_target_available = true,
            |o| o.worker_admission_available = false,
            |o| o.queue_pressure = 2,
            |o| o.cursor_epochs[0] += 1,
            |o| o.cursor_position[0] = 1.0f64.to_bits(),
            |o| o.client_cursor[0] = true,
        ];
        for change in changes {
            assert_eq!(memo_of(busy_key()).admit(&with_owners(change)), None);
        }
    }

    #[test]
    fn a_free_lane_never_reuses_a_plan() {
        // Nothing in flight would replan later, so a stale answer could stick.
        let free = with_owners(|o| {
            o.render_worker_busy = false;
            o.render_in_progress = false;
        });
        assert_eq!(memo_of(free).admit(&free), None);
        assert!(memo_of(free).key.is_none());
    }

    #[test]
    fn verify_audits_every_reuse_and_on_samples() {
        let mut memo = PlanMemo::default();
        assert!((0..5).all(|_| memo.audit_due(PlanReuseMode::Verify)));
        let audited = (0..AUDIT_INTERVAL * 3)
            .filter(|_| memo.audit_due(PlanReuseMode::On))
            .count();
        assert_eq!(audited, 3);
    }

    #[test]
    fn an_audit_fails_when_the_plan_acted_or_moved_an_owner() {
        let mut memo = PlanMemo::default();
        let key = busy_key();
        assert!(memo.settle_audit(&key, true, &newer_content(key)));
        assert!(!memo.settle_audit(&key, false, &key));
        assert!(!memo.settle_audit(&key, true, &with_owners(|o| o.desired_credit = 2)));
        // A worker finishing during the plan is not the plan's doing.
        assert!(memo.settle_audit(&key, true, &with_owners(|o| o.queue_pressure = 2)));
        assert_eq!((memo.audits, memo.mismatches), (4, 2));
    }

    #[test]
    fn only_known_wakes_without_a_continuation_allow_reuse() {
        let wake = |bits| NativeWakeup {
            reasons: WakeReasons::from_bits(bits),
            continuation: Default::default(),
            ready_sources: 1,
            blocked_ns: 0,
            timer_lateness_ns: None,
            explicit_sync_acquire_tokens: Vec::new(),
            dmabuf_gpu_release_tokens: Vec::new(),
            xwayland_events: Vec::new(),
            control_events: Vec::new(),
            system_action_events: Default::default(),
            cursor_io_events: Vec::new(),
            keyboard_persistence_events: Vec::new(),
            controller_monitor_ready: false,
            controller_device_events: Vec::new(),
        };
        // Clients, acquire fence, render fence, KMS worker and render worker.
        for bits in [
            1 << 2,
            1 << 5,
            1 << 8,
            1 << 13,
            1 << 22,
            (1 << 2) | (1 << 13),
        ] {
            assert!(wake_allows_plan_reuse(&wake(bits)), "{bits:#x}");
        }
        // Page flip, timer, control, hotplug, and a bit nobody defined yet.
        for bits in [0, 1, 1 << 4, 1 << 14, 1 << 23, 1 << 30, (1 << 2) | 1] {
            assert!(!wake_allows_plan_reuse(&wake(bits)), "{bits:#x}");
        }
        let mut pending = wake(1 << 2);
        pending.continuation = pending
            .continuation
            .insert(NativeContinuationReason::FrameScheduler);
        assert!(!wake_allows_plan_reuse(&pending));
    }

    #[test]
    fn due_work_blocks_reuse_but_scene_debt_does_not() {
        let debt = NativeRuntimeState {
            scene_dirty: true,
            visual_scene_debt: true,
            callback_only_frame_work_pending: true,
            explicit_sync_service_due: true,
            ..NativeRuntimeState::default()
        };
        assert!(state_allows_plan_reuse(&debt));
        assert!(!state_allows_plan_reuse(&NativeRuntimeState {
            cursor_only_due: true,
            ..debt
        }));
        assert!(!state_allows_plan_reuse(&NativeRuntimeState {
            pacing_due: true,
            ..debt
        }));
    }
}
