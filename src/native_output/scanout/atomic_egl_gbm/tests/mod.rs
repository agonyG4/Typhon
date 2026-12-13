use super::*;
use std::cell::RefCell;
use std::time::Duration;

fn cursor_image(
    revision: u32,
) -> std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage> {
    std::sync::Arc::new(
        oblivion_one::cursor_theme::CompositorCursorImage::from_argb8888(
            vec![revision],
            1,
            1,
            0,
            0,
        )
        .expect("valid one-pixel cursor image"),
    )
}

fn material_generation(revision: u64) -> oblivion_one::effects::EffectRegistryGeneration {
    let mut generation = oblivion_one::effects::EffectRegistryGeneration::empty();
    generation.generation = revision;
    generation
}

fn queue_worker_control(
    transport: &mut AtomicRenderTransport,
    pending: &mut Vec<SequencedRenderControl>,
    epoch: &mut u64,
    overflowed: &mut bool,
    control: AtomicRenderControl,
) -> io::Result<()> {
    let mut coalesced_revision_count = 0;
    let mut peak_pending_depth = pending.len();
    queue_render_control_parts(
        transport,
        pending,
        epoch,
        overflowed,
        &mut coalesced_revision_count,
        &mut peak_pending_depth,
        control,
    )
}

fn adaptive_sync_validation_key() -> CompositedPresentationValidationKey {
    CompositedPresentationValidationKey::new(
        oblivion_one::core::OutputId::from_raw(1).expect("test output ID"),
        9,
        42,
        43,
        DrmFormatModifierPair {
            fourcc: 0x3432_5258,
            modifier: 0,
        },
        OutputPresentationMode::AdaptiveSync,
        0,
        false,
        None,
        false,
        false,
        true,
        DrmContentType::Graphics,
    )
}

fn prepared_adaptive_sync(
    validation_key: Option<CompositedPresentationValidationKey>,
    validation_accepted: bool,
    confirmed_state_matches: bool,
    presentation_state_transition_required: bool,
) -> PreparedCompositedPresentationState {
    PreparedCompositedPresentationState {
        fullscreen: false,
        mode: OutputPresentationMode::AdaptiveSync,
        content_type: DrmContentType::Graphics,
        validation_key,
        validation_accepted,
        confirmed_state_matches,
        presentation_state_transition_required,
        vrr_blocker: None,
        async_blocker: None,
        combination_blocker: None,
        acquire_strategy: 0,
    }
}

fn reactive_double_admission() -> VariableCompositedAdmission {
    VariableCompositedAdmission {
        reactive_double: true,
        desired_credit_one: true,
        render_ahead: false,
        fixed_target_owned: false,
        commit_timing_applies: false,
        deferred_o1: false,
    }
}

mod control_lane;
mod framebuffer;
mod presentation;
mod resources;
