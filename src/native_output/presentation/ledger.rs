#![allow(dead_code)]

use super::transaction::{
    DirectScanoutCandidateKey, FramePresentationBindingError, FramePresentationReservation,
    OutputPresentationStateKey, OutputTransaction, OutputTransactionContent, OutputTransactionId,
};
use oblivion_one::compositor::OutputPresentationMode;
use oblivion_one::compositor::SurfaceDamagePresentation;
use oblivion_one::compositor::{CompositorFrameBatchId, PresentationFeedbackBatchId};
use oblivion_one::core::OutputId;
use oblivion_one::native::kms::PageFlipToken;
use oblivion_one::native::presentation_deadline::MonotonicTimestampNs;
use std::collections::{HashMap, VecDeque};

pub(crate) const DEFAULT_OUTPUT_TRANSACTION_ACTIVE_CAPACITY: usize = 8;
pub(crate) const DEFAULT_OUTPUT_TRANSACTION_HISTORY_CAPACITY: usize = 512;

/// Exact source state for a reversible queue transition.
///
/// Any reversible transition must retain enough information in its
/// authoritative state to restore its exact predecessor without consulting a
/// sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionQueuedPredecessor {
    Built,
    Ready { ready_at: MonotonicTimestampNs },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionState {
    Built,
    Ready {
        ready_at: MonotonicTimestampNs,
    },
    ReadyUnbound {
        ready_at: MonotonicTimestampNs,
    },
    Queued {
        queued_at: MonotonicTimestampNs,
        worker_generation: u64,
        /// `Queued` is reversible, so it owns the exact predecessor state.
        predecessor: OutputTransactionQueuedPredecessor,
    },
    Submitted {
        token: PageFlipToken,
        submitted_at: MonotonicTimestampNs,
    },
    Settling {
        terminal: OutputTransactionTerminal,
    },
    Terminal(OutputTransactionTerminal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionTerminal {
    Presented {
        presented_at: MonotonicTimestampNs,
        actual_sequence: Option<u64>,
    },
    Dropped {
        reason: OutputTransactionDropReason,
        at: MonotonicTimestampNs,
    },
    Superseded {
        by: Option<OutputTransactionId>,
        reason: OutputTransactionSupersedeReason,
        at: MonotonicTimestampNs,
    },
    Failed {
        stage: OutputTransactionFailureStage,
        at: MonotonicTimestampNs,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputNoPageflipReason {
    SafeAbandonment,
    Superseded,
    SubmissionRejected,
    OutputDestroyed,
    SessionSuspended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputPhysicalTerminal {
    Presented,
    NoPageflip { reason: OutputNoPageflipReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SettledOutputTerminal {
    transaction_id: OutputTransactionId,
    physical_terminal: OutputPhysicalTerminal,
}

impl SettledOutputTerminal {
    pub(crate) const fn transaction_id(self) -> OutputTransactionId {
        self.transaction_id
    }

    pub(crate) const fn physical_terminal(self) -> OutputPhysicalTerminal {
        self.physical_terminal
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionDropReason {
    NoVisualChange,
    OutputDestroyed,
    SessionSuspended,
    SafeAbandonment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionSupersedeReason {
    NewerTransaction,
    SameContentSuppressed,
    DirectTransition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionFailureStage {
    RenderPreparation,
    RenderExecution,
    FenceExport,
    KmsSubmit,
    BackendOwnershipTransfer,
    PageflipValidation,
    OutputLost,
    SessionLost,
    ShutdownAbandonment,
    BackendCompletion,
    ProtocolSettlement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionStateKind {
    Built,
    Ready,
    ReadyUnbound,
    Queued,
    Submitted,
    Settling,
    Terminal,
}

impl OutputTransactionState {
    pub(crate) const fn kind(self) -> OutputTransactionStateKind {
        match self {
            Self::Built => OutputTransactionStateKind::Built,
            Self::Ready { .. } => OutputTransactionStateKind::Ready,
            Self::ReadyUnbound { .. } => OutputTransactionStateKind::ReadyUnbound,
            Self::Queued { .. } => OutputTransactionStateKind::Queued,
            Self::Submitted { .. } => OutputTransactionStateKind::Submitted,
            Self::Settling { .. } => OutputTransactionStateKind::Settling,
            Self::Terminal(_) => OutputTransactionStateKind::Terminal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionTransitionKind {
    Ready,
    Queued,
    Submitted,
    Presented,
    Dropped,
    Superseded,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionError {
    OutputMismatch,
    ActiveCapacityExceeded,
    DuplicateId,
    UnknownTransaction,
    DuplicateObligationOwner,
    PresentationFeedbackBatchForCompatibilityImmediate,
    PresentationFeedbackKeyMismatch,
    InvalidTransition {
        from: OutputTransactionStateKind,
        requested: OutputTransactionTransitionKind,
    },
    TokenMismatch,
    GenerationMismatch,
    DeferredBindingRejected,
    FailureStageMismatch {
        state: OutputTransactionStateKind,
        stage: OutputTransactionFailureStage,
    },
    PresentationTargetMismatch,
    PresentationStateAlreadyOwned,
    VrrCannotUseDeferredO1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionOwnershipError {
    MissingObligationOwner {
        batch_id: CompositorFrameBatchId,
    },
    WrongObligationOwner {
        batch_id: CompositorFrameBatchId,
        expected: OutputTransactionId,
        actual: OutputTransactionId,
    },
    OrphanedObligationOwner {
        batch_id: CompositorFrameBatchId,
        transaction_id: OutputTransactionId,
    },
    MissingPresentationFeedbackOwner {
        batch_id: PresentationFeedbackBatchId,
    },
    WrongPresentationFeedbackOwner {
        batch_id: PresentationFeedbackBatchId,
        expected: OutputTransactionId,
        actual: OutputTransactionId,
    },
    OrphanedPresentationFeedbackOwner {
        batch_id: PresentationFeedbackBatchId,
        transaction_id: OutputTransactionId,
    },
    SettlingCountMismatch {
        records: u64,
        counter: u64,
    },
}

impl std::fmt::Display for OutputTransactionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for OutputTransactionError {}

#[derive(Debug, Clone)]
pub(crate) struct OutputTransactionRecord {
    descriptor: OutputTransaction,
    state: OutputTransactionState,
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedDeferredO1TransactionBinding {
    transaction_id: OutputTransactionId,
    expected_descriptor: OutputTransaction,
    bound_descriptor: OutputTransaction,
    expected_ready_at: MonotonicTimestampNs,
    bound_ready_at: MonotonicTimestampNs,
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedReadyTargetTransactionReplacement {
    transaction_id: OutputTransactionId,
    expected_descriptor: OutputTransaction,
    replacement_descriptor: OutputTransaction,
    expected_ready_at: MonotonicTimestampNs,
}

impl OutputTransactionRecord {
    pub(crate) const fn descriptor(&self) -> &OutputTransaction {
        &self.descriptor
    }

    pub(crate) const fn state(&self) -> OutputTransactionState {
        self.state
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AcceptedTerminalTransition {
    transaction_id: OutputTransactionId,
    obligations: super::transaction::OutputProtocolObligations,
    prior_state: OutputTransactionState,
    terminal: OutputTransactionTerminal,
}

impl AcceptedTerminalTransition {
    pub(crate) const fn transaction_id(self) -> OutputTransactionId {
        self.transaction_id
    }

    pub(crate) const fn obligations(self) -> super::transaction::OutputProtocolObligations {
        self.obligations
    }

    pub(crate) const fn terminal(self) -> OutputTransactionTerminal {
        self.terminal
    }

    pub(crate) const fn prior_state(self) -> OutputTransactionState {
        self.prior_state
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutputTransactionCounters {
    pub(crate) built: u64,
    pub(crate) ready: u64,
    pub(crate) submitted: u64,
    pub(crate) presented: u64,
    pub(crate) dropped: u64,
    pub(crate) superseded: u64,
    pub(crate) failed: u64,
    pub(crate) invalid_transitions: u64,
    pub(crate) duplicate_obligation_attempts: u64,
    pub(crate) duplicate_settlement_attempts: u64,
    pub(crate) active_peak: u64,
    pub(crate) terminal_history_overwrites: u64,
    pub(crate) terminal_transitions_accepted: u64,
    pub(crate) terminal_transitions_finalized: u64,
    pub(crate) terminal_transitions_rejected: u64,
    pub(crate) settlement_failures: u64,
    pub(crate) failure_stage_mismatches: u64,
    pub(crate) active_settling_transactions: u64,
    pub(crate) immediate_presentations: u64,
    pub(crate) immediate_presentation_failures: u64,
    pub(crate) immediate_presentations_accepted: u64,
    pub(crate) immediate_presentations_finalized: u64,
    pub(crate) compatibility_noops: u64,
    pub(crate) compatibility_failures: u64,
    pub(crate) queued: u64,
    pub(crate) queued_composited: u64,
    pub(crate) queued_direct: u64,
    pub(crate) queued_plane_delta: u64,
    pub(crate) queued_compatibility: u64,
    pub(crate) queue_wait_ns_total: u64,
    pub(crate) queue_wait_ns_max: u64,
    pub(crate) built_composited: u64,
    pub(crate) built_direct: u64,
    pub(crate) built_plane_delta: u64,
    pub(crate) submitted_composited: u64,
    pub(crate) submitted_direct: u64,
    pub(crate) submitted_plane_delta: u64,
    pub(crate) presented_composited: u64,
    pub(crate) presented_direct: u64,
    pub(crate) presented_plane_delta: u64,
}

#[derive(Debug)]
pub(crate) struct OutputTransactionLedger {
    output_id: OutputId,
    allocator: super::transaction::OutputTransactionAllocator,
    active_capacity: usize,
    history_capacity: usize,
    active: HashMap<OutputTransactionId, OutputTransactionRecord>,
    obligation_owner: HashMap<CompositorFrameBatchId, OutputTransactionId>,
    presentation_feedback_owner: HashMap<PresentationFeedbackBatchId, OutputTransactionId>,
    recent_terminal: VecDeque<OutputTransactionRecord>,
    settled_output_terminals: VecDeque<SettledOutputTerminal>,
    counters: OutputTransactionCounters,
    last_created: Option<OutputTransactionId>,
}

#[cfg(test)]
impl Default for OutputTransactionLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputTransactionLedger {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::new_for_output(OutputId::from_raw(1).expect("test output id"))
    }

    pub(crate) fn new_for_output(output_id: OutputId) -> Self {
        let history_capacity = std::env::var("OBLIVION_ONE_OUTPUT_TRANSACTION_HISTORY")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(DEFAULT_OUTPUT_TRANSACTION_HISTORY_CAPACITY)
            .clamp(64, 65_536);
        Self::for_output(
            output_id,
            DEFAULT_OUTPUT_TRANSACTION_ACTIVE_CAPACITY,
            history_capacity,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_capacities(active_capacity: usize, history_capacity: usize) -> Self {
        let output_id = OutputId::from_raw(1).expect("test output id");
        Self::for_output(output_id, active_capacity, history_capacity)
    }

    pub(crate) fn for_output(
        output_id: OutputId,
        active_capacity: usize,
        history_capacity: usize,
    ) -> Self {
        Self {
            output_id,
            allocator: super::transaction::OutputTransactionAllocator::default(),
            active_capacity,
            history_capacity: history_capacity.max(1),
            active: HashMap::new(),
            obligation_owner: HashMap::new(),
            presentation_feedback_owner: HashMap::new(),
            recent_terminal: VecDeque::new(),
            settled_output_terminals: VecDeque::new(),
            counters: OutputTransactionCounters::default(),
            last_created: None,
        }
    }

    pub(crate) const fn output_id(&self) -> OutputId {
        self.output_id
    }

    pub(crate) fn allocate_id(
        &mut self,
    ) -> Result<OutputTransactionId, super::transaction::OutputTransactionAllocationError> {
        let id = self.allocator.allocate()?;
        self.last_created = Some(id);
        Ok(id)
    }

    pub(crate) fn insert(
        &mut self,
        descriptor: OutputTransaction,
    ) -> Result<(), OutputTransactionError> {
        if descriptor.output_id() != self.output_id {
            return Err(OutputTransactionError::OutputMismatch);
        }
        let id = descriptor.id();
        if self.active.contains_key(&id)
            || self
                .recent_terminal
                .iter()
                .any(|record| record.descriptor.id() == id)
        {
            return Err(OutputTransactionError::DuplicateId);
        }
        if self.active.len() >= self.active_capacity {
            return Err(OutputTransactionError::ActiveCapacityExceeded);
        }
        if let Some(batch_id) = descriptor.obligations().frame_batch_id()
            && self.obligation_owner.contains_key(&batch_id)
        {
            self.counters.duplicate_obligation_attempts = self
                .counters
                .duplicate_obligation_attempts
                .saturating_add(1);
            return Err(OutputTransactionError::DuplicateObligationOwner);
        }
        if let Some(batch_id) = descriptor.obligations().frame_batch_id() {
            self.obligation_owner.insert(batch_id, id);
        }
        if let Some(batch_id) = descriptor.obligations().presentation_feedback_batch_id()
            && self.presentation_feedback_owner.contains_key(&batch_id)
        {
            self.counters.duplicate_obligation_attempts = self
                .counters
                .duplicate_obligation_attempts
                .saturating_add(1);
            return Err(OutputTransactionError::DuplicateObligationOwner);
        }
        if let Some(batch_id) = descriptor.obligations().presentation_feedback_batch_id() {
            self.presentation_feedback_owner.insert(batch_id, id);
        }
        let content = descriptor.content();
        self.active.insert(
            id,
            OutputTransactionRecord {
                descriptor,
                state: OutputTransactionState::Built,
            },
        );
        self.counters.built = self.counters.built.saturating_add(1);
        match content {
            OutputTransactionContent::Composited { .. } => {
                self.counters.built_composited = self.counters.built_composited.saturating_add(1);
            }
            OutputTransactionContent::Direct { .. } => {
                self.counters.built_direct = self.counters.built_direct.saturating_add(1);
            }
            OutputTransactionContent::CompatibilityImmediate { .. } => {}
            OutputTransactionContent::PlaneDelta { .. } | OutputTransactionContent::OverlayRetirement { .. } => {
                self.counters.built_plane_delta = self.counters.built_plane_delta.saturating_add(1);
            }
        }
        self.counters.active_peak = self.counters.active_peak.max(self.active.len() as u64);
        Ok(())
    }

    pub(crate) fn attach_presentation_feedback_batch(
        &mut self,
        id: OutputTransactionId,
        batch_id: PresentationFeedbackBatchId,
    ) -> Result<(), OutputTransactionError> {
        let state = self.state(id)?;
        if !matches!(
            state,
            OutputTransactionState::Built | OutputTransactionState::Ready { .. }
        ) {
            return Err(self.invalid_transition(state, OutputTransactionTransitionKind::Ready));
        }
        if self.presentation_feedback_owner.contains_key(&batch_id) {
            self.counters.duplicate_obligation_attempts = self
                .counters
                .duplicate_obligation_attempts
                .saturating_add(1);
            return Err(OutputTransactionError::DuplicateObligationOwner);
        }
        let record = self
            .active
            .get_mut(&id)
            .expect("active transaction was observed above");
        record.descriptor = record
            .descriptor
            .clone()
            .with_presentation_feedback_batch(batch_id)
            .map_err(|_| {
                OutputTransactionError::PresentationFeedbackBatchForCompatibilityImmediate
            })?;
        self.presentation_feedback_owner.insert(batch_id, id);
        Ok(())
    }

    pub(crate) fn transfer_presentation_feedback_batch(
        &mut self,
        from: OutputTransactionId,
        to: OutputTransactionId,
    ) -> Result<Option<PresentationFeedbackBatchId>, OutputTransactionError> {
        let from_state = self.state(from)?;
        let to_state = self.state(to)?;
        if !matches!(
            from_state,
            OutputTransactionState::Built
                | OutputTransactionState::Ready { .. }
                | OutputTransactionState::Queued { .. }
        ) {
            return Err(self.invalid_transition(from_state, OutputTransactionTransitionKind::Ready));
        }
        if !matches!(
            to_state,
            OutputTransactionState::Built
                | OutputTransactionState::Ready { .. }
                | OutputTransactionState::Queued { .. }
        ) {
            return Err(self.invalid_transition(to_state, OutputTransactionTransitionKind::Ready));
        }
        let from_descriptor = self
            .active
            .get(&from)
            .expect("source transaction was observed above")
            .descriptor
            .clone();
        let to_descriptor = self
            .active
            .get(&to)
            .expect("target transaction was observed above")
            .descriptor
            .clone();
        if from_descriptor.client_cursor_presentation_key()
            != to_descriptor.client_cursor_presentation_key()
        {
            return Err(OutputTransactionError::PresentationFeedbackKeyMismatch);
        }
        let Some(batch_id) = from_descriptor
            .obligations()
            .presentation_feedback_batch_id()
        else {
            return Ok(None);
        };
        if to_descriptor
            .obligations()
            .presentation_feedback_batch_id()
            .is_some()
        {
            self.counters.duplicate_obligation_attempts = self
                .counters
                .duplicate_obligation_attempts
                .saturating_add(1);
            return Err(OutputTransactionError::DuplicateObligationOwner);
        }
        let updated_from = from_descriptor.without_presentation_feedback_batch();
        let updated_to = to_descriptor
            .with_presentation_feedback_batch(batch_id)
            .map_err(|_| {
                OutputTransactionError::PresentationFeedbackBatchForCompatibilityImmediate
            })?;
        self.active
            .get_mut(&from)
            .expect("source transaction was observed above")
            .descriptor = updated_from;
        self.active
            .get_mut(&to)
            .expect("target transaction was observed above")
            .descriptor = updated_to;
        debug_assert_eq!(self.presentation_feedback_owner.get(&batch_id), Some(&from));
        self.presentation_feedback_owner.insert(batch_id, to);
        Ok(Some(batch_id))
    }

    pub(crate) fn detach_presentation_feedback_batch(
        &mut self,
        id: OutputTransactionId,
    ) -> Result<Option<PresentationFeedbackBatchId>, OutputTransactionError> {
        let state = self.state(id)?;
        if !matches!(
            state,
            OutputTransactionState::Built
                | OutputTransactionState::Ready { .. }
                | OutputTransactionState::Queued { .. }
        ) {
            return Err(self.invalid_transition(state, OutputTransactionTransitionKind::Ready));
        }
        let descriptor = self
            .active
            .get(&id)
            .expect("transaction was observed above")
            .descriptor
            .clone();
        let Some(batch_id) = descriptor.obligations().presentation_feedback_batch_id() else {
            return Ok(None);
        };
        self.active
            .get_mut(&id)
            .expect("transaction was observed above")
            .descriptor = descriptor.without_presentation_feedback_batch();
        debug_assert_eq!(self.presentation_feedback_owner.get(&batch_id), Some(&id));
        self.presentation_feedback_owner.remove(&batch_id);
        Ok(Some(batch_id))
    }
    pub(crate) fn mark_ready(
        &mut self,
        id: OutputTransactionId,
        ready_at: MonotonicTimestampNs,
    ) -> Result<(), OutputTransactionError> {
        let state = self.state_for_bound_transition(id)?;
        if !matches!(state, OutputTransactionState::Built) {
            return Err(self.invalid_transition(state, OutputTransactionTransitionKind::Ready));
        }
        self.transition(id, OutputTransactionTransitionKind::Ready, |state| {
            *state = OutputTransactionState::Ready { ready_at };
            Ok(())
        })?;
        self.counters.ready = self.counters.ready.saturating_add(1);
        Ok(())
    }
    pub(crate) fn mark_ready_unbound(
        &mut self,
        id: OutputTransactionId,
        ready_at: MonotonicTimestampNs,
    ) -> Result<(), OutputTransactionError> {
        let state = self.state(id)?;
        if !matches!(state, OutputTransactionState::Built) {
            return Err(self.invalid_transition(state, OutputTransactionTransitionKind::Ready));
        }
        self.transition(id, OutputTransactionTransitionKind::Ready, |state| {
            *state = OutputTransactionState::ReadyUnbound { ready_at };
            Ok(())
        })?;
        self.counters.ready = self.counters.ready.saturating_add(1);
        Ok(())
    }
    pub(crate) fn bind_deferred_o1(
        &mut self,
        id: OutputTransactionId,
        target: oblivion_one::native::presentation_deadline::PresentationTarget,
    ) -> Result<(), OutputTransactionError> {
        let prepared = self.prepare_deferred_o1_binding(id, target)?;
        self.commit_prepared_deferred_o1_binding(prepared);
        Ok(())
    }

    pub(crate) fn prepare_deferred_o1_binding(
        &mut self,
        id: OutputTransactionId,
        target: oblivion_one::native::presentation_deadline::PresentationTarget,
    ) -> Result<PreparedDeferredO1TransactionBinding, OutputTransactionError> {
        let state = self.state(id)?;
        let OutputTransactionState::ReadyUnbound { ready_at } = state else {
            return Err(self.invalid_transition(state, OutputTransactionTransitionKind::Ready));
        };
        let record = self
            .active
            .get(&id)
            .expect("active state was observed above");
        let mut bound_descriptor = record.descriptor().clone();
        bound_descriptor
            .bind_deferred_o1(target.physical_claim(), target.submit_not_before())
            .map_err(|error| match error {
                FramePresentationBindingError::GenerationMismatch
                | FramePresentationBindingError::ClockGenerationMismatch
                | FramePresentationBindingError::NotDeferred
                | FramePresentationBindingError::PredecessorMismatch => {
                    OutputTransactionError::DeferredBindingRejected
                }
            })?;
        Ok(PreparedDeferredO1TransactionBinding {
            transaction_id: id,
            expected_descriptor: record.descriptor().clone(),
            bound_descriptor,
            expected_ready_at: ready_at,
            bound_ready_at: target.render_start_deadline(),
        })
    }

    pub(crate) fn commit_prepared_deferred_o1_binding(
        &mut self,
        prepared: PreparedDeferredO1TransactionBinding,
    ) {
        let record = self
            .active
            .get_mut(&prepared.transaction_id)
            .expect("preflighted deferred O1 transaction remains active");
        debug_assert_eq!(record.descriptor(), &prepared.expected_descriptor);
        debug_assert_eq!(
            record.state(),
            OutputTransactionState::ReadyUnbound {
                ready_at: prepared.expected_ready_at,
            }
        );
        record.descriptor = prepared.bound_descriptor;
        record.state = OutputTransactionState::Ready {
            ready_at: prepared.bound_ready_at,
        };
    }
    /// Preflight the ledger half of a variable preparation handoff. The
    /// caller must also preflight the exact swapchain owner before committing.
    pub(crate) fn prepare_deferred_vrr_binding(
        &mut self,
        id: OutputTransactionId,
        intent: oblivion_one::native::vrr_window::VrrOverlapIntent,
        reservation: super::transaction::VariablePresentationReservation,
    ) -> Result<PreparedDeferredO1TransactionBinding, OutputTransactionError> {
        let state = self.state(id)?;
        let OutputTransactionState::ReadyUnbound { ready_at } = state else {
            return Err(self.invalid_transition(state, OutputTransactionTransitionKind::Ready));
        };
        let record = self
            .active
            .get(&id)
            .ok_or(OutputTransactionError::UnknownTransaction)?;
        let mut bound_descriptor = record.descriptor().clone();
        bound_descriptor
            .bind_deferred_vrr(intent, reservation)
            .map_err(|_| OutputTransactionError::DeferredBindingRejected)?;
        Ok(PreparedDeferredO1TransactionBinding {
            transaction_id: id,
            expected_descriptor: record.descriptor().clone(),
            bound_descriptor,
            expected_ready_at: ready_at,
            bound_ready_at: ready_at,
        })
    }

    pub(crate) fn mark_queued(
        &mut self,
        id: OutputTransactionId,
        worker_generation: u64,
        queued_at: MonotonicTimestampNs,
    ) -> Result<(), OutputTransactionError> {
        let state = self.state_for_bound_transition(id)?;
        let predecessor = match state {
            OutputTransactionState::Built => OutputTransactionQueuedPredecessor::Built,
            OutputTransactionState::Ready { ready_at } => {
                OutputTransactionQueuedPredecessor::Ready { ready_at }
            }
            _ => {
                return Err(self.invalid_transition(state, OutputTransactionTransitionKind::Queued));
            }
        };
        self.transition(id, OutputTransactionTransitionKind::Queued, |state| {
            *state = OutputTransactionState::Queued {
                queued_at,
                worker_generation,
                predecessor,
            };
            Ok(())
        })?;
        self.counters.queued = self.counters.queued.saturating_add(1);
        self.note_path_counter(id, |counters, content| match content {
            OutputTransactionContent::Composited { .. } => {
                counters.queued_composited = counters.queued_composited.saturating_add(1)
            }
            OutputTransactionContent::Direct { .. } => {
                counters.queued_direct = counters.queued_direct.saturating_add(1)
            }
            OutputTransactionContent::PlaneDelta { .. } | OutputTransactionContent::OverlayRetirement { .. } => {
                counters.queued_plane_delta = counters.queued_plane_delta.saturating_add(1)
            }
            OutputTransactionContent::CompatibilityImmediate { .. } => {
                counters.queued_compatibility = counters.queued_compatibility.saturating_add(1)
            }
        });
        Ok(())
    }
    pub(crate) fn rollback_queued(
        &mut self,
        id: OutputTransactionId,
    ) -> Result<(), OutputTransactionError> {
        let state = self.state(id)?;
        let predecessor = match state {
            OutputTransactionState::Queued { predecessor, .. } => predecessor,
            _ => {
                return Err(self.invalid_transition(state, OutputTransactionTransitionKind::Queued));
            }
        };
        let content = self
            .active
            .get(&id)
            .expect("queued transaction was observed above")
            .descriptor
            .content();
        self.active
            .get_mut(&id)
            .expect("queued transaction was observed above")
            .state = match predecessor {
            OutputTransactionQueuedPredecessor::Built => OutputTransactionState::Built,
            OutputTransactionQueuedPredecessor::Ready { ready_at } => {
                OutputTransactionState::Ready { ready_at }
            }
        };
        self.counters.queued = self.counters.queued.saturating_sub(1);
        match content {
            OutputTransactionContent::Composited { .. } => {
                self.counters.queued_composited = self.counters.queued_composited.saturating_sub(1)
            }
            OutputTransactionContent::Direct { .. } => {
                self.counters.queued_direct = self.counters.queued_direct.saturating_sub(1)
            }
            OutputTransactionContent::PlaneDelta { .. } | OutputTransactionContent::OverlayRetirement { .. } => {
                self.counters.queued_plane_delta =
                    self.counters.queued_plane_delta.saturating_sub(1)
            }
            OutputTransactionContent::CompatibilityImmediate { .. } => {
                self.counters.queued_compatibility =
                    self.counters.queued_compatibility.saturating_sub(1)
            }
        }
        Ok(())
    }
    pub(crate) fn mark_submitted(
        &mut self,
        id: OutputTransactionId,
        token: PageFlipToken,
        submitted_at: MonotonicTimestampNs,
    ) -> Result<(), OutputTransactionError> {
        let state = self.state_for_bound_transition(id)?;
        let queued_at = match state {
            OutputTransactionState::Built | OutputTransactionState::Ready { .. } => None,
            OutputTransactionState::Queued { queued_at, .. } => Some(queued_at),
            _ => {
                return Err(
                    self.invalid_transition(state, OutputTransactionTransitionKind::Submitted)
                );
            }
        };
        if let Some(queued_at) = queued_at {
            let wait_ns = submitted_at.get().saturating_sub(queued_at.get());
            self.counters.queue_wait_ns_total =
                self.counters.queue_wait_ns_total.saturating_add(wait_ns);
            self.counters.queue_wait_ns_max = self.counters.queue_wait_ns_max.max(wait_ns);
        }
        if !matches!(
            state,
            OutputTransactionState::Built
                | OutputTransactionState::Ready { .. }
                | OutputTransactionState::Queued { .. }
        ) {
            return Err(self.invalid_transition(state, OutputTransactionTransitionKind::Submitted));
        }
        self.transition(id, OutputTransactionTransitionKind::Submitted, |state| {
            *state = OutputTransactionState::Submitted {
                token,
                submitted_at,
            };
            Ok(())
        })?;
        self.counters.submitted = self.counters.submitted.saturating_add(1);
        self.note_path_counter(id, |counters, content| match content {
            OutputTransactionContent::Composited { .. } => {
                counters.submitted_composited = counters.submitted_composited.saturating_add(1)
            }
            OutputTransactionContent::Direct { .. } => {
                counters.submitted_direct = counters.submitted_direct.saturating_add(1)
            }
            OutputTransactionContent::PlaneDelta { .. } | OutputTransactionContent::OverlayRetirement { .. } => {
                counters.submitted_plane_delta = counters.submitted_plane_delta.saturating_add(1)
            }
            OutputTransactionContent::CompatibilityImmediate { .. } => {}
        });
        Ok(())
    }
    pub(crate) fn accept_presented(
        &mut self,
        id: OutputTransactionId,
        token: PageFlipToken,
        output_generation: u64,
        presented_at: MonotonicTimestampNs,
        actual_sequence: Option<u64>,
    ) -> Result<AcceptedTerminalTransition, OutputTransactionError> {
        let Some((descriptor_generation, state)) = self
            .active
            .get(&id)
            .map(|record| (record.descriptor.output_generation(), record.state))
        else {
            if self
                .recent_terminal
                .iter()
                .any(|record| record.descriptor.id() == id)
            {
                self.counters.duplicate_settlement_attempts = self
                    .counters
                    .duplicate_settlement_attempts
                    .saturating_add(1);
                return Err(self.reject_terminal(OutputTransactionError::UnknownTransaction));
            }
            return Err(self.reject_terminal(OutputTransactionError::UnknownTransaction));
        };
        if descriptor_generation != output_generation {
            return Err(self.reject_terminal(OutputTransactionError::GenerationMismatch));
        }
        match state {
            OutputTransactionState::Submitted {
                token: expected, ..
            } if expected == token => {}
            OutputTransactionState::Submitted { .. } => {
                return Err(self.reject_terminal(OutputTransactionError::TokenMismatch));
            }
            state => {
                return Err(self
                    .reject_invalid_transition(state, OutputTransactionTransitionKind::Presented));
            }
        }
        self.accept_state(
            id,
            OutputTransactionTerminal::Presented {
                presented_at,
                actual_sequence,
            },
        )
    }
    pub(crate) fn accept_immediate_presented(
        &mut self,
        id: OutputTransactionId,
        presented_at: MonotonicTimestampNs,
    ) -> Result<AcceptedTerminalTransition, OutputTransactionError> {
        let Some(record) = self.active.get(&id) else {
            return Err(self.reject_terminal(OutputTransactionError::UnknownTransaction));
        };
        if !matches!(record.state, OutputTransactionState::Built)
            || !matches!(
                record.descriptor.content(),
                OutputTransactionContent::CompatibilityImmediate { .. }
            )
        {
            return Err(self.reject_invalid_transition(
                record.state,
                OutputTransactionTransitionKind::Presented,
            ));
        }
        let accepted = self.accept_state(
            id,
            OutputTransactionTerminal::Presented {
                presented_at,
                actual_sequence: None,
            },
        )?;
        self.counters.immediate_presentations_accepted = self
            .counters
            .immediate_presentations_accepted
            .saturating_add(1);
        Ok(accepted)
    }
    pub(crate) fn mark_presented(
        &mut self,
        id: OutputTransactionId,
        token: PageFlipToken,
        output_generation: u64,
        presented_at: MonotonicTimestampNs,
        actual_sequence: Option<u64>,
    ) -> Result<(), OutputTransactionError> {
        let accepted =
            self.accept_presented(id, token, output_generation, presented_at, actual_sequence)?;
        self.finalize_terminal(accepted)
    }
    pub(crate) fn mark_dropped(
        &mut self,
        id: OutputTransactionId,
        reason: OutputTransactionDropReason,
        at: MonotonicTimestampNs,
    ) -> Result<(), OutputTransactionError> {
        let accepted = self.accept_dropped(id, reason, at)?;
        self.finalize_terminal(accepted)
    }

    pub(crate) fn accept_no_visual_change(
        &mut self,
        id: OutputTransactionId,
        at: MonotonicTimestampNs,
    ) -> Result<AcceptedTerminalTransition, OutputTransactionError> {
        let state = self.state(id)?;
        if !matches!(
            state,
            OutputTransactionState::Built | OutputTransactionState::Ready { .. }
        ) {
            return Err(
                self.reject_invalid_transition(state, OutputTransactionTransitionKind::Dropped)
            );
        }
        self.accept_state(
            id,
            OutputTransactionTerminal::Dropped {
                reason: OutputTransactionDropReason::NoVisualChange,
                at,
            },
        )
    }

    pub(crate) fn mark_no_visual_change(
        &mut self,
        id: OutputTransactionId,
        at: MonotonicTimestampNs,
    ) -> Result<(), OutputTransactionError> {
        let accepted = self.accept_no_visual_change(id, at)?;
        self.finalize_terminal(accepted)
    }

    pub(crate) fn accept_dropped(
        &mut self,
        id: OutputTransactionId,
        reason: OutputTransactionDropReason,
        at: MonotonicTimestampNs,
    ) -> Result<AcceptedTerminalTransition, OutputTransactionError> {
        let state = self.state(id)?;
        if matches!(state, OutputTransactionState::Submitted { .. })
            && !matches!(
                reason,
                OutputTransactionDropReason::OutputDestroyed
                    | OutputTransactionDropReason::SessionSuspended
                    | OutputTransactionDropReason::SafeAbandonment
            )
        {
            return Err(
                self.reject_invalid_transition(state, OutputTransactionTransitionKind::Dropped)
            );
        }
        self.accept_state(id, OutputTransactionTerminal::Dropped { reason, at })
    }

    pub(crate) fn mark_superseded(
        &mut self,
        id: OutputTransactionId,
        by: Option<OutputTransactionId>,
        reason: OutputTransactionSupersedeReason,
        at: MonotonicTimestampNs,
    ) -> Result<(), OutputTransactionError> {
        let accepted = self.accept_superseded(id, by, reason, at)?;
        self.finalize_terminal(accepted)
    }

    pub(crate) fn accept_superseded(
        &mut self,
        id: OutputTransactionId,
        by: Option<OutputTransactionId>,
        reason: OutputTransactionSupersedeReason,
        at: MonotonicTimestampNs,
    ) -> Result<AcceptedTerminalTransition, OutputTransactionError> {
        let state = self.state(id)?;
        if matches!(state, OutputTransactionState::Submitted { .. }) {
            return Err(
                self.reject_invalid_transition(state, OutputTransactionTransitionKind::Superseded)
            );
        }
        self.accept_state(id, OutputTransactionTerminal::Superseded { by, reason, at })
    }

    pub(crate) fn mark_failed(
        &mut self,
        id: OutputTransactionId,
        stage: OutputTransactionFailureStage,
        at: MonotonicTimestampNs,
    ) -> Result<(), OutputTransactionError> {
        let accepted = self.accept_failed(id, stage, at)?;
        self.finalize_terminal(accepted)
    }

    pub(crate) fn accept_failed(
        &mut self,
        id: OutputTransactionId,
        stage: OutputTransactionFailureStage,
        at: MonotonicTimestampNs,
    ) -> Result<AcceptedTerminalTransition, OutputTransactionError> {
        let state = self.state(id)?;
        if !failure_stage_is_compatible(state.kind(), stage) {
            self.counters.failure_stage_mismatches =
                self.counters.failure_stage_mismatches.saturating_add(1);
            return Err(
                self.reject_terminal(OutputTransactionError::FailureStageMismatch {
                    state: state.kind(),
                    stage,
                }),
            );
        }
        self.accept_state(id, OutputTransactionTerminal::Failed { stage, at })
    }

    pub(crate) fn finalize_terminal(
        &mut self,
        accepted: AcceptedTerminalTransition,
    ) -> Result<(), OutputTransactionError> {
        let Some(record) = self.active.get(&accepted.transaction_id) else {
            return Err(self.reject_terminal(OutputTransactionError::UnknownTransaction));
        };
        if record.state
            != (OutputTransactionState::Settling {
                terminal: accepted.terminal,
            })
        {
            return Err(self.reject_invalid_transition(
                record.state,
                transition_for_terminal(accepted.terminal),
            ));
        }
        self.finish_settling(accepted)
    }

    pub(crate) fn commit_prepared_terminal(&mut self, accepted: AcceptedTerminalTransition) {
        let record = self
            .active
            .get(&accepted.transaction_id)
            .expect("prepared terminal transaction disappeared before commit");
        debug_assert_eq!(
            record.state,
            OutputTransactionState::Settling {
                terminal: accepted.terminal,
            }
        );
        if let Some(batch_id) = record.descriptor.obligations().frame_batch_id() {
            debug_assert_eq!(
                self.obligation_owner.get(&batch_id),
                Some(&accepted.transaction_id)
            );
        }
        if let Some(batch_id) = record
            .descriptor
            .obligations()
            .presentation_feedback_batch_id()
        {
            debug_assert_eq!(
                self.presentation_feedback_owner.get(&batch_id),
                Some(&accepted.transaction_id)
            );
        }
        self.finish_settling_committed(
            accepted.transaction_id,
            Some(accepted.prior_state),
            accepted.terminal,
        );
    }

    pub(crate) fn fail_settlement(
        &mut self,
        accepted: AcceptedTerminalTransition,
        at: MonotonicTimestampNs,
    ) -> Result<(), OutputTransactionError> {
        let Some(record) = self.active.get(&accepted.transaction_id) else {
            return Err(self.reject_terminal(OutputTransactionError::UnknownTransaction));
        };
        if record.state
            != (OutputTransactionState::Settling {
                terminal: accepted.terminal,
            })
        {
            return Err(self
                .reject_invalid_transition(record.state, OutputTransactionTransitionKind::Failed));
        }
        self.counters.settlement_failures = self.counters.settlement_failures.saturating_add(1);
        let failure = OutputTransactionTerminal::Failed {
            stage: OutputTransactionFailureStage::ProtocolSettlement,
            at,
        };
        self.active
            .get_mut(&accepted.transaction_id)
            .expect("settling transaction was observed above")
            .state = OutputTransactionState::Settling { terminal: failure };
        self.finish_settling_inner(accepted.transaction_id, None, failure, false)
    }

    pub(crate) fn cleanup_generation(
        &mut self,
        output_generation: u64,
        reason: OutputTransactionDropReason,
        at: MonotonicTimestampNs,
    ) -> Result<usize, OutputTransactionError> {
        let ids: Vec<_> = self
            .active
            .values()
            .filter(|record| record.descriptor.output_generation() == output_generation)
            .map(|record| record.descriptor.id())
            .collect();
        for id in ids.iter().copied() {
            self.mark_dropped(id, reason, at)?;
        }
        Ok(ids.len())
    }

    pub(crate) fn terminate_all(
        &mut self,
        reason: OutputTransactionDropReason,
        at: MonotonicTimestampNs,
    ) -> Result<usize, OutputTransactionError> {
        let ids: Vec<_> = self.active.keys().copied().collect();
        for id in ids.iter().copied() {
            self.mark_dropped(id, reason, at)?;
        }
        Ok(ids.len())
    }

    pub(crate) fn transaction(&self, id: OutputTransactionId) -> Option<&OutputTransactionRecord> {
        self.active.get(&id)
    }

    pub(crate) fn replace_ready_target(
        &mut self,
        id: OutputTransactionId,
        expected: oblivion_one::native::presentation_deadline::PresentationTarget,
        replacement: oblivion_one::native::presentation_deadline::PresentationTarget,
    ) -> Result<(), OutputTransactionError> {
        let prepared = self.prepare_ready_target_replacement(id, expected, replacement)?;
        self.commit_prepared_ready_target_replacement(prepared);
        Ok(())
    }

    pub(crate) fn prepare_ready_target_replacement(
        &self,
        id: OutputTransactionId,
        expected: oblivion_one::native::presentation_deadline::PresentationTarget,
        replacement: oblivion_one::native::presentation_deadline::PresentationTarget,
    ) -> Result<PreparedReadyTargetTransactionReplacement, OutputTransactionError> {
        let state = self.state(id)?;
        let OutputTransactionState::Ready { ready_at } = state else {
            return Err(OutputTransactionError::PresentationTargetMismatch);
        };
        let record = self
            .active
            .get(&id)
            .ok_or(OutputTransactionError::UnknownTransaction)?;
        if !expected.is_binding()
            || !replacement.is_binding()
            || record.descriptor.reservation()
                != super::transaction::FramePresentationReservation::Fixed(expected)
        {
            return Err(OutputTransactionError::PresentationTargetMismatch);
        }
        let mut replacement_descriptor = record.descriptor.clone();
        if !replacement_descriptor.replace_bound_target(expected, replacement) {
            return Err(OutputTransactionError::PresentationTargetMismatch);
        }
        Ok(PreparedReadyTargetTransactionReplacement {
            transaction_id: id,
            expected_descriptor: record.descriptor.clone(),
            replacement_descriptor,
            expected_ready_at: ready_at,
        })
    }

    pub(crate) fn commit_prepared_ready_target_replacement(
        &mut self,
        prepared: PreparedReadyTargetTransactionReplacement,
    ) {
        let record = self
            .active
            .get_mut(&prepared.transaction_id)
            .expect("preflighted READY target transaction remains active");
        debug_assert_eq!(record.descriptor(), &prepared.expected_descriptor);
        debug_assert_eq!(
            record.state(),
            OutputTransactionState::Ready {
                ready_at: prepared.expected_ready_at,
            }
        );
        record.descriptor = prepared.replacement_descriptor;
    }

    pub(crate) fn surface_damage(
        &self,
        id: OutputTransactionId,
    ) -> Option<SurfaceDamagePresentation> {
        self.active
            .get(&id)
            .and_then(|record| record.descriptor.surface_damage().cloned())
    }

    pub(crate) fn downgrade_presentation_to_vsync(
        &mut self,
        id: OutputTransactionId,
    ) -> Result<(), OutputTransactionError> {
        let content_type = self
            .transaction(id)
            .ok_or(OutputTransactionError::UnknownTransaction)?
            .descriptor()
            .content_type();
        self.replace_presentation_state_before_submit(
            id,
            OutputPresentationMode::Vsync,
            content_type,
            None,
        )
    }

    pub(crate) fn replace_presentation_state_before_submit(
        &mut self,
        id: OutputTransactionId,
        mode: OutputPresentationMode,
        content_type: oblivion_one::compositor::DrmContentType,
        validation_key: Option<super::async_validation::CompositedPresentationValidationKey>,
    ) -> Result<(), OutputTransactionError> {
        let record = self
            .active
            .get_mut(&id)
            .ok_or(OutputTransactionError::UnknownTransaction)?;
        if !matches!(
            record.state,
            OutputTransactionState::Built
                | OutputTransactionState::Ready { .. }
                | OutputTransactionState::ReadyUnbound { .. }
        ) {
            return Err(OutputTransactionError::PresentationStateAlreadyOwned);
        }
        if mode.uses_vrr() && record.descriptor.reservation().is_deferred_o1() {
            return Err(OutputTransactionError::VrrCannotUseDeferredO1);
        }
        let descriptor = record.descriptor.clone();
        record.descriptor = descriptor
            .with_presentation_state(mode, content_type)
            .map_err(|_| OutputTransactionError::VrrCannotUseDeferredO1)?
            .with_presentation_validation_key(validation_key);
        Ok(())
    }

    pub(crate) fn transaction_including_terminal(
        &self,
        id: OutputTransactionId,
    ) -> Option<&OutputTransactionRecord> {
        self.active.get(&id).or_else(|| {
            self.recent_terminal
                .iter()
                .find(|record| record.descriptor.id() == id)
        })
    }

    pub(crate) fn active_transaction_ids(&self) -> Vec<OutputTransactionId> {
        let mut ids: Vec<_> = self.active.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    pub(crate) fn active_count(&self) -> usize {
        self.active.len()
    }

    pub(crate) fn obligation_owner(
        &self,
        batch_id: CompositorFrameBatchId,
    ) -> Option<OutputTransactionId> {
        self.obligation_owner.get(&batch_id).copied()
    }

    pub(crate) fn presentation_feedback_owner(
        &self,
        batch_id: PresentationFeedbackBatchId,
    ) -> Option<OutputTransactionId> {
        self.presentation_feedback_owner.get(&batch_id).copied()
    }

    pub(crate) fn validate_terminal_ownership(
        &self,
    ) -> Result<(), OutputTransactionOwnershipError> {
        for record in self.active.values() {
            let Some(batch_id) = record.descriptor.obligations().frame_batch_id() else {
                continue;
            };
            match self.obligation_owner.get(&batch_id).copied() {
                Some(owner) if owner == record.descriptor.id() => {}
                Some(actual) => {
                    return Err(OutputTransactionOwnershipError::WrongObligationOwner {
                        batch_id,
                        expected: record.descriptor.id(),
                        actual,
                    });
                }
                None => {
                    return Err(OutputTransactionOwnershipError::MissingObligationOwner {
                        batch_id,
                    });
                }
            }
        }
        for (&batch_id, &transaction_id) in &self.obligation_owner {
            let Some(record) = self.active.get(&transaction_id) else {
                return Err(OutputTransactionOwnershipError::OrphanedObligationOwner {
                    batch_id,
                    transaction_id,
                });
            };
            if record.descriptor.obligations().frame_batch_id() != Some(batch_id) {
                return Err(OutputTransactionOwnershipError::OrphanedObligationOwner {
                    batch_id,
                    transaction_id,
                });
            }
        }
        for record in self.active.values() {
            let Some(batch_id) = record
                .descriptor
                .obligations()
                .presentation_feedback_batch_id()
            else {
                continue;
            };
            match self.presentation_feedback_owner.get(&batch_id).copied() {
                Some(owner) if owner == record.descriptor.id() => {}
                Some(actual) => {
                    return Err(
                        OutputTransactionOwnershipError::WrongPresentationFeedbackOwner {
                            batch_id,
                            expected: record.descriptor.id(),
                            actual,
                        },
                    );
                }
                None => {
                    return Err(
                        OutputTransactionOwnershipError::MissingPresentationFeedbackOwner {
                            batch_id,
                        },
                    );
                }
            }
        }
        for (&batch_id, &transaction_id) in &self.presentation_feedback_owner {
            let Some(record) = self.active.get(&transaction_id) else {
                return Err(
                    OutputTransactionOwnershipError::OrphanedPresentationFeedbackOwner {
                        batch_id,
                        transaction_id,
                    },
                );
            };
            if record
                .descriptor
                .obligations()
                .presentation_feedback_batch_id()
                != Some(batch_id)
            {
                return Err(
                    OutputTransactionOwnershipError::OrphanedPresentationFeedbackOwner {
                        batch_id,
                        transaction_id,
                    },
                );
            }
        }
        let settling_records = self
            .active
            .values()
            .filter(|record| matches!(record.state, OutputTransactionState::Settling { .. }))
            .count() as u64;
        if settling_records != self.counters.active_settling_transactions {
            return Err(OutputTransactionOwnershipError::SettlingCountMismatch {
                records: settling_records,
                counter: self.counters.active_settling_transactions,
            });
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn forget_obligation_owner_for_test(&mut self, batch_id: CompositorFrameBatchId) {
        self.obligation_owner.remove(&batch_id);
    }

    pub(crate) fn submitted_transaction(
        &self,
        token: PageFlipToken,
        output_generation: u64,
    ) -> Option<OutputTransactionId> {
        self.active.values().find_map(|record| {
            (record.descriptor.output_generation() == output_generation
                && matches!(
                    record.state,
                    OutputTransactionState::Submitted {
                        token: submitted_token,
                        ..
                    } if submitted_token == token
                ))
            .then_some(record.descriptor.id())
        })
    }

    pub(crate) fn pending_direct_presentation_state(
        &self,
        candidate: DirectScanoutCandidateKey,
    ) -> Option<OutputPresentationStateKey> {
        self.active.values().find_map(|record| {
            (matches!(record.state, OutputTransactionState::Submitted { .. })
                && record.descriptor.direct_candidate_key() == Some(candidate))
            .then(|| record.descriptor.presentation_state_key())
        })
    }

    pub(crate) fn submitted_direct_presentation_state(&self) -> Option<OutputPresentationStateKey> {
        self.active.values().find_map(|record| {
            (matches!(record.state, OutputTransactionState::Submitted { .. })
                && record.descriptor.direct_candidate_key().is_some())
            .then(|| record.descriptor.presentation_state_key())
        })
    }

    pub(crate) fn has_queued_direct_candidate(&self, candidate: DirectScanoutCandidateKey) -> bool {
        self.active.values().any(|record| {
            matches!(record.state, OutputTransactionState::Queued { .. })
                && record.descriptor.direct_candidate_key() == Some(candidate)
        })
    }

    pub(crate) fn submitted_presentation_state(&self) -> Option<OutputPresentationStateKey> {
        self.active.values().find_map(|record| {
            matches!(record.state, OutputTransactionState::Submitted { .. })
                .then(|| record.descriptor.presentation_state_key())
        })
    }

    pub(crate) fn recent_terminal(&self) -> &VecDeque<OutputTransactionRecord> {
        &self.recent_terminal
    }

    pub(crate) fn take_settled_output_terminals(&mut self) -> Vec<SettledOutputTerminal> {
        self.settled_output_terminals.drain(..).collect()
    }

    pub(crate) const fn counters(&self) -> OutputTransactionCounters {
        self.counters
    }

    pub(crate) fn note_duplicate_settlement_attempt(&mut self) {
        self.counters.duplicate_settlement_attempts = self
            .counters
            .duplicate_settlement_attempts
            .saturating_add(1);
    }

    pub(crate) const fn last_created(&self) -> Option<OutputTransactionId> {
        self.last_created
    }

    // Inspect the existing ledger record once; no second hash lookup on
    // ordinary READY/QUEUED/SUBMITTED transitions.
    fn state_for_bound_transition(
        &self,
        id: OutputTransactionId,
    ) -> Result<OutputTransactionState, OutputTransactionError> {
        let record = self
            .active
            .get(&id)
            .ok_or(OutputTransactionError::UnknownTransaction)?;
        if matches!(
            record.descriptor().reservation(),
            FramePresentationReservation::DeferredVrr(_)
        ) {
            return Err(OutputTransactionError::DeferredBindingRejected);
        }
        Ok(record.state)
    }

    fn state(
        &self,
        id: OutputTransactionId,
    ) -> Result<OutputTransactionState, OutputTransactionError> {
        self.active
            .get(&id)
            .map(|record| record.state)
            .ok_or(OutputTransactionError::UnknownTransaction)
    }

    fn accept_state(
        &mut self,
        id: OutputTransactionId,
        terminal: OutputTransactionTerminal,
    ) -> Result<AcceptedTerminalTransition, OutputTransactionError> {
        let Some(state) = self.active.get(&id).map(|record| record.state) else {
            if let Some(state) = self
                .recent_terminal
                .iter()
                .find(|record| record.descriptor.id() == id)
                .map(|record| record.state)
            {
                if transition_for_terminal(terminal) == OutputTransactionTransitionKind::Presented {
                    self.counters.duplicate_settlement_attempts = self
                        .counters
                        .duplicate_settlement_attempts
                        .saturating_add(1);
                }
                return Err(
                    self.reject_invalid_transition(state, transition_for_terminal(terminal))
                );
            }
            return Err(self.reject_terminal(OutputTransactionError::UnknownTransaction));
        };
        if matches!(state, OutputTransactionState::Settling { .. })
            || matches!(state, OutputTransactionState::Terminal(_))
        {
            if transition_for_terminal(terminal) == OutputTransactionTransitionKind::Presented {
                self.counters.duplicate_settlement_attempts = self
                    .counters
                    .duplicate_settlement_attempts
                    .saturating_add(1);
            }
            return Err(self.reject_invalid_transition(state, transition_for_terminal(terminal)));
        }
        let obligations = self
            .active
            .get(&id)
            .expect("transaction state was observed above")
            .descriptor
            .obligations();
        if let Some(batch_id) = obligations.frame_batch_id()
            && self.obligation_owner.get(&batch_id).copied() != Some(id)
        {
            return Err(self.reject_terminal(OutputTransactionError::DuplicateObligationOwner));
        }
        let accepted = AcceptedTerminalTransition {
            transaction_id: id,
            obligations,
            prior_state: state,
            terminal,
        };
        self.active
            .get_mut(&id)
            .expect("transaction state was observed above")
            .state = OutputTransactionState::Settling { terminal };
        self.counters.terminal_transitions_accepted = self
            .counters
            .terminal_transitions_accepted
            .saturating_add(1);
        self.counters.active_settling_transactions =
            self.counters.active_settling_transactions.saturating_add(1);
        Ok(accepted)
    }

    pub(crate) fn rollback_settlement(
        &mut self,
        accepted: AcceptedTerminalTransition,
    ) -> Result<(), OutputTransactionError> {
        let state = self
            .active
            .get(&accepted.transaction_id)
            .map(|record| record.state)
            .ok_or_else(|| self.reject_terminal(OutputTransactionError::UnknownTransaction))?;
        if state
            != (OutputTransactionState::Settling {
                terminal: accepted.terminal,
            })
        {
            return Err(
                self.reject_invalid_transition(state, transition_for_terminal(accepted.terminal))
            );
        }
        self.active
            .get_mut(&accepted.transaction_id)
            .expect("settling transaction was observed above")
            .state = accepted.prior_state;
        self.counters.active_settling_transactions =
            self.counters.active_settling_transactions.saturating_sub(1);
        Ok(())
    }

    fn finish_settling(
        &mut self,
        accepted: AcceptedTerminalTransition,
    ) -> Result<(), OutputTransactionError> {
        self.finish_settling_inner(
            accepted.transaction_id,
            Some(accepted.prior_state),
            accepted.terminal,
            true,
        )
    }

    fn finish_settling_inner(
        &mut self,
        id: OutputTransactionId,
        prior_state: Option<OutputTransactionState>,
        terminal: OutputTransactionTerminal,
        validate_obligation_owner: bool,
    ) -> Result<(), OutputTransactionError> {
        let Some(record) = self.active.get(&id) else {
            return Err(self.reject_terminal(OutputTransactionError::UnknownTransaction));
        };
        if record.state != (OutputTransactionState::Settling { terminal }) {
            return Err(
                self.reject_invalid_transition(record.state, transition_for_terminal(terminal))
            );
        }
        if validate_obligation_owner
            && let Some(batch_id) = record.descriptor.obligations().frame_batch_id()
            && self.obligation_owner.get(&batch_id).copied() != Some(id)
        {
            return Err(self.reject_terminal(OutputTransactionError::DuplicateObligationOwner));
        }
        if validate_obligation_owner
            && let Some(batch_id) = record
                .descriptor
                .obligations()
                .presentation_feedback_batch_id()
            && self.presentation_feedback_owner.get(&batch_id).copied() != Some(id)
        {
            return Err(self.reject_terminal(OutputTransactionError::DuplicateObligationOwner));
        }
        self.finish_settling_committed(id, prior_state, terminal);
        Ok(())
    }

    fn finish_settling_committed(
        &mut self,
        id: OutputTransactionId,
        prior_state: Option<OutputTransactionState>,
        terminal: OutputTransactionTerminal,
    ) {
        if let Some(physical_terminal) = physical_terminal_for(prior_state, terminal)
            && !matches!(physical_terminal, OutputPhysicalTerminal::Presented)
        {
            self.settled_output_terminals
                .push_back(SettledOutputTerminal {
                    transaction_id: id,
                    physical_terminal,
                });
        }
        let mut record = self
            .active
            .remove(&id)
            .expect("validated settling transaction disappeared before commit");
        let content = record.descriptor.content();
        if let Some(batch_id) = record.descriptor.obligations().frame_batch_id()
            && self.obligation_owner.get(&batch_id).copied() == Some(id)
        {
            self.obligation_owner.remove(&batch_id);
        }
        if let Some(batch_id) = record
            .descriptor
            .obligations()
            .presentation_feedback_batch_id()
            && self.presentation_feedback_owner.get(&batch_id).copied() == Some(id)
        {
            self.presentation_feedback_owner.remove(&batch_id);
        }
        record.state = OutputTransactionState::Terminal(terminal);
        if self.recent_terminal.len() == self.history_capacity {
            self.recent_terminal.pop_front();
            self.counters.terminal_history_overwrites =
                self.counters.terminal_history_overwrites.saturating_add(1);
        }
        self.recent_terminal.push_back(record);
        self.counters.active_settling_transactions =
            self.counters.active_settling_transactions.saturating_sub(1);
        self.counters.terminal_transitions_finalized = self
            .counters
            .terminal_transitions_finalized
            .saturating_add(1);
        match terminal {
            OutputTransactionTerminal::Presented { .. } => {
                self.counters.presented = self.counters.presented.saturating_add(1);
                match content {
                    OutputTransactionContent::Composited { .. } => {
                        self.counters.presented_composited =
                            self.counters.presented_composited.saturating_add(1)
                    }
                    OutputTransactionContent::Direct { .. } => {
                        self.counters.presented_direct =
                            self.counters.presented_direct.saturating_add(1)
                    }
                    OutputTransactionContent::PlaneDelta { .. } | OutputTransactionContent::OverlayRetirement { .. } => {
                        self.counters.presented_plane_delta =
                            self.counters.presented_plane_delta.saturating_add(1)
                    }
                    OutputTransactionContent::CompatibilityImmediate { .. } => {
                        self.counters.immediate_presentations =
                            self.counters.immediate_presentations.saturating_add(1);
                        self.counters.immediate_presentations_finalized = self
                            .counters
                            .immediate_presentations_finalized
                            .saturating_add(1)
                    }
                }
            }
            OutputTransactionTerminal::Dropped { reason, .. } => {
                self.counters.dropped = self.counters.dropped.saturating_add(1);
                if matches!(reason, OutputTransactionDropReason::NoVisualChange)
                    && matches!(
                        content,
                        OutputTransactionContent::CompatibilityImmediate { .. }
                    )
                {
                    self.counters.compatibility_noops =
                        self.counters.compatibility_noops.saturating_add(1);
                }
            }
            OutputTransactionTerminal::Superseded { .. } => {
                self.counters.superseded = self.counters.superseded.saturating_add(1)
            }
            OutputTransactionTerminal::Failed { .. } => {
                self.counters.failed = self.counters.failed.saturating_add(1);
                if matches!(
                    content,
                    OutputTransactionContent::CompatibilityImmediate { .. }
                ) {
                    self.counters.immediate_presentation_failures = self
                        .counters
                        .immediate_presentation_failures
                        .saturating_add(1);
                    self.counters.compatibility_failures =
                        self.counters.compatibility_failures.saturating_add(1);
                }
            }
        }
        debug_assert_eq!(self.validate_terminal_ownership(), Ok(()));
    }

    fn reject_terminal(&mut self, error: OutputTransactionError) -> OutputTransactionError {
        self.counters.terminal_transitions_rejected = self
            .counters
            .terminal_transitions_rejected
            .saturating_add(1);
        error
    }

    fn reject_invalid_transition(
        &mut self,
        state: OutputTransactionState,
        requested: OutputTransactionTransitionKind,
    ) -> OutputTransactionError {
        let error = self.invalid_transition(state, requested);
        self.reject_terminal(error)
    }

    fn note_path_counter(
        &mut self,
        id: OutputTransactionId,
        update: impl FnOnce(&mut OutputTransactionCounters, OutputTransactionContent),
    ) {
        let Some(content) = self
            .active
            .get(&id)
            .map(|record| record.descriptor.content())
        else {
            return;
        };
        update(&mut self.counters, content);
    }

    fn invalid_transition(
        &mut self,
        state: OutputTransactionState,
        requested: OutputTransactionTransitionKind,
    ) -> OutputTransactionError {
        self.counters.invalid_transitions = self.counters.invalid_transitions.saturating_add(1);
        OutputTransactionError::InvalidTransition {
            from: state.kind(),
            requested,
        }
    }

    fn transition(
        &mut self,
        id: OutputTransactionId,
        _requested: OutputTransactionTransitionKind,
        apply: impl FnOnce(&mut OutputTransactionState) -> Result<(), OutputTransactionError>,
    ) -> Result<(), OutputTransactionError> {
        let record = self
            .active
            .get_mut(&id)
            .ok_or(OutputTransactionError::UnknownTransaction)?;
        apply(&mut record.state)
    }
}

const fn failure_stage_is_compatible(
    state: OutputTransactionStateKind,
    stage: OutputTransactionFailureStage,
) -> bool {
    match state {
        OutputTransactionStateKind::Built => matches!(
            stage,
            OutputTransactionFailureStage::RenderPreparation
                | OutputTransactionFailureStage::RenderExecution
                | OutputTransactionFailureStage::FenceExport
                | OutputTransactionFailureStage::KmsSubmit
        ),
        OutputTransactionStateKind::Ready => matches!(
            stage,
            OutputTransactionFailureStage::KmsSubmit
                | OutputTransactionFailureStage::BackendOwnershipTransfer
        ),
        OutputTransactionStateKind::ReadyUnbound => matches!(
            stage,
            OutputTransactionFailureStage::OutputLost
                | OutputTransactionFailureStage::SessionLost
                | OutputTransactionFailureStage::ShutdownAbandonment
        ),
        OutputTransactionStateKind::Queued => matches!(
            stage,
            OutputTransactionFailureStage::KmsSubmit
                | OutputTransactionFailureStage::BackendOwnershipTransfer
                | OutputTransactionFailureStage::OutputLost
                | OutputTransactionFailureStage::SessionLost
                | OutputTransactionFailureStage::ShutdownAbandonment
        ),
        OutputTransactionStateKind::Submitted => matches!(
            stage,
            OutputTransactionFailureStage::PageflipValidation
                | OutputTransactionFailureStage::OutputLost
                | OutputTransactionFailureStage::SessionLost
                | OutputTransactionFailureStage::ShutdownAbandonment
                | OutputTransactionFailureStage::BackendCompletion
        ),
        OutputTransactionStateKind::Settling | OutputTransactionStateKind::Terminal => false,
    }
}

const fn transition_for_terminal(
    terminal: OutputTransactionTerminal,
) -> OutputTransactionTransitionKind {
    match terminal {
        OutputTransactionTerminal::Presented { .. } => OutputTransactionTransitionKind::Presented,
        OutputTransactionTerminal::Dropped { .. } => OutputTransactionTransitionKind::Dropped,
        OutputTransactionTerminal::Superseded { .. } => OutputTransactionTransitionKind::Superseded,
        OutputTransactionTerminal::Failed { .. } => OutputTransactionTransitionKind::Failed,
    }
}

const fn physical_terminal_for(
    prior_state: Option<OutputTransactionState>,
    terminal: OutputTransactionTerminal,
) -> Option<OutputPhysicalTerminal> {
    match terminal {
        OutputTransactionTerminal::Presented { .. } => Some(OutputPhysicalTerminal::Presented),
        OutputTransactionTerminal::Dropped { reason, .. } => match reason {
            OutputTransactionDropReason::OutputDestroyed => {
                Some(OutputPhysicalTerminal::NoPageflip {
                    reason: OutputNoPageflipReason::OutputDestroyed,
                })
            }
            OutputTransactionDropReason::SessionSuspended => {
                Some(OutputPhysicalTerminal::NoPageflip {
                    reason: OutputNoPageflipReason::SessionSuspended,
                })
            }
            OutputTransactionDropReason::SafeAbandonment => {
                Some(OutputPhysicalTerminal::NoPageflip {
                    reason: OutputNoPageflipReason::SafeAbandonment,
                })
            }
            OutputTransactionDropReason::NoVisualChange => None,
        },
        OutputTransactionTerminal::Superseded { .. } => match prior_state {
            Some(state) if !matches!(state, OutputTransactionState::Submitted { .. }) => {
                Some(OutputPhysicalTerminal::NoPageflip {
                    reason: OutputNoPageflipReason::Superseded,
                })
            }
            _ => None,
        },
        OutputTransactionTerminal::Failed { .. } => match prior_state {
            Some(
                OutputTransactionState::Built
                | OutputTransactionState::Ready { .. }
                | OutputTransactionState::ReadyUnbound { .. }
                | OutputTransactionState::Queued { .. },
            ) => Some(OutputPhysicalTerminal::NoPageflip {
                reason: OutputNoPageflipReason::SubmissionRejected,
            }),
            _ => None,
        },
    }
}
