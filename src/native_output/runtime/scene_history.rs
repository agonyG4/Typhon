use super::*;
use oblivion_one::compositor::{
    PresentationFrameSnapshot, PresentedCanonicalSceneSnapshot, WindowExitFrameEvidence,
};
use oblivion_one::effects::EffectRect;
use oblivion_one::window_lifecycle_animation::{
    LifecycleFrameSnapshot, lifecycle_visual_transition_bounds,
};

/// Compare scene evidence by reference, avoiding a deep copy-on-write clone.
fn overlay_scene_metadata_matches(old: &NativeSceneSnapshot, new: &NativeSceneSnapshot) -> bool {
    use crate::native_output::output::NativeSceneSnapshotData;
    let NativeSceneSnapshotData {
        surfaces: _,
        background_occlusion,
        surface_occlusion,
        occluded_surface_ids,
        decorations,
        popup_surface_ids,
        external_overlay_surface_ids,
        effect_damage,
        physical_effect_damage,
        presentation_effect_influences,
        effect_identity_signature,
        visibility_signature,
        surface_order_signature,
        shadows,
        natural_scale_presentation,
    } = &**old;
    background_occlusion == &new.background_occlusion
        && surface_occlusion == &new.surface_occlusion
        && occluded_surface_ids == &new.occluded_surface_ids
        && decorations == &new.decorations
        && popup_surface_ids == &new.popup_surface_ids
        && external_overlay_surface_ids == &new.external_overlay_surface_ids
        && effect_damage == &new.effect_damage
        && physical_effect_damage == &new.physical_effect_damage
        && presentation_effect_influences == &new.presentation_effect_influences
        && effect_identity_signature == &new.effect_identity_signature
        && visibility_signature == &new.visibility_signature
        && surface_order_signature == &new.surface_order_signature
        && shadows == &new.shadows
        && natural_scale_presentation == &new.natural_scale_presentation
}

