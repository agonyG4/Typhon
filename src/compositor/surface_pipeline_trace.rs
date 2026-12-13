#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_mode_accepts_ring_and_stream_values() {
        assert_eq!(trace_mode_from_value(None), (false, false));
        assert_eq!(trace_mode_from_value(Some("0")), (false, false));
        assert_eq!(trace_mode_from_value(Some("on")), (true, false));
        assert_eq!(trace_mode_from_value(Some("stream")), (true, true));
    }

    #[test]
    fn streamed_record_line_carries_absolute_monotonic_time() {
        let record = SurfacePipelineRecord::commit_captured(7, SurfaceCommitSequence(11));
        let ring = format_record(&record, None);
        let streamed = format_record(&record, Some(42));
        assert!(ring.starts_with("typhon_surface_pipeline timestamp_ns="));
        assert!(!ring.contains("monotonic_ns="));
        assert_eq!(streamed, format!("{ring} monotonic_ns=42"));
    }

    #[test]
    fn disabled_trace_retains_no_records() {
        let mut trace = SurfacePipelineTrace::new(false, 4);
        trace.record(SurfacePipelineRecord::commit_captured(
            7,
            SurfaceCommitSequence(11),
        ));
        assert_eq!(trace.len(), 0);
    }

    #[test]
    fn runtime_capture_writes_lines_only_while_running_and_restores_disabled_state() {
        let dir = std::env::temp_dir().join(format!(
            "typhon-surface-capture-{}-{}",
            std::process::id(),
            crate::native::event_loop::monotonic_now_ns().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("capture.surface.log");
        let mut trace = SurfacePipelineTrace::new(false, 4);
        assert!(!trace.enabled());
        trace.start_capture(&path).unwrap();
        assert!(trace.enabled());
        assert!(trace.start_capture(&path).is_err(), "one capture at a time");
        trace.record(SurfacePipelineRecord::commit_captured(
            7,
            SurfaceCommitSequence(11),
        ));
        trace.record(SurfacePipelineRecord::commit_captured(
            7,
            SurfaceCommitSequence(12),
        ));
        trace.stop_capture();
        assert!(!trace.enabled(), "capture must not leave recording on");
        assert_eq!(trace.len(), 0, "runtime capture keeps no ring");
        trace.record(SurfacePipelineRecord::commit_captured(
            7,
            SurfaceCommitSequence(13),
        ));
        let written = std::fs::read_to_string(&path).unwrap();
        let lines = written.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|line| line.contains(" monotonic_ns=")));
        assert!(lines[1].contains("commit_sequence=12"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn enabled_trace_retains_the_first_event_before_the_ring_has_entries() {
        let mut trace = SurfacePipelineTrace::new(true, 4);
        assert!(trace.enabled());
        trace.record(SurfacePipelineRecord::commit_captured(
            7,
            SurfaceCommitSequence(11),
        ));
        assert_eq!(trace.len(), 1);
    }

    #[test]
    fn trace_is_bounded_and_preserves_newest_lineage() {
        let mut trace = SurfacePipelineTrace::new(true, 2);
        trace.record(SurfacePipelineRecord::commit_captured(
            7,
            SurfaceCommitSequence(1),
        ));
        trace.record(SurfacePipelineRecord::transaction_queued(
            7,
            SurfaceCommitSequence(1),
            9,
        ));
        trace.record(SurfacePipelineRecord::scene_sampled(
            7,
            SurfaceCommitSequence(1),
            12,
        ));

        let records = trace.records().collect::<Vec<_>>();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].kind, SurfacePipelineEvent::TransactionQueued);
        assert_eq!(records[1].kind, SurfacePipelineEvent::SceneSampled);
        assert_eq!(records[1].surface_id, 7);
        assert_eq!(records[1].commit_sequence, SurfaceCommitSequence(1));
        assert_eq!(records[1].output_frame_id, Some(12));
    }

    #[test]
    fn commit_to_frame_lineage_keeps_numeric_identity() {
        let mut trace = SurfacePipelineTrace::new(true, 16);
        trace.record(SurfacePipelineRecord::commit_captured(
            7,
            SurfaceCommitSequence(41),
        ));
        trace.record(SurfacePipelineRecord::transaction_queued(
            7,
            SurfaceCommitSequence(41),
            99,
        ));
        trace.record(SurfacePipelineRecord::scene_sampled(
            7,
            SurfaceCommitSequence(41),
            100,
        ));
        trace.record(SurfacePipelineRecord::output_presented(
            7,
            SurfaceCommitSequence(41),
            100,
            101,
        ));

        let records = trace.records().collect::<Vec<_>>();
        assert_eq!(records[0].kind, SurfacePipelineEvent::CommitCaptured);
        assert_eq!(records[1].surface_tree_transaction_id, Some(99));
        assert_eq!(records[2].output_frame_id, Some(100));
        assert_eq!(records[3].pageflip_token, Some(101));
        assert!(
            records.iter().all(|record| record.surface_id == 7
                && record.commit_sequence == SurfaceCommitSequence(41))
        );
    }

    #[test]
    fn blocked_and_terminal_lineage_events_keep_commit_identity() {
        let mut trace = SurfacePipelineTrace::new(true, 32);
        for kind in [
            SurfacePipelineEvent::AcquirePending,
            SurfacePipelineEvent::AcquireReady,
            SurfacePipelineEvent::FifoWaitBlocked,
            SurfacePipelineEvent::FifoWaitReleased,
            SurfacePipelineEvent::CommitTimingBlocked,
            SurfacePipelineEvent::CommitTimingReleased,
            SurfacePipelineEvent::CommitDiscarded,
            SurfacePipelineEvent::CommitSuperseded,
            SurfacePipelineEvent::TransactionAbandoned,
            SurfacePipelineEvent::SurfaceDetached,
        ] {
            trace.record(SurfacePipelineRecord::for_event(
                kind,
                9,
                SurfaceCommitSequence(17),
            ));
        }

        let records = trace.records().collect::<Vec<_>>();
        assert_eq!(records.len(), 10);
        assert!(records.iter().all(|record| {
            record.surface_id == 9 && record.commit_sequence == SurfaceCommitSequence(17)
        }));
        assert_eq!(records[2].kind, SurfacePipelineEvent::FifoWaitBlocked);
        assert_eq!(records[4].kind, SurfacePipelineEvent::CommitTimingBlocked);
        assert_eq!(records[6].kind, SurfacePipelineEvent::CommitDiscarded);
        assert_eq!(records[8].kind, SurfacePipelineEvent::TransactionAbandoned);
    }
}
use std::collections::VecDeque;

