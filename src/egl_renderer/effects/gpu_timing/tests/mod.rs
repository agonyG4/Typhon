use std::collections::HashSet;
use std::sync::{
    Mutex, MutexGuard,
    atomic::{AtomicI32, AtomicUsize, Ordering},
};

use super::*;
use oblivion_one::effects::RenderPassKind;

static CORE_QUERYIV_CALLS: AtomicUsize = AtomicUsize::new(0);
static CORE_QUERYIV_TARGET: AtomicI32 = AtomicI32::new(0);
static CORE_QUERYIV_PNAME: AtomicI32 = AtomicI32::new(0);
static EXT_QUERYIV_CALLS: AtomicUsize = AtomicUsize::new(0);
static EXT_QUERYIV_TARGET: AtomicI32 = AtomicI32::new(0);
static EXT_QUERYIV_PNAME: AtomicI32 = AtomicI32::new(0);
static TEST_GL_QUERY_NAME: AtomicUsize = AtomicUsize::new(0);
static QUERYIV_TEST_LOCK: Mutex<()> = Mutex::new(());
static PROFILER_ENV_TEST_LOCK: Mutex<()> = Mutex::new(());

pub(crate) struct ProfilerEnvGuard {
    _lock: MutexGuard<'static, ()>,
    timing: Option<std::ffi::OsString>,
    diagnostics: Option<std::ffi::OsString>,
}

impl ProfilerEnvGuard {
    pub(crate) fn new() -> Self {
        let lock = PROFILER_ENV_TEST_LOCK.lock().unwrap();
        Self {
            _lock: lock,
            timing: std::env::var_os(GPU_TIMING_ENV),
            diagnostics: std::env::var_os(GPU_STALL_DIAGNOSTICS_ENV),
        }
    }

    pub(crate) fn set(&self, timing: Option<&str>, diagnostics: Option<&str>) {
        // SAFETY: profiler environment tests serialize mutations with PROFILER_ENV_TEST_LOCK.
        unsafe {
            match timing {
                Some(value) => std::env::set_var(GPU_TIMING_ENV, value),
                None => std::env::remove_var(GPU_TIMING_ENV),
            }
            match diagnostics {
                Some(value) => std::env::set_var(GPU_STALL_DIAGNOSTICS_ENV, value),
                None => std::env::remove_var(GPU_STALL_DIAGNOSTICS_ENV),
            }
        }
    }
}

impl Drop for ProfilerEnvGuard {
    fn drop(&mut self) {
        // SAFETY: profiler environment tests serialize mutations with PROFILER_ENV_TEST_LOCK.
        unsafe {
            match &self.timing {
                Some(value) => std::env::set_var(GPU_TIMING_ENV, value),
                None => std::env::remove_var(GPU_TIMING_ENV),
            }
            match &self.diagnostics {
                Some(value) => std::env::set_var(GPU_STALL_DIAGNOSTICS_ENV, value),
                None => std::env::remove_var(GPU_STALL_DIAGNOSTICS_ENV),
            }
        }
    }
}

unsafe extern "system" fn test_gl_get_string(name: u32) -> *const u8 {
    match name {
        glow::VERSION => c"2.1".as_ptr().cast(),
        glow::EXTENSIONS => c"GL_ARB_timer_query".as_ptr().cast(),
        _ => c"".as_ptr().cast(),
    }
}

unsafe extern "system" fn test_gl_gen_queries(count: i32, query_ids: *mut u32) {
    for offset in 0..count.max(0) as usize {
        let name = TEST_GL_QUERY_NAME
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1) as u32;
        unsafe { *query_ids.add(offset) = name };
    }
}

fn test_gl_context() -> glow::Context {
    // SAFETY: this minimal loader supplies the version-2.1 string queries and query-name
    // allocation used by profiler tests; no other function is called by these test paths.
    unsafe {
        glow::Context::from_loader_function(|name| {
            if name == "glGetString" {
                test_gl_get_string as *const () as *const std::ffi::c_void
            } else if name == "glGenQueries" {
                test_gl_gen_queries as *const () as *const std::ffi::c_void
            } else {
                std::ptr::null()
            }
        })
    }
}

