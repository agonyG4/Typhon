use super::scanout::{NativeScanoutBufferSnapshot, OutputFrameIdentitySnapshot, OutputFrameKey};
use oblivion_one::native::adaptive_buffering::{
    AdaptiveBufferingMode, FenceTimestampQuality, ProvenDeadlineMiss, RenderPrediction,
};
use oblivion_one::native::presentation_deadline::{
    PresentationTarget, PresentationTargetReason, TargetSelectionEvidence,
};
use oblivion_one::native::scheduler::{
    NativeOutputPacingMode, PipelineWaitReason, SchedulerDecision,
};
use std::collections::VecDeque;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc::{SyncSender, sync_channel},
};
#[path = "pacing_o1.rs"]
mod pacing_o1;
#[cfg(test)]
#[path = "predictive_o1_tests.rs"]
mod predictive_o1_tests;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct NativeOutputFrameId(u64);

impl NativeOutputFrameId {
    pub(crate) const fn get(self) -> u64 {
        self.0
    }
}

/// Identity allocated by pacing before the output backend has created a
/// concrete frame. It is a namespace of its own and is never reconstructed
/// from an ordinary scheduler frame ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PredictiveO1AttemptId(u64);

impl PredictiveO1AttemptId {
    #[cfg(test)]
    const fn new(value: u64) -> Self {
        Self(value)
    }

