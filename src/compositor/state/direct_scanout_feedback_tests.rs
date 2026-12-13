use super::*;
use crate::compositor::presentation_coverage::{
    PresentationCoverageApplicationGroup, PresentationCoverageOpacity, PresentationCoverageSurface,
};
use crate::compositor::surface::SurfaceRenderBackend;
use crate::render_backend::buffer::{DrmFormat, DrmModifier};

fn pending_fullscreen_analysis() -> DirectScanoutSceneAnalysis {
    let source = PresentationCoverageSurface {
        surface_id: 7,
        target: SurfaceTargetRect::new(0, 0, 1280, 800),
        opacity: PresentationCoverageOpacity::OpaqueRgb8888,
        backend: SurfaceRenderBackend::NativeWayland,
        buffer_source: SurfaceBufferSource::Dmabuf,
        format: Some(DrmFormat::Xrgb8888),
        modifier: Some(DrmModifier(0x0300_0000_0060_6014)),
    };
    let mut blockers = DirectScanoutSceneBlockers::default();
    blockers.push(DirectScanoutSceneRejection::PendingOrUnpublishedWork);
    DirectScanoutSceneAnalysis {
        coverage: PresentationCoverageAnalysis {
            covering_application_group: Some(PresentationCoverageApplicationGroup {
                root_surface_id: 3,
                surface_ids: vec![3, 7],
                surface_details: vec![source.clone()],
                covering_surface: Some(source),
                visible_surface_ids_above_covering: Vec::new(),
            }),
            opacity: PresentationCoverageOpacity::OpaqueRgb8888,
            visible_content_above: Vec::new(),
        },
        effects: DirectScanoutEffectAnalysis::default(),
        candidate: None,
        probe_candidate: None,
        blockers,
    }
}

#[test]
fn pending_frame_keeps_feedback_for_the_covering_source_without_admitting_scanout() {
    let analysis = pending_fullscreen_analysis();

    assert!(analysis.candidate.is_none());
    assert_eq!(analysis.feedback_surface_id(), Some(7));
}

#[test]
fn pending_work_does_not_retract_an_active_scanout_hint() {
    let mut state = CompositorState::default();
    state.activate_surface_scanout_hint(7);
    state.reconcile_surface_scanout_candidate(Some(7));

    for _ in 0..8 {
        state.reconcile_surface_scanout_candidate(
            pending_fullscreen_analysis().feedback_surface_id(),
        );
        assert!(state.dmabuf_surface_scanout_hints.contains(&7));
        state.reconcile_surface_scanout_candidate(Some(7));
    }
}

#[test]
fn actual_scene_blockers_withdraw_scanout_feedback_even_with_pending_work() {
    for blocker in [
        DirectScanoutSceneRejection::OverlayVisible,
        DirectScanoutSceneRejection::EffectRequiresComposition,
        DirectScanoutSceneRejection::BufferSizeMismatch,
        DirectScanoutSceneRejection::NonDmabuf,
        DirectScanoutSceneRejection::ResizePreviewActive,
        DirectScanoutSceneRejection::OwnerRootBufferMissing,
        DirectScanoutSceneRejection::WorkspacePresentationTransition,
    ] {
        let mut analysis = pending_fullscreen_analysis();
        analysis.blockers.push(blocker);

        assert_eq!(analysis.feedback_surface_id(), None, "blocker={blocker:?}");
    }
}

#[test]
fn missing_covering_source_does_not_receive_scanout_feedback() {
    let mut analysis = pending_fullscreen_analysis();
    analysis
        .coverage
        .covering_application_group
        .as_mut()
        .unwrap()
        .covering_surface = None;

    assert_eq!(analysis.feedback_surface_id(), None);
}

#[test]
fn pending_scene_without_a_covering_application_has_no_feedback_candidate() {
    let mut analysis = pending_fullscreen_analysis();
    analysis.coverage = PresentationCoverageAnalysis::default();

    assert_eq!(analysis.feedback_surface_id(), None);
}

#[test]
fn temporary_obstruction_retains_only_the_existing_compatible_source() {
    use DirectScanoutSceneRejection as R;
    let mut state = CompositorState::default();
    let mut analysis = pending_fullscreen_analysis();
    for blocker in [
        R::OverlayVisible,
        R::PopupVisible,
        R::OwnerTreeContentAboveSource,
        R::WindowExitAnimation,
        R::EffectRequiresComposition,
    ] {
        analysis.blockers.push(blocker);
    }
    assert_eq!(analysis.feedback_surface_id(), None);
    assert_eq!(analysis.feedback_retention_surface_id(), Some(7));
    state.reconcile_surface_scanout_candidate_with_retention(None, Some(7));
    assert!(!state.dmabuf_surface_scanout_hints.contains(&7));
    state.reconcile_surface_scanout_candidate(Some(7));
    state.reconcile_surface_scanout_candidate_with_retention(None, Some(7));
    assert!(state.dmabuf_surface_scanout_hints.contains(&7));
    state.reconcile_surface_scanout_candidate_with_retention(None, Some(8));
    assert!(!state.dmabuf_surface_scanout_hints.contains(&7));
    assert!(!state.dmabuf_surface_scanout_hints.contains(&8));
    assert!(analysis.candidate.is_none());
}

