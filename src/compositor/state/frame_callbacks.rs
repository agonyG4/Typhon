use super::surface_transactions::ActiveSurfacePresentationCommit;
use super::*;
use crate::compositor::frame_batch::FrameCallbackPacingState;
use std::num::NonZeroU64;

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct SurfaceFrameClockState {
    last_admission_ns: Option<u64>,
}

impl SurfaceFrameClockState {
    fn note_commit(&mut self, surface_id: u32, commit_ns: u64) -> FrameCallbackTimingEvidence {
        let admission_ns = self.last_admission_ns.take();
        FrameCallbackTimingEvidence {
            surface_id,
            commit_ns,
            admission_ns,
            reaction_ns: admission_ns
                .filter(|admission_ns| commit_ns >= *admission_ns)
                .map(|admission_ns| commit_ns.saturating_sub(admission_ns)),
        }
    }

    fn note_admission(&mut self, admission_ns: u64) {
        self.last_admission_ns = Some(admission_ns);
    }
}

fn frame_occlusion_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("TYPHON_FRAME_OCCLUSION").is_none_or(|v| v == "1"))
}

impl CompositorState {
    pub(in crate::compositor) fn invalidate_frame_visibility(&mut self) {
        self.frame_visibility_epoch = advance_nonzero_serial(self.frame_visibility_epoch);
        self.fullscreen_tree_coverage_cache.set(None);
    }

    /// Use only evidence from the current, physically published visibility epoch.
    fn current_frame_occlusion_certificate(&self) -> Option<&[u32]> {
        let scene = self.presented_canonical_scene.as_ref()?;
        (scene.visibility_epoch == self.frame_visibility_epoch
            && Some(scene.output_id) == self.native_output_id()
            && !scene.fully_occluded_surface_ids.is_empty())
        .then_some(scene.fully_occluded_surface_ids.as_ref())
    }

    fn certified_occluded_frame_roots(&self, ids: &[u32]) -> HashSet<u32> {
        let surfaces = self.active_scene_surfaces();
        let owners = self.active_scene_presentation_owner_roots_in_order();
        if surfaces.len() != owners.len() {
            return HashSet::default();
        }
        let mut roots = HashSet::default();
        for (&root, surface) in owners.iter().zip(surfaces) {
            if root != surface.surface_id || ids.binary_search(&root).is_err() {
                continue;
            }
            let Some(window_id) = self.window_id_for_surface(root) else {
                continue;
            };
            let Some(window) = self.window(window_id) else {
                continue;
            };
            // Satellite windows have an ordinary XDG role. They follow the
            // same Wayland callback contract; managed X11 without XDG does not.
            if !window.is_workspace_managed()
                || !self.toplevel_surfaces.contains_key(&root)
                || self.focused_window_id == Some(window_id)
                || self.interactive_resize_root() == Some(root)
            {
                continue;
            }
            if owners
                .iter()
                .zip(surfaces)
                .filter(|(owner, _)| **owner == root)
                .all(|(_, member)| ids.binary_search(&member.surface_id).is_ok())
            {
                roots.insert(root);
            }
        }
        roots
    }

    fn frame_occlusion_capture_active(&self) -> bool {
        self.has_ext_toplevel_capture_sessions()
            || self.has_pending_screen_capture()
            || self.has_pending_gpu_screencopy()
    }

    fn frame_occlusion_policy_eligible(&self, capture: bool, has_certificate: bool) -> bool {
        frame_occlusion_enabled()
            && !self.session_lock.hides_content()
            && self.logical_output_ids.len() <= 1
            && !capture
            && !self.workspace_overview_active()
            && self.workspace_presentation.transition().is_none()
            && !self.special_workspace_presentation_active()
            && !self.special_workspace_dim_active()
            && (has_certificate
                || (self.effect_scene_summary.visible_instance_count == 0
                    && self.output_scale.preferred_scale() == 120))
            && self.presented_presentation.is_some()
            && self.active_scene_surfaces().len() <= 32
            && !self.presentation_animator.has_any_track()
            && self.window_lifecycle_animator.active_count() == 0
            && !self
                .presented_lifecycle_physical
                .has_pending_visible(self.output_size.width, self.output_size.height)
    }

    fn frame_occlusion_key_is_current(&self) -> bool {
        let certificate = self.current_frame_occlusion_certificate();
        self.frame_occlusion_key.as_ref().is_some_and(|key| {
            key.visibility_epoch == self.frame_visibility_epoch
                && key.presentation_signature
                    == self
                        .presented_presentation
                        .as_ref()
                        .map_or(0, |p| p.signature)
                && key.eligible
                && key.focused_window == self.focused_window_id
                && key.resize_root == self.interactive_resize_root()
                && key.certificate.as_deref() == certificate
                && self.frame_occlusion_policy_eligible(
                    self.frame_occlusion_capture_active(),
                    certificate.is_some(),
                )
        })
    }

    /// A previously hidden client may be the only source of new work. Do
    /// not wait for a render or an unrelated wire flush to wake its queue.
    pub(in crate::compositor) fn ensure_frame_occlusion_fresh_for_pending_work(&mut self) {
        if !self.frame_occluded_roots.is_empty() && !self.frame_occlusion_key_is_current() {
            self.sync_frame_occlusion();
        }
    }

    /// Re-evaluate at the wire flush boundary after scene mutations. The
    /// renderer's per-repair consumer list is not a full-scene visibility proof.
    pub(in crate::compositor) fn sync_frame_occlusion(&mut self) {
        let capture = self.frame_occlusion_capture_active();
        let certificate = self.current_frame_occlusion_certificate();
        let eligible = self.frame_occlusion_policy_eligible(capture, certificate.is_some());
        let key = FrameOcclusionKey {
            visibility_epoch: self.frame_visibility_epoch,
            presentation_signature: self
                .presented_presentation
                .as_ref()
                .map_or(0, |p| p.signature),
            eligible,
            capture,
            focused_window: self.focused_window_id,
            resize_root: self.interactive_resize_root(),
            // Compare the actual set, not the pageflip ID. Stable scenes
            // must not rebuild callback queues on every presented frame.
            certificate: certificate.and_then(|_| {
                self.presented_canonical_scene
                    .as_ref()
                    .map(|scene| std::sync::Arc::clone(&scene.fully_occluded_surface_ids))
            }),
        };
        self.frame_callback_metrics.occlusion_policy_eligible = eligible;
        self.frame_callback_metrics.occlusion_certified_surfaces =
            key.certificate.as_ref().map_or(0, |ids| ids.len() as u64);
        if self.frame_occlusion_key.as_ref() == Some(&key) {
            self.frame_callback_metrics.occlusion_cache_hits = self
                .frame_callback_metrics
                .occlusion_cache_hits
                .saturating_add(1);
            return;
        }
        let old_capture = self.frame_occlusion_key.as_ref().is_some_and(|k| k.capture);
        self.frame_occlusion_key = Some(key);
        self.frame_callback_metrics.occlusion_replans = self
            .frame_callback_metrics
            .occlusion_replans
            .saturating_add(1);
        let new_roots = if eligible {
            if let Some(ids) = self.current_frame_occlusion_certificate() {
                self.certified_occluded_frame_roots(ids)
            } else {
                self.proven_occluded_frame_roots()
            }
        } else {
            HashSet::default()
        };
        let changed = new_roots != self.frame_occluded_roots;
        // After invalidation, callbacks may have been queued while the
        // proof was stale even when the recomputed root set is identical.
        let reclassify = changed || !new_roots.is_empty() || capture != old_capture;
        self.frame_callback_metrics.occluded_roots = new_roots.len() as u64;
        self.frame_occluded_roots = new_roots;
        if reclassify {
            self.frame_callback_metrics.occlusion_reclassifications = self
                .frame_callback_metrics
                .occlusion_reclassifications
                .saturating_add(1);
            self.refresh_frame_work_visibility();
        }
        if changed || capture != old_capture {
            self.xdg_activation_sync_pending = true;
        }
    }