    pub(crate) const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct WorkerPacingReservationId(u64);

impl WorkerPacingReservationId {
    pub(crate) const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkerPacingTicket {
    reservation_id: WorkerPacingReservationId,
    frame_id: NativeOutputFrameId,
    ready_submit: bool,
    predictive_attempt_id: Option<PredictiveO1AttemptId>,
    physical_identity: Option<OutputFrameIdentitySnapshot>,
    physical_key: Option<OutputFrameKey>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnsubmittedPhysicalFrameLane {
    Active,
    Ready,
    Untracked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PreparedUnsubmittedPhysicalMetadataRebase {
    old_identity: OutputFrameIdentitySnapshot,
    new_identity: OutputFrameIdentitySnapshot,
    predictive_attempt_id: Option<PredictiveO1AttemptId>,
    advanced_intervals: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PreparedVrrPhysicalMetadataRebase {
    old_identity: OutputFrameIdentitySnapshot,
    new_identity: OutputFrameIdentitySnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PreparedFixedTargetPhysicalMetadataRebase {
    old_identity: OutputFrameIdentitySnapshot,
    new_identity: OutputFrameIdentitySnapshot,
    lane: UnsubmittedPhysicalFrameLane,
    predictive_attempt_id: Option<PredictiveO1AttemptId>,
}

impl WorkerPacingTicket {
    pub(crate) const fn reservation_id(self) -> WorkerPacingReservationId {
        self.reservation_id
    }

    pub(crate) const fn frame_id(self) -> NativeOutputFrameId {
        self.frame_id
    }

    pub(crate) const fn ready_submit(self) -> bool {
        self.ready_submit
    }

    pub(crate) const fn predictive_attempt_id(self) -> Option<PredictiveO1AttemptId> {
        self.predictive_attempt_id
    }

    pub(crate) const fn physical_identity(self) -> Option<OutputFrameIdentitySnapshot> {
        self.physical_identity
    }

    pub(crate) const fn physical_key(self) -> Option<OutputFrameKey> {
        self.physical_key
    }
}

#[derive(Debug)]
struct WorkerPacingReservationIdSequence {
    next: u64,
}

impl WorkerPacingReservationIdSequence {
    const fn new(next: u64) -> Self {
        Self { next }
    }

    fn next(&mut self) -> WorkerPacingReservationId {
        let id = WorkerPacingReservationId(self.next.max(1));
        self.next = id.0.checked_add(1).unwrap_or(1);
        id
    }
}

#[derive(Debug)]
struct PredictiveO1AttemptIdSequence {
    next: u64,
}

impl PredictiveO1AttemptIdSequence {
    const fn new(next: u64) -> Self {
        Self { next }
    }

    fn next(&mut self) -> PredictiveO1AttemptId {
        let id = PredictiveO1AttemptId(self.next.max(1));
        self.next = id.0.checked_add(1).unwrap_or(1);
        id
    }
}
#[derive(Debug)]
pub(crate) struct NativeOutputFrameIdSequence {
    next: u64,
}

impl NativeOutputFrameIdSequence {
    pub(crate) const fn new(next: u64) -> Self {
        Self { next }
    }

    pub(crate) fn next(&mut self) -> NativeOutputFrameId {
        let id = NativeOutputFrameId(self.next.max(1));
        self.next = id.0.checked_add(1).unwrap_or(1);
        id
    }
}

#[derive(Debug)]
pub(crate) struct BoundedSamples<const N: usize> {
    values: VecDeque<u64>,
}

impl<const N: usize> Default for BoundedSamples<N> {
    fn default() -> Self {
        Self {
            values: VecDeque::with_capacity(N),
        }
    }
}

impl<const N: usize> BoundedSamples<N> {
    pub(crate) fn record(&mut self, value: u64) {
        if N == 0 {
            return;
        }
        if self.values.len() == N {
            self.values.pop_front();
        }
        self.values.push_back(value);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.values.len()
    }

    pub(crate) fn percentiles(&self) -> (u64, u64, u64) {
        let mut values: Vec<_> = self.values.iter().copied().collect();
        values.sort_unstable();
        let percentile = |percent: usize| {
            if values.is_empty() {
                return 0;
            }
            let rank = (percent * values.len()).div_ceil(100).max(1);
            values[rank - 1]
        };
        (percentile(50), percentile(95), percentile(99))
    }
}

#[derive(Debug)]
pub(crate) struct BoundedSignedSamples<const N: usize> {
    values: VecDeque<i64>,
}

impl<const N: usize> Default for BoundedSignedSamples<N> {
    fn default() -> Self {
        Self {
            values: VecDeque::with_capacity(N),
        }
    }
}

impl<const N: usize> BoundedSignedSamples<N> {
    pub(crate) fn record(&mut self, value: i64) {
        if N == 0 {
            return;
        }
        if self.values.len() == N {
            self.values.pop_front();
        }
        self.values.push_back(value);
    }

    pub(crate) fn percentiles(&self) -> (i64, i64, i64) {
        let mut values: Vec<_> = self.values.iter().copied().collect();
        values.sort_unstable();
        let percentile = |percent: usize| {
            if values.is_empty() {
                return 0;
            }
            let rank = (percent * values.len()).div_ceil(100).max(1);
            values[rank - 1]
        };
        (percentile(50), percentile(95), percentile(99))
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RefreshMissBuckets {
    pub(crate) on_time: u64,
    pub(crate) missed_1x: u64,
    pub(crate) missed_2x: u64,
    pub(crate) missed_3x_or_more: u64,
}

impl RefreshMissBuckets {
    pub(crate) fn record(&mut self, elapsed_us: u64, refresh_interval_us: u64) {
        if refresh_interval_us == 0 {
            return;
        }
        let twice = elapsed_us.saturating_mul(2);
        if twice <= refresh_interval_us.saturating_mul(3) {
            self.on_time += 1;
        } else if twice <= refresh_interval_us.saturating_mul(5) {
            self.missed_1x += 1;
        } else if twice <= refresh_interval_us.saturating_mul(7) {
            self.missed_2x += 1;
        } else {
            self.missed_3x_or_more += 1;
        }
    }
}

fn is_active_refresh_interval(elapsed_us: u64, refresh_interval_us: u64) -> bool {
    refresh_interval_us != 0 && elapsed_us <= refresh_interval_us.saturating_mul(4)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PacingField {
    key: &'static str,
    value: String,
}

impl PacingField {
    pub(crate) fn str(key: &'static str, value: impl Into<String>) -> Self {
        Self {
            key,
            value: value.into(),
        }
    }
    pub(crate) fn u64(key: &'static str, value: u64) -> Self {
        Self::str(key, value.to_string())
    }
    pub(crate) fn option_u64(key: &'static str, value: Option<u64>) -> Self {
        value.map_or_else(|| Self::none(key), |v| Self::u64(key, v))
    }
    pub(crate) fn i64(key: &'static str, value: i64) -> Self {
        Self::str(key, value.to_string())
    }
    pub(crate) fn usize(key: &'static str, value: usize) -> Self {
        Self::str(key, value.to_string())
    }
    pub(crate) fn bool(key: &'static str, value: bool) -> Self {
        Self::str(key, if value { "true" } else { "false" })
    }
    pub(crate) fn option_usize(key: &'static str, value: Option<usize>) -> Self {
        value.map_or_else(|| Self::none(key), |v| Self::usize(key, v))
    }
    pub(crate) fn option_bool(key: &'static str, value: Option<bool>) -> Self {
        value.map_or_else(|| Self::none(key), |v| Self::bool(key, v))
    }
    pub(crate) fn none(key: &'static str) -> Self {
        Self::str(key, "none")
    }
}

pub(crate) fn pacing_line(event: &str, fields: &[PacingField]) -> String {
    let mut line = format!("typhon pacing: event={event}");
    for field in fields {
        line.push(' ');
        line.push_str(field.key);
        line.push('=');
        line.push_str(&field.value);
    }
    line
}

pub(crate) fn snapshot_fields(snapshot: NativeScanoutBufferSnapshot) -> Vec<PacingField> {
    vec![
        PacingField::str("backend", snapshot.backend.metric_name()),
        PacingField::option_usize("capacity", snapshot.capacity),
        PacingField::option_usize("current", snapshot.current),
        PacingField::option_usize("pending", snapshot.pending),
        PacingField::option_usize("ready", snapshot.ready),
        PacingField::option_usize("free_count", snapshot.free_count),
        PacingField::option_bool(
            "gbm_surface_has_free_buffers",
            snapshot.gbm_surface_has_free_buffers,
        ),
    ]
}

pub(crate) fn frame_id_field(frame_id: Option<NativeOutputFrameId>) -> PacingField {
    frame_id.map_or_else(
        || PacingField::none("frame_id"),
        |id| PacingField::u64("frame_id", id.get()),
    )
}

const PACING_SAMPLE_CAPACITY: usize = 4096;
const TARGET_TIMESTAMP_TOLERANCE_NS: u64 = 100_000;
const TRACE_QUEUE_CAPACITY: usize = 2_048;
const CONTENT_ATTRIBUTION_COUNT: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContentCadenceAttribution {
    CallbackHandoffLimited,
    ClientLimited,
    TargetLimited,
    RenderLimited,
    SubmitLimited,
    KmsLimited,
    TargetHit,
}

impl ContentCadenceAttribution {
    const fn index(self) -> usize {
        match self {
            Self::CallbackHandoffLimited => 0,
            Self::ClientLimited => 1,
            Self::TargetLimited => 2,
            Self::RenderLimited => 3,
            Self::SubmitLimited => 4,
            Self::KmsLimited => 5,
            Self::TargetHit => 6,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn classify_content_frame(
    callback_handoff_limited: bool,
    callback_reaction_ns: Option<u64>,
    fast_client_threshold_ns: u64,
    selected_target_distance: u64,
    actual_primary_distance: u64,
    target_selection: TargetSelectionEvidence,
    earliest_feasible_distance: u64,
    render_missed: bool,
    submit_missed: bool,
    kms_slipped: bool,
) -> ContentCadenceAttribution {
    if callback_handoff_limited {
        ContentCadenceAttribution::CallbackHandoffLimited
    } else if callback_reaction_ns.is_some_and(|reaction| reaction > fast_client_threshold_ns) {
        ContentCadenceAttribution::ClientLimited
    } else if target_selection.binding
        && earliest_feasible_distance < selected_target_distance
        && actual_primary_distance == selected_target_distance
    {
        ContentCadenceAttribution::TargetLimited
    } else if render_missed {
        ContentCadenceAttribution::RenderLimited
    } else if submit_missed {
        ContentCadenceAttribution::SubmitLimited
    } else if kms_slipped {
        ContentCadenceAttribution::KmsLimited
    } else {
        ContentCadenceAttribution::TargetHit
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FastClientCandidateOutcome {
    NotSeen,
    MissingSurface,
    NonExclusiveSurface,
    MissingCommit,
    MissingAdmission,
    CallbackHandoff,
    Qualified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PreparedFrameOrigin {
    #[default]
    Normal,
    ReactiveDouble,
    PredictiveO1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PredictiveO1Stage {
    Rendering,
    RenderReady,
    ReadyUnbound,
    Bound,
    WorkerQueued,
    Submitted,
    Presented,
}

const PREDICTIVE_O1_LIFECYCLE_CAPACITY: usize = 4;

#[derive(Debug, Clone, Copy)]
struct PredictiveO1LifecycleEntry {
    attempt_id: PredictiveO1AttemptId,
    physical_key: Option<OutputFrameKey>,
    /// Retained for diagnostics and state validation. This is not lifecycle
    /// identity because its target field may change during deferred O1.
    physical_state: Option<OutputFrameIdentitySnapshot>,
    stage: PredictiveO1Stage,
    observed_stages: u8,
}

impl PredictiveO1LifecycleEntry {
    const fn new(attempt_id: PredictiveO1AttemptId) -> Self {
        Self {
            attempt_id,
            physical_key: None,
            physical_state: None,
            stage: PredictiveO1Stage::Rendering,
            observed_stages: 1u8 << (PredictiveO1Stage::Rendering as u8),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PredictiveO1LifecycleLedger {
    entries: [Option<PredictiveO1LifecycleEntry>; PREDICTIVE_O1_LIFECYCLE_CAPACITY],
    peak_entries: u64,
}

impl Default for PredictiveO1LifecycleLedger {
    fn default() -> Self {
        Self {
            entries: [None; PREDICTIVE_O1_LIFECYCLE_CAPACITY],
            peak_entries: 0,
        }
    }
}

impl PredictiveO1LifecycleLedger {
    fn insert(&mut self, attempt_id: PredictiveO1AttemptId) -> Result<(), &'static str> {
        if self.contains_attempt(attempt_id) {
            return Err("Predictive O1 frame identity was admitted twice");
        }
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.is_none()) else {
            return Err("Predictive O1 lifecycle capacity was exceeded");
        };
        *entry = Some(PredictiveO1LifecycleEntry::new(attempt_id));
        let active_entries = self.active_entries();
        self.peak_entries = self.peak_entries.max(active_entries);
        Ok(())
    }

    fn contains_attempt(&self, attempt_id: PredictiveO1AttemptId) -> bool {
        self.entries
            .iter()
            .flatten()
            .any(|entry| entry.attempt_id == attempt_id)
    }

    fn contains_identity(&self, identity: PredictiveO1LifecycleIdentity) -> bool {
        self.entries.iter().flatten().any(|entry| match identity {
            PredictiveO1LifecycleIdentity::Attempt(attempt_id) => entry.attempt_id == attempt_id,
            PredictiveO1LifecycleIdentity::Physical(physical_key) => {
                entry.physical_key == Some(physical_key)
            }
        })
    }

    fn has_observed_stage(
        &self,
        identity: PredictiveO1LifecycleIdentity,
        stage: PredictiveO1Stage,
    ) -> bool {
        self.entries
            .iter()
            .flatten()
            .find(|entry| match identity {
                PredictiveO1LifecycleIdentity::Attempt(attempt_id) => {
                    entry.attempt_id == attempt_id
                }
                PredictiveO1LifecycleIdentity::Physical(physical_key) => {
                    entry.physical_key == Some(physical_key)
                }
            })
            .is_some_and(|entry| entry.observed_stages & (1u8 << (stage as u8)) != 0)
    }

    fn bind(
        &mut self,
        attempt_id: PredictiveO1AttemptId,
        physical_state: OutputFrameIdentitySnapshot,
    ) -> Result<(), &'static str> {
        if self
            .entries
            .iter()
            .flatten()
            .any(|entry| entry.physical_key == Some(OutputFrameKey::from(&physical_state)))
        {
            return Err("Predictive O1 physical identity was bound twice");
        }
        let Some(entry) = self
            .entries
            .iter_mut()
            .flatten()
            .find(|entry| entry.attempt_id == attempt_id)
        else {
            return Err("Predictive O1 attempt identity was not live");
        };
        if entry.physical_key.is_some() {
            return Err("Predictive O1 attempt identity was bound twice");
        }
        entry.physical_key = Some(OutputFrameKey::from(&physical_state));
        entry.physical_state = Some(physical_state);
        Ok(())
    }

    fn validate_physical_metadata_rebase(
        &self,
        attempt_id: PredictiveO1AttemptId,
        old_identity: OutputFrameIdentitySnapshot,
        new_identity: OutputFrameIdentitySnapshot,
    ) -> Result<(), &'static str> {
        let old_key = OutputFrameKey::from(&old_identity);
        if old_key != OutputFrameKey::from(&new_identity) {
            return Err("Predictive O1 metadata rebase changed physical frame identity");
        }
        let Some(entry) = self
            .entries
            .iter()
            .flatten()
            .find(|entry| entry.attempt_id == attempt_id)
        else {
            return Err("Predictive O1 attempt identity was not live for metadata rebase");
        };
        if entry.physical_key != Some(old_key) || entry.physical_state != Some(old_identity) {
            return Err("Predictive O1 lifecycle metadata disagrees with rebase source");
        }
        if entry.observed_stages & (1u8 << (PredictiveO1Stage::Bound as u8)) != 0
            || !stage_transition_is_valid(entry.stage, PredictiveO1Stage::Bound)
        {
            return Err("Predictive O1 lifecycle is not ready for late binding");
        }
        Ok(())
    }

    fn validate_fixed_target_metadata_rebase(
        &self,
        attempt_id: PredictiveO1AttemptId,
        old_identity: OutputFrameIdentitySnapshot,
        new_identity: OutputFrameIdentitySnapshot,
    ) -> Result<(), &'static str> {
        let old_key = OutputFrameKey::from(&old_identity);
        if old_key != OutputFrameKey::from(&new_identity) {
            return Err("Predictive O1 fixed-target rebase changed physical frame identity");
        }
        let Some(entry) = self
            .entries
            .iter()
            .flatten()
            .find(|entry| entry.attempt_id == attempt_id)
        else {
            return Err("Predictive O1 attempt identity was not live for target rebase");
        };
        if entry.physical_key != Some(old_key) || entry.physical_state != Some(old_identity) {
            return Err("Predictive O1 lifecycle metadata disagrees with target rebase source");
        }
        Ok(())
    }

    fn commit_fixed_target_metadata_rebase(
        &mut self,
        attempt_id: PredictiveO1AttemptId,
        old_identity: OutputFrameIdentitySnapshot,
        new_identity: OutputFrameIdentitySnapshot,
    ) {
        let entry = self
            .entries
            .iter_mut()
            .flatten()
            .find(|entry| entry.attempt_id == attempt_id)
            .expect("preflighted Predictive O1 lifecycle remains live");
        debug_assert_eq!(
            entry.physical_key,
            Some(OutputFrameKey::from(&old_identity))
        );
        debug_assert_eq!(entry.physical_state, Some(old_identity));
        entry.physical_state = Some(new_identity);
    }

    fn commit_physical_metadata_rebase(
        &mut self,
        attempt_id: PredictiveO1AttemptId,
        old_identity: OutputFrameIdentitySnapshot,
        new_identity: OutputFrameIdentitySnapshot,
    ) {
        let entry = self
            .entries
            .iter_mut()
            .flatten()
            .find(|entry| entry.attempt_id == attempt_id)
            .expect("preflighted Predictive O1 lifecycle remains live");
        debug_assert_eq!(
            entry.physical_key,
            Some(OutputFrameKey::from(&old_identity))
        );
        debug_assert_eq!(entry.physical_state, Some(old_identity));
        debug_assert!(stage_transition_is_valid(
            entry.stage,
            PredictiveO1Stage::Bound
        ));
        debug_assert_eq!(
            entry.observed_stages & (1u8 << (PredictiveO1Stage::Bound as u8)),
            0
        );
        entry.physical_state = Some(new_identity);
        entry.stage = PredictiveO1Stage::Bound;
        entry.observed_stages |= 1u8 << (PredictiveO1Stage::Bound as u8);
    }

    fn validate_worker_physical_state(
        &self,
        attempt_id: PredictiveO1AttemptId,
        identity: OutputFrameIdentitySnapshot,
    ) -> Result<(), &'static str> {
        let key = OutputFrameKey::from(&identity);
        let Some(entry) = self
            .entries
            .iter()
            .flatten()
            .find(|entry| entry.attempt_id == attempt_id)
        else {
            return Err("worker pacing ticket has no live Predictive O1 attempt");
        };
        if entry.physical_key != Some(key)
            || entry.physical_state != Some(identity)
            || entry.stage != PredictiveO1Stage::WorkerQueued
        {
            return Err("worker pacing ticket disagrees with Predictive O1 lifecycle state");
        }
        Ok(())
    }

    fn validate_submitted_physical_state(
        &self,
        attempt_id: PredictiveO1AttemptId,
        identity: OutputFrameIdentitySnapshot,
    ) -> Result<(), &'static str> {
        let key = OutputFrameKey::from(&identity);
        let Some(entry) = self
            .entries
            .iter()
            .flatten()
            .find(|entry| entry.attempt_id == attempt_id)
        else {
            return Err("submitted pacing owner has no live Predictive O1 attempt");
        };
        if entry.physical_key != Some(key)
            || entry.physical_state != Some(identity)
            || entry.stage != PredictiveO1Stage::Submitted
        {
            return Err("submitted pacing owner disagrees with Predictive O1 lifecycle state");
        }
        Ok(())
    }

    #[cfg(test)]
    fn physical_identity_for_attempt(
        &self,
        attempt_id: PredictiveO1AttemptId,
    ) -> Option<OutputFrameIdentitySnapshot> {
        self.entries
            .iter()
            .flatten()
            .find(|entry| entry.attempt_id == attempt_id)
            .and_then(|entry| entry.physical_state)
    }

    fn record_stage(
        &mut self,
        identity: PredictiveO1LifecycleIdentity,
        stage: PredictiveO1Stage,
    ) -> PredictiveO1StageRecord {
        let Some(entry) = self
            .entries
            .iter_mut()
            .flatten()
            .find(|entry| match identity {
                PredictiveO1LifecycleIdentity::Attempt(attempt_id) => {
                    entry.attempt_id == attempt_id
                }
                PredictiveO1LifecycleIdentity::Physical(physical_key) => {
                    entry.physical_key == Some(physical_key)
                }
            })
        else {
            return PredictiveO1StageRecord::Missing;
        };
        let bit = 1u8 << (stage as u8);
        if entry.observed_stages & bit != 0 {
            return PredictiveO1StageRecord::Duplicate;
        }
        if !stage_transition_is_valid(entry.stage, stage) {
            return PredictiveO1StageRecord::Invalid;
        }
        entry.stage = stage;
        entry.observed_stages |= bit;
        PredictiveO1StageRecord::Accepted
    }

    fn remove(&mut self, identity: PredictiveO1LifecycleIdentity) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|entry| {
            entry.is_some_and(|entry| match identity {
                PredictiveO1LifecycleIdentity::Attempt(attempt_id) => {
                    entry.attempt_id == attempt_id
                }
                PredictiveO1LifecycleIdentity::Physical(physical_key) => {
                    entry.physical_key == Some(physical_key)
                }
            })
        }) else {
            return false;
        };
        *entry = None;
        true
    }

    fn active_entries(&self) -> u64 {
        self.entries.iter().filter(|entry| entry.is_some()).count() as u64
    }

    fn drain(&mut self) -> u64 {
        let count = self.active_entries();
        self.entries = [None; PREDICTIVE_O1_LIFECYCLE_CAPACITY];
        count
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PredictiveO1LifecycleIdentity {
    Attempt(PredictiveO1AttemptId),
    Physical(OutputFrameKey),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PredictiveO1StageRecord {
    Accepted,
    Duplicate,
    Invalid,
    Missing,
}

const fn lifecycle_identity(
    attempt_id: Option<PredictiveO1AttemptId>,
    physical_key: Option<OutputFrameKey>,
) -> Option<PredictiveO1LifecycleIdentity> {
    match (attempt_id, physical_key) {
        (_, Some(key)) => Some(PredictiveO1LifecycleIdentity::Physical(key)),
        (Some(attempt), None) => Some(PredictiveO1LifecycleIdentity::Attempt(attempt)),
        (None, None) => None,
    }
}

const fn stage_transition_is_valid(from: PredictiveO1Stage, to: PredictiveO1Stage) -> bool {
    matches!(
        (from, to),
        (PredictiveO1Stage::Rendering, PredictiveO1Stage::RenderReady)
            | (
                PredictiveO1Stage::RenderReady,
                PredictiveO1Stage::ReadyUnbound
            )
            | (PredictiveO1Stage::RenderReady, PredictiveO1Stage::Bound)
            | (PredictiveO1Stage::RenderReady, PredictiveO1Stage::Submitted)
            | (
                PredictiveO1Stage::RenderReady,
                PredictiveO1Stage::WorkerQueued
            )
            | (PredictiveO1Stage::ReadyUnbound, PredictiveO1Stage::Bound)
            | (PredictiveO1Stage::Bound, PredictiveO1Stage::WorkerQueued)
            | (PredictiveO1Stage::Bound, PredictiveO1Stage::Submitted)
            | (
                PredictiveO1Stage::WorkerQueued,
                PredictiveO1Stage::Submitted
            )
            | (PredictiveO1Stage::Submitted, PredictiveO1Stage::Presented)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PredictiveReadyTerminal {
    Presented,
    AbandonedIdentity,
    AbandonedGeneration,
    OvertakenReady,
    OvertakenWorkerQueued,
    OtherSafeAbandonment,
    Failed,
    InvalidStage,
}

#[derive(Debug)]
struct NativeTraceSink {
    sender: SyncSender<String>,
    dropped: Arc<AtomicU64>,
}

impl NativeTraceSink {
    fn new() -> Self {
        let (sender, receiver) = sync_channel(TRACE_QUEUE_CAPACITY);
        let _ = oblivion_one::native::scheduling_qos::spawn_background(
            "typhon-frame-pacing-trace",
            move || {
                while let Ok(line) = receiver.recv() {
                    println!("{line}");
                }
            },
        );
        Self {
            sender,
            dropped: Arc::new(AtomicU64::new(0)),
        }
    }

    fn send(&self, line: String) {
        if self.sender.try_send(line).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn dropped_entries(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

#[derive(Debug)]
pub(crate) struct NativeFramePacing {
    enabled: bool,
    summary_enabled: bool,
    trace: Option<NativeTraceSink>,
    ids: NativeOutputFrameIdSequence,
    predictive_o1_attempt_ids: PredictiveO1AttemptIdSequence,
    worker_reservation_ids: WorkerPacingReservationIdSequence,
    pub(crate) active: Option<NativeOutputFrameId>,
    active_predictive_attempt: Option<PredictiveO1AttemptId>,
    active_physical_identity: Option<OutputFrameIdentitySnapshot>,
    active_physical_key: Option<OutputFrameKey>,
    active_origin: PreparedFrameOrigin,
    render_worker_owner: Option<NativeOutputFrameId>,
    pub(crate) active_queued_ns: Option<u64>,
    active_queued_frame_id: Option<NativeOutputFrameId>,
    pub(crate) pending: Option<NativeOutputFrameId>,
    pending_predictive_attempt: Option<PredictiveO1AttemptId>,
    pending_physical_identity: Option<OutputFrameIdentitySnapshot>,
    pending_physical_key: Option<OutputFrameKey>,
    pending_token: Option<u64>,
    pub(crate) ready: Option<NativeOutputFrameId>,
    ready_predictive_attempt: Option<PredictiveO1AttemptId>,
    ready_physical_identity: Option<OutputFrameIdentitySnapshot>,
    ready_physical_key: Option<OutputFrameKey>,
    ready_waiting_frame_id: Option<NativeOutputFrameId>,
    worker_reservation: Option<WorkerPacingTicket>,
    active_worker_reservation_id: Option<WorkerPacingReservationId>,
    ready_worker_reservation_id: Option<WorkerPacingReservationId>,
    pub(crate) render_ahead_attempts: u64,
    pub(crate) render_ahead_successes: u64,
    pub(crate) wait_for_buffer_count: u64,
    pub(crate) ready_submit_count: u64,
    pub(crate) reactive_double_frames: u64,
    pub(crate) reactive_double_immediate_submits: u64,
    pub(crate) reactive_double_actual_misses: u64,
    pub(crate) advisory_dispatch_slips: u64,
    pub(crate) predictive_triple_frames: u64,
    pub(crate) predictive_render_ahead_attempts: u64,
    pub(crate) predictive_render_ahead_ready: u64,
    pub(crate) predictive_ready_submits: u64,
    pub(crate) predictive_ready_created: u64,
    pub(crate) predictive_ready_submitted: u64,
    pub(crate) predictive_o1_created: u64,
    pub(crate) predictive_o1_render_ready: u64,
    pub(crate) predictive_o1_ready_unbound: u64,
    pub(crate) predictive_o1_bound: u64,
    pub(crate) predictive_o1_worker_queued: u64,
    pub(crate) predictive_o1_submitted: u64,
    pub(crate) predictive_o1_presented: u64,
    pub(crate) predictive_o1_invalid_stage_transitions: u64,
    pub(crate) predictive_o1_stale_stage_events: u64,
    pub(crate) predictive_o1_abandoned_identity: u64,
    pub(crate) predictive_o1_abandoned_generation: u64,
    pub(crate) predictive_o1_other_safe_abandonment: u64,
    pub(crate) predictive_o1_failed: u64,
    pub(crate) predictive_o1_invalid_stage_terminalized: u64,
    pub(crate) predictive_o1_current_at_shutdown: u64,
    pub(crate) predictive_unbound_created: u64,
    pub(crate) predictive_unbound_ready: u64,
    pub(crate) predictive_bound_after_predecessor_pageflip: u64,
    pub(crate) predictive_bound_after_render_completion: u64,
    pub(crate) predictive_binding_advanced_intervals: u64,
    pub(crate) predictive_unbound_abandoned_identity: u64,
    pub(crate) predictive_unbound_abandoned_generation: u64,
    pub(crate) predictive_ready_overtaken_ready: u64,
    pub(crate) predictive_ready_overtaken_worker_queued: u64,
    pub(crate) predictive_ready_other_safe_abandonment: u64,
    pub(crate) predictive_ready_failed: u64,
    pub(crate) predictive_ready_current_at_shutdown: u64,
    pub(crate) normal_ready_wait_count: u64,
    pub(crate) ready_pull_in_attempts: u64,
    pub(crate) ready_pull_in_successes: u64,
    pub(crate) ready_pull_in_rejected_too_late: u64,
    pub(crate) ready_pull_in_rejected_owned: u64,
    pub(crate) ready_pull_in_rejected_identity: u64,
    pub(crate) ready_pull_in_advanced_intervals: u64,
    pub(crate) scheduled_normal_target_count: u64,
    pub(crate) expired_deadline_wait_count: u64,
    pub(crate) repeated_immediate_timer_wake_count: u64,
    pub(crate) multiple_deadline_owner_violation_count: u64,
    pub(crate) adaptive_triple_entries_predicted: u64,
    pub(crate) adaptive_triple_entries_proven_render_miss: u64,
    pub(crate) adaptive_triple_entries_proven_submit_miss: u64,
    pub(crate) adaptive_triple_entries_proven_presentation_miss: u64,
    pub(crate) adaptive_triple_exits: u64,
    pub(crate) o1_credit2_useful_hits: u64,
    pub(crate) o1_credit2_unnecessary_hits: u64,
    pub(crate) o1_credit2_ineffective_misses: u64,
    pub(crate) o1_credit2_granted_not_consumed: u64,
    pub(crate) o1_credit2_drain_events: u64,
    pub(crate) o1_credit2_refill_suppressed_while_draining: u64,
    o1_credit2_pending_grant: bool,
    pub(crate) sync_file_info_exact: u64,
    pub(crate) sync_file_info_approximate: u64,
    pipeline_waits: [u64; 10],
    wake_lateness: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    slot_hold: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    ready_age: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    target_error: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    target_error_signed: BoundedSignedSamples<PACING_SAMPLE_CAPACITY>,
    target_interval_distance: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    ready_waiting_for_target: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    atomic_submit: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    pageflip_intervals: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    active_pageflip_intervals: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    commit_to_present: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    callback_admission_to_next_commit: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    client_commit_to_render_start: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    render_start_to_ready: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    ready_to_submit: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    submit_to_pageflip: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    selected_target_distance_intervals: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    actual_primary_distance_intervals: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    fast_client_primary_present_intervals: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    fast_client_actual_primary_distance_intervals: BoundedSamples<PACING_SAMPLE_CAPACITY>,
    reactive_target_early_by_intervals: u64,
    predictive_target_early_by_intervals: u64,
    reactive_target_late_by_intervals: u64,
    predictive_target_late_by_intervals: u64,
    fast_client_samples: u64,
    slow_client_samples: u64,
    pub(crate) fast_candidate_seen: u64,
    pub(crate) fast_candidate_qualified: u64,
    pub(crate) fast_candidate_rejected_missing_surface: u64,
    pub(crate) fast_candidate_rejected_nonexclusive_surface: u64,
    pub(crate) fast_candidate_rejected_missing_commit: u64,
    pub(crate) fast_candidate_rejected_missing_admission: u64,
    pub(crate) fast_candidate_rejected_callback_handoff: u64,
    pub(crate) fast_continuity_seeded: u64,
    pub(crate) fast_continuity_sampled: u64,
    pub(crate) fast_continuity_broken_surface_change: u64,
    pub(crate) fast_continuity_broken_nonmonotonic_commit: u64,
    pub(crate) fast_continuity_broken_missing_previous_present: u64,
    fast_client_continuous_samples: u64,
    fast_client_target_hit: u64,
    fast_client_target_limited: u64,
    fast_client_render_limited: u64,
    fast_client_submit_limited: u64,
    fast_client_kms_limited: u64,
    fast_client_misses: RefreshMissBuckets,
    physical_claim_overtake_ready: u64,
    physical_claim_overtake_worker_queued: u64,
    physical_claim_overtake_recoveries: u64,
    physical_claim_overtake_recovery_failures: u64,
    physical_claim_fatal_violations: u64,
    physical_claim_floor_corrections: u64,
    content_attribution: [u64; CONTENT_ATTRIBUTION_COUNT],
    last_prediction: Option<RenderPrediction>,
    last_primary_sequence: Option<u64>,
    misses: RefreshMissBuckets,
    last_pageflip_ns: Option<u64>,
    last_fast_client_surface_id: Option<u32>,
    last_fast_client_commit_ns: Option<u64>,
    last_fast_client_presented_ns: Option<u64>,
    idle_intervals_excluded: u64,
    early_presentation_count: u64,
    late_presentation_count: u64,
    ready_waiting_for_target_count: u64,
    ready_waiting_started_ns: Option<u64>,
    last_immediate_timer_deadline: Option<u64>,
    predictive_o1_lifecycle: PredictiveO1LifecycleLedger,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ExplicitPresentationObservation {
    pub(crate) planned_sequence: u64,
    pub(crate) actual_sequence: u64,
    pub(crate) target_ns: u64,
    pub(crate) presented_ns: u64,
    pub(crate) composite_started_ns: u64,
    pub(crate) rendered_ns: u64,
    pub(crate) submit_started_ns: u64,
    pub(crate) submit_returned_ns: u64,
    pub(crate) reactive_double: bool,
    pub(crate) target_reason: PresentationTargetReason,
    pub(crate) target_selection: TargetSelectionEvidence,
    pub(crate) previous_primary_sequence: Option<u64>,
    pub(crate) client_commit_ns: Option<u64>,
    pub(crate) callback_reaction_ns: Option<u64>,
    pub(crate) callback_admission_ns: Option<u64>,
    pub(crate) callback_surface_id: Option<u32>,
    pub(crate) callback_surface_is_exclusive: bool,
    pub(crate) refresh_interval_ns: u64,
    pub(crate) render_missed: bool,
    pub(crate) submit_missed: bool,
    pub(crate) kms_slipped: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NativeBufferingMetrics {
    pub(crate) reactive_double_frames: u64,
    pub(crate) predictive_triple_frames: u64,
    pub(crate) render_ahead_attempts: u64,
    pub(crate) render_ahead_ready: u64,
    pub(crate) ready_submits: u64,
    pub(crate) triple_entries_predicted: u64,
    pub(crate) triple_entries_render_miss: u64,
    pub(crate) triple_entries_submit_miss: u64,
    pub(crate) triple_entries_presentation_miss: u64,
    pub(crate) triple_exits: u64,
    pub(crate) o1_credit2_useful_hits: u64,
    pub(crate) o1_credit2_unnecessary_hits: u64,
    pub(crate) o1_credit2_ineffective_misses: u64,
    pub(crate) o1_credit2_granted_not_consumed: u64,
    pub(crate) o1_credit2_drain_events: u64,
    pub(crate) o1_credit2_refill_suppressed_while_draining: u64,
    pub(crate) ready_pull_in_attempts: u64,
    pub(crate) ready_pull_in_successes: u64,
    pub(crate) ready_pull_in_rejected_too_late: u64,
    pub(crate) ready_pull_in_rejected_owned: u64,
    pub(crate) ready_pull_in_rejected_identity: u64,
    pub(crate) ready_pull_in_advanced_intervals: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NativePacingTimingMetrics {
    pub(crate) wake_lateness: (u64, u64, u64),
    pub(crate) target_error: (u64, u64, u64),
    pub(crate) pageflip_interval: (u64, u64, u64),
    pub(crate) active_pageflip_interval: (u64, u64, u64),
    pub(crate) commit_to_present: (u64, u64, u64),
    pub(crate) missed_refresh_1x: u64,
    pub(crate) missed_refresh_2x: u64,
    pub(crate) missed_refresh_3x_or_more: u64,
}

mod content_cadence;
mod metrics;
mod physical_ownership;
mod predictive_lifecycle;
mod presentation;
mod ready;
mod render_attempt;
mod setup;
mod worker_submission;

#[cfg(test)]
#[allow(unused_must_use)]
mod tests;