unsafe extern "system" fn fake_core_get_queryiv(target: u32, pname: u32, params: *mut i32) {
    CORE_QUERYIV_CALLS.fetch_add(1, Ordering::Relaxed);
    CORE_QUERYIV_TARGET.store(target as i32, Ordering::Relaxed);
    CORE_QUERYIV_PNAME.store(pname as i32, Ordering::Relaxed);
    unsafe { *params = 64 };
}

unsafe extern "system" fn fake_ext_get_queryiv(target: u32, pname: u32, params: *mut i32) {
    EXT_QUERYIV_CALLS.fetch_add(1, Ordering::Relaxed);
    EXT_QUERYIV_TARGET.store(target as i32, Ordering::Relaxed);
    EXT_QUERYIV_PNAME.store(pname as i32, Ordering::Relaxed);
    unsafe { *params = 64 };
}

fn reset_queryiv_calls() {
    CORE_QUERYIV_CALLS.store(0, Ordering::Relaxed);
    CORE_QUERYIV_TARGET.store(0, Ordering::Relaxed);
    CORE_QUERYIV_PNAME.store(0, Ordering::Relaxed);
    EXT_QUERYIV_CALLS.store(0, Ordering::Relaxed);
    EXT_QUERYIV_TARGET.store(0, Ordering::Relaxed);
    EXT_QUERYIV_PNAME.store(0, Ordering::Relaxed);
}

fn capture_metadata(mode: CaptureTimingMode, checkpoint_count: usize) -> CaptureTimingMetadata {
    CaptureTimingMetadata {
        mode,
        checkpoint_count,
    }
}

fn replay_detail(seed: usize) -> ReplayCaptureExecutionDetail {
    ReplayCaptureExecutionDetail {
        capture_cost_key: None,
        execution_pixels: seed as u64,
        materialization_rects: seed,
        execution_regions: seed.saturating_add(1),
        disjoint_overflowed: seed % 2 == 1,
        candidate_commands: seed.saturating_add(2),
        command_region_pairs: seed.saturating_add(3),
        scene_commands_total: seed.saturating_add(4),
        scene_scan_pairs: seed.saturating_add(5),
        planner_commands_visited: seed.saturating_add(6),
        planner_commands_drawable: seed.saturating_add(7),
        commands_considered: seed.saturating_add(8),
        commands_executed: seed.saturating_add(9),
        draw_calls: seed.saturating_add(10),
        host_cpu_ns: seed as u64 + 11,
        selection_cpu_ns: seed as u64 + 12,
        visibility_cpu_ns: seed as u64 + 13,
        draw_submit_cpu_ns: seed as u64 + 14,
    }
}

fn pass_metadata(
    pass_id: u64,
    kind: RenderPassKind,
    pixels: u64,
    capture: Option<CaptureTimingMetadata>,
) -> TimingSpanMetadata {
    TimingSpanMetadata {
        scope_id: 1,
        frame_id: Some(120),
        pass_id: Some(pass_id),
        instance_id: Some(1),
        purpose: TimingSpanPurpose::Pass,
        kind: Some(kind),
        work: PassTimingWork {
            effect_pixels: pixels,
            ..PassTimingWork::default()
        },
        capture,
        replay_execution: None,
        host_timing: None,
        scene_replay: None,
        scene_replay_execution: None,
        checkpoint_command: None,
    }
}

fn resolve_test_pass(
    state: &mut TimingState,
    scope: GraphTimingScope,
    metadata: TimingSpanMetadata,
    start_ns: u64,
    end_ns: u64,
) {
    let pass = state.begin_pass(scope, metadata).expect("pass slot");
    assert!(state.finish(pass));
    assert!(matches!(
        state.poll_front(true, Some((start_ns, end_ns))),
        PollOutcome::Ready {
            duration_ns: Some(_),
            record: None,
        }
    ));
}

fn composite_scene_replay_work(seed: usize) -> CompositeSceneReplayWork {
    let command_start = seed;
    let command_end = seed.saturating_add(3);
    let active_work_rects = seed.saturating_add(2);
    CompositeSceneReplayWork {
        command_start,
        command_end,
        command_count: command_end.saturating_sub(command_start),
        scene_commands_total: seed.saturating_add(10),
        active_work_rects,
        active_work_pixels: seed as u64 + 20,
        command_region_pairs: command_end
            .saturating_sub(command_start)
            .saturating_mul(active_work_rects),
        scene_scan_pairs: seed.saturating_add(10).saturating_mul(active_work_rects),
        pending_checkpoint_requirements: seed.saturating_add(1),
    }
}

