use super::*;
use crate::compositor::decoration::types::DecorationHit;
use crate::compositor::{PointerRestoreDecision, PointerWarpOrigin};

#[derive(Debug, Clone)]
pub(in crate::compositor) enum PointerSceneHit {
    Client {
        target: PointerTarget,
    },
    Decoration {
        window_id: WindowId,
        root_surface_id: u32,
        hit: DecorationHit,
    },
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum PointerFocusUpdate {
    Unchanged,
    Changed,
    Suppressed,
}

#[derive(Debug, Clone)]
pub(in crate::compositor) struct PointerSceneHitCache {
    x: f64,
    y: f64,
    #[allow(dead_code)]
    scene_render_generation: u64,
    pointer_hit_generation: u64,
    hit: PointerSceneHit,
    pointer_hit_certificate: Option<PointerHitCertificate>,
}

#[derive(Debug, Clone, Copy)]
struct PointerHitCertificate {
    pointer_hit_generation: u64,
    surface_id: u32,
    presentation_owner_root_id: u32,
    safe_rect: PointerSafeRect,
    local_mapping: PointerLocalAffineMapping,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum PointerCertificateRejection {
    Unprovable,
}

#[derive(Debug, Clone, Copy)]
struct PointerLocalAffineMapping {
    scale_x: f64,
    scale_y: f64,
    offset_x: f64,
    offset_y: f64,
}

impl PointerLocalAffineMapping {
    fn map(self, x: f64, y: f64) -> (f64, f64) {
        (
            x * self.scale_x + self.offset_x,
            y * self.scale_y + self.offset_y,
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PointerSafeRect {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

#[cfg(test)]
impl PointerSceneHitCache {
    pub(super) fn pointer_hit_certificate_safe_rect(&self) -> Option<(f64, f64, f64, f64)> {
        self.pointer_hit_certificate.map(|certificate| {
            (
                certificate.safe_rect.left,
                certificate.safe_rect.top,
                certificate.safe_rect.right,
                certificate.safe_rect.bottom,
            )
        })
    }

    pub(super) fn pointer_hit_certificate_generation(&self) -> Option<u64> {
        self.pointer_hit_certificate
            .map(|certificate| certificate.pointer_hit_generation)
    }
}

impl PointerSafeRect {
    pub(super) fn new(left: f64, top: f64, right: f64, bottom: f64) -> Option<Self> {
        (left.is_finite()
            && top.is_finite()
            && right.is_finite()
            && bottom.is_finite()
            && right > left
            && bottom > top)
            .then_some(Self {
                left,
                top,
                right,
                bottom,
            })
    }

    fn strictly_contains(self, x: f64, y: f64) -> bool {
        x > self.left && x < self.right && y > self.top && y < self.bottom
    }

    fn half_open_contains(self, x: f64, y: f64) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    fn map_to_output(self, projection: InteractionRootProjection) -> Option<Self> {
        match projection {
            InteractionRootProjection::Inactive => None,
            InteractionRootProjection::Identity { .. } => Some(self),
            InteractionRootProjection::Presented { transform, .. } => {
                let rect = crate::presentation_animation::PresentationRect::new(
                    self.left,
                    self.top,
                    self.right - self.left,
                    self.bottom - self.top,
                )?;
                let mapped = transform.map_rect(rect)?;
                Self::new(
                    mapped.x(),
                    mapped.y(),
                    mapped.x() + mapped.width(),
                    mapped.y() + mapped.height(),
                )
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum InteractionRootProjection {
    Inactive,
    Identity {
        origin: (i32, i32),
    },
    Presented {
        presented_origin: (i32, i32),
        transform: PresentationGeometryTransform,
    },
}

impl InteractionRootProjection {
    fn output_point_to_canonical(self, x: f64, y: f64) -> Option<(f64, f64, (i32, i32))> {
        match self {
            Self::Inactive => Some((x, y, (0, 0))),
            Self::Identity { origin } => Some((x, y, origin)),
            Self::Presented {
                presented_origin,
                transform,
                ..
            } => {
                let canonical = transform.inverse_map_point_unbounded((x, y))?;
                Some((canonical.0, canonical.1, presented_origin))
            }
        }
    }

    fn local_affine_mapping(
        self,
        target: render::SurfaceTargetRect,
        logical_extent: (u32, u32),
    ) -> Option<PointerLocalAffineMapping> {
        if target.width() == 0 || target.height() == 0 {
            return None;
        }
        let (canonical_scale_x, canonical_offset_x, canonical_scale_y, canonical_offset_y) =
            match self {
                Self::Inactive => return None,
                Self::Identity { .. } => (1.0, 0.0, 1.0, 0.0),
                Self::Presented { transform, .. } => {
                    let scale_x = transform.scale_x();
                    let scale_y = transform.scale_y();
                    if !scale_x.is_finite()
                        || !scale_y.is_finite()
                        || scale_x <= 0.0
                        || scale_y <= 0.0
                    {
                        return None;
                    }
                    (
                        1.0 / scale_x,
                        transform.canonical_rect.x() - transform.presented_rect.x() / scale_x,
                        1.0 / scale_y,
                        transform.canonical_rect.y() - transform.presented_rect.y() / scale_y,
                    )
                }
            };
        let target_width = f64::from(target.width());
        let target_height = f64::from(target.height());
        let logical_width = f64::from(logical_extent.0);
        let logical_height = f64::from(logical_extent.1);
        let target_x = f64::from(target.x());
        let target_y = f64::from(target.y());
        let local_mapping = PointerLocalAffineMapping {
            scale_x: canonical_scale_x * logical_width / target_width,
            scale_y: canonical_scale_y * logical_height / target_height,
            offset_x: (canonical_offset_x - target_x) * logical_width / target_width,
            offset_y: (canonical_offset_y - target_y) * logical_height / target_height,
        };
        (local_mapping.scale_x.is_finite()
            && local_mapping.scale_x > 0.0
            && local_mapping.scale_y.is_finite()
            && local_mapping.scale_y > 0.0
            && local_mapping.offset_x.is_finite()
            && local_mapping.offset_y.is_finite())
        .then_some(local_mapping)
    }
}

fn shrink_pointer_safe_rect_away_from_blocker(
    safe_rect: &mut PointerSafeRect,
    blocker: PointerSafeRect,
    x: f64,
    y: f64,
) -> Result<(), PointerCertificateRejection> {
    if blocker.half_open_contains(x, y) {
        return Err(PointerCertificateRejection::Unprovable);
    }
    if x < blocker.left {
        safe_rect.right = safe_rect.right.min(blocker.left);
    } else if x >= blocker.right {
        safe_rect.left = safe_rect.left.max(blocker.right);
    }
    if y < blocker.top {
        safe_rect.bottom = safe_rect.bottom.min(blocker.top);
    } else if y >= blocker.bottom {
        safe_rect.top = safe_rect.top.max(blocker.bottom);
    }
    (safe_rect.right > safe_rect.left
        && safe_rect.bottom > safe_rect.top
        && safe_rect.strictly_contains(x, y))
    .then_some(())
    .ok_or(PointerCertificateRejection::Unprovable)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) struct PointerInputMetrics {
    pub(in crate::compositor) pointer_scene_hit_calls: u64,
    pub(in crate::compositor) pointer_scene_hit_cache_hits: u64,
    pub(in crate::compositor) pointer_scene_hit_cache_misses: u64,
    pub(in crate::compositor) full_scene_hit_scans: u64,
    pub(in crate::compositor) owner_locality_fast_hits: u64,
    pub(in crate::compositor) pointer_hit_certificate_hits: u64,
    pub(in crate::compositor) pointer_hit_certificate_misses: u64,
    pub(in crate::compositor) pointer_hit_certificate_builds: u64,
    pub(in crate::compositor) pointer_hit_certificate_rejections: u64,
    pub(in crate::compositor) pointer_hit_generation_invalidations: u64,
    pub(in crate::compositor) interaction_topology_invalidations: u64,
    pub(in crate::compositor) visual_stack_groups_cache_rebuilds: u64,
    pub(in crate::compositor) pointer_scene_hit_groups_inspected: u64,
    pub(in crate::compositor) pointer_scene_hit_surfaces_inspected: u64,
    pub(in crate::compositor) pointer_scene_hit_origin_cache_clones: u64,
    pub(in crate::compositor) pointer_scene_hit_root_linear_searches: u64,
    pub(in crate::compositor) global_origin_cache_recomputes: u64,
    pub(in crate::compositor) active_scene_index_hits: u64,
    pub(in crate::compositor) grabbed_target_active_scene_hits: u64,
    pub(in crate::compositor) grabbed_target_global_fallbacks: u64,
    pub(in crate::compositor) raw_pointer_motion_samples: u64,
    pub(in crate::compositor) interaction_pointer_resource_iterations: u64,
    pub(in crate::compositor) interaction_pointer_temporary_vectors: u64,
    pub(in crate::compositor) interaction_pointer_local_updates: u64,
    pub(in crate::compositor) interaction_generic_hover_hit_tests_avoided: u64,
    pub(in crate::compositor) pointer_focus_transitions: u64,
    pub(in crate::compositor) pointer_enter_reconciliations: u64,
    pub(in crate::compositor) pointer_enter_same_surface_skips: u64,
    pub(in crate::compositor) pointer_enter_resource_iterations: u64,
    pub(in crate::compositor) pointer_enter_temporary_vectors: u64,
    pub(in crate::compositor) pointer_scene_hit_cpu_nanos: u64,
    pub(in crate::compositor) desktop_focus_pipeline_invocations: u64,
    pub(in crate::compositor) desktop_focus_same_window_noops: u64,
    pub(in crate::compositor) desktop_focus_fast_noops: u64,
    pub(in crate::compositor) keyboard_focus_reconciliations: u64,
    pub(in crate::compositor) pointer_constraint_reconciliations: u64,
}

impl CompositorState {
    pub(in crate::compositor) fn pointer_input_metrics_snapshot(&self) -> PointerInputMetrics {
        self.pointer_hit_metrics
    }
}

#[cfg(test)]
impl PointerSceneHitCache {
    pub(in crate::compositor) fn new_for_test(
        x: f64,
        y: f64,
        scene_render_generation: u64,
        pointer_hit_generation: u64,
        hit: PointerSceneHit,
    ) -> Self {
        Self {
            x,
            y,
            scene_render_generation,
            pointer_hit_generation,
            hit,
            pointer_hit_certificate: None,
        }
    }

    pub(in crate::compositor) fn pointer_hit_generation(&self) -> u64 {
        self.pointer_hit_generation
    }
}

impl CompositorState {
    pub(in crate::compositor) fn root_surface_hit_at(
        &mut self,
        x: f64,
        y: f64,
    ) -> Option<RootSurfaceHit> {
        self.refresh_surface_origin_cache();
        let fullscreen_plan = self.fullscreen_composition_plan();
        let surfaces = self.active_scene_surfaces();
        let assignments = self.active_scene_surface_render_assignments();
        for (index, renderable) in surfaces.iter().enumerate().rev() {
            let Some(assignment) = assignments.get(index) else {
                continue;
            };
            let root_surface_id = self.visual_stack_root_for_surface(renderable.surface_id);
            if !self.fullscreen_plan_allows_interaction_root(&fullscreen_plan, root_surface_id) {
                continue;
            }
            if self.window_id_for_surface(root_surface_id).is_none() {
                continue;
            }
            let Some(window_id) = self.window_id_for_surface(root_surface_id) else {
                continue;
            };
            let Some(root_index) = surfaces
                .iter()
                .position(|surface| surface.surface_id == root_surface_id)
            else {
                continue;
            };
            let Some(root_assignment) = assignments.get(root_index) else {
                continue;
            };
            let Some((hit_x, hit_y, _)) =
                self.presentation_input_point_for_root(root_surface_id, x, y)
            else {
                continue;
            };
            let root_target = root_assignment.target;
            let local_x = hit_x - f64::from(root_target.x());
            let local_y = hit_y - f64::from(root_target.y());
            if window_frame_action_for_local_point(
                local_x,
                local_y,
                root_target.width(),
                root_target.height(),
            )
            .is_some()
            {
                return Some(RootSurfaceHit {
                    window_id,
                    root_surface_id,
                    local_x,
                    local_y,
                    width: root_target.width(),
                    height: root_target.height(),
                });
            }

            if let Some((surface_x, surface_y)) =
                render::surface_local_point_for_assignment(renderable, assignment, hit_x, hit_y)
                && self.surface_accepts_input_at(renderable, surface_x, surface_y)
            {
                return None;
            }
        }

        None
    }

    pub(in crate::compositor) fn root_surface_id_for_surface(&self, surface_id: u32) -> u32 {
        self.surface_topology.root_surface_id(surface_id)
    }

    /// Return the root that owns the physically presented transform for an
    /// input surface. Popup visual groups are intentionally separate from
    /// their parent stack group, but their presentation transform still
    /// belongs to the popup node's toplevel/layer owner.
    pub(in crate::compositor) fn presentation_owner_root_for_surface(
        &self,
        surface_id: u32,
    ) -> u32 {
        let mut current = surface_id;
        for _ in 0..self
            .surface_topology
            .placement_count()
            .saturating_add(self.popup_nodes.len())
            .saturating_add(1)
        {
            if let Some(node) = self.popup_nodes.get(&current) {
                return node.owner_root_id;
            }
            let Some(parent_surface_id) = self
                .surface_topology
                .parent_surface_id(current)
                .filter(|parent_surface_id| *parent_surface_id != current)
            else {
                break;
            };
            current = parent_surface_id;
        }
        self.root_surface_id_for_surface(surface_id)
    }

    fn visual_stack_root_for_surface(&self, surface_id: u32) -> u32 {
        let Some(index) = self.active_scene_surface_index(surface_id) else {
            return self.root_surface_id_for_surface(surface_id);
        };
        self.visual_stack_groups_cache
            .iter()
            .find(|group| group.surface_indices().contains(&index))
            .map_or_else(
                || {
                    render::visual_stack_groups(
                        self.active_scene_surfaces(),
                        self.active_scene_popup_surface_ids(),
                    )
                    .into_iter()
                    .find(|group| group.surface_indices().contains(&index))
                    .map_or_else(
                        || self.root_surface_id_for_surface(surface_id),
                        |group| group.root_surface_id(),
                    )
                },
                |group| group.root_surface_id(),
            )
    }

    pub(in crate::compositor) fn root_window_local_point_at(
        &mut self,
        root_surface_id: u32,
        x: f64,
        y: f64,
    ) -> Option<(f64, f64, u32, u32)> {
        self.refresh_surface_origin_cache();
        let surfaces = self.active_scene_surfaces();
        let origins = self.active_scene_surface_origins();
        let root_index = surfaces
            .iter()
            .position(|surface| surface.surface_id == root_surface_id)?;
        let root_origin = origins.get(root_index).copied()?;
        let (hit_x, hit_y, _) = self.presentation_input_point_for_root(root_surface_id, x, y)?;
        let geometry = self.current_root_window_geometry(root_surface_id)?;
        let window_geometry = self
            .effective_xdg_window_geometry(root_surface_id)
            .map(|geometry| geometry.geometry);
        let local_x = hit_x
            - f64::from(root_origin.0)
            - f64::from(
                window_geometry
                    .map(|geometry| geometry.x)
                    .unwrap_or_default(),
            );
        let local_y = hit_y
            - f64::from(root_origin.1)
            - f64::from(
                window_geometry
                    .map(|geometry| geometry.y)
                    .unwrap_or_default(),
            );
        Some((local_x, local_y, geometry.width, geometry.height))
    }

    pub(in crate::compositor) fn pointer_target_at(
        &mut self,
        x: f64,
        y: f64,
    ) -> Option<PointerTarget> {
        let hit = self.pointer_scene_hit_at(x, y);
        self.pointer_target_from_scene_hit(&hit, x, y)
    }

    pub(in crate::compositor) fn pointer_target_from_scene_hit(
        &self,
        hit: &PointerSceneHit,
        x: f64,
        y: f64,
    ) -> Option<PointerTarget> {
        match hit {
            PointerSceneHit::Client { target } => Some(target.clone()),
            PointerSceneHit::Decoration { .. } | PointerSceneHit::None => {
                if self.active_scene_surfaces().is_empty() {
                    self.focused_surface.clone().map(|surface| PointerTarget {
                        surface,
                        surface_x: x,
                        surface_y: y,
                    })
                } else {
                    None
                }
            }
        }
    }

    /// Export only an existing, current certificate; do not perform an
    /// extra hit scan or hand protocol resources to the input thread.
    pub(in crate::compositor) fn semantic_motion_region(&self) -> Option<crate::compositor::SemanticMotionRegion> {
        use crate::compositor::{SemanticMotionDomain, SemanticMotionRegion};
        if self.session_lock.hides_content() || self.workspace_overview_owns_input()
            || self.window_interaction.is_some() || self.pending_titlebar_move.is_some()
            || self.implicit_pointer_grab.is_some() || !self.held_pointer_buttons.is_empty()
            || self.active_drag.is_some() || self.popup_grab.is_some()
            || self.pointer_constraint_runtime.blocks_independent_motion()
            || self.has_pending_locked_pointer_reveal()
            || self.cursor_magnifier_active || !self.cursor_visibility.visible
            || self.focused_client_cursor.is_some() || self.interaction_cursor_override_active()
            || self.surface_tree_generation.is_some()
        { return None; }
        let cache = self.pointer_scene_hit_cache.as_ref()?;
        let certificate = cache.pointer_hit_certificate?;
        if cache.pointer_hit_generation != self.pointer_hit_generation
            || certificate.pointer_hit_generation != self.pointer_hit_generation
            || !certificate.safe_rect.strictly_contains(self.last_pointer_x, self.last_pointer_y)
            || !matches!(&cache.hit, PointerSceneHit::Client { target } if compositor_surface_id(&target.surface) == certificate.surface_id)
            || self.pointer_surface.as_ref().is_none_or(|surface| compositor_surface_id(surface) != certificate.surface_id)
            || !matches!(self.surface_role(certificate.surface_id), SurfaceRole::XdgToplevel)
            || !self.fullscreen_plan_allows_interaction_root(&self.fullscreen_composition_plan(), certificate.presentation_owner_root_id)
        { return None; }
        // Motion inside a pointer-focused window can still change desktop
        // keyboard focus. Require both focus domains to already agree.
        let window = self.window_id_for_surface(self.root_surface_id_for_surface(certificate.surface_id))?;
        if self.focused_window_id != Some(window)
            || self.focused_surface.as_ref().is_none_or(|surface| {
                self.window_id_for_surface(self.root_surface_id_for_surface(compositor_surface_id(surface))) != Some(window)
            })
        { return None; }
        let rect = certificate.safe_rect;
        SemanticMotionRegion::new(SemanticMotionDomain {
            hit_generation: self.pointer_hit_generation,
            cursor_generation: self.cursor_generation,
            lock_generation: self.session_lock.generation(),
            surface_id: certificate.surface_id,
        }, [rect.left, rect.top, rect.right, rect.bottom])
    }

    pub(in crate::compositor) fn pointer_scene_hit_at(
        &mut self,
        x: f64,
        y: f64,
    ) -> PointerSceneHit {
        let instrumentation_enabled = self.pointer_hit_instrumentation_enabled;
        let fullscreen_plan = self.fullscreen_composition_plan();
        let started_at = instrumentation_enabled.then(Instant::now);
        if instrumentation_enabled {
            self.pointer_hit_metrics.pointer_scene_hit_calls += 1;
        }
        if let Some(cache) = self.pointer_scene_hit_cache.as_ref()
            && cache.pointer_hit_generation == self.pointer_hit_generation
            && cache.x == x
            && cache.y == y
            && match &cache.hit {
                PointerSceneHit::Client { target } => self.fullscreen_plan_allows_interaction_root(
                    &fullscreen_plan,
                    compositor_surface_id(&target.surface),
                ),
                PointerSceneHit::Decoration {
                    root_surface_id, ..
                } => {
                    self.fullscreen_plan_allows_interaction_root(&fullscreen_plan, *root_surface_id)
                }
                PointerSceneHit::None => true,
            }
        {
            if instrumentation_enabled {
                self.pointer_hit_metrics.pointer_scene_hit_cache_hits += 1;
                self.pointer_hit_metrics.pointer_scene_hit_cpu_nanos += started_at
                    .expect("instrumented hit-test has a start time")
                    .elapsed()
                    .as_nanos()
                    .min(u128::from(u64::MAX))
                    as u64;
            }
            return cache.hit.clone();
        }

        let certificate = self
            .pointer_scene_hit_cache
            .as_ref()
            .and_then(|cache| cache.pointer_hit_certificate);
        if let Some(certificate) = certificate {
            let certified_target = self
                .pointer_scene_hit_cache
                .as_ref()
                .filter(|cache| {
                    cache.pointer_hit_generation == self.pointer_hit_generation
                        && certificate.pointer_hit_generation == self.pointer_hit_generation
                        && certificate.safe_rect.strictly_contains(x, y)
                        && self.fullscreen_plan_allows_interaction_root(
                            &fullscreen_plan,
                            certificate.presentation_owner_root_id,
                        )
                })
                .and_then(|cache| match &cache.hit {
                    PointerSceneHit::Client { target }
                        if compositor_surface_id(&target.surface) == certificate.surface_id =>
                    {
                        Some(target.surface.clone())
                    }
                    _ => None,
                });
            if let Some(surface) = certified_target {
                let (surface_x, surface_y) = certificate.local_mapping.map(x, y);
                let hit = PointerSceneHit::Client {
                    target: PointerTarget {
                        surface,
                        surface_x,
                        surface_y,
                    },
                };
                if let Some(cache) = self.pointer_scene_hit_cache.as_mut() {
                    cache.x = x;
                    cache.y = y;
                    cache.scene_render_generation = self.scene_render_generation;
                    cache.hit = hit.clone();
                }
                self.pointer_hit_metrics.pointer_hit_certificate_hits = self
                    .pointer_hit_metrics
                    .pointer_hit_certificate_hits
                    .saturating_add(1);
                if instrumentation_enabled {
                    self.pointer_hit_metrics.pointer_scene_hit_cpu_nanos += started_at
                        .expect("instrumented hit-test has a start time")
                        .elapsed()
                        .as_nanos()
                        .min(u128::from(u64::MAX))
                        as u64;
                }
                return hit;
            }
            self.pointer_hit_metrics.pointer_hit_certificate_misses = self
                .pointer_hit_metrics
                .pointer_hit_certificate_misses
                .saturating_add(1);
        }

        if let Some(hit) = self.pointer_scene_hit_locality_at(x, y, &fullscreen_plan) {
            let pointer_hit_certificate =
                self.try_build_pointer_hit_certificate(&hit, x, y, &fullscreen_plan);
            if instrumentation_enabled {
                self.pointer_hit_metrics.owner_locality_fast_hits = self
                    .pointer_hit_metrics
                    .owner_locality_fast_hits
                    .saturating_add(1);
                self.pointer_hit_metrics.pointer_scene_hit_cpu_nanos += started_at
                    .expect("instrumented hit-test has a start time")
                    .elapsed()
                    .as_nanos()
                    .min(u128::from(u64::MAX))
                    as u64;
            }
            self.pointer_scene_hit_cache = Some(PointerSceneHitCache {
                x,
                y,
                scene_render_generation: self.scene_render_generation,
                pointer_hit_generation: self.pointer_hit_generation,
                hit: hit.clone(),
                pointer_hit_certificate,
            });
            return hit;
        }

        if instrumentation_enabled {
            self.pointer_hit_metrics.pointer_scene_hit_cache_misses += 1;
        }
        self.pointer_hit_metrics.full_scene_hit_scans = self
            .pointer_hit_metrics
            .full_scene_hit_scans
            .saturating_add(1);
        self.refresh_visual_stack_groups_cache();
        let (hit, groups_inspected, surfaces_inspected) =
            self.pointer_scene_hit_uncached(x, y, instrumentation_enabled, &fullscreen_plan);
        let pointer_hit_certificate =
            self.try_build_pointer_hit_certificate(&hit, x, y, &fullscreen_plan);
        if instrumentation_enabled {
            self.pointer_hit_metrics.pointer_scene_hit_groups_inspected += groups_inspected;
            self.pointer_hit_metrics
                .pointer_scene_hit_surfaces_inspected += surfaces_inspected;
            self.pointer_hit_metrics.pointer_scene_hit_cpu_nanos += started_at
                .expect("instrumented hit-test has a start time")
                .elapsed()
                .as_nanos()
                .min(u128::from(u64::MAX))
                as u64;
        }
        self.pointer_scene_hit_cache = Some(PointerSceneHitCache {
            x,
            y,
            scene_render_generation: self.scene_render_generation,
            pointer_hit_generation: self.pointer_hit_generation,
            hit: hit.clone(),
            pointer_hit_certificate,
        });
        hit
    }

    #[cfg(test)]
    pub(super) fn pointer_scene_hit_reference_at(&mut self, x: f64, y: f64) -> PointerSceneHit {
        self.refresh_visual_stack_groups_cache();
        let fullscreen_plan = self.fullscreen_composition_plan();
        self.pointer_scene_hit_uncached(x, y, false, &fullscreen_plan)
            .0
    }

    pub(in crate::compositor) fn presentation_input_point_for_root(
        &self,
        root_surface_id: u32,
        x: f64,
        y: f64,
    ) -> Option<(f64, f64, (i32, i32))> {
        self.interaction_root_projection(root_surface_id)?
            .output_point_to_canonical(x, y)
    }

    fn interaction_root_projection(
        &self,
        root_surface_id: u32,
    ) -> Option<InteractionRootProjection> {
        if self.lifecycle_root_restore_suppressed(root_surface_id) {
            return None;
        }
        let Some(index) = self.active_scene_surface_index(root_surface_id) else {
            return Some(InteractionRootProjection::Inactive);
        };
        let Some(origin) = self.active_scene_surface_origins().get(index).copied() else {
            return Some(InteractionRootProjection::Inactive);
        };
        let presentation_owner = self.presentation_owner_root_for_surface(root_surface_id);
        if self.window_id_for_surface(presentation_owner).is_some()
            && self.presented_presentation_frame_id != 0
            && self.presented_window_geometry(presentation_owner).is_none()
        {
            return None;
        }
        let interaction_takes_over = self
            .window_interaction
            .is_some_and(|interaction| interaction.root_surface_id == presentation_owner);
        if interaction_takes_over {
            return Some(InteractionRootProjection::Identity { origin });
        }

        if self.presented_presentation_frame_id != 0
            && let Some(presented_window) = self.presented_window_geometry(presentation_owner)
            && let Some(canonical_rect) =
                self.current_presentation_rect_for_root(presentation_owner)
        {
            let transform = PresentationGeometryTransform::new(
                canonical_rect,
                presented_window.presented_rect(),
            );
            return Some(InteractionRootProjection::Presented {
                presented_origin: (
                    saturating_i32_from_f64(presented_window.presented_rect().x().floor()),
                    saturating_i32_from_f64(presented_window.presented_rect().y().floor()),
                ),
                transform,
            });
        }

        Some(InteractionRootProjection::Identity { origin })
    }

    fn try_build_pointer_hit_certificate(
        &mut self,
        hit: &PointerSceneHit,
        x: f64,
        y: f64,
        fullscreen_plan: &FullscreenCompositionPlan,
    ) -> Option<PointerHitCertificate> {
        match self.build_pointer_hit_certificate(hit, x, y, fullscreen_plan) {
            Ok(Some(certificate)) => {
                self.pointer_hit_metrics.pointer_hit_certificate_builds = self
                    .pointer_hit_metrics
                    .pointer_hit_certificate_builds
                    .saturating_add(1);
                Some(certificate)
            }
            Ok(None) => None,
            Err(PointerCertificateRejection::Unprovable) => {
                self.pointer_hit_metrics.pointer_hit_certificate_rejections = self
                    .pointer_hit_metrics
                    .pointer_hit_certificate_rejections
                    .saturating_add(1);
                None
            }
        }
    }

    fn build_pointer_hit_certificate(
        &self,
        hit: &PointerSceneHit,
        x: f64,
        y: f64,
        fullscreen_plan: &FullscreenCompositionPlan,
    ) -> Result<Option<PointerHitCertificate>, PointerCertificateRejection> {
        let PointerSceneHit::Client { target } = hit else {
            return Ok(None);
        };
        if !x.is_finite() || !y.is_finite() || self.window_interaction.is_some() {
            return Err(PointerCertificateRejection::Unprovable);
        }

        let surface_id = compositor_surface_id(&target.surface);
        if !matches!(
            self.surface_role(surface_id),
            SurfaceRole::XdgToplevel
                | SurfaceRole::XdgPopup
                | SurfaceRole::LayerSurface
                | SurfaceRole::Subsurface { .. }
                | SurfaceRole::Xwayland
        ) {
            return Err(PointerCertificateRejection::Unprovable);
        }
        let Some(surface_resource) = self.surface_resource_by_id(surface_id) else {
            return Err(PointerCertificateRejection::Unprovable);
        };
        let Some(surface_data) =
            surface_resource.data::<crate::compositor::state_data::SurfaceData>()
        else {
            return Err(PointerCertificateRejection::Unprovable);
        };
        if !matches!(
            surface_data.committed_input_region_snapshot(),
            crate::compositor::state_data::SurfaceInputRegion::Default
        ) {
            return Err(PointerCertificateRejection::Unprovable);
        }

        if self.visual_stack_groups_cache_topology_generation
            != Some(self.interaction_topology_generation)
        {
            return Err(PointerCertificateRejection::Unprovable);
        }
        let surface_index = self
            .active_scene_surface_index(surface_id)
            .ok_or(PointerCertificateRejection::Unprovable)?;
        let renderable = self
            .active_scene_surfaces()
            .get(surface_index)
            .ok_or(PointerCertificateRejection::Unprovable)?;
        let assignment = self
            .active_scene_surface_render_assignments()
            .get(surface_index)
            .ok_or(PointerCertificateRejection::Unprovable)?;
        if renderable.visual_clip.is_some() || assignment.visual_clip.is_some() {
            return Err(PointerCertificateRejection::Unprovable);
        }
        let logical_extent = render::surface_logical_extent(renderable)
            .ok_or(PointerCertificateRejection::Unprovable)?;
        let target_rect = assignment.target;
        if target_rect.width() == 0 || target_rect.height() == 0 {
            return Err(PointerCertificateRejection::Unprovable);
        }

        let groups = &self.visual_stack_groups_cache;
        let winner_group_index = groups
            .iter()
            .position(|group| group.surface_indices().contains(&surface_index))
            .ok_or(PointerCertificateRejection::Unprovable)?;
        let winner_group = &groups[winner_group_index];
        let root_surface_id = winner_group.root_surface_id();
        let presentation_owner_root_id = self.presentation_owner_root_for_surface(root_surface_id);
        if !self
            .fullscreen_plan_allows_interaction_root(fullscreen_plan, presentation_owner_root_id)
        {
            return Err(PointerCertificateRejection::Unprovable);
        }
        let projection = self
            .interaction_root_projection(root_surface_id)
            .ok_or(PointerCertificateRejection::Unprovable)?;
        if matches!(projection, InteractionRootProjection::Inactive) {
            return Err(PointerCertificateRejection::Unprovable);
        }
        let canonical_target = PointerSafeRect::new(
            f64::from(target_rect.x()),
            f64::from(target_rect.y()),
            f64::from(target_rect.x()) + f64::from(target_rect.width()),
            f64::from(target_rect.y()) + f64::from(target_rect.height()),
        )
        .ok_or(PointerCertificateRejection::Unprovable)?;
        let mut safe_rect = canonical_target
            .map_to_output(projection)
            .ok_or(PointerCertificateRejection::Unprovable)?;
        let local_mapping = projection
            .local_affine_mapping(target_rect, logical_extent)
            .ok_or(PointerCertificateRejection::Unprovable)?;
        if !safe_rect.strictly_contains(x, y) {
            return Err(PointerCertificateRejection::Unprovable);
        }

        for (group_index, group) in groups.iter().enumerate().rev() {
            if group_index < winner_group_index {
                break;
            }
            let group_root_id = group.root_surface_id();
            let root_index = group.root_surface_index();
            let Some(root_surface) = self.active_scene_surfaces().get(root_index) else {
                continue;
            };
            if root_surface.surface_id != group_root_id
                || !self.fullscreen_plan_allows_interaction_root(fullscreen_plan, group_root_id)
                || self.lifecycle_root_restore_suppressed(group_root_id)
            {
                continue;
            }
            let candidate_projection = self
                .interaction_root_projection(group_root_id)
                .ok_or(PointerCertificateRejection::Unprovable)?;
            if matches!(candidate_projection, InteractionRootProjection::Inactive) {
                return Err(PointerCertificateRejection::Unprovable);
            }
            let root_origin = self
                .active_scene_surface_origins()
                .get(root_index)
                .copied()
                .ok_or(PointerCertificateRejection::Unprovable)?;

            if !group.is_popup() {
                let decoration_envelope = self
                    .decoration_resize_input_envelope_for_root(group_root_id, root_origin)?
                    .map(|envelope| {
                        envelope
                            .map_to_output(candidate_projection)
                            .ok_or(PointerCertificateRejection::Unprovable)
                    })
                    .transpose()?;
                if let Some(blocker) = decoration_envelope {
                    shrink_pointer_safe_rect_away_from_blocker(&mut safe_rect, blocker, x, y)?;
                }
            }

            for &candidate_index in group.surface_indices().iter().rev() {
                if group_index == winner_group_index && candidate_index == surface_index {
                    break;
                }
                let candidate = self
                    .active_scene_surfaces()
                    .get(candidate_index)
                    .ok_or(PointerCertificateRejection::Unprovable)?;
                if candidate.surface_id == surface_id {
                    return Err(PointerCertificateRejection::Unprovable);
                }
                if matches!(
                    self.surface_role(candidate.surface_id),
                    SurfaceRole::DragIcon | SurfaceRole::InputPopup
                ) {
                    continue;
                }
                if self.surface_resource_by_id(candidate.surface_id).is_none() {
                    continue;
                }
                let candidate_assignment = self
                    .active_scene_surface_render_assignments()
                    .get(candidate_index)
                    .ok_or(PointerCertificateRejection::Unprovable)?;
                let candidate_target = candidate_assignment.target;
                let blocker = PointerSafeRect::new(
                    f64::from(candidate_target.x()),
                    f64::from(candidate_target.y()),
                    f64::from(candidate_target.x()) + f64::from(candidate_target.width()),
                    f64::from(candidate_target.y()) + f64::from(candidate_target.height()),
                )
                .ok_or(PointerCertificateRejection::Unprovable)?
                .map_to_output(candidate_projection)
                .ok_or(PointerCertificateRejection::Unprovable)?;
                shrink_pointer_safe_rect_away_from_blocker(&mut safe_rect, blocker, x, y)?;
            }
        }

        if !safe_rect.strictly_contains(x, y) {
            return Err(PointerCertificateRejection::Unprovable);
        }
        Ok(Some(PointerHitCertificate {
            pointer_hit_generation: self.pointer_hit_generation,
            surface_id,
            presentation_owner_root_id,
            safe_rect,
            local_mapping,
        }))
    }

    fn pointer_scene_hit_uncached(
        &self,
        x: f64,
        y: f64,
        collect_metrics: bool,
        fullscreen_plan: &FullscreenCompositionPlan,
    ) -> (PointerSceneHit, u64, u64) {
        let surfaces = self.active_scene_surfaces();
        let origins = self.active_scene_surface_origins();
        let assignments = self.active_scene_surface_render_assignments();
        let mut groups_inspected = 0;
        let mut surfaces_inspected = 0;
        for group in self.visual_stack_groups_cache.iter().rev() {
            if collect_metrics {
                groups_inspected += 1;
            }
            let root_index = group.root_surface_index();
            let Some(root_surface) = surfaces.get(root_index) else {
                continue;
            };
            if root_surface.surface_id != group.root_surface_id() {
                continue;
            }
            let interaction_allowed = self
                .fullscreen_plan_allows_interaction_root(fullscreen_plan, group.root_surface_id());
            if !interaction_allowed {
                continue;
            }
            if self.lifecycle_root_restore_suppressed(group.root_surface_id()) {
                continue;
            }
            let Some(root_origin) = origins.get(root_index).copied() else {
                continue;
            };
            let Some((hit_x, hit_y, _presented_origin)) =
                self.presentation_input_point_for_root(group.root_surface_id(), x, y)
            else {
                continue;
            };
            if !group.is_popup()
                && let Some(hit) = self.decoration_hit_for_root_at(
                    group.root_surface_id(),
                    root_origin,
                    hit_x,
                    hit_y,
                )
                && (!self.root_surface_accepts_input_at(root_index, hit_x, hit_y)
                    || (matches!(hit, DecorationHit::Resize(_))
                        && self
                            .window_id_for_surface(group.root_surface_id())
                            .and_then(|window_id| self.window(window_id))
                            .and_then(|window| window.management)
                            .is_some_and(|management| {
                                management.layout() == crate::wm::LayoutMembership::Tiled
                                    && management.chrome_policy()
                                        == crate::wm::WindowChromePolicy::Minimal
                            })))
            {
                let Some(window_id) = self.window_id_for_surface(group.root_surface_id()) else {
                    continue;
                };
                return (
                    PointerSceneHit::Decoration {
                        window_id,
                        root_surface_id: group.root_surface_id(),
                        hit,
                    },
                    groups_inspected,
                    surfaces_inspected,
                );
            }
            for &index in group.surface_indices().iter().rev() {
                if collect_metrics {
                    surfaces_inspected += 1;
                }
                let Some(renderable) = surfaces.get(index) else {
                    continue;
                };
                let Some(assignment) = assignments.get(index) else {
                    continue;
                };
                let Some((surface_x, surface_y)) = render::surface_local_point_for_assignment(
                    renderable, assignment, hit_x, hit_y,
                ) else {
                    continue;
                };
                let accepts_input = self.surface_accepts_input_at(renderable, surface_x, surface_y);
                if !accepts_input {
                    continue;
                }
                let Some(surface) = self.surface_resource_by_id(renderable.surface_id) else {
                    continue;
                };

                return (
                    PointerSceneHit::Client {
                        target: PointerTarget {
                            surface,
                            surface_x,
                            surface_y,
                        },
                    },
                    groups_inspected,
                    surfaces_inspected,
                );
            }
        }
        (PointerSceneHit::None, groups_inspected, surfaces_inspected)
    }

    fn pointer_scene_hit_locality_at(
        &mut self,
        x: f64,
        y: f64,
        fullscreen_plan: &FullscreenCompositionPlan,
    ) -> Option<PointerSceneHit> {
        let cache = self.pointer_scene_hit_cache.as_ref()?;
        if cache.pointer_hit_generation != self.pointer_hit_generation {
            return None;
        }
        match &cache.hit {
            PointerSceneHit::Client { target } => {
                let surface_id = compositor_surface_id(&target.surface);
                let root_surface_id = self.visual_stack_root_for_surface(surface_id);
                if !self.fullscreen_plan_allows_interaction_root(fullscreen_plan, root_surface_id) {
                    return None;
                }
                if self.lifecycle_root_restore_suppressed(root_surface_id) {
                    return None;
                }
                if !self.pointer_scene_owner_is_frontmost(
                    root_surface_id,
                    Some(surface_id),
                    None,
                    x,
                    y,
                    fullscreen_plan,
                ) {
                    return None;
                }
                let index = self.active_scene_surface_index(surface_id)?;
                self.pointer_hit_metrics.active_scene_index_hits = self
                    .pointer_hit_metrics
                    .active_scene_index_hits
                    .saturating_add(1);
                let renderable = self.active_scene_surfaces().get(index)?;
                let assignment = self.active_scene_surface_render_assignments().get(index)?;
                let (hit_x, hit_y, _) =
                    self.presentation_input_point_for_root(root_surface_id, x, y)?;
                let (surface_x, surface_y) = render::surface_local_point_for_assignment(
                    renderable, assignment, hit_x, hit_y,
                )?;
                if !self.surface_accepts_input_at(renderable, surface_x, surface_y) {
                    return None;
                }
                let surface = self.surface_resource_by_id(surface_id)?;
                Some(PointerSceneHit::Client {
                    target: PointerTarget {
                        surface,
                        surface_x,
                        surface_y,
                    },
                })
            }
            PointerSceneHit::Decoration {
                window_id,
                root_surface_id,
                hit,
            } => {
                if !self.fullscreen_plan_allows_interaction_root(fullscreen_plan, *root_surface_id)
                {
                    return None;
                }
                if self.lifecycle_root_restore_suppressed(*root_surface_id) {
                    return None;
                }
                if !self.pointer_scene_owner_is_frontmost(
                    *root_surface_id,
                    None,
                    Some(*hit),
                    x,
                    y,
                    fullscreen_plan,
                ) {
                    return None;
                }
                let index = self.active_scene_surface_index(*root_surface_id)?;
                self.pointer_hit_metrics.active_scene_index_hits = self
                    .pointer_hit_metrics
                    .active_scene_index_hits
                    .saturating_add(1);
                let origin = self.active_scene_surface_origins().get(index).copied()?;
                let (hit_x, hit_y, _) =
                    self.presentation_input_point_for_root(*root_surface_id, x, y)?;
                (self.decoration_hit_for_root_at(*root_surface_id, origin, hit_x, hit_y)
                    == Some(*hit))
                .then_some(PointerSceneHit::Decoration {
                    window_id: *window_id,
                    root_surface_id: *root_surface_id,
                    hit: *hit,
                })
            }
            PointerSceneHit::None => None,
        }
    }

    fn pointer_scene_owner_is_frontmost(
        &self,
        owner_root_surface_id: u32,
        owner_surface_id: Option<u32>,
        owner_decoration: Option<DecorationHit>,
        x: f64,
        y: f64,
        fullscreen_plan: &FullscreenCompositionPlan,
    ) -> bool {
        for group in self.visual_stack_groups_cache.iter().rev() {
            if !self
                .fullscreen_plan_allows_interaction_root(fullscreen_plan, group.root_surface_id())
            {
                continue;
            }
            let Some(root_index) = self.active_scene_surface_index(group.root_surface_id()) else {
                continue;
            };
            let Some(root_origin) = self.active_scene_surface_origins().get(root_index).copied()
            else {
                continue;
            };
            let Some((hit_x, hit_y, _)) =
                self.presentation_input_point_for_root(group.root_surface_id(), x, y)
            else {
                continue;
            };
            let decoration_hit = (!group.is_popup())
                .then(|| {
                    self.decoration_hit_for_root_at(
                        group.root_surface_id(),
                        root_origin,
                        hit_x,
                        hit_y,
                    )
                })
                .flatten()
                .filter(|hit| {
                    !self.root_surface_accepts_input_at(root_index, hit_x, hit_y)
                        || (matches!(hit, DecorationHit::Resize(_))
                            && self
                                .window_id_for_surface(group.root_surface_id())
                                .and_then(|window_id| self.window(window_id))
                                .and_then(|window| window.management)
                                .is_some_and(|management| {
                                    management.layout() == crate::wm::LayoutMembership::Tiled
                                        && management.chrome_policy()
                                            == crate::wm::WindowChromePolicy::Minimal
                                }))
                });
            let hit = decoration_hit
                .map(|hit| (group.root_surface_id(), Some(hit)))
                .or_else(|| {
                    group
                        .surface_indices()
                        .iter()
                        .rev()
                        .filter_map(|index| {
                            let renderable = self.active_scene_surfaces().get(*index)?;
                            let assignment =
                                self.active_scene_surface_render_assignments().get(*index)?;
                            let (surface_x, surface_y) =
                                render::surface_local_point_for_assignment(
                                    renderable, assignment, hit_x, hit_y,
                                )?;
                            self.surface_accepts_input_at(renderable, surface_x, surface_y)
                                .then_some((renderable.surface_id, None))
                        })
                        .find(|(surface_id, _)| self.surface_resource_by_id(*surface_id).is_some())
                });
            let Some((surface_id, decoration)) = hit else {
                continue;
            };
            if group.root_surface_id() != owner_root_surface_id {
                return false;
            }
            return match (owner_surface_id, owner_decoration, decoration) {
                (Some(owner_surface_id), None, None) => surface_id == owner_surface_id,
                (None, Some(owner_decoration), Some(decoration)) => {
                    surface_id == owner_root_surface_id && decoration == owner_decoration
                }
                _ => false,
            };
        }
        false
    }

    fn root_surface_accepts_input_at(&self, root_index: usize, x: f64, y: f64) -> bool {
        let Some(root_surface) = self.active_scene_surfaces().get(root_index) else {
            return false;
        };
        let Some(assignment) = self
            .active_scene_surface_render_assignments()
            .get(root_index)
        else {
            return false;
        };
        let Some((surface_x, surface_y)) =
            render::surface_local_point_for_assignment(root_surface, assignment, x, y)
        else {
            return false;
        };
        self.surface_accepts_input_at(root_surface, surface_x, surface_y)
    }

    fn refresh_visual_stack_groups_cache(&mut self) {
        if self.visual_stack_groups_cache_topology_generation
            == Some(self.interaction_topology_generation)
        {
            return;
        }
        self.visual_stack_groups_cache = render::visual_stack_groups(
            self.active_scene_surfaces(),
            self.active_scene_popup_surface_ids(),
        );
        self.visual_stack_groups_cache_topology_generation =
            Some(self.interaction_topology_generation);
        self.pointer_hit_metrics.visual_stack_groups_cache_rebuilds = self
            .pointer_hit_metrics
            .visual_stack_groups_cache_rebuilds
            .saturating_add(1);
    }

    fn pointer_target_at_visual_root_window(
        &mut self,
        root_surface_id: u32,
        x: f64,
        y: f64,
    ) -> Option<PointerTarget> {
        let fullscreen_plan = self.fullscreen_composition_plan();
        if !self.fullscreen_plan_allows_interaction_root(&fullscreen_plan, root_surface_id) {
            return None;
        }
        self.refresh_surface_origin_cache();
        let surfaces = self.active_scene_surfaces();
        let root_index = surfaces
            .iter()
            .position(|surface| surface.surface_id == root_surface_id)?;
        let root_surface = surfaces.get(root_index)?;
        let assignment = self
            .active_scene_surface_render_assignments()
            .get(root_index)?;
        let (hit_x, hit_y, _presented_origin) =
            self.presentation_input_point_for_root(root_surface_id, x, y)?;
        let (surface_x, surface_y) =
            render::surface_local_point_for_assignment(root_surface, assignment, hit_x, hit_y)?;
        let surface = self.surface_resource_by_id(root_surface_id)?;
        Some(PointerTarget {
            surface,
            surface_x,
            surface_y,
        })
    }

    pub(in crate::compositor) fn fullscreen_plan_allows_interaction_root(
        &self,
        fullscreen_plan: &FullscreenCompositionPlan,
        root_surface_id: u32,
    ) -> bool {
        let owner_root = self.presentation_owner_root_for_surface(root_surface_id);
        fullscreen_plan.allows_interaction_root(owner_root)
            && !self.special_workspace_blocks_interaction_owner(owner_root)
    }

    /// While a special workspace is shown, the regular workspace behind its
    /// dim takes no pointer input; shell layers stay interactive.
    fn special_workspace_blocks_interaction_owner(&self, owner_root: u32) -> bool {
        self.workspace_manager.visible_special_workspace().is_some()
            && self
                .regular_workspace_for_presentation_owner(owner_root)
                .is_some()
    }

    pub(in crate::compositor) fn pointer_target_for_surface_at_output(
        &mut self,
        surface: &wl_surface::WlSurface,
        x: f64,
        y: f64,
    ) -> Option<PointerTarget> {
        let surface_id = compositor_surface_id(surface);
        self.refresh_surface_origin_cache();
        let surfaces = self.active_scene_surfaces();
        let index = surfaces
            .iter()
            .position(|renderable| renderable.surface_id == surface_id)?;
        let renderable = &surfaces[index];
        let assignment = self.active_scene_surface_render_assignments().get(index)?;
        let root_surface_id = self.visual_stack_root_for_surface(surface_id);
        let (hit_x, hit_y, _) = self.presentation_input_point_for_root(root_surface_id, x, y)?;
        let (surface_x, surface_y) =
            render::surface_local_point_for_assignment(renderable, assignment, hit_x, hit_y)?;
        Some(PointerTarget {
            surface: surface.clone(),
            surface_x,
            surface_y,
        })
    }

    pub(in crate::compositor) fn surface_accepts_input_at(
        &self,
        surface: &RenderableSurface,
        surface_x: f64,
        surface_y: f64,
    ) -> bool {
        if matches!(
            self.surface_role(surface.surface_id),
            SurfaceRole::DragIcon | SurfaceRole::InputPopup
        ) {
            return false;
        }
        // The window following a drag is never its own drop target.
        if let Some(dragged_root) = self.toplevel_drag_window_root()
            && self.root_surface_id_for_surface(surface.surface_id) == dragged_root
        {
            return false;
        }

        self.surface_resource_by_id(surface.surface_id)
            .and_then(|resource| {
                resource.data::<SurfaceData>().map(|data| {
                    render::surface_logical_extent(surface).is_some_and(|(width, height)| {
                        data.input_region_contains(surface_x, surface_y, width, height)
                    })
                })
            })
            .unwrap_or(true)
    }

    pub(in crate::compositor) fn refresh_pointer_focus_at_last_position(&mut self) {
        self.refresh_pointer_focus_at_last_position_for_visual_root(None);
    }

    pub(in crate::compositor) fn refresh_pointer_focus_at_last_position_for_visual_root(
        &mut self,
        visual_root_surface_id: Option<u32>,
    ) {
        if self.workspace_overview_owns_input() || self.wayland_pointer_dnd_routing_active() {
            return;
        }
        if self.workspace_scene_transition_active {
            return;
        }
        if self.defer_pointer_focus_refresh() {
            return;
        }
        if self.active_locked_pointer_binding().is_some() {
            if let Some(active) = self.active_locked_pointer_binding() {
                self.pin_locked_pointer_focus(&active);
            }
            return;
        }
        // While a button is held the pressed surface owns the pointer, even
        // outside its bounds: a commit or scene change mid-drag must not send
        // it a leave, or the client drops the rest of the drag and its release.
        // The grab's end refreshes focus once the last button is up. A popup
        // grab opened by the press still takes the pointer, as before.
        if self.topmost_popup_grab_surface_id().is_none()
            && self
                .implicit_pointer_grab_surface("surface-destroyed")
                .is_some()
        {
            return;
        }

        let scene_hit = self.pointer_scene_hit_at(self.last_pointer_x, self.last_pointer_y);
        if !self.pointer_scene_hit_allowed_by_popup_grab(&scene_hit) {
            self.clear_pointer_focus();
            pointer_debug_log("post-unlock focus target=blocked");
            return;
        }
        if self.pointer_held_by_mode_transition(&scene_hit) {
            return;
        }
        let target = match scene_hit {
            PointerSceneHit::Client { target } => Some(target),
            PointerSceneHit::Decoration { .. } => {
                self.focus_desktop_window_for_scene_refresh(&scene_hit);
                self.clear_pointer_focus();
                pointer_debug_log("post-unlock focus target=decoration");
                return;
            }
            PointerSceneHit::None => visual_root_surface_id.and_then(|root_surface_id| {
                self.pointer_target_at_visual_root_window(
                    root_surface_id,
                    self.last_pointer_x,
                    self.last_pointer_y,
                )
            }),
        };
        let Some(target) = target else {
            self.clear_pointer_focus();
            pointer_debug_log("post-unlock focus target=none");
            return;
        };

        self.focus_desktop_window_for_scene_refresh(&PointerSceneHit::Client {
            target: target.clone(),
        });

        pointer_debug_log(format!(
            "post-unlock focus target={} x={} y={}",
            compositor_surface_id(&target.surface),
            target.surface_x,
            target.surface_y
        ));
        self.ensure_pointer_focus(&target.surface);
        self.send_pointer_enter_if_needed(&target);
    }

    /// A stationary pointer stays on a window animating into or out of
    /// maximize/fullscreen. Mid-animation its input region still has the
    /// old size while the box projects onto the new one, so a scene-driven
    /// refresh would send it a spurious leave and enter. The end of the
    /// animation refreshes once.
    pub(in crate::compositor) fn pointer_held_by_mode_transition(
        &self,
        scene_hit: &PointerSceneHit,
    ) -> bool {
        let Some(current) = self
            .pointer_surface
            .as_ref()
            .filter(|surface| surface.is_alive())
        else {
            return false;
        };
        let current_root = self.root_surface_id_for_surface(compositor_surface_id(current));
        if !self.mode_transition_raise_active(current_root) {
            return false;
        }
        let hit_root = match scene_hit {
            PointerSceneHit::Client { target } => {
                Some(self.root_surface_id_for_surface(compositor_surface_id(&target.surface)))
            }
            PointerSceneHit::Decoration {
                root_surface_id, ..
            } => Some(*root_surface_id),
            PointerSceneHit::None => None,
        };
        hit_root != Some(current_root)
    }

    pub(in crate::compositor) fn commit_pointer_crossing_at_last_position(&mut self) {
        if let Some(active) = self.active_locked_pointer_binding() {
            self.pin_locked_pointer_focus(&active);
            return;
        }
        if let Some(active) = self.active_confined_pointer_binding() {
            self.pin_confined_pointer_focus(&active);
            return;
        }
        if let Some(grabbed_surface) = self.implicit_pointer_grab_surface("surface-destroyed") {
            self.agent_yield_to_user(&grabbed_surface);
            self.pointer_surface = Some(grabbed_surface);
            return;
        }

        let scene_hit = self.pointer_scene_hit_at(self.last_pointer_x, self.last_pointer_y);
        if !self.pointer_scene_hit_allowed_by_popup_grab(&scene_hit) {
            self.clear_pointer_focus();
            return;
        }
        if self.pointer_held_by_mode_transition(&scene_hit) {
            return;
        }
        if matches!(scene_hit, PointerSceneHit::Decoration { .. }) {
            self.focus_desktop_window_for_scene_refresh(&scene_hit);
        }
        let target = match scene_hit {
            PointerSceneHit::Client { target } if target.surface.is_alive() => Some(target),
            PointerSceneHit::Client { .. }
            | PointerSceneHit::Decoration { .. }
            | PointerSceneHit::None => None,
        };
        if let Some(target) = target.as_ref() {
            self.focus_desktop_window_for_scene_refresh(&PointerSceneHit::Client {
                target: target.clone(),
            });
        }
        let target_surface = target.as_ref().map(|target| target.surface.clone());
        let same_target = self
            .pointer_surface
            .as_ref()
            .zip(target_surface.as_ref())
            .is_some_and(|(previous, target)| same_surface_resource(previous, target));
        if same_target {
            if let Some(target) = target.as_ref() {
                let mut frame_pointers = Vec::new();
                self.queue_pointer_enter_events(target, &mut frame_pointers);
                for pointer in frame_pointers {
                    send_pointer_frame_if_supported(&pointer);
                }
            }
            return;
        }

        let previous = self.clear_pointer_focus_state(target_surface.as_ref());
        self.pointer_surface = target_surface;
        let mut frame_pointers = Vec::new();
        for (pointer, surface) in previous {
            if !surface.is_alive() {
                continue;
            }
            let serial = self.next_configure_serial();
            let _ = pointer.send_event(wl_pointer::Event::Leave { serial, surface });
            push_pointer_frame_once(&mut frame_pointers, pointer);
        }
        if let Some(target) = target.as_ref() {
            self.queue_pointer_enter_events(target, &mut frame_pointers);
        }
        for pointer in frame_pointers {
            send_pointer_frame_if_supported(&pointer);
        }
    }

    pub(in crate::compositor) fn refresh_pointer_focus_after_implicit_grab(
        &mut self,
        old_surface_id: Option<u32>,
    ) {
        if self.wayland_pointer_dnd_routing_active() {
            return;
        }
        let terminal_visual_root_surface_id = if self.window_interaction_terminal_refresh_pending {
            self.window_interaction_terminal_refresh_pending = false;
            self.window_interaction_release_metrics
                .window_interaction_post_terminal_pointer_refreshes = self
                .window_interaction_release_metrics
                .window_interaction_post_terminal_pointer_refreshes
                .saturating_add(1);
            self.window_interaction_terminal_refresh_root_surface_id
                .take()
        } else {
            None
        };
        if self.active_locked_pointer_binding().is_some() {
            self.refresh_pointer_focus_at_last_position_for_visual_root(
                terminal_visual_root_surface_id,
            );
            return;
        }

        let scene_hit = self.pointer_scene_hit_at(self.last_pointer_x, self.last_pointer_y);
        if !self.pointer_scene_hit_allowed_by_popup_grab(&scene_hit) {
            self.clear_pointer_focus();
            return;
        }
        if self.pointer_held_by_mode_transition(&scene_hit) {
            return;
        }
        if matches!(scene_hit, PointerSceneHit::Decoration { .. }) {
            self.focus_desktop_window_at_pointer_scene_hit(&scene_hit);
            self.clear_pointer_focus();
            return;
        }
        let target = match scene_hit {
            PointerSceneHit::Client { target } => Some(target),
            PointerSceneHit::None => terminal_visual_root_surface_id.and_then(|root_surface_id| {
                self.pointer_target_at_visual_root_window(
                    root_surface_id,
                    self.last_pointer_x,
                    self.last_pointer_y,
                )
            }),
            PointerSceneHit::Decoration { .. } => None,
        };
        let new_surface_id = target
            .as_ref()
            .map(|target| compositor_surface_id(&target.surface));
        pointer_debug_log(format!(
            "post-grab focus surface={} -> {}",
            old_surface_id
                .map(|surface_id| surface_id.to_string())
                .unwrap_or_else(|| "none".to_string()),
            new_surface_id
                .map(|surface_id| surface_id.to_string())
                .unwrap_or_else(|| "none".to_string())
        ));
        let Some(target) = target else {
            self.clear_pointer_focus();
            return;
        };
        if !self.pointer_target_allowed_by_popup_grab(&target) {
            self.clear_pointer_focus();
            return;
        }
        self.focus_desktop_window_at_pointer_target(&target);
        self.ensure_pointer_focus(&target.surface);
        self.send_pointer_enter_if_needed(&target);
    }

    pub(in crate::compositor) fn locked_pointer_release_restore_decision(
        &mut self,
        backend_id: PointerConstraintBackendId,
        surface: &wl_surface::WlSurface,
        cursor_position_hint: Option<(f64, f64)>,
    ) -> Option<OutputPosition> {
        let Some((surface_x, surface_y)) = cursor_position_hint else {
            pointer_debug_log(format!(
                "pointer.unlock restore_decision={} id={} generation={} restore_output=unchanged",
                PointerRestoreDecision::PreserveCurrentLogicalPosition.as_str(),
                backend_id.constraint_id,
                backend_id.generation
            ));
            return None;
        };
        if !surface_x.is_finite() || !surface_y.is_finite() {
            pointer_debug_log(format!(
                "pointer.unlock restore_decision={} id={} generation={} reason=non_finite hint=({},{}) restore_output=unchanged",
                PointerRestoreDecision::PreserveCurrentLogicalPosition.as_str(),
                backend_id.constraint_id,
                backend_id.generation,
                surface_x,
                surface_y
            ));
            return None;
        }
        let Some((output_x, output_y)) =
            self.output_position_for_valid_cursor_hint(surface, surface_x, surface_y)
        else {
            pointer_debug_log(format!(
                "pointer.unlock restore_decision={} id={} generation={} reason=unresolved hint=({},{}) restore_output=unchanged",
                PointerRestoreDecision::PreserveCurrentLogicalPosition.as_str(),
                backend_id.constraint_id,
                backend_id.generation,
                surface_x,
                surface_y
            ));
            return None;
        };
        self.last_pointer_x = output_x;
        self.last_pointer_y = output_y;
        pointer_debug_log(format!(
            "pointer.unlock restore_decision={} origin={} id={} generation={} hint=({surface_x},{surface_y}) restore_output=({output_x},{output_y})",
            PointerRestoreDecision::ApplyCommittedCursorPositionHint.as_str(),
            PointerWarpOrigin::LockedPointerCursorHint.as_str(),
            backend_id.constraint_id,
            backend_id.generation,
        ));
        Some(OutputPosition {
            x: output_x,
            y: output_y,
        })
    }

    pub(in crate::compositor) fn output_position_for_valid_cursor_hint(
        &mut self,
        surface: &wl_surface::WlSurface,
        surface_x: f64,
        surface_y: f64,
    ) -> Option<(f64, f64)> {
        let surface_id = compositor_surface_id(surface);
        self.refresh_surface_origin_cache();
        let index = self
            .renderable_surfaces
            .iter()
            .position(|renderable| renderable.surface_id == surface_id)?;
        let renderable = &self.renderable_surfaces[index];
        if surface_x < 0.0
            || surface_y < 0.0
            || surface_x >= f64::from(renderable.width)
            || surface_y >= f64::from(renderable.height)
        {
            pointer_debug_log(format!(
                "pointer.unlock restore_source=committed_hint ignored reason=out_of_bounds hint=({},{}) size={}x{}",
                surface_x, surface_y, renderable.width, renderable.height
            ));
            return None;
        }
        let origin = self.surface_origin_cache.get(index).copied()?;
        Some((
            f64::from(origin.0) + surface_x,
            f64::from(origin.1) + surface_y,
        ))
    }

    pub(in crate::compositor) fn surface_resource_by_id(
        &self,
        surface_id: u32,
    ) -> Option<wl_surface::WlSurface> {
        self.surface_resources.get(&surface_id).cloned()
    }

    pub(in crate::compositor) fn ensure_pointer_focus(
        &mut self,
        surface: &wl_surface::WlSurface,
    ) -> PointerFocusUpdate {
        if let Some(active) = self.active_locked_pointer_binding()
            && !same_surface_resource(&active.surface, surface)
        {
            pointer_debug_log(format!(
                "pointer focus change suppressed by locked route id={} locked_surface={} requested={}",
                active.constraint_id,
                compositor_surface_id(&active.surface),
                compositor_surface_id(surface)
            ));
            self.pin_locked_pointer_focus(&active);
            return PointerFocusUpdate::Suppressed;
        }
        if let Some(active) = self.active_confined_pointer_binding()
            && !same_surface_resource(&active.surface, surface)
        {
            self.pin_confined_pointer_focus(&active);
            return PointerFocusUpdate::Suppressed;
        }
        if self
            .pointer_surface
            .as_ref()
            .is_some_and(|current| same_surface_resource(current, surface))
        {
            return PointerFocusUpdate::Unchanged;
        }

        self.agent_yield_to_user(surface);
        self.pointer_hit_metrics.pointer_focus_transitions = self
            .pointer_hit_metrics
            .pointer_focus_transitions
            .saturating_add(1);
        if self.pointer_surface.is_some() {
            let leaves = self.clear_pointer_focus_state(Some(surface));
            for (pointer, surface) in leaves {
                let serial = self.next_configure_serial();
                let _ = pointer.send_event(wl_pointer::Event::Leave { serial, surface });
                send_pointer_frame_if_supported(&pointer);
            }
        }
        self.pointer_surface = Some(surface.clone());
        PointerFocusUpdate::Changed
    }

    pub(in crate::compositor) fn pointer_resource_entered_surface(
        &self,
        pointer: &wl_pointer::WlPointer,
        surface: &wl_surface::WlSurface,
    ) -> bool {
        self.pointer_entered_surfaces
            .iter()
            .any(|(resource, entered_surface)| {
                same_wayland_resource(resource, pointer)
                    && same_surface_resource(entered_surface, surface)
            })
    }

    pub(in crate::compositor) fn pointer_has_current_enter_serial(
        &self,
        pointer: &wl_pointer::WlPointer,
        serial: u32,
        surface: &wl_surface::WlSurface,
    ) -> bool {
        self.pointer_enter_serials.iter().any(|entry| {
            same_wayland_resource(&entry.pointer, pointer)
                && same_surface_resource(&entry.surface, surface)
                && entry.serial == serial
        })
    }

    pub(in crate::compositor) fn pointer_has_valid_warp_enter_serial(
        &self,
        pointer: &wl_pointer::WlPointer,
        serial: u32,
        surface: &wl_surface::WlSurface,
    ) -> bool {
        resource_belongs_to_surface_client(pointer, surface)
            && self.pointer_enter_serials.iter().any(|entry| {
                same_wayland_resource(&entry.pointer, pointer)
                    && entry.serial == serial
                    && entry.surface.id().same_client_as(&surface.id())
            })
    }

    pub(in crate::compositor) fn warp_pointer_protocol_request(
        &mut self,
        surface: wl_surface::WlSurface,
        pointer: wl_pointer::WlPointer,
        surface_x: f64,
        surface_y: f64,
        serial: u32,
    ) {
        let reject = |reason: &str| {
            pointer_debug_log(format!(
                "pointer_warp rejected pointer={} surface={} serial={} local=({},{}) reason={}",
                pointer.id().protocol_id(),
                compositor_surface_id(&surface),
                serial,
                surface_x,
                surface_y,
                reason
            ));
        };
        if !pointer.is_alive() || !surface.is_alive() {
            reject("dead_resource");
            return;
        }
        if !surface_x.is_finite() || !surface_y.is_finite() {
            reject("non_finite");
            return;
        }
        if !resource_belongs_to_surface_client(&pointer, &surface) {
            reject("wrong_client_pointer");
            return;
        }
        if !self
            .pointer_resources
            .iter()
            .any(|resource| same_wayland_resource(resource, &pointer))
        {
            reject("unknown_pointer");
            return;
        }
        if self.implicit_pointer_grab.is_none() && self.pointer_surface.is_none() {
            reject("no_pointer_focus");
            return;
        }
        if !self.pointer_has_valid_warp_enter_serial(&pointer, serial, &surface) {
            reject("invalid_serial");
            return;
        }
        let Some(position) =
            self.valid_cursor_hint_output_position(&surface, Some((surface_x, surface_y)))
        else {
            reject("out_of_surface");
            return;
        };
        pointer_debug_log(format!(
            "pointer_warp accepted pointer={} serial={} local=({},{}) output=({},{}) matches_pending_unlock={}",
            pointer.id().protocol_id(),
            serial,
            surface_x,
            surface_y,
            position.x,
            position.y,
            self.pending_locked_pointer_reveal_matches(&pointer, &surface)
        ));
        let matches_pending_unlock = self.pending_locked_pointer_reveal_matches(&pointer, &surface);
        let applied_position =
            self.apply_pointer_warp(position, PointerWarpOrigin::PointerWarpProtocol);
        if matches_pending_unlock && let Some(applied_position) = applied_position {
            self.record_pending_locked_pointer_client_warp(
                position,
                applied_position,
                PointerWarpOrigin::PointerWarpProtocol,
            );
            self.try_settle_pending_locked_pointer_reveal("matching_client_warp");
        }
    }

    pub(in crate::compositor) fn remember_pointer_enter_serial(
        &mut self,
        pointer: &wl_pointer::WlPointer,
        surface: &wl_surface::WlSurface,
        serial: u32,
    ) {
        self.pointer_enter_serials
            .retain(|entry| !same_wayland_resource(&entry.pointer, pointer));
        self.pointer_enter_serials.push(PointerEnterSerial {
            pointer: pointer.clone(),
            surface: surface.clone(),
            serial,
        });
    }

    pub(in crate::compositor) fn forget_pointer_enter_serial(
        &mut self,
        pointer: &wl_pointer::WlPointer,
    ) {
        self.pointer_enter_serials
            .retain(|entry| !same_wayland_resource(&entry.pointer, pointer));
    }

    pub(in crate::compositor) fn synchronize_pointer_resource_focus(
        &mut self,
        pointer: &wl_pointer::WlPointer,
    ) -> bool {
        let Some(focused_surface) = self.pointer_surface.clone() else {
            return false;
        };
        if !pointer.is_alive() || !resource_belongs_to_surface_client(pointer, &focused_surface) {
            return false;
        }
        if self.pointer_resource_entered_surface(pointer, &focused_surface) {
            return true;
        }
        let Some(target) = self.pointer_target_at(self.last_pointer_x, self.last_pointer_y) else {
            return false;
        };
        if !same_surface_resource(&target.surface, &focused_surface) {
            return false;
        }
        self.send_pointer_enter_to_resource(pointer, &target);
        true
    }

    pub(in crate::compositor) fn send_pointer_enter_to_resource(
        &mut self,
        pointer: &wl_pointer::WlPointer,
        target: &PointerTarget,
    ) {
        if let Some(index) = self
            .pointer_entered_surfaces
            .iter()
            .position(|(resource, _)| same_wayland_resource(resource, pointer))
        {
            if same_surface_resource(&self.pointer_entered_surfaces[index].1, &target.surface) {
                return;
            }

            let (_, previous_surface) = self.pointer_entered_surfaces.remove(index);
            self.forget_pointer_enter_serial(pointer);
            if resource_belongs_to_surface_client(pointer, &previous_surface) {
                let serial = self.next_configure_serial();
                let _ = pointer.send_event(wl_pointer::Event::Leave {
                    serial,
                    surface: previous_surface,
                });
                send_pointer_frame_if_supported(pointer);
            }
        }

        let serial = self.next_configure_serial();
        let _ = pointer.send_event(wl_pointer::Event::Enter {
            serial,
            surface: target.surface.clone(),
            surface_x: target.surface_x,
            surface_y: target.surface_y,
        });
        pointer_debug_log(format!(
            "wl_pointer {} synchronized enter for surface {}",
            pointer.id().protocol_id(),
            compositor_surface_id(&target.surface)
        ));
        self.remember_input_serial(
            serial,
            target.surface.clone(),
            InputSerialKind::PointerEnter,
        );
        self.remember_pointer_enter_serial(pointer, &target.surface, serial);
        send_pointer_frame_if_supported(pointer);
        self.pointer_entered_surfaces
            .push((pointer.clone(), target.surface.clone()));
    }

    pub(in crate::compositor) fn send_pointer_enter_if_needed(&mut self, target: &PointerTarget) {
        if self.pointer_hit_instrumentation_enabled {
            self.pointer_hit_metrics.pointer_enter_reconciliations = self
                .pointer_hit_metrics
                .pointer_enter_reconciliations
                .saturating_add(1);
        }
        let resources_before_retain = self.pointer_resources.len();
        self.pointer_resources.retain(Resource::is_alive);
        let resources_after_retain = self.pointer_resources.len();
        let pointers = self
            .pointer_resources
            .iter()
            .filter(|pointer| resource_belongs_to_surface_client(*pointer, &target.surface))
            .cloned()
            .collect::<Vec<_>>();
        if self.pointer_hit_instrumentation_enabled {
            self.pointer_hit_metrics.pointer_enter_resource_iterations = self
                .pointer_hit_metrics
                .pointer_enter_resource_iterations
                .saturating_add(
                    u64::try_from(resources_before_retain)
                        .unwrap_or(u64::MAX)
                        .saturating_add(u64::try_from(resources_after_retain).unwrap_or(u64::MAX)),
                );
            if !pointers.is_empty() {
                self.pointer_hit_metrics.pointer_enter_temporary_vectors = self
                    .pointer_hit_metrics
                    .pointer_enter_temporary_vectors
                    .saturating_add(1);
            }
        }

        for pointer in pointers {
            self.send_pointer_enter_to_resource(&pointer, target);
        }
        let surface_id = compositor_surface_id(&target.surface);
        let constraint_ids = self.pointer_constraint_ids_for_surface(surface_id);
        for constraint_id in constraint_ids {
            self.maybe_request_pointer_constraint_activation(constraint_id);
        }
    }

    fn queue_pointer_enter_events(
        &mut self,
        target: &PointerTarget,
        frame_pointers: &mut Vec<wl_pointer::WlPointer>,
    ) {
        self.pointer_resources.retain(Resource::is_alive);
        let pointers = self
            .pointer_resources
            .iter()
            .filter(|pointer| resource_belongs_to_surface_client(*pointer, &target.surface))
            .cloned()
            .collect::<Vec<_>>();
        for pointer in pointers {
            if self.pointer_resource_entered_surface(&pointer, &target.surface) {
                continue;
            }
            let serial = self.next_configure_serial();
            let _ = pointer.send_event(wl_pointer::Event::Enter {
                serial,
                surface: target.surface.clone(),
                surface_x: target.surface_x,
                surface_y: target.surface_y,
            });
            self.remember_input_serial(
                serial,
                target.surface.clone(),
                InputSerialKind::PointerEnter,
            );
            self.remember_pointer_enter_serial(&pointer, &target.surface, serial);
            self.pointer_entered_surfaces
                .push((pointer.clone(), target.surface.clone()));
            push_pointer_frame_once(frame_pointers, pointer);
        }
        let surface_id = compositor_surface_id(&target.surface);
        let constraint_ids = self.pointer_constraint_ids_for_surface(surface_id);
        for constraint_id in constraint_ids {
            self.maybe_request_pointer_constraint_activation(constraint_id);
        }
    }

    fn clear_pointer_focus_state(&mut self, next: Option<&wl_surface::WlSurface>) -> Vec<(wl_pointer::WlPointer, wl_surface::WlSurface)> {
        if let Some(active) = self.active_locked_pointer_binding() {
            self.pin_locked_pointer_focus(&active);
            return Vec::new();
        }
        if let Some(active) = self.active_confined_pointer_binding() {
            self.pin_confined_pointer_focus(&active);
            return Vec::new();
        }
        if self.pointer_surface.is_none()
            && self.pointer_entered_surfaces.is_empty()
            && self.focused_client_cursor.is_none()
        {
            return Vec::new();
        }
        if let Some(surface_id) = self.pointer_surface.as_ref().map(compositor_surface_id) {
            self.deactivate_pointer_constraints_for_surface_focus_loss(surface_id, true);
        }
        // Moving among surfaces of the same client (including popups) must
        // not reveal an unrelated theme cursor before the next set_cursor.
        let preserve = self.pointer_surface.as_ref().zip(next)
            .is_some_and(|(previous, next)| previous.id().same_client_as(&next.id()));
        if !preserve && self.focused_client_cursor.take().is_some() {
            self.advance_render_generation(RenderGenerationCause::CursorState);
        }
        self.sync_cursor_visibility_request();
        self.pointer_surface = None;
        self.pointer_resources.retain(Resource::is_alive);
        let pointers = self.pointer_resources.clone();
        let mut leaves = Vec::new();
        for pointer in pointers {
            let Some(index) = self
                .pointer_entered_surfaces
                .iter()
                .position(|(resource, _)| same_wayland_resource(resource, &pointer))
            else {
                continue;
            };
            let (_, surface) = self.pointer_entered_surfaces.remove(index);
            self.forget_pointer_enter_serial(&pointer);
            if resource_belongs_to_surface_client(&pointer, &surface) {
                leaves.push((pointer, surface));
            }
        }
        leaves
    }

    pub(in crate::compositor) fn clear_pointer_focus(&mut self) {
        let leaves = self.clear_pointer_focus_state(None);
        for (pointer, surface) in leaves {
            let serial = self.next_configure_serial();
            let _ = pointer.send_event(wl_pointer::Event::Leave { serial, surface });
            send_pointer_frame_if_supported(&pointer);
        }
    }
}

fn saturating_i32_from_f64(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    value.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

fn push_pointer_frame_once(
    frame_pointers: &mut Vec<wl_pointer::WlPointer>,
    pointer: wl_pointer::WlPointer,
) {
    if !frame_pointers
        .iter()
        .any(|existing| same_wayland_resource(existing, &pointer))
    {
        frame_pointers.push(pointer);
    }
}
