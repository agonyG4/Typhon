use super::*;

#[derive(Debug)]
pub(super) struct GraphAggregate {
    pub(super) cost_samples: Option<Vec<CostSample>>,
    pub(super) capture_cost_samples: Option<Vec<CaptureCostSample>>,
    pub(super) target_capture_training_allowed: bool,
    pub(super) scope_id: u64,
    pub(super) frame_id: Option<u64>,
    pub(super) scope_role: TimingScopeRole,
    pub(super) durations_ns: [u64; 10],
    pub(super) pixels: [u64; 10],
    pub(super) timed_passes: usize,
    pub(super) dropped_passes: usize,
    pub(super) scene_capture_ns: u64,
    pub(super) surface_capture_ns: u64,
    pub(super) replay_capture_ns: u64,
    pub(super) framebuffer_capture_ns: u64,
    pub(super) framebuffer_blit_capture_ns: u64,
    pub(super) framebuffer_shader_copy_capture_ns: u64,
    pub(super) checkpoint_capture_ns: u64,
    pub(super) scene_capture_passes: usize,
    pub(super) surface_capture_passes: usize,
    pub(super) replay_capture_passes: usize,
    pub(super) framebuffer_capture_passes: usize,
    pub(super) framebuffer_blit_capture_passes: usize,
    pub(super) framebuffer_shader_copy_capture_passes: usize,
    pub(super) checkpoint_capture_passes: usize,
    pub(super) scene_capture_pixels: u64,
    pub(super) surface_capture_pixels: u64,
    pub(super) replay_capture_pixels: u64,
    pub(super) framebuffer_capture_pixels: u64,
    pub(super) framebuffer_blit_capture_pixels: u64,
    pub(super) framebuffer_shader_copy_capture_pixels: u64,
    pub(super) checkpoint_capture_pixels: u64,
    pub(super) capture_execution: Option<CaptureExecutionTimingSummary>,
    pub(super) max_capture_pass: Option<MaxCapturePassTiming>,
    pub(super) max_effect_pass: Option<MaxEffectPassTiming>,
    pub(super) composite_scene_replay: SceneReplayTimingAggregate,
    pub(super) checkpoint_scene_replay: SceneReplayTimingAggregate,
    pub(super) checkpoint_replay_commands: Option<CheckpointReplayCommandTimingAggregate>,
    pub(super) diagnostics: GpuTimingDiagnosticsRecord,
    pub(super) graph_gap_timeline_valid: bool,
    pub(super) first_pass_start: Option<TimedPassEndpoint>,
    pub(super) last_pass_end: Option<TimedPassEndpoint>,
    pub(super) max_inter_pass_gap: Option<GraphGapTiming>,
}

impl GraphAggregate {
    pub(super) fn scene_replay_mut(
        &mut self,
        reason: SceneReplayTimingReason,
    ) -> &mut SceneReplayTimingAggregate {
        match reason {
            SceneReplayTimingReason::CompositeAdvance => &mut self.composite_scene_replay,
            SceneReplayTimingReason::CheckpointDependency => &mut self.checkpoint_scene_replay,
        }
    }

    pub(super) fn scene_replay(
        &self,
        reason: SceneReplayTimingReason,
    ) -> &SceneReplayTimingAggregate {
        match reason {
            SceneReplayTimingReason::CompositeAdvance => &self.composite_scene_replay,
            SceneReplayTimingReason::CheckpointDependency => &self.checkpoint_scene_replay,
        }
    }

    pub(super) fn record_pass_interval(
        &mut self,
        start_ns: u64,
        end_ns: u64,
        boundary: TimedPassBoundary,
    ) {
        if !self.graph_gap_timeline_valid {
            return;
        }
        let current_start = TimedPassEndpoint {
            timestamp_ns: start_ns,
            boundary,
        };
        let current_end = TimedPassEndpoint {
            timestamp_ns: end_ns,
            boundary,
        };
        let Some(previous_end) = self.last_pass_end else {
            self.first_pass_start = Some(current_start);
            self.last_pass_end = Some(current_end);
            return;
        };
        if start_ns < previous_end.timestamp_ns {
            self.graph_gap_timeline_valid = false;
            return;
        }
        let candidate = GraphGapTiming {
            duration_ns: start_ns - previous_end.timestamp_ns,
            position: GraphGapPosition::Inter,
            after: Some(previous_end.boundary),
            before: Some(boundary),
        };
        if self
            .max_inter_pass_gap
            .is_none_or(|current| candidate.duration_ns > current.duration_ns)
        {
            self.max_inter_pass_gap = Some(candidate);
        }
        self.last_pass_end = Some(current_end);
    }

    pub(super) fn graph_gap_attribution(
        &self,
        total_start_ns: u64,
        total_end_ns: u64,
    ) -> (bool, GraphGapTiming) {
        if !self.graph_gap_timeline_valid || self.dropped_passes != 0 || self.timed_passes == 0 {
            return (false, GraphGapTiming::unavailable());
        }
        let (Some(first), Some(last)) = (self.first_pass_start, self.last_pass_end) else {
            return (false, GraphGapTiming::unavailable());
        };
        if first.timestamp_ns < total_start_ns || last.timestamp_ns > total_end_ns {
            return (false, GraphGapTiming::unavailable());
        }

        let mut largest = GraphGapTiming {
            duration_ns: first.timestamp_ns - total_start_ns,
            position: GraphGapPosition::Pre,
            after: None,
            before: Some(first.boundary),
        };
        if let Some(inter) = self.max_inter_pass_gap
            && inter.duration_ns > largest.duration_ns
        {
            largest = inter;
        }
        let post = GraphGapTiming {
            duration_ns: total_end_ns - last.timestamp_ns,
            position: GraphGapPosition::Post,
            after: Some(last.boundary),
            before: None,
        };
        if post.duration_ns > largest.duration_ns {
            largest = post;
        }
        (true, largest)
    }
}