#[test]
fn structural_blockers_never_retain_an_allocation_preference() {
    use DirectScanoutSceneRejection as R;
    for blocker in [
        R::OwnerMinimized,
        R::OwnerMissing,
        R::BufferSizeMismatch,
        R::NonDmabuf,
        R::FormatNotProvenOpaque,
        R::ColorRequiresComposition,
        R::PlacementMismatch,
        R::ResizePreviewActive,
        R::WorkspaceOverview,
        R::ApplicationContentAbove,
        R::AnimationTransform,
        R::PresentationOpacity,
    ] {
        let mut analysis = pending_fullscreen_analysis();
        analysis.blockers.push(R::OverlayVisible);
        analysis.blockers.push(blocker);
        assert_eq!(
            analysis.feedback_retention_surface_id(),
            None,
            "{blocker:?}"
        );
    }
    let mut analysis = pending_fullscreen_analysis();
    analysis.blockers.push(R::PopupVisible);
    analysis
        .coverage
        .covering_application_group
        .as_mut()
        .unwrap()
        .covering_surface
        .as_mut()
        .unwrap()
        .opacity = PresentationCoverageOpacity::Unknown;
    assert_eq!(analysis.feedback_retention_surface_id(), None);
}

#[test]
fn opaque_10bit_overlay_cycles_keep_allocation_floor_but_not_direct_admission() {
    use DirectScanoutSceneRejection as R;
    let mut state = CompositorState::default();
    let mut analysis = pending_fullscreen_analysis();
    let source = analysis.coverage.covering_application_group.as_mut().unwrap()
        .covering_surface.as_mut().unwrap();
    source.format = Some(DrmFormat::Other(u32::from_le_bytes(*b"XB30")));
    source.opacity = PresentationCoverageOpacity::OpaqueRgb2101010;
    state.reconcile_surface_scanout_candidate(Some(7));
    state.dmabuf_scanout_buffer_floors.insert(7, 100);
    for blocker in [R::OverlayVisible, R::PopupVisible, R::EffectRequiresComposition] {
        let mut obstructed = analysis.clone();
        obstructed.blockers.push(blocker);
        assert!(obstructed.candidate.is_none());
        assert_eq!(obstructed.feedback_surface_id(), None);
        assert_eq!(obstructed.feedback_retention_surface_id(), Some(7));
        state.reconcile_surface_scanout_candidate_with_retention(
            obstructed.feedback_surface_id(), obstructed.feedback_retention_surface_id());
        assert!(state.surface_buffer_allocated_for_scanout(7, 100));
        assert!(!state.surface_buffer_allocated_for_scanout(7, 99));
        state.reconcile_surface_scanout_candidate(analysis.feedback_surface_id());
        assert_eq!(state.dmabuf_scanout_buffer_floors.get(&7), Some(&100));
    }
    analysis.blockers.push(R::ColorRequiresComposition);
    state.reconcile_surface_scanout_candidate_with_retention(
        analysis.feedback_surface_id(), analysis.feedback_retention_surface_id());
    assert!(!state.dmabuf_surface_scanout_hints.contains(&7));
    assert!(!state.dmabuf_scanout_buffer_floors.contains_key(&7));
}

#[test]
fn explicitly_withdrawn_hint_can_be_reoffered_for_same_eligible_candidate() {
    let mut state = CompositorState::default();
    state.reconcile_surface_scanout_candidate(Some(7));
    state.dmabuf_scanout_buffer_floors.insert(7, 100);
    state.clear_surface_scanout_hint(7);
    assert!(!state.surface_buffer_allocated_for_scanout(7, 100));
    state.reconcile_surface_scanout_candidate(Some(7));
    assert!(state.dmabuf_surface_scanout_hints.contains(&7));
    assert!(!state.surface_buffer_allocated_for_scanout(7, 100));
    state.clear_surface_scanout_hint(7);
    state.reconcile_surface_scanout_candidate_with_retention(None, Some(7));
    assert!(!state.dmabuf_surface_scanout_hints.contains(&7));
}