fn composite_scene_replay_detail(seed: usize) -> CompositeSceneReplayExecutionDetail {
    CompositeSceneReplayExecutionDetail {
        host_cpu_ns: seed as u64 + 11,
        commands_considered: seed.saturating_add(12),
        commands_executed: seed.saturating_add(13),
        draw_calls: seed.saturating_add(14),
        texture_binds: seed.saturating_add(15),
        scene_vbo_uploads: seed.saturating_add(16),
        scene_vbo_upload_bytes: seed.saturating_add(17),
    }
}

fn checkpoint_scene_replay_work(seed: usize) -> SceneReplayWork {
    SceneReplayWork {
        command_start: seed,
        command_end: seed.saturating_add(3),
        command_count: 3,
        scene_commands_total: seed.saturating_add(10),
        active_work_rects: seed.saturating_add(2),
        active_work_pixels: seed as u64 + 20,
        command_region_pairs: 3usize.saturating_mul(seed.saturating_add(2)),
        scene_scan_pairs: (seed.saturating_add(10)).saturating_mul(seed.saturating_add(2)),
        pending_checkpoint_requirements: seed.saturating_add(1),
    }
}

fn checkpoint_scene_replay_detail(seed: usize) -> SceneReplayExecutionDetail {
    SceneReplayExecutionDetail {
        host_cpu_ns: seed as u64 + 11,
        commands_considered: seed.saturating_add(12),
        commands_executed: seed.saturating_add(13),
        draw_calls: seed.saturating_add(14),
        texture_binds: seed.saturating_add(15),
        scene_vbo_uploads: seed.saturating_add(16),
        scene_vbo_upload_bytes: seed.saturating_add(17),
    }
}

fn checkpoint_command_metadata(
    command_index: usize,
    layer: ReplayCommandLayerIdentity,
) -> CheckpointReplayCommandTimingMetadata {
    CheckpointReplayCommandTimingMetadata {
        owner_pass_id: 8,
        owner_instance_id: 80,
        owner_kind: RenderPassKind::SceneCapture,
        checkpoint_count: 1,
        command_index,
        layer,
        layer_id: 0,
        sampling: ReplayCommandSampling::ExactNearest,
        planned_clip_count: 1,
        draw_calls: 0,
        vertex_count: 6,
        surface: None,
        resource: None,
        surface_resource_buffer_match: ReplayCommandBufferMatch::NotApplicable,
    }
}

fn command_timing_context(
    scope: GraphTimingScope,
    parent: CheckpointSceneReplayTimingSpan,
    reserved_command_count: usize,
) -> CheckpointReplayCommandTimingContext {
    CheckpointReplayCommandTimingContext {
        scope,
        parent,
        owner_pass_id: 8,
        owner_instance_id: 80,
        owner_kind: RenderPassKind::SceneCapture,
        checkpoint_count: 1,
        reserved_command_count,
        opened_command_count: 0,
    }
}

fn resolve_test_checkpoint_command(
    state: &mut TimingState,
    context: &mut CheckpointReplayCommandTimingContext,
    metadata: CheckpointReplayCommandTimingMetadata,
    timestamps: (u64, u64),
    host: CheckpointReplayCommandHostTiming,
) {
    let command = state
        .begin_checkpoint_replay_command(context, metadata)
        .expect("command timing slot");
    assert!(state.finish(command));
    assert!(state.attach_checkpoint_replay_command_execution_detail(
        command,
        metadata.draw_calls,
        host,
    ));
    assert!(matches!(
        state.poll_front(true, Some(timestamps)),
        PollOutcome::Ready {
            duration_ns: Some(_),
            record: None,
        }
    ));
}

fn resolve_test_composite_scene_replay(
    state: &mut TimingState,
    scope: GraphTimingScope,
    pass_id: u64,
    instance_id: u64,
    work: CompositeSceneReplayWork,
    detail: Option<CompositeSceneReplayExecutionDetail>,
    start_ns: u64,
    end_ns: u64,
) {
    let replay = state
        .begin_composite_scene_replay(scope, pass_id, instance_id, work)
        .expect("composite scene replay slot");
    assert!(state.finish(replay));
    assert_eq!(
        state.attach_composite_scene_replay_execution_detail(replay, detail),
        detail.is_some()
    );
    assert!(matches!(
        state.poll_front(true, Some((start_ns, end_ns))),
        PollOutcome::Ready {
            duration_ns: Some(_),
            record: None,
        }
    ));
}

