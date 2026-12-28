use std::collections::HashMap;

#[cfg(test)]
thread_local! {
    static RESOLVED_EFFECT_SCENE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(in crate::compositor) fn resolved_effect_scene_call_count_for_test() -> usize {
    RESOLVED_EFFECT_SCENE_CALLS.with(std::cell::Cell::get)
}

use crate::presentation_animation::PresentationRect;

use crate::effects::{
    EffectCoverage, EffectFrameDemand, EffectInstanceId, EffectParameterBlock,
    EffectParameterDefinition, EffectParameterId, EffectProgramId, EffectRect, EffectRegion,
    EffectUniformValue,
};

use super::{
    BackgroundEffectRegion, InputRegionOp, SurfaceData, VisualGroupId, VisualStackGroup,
    visual_stack_groups,
};
use wayland_server::Resource;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectAnchor {
    BeforeSurface(u32),
    ReplaceSurface(u32),
    AfterSurface(u32),
    OutputPostProcess,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum EffectAnchorScope {
    #[default]
    Surface,
    VisualGroup,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct EffectSceneOrder {
    pub group_order: u32,
    pub surface_order: u32,
    pub phase: u8,
}

impl EffectSceneOrder {
    pub const fn for_anchor(anchor: EffectAnchor) -> Self {
        match anchor {
            EffectAnchor::BeforeSurface(_) => Self {
                group_order: u32::MAX.saturating_sub(1),
                surface_order: 0,
                phase: 0,
            },
            EffectAnchor::ReplaceSurface(_) => Self {
                group_order: u32::MAX.saturating_sub(1),
                surface_order: 0,
                phase: 1,
            },
            EffectAnchor::AfterSurface(_) => Self {
                group_order: u32::MAX.saturating_sub(1),
                surface_order: 0,
                phase: 2,
            },
            EffectAnchor::OutputPostProcess => Self {
                group_order: u32::MAX,
                surface_order: u32::MAX,
                phase: 3,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum SurfaceEffectSlot {
    Background,
    Content,
    Foreground,
}

impl SurfaceEffectSlot {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "background" => Some(Self::Background),
            "content" => Some(Self::Content),
            "foreground" => Some(Self::Foreground),
            _ => None,
        }
    }

    pub(crate) const fn anchor(self, surface_id: u32) -> EffectAnchor {
        match self {
            Self::Background => EffectAnchor::BeforeSurface(surface_id),
            Self::Content => EffectAnchor::ReplaceSurface(surface_id),
            Self::Foreground => EffectAnchor::AfterSurface(surface_id),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct SurfaceEffectBindingKey {
    pub(crate) surface_id: u32,
    pub(crate) slot: SurfaceEffectSlot,
}

#[derive(Debug, Default)]
pub(crate) struct SurfaceEffectBindingOwners {
    owners: HashMap<SurfaceEffectBindingKey, u64>,
}

impl SurfaceEffectBindingOwners {
    pub(crate) fn claim(&mut self, key: SurfaceEffectBindingKey, owner: u64) -> bool {
        if self.owners.contains_key(&key) {
            return false;
        }
        self.owners.insert(key, owner);
        true
    }

    pub(crate) fn owns(&self, key: SurfaceEffectBindingKey, owner: u64) -> bool {
        self.owners.get(&key) == Some(&owner)
    }

    pub(crate) fn release(&mut self, key: SurfaceEffectBindingKey, owner: u64) -> bool {
        if !self.owns(key, owner) {
            return false;
        }
        self.owners.remove(&key).is_some()
    }
}

#[derive(Debug)]
pub(crate) struct ProtocolSurfaceEffectBinding {
    pub(crate) owner_id: u64,
    pub(crate) instance: Option<ResolvedEffectInstance>,
    pub(crate) program_name: Option<String>,
    pub(crate) program_generation: Option<u64>,
    pub(crate) schema_signature: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedEffectInstance {
    pub id: EffectInstanceId,
    pub program: EffectProgramId,
    pub anchor: EffectAnchor,
    pub region: EffectRegion,
    pub target_bounds: EffectRect,
    pub parameter_block: EffectParameterBlock,
    pub coverage: Option<EffectCoverage>,
    pub signature: u64,
    pub frame_demand: EffectFrameDemand,
    pub visual_group: Option<VisualGroupId>,
    pub anchor_scope: EffectAnchorScope,
    pub backdrop_reuse: super::EffectBackdropReuse,
    pub scene_order: EffectSceneOrder,
    /// Composite opacity that replaces the visual group's presentation opacity
    /// for this instance's final composite. `None` keeps the visual group's
    /// opacity. Folded into `signature` when present.
    pub composite_opacity: Option<f32>,
    /// Set while the window under this blur is being resized by its client:
    /// the backdrop is captured and blurred over the whole output, so the
    /// blurred texture no longer depends on the window's region or coverage,
    /// and this signature (the instance's without them) identifies it. A
    /// drag then blurs once and composites the window's slice every frame.
    pub stable_backdrop_signature: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EffectSceneSummary {
    pub visible_instance_count: u32,
    pub requires_composition: bool,
    pub continuous_instance_count: u32,
    pub maximum_capture_pixels: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedEffectScene {
    pub instances: Vec<ResolvedEffectInstance>,
    pub summary: EffectSceneSummary,
    pub generation: u64,
    pub signature: u64,
    /// Where shell-layer blurs capture their shared backdrop: before the
    /// lowest window's visual group. Only set when the frame has a
    /// [`super::EffectBackdropReuse::PrecomputedShellCandidate`].
    pub shared_backdrop_point: Option<SharedBackdropPoint>,
}

/// The scene position below every window, as a visual-group anchor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SharedBackdropPoint {
    pub anchor: EffectAnchor,
    pub visual_group: VisualGroupId,
    pub scene_order: EffectSceneOrder,
}

#[derive(Clone, Copy)]
pub struct FrameEffectSceneInput<'a> {
    pub surfaces: &'a [super::RenderableSurface],
    pub popup_surface_ids: &'a [u32],
    pub presentation_owner_roots: &'a [u32],
    pub workspace_by_owner_root: &'a HashMap<u32, crate::wm::WorkspaceId>,
    /// Set only while a workspace slide composes this frame.
    pub workspace_sample: Option<&'a super::WorkspacePresentationSample>,
    /// Slide translation of each animating special-workspace window, keyed by
    /// presentation owner root. The windows are drawn moved; their effects
    /// must move with them.
    pub special_translations_by_owner_root: Option<&'a HashMap<u32, (f64, f64)>>,
    /// The special dim drawn for this frame; drives the special-workspace blur.
    pub special_workspace_dim: super::SpecialWorkspaceDim,
    /// Full output size in pixels; the special-workspace blur covers it.
    pub output_size: (u32, u32),
}

impl Default for ResolvedEffectScene {
    fn default() -> Self {
        Self::new(0, Vec::new())
    }
}

impl ResolvedEffectScene {
    pub fn new(generation: u64, mut instances: Vec<ResolvedEffectInstance>) -> Self {
        instances.sort_by_key(effect_semantic_sort_key);
        let visible_instance_count = u32::try_from(instances.len()).unwrap_or(u32::MAX);
        let continuous_instance_count = u32::try_from(
            instances
                .iter()
                .filter(|instance| instance.frame_demand == EffectFrameDemand::Continuous)
                .count(),
        )
        .unwrap_or(u32::MAX);
        let maximum_capture_pixels = instances.iter().fold(0u64, |total, instance| {
            total.saturating_add(
                u64::from(instance.target_bounds.width)
                    .saturating_mul(u64::from(instance.target_bounds.height)),
            )
        });
        let summary = EffectSceneSummary {
            visible_instance_count,
            requires_composition: visible_instance_count != 0,
            continuous_instance_count,
            maximum_capture_pixels,
        };
        let signature = scene_signature(generation, &instances);
        Self {
            instances,
            summary,
            generation,
            signature,
            shared_backdrop_point: None,
        }
    }

    /// Records the shared backdrop point and folds it into the signature, as
    /// moving it changes what shell candidates sample.
    pub fn with_shared_backdrop_point(mut self, point: Option<SharedBackdropPoint>) -> Self {
        if let Some(point) = point {
            for value in [
                0x5348_454c_4c00_u64,
                effect_anchor_surface_id(point.anchor).map_or(u64::MAX, u64::from),
                u64::from(point.visual_group.get()),
            ] {
                self.signature ^= value;
                self.signature = self.signature.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        self.shared_backdrop_point = point;
        self
    }

    /// Visual effect identity for damage comparisons. Publishing unrelated
    /// surface content advances the scene generation without changing effects.
    pub fn damage_identity_signature(&self) -> u64 {
        scene_signature(0, &self.instances)
    }

    pub fn is_empty(&self) -> bool {
        self.instances.is_empty()
    }

    pub fn frame_demand_snapshot(&self) -> EffectFrameDemandSnapshot {
        EffectFrameDemandSnapshot::from_visible_instances(self.instances.iter().cloned())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectFrameDemandSnapshot {
    pub continuous_visible: bool,
    pub next_deadline_ns: Option<u64>,
    pub dirty_region: EffectRegion,
}

impl EffectFrameDemandSnapshot {
    pub fn from_visible_instances<I>(instances: I) -> Self
    where
        I: IntoIterator<Item = ResolvedEffectInstance>,
    {
        let mut demand = Self::default();
        for instance in instances {
            if instance.frame_demand == EffectFrameDemand::Continuous {
                demand.continuous_visible = true;
                demand.dirty_region = demand.dirty_region.union(&instance.region);
            }
        }
        demand
    }
}

impl super::CompositorState {
    pub(in crate::compositor) fn trusted_effect_registry(
        &self,
    ) -> &crate::effects::TrustedEffectRegistry {
        &self.trusted_effect_registry
    }

    pub(in crate::compositor) fn reconcile_trusted_effect_bindings(&mut self) {
        let generation = self.trusted_effect_registry.current();
        let mut removed = false;
        for binding in self.protocol_surface_effects.values_mut() {
            let had_state = binding.instance.is_some()
                || binding.program_name.is_some()
                || binding.program_generation.is_some()
                || binding.schema_signature.is_some();
            let valid = binding
                .instance
                .as_ref()
                .and_then(|instance| {
                    let name = binding.program_name.as_deref()?;
                    let program = generation.program_id(name)?;
                    let schema = generation.schema_signature(program)?;
                    (program == instance.program && Some(schema) == binding.schema_signature)
                        .then_some(())
                })
                .is_some();
            if !valid {
                binding.instance = None;
                binding.program_name = None;
                binding.program_generation = None;
                binding.schema_signature = None;
                removed |= had_state;
            } else if valid {
                binding.program_generation = Some(generation.generation);
            }
        }
        if removed {
            self.advance_render_generation_with_scene_effect(
                super::RenderGenerationCause::EffectBinding,
                true,
            );
            self.set_effect_scene_summary(self.resolved_effect_scene().summary);
        }
    }

    pub(in crate::compositor) fn effect_scene_summary(&self) -> EffectSceneSummary {
        self.effect_scene_summary
    }

    pub(in crate::compositor) fn effect_frame_demand_snapshot(&self) -> EffectFrameDemandSnapshot {
        // Cursor-only presentation cycles still ask whether visual effects
        // need a frame. The published summary is refreshed with scene/effect
        // mutations, so static scenes can answer without rebuilding and
        // sorting every resolved effect instance. Continuous effects keep the
        // existing live resolution path to preserve their current damage.
        if self.effect_scene_summary.continuous_instance_count == 0 {
            EffectFrameDemandSnapshot::default()
        } else {
            self.resolved_effect_scene().frame_demand_snapshot()
        }
    }

    #[allow(dead_code)] // Used by internal effect assignment and later protocol adapters.
    pub(in crate::compositor) fn set_effect_scene_summary(&mut self, summary: EffectSceneSummary) {
        if self.effect_scene_summary != summary {
            self.invalidate_frame_visibility();
        }
        self.effect_scene_summary = summary;
    }

    pub(in crate::compositor) fn replacement_effect_instances(
        &self,
    ) -> impl Iterator<Item = &ResolvedEffectInstance> {
        self.internal_surface_effects
            .values()
            .chain(
                self.protocol_surface_effects
                    .values()
                    .filter_map(|binding| binding.instance.as_ref()),
            )
            .filter(|instance| matches!(instance.anchor, EffectAnchor::ReplaceSurface(_)))
    }

    /// The region-free blur signature of a window resized by its client,
    /// whose blur then captures the whole output, or of a full-screen
    /// Launchpad blur layer whose open/close fade updates only analytic
    /// coverage opacity (see
    /// [`ResolvedEffectInstance::stable_backdrop_signature`]).
    fn stable_backdrop_signature_for_surface(
        &self,
        root_surface_id: u32,
        surface_id: u32,
        program: EffectProgramId,
        parameter_block: &EffectParameterBlock,
    ) -> Option<u64> {
        let is_client_resize = self.client_led_resize_root() == Some(root_surface_id);
        let is_launchpad_blur = self
            .layer_surfaces
            .get(&root_surface_id)
            .is_some_and(|layer| layer.namespace.starts_with("astrea-launchpad-blur-"));
        (is_client_resize || is_launchpad_blur).then(|| {
            stable_backdrop_effect_signature(
                surface_id,
                EffectAnchor::BeforeSurface(surface_id),
                program,
                parameter_block,
            )
        })
    }

    pub(in crate::compositor) fn resolved_effect_scene(&self) -> ResolvedEffectScene {
        #[cfg(test)]
        RESOLVED_EFFECT_SCENE_CALLS.with(|calls| calls.set(calls.get().saturating_add(1)));

        let (selected_program, selected_parameter_block, selected_frame_demand) =
            self.selected_background_blur_material();

        let mut instances = self
            .internal_surface_effects
            .values()
            .cloned()
            .collect::<Vec<_>>();
        instances.extend(
            self.protocol_surface_effects
                .values()
                .filter_map(|binding| binding.instance.clone()),
        );
        if self.background_effect_enabled {
            // One grouping pass serves every surface below; rebuilding it per
            // surface made this loop quadratic in the scene size.
            let mut groups = None;
            let mut elements = None;
            for (index, (surface, origin)) in self
                .active_scene_surfaces()
                .iter()
                .zip(self.active_scene_surface_origins())
                .enumerate()
            {
                let Some(surface_resource) = self.surface_resource_by_id(surface.surface_id) else {
                    continue;
                };
                let Some(surface_data) = surface_resource.data::<SurfaceData>() else {
                    continue;
                };
                let root_surface_id = self.root_surface_id_for_surface(surface.surface_id);
                let Some(assignment) = self.blur_assignment_for_surface(
                    surface,
                    surface_data,
                    root_surface_id,
                    *origin,
                ) else {
                    continue;
                };
                if !self.is_effective_blur_assignment(&assignment) {
                    continue;
                }
                let (program, parameters, frame_demand, backdrop_reuse) = self
                    .background_blur_for_assignment(
                        &assignment,
                        selected_program,
                        &selected_parameter_block,
                        selected_frame_demand,
                    );
                let Some(target_bounds) = assignment.region.bounding_rect() else {
                    continue;
                };
                let coverage = if assignment.source
                    == crate::compositor::blur_assignment::BlurAssignmentSource::Client
                {
                    surface_data
                        .committed_background_effect_coverage()
                        .and_then(|coverage| {
                            coverage.translated(f64::from(origin.0), f64::from(origin.1))
                        })
                        .filter(EffectCoverage::is_enabled)
                } else {
                    self.window_corner_coverage(surface, *origin)
                };
                let (program, parameters) = coverage_blur_override(coverage.as_ref())
                    .map_or((program, parameters), |program| {
                        (program, EffectParameterBlock::default())
                    });
                let mut instance = ResolvedEffectInstance {
                    composite_opacity: None,
                    stable_backdrop_signature: self.stable_backdrop_signature_for_surface(
                        root_surface_id,
                        surface.surface_id,
                        program,
                        &parameters,
                    ),
                    id: background_effect_instance_id(surface.surface_id),
                    program,
                    anchor: EffectAnchor::BeforeSurface(surface.surface_id),
                    signature: internal_effect_signature(
                        surface.surface_id,
                        EffectAnchor::BeforeSurface(surface.surface_id),
                        program,
                        &assignment.region,
                        &parameters,
                        coverage.as_ref(),
                    ),
                    frame_demand,
                    visual_group: Self::visual_group_for_surface_in_groups(
                        self.active_scene_surfaces(),
                        groups.get_or_insert_with(|| {
                            visual_stack_groups(
                                self.active_scene_surfaces(),
                                self.active_scene_popup_surface_ids(),
                            )
                        }),
                        surface.surface_id,
                    ),
                    region: assignment.region,
                    target_bounds,
                    parameter_block: parameters,
                    coverage,
                    anchor_scope: assignment.anchor_scope,
                    backdrop_reuse,
                    scene_order: EffectSceneOrder::for_anchor(EffectAnchor::BeforeSurface(
                        surface.surface_id,
                    )),
                };
                if let Some((dx, dy, clip)) = visual_aperture_effect_placement(
                    self.active_scene_surfaces(),
                    &mut elements,
                    index,
                    *origin,
                ) {
                    super::state::translate_and_clip_effect_instance(&mut instance, dx, dy, clip);
                    extend_effect_over_edge_fill(&mut instance, elements.as_deref(), index);
                }
                instances.push(instance);
            }
        }
        self.demote_precomputed_backdrops_under_lower_windows(
            self.active_scene_surfaces(),
            self.active_scene_surface_origins(),
            &mut instances,
        );
        let global_glass = self.material_snapshot().effective.glass;
        for instance in &mut instances {
            instance.scene_order = self.scene_order_for_instance(instance);
            apply_global_glass(instance, global_glass);
        }
        instances.sort_by_key(effect_semantic_sort_key);
        ResolvedEffectScene::new(self.scene_render_generation, instances)
    }

    fn background_blur_for_assignment(
        &self,
        assignment: &crate::compositor::blur_assignment::ResolvedBlurAssignment,
        program: EffectProgramId,
        parameters: &EffectParameterBlock,
        frame_demand: EffectFrameDemand,
    ) -> (
        EffectProgramId,
        EffectParameterBlock,
        EffectFrameDemand,
        super::EffectBackdropReuse,
    ) {
        use super::blur_assignment::BlurAssignmentSource;
        let root_surface_id = self.root_surface_id_for_surface(assignment.target_surface_id);
        let layer = self.layer_surfaces.get(&root_surface_id);
        if assignment.source == BlurAssignmentSource::Client
            && let Some(level) = layer
                .and_then(|layer| layer.namespace.strip_prefix("astrea-launchpad-blur-"))
                .and_then(|level| level.parse().ok())
            && let Some(program) = crate::effects::render_graph::launchpad_blur_program_id(level)
        {
            return (
                program,
                EffectParameterBlock::default(),
                EffectFrameDemand::OnDamage,
                super::EffectBackdropReuse::Exact,
            );
        }

        let backdrop_reuse = if layer.is_some() {
            super::EffectBackdropReuse::PrecomputedShellCandidate
        } else {
            assignment.source.into()
        };
        (program, parameters.clone(), frame_demand, backdrop_reuse)
    }

    pub(in crate::compositor) fn resolved_effect_scene_for_frame_surfaces(
        &self,
        surfaces: &[super::RenderableSurface],
        popup_surface_ids: &[u32],
    ) -> ResolvedEffectScene {
        let groups = visual_stack_groups(surfaces, popup_surface_ids);
        let visible_surface_ids = surfaces
            .iter()
            .map(|surface| surface.surface_id)
            .collect::<std::collections::HashSet<_>>();
        let mut instances = self
            .internal_surface_effects
            .values()
            .chain(
                self.protocol_surface_effects
                    .values()
                    .filter_map(|binding| binding.instance.as_ref()),
            )
            .filter(|instance| {
                effect_anchor_surface_id(instance.anchor)
                    .is_none_or(|surface_id| visible_surface_ids.contains(&surface_id))
            })
            .cloned()
            .collect::<Vec<_>>();

        let selected_background_effect = self
            .background_effect_enabled
            .then(|| self.selected_background_blur_material());
        if let Some((selected_program, selected_parameter_block, selected_frame_demand)) =
            selected_background_effect
        {
            let origins = super::surface_origins(surfaces);
            let mut elements = None;
            for (index, (surface, origin)) in surfaces.iter().zip(origins.iter()).enumerate() {
                let Some(surface_resource) = self.surface_resource_by_id(surface.surface_id) else {
                    continue;
                };
                let Some(surface_data) = surface_resource.data::<SurfaceData>() else {
                    continue;
                };
                let root_surface_id = self.root_surface_id_for_surface(surface.surface_id);
                let Some(assignment) = self.blur_assignment_for_surface(
                    surface,
                    surface_data,
                    root_surface_id,
                    *origin,
                ) else {
                    continue;
                };
                if !self.is_effective_blur_assignment(&assignment) {
                    continue;
                }
                let (program, parameters, frame_demand, backdrop_reuse) = self
                    .background_blur_for_assignment(
                        &assignment,
                        selected_program,
                        &selected_parameter_block,
                        selected_frame_demand,
                    );
                let Some(target_bounds) = assignment.region.bounding_rect() else {
                    continue;
                };
                let coverage = if assignment.source
                    == crate::compositor::blur_assignment::BlurAssignmentSource::Client
                {
                    surface_data
                        .committed_background_effect_coverage()
                        .and_then(|coverage| {
                            coverage.translated(f64::from(origin.0), f64::from(origin.1))
                        })
                        .filter(EffectCoverage::is_enabled)
                } else {
                    self.window_corner_coverage(surface, *origin)
                };
                let (program, parameters) = coverage_blur_override(coverage.as_ref())
                    .map_or((program, parameters), |program| {
                        (program, EffectParameterBlock::default())
                    });
                let mut instance = ResolvedEffectInstance {
                    stable_backdrop_signature: self.stable_backdrop_signature_for_surface(
                        root_surface_id,
                        surface.surface_id,
                        program,
                        &parameters,
                    ),
                    composite_opacity: None,
                    id: background_effect_instance_id(surface.surface_id),
                    program,
                    anchor: EffectAnchor::BeforeSurface(surface.surface_id),
                    signature: internal_effect_signature(
                        surface.surface_id,
                        EffectAnchor::BeforeSurface(surface.surface_id),
                        program,
                        &assignment.region,
                        &parameters,
                        coverage.as_ref(),
                    ),
                    frame_demand,
                    visual_group: Self::visual_group_for_surface_in_groups(
                        surfaces,
                        &groups,
                        surface.surface_id,
                    ),
                    region: assignment.region,
                    target_bounds,
                    parameter_block: parameters,
                    coverage,
                    anchor_scope: assignment.anchor_scope,
                    backdrop_reuse,
                    scene_order: EffectSceneOrder::for_anchor(EffectAnchor::BeforeSurface(
                        surface.surface_id,
                    )),
                };
                if let Some((dx, dy, clip)) =
                    visual_aperture_effect_placement(surfaces, &mut elements, index, *origin)
                {
                    super::state::translate_and_clip_effect_instance(&mut instance, dx, dy, clip);
                    extend_effect_over_edge_fill(&mut instance, elements.as_deref(), index);
                }
                instances.push(instance);
            }
            self.demote_precomputed_backdrops_under_lower_windows(
                surfaces,
                &origins,
                &mut instances,
            );
        }

        let global_glass = self.material_snapshot().effective.glass;
        for instance in &mut instances {
            let surface_id = effect_anchor_surface_id(instance.anchor);
            instance.visual_group = surface_id.and_then(|surface_id| {
                Self::visual_group_for_surface_in_groups(surfaces, &groups, surface_id)
            });
            instance.scene_order = Self::scene_order_for_frame_instance(instance, surfaces);
            apply_global_glass(instance, global_glass);
        }
        instances.sort_by_key(effect_semantic_sort_key);
        ResolvedEffectScene::new(self.scene_render_generation, instances)
    }

    /// A precomputed window blur reads one shared backdrop: the scene prefix
    /// below the earliest shared blur. A window stacked above another window
    /// would therefore miss that lower window, so it falls back to exact blur
    /// when a lower desktop window overlaps its blur region.
    fn demote_precomputed_backdrops_under_lower_windows(
        &self,
        surfaces: &[super::RenderableSurface],
        origins: &[(i32, i32)],
        instances: &mut [ResolvedEffectInstance],
    ) {
        for instance in instances {
            if instance.backdrop_reuse != super::EffectBackdropReuse::PrecomputedWindowCandidate {
                continue;
            }
            let EffectAnchor::BeforeSurface(anchor_surface_id) = instance.anchor else {
                continue;
            };
            let Some(anchor_index) = surfaces
                .iter()
                .position(|surface| surface.surface_id == anchor_surface_id)
            else {
                continue;
            };
            let own_root_surface_id = self.root_surface_id_for_surface(anchor_surface_id);
            let target_bounds = instance.target_bounds;
            let blocked = surfaces
                .iter()
                .zip(origins)
                .take(anchor_index)
                .any(|(lower, origin)| {
                    let lower_surface_id = lower.surface_id;
                    lower_surface_id != own_root_surface_id
                        && self.root_surface_id_for_surface(lower_surface_id) == lower_surface_id
                        && self
                            .window_id_for_surface(lower_surface_id)
                            .is_some_and(|window_id| self.desktop_windows.contains_key(&window_id))
                        && EffectRect::new(origin.0, origin.1, lower.width, lower.height)
                            .is_some_and(|rect| rect.intersect(target_bounds).is_some())
                });
            if blocked {
                instance.backdrop_reuse = super::EffectBackdropReuse::Exact;
            }
        }
    }

    /// Program, parameters and frame demand shared by every background blur:
    /// the selected material program, or the built-in blur when none resolves.
    pub(in crate::compositor) fn selected_background_blur_material(
        &self,
    ) -> (EffectProgramId, EffectParameterBlock, EffectFrameDemand) {
        let registry_generation = self.trusted_effect_registry.current();
        let material_selection = self.material_program_control.snapshot(
            &registry_generation,
            self.material_program_rendering_available,
        );
        registry_generation
            .effects
            .get(&material_selection.effective_program)
            .and_then(|effect| {
                self.material_program_parameter_control
                    .parameter_block_for_effect(effect)
                    .ok()
                    .map(|parameters| (effect, parameters))
            })
            .map_or_else(
                || {
                    (
                        crate::effects::builtin_background_blur_program_id(),
                        EffectParameterBlock::default(),
                        EffectFrameDemand::OnDamage,
                    )
                },
                |(effect, parameters)| {
                    (
                        effect.program.program.id,
                        parameters,
                        effect.program.program.frame_demand,
                    )
                },
            )
    }

    pub(in crate::compositor) fn scene_order_for_frame_instance(
        instance: &ResolvedEffectInstance,
        surfaces: &[super::RenderableSurface],
    ) -> EffectSceneOrder {
        let phase = match instance.anchor {
            EffectAnchor::BeforeSurface(_) => 0,
            EffectAnchor::ReplaceSurface(_) => 1,
            EffectAnchor::AfterSurface(_) => 2,
            EffectAnchor::OutputPostProcess => 3,
        };
        let Some(surface_id) = effect_anchor_surface_id(instance.anchor) else {
            return EffectSceneOrder {
                group_order: u32::MAX,
                surface_order: u32::MAX,
                phase,
            };
        };
        let group_order = instance
            .visual_group
            .map_or(u32::MAX.saturating_sub(1), VisualGroupId::get);
        let surface_order = match instance.anchor_scope {
            EffectAnchorScope::Surface => surfaces
                .iter()
                .position(|surface| surface.surface_id == surface_id)
                .and_then(|index| u32::try_from(index).ok())
                .unwrap_or(u32::MAX.saturating_sub(1)),
            EffectAnchorScope::VisualGroup => 0,
        };
        EffectSceneOrder {
            group_order,
            surface_order,
            phase,
        }
    }

    pub(in crate::compositor) fn direct_scanout_effect_doctor_details(
        &self,
        analysis: &super::DirectScanoutSceneAnalysis,
    ) -> super::DirectScanoutEffectDoctorDetails {
        super::direct_scanout_doctor::effect_details(
            &analysis.effects,
            &self.trusted_effect_registry.current(),
        )
    }

    fn scene_order_for_instance(&self, instance: &ResolvedEffectInstance) -> EffectSceneOrder {
        let phase = match instance.anchor {
            EffectAnchor::BeforeSurface(_) => 0,
            EffectAnchor::ReplaceSurface(_) => 1,
            EffectAnchor::AfterSurface(_) => 2,
            EffectAnchor::OutputPostProcess => 3,
        };
        let Some(surface_id) = (match instance.anchor {
            EffectAnchor::BeforeSurface(surface_id)
            | EffectAnchor::ReplaceSurface(surface_id)
            | EffectAnchor::AfterSurface(surface_id) => Some(surface_id),
            EffectAnchor::OutputPostProcess => None,
        }) else {
            return EffectSceneOrder {
                group_order: u32::MAX,
                surface_order: u32::MAX,
                phase,
            };
        };
        let group_order = instance
            .visual_group
            .map_or(u32::MAX.saturating_sub(1), VisualGroupId::get);
        let surface_order = match instance.anchor_scope {
            EffectAnchorScope::Surface => self
                .active_scene_surfaces()
                .iter()
                .position(|surface| surface.surface_id == surface_id)
                .and_then(|index| u32::try_from(index).ok())
                .unwrap_or(u32::MAX.saturating_sub(1)),
            EffectAnchorScope::VisualGroup => 0,
        };
        EffectSceneOrder {
            group_order,
            surface_order,
            phase,
        }
    }

    pub(in crate::compositor) fn refresh_effect_scene_summary(&mut self) {
        self.set_effect_scene_summary(self.resolved_effect_scene().summary);
    }

    pub(in crate::compositor) fn set_background_effect_enabled(&mut self, enabled: bool) {
        let resolver_changed = self.blur_assignment.set_renderer_supported(enabled);
        if self.background_effect_enabled == enabled && !resolver_changed {
            return;
        }
        self.background_effect_enabled = enabled;
        self.advance_render_generation_with_scene_effect(
            super::RenderGenerationCause::EffectBinding,
            true,
        );
        self.refresh_effect_scene_summary();
    }

    #[allow(dead_code)] // Invoked by internal effect qualification and protocol adapters.
    pub(in crate::compositor) fn set_internal_surface_effect(
        &mut self,
        surface_id: u32,
        anchor: EffectAnchor,
        program: EffectProgramId,
        region: EffectRegion,
    ) -> bool {
        self.set_internal_surface_effect_with_parameters(
            surface_id,
            anchor,
            program,
            region,
            EffectParameterBlock::default(),
            EffectFrameDemand::OnDamage,
        )
    }

    pub(in crate::compositor) fn set_internal_surface_effect_with_parameters(
        &mut self,
        surface_id: u32,
        anchor: EffectAnchor,
        program: EffectProgramId,
        region: EffectRegion,
        parameter_block: EffectParameterBlock,
        frame_demand: EffectFrameDemand,
    ) -> bool {
        let Some(target_bounds) = region.bounding_rect() else {
            return false;
        };
        if region.is_empty() {
            return false;
        }

        let id = if let Some(instance) = self.internal_surface_effects.get(&surface_id) {
            instance.id
        } else {
            let candidate = self.next_internal_effect_instance_id.max(1);
            let Some(next) = candidate.checked_add(1) else {
                return false;
            };
            let Some(id) = EffectInstanceId::new(candidate) else {
                return false;
            };
            self.next_internal_effect_instance_id = next;
            id
        };
        let instance = ResolvedEffectInstance {
            stable_backdrop_signature: None,
            composite_opacity: None,
            id,
            program,
            anchor,
            region: region.clone(),
            target_bounds,
            parameter_block: parameter_block.clone(),
            coverage: None,
            signature: internal_effect_signature(
                surface_id,
                anchor,
                program,
                &region,
                &parameter_block,
                None,
            ),
            frame_demand,
            visual_group: self.visual_group_for_surface(surface_id),
            anchor_scope: EffectAnchorScope::VisualGroup,
            backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
            scene_order: EffectSceneOrder::for_anchor(anchor),
        };
        if self.internal_surface_effects.get(&surface_id) == Some(&instance) {
            return false;
        }

        self.internal_surface_effects.insert(surface_id, instance);
        self.advance_render_generation_with_scene_effect(
            super::RenderGenerationCause::EffectBinding,
            true,
        );
        self.set_effect_scene_summary(self.resolved_effect_scene().summary);
        true
    }

    pub(in crate::compositor) fn effect_program_id_for_name(
        &self,
        name: &str,
    ) -> Option<EffectProgramId> {
        self.trusted_effect_registry.current().program_id(name)
    }

    pub(in crate::compositor) fn prepare_protocol_surface_effect_program(
        &mut self,
        binding_id: u64,
        surface_id: u32,
        slot: SurfaceEffectSlot,
        name: &str,
        program: EffectProgramId,
    ) -> bool {
        let key = SurfaceEffectBindingKey { surface_id, slot };
        let generation = self.trusted_effect_registry.current();
        let Some(schema_signature) = generation.schema_signature(program) else {
            return false;
        };
        if generation.program_id(name) != Some(program) {
            return false;
        }
        let Some(binding) = self.protocol_surface_effects.get_mut(&key) else {
            return false;
        };
        if binding.owner_id != binding_id {
            return false;
        }
        binding.program_name = Some(name.to_owned());
        binding.program_generation = Some(generation.generation);
        binding.schema_signature = Some(schema_signature);
        true
    }

    pub(in crate::compositor) fn effect_parameter_definition(
        &self,
        program: EffectProgramId,
        name: &str,
    ) -> Option<EffectParameterDefinition> {
        self.trusted_effect_registry
            .current()
            .effects
            .values()
            .find(|effect| effect.program.program.id == program)
            .and_then(|effect| effect.parameters.get(name))
            .cloned()
    }

    pub(in crate::compositor) fn effect_parameter_defaults(
        &self,
        program: EffectProgramId,
    ) -> Vec<(EffectParameterId, EffectUniformValue)> {
        self.trusted_effect_registry
            .current()
            .effects
            .values()
            .find(|effect| effect.program.program.id == program)
            .map(|effect| {
                effect
                    .parameters
                    .values()
                    .map(|parameter| (parameter.spec.id, parameter.default))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(in crate::compositor) fn surface_effect_region(
        &self,
        surface_id: u32,
    ) -> Option<EffectRegion> {
        let (surface, origin) = self
            .active_scene_surfaces()
            .iter()
            .zip(self.active_scene_surface_origins())
            .find(|(surface, _)| surface.surface_id == surface_id)?;
        Some(EffectRegion::from_rect(EffectRect::new(
            origin.0,
            origin.1,
            surface.width,
            surface.height,
        )?))
    }

    pub(in crate::compositor) fn visual_group_for_surface(
        &self,
        surface_id: u32,
    ) -> Option<VisualGroupId> {
        let surfaces = self.active_scene_surfaces();
        let groups = visual_stack_groups(surfaces, self.active_scene_popup_surface_ids());
        Self::visual_group_for_surface_in_groups(surfaces, &groups, surface_id)
    }

    pub(in crate::compositor) fn visual_group_for_surface_in_groups(
        surfaces: &[super::RenderableSurface],
        groups: &[VisualStackGroup],
        surface_id: u32,
    ) -> Option<VisualGroupId> {
        groups
            .iter()
            .position(|group| {
                group
                    .surface_indices()
                    .iter()
                    .any(|index| surfaces[*index].surface_id == surface_id)
            })
            .and_then(VisualStackGroup::id_for_order)
    }

    pub(in crate::compositor) fn apply_protocol_surface_effect(
        &mut self,
        binding_id: u64,
        surface_id: u32,
        slot: SurfaceEffectSlot,
        program: EffectProgramId,
        enabled: bool,
        parameter_block: EffectParameterBlock,
    ) -> bool {
        let key = SurfaceEffectBindingKey { surface_id, slot };
        let owns_binding = self
            .protocol_surface_effects
            .get(&key)
            .is_some_and(|binding| binding.owner_id == binding_id);
        if !owns_binding {
            return false;
        }
        let generation = self.trusted_effect_registry.current();
        let Some(registered) = generation.effect_for_program(program) else {
            return false;
        };
        let binding_is_current = self
            .protocol_surface_effects
            .get(&key)
            .is_some_and(|binding| {
                binding.program_generation == Some(generation.generation)
                    && binding.schema_signature == Some(registered.schema_signature())
                    && binding.program_name.as_deref() == Some(registered.name.as_str())
            });
        if !binding_is_current {
            return false;
        }
        if !enabled {
            let removed = self
                .protocol_surface_effects
                .get_mut(&key)
                .and_then(|binding| binding.instance.take())
                .is_some();
            if removed {
                self.advance_render_generation_with_scene_effect(
                    super::RenderGenerationCause::EffectBinding,
                    true,
                );
                self.set_effect_scene_summary(self.resolved_effect_scene().summary);
            }
            return true;
        }
        let Some(region) = self.surface_effect_region(surface_id) else {
            return false;
        };
        let Some(target_bounds) = region.bounding_rect() else {
            return false;
        };
        let id = if let Some(instance) = self
            .protocol_surface_effects
            .get(&key)
            .and_then(|binding| binding.instance.as_ref())
        {
            instance.id
        } else {
            let candidate = self.next_protocol_effect_instance_id.max(1_u64 << 62);
            let Some(next) = candidate.checked_add(1) else {
                return false;
            };
            let Some(id) = EffectInstanceId::new(candidate) else {
                return false;
            };
            self.next_protocol_effect_instance_id = next;
            id
        };
        let instance = ResolvedEffectInstance {
            stable_backdrop_signature: None,
            composite_opacity: None,
            id,
            program,
            anchor: slot.anchor(surface_id),
            region: region.clone(),
            target_bounds,
            parameter_block: parameter_block.clone(),
            coverage: None,
            signature: internal_effect_signature(
                surface_id,
                slot.anchor(surface_id),
                program,
                &region,
                &parameter_block,
                None,
            ),
            frame_demand: registered.program.program.frame_demand,
            visual_group: self.visual_group_for_surface(surface_id),
            anchor_scope: EffectAnchorScope::VisualGroup,
            backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
            scene_order: EffectSceneOrder::for_anchor(slot.anchor(surface_id)),
        };
        let changed = self
            .protocol_surface_effects
            .get(&key)
            .and_then(|binding| binding.instance.as_ref())
            != Some(&instance);
        if changed {
            self.protocol_surface_effects
                .get_mut(&key)
                .expect("validated protocol binding must exist")
                .instance = Some(instance);
            self.advance_render_generation_with_scene_effect(
                super::RenderGenerationCause::EffectBinding,
                true,
            );
            self.set_effect_scene_summary(self.resolved_effect_scene().summary);
        }
        true
    }

    pub(in crate::compositor) fn claim_protocol_surface_effect(
        &mut self,
        surface_id: u32,
        slot: SurfaceEffectSlot,
    ) -> Option<u64> {
        let key = SurfaceEffectBindingKey { surface_id, slot };
        let owner_id = self.next_protocol_surface_binding_id.max(1);
        let next = owner_id.checked_add(1)?;
        if !self.surface_effect_binding_owners.claim(key, owner_id) {
            return None;
        }
        self.next_protocol_surface_binding_id = next;
        self.protocol_surface_effects.insert(
            key,
            ProtocolSurfaceEffectBinding {
                owner_id,
                instance: None,
                program_name: None,
                program_generation: None,
                schema_signature: None,
            },
        );
        Some(owner_id)
    }

    pub(in crate::compositor) fn release_protocol_surface_effect(
        &mut self,
        key: SurfaceEffectBindingKey,
        owner_id: u64,
    ) -> bool {
        if !self.surface_effect_binding_owners.release(key, owner_id) {
            return false;
        }
        let removed = self
            .protocol_surface_effects
            .remove(&key)
            .and_then(|binding| binding.instance)
            .is_some();
        if removed {
            self.advance_render_generation_with_scene_effect(
                super::RenderGenerationCause::EffectBinding,
                true,
            );
            self.set_effect_scene_summary(self.resolved_effect_scene().summary);
        }
        true
    }

    pub(in crate::compositor) fn release_protocol_surface_effects_for_surface(
        &mut self,
        surface_id: u32,
    ) {
        let keys = self
            .protocol_surface_effects
            .keys()
            .filter(|key| key.surface_id == surface_id)
            .copied()
            .collect::<Vec<_>>();
        let mut removed_instance = false;
        for key in keys {
            let Some(binding) = self.protocol_surface_effects.remove(&key) else {
                continue;
            };
            let _ = self
                .surface_effect_binding_owners
                .release(key, binding.owner_id);
            removed_instance |= binding.instance.is_some();
        }
        if removed_instance {
            self.advance_render_generation_with_scene_effect(
                super::RenderGenerationCause::EffectBinding,
                true,
            );
            self.set_effect_scene_summary(self.resolved_effect_scene().summary);
        }
    }

    #[allow(dead_code)] // Invoked by internal effect qualification and protocol adapters.
    pub(in crate::compositor) fn clear_internal_surface_effect(&mut self, surface_id: u32) -> bool {
        if self.internal_surface_effects.remove(&surface_id).is_none() {
            return false;
        }
        self.advance_render_generation_with_scene_effect(
            super::RenderGenerationCause::EffectBinding,
            true,
        );
        self.set_effect_scene_summary(self.resolved_effect_scene().summary);
        true
    }

    fn has_existing_background_blur_instance(&self, surface_id: u32) -> bool {
        let program = crate::effects::builtin_background_blur_program_id();
        let anchor = EffectAnchor::BeforeSurface(surface_id);
        self.internal_surface_effects
            .values()
            .chain(
                self.protocol_surface_effects
                    .values()
                    .filter_map(|binding| binding.instance.as_ref()),
            )
            .any(|instance| instance.program == program && instance.anchor == anchor)
    }

    pub(in crate::compositor) fn is_effective_blur_assignment(
        &self,
        assignment: &crate::compositor::blur_assignment::ResolvedBlurAssignment,
    ) -> bool {
        assignment.source == crate::compositor::blur_assignment::BlurAssignmentSource::Client
            || !self.has_existing_background_blur_instance(assignment.target_surface_id)
    }
}

fn effect_semantic_sort_key(instance: &ResolvedEffectInstance) -> (EffectSceneOrder, u64) {
    (instance.scene_order, instance.id.get())
}

fn effect_anchor_surface_id(anchor: EffectAnchor) -> Option<u32> {
    match anchor {
        EffectAnchor::BeforeSurface(surface_id)
        | EffectAnchor::ReplaceSurface(surface_id)
        | EffectAnchor::AfterSurface(surface_id) => Some(surface_id),
        EffectAnchor::OutputPostProcess => None,
    }
}

pub(in crate::compositor) fn map_effect_rect(
    transform: crate::presentation_animation::PresentationGroupTransform,
    rect: EffectRect,
) -> Option<EffectRect> {
    let canonical = PresentationRect::new(
        f64::from(rect.x),
        f64::from(rect.y),
        f64::from(rect.width),
        f64::from(rect.height),
    )?;
    let mapped = transform.map_rect(canonical)?;
    let left = mapped.x().floor();
    let top = mapped.y().floor();
    let right = (mapped.x() + mapped.width()).ceil();
    let bottom = (mapped.y() + mapped.height()).ceil();
    if !left.is_finite() || !top.is_finite() || !right.is_finite() || !bottom.is_finite() {
        return None;
    }
    let left = left.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let top = top.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let right = right.clamp(f64::from(i32::MIN), f64::from(i32::MAX));
    let bottom = bottom.clamp(f64::from(i32::MIN), f64::from(i32::MAX));
    let width = (right - f64::from(left)).max(1.0).min(f64::from(u32::MAX)) as u32;
    let height = (bottom - f64::from(top)).max(1.0).min(f64::from(u32::MAX)) as u32;
    EffectRect::new(left, top, width, height)
}

/// Maps analytic blur coverage through a presentation transform, like
/// `map_effect_region` does for the region. The corner radius keeps its
/// size, as the window corner mask does while a window animates; without
/// this the rounded coverage stays at the canonical rectangle and clips
/// the moved blur into a ghost of its final position.
pub(in crate::compositor) fn map_effect_coverage(
    transform: crate::presentation_animation::PresentationGroupTransform,
    coverage: Option<&EffectCoverage>,
) -> Option<EffectCoverage> {
    let coverage = coverage?;
    let mut mapped = coverage.clone();
    if let Some(rect) = &mut mapped.rounded_rect {
        let canonical = PresentationRect::new(rect.x, rect.y, rect.width, rect.height)?;
        let presented = transform.map_rect(canonical)?;
        rect.x = presented.x();
        rect.y = presented.y();
        rect.width = presented.width();
        rect.height = presented.height();
        rect.radius = rect.radius.min(rect.width / 2.0).min(rect.height / 2.0);
    }
    if let Some(triangle) = &mut mapped.triangle {
        for point in [&mut triangle.a, &mut triangle.b, &mut triangle.c] {
            let (x, y) = transform.map_point((point[0], point[1]));
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            *point = [x, y];
        }
    }
    Some(mapped)
}

pub(in crate::compositor) fn map_effect_region(
    transform: crate::presentation_animation::PresentationGroupTransform,
    region: &EffectRegion,
    fallback_bounds: EffectRect,
) -> EffectRegion {
    if region.rects().is_empty() && !region.is_empty() {
        return map_effect_rect(transform, fallback_bounds)
            .map(EffectRegion::from_rect)
            .unwrap_or_default();
    }
    let mut mapped = EffectRegion::empty();
    mapped.extend_rects(
        region
            .rects()
            .iter()
            .filter_map(|rect| map_effect_rect(transform, *rect)),
    );
    mapped
}

/// During an interactive resize a root is drawn at its committed size,
/// cropped by the preview box (`visual_clip`) and at its render placement.
/// Its blur is placed and cropped the same way; the committed region alone
/// leaves a blur aura at the old size around a shrinking window until the
/// client commits the new one. Returns the offset from the committed origin
/// to the drawn target and the visible part of the surface.
fn visual_aperture_effect_placement(
    surfaces: &[super::RenderableSurface],
    elements: &mut Option<Vec<super::render::RenderSceneElement>>,
    index: usize,
    origin: (i32, i32),
) -> Option<(i32, i32, EffectRect)> {
    surfaces.get(index)?.visual_clip.as_ref()?;
    let element = elements
        .get_or_insert_with(|| super::render::render_scene_elements_for_surfaces(surfaces, 1.0))
        .get(index)?;
    let target = element.target();
    let visible = element.visible_target();
    let clip = EffectRect::new(visible.x(), visible.y(), visible.width(), visible.height())?;
    Some((
        target.x().saturating_sub(origin.0),
        target.y().saturating_sub(origin.1),
        clip,
    ))
}

/// Carries the blur that reaches an edge of a stalled client's content on to
/// the area filled from that edge.
fn extend_effect_over_edge_fill(
    instance: &mut ResolvedEffectInstance,
    elements: Option<&[super::render::RenderSceneElement]>,
    index: usize,
) {
    let Some((content, filled)) = elements
        .and_then(|elements| elements.get(index))
        .and_then(super::render::RenderSceneElement::edge_fill_targets)
        .and_then(|(content, filled)| {
            let rect = |target: super::render::SurfaceTargetRect| {
                EffectRect::new(target.x(), target.y(), target.width(), target.height())
            };
            Some((rect(content)?, rect(filled)?))
        })
    else {
        return;
    };
    let extend = |rect: EffectRect| {
        let start = |at: i32, content: i32, filled: i32| {
            i64::from(if at <= content { at.min(filled) } else { at })
        };
        let end = |at: i32, content: i32, filled: i32| {
            i64::from(if at >= content { at.max(filled) } else { at })
        };
        effect_rect_from_edges(
            start(rect.x, content.x, filled.x),
            start(rect.y, content.y, filled.y),
            end(rect.right(), content.right(), filled.right()),
            end(rect.bottom(), content.bottom(), filled.bottom()),
        )
        .unwrap_or(rect)
    };
    let mut region = EffectRegion::empty();
    region.extend_rects(instance.region.rects().iter().copied().map(extend));
    instance.region = region;
    instance.target_bounds = extend(instance.target_bounds);
    // It outlines the committed size and would cut the extension off.
    instance.coverage = None;
}

fn background_effect_instance_id(surface_id: u32) -> EffectInstanceId {
    EffectInstanceId::new((1_u64 << 63) | (u64::from(surface_id) + 1))
        .expect("background effect instance id is non-zero")
}

/// Bit 63 marks background-blur ids, which only ever use the low 32 bits.
/// Bit 62 without bit 63 is the protocol range, so setting both bits
/// keeps the special-workspace blur clear of every other allocation.
pub(in crate::compositor) fn special_workspace_blur_instance_id() -> EffectInstanceId {
    EffectInstanceId::new((1_u64 << 63) | (1_u64 << 62))
        .expect("special workspace blur instance id is non-zero")
}

pub(in crate::compositor) fn background_effect_output_region(
    region: &BackgroundEffectRegion,
    origin: (i32, i32),
    surface_width: u32,
    surface_height: u32,
) -> EffectRegion {
    let mut rects = Vec::with_capacity(region.ops().len());
    for operation in region.ops() {
        let Some(local) = clipped_background_effect_rect(
            operation.rect().coordinates(),
            surface_width,
            surface_height,
        ) else {
            continue;
        };
        let Some(output) = translate_effect_rect(local, origin) else {
            continue;
        };
        match operation {
            InputRegionOp::Add(_) => rects.push(output),
            InputRegionOp::Subtract(_) => {
                rects = rects
                    .into_iter()
                    .flat_map(|existing| subtract_effect_rect(existing, output))
                    .collect();
            }
        }
    }
    let mut output = EffectRegion::empty();
    output.extend_rects(rects);
    output
}

fn clipped_background_effect_rect(
    (x, y, width, height): (i32, i32, i32, i32),
    surface_width: u32,
    surface_height: u32,
) -> Option<EffectRect> {
    let left = i64::from(x).max(0);
    let top = i64::from(y).max(0);
    let right = i64::from(x)
        .saturating_add(i64::from(width))
        .min(i64::from(surface_width));
    let bottom = i64::from(y)
        .saturating_add(i64::from(height))
        .min(i64::from(surface_height));
    effect_rect_from_edges(left, top, right, bottom)
}

fn translate_effect_rect(rect: EffectRect, origin: (i32, i32)) -> Option<EffectRect> {
    let x = i64::from(origin.0).saturating_add(i64::from(rect.x));
    let y = i64::from(origin.1).saturating_add(i64::from(rect.y));
    let right = x.saturating_add(i64::from(rect.width));
    let bottom = y.saturating_add(i64::from(rect.height));
    effect_rect_from_edges(x, y, right, bottom)
}

fn subtract_effect_rect(source: EffectRect, excluded: EffectRect) -> Vec<EffectRect> {
    let left = i64::from(source.x).max(i64::from(excluded.x));
    let top = i64::from(source.y).max(i64::from(excluded.y));
    let right = i64::from(source.right()).min(i64::from(excluded.right()));
    let bottom = i64::from(source.bottom()).min(i64::from(excluded.bottom()));
    if right <= left || bottom <= top {
        return vec![source];
    }

    [
        effect_rect_from_edges(
            i64::from(source.x),
            i64::from(source.y),
            i64::from(source.right()),
            top,
        ),
        effect_rect_from_edges(
            i64::from(source.x),
            bottom,
            i64::from(source.right()),
            i64::from(source.bottom()),
        ),
        effect_rect_from_edges(i64::from(source.x), top, left, bottom),
        effect_rect_from_edges(right, top, i64::from(source.right()), bottom),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn effect_rect_from_edges(left: i64, top: i64, right: i64, bottom: i64) -> Option<EffectRect> {
    if right <= left || bottom <= top {
        return None;
    }
    let x = i32::try_from(left).ok()?;
    let y = i32::try_from(top).ok()?;
    let width = u32::try_from(right - left).ok()?;
    let height = u32::try_from(bottom - top).ok()?;
    EffectRect::new(x, y, width, height)
}

/// Mixes a composite opacity override into an instance signature. `None`
/// leaves the signature untouched so existing instances keep their identity.
pub(in crate::compositor) fn fold_composite_opacity_signature(
    signature: u64,
    composite_opacity: Option<f32>,
) -> u64 {
    let Some(opacity) = composite_opacity else {
        return signature;
    };
    (signature ^ u64::from(opacity.to_bits())).wrapping_mul(0x1000_0000_01b3)
}

#[allow(dead_code)] // Called by the staged internal assignment API.
/// The signature of a blur whose backdrop is captured over the whole output:
/// the region and coverage only shape its final composite, so they are left
/// out and a resizing window keeps one blurred texture.
pub(in crate::compositor) fn stable_backdrop_effect_signature(
    surface_id: u32,
    anchor: EffectAnchor,
    program: EffectProgramId,
    parameter_block: &EffectParameterBlock,
) -> u64 {
    (internal_effect_signature(
        surface_id,
        anchor,
        program,
        &EffectRegion::empty(),
        parameter_block,
        None,
    ) ^ 0x5354_4142_4c45_0000)
        .wrapping_mul(0x1000_0000_01b3)
}

pub(in crate::compositor) fn internal_effect_signature(
    surface_id: u32,
    anchor: EffectAnchor,
    program: EffectProgramId,
    region: &EffectRegion,
    parameter_block: &EffectParameterBlock,
    coverage: Option<&EffectCoverage>,
) -> u64 {
    let mut signature = 0xcbf2_9ce4_8422_2325_u64;
    for value in [
        u64::from(surface_id),
        program.get(),
        match anchor {
            EffectAnchor::BeforeSurface(id) => u64::from(id),
            EffectAnchor::ReplaceSurface(id) => u64::from(id) ^ (1 << 32),
            EffectAnchor::AfterSurface(id) => u64::from(id) ^ (2 << 32),
            EffectAnchor::OutputPostProcess => u64::MAX,
        },
    ] {
        signature ^= value;
        signature = signature.wrapping_mul(0x1000_0000_01b3);
    }
    for rect in region.rects() {
        for value in [
            rect.x as u64,
            rect.y as u64,
            u64::from(rect.width),
            u64::from(rect.height),
        ] {
            signature ^= value;
            signature = signature.wrapping_mul(0x1000_0000_01b3);
        }
    }
    for value in parameter_block.values() {
        signature ^= u64::from(value.id.get());
        signature = signature.wrapping_mul(0x1000_0000_01b3);
        match value.value {
            EffectUniformValue::Float(value) => signature ^= u64::from(value.to_bits()),
            EffectUniformValue::Vec2(value) => {
                for value in value {
                    signature ^= u64::from(value.to_bits());
                }
            }
            EffectUniformValue::Vec3(value) => {
                for value in value {
                    signature ^= u64::from(value.to_bits());
                }
            }
            EffectUniformValue::Vec4(value) => {
                for value in value {
                    signature ^= u64::from(value.to_bits());
                }
            }
            EffectUniformValue::Int(value) => signature ^= value as u64,
        }
        signature = signature.wrapping_mul(0x1000_0000_01b3);
    }
    hash_effect_coverage(&mut signature, coverage);
    signature
}

/// Fixed-depth blur a surface asked for through its analytic coverage, if any.
/// It replaces the material program for that one instance; every other
/// surface keeps following the global material.
fn coverage_blur_override(coverage: Option<&EffectCoverage>) -> Option<EffectProgramId> {
    coverage
        .filter(|coverage| coverage.is_enabled() && coverage.blur_level > 0)
        .and_then(|coverage| {
            crate::effects::render_graph::launchpad_blur_program_id(coverage.blur_level)
        })
}

/// Gives a blur with a rounded shape the material's global Liquid Glass when it
/// asked for none of its own. Surfaces that request a glass keep theirs, and a
/// blur without a rounded rectangle has nothing to refract along.
fn apply_global_glass(instance: &mut ResolvedEffectInstance, strength: f32) {
    if !(strength > 0.0) {
        return;
    }
    let Some(coverage) = instance.coverage.as_mut() else {
        return;
    };
    if coverage.rounded_rect.is_none() || coverage.liquid_glass > 0.0 {
        return;
    }
    let Some(rect) = coverage.rounded_rect else {
        return;
    };
    // Small shapes such as bar pills read as a bevel under glass, so the
    // strength fades in between 32 and 72 px of the shorter side.
    let short_side = rect.width.min(rect.height);
    let size_fade = ((short_side - 32.0) / 40.0).clamp(0.0, 1.0) as f32;
    let strength = strength.clamp(0.0, 1.0) * size_fade;
    if strength <= 0.0 {
        return;
    }
    coverage.liquid_glass = strength;
    coverage.glass_style =
        crate::effects::LiquidGlassStyle::global_for(rect.radius, rect.width, rect.height);
    // The signature covers the coverage, so the glass must change it too.
    instance.signature =
        (instance.signature ^ u64::from(strength.to_bits())).wrapping_mul(0x1000_0000_01b3);
}

fn hash_effect_coverage(signature: &mut u64, coverage: Option<&EffectCoverage>) {
    let mut hash = |value: u64| {
        *signature ^= value;
        *signature = signature.wrapping_mul(0x1000_0000_01b3);
    };
    let Some(coverage) = coverage.filter(|coverage| coverage.is_enabled()) else {
        hash(0);
        return;
    };
    hash(1);
    hash(coverage.opacity.to_bits());
    hash(u64::from(coverage.blur_level));
    hash(u64::from(coverage.liquid_glass.to_bits()));
    let style = coverage.glass_style;
    for value in [
        style.refraction,
        style.dispersion,
        style.highlight,
        style.bezel,
        style.light_angle,
    ] {
        hash(u64::from(value.to_bits()));
    }
    if let Some(rect) = coverage.rounded_rect {
        hash(1);
        for value in [rect.x, rect.y, rect.width, rect.height, rect.radius] {
            hash(value.to_bits());
        }
    } else {
        hash(0);
    }
    if let Some(triangle) = coverage.triangle {
        hash(1);
        for value in [
            triangle.a[0],
            triangle.a[1],
            triangle.b[0],
            triangle.b[1],
            triangle.c[0],
            triangle.c[1],
        ] {
            hash(value.to_bits());
        }
    } else {
        hash(0);
    }
}

fn scene_signature(generation: u64, instances: &[ResolvedEffectInstance]) -> u64 {
    let mut signature = 0xcbf2_9ce4_8422_2325_u64 ^ generation;
    for instance in instances {
        for value in [
            instance.id.get(),
            instance.program.get(),
            instance.signature,
            match instance.anchor {
                EffectAnchor::BeforeSurface(id)
                | EffectAnchor::ReplaceSurface(id)
                | EffectAnchor::AfterSurface(id) => u64::from(id),
                EffectAnchor::OutputPostProcess => u64::MAX,
            },
            match instance.anchor_scope {
                EffectAnchorScope::Surface => 0,
                EffectAnchorScope::VisualGroup => 1,
            },
            match instance.backdrop_reuse {
                super::EffectBackdropReuse::Exact => 0,
                super::EffectBackdropReuse::PrecomputedWindowCandidate => 1,
                super::EffectBackdropReuse::PrecomputedShellCandidate => 2,
            },
            u64::from(instance.scene_order.group_order),
            u64::from(instance.scene_order.surface_order),
            u64::from(instance.scene_order.phase),
            instance.stable_backdrop_signature.unwrap_or(0),
        ] {
            signature ^= value;
            signature = signature.wrapping_mul(0x1000_0000_01b3);
        }
        for rect in instance.region.rects() {
            for value in [
                rect.x as u64,
                rect.y as u64,
                u64::from(rect.width),
                u64::from(rect.height),
            ] {
                signature ^= value;
                signature = signature.wrapping_mul(0x1000_0000_01b3);
            }
        }
        hash_effect_coverage(&mut signature, instance.coverage.as_ref());
    }
    signature
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::{InputRegionRect, SurfaceInputRegion};
    use crate::effects::{
        EffectInstanceId, EffectParameterBlock, EffectProgramId, EffectRect, EffectRegion,
    };
    use crate::presentation_animation::PresentationGroupTransform;

    fn test_effect_instance(
        id: EffectInstanceId,
        frame_demand: crate::effects::EffectFrameDemand,
        region: EffectRegion,
    ) -> ResolvedEffectInstance {
        let target_bounds = region
            .bounding_rect()
            .expect("test effect region must not be empty");
        ResolvedEffectInstance {
            stable_backdrop_signature: None,
            composite_opacity: None,
            id,
            program: EffectProgramId::new(1).unwrap(),
            anchor: EffectAnchor::OutputPostProcess,
            region,
            target_bounds,
            parameter_block: EffectParameterBlock::default(),
            coverage: None,
            signature: 1,
            frame_demand,
            visual_group: None,
            anchor_scope: EffectAnchorScope::VisualGroup,
            backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
            scene_order: EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess),
        }
    }

    fn assert_cached_effect_demand_matches_resolution(state: &crate::compositor::CompositorState) {
        let resolved = state.resolved_effect_scene();
        assert_eq!(state.effect_scene_summary(), resolved.summary);
        assert_eq!(
            state.effect_frame_demand_snapshot(),
            resolved.frame_demand_snapshot()
        );
    }

    #[test]
    fn presentation_effect_regions_follow_group_scale() {
        let transform = PresentationGroupTransform::new(
            7,
            crate::presentation_animation::TransitionId::new(
                std::num::NonZeroU64::new(5).expect("non-zero transition id"),
            ),
            PresentationRect::new(10.0, 20.0, 100.0, 80.0).expect("canonical group"),
            PresentationRect::new(15.0, 30.0, 200.0, 160.0).expect("presented group"),
            false,
        );
        let region = EffectRegion::from_rect(EffectRect::new(20, 30, 10, 8).unwrap());
        let mapped = map_effect_region(transform, &region, region.bounding_rect().unwrap());
        assert_eq!(mapped.rects(), &[EffectRect::new(35, 50, 20, 16).unwrap()]);
    }

    #[test]
    fn presentation_effect_coverage_follows_group_scale_and_keeps_radius() {
        let transform = PresentationGroupTransform::new(
            7,
            crate::presentation_animation::TransitionId::new(
                std::num::NonZeroU64::new(5).expect("non-zero transition id"),
            ),
            PresentationRect::new(10.0, 20.0, 100.0, 80.0).expect("canonical group"),
            PresentationRect::new(15.0, 30.0, 200.0, 160.0).expect("presented group"),
            false,
        );
        let coverage = EffectCoverage {
            blur_level: 0,
            liquid_glass: 0.0,
            glass_style: Default::default(),
            opacity: 1.0,
            rounded_rect: Some(crate::effects::EffectCoverageRoundedRect {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 80.0,
                radius: 12.0,
            }),
            triangle: None,
        };
        let mapped = map_effect_coverage(transform, Some(&coverage))
            .and_then(|coverage| coverage.rounded_rect)
            .expect("mapped rounded coverage");
        assert_eq!(
            (
                mapped.x,
                mapped.y,
                mapped.width,
                mapped.height,
                mapped.radius
            ),
            (15.0, 30.0, 200.0, 160.0, 12.0)
        );
        assert!(map_effect_coverage(transform, None).is_none());
    }

    #[test]
    fn empty_effect_scene_does_not_require_composition_or_frames() {
        let scene = ResolvedEffectScene::default();
        assert_eq!(scene.summary.visible_instance_count, 0);
        assert!(!scene.summary.requires_composition);
        assert_eq!(scene.summary.continuous_instance_count, 0);
    }

    #[test]
    fn resolved_effect_scene_is_immutable_after_source_state_changes() {
        let region = EffectRegion::from_rect(EffectRect::new(10, 20, 80, 40).unwrap());
        let instance = test_effect_instance(
            EffectInstanceId::new(1).unwrap(),
            crate::effects::EffectFrameDemand::OnDamage,
            region,
        );
        let scene = ResolvedEffectScene::new(7, vec![instance]);
        let mut source_state = scene.instances.clone();
        source_state[0].signature = 99;
        assert_eq!(scene.instances[0].signature, 1);
        assert_eq!(scene.generation, 7);
    }

    #[test]
    fn frame_effect_scene_filters_bindings_to_the_frame_surface_stream() {
        let mut state = crate::compositor::CompositorState::new(None);
        let mut visible = test_effect_instance(
            EffectInstanceId::new(11).unwrap(),
            crate::effects::EffectFrameDemand::OnDamage,
            EffectRegion::from_rect(EffectRect::new(10, 20, 80, 40).unwrap()),
        );
        visible.anchor = EffectAnchor::BeforeSurface(11);
        visible.anchor_scope = EffectAnchorScope::Surface;
        let mut off_path = visible.clone();
        off_path.id = EffectInstanceId::new(22).unwrap();
        off_path.anchor = EffectAnchor::BeforeSurface(22);
        state.internal_surface_effects.insert(11, visible);
        state.internal_surface_effects.insert(22, off_path);

        let selected_surfaces = [test_effect_surface(11)];
        let scene = state.resolved_effect_scene_for_frame_surfaces(&selected_surfaces, &[]);

        assert_eq!(
            scene
                .instances
                .iter()
                .map(|instance| instance.anchor)
                .collect::<Vec<_>>(),
            [EffectAnchor::BeforeSurface(11)],
            "effect bindings execute only when their anchors belong to this frame scene"
        );
        assert_eq!(scene.instances[0].scene_order.surface_order, 0);
    }

    #[test]
    fn workspace_frame_effects_follow_window_presentation_then_translate_and_clip() {
        use crate::compositor::{
            WorkspaceLogicalClip, WorkspacePresentationParticipant, WorkspacePresentationSample,
            WorkspacePresentationTransitionId,
        };
        use crate::presentation_animation::{
            AnimationTime, PresentationGroupTransform, PresentationRect,
            PresentationSampleTimeSource,
        };

        let mut state = crate::compositor::CompositorState::new(None);
        let region = EffectRegion::from_rect(EffectRect::new(150, 20, 100, 40).unwrap());
        let mut effect = test_effect_instance(
            EffectInstanceId::new(31).unwrap(),
            crate::effects::EffectFrameDemand::OnDamage,
            region,
        );
        effect.anchor = EffectAnchor::BeforeSurface(11);
        effect.anchor_scope = EffectAnchorScope::Surface;
        state.internal_surface_effects.insert(11, effect);

        let sampled_at = AnimationTime::from_nanos(15);
        let output_id = crate::core::OutputId::from_raw(1).unwrap();
        let mut ordinary_presentation =
            crate::presentation_animation::PresentationSceneSample::empty_for_output(
                output_id,
                sampled_at,
                PresentationSampleTimeSource::ZeroFallback,
            );
        ordinary_presentation
            .transforms
            .push(PresentationGroupTransform::new(
                11,
                crate::presentation_animation::TransitionId::new(
                    std::num::NonZeroU64::new(2).unwrap(),
                ),
                PresentationRect::new(100.0, 20.0, 100.0, 40.0).unwrap(),
                PresentationRect::new(200.0, 40.0, 200.0, 80.0).unwrap(),
                false,
            ));
        let target_workspace = crate::wm::WorkspaceId::new(2).unwrap();
        let workspace_sample = WorkspacePresentationSample {
            transition_id: WorkspacePresentationTransitionId::new(9),
            sampled_at,
            position: 0.25,
            velocity: 0.0,
            target_position: 1.0,
            target_workspace,
            mathematically_settled: false,
            participants: vec![WorkspacePresentationParticipant {
                workspace: target_workspace,
                workspace_index: 1,
                offset_units: 0.75,
                translation_x: 1440.0,
                translation_y: 0.0,
                logical_cell_clip: WorkspaceLogicalClip {
                    x: 1440.0,
                    y: 0.0,
                    width: 480.0,
                    height: 1080.0,
                },
            }],
            signature: 42,
        };
        let selected_surfaces = [test_effect_surface(11)];
        assert!(
            state
                .active_scene_surfaces()
                .iter()
                .all(|surface| surface.surface_id != 11),
            "the workspace effect anchor is absent from the semantic active scene"
        );
        let selected_owner_roots = [11];
        let workspace_by_owner_root = std::collections::HashMap::from([(11, target_workspace)]);
        let fullscreen_plan = state.fullscreen_composition_plan();
        let lifecycle = state.lifecycle_scene_sample_at(sampled_at);

        let frame_source = FrameEffectSceneInput {
            surfaces: &selected_surfaces,
            popup_surface_ids: &[],
            presentation_owner_roots: &selected_owner_roots,
            workspace_by_owner_root: &workspace_by_owner_root,
            workspace_sample: Some(&workspace_sample),
            special_translations_by_owner_root: None,
            special_workspace_dim: crate::compositor::SpecialWorkspaceDim::default(),
            output_size: (1920, 1080),
        };
        let scene = state.resolved_effect_scene_with_frame_presentation(
            &frame_source,
            &ordinary_presentation,
            &fullscreen_plan,
            &lifecycle,
        );

        assert_eq!(scene.instances.len(), 1);
        assert_eq!(
            scene.instances[0].region.rects(),
            &[EffectRect::new(1740, 40, 180, 80).unwrap()],
            "ordinary presentation is applied before workspace translation and cell clipping"
        );
        assert_eq!(
            scene.instances[0].target_bounds,
            EffectRect::new(1740, 40, 180, 80).unwrap()
        );
        assert_ne!(scene.instances[0].signature, 1);

        let mut next_workspace_sample = workspace_sample.clone();
        next_workspace_sample.position = 0.30;
        next_workspace_sample.signature = 43;
        next_workspace_sample.participants[0].offset_units = 0.70;
        next_workspace_sample.participants[0].translation_x = 1344.0;
        next_workspace_sample.participants[0].logical_cell_clip.x = 1344.0;
        next_workspace_sample.participants[0]
            .logical_cell_clip
            .width = 576.0;
        let next_frame_source = FrameEffectSceneInput {
            workspace_sample: Some(&next_workspace_sample),
            ..frame_source
        };
        let next_scene = state.resolved_effect_scene_with_frame_presentation(
            &next_frame_source,
            &ordinary_presentation,
            &fullscreen_plan,
            &lifecycle,
        );

        assert_ne!(scene.signature, next_scene.signature);
        assert_ne!(
            scene.instances[0].signature,
            next_scene.instances[0].signature
        );
    }

    #[test]
    fn special_workspace_slide_moves_window_effects_with_the_window() {
        use crate::presentation_animation::{AnimationTime, PresentationSampleTimeSource};

        let mut state = crate::compositor::CompositorState::new(None);
        let region = EffectRegion::from_rect(EffectRect::new(150, 20, 100, 40).unwrap());
        let mut effect = test_effect_instance(
            EffectInstanceId::new(31).unwrap(),
            crate::effects::EffectFrameDemand::OnDamage,
            region,
        );
        effect.anchor = EffectAnchor::BeforeSurface(11);
        effect.anchor_scope = EffectAnchorScope::Surface;
        state.internal_surface_effects.insert(11, effect);

        let sampled_at = AnimationTime::from_nanos(15);
        let output_id = crate::core::OutputId::from_raw(1).unwrap();
        let presentation = crate::presentation_animation::PresentationSceneSample::empty_for_output(
            output_id,
            sampled_at,
            PresentationSampleTimeSource::ZeroFallback,
        );
        let surfaces = [test_effect_surface(11)];
        let owner_roots = [11];
        let workspace_by_owner_root = std::collections::HashMap::new();
        let fullscreen_plan = state.fullscreen_composition_plan();
        let lifecycle = state.lifecycle_scene_sample_at(sampled_at);
        let frame_source = FrameEffectSceneInput {
            surfaces: &surfaces,
            popup_surface_ids: &[],
            presentation_owner_roots: &owner_roots,
            workspace_by_owner_root: &workspace_by_owner_root,
            workspace_sample: None,
            special_translations_by_owner_root: None,
            special_workspace_dim: crate::compositor::SpecialWorkspaceDim::default(),
            output_size: (1920, 1080),
        };
        let resting = state.resolved_effect_scene_with_frame_presentation(
            &frame_source,
            &presentation,
            &fullscreen_plan,
            &lifecycle,
        );
        // Leaving the special workspace slides the window to the right.
        let translations = std::collections::HashMap::from([(11, (960.4, -64.6))]);
        let sliding = state.resolved_effect_scene_with_frame_presentation(
            &FrameEffectSceneInput {
                special_translations_by_owner_root: Some(&translations),
                ..frame_source
            },
            &presentation,
            &fullscreen_plan,
            &lifecycle,
        );

        assert_eq!(
            resting.instances[0].region.rects(),
            &[EffectRect::new(150, 20, 100, 40).unwrap()]
        );
        assert_eq!(
            sliding.instances[0].region.rects(),
            &[EffectRect::new(1110, -45, 100, 40).unwrap()]
        );
        assert_eq!(
            sliding.instances[0].target_bounds,
            translate_effect_rect(resting.instances[0].target_bounds, (960, -65)).unwrap()
        );
        assert_ne!(
            resting.instances[0].signature,
            sliding.instances[0].signature
        );
    }

    #[test]
    fn special_workspace_blur_covers_output_after_the_dimmed_groups() {
        use crate::compositor::SpecialWorkspaceDim;

        let mut state = crate::compositor::CompositorState::new(None);
        state.set_background_effect_enabled(true);
        let surfaces = [test_effect_surface(11), test_effect_surface(12)];
        let dim = SpecialWorkspaceDim::new(0.2, Some(12));

        let blur = state
            .special_workspace_blur_instance(dim, &surfaces, &[], (1920, 1080))
            .expect("active dim with regular content beneath yields a blur");
        let (program, parameters, demand) = state.selected_background_blur_material();
        assert_eq!(blur.id, special_workspace_blur_instance_id());
        assert_eq!(blur.program, program);
        assert_eq!(blur.parameter_block, parameters);
        assert_eq!(blur.frame_demand, demand);
        assert_eq!(blur.frame_demand, EffectFrameDemand::OnDamage);
        assert_eq!(blur.anchor, EffectAnchor::AfterSurface(11));
        assert_eq!(blur.anchor_scope, EffectAnchorScope::VisualGroup);
        assert_eq!(
            blur.backdrop_reuse,
            crate::compositor::EffectBackdropReuse::Exact
        );
        assert!(blur.coverage.is_none());
        let full_output = EffectRect::new(0, 0, 1920, 1080).unwrap();
        assert_eq!(blur.region.rects(), &[full_output]);
        assert_eq!(blur.target_bounds, full_output);
        let regular_group = blur
            .visual_group
            .expect("blur belongs to the regular group");
        assert!(
            crate::compositor::CompositorState::visual_group_for_surface_in_groups(
                &surfaces,
                &visual_stack_groups(&surfaces, &[]),
                12,
            )
            .is_some_and(|special| special != regular_group),
            "the special group is a different visual group"
        );
        assert_eq!(
            blur.scene_order.phase, 2,
            "blur sorts as an after-surface pass"
        );
        assert_ne!(
            blur.id,
            background_effect_instance_id(11),
            "special blur ids never collide with per-surface background blur"
        );

        let to_bottom = state
            .special_workspace_blur_instance(
                SpecialWorkspaceDim::new(0.2, None),
                &surfaces,
                &[],
                (1920, 1080),
            )
            .expect("an empty special leaves every surface beneath the dim");
        assert_eq!(to_bottom.anchor, EffectAnchor::AfterSurface(12));
    }

    #[test]
    fn special_workspace_blur_fades_with_the_dim_and_skips_when_faded() {
        use crate::compositor::SpecialWorkspaceDim;

        let mut state = crate::compositor::CompositorState::new(None);
        state.set_background_effect_enabled(true);
        let surfaces = [test_effect_surface(11), test_effect_surface(12)];
        let blur_at = |alpha: f32| {
            state.special_workspace_blur_instance(
                SpecialWorkspaceDim::new(alpha, Some(12)),
                &surfaces,
                &[],
                (1920, 1080),
            )
        };

        let full = blur_at(0.2).expect("full dim yields a blur");
        assert_eq!(full.composite_opacity, Some(1.0));
        let half = blur_at(0.1).expect("half dim yields a blur");
        assert_eq!(half.composite_opacity, Some(0.5));
        assert_ne!(
            half.signature, full.signature,
            "a fade changes the blur signature so its composite is never reused stale"
        );
        assert!(
            blur_at(0.0001).is_none(),
            "a fully faded blur is skipped instead of drawn at zero opacity"
        );
    }

    #[test]
    fn composite_opacity_signature_fold_is_identity_for_none() {
        assert_eq!(fold_composite_opacity_signature(7, None), 7);
        assert_ne!(
            fold_composite_opacity_signature(7, Some(0.5)),
            fold_composite_opacity_signature(7, Some(0.25))
        );
        assert_ne!(fold_composite_opacity_signature(7, Some(0.5)), 7);
    }

    #[test]
    fn special_workspace_blur_requires_active_dim_background_blur_and_known_anchor() {
        use crate::compositor::SpecialWorkspaceDim;

        let mut state = crate::compositor::CompositorState::new(None);
        let surfaces = [test_effect_surface(11), test_effect_surface(12)];
        let active = SpecialWorkspaceDim::new(0.2, Some(12));

        state.set_background_effect_enabled(true);
        assert!(
            state
                .special_workspace_blur_instance(
                    SpecialWorkspaceDim::default(),
                    &surfaces,
                    &[],
                    (1920, 1080),
                )
                .is_none(),
            "an inactive dim draws no blur"
        );
        assert!(
            state
                .special_workspace_blur_instance(
                    SpecialWorkspaceDim::new(0.2, Some(999)),
                    &surfaces,
                    &[],
                    (1920, 1080),
                )
                .is_none(),
            "a dim anchor absent from the frame draws no blur"
        );
        assert!(
            state
                .special_workspace_blur_instance(
                    SpecialWorkspaceDim::new(0.2, Some(11)),
                    &surfaces,
                    &[],
                    (1920, 1080),
                )
                .is_none(),
            "nothing regular precedes the first surface, so there is nothing to blur"
        );

        state.set_background_effect_enabled(false);
        assert!(
            state
                .special_workspace_blur_instance(active, &surfaces, &[], (1920, 1080))
                .is_none(),
            "disabled background effects suppress the special blur"
        );
    }

    #[test]
    fn special_workspace_blur_joins_the_frame_effect_scene_only_while_dimmed() {
        use crate::compositor::SpecialWorkspaceDim;
        use crate::presentation_animation::{AnimationTime, PresentationSampleTimeSource};

        let mut state = crate::compositor::CompositorState::new(None);
        state.set_background_effect_enabled(true);
        let surfaces = [test_effect_surface(11), test_effect_surface(12)];
        let owner_roots = [11, 12];
        let workspace_by_owner_root = std::collections::HashMap::new();
        let sampled_at = AnimationTime::from_nanos(15);
        let presentation = crate::presentation_animation::PresentationSceneSample::empty_for_output(
            crate::core::OutputId::from_raw(1).unwrap(),
            sampled_at,
            PresentationSampleTimeSource::ZeroFallback,
        );
        let fullscreen_plan = state.fullscreen_composition_plan();
        let lifecycle = state.lifecycle_scene_sample_at(sampled_at);
        let frame_source = |special_workspace_dim| FrameEffectSceneInput {
            surfaces: &surfaces,
            popup_surface_ids: &[],
            presentation_owner_roots: &owner_roots,
            workspace_by_owner_root: &workspace_by_owner_root,
            workspace_sample: None,
            special_translations_by_owner_root: None,
            special_workspace_dim,
            output_size: (1920, 1080),
        };

        let undimmed = state.resolved_effect_scene_with_frame_presentation(
            &frame_source(SpecialWorkspaceDim::default()),
            &presentation,
            &fullscreen_plan,
            &lifecycle,
        );
        assert!(
            undimmed
                .instances
                .iter()
                .all(|instance| instance.id != special_workspace_blur_instance_id())
        );

        let dimmed = state.resolved_effect_scene_with_frame_presentation(
            &frame_source(SpecialWorkspaceDim::new(0.2, Some(12))),
            &presentation,
            &fullscreen_plan,
            &lifecycle,
        );
        assert_eq!(
            dimmed
                .instances
                .iter()
                .filter(|instance| instance.id == special_workspace_blur_instance_id())
                .count(),
            1
        );
        assert_ne!(dimmed.signature, undimmed.signature);
    }

    #[test]
    fn resize_preview_crops_window_blur_to_the_visible_surface() {
        use crate::compositor::render::{SurfaceTargetRect, SurfaceVisualAperture};
        let origin = (10, 20);
        let mut surface = test_effect_surface(7);
        let mut elements = None;
        // Without a preview box the blur keeps its committed placement.
        assert_eq!(
            visual_aperture_effect_placement(
                std::slice::from_ref(&surface),
                &mut elements,
                0,
                origin
            ),
            None
        );
        // Shrinking: the 80x40 committed buffer is cropped to a 50x30 box.
        // An absolute root's aperture is in output space.
        surface.visual_clip = Some(SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(
            10, 20, 50, 30,
        )));
        let mut elements = None;
        let (dx, dy, clip) = visual_aperture_effect_placement(
            std::slice::from_ref(&surface),
            &mut elements,
            0,
            origin,
        )
        .expect("preview placement");
        assert_eq!((dx, dy), (0, 0));
        assert_eq!(clip, EffectRect::new(10, 20, 50, 30).unwrap());
        let region = EffectRegion::from_rect(EffectRect::new(10, 20, 80, 40).unwrap());
        let mut instance = test_effect_instance(
            EffectInstanceId::new(1).unwrap(),
            crate::effects::EffectFrameDemand::OnDamage,
            region,
        );
        crate::compositor::state::translate_and_clip_effect_instance(&mut instance, dx, dy, clip);
        assert_eq!(instance.region.rects(), &[clip]);
        assert_eq!(instance.target_bounds, clip);
    }

    #[test]
    fn window_blur_reaches_over_the_area_filled_for_a_stalled_client() {
        use crate::compositor::render::{SurfaceTargetRect, SurfaceVisualAperture};
        let mut surface = test_effect_surface(7);
        // The 80x40 content grew to the right and the bottom.
        surface.visual_clip = Some(
            SurfaceVisualAperture::for_root_window_preview(
                (10, 20),
                surface.buffer_size(),
                (0, 0, 0, 0),
                SurfaceTargetRect::new(10, 20, 100, 60),
            )
            .with_edge_fill(0, 0),
        );
        let elements = Some(super::super::render::render_scene_elements_for_surfaces(
            std::slice::from_ref(&surface),
            1.0,
        ));
        let extended = |rect: EffectRect| {
            let mut instance = test_effect_instance(
                EffectInstanceId::new(1).unwrap(),
                crate::effects::EffectFrameDemand::OnDamage,
                EffectRegion::from_rect(rect),
            );
            extend_effect_over_edge_fill(&mut instance, elements.as_deref(), 0);
            instance.region.rects().to_vec()
        };
        assert_eq!(
            extended(EffectRect::new(10, 20, 80, 40).unwrap()),
            [EffectRect::new(10, 20, 100, 60).unwrap()]
        );
        // A blurred sidebar only follows the edges it touches.
        assert_eq!(
            extended(EffectRect::new(10, 20, 30, 40).unwrap()),
            [EffectRect::new(10, 20, 30, 60).unwrap()]
        );
    }

    fn test_effect_surface(surface_id: u32) -> crate::compositor::RenderableSurface {
        use crate::compositor::{
            RenderableSurface, RenderableSurfaceDamage, SurfaceCommitSequence, SurfacePlacement,
            SurfaceRenderBackend,
        };
        use crate::render_backend::buffer::{
            BufferIdAllocator, BufferSize, CommittedSurfaceBuffer,
        };
        use wayland_server::protocol::wl_output;

        let size = BufferSize::new(80, 40).unwrap();
        RenderableSurface {
            alpha_multiplier: u32::MAX,
            surface_id,
            x: 0,
            y: 0,
            width: 80,
            height: 40,
            placement: SurfacePlacement::absolute_root_at(10, 20),
            render_backend: SurfaceRenderBackend::NativeWayland,
            render_placement: None,
            visual_clip: None,
            render_target_size: None,
            content_uv_extent: None,
            generation: 1,
            commit_sequence: SurfaceCommitSequence::initial(),
            buffer: CommittedSurfaceBuffer::shm_snapshot(
                BufferIdAllocator::default().allocate().unwrap(),
                size,
                vec![0; 80 * 40],
            ),
            viewport_source: None,
            viewport_destination: None,
            buffer_scale: 1,
            buffer_transform: wl_output::Transform::Normal,
            damage: RenderableSurfaceDamage::Full,
        }
    }

    fn register_test_desktop_window(
        state: &mut crate::compositor::CompositorState,
        root_surface_id: u32,
    ) {
        let window_id = crate::core::WindowId::new(
            std::num::NonZeroU64::new(u64::from(root_surface_id)).unwrap(),
        );
        state.desktop_windows.insert(
            window_id,
            crate::compositor::desktop_window::DesktopWindow::new_xdg(window_id, root_surface_id),
        );
        state
            .window_by_root_surface
            .insert(root_surface_id, window_id);
    }

    fn precomputed_window_blur_at(surface_id: u32, rect: EffectRect) -> ResolvedEffectInstance {
        let mut instance = test_effect_instance(
            EffectInstanceId::new(u64::from(surface_id)).unwrap(),
            crate::effects::EffectFrameDemand::OnDamage,
            EffectRegion::from_rect(rect),
        );
        instance.anchor = EffectAnchor::BeforeSurface(surface_id);
        instance.anchor_scope = EffectAnchorScope::Surface;
        instance.backdrop_reuse =
            crate::compositor::EffectBackdropReuse::PrecomputedWindowCandidate;
        instance
    }

    #[test]
    fn precomputed_window_blur_stays_shared_without_overlapping_lower_window() {
        let mut state = crate::compositor::CompositorState::new(None);
        register_test_desktop_window(&mut state, 1);
        register_test_desktop_window(&mut state, 2);
        let surfaces = [test_effect_surface(1), test_effect_surface(2)];
        let origins = [(0, 0), (200, 0)];
        let mut instances = vec![
            precomputed_window_blur_at(1, EffectRect::new(0, 0, 80, 40).unwrap()),
            precomputed_window_blur_at(2, EffectRect::new(200, 0, 80, 40).unwrap()),
        ];

        state.demote_precomputed_backdrops_under_lower_windows(&surfaces, &origins, &mut instances);

        assert!(
            instances.iter().all(|instance| instance.backdrop_reuse
                == crate::compositor::EffectBackdropReuse::PrecomputedWindowCandidate),
            "non-overlapping windows keep the shared precomputed backdrop"
        );
    }

    #[test]
    fn precomputed_window_blur_falls_back_to_exact_over_overlapping_lower_window() {
        let mut state = crate::compositor::CompositorState::new(None);
        register_test_desktop_window(&mut state, 1);
        register_test_desktop_window(&mut state, 2);
        // Bottom-to-top: window 2 is below window 1 and overlaps its blur region.
        let surfaces = [test_effect_surface(2), test_effect_surface(1)];
        let origins = [(0, 0), (20, 10)];
        let mut instances = vec![
            precomputed_window_blur_at(2, EffectRect::new(0, 0, 80, 40).unwrap()),
            precomputed_window_blur_at(1, EffectRect::new(20, 10, 80, 40).unwrap()),
        ];

        state.demote_precomputed_backdrops_under_lower_windows(&surfaces, &origins, &mut instances);

        let upper = instances
            .iter()
            .find(|instance| instance.anchor == EffectAnchor::BeforeSurface(1))
            .unwrap();
        let lower = instances
            .iter()
            .find(|instance| instance.anchor == EffectAnchor::BeforeSurface(2))
            .unwrap();
        assert_eq!(
            upper.backdrop_reuse,
            crate::compositor::EffectBackdropReuse::Exact
        );
        assert_eq!(
            lower.backdrop_reuse,
            crate::compositor::EffectBackdropReuse::PrecomputedWindowCandidate
        );
    }

    #[test]
    fn precomputed_window_blur_ignores_lower_layer_surfaces() {
        let mut state = crate::compositor::CompositorState::new(None);
        register_test_desktop_window(&mut state, 1);
        // Surface 5 is a layer-shell style surface: no desktop window owns it.
        let surfaces = [test_effect_surface(5), test_effect_surface(1)];
        let origins = [(0, 0), (0, 0)];
        let mut instances = vec![precomputed_window_blur_at(
            1,
            EffectRect::new(0, 0, 80, 40).unwrap(),
        )];

        state.demote_precomputed_backdrops_under_lower_windows(&surfaces, &origins, &mut instances);

        assert_eq!(
            instances[0].backdrop_reuse,
            crate::compositor::EffectBackdropReuse::PrecomputedWindowCandidate
        );
    }

    #[test]
    fn continuous_demand_is_localized_to_visible_instances() {
        let region = EffectRegion::from_rect(EffectRect::new(10, 20, 80, 40).unwrap());
        let instance = test_effect_instance(
            EffectInstanceId::new(1).unwrap(),
            crate::effects::EffectFrameDemand::Continuous,
            region,
        );
        let demand = EffectFrameDemandSnapshot::from_visible_instances([instance]);
        assert!(demand.continuous_visible);
        assert!(demand.dirty_region.contains_point(10, 20));
    }

    #[test]
    fn static_effect_demand_reuses_the_published_summary() {
        let mut state = crate::compositor::CompositorState::new(None);
        let program = EffectProgramId::new(1).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap());
        for surface_id in 1..=20 {
            assert!(state.set_internal_surface_effect_with_parameters(
                surface_id,
                EffectAnchor::BeforeSurface(surface_id),
                program,
                region.clone(),
                EffectParameterBlock::default(),
                crate::effects::EffectFrameDemand::OnDamage,
            ));
        }

        let resolved_before = resolved_effect_scene_call_count_for_test();
        assert_eq!(
            state.effect_frame_demand_snapshot(),
            EffectFrameDemandSnapshot::default()
        );
        assert_eq!(
            resolved_effect_scene_call_count_for_test(),
            resolved_before,
            "static effects must not rebuild the effect scene to answer frame demand"
        );
    }

    #[test]
    fn continuous_effect_demand_keeps_its_current_dirty_region() {
        let mut state = crate::compositor::CompositorState::new(None);
        let program = EffectProgramId::new(1).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap());
        assert!(state.set_internal_surface_effect_with_parameters(
            42,
            EffectAnchor::BeforeSurface(42),
            program,
            region,
            EffectParameterBlock::default(),
            crate::effects::EffectFrameDemand::Continuous,
        ));

        let resolved_before = resolved_effect_scene_call_count_for_test();
        let demand = state.effect_frame_demand_snapshot();
        assert!(demand.continuous_visible);
        assert!(demand.dirty_region.contains_point(100, 80));
        assert_eq!(
            resolved_effect_scene_call_count_for_test(),
            resolved_before.saturating_add(1),
            "continuous effects retain live scene resolution for damage"
        );
    }

    #[test]
    fn published_effect_demand_tracks_registration_removal_and_background_toggle() {
        let mut state = crate::compositor::CompositorState::new(None);
        let program = EffectProgramId::new(1).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap());
        assert_cached_effect_demand_matches_resolution(&state);

        for surface_id in 1..=20 {
            assert!(state.set_internal_surface_effect_with_parameters(
                surface_id,
                EffectAnchor::BeforeSurface(surface_id),
                program,
                region.clone(),
                EffectParameterBlock::default(),
                crate::effects::EffectFrameDemand::OnDamage,
            ));
            assert_cached_effect_demand_matches_resolution(&state);
        }
        assert_eq!(state.effect_scene_summary().visible_instance_count, 20);
        assert_eq!(
            state.effect_frame_demand_snapshot(),
            EffectFrameDemandSnapshot::default()
        );

        assert!(state.set_internal_surface_effect_with_parameters(
            1,
            EffectAnchor::BeforeSurface(1),
            program,
            region.clone(),
            EffectParameterBlock::default(),
            crate::effects::EffectFrameDemand::Continuous,
        ));
        assert_cached_effect_demand_matches_resolution(&state);
        assert!(state.effect_frame_demand_snapshot().continuous_visible);

        assert!(state.set_internal_surface_effect_with_parameters(
            1,
            EffectAnchor::BeforeSurface(1),
            program,
            region.clone(),
            EffectParameterBlock::default(),
            crate::effects::EffectFrameDemand::OnDamage,
        ));
        assert_cached_effect_demand_matches_resolution(&state);

        assert!(state.clear_internal_surface_effect(1));
        assert_cached_effect_demand_matches_resolution(&state);
        for surface_id in 2..=20 {
            assert!(state.clear_internal_surface_effect(surface_id));
            assert_cached_effect_demand_matches_resolution(&state);
        }

        state.set_background_effect_enabled(true);
        assert_cached_effect_demand_matches_resolution(&state);
        state.set_background_effect_enabled(false);
        assert_cached_effect_demand_matches_resolution(&state);
    }

    #[test]
    fn destroying_an_internal_effect_anchor_refreshes_the_published_summary() {
        let mut state = crate::compositor::CompositorState::new(None);
        let region = EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap());
        assert!(state.set_internal_surface_effect_with_parameters(
            42,
            EffectAnchor::BeforeSurface(42),
            EffectProgramId::new(1).unwrap(),
            region,
            EffectParameterBlock::default(),
            crate::effects::EffectFrameDemand::Continuous,
        ));
        assert_eq!(state.effect_scene_summary().continuous_instance_count, 1);

        state.teardown_surface_resource(
            42,
            crate::compositor::SurfaceTeardownReason::ExplicitDestroy,
        );

        assert_cached_effect_demand_matches_resolution(&state);
        assert_eq!(state.effect_scene_summary(), EffectSceneSummary::default());
        assert_eq!(
            state.effect_frame_demand_snapshot(),
            EffectFrameDemandSnapshot::default()
        );
    }

    #[test]
    fn coverage_blur_level_selects_a_fixed_depth_program() {
        let shaped = |blur_level| EffectCoverage {
            rounded_rect: Some(crate::effects::EffectCoverageRoundedRect {
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
                radius: 4.0,
            }),
            blur_level,
            ..EffectCoverage::default()
        };
        assert_eq!(coverage_blur_override(None), None);
        assert_eq!(coverage_blur_override(Some(&shaped(0))), None);
        assert_eq!(
            coverage_blur_override(Some(&shaped(3))),
            crate::effects::render_graph::launchpad_blur_program_id(3)
        );
        // A level without a shape is not a coverage at all.
        let shapeless = EffectCoverage {
            blur_level: 3,
            liquid_glass: 0.0,
            glass_style: Default::default(),
            ..EffectCoverage::default()
        };
        assert_eq!(coverage_blur_override(Some(&shapeless)), None);
        // The instance signature follows the level so a change re-renders.
        let (mut first, mut second) = (0xcbf2_9ce4_8422_2325, 0xcbf2_9ce4_8422_2325);
        hash_effect_coverage(&mut first, Some(&shaped(0)));
        hash_effect_coverage(&mut second, Some(&shaped(3)));
        assert_ne!(first, second);
    }

    #[test]
    fn changing_effect_scene_changes_its_render_identity() {
        let first_region = EffectRegion::from_rect(EffectRect::new(10, 20, 80, 40).unwrap());
        let second_region = EffectRegion::from_rect(EffectRect::new(20, 20, 80, 40).unwrap());
        let first = ResolvedEffectScene::new(
            1,
            vec![test_effect_instance(
                EffectInstanceId::new(1).unwrap(),
                crate::effects::EffectFrameDemand::OnDamage,
                first_region,
            )],
        );
        let second = ResolvedEffectScene::new(
            1,
            vec![test_effect_instance(
                EffectInstanceId::new(1).unwrap(),
                crate::effects::EffectFrameDemand::OnDamage,
                second_region,
            )],
        );
        assert_ne!(first.signature, second.signature);
    }

    #[test]
    fn analytic_coverage_alone_changes_semantic_effect_and_scene_identity() {
        let region = EffectRegion::from_rect(EffectRect::new(10, 20, 80, 40).unwrap());
        let parameters = EffectParameterBlock::default();
        let base_coverage = EffectCoverage {
            blur_level: 0,
            liquid_glass: 0.0,
            glass_style: Default::default(),
            opacity: 1.0,
            rounded_rect: Some(crate::effects::EffectCoverageRoundedRect {
                x: 10.25,
                y: 20.5,
                width: 72.0,
                height: 34.0,
                radius: 17.0,
            }),
            triangle: Some(crate::effects::EffectCoverageTriangle {
                a: [38.0, 50.0],
                b: [50.0, 50.0],
                c: [44.0, 58.0],
            }),
        };
        let variants = [
            EffectCoverage {
                blur_level: 0,
                liquid_glass: 0.0,
                glass_style: Default::default(),
                opacity: 1.0,
                rounded_rect: Some(crate::effects::EffectCoverageRoundedRect {
                    radius: 16.0,
                    ..base_coverage.rounded_rect.unwrap()
                }),
                ..base_coverage.clone()
            },
            EffectCoverage {
                blur_level: 0,
                liquid_glass: 0.0,
                glass_style: Default::default(),
                opacity: 1.0,
                rounded_rect: Some(crate::effects::EffectCoverageRoundedRect {
                    x: 10.5,
                    ..base_coverage.rounded_rect.unwrap()
                }),
                ..base_coverage.clone()
            },
            EffectCoverage {
                blur_level: 0,
                liquid_glass: 0.0,
                glass_style: Default::default(),
                opacity: 1.0,
                triangle: Some(crate::effects::EffectCoverageTriangle {
                    c: [44.0, 59.0],
                    ..base_coverage.triangle.unwrap()
                }),
                ..base_coverage.clone()
            },
            EffectCoverage {
                blur_level: 0,
                liquid_glass: 0.0,
                glass_style: Default::default(),
                opacity: 1.0,
                triangle: None,
                ..base_coverage.clone()
            },
            // Switching Liquid Glass on or changing its strength re-renders.
            EffectCoverage {
                liquid_glass: 0.5,
                glass_style: Default::default(),
                ..base_coverage.clone()
            },
        ];
        let base_instance_signature = internal_effect_signature(
            1,
            EffectAnchor::BeforeSurface(1),
            EffectProgramId::new(1).unwrap(),
            &region,
            &parameters,
            Some(&base_coverage),
        );
        let base_scene = ResolvedEffectScene::new(
            1,
            vec![ResolvedEffectInstance {
                composite_opacity: None,
                coverage: Some(base_coverage.clone()),
                signature: base_instance_signature,
                ..test_effect_instance(
                    EffectInstanceId::new(1).unwrap(),
                    crate::effects::EffectFrameDemand::OnDamage,
                    region.clone(),
                )
            }],
        );
        let identical_scene = ResolvedEffectScene::new(
            1,
            vec![ResolvedEffectInstance {
                composite_opacity: None,
                coverage: Some(base_coverage.clone()),
                signature: base_instance_signature,
                ..test_effect_instance(
                    EffectInstanceId::new(1).unwrap(),
                    crate::effects::EffectFrameDemand::OnDamage,
                    region.clone(),
                )
            }],
        );
        assert_eq!(base_scene.signature, identical_scene.signature);

        for coverage in variants {
            let signature = internal_effect_signature(
                1,
                EffectAnchor::BeforeSurface(1),
                EffectProgramId::new(1).unwrap(),
                &region,
                &parameters,
                Some(&coverage),
            );
            let scene = ResolvedEffectScene::new(
                1,
                vec![ResolvedEffectInstance {
                    composite_opacity: None,
                    coverage: Some(coverage),
                    signature,
                    ..test_effect_instance(
                        EffectInstanceId::new(1).unwrap(),
                        crate::effects::EffectFrameDemand::OnDamage,
                        region.clone(),
                    )
                }],
            );
            assert_ne!(base_instance_signature, signature);
            assert_ne!(base_scene.signature, scene.signature);
        }
    }

    #[test]
    fn internal_surface_effect_binding_updates_scene_summary_generation_and_damage() {
        let mut state = crate::compositor::CompositorState::new(None);
        let program = crate::effects::EffectProgramId::new(1).unwrap();
        let first_region = EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap());
        let second_region = EffectRegion::from_rect(EffectRect::new(120, 80, 320, 180).unwrap());
        let initial_generation = state.scene_render_generation;

        assert!(state.set_internal_surface_effect(
            42,
            EffectAnchor::BeforeSurface(42),
            program,
            first_region.clone(),
        ));
        assert_eq!(state.effect_scene_summary().visible_instance_count, 1);
        assert!(state.effect_scene_summary().requires_composition);
        assert!(state.scene_render_generation > initial_generation);
        assert_eq!(
            crate::compositor::direct_scanout_scene_rejection_for_effects(
                state.effect_scene_summary()
            ),
            Some(crate::compositor::DirectScanoutSceneRejection::EffectRequiresComposition)
        );

        let first_scene = state.resolved_effect_scene();
        assert_eq!(first_scene.instances.len(), 1);
        assert_eq!(first_scene.instances[0].program, program);
        assert_eq!(
            first_scene.instances[0].anchor,
            EffectAnchor::BeforeSurface(42)
        );

        assert!(state.set_internal_surface_effect(
            42,
            EffectAnchor::BeforeSurface(42),
            program,
            second_region.clone(),
        ));
        let second_scene = state.resolved_effect_scene();
        assert_ne!(first_scene.signature, second_scene.signature);
        let transition = crate::effects::effect_transition_damage(
            &first_scene.instances[0].region,
            &second_scene.instances[0].region,
        );
        assert!(transition.contains_point(100, 80));
        assert!(transition.contains_point(120, 80));

        assert!(state.clear_internal_surface_effect(42));
        assert!(state.resolved_effect_scene().is_empty());
        assert_eq!(state.effect_scene_summary(), EffectSceneSummary::default());
        assert_eq!(
            crate::compositor::direct_scanout_scene_rejection_for_effects(
                state.effect_scene_summary()
            ),
            None
        );
    }

    #[test]
    fn blur_status_effectiveness_uses_scene_suppression_predicate() {
        let mut state = crate::compositor::CompositorState::new(None);
        let region = EffectRegion::from_rect(EffectRect::new(10, 20, 80, 40).unwrap());
        let synthesized = crate::compositor::blur_assignment::ResolvedBlurAssignment {
            source: crate::compositor::blur_assignment::BlurAssignmentSource::WaylandAuto,
            anchor_scope: EffectAnchorScope::VisualGroup,
            target_surface_id: 42,
            region: region.clone(),
        };
        let client = crate::compositor::blur_assignment::ResolvedBlurAssignment {
            source: crate::compositor::blur_assignment::BlurAssignmentSource::Client,
            anchor_scope: EffectAnchorScope::Surface,
            target_surface_id: 42,
            region: region.clone(),
        };

        assert!(state.is_effective_blur_assignment(&synthesized));
        assert!(state.set_internal_surface_effect(
            42,
            EffectAnchor::BeforeSurface(42),
            crate::effects::builtin_background_blur_program_id(),
            region,
        ));
        assert!(!state.is_effective_blur_assignment(&synthesized));
        assert!(state.is_effective_blur_assignment(&client));
    }

    #[test]
    #[ignore = "manual CPU measurement"]
    fn profile_fullscreen_blur() {
        let state = crate::compositor::CompositorState::new(None);
        let surface = test_effect_surface(11);
        let data = SurfaceData::new(11);
        for requested in [false, true] {
            if requested {
                data.apply_background_effect_change(Some(
                    BackgroundEffectRegion::from_surface_input_region(SurfaceInputRegion::Custom(
                        vec![InputRegionOp::Add(
                            InputRegionRect::new(0, 0, 10, 10).unwrap(),
                        )],
                    )),
                ));
            }
            let start = std::time::Instant::now();
            for _ in 0..100_000 {
                let root = state.root_surface_id_for_surface(surface.surface_id);
                std::hint::black_box(state.blur_assignment_for_surface(
                    &surface,
                    &data,
                    root,
                    (0, 0),
                ));
            }
            eprintln!("blur requested={requested} {:?}", start.elapsed());
        }
    }

    #[test]
    fn background_effect_regions_are_clipped_translated_and_subtracted() {
        let region =
            BackgroundEffectRegion::from_surface_input_region(SurfaceInputRegion::Custom(vec![
                InputRegionOp::Add(InputRegionRect::new(0, 0, 10, 10).unwrap()),
                InputRegionOp::Subtract(InputRegionRect::new(4, 3, 2, 2).unwrap()),
            ]));
        let output = background_effect_output_region(&region, (100, 50), 8, 8);

        assert!(output.contains_point(100, 50));
        assert!(output.contains_point(107, 57));
        assert!(
            !output.contains_point(104, 53),
            "rects={:?}",
            output.rects()
        );
        assert!(!output.contains_point(105, 54));
        assert!(!output.contains_point(108, 58));
    }

    #[test]
    fn surface_slots_have_typed_anchor_semantics() {
        assert_eq!(
            SurfaceEffectSlot::parse("background"),
            Some(SurfaceEffectSlot::Background)
        );
        assert_eq!(
            SurfaceEffectSlot::parse("content"),
            Some(SurfaceEffectSlot::Content)
        );
        assert_eq!(
            SurfaceEffectSlot::parse("foreground"),
            Some(SurfaceEffectSlot::Foreground)
        );
        assert_eq!(SurfaceEffectSlot::parse("output"), None);
        assert_eq!(SurfaceEffectSlot::parse("unknown"), None);
        assert_eq!(
            SurfaceEffectSlot::Background.anchor(42),
            EffectAnchor::BeforeSurface(42)
        );
        assert_eq!(
            SurfaceEffectSlot::Content.anchor(42),
            EffectAnchor::ReplaceSurface(42)
        );
        assert_eq!(
            SurfaceEffectSlot::Foreground.anchor(42),
            EffectAnchor::AfterSurface(42)
        );
    }

    #[test]
    fn disabled_bindings_claim_slots_and_stale_destroy_cannot_remove_replacement() {
        let key = SurfaceEffectBindingKey {
            surface_id: 42,
            slot: SurfaceEffectSlot::Background,
        };
        let mut owners = SurfaceEffectBindingOwners::default();

        assert!(owners.claim(key, 1));
        assert!(!owners.claim(key, 2));
        assert!(owners.owns(key, 1));
        assert!(!owners.release(key, 2));
        assert!(owners.owns(key, 1));
        assert!(owners.release(key, 1));
        assert!(!owners.owns(key, 1));
        assert!(owners.claim(key, 2));
        assert!(!owners.release(key, 1));
        assert!(owners.owns(key, 2));
    }

    #[test]
    fn surface_destruction_releases_every_owned_slot_once() {
        let mut state = crate::compositor::CompositorState::new(None);
        let background = SurfaceEffectBindingKey {
            surface_id: 42,
            slot: SurfaceEffectSlot::Background,
        };
        let foreground = SurfaceEffectBindingKey {
            surface_id: 42,
            slot: SurfaceEffectSlot::Foreground,
        };
        let background_owner = state
            .claim_protocol_surface_effect(42, SurfaceEffectSlot::Background)
            .unwrap();
        let foreground_owner = state
            .claim_protocol_surface_effect(42, SurfaceEffectSlot::Foreground)
            .unwrap();

        state.release_protocol_surface_effects_for_surface(42);

        assert!(
            !state
                .surface_effect_binding_owners
                .owns(background, background_owner)
        );
        assert!(
            !state
                .surface_effect_binding_owners
                .owns(foreground, foreground_owner)
        );
        assert!(
            state
                .claim_protocol_surface_effect(42, SurfaceEffectSlot::Background)
                .is_some()
        );
        state.release_protocol_surface_effects_for_surface(42);
        assert!(
            state
                .claim_protocol_surface_effect(42, SurfaceEffectSlot::Background)
                .is_some()
        );
    }

    #[test]
    fn semantic_effect_order_ignores_creation_order_and_preserves_slot_phase() {
        let region = EffectRegion::from_rect(EffectRect::new(0, 0, 10, 10).unwrap());
        let mut foreground = test_effect_instance(
            EffectInstanceId::new(30).unwrap(),
            crate::effects::EffectFrameDemand::OnDamage,
            region.clone(),
        );
        foreground.anchor = EffectAnchor::AfterSurface(20);
        foreground.visual_group = VisualGroupId::new(2);
        foreground.scene_order = EffectSceneOrder {
            group_order: 2,
            surface_order: 0,
            phase: 2,
        };
        let mut background = test_effect_instance(
            EffectInstanceId::new(20).unwrap(),
            crate::effects::EffectFrameDemand::OnDamage,
            region.clone(),
        );
        background.anchor = EffectAnchor::BeforeSurface(10);
        background.visual_group = VisualGroupId::new(1);
        background.scene_order = EffectSceneOrder {
            group_order: 1,
            surface_order: 0,
            phase: 0,
        };
        let mut content = test_effect_instance(
            EffectInstanceId::new(10).unwrap(),
            crate::effects::EffectFrameDemand::OnDamage,
            region,
        );
        content.anchor = EffectAnchor::ReplaceSurface(10);
        content.visual_group = VisualGroupId::new(1);
        content.scene_order = EffectSceneOrder {
            group_order: 1,
            surface_order: 0,
            phase: 1,
        };

        let scene = ResolvedEffectScene::new(1, vec![foreground, content, background]);
        let order = scene
            .instances
            .iter()
            .map(|instance| instance.id.get())
            .collect::<Vec<_>>();
        assert_eq!(order, vec![20, 10, 30]);
    }

    #[test]
    fn global_glass_reaches_rounded_blurs_that_ask_for_none() {
        let region = EffectRegion::from_rect(EffectRect::new(0, 0, 200, 100).unwrap());
        let rounded = |glass: f32| EffectCoverage {
            rounded_rect: Some(crate::effects::EffectCoverageRoundedRect {
                x: 0.0,
                y: 0.0,
                width: 200.0,
                height: 100.0,
                radius: 20.0,
            }),
            liquid_glass: glass,
            ..EffectCoverage::default()
        };
        let instance = |coverage: Option<EffectCoverage>| ResolvedEffectInstance {
            coverage,
            ..test_effect_instance(
                EffectInstanceId::new(1).unwrap(),
                crate::effects::EffectFrameDemand::OnDamage,
                region.clone(),
            )
        };

        // A rounded blur with no glass of its own gets the global one.
        let mut plain = instance(Some(rounded(0.0)));
        let before = plain.signature;
        apply_global_glass(&mut plain, 0.8);
        let coverage = plain.coverage.as_ref().unwrap();
        assert_eq!(coverage.glass_strength(), 0.8);
        assert_eq!(
            coverage.glass_style,
            crate::effects::LiquidGlassStyle::global_for(20.0, 200.0, 100.0)
        );
        assert_ne!(plain.signature, before);

        // A surface that asked for a glass keeps it.
        let mut own = instance(Some(rounded(0.3)));
        apply_global_glass(&mut own, 0.8);
        assert_eq!(own.coverage.as_ref().unwrap().glass_strength(), 0.3);

        // A small pill gets no glass, a mid-size shape a faded one.
        let mut pill = instance(Some(EffectCoverage {
            rounded_rect: Some(crate::effects::EffectCoverageRoundedRect {
                x: 0.0,
                y: 0.0,
                width: 120.0,
                height: 30.0,
                radius: 15.0,
            }),
            ..EffectCoverage::default()
        }));
        apply_global_glass(&mut pill, 0.8);
        assert_eq!(pill.coverage.as_ref().unwrap().liquid_glass, 0.0);

        // Nothing to refract along without a rounded rectangle or any strength.
        let mut shapeless = instance(Some(EffectCoverage::default()));
        apply_global_glass(&mut shapeless, 0.8);
        assert_eq!(shapeless.coverage.as_ref().unwrap().liquid_glass, 0.0);
        let mut uncovered = instance(None);
        apply_global_glass(&mut uncovered, 0.8);
        assert!(uncovered.coverage.is_none());
        let mut off = instance(Some(rounded(0.0)));
        let off_signature = off.signature;
        apply_global_glass(&mut off, 0.0);
        assert_eq!(off.coverage.as_ref().unwrap().liquid_glass, 0.0);
        assert_eq!(off.signature, off_signature);
    }
}