    fn proven_occluded_frame_roots(&self) -> HashSet<u32> {
        use crate::compositor::{SurfaceOpaqueRegion, SurfaceRenderBackend};
        let surfaces = self.active_scene_surfaces();
        let targets = self.active_scene_render_targets();
        let owners = self.active_scene_presentation_owner_roots_in_order();
        if surfaces.len() != targets.len() || surfaces.len() != owners.len() {
            return HashSet::default();
        }
        let output = SurfaceTargetRect::new(0, 0, self.output_size.width, self.output_size.height);
        let mut opaque = Vec::new();
        let mut candidates = HashSet::default();
        for (i, surface) in surfaces.iter().enumerate() {
            if owners[i] != surface.surface_id
                || surface.render_backend != SurfaceRenderBackend::NativeWayland
            {
                continue;
            }
            let root = surface.surface_id;
            let Some(window_id) = self.window_id_for_surface(root) else {
                continue;
            };
            let Some(window) = self.window(window_id) else {
                continue;
            };
            if !window.is_workspace_managed() || !self.toplevel_surfaces.contains_key(&root) {
                continue;
            }
            let Some(node) = self.presentation_scene_node_id_for_root(root) else {
                continue;
            };
            let (Some(current), Some(presented)) = (
                self.current_visual_root_window_geometry(root),
                self.presented_visual_root_window_geometry(root),
            ) else {
                continue;
            };
            if current.width != presented.width
                || current.height != presented.height
                || current.placement != presented.placement
                || self.presented_presentation_geometry_is_non_identity_for_scene_node(node)
                || self.presented_presentation_opacity_is_non_identity_for_scene_node(node)
                || !self
                    .presented_presentation_clip_for_scene_node(node)
                    .is_unbounded()
                || !window.canonical_opacity().is_opaque()
                || !window.canonical_clip().is_unbounded()
                || surface.visual_clip.is_some()
                || surface.render_target_size.is_some()
                || surface.content_uv_extent.is_some()
                || surface
                    .render_placement
                    .is_some_and(|p| p != surface.placement)
            {
                continue;
            }
            if self.focused_window_id != Some(window_id)
                && self.interactive_resize_root() != Some(root)
            {
                candidates.insert(root);
            }
            if targets[i].width() != surface.width || targets[i].height() != surface.height {
                continue;
            }
            // Use the entire opaque rectangle only for square, unmodified
            // roots. Rounded windows stay conservative in this first policy.
            if self.window_corner_mask_for_root(surface).is_some() {
                continue;
            }
            let target = targets[i];
            let regions: smallvec::SmallVec<[SurfaceTargetRect; 4]> =
                match surface.opaque_region_ref() {
                    SurfaceOpaqueRegion::Full => smallvec::smallvec![target],
                    SurfaceOpaqueRegion::Partial(rects) if rects.len() <= 16 => rects
                        .iter()
                        .filter_map(|r| {
                            SurfaceTargetRect::new(
                                target.x().saturating_add(r.x()),
                                target.y().saturating_add(r.y()),
                                r.width(),
                                r.height(),
                            )
                            .intersection(target)
                        })
                        .collect(),
                    _ => continue,
                };
            for rect in regions {
                if let Some(rect) = rect.intersection(output) {
                    opaque.push((i, root, rect));
                }
                if opaque.len() > 32 {
                    return HashSet::default();
                }
            }
        }
        candidates.retain(|root| {
            // Every visible member must be covered, including popup/subsurface
            // content. An unknown visual member defeats the proof.
            surfaces
                .iter()
                .enumerate()
                .filter(|(i, _)| owners[*i] == *root)
                .all(|(i, surface)| {
                    if surface.visual_clip.is_some()
                        || surface.render_target_size.is_some()
                        || surface.content_uv_extent.is_some()
                        || surface.render_backend != SurfaceRenderBackend::NativeWayland
                    {
                        return false;
                    }
                    targets[i].intersection(output).is_none_or(|target| {
                        use crate::effects::{EffectRect, occlusion_rect_fully_covered};
                        let Some(target) = EffectRect::new(
                            target.x(),
                            target.y(),
                            target.width(),
                            target.height(),
                        ) else {
                            return false;
                        };
                        let covers: smallvec::SmallVec<[EffectRect; 8]> = opaque
                            .iter()
                            .filter(|(upper, owner, _)| *upper > i && owner != root)
                            .filter_map(|(_, _, cover)| {
                                EffectRect::new(cover.x(), cover.y(), cover.width(), cover.height())
                            })
                            .collect();
                        occlusion_rect_fully_covered(target, &covers)
                    })
                })
        });
        candidates
    }

    fn surface_is_geometrically_occluded(&self, surface_id: u32) -> bool {
        if self.frame_occluded_roots.is_empty() || self.session_lock.hides_content() {
            return false;
        }
        let owner = self.presentation_owner_root_for_surface(surface_id);
        self.frame_occluded_roots.contains(&owner)
            // New/unmapped descendants were not part of the coverage proof.
            && self.active_scene_surface_index(surface_id).is_some()
            && self.frame_occlusion_key_is_current()
    }

    pub(in crate::compositor) fn surface_is_visible_for_frame_work(&self, surface_id: u32) -> bool {
        // Session lock is an authoritative visibility boundary.
        if self.session_lock.hides_content() {
            return self.is_cursor_surface(surface_id)
                || self.surface_is_visible_in_active_scene(surface_id);
        }
        if (self.agent_awake_window.is_some()
            || self.roused.any()
            || self.has_ext_toplevel_capture_sessions())
            && self
                .window_id_for_surface(self.presentation_owner_root_for_surface(surface_id))
                .is_some_and(|window_id| {
                    self.agent_awake_window == Some(window_id)
                        || self.roused.contains(window_id)
                        || self.has_live_toplevel_capture_for_window(window_id)
                })
        {
            return true;
        }
        if self.surface_is_geometrically_occluded(surface_id) {
            return false;
        }
        if self.surface_is_visible_in_active_scene(surface_id)
            || self
                .workspace_overview_live_preview_workspace(surface_id)
                .is_some()
        {
            return true;
        }
        let owner_root = self.presentation_owner_root_for_surface(surface_id);
        let Some(window_id) = self.window_id_for_surface(owner_root) else {
            return false;
        };
        let Some(owner_id) = self.workspace_owner_window_id(window_id) else {
            return false;
        };
        self.window(owner_id).is_some_and(|window| {
            !window.state.is_minimized()
                && window
                    .management
                    .is_some_and(|management| match management.location() {
                        WorkspaceLocation::Regular(workspace) => {
                            self.regular_workspace_is_visible_for_frame_work(workspace)
                        }
                        WorkspaceLocation::Special(special) => {
                            self.special_workspace_departing(special)
                        }
                    })
        })
    }

    pub(in crate::compositor) fn queue_frame_callbacks_for_surface(
        &mut self,
        surface_id: u32,
        callbacks: Vec<wl_callback::WlCallback>,
    ) {
        if callbacks.is_empty() {
            return;
        }
        let visible = self.surface_is_visible_for_frame_work(surface_id);
        if !visible && self.surface_is_geometrically_occluded(surface_id) {
            self.frame_callback_metrics.occlusion_callbacks_deferred = self
                .frame_callback_metrics
                .occlusion_callbacks_deferred
                .saturating_add(callbacks.len() as u64);
        }
        let trace_callbacks = self.surface_pipeline_trace_enabled();
        for callback in callbacks {
            if trace_callbacks {
                self.trace_frame_callback_surface(
                    if visible {
                        crate::compositor::SurfacePipelineEvent::FrameCallbackQueuedVisible
                    } else {
                        crate::compositor::SurfacePipelineEvent::FrameCallbackQueuedDeferred
                    },
                    surface_id,
                );
            }
            self.pending_frame_callback_surfaces
                .insert(callback.id(), surface_id);
            if visible {
                self.visible_pending_frame_callbacks.push(callback);
                self.visible_pending_frame_callback_count =
                    self.visible_pending_frame_callback_count.saturating_add(1);
            } else {
                self.pending_frame_callbacks.push(callback);
            }
        }
    }

