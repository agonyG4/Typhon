use super::*;
use crate::compositor::{PresentedCanonicalSceneSnapshot, PresentedSurfaceContentEvidence};

#[cfg(test)]
pub(super) fn prove_window_exit_source(
    promoted: Option<&PresentedCanonicalSceneSnapshot>,
    output_id: OutputId,
    root_surface_id: u32,
    current_render_generation: u64,
    current_effect_identity_signature: u64,
    current_surfaces: &[PresentedSurfaceContentEvidence],
    has_physically_presented_geometry: bool,
) -> bool {
    window_exit_source_mismatch(
        promoted,
        output_id,
        root_surface_id,
        current_render_generation,
        current_effect_identity_signature,
        current_surfaces,
        has_physically_presented_geometry,
    )
    .is_none()
}

/// Names the first reason the promoted scene does not prove the current
/// source of `root_surface_id`, or `None` when it does.
pub(super) fn window_exit_source_mismatch(
    promoted: Option<&PresentedCanonicalSceneSnapshot>,
    output_id: OutputId,
    root_surface_id: u32,
    current_render_generation: u64,
    current_effect_identity_signature: u64,
    current_surfaces: &[PresentedSurfaceContentEvidence],
    has_physically_presented_geometry: bool,
) -> Option<&'static str> {
    let Some(promoted) = promoted else {
        return Some("source_no_promoted_scene");
    };
    if !has_physically_presented_geometry {
        return Some("source_no_physical_geometry");
    }
    if promoted.output_id != output_id {
        return Some("source_output_mismatch");
    }
    // The scene-wide render generation and effect signature advance with any
    // change anywhere on the output (another window's commit, focus, another
    // blur). Requiring them equal declined nearly every live close. The exact
    // per-surface content comparison below proves the closing window's pixels.
    let _ = (current_render_generation, current_effect_identity_signature);

    let expected = promoted.surfaces_for_owner(root_surface_id);
    let mut current = current_surfaces
        .iter()
        .copied()
        .filter(|surface| surface.presentation_owner_root_surface_id == root_surface_id)
        .collect::<Vec<_>>();
    if expected.is_empty() {
        return Some("source_not_in_promoted_scene");
    }
    if current.is_empty() {
        return Some("source_not_in_current_scene");
    }

    current.sort_unstable_by_key(|surface| (surface.key.surface_id, surface.key.generation));
    if expected
        .windows(2)
        .any(|pair| pair[0].key.surface_id == pair[1].key.surface_id)
        || current
            .windows(2)
            .any(|pair| pair[0].key.surface_id == pair[1].key.surface_id)
    {
        return Some("source_duplicate_surface");
    }

    if expected.len() != current.len() {
        return Some("source_content_mismatch");
    }
    // Clients that repaint continuously (Steam/CEF through xwayland-satellite)
    // are always a few commits ahead of the last promoted frame. Identity,
    // scene node and membership must still match exactly; a strictly newer
    // commit of the same surface only moves the takeover source forward by
    // frames the user was about to see anyway.
    let content_matches = expected.iter().zip(current.iter()).all(|(shown, now)| {
        shown.key == now.key
            && shown.scene_node_id == now.scene_node_id
            && shown.visual_root_surface_id == now.visual_root_surface_id
            && shown.presentation_owner_root_surface_id == now.presentation_owner_root_surface_id
            && match now.commit_sequence.cmp(&shown.commit_sequence) {
                std::cmp::Ordering::Equal => shown.buffer_id == now.buffer_id,
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Less => false,
            }
    });
    (!content_matches).then_some("source_content_mismatch")
}

impl CompositorState {
    pub(in crate::compositor) fn settle_window_exit_physical(
        &mut self,
        _frame_id: u64,
        presentation: &crate::presentation_animation::PresentationFrameSnapshot,
        rendered_exits: &[crate::compositor::WindowExitFrameEvidence],
    ) {
        for evidence in rendered_exits {
            let Some(payload) = self.window_exit_payloads.get_exact(evidence.identity) else {
                log_window_exit_settlement(evidence, "payload_missing");
                continue;
            };
            let Some(revisions) = payload.property_revisions else {
                log_window_exit_settlement(evidence, "no_property_revisions");
                continue;
            };
            if payload.payload_id != evidence.payload_id
                || payload.content.root_surface_id != evidence.root_surface_id
                || payload.content.scene_node_id != evidence.scene_node_id
                || evidence.identity.scene_node_id() != evidence.scene_node_id
                || evidence.identity.kind()
                    != crate::presentation_animation::PresentationRetainedVisualKind::WindowExit
                || self.presentation_animator.active_retained_visual(
                    evidence.scene_node_id,
                    crate::presentation_animation::PresentationRetainedVisualKind::WindowExit,
                ) != Some(evidence.identity)
            {
                log_window_exit_settlement(evidence, "identity_mismatch");
                continue;
            }

            let geometry_settled = presentation.transforms.iter().any(|transform| {
                transform.scene_node_id == evidence.scene_node_id
                    && transform.root_surface_id == evidence.root_surface_id
                    && transform.transaction_id == revisions.transaction_id
                    && transform.revision_id == revisions.geometry_revision_id
                    && transform.mathematically_settled
            });
            let opacity_settled = presentation.opacities.iter().any(|opacity| {
                opacity.scene_node_id == evidence.scene_node_id
                    && opacity.root_surface_id == evidence.root_surface_id
                    && opacity.transition.is_some_and(|transition| {
                        transition.transaction_id == revisions.transaction_id
                            && transition.revision_id == revisions.opacity_revision_id
                            && transition.mathematically_settled
                    })
            });
            let pending = if !geometry_settled {
                Some("geometry_not_settled")
            } else if !opacity_settled {
                Some("opacity_not_settled")
            } else if self
                .presentation_animator
                .transaction_record(revisions.transaction_id)
                .is_some()
            {
                Some("transaction_record_alive")
            } else if self
                .presentation_animator
                .has_geometry_track(evidence.scene_node_id)
            {
                Some("geometry_track_alive")
            } else if self
                .presentation_animator
                .has_opacity_track(evidence.scene_node_id)
            {
                Some("opacity_track_alive")
            } else {
                None
            };
            if let Some(reason) = pending {
                log_window_exit_settlement(evidence, reason);
                continue;
            }
            if !self
                .presentation_animator
                .retire_active_retained_visual_exact(evidence.identity)
            {
                log_window_exit_settlement(evidence, "retire_visual_failed");
                continue;
            }
            let Some(payload) = self.window_exit_payloads.retire_exact(evidence.identity) else {
                log_window_exit_settlement(evidence, "retire_payload_failed");
                continue;
            };
            log_window_exit_settlement(evidence, "retired");
            self.release_retired_window_exit(payload);
            self.advance_scene_render_generation_for_window_exit();
        }
        self.retire_hidden_window_exits_after_present(presentation, rendered_exits);
        self.retire_window_exits_without_motion();
    }

