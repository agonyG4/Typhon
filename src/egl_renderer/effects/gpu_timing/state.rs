use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct SlotState {
    phase: SlotPhase,
    pub(super) generation: u64,
    pub(super) metadata: Option<TimingSpanMetadata>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PendingSpan {
    pub(super) token: SpanToken,
    pub(super) metadata: TimingSpanMetadata,
}

#[derive(Debug)]
pub(super) struct TimingState {
    pub(super) cost_model: Option<Box<GpuCostModel>>,
    pub(super) capture_cost_model: Option<Box<CaptureCostModel>>,
    pub(super) residency_completions: Option<Box<GraphCompletionHistory>>,
    pub(super) enabled: bool,
    slots: Vec<SlotState>,
    free_slots: Vec<usize>,
    pub(super) pending: VecDeque<PendingSpan>,
    pub(super) aggregates: Vec<GraphAggregate>,
    next_scope_id: u64,
    pub(super) dropped_spans: usize,
    pub(super) high_water: usize,
    pub(super) disjoint_invalidated_spans: usize,
    capture_gpu_timing_events: Vec<CaptureGpuTimingEvent>,
    pub(super) completed_checkpoint_replay_command_events:
        VecDeque<Vec<CheckpointReplayCommandGpuTimingEvent>>,
    #[cfg(test)]
    read_count: usize,
}

impl TimingState {
    #[cfg(test)]
    pub(super) fn disabled() -> Self {
        Self {
            cost_model: None,
            capture_cost_model: None,
            residency_completions: None,
            enabled: false,
            slots: Vec::new(),
            free_slots: Vec::new(),
            pending: VecDeque::new(),
            aggregates: Vec::new(),
            next_scope_id: 1,
            dropped_spans: 0,
            high_water: 0,
            disjoint_invalidated_spans: 0,
            capture_gpu_timing_events: Vec::new(),
            completed_checkpoint_replay_command_events: VecDeque::new(),
            #[cfg(test)]
            read_count: 0,
        }
    }

    #[cfg(test)]
    pub(super) fn active_for_test(capacity: usize) -> Self {
        Self::active(capacity)
    }

    pub(super) fn active(capacity: usize) -> Self {
        let mut free_slots = (0..capacity).collect::<Vec<_>>();
        free_slots.reverse();
        Self {
            cost_model: None,
            capture_cost_model: None,
            residency_completions: None,
            enabled: true,
            slots: vec![
                SlotState {
                    phase: SlotPhase::Free,
                    generation: 0,
                    metadata: None,
                };
                capacity
            ],
            free_slots,
            pending: VecDeque::new(),
            aggregates: Vec::with_capacity(capacity),
            next_scope_id: 1,
            dropped_spans: 0,
            high_water: 0,
            disjoint_invalidated_spans: 0,
            capture_gpu_timing_events: Vec::new(),
            completed_checkpoint_replay_command_events: VecDeque::new(),
            #[cfg(test)]
            read_count: 0,
        }
    }

    pub(super) fn with_cost_model(mut self, enabled: bool) -> Self {
        self.cost_model = enabled.then(|| Box::new(GpuCostModel::default()));
        self
    }

    pub(super) fn with_capture_cost_model(mut self, enabled: bool) -> Self {
        self.capture_cost_model = enabled.then(|| Box::new(CaptureCostModel::default()));
        self
    }

    pub(super) fn capture_cost_choice(
        &self,
        key: CaptureCostKey,
        pixels: u64,
        rects: usize,
    ) -> CaptureCostChoice {
        self.capture_cost_model.as_ref().map_or_else(
            || geometric_capture_choice(key, pixels, rects),
            |model| model.choose(key, pixels, rects, self.next_scope_id),
        )
    }

    pub(super) fn invalidate_cost_scope(&mut self, scope_id: u64) {
        if let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope_id)
        {
            aggregate.cost_samples = None;
            aggregate.capture_cost_samples = None;
        }
    }

    /// Mark this graph's target capture durations as contaminated by pool
    /// churn. Keep P12 persistent scene repair evidence and timing reports.
    pub(super) fn exclude_target_capture_training(&mut self, scope_id: u64) {
        if let Some(aggregate) = self.aggregates.iter_mut().find(|a| a.scope_id == scope_id) {
            aggregate.target_capture_training_allowed = false;
        }
    }

    pub(super) fn skip_scope(&mut self) {
        self.next_scope_id = self.next_scope_id.saturating_add(1);
    }

    #[cfg(test)]
    pub(super) fn begin_scope(&mut self, frame_id: Option<u64>) -> Option<GraphTimingScope> {
        self.begin_scope_with_role(frame_id, TimingScopeRole::EffectGraph)
    }

    pub(super) fn begin_scope_with_role(
        &mut self,
        frame_id: Option<u64>,
        scope_role: TimingScopeRole,
    ) -> Option<GraphTimingScope> {
        if !self.enabled {
            return None;
        }
        let scope_id = self.next_scope_id;
        self.next_scope_id = self.next_scope_id.saturating_add(1);
        let token = self.allocate_span(TimingSpanMetadata {
            scope_id,
            frame_id,
            pass_id: None,
            instance_id: None,
            purpose: TimingSpanPurpose::Total,
            kind: None,
            work: PassTimingWork::default(),
            capture: None,
            replay_execution: None,
            host_timing: None,
            scene_replay: None,
            scene_replay_execution: None,
            checkpoint_command: None,
        });
        let token = token?;
        self.aggregates.push(GraphAggregate {
            target_capture_training_allowed: true,
            capture_cost_samples: (self.capture_cost_model.is_some()
                && scope_role == TimingScopeRole::EffectGraph)
                .then(Vec::new),
            cost_samples: (self.cost_model.is_some() && scope_role == TimingScopeRole::EffectGraph)
                .then(Vec::new),
            scope_id,
            frame_id,
            scope_role,
            durations_ns: [0; 10],
            pixels: [0; 10],
            timed_passes: 0,
            dropped_passes: 0,
            scene_capture_ns: 0,
            surface_capture_ns: 0,
            replay_capture_ns: 0,
            framebuffer_capture_ns: 0,
            framebuffer_blit_capture_ns: 0,
            framebuffer_shader_copy_capture_ns: 0,
            checkpoint_capture_ns: 0,
            scene_capture_passes: 0,
            surface_capture_passes: 0,
            replay_capture_passes: 0,
            framebuffer_capture_passes: 0,
            framebuffer_blit_capture_passes: 0,
            framebuffer_shader_copy_capture_passes: 0,
            checkpoint_capture_passes: 0,
            scene_capture_pixels: 0,
            surface_capture_pixels: 0,
            replay_capture_pixels: 0,
            framebuffer_capture_pixels: 0,
            framebuffer_blit_capture_pixels: 0,
            framebuffer_shader_copy_capture_pixels: 0,
            checkpoint_capture_pixels: 0,
            capture_execution: None,
            max_capture_pass: None,
            max_effect_pass: None,
            composite_scene_replay: SceneReplayTimingAggregate::default(),
            checkpoint_scene_replay: SceneReplayTimingAggregate::default(),
            checkpoint_replay_commands: None,
            diagnostics: GpuTimingDiagnosticsRecord::default(),
            graph_gap_timeline_valid: true,
            first_pass_start: None,
            last_pass_end: None,
            max_inter_pass_gap: None,
        });
        Some(GraphTimingScope {
            scope_id,
            total: token,
            frame_id,
            host_start: None,
        })
    }

    pub(super) fn begin_pass(
        &mut self,
        scope: GraphTimingScope,
        mut metadata: TimingSpanMetadata,
    ) -> Option<SpanToken> {
        if !self.enabled || !self.has_scope(scope.scope_id) {
            return None;
        }
        metadata.work.cost_prediction_ns = metadata
            .work
            .cost
            .and_then(|work| self.cost_model.as_ref()?.estimate(work, scope.scope_id));
        let token = self.allocate_span(TimingSpanMetadata {
            scope_id: scope.scope_id,
            ..metadata
        });
        if token.is_none()
            && let Some(aggregate) = self
                .aggregates
                .iter_mut()
                .find(|aggregate| aggregate.scope_id == scope.scope_id)
        {
            aggregate.dropped_passes = aggregate.dropped_passes.saturating_add(1);
            aggregate.graph_gap_timeline_valid = false;
        }
        if let Some(token) = token {
            debug_assert_eq!(metadata.purpose, TimingSpanPurpose::Pass);
            Some(token)
        } else {
            None
        }
    }

    /// Prediction captured at query submission, before timestamps resolve.
    pub(super) fn pass_cost_prediction(&self, token: SpanToken) -> Option<u64> {
        let slot = self.slots.get(token.slot)?;
        if slot.generation != token.generation || slot.phase != SlotPhase::Open {
            return None;
        }
        let metadata = slot.metadata?;
        if metadata.purpose != TimingSpanPurpose::Pass {
            return None;
        }
        metadata.work.cost_prediction_ns
    }

    pub(super) fn begin_composite_scene_replay(
        &mut self,
        scope: GraphTimingScope,
        owner_pass_id: u64,
        owner_instance_id: u64,
        work: CompositeSceneReplayWork,
    ) -> Option<SpanToken> {
        self.begin_scene_replay(
            scope,
            owner_pass_id,
            owner_instance_id,
            SceneReplayTimingReason::CompositeAdvance,
            RenderPassKind::Composite,
            0,
            work,
        )
    }

    pub(super) fn begin_checkpoint_scene_replay(
        &mut self,
        scope: GraphTimingScope,
        owner_pass_id: u64,
        owner_instance_id: u64,
        owner_kind: RenderPassKind,
        checkpoint_count: usize,
        work: SceneReplayWork,
    ) -> Option<SpanToken> {
        debug_assert!(matches!(
            owner_kind,
            RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
        ));
        debug_assert!(checkpoint_count > 0);
        let token = self.begin_scene_replay(
            scope,
            owner_pass_id,
            owner_instance_id,
            SceneReplayTimingReason::CheckpointDependency,
            owner_kind,
            checkpoint_count,
            work,
        );
        if token.is_none() {
            self.invalidate_checkpoint_replay_command_attribution(scope.scope_id, false);
        }
        token
    }

    pub(super) fn begin_scene_replay(
        &mut self,
        scope: GraphTimingScope,
        owner_pass_id: u64,
        owner_instance_id: u64,
        reason: SceneReplayTimingReason,
        owner_kind: RenderPassKind,
        checkpoint_count: usize,
        work: SceneReplayWork,
    ) -> Option<SpanToken> {
        if !self.enabled || !self.has_scope(scope.scope_id) {
            return None;
        }
        let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
        else {
            return None;
        };
        let replay_summary = aggregate.scene_replay_mut(reason);
        replay_summary.expected_spans = replay_summary.expected_spans.saturating_add(1);
        let token = self.allocate_span(TimingSpanMetadata {
            scope_id: scope.scope_id,
            frame_id: scope.frame_id,
            pass_id: Some(owner_pass_id),
            instance_id: Some(owner_instance_id),
            purpose: TimingSpanPurpose::SceneReplay(reason),
            kind: None,
            work: PassTimingWork::default(),
            capture: None,
            replay_execution: None,
            host_timing: None,
            scene_replay: Some(SceneReplayTimingMetadata {
                reason,
                work,
                owner_kind,
                checkpoint_count,
            }),
            scene_replay_execution: None,
            checkpoint_command: None,
        });
        if token.is_none()
            && let Some(aggregate) = self
                .aggregates
                .iter_mut()
                .find(|aggregate| aggregate.scope_id == scope.scope_id)
        {
            aggregate.scene_replay_mut(reason).timing_available = false;
        }
        token
    }

    fn allocate_span(&mut self, metadata: TimingSpanMetadata) -> Option<SpanToken> {
        let Some(slot) = self.free_slots.pop() else {
            self.dropped_spans = self.dropped_spans.saturating_add(1);
            return None;
        };
        let used_slots = self.slots.len().saturating_sub(self.free_slots.len());
        let state = &mut self.slots[slot];
        state.generation = state.generation.saturating_add(1).max(1);
        state.phase = SlotPhase::Open;
        state.metadata = Some(metadata);
        self.high_water = self.high_water.max(used_slots);
        Some(SpanToken {
            slot,
            generation: state.generation,
        })
    }

    pub(super) fn finish(&mut self, token: SpanToken) -> bool {
        let Some(state) = self.slots.get_mut(token.slot) else {
            return false;
        };
        if state.generation != token.generation || state.phase != SlotPhase::Open {
            return false;
        }
        let Some(metadata) = state.metadata.take() else {
            return false;
        };
        state.phase = SlotPhase::Pending;
        self.pending.push_back(PendingSpan { token, metadata });
        true
    }

    pub(super) fn is_open(&self, token: SpanToken) -> bool {
        self.slots.get(token.slot).is_some_and(|state| {
            state.phase == SlotPhase::Open && state.generation == token.generation
        })
    }

    fn has_scope(&self, scope_id: u64) -> bool {
        self.aggregates
            .iter()
            .any(|aggregate| aggregate.scope_id == scope_id)
    }

    pub(super) fn attach_capture_execution_summary(
        &mut self,
        scope: GraphTimingScope,
        summary: CaptureExecutionTimingSummary,
    ) -> bool {
        let owns_finished_total = self.pending.iter().any(|pending| {
            pending.token == scope.total
                && pending.metadata.purpose == TimingSpanPurpose::Total
                && pending.metadata.scope_id == scope.scope_id
        });
        if !owns_finished_total {
            return false;
        }
        if let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
        {
            aggregate.capture_execution = Some(summary);
            return true;
        }
        false
    }

    pub(super) fn set_stall_diagnostics_enabled(
        &mut self,
        scope: GraphTimingScope,
        enabled: bool,
    ) -> bool {
        let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
        else {
            return false;
        };
        aggregate.diagnostics.enabled = enabled;
        aggregate.checkpoint_replay_commands =
            enabled.then(CheckpointReplayCommandTimingAggregate::enabled);
        true
    }

    pub(super) fn reserve_checkpoint_replay_command_budget(
        &mut self,
        scope: GraphTimingScope,
        command_count: usize,
    ) -> bool {
        let Some((timing_available, budget_exhausted, reserved)) = self
            .aggregates
            .iter()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
            .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_ref())
            .map(|commands| {
                (
                    commands.timing_available,
                    commands.budget_exhausted,
                    commands.budget_reserved,
                )
            })
        else {
            return false;
        };
        if !timing_available || budget_exhausted {
            return false;
        }
        let Some(next_reserved) = reserved.checked_add(command_count) else {
            self.invalidate_checkpoint_replay_command_attribution(scope.scope_id, true);
            return false;
        };
        if next_reserved > MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE {
            self.invalidate_checkpoint_replay_command_attribution(scope.scope_id, true);
            return false;
        }
        let Some(commands) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
            .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_mut())
        else {
            return false;
        };
        commands.budget_reserved = next_reserved;
        true
    }

    pub(super) fn invalidate_checkpoint_replay_command_attribution(
        &mut self,
        scope_id: u64,
        budget_exhausted: bool,
    ) {
        if let Some(commands) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope_id)
            .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_mut())
        {
            commands.timing_available = false;
            commands.budget_exhausted |= budget_exhausted;
        }
    }

    pub(super) fn begin_checkpoint_replay_command(
        &mut self,
        context: &mut CheckpointReplayCommandTimingContext,
        metadata: CheckpointReplayCommandTimingMetadata,
    ) -> Option<SpanToken> {
        let scope_id = context.scope.scope_id;
        let parent_is_open_checkpoint_replay = self
            .slots
            .get(context.parent.token.slot)
            .is_some_and(|slot| {
                slot.generation == context.parent.token.generation
                    && slot.phase == SlotPhase::Open
                    && slot.metadata.is_some_and(|metadata| {
                        metadata.scope_id == scope_id
                            && metadata.frame_id == context.scope.frame_id
                            && metadata.pass_id == Some(context.owner_pass_id)
                            && metadata.instance_id == Some(context.owner_instance_id)
                            && metadata.purpose
                                == TimingSpanPurpose::SceneReplay(
                                    SceneReplayTimingReason::CheckpointDependency,
                                )
                            && metadata.scene_replay.is_some_and(|replay| {
                                replay.owner_kind == context.owner_kind
                                    && replay.checkpoint_count == context.checkpoint_count
                            })
                    })
            });
        if !parent_is_open_checkpoint_replay
            || metadata.owner_pass_id != context.owner_pass_id
            || metadata.owner_instance_id != context.owner_instance_id
            || metadata.owner_kind != context.owner_kind
            || metadata.checkpoint_count != context.checkpoint_count
            || context.opened_command_count >= context.reserved_command_count
            || (metadata.layer == ReplayCommandLayerIdentity::Surface
                && (metadata.surface.is_none() || metadata.resource.is_none()))
        {
            self.invalidate_checkpoint_replay_command_attribution(scope_id, false);
            return None;
        }
        let commands_available = self
            .aggregates
            .iter()
            .find(|aggregate| aggregate.scope_id == scope_id)
            .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_ref())
            .is_some_and(|commands| commands.timing_available);
        if !commands_available {
            return None;
        }
        let token = self.allocate_span(TimingSpanMetadata {
            scope_id,
            frame_id: context.scope.frame_id,
            pass_id: Some(context.owner_pass_id),
            instance_id: Some(context.owner_instance_id),
            purpose: TimingSpanPurpose::CheckpointReplayCommand,
            kind: None,
            work: PassTimingWork::default(),
            capture: None,
            replay_execution: None,
            host_timing: None,
            scene_replay: None,
            scene_replay_execution: None,
            checkpoint_command: Some(metadata),
        });
        let Some(token) = token else {
            self.invalidate_checkpoint_replay_command_attribution(scope_id, false);
            return None;
        };
        if let Some(commands) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope_id)
            .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_mut())
        {
            commands.expected_spans = commands.expected_spans.saturating_add(1);
        }
        context.opened_command_count = context.opened_command_count.saturating_add(1);
        Some(token)
    }

    pub(super) fn attach_checkpoint_replay_command_execution_detail(
        &mut self,
        token: SpanToken,
        draw_calls: usize,
        host: CheckpointReplayCommandHostTiming,
    ) -> bool {
        let Some(index) = self.pending.iter().position(|pending| {
            pending.token == token
                && pending.metadata.purpose == TimingSpanPurpose::CheckpointReplayCommand
        }) else {
            return false;
        };
        let scope_id = self.pending[index].metadata.scope_id;
        let Some(mut metadata) = self.pending[index].metadata.checkpoint_command else {
            self.invalidate_checkpoint_replay_command_attribution(scope_id, false);
            return false;
        };
        metadata.draw_calls = draw_calls;
        self.pending[index].metadata.checkpoint_command = Some(metadata);
        self.pending[index].metadata.host_timing = Some(EffectPassHostTiming {
            total_host_ns: host.total_host_cpu_ns,
            execute_host_ns: host.execute_host_cpu_ns,
            begin_query_submit_host_ns: host.begin_query_submit_host_cpu_ns,
            end_query_submit_host_ns: host.end_query_submit_host_cpu_ns,
        });
        true
    }

    pub(super) fn attach_graph_host_cpu_ns(
        &mut self,
        scope: GraphTimingScope,
        duration_ns: u64,
    ) -> bool {
        let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
        else {
            return false;
        };
        aggregate.diagnostics.effect_graph_host_cpu_ns = duration_ns;
        true
    }

    pub(super) fn attach_gpu_memory_sample(
        &mut self,
        scope: GraphTimingScope,
        sample: GpuMemoryInfoSample,
    ) -> bool {
        let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
        else {
            return false;
        };
        aggregate.diagnostics.gpu_memory = sample;
        true
    }

    pub(super) fn attach_replay_execution_detail(
        &mut self,
        token: SpanToken,
        detail: Option<ReplayCaptureExecutionDetail>,
    ) -> bool {
        let Some(detail) = detail else {
            return false;
        };
        if let Some(pending) = self.pending.iter_mut().find(|pending| {
            pending.token == token && pending.metadata.purpose == TimingSpanPurpose::Pass
        }) {
            pending.metadata.replay_execution = Some(detail);
            return true;
        }
        false
    }

    pub(super) fn attach_pass_host_timing(
        &mut self,
        token: SpanToken,
        detail: EffectPassHostTiming,
    ) -> bool {
        if let Some(pending) = self.pending.iter_mut().find(|pending| {
            pending.token == token && pending.metadata.purpose == TimingSpanPurpose::Pass
        }) {
            pending.metadata.host_timing = Some(detail);
            return true;
        }
        false
    }

    pub(super) fn attach_composite_scene_replay_execution_detail(
        &mut self,
        token: SpanToken,
        detail: Option<CompositeSceneReplayExecutionDetail>,
    ) -> bool {
        self.attach_scene_replay_execution_detail(
            token,
            SceneReplayTimingReason::CompositeAdvance,
            detail,
        )
    }

    pub(super) fn attach_checkpoint_scene_replay_execution_detail(
        &mut self,
        token: SpanToken,
        detail: Option<SceneReplayExecutionDetail>,
    ) -> bool {
        self.attach_scene_replay_execution_detail(
            token,
            SceneReplayTimingReason::CheckpointDependency,
            detail,
        )
    }

    pub(super) fn attach_scene_replay_execution_detail(
        &mut self,
        token: SpanToken,
        reason: SceneReplayTimingReason,
        detail: Option<SceneReplayExecutionDetail>,
    ) -> bool {
        let Some(detail) = detail else {
            return false;
        };
        if let Some(pending) = self.pending.iter_mut().find(|pending| {
            pending.token == token
                && pending.metadata.purpose == TimingSpanPurpose::SceneReplay(reason)
        }) {
            pending.metadata.scene_replay_execution = Some(detail);
            return true;
        }
        false
    }

    pub(super) fn drain_capture_gpu_timing_events(&mut self) -> Vec<CaptureGpuTimingEvent> {
        std::mem::take(&mut self.capture_gpu_timing_events)
    }

    pub(super) fn drain_checkpoint_replay_command_events(
        &mut self,
    ) -> VecDeque<Vec<CheckpointReplayCommandGpuTimingEvent>> {
        std::mem::take(&mut self.completed_checkpoint_replay_command_events)
    }

    pub(super) fn query_slots(&self) -> usize {
        self.slots.len()
    }

    #[cfg(test)]
    pub(super) fn pending_span_count(&self) -> usize {
        self.pending.len()
    }

    #[cfg(test)]
    pub(super) fn read_count_for_test(&self) -> usize {
        self.read_count
    }

    #[cfg(test)]
    pub(super) fn dropped_spans(&self) -> usize {
        self.dropped_spans
    }

    #[cfg(test)]
    pub(super) fn free_slot_count(&self) -> usize {
        self.free_slots.len()
    }

    #[cfg(test)]
    pub(super) fn disjoint_invalidated_span_count(&self) -> usize {
        self.disjoint_invalidated_spans
    }

    pub(super) fn collect_ready_with(
        &mut self,
        max_entries: usize,
        mut resolve_front: impl FnMut(PendingSpan) -> QueryResolution,
        mut on_record: impl FnMut(&GpuTimingRecord),
    ) -> (usize, bool) {
        let mut collected = 0;
        let mut stopped_for_disjoint = false;
        let bound = max_entries.min(self.slots.len());
        while collected < bound {
            let Some(pending) = self.pending.front().copied() else {
                break;
            };
            match resolve_front(pending) {
                QueryResolution::Unavailable => break,
                QueryResolution::Disjoint => {
                    stopped_for_disjoint = true;
                    break;
                }
                QueryResolution::Ready(timestamps) => {
                    match self.poll_front(true, Some(timestamps)) {
                        PollOutcome::Ready {
                            record: Some(record),
                            ..
                        } => on_record(&record),
                        PollOutcome::Ready { .. } | PollOutcome::Invalid => {}
                        PollOutcome::Empty | PollOutcome::NotReady => {
                            debug_assert!(false, "front span disappeared during collection");
                            break;
                        }
                    }
                    collected += 1;
                }
            }
        }
        (collected, stopped_for_disjoint)
    }

    #[cfg(test)]
    pub(super) fn aggregate_count_for_test(&self) -> usize {
        self.aggregates.len()
    }

    pub(super) fn poll_front(
        &mut self,
        available: bool,
        timestamps: Option<(u64, u64)>,
    ) -> PollOutcome {
        if self.pending.is_empty() {
            return PollOutcome::Empty;
        }
        if !available {
            return PollOutcome::NotReady;
        }
        #[cfg(test)]
        {
            self.read_count = self.read_count.saturating_add(1);
        }
        let pending = self
            .pending
            .pop_front()
            .expect("pending span checked above");
        self.recycle_pending_slot(pending.token);
        let Some((start_ns, end_ns)) = timestamps else {
            self.invalidate_resolved_span(pending.metadata);
            return PollOutcome::Invalid;
        };
        let valid = end_ns >= start_ns;
        if !valid {
            self.invalidate_resolved_span(pending.metadata);
            return PollOutcome::Invalid;
        }
        let duration_ns = end_ns - start_ns;
        let record = match pending.metadata.purpose {
            TimingSpanPurpose::Total => {
                self.finish_total(pending.metadata, start_ns, end_ns, duration_ns)
            }
            TimingSpanPurpose::Pass => {
                self.finish_pass(pending.metadata, start_ns, end_ns, duration_ns);
                None
            }
            TimingSpanPurpose::SceneReplay(reason) => {
                self.finish_scene_replay(pending.metadata, reason, duration_ns);
                None
            }
            TimingSpanPurpose::CheckpointReplayCommand => {
                self.finish_checkpoint_replay_command(pending.metadata, duration_ns);
                None
            }
        };
        PollOutcome::Ready {
            duration_ns: Some(duration_ns),
            record,
        }
    }

    fn recycle_pending_slot(&mut self, token: SpanToken) {
        let state = &mut self.slots[token.slot];
        debug_assert_eq!(state.generation, token.generation);
        debug_assert_eq!(state.phase, SlotPhase::Pending);
        debug_assert!(state.metadata.is_none());
        state.phase = SlotPhase::Free;
        self.free_slots.push(token.slot);
    }

    fn invalidate_resolved_span(&mut self, metadata: TimingSpanMetadata) {
        match metadata.purpose {
            TimingSpanPurpose::Total => {
                self.aggregates
                    .retain(|aggregate| aggregate.scope_id != metadata.scope_id);
            }
            TimingSpanPurpose::Pass => {
                if let Some(aggregate) = self
                    .aggregates
                    .iter_mut()
                    .find(|aggregate| aggregate.scope_id == metadata.scope_id)
                {
                    aggregate.dropped_passes = aggregate.dropped_passes.saturating_add(1);
                    aggregate.graph_gap_timeline_valid = false;
                }
            }
            TimingSpanPurpose::SceneReplay(reason) => {
                if let Some(aggregate) = self
                    .aggregates
                    .iter_mut()
                    .find(|aggregate| aggregate.scope_id == metadata.scope_id)
                {
                    aggregate.scene_replay_mut(reason).timing_available = false;
                }
            }
            TimingSpanPurpose::CheckpointReplayCommand => {
                self.invalidate_checkpoint_replay_command_attribution(metadata.scope_id, false);
            }
        }
    }

    fn finish_checkpoint_replay_command(&mut self, metadata: TimingSpanMetadata, duration_ns: u64) {
        let Some(command_metadata) = metadata.checkpoint_command else {
            self.invalidate_checkpoint_replay_command_attribution(metadata.scope_id, false);
            return;
        };
        let Some(host) = metadata.host_timing else {
            self.invalidate_checkpoint_replay_command_attribution(metadata.scope_id, false);
            return;
        };
        let Some(commands) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == metadata.scope_id)
            .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_mut())
        else {
            return;
        };
        let Some(gpu_ns) = commands.gpu_ns.checked_add(duration_ns) else {
            commands.timing_available = false;
            return;
        };
        let Some(host_cpu_ns) = commands.host_cpu_ns.checked_add(host.total_host_ns) else {
            commands.timing_available = false;
            return;
        };
        let event = CheckpointReplayCommandGpuTimingEvent {
            frame_id: metadata.frame_id,
            scope_id: metadata.scope_id,
            metadata: command_metadata,
            draw_calls: command_metadata.draw_calls,
            gpu_ns: duration_ns,
            host: CheckpointReplayCommandHostTiming {
                total_host_cpu_ns: host.total_host_ns,
                execute_host_cpu_ns: host.execute_host_ns,
                begin_query_submit_host_cpu_ns: host.begin_query_submit_host_ns,
                end_query_submit_host_cpu_ns: host.end_query_submit_host_ns,
            },
        };
        if commands.resolved_events.len() >= MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE {
            commands.timing_available = false;
            return;
        }
        commands.gpu_ns = gpu_ns;
        commands.host_cpu_ns = host_cpu_ns;
        commands.resolved_spans = commands.resolved_spans.saturating_add(1);
        commands.resolved_events.push(event);
        if commands
            .max
            .is_none_or(|current| duration_ns > current.event.gpu_ns)
        {
            commands.max = Some(MaxCheckpointReplayCommandTiming { event });
        }
    }

    fn finish_scene_replay(
        &mut self,
        metadata: TimingSpanMetadata,
        reason: SceneReplayTimingReason,
        duration_ns: u64,
    ) {
        let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == metadata.scope_id)
        else {
            return;
        };
        let summary = aggregate.scene_replay_mut(reason);
        summary.resolved_spans = summary.resolved_spans.saturating_add(1);
        summary.gpu_ns = summary.gpu_ns.saturating_add(duration_ns);
        let (Some(replay), Some(detail), Some(owner_pass_id), Some(owner_instance_id)) = (
            metadata.scene_replay,
            metadata.scene_replay_execution,
            metadata.pass_id,
            metadata.instance_id,
        ) else {
            summary.timing_available = false;
            return;
        };
        if replay.reason != reason {
            summary.timing_available = false;
            return;
        };
        summary.host_cpu_ns = summary.host_cpu_ns.saturating_add(detail.host_cpu_ns);
        summary.scene_scan_pairs = summary
            .scene_scan_pairs
            .saturating_add(replay.work.scene_scan_pairs);
        summary.commands_executed = summary
            .commands_executed
            .saturating_add(detail.commands_executed);
        summary.draw_calls = summary.draw_calls.saturating_add(detail.draw_calls);
        summary.texture_binds = summary.texture_binds.saturating_add(detail.texture_binds);
        let candidate = MaxSceneReplayTiming {
            duration_ns,
            owner_pass_id,
            owner_instance_id,
            kind: replay.owner_kind,
            checkpoint_count: replay.checkpoint_count,
            command_start: replay.work.command_start,
            command_end: replay.work.command_end,
            command_count: replay.work.command_count,
            scene_commands_total: replay.work.scene_commands_total,
            active_work_rects: replay.work.active_work_rects,
            active_work_pixels: replay.work.active_work_pixels,
            command_region_pairs: replay.work.command_region_pairs,
            scene_scan_pairs: replay.work.scene_scan_pairs,
            pending_checkpoint_requirements: replay.work.pending_checkpoint_requirements,
            host_cpu_ns: detail.host_cpu_ns,
            commands_considered: detail.commands_considered,
            commands_executed: detail.commands_executed,
            draw_calls: detail.draw_calls,
            texture_binds: detail.texture_binds,
            scene_vbo_uploads: detail.scene_vbo_uploads,
            scene_vbo_upload_bytes: detail.scene_vbo_upload_bytes,
        };
        if summary
            .max
            .is_none_or(|current| candidate.duration_ns > current.duration_ns)
        {
            summary.max = Some(candidate);
        }
    }

    fn finish_pass(
        &mut self,
        metadata: TimingSpanMetadata,
        start_ns: u64,
        end_ns: u64,
        duration_ns: u64,
    ) {
        let Some(kind) = metadata.kind else {
            if let Some(aggregate) = self
                .aggregates
                .iter_mut()
                .find(|aggregate| aggregate.scope_id == metadata.scope_id)
            {
                aggregate.graph_gap_timeline_valid = false;
            }
            return;
        };
        let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == metadata.scope_id)
        else {
            return;
        };
        if aggregate.graph_gap_timeline_valid {
            if let Some(boundary) = TimedPassBoundary::from_metadata(metadata, kind) {
                aggregate.record_pass_interval(start_ns, end_ns, boundary);
            } else {
                aggregate.graph_gap_timeline_valid = false;
            }
        }
        if let (Some(samples), Some(work)) = (&mut aggregate.cost_samples, metadata.work.cost) {
            samples.push(CostSample {
                work,
                predicted_ns: metadata.work.cost_prediction_ns,
                observed_ns: duration_ns,
            });
        }
        let category = TimingCategory::from_render_pass_kind(kind);
        let index = category.index();
        aggregate.durations_ns[index] = aggregate.durations_ns[index].saturating_add(duration_ns);
        aggregate.pixels[index] =
            aggregate.pixels[index].saturating_add(metadata.work.effect_pixels);
        aggregate.timed_passes = aggregate.timed_passes.saturating_add(1);
        if let Some(host_timing) = metadata.host_timing {
            aggregate.diagnostics.effect_pass_host_cpu_ns = aggregate
                .diagnostics
                .effect_pass_host_cpu_ns
                .saturating_add(host_timing.total_host_ns);
        }

        let is_capture = matches!(
            kind,
            RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
        );
        if let (Some(pass_id), Some(instance_id)) = (metadata.pass_id, metadata.instance_id) {
            let candidate = MaxEffectPassTiming {
                duration_ns,
                pass_id,
                instance_id,
                kind,
                effect_pixels: metadata.work.effect_pixels,
                damage_rect_count: metadata.work.damage_rect_count,
                damage_bbox_pixels: metadata.work.damage_bbox_pixels,
                target_width: metadata.work.target_width,
                target_height: metadata.work.target_height,
                capture_mode: if is_capture {
                    metadata.capture.map(|capture| capture.mode)
                } else {
                    None
                },
                host_timing: metadata.host_timing,
            };
            if aggregate
                .max_effect_pass
                .is_none_or(|current| candidate.duration_ns > current.duration_ns)
            {
                aggregate.max_effect_pass = Some(candidate);
            }
            if let Some(host_timing) = metadata.host_timing {
                let candidate = MaxHostEffectPassTiming {
                    total_host_ns: host_timing.total_host_ns,
                    pass_id,
                    instance_id,
                    kind,
                    gpu_duration_ns: duration_ns,
                    execute_host_ns: host_timing.execute_host_ns,
                    begin_query_submit_host_ns: host_timing.begin_query_submit_host_ns,
                    end_query_submit_host_ns: host_timing.end_query_submit_host_ns,
                };
                if aggregate
                    .diagnostics
                    .max_host_effect_pass
                    .is_none_or(|current| candidate.total_host_ns > current.total_host_ns)
                {
                    aggregate.diagnostics.max_host_effect_pass = Some(candidate);
                }
            }
        }
        let Some(capture) = metadata.capture.filter(|_| is_capture) else {
            return;
        };
        if matches!(
            kind,
            RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
        ) && capture.mode == CaptureTimingMode::Replay
            && capture.checkpoint_count == 0
            && let Some(samples) = &mut aggregate.capture_cost_samples
            && let Some(detail) = metadata.replay_execution
            && let Some(key) = detail.capture_cost_key
            && key.transient_target == (kind == RenderPassKind::SurfaceCapture)
            && !detail.disjoint_overflowed
        {
            samples.push(CaptureCostSample {
                key,
                pixels: detail.execution_pixels,
                rects: detail.execution_regions,
                gpu_ns: duration_ns,
                host_ns: detail.host_cpu_ns,
            });
        }
        self.capture_gpu_timing_events.push(CaptureGpuTimingEvent {
            frame_id: metadata.frame_id,
            pass_id: metadata.pass_id,
            instance_id: metadata.instance_id,
            kind,
            mode: capture.mode,
            checkpoint_count: capture.checkpoint_count,
            pixels: metadata.work.effect_pixels,
            duration_ns,
        });
        match kind {
            RenderPassKind::SceneCapture => {
                aggregate.scene_capture_ns = aggregate.scene_capture_ns.saturating_add(duration_ns);
                aggregate.scene_capture_passes = aggregate.scene_capture_passes.saturating_add(1);
                aggregate.scene_capture_pixels = aggregate
                    .scene_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
            }
            RenderPassKind::SurfaceCapture => {
                aggregate.surface_capture_ns =
                    aggregate.surface_capture_ns.saturating_add(duration_ns);
                aggregate.surface_capture_passes =
                    aggregate.surface_capture_passes.saturating_add(1);
                aggregate.surface_capture_pixels = aggregate
                    .surface_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
            }
            _ => unreachable!("capture metadata filtered to capture pass kinds"),
        }
        match capture.mode {
            CaptureTimingMode::Replay => {
                aggregate.replay_capture_ns =
                    aggregate.replay_capture_ns.saturating_add(duration_ns);
                aggregate.replay_capture_passes = aggregate.replay_capture_passes.saturating_add(1);
                aggregate.replay_capture_pixels = aggregate
                    .replay_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
            }
            CaptureTimingMode::FramebufferBlit => {
                aggregate.framebuffer_capture_ns =
                    aggregate.framebuffer_capture_ns.saturating_add(duration_ns);
                aggregate.framebuffer_capture_passes =
                    aggregate.framebuffer_capture_passes.saturating_add(1);
                aggregate.framebuffer_capture_pixels = aggregate
                    .framebuffer_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
                aggregate.framebuffer_blit_capture_ns = aggregate
                    .framebuffer_blit_capture_ns
                    .saturating_add(duration_ns);
                aggregate.framebuffer_blit_capture_passes =
                    aggregate.framebuffer_blit_capture_passes.saturating_add(1);
                aggregate.framebuffer_blit_capture_pixels = aggregate
                    .framebuffer_blit_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
            }
            CaptureTimingMode::FramebufferShaderCopy => {
                aggregate.framebuffer_capture_ns =
                    aggregate.framebuffer_capture_ns.saturating_add(duration_ns);
                aggregate.framebuffer_capture_passes =
                    aggregate.framebuffer_capture_passes.saturating_add(1);
                aggregate.framebuffer_capture_pixels = aggregate
                    .framebuffer_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
                aggregate.framebuffer_shader_copy_capture_ns = aggregate
                    .framebuffer_shader_copy_capture_ns
                    .saturating_add(duration_ns);
                aggregate.framebuffer_shader_copy_capture_passes = aggregate
                    .framebuffer_shader_copy_capture_passes
                    .saturating_add(1);
                aggregate.framebuffer_shader_copy_capture_pixels = aggregate
                    .framebuffer_shader_copy_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
            }
        }
        if capture.checkpoint_count > 0 {
            aggregate.checkpoint_capture_ns =
                aggregate.checkpoint_capture_ns.saturating_add(duration_ns);
            aggregate.checkpoint_capture_passes =
                aggregate.checkpoint_capture_passes.saturating_add(1);
            aggregate.checkpoint_capture_pixels = aggregate
                .checkpoint_capture_pixels
                .saturating_add(metadata.work.effect_pixels);
        }
        if let (Some(pass_id), Some(instance_id)) = (metadata.pass_id, metadata.instance_id) {
            let candidate = MaxCapturePassTiming {
                duration_ns,
                pass_id,
                instance_id,
                kind,
                mode: capture.mode,
                effect_pixels: metadata.work.effect_pixels,
                checkpoint_count: capture.checkpoint_count,
                replay_execution: (capture.mode == CaptureTimingMode::Replay)
                    .then_some(metadata.replay_execution)
                    .flatten(),
            };
            if aggregate
                .max_capture_pass
                .is_none_or(|current| candidate.duration_ns > current.duration_ns)
            {
                aggregate.max_capture_pass = Some(candidate);
            }
        }
    }

    fn finish_total(
        &mut self,
        metadata: TimingSpanMetadata,
        total_start_ns: u64,
        total_end_ns: u64,
        total_ns: u64,
    ) -> Option<GpuTimingRecord> {
        let index = self
            .aggregates
            .iter()
            .position(|aggregate| aggregate.scope_id == metadata.scope_id)?;
        let aggregate = self.aggregates.remove(index);
        // poll_front has validated the timestamp pair. Availability of the
        // graph end proves command completion, not correctness of its pixels.
        if aggregate.scope_role == TimingScopeRole::EffectGraph
            && let Some(history) = self.residency_completions.as_mut()
        {
            history.observe(aggregate.scope_id);
        }

        let (graph_gap_attribution_available, max_graph_gap) =
            aggregate.graph_gap_attribution(total_start_ns, total_end_ns);
        let composite_scene_replay =
            aggregate.scene_replay(SceneReplayTimingReason::CompositeAdvance);
        let checkpoint_scene_replay =
            aggregate.scene_replay(SceneReplayTimingReason::CheckpointDependency);
        let composite_scene_replay_timing_available = scene_replay_summary_is_complete(
            composite_scene_replay.timing_available,
            composite_scene_replay.expected_spans,
            composite_scene_replay.resolved_spans,
        );
        let checkpoint_scene_replay_timing_available = scene_replay_summary_is_complete(
            checkpoint_scene_replay.timing_available,
            checkpoint_scene_replay.expected_spans,
            checkpoint_scene_replay.resolved_spans,
        );
        let command_timing = aggregate.checkpoint_replay_commands.as_ref();
        let command_timing_available = command_timing.is_some_and(|commands| {
            commands.timing_available
                && commands.expected_spans == commands.resolved_spans
                && commands.resolved_events.len() == commands.resolved_spans
                && checkpoint_scene_replay_timing_available
        });
        let command_residual = if command_timing_available {
            checkpoint_scene_replay
                .gpu_ns
                .checked_sub(command_timing.map_or(0, |commands| commands.gpu_ns))
        } else {
            None
        };
        let command_timing_enabled = command_timing.is_some();
        let command_events = command_timing
            .filter(|_| command_timing_available)
            .map(|commands| commands.resolved_events.clone());
        let graph_residual_attribution_available = composite_scene_replay_timing_available
            && checkpoint_scene_replay_timing_available
            && aggregate.dropped_passes == 0;
        let scene_replay_attributed_ns = if graph_residual_attribution_available {
            composite_scene_replay
                .gpu_ns
                .saturating_add(checkpoint_scene_replay.gpu_ns)
        } else {
            0
        };
        let pass_timed_ns = aggregate
            .durations_ns
            .iter()
            .copied()
            .fold(0, u64::saturating_add);
        let graph_residual_unattributed_ns = if graph_residual_attribution_available {
            total_ns
                .saturating_sub(pass_timed_ns)
                .saturating_sub(scene_replay_attributed_ns)
        } else {
            0
        };
        if let Some(events) = command_events {
            if !events.is_empty() {
                self.completed_checkpoint_replay_command_events
                    .push_back(events);
            }
        }
        // Only complete, non-overlapping, successful graph scopes train.
        let cost_report = if aggregate.dropped_passes == 0 && graph_gap_attribution_available {
            aggregate
                .cost_samples
                .as_ref()
                .filter(|samples| !samples.is_empty())
                .and_then(|samples| {
                    self.cost_model
                        .as_mut()
                        .map(|model| model.complete_scope(aggregate.scope_id, samples))
                })
        } else {
            None
        };
        if aggregate.dropped_passes == 0
            && graph_gap_attribution_available
            && let (Some(model), Some(samples)) = (
                &mut self.capture_cost_model,
                &aggregate.capture_cost_samples,
            )
        {
            for &sample in samples {
                if sample.key.transient_target && !aggregate.target_capture_training_allowed {
                    continue;
                }
                model.observe(aggregate.scope_id, sample);
            }
        }
        Some(GpuTimingRecord {
            cost_report,
            frame_id: aggregate.frame_id,
            scope_id: aggregate.scope_id,
            scope_role: aggregate.scope_role,
            total_ns,
            durations_ns: aggregate.durations_ns,
            pixels: aggregate.pixels,
            timed_passes: aggregate.timed_passes,
            dropped_passes: aggregate.dropped_passes,
            query_pool_capacity: self.slots.len().saturating_mul(2),
            query_pool_high_water: self.high_water.saturating_mul(2),
            dropped_spans: self.dropped_spans,
            disjoint_invalidated_spans: self.disjoint_invalidated_spans,
            scene_capture_ns: aggregate.scene_capture_ns,
            surface_capture_ns: aggregate.surface_capture_ns,
            replay_capture_ns: aggregate.replay_capture_ns,
            framebuffer_capture_ns: aggregate.framebuffer_capture_ns,
            framebuffer_blit_capture_ns: aggregate.framebuffer_blit_capture_ns,
            framebuffer_shader_copy_capture_ns: aggregate.framebuffer_shader_copy_capture_ns,
            checkpoint_capture_ns: aggregate.checkpoint_capture_ns,
            scene_capture_passes: aggregate.scene_capture_passes,
            surface_capture_passes: aggregate.surface_capture_passes,
            replay_capture_passes: aggregate.replay_capture_passes,
            framebuffer_capture_passes: aggregate.framebuffer_capture_passes,
            framebuffer_blit_capture_passes: aggregate.framebuffer_blit_capture_passes,
            framebuffer_shader_copy_capture_passes: aggregate
                .framebuffer_shader_copy_capture_passes,
            checkpoint_capture_passes: aggregate.checkpoint_capture_passes,
            scene_capture_pixels: aggregate.scene_capture_pixels,
            surface_capture_pixels: aggregate.surface_capture_pixels,
            replay_capture_pixels: aggregate.replay_capture_pixels,
            framebuffer_capture_pixels: aggregate.framebuffer_capture_pixels,
            framebuffer_blit_capture_pixels: aggregate.framebuffer_blit_capture_pixels,
            framebuffer_shader_copy_capture_pixels: aggregate
                .framebuffer_shader_copy_capture_pixels,
            checkpoint_capture_pixels: aggregate.checkpoint_capture_pixels,
            capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.capture_execution_pixels),
            scene_capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.scene_capture_execution_pixels),
            surface_capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.surface_capture_execution_pixels),
            replay_capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_execution_pixels),
            framebuffer_capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.framebuffer_capture_execution_pixels),
            framebuffer_shader_copy_capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| {
                    summary.framebuffer_shader_copy_capture_execution_pixels
                }),
            checkpoint_capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_capture_execution_pixels),
            replay_capture_execution_passes: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_passes),
            framebuffer_capture_execution_passes: aggregate
                .capture_execution
                .map_or(0, |summary| summary.framebuffer_capture_passes),
            checkpoint_capture_execution_passes: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_capture_passes),
            replay_capture_commands: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_commands),
            checkpoint_dependency_edges: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_dependency_edges),
            replay_capture_materialization_rects: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_materialization_rects),
            replay_capture_execution_regions: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_execution_regions),
            replay_capture_disjoint_overflows: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_disjoint_overflows),
            replay_capture_command_region_pairs: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_command_region_pairs),
            replay_capture_scene_scan_pairs: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_scene_scan_pairs),
            replay_capture_planner_commands_visited: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_planner_commands_visited),
            replay_capture_planner_commands_drawable: aggregate
                .capture_execution
                .map_or(0, |summary| {
                    summary.replay_capture_planner_commands_drawable
                }),
            replay_capture_commands_executed: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_commands_executed),
            replay_capture_draw_calls: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_draw_calls),
            replay_capture_host_cpu_ns: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_host_cpu_ns),
            replay_capture_selection_cpu_ns: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_selection_cpu_ns),
            replay_capture_visibility_cpu_ns: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_visibility_cpu_ns),
            replay_capture_draw_submit_cpu_ns: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_draw_submit_cpu_ns),
            checkpoint_cache_hits: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_hits),
            checkpoint_cache_full_refreshes: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_full_refreshes),
            checkpoint_cache_zero_copy_hits: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_zero_copy_hits),
            checkpoint_cache_update_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_update_pixels),
            checkpoint_cache_domain_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_domain_pixels),
            checkpoint_cache_saved_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_saved_pixels),
            replay_capture_cache_hits: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_cache_hits),
            replay_capture_cache_full_refreshes: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_cache_full_refreshes),
            replay_capture_cache_zero_copy_hits: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_cache_zero_copy_hits),
            replay_capture_cache_update_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_cache_update_pixels),
            replay_capture_cache_domain_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_cache_domain_pixels),
            replay_capture_cache_saved_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_cache_saved_pixels),
            checkpoint_causal_proven_unchanged: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_causal_proven_unchanged),
            checkpoint_causal_unproven: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_causal_unproven),
            checkpoint_causal_dependency_changed: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_causal_dependency_changed),
            checkpoint_causal_scene_prefix_changed: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_causal_scene_prefix_changed),
            checkpoint_cache_entries: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_entries),
            checkpoint_cache_bytes: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_bytes),
            checkpoint_cache_admission: aggregate
                .capture_execution
                .map_or(CheckpointCacheAdmissionStats::default(), |summary| {
                    summary.checkpoint_cache_admission
                }),
            capture_downsample_fusion_candidates: aggregate
                .capture_execution
                .map_or(0, |summary| summary.capture_downsample_fusion_candidates),
            capture_downsample_fusion_executed: aggregate
                .capture_execution
                .map_or(0, |summary| summary.capture_downsample_fusion_executed),
            capture_downsample_fusion_elided_capture_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| {
                    summary.capture_downsample_fusion_elided_capture_pixels
                }),
            capture_downsample_fusion_output_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.capture_downsample_fusion_output_pixels),
            capture_downsample_fusion_ineligible: aggregate
                .capture_execution
                .map_or(0, |summary| summary.capture_downsample_fusion_ineligible),
            composite_scene_replay_timing_available,
            composite_scene_replay_expected_spans: composite_scene_replay.expected_spans,
            composite_scene_replay_resolved_spans: composite_scene_replay.resolved_spans,
            composite_scene_replay_gpu_ns: composite_scene_replay.gpu_ns,
            composite_scene_replay_host_cpu_ns: composite_scene_replay.host_cpu_ns,
            composite_scene_replay_scene_scan_pairs: composite_scene_replay.scene_scan_pairs,
            composite_scene_replay_commands_executed: composite_scene_replay.commands_executed,
            composite_scene_replay_draw_calls: composite_scene_replay.draw_calls,
            composite_scene_replay_texture_binds: composite_scene_replay.texture_binds,
            checkpoint_scene_replay_timing_available,
            checkpoint_scene_replay_expected_spans: checkpoint_scene_replay.expected_spans,
            checkpoint_scene_replay_resolved_spans: checkpoint_scene_replay.resolved_spans,
            checkpoint_scene_replay_gpu_ns: checkpoint_scene_replay.gpu_ns,
            checkpoint_scene_replay_host_cpu_ns: checkpoint_scene_replay.host_cpu_ns,
            checkpoint_scene_replay_scene_scan_pairs: checkpoint_scene_replay.scene_scan_pairs,
            checkpoint_scene_replay_commands_executed: checkpoint_scene_replay.commands_executed,
            checkpoint_scene_replay_draw_calls: checkpoint_scene_replay.draw_calls,
            checkpoint_scene_replay_texture_binds: checkpoint_scene_replay.texture_binds,
            checkpoint_replay_command_timing_enabled: command_timing_enabled,
            checkpoint_replay_command_timing_available: command_timing_available,
            checkpoint_replay_command_budget_limit:
                MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE,
            checkpoint_replay_command_budget_reserved: command_timing
                .map_or(0, |commands| commands.budget_reserved),
            checkpoint_replay_command_budget_exhausted: command_timing
                .is_some_and(|commands| commands.budget_exhausted),
            checkpoint_replay_command_expected_spans: command_timing
                .map_or(0, |commands| commands.expected_spans),
            checkpoint_replay_command_resolved_spans: command_timing
                .map_or(0, |commands| commands.resolved_spans),
            checkpoint_replay_command_gpu_ns: command_timing_available
                .then_some(command_timing.map_or(0, |commands| commands.gpu_ns))
                .unwrap_or(0),
            checkpoint_replay_command_host_cpu_ns: command_timing_available
                .then_some(command_timing.map_or(0, |commands| commands.host_cpu_ns))
                .unwrap_or(0),
            checkpoint_replay_command_residual_available: command_residual.is_some(),
            checkpoint_replay_command_residual_ns: command_residual.unwrap_or(0),
            max_checkpoint_replay_command: command_timing_available
                .then_some(command_timing)
                .flatten()
                .and_then(|commands| commands.max),
            graph_residual_attribution_available,
            scene_replay_attributed_ns,
            graph_residual_unattributed_ns,
            capture_execution_summary_available: aggregate.capture_execution.is_some(),
            max_capture_pass: aggregate.max_capture_pass,
            max_effect_pass: aggregate.max_effect_pass,
            max_composite_scene_replay: composite_scene_replay.max,
            max_checkpoint_scene_replay: checkpoint_scene_replay.max,
            diagnostics: aggregate.diagnostics,
            graph_gap_attribution_available,
            max_graph_gap,
        })
    }

    #[cfg(test)]
    pub(super) fn invalidate_pending_for_test(&mut self) -> usize {
        self.invalidate_pending()
    }

    pub(super) fn invalidate_pending(&mut self) -> usize {
        let count = self.pending.len();
        self.pending.clear();
        for state in &mut self.slots {
            if state.phase == SlotPhase::Pending {
                state.phase = SlotPhase::Free;
                state.metadata = None;
            }
        }
        self.free_slots.clear();
        for (slot, state) in self.slots.iter().enumerate() {
            if state.phase == SlotPhase::Free {
                self.free_slots.push(slot);
            }
        }
        self.aggregates.clear();
        if let Some(history) = self.residency_completions.as_mut() {
            **history = GraphCompletionHistory::default();
        }
        if let Some(model) = self.cost_model.as_mut() {
            model.reset();
        }
        if let Some(model) = self.capture_cost_model.as_mut() {
            model.reset();
        }
        self.completed_checkpoint_replay_command_events.clear();
        self.disjoint_invalidated_spans = self.disjoint_invalidated_spans.saturating_add(count);
        count
    }
}