    pub(in crate::compositor) fn discard_frame_callbacks_for_surface(&mut self, surface_id: u32) {
        self.surface_frame_clock.remove(&surface_id);
        let callback_ids = self
            .pending_frame_callback_surfaces
            .iter()
            .filter_map(|(callback_id, owner_surface_id)| {
                (*owner_surface_id == surface_id).then_some(callback_id.clone())
            })
            .collect::<Vec<_>>();
        if callback_ids.is_empty() {
            return;
        }

        self.discard_frame_callback_ids(&callback_ids);
    }

    pub(in crate::compositor) fn discard_frame_callbacks(
        &mut self,
        callbacks: Vec<wl_callback::WlCallback>,
    ) {
        let callback_ids = callbacks
            .iter()
            .map(|callback| callback.id())
            .collect::<Vec<_>>();
        self.discard_frame_callback_ids(&callback_ids);
    }

    fn discard_frame_callback_ids(&mut self, callback_ids: &[wayland_server::backend::ObjectId]) {
        if callback_ids.is_empty() {
            return;
        }

        let visible_discarded = self
            .visible_pending_frame_callbacks
            .iter()
            .filter(|callback| callback_ids.contains(&callback.id()))
            .count();
        self.visible_pending_frame_callbacks
            .retain(|callback| !callback_ids.contains(&callback.id()));
        self.pending_frame_callbacks
            .retain(|callback| !callback_ids.contains(&callback.id()));
        self.visible_pending_frame_callback_count = self
            .visible_pending_frame_callback_count
            .saturating_sub(visible_discarded);
        for callback_id in callback_ids {
            self.pending_frame_callback_surfaces.remove(callback_id);
            self.pending_frame_callback_timing.remove(callback_id);
        }
        for batch in self.frame_batches.values_mut() {
            if batch.callback_terminal_ownership_checked {
                continue;
            }
            let before = batch.callbacks.len();
            batch
                .callbacks
                .retain(|callback| !callback_ids.contains(&callback.id()));
            let discarded = before.saturating_sub(batch.callbacks.len());
            if discarded > 0 {
                batch.callback_settlement.cancel(discarded);
            }
        }
        for batch in self.retired_frame_batches.values_mut() {
            if batch.callback_terminal_ownership_checked {
                continue;
            }
            let before = batch.callbacks.len();
            batch
                .callbacks
                .retain(|callback| !callback_ids.contains(&callback.id()));
            let discarded = before.saturating_sub(batch.callbacks.len());
            if discarded > 0 {
                batch.callback_settlement.cancel(discarded);
            }
        }
    }

    pub(in crate::compositor) fn take_visible_pending_frame_callbacks(
        &mut self,
    ) -> Vec<wl_callback::WlCallback> {
        // Batch capture can precede a normal wire flush. In particular,
        // wake previously covered clients before taking the visible queue.
        self.ensure_frame_occlusion_fresh_for_pending_work();
        self.take_presenting_output_frame_callbacks()
    }

    pub(in crate::compositor) fn refresh_frame_work_visibility(&mut self) {
        self.xdg_activation_sync_pending = true;
        let callbacks = std::mem::take(&mut self.pending_frame_callbacks);
        let visible_callbacks = std::mem::take(&mut self.visible_pending_frame_callbacks);
        self.pending_frame_callbacks.clear();
        self.visible_pending_frame_callbacks.clear();
        for callback in visible_callbacks.into_iter().chain(callbacks) {
            let surface_id = self
                .pending_frame_callback_surfaces
                .get(&callback.id())
                .copied();
            if surface_id
                .is_some_and(|surface_id| self.surface_is_visible_for_frame_work(surface_id))
            {
                self.visible_pending_frame_callbacks.push(callback);
            } else {
                self.pending_frame_callbacks.push(callback);
            }
        }
        self.visible_pending_frame_callback_count = self.visible_pending_frame_callbacks.len();

        self.refresh_presentation_feedback_eligibility();
    }

    pub(in crate::compositor) fn refresh_presentation_feedback_eligibility(&mut self) {
        let feedbacks = std::mem::take(&mut self.pending_presentation_feedbacks);
        let frame_eligible_feedbacks =
            std::mem::take(&mut self.frame_eligible_pending_presentation_feedbacks);
        if feedbacks.is_empty() && frame_eligible_feedbacks.is_empty() {
            self.frame_eligible_pending_presentation_feedback_count = 0;
            return;
        }
        let fullscreen_plan = self.fullscreen_composition_plan();
        for feedback in frame_eligible_feedbacks.into_iter().chain(feedbacks) {
            if self.pending_presentation_feedback_is_frame_eligible(&feedback, &fullscreen_plan) {
                self.frame_eligible_pending_presentation_feedbacks
                    .push(feedback);
            } else {
                self.pending_presentation_feedbacks.push(feedback);
            }
        }
        self.frame_eligible_pending_presentation_feedback_count =
            self.frame_eligible_pending_presentation_feedbacks.len();
    }

    pub(in crate::compositor) fn queue_pending_presentation_feedbacks(
        &mut self,
        feedbacks: Vec<PendingPresentationFeedback>,
    ) {
        if feedbacks.is_empty() {
            return;
        }
        let fullscreen_plan = self.fullscreen_composition_plan();
        for feedback in feedbacks {
            if self.pending_presentation_feedback_is_frame_eligible(&feedback, &fullscreen_plan) {
                self.frame_eligible_pending_presentation_feedbacks
                    .push(feedback);
                self.frame_eligible_pending_presentation_feedback_count = self
                    .frame_eligible_pending_presentation_feedback_count
                    .saturating_add(1);
            } else {
                self.pending_presentation_feedbacks.push(feedback);
            }
        }
    }

    pub(in crate::compositor) fn discard_presentation_feedbacks(
        &mut self,
        feedbacks: Vec<PendingPresentationFeedback>,
    ) {
        for feedback in feedbacks {
            feedback.feedback.discarded();
        }
    }

    pub(in crate::compositor) fn activate_surface_presentation_commit(
        &mut self,
        surface_id: u32,
        surface_generation: u64,
        commit_sequence: SurfaceCommitSequence,
        feedbacks: Vec<PendingPresentationFeedback>,
    ) {
        if self
            .surface_presentation_generations
            .get(&surface_id)
            .copied()
            != Some(surface_generation)
        {
            self.discard_presentation_feedbacks(feedbacks);
            return;
        }

        self.active_surface_presentation_commits.insert(
            surface_id,
            ActiveSurfacePresentationCommit {
                surface_generation,
                commit_sequence,
            },
        );
        self.discard_superseded_uncaptured_presentation_feedbacks(
            surface_id,
            surface_generation,
            commit_sequence,
        );
        self.queue_pending_presentation_feedbacks(feedbacks);
    }

    pub(in crate::compositor) fn activate_current_surface_presentation_commit(
        &mut self,
        surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
        feedbacks: Vec<PendingPresentationFeedback>,
    ) {
        if let Some(surface_generation) = self
            .surface_presentation_generations
            .get(&surface_id)
            .copied()
        {
            self.activate_surface_presentation_commit(
                surface_id,
                surface_generation,
                commit_sequence,
                feedbacks,
            );
        } else {
            self.discard_presentation_feedbacks(feedbacks);
        }
    }

    fn discard_superseded_uncaptured_presentation_feedbacks(
        &mut self,
        surface_id: u32,
        surface_generation: u64,
        commit_sequence: SurfaceCommitSequence,
    ) {
        let pending = std::mem::take(&mut self.pending_presentation_feedbacks);
        self.pending_presentation_feedbacks = pending
            .into_iter()
            .filter_map(|feedback| {
                let superseded = feedback.surface_id == surface_id
                    && (feedback.surface_presentation_generation != surface_generation
                        || feedback.commit_sequence < commit_sequence);
                if superseded {
                    feedback.feedback.discarded();
                    None
                } else {
                    Some(feedback)
                }
            })
            .collect();

        let frame_eligible =
            std::mem::take(&mut self.frame_eligible_pending_presentation_feedbacks);
        self.frame_eligible_pending_presentation_feedbacks = frame_eligible
            .into_iter()
            .filter_map(|feedback| {
                let superseded = feedback.surface_id == surface_id
                    && (feedback.surface_presentation_generation != surface_generation
                        || feedback.commit_sequence < commit_sequence);
                if superseded {
                    feedback.feedback.discarded();
                    None
                } else {
                    Some(feedback)
                }
            })
            .collect();
        self.frame_eligible_pending_presentation_feedback_count =
            self.frame_eligible_pending_presentation_feedbacks.len();
    }