use super::{CompositorState, SurfaceCommitSequence};

pub(crate) const SURFACE_PIPELINE_TRACE_CAPACITY: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfacePipelineEvent {
    CommitCaptured,
    AcquirePending,
    AcquireReady,
    AcquireReadyDiscarded,
    FifoBarrierSet,
    FifoBarrierPresented,
    FifoBarrierFallback,
    FifoBarrierTeardown,
    FifoWaitBlocked,
    FifoWaitReleased,
    CommitTimingCaptured,
    CommitTimingBlocked,
    CommitTimingReleased,
    TransactionQueued,
    TransactionPromoted,
    SceneResolved,
    SceneSampled,
    FrameBatchBuilt,
    FrameCallbacksDeferred,
    FrameCallbacksAdmitted,
    FrameCallbackQueuedVisible,
    FrameCallbackQueuedDeferred,
    FrameCallbackDone,
    OutputFrameRendered,
    OutputFrameSubmitted,
    OutputFramePresented,
    PresentationFeedbackCompleted,
    BufferReleaseCompleted,
    CommitDiscarded,
    PublicationRejected,
    CommitSuperseded,
    TransactionAbandoned,
    SurfaceDetached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SurfacePipelineRejectionReason {
    SurfaceGone,
    OwnerGone,
    TerminalClient,
    StaleSurfaceGeneration,
    ColorContract,
    AlreadyPublished,
    SupersededByNewerAttachment,
}

impl SurfacePipelineRejectionReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::SurfaceGone => "surface_gone",
            Self::OwnerGone => "owner_gone",
            Self::TerminalClient => "terminal_client",
            Self::StaleSurfaceGeneration => "stale_surface_generation",
            Self::ColorContract => "color_contract",
            Self::AlreadyPublished => "already_published",
            Self::SupersededByNewerAttachment => "superseded_by_newer_attachment",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SurfacePipelineRecord {
    pub(crate) timestamp_ns: u64,
    pub(crate) kind: SurfacePipelineEvent,
    pub(crate) surface_id: u32,
    pub(crate) surface_generation: Option<u64>,
    pub(crate) commit_sequence: SurfaceCommitSequence,
    pub(crate) buffer_id: Option<u64>,
    pub(crate) buffer_generation: Option<u64>,
    pub(crate) xwayland_generation: Option<u64>,
    pub(crate) association_serial: Option<u64>,
    pub(crate) frame_batch_id: Option<u64>,
    pub(crate) surface_tree_transaction_id: Option<u64>,
    pub(crate) output_transaction_id: Option<u64>,
    pub(crate) output_frame_id: Option<u64>,
    pub(crate) pageflip_token: Option<u64>,
    pub(crate) rejection_reason: Option<SurfacePipelineRejectionReason>,
}

impl SurfacePipelineRecord {
    fn base(surface_id: u32, commit_sequence: SurfaceCommitSequence) -> Self {
        Self {
            timestamp_ns: super::protocol_error_trace::protocol_error_timestamp_ns(),
            kind: SurfacePipelineEvent::CommitCaptured,
            surface_id,
            surface_generation: None,
            commit_sequence,
            buffer_id: None,
            buffer_generation: None,
            xwayland_generation: None,
            association_serial: None,
            frame_batch_id: None,
            surface_tree_transaction_id: None,
            output_transaction_id: None,
            output_frame_id: None,
            pageflip_token: None,
            rejection_reason: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn commit_captured(surface_id: u32, commit_sequence: SurfaceCommitSequence) -> Self {
        Self::base(surface_id, commit_sequence)
    }

    pub(crate) fn for_event(
        kind: SurfacePipelineEvent,
        surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
    ) -> Self {
        Self {
            kind,
            ..Self::base(surface_id, commit_sequence)
        }
    }

    #[cfg(test)]
    pub(crate) fn transaction_queued(
        surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
        transaction_id: u64,
    ) -> Self {
        Self {
            kind: SurfacePipelineEvent::TransactionQueued,
            surface_tree_transaction_id: Some(transaction_id),
            ..Self::base(surface_id, commit_sequence)
        }
    }

    #[cfg(test)]
    pub(crate) fn scene_sampled(
        surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
        output_frame_id: u64,
    ) -> Self {
        Self {
            kind: SurfacePipelineEvent::SceneSampled,
            output_frame_id: Some(output_frame_id),
            ..Self::base(surface_id, commit_sequence)
        }
    }

    #[cfg(test)]
    pub(crate) fn output_presented(
        surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
        output_frame_id: u64,
        pageflip_token: u64,
    ) -> Self {
        Self {
            kind: SurfacePipelineEvent::OutputFramePresented,
            output_frame_id: Some(output_frame_id),
            pageflip_token: Some(pageflip_token),
            ..Self::base(surface_id, commit_sequence)
        }
    }
}

impl CompositorState {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::compositor) fn trace_surface_pipeline_event(
        &mut self,
        kind: SurfacePipelineEvent,
        surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
        buffer_id: Option<u64>,
        frame_batch_id: Option<u64>,
        surface_tree_transaction_id: Option<u64>,
        output_transaction_id: Option<u64>,
        output_frame_id: Option<u64>,
        pageflip_token: Option<u64>,
    ) {
        self.trace_surface_pipeline_event_with_reason(
            kind,
            surface_id,
            commit_sequence,
            buffer_id,
            frame_batch_id,
            surface_tree_transaction_id,
            output_transaction_id,
            output_frame_id,
            pageflip_token,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::compositor) fn trace_surface_pipeline_event_with_reason(
        &mut self,
        kind: SurfacePipelineEvent,
        surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
        buffer_id: Option<u64>,
        frame_batch_id: Option<u64>,
        surface_tree_transaction_id: Option<u64>,
        output_transaction_id: Option<u64>,
        output_frame_id: Option<u64>,
        pageflip_token: Option<u64>,
        rejection_reason: Option<SurfacePipelineRejectionReason>,
    ) {
        if !self.surface_pipeline_trace.enabled() {
            return;
        }
        let mut record = SurfacePipelineRecord::for_event(kind, surface_id, commit_sequence);
        record.surface_generation = self
            .surface_presentation_generations
            .get(&surface_id)
            .copied();
        record.buffer_id = buffer_id;
        record.frame_batch_id = frame_batch_id;
        record.surface_tree_transaction_id = surface_tree_transaction_id;
        record.output_transaction_id = output_transaction_id;
        record.output_frame_id = output_frame_id;
        record.pageflip_token = pageflip_token;
        record.rejection_reason = rejection_reason;

        if let Some(xwayland_state) = self.xwayland.surface_states.get(&surface_id) {
            record.xwayland_generation = Some(xwayland_state.generation.get());
            record.association_serial = self
                .xwayland
                .associations
                .serial_for_surface(surface_id)
                .map(|(_, serial)| serial.get());
        }

        self.surface_pipeline_trace.record(record);
    }

    /// This records a real callback event for one surface, unlike the batch
    /// events which describe every active surface. Sequence/buffer describe
    /// the current published content, not necessarily the callback's commit.
    pub(in crate::compositor) fn trace_frame_callback_surface(
        &mut self,
        kind: SurfacePipelineEvent,
        surface_id: u32,
    ) {
        if !self.surface_pipeline_trace_enabled() {
            return;
        }
        let publication = self.surface_publications.get(&surface_id);
        let sequence = publication
            .and_then(|p| p.latest_published)
            .unwrap_or_default();
        let buffer_id = publication
            .and_then(|p| p.latest_published_buffer_id)
            .map(|id| id.get());
        self.trace_surface_pipeline_event(
            kind, surface_id, sequence, buffer_id, None, None, None, None, None,
        );
    }

    pub(in crate::compositor) fn surface_pipeline_trace_enabled(&self) -> bool {
        self.surface_pipeline_trace.enabled()
    }

    pub(in crate::compositor) fn trace_surface_pipeline_active_surfaces(
        &mut self,
        kind: SurfacePipelineEvent,
        frame_batch_id: Option<u64>,
        output_transaction_id: Option<u64>,
        output_frame_id: Option<u64>,
        pageflip_token: Option<u64>,
    ) {
        if !self.surface_pipeline_trace.enabled() {
            return;
        }
        for index in 0..self.active_scene_surfaces().len() {
            let (surface_id, commit_sequence, buffer_id) = {
                let surface = &self.active_scene_surfaces()[index];
                (
                    surface.surface_id,
                    surface.commit_sequence,
                    Some(surface.buffer_id().get()),
                )
            };
            self.trace_surface_pipeline_event(
                kind,
                surface_id,
                commit_sequence,
                buffer_id,
                frame_batch_id,
                None,
                output_transaction_id,
                output_frame_id,
                pageflip_token,
            );
        }
    }

    pub(in crate::compositor) fn trace_surface_pipeline_buffer_release(
        &mut self,
        buffer_id: u64,
        frame_batch_id: Option<u64>,
        output_frame_id: Option<u64>,
    ) {
        if !self.surface_pipeline_trace.enabled() {
            return;
        }
        for index in 0..self.active_scene_surfaces().len() {
            let (surface_id, commit_sequence, matches_buffer) = {
                let surface = &self.active_scene_surfaces()[index];
                (
                    surface.surface_id,
                    surface.commit_sequence,
                    surface.buffer_id().get() == buffer_id,
                )
            };
            if matches_buffer {
                self.trace_surface_pipeline_event(
                    SurfacePipelineEvent::BufferReleaseCompleted,
                    surface_id,
                    commit_sequence,
                    Some(buffer_id),
                    frame_batch_id,
                    None,
                    None,
                    output_frame_id,
                    None,
                );
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct SurfacePipelineTrace {
    records: Option<VecDeque<SurfacePipelineRecord>>,
    capacity: usize,
    /// Emit each record as it happens, stamped with absolute CLOCK_MONOTONIC so
    /// live captures can be joined with client and KMS timelines. The bounded
    /// ring is still kept for the shutdown dump.
    stream: bool,
    /// Whether the environment enabled the ring at startup. A runtime capture
    /// enables recording only while it runs and restores this afterwards.
    env_enabled: bool,
    /// Live capture file started from the control socket together with the
    /// presentation trace. Lines carry CLOCK_MONOTONIC like the stream mode.
    capture: Option<std::io::BufWriter<std::fs::File>>,
}

impl SurfacePipelineTrace {
    pub(crate) fn new(enabled: bool, capacity: usize) -> Self {
        Self {
            records: enabled.then(|| VecDeque::with_capacity(capacity)),
            capacity,
            stream: false,
            env_enabled: enabled,
            capture: None,
        }
    }

    /// Start writing every record to `path` until `stop_capture`. Recording
    /// is enabled for the duration even when the environment left it off.
    pub(crate) fn start_capture(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        if self.capture.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "surface pipeline capture already running",
            ));
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        self.capture = Some(std::io::BufWriter::with_capacity(1 << 20, file));
        if self.records.is_none() {
            // The ring stays empty: runtime captures go to the file only.
            self.records = Some(VecDeque::new());
        }
        Ok(())
    }

    pub(crate) fn stop_capture(&mut self) {
        if let Some(mut capture) = self.capture.take() {
            let _ = std::io::Write::flush(&mut capture);
        }
        if !self.env_enabled {
            self.records = None;
        }
    }

    pub(crate) fn from_env() -> Self {
        let value = std::env::var("TYPHON_SURFACE_PIPELINE_TRACE").ok();
        let (enabled, stream) = trace_mode_from_value(value.as_deref());
        let mut trace = Self::new(enabled, SURFACE_PIPELINE_TRACE_CAPACITY);
        trace.stream = stream;
        trace
    }

    pub(crate) fn record(&mut self, record: SurfacePipelineRecord) {
        if self.records.is_none() {
            return;
        }
        if self.stream || self.capture.is_some() {
            let monotonic_ns = crate::native::event_loop::monotonic_now_ns().ok();
            let line = format_record(&record, monotonic_ns);
            if self.stream {
                eprintln!("{line}");
            }
            if let Some(capture) = self.capture.as_mut()
                && std::io::Write::write_all(capture, line.as_bytes())
                    .and_then(|()| std::io::Write::write_all(capture, b"\n"))
                    .is_err()
            {
                self.capture = None;
            }
        }
        if !self.env_enabled || self.capacity == 0 {
            return;
        }
        let Some(records) = self.records.as_mut() else {
            return;
        };
        if records.len() == self.capacity {
            records.pop_front();
        }
        records.push_back(record);
    }

    pub(crate) fn enabled(&self) -> bool {
        self.records.is_some()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.records.as_ref().map_or(0, VecDeque::len)
    }

    pub(crate) fn records(&self) -> impl Iterator<Item = &SurfacePipelineRecord> {
        self.records.iter().flat_map(|records| records.iter())
    }

    pub(crate) fn dump(&self) {
        for record in self.records() {
            eprintln!("{}", format_record(record, None));
        }
    }
}

/// `1`/`true`/`on` keep the shutdown ring; `stream` also logs every record live.
fn trace_mode_from_value(value: Option<&str>) -> (bool, bool) {
    match value {
        Some("1" | "true" | "on") => (true, false),
        Some("stream") => (true, true),
        _ => (false, false),
    }
}

fn format_record(record: &SurfacePipelineRecord, monotonic_ns: Option<u64>) -> String {
    let mut line = format!(
        "typhon_surface_pipeline timestamp_ns={} event={:?} surface_id={} surface_generation={:?} commit_sequence={} buffer_id={:?} buffer_generation={:?} xwayland_generation={:?} association_serial={:?} frame_batch_id={:?} surface_tree_transaction_id={:?} output_transaction_id={:?} output_frame_id={:?} pageflip_token={:?}",
        record.timestamp_ns,
        record.kind,
        record.surface_id,
        record.surface_generation,
        record.commit_sequence.get(),
        record.buffer_id,
        record.buffer_generation,
        record.xwayland_generation,
        record.association_serial,
        record.frame_batch_id,
        record.surface_tree_transaction_id,
        record.output_transaction_id,
        record.output_frame_id,
        record.pageflip_token,
    );
    if let Some(monotonic_ns) = monotonic_ns {
        line.push_str(&format!(" monotonic_ns={monotonic_ns}"));
    }
    line
}

impl Default for SurfacePipelineTrace {
    fn default() -> Self {
        Self::from_env()
    }
}