    /// A close can leave the displayed workspace before its final animation
    /// sample. The renderer deliberately omits that exit, so its tracks can
    /// never receive the usual terminal acknowledgement. A real replacement
    /// frame which omitted the exit proves that it no longer owns pixels.
    /// Keep this single-output until absence can be proved across every head.
    fn retire_hidden_window_exits_after_present(
        &mut self,
        presentation: &crate::presentation_animation::PresentationFrameSnapshot,
        rendered_exits: &[crate::compositor::WindowExitFrameEvidence],
    ) {
        if self.logical_output_ids.len() > 1
            || Some(presentation.output_id) != self.native_output_id()
        {
            return;
        }
        let hidden = self
            .window_exit_payloads
            .active_payloads()
            .filter_map(|(identity, payload)| {
                (presentation.sampled_at >= payload.motion_started_at
                    && !self.window_exit_workspace_is_presentable(payload.content.workspace)
                    && !rendered_exits.iter().any(|e| e.identity == identity))
                .then_some(identity)
            })
            .collect::<smallvec::SmallVec<[_; 4]>>();
        for identity in hidden {
            // Exact cancellation and release-queue ownership use the same
            // path as a remap; do not signal a client release directly here.
            self.retire_window_exit_exact(identity);
        }
    }

    /// Retires active exits whose close motion no longer exists. A presented
    /// frame acknowledges settled tracks and removes them; if that frame did
    /// not also carry the exit's evidence (or a track was cancelled), the
    /// exit would otherwise stay forever and be drawn at its frozen rect and
    /// source opacity: the close "ghost".
    fn retire_window_exits_without_motion(&mut self) {
        let finished = self
            .window_exit_payloads
            .active_payloads()
            .filter_map(|(identity, payload)| {
                let revisions = payload.property_revisions?;
                let scene_node_id = payload.content.scene_node_id;
                let animator = &self.presentation_animator;
                (animator
                    .transaction_record(revisions.transaction_id)
                    .is_none()
                    && !animator.has_geometry_track(scene_node_id)
                    && !animator.has_opacity_track(scene_node_id)
                    && !animator.has_clip_track(scene_node_id))
                .then_some((identity, payload.content.root_surface_id))
            })
            .collect::<Vec<_>>();
        for (identity, root_surface_id) in finished {
            let _ = self
                .presentation_animator
                .retire_active_retained_visual_exact(identity);
            let Some(payload) = self.window_exit_payloads.retire_exact(identity) else {
                continue;
            };
            eprintln!(
                "typhon.window_exit_settlement root_surface_id={root_surface_id} state=retired_without_motion"
            );
            self.release_retired_window_exit(payload);
            self.advance_scene_render_generation_for_window_exit();
        }
    }
}

/// Logs each rendered window exit's settlement state once per change, so a
/// retained exit that never retires (and reappears once its tracks end)
/// names what it waits for.
fn log_window_exit_settlement(evidence: &crate::compositor::WindowExitFrameEvidence, state: &str) {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static LAST: Mutex<Option<HashMap<u32, String>>> = Mutex::new(None);
    let Ok(mut last) = LAST.lock() else {
        return;
    };
    let map = last.get_or_insert_with(HashMap::new);
    if map.get(&evidence.root_surface_id).map(String::as_str) == Some(state) {
        return;
    }
    if map.len() > 256 {
        map.clear();
    }
    map.insert(evidence.root_surface_id, state.to_string());
    eprintln!(
        "typhon.window_exit_settlement root_surface_id={} scene_node={:?} state={state}",
        evidence.root_surface_id, evidence.scene_node_id
    );
}