    pub(in crate::compositor) fn capture_frame_callbacks_for_render(&mut self) {
        if self.legacy_prepared_frame_batch.is_some() {
            return;
        }
        // The compatibility presenter has no native output scene to resolve. Its
        // established render contract admits the frame-eligible feedback set;
        // native submission paths pass their post-culling samples explicitly.
        let presentation_samples = self.compatibility_frame_presentation_samples();
        self.capture_frame_callbacks_for_render_with_presentation_samples(presentation_samples);
    }

    pub(in crate::compositor) fn capture_frame_callbacks_for_render_with_presentation_samples(
        &mut self,
        presentation_samples: impl IntoIterator<Item = SurfacePresentationCommitKey>,
    ) {
        if self.legacy_prepared_frame_batch.is_some() {
            return;
        }
        self.next_legacy_output_frame_id = self
            .next_legacy_output_frame_id
            .checked_add(1)
            .expect("legacy output frame ID overflow");
        let frame_id = self.next_legacy_output_frame_id;
        self.legacy_prepared_frame_batch =
            Some(self.take_frame_batch_for_render_with_presentation_samples(
                frame_id,
                presentation_samples,
            ));
    }

    fn compatibility_frame_presentation_samples(&self) -> Vec<SurfacePresentationCommitKey> {
        self.frame_eligible_pending_presentation_feedbacks
            .iter()
            .map(|feedback| SurfacePresentationCommitKey {
                surface_id: feedback.surface_id,
                presentation_generation: feedback.surface_presentation_generation,
                commit_sequence: feedback.commit_sequence,
            })
            .collect::<Vec<_>>()
    }

    pub(in crate::compositor) fn has_pending_frame_callbacks(&self) -> bool {
        self.visible_pending_frame_callback_count > 0
            || self
                .frame_batches
                .values()
                .any(|batch| !batch.callbacks.is_empty())
            || self
                .scene_work_index
                .has_visible_unowned_callbacks(|id| self.surface_is_visible_for_frame_work(id))
    }

    pub(in crate::compositor) fn has_only_pending_surface_frame_callbacks(&self) -> bool {
        if self.visible_pending_frame_callback_count == 0 {
            return false;
        }
        // A client idling on its frame callback must not turn a frame that
        // advances a compositor animation into a protocol-only present.
        !self.pending_resize_configure_is_flushable()
            && !self.has_pending_frame_prepare_work()
            && self.pending_color_info.is_empty()
            && !self.has_frame_eligible_pending_presentation_feedbacks()
            && !(self.presentation_animator.active_count() > 0
                && self.presentation_animation_has_pending_visible())
            && !self.lifecycle_animation_has_pending_visible()
    }

    fn pending_presentation_feedback_is_frame_eligible(
        &self,
        feedback: &PendingPresentationFeedback,
        fullscreen_plan: &FullscreenCompositionPlan,
    ) -> bool {
        if self.is_cursor_surface(feedback.surface_id) {
            return self
                .client_cursor_render_state()
                .is_some_and(|cursor| cursor.surface.surface_id == feedback.surface_id);
        }
        let visible = self.surface_is_visible_for_frame_work(feedback.surface_id);
        let root = self.presentation_owner_root_for_surface(feedback.surface_id);
        let allowed = fullscreen_plan.allows_composition_root(root);
        visible && allowed
    }

    pub(in crate::compositor) fn take_frame_eligible_pending_presentation_feedbacks(
        &mut self,
    ) -> Vec<PendingPresentationFeedback> {
        self.frame_eligible_pending_presentation_feedback_count = 0;
        std::mem::take(&mut self.frame_eligible_pending_presentation_feedbacks)
    }

    pub(in crate::compositor) fn has_frame_eligible_pending_presentation_feedbacks(&self) -> bool {
        self.frame_eligible_pending_presentation_feedback_count > 0
    }

    pub(in crate::compositor) fn take_presentation_feedbacks_for_samples(
        &mut self,
        presentation_samples: &HashSet<SurfacePresentationCommitKey>,
    ) -> Vec<PendingPresentationFeedback> {
        let frame_eligible =
            std::mem::take(&mut self.frame_eligible_pending_presentation_feedbacks);
        let pending = std::mem::take(&mut self.pending_presentation_feedbacks);
        // Matched feedback never needs visibility reclassification. Build
        // the fullscreen plan only when an unmatched item actually needs it.
        let mut fullscreen_plan = None;
        let mut captured = Vec::new();
        for feedback in frame_eligible.into_iter().chain(pending) {
            if presentation_samples.contains(&SurfacePresentationCommitKey {
                surface_id: feedback.surface_id,
                presentation_generation: feedback.surface_presentation_generation,
                commit_sequence: feedback.commit_sequence,
            }) {
                captured.push(feedback);
            } else if self.pending_presentation_feedback_is_frame_eligible(
                &feedback,
                fullscreen_plan.get_or_insert_with(|| self.fullscreen_composition_plan()),
            ) {
                self.frame_eligible_pending_presentation_feedbacks
                    .push(feedback);
            } else {
                self.pending_presentation_feedbacks.push(feedback);
            }
        }
        self.frame_eligible_pending_presentation_feedback_count =
            self.frame_eligible_pending_presentation_feedbacks.len();
        captured
    }

    pub(in crate::compositor) fn has_unowned_frame_callbacks(&self) -> bool {
        self.visible_pending_frame_callback_count > 0
            || self
                .scene_work_index
                .has_visible_unowned_callbacks(|id| self.surface_is_visible_for_frame_work(id))
    }

    pub(in crate::compositor) fn requeue_frame_callbacks_after_restore(
        &mut self,
        callbacks: Vec<wl_callback::WlCallback>,
    ) {
        for callback in callbacks {
            let visible = self
                .pending_frame_callback_surfaces
                .get(&callback.id())
                .copied()
                .is_some_and(|surface_id| self.surface_is_visible_for_frame_work(surface_id));
            if visible {
                self.visible_pending_frame_callbacks.push(callback);
                self.visible_pending_frame_callback_count =
                    self.visible_pending_frame_callback_count.saturating_add(1);
            } else {
                self.pending_frame_callbacks.push(callback);
            }
        }
    }

    pub(in crate::compositor) fn requeue_presentation_feedbacks_after_restore(
        &mut self,
        feedbacks: Vec<PendingPresentationFeedback>,
    ) {
        let fullscreen_plan = self.fullscreen_composition_plan();
        for feedback in feedbacks {
            if !self.pending_presentation_feedback_matches_active_commit(&feedback) {
                feedback.feedback.discarded();
                continue;
            }
            if self.pending_presentation_feedback_is_frame_eligible(&feedback, &fullscreen_plan) {
                self.frame_eligible_pending_presentation_feedbacks
                    .push(feedback);
                self.frame_eligible_pending_presentation_feedback_count = self
                    .frame_eligible_pending_presentation_feedback_count
                    .saturating_add(1);
            } else {
                self.pending_presentation_feedbacks.push(feedback);
            }
        }
    }

    pub(in crate::compositor) fn take_presentation_feedback_batch_for_samples(
        &mut self,
        presentation_samples: impl IntoIterator<Item = SurfacePresentationCommitKey>,
    ) -> Option<PresentationFeedbackBatchId> {
        let feedbacks = self.take_presentation_feedbacks_for_samples(
            &presentation_samples.into_iter().collect::<HashSet<_>>(),
        );
        if feedbacks.is_empty() {
            return None;
        }
        self.next_presentation_feedback_batch_id = self
            .next_presentation_feedback_batch_id
            .checked_add(1)
            .expect("presentation feedback batch ID overflow");
        let batch_id = PresentationFeedbackBatchId::new(
            NonZeroU64::new(self.next_presentation_feedback_batch_id)
                .expect("presentation feedback batch IDs start at one"),
        );
        let previous = self
            .presentation_feedback_batches
            .insert(batch_id, PresentationFeedbackBatch { feedbacks });
        assert!(
            previous.is_none(),
            "presentation feedback batch ID was reused"
        );
        Some(batch_id)
    }