fn resolve_test_checkpoint_scene_replay(
    state: &mut TimingState,
    scope: GraphTimingScope,
    pass_id: u64,
    instance_id: u64,
    owner_kind: RenderPassKind,
    checkpoint_count: usize,
    work: SceneReplayWork,
    detail: Option<SceneReplayExecutionDetail>,
    start_ns: u64,
    end_ns: u64,
) {
    let replay = state
        .begin_checkpoint_scene_replay(
            scope,
            pass_id,
            instance_id,
            owner_kind,
            checkpoint_count,
            work,
        )
        .expect("checkpoint scene replay slot");
    assert!(state.finish(replay));
    assert_eq!(
        state.attach_checkpoint_scene_replay_execution_detail(replay, detail),
        detail.is_some()
    );
    assert!(matches!(
        state.poll_front(true, Some((start_ns, end_ns))),
        PollOutcome::Ready {
            duration_ns: Some(_),
            record: None,
        }
    ));
}

fn resolve_test_total(
    state: &mut TimingState,
    scope: GraphTimingScope,
    start_ns: u64,
    end_ns: u64,
) -> GpuTimingRecord {
    assert!(state.finish(scope.total));
    match state.poll_front(true, Some((start_ns, end_ns))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected total outcome: {outcome:?}"),
    }
}

mod capture_and_diagnostics;
mod checkpoint_commands;
mod format_and_queries;
mod graph_gap_and_pool;
mod scene_replay;

#[test]
fn capture_admission_churn_exclusion_is_scoped_and_does_not_disable_persistent_samples() {
    let mut state = TimingState::active_for_test(8).with_capture_cost_model(true);
    let first = state.begin_scope(Some(1)).unwrap();
    let second = state.begin_scope(Some(2)).unwrap();
    state.exclude_target_capture_training(first.scope_id);
    let a = state
        .aggregates
        .iter()
        .find(|a| a.scope_id == first.scope_id)
        .unwrap();
    let b = state
        .aggregates
        .iter()
        .find(|a| a.scope_id == second.scope_id)
        .unwrap();
    assert!(!a.target_capture_training_allowed);
    assert!(b.target_capture_training_allowed);
    assert!(a.capture_cost_samples.is_some());
    assert!(b.capture_cost_samples.is_some());
}

#[test]
fn gpu_scope_sampling_warmup_stride_and_age_are_bounded() {
    let mut sampler = GraphScopeSampler::from_interval(4);
    let observed = (1..=24).filter(|_| sampler.sample()).collect::<Vec<_>>();
    assert_eq!(observed, [1, 2, 3, 4, 5, 6, 7, 8, 12, 16, 20, 24]);
    let mut invalid = GraphScopeSampler::from_interval(17);
    assert!((0..32).all(|_| invalid.sample()));
    let mut state = TimingState::active_for_test(8);
    let first = state.begin_scope(Some(1)).unwrap();
    state.skip_scope();
    state.skip_scope();
    let next = state.begin_scope(Some(4)).unwrap();
    assert_eq!(next.scope_id, first.scope_id + 3);
    assert_eq!(state.aggregates.len(), 2);
}

#[test]
fn gpu_cost_revision_defaults_are_conditional_and_explicitly_reversible() {
    use std::ffi::OsStr;
    assert_eq!(revised_cost_defaults(false, true, None, None), (false, 1));
    assert_eq!(revised_cost_defaults(true, true, None, None), (true, 4));
    assert_eq!(revised_cost_defaults(true, false, None, None), (false, 1));
    assert_eq!(
        revised_cost_defaults(true, true, Some(OsStr::new("0")), Some("1")),
        (false, 1)
    );
    assert_eq!(
        revised_cost_defaults(true, false, Some(OsStr::new("1")), Some("4")),
        (true, 4)
    );
    assert_eq!(
        revised_cost_defaults(true, true, None, Some("17")),
        (true, 1)
    );
    assert_eq!(
        revised_cost_defaults(true, true, None, Some("invalid")),
        (true, 1)
    );
    assert_eq!(
        revised_cost_defaults(false, true, Some(OsStr::new("1")), None),
        (false, 1)
    );
}
