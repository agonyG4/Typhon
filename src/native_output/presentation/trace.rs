use super::kms_timing::KmsSubmitWindowError;
use super::transaction::{DirectScanoutCandidateKey, OutputTransactionId};
use oblivion_one::core::OutputId;
use oblivion_one::native::presentation_deadline::PresentationTarget;
use std::{
    collections::{HashMap, VecDeque},
    fmt::Write as _,
    fs::File,
    io::Read as _,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

static NEXT_TRACE_SOURCE_ID: AtomicU64 = AtomicU64::new(1);
static TRACE_SOURCE_NONCE: OnceLock<u128> = OnceLock::new();

const HISTOGRAM_BUCKETS_NS: [u64; 8] = [
    100_000,
    500_000,
    1_000_000,
    2_000_000,
    5_000_000,
    10_000_000,
    25_000_000,
    u64::MAX,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PresentationTargetRejection {
    SupersededByPendingFrame,
    ReadySubmitWindow(KmsSubmitWindowError),
    RenderSubmitWindow(KmsSubmitWindowError),
}

impl PresentationTargetRejection {
    fn fields(self) -> (&'static str, Option<u64>, Option<u64>) {
        let (reason, error) = match self {
            Self::SupersededByPendingFrame => ("superseded_by_pending_frame", None),
            Self::ReadySubmitWindow(error) => ("ready_submit_window", Some(error)),
            Self::RenderSubmitWindow(error) => ("render_submit_window", Some(error)),
        };
        (
            reason,
            error.map(KmsSubmitWindowError::earliest_submit_ns),
            error.map(KmsSubmitWindowError::commit_complete_deadline_ns),
        )
    }
}

/// Snapshot of the real pre-transaction direct admission decision. Not a
/// transaction or physical reservation; it must not participate in ownership.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectAdmissionTrace {
    pub(crate) output_id: OutputId,
    pub(crate) scene_generation: u64,
    pub(crate) surface_id: Option<u32>,
    pub(crate) content_epoch: Option<u64>,
    pub(crate) scene_blocker: Option<&'static str>,
    pub(crate) scheduler: oblivion_one::native::scheduler::SchedulerDecision,
    pub(crate) candidate_changed: bool,
    pub(crate) candidate_eligible: bool,
    pub(crate) cursor_compatible: bool,
    pub(crate) atomic_pending: bool,
    pub(crate) scene_changed: bool,
    pub(crate) composition_required: bool,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PresentationTransactionEvent {
    DirectAdmission {
        timestamp_ns: u64,
        snapshot: DirectAdmissionTrace,
        stage: &'static str,
        reason: &'static str,
    },
    ContentObserved {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    AcquireReady {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    TransactionBuilt {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    CursorEpochTransactionBuilt {
        output_id: OutputId,
        cursor_epoch: u64,
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    /// Actual accepted cursor payload, distinct from its frozen logical epoch.
    CursorEpochSubmitted {
        transaction_id: OutputTransactionId,
        output_id: OutputId,
        planned_epoch: u64,
        submitted_epoch: u64,
        motion_revision: u64,
        hardware_visible: bool,
        carrier_transaction_id: OutputTransactionId,
        submit_started_ns: u64,
        queued_at_ns: u64,
        timestamp_ns: u64,
    },
    RenderStarted {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    RenderCompleted {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    SceneIdentity {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
        frame_id: u64,
        render_generation: u64,
        resolved_scene_signature: u64,
        snapshot_scene_signature: u64,
        render_damage_signature: u64,
        repair_damage_signature: u64,
        presented_at_render_frame_id: Option<u64>,
        framebuffer_slot: u8,
        buffer_age: Option<u32>,
    },
    PresentedTransition {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
        token: u64,
        previous_frame_id: Option<u64>,
        current_frame_id: u64,
        transition_damage_signature: u64,
    },
    DirectIdentity {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
        surface_id: u32,
        framebuffer_id: u32,
        content_epoch: u64,
        candidate_key: DirectScanoutCandidateKey,
        submission_token: u64,
        pageflip_token: u64,
    },
    TestOnlyStarted {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    TestOnlyCompleted {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    KmsSubmitStarted {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    KmsSubmitReturned {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    WorkerQueued {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    PageflipPresented {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    ImmediatePresented {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    Superseded {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    SameBufferSuppressed {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    Rejected {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    FeedbackCompleted {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    BufferReleased {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
    },
    TargetRejected {
        output_id: OutputId,
        timestamp_ns: u64,
        target_sequence: u64,
        target_clock_generation: u64,
        target_presentation_ns: u64,
        earliest_feasible_sequence: u64,
        rejection: PresentationTargetRejection,
    },
    GpuBufferRelease {
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
        fence_signal_ns: Option<u64>,
        obligations_completed: usize,
    },
    /// Variable-window timing evidence, not a fixed scheduling target. Retain
    /// raw fence quality and clock uncertainty even when physical validation
    /// rejected this presentation, so offline analysis can exclude it.
    VrrDirectTiming {
        output_id: OutputId,
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
        frame_id: u64,
        anchor_ns: u64,
        earliest_present_ns: u64,
        preferred_present_ns: u64,
        submit_started_ns: u64,
        submit_returned_ns: u64,
        pageflip_uncertainty_ns: Option<u64>,
        reserved_sequence: u64,
        actual_sequence: u64,
        clock_generation: u64,
        physical_valid: bool,
    },
    VrrFrameTiming {
        output_id: OutputId,
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
        frame_id: u64,
        composite_started_ns: u64,
        rendered_at_ns: u64,
        fence_signal_ns: Option<u64>,
        fence_exact: bool,
        worker_queued_ns: Option<u64>,
        submit_started_ns: u64,
        submit_returned_ns: u64,
        anchor_ns: u64,
        earliest_present_ns: u64,
        preferred_present_ns: u64,
        pageflip_uncertainty_ns: Option<u64>,
        physical_valid: bool,
        prepared_with_overlap: bool,
    },
    /// One composited primary's scheduling evidence, recorded at its pageflip.
    /// `timestamp_ns` is the presentation time. The credit and selected cost
    /// legacy fields are post-presentation snapshots, not admission decisions.
    FrameTiming {
        output_id: OutputId,
        transaction_id: OutputTransactionId,
        timestamp_ns: u64,
        frame_id: u64,
        composite_started_ns: u64,
        rendered_at_ns: u64,
        fence_signal_ns: Option<u64>,
        fence_exact: bool,
        worker_queued_ns: Option<u64>,
        target_sequence: u64,
        target_clock_generation: u64,
        actual_sequence: u64,
        target_presentation_ns: u64,
        render_start_deadline_ns: u64,
        future_primary_credit: u8,
        selected_total_ns: u64,
        submit_not_before_ns: u64,
        commit_complete_deadline_ns: u64,
        worker_wake_at_ns: u64,
        deferred_authority_observed_ns: Option<u64>,
        deferred_bound_committed_ns: Option<u64>,
        deferred_binding_origin: Option<&'static str>,
        admission_desired_credit: Option<u8>,
        admission_used_extra_credit: Option<bool>,
        admission_overlap_required_ns: Option<u64>,
        deadline_outcome: Option<&'static str>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CursorEpochPresentationTrace {
    pub(crate) output_id: OutputId,
    pub(crate) cursor_epoch: u64,
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) transaction_built_at_ns: u64,
    pub(crate) worker_queued_at_ns: Option<u64>,
    pub(crate) kms_submit_started_at_ns: Option<u64>,
    pub(crate) kms_submit_returned_at_ns: Option<u64>,
    pub(crate) pageflip_observed_at_ns: Option<u64>,
    pub(crate) pageflip_sequence: Option<u64>,
}

impl PresentationTransactionEvent {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::ContentObserved { .. } => "content_observed",
            Self::AcquireReady { .. } => "acquire_ready",
            Self::TransactionBuilt { .. } => "transaction_built",
            Self::CursorEpochTransactionBuilt { .. } => "cursor_epoch_transaction_built",
            Self::CursorEpochSubmitted { .. } => "cursor_epoch_submitted",
            Self::RenderStarted { .. } => "render_started",
            Self::RenderCompleted { .. } => "render_completed",
            Self::SceneIdentity { .. } => "scene_identity",
            Self::PresentedTransition { .. } => "presented_transition",
            Self::DirectIdentity { .. } => "direct_identity",
            Self::DirectAdmission { .. } => "direct_admission",
            Self::TestOnlyStarted { .. } => "test_only_started",
            Self::TestOnlyCompleted { .. } => "test_only_completed",
            Self::KmsSubmitStarted { .. } => "kms_submit_started",
            Self::KmsSubmitReturned { .. } => "kms_submit_returned",
            Self::WorkerQueued { .. } => "worker_queued",
            Self::PageflipPresented { .. } => "pageflip_presented",
            Self::ImmediatePresented { .. } => "immediate_presented",
            Self::Superseded { .. } => "superseded",
            Self::SameBufferSuppressed { .. } => "same_buffer_suppressed",
            Self::Rejected { .. } => "rejected",
            Self::FeedbackCompleted { .. } => "feedback_completed",
            Self::BufferReleased { .. } => "buffer_released",
            Self::TargetRejected { .. } => "target_rejected",
            Self::GpuBufferRelease { .. } => "gpu_buffer_release",
            Self::VrrDirectTiming { .. } => "vrr_direct_timing",
            Self::VrrFrameTiming { .. } => "vrr_frame_timing",
            Self::FrameTiming { .. } => "frame_timing",
        }
    }

    #[allow(dead_code)]
    pub(crate) const fn transaction_id(self) -> Option<OutputTransactionId> {
        match self {
            Self::TargetRejected { .. } | Self::DirectAdmission { .. } => None,
            Self::ContentObserved { transaction_id, .. }
            | Self::AcquireReady { transaction_id, .. }
            | Self::TransactionBuilt { transaction_id, .. }
            | Self::CursorEpochTransactionBuilt { transaction_id, .. }
            | Self::CursorEpochSubmitted { transaction_id, .. }
            | Self::RenderStarted { transaction_id, .. }
            | Self::RenderCompleted { transaction_id, .. }
            | Self::SceneIdentity { transaction_id, .. }
            | Self::PresentedTransition { transaction_id, .. }
            | Self::DirectIdentity { transaction_id, .. }
            | Self::TestOnlyStarted { transaction_id, .. }
            | Self::TestOnlyCompleted { transaction_id, .. }
            | Self::KmsSubmitStarted { transaction_id, .. }
            | Self::KmsSubmitReturned { transaction_id, .. }
            | Self::WorkerQueued { transaction_id, .. }
            | Self::PageflipPresented { transaction_id, .. }
            | Self::ImmediatePresented { transaction_id, .. }
            | Self::Superseded { transaction_id, .. }
            | Self::SameBufferSuppressed { transaction_id, .. }
            | Self::Rejected { transaction_id, .. }
            | Self::FeedbackCompleted { transaction_id, .. }
            | Self::BufferReleased { transaction_id, .. }
            | Self::GpuBufferRelease { transaction_id, .. }
            | Self::VrrDirectTiming { transaction_id, .. }
            | Self::VrrFrameTiming { transaction_id, .. }
            | Self::FrameTiming { transaction_id, .. } => Some(transaction_id),
        }
    }

    #[allow(dead_code)]
    pub(crate) const fn timestamp_ns(self) -> u64 {
        match self {
            Self::ContentObserved { timestamp_ns, .. }
            | Self::AcquireReady { timestamp_ns, .. }
            | Self::TransactionBuilt { timestamp_ns, .. }
            | Self::CursorEpochTransactionBuilt { timestamp_ns, .. }
            | Self::CursorEpochSubmitted { timestamp_ns, .. }
            | Self::RenderStarted { timestamp_ns, .. }
            | Self::RenderCompleted { timestamp_ns, .. }
            | Self::SceneIdentity { timestamp_ns, .. }
            | Self::PresentedTransition { timestamp_ns, .. }
            | Self::DirectIdentity { timestamp_ns, .. }
            | Self::TestOnlyStarted { timestamp_ns, .. }
            | Self::TestOnlyCompleted { timestamp_ns, .. }
            | Self::KmsSubmitStarted { timestamp_ns, .. }
            | Self::KmsSubmitReturned { timestamp_ns, .. }
            | Self::WorkerQueued { timestamp_ns, .. }
            | Self::PageflipPresented { timestamp_ns, .. }
            | Self::ImmediatePresented { timestamp_ns, .. }
            | Self::Superseded { timestamp_ns, .. }
            | Self::SameBufferSuppressed { timestamp_ns, .. }
            | Self::Rejected { timestamp_ns, .. }
            | Self::FeedbackCompleted { timestamp_ns, .. }
            | Self::BufferReleased { timestamp_ns, .. }
            | Self::GpuBufferRelease { timestamp_ns, .. }
            | Self::DirectAdmission { timestamp_ns, .. }
            | Self::TargetRejected { timestamp_ns, .. }
            | Self::VrrDirectTiming { timestamp_ns, .. }
            | Self::VrrFrameTiming { timestamp_ns, .. }
            | Self::FrameTiming { timestamp_ns, .. } => timestamp_ns,
        }
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PresentationTransactionSummary {
    pub(crate) observe_to_submit_ns: Option<u64>,
    pub(crate) submit_to_pageflip_ns: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PresentationTransactionTraceRecord {
    pub(crate) sequence: u128,
    pub(crate) process_id: u32,
    pub(crate) source_id: u128,
    pub(crate) event: PresentationTransactionEvent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TraceExportRecord {
    Event(PresentationTransactionTraceRecord),
    LostRange {
        process_id: u32,
        source_id: u128,
        from_sequence: u128,
        to_sequence: u128,
    },
}

#[derive(Debug)]
pub(crate) struct PresentationTransactionTraceRing {
    capacity: usize,
    events: VecDeque<PresentationTransactionTraceRecord>,
    process_id: u32,
    source_id: u128,
    next_sequence: u128,
    sequence_exhausted: bool,
    dropped: u64,
    enabled: bool,
    cursor_epoch_transactions: HashMap<OutputTransactionId, CursorEpochPresentationTrace>,
    cursor_epoch_transaction_order: VecDeque<OutputTransactionId>,
    cursor_epoch_transactions_dropped: u64,
}

#[derive(Debug, Clone, Copy)]
struct TraceDeltaPlan {
    first_retained: u128,
    offset: usize,
    event_count: usize,
    lost_from: Option<u128>,
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TraceExport {
    Unchanged,
    Append(Vec<TraceExportRecord>),
}

impl PresentationTransactionTraceRing {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            events: VecDeque::with_capacity(capacity),
            process_id: std::process::id(),
            source_id: next_trace_source_id(),
            next_sequence: 1,
            sequence_exhausted: false,
            dropped: 0,
            enabled: true,
            cursor_epoch_transactions: HashMap::with_capacity(capacity),
            cursor_epoch_transaction_order: VecDeque::with_capacity(capacity),
            cursor_epoch_transactions_dropped: 0,
        }
    }

    pub(crate) fn disabled(capacity: usize) -> Self {
        Self {
            capacity,
            events: VecDeque::new(),
            process_id: std::process::id(),
            source_id: 0,
            next_sequence: 1,
            sequence_exhausted: false,
            dropped: 0,
            enabled: false,
            cursor_epoch_transactions: HashMap::new(),
            cursor_epoch_transaction_order: VecDeque::new(),
            cursor_epoch_transactions_dropped: 0,
        }
    }

    pub(crate) fn from_env() -> Self {
        let cursor_trace_enabled = crate::pointer_debug::cursor_responsiveness_trace_enabled();
        let enabled = std::env::var("OBLIVION_ONE_PRESENTATION_TRACE")
            .is_ok_and(|value| matches!(value.as_str(), "1" | "true" | "on"))
            || cursor_trace_enabled;
        let capacity = std::env::var("OBLIVION_ONE_PRESENTATION_TRACE_CAPACITY")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(if cursor_trace_enabled { 65_536 } else { 4096 })
            .clamp(1, 65_536);
        if enabled {
            Self::new(capacity)
        } else {
            Self::disabled(capacity)
        }
    }

    pub(crate) fn push(&mut self, event: PresentationTransactionEvent) {
        if !self.enabled || self.capacity == 0 {
            if self.enabled {
                self.dropped = self.dropped.saturating_add(1);
            }
            return;
        }
        if self.sequence_exhausted {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        let record = PresentationTransactionTraceRecord {
            sequence: self.next_sequence,
            process_id: self.process_id,
            source_id: self.source_id,
            event,
        };
        if let Some(next_sequence) = self.next_sequence.checked_add(1) {
            self.next_sequence = next_sequence;
        } else {
            self.sequence_exhausted = true;
        }
        self.record_cursor_epoch_event(event);
        if self.events.len() == self.capacity {
            self.events.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        self.events.push_back(record);
    }

    pub(crate) fn record_target_rejected(
        &mut self,
        output_id: OutputId,
        timestamp_ns: u64,
        target: PresentationTarget,
        rejection: PresentationTargetRejection,
    ) {
        self.push(PresentationTransactionEvent::TargetRejected {
            output_id,
            timestamp_ns,
            target_sequence: target.sequence,
            target_clock_generation: target.clock_generation,
            target_presentation_ns: target.presentation_time.get(),
            earliest_feasible_sequence: target.selection_evidence().earliest_feasible_sequence,
            rejection,
        });
    }

    pub(crate) const fn enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) const fn source_identity(&self) -> (u32, u128) {
        (self.process_id, self.source_id)
    }

    pub(crate) fn len(&self) -> usize {
        self.events.len()
    }

    #[cfg(test)]
    pub(crate) fn retained_event_capacity(&self) -> usize {
        self.events.capacity()
    }

    pub(crate) const fn dropped(&self) -> u64 {
        self.dropped
    }

    pub(crate) fn cursor_epoch_transactions(
        &self,
    ) -> impl Iterator<Item = CursorEpochPresentationTrace> + '_ {
        self.cursor_epoch_transaction_order
            .iter()
            .filter_map(|transaction_id| {
                self.cursor_epoch_transactions.get(transaction_id).copied()
            })
    }

    pub(crate) fn record_cursor_pageflip_sequence(
        &mut self,
        transaction_id: OutputTransactionId,
        pageflip_sequence: u64,
    ) {
        if let Some(transaction) = self.cursor_epoch_transactions.get_mut(&transaction_id) {
            transaction
                .pageflip_sequence
                .get_or_insert(pageflip_sequence);
        }
    }

    pub(crate) const fn cursor_epoch_transactions_dropped(&self) -> u64 {
        self.cursor_epoch_transactions_dropped
    }

    fn record_cursor_epoch_event(&mut self, event: PresentationTransactionEvent) {
        match event {
            PresentationTransactionEvent::CursorEpochTransactionBuilt {
                output_id,
                cursor_epoch,
                transaction_id,
                timestamp_ns,
            } => {
                if !self.cursor_epoch_transactions.contains_key(&transaction_id) {
                    if self.cursor_epoch_transaction_order.len() == self.capacity
                        && let Some(evicted) = self.cursor_epoch_transaction_order.pop_front()
                    {
                        self.cursor_epoch_transactions.remove(&evicted);
                        self.cursor_epoch_transactions_dropped =
                            self.cursor_epoch_transactions_dropped.saturating_add(1);
                    }
                    self.cursor_epoch_transaction_order
                        .push_back(transaction_id);
                }
                self.cursor_epoch_transactions.insert(
                    transaction_id,
                    CursorEpochPresentationTrace {
                        output_id,
                        cursor_epoch,
                        transaction_id,
                        transaction_built_at_ns: timestamp_ns,
                        worker_queued_at_ns: None,
                        kms_submit_started_at_ns: None,
                        kms_submit_returned_at_ns: None,
                        pageflip_observed_at_ns: None,
                        pageflip_sequence: None,
                    },
                );
            }
            PresentationTransactionEvent::WorkerQueued {
                transaction_id,
                timestamp_ns,
            } => {
                if let Some(cursor_transaction) =
                    self.cursor_epoch_transactions.get_mut(&transaction_id)
                {
                    cursor_transaction
                        .worker_queued_at_ns
                        .get_or_insert(timestamp_ns);
                }
            }
            PresentationTransactionEvent::KmsSubmitStarted {
                transaction_id,
                timestamp_ns,
            } => {
                if let Some(cursor_transaction) =
                    self.cursor_epoch_transactions.get_mut(&transaction_id)
                {
                    cursor_transaction
                        .kms_submit_started_at_ns
                        .get_or_insert(timestamp_ns);
                }
            }
            PresentationTransactionEvent::KmsSubmitReturned {
                transaction_id,
                timestamp_ns,
            } => {
                if let Some(cursor_transaction) =
                    self.cursor_epoch_transactions.get_mut(&transaction_id)
                {
                    cursor_transaction
                        .kms_submit_returned_at_ns
                        .get_or_insert(timestamp_ns);
                }
            }
            PresentationTransactionEvent::PageflipPresented {
                transaction_id,
                timestamp_ns,
            } => {
                if let Some(cursor_transaction) =
                    self.cursor_epoch_transactions.get_mut(&transaction_id)
                {
                    cursor_transaction
                        .pageflip_observed_at_ns
                        .get_or_insert(timestamp_ns);
                }
            }
            _ => {}
        }
    }

    #[allow(dead_code)]
    pub(crate) fn summarize(
        &self,
        transaction_id: OutputTransactionId,
    ) -> Option<PresentationTransactionSummary> {
        let mut observed = None;
        let mut submitted = None;
        let mut presented = None;
        for record in self.events.iter().copied() {
            let event = record.event;
            if event.transaction_id() != Some(transaction_id) {
                continue;
            }
            match event {
                PresentationTransactionEvent::ContentObserved { timestamp_ns, .. } => {
                    observed.get_or_insert(timestamp_ns);
                }
                PresentationTransactionEvent::KmsSubmitReturned { timestamp_ns, .. } => {
                    submitted.get_or_insert(timestamp_ns);
                }
                PresentationTransactionEvent::PageflipPresented { timestamp_ns, .. } => {
                    presented.get_or_insert(timestamp_ns);
                }
                PresentationTransactionEvent::ImmediatePresented { timestamp_ns, .. } => {
                    presented.get_or_insert(timestamp_ns);
                }
                _ => {}
            }
        }
        (observed.is_some() || submitted.is_some() || presented.is_some()).then_some(
            PresentationTransactionSummary {
                observe_to_submit_ns: observed
                    .zip(submitted)
                    .map(|(start, end)| end.saturating_sub(start)),
                submit_to_pageflip_ns: submitted
                    .zip(presented)
                    .map(|(start, end)| end.saturating_sub(start)),
            },
        )
    }

    #[allow(dead_code)]
    pub(crate) fn events(&self) -> impl Iterator<Item = PresentationTransactionEvent> + '_ {
        self.events.iter().map(|record| record.event)
    }

    fn delta_plan(&self, previous: Option<u128>) -> Option<TraceDeltaPlan> {
        let Some(first_retained) = self.events.front().map(|record| record.sequence) else {
            return None;
        };
        let Some(last_retained) = self.events.back().map(|record| record.sequence) else {
            return None;
        };
        if previous.is_some_and(|sequence| sequence >= last_retained) {
            return None;
        }

        let first_requested = match previous {
            Some(sequence) => sequence.checked_add(1)?,
            None => 1,
        };
        let lost_from = (first_requested < first_retained).then_some(first_requested);
        let first_exported = first_requested.max(first_retained);
        let event_count = usize::try_from(last_retained - first_exported + 1)
            .unwrap_or(self.events.len())
            .min(self.events.len());

        Some(TraceDeltaPlan {
            first_retained,
            offset: usize::try_from(first_exported - first_retained).unwrap_or(usize::MAX),
            event_count,
            lost_from,
        })
    }

    pub(crate) fn append_delta_records(
        &self,
        previous: Option<u128>,
        records: &mut Vec<TraceExportRecord>,
    ) -> Option<u128> {
        let plan = self.delta_plan(previous)?;
        let loss_records = usize::from(plan.lost_from.is_some());
        let available = records.capacity().saturating_sub(records.len());
        if available <= loss_records {
            return None;
        }
        let event_count = plan.event_count.min(available - loss_records);
        if event_count == 0 {
            return None;
        }
        if let Some(from_sequence) = plan.lost_from {
            records.push(TraceExportRecord::LostRange {
                process_id: self.process_id,
                source_id: self.source_id,
                from_sequence,
                to_sequence: plan.first_retained - 1,
            });
        }
        for offset in plan.offset..plan.offset + event_count {
            if let Some(record) = self.events.get(offset) {
                records.push(TraceExportRecord::Event(*record));
            }
        }
        records.last().and_then(|record| match record {
            TraceExportRecord::Event(record) => Some(record.sequence),
            TraceExportRecord::LostRange { .. } => None,
        })
    }

    #[cfg(test)]
    pub(crate) fn export_delta(&self, previous: Option<u128>) -> TraceExport {
        let Some(plan) = self.delta_plan(previous) else {
            return TraceExport::Unchanged;
        };
        let mut records =
            Vec::with_capacity(plan.event_count + usize::from(plan.lost_from.is_some()));
        let sequence = self.append_delta_records(previous, &mut records);
        debug_assert_eq!(sequence, self.latest_sequence());
        TraceExport::Append(records)
    }

    pub(crate) fn latest_sequence(&self) -> Option<u128> {
        self.events.back().map(|record| record.sequence)
    }

    #[cfg(test)]
    pub(crate) fn export_cursor(&self) -> Option<u128> {
        self.latest_sequence()
    }

    #[cfg(test)]
    pub(crate) fn export_jsonl(&self) -> String {
        let records = match self.export_delta(None) {
            TraceExport::Unchanged => return String::new(),
            TraceExport::Append(records) => records,
        };
        let mut output = String::new();
        for record in records {
            append_trace_record_jsonl(&mut output, record);
        }
        output
    }
}

pub(crate) fn append_trace_record_jsonl(output: &mut String, record: TraceExportRecord) {
    match record {
        TraceExportRecord::LostRange {
            process_id,
            source_id,
            from_sequence,
            to_sequence,
        } => {
            let _ = writeln!(
                output,
                "{{\"schema_version\":1,\"record\":\"loss\",\"source\":\"native_reactor\",\"process_id\":{},\"source_id\":{},\"from_sequence\":{},\"to_sequence\":{},\"reason\":\"retention_overwrite\"}}",
                process_id, source_id, from_sequence, to_sequence,
            );
        }
        TraceExportRecord::Event(record) => append_event_jsonl(output, record),
    }
}

fn append_event_jsonl(output: &mut String, record: PresentationTransactionTraceRecord) {
    let event = record.event;
    let optional = |value: Option<u64>| value.map_or("null".to_owned(), |v| v.to_string());
    match event {
        PresentationTransactionEvent::CursorEpochTransactionBuilt {
            output_id,
            cursor_epoch,
            transaction_id,
            timestamp_ns,
        } => {
            let _ = writeln!(
                output,
                "{{\"schema_version\":1,\"record\":\"event\",\"source\":\"native_reactor\",\"process_id\":{},\"source_id\":{},\"sequence\":{},\"event\":\"{}\",\"output_id\":{},\"cursor_epoch\":{},\"transaction_id\":{},\"timestamp_clock\":\"CLOCK_MONOTONIC\",\"timestamp_ns\":{}}}",
                record.process_id,
                record.source_id,
                record.sequence,
                event.name(),
                output_id.get(),
                cursor_epoch,
                transaction_id.get(),
                timestamp_ns,
            );
        }
        PresentationTransactionEvent::CursorEpochSubmitted {
            transaction_id, output_id, planned_epoch, submitted_epoch, motion_revision, hardware_visible,
            carrier_transaction_id, submit_started_ns, queued_at_ns, timestamp_ns,
        } => {
            let _ = writeln!(output,
                "{{\"schema_version\":1,\"record\":\"event\",\"source\":\"native_reactor\",\"process_id\":{},\"source_id\":{},\"sequence\":{},\"event\":\"{}\",\"output_id\":{},\"transaction_id\":{},\"planned_epoch\":{},\"submitted_epoch\":{},\"motion_revision\":{},\"hardware_visible\":{},\"carrier_transaction_id\":{},\"submit_started_ns\":{},\"queued_at_ns\":{},\"timestamp_clock\":\"CLOCK_MONOTONIC\",\"timestamp_ns\":{}}}",
                record.process_id, record.source_id, record.sequence, event.name(),
                output_id.get(), transaction_id.get(), planned_epoch, submitted_epoch,
                motion_revision, hardware_visible, carrier_transaction_id.get(), submit_started_ns, queued_at_ns,
                timestamp_ns);
        }
        PresentationTransactionEvent::TargetRejected {
            output_id,
            timestamp_ns,
            target_sequence,
            target_clock_generation,
            target_presentation_ns,
            earliest_feasible_sequence,
            rejection,
        } => {
            let (reason, earliest_submit, deadline) = rejection.fields();
            let _ = writeln!(
                output,
                "{{\"schema_version\":1,\"record\":\"event\",\"source\":\"native_reactor\",\"process_id\":{},\"source_id\":{},\"sequence\":{},\"event\":\"{}\",\"output_id\":{},\"timestamp_clock\":\"CLOCK_MONOTONIC\",\"timestamp_ns\":{},\"target_sequence\":{},\"target_clock_generation\":{},\"target_presentation_ns\":{},\"earliest_feasible_sequence\":{},\"reason\":\"{}\",\"earliest_submit_ns\":{},\"commit_complete_deadline_ns\":{}}}",
                record.process_id,
                record.source_id,
                record.sequence,
                event.name(),
                output_id.get(),
                timestamp_ns,
                target_sequence,
                target_clock_generation,
                target_presentation_ns,
                earliest_feasible_sequence,
                reason,
                optional(earliest_submit),
                optional(deadline),
            );
        }
        PresentationTransactionEvent::DirectAdmission {
            timestamp_ns,
            snapshot,
            stage,
            reason,
        } => {
            let _ = writeln!(
                output,
                "{{\"schema_version\":1,\"record\":\"event\",\"source\":\"native_reactor\",\"process_id\":{},\"source_id\":{},\"sequence\":{},\"event\":\"direct_admission\",\"output_id\":{},\"timestamp_clock\":\"CLOCK_MONOTONIC\",\"timestamp_ns\":{},\"stage\":\"{}\",\"reason\":\"{}\",\"scene_generation\":{},\"surface_id\":{},\"content_epoch\":{},\"scene_blocker\":{},\"scheduler\":\"{:?}\",\"candidate_changed\":{},\"candidate_eligible\":{},\"cursor_compatible\":{},\"atomic_pending\":{},\"scene_changed\":{},\"composition_required\":{}}}",
                record.process_id,
                record.source_id,
                record.sequence,
                snapshot.output_id.get(),
                timestamp_ns,
                stage,
                reason,
                snapshot.scene_generation,
                optional(snapshot.surface_id.map(u64::from)),
                optional(snapshot.content_epoch),
                snapshot
                    .scene_blocker
                    .map_or("null".to_owned(), |name| format!("\"{name}\"")),
                snapshot.scheduler,
                snapshot.candidate_changed,
                snapshot.candidate_eligible,
                snapshot.cursor_compatible,
                snapshot.atomic_pending,
                snapshot.scene_changed,
                snapshot.composition_required,
            );
        }
        PresentationTransactionEvent::GpuBufferRelease {
            transaction_id,
            timestamp_ns,
            fence_signal_ns,
            obligations_completed,
        } => {
            let _ = writeln!(
                output,
                "{{\"schema_version\":1,\"record\":\"event\",\"source\":\"native_reactor\",\"process_id\":{},\"source_id\":{},\"sequence\":{},\"event\":\"{}\",\"transaction_id\":{},\"timestamp_clock\":\"CLOCK_MONOTONIC\",\"timestamp_ns\":{},\"fence_signal_ns\":{},\"obligations_completed\":{}}}",
                record.process_id,
                record.source_id,
                record.sequence,
                event.name(),
                transaction_id.get(),
                timestamp_ns,
                optional(fence_signal_ns),
                obligations_completed,
            );
        }
        PresentationTransactionEvent::VrrDirectTiming {
            output_id,
            transaction_id,
            timestamp_ns,
            frame_id,
            anchor_ns,
            earliest_present_ns,
            preferred_present_ns,
            submit_started_ns,
            submit_returned_ns,
            pageflip_uncertainty_ns,
            reserved_sequence,
            actual_sequence,
            clock_generation,
            physical_valid,
        } => {
            let _ = writeln!(
                output,
                "{{\"schema_version\":1,\"record\":\"event\",\"source\":\"native_reactor\",\"process_id\":{},\"source_id\":{},\"sequence\":{},\"event\":\"{}\",\"output_id\":{},\"transaction_id\":{},\"timestamp_clock\":\"CLOCK_MONOTONIC\",\"timestamp_ns\":{},\"frame_id\":{},\"anchor_ns\":{},\"earliest_present_ns\":{},\"preferred_present_ns\":{},\"submit_started_ns\":{},\"submit_returned_ns\":{},\"pageflip_uncertainty_ns\":{},\"reserved_sequence\":{},\"actual_sequence\":{},\"clock_generation\":{},\"physical_valid\":{}}}",
                record.process_id,
                record.source_id,
                record.sequence,
                event.name(),
                output_id.get(),
                transaction_id.get(),
                timestamp_ns,
                frame_id,
                anchor_ns,
                earliest_present_ns,
                preferred_present_ns,
                submit_started_ns,
                submit_returned_ns,
                optional(pageflip_uncertainty_ns),
                reserved_sequence,
                actual_sequence,
                clock_generation,
                physical_valid,
            );
        }
        PresentationTransactionEvent::VrrFrameTiming {
            output_id,
            transaction_id,
            timestamp_ns,
            frame_id,
            composite_started_ns,
            rendered_at_ns,
            fence_signal_ns,
            fence_exact,
            worker_queued_ns,
            submit_started_ns,
            submit_returned_ns,
            anchor_ns,
            earliest_present_ns,
            preferred_present_ns,
            pageflip_uncertainty_ns,
            physical_valid,
            prepared_with_overlap,
        } => {
            let _ = writeln!(
                output,
                "{{\"schema_version\":1,\"record\":\"event\",\"source\":\"native_reactor\",\"process_id\":{},\"source_id\":{},\"sequence\":{},\"event\":\"{}\",\"output_id\":{},\"transaction_id\":{},\"timestamp_clock\":\"CLOCK_MONOTONIC\",\"timestamp_ns\":{},\"frame_id\":{},\"composite_started_ns\":{},\"rendered_at_ns\":{},\"fence_signal_ns\":{},\"fence_exact\":{},\"worker_queued_ns\":{},\"submit_started_ns\":{},\"submit_returned_ns\":{},\"anchor_ns\":{},\"earliest_present_ns\":{},\"preferred_present_ns\":{},\"pageflip_uncertainty_ns\":{},\"physical_valid\":{},\"prepared_with_overlap\":{}}}",
                record.process_id,
                record.source_id,
                record.sequence,
                event.name(),
                output_id.get(),
                transaction_id.get(),
                timestamp_ns,
                frame_id,
                composite_started_ns,
                rendered_at_ns,
                optional(fence_signal_ns),
                fence_exact,
                optional(worker_queued_ns),
                submit_started_ns,
                submit_returned_ns,
                anchor_ns,
                earliest_present_ns,
                preferred_present_ns,
                optional(pageflip_uncertainty_ns),
                physical_valid,
                prepared_with_overlap,
            );
        }
        PresentationTransactionEvent::FrameTiming {
            output_id,
            transaction_id,
            timestamp_ns,
            frame_id,
            composite_started_ns,
            rendered_at_ns,
            fence_signal_ns,
            fence_exact,
            worker_queued_ns,
            target_sequence,
            target_clock_generation,
            actual_sequence,
            target_presentation_ns,
            render_start_deadline_ns,
            future_primary_credit,
            selected_total_ns,
            submit_not_before_ns,
            commit_complete_deadline_ns,
            worker_wake_at_ns,
            deferred_authority_observed_ns,
            deferred_bound_committed_ns,
            deferred_binding_origin,
            admission_desired_credit,
            admission_used_extra_credit,
            admission_overlap_required_ns,
            deadline_outcome,
        } => {
            let _ = writeln!(
                output,
                "{{\"schema_version\":1,\"record\":\"event\",\"source\":\"native_reactor\",\"process_id\":{},\"source_id\":{},\"sequence\":{},\"event\":\"{}\",\"output_id\":{},\"transaction_id\":{},\"timestamp_clock\":\"CLOCK_MONOTONIC\",\"timestamp_ns\":{},\"frame_id\":{},\"composite_started_ns\":{},\"rendered_at_ns\":{},\"fence_signal_ns\":{},\"fence_exact\":{},\"worker_queued_ns\":{},\"target_sequence\":{},\"target_clock_generation\":{},\"actual_sequence\":{},\"target_presentation_ns\":{},\"render_start_deadline_ns\":{},\"future_primary_credit\":{},\"selected_total_ns\":{},\"submit_not_before_ns\":{},\"commit_complete_deadline_ns\":{},\"worker_wake_at_ns\":{},\"deferred_authority_observed_ns\":{},\"deferred_bound_committed_ns\":{},\"deferred_binding_origin\":{},\"admission_desired_credit\":{},\"admission_used_extra_credit\":{},\"admission_overlap_required_ns\":{},\"deadline_outcome\":{}}}",
                record.process_id,
                record.source_id,
                record.sequence,
                event.name(),
                output_id.get(),
                transaction_id.get(),
                timestamp_ns,
                frame_id,
                composite_started_ns,
                rendered_at_ns,
                optional(fence_signal_ns),
                fence_exact,
                optional(worker_queued_ns),
                target_sequence,
                target_clock_generation,
                actual_sequence,
                target_presentation_ns,
                render_start_deadline_ns,
                future_primary_credit,
                selected_total_ns,
                submit_not_before_ns,
                commit_complete_deadline_ns,
                worker_wake_at_ns,
                optional(deferred_authority_observed_ns),
                optional(deferred_bound_committed_ns),
                serde_json::to_string(&deferred_binding_origin).expect("trace string"),
                optional(admission_desired_credit.map(u64::from)),
                admission_used_extra_credit.map_or("null", |used| if used { "true" } else { "false" }),
                optional(admission_overlap_required_ns),
                serde_json::to_string(&deadline_outcome).expect("trace string"),
            );
        }
        _ => {
            let _ = writeln!(
                output,
                "{{\"schema_version\":1,\"record\":\"event\",\"source\":\"native_reactor\",\"process_id\":{},\"source_id\":{},\"sequence\":{},\"event\":\"{}\",\"transaction_id\":{},\"timestamp_clock\":\"CLOCK_MONOTONIC\",\"timestamp_ns\":{}}}",
                record.process_id,
                record.source_id,
                record.sequence,
                event.name(),
                event.transaction_id().expect("transaction event").get(),
                event.timestamp_ns(),
            );
        }
    }
}

fn next_trace_source_id() -> u128 {
    let sequence = NEXT_TRACE_SOURCE_ID.fetch_add(1, Ordering::Relaxed);
    let nonce = *TRACE_SOURCE_NONCE.get_or_init(random_trace_source_nonce);
    let source_id = nonce ^ ((u128::from(std::process::id()) << 64) | u128::from(sequence));
    source_id.max(1)
}

fn random_trace_source_nonce() -> u128 {
    let mut bytes = [0; 16];
    if File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok()
    {
        let source_id = u128::from_ne_bytes(bytes);
        if source_id != 0 {
            return source_id;
        }
    }

    let monotonic_seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    (u128::from(std::process::id()) << 96) ^ (monotonic_seed << 32)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TimingSummary {
    pub(crate) count: u64,
    pub(crate) total_ns: u64,
    pub(crate) last_ns: u64,
    pub(crate) max_ns: u64,
    pub(crate) buckets: [u64; 8],
}

impl TimingSummary {
    pub(crate) fn record(&mut self, elapsed_ns: u64) {
        self.count = self.count.saturating_add(1);
        self.total_ns = self.total_ns.saturating_add(elapsed_ns);
        self.last_ns = elapsed_ns;
        self.max_ns = self.max_ns.max(elapsed_ns);
        let bucket = HISTOGRAM_BUCKETS_NS
            .iter()
            .position(|limit| elapsed_ns <= *limit)
            .unwrap_or(HISTOGRAM_BUCKETS_NS.len() - 1);
        self.buckets[bucket] = self.buckets[bucket].saturating_add(1);
    }

    pub(crate) fn percentile_ns(&self, percentile: u8) -> u64 {
        if self.count == 0 {
            return 0;
        }
        let percentile = u64::from(percentile.clamp(1, 100));
        let rank = self.count.saturating_mul(percentile).saturating_add(99) / 100;
        let mut seen = 0u64;
        for (index, count) in self.buckets.iter().copied().enumerate() {
            seen = seen.saturating_add(count);
            if seen >= rank {
                return HISTOGRAM_BUCKETS_NS[index];
            }
        }
        HISTOGRAM_BUCKETS_NS[HISTOGRAM_BUCKETS_NS.len() - 1]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::core::OutputId;
    use oblivion_one::native::presentation_deadline::PresentationTarget;
    use std::num::NonZeroU64;

    fn event(timestamp_ns: u64) -> PresentationTransactionEvent {
        PresentationTransactionEvent::ContentObserved {
            transaction_id: OutputTransactionId::new(NonZeroU64::new(1).unwrap()),
            timestamp_ns,
        }
    }

    fn transaction_id(value: u64) -> OutputTransactionId {
        OutputTransactionId::new(NonZeroU64::new(value).unwrap())
    }

    fn cursor_epoch_event(
        transaction_id: OutputTransactionId,
        cursor_epoch: u64,
    ) -> PresentationTransactionEvent {
        PresentationTransactionEvent::CursorEpochTransactionBuilt {
            output_id: OutputId::from_raw(1).unwrap(),
            cursor_epoch,
            transaction_id,
            timestamp_ns: cursor_epoch * 10,
        }
    }

    #[test]
    fn cursor_epoch_history_is_bounded_and_tracks_only_cursor_transactions() {
        let mut ring = PresentationTransactionTraceRing::new(2);
        let first = transaction_id(1);
        let second = transaction_id(2);
        let third = transaction_id(3);
        ring.push(cursor_epoch_event(first, 1));
        ring.push(cursor_epoch_event(second, 2));
        ring.push(cursor_epoch_event(third, 3));
        ring.push(PresentationTransactionEvent::KmsSubmitStarted {
            transaction_id: third,
            timestamp_ns: 31,
        });

        let retained = ring.cursor_epoch_transactions().collect::<Vec<_>>();
        assert_eq!(retained.len(), 2);
        assert_eq!(retained[0].transaction_id, second);
        assert_eq!(retained[1].transaction_id, third);
        assert_eq!(retained[1].kms_submit_started_at_ns, Some(31));
        assert_eq!(ring.cursor_epoch_transactions_dropped(), 1);
    }

    #[test]
    fn disabled_trace_does_not_allocate_event_or_cursor_histories() {
        let ring = PresentationTransactionTraceRing::disabled(128);
        assert_eq!(ring.events.capacity(), 0);
        assert_eq!(ring.cursor_epoch_transactions.capacity(), 0);
        assert_eq!(ring.cursor_epoch_transaction_order.capacity(), 0);
        assert_eq!(ring.source_identity().1, 0);
    }

    #[test]
    fn enabled_trace_sources_have_distinct_identities() {
        let first = PresentationTransactionTraceRing::new(8);
        let second = PresentationTransactionTraceRing::new(8);
        assert_ne!(first.source_identity(), second.source_identity());
    }

    #[test]
    fn unchanged_trace_does_not_rewrite_history() {
        let mut ring = PresentationTransactionTraceRing::new(4);
        ring.push(event(1));
        let cursor = ring.export_cursor();
        assert_eq!(ring.export_delta(cursor), TraceExport::Unchanged);
    }

    #[test]
    fn new_events_export_as_append_only_jsonl() {
        let mut ring = PresentationTransactionTraceRing::new(4);
        ring.push(event(1));
        let cursor = ring.export_cursor();
        ring.push(event(2));
        let TraceExport::Append(delta) = ring.export_delta(cursor) else {
            panic!("expected append-only export");
        };
        assert_eq!(delta.len(), 1);
        let mut serialized = String::new();
        append_trace_record_jsonl(&mut serialized, delta[0]);
        assert!(serialized.contains("\"timestamp_ns\":2"));
        assert!(serialized.contains("\"timestamp_clock\":\"CLOCK_MONOTONIC\""));
        assert!(!serialized.contains("\"timestamp_ns\":1"));
    }

    #[test]
    fn accepted_cursor_epoch_exports_actual_motion_and_carrier_identity() {
        let mut ring = PresentationTransactionTraceRing::new(4);
        let cursor = ring.export_cursor();
        ring.push(PresentationTransactionEvent::CursorEpochSubmitted {
            transaction_id: transaction_id(1),
            output_id: OutputId::from_raw(1).unwrap(),
            planned_epoch: 10,
            submitted_epoch: 12,
            motion_revision: 7,
            hardware_visible: true,
            carrier_transaction_id: transaction_id(2),
            submit_started_ns: 100,
            queued_at_ns: 80,
            timestamp_ns: 120,
        });
        let TraceExport::Append(delta) = ring.export_delta(cursor) else {
            panic!("expected cursor submission");
        };
        let mut serialized = String::new();
        append_trace_record_jsonl(&mut serialized, delta[0]);
        let value: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(value["event"], "cursor_epoch_submitted");
        assert_eq!(value["planned_epoch"], 10);
        assert_eq!(value["submitted_epoch"], 12);
        assert_eq!(value["motion_revision"], 7);
        assert_eq!(value["hardware_visible"], true);
        assert_eq!(value["carrier_transaction_id"], 2);
        assert_eq!(value["submit_started_ns"], 100);
        assert_eq!(value["queued_at_ns"], 80);
    }

    #[test]
    fn target_rejection_exports_without_fabricating_a_transaction_id() {
        use crate::native_output::presentation::kms_timing::KmsSubmitWindow;
        use oblivion_one::native::presentation_deadline::{
            MonotonicTimestampNs, PresentationDeadlinePlanner,
        };
        use std::time::Duration;

        let mut ring = PresentationTransactionTraceRing::new(4);
        let cursor = ring.export_cursor();
        let planner = PresentationDeadlinePlanner::new(Duration::from_millis(6));
        let target = planner
            .reactive_target(
                MonotonicTimestampNs::new(1_000_000),
                Duration::from_millis(2),
            )
            .unwrap();
        ring.record_target_rejected(
            OutputId::from_raw(5).unwrap(),
            1_000_000,
            target,
            PresentationTargetRejection::RenderSubmitWindow(
                KmsSubmitWindow::try_new(6_000_000, 5_900_000, 100_000, 200_000).unwrap_err(),
            ),
        );
        let TraceExport::Append(delta) = ring.export_delta(cursor) else {
            panic!("expected append-only export");
        };
        let mut serialized = String::new();
        append_trace_record_jsonl(&mut serialized, delta[0]);
        let value: serde_json::Value = serde_json::from_str(serialized.trim()).unwrap();
        assert_eq!(value["event"], "target_rejected");
        assert_eq!(value["reason"], "render_submit_window");
        assert_eq!(value["earliest_submit_ns"], 5_900_000);
        assert_eq!(value["commit_complete_deadline_ns"], 5_800_000);
        assert_eq!(value["output_id"], 5);
        assert_eq!(value["target_sequence"], target.sequence);
        assert_eq!(value["target_clock_generation"], target.clock_generation);
        assert_eq!(
            value["target_presentation_ns"],
            target.presentation_time.get()
        );
        assert!(value.get("transaction_id").is_none());
    }

    #[test]
    fn gpu_buffer_release_is_joinable_to_the_presentation_transaction() {
        let transaction_id = OutputTransactionId::new(NonZeroU64::new(7).unwrap());
        let mut ring = PresentationTransactionTraceRing::new(4);
        let cursor = ring.export_cursor();
        ring.push(PresentationTransactionEvent::GpuBufferRelease {
            transaction_id,
            timestamp_ns: 10_000,
            fence_signal_ns: Some(9_000),
            obligations_completed: 2,
        });
        let TraceExport::Append(delta) = ring.export_delta(cursor) else {
            panic!("expected append-only export");
        };
        let mut serialized = String::new();
        append_trace_record_jsonl(&mut serialized, delta[0]);
        let value: serde_json::Value = serde_json::from_str(serialized.trim()).unwrap();
        assert_eq!(value["event"], "gpu_buffer_release");
        assert_eq!(value["transaction_id"], transaction_id.get());
        assert_eq!(value["timestamp_ns"], 10_000);
        assert_eq!(value["fence_signal_ns"], 9_000);
        assert_eq!(value["obligations_completed"], 2);
    }

    #[test]
    fn direct_admission_exports_pretransaction_evidence() {
        use oblivion_one::native::scheduler::SchedulerDecision;
        let mut ring = PresentationTransactionTraceRing::new(4);
        let snapshot = DirectAdmissionTrace {
            output_id: OutputId::from_raw(1).unwrap(),
            scene_generation: 14,
            surface_id: Some(22),
            content_epoch: None,
            scene_blocker: Some("pending_or_unpublished_work"),
            scheduler: SchedulerDecision::Render,
            candidate_changed: false,
            candidate_eligible: false,
            cursor_compatible: true,
            atomic_pending: false,
            scene_changed: true,
            composition_required: false,
        };
        let event = PresentationTransactionEvent::DirectAdmission {
            timestamp_ns: 100,
            snapshot,
            stage: "render_gate",
            reason: "scene_ineligible",
        };
        assert_eq!(event.transaction_id(), None);
        ring.push(event);
        ring.push(PresentationTransactionEvent::DirectAdmission {
            timestamp_ns: 101,
            snapshot: DirectAdmissionTrace {
                scene_blocker: None,
                ..snapshot
            },
            stage: "timing",
            reason: "submit_window_rejected",
        });
        let values: Vec<serde_json::Value> = ring
            .export_jsonl()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(values.len(), 2);
        assert_eq!(values[0]["event"], "direct_admission");
        assert_eq!(values[0]["surface_id"], 22);
        assert_eq!(values[0]["scene_blocker"], "pending_or_unpublished_work");
        assert_eq!(values[0]["scheduler"], "Render");
        assert_eq!(values[0]["candidate_eligible"], false);
        assert_eq!(values[0]["scene_generation"], 14);
        assert!(values[0]["content_epoch"].is_null());
        assert!(values[0].get("transaction_id").is_none());
        assert!(values[1]["scene_blocker"].is_null());
        assert_eq!(values[1]["reason"], "submit_window_rejected");
    }

    #[test]
    fn vrr_direct_timing_exports_exact_opportunity_without_compositor_fence() {
        let mut ring = PresentationTransactionTraceRing::new(4);
        ring.push(PresentationTransactionEvent::VrrDirectTiming {
            output_id: OutputId::from_raw(5).unwrap(),
            transaction_id: OutputTransactionId::new(NonZeroU64::new(7).unwrap()),
            timestamp_ns: 9000,
            frame_id: 3,
            anchor_ns: 1000,
            earliest_present_ns: 7000,
            preferred_present_ns: 8000,
            submit_started_ns: 5000,
            submit_returned_ns: 5200,
            pageflip_uncertainty_ns: Some(100),
            reserved_sequence: 12,
            actual_sequence: 12,
            clock_generation: 4,
            physical_valid: true,
        });
        let values: Vec<serde_json::Value> = ring
            .export_jsonl()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(values.len(), 1);
        let value = &values[0];
        assert_eq!(value["event"], "vrr_direct_timing");
        assert_eq!(value["transaction_id"], 7);
        assert_eq!(value["anchor_ns"], 1000);
        assert_eq!(value["reserved_sequence"], 12);
        assert_eq!(value["actual_sequence"], 12);
        assert_eq!(value["clock_generation"], 4);
        assert_eq!(value["physical_valid"], true);
        assert_eq!(value["pageflip_uncertainty_ns"], 100);
        assert!(value.get("fence_signal_ns").is_none());
        assert!(value.get("target_presentation_ns").is_none());
    }

    #[test]
    fn vrr_frame_timing_exports_fence_and_physical_evidence_without_fixed_targets() {
        let mut ring = PresentationTransactionTraceRing::new(4);
        for (signal, exact, uncertainty, valid) in [
            (Some(4_000), true, Some(1_000), true),
            (Some(4_100), false, Some(1_000), true),
            (None, false, None, false),
        ] {
            ring.push(PresentationTransactionEvent::VrrFrameTiming {
                output_id: OutputId::from_raw(5).unwrap(),
                transaction_id: OutputTransactionId::new(NonZeroU64::new(7).unwrap()),
                timestamp_ns: 9_000,
                frame_id: 3,
                composite_started_ns: 1_000,
                rendered_at_ns: 3_500,
                fence_signal_ns: signal,
                fence_exact: exact,
                worker_queued_ns: Some(3_600),
                submit_started_ns: 3_700,
                submit_returned_ns: 3_800,
                anchor_ns: 3_000,
                earliest_present_ns: 8_000,
                preferred_present_ns: 8_100,
                pageflip_uncertainty_ns: uncertainty,
                physical_valid: valid,
                prepared_with_overlap: true,
            });
        }
        let serialized = ring.export_jsonl();
        let records: Vec<serde_json::Value> = serialized
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 3);
        for record in &records {
            assert_eq!(record["event"], "vrr_frame_timing");
            assert_eq!(record["transaction_id"], 7);
            assert_eq!(record["output_id"], 5);
            assert_eq!(record["timestamp_ns"], 9_000);
            assert_eq!(record["submit_returned_ns"], 3_800);
            assert_eq!(record["anchor_ns"], 3_000);
            assert_eq!(record["earliest_present_ns"], 8_000);
            assert_eq!(record["prepared_with_overlap"], true);
            assert!(record.get("target_sequence").is_none());
            assert!(record.get("render_start_deadline_ns").is_none());
        }
        assert_eq!(records[0]["fence_signal_ns"], 4_000);
        assert_eq!(records[0]["fence_exact"], true);
        assert_eq!(records[0]["pageflip_uncertainty_ns"], 1_000);
        assert_eq!(records[0]["physical_valid"], true);
        assert_eq!(records[1]["fence_signal_ns"], 4_100);
        assert_eq!(records[1]["fence_exact"], false);
        assert!(records[2]["fence_signal_ns"].is_null());
        assert!(records[2]["pageflip_uncertainty_ns"].is_null());
        assert_eq!(records[2]["physical_valid"], false);
    }

    #[test]
    fn frame_timing_exports_scheduling_fields() {
        let mut ring = PresentationTransactionTraceRing::new(4);
        let cursor = ring.export_cursor();
        ring.push(PresentationTransactionEvent::FrameTiming {
            output_id: OutputId::from_raw(5).unwrap(),
            transaction_id: OutputTransactionId::new(NonZeroU64::new(7).unwrap()),
            timestamp_ns: 9_000,
            frame_id: 3,
            composite_started_ns: 1_000,
            rendered_at_ns: 3_500,
            fence_signal_ns: Some(4_000),
            fence_exact: true,
            worker_queued_ns: None,
            target_sequence: 11,
            target_clock_generation: 6,
            actual_sequence: 12,
            target_presentation_ns: 8_000,
            render_start_deadline_ns: 900,
            future_primary_credit: 2,
            selected_total_ns: 7_100,
            submit_not_before_ns: 4_500,
            commit_complete_deadline_ns: 7_500,
            worker_wake_at_ns: 7_000,
            deferred_authority_observed_ns: Some(4_200),
            deferred_bound_committed_ns: Some(4_300),
            deferred_binding_origin: Some("predecessor_pageflip"),
            admission_desired_credit: Some(1),
            admission_used_extra_credit: Some(false),
            admission_overlap_required_ns: None,
            deadline_outcome: Some("kms_dispatch_miss"),
        });
        let TraceExport::Append(delta) = ring.export_delta(cursor) else {
            panic!("expected append-only export");
        };
        let mut serialized = String::new();
        append_trace_record_jsonl(&mut serialized, delta[0]);
        let value: serde_json::Value = serde_json::from_str(serialized.trim()).unwrap();
        assert_eq!(value["event"], "frame_timing");
        assert_eq!(value["transaction_id"], 7);
        assert_eq!(value["timestamp_ns"], 9_000);
        assert_eq!(value["fence_signal_ns"], 4_000);
        assert_eq!(value["rendered_at_ns"], 3_500);
        assert_eq!(value["fence_exact"], true);
        assert!(value["worker_queued_ns"].is_null());
        assert_eq!(value["target_sequence"], 11);
        assert_eq!(value["target_clock_generation"], 6);
        assert_eq!(value["actual_sequence"], 12);
        assert_eq!(value["render_start_deadline_ns"], 900);
        assert_eq!(value["future_primary_credit"], 2);
        assert_eq!(value["selected_total_ns"], 7_100);
        assert_eq!(value["submit_not_before_ns"], 4_500);
        assert_eq!(value["commit_complete_deadline_ns"], 7_500);
        assert_eq!(value["worker_wake_at_ns"], 7_000);
        assert_eq!(value["deferred_authority_observed_ns"], 4_200);
        assert_eq!(value["deferred_bound_committed_ns"], 4_300);
        assert_eq!(value["deferred_binding_origin"], "predecessor_pageflip");
        assert_eq!(value["admission_desired_credit"], 1);
        assert_eq!(value["admission_used_extra_credit"], false);
        assert!(value["admission_overlap_required_ns"].is_null());
        assert_eq!(value["deadline_outcome"], "kms_dispatch_miss");
    }

    #[test]
    fn multiple_new_events_export_in_chronological_order() {
        let mut ring = PresentationTransactionTraceRing::new(8);
        ring.push(event(1));
        let cursor = ring.export_cursor();
        ring.push(event(2));
        ring.push(event(3));
        ring.push(event(4));

        let TraceExport::Append(delta) = ring.export_delta(cursor) else {
            panic!("expected append-only export");
        };
        assert_eq!(delta.len(), 3);
        let serialized = delta
            .iter()
            .copied()
            .map(|record| {
                let mut line = String::new();
                append_trace_record_jsonl(&mut line, record);
                line
            })
            .collect::<String>();
        let timestamp_2 = serialized.find("\"timestamp_ns\":2").unwrap();
        let timestamp_3 = serialized.find("\"timestamp_ns\":3").unwrap();
        let timestamp_4 = serialized.find("\"timestamp_ns\":4").unwrap();
        assert!(timestamp_2 < timestamp_3);
        assert!(timestamp_3 < timestamp_4);
        assert!(!serialized.contains("\"timestamp_ns\":1"));
    }

    #[test]
    fn large_exported_history_does_not_expand_a_new_event_delta() {
        let mut ring = PresentationTransactionTraceRing::new(1024);
        for timestamp in 0..512 {
            ring.push(event(timestamp));
        }
        let cursor = ring.export_cursor();
        ring.push(event(512));

        let TraceExport::Append(delta) = ring.export_delta(cursor) else {
            panic!("expected append-only export");
        };
        assert_eq!(delta.len(), 1);
        let mut serialized = String::new();
        append_trace_record_jsonl(&mut serialized, delta[0]);
        assert!(serialized.contains("\"timestamp_ns\":512"));
        assert!(!serialized.contains("\"timestamp_ns\":511"));
    }

    #[test]
    fn ring_overwrite_exports_only_new_events_and_explicit_loss_ranges() {
        let mut ring = PresentationTransactionTraceRing::new(1);
        ring.push(event(1));
        let cursor = ring.export_cursor();
        ring.push(event(2));
        ring.push(event(3));
        let TraceExport::Append(delta) = ring.export_delta(cursor) else {
            panic!("expected an incremental export after a ring overwrite");
        };

        assert_eq!(delta.len(), 2);
        assert!(delta.capacity() <= 2);
        let mut serialized = String::new();
        for record in delta {
            append_trace_record_jsonl(&mut serialized, record);
        }
        assert_eq!(serialized.lines().count(), 2);
        assert!(serialized.contains("\"record\":\"loss\""));
        assert!(serialized.contains("\"from_sequence\":2"));
        assert!(serialized.contains("\"to_sequence\":2"));
        assert!(serialized.contains("\"sequence\":3"));
        assert!(serialized.contains("\"timestamp_ns\":3"));
        assert!(!serialized.contains("\"timestamp_ns\":1"));
        assert!(!serialized.contains("\"timestamp_ns\":2"));
    }

    #[test]
    fn restarted_export_keeps_sequence_identity_and_reports_evicted_prefix() {
        let mut ring = PresentationTransactionTraceRing::new(2);
        ring.push(event(1));
        ring.push(event(2));
        ring.push(event(3));

        let TraceExport::Append(records) = ring.export_delta(None) else {
            panic!("a new exporter should receive retained records");
        };
        assert_eq!(records.len(), 3);
        let mut serialized = String::new();
        for record in records {
            append_trace_record_jsonl(&mut serialized, record);
        }
        assert!(serialized.contains("\"from_sequence\":1"));
        assert!(serialized.contains("\"to_sequence\":1"));
        assert!(serialized.contains("\"sequence\":2"));
        assert!(serialized.contains("\"sequence\":3"));
        assert!(serialized.contains("\"source\":\"native_reactor\""));
        assert!(serialized.contains("\"schema_version\":1"));
    }

    #[test]
    fn sequence_remains_ordered_across_u64_boundary() {
        let mut ring = PresentationTransactionTraceRing::new(4);
        ring.next_sequence = u64::MAX as u128;
        ring.push(event(1));
        ring.push(event(2));

        let TraceExport::Append(records) = ring.export_delta(Some(u64::MAX as u128 - 1)) else {
            panic!("expected both records after the cursor");
        };
        assert_eq!(records.len(), 2);
        assert!(
            matches!(records[0], TraceExportRecord::Event(record) if record.sequence == u64::MAX as u128)
        );
        assert!(
            matches!(records[1], TraceExportRecord::Event(record) if record.sequence == u64::MAX as u128 + 1)
        );
    }

    #[test]
    fn repeated_ring_wraps_keep_export_cost_proportional_to_new_records() {
        const CAPACITY: usize = 64;
        let mut ring = PresentationTransactionTraceRing::new(CAPACITY);
        for timestamp in 1..=CAPACITY as u64 {
            ring.push(event(timestamp));
        }
        let mut cursor = ring.export_cursor();

        for timestamp in (CAPACITY as u64 + 1)..=(CAPACITY as u64 * 11) {
            ring.push(event(timestamp));
        }
        let TraceExport::Append(backlog) = ring.export_delta(cursor) else {
            panic!("expected the retained backlog after repeated wraps");
        };
        assert_eq!(backlog.len(), CAPACITY + 1);
        assert!(matches!(
            backlog[0],
            TraceExportRecord::LostRange {
                from_sequence: 65,
                to_sequence: 640,
                ..
            }
        ));
        cursor = ring.export_cursor();

        ring.push(event(CAPACITY as u64 * 11 + 1));
        let TraceExport::Append(delta) = ring.export_delta(cursor) else {
            panic!("expected one new event after the ring was saturated");
        };
        assert_eq!(delta.len(), 1);
        assert!(matches!(
            delta[0],
            TraceExportRecord::Event(record)
                if record.sequence == CAPACITY as u128 * 11 + 1
        ));
    }
}