    pub(in crate::compositor) fn restore_presentation_feedback_batch_after_failure(
        &mut self,
        batch_id: PresentationFeedbackBatchId,
    ) {
        let Some(batch) = self.presentation_feedback_batches.remove(&batch_id) else {
            // A global compositor teardown may have already terminalized the
            // feedback objects while the output transaction was being
            // abandoned.  The physical transaction still owns the ID, but
            // there is no feedback left to restore.
            return;
        };
        self.requeue_presentation_feedbacks_after_restore(batch.feedbacks);
        self.rebuild_scene_work_index();
    }

    pub(in crate::compositor) fn discard_presentation_feedback_batch(
        &mut self,
        batch_id: PresentationFeedbackBatchId,
    ) {
        let Some(batch) = self.presentation_feedback_batches.remove(&batch_id) else {
            // The batch may have been terminalized by global feedback
            // teardown before the output transaction reached its terminal
            // failure path.
            return;
        };
        self.discard_presentation_feedbacks(batch.feedbacks);
    }

    fn pending_presentation_feedback_matches_active_commit(
        &self,
        feedback: &PendingPresentationFeedback,
    ) -> bool {
        self.surface_presentation_generations
            .get(&feedback.surface_id)
            .copied()
            == Some(feedback.surface_presentation_generation)
            && self
                .active_surface_presentation_commits
                .get(&feedback.surface_id)
                .is_some_and(|active| {
                    active.surface_generation == feedback.surface_presentation_generation
                        && active.commit_sequence == feedback.commit_sequence
                })
    }

    pub(crate) fn prepare_terminal_callback_ownership(
        &mut self,
        batch_id: CompositorFrameBatchId,
        disposition: TerminalCallbackDisposition,
    ) -> TerminalCallbackOwnership {
        self.settle_terminal_callback_ownership(batch_id, disposition)
    }

    fn settle_terminal_callback_ownership(
        &mut self,
        batch_id: CompositorFrameBatchId,
        disposition: TerminalCallbackDisposition,
    ) -> TerminalCallbackOwnership {
        let Some(batch) = self.frame_batches.get_mut(&batch_id) else {
            return TerminalCallbackOwnership::Leaked {
                owner: batch_id,
                unresolved: 0,
                reason: TerminalCallbackLeakReason::MissingBatch,
            };
        };
        if batch.callback_terminal_ownership_checked {
            return TerminalCallbackOwnership::None;
        }
        batch.callback_terminal_ownership_checked = true;
        let live = batch
            .callbacks
            .iter()
            .filter(|callback| callback.is_alive())
            .count();
        let cancelled = batch.callbacks.len().saturating_sub(live);
        let settlement = &mut batch.callback_settlement;
        if settlement.count_mismatch || !settlement.is_reconciled() {
            return TerminalCallbackOwnership::Leaked {
                owner: batch_id,
                unresolved: settlement.unresolved,
                reason: TerminalCallbackLeakReason::CountMismatch,
            };
        }
        if settlement.originally_owned == 0 {
            return TerminalCallbackOwnership::None;
        }
        if settlement.unresolved == 0 {
            return if settlement.completed() == 0 && settlement.cancelled > 0 {
                TerminalCallbackOwnership::Cancelled {
                    callbacks: settlement.cancelled,
                }
            } else {
                TerminalCallbackOwnership::Resolved {
                    completed: settlement.completed(),
                }
            };
        }
        match disposition {
            TerminalCallbackDisposition::Presented => {
                settlement.complete_at_presentation_fallback(live);
                settlement.cancel(cancelled);
                if settlement.count_mismatch || !settlement.is_reconciled() {
                    return TerminalCallbackOwnership::Leaked {
                        owner: batch_id,
                        unresolved: settlement.unresolved,
                        reason: TerminalCallbackLeakReason::CountMismatch,
                    };
                }
                TerminalCallbackOwnership::Resolved {
                    completed: settlement.completed(),
                }
            }
            TerminalCallbackDisposition::NoVisualChange => {
                settlement.complete_without_visual(live);
                settlement.cancel(cancelled);
                if settlement.count_mismatch || !settlement.is_reconciled() {
                    return TerminalCallbackOwnership::Leaked {
                        owner: batch_id,
                        unresolved: settlement.unresolved,
                        reason: TerminalCallbackLeakReason::CountMismatch,
                    };
                }
                TerminalCallbackOwnership::Resolved {
                    completed: settlement.completed(),
                }
            }
            TerminalCallbackDisposition::Retryable | TerminalCallbackDisposition::Superseded => {
                settlement.transfer(live);
                settlement.cancel(cancelled);
                if settlement.count_mismatch || !settlement.is_reconciled() {
                    return TerminalCallbackOwnership::Leaked {
                        owner: batch_id,
                        unresolved: settlement.unresolved,
                        reason: TerminalCallbackLeakReason::CountMismatch,
                    };
                }
                if live == 0 {
                    TerminalCallbackOwnership::Cancelled {
                        callbacks: cancelled,
                    }
                } else {
                    TerminalCallbackOwnership::Transferred {
                        owner: batch_id,
                        callbacks: live,
                    }
                }
            }
            TerminalCallbackDisposition::Cancelled => {
                let count = live.saturating_add(cancelled);
                settlement.cancel(count);
                if settlement.count_mismatch || !settlement.is_reconciled() {
                    return TerminalCallbackOwnership::Leaked {
                        owner: batch_id,
                        unresolved: settlement.unresolved,
                        reason: TerminalCallbackLeakReason::CountMismatch,
                    };
                }
                TerminalCallbackOwnership::Cancelled { callbacks: count }
            }
        }
    }

    pub(crate) fn mark_frame_callbacks_rendered(&mut self, batch_id: CompositorFrameBatchId) {
        let rendered_ns = client_pacing_now_ns();
        let (callback_count, callback_commit_ns) = {
            let batch = self
                .frame_batches
                .get_mut(&batch_id)
                .expect("missing compositor frame batch at render completion");
            if batch.callback_pacing_state != FrameCallbackPacingState::Captured {
                return;
            }
            if batch.callbacks.is_empty() {
                batch.callback_pacing_state = FrameCallbackPacingState::RenderedAwaitingAdmission;
                return;
            }
            batch.callback_pacing_state = FrameCallbackPacingState::RenderedAwaitingAdmission;
            batch.callback_render_completed_ns = Some(rendered_ns);
            (batch.callbacks.len(), batch.callback_commit_ns)
        };
        self.frame_callback_metrics.callbacks_marked_rendered = self
            .frame_callback_metrics
            .callbacks_marked_rendered
            .saturating_add(callback_count as u64);
        self.frame_callback_metrics
            .last_callback_render_completed_ns = Some(rendered_ns);
        self.frame_callback_metrics
            .last_callback_commit_to_render_ns = callback_commit_ns
            .filter(|commit_ns| rendered_ns >= *commit_ns)
            .map(|commit_ns| rendered_ns.saturating_sub(commit_ns));
        if client_pacing_enabled() {
            client_pacing_log(
                "frame_callbacks_rendered",
                &[
                    ("frame_batch_id", batch_id.get().to_string()),
                    ("count", callback_count.to_string()),
                    ("render_completed_ns", rendered_ns.to_string()),
                ],
            );
        }
    }

    pub(crate) fn note_frame_callback_admission_failure(
        &mut self,
        batch_id: CompositorFrameBatchId,
    ) {
        let Some(batch) = self.frame_batches.get(&batch_id) else {
            return;
        };
        if batch.callback_pacing_state != FrameCallbackPacingState::RenderedAwaitingAdmission
            || batch.callbacks.is_empty()
        {
            return;
        }
        self.frame_callback_metrics
            .callbacks_retained_after_failed_admission = self
            .frame_callback_metrics
            .callbacks_retained_after_failed_admission
            .saturating_add(batch.callbacks.len() as u64);
        if client_pacing_enabled() {
            client_pacing_log(
                "frame_callbacks_admission_failed",
                &[
                    ("frame_batch_id", batch_id.get().to_string()),
                    ("callbacks_retained", batch.callbacks.len().to_string()),
                ],
            );
        }
    }