fn overlay_surface_geometry_matches(
    old: &crate::native_output::output::NativeSceneSurfaceSnapshot,
    new: &crate::native_output::output::NativeSceneSurfaceSnapshot,
) -> bool {
    use crate::native_output::output::NativeSceneSurfaceSnapshot;
    let NativeSceneSurfaceSnapshot {
        dmabuf_buffer_id: _, damage: _, content_generation: _, commit_sequence: _,
        scene_node_id,
        surface_id,
        visual_root_surface_id,
        presentation_owner_root_surface_id,
        bounds,
        opaque_geometry_valid,
    } = old;
    scene_node_id == &new.scene_node_id
        && surface_id == &new.surface_id
        && visual_root_surface_id == &new.visual_root_surface_id
        && presentation_owner_root_surface_id == &new.presentation_owner_root_surface_id
        && bounds == &new.bounds
        && opaque_geometry_valid == &new.opaque_geometry_valid
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NativeFrameSceneSnapshot {
    pub(crate) output_id: OutputId,
    pub(crate) frame_id: u64,
    pub(crate) render_generation: u64,
    pub(crate) scene: NativeSceneSnapshot,
    pub(crate) cursor_damage: NativeCursorDamageBounds,
    pub(crate) presentation: PresentationFrameSnapshot,
    pub(crate) lifecycle: LifecycleFrameSnapshot,
    pub(crate) canonical_scene_evidence: Option<PresentedCanonicalSceneSnapshot>,
    pub(crate) window_exit_evidence: Vec<WindowExitFrameEvidence>,
}

impl NativeFrameSceneSnapshot {
    pub(crate) fn from_resolved_frame_scene(
        output_id: OutputId,
        frame_id: u64,
        resolved: &ResolvedNativeFrameScene<'_>,
        cursor_damage: NativeCursorDamageBounds,
    ) -> Self {
        Self {
            output_id,
            frame_id,
            render_generation: resolved.render_generation,
            scene: resolved.snapshot_owned(),
            cursor_damage,
            presentation: resolved.presentation_snapshot.clone(),
            lifecycle: resolved.lifecycle_snapshot.clone(),
            canonical_scene_evidence: resolved.canonical_scene_evidence.clone(),
            window_exit_evidence: resolved.window_exit_evidence.clone(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct NativeSceneHistory {
    output_id: OutputId,
    presented: Option<NativeFrameSceneSnapshot>,
    ready: Option<NativeFrameSceneSnapshot>,
    submitted: VecDeque<(u64, NativeFrameSceneSnapshot)>,
    latest_submitted_frame_id: Option<u64>,
    pending_overlay_scene: Option<(u64, NativeFrameSceneSnapshot)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SceneSubmissionRollbackError {
    TokenMissing,
    TokenNotUnique,
    OutputMismatch,
    FrameIdentityMismatch,
    RenderGenerationMismatch,
    ReadyOccupied,
}

impl std::fmt::Display for SceneSubmissionRollbackError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for SceneSubmissionRollbackError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedNativePresentationTransition {
    pub(crate) token: u64,
    pub(crate) previous_frame_id: Option<u64>,
    pub(crate) current_frame_id: u64,
    pub(crate) damage: OutputDamage,
}

impl NativeSceneHistory {
    const MAX_SUBMITTED_SCENES: usize = 3;

    pub(crate) fn new(presented: NativeFrameSceneSnapshot) -> Self {
        let output_id = presented.output_id;
        Self {
            output_id,
            presented: Some(presented),
            ready: None,
            submitted: VecDeque::new(),
            latest_submitted_frame_id: None,
            pending_overlay_scene: None,
        }
    }

    pub(crate) const fn output_id(&self) -> OutputId {
        self.output_id
    }

    #[cfg(test)]
    pub(crate) fn presented_scene(&self) -> &NativeSceneSnapshot {
        &self
            .presented
            .as_ref()
            .expect("caller must establish a presented scene before using this accessor")
            .scene
    }

    pub(crate) fn presented_scene_if_any(&self) -> Option<&NativeSceneSnapshot> {
        self.presented.as_ref().map(|snapshot| &snapshot.scene)
    }

    /// Lifecycle motion is sampled outside the logical scene, so primary
    /// admission needs its footprint change explicitly. Unchanged samples add
    /// nothing, keeping settled minimized windows from forcing repaints.
    pub(crate) fn lifecycle_admission_damage(
        &self,
        current: &LifecycleFrameSnapshot,
        output_width: u32,
        output_height: u32,
    ) -> Vec<NativeDamageRect> {
        let Some(previous) = self.presented.as_ref().map(|snapshot| &snapshot.lifecycle) else {
            return Vec::new();
        };
        if previous.signature == current.signature {
            return Vec::new();
        }
        lifecycle_damage_rects(previous, output_width, output_height)
            .into_iter()
            .chain(lifecycle_damage_rects(current, output_width, output_height))
            .collect()
    }

    pub(crate) fn ready_frame_identity(&self) -> Option<(u64, u64)> {
        self.ready
            .as_ref()
            .map(|snapshot| (snapshot.frame_id, snapshot.render_generation))
    }

    #[cfg(test)]
    pub(crate) fn ready_snapshot_for_test(&self) -> Option<&NativeFrameSceneSnapshot> {
        self.ready.as_ref()
    }

    /// The scene the READY (rendered, not yet submitted) frame was drawn from.
    pub(crate) fn ready_scene(&self) -> Option<&NativeSceneSnapshot> {
        self.ready.as_ref().map(|snapshot| &snapshot.scene)
    }

    pub(crate) fn has_ready_frame(&self) -> bool {
        self.ready.is_some()
    }

    pub(crate) fn discard_ready_if_identity(
        &mut self,
        frame_id: u64,
        render_generation: u64,
    ) -> bool {
        if self.ready_frame_identity() != Some((frame_id, render_generation)) {
            return false;
        }
        self.ready = None;
        true
    }

    pub(crate) fn presented_presentation_if_any(
        &self,
    ) -> Option<&oblivion_one::compositor::PresentationFrameSnapshot> {
        self.presented
            .as_ref()
            .map(|snapshot| &snapshot.presentation)
    }

    pub(crate) fn presented_frame_id(&self) -> Option<u64> {
        self.presented.as_ref().map(|snapshot| snapshot.frame_id)
    }

    pub(crate) fn latest_submitted_frame_id(&self) -> Option<u64> {
        self.latest_submitted_frame_id
    }

    #[cfg(test)]
    pub(crate) fn presented_scene_node_for_surface(&self, surface_id: u32) -> Option<SceneNodeId> {
        self.presented.as_ref().and_then(|snapshot| {
            snapshot
                .scene
                .surfaces
                .iter()
                .find(|surface| surface.surface_id == surface_id)
                .map(|surface| surface.scene_node_id)
        })
    }

    #[cfg(test)]
    pub(crate) fn presented_decoration_scene_node(
        &self,
        window_id: WindowId,
    ) -> Option<SceneNodeId> {
        self.presented.as_ref().and_then(|snapshot| {
            snapshot
                .scene
                .decorations
                .iter()
                .find(|decoration| decoration.identity().0 == window_id)
                .map(DecorationSceneSnapshot::scene_node_id)
        })
    }

    #[cfg(test)]
    pub(crate) fn presented_client_cursor_scene_node(&self) -> Option<SceneNodeId> {
        self.presented
            .as_ref()
            .and_then(|snapshot| snapshot.cursor_damage.client)
            .map(|cursor| cursor.scene_node_id)
    }

    #[cfg(test)]
    pub(crate) fn submitted_scene_node_for_surface(
        &self,
        token: u64,
        surface_id: u32,
    ) -> Option<SceneNodeId> {
        self.submitted
            .iter()
            .find(|(submitted_token, _)| *submitted_token == token)
            .and_then(|(_, snapshot)| {
                snapshot
                    .scene
                    .surfaces
                    .iter()
                    .find(|surface| surface.surface_id == surface_id)
                    .map(|surface| surface.scene_node_id)
            })
    }

    pub(crate) fn submitted_owner_content_sequence(&self, token: u64, root: u32) -> Option<u64> {
        self.submitted.iter().find(|(submitted_token, _)| *submitted_token == token)
            .and_then(|(_, snapshot)| snapshot.scene.surfaces.iter()
                .filter(|surface| surface.presentation_owner_root_surface_id == root
                    && surface.bounds.is_some()
                    && !snapshot.scene.occluded_surface_ids.contains(&surface.surface_id))
                .map(|surface| surface.commit_sequence).max())
    }

    pub(crate) fn submitted_frame_id(&self, token: u64) -> Option<u64> {
        self.submitted
            .iter()
            .find(|(submitted_token, _)| *submitted_token == token)
            .map(|(_, snapshot)| snapshot.frame_id)
    }

    pub(crate) fn submitted_identity(&self, token: u64) -> Option<(OutputId, u64, u64)> {
        self.submitted
            .iter()
            .find(|(submitted_token, _)| *submitted_token == token)
            .map(|(_, snapshot)| {
                (
                    snapshot.output_id,
                    snapshot.frame_id,
                    snapshot.render_generation,
                )
            })
    }

    pub(crate) fn discard_submission_exact(
        &mut self,
        token: u64,
        expected_output_id: OutputId,
        expected_frame_id: u64,
        expected_render_generation: u64,
    ) -> Result<(), SceneSubmissionRollbackError> {
        let mut matching = self
            .submitted
            .iter()
            .enumerate()
            .filter(|(_, (submitted_token, _))| *submitted_token == token);
        let Some((index, (_, snapshot))) = matching.next() else {
            return Err(SceneSubmissionRollbackError::TokenMissing);
        };
        if matching.next().is_some() {
            return Err(SceneSubmissionRollbackError::TokenNotUnique);
        }
        if self.output_id != expected_output_id || snapshot.output_id != expected_output_id {
            return Err(SceneSubmissionRollbackError::OutputMismatch);
        }
        if snapshot.frame_id != expected_frame_id {
            return Err(SceneSubmissionRollbackError::FrameIdentityMismatch);
        }
        if snapshot.render_generation != expected_render_generation {
            return Err(SceneSubmissionRollbackError::RenderGenerationMismatch);
        }
        self.submitted.remove(index);
        Ok(())
    }

    /// Qualify content-only changes by comparing the entire frozen scene,
    /// not just a generation or dirty rectangle. Every changed surface
    /// must be wholly contained by one of the caller's opaque scanout planes.
    pub(crate) fn overlay_refresh_changes(&self, next: &NativeFrameSceneSnapshot) -> Option<Vec<u32>> {
        let previous = self.presented.as_ref()?;
        if self.pending_overlay_scene.is_some() || self.ready.is_some() || !self.submitted.is_empty()
            || previous.output_id != next.output_id || previous.frame_id != next.frame_id
            || previous.render_generation.checked_add(1) != Some(next.render_generation)
            || previous.presentation.transforms != next.presentation.transforms
            || previous.presentation.opacities != next.presentation.opacities
            || previous.presentation.clips != next.presentation.clips
            || previous.presentation.presented_windows != next.presentation.presented_windows
            || !previous.lifecycle.samples.is_empty() || !next.lifecycle.samples.is_empty() || !next.window_exit_evidence.is_empty()
            || previous.cursor_damage != next.cursor_damage
            || next.scene.natural_scale_presentation || !next.scene.presentation_effect_influences.is_empty()
            || !next.scene.external_overlay_surface_ids.is_empty()
            || previous.scene.surfaces.len() != next.scene.surfaces.len()
            || !overlay_scene_metadata_matches(&previous.scene, &next.scene)
        { return None; }
        let mut changed = Vec::new();
        for (old,new) in previous.scene.surfaces.iter().zip(next.scene.surfaces.iter()) {
            if !overlay_surface_geometry_matches(old,new) { return None; }
            if old.dmabuf_buffer_id != new.dmabuf_buffer_id
                || old.content_generation != new.content_generation || old.commit_sequence != new.commit_sequence
            {
                if !old.opaque_geometry_valid || !new.opaque_geometry_valid
                    || old.dmabuf_buffer_id.is_none() || new.dmabuf_buffer_id.is_none()
                    || old.dmabuf_buffer_id == new.dmabuf_buffer_id
                    || old.commit_sequence >= new.commit_sequence
                { return None; }
                changed.push(new.surface_id);
            } else if new.damage != old.damage
                && !matches!(new.damage, crate::native_output::output::NativeSurfaceDamageEvidence::AuthoritativeEmpty)
            {
                // A fresh dirty region on a non-refreshed surface is not
                // proven to be contained by the replacement plane set.
                return None;
            }
            // Expired damage metadata is not a physical scene change.
        }
        if changed.is_empty() { return None; }
        Some(changed)
    }

    pub(crate) fn queue_overlay_scene(&mut self, token: u64, next: NativeFrameSceneSnapshot) -> bool {
        if token == 0 || self.overlay_refresh_changes(&next).is_none() { return false; }
        self.pending_overlay_scene = Some((token,next));
        true
    }

    pub(crate) fn promote_overlay_scene(&mut self, token: u64) -> bool {
        if !self.pending_overlay_scene.as_ref().is_some_and(|(expected,_)| *expected == token) {
            return false;
        }
        let (_,scene) = self.pending_overlay_scene.take().expect("exact pending overlay scene");
        self.presented = Some(scene);
        true
    }

    pub(crate) fn overlay_scene_pending(&self) -> bool {
        self.pending_overlay_scene.is_some()
    }

    pub(crate) fn discard_overlay_scene(&mut self, token: u64) {
        if self.pending_overlay_scene.as_ref().is_some_and(|(expected,_)| *expected == token) {
            self.pending_overlay_scene = None;
        }
    }

    pub(crate) fn presented_snapshot(&self) -> Option<&NativeFrameSceneSnapshot> {
        self.presented.as_ref()
    }

    pub(crate) fn presented_cursor_damage(&self) -> NativeCursorDamageBounds {
        let Some(cursor_damage) = self
            .presented
            .as_ref()
            .map(|snapshot| snapshot.cursor_damage)
        else {
            return NativeCursorDamageBounds::default();
        };
        NativeCursorDamageBounds {
            previous_client: cursor_damage.client,
            client: cursor_damage.client,
            previous_software: cursor_damage.software,
            software: cursor_damage.software,
        }
    }

    pub(crate) fn cursor_damage(
        &self,
        (client, software): (
            Option<NativeClientCursorDamageState>,
            Option<NativeDamageRect>,
        ),
    ) -> NativeCursorDamageBounds {
        let presented = self.presented_cursor_damage();
        NativeCursorDamageBounds {
            previous_client: presented.client,
            client,
            previous_software: presented.software,
            software,
        }
    }

    pub(crate) fn invalidate_presented_composited_baseline(&mut self) {
        self.presented = None;
    }

    /// Drop all scene history after the old output epoch has been proven quiescent.
    pub(crate) fn reset_composited_history_for_output_epoch(&mut self) {
        self.presented = None;
        self.ready = None;
        self.submitted.clear();
        self.latest_submitted_frame_id = None;
        self.pending_overlay_scene = None;
    }

    pub(crate) fn replace_ready(&mut self, snapshot: NativeFrameSceneSnapshot) -> bool {
        if snapshot.output_id != self.output_id {
            return false;
        }
        self.ready = Some(snapshot);
        true
    }

    pub(crate) fn discard_ready(&mut self) {
        self.ready = None;
    }

    pub(crate) fn queue_submission(&mut self, token: u64) -> bool {
        if self.submitted.len() >= Self::MAX_SUBMITTED_SCENES {
            return false;
        }
        if self
            .ready
            .as_ref()
            .is_some_and(|snapshot| snapshot.output_id != self.output_id)
        {
            return false;
        }
        let Some(snapshot) = self.ready.take() else {
            return false;
        };
        self.latest_submitted_frame_id = Some(snapshot.frame_id);
        self.submitted.push_back((token, snapshot));
        true
    }

    pub(crate) fn queue_submission_or_error(&mut self, token: u64) -> NativeResult<()> {
        self.queue_submission(token).then_some(()).ok_or_else(|| {
            io::Error::other("native submission has no rendered scene snapshot").into()
        })
    }

    pub(crate) fn validate_submission_to_ready_rollback(
        &self,
        token: u64,
        expected_output_id: OutputId,
        expected_frame_id: u64,
        expected_render_generation: u64,
    ) -> Result<(), SceneSubmissionRollbackError> {
        let mut matching = self
            .submitted
            .iter()
            .enumerate()
            .filter(|(_, (submitted_token, _))| *submitted_token == token);
        let Some((_, (_, snapshot))) = matching.next() else {
            return Err(SceneSubmissionRollbackError::TokenMissing);
        };
        if matching.next().is_some() {
            return Err(SceneSubmissionRollbackError::TokenNotUnique);
        }
        if self.output_id != expected_output_id || snapshot.output_id != expected_output_id {
            return Err(SceneSubmissionRollbackError::OutputMismatch);
        }
        if snapshot.frame_id != expected_frame_id {
            return Err(SceneSubmissionRollbackError::FrameIdentityMismatch);
        }
        if snapshot.render_generation != expected_render_generation {
            return Err(SceneSubmissionRollbackError::RenderGenerationMismatch);
        }
        if self.ready.is_some() {
            return Err(SceneSubmissionRollbackError::ReadyOccupied);
        }
        Ok(())
    }

    pub(crate) fn rollback_submission_to_ready(
        &mut self,
        token: u64,
        expected_output_id: OutputId,
        expected_frame_id: u64,
        expected_render_generation: u64,
    ) -> Result<(), SceneSubmissionRollbackError> {
        self.validate_submission_to_ready_rollback(
            token,
            expected_output_id,
            expected_frame_id,
            expected_render_generation,
        )?;
        let index = self
            .submitted
            .iter()
            .position(|(submitted_token, _)| *submitted_token == token)
            .expect("validated submitted scene token remains present");
        let (_, snapshot) = self
            .submitted
            .remove(index)
            .expect("position was returned from submitted scene history");
        self.ready = Some(snapshot);
        Ok(())
    }

    pub(crate) fn prepare_pageflip_transition(
        &self,
        token: u64,
        output_width: u32,
        output_height: u32,
    ) -> Option<PreparedNativePresentationTransition> {
        let (_, current) = self
            .submitted
            .iter()
            .find(|(submitted_token, _)| *submitted_token == token)?;
        if current.output_id != self.output_id {
            return None;
        }
        let previous_frame_id = self.presented.as_ref().map(|snapshot| snapshot.frame_id);
        if previous_frame_id.is_some_and(|frame_id| current.frame_id <= frame_id) {
            return None;
        }
        let damage = match self.presented.as_ref() {
            Some(previous) => {
                let base_damage = native_output_damage_for_scene_snapshots(
                    output_width,
                    output_height,
                    &previous.scene,
                    &current.scene,
                    NativeCursorDamageBounds {
                        previous_client: previous.cursor_damage.client,
                        client: current.cursor_damage.client,
                        previous_software: previous.cursor_damage.software,
                        software: current.cursor_damage.software,
                    },
                )
                .union_surface_rects(
                    opacity_damage_for_frame_snapshots(
                        output_width,
                        output_height,
                        &previous.presentation,
                        &current.presentation,
                        &previous.scene,
                        &current.scene,
                    )
                    .rects,
                )
                .union_surface_rects(
                    clip_damage_for_frame_snapshots(
                        output_width,
                        output_height,
                        &previous.presentation,
                        &current.presentation,
                        &previous.scene,
                        &current.scene,
                    )
                    .rects,
                )
                .union_surface_rects(
                    lifecycle_damage_rects(&previous.lifecycle, output_width, output_height)
                        .into_iter()
                        .chain(lifecycle_damage_rects(
                            &current.lifecycle,
                            output_width,
                            output_height,
                        )),
                );
                let Some(output_bounds) = EffectRect::new(0, 0, output_width, output_height) else {
                    return Some(PreparedNativePresentationTransition {
                        token,
                        previous_frame_id,
                        current_frame_id: current.frame_id,
                        damage: OutputDamage::Full,
                    });
                };
                expand_frame_effect_damage(base_damage, previous, current, output_bounds)
                    .as_renderer_damage(output_width, output_height)
            }
            None => NativeOutputDamage::full_output(output_width, output_height)
                .as_renderer_damage(output_width, output_height),
        };
        Some(PreparedNativePresentationTransition {
            token,
            previous_frame_id,
            current_frame_id: current.frame_id,
            damage,
        })
    }

    pub(crate) fn promote_immediate(&mut self) -> bool {
        if self
            .ready
            .as_ref()
            .is_some_and(|snapshot| snapshot.output_id != self.output_id)
        {
            self.ready = None;
            return false;
        }
        let Some(snapshot) = self.ready.take() else {
            return false;
        };
        self.presented = Some(snapshot);
        true
    }

    #[allow(dead_code)]
    pub(crate) fn promote_immediate_or_error(&mut self) -> NativeResult<()> {
        self.promote_immediate().then_some(()).ok_or_else(|| {
            io::Error::other("immediate presentation has no rendered scene snapshot").into()
        })
    }

    pub(crate) fn promote_pageflip(&mut self, token: u64) -> bool {
        let Some(index) = self
            .submitted
            .iter()
            .position(|(submitted_token, _)| *submitted_token == token)
        else {
            return false;
        };
        let (_, snapshot) = self
            .submitted
            .remove(index)
            .expect("position was returned from submitted scene history");
        if snapshot.output_id != self.output_id {
            return false;
        }
        if self
            .presented
            .as_ref()
            .is_some_and(|presented| snapshot.frame_id <= presented.frame_id)
        {
            return false;
        }
        self.presented = Some(snapshot);
        true
    }

    pub(crate) fn discard_submission(&mut self, token: u64) -> bool {
        let Some(index) = self
            .submitted
            .iter()
            .position(|(submitted_token, _)| *submitted_token == token)
        else {
            return false;
        };
        self.submitted.remove(index).is_some()
    }

    pub(crate) fn discard_unpresented(&mut self) {
        self.pending_overlay_scene = None;
        self.ready = None;
        self.submitted.clear();
    }
}

fn expand_frame_effect_damage(
    base_damage: NativeOutputDamage,
    previous: &NativeFrameSceneSnapshot,
    current: &NativeFrameSceneSnapshot,
    output_bounds: EffectRect,
) -> NativeOutputDamage {
    let presentation_stable = previous.cursor_damage == current.cursor_damage
        && previous.lifecycle.samples.is_empty()
        && current.lifecycle.samples.is_empty()
        && previous.window_exit_evidence.is_empty()
        && current.window_exit_evidence.is_empty()
        && previous.presentation.transforms == current.presentation.transforms
        && previous.presentation.opacities == current.presentation.opacities
        && previous.presentation.clips == current.presentation.clips
        && previous.presentation.presented_windows == current.presentation.presented_windows;
    if presentation_stable
        && let Some(damage) = expand_ordered_backdrop_content_damage(
            &base_damage,
            &previous.scene,
            &current.scene,
            output_bounds,
        )
    {
        return damage;
    }
    expand_physical_effect_damage(
        base_damage,
        &previous.scene.physical_effect_damage,
        &current.scene.physical_effect_damage,
        output_bounds,
    )
}

fn lifecycle_damage_rects(
    snapshot: &LifecycleFrameSnapshot,
    output_width: u32,
    output_height: u32,
) -> Vec<NativeDamageRect> {
    snapshot
        .samples
        .iter()
        .filter_map(|sample| {
            let footprint = lifecycle_visual_transition_bounds(
                sample.effect,
                sample.visual_group,
                sample.progress,
            )?;
            let left = footprint.x();
            let top = footprint.y();
            let right = footprint.x() + footprint.width();
            let bottom = footprint.y() + footprint.height();
            NativeDamageRect {
                x: left.floor() as i32,
                y: top.floor() as i32,
                width: (right - left).ceil().max(1.0) as u32,
                height: (bottom - top).ceil().max(1.0) as u32,
            }
            .clipped_to_output(output_width, output_height)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::compositor::ResolvedEffectScene;
    use oblivion_one::core::SceneNodeId;
    use oblivion_one::presentation_animation::{
        AnimationTime, PresentationEngine, PresentationRetainedVisualIdentity,
        PresentationRetainedVisualKind,
    };
    use oblivion_one::window_lifecycle_animation::{
        LifecycleDirection, LifecycleEffectKind, LifecycleSceneSample, LifecycleVisualGroup,
        LifecycleVisualSource, LifecycleVisualSourceKind, LifecycleWindowSample,
    };

    fn retained_identity(
        window_id: oblivion_one::compositor::WindowId,
        raw: u64,
    ) -> PresentationRetainedVisualIdentity {
        PresentationEngine::enabled()
            .begin_retained_visual(
                SceneNodeId::from_raw(window_id.get()).expect("test scene node"),
                PresentationRetainedVisualKind::WindowLifecycle,
                AnimationTime::from_nanos(raw),
            )
            .expect("test retained lifecycle identity")
    }

    fn snapshot(frame_id: u64) -> NativeFrameSceneSnapshot {
        let output_id = OutputId::from_raw(1).expect("nonzero output id");
        NativeFrameSceneSnapshot {
            output_id,
            frame_id,
            render_generation: frame_id,
            scene: NativeSceneSnapshot::default(),
            cursor_damage: NativeCursorDamageBounds::default(),
            presentation: PresentationFrameSnapshot::empty_for_output(output_id),
            lifecycle: LifecycleFrameSnapshot::default(),
            canonical_scene_evidence: None,
            window_exit_evidence: Vec::new(),
        }
    }

    #[test]
    fn overlay_refresh_requires_exact_scene_except_new_buffer_and_commit() {
        use crate::native_output::output::{NativeSceneSurfaceSnapshot, NativeSurfaceDamageEvidence};
        let surface = |id, x| NativeSceneSurfaceSnapshot {
            surface_id:id, scene_node_id:SceneNodeId::from_raw(u64::from(id)).unwrap(),
            visual_root_surface_id:id,presentation_owner_root_surface_id:id,
            bounds:Some(NativeDamageRect{x,y:0,width:20,height:20}),
            opaque_geometry_valid:true,dmabuf_buffer_id:Some(u64::from(id)),
            damage:NativeSurfaceDamageEvidence::AuthoritativeEmpty,
            content_generation:1,commit_sequence:1,
        };
        let mut base = snapshot(10);
        base.scene.surfaces = vec![surface(1,0),surface(2,25)];
        let mut next = base.clone();
        next.render_generation += 1;
        next.scene.surfaces[0].dmabuf_buffer_id = Some(70);
        next.scene.surfaces[0].commit_sequence += 1;
        next.scene.surfaces[0].content_generation += 1;
        let mut history = NativeSceneHistory::new(base.clone());
        assert_eq!(history.overlay_refresh_changes(&next),Some(vec![1]));
        let mut metadata_changed = next.clone();
        metadata_changed.scene.visibility_signature ^= 1;
        assert!(history.overlay_refresh_changes(&metadata_changed).is_none());
        let mut owner_changed = next.clone();
        owner_changed.scene.surfaces[0].presentation_owner_root_surface_id = 2;
        assert!(history.overlay_refresh_changes(&owner_changed).is_none());
        let mut moved = next.clone();
        moved.scene.surfaces[0].bounds.as_mut().unwrap().x += 1;
        assert!(history.overlay_refresh_changes(&moved).is_none());
        let mut reordered = next.clone();
        reordered.scene.surfaces.swap(0,1);
        assert!(history.overlay_refresh_changes(&reordered).is_none());
        let mut same_buffer = next.clone();
        same_buffer.scene.surfaces[0].dmabuf_buffer_id = Some(1);
        assert!(history.overlay_refresh_changes(&same_buffer).is_none());
        let mut other_dirty = next.clone();
        other_dirty.scene.surfaces[1].damage = NativeSurfaceDamageEvidence::Known(vec![
            NativeDamageRect{x:25,y:0,width:5,height:5}
        ]);
        assert!(history.overlay_refresh_changes(&other_dirty).is_none());
        other_dirty.scene.surfaces[1].damage = NativeSurfaceDamageEvidence::HistoryLost;
        assert!(history.overlay_refresh_changes(&other_dirty).is_none());
        let mut gap = next.clone();
        gap.render_generation += 1;
        assert!(history.overlay_refresh_changes(&gap).is_none());
        assert!(history.queue_overlay_scene(42,next.clone()));
        assert_eq!(history.presented_snapshot(),Some(&base));
        assert!(!history.promote_overlay_scene(43));
        assert_eq!(history.presented_snapshot(),Some(&base));
        history.discard_overlay_scene(43);
        assert!(history.promote_overlay_scene(42));
        assert_eq!(history.presented_snapshot(),Some(&next));
        assert!(!history.promote_overlay_scene(42));
        let mut retry = next.clone();
        retry.render_generation += 1;
        retry.scene.surfaces[0].dmabuf_buffer_id = Some(71);
        retry.scene.surfaces[0].commit_sequence += 1;
        assert!(history.queue_overlay_scene(44,retry));
        history.discard_overlay_scene(44);
        assert!(!history.promote_overlay_scene(44));
        assert_eq!(history.presented_snapshot(),Some(&next));
    }

    fn output_damage_covers(damage: &OutputDamage, expected: NativeDamageRect) -> bool {
        match damage {
            OutputDamage::Full => true,
            OutputDamage::Empty => false,
            OutputDamage::Rects(rects) => rects.iter().any(|actual| {
                i64::from(actual.x) <= expected.left()
                    && i64::from(actual.y) <= expected.top()
                    && i64::from(actual.x) + i64::from(actual.width) >= expected.right()
                    && i64::from(actual.y) + i64::from(actual.height) >= expected.bottom()
            }),
        }
    }

    fn snapshot_with_root(frame_id: u64, x: f64) -> NativeFrameSceneSnapshot {
        let output_id = OutputId::from_raw(1).expect("nonzero output id");
        let sample = oblivion_one::compositor::PresentationSceneSample::empty_for_output(
            output_id,
            oblivion_one::compositor::AnimationTime::from_nanos(frame_id),
            oblivion_one::compositor::PresentationSampleTimeSource::ZeroFallback,
        );
        let presentation = PresentationFrameSnapshot::from_sample_with_presented_windows(
            &sample,
            vec![
                oblivion_one::compositor::PresentedWindowGeometry::with_scene_node(
                    oblivion_one::core::SceneNodeId::from_raw(7).expect("scene node"),
                    7,
                    oblivion_one::compositor::PresentationRect::new(x, 0.0, 100.0, 80.0)
                        .expect("valid window rect"),
                ),
            ],
        );
        NativeFrameSceneSnapshot {
            output_id,
            frame_id,
            render_generation: frame_id,
            scene: NativeSceneSnapshot::default(),
            cursor_damage: NativeCursorDamageBounds::default(),
            presentation,
            lifecycle: LifecycleFrameSnapshot::default(),
            canonical_scene_evidence: None,
            window_exit_evidence: Vec::new(),
        }
    }

    fn snapshot_with_group_clip(
        frame_id: u64,
        root_surface_id: u32,
        clip: oblivion_one::presentation_animation::PresentationClip,
        presented_clip: Option<oblivion_one::presentation_animation::PresentationClipRect>,
        transition: Option<
            oblivion_one::presentation_animation::PresentationClipTransitionEvidence,
        >,
    ) -> NativeFrameSceneSnapshot {
        let output_id = OutputId::from_raw(1).expect("nonzero output id");
        let scene_node_id =
            oblivion_one::core::SceneNodeId::from_raw(7).expect("WindowGroup scene node");
        let mut sample = oblivion_one::compositor::PresentationSceneSample::empty_for_output(
            output_id,
            oblivion_one::compositor::AnimationTime::from_nanos(frame_id),
            oblivion_one::compositor::PresentationSampleTimeSource::ZeroFallback,
        );
        sample.clips.push(
            oblivion_one::presentation_animation::PresentationGroupClip::with_scene_node(
                scene_node_id,
                root_surface_id,
                clip,
                presented_clip,
                transition,
            ),
        );
        let presentation = PresentationFrameSnapshot::from_sample_with_presented_windows(
            &sample,
            vec![
                oblivion_one::compositor::PresentedWindowGeometry::with_scene_node(
                    scene_node_id,
                    root_surface_id,
                    oblivion_one::compositor::PresentationRect::new(0.0, 0.0, 100.0, 80.0)
                        .expect("valid frame geometry"),
                ),
            ],
        );
        NativeFrameSceneSnapshot {
            output_id,
            frame_id,
            render_generation: frame_id,
            scene: NativeSceneSnapshot::default(),
            cursor_damage: NativeCursorDamageBounds::default(),
            presentation,
            lifecycle: LifecycleFrameSnapshot::default(),
            canonical_scene_evidence: None,
            window_exit_evidence: Vec::new(),
        }
    }

    fn lifecycle_snapshot(progress: f64) -> LifecycleFrameSnapshot {
        let source = oblivion_one::compositor::PresentationRect::new(80.0, 60.0, 640.0, 480.0)
            .expect("valid source rectangle");
        let anchor = oblivion_one::compositor::PresentationRect::new(1200.0, 800.0, 48.0, 48.0)
            .expect("valid anchor rectangle");
        let window_id = oblivion_one::compositor::WindowId::from_raw(7).expect("valid window id");
        let presentation_identity = retained_identity(window_id, 1);
        LifecycleFrameSnapshot::from_sample(&LifecycleSceneSample {
            sampled_at: oblivion_one::compositor::AnimationTime::from_nanos(1),
            samples: vec![LifecycleWindowSample {
                window_id,
                root_surface_id: 7,
                presentation_identity,
                payload_id: oblivion_one::compositor::PresentationRetainedVisualPayloadId::from_origin_identity(
                    presentation_identity,
                ),
                painter_order: Default::default(),
                visual_group: LifecycleVisualGroup::from_bounds(
                    source, source, source, anchor, 1920, 1080,
                )
                .expect("valid visual group"),
                visual_source: LifecycleVisualSource {
                    window_id,
                    root_surface_id: 7,
                    presentation_identity,
                    payload_id: oblivion_one::compositor::PresentationRetainedVisualPayloadId::from_origin_identity(
                        presentation_identity,
                    ),
                    resource_payload_id: oblivion_one::compositor::PresentationRetainedVisualPayloadId::from_origin_identity(
                        presentation_identity,
                    ),
                    kind: LifecycleVisualSourceKind::NoOwnedEffects,
                    effect_scene: std::sync::Arc::new(ResolvedEffectScene::default()),
                    render_layout: None,
                },
                effect: LifecycleEffectKind::Lamp,
                progress,
                effect_opacity: if progress >= 1.0 { 0.0 } else { 1.0 },
                mathematically_settled: progress >= 1.0,
                direction: LifecycleDirection::Minimize,
            }],
            minimized_visual_resource_payload_ids: Vec::new(),
        })
    }

    #[test]
    fn submitted_scene_rollback_restores_the_exact_snapshot_and_keeps_latest_diagnostic() {
        let output_id = OutputId::from_raw(1).expect("output");
        let mut restored = snapshot_with_root(2, 240.0);
        restored.cursor_damage.client = Some(NativeClientCursorDamageState {
            surface_id: 8,
            scene_node_id: SceneNodeId::from_raw(8).expect("cursor scene node"),
            generation: 3,
            hotspot_x: 2,
            hotspot_y: 4,
            rect: Some(NativeDamageRect {
                x: 10,
                y: 12,
                width: 16,
                height: 18,
            }),
        });
        restored.lifecycle = lifecycle_snapshot(0.5);
        restored.canonical_scene_evidence = Some(PresentedCanonicalSceneSnapshot {
            output_id,
            render_generation: 2,
            visibility_epoch: 0,
            effect_identity_signature: 99,
            fully_occluded_surface_ids: Default::default(),
            surfaces: Default::default(),
        });
        let identity = retained_identity(
            oblivion_one::compositor::WindowId::from_raw(8).expect("window"),
            8,
        );
        restored.window_exit_evidence.push(WindowExitFrameEvidence {
            identity,
            payload_id: 31,
            root_surface_id: 8,
            scene_node_id: SceneNodeId::from_raw(8).expect("window scene node"),
        });
        let expected = restored.clone();
        assert!(std::sync::Arc::ptr_eq(
            &restored.canonical_scene_evidence.as_ref().unwrap().surfaces,
            &expected.canonical_scene_evidence.as_ref().unwrap().surfaces
        ));
        let window_exit_storage = restored.window_exit_evidence.as_ptr();

        let mut history = NativeSceneHistory::new(snapshot(1));
        assert!(history.replace_ready(restored));
        assert!(history.queue_submission(20));
        assert_eq!(history.latest_submitted_frame_id(), Some(2));

        history
            .rollback_submission_to_ready(20, output_id, 2, 2)
            .expect("exact submitted snapshot returns to READY");

        assert_eq!(history.ready.as_ref(), Some(&expected));
        assert_eq!(
            history
                .ready
                .as_ref()
                .expect("restored READY scene")
                .window_exit_evidence
                .as_ptr(),
            window_exit_storage,
            "rollback moves the existing snapshot instead of cloning its evidence"
        );
        assert_eq!(history.latest_submitted_frame_id(), Some(2));
        assert_eq!(history.submitted_identity(20), None);
    }

    #[test]
    fn rolling_back_worker_scene_preserves_an_older_submitted_pageflip() {
        let output_id = OutputId::from_raw(1).expect("output");
        let mut history = NativeSceneHistory::new(snapshot(1));
        assert!(history.replace_ready(snapshot(2)));
        assert!(history.queue_submission(20));
        assert!(history.replace_ready(snapshot(3)));
        assert!(history.queue_submission(30));

        history
            .rollback_submission_to_ready(30, output_id, 3, 3)
            .expect("only worker-owned scene returns to READY");

        assert_eq!(history.submitted_frame_id(20), Some(2));
        assert_eq!(history.submitted_identity(20), Some((output_id, 2, 2)));
        assert_eq!(history.submitted_identity(30), None);
        assert_eq!(history.ready_frame_identity(), Some((3, 3)));
    }

    #[test]
    fn terminal_compatibility_replan_discards_only_its_exact_scene_token() {
        let output_id = OutputId::from_raw(1).expect("output");
        let mut history = NativeSceneHistory::new(snapshot(1));
        assert!(history.replace_ready(snapshot(2)));
        assert!(history.queue_submission(20));
        assert!(history.replace_ready(snapshot(3)));

        history
            .discard_submission_exact(20, output_id, 2, 2)
            .expect("compatibility replan discards its old scene for a fresh render");

        assert_eq!(history.submitted_identity(20), None);
        assert_eq!(history.ready_frame_identity(), Some((3, 3)));
        assert_eq!(history.latest_submitted_frame_id(), Some(2));
    }

    #[test]
    fn exact_scene_discard_rejects_mismatched_identity_without_mutation() {
        let output_id = OutputId::from_raw(1).expect("output");
        let foreign_output_id = OutputId::from_raw(2).expect("foreign output");
        let mut history = NativeSceneHistory::new(snapshot(1));
        assert!(history.replace_ready(snapshot(2)));
        assert!(history.queue_submission(20));

        assert_eq!(
            history.discard_submission_exact(20, foreign_output_id, 2, 2),
            Err(SceneSubmissionRollbackError::OutputMismatch)
        );
        assert_eq!(
            history.discard_submission_exact(20, output_id, 3, 2),
            Err(SceneSubmissionRollbackError::FrameIdentityMismatch)
        );
        assert_eq!(
            history.discard_submission_exact(20, output_id, 2, 3),
            Err(SceneSubmissionRollbackError::RenderGenerationMismatch)
        );
        assert_eq!(history.submitted_identity(20), Some((output_id, 2, 2)));
    }

    #[test]
    fn submitted_scene_rollback_rejects_an_occupied_ready_slot() {
        let output_id = OutputId::from_raw(1).expect("output");
        let mut history = NativeSceneHistory::new(snapshot(1));
        assert!(history.replace_ready(snapshot(2)));
        assert!(history.queue_submission(20));
        assert!(history.replace_ready(snapshot(3)));
        let ready_before = history.ready.clone();

        assert_eq!(
            history.rollback_submission_to_ready(20, output_id, 2, 2),
            Err(SceneSubmissionRollbackError::ReadyOccupied)
        );
        assert_eq!(history.ready, ready_before);
        assert_eq!(history.submitted_identity(20), Some((output_id, 2, 2)));
    }

    #[test]
    fn submitted_scene_rollback_rejects_wrong_token_output_frame_and_generation() {
        let output_id = OutputId::from_raw(1).expect("output");
        let foreign_output_id = OutputId::from_raw(2).expect("foreign output");
        let mut history = NativeSceneHistory::new(snapshot(1));
        assert!(history.replace_ready(snapshot(2)));
        assert!(history.queue_submission(20));

        assert_eq!(
            history.rollback_submission_to_ready(21, output_id, 2, 2),
            Err(SceneSubmissionRollbackError::TokenMissing)
        );
        assert_eq!(
            history.rollback_submission_to_ready(20, foreign_output_id, 2, 2),
            Err(SceneSubmissionRollbackError::OutputMismatch)
        );
        assert_eq!(
            history.rollback_submission_to_ready(20, output_id, 3, 2),
            Err(SceneSubmissionRollbackError::FrameIdentityMismatch)
        );
        assert_eq!(
            history.rollback_submission_to_ready(20, output_id, 2, 3),
            Err(SceneSubmissionRollbackError::RenderGenerationMismatch)
        );
        assert_eq!(history.ready_frame_identity(), None);
        assert_eq!(history.submitted_identity(20), Some((output_id, 2, 2)));
        assert_eq!(history.latest_submitted_frame_id(), Some(2));
    }

    #[test]
    fn submitted_scene_rollback_rejects_a_foreign_output_snapshot() {
        let output_id = OutputId::from_raw(1).expect("output");
        let foreign_output_id = OutputId::from_raw(2).expect("foreign output");
        let mut history = NativeSceneHistory::new(snapshot(1));
        let mut foreign = snapshot(2);
        foreign.output_id = foreign_output_id;
        history.submitted.push_back((20, foreign));

        assert_eq!(
            history.rollback_submission_to_ready(20, output_id, 2, 2),
            Err(SceneSubmissionRollbackError::OutputMismatch)
        );
        assert_eq!(history.ready_frame_identity(), None);
        assert_eq!(history.submitted_frame_id(20), Some(2));
    }

    #[test]
    fn submitted_scene_rollback_rejects_a_non_unique_worker_token() {
        let output_id = OutputId::from_raw(1).expect("output");
        let mut history = NativeSceneHistory::new(snapshot(1));
        history.submitted.push_back((20, snapshot(2)));
        history.submitted.push_back((20, snapshot(3)));

        assert_eq!(
            history.rollback_submission_to_ready(20, output_id, 2, 2),
            Err(SceneSubmissionRollbackError::TokenNotUnique)
        );
        assert_eq!(history.ready_frame_identity(), None);
        assert_eq!(history.submitted.len(), 2);
        assert_eq!(history.latest_submitted_frame_id(), None);
    }

    #[test]
    fn lifecycle_damage_and_metadata_follow_physical_scene_promotion() {
        let mut initial = snapshot(1);
        initial.lifecycle = lifecycle_snapshot(0.5);
        let mut next = snapshot(2);
        next.lifecycle = lifecycle_snapshot(1.0);
        let mut history = NativeSceneHistory::new(initial);
        history.replace_ready(next.clone());
        assert!(history.queue_submission(20));

        let transition = history
            .prepare_pageflip_transition(20, 1920, 1080)
            .expect("lifecycle scene transition must be prepared");
        assert!(!matches!(transition.damage, OutputDamage::Empty));
        assert_eq!(
            history
                .presented_snapshot()
                .expect("initial scene is presented")
                .lifecycle
                .samples[0]
                .progress,
            0.5
        );
        assert!(history.promote_pageflip(20));
        assert!(
            history
                .presented_snapshot()
                .expect("promoted scene is presented")
                .lifecycle
                .samples[0]
                .mathematically_settled
        );
    }

    fn resolved_with_lifecycle(
        lifecycle_snapshot: LifecycleFrameSnapshot,
    ) -> crate::native_output::runtime::frame::ResolvedNativeFrameScene<'static> {
        let output_id = OutputId::from_raw(1).expect("nonzero output id");
        crate::native_output::runtime::frame::ResolvedNativeFrameScene {
            window_preview: None,
            surfaces: std::borrow::Cow::Borrowed(&[]),
            surface_scene_node_ids: std::borrow::Cow::Borrowed(&[]),
            presentation_owner_root_surface_ids: std::borrow::Cow::Borrowed(&[]),
            decorations: Vec::new(),
            window_corners: Vec::new(),
            window_shadow_style: None,
            popup_surface_ids: std::borrow::Cow::Borrowed(&[]),
            external_overlay_surface_ids: Vec::new(),
            special_workspace_dim: oblivion_one::compositor::SpecialWorkspaceDim::default(),
            wallpaper_echo: None,
            resize_morphs: Vec::new(),
            render_generation: 2,
            visibility: oblivion_one::compositor::FullscreenRenderPlanMetrics::default(),
            snapshot: NativeSceneSnapshot::default(),
            canonical_scene_evidence: None,
            scene_identity_signature: 0,
            workspace_presentation_sample: None,
            special_workspace_presentation: None,
            effects: ResolvedEffectScene::default(),
            effect_scene_resolution_ns: None,
            effect_scene_visible_instances: 0,
            presentation: oblivion_one::compositor::PresentationSceneSample::empty_for_output(
                output_id,
                oblivion_one::compositor::AnimationTime::from_nanos(0),
                oblivion_one::compositor::PresentationSampleTimeSource::ZeroFallback,
            ),
            presentation_snapshot: PresentationFrameSnapshot::empty_for_output(output_id),
            lifecycle: LifecycleSceneSample {
                sampled_at: oblivion_one::compositor::AnimationTime::from_nanos(0),
                samples: Vec::new(),
                minimized_visual_resource_payload_ids: Vec::new(),
            },
            lifecycle_marker_insertions: Vec::new(),
            lifecycle_surfaces: Vec::new(),
            lifecycle_decorations: Vec::new(),
            lifecycle_snapshot,
            window_exit_evidence: Vec::new(),
        }
    }

    #[test]
    fn lifecycle_progress_alone_admits_a_primary_frame() {
        // A minimize/restore frame may change nothing but lifecycle motion.
        // Admission must see that motion, or the cycle ends as NoPrimaryWork
        // and the animation stalls until unrelated input wakes the loop.
        let mut presented = snapshot(1);
        presented.lifecycle = lifecycle_snapshot(0.5);
        let history = NativeSceneHistory::new(presented);

        let moving = resolved_with_lifecycle(lifecycle_snapshot(0.75));
        let damage = super::super::presentation_worker::native_output_damage_for_presented_scene(
            false,
            1920,
            1080,
            &history,
            &moving,
            (None, None),
        );
        assert!(
            !damage.is_empty(),
            "lifecycle motion must damage the output"
        );

        let unchanged = resolved_with_lifecycle(lifecycle_snapshot(0.5));
        let damage = super::super::presentation_worker::native_output_damage_for_presented_scene(
            false,
            1920,
            1080,
            &history,
            &unchanged,
            (None, None),
        );
        assert!(
            damage.is_empty(),
            "an unchanged lifecycle sample must not manufacture repaint"
        );
    }

    #[test]
    fn lifecycle_damage_repairs_ssd_titlebar_above_client() {
        let client = oblivion_one::compositor::PresentationRect::new(400.0, 100.0, 800.0, 600.0)
            .expect("valid client rectangle");
        let ssd_outer = oblivion_one::compositor::PresentationRect::new(384.0, 60.0, 832.0, 640.0)
            .expect("valid SSD rectangle");
        let anchor = oblivion_one::compositor::PresentationRect::new(1200.0, 900.0, 64.0, 64.0)
            .expect("valid anchor rectangle");
        let group =
            LifecycleVisualGroup::from_bounds(client, ssd_outer, client, anchor, 1920, 1080)
                .expect("valid visual group");
        let window_id = oblivion_one::compositor::WindowId::from_raw(8).expect("valid window id");
        let presentation_identity = retained_identity(window_id, 8);
        let snapshot = LifecycleFrameSnapshot::from_sample(&LifecycleSceneSample {
            sampled_at: oblivion_one::compositor::AnimationTime::from_nanos(1),
            samples: vec![LifecycleWindowSample {
                window_id,
                root_surface_id: 8,
                presentation_identity,
                payload_id: oblivion_one::compositor::PresentationRetainedVisualPayloadId::from_origin_identity(
                    presentation_identity,
                ),
                painter_order: Default::default(),
                visual_group: group,
                visual_source: LifecycleVisualSource {
                    window_id,
                    root_surface_id: 8,
                    presentation_identity,
                    payload_id: oblivion_one::compositor::PresentationRetainedVisualPayloadId::from_origin_identity(
                        presentation_identity,
                    ),
                    resource_payload_id: oblivion_one::compositor::PresentationRetainedVisualPayloadId::from_origin_identity(
                        presentation_identity,
                    ),
                    kind: LifecycleVisualSourceKind::NoOwnedEffects,
                    effect_scene: std::sync::Arc::new(ResolvedEffectScene::default()),
                    render_layout: None,
                },
                effect: LifecycleEffectKind::Lamp,
                progress: 0.5,
                effect_opacity: 1.0,
                mathematically_settled: false,
                direction: LifecycleDirection::Minimize,
            }],
            minimized_visual_resource_payload_ids: Vec::new(),
        });

        let damage = lifecycle_damage_rects(&snapshot, 1920, 1080);

        assert_eq!(damage.len(), 1);
        assert!(damage[0].y <= 60);
        assert!(damage[0].y + i32::try_from(damage[0].height).expect("damage fits") >= 964);
    }

    #[test]
    fn rendered_snapshot_advances_presented_history_only_on_matching_pageflip() {
        let mut history = NativeSceneHistory::new(snapshot(1));
        history.replace_ready(snapshot(2));
        assert_eq!(
            history.presented.as_ref().map(|frame| frame.frame_id),
            Some(1)
        );
        assert!(!history.promote_pageflip(77));
        assert_eq!(
            history.presented.as_ref().map(|frame| frame.frame_id),
            Some(1)
        );
        assert!(history.queue_submission(77));
        assert_eq!(
            history.presented.as_ref().map(|frame| frame.frame_id),
            Some(1)
        );
        assert!(history.promote_pageflip(77));
        assert_eq!(
            history.presented.as_ref().map(|frame| frame.frame_id),
            Some(2)
        );
    }

    #[test]
    fn scene_history_rejects_a_snapshot_from_another_logical_output() {
        let first = OutputId::from_raw(1).expect("nonzero output id");
        let second = OutputId::from_raw(2).expect("nonzero output id");
        let mut history = NativeSceneHistory::new(snapshot(1));
        let mut foreign = snapshot(2);
        foreign.output_id = second;

        assert_eq!(history.output_id(), first);
        assert!(!history.replace_ready(foreign));
        assert!(history.ready.is_none());
    }

    #[test]
    fn pageflip_promotion_rejects_a_foreign_output_snapshot() {
        let first = OutputId::from_raw(1).expect("nonzero output id");
        let second = OutputId::from_raw(2).expect("nonzero output id");
        let mut history = NativeSceneHistory::new(snapshot(1));
        let mut foreign = snapshot(2);
        foreign.output_id = second;
        history.submitted.push_back((77, foreign));

        assert!(!history.promote_pageflip(77));
        assert_eq!(
            history
                .presented_snapshot()
                .map(|snapshot| snapshot.output_id),
            Some(first)
        );
    }

    #[test]
    fn presented_window_projection_advances_only_on_physical_promotion() {
        let mut history = NativeSceneHistory::new(snapshot_with_root(1, 100.0));
        history.replace_ready(snapshot_with_root(2, 200.0));
        assert_eq!(
            history
                .presented_snapshot()
                .and_then(|snapshot| snapshot.presentation.presented_window_geometry(7))
                .map(|root| root.presented_rect().x()),
            Some(100.0)
        );
        assert!(history.queue_submission(20));
        assert_eq!(
            history
                .presented_snapshot()
                .and_then(|snapshot| snapshot.presentation.presented_window_geometry(7))
                .map(|root| root.presented_rect().x()),
            Some(100.0)
        );
        assert!(history.promote_pageflip(20));
        assert_eq!(
            history
                .presented_snapshot()
                .and_then(|snapshot| snapshot.presentation.presented_window_geometry(7))
                .map(|root| root.presented_rect().x()),
            Some(200.0)
        );
    }

    #[test]
    fn pageflip_transition_uses_the_actual_presented_predecessor() {
        let mut history = NativeSceneHistory::new(snapshot(1));
        history.replace_ready(snapshot(2));
        assert!(history.queue_submission(20));
        history.replace_ready(snapshot(3));
        assert!(history.queue_submission(30));

        let b_transition = history
            .prepare_pageflip_transition(20, 100, 80)
            .expect("B transition must be prepared");
        assert_eq!(b_transition.previous_frame_id, Some(1));
        assert_eq!(b_transition.current_frame_id, 2);
        assert_eq!(
            history.presented.as_ref().map(|frame| frame.frame_id),
            Some(1)
        );
        assert!(history.promote_pageflip(20));

        let c_transition = history
            .prepare_pageflip_transition(30, 100, 80)
            .expect("C transition must be prepared");
        assert_eq!(c_transition.previous_frame_id, Some(2));
        assert_eq!(c_transition.current_frame_id, 3);
    }

    #[test]
    fn rejected_render_ahead_candidate_does_not_change_next_transition_predecessor() {
        let mut history = NativeSceneHistory::new(snapshot(1));
        history.replace_ready(snapshot(2));
        assert!(history.queue_submission(20));
        history.replace_ready(snapshot(3));
        assert!(history.queue_submission(30));
        assert!(history.discard_submission(20));

        let transition = history
            .prepare_pageflip_transition(30, 100, 80)
            .expect("C transition must be prepared");
        assert_eq!(transition.previous_frame_id, Some(1));
        assert_eq!(transition.current_frame_id, 3);
    }

    #[test]
    fn delayed_pageflip_uses_submitted_c_not_mutable_ready_d() {
        let mut history = NativeSceneHistory::new(snapshot(1));
        history.replace_ready(snapshot(2));
        assert!(history.queue_submission(20));
        assert!(history.promote_pageflip(20));
        history.replace_ready(snapshot(3));
        assert!(history.queue_submission(30));
        history.replace_ready(snapshot(4));

        let transition = history
            .prepare_pageflip_transition(30, 100, 80)
            .expect("C transition must remain available");
        assert_eq!(transition.previous_frame_id, Some(2));
        assert_eq!(transition.current_frame_id, 3);
    }

    #[test]
    fn submitted_xwayland_clip_evidence_survives_backing_replacement_unchanged() {
        use oblivion_one::presentation_animation::{
            PresentationClip, PresentationClipRect, PresentationClipTransitionEvidence,
        };

        let scene_node_id =
            oblivion_one::core::SceneNodeId::from_raw(7).expect("WindowGroup scene node");
        let output_id = OutputId::from_raw(1).expect("output");
        let transaction_id =
            oblivion_one::presentation_animation::PresentationTransactionId::from_raw(55)
                .expect("transaction");
        let revision_id =
            oblivion_one::presentation_animation::PresentationRevisionId::from_raw(66)
                .expect("revision");
        let clip_a = PresentationClipRect::new(100.0, 0.0, 100.0, 80.0).expect("root A clip");
        let clip_b = PresentationClipRect::new(200.0, 100.0, 100.0, 80.0).expect("root B clip");
        let mut frozen_a = snapshot_with_group_clip(
            1,
            70,
            PresentationClip::Rect(clip_a),
            Some(clip_a),
            Some(PresentationClipTransitionEvidence {
                transaction_id,
                revision_id,
                mathematically_settled: true,
            }),
        );
        let region_a = oblivion_one::effects::EffectRegion::from_rect(
            oblivion_one::effects::EffectRect::new(120, 10, 60, 40).expect("frame A influence"),
        );
        frozen_a.scene.presentation_effect_influences.push(
            super::super::output::NativePresentationEffectInfluenceSnapshot {
                scene_node_id,
                presentation_owner_root_surface_id: 70,
                region: region_a.clone(),
            },
        );
        let mut root_b_frame =
            snapshot_with_group_clip(2, 80, PresentationClip::Rect(clip_b), Some(clip_b), None);
        let region_b = oblivion_one::effects::EffectRegion::from_rect(
            oblivion_one::effects::EffectRect::new(220, 110, 60, 40).expect("frame B influence"),
        );
        root_b_frame.scene.presentation_effect_influences.push(
            super::super::output::NativePresentationEffectInfluenceSnapshot {
                scene_node_id,
                presentation_owner_root_surface_id: 80,
                region: region_b.clone(),
            },
        );
        let mut history = NativeSceneHistory::new(snapshot(0));
        assert!(history.replace_ready(frozen_a));
        assert!(history.queue_submission(20));

        // The next frame uses root B, but the submitted root A snapshot stays frozen.
        assert!(history.replace_ready(root_b_frame));
        assert!(history.queue_submission(30));
        let (_, submitted_a) = history
            .submitted
            .iter()
            .find(|(token, _)| *token == 20)
            .expect("root A frame remains submitted");
        let clip = submitted_a
            .presentation
            .clips
            .first()
            .expect("submitted Clip evidence");
        assert_eq!(clip.scene_node_id, scene_node_id);
        assert_eq!(clip.root_surface_id, 70);
        assert_eq!(clip.clip, PresentationClip::Rect(clip_a));
        let transition = clip.transition.expect("submitted exact Clip revision");
        assert_eq!(transition.transaction_id, transaction_id);
        assert_eq!(transition.revision_id, revision_id);
        assert_eq!(submitted_a.presentation.output_id, output_id);
        assert_eq!(
            submitted_a.scene.presentation_effect_influences[0].region,
            region_a
        );
        assert_eq!(
            submitted_a.scene.presentation_effect_influences[0].presentation_owner_root_surface_id,
            70
        );

        let prepared_a = history
            .prepare_pageflip_transition(20, 400, 300)
            .expect("submitted A transition remains frozen");
        assert!(output_damage_covers(
            &prepared_a.damage,
            NativeDamageRect {
                x: 120,
                y: 10,
                width: 60,
                height: 40,
            }
        ));

        assert!(history.promote_pageflip(20));
        let promoted_a = history
            .presented_snapshot()
            .expect("root A frame physically promoted");
        assert_eq!(promoted_a.presentation.clips[0].root_surface_id, 70);
        assert_eq!(
            promoted_a.presentation.clips[0].clip,
            PresentationClip::Rect(clip_a)
        );

        let prepared_b = history
            .prepare_pageflip_transition(30, 400, 300)
            .expect("submitted B transition compares the frozen A and B scenes");
        for expected in [
            NativeDamageRect {
                x: 120,
                y: 10,
                width: 60,
                height: 40,
            },
            NativeDamageRect {
                x: 220,
                y: 110,
                width: 60,
                height: 40,
            },
        ] {
            assert!(output_damage_covers(&prepared_b.damage, expected));
        }

        assert!(history.promote_pageflip(30));
        let promoted_b = history
            .presented_snapshot()
            .expect("root B frame physically promoted");
        assert_eq!(
            promoted_b.scene.presentation_effect_influences[0].region,
            region_b
        );
        assert_eq!(
            promoted_b.scene.presentation_effect_influences[0].presentation_owner_root_surface_id,
            80
        );
        assert_eq!(promoted_b.presentation.clips[0].root_surface_id, 80);
        assert_eq!(
            promoted_b.presentation.clips[0].clip,
            PresentationClip::Rect(clip_b)
        );
    }

    #[test]
    fn rejected_c_is_not_inserted_between_b_and_d() {
        let mut history = NativeSceneHistory::new(snapshot(1));
        history.replace_ready(snapshot(2));
        assert!(history.queue_submission(20));
        assert!(history.promote_pageflip(20));
        history.replace_ready(snapshot(3));
        assert!(history.queue_submission(30));
        assert!(history.discard_submission(30));
        history.replace_ready(snapshot(4));
        assert!(history.queue_submission(40));

        let transition = history
            .prepare_pageflip_transition(40, 100, 80)
            .expect("D transition must be prepared");
        assert_eq!(transition.previous_frame_id, Some(2));
        assert_eq!(transition.current_frame_id, 4);
    }

    #[test]
    fn replacing_ready_and_discarding_submission_never_promotes_stale_frame() {
        let mut history = NativeSceneHistory::new(snapshot(1));
        history.replace_ready(snapshot(2));
        assert!(history.queue_submission(20));
        history.replace_ready(snapshot(3));
        assert!(history.discard_submission(20));
        assert_eq!(
            history.presented.as_ref().map(|frame| frame.frame_id),
            Some(1)
        );
        assert!(history.promote_immediate());
        assert_eq!(
            history.presented.as_ref().map(|frame| frame.frame_id),
            Some(3)
        );
    }

    #[test]
    fn stale_pageflip_token_cannot_regress_newer_presented_scene() {
        let mut history = NativeSceneHistory::new(snapshot(1));
        history.replace_ready(snapshot(2));
        assert!(history.queue_submission(20));
        history.replace_ready(snapshot(3));
        assert!(history.queue_submission(30));
        assert!(history.promote_pageflip(30));
        assert_eq!(
            history.presented.as_ref().map(|frame| frame.frame_id),
            Some(3)
        );
        assert!(!history.promote_pageflip(20));
        assert_eq!(
            history.presented.as_ref().map(|frame| frame.frame_id),
            Some(3)
        );
    }

    #[test]
    fn latest_submitted_frame_diagnostic_is_independent_of_presented_frame() {
        let mut history = NativeSceneHistory::new(snapshot(1));
        assert_eq!(history.latest_submitted_frame_id(), None);

        history.replace_ready(snapshot(2));
        assert!(history.queue_submission(20));
        assert_eq!(history.latest_submitted_frame_id(), Some(2));
        assert_eq!(history.presented_frame_id(), Some(1));

        history.replace_ready(snapshot(3));
        assert_eq!(history.latest_submitted_frame_id(), Some(2));
        assert!(history.queue_submission(30));
        assert_eq!(history.latest_submitted_frame_id(), Some(3));

        assert!(history.promote_pageflip(20));
        assert_eq!(history.presented_frame_id(), Some(2));
        assert_eq!(history.latest_submitted_frame_id(), Some(3));
        history.invalidate_presented_composited_baseline();
        assert_eq!(history.latest_submitted_frame_id(), Some(3));
    }

    #[test]
    fn multiple_rejected_frames_leave_presented_scene_unchanged_until_d_pageflip() {
        let mut history = NativeSceneHistory::new(snapshot(1));
        for (frame_id, token) in [(2, 20), (3, 30)] {
            history.replace_ready(snapshot(frame_id));
            assert!(history.queue_submission(token));
            assert!(history.discard_submission(token));
            assert_eq!(
                history.presented.as_ref().map(|frame| frame.frame_id),
                Some(1)
            );
        }

        history.replace_ready(snapshot(4));
        assert!(history.queue_submission(40));
        assert_eq!(
            history.presented.as_ref().map(|frame| frame.frame_id),
            Some(1)
        );
        assert!(history.promote_pageflip(40));
        assert_eq!(
            history.presented.as_ref().map(|frame| frame.frame_id),
            Some(4)
        );
    }

    #[test]
    fn direct_primary_boundary_invalidates_only_presented_composited_baseline() {
        let mut history = NativeSceneHistory::new(snapshot(1));
        history.replace_ready(snapshot(2));
        assert!(history.queue_submission(20));
        history.replace_ready(snapshot(3));

        history.invalidate_presented_composited_baseline();

        assert!(history.presented_scene_if_any().is_none());
        assert_eq!(history.ready.as_ref().map(|frame| frame.frame_id), Some(3));
        assert_eq!(history.submitted.len(), 1);
        assert_eq!(
            history
                .submitted
                .front()
                .map(|(token, frame)| (*token, frame.frame_id)),
            Some((20, 2))
        );
        assert_eq!(history.latest_submitted_frame_id(), Some(2));
        assert_eq!(
            history.cursor_damage((None, None)),
            NativeCursorDamageBounds::default()
        );
    }

    #[test]
    fn output_epoch_reset_clears_all_composited_scene_owners() {
        let mut history = NativeSceneHistory::new(snapshot(1));
        history.replace_ready(snapshot(2));
        assert!(history.queue_submission(20));
        history.replace_ready(snapshot(3));

        history.reset_composited_history_for_output_epoch();

        assert!(history.presented_scene_if_any().is_none());
        assert!(history.ready_frame_identity().is_none());
        assert_eq!(history.submitted_frame_id(20), None);
        assert!(history.submitted.is_empty());
        assert_eq!(history.latest_submitted_frame_id(), None);
    }
}