    pub(crate) fn note_frame_callbacks_deferred_ready(&mut self, batch_id: CompositorFrameBatchId) {
        let Some(batch) = self.frame_batches.get(&batch_id) else {
            return;
        };
        if batch.callback_pacing_state != FrameCallbackPacingState::RenderedAwaitingAdmission
            || batch.callbacks.is_empty()
        {
            return;
        }
        self.frame_callback_metrics.callbacks_deferred_ready = self
            .frame_callback_metrics
            .callbacks_deferred_ready
            .saturating_add(batch.callbacks.len() as u64);
        if client_pacing_enabled() {
            client_pacing_log(
                "frame_callbacks_deferred_ready",
                &[
                    ("frame_batch_id", batch_id.get().to_string()),
                    ("callbacks_deferred", batch.callbacks.len().to_string()),
                ],
            );
        }
    }

    pub(crate) fn complete_frame_callbacks_after_admission(
        &mut self,
        batch_id: CompositorFrameBatchId,
        admission: FrameCallbackAdmission,
    ) {
        self.complete_frame_callbacks_after_admission_internal(batch_id, admission, true);
    }

    pub(crate) fn complete_direct_frame_callbacks_after_admission(
        &mut self,
        batch_id: CompositorFrameBatchId,
    ) {
        self.complete_frame_callbacks_after_admission_internal(
            batch_id,
            FrameCallbackAdmission::Direct,
            false,
        );
    }

    fn complete_frame_callbacks_after_admission_internal(
        &mut self,
        batch_id: CompositorFrameBatchId,
        admission: FrameCallbackAdmission,
        require_rendered: bool,
    ) {
        let admission_ns = client_pacing_now_ns();
        let (callbacks, callback_commit_ns, callback_render_completed_ns) = {
            let batch = self
                .frame_batches
                .get_mut(&batch_id)
                .expect("missing compositor frame batch at output admission");
            if batch.callbacks.is_empty()
                || batch.callback_pacing_state == FrameCallbackPacingState::Completed
            {
                return;
            }
            if require_rendered {
                assert_eq!(
                    batch.callback_pacing_state,
                    FrameCallbackPacingState::RenderedAwaitingAdmission,
                    "callbacks cannot complete before successful rendering"
                );
            }
            let callbacks = std::mem::take(&mut batch.callbacks);
            let live = callbacks
                .iter()
                .filter(|callback| callback.is_alive())
                .count();
            let cancelled = callbacks.len().saturating_sub(live);
            batch.callback_settlement.complete_after_admission(live);
            batch.callback_settlement.cancel(cancelled);
            debug_assert!(
                !batch.callback_settlement.count_mismatch
                    && batch.callback_settlement.is_reconciled(),
                "output admission must reconcile every callback terminal"
            );
            batch.callback_admission_ns = Some(admission_ns);
            batch.callback_pacing_state = FrameCallbackPacingState::Completed;
            batch.callback_terminal_ownership_checked = true;
            (
                callbacks,
                batch.callback_commit_ns,
                batch.callback_render_completed_ns,
            )
        };
        if callbacks.is_empty() {
            return;
        }
        self.record_callback_admission_metrics(
            batch_id,
            admission,
            callbacks.len(),
            callback_commit_ns,
            callback_render_completed_ns,
            admission_ns,
        );
        self.record_surface_callback_admission(&callbacks, admission_ns);
        self.complete_frame_callbacks(callbacks);
    }

    pub(crate) fn complete_frame_callbacks_at_presentation_fallback(
        &mut self,
        batch_id: CompositorFrameBatchId,
    ) {
        let (callbacks, callback_render_completed_ns) = {
            let batch = self
                .frame_batches
                .get_mut(&batch_id)
                .expect("missing compositor frame batch at presentation fallback");
            if batch.callbacks.is_empty()
                || batch.callback_pacing_state == FrameCallbackPacingState::Completed
            {
                return;
            }
            let callbacks = std::mem::take(&mut batch.callbacks);
            let live = callbacks
                .iter()
                .filter(|callback| callback.is_alive())
                .count();
            let cancelled = callbacks.len().saturating_sub(live);
            if batch.callback_settlement.unresolved > 0 {
                batch
                    .callback_settlement
                    .complete_at_presentation_fallback(live);
                batch.callback_settlement.cancel(cancelled);
            }
            batch.callback_pacing_state = FrameCallbackPacingState::Completed;
            batch.callback_terminal_ownership_checked = true;
            (callbacks, batch.callback_render_completed_ns)
        };
        if callbacks.is_empty() {
            return;
        }
        self.frame_callback_metrics
            .callbacks_completed_at_presentation_fallback = self
            .frame_callback_metrics
            .callbacks_completed_at_presentation_fallback
            .saturating_add(callbacks.len() as u64);
        if let Some(render_completed_ns) = callback_render_completed_ns {
            let fallback_ns = client_pacing_now_ns();
            self.frame_callback_metrics
                .last_callback_render_to_admission_ns =
                Some(fallback_ns.saturating_sub(render_completed_ns));
        }
        self.complete_frame_callbacks(callbacks);
    }

    fn record_callback_admission_metrics(
        &mut self,
        batch_id: CompositorFrameBatchId,
        admission: FrameCallbackAdmission,
        callback_count: usize,
        callback_commit_ns: Option<u64>,
        callback_render_completed_ns: Option<u64>,
        admission_ns: u64,
    ) {
        match admission {
            FrameCallbackAdmission::Immediate => {
                self.frame_callback_metrics
                    .callbacks_completed_after_immediate_admission = self
                    .frame_callback_metrics
                    .callbacks_completed_after_immediate_admission
                    .saturating_add(callback_count as u64);
            }
            FrameCallbackAdmission::Ready => {
                self.frame_callback_metrics
                    .callbacks_completed_after_ready_admission = self
                    .frame_callback_metrics
                    .callbacks_completed_after_ready_admission
                    .saturating_add(callback_count as u64);
            }
            FrameCallbackAdmission::Direct => {}
        }
        self.frame_callback_metrics.last_callback_admission_ns = Some(admission_ns);
        self.frame_callback_metrics
            .last_callback_render_to_admission_ns = callback_render_completed_ns
            .filter(|render_ns| admission_ns >= *render_ns)
            .map(|render_ns| admission_ns.saturating_sub(render_ns));
        self.frame_callback_metrics
            .last_callback_commit_to_admission_ns = callback_commit_ns
            .filter(|commit_ns| admission_ns >= *commit_ns)
            .map(|commit_ns| admission_ns.saturating_sub(commit_ns));
        if let Some(duration_ns) = self
            .frame_callback_metrics
            .last_callback_render_to_admission_ns
        {
            self.frame_callback_metrics.callback_render_to_admission_us = self
                .frame_callback_metrics
                .callback_render_to_admission_us
                .saturating_add(duration_ns / 1_000);
        }
        if let Some(duration_ns) = self
            .frame_callback_metrics
            .last_callback_commit_to_admission_ns
        {
            self.frame_callback_metrics.callback_commit_to_admission_us = self
                .frame_callback_metrics
                .callback_commit_to_admission_us
                .saturating_add(duration_ns / 1_000);
        }
        if client_pacing_enabled() {
            client_pacing_log(
                "frame_callbacks_admitted",
                &[
                    ("frame_batch_id", batch_id.get().to_string()),
                    ("count", callback_count.to_string()),
                    ("admission", format!("{admission:?}")),
                    ("admission_ns", admission_ns.to_string()),
                ],
            );
        }
    }

    pub(crate) fn complete_direct_presented_frame_batch(
        &mut self,
        frame_id: u64,
        batch_id: CompositorFrameBatchId,
        direct_surface_id: u32,
        presentation: FramePresentation,
    ) {
        self.complete_direct_presented_frame_batch_with_lineage(
            frame_id,
            batch_id,
            direct_surface_id,
            None,
            presentation,
        );
    }

    pub(crate) fn complete_direct_presented_frame_batch_with_lineage(
        &mut self,
        frame_id: u64,
        batch_id: CompositorFrameBatchId,
        direct_surface_id: u32,
        direct_lineage: Option<(u64, SurfaceCommitSequence)>,
        presentation: FramePresentation,
    ) {
        self.assert_frame_batch_identity(frame_id, batch_id);
        let (render_completed_ns, callbacks_remaining) = self
            .frame_batches
            .get(&batch_id)
            .map(|batch| (batch.callback_render_completed_ns, batch.callbacks.len()))
            .expect("missing compositor frame batch at direct presentation");
        self.note_frame_callbacks_at_pageflip(batch_id, render_completed_ns, callbacks_remaining);
        self.complete_frame_callbacks_at_presentation_fallback(batch_id);
        let mut batch = self.take_presented_frame_batch(frame_id, batch_id);
        let presentation_samples_bound = batch.presentation_samples_bound;
        if !matches!(presentation.kind, PresentationKind::Tearing) {
            for claim in &batch.fifo_barrier_claims {
                if claim.surface_id == direct_surface_id {
                    self.clear_fifo_barrier_claim(*claim, FifoBarrierClearReason::Presented);
                }
            }
        }
        for claim in &batch.commit_timing_target_claims {
            if claim.surface_id == direct_surface_id {
                self.complete_commit_timing_claim(*claim, presentation);
            } else {
                self.discard_commit_timing_claim(*claim);
            }
        }
        let feedbacks = std::mem::take(&mut batch.presentation_feedbacks);
        self.clear_legacy_batch_reference(batch_id);
        if presentation_samples_bound {
            self.complete_presentation_feedbacks(feedbacks, presentation);
        } else {
            self.complete_direct_presentation_feedbacks(
                feedbacks,
                direct_surface_id,
                direct_lineage,
                presentation,
            );
        }
        let output = batch.lock_output;
        let _ = self.complete_frame_batch_releases(batch_id, batch);
        self.note_session_lock_frame_presented(batch_id, output);
    }

    pub(crate) fn complete_no_visual_change_frame_batch(
        &mut self,
        batch_id: CompositorFrameBatchId,
    ) {
        let _ = self.settle_terminal_callback_ownership(
            batch_id,
            TerminalCallbackDisposition::NoVisualChange,
        );
        let mut batch = self
            .frame_batches
            .remove(&batch_id)
            .expect("missing compositor frame batch for no-visual-change settlement");
        batch.callback_pacing_state = FrameCallbackPacingState::Completed;
        // A no-visual-change result is not a content-latching event.  In
        // particular, a direct same-buffer attempt must not satisfy FIFO
        // merely because the buffer identity did not change; forward
        // progress is handled by the barrier's explicit fallback deadline.
        for claim in &batch.commit_timing_target_claims {
            self.discard_commit_timing_claim(*claim);
        }
        for pending in std::mem::take(&mut batch.presentation_feedbacks) {
            pending.feedback.discarded();
        }
        let surface_damage = batch.surface_damage.take();
        let callbacks = batch
            .callbacks
            .drain(..)
            .filter(|callback| callback.is_alive())
            .collect();
        let callback_time = self.frame_callback_time_ms();
        self.complete_frame_callbacks_at_time(callbacks, callback_time);
        let _ = self.defer_frame_batch_releases(batch_id, batch);
        // A proven no-visual-change terminal advances only the logical
        // surface-damage baseline. It does not advance any physical output
        // presentation authority.
        if let Some(surface_damage) = surface_damage {
            self.commit_surface_damage_no_visual_change(surface_damage);
        }
        self.clear_legacy_batch_reference(batch_id);
    }

    pub(in crate::compositor) const fn frame_callback_metrics(&self) -> FrameCallbackMetrics {
        self.frame_callback_metrics
    }

    pub(in crate::compositor) fn note_frame_callbacks_committed(
        &mut self,
        surface_id: u32,
        count: usize,
    ) -> Option<FrameCallbackTimingEvidence> {
        if count == 0 {
            return None;
        }
        let commit_ns = client_pacing_now_ns();
        let callback_timing = self
            .surface_frame_clock
            .entry(surface_id)
            .or_default()
            .note_commit(surface_id, commit_ns);
        self.frame_callback_metrics.callbacks_requested = self
            .frame_callback_metrics
            .callbacks_requested
            .saturating_add(count as u64);
        self.frame_callback_metrics
            .last_callback_admission_to_next_commit_ns = callback_timing.reaction_ns;
        if let Some(duration_ns) = self
            .frame_callback_metrics
            .last_callback_admission_to_next_commit_ns
        {
            self.frame_callback_metrics
                .callback_admission_to_next_commit_samples = self
                .frame_callback_metrics
                .callback_admission_to_next_commit_samples
                .saturating_add(1);
            self.frame_callback_metrics
                .callback_admission_to_next_commit_us = self
                .frame_callback_metrics
                .callback_admission_to_next_commit_us
                .saturating_add(duration_ns / 1_000);
        }
        self.frame_callback_metrics.last_callback_commit_ns = Some(commit_ns);
        Some(callback_timing)
    }

    pub(in crate::compositor) fn register_frame_callback_timing(
        &mut self,
        callbacks: &[wl_callback::WlCallback],
        timing: Option<FrameCallbackTimingEvidence>,
    ) {
        let Some(timing) = timing else {
            return;
        };
        for callback in callbacks {
            self.pending_frame_callback_timing
                .insert(callback.id(), timing);
        }
    }

    /// Splits off and sends the frame callbacks of a client-led resize's
    /// window as its content is captured for a frame, leaving the rest for
    /// the batch. Such a client draws the next size on its callback; waiting
    /// for the render to finish (as KWin and Mutter do, and Typhon did) made
    /// kitty and Brave sit 1.3-1.7 ms on every configure (measured
    /// 2026-11-15). The captured content no longer depends on the client,
    /// and buffer reuse is governed by release, not by the callback, so this
    /// is sway's `max_render_time` order: callback before the repaint.
    pub(in crate::compositor) fn send_client_led_resize_callbacks_at_capture(
        &mut self,
        callbacks: Vec<wl_callback::WlCallback>,
    ) -> Vec<wl_callback::WlCallback> {
        let Some(root) = self.client_led_resize_root() else {
            return callbacks;
        };
        let (early, kept): (Vec<_>, Vec<_>) = callbacks.into_iter().partition(|callback| {
            self.pending_frame_callback_surfaces
                .get(&callback.id())
                .is_some_and(|surface_id| {
                    self.presentation_owner_root_for_surface(*surface_id) == root
                })
        });
        if !early.is_empty() {
            self.frame_callback_metrics.callbacks_sent_at_resize_capture = self
                .frame_callback_metrics
                .callbacks_sent_at_resize_capture
                .saturating_add(early.len() as u64);
            self.record_surface_callback_admission(&early, client_pacing_now_ns());
            self.complete_frame_callbacks(early);
        }
        kept
    }

    pub(in crate::compositor) fn record_surface_callback_admission(
        &mut self,
        callbacks: &[wl_callback::WlCallback],
        admission_ns: u64,
    ) {
        for callback in callbacks {
            if let Some(surface_id) = self.pending_frame_callback_surfaces.get(&callback.id()) {
                self.surface_frame_clock
                    .entry(*surface_id)
                    .or_default()
                    .note_admission(admission_ns);
            }
        }
    }

    #[cfg(test)]
    fn surface_callback_commit_timing(
        clocks: &mut HashMap<u32, SurfaceFrameClockState>,
        surface_id: u32,
        commit_ns: u64,
    ) -> FrameCallbackTimingEvidence {
        clocks
            .entry(surface_id)
            .or_default()
            .note_commit(surface_id, commit_ns)
    }

    #[cfg(test)]
    fn surface_callback_admission(
        clocks: &mut HashMap<u32, SurfaceFrameClockState>,
        surface_id: u32,
        admission_ns: u64,
    ) {
        clocks
            .entry(surface_id)
            .or_default()
            .note_admission(admission_ns);
    }

    pub(in crate::compositor) fn complete_protocol_only_frame_tick(
        &mut self,
        output_time: FrameCallbackTime,
    ) -> ProtocolOnlyCompletion {
        let callbacks = self
            .take_visible_pending_frame_callbacks()
            .into_iter()
            .filter(|callback| callback.is_alive())
            .collect::<Vec<_>>();
        if !self.pending_dmabuf_buffer_releases.is_empty() {
            self.settle_no_visual_change_work(None, true);
        }
        if callbacks.is_empty() {
            return ProtocolOnlyCompletion::NoCallbacks;
        }
        let callback_count = callbacks.len();
        self.complete_frame_callbacks_at_time(callbacks, output_time.milliseconds());
        ProtocolOnlyCompletion::Completed { callback_count }
    }

    pub(in crate::compositor) fn note_frame_callbacks_at_pageflip(
        &mut self,
        batch_id: CompositorFrameBatchId,
        render_completed_ns: Option<u64>,
        callbacks_remaining: usize,
    ) {
        let Some(render_completed_ns) = render_completed_ns else {
            return;
        };
        let pageflip_ns = client_pacing_now_ns();
        self.frame_callback_metrics.last_callback_pageflip_ns = Some(pageflip_ns);
        self.frame_callback_metrics
            .last_callback_render_to_pageflip_ns =
            Some(pageflip_ns.saturating_sub(render_completed_ns));
        if callbacks_remaining > 0 {
            self.frame_callback_metrics.callbacks_found_at_pageflip = self
                .frame_callback_metrics
                .callbacks_found_at_pageflip
                .saturating_add(callbacks_remaining as u64);
        }
        if client_pacing_enabled() {
            client_pacing_log(
                "frame_callbacks_pageflip_correlation",
                &[
                    ("frame_batch_id", batch_id.get().to_string()),
                    ("callback_pageflip_ns", pageflip_ns.to_string()),
                    (
                        "render_to_pageflip_ns",
                        self.frame_callback_metrics
                            .last_callback_render_to_pageflip_ns
                            .unwrap_or_default()
                            .to_string(),
                    ),
                    ("callbacks_remaining", callbacks_remaining.to_string()),
                ],
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_reaction_is_scoped_to_the_committing_surface() {
        let mut clocks = HashMap::default();
        CompositorState::surface_callback_admission(&mut clocks, 1, 100);

        let surface_b_commit = CompositorState::surface_callback_commit_timing(&mut clocks, 2, 110);
        assert_eq!(surface_b_commit.reaction_ns, None);

        let surface_a_commit = CompositorState::surface_callback_commit_timing(&mut clocks, 1, 150);
        assert_eq!(surface_a_commit.surface_id, 1);
        assert_eq!(surface_a_commit.admission_ns, Some(100));
        assert_eq!(surface_a_commit.reaction_ns, Some(50));
    }

    #[test]
    fn callback_reaction_inverse_order_remains_surface_local() {
        let mut clocks = HashMap::default();
        CompositorState::surface_callback_admission(&mut clocks, 2, 100);

        let surface_a_commit = CompositorState::surface_callback_commit_timing(&mut clocks, 1, 110);
        assert_eq!(surface_a_commit.reaction_ns, None);

        let surface_b_commit = CompositorState::surface_callback_commit_timing(&mut clocks, 2, 150);
        assert_eq!(surface_b_commit.reaction_ns, Some(50));
    }

    #[test]
    fn callback_admission_is_consumed_by_the_next_commit_only() {
        let mut clocks = HashMap::default();
        CompositorState::surface_callback_admission(&mut clocks, 1, 100);

        let first = CompositorState::surface_callback_commit_timing(&mut clocks, 1, 150);
        let second = CompositorState::surface_callback_commit_timing(&mut clocks, 1, 170);

        assert_eq!(first.reaction_ns, Some(50));
        assert_eq!(second.reaction_ns, None);

        CompositorState::surface_callback_admission(&mut clocks, 1, 200);
        let third = CompositorState::surface_callback_commit_timing(&mut clocks, 1, 230);
        assert_eq!(third.reaction_ns, Some(30));
    }

    #[test]
    fn surface_frame_clock_is_removed_even_without_pending_callbacks() {
        let mut state = CompositorState::default();
        state
            .surface_frame_clock
            .entry(1)
            .or_default()
            .note_admission(100);

        state.teardown_surface_resource(1, SurfaceTeardownReason::ExplicitDestroy);

        assert!(!state.surface_frame_clock.contains_key(&1));
    }

    #[test]
    fn client_disconnect_removes_all_surface_frame_clock_entries() {
        let mut state = CompositorState::default();
        for surface_id in [1, 2] {
            state
                .surface_frame_clock
                .entry(surface_id)
                .or_default()
                .note_admission(100);
        }

        for surface_id in [1, 2] {
            state.teardown_surface_resource(surface_id, SurfaceTeardownReason::ClientDisconnected);
        }

        assert!(state.surface_frame_clock.is_empty());
    }
}

#[cfg(test)]
mod occlusion_certificate_tests {
    use super::*;

    #[test]
    fn identical_occlusion_evidence_across_pageflips_hits_cache() {
        let mut state = CompositorState::new(None);
        let output = state.native_output_id().unwrap();
        state.presented_presentation = Some(PresentationFrameSnapshot::empty_for_output(output));
        state.presented_canonical_scene =
            Some(crate::compositor::PresentedCanonicalSceneSnapshot {
                output_id: output,
                render_generation: state.scene_render_generation,
                visibility_epoch: state.frame_visibility_epoch,
                effect_identity_signature: 0,
                surfaces: Default::default(),
                fully_occluded_surface_ids: std::sync::Arc::from([7]),
            });
        state.presented_presentation_frame_id = 1;
        state.sync_frame_occlusion();
        let replans = state.frame_callback_metrics.occlusion_replans;
        state.presented_presentation_frame_id = 2;
        // Also replace the allocation: identical IDs remain identical evidence.
        state
            .presented_canonical_scene
            .as_mut()
            .unwrap()
            .fully_occluded_surface_ids = std::sync::Arc::from([7]);
        state.sync_frame_occlusion();
        assert_eq!(state.frame_callback_metrics.occlusion_replans, replans);
        assert_eq!(state.frame_callback_metrics.occlusion_cache_hits, 1);
        state
            .presented_canonical_scene
            .as_mut()
            .unwrap()
            .fully_occluded_surface_ids = std::sync::Arc::from([8]);
        state.sync_frame_occlusion();
        assert_eq!(state.frame_callback_metrics.occlusion_replans, replans + 1);
    }

    #[test]
    fn stale_occlusion_does_not_survive_pending_work_poll() {
        let mut state = CompositorState::new(None);
        let output = state.native_output_id().unwrap();
        state.presented_presentation = Some(PresentationFrameSnapshot::empty_for_output(output));
        state.sync_frame_occlusion();
        // Simulate a previously admitted covered root and its cached proof.
        state.frame_occluded_roots.insert(7);
        state.invalidate_frame_visibility();
        assert!(!state.frame_occlusion_key_is_current());
        state.ensure_frame_occlusion_fresh_for_pending_work();
        assert!(state.frame_occluded_roots.is_empty());
    }

    #[test]
    fn certificate_is_rejected_after_visibility_invalidation() {
        let mut state = CompositorState::new(None);
        state.presented_canonical_scene =
            Some(crate::compositor::PresentedCanonicalSceneSnapshot {
                output_id: state.native_output_id().unwrap(),
                render_generation: state.scene_render_generation,
                visibility_epoch: state.frame_visibility_epoch,
                effect_identity_signature: 0,
                surfaces: Default::default(),
                fully_occluded_surface_ids: std::sync::Arc::from([7]),
            });
        assert_eq!(state.current_frame_occlusion_certificate(), Some(&[7][..]));
        state.invalidate_frame_visibility();
        assert!(state.current_frame_occlusion_certificate().is_none());
    }
}
