use super::*;
use rustc_hash::FxHashSet as HashSet;

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct NativeSnapshotWorkCounters {
    pub(crate) snapshot_builds: usize,
    pub(crate) surface_projection_visits: usize,
    pub(crate) visual_group_builds: usize,
}

#[cfg(test)]
thread_local! {
    static NATIVE_SNAPSHOT_WORK_COUNTERS: std::cell::Cell<NativeSnapshotWorkCounters> =
        const {
            std::cell::Cell::new(NativeSnapshotWorkCounters {
                snapshot_builds: 0,
                surface_projection_visits: 0,
                visual_group_builds: 0,
            })
        };
}

#[cfg(test)]
pub(crate) fn reset_native_snapshot_work_counters() {
    NATIVE_SNAPSHOT_WORK_COUNTERS
        .with(|counters| counters.set(NativeSnapshotWorkCounters::default()));
}

#[cfg(test)]
pub(crate) fn native_snapshot_work_counters() -> NativeSnapshotWorkCounters {
    NATIVE_SNAPSHOT_WORK_COUNTERS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn note_native_snapshot_build() {
    NATIVE_SNAPSHOT_WORK_COUNTERS.with(|counters| {
        let mut value = counters.get();
        value.snapshot_builds += 1;
        counters.set(value);
    });
}

#[cfg(test)]
fn note_native_snapshot_surface_projection() {
    NATIVE_SNAPSHOT_WORK_COUNTERS.with(|counters| {
        let mut value = counters.get();
        value.surface_projection_visits += 1;
        counters.set(value);
    });
}

#[cfg(test)]
fn note_native_snapshot_visual_group_build() {
    NATIVE_SNAPSHOT_WORK_COUNTERS.with(|counters| {
        let mut value = counters.get();
        value.visual_group_builds += 1;
        counters.set(value);
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeDamageSummary {
    pub(crate) kind: NativeDamageKind,
    pub(crate) rects: usize,
    pub(crate) pixels: u64,
}

impl NativeDamageSummary {
    pub(crate) fn fields(self) -> [NativePerfField; 3] {
        [
            NativePerfField::str("damage_kind", self.kind.as_str()),
            NativePerfField::usize("damage_rects", self.rects),
            NativePerfField::u64("damaged_pixels", self.pixels),
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeOutputDamage {
    pub(crate) kind: NativeDamageKind,
    pub(crate) rects: Vec<NativeDamageRect>,
    pub(crate) pixels: u64,
}

impl NativeOutputDamage {
    pub(crate) const fn empty() -> Self {
        Self {
            kind: NativeDamageKind::Empty,
            rects: Vec::new(),
            pixels: 0,
        }
    }

    pub(crate) fn full_output(width: u32, height: u32) -> Self {
        let pixels = u64::from(width).saturating_mul(u64::from(height));
        Self {
            kind: NativeDamageKind::FullOutput,
            rects: if width > 0 && height > 0 {
                vec![NativeDamageRect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                }]
            } else {
                Vec::new()
            },
            pixels,
        }
    }

    pub(crate) fn surface_damage(rects: Vec<NativeDamageRect>) -> Self {
        let rects = coalesce_native_damage_rects(rects);
        if rects.is_empty() {
            return Self::empty();
        }
        let pixels = rects
            .iter()
            .fold(0u64, |pixels, rect| pixels.saturating_add(rect.pixels()));
        Self {
            kind: NativeDamageKind::SurfaceDamage,
            rects,
            pixels,
        }
    }

    pub(crate) fn union_surface_rects(
        mut self,
        rects: impl IntoIterator<Item = NativeDamageRect>,
    ) -> Self {
        if self.kind == NativeDamageKind::FullOutput {
            return self;
        }
        self.rects.extend(rects);
        let rects = coalesce_native_damage_rects(self.rects);
        self.pixels = rects
            .iter()
            .fold(0u64, |pixels, rect| pixels.saturating_add(rect.pixels()));
        self.rects = rects;
        self.kind = if self.rects.is_empty() {
            NativeDamageKind::Empty
        } else {
            NativeDamageKind::SurfaceDamage
        };
        self
    }

    pub(crate) fn union_effect_region(
        self,
        region: &oblivion_one::effects::EffectRegion,
        output_width: u32,
        output_height: u32,
    ) -> Self {
        if region.is_empty() {
            return self;
        }
        if region.bounding_rect().is_none() {
            return Self::full_output(output_width, output_height);
        }
        let region = region.coarsened();
        self.union_surface_rects(region.rects().iter().copied().filter_map(|rect| {
            NativeDamageRect {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
            }
            .clipped_to_output(output_width, output_height)
        }))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.kind == NativeDamageKind::Empty || self.rects.is_empty() || self.pixels == 0
    }

    pub(crate) fn summary(&self) -> NativeDamageSummary {
        NativeDamageSummary {
            kind: self.kind,
            rects: self.rects.len(),
            pixels: self.pixels,
        }
    }

    pub(crate) fn fields(&self) -> [NativePerfField; 3] {
        self.summary().fields()
    }

    pub(crate) fn as_renderer_damage(&self, width: u32, height: u32) -> OutputDamage {
        match self.kind {
            NativeDamageKind::Empty => OutputDamage::Empty,
            NativeDamageKind::FullOutput => OutputDamage::Full,
            NativeDamageKind::SurfaceDamage => OutputDamage::rects(
                width,
                height,
                self.rects
                    .iter()
                    .map(|rect| RendererOutputRect::new(rect.x, rect.y, rect.width, rect.height)),
            ),
        }
    }

    pub(crate) fn frame_copy_damage(&self) -> NativeFrameCopyDamage<'_> {
        match self.kind {
            NativeDamageKind::FullOutput => NativeFrameCopyDamage::Full,
            NativeDamageKind::Empty | NativeDamageKind::SurfaceDamage => {
                NativeFrameCopyDamage::Rects(&self.rects)
            }
        }
    }

    pub(crate) fn frame_copy_damage_for_scene(
        &self,
        scene_rebuild: DesktopSceneRebuildKind,
    ) -> NativeFrameCopyDamage<'_> {
        if scene_rebuild == DesktopSceneRebuildKind::Full {
            NativeFrameCopyDamage::Full
        } else {
            self.frame_copy_damage()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeClientCursorDamageState {
    pub(crate) surface_id: u32,
    pub(crate) scene_node_id: SceneNodeId,
    pub(crate) generation: u64,
    pub(crate) hotspot_x: i32,
    pub(crate) hotspot_y: i32,
    pub(crate) rect: Option<NativeDamageRect>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NativeCursorDamageBounds {
    pub(crate) previous_client: Option<NativeClientCursorDamageState>,
    pub(crate) client: Option<NativeClientCursorDamageState>,
    pub(crate) previous_software: Option<NativeDamageRect>,
    pub(crate) software: Option<NativeDamageRect>,
}
impl NativeClientCursorDamageState {
    pub(crate) fn same_visual_state(&self, other: &Self) -> bool {
        self.surface_id == other.surface_id
            && self.generation == other.generation
            && self.hotspot_x == other.hotspot_x
            && self.hotspot_y == other.hotspot_y
            && self.rect == other.rect
    }
    pub(crate) fn from_cursor(
        width: u32,
        height: u32,
        cursor: oblivion_one::compositor::ClientCursorRenderState<'_>,
    ) -> Self {
        Self {
            surface_id: cursor.surface.surface_id,
            scene_node_id: cursor.scene_node_id,
            generation: cursor.surface.generation,
            hotspot_x: cursor.hotspot_x,
            hotspot_y: cursor.hotspot_y,
            rect: native_cursor_rect(
                width,
                height,
                cursor.logical_x.saturating_add(cursor.surface.x),
                cursor.logical_y.saturating_add(cursor.surface.y),
                cursor.surface.width,
                cursor.surface.height,
            ),
        }
    }
}

pub(crate) fn native_cursor_rect(
    output_width: u32,
    output_height: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Option<NativeDamageRect> {
    (width > 0 && height > 0)
        .then_some(NativeDamageRect {
            x,
            y,
            width,
            height,
        })?
        .clipped_to_output(output_width, output_height)
}
pub(crate) fn native_theme_cursor_rect(
    output_width: u32,
    output_height: u32,
    position: (i32, i32),
    image: &oblivion_one::cursor_theme::CompositorCursorImage,
) -> Option<NativeDamageRect> {
    native_cursor_rect(
        output_width,
        output_height,
        position.0.saturating_sub(image.hotspot_x),
        position.1.saturating_sub(image.hotspot_y),
        image.width,
        image.height,
    )
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeDamageKind {
    Empty,
    SurfaceDamage,
    FullOutput,
}

impl NativeDamageKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::SurfaceDamage => "surface_damage",
            Self::FullOutput => "full",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeDamageRect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NativeSurfaceDamageEvidence {
    AuthoritativeEmpty,
    Known(Vec<NativeDamageRect>),
    HistoryLost,
}
/// Geometry and mapped damage metadata for a scene. It deliberately excludes
/// `RenderableSurface::buffer`, so submitted-frame history never owns a copy
/// of client pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeSceneSurfaceSnapshot {
    pub(crate) dmabuf_buffer_id: Option<u64>,
    pub(crate) scene_node_id: SceneNodeId,
    pub(crate) surface_id: u32,
    pub(crate) visual_root_surface_id: u32,
    pub(crate) presentation_owner_root_surface_id: u32,
    pub(crate) bounds: Option<NativeDamageRect>,
    /// Renderer-resolved target is a single unmodified rectangular quad.
    pub(crate) opaque_geometry_valid: bool,
    pub(crate) damage: NativeSurfaceDamageEvidence,
    pub(crate) content_generation: u64,
    pub(crate) commit_sequence: u64,
}

/// Frozen final output influence for the effects owned by one WindowGroup in
/// one physical frame. `scene_node_id` is the semantic owner; the root surface
/// is retained only as that frame's backing adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativePresentationEffectInfluenceSnapshot {
    pub(crate) scene_node_id: SceneNodeId,
    pub(crate) presentation_owner_root_surface_id: u32,
    pub(crate) region: oblivion_one::effects::EffectRegion,
}

/// Frozen frame evidence shared by render transport and physical scene history.
/// Mutation is copy-on-write: a READY or submitted frame never observes a
/// later edit to the live projection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct NativeSceneSnapshot(std::sync::Arc<NativeSceneSnapshotData>);

impl From<NativeSceneSnapshotData> for NativeSceneSnapshot {
    fn from(data: NativeSceneSnapshotData) -> Self {
        Self(std::sync::Arc::new(data))
    }
}

impl std::ops::Deref for NativeSceneSnapshot {
    type Target = NativeSceneSnapshotData;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for NativeSceneSnapshot {
    fn deref_mut(&mut self) -> &mut Self::Target {
        std::sync::Arc::make_mut(&mut self.0)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct NativeSceneSnapshotData {
    pub(crate) surfaces: Vec<NativeSceneSurfaceSnapshot>,
    /// Proven opaque pixels above a full-output bottom surface. This is
    /// separate from damage evidence: backdrop captures still need raw damage.
    pub(crate) background_occlusion: std::sync::Arc<[NativeDamageRect]>,
    /// Stable per-surface coverage from later, independently opaque roots.
    pub(crate) surface_occlusion: std::sync::Arc<[(u32, std::sync::Arc<[NativeDamageRect]>)]>,
    /// Sorted IDs of surfaces fully covered by the frozen proof.
    pub(crate) occluded_surface_ids: std::sync::Arc<[u32]>,
    pub(crate) decorations: Vec<DecorationSceneSnapshot>,
    pub(crate) popup_surface_ids: Vec<u32>,
    pub(crate) external_overlay_surface_ids: Vec<u32>,
    pub(crate) effect_damage: oblivion_one::effects::EffectRegion,
    /// Frozen effect damage evidence for this physical frame.
    pub(crate) physical_effect_damage: NativeEffectDamageFrameSnapshot,
    pub(crate) presentation_effect_influences: Vec<NativePresentationEffectInfluenceSnapshot>,
    pub(crate) effect_identity_signature: u64,
    pub(crate) visibility_signature: u64,
    pub(crate) surface_order_signature: u64,
    /// Footprints of the compositor-drawn window shadows, which reach outside
    /// every surface and decoration bound.
    pub(crate) shadows: Vec<NativeShadowSnapshot>,
    /// A maximize/fullscreen transition draws client content at its natural
    /// scale inside the animated box (`content_uv_extent`). Its blur, shadow
    /// and crop footprints change in ways the per-surface comparison misses,
    /// so these frames, and the first frame after them, repaint the output.
    pub(crate) natural_scale_presentation: bool,
}

/// Output area one window's drop shadow can touch and its visual state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeShadowSnapshot {
    pub(crate) root_surface_id: u32,
    pub(crate) rect: NativeDamageRect,
    pub(crate) focused: bool,
    pub(crate) style_signature: u64,
}

impl NativeSceneSnapshot {
    /// Shadow footprints for the windows in `masks`: the decoration frame (SSD)
    /// or the root surface bounds (CSD), grown by the shadow reach on every
    /// side. Empty when shadows are disabled.
    pub(crate) fn shadow_footprints(
        &self,
        masks: &[oblivion_one::window_corners::WindowCornerMask],
        style: Option<oblivion_one::window_shadows::WindowShadowStyle>,
    ) -> Vec<NativeShadowSnapshot> {
        let Some(style) = style else {
            return Vec::new();
        };
        let reach = (style.range + style.offset_y.abs()).ceil() as i32 + 2;
        let style_signature = style.signature();
        masks
            .iter()
            .filter_map(|mask| {
                let base = self
                    .decorations
                    .iter()
                    .find(|decoration| decoration.identity().1 == mask.root_surface_id)
                    .and_then(|decoration| {
                        let (x, y, width, height) = decoration.bounds();
                        (width > 0 && height > 0).then_some(NativeDamageRect {
                            x,
                            y,
                            width,
                            height,
                        })
                    })
                    .or_else(|| {
                        self.surfaces
                            .iter()
                            .find(|surface| surface.surface_id == mask.root_surface_id)
                            .and_then(|surface| surface.bounds)
                    })?;
                Some(NativeShadowSnapshot {
                    root_surface_id: mask.root_surface_id,
                    rect: NativeDamageRect {
                        x: base.x.saturating_sub(reach),
                        y: base.y.saturating_sub(reach),
                        width: base.width.saturating_add(2 * reach as u32),
                        height: base.height.saturating_add(2 * reach as u32),
                    },
                    focused: mask.focused,
                    style_signature,
                })
            })
            .collect()
    }
}

/// Old and new footprint of every shadow whose placement or appearance changed.
fn push_shadow_transition_damage(
    accumulator: &mut NativeDamageAccumulator,
    output_width: u32,
    output_height: u32,
    previous: &[NativeShadowSnapshot],
    current: &[NativeShadowSnapshot],
) {
    for shadow in previous {
        if !current.contains(shadow) {
            push_clipped_scene_rect(accumulator, output_width, output_height, Some(shadow.rect));
        }
    }
    for shadow in current {
        if !previous.contains(shadow) {
            push_clipped_scene_rect(accumulator, output_width, output_height, Some(shadow.rect));
        }
    }
}

impl NativeSceneSnapshot {
    pub(crate) fn from_surfaces_with_scene_nodes_and_presentation_owners(
        surfaces: &[RenderableSurface],
        scene_node_ids: &[SceneNodeId],
        presentation_owner_roots: &[u32],
        decorations: Vec<DecorationSceneSnapshot>,
        popup_surface_ids: &[u32],
    ) -> Self {
        assert_eq!(
            surfaces.len(),
            scene_node_ids.len(),
            "native scene surface and SceneNode projections must stay aligned"
        );
        assert_eq!(surfaces.len(), presentation_owner_roots.len());
        #[cfg(test)]
        note_native_snapshot_build();
        let elements = render_scene_elements_for_surfaces(surfaces, 1.0);
        let natural_scale_presentation = surfaces
            .iter()
            .any(|surface| surface.content_uv_extent.is_some());
        let visual_root_by_surface_id = {
            #[cfg(test)]
            note_native_snapshot_visual_group_build();
            let mut roots = vec![0; surfaces.len()];
            for group in
                oblivion_one::compositor::shared_visual_stack_groups(surfaces, popup_surface_ids)
                    .iter()
            {
                for &index in group.surface_indices() {
                    roots[index] = group.root_surface_id();
                }
            }
            roots
        };
        let surfaces: Vec<NativeSceneSurfaceSnapshot> = elements
            .iter()
            .zip(surfaces)
            .zip(scene_node_ids.iter().copied())
            .zip(presentation_owner_roots.iter().copied())
            .enumerate()
            .map(
                |(
                    index,
                    (((element, surface), scene_node_id), presentation_owner_root_surface_id),
                )| {
                    #[cfg(test)]
                    note_native_snapshot_surface_projection();
                    let RenderSceneElementId::Surface(surface_id) = element.id();
                    let buffer_size = element.buffer_size();
                    let damage = match &surface.damage {
                        oblivion_one::compositor::RenderableSurfaceDamage::Empty => {
                            NativeSurfaceDamageEvidence::AuthoritativeEmpty
                        }
                        oblivion_one::compositor::RenderableSurfaceDamage::HistoryLost => {
                            NativeSurfaceDamageEvidence::HistoryLost
                        }
                        oblivion_one::compositor::RenderableSurfaceDamage::Full => {
                            let target = element.visible_target();
                            NativeSurfaceDamageEvidence::Known(
                                (target.width() > 0 && target.height() > 0)
                                    .then_some(NativeDamageRect {
                                        x: target.x(),
                                        y: target.y(),
                                        width: target.width(),
                                        height: target.height(),
                                    })
                                    .into_iter()
                                    .collect(),
                            )
                        }
                        oblivion_one::compositor::RenderableSurfaceDamage::Partial(_) => {
                            NativeSurfaceDamageEvidence::Known(
                                element
                                    .damage()
                                    .clipped_rects(buffer_size.width, buffer_size.height)
                                    .into_iter()
                                    .flat_map(|rect| {
                                        NativeDamageRect::from_render_element_damage(element, rect)
                                    })
                                    .collect(),
                            )
                        }
                    };
                    NativeSceneSurfaceSnapshot {
                        dmabuf_buffer_id: (surface.buffer_source()
                            == oblivion_one::render_backend::buffer::SurfaceBufferSource::Dmabuf)
                            .then(|| surface.buffer_id().get()),
                        scene_node_id,
                        surface_id,
                        visual_root_surface_id: visual_root_by_surface_id[index],
                        presentation_owner_root_surface_id,
                        bounds: NativeDamageRect::from_render_element_bounds(element),
                        opaque_geometry_valid: element.backing_target().is_none()
                            && element.target() == element.visible_target()
                            && element.content_regions().len() == 1
                            && element.content_regions()[0].content_target == element.target()
                            && element.content_regions()[0].clip.is_none()
                            && element.target().width() == surface.width
                            && element.target().height() == surface.height
                            && surface.content_uv_extent.is_none()
                            && surface.render_target_size.is_none(),
                        damage,
                        content_generation: element.generation(),
                        commit_sequence: surface.commit_sequence.get(),
                    }
                },
            )
            .collect();
        let surface_order_signature =
            surface_order_signature(surfaces.iter().map(|surface| surface.surface_id));
        Self::from(NativeSceneSnapshotData {
            surfaces,
            background_occlusion: Default::default(),
            surface_occlusion: Default::default(),
            occluded_surface_ids: Default::default(),
            decorations,
            popup_surface_ids: popup_surface_ids.to_vec(),
            external_overlay_surface_ids: Vec::new(),
            effect_damage: oblivion_one::effects::EffectRegion::empty(),
            physical_effect_damage: NativeEffectDamageFrameSnapshot::default(),
            presentation_effect_influences: Vec::new(),
            effect_identity_signature: 0,
            visibility_signature: 0,
            surface_order_signature,
            shadows: Vec::new(),
            natural_scale_presentation,
        })
    }

    /// Native-proof blockers, distinct from the scheduler's policy.
    pub(crate) fn occlusion_input_blockers(&self, surfaces: &[RenderableSurface]) -> u64 {
        (u64::from(
            self.surfaces.len() != surfaces.len()
                || self
                    .surfaces
                    .iter()
                    .zip(surfaces)
                    .any(|(s, r)| s.surface_id != r.surface_id),
        ) << 10)
            | (u64::from(surfaces.len() > 64 || self.physical_effect_damage.instances.len() > 16)
                << 11)
            | (u64::from(self.natural_scale_presentation) << 12)
            | (u64::from(
                self.physical_effect_damage.conservative_full
                    || self
                        .physical_effect_damage
                        .instances
                        .iter()
                        .any(|e| e.backdrop_anchor.is_none()),
            ) << 13)
            | (u64::from(!self.physical_effect_damage.frame_local_dirty.is_empty()) << 14)
    }

    pub(crate) fn freeze_background_occlusion(
        &mut self,
        surfaces: &[RenderableSurface],
        masks: &[oblivion_one::window_corners::WindowCornerMask],
        translucent_owners: &[u32],
        exact_backdrop_ids: &[oblivion_one::effects::EffectInstanceId],
        width: u32,
        height: u32,
    ) {
        // Memoization is local to the resolving thread, bounded and keyed by
        // exact geometry/opacity/effect evidence, never by buffer generation.
        // Cache hits clone just the Arc, not a region or client buffer.
        self.background_occlusion = Default::default();
        self.surface_occlusion = Default::default();
        self.occluded_surface_ids = Default::default();
        if self.occlusion_input_blockers(surfaces) != 0 {
            return;
        }
        BACKGROUND_OCCLUSION_MEMO.with(|memo| {
            let mut memo = memo.borrow_mut();
            if let Some(entry) = memo.as_ref().filter(|entry| {
                entry.matches(
                    self,
                    surfaces,
                    masks,
                    translucent_owners,
                    exact_backdrop_ids,
                    (width, height),
                )
            }) {
                self.background_occlusion = entry.cover.clone();
                self.surface_occlusion = entry.surface_cover.clone();
                self.occluded_surface_ids = entry.occluded_surface_ids.clone();
                return;
            }
            self.compute_background_occlusion(
                surfaces,
                masks,
                translucent_owners,
                exact_backdrop_ids,
                width,
                height,
            );
            *memo = Some(BackgroundOcclusionMemo::new(
                self,
                surfaces,
                masks,
                translucent_owners,
                exact_backdrop_ids,
                (width, height),
            ));
        });
    }

    fn compute_background_occlusion(
        &mut self,
        surfaces: &[RenderableSurface],
        masks: &[oblivion_one::window_corners::WindowCornerMask],
        translucent_owners: &[u32],
        exact_backdrop_ids: &[oblivion_one::effects::EffectInstanceId],
        width: u32,
        height: u32,
    ) {
        use oblivion_one::compositor::{EffectAnchorScope, SurfaceOpaqueRegion};
        use oblivion_one::effects::EffectRect;
        let Some(output) = EffectRect::new(0, 0, width, height) else {
            return;
        };
        if self.surfaces.len() != surfaces.len()
            || self.surfaces.len() > 64
            || self.natural_scale_presentation
            || self.physical_effect_damage.conservative_full
            || !self.physical_effect_damage.frame_local_dirty.is_empty()
            || self.physical_effect_damage.instances.len() > 16
        {
            return;
        }
        // Keep the complete capture halo, including lattice alignment, for
        // every trusted backdrop. Unrecognized effects disable this fast path.
        let mut protected = Vec::new();
        let mut scheduling_protected = Vec::new();
        for effect in &self.physical_effect_damage.instances {
            let Some((anchor, scope)) = effect.backdrop_anchor else {
                return;
            };
            // Only exact replay is ordered here. Shared/precomputed capture
            // can choose another prefix, so its halo stays protected globally.
            let source_end = if exact_backdrop_ids.contains(&effect.instance_id) {
                self.surfaces
                    .iter()
                    .position(|s| s.surface_id == anchor)
                    .and_then(|index| match scope {
                        EffectAnchorScope::Surface => Some(index),
                        EffectAnchorScope::VisualGroup => {
                            let root = self.surfaces[index].visual_root_surface_id;
                            self.surfaces
                                .iter()
                                .position(|s| s.visual_root_surface_id == root)
                        }
                    })
            } else {
                None
            };
            let f = effect.aggregate_footprint;
            let halo = effect.region.expand_clamped_xy(
                f.sample_radius_x
                    .saturating_add(f.output_outsets.left.max(f.output_outsets.right))
                    .saturating_add(f.grid_alignment),
                f.sample_radius_y
                    .saturating_add(f.output_outsets.top.max(f.output_outsets.bottom))
                    .saturating_add(f.grid_alignment),
                output,
            );
            if !halo.is_empty() && halo.bounding_rect().is_none() {
                return;
            }
            protected.extend(halo.rects().iter().copied());
            scheduling_protected
                .extend(halo.rects().iter().copied().map(|rect| (source_end, rect)));
            if protected.len() > 32 {
                return;
            }
        }
        let mut covers = Vec::new();
        let mut ordered_covers = Vec::new();
        let mut raw_covers = Vec::new();
        for (index, (surface, snap)) in surfaces.iter().zip(&self.surfaces).enumerate().skip(1) {
            let cover_start = covers.len();
            // Restrict the proof to ordinary, unmapped root surface geometry.
            // Never infer opacity from buffer format or a window's bounding box.
            if surface.surface_id != snap.visual_root_surface_id
                || snap.visual_root_surface_id == self.surfaces[0].visual_root_surface_id
                || !snap.opaque_geometry_valid
                || translucent_owners.contains(&snap.presentation_owner_root_surface_id)
                || self.popup_surface_ids.contains(&surface.surface_id)
            {
                continue;
            }
            let Some(bounds) = snap.bounds else {
                continue;
            };
            if bounds.width != surface.width || bounds.height != surface.height {
                continue;
            }
            let Some(mut safe) = EffectRect::new(bounds.x, bounds.y, bounds.width, bounds.height)
            else {
                continue;
            };
            if let Some(mask) = masks
                .iter()
                .find(|m| m.root_surface_id == surface.surface_id)
            {
                if !mask.radius.is_finite() || mask.insets.iter().any(|v| !v.is_finite()) {
                    continue;
                }
                let pad = (mask.radius.max(0.0).ceil() as u32).saturating_add(2);
                let frame = self
                    .decorations
                    .iter()
                    .find(|d| d.identity().1 == surface.surface_id)
                    .map(|d| d.bounds());
                let (x, y, w, h) =
                    frame.unwrap_or((bounds.x, bounds.y, bounds.width, bounds.height));
                let insets = if frame.is_some() {
                    [0; 4]
                } else {
                    mask.insets.map(|v| v.max(0.0).ceil() as u32)
                };
                let [l, t, r, b] = insets.map(|v| v.saturating_add(pad));
                let Some(interior) = EffectRect::new(
                    x.saturating_add(l as i32),
                    y.saturating_add(t as i32),
                    w.saturating_sub(l.saturating_add(r)),
                    h.saturating_sub(t.saturating_add(b)),
                ) else {
                    continue;
                };
                let Some(clipped) = safe.intersect(interior) else {
                    continue;
                };
                safe = clipped;
            }
            let opaque: smallvec::SmallVec<[EffectRect; 4]> = match surface.opaque_region_ref() {
                SurfaceOpaqueRegion::None => continue,
                SurfaceOpaqueRegion::Full => smallvec::smallvec![safe],
                SurfaceOpaqueRegion::Partial(rects) if rects.len() <= 16 => rects
                    .iter()
                    .filter_map(|r| {
                        EffectRect::new(
                            bounds.x.saturating_add(r.x()),
                            bounds.y.saturating_add(r.y()),
                            r.width(),
                            r.height(),
                        )
                        .and_then(|r| r.intersect(safe))
                    })
                    .collect(),
                _ => continue,
            };
            for r in opaque {
                let Some(r) = r.intersect(output) else {
                    continue;
                };
                raw_covers.push((index, r));
                if raw_covers.len() > 32 {
                    return;
                }
                // Exact bounded subtraction: unlike EffectRegion::subtract,
                // overflow may not coarsen an opacity proof to a bounding box.
                let Some(parts) =
                    oblivion_one::effects::subtract_occlusion_rects(vec![r], &protected)
                else {
                    return;
                };
                covers.extend(parts);
                if covers.len() > 32 {
                    return;
                }
            }
            if covers.len() > cover_start {
                ordered_covers.push((index, cover_start..covers.len()));
            }
        }
        // Preserve the exact same proof used for wallpaper damage, but do not
        // allow a lower or same-owner surface to occlude another surface.
        let full_background = self.surfaces.first().is_some_and(|s| {
            s.surface_id == s.visual_root_surface_id
                && s.bounds.and_then(|r| r.clipped_to_output(width, height))
                    == Some(NativeDamageRect {
                        x: 0,
                        y: 0,
                        width,
                        height,
                    })
        });
        let mut per_surface = Vec::new();
        for (index, snap) in self.surfaces.iter().enumerate() {
            let Some(bounds) = snap
                .bounds
                .and_then(|r| EffectRect::new(r.x, r.y, r.width, r.height))
            else {
                continue;
            };
            let region: std::sync::Arc<[NativeDamageRect]> = ordered_covers
                .iter()
                .filter(|(upper, _)| {
                    *upper > index
                        && self.surfaces[*upper].presentation_owner_root_surface_id
                            != snap.presentation_owner_root_surface_id
                })
                .flat_map(|(_, range)| covers[range.clone()].iter())
                .filter_map(|r| r.intersect(bounds))
                .map(|r| NativeDamageRect {
                    x: r.x,
                    y: r.y,
                    width: r.width,
                    height: r.height,
                })
                .collect();
            if !region.is_empty() {
                per_surface.push((snap.surface_id, region));
            }
        }
        self.surface_occlusion = per_surface.into();
        // Scheduling can use a more precise proof than damage. A backdrop
        // below the target cannot sample it; an exact backdrop after the
        // opaque cover sees the cover, not the target. Unknown/shared paths
        // retain the old global protection. Never relax the damage journal.
        self.occluded_surface_ids = if exact_backdrop_ids.is_empty() {
            self.compute_fully_occluded_surface_ids(width, height)
                .into()
        } else {
            self.compute_ordered_scheduling_occlusion(output, &raw_covers, &scheduling_protected)
                .into()
        };
        if !full_background {
            return;
        }
        self.background_occlusion = covers
            .into_iter()
            .map(|r| NativeDamageRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            })
            .collect::<std::sync::Arc<[_]>>();
    }

    fn compute_ordered_scheduling_occlusion(
        &self,
        output: oblivion_one::effects::EffectRect,
        covers: &[(usize, oblivion_one::effects::EffectRect)],
        protected: &[(Option<usize>, oblivion_one::effects::EffectRect)],
    ) -> Vec<u32> {
        use oblivion_one::effects::{
            EffectRect, occlusion_rect_fully_covered, subtract_occlusion_rects,
        };
        let mut ids = Vec::new();
        for (index, surface) in self.surfaces.iter().enumerate() {
            let Some(target) = surface
                .bounds
                .and_then(|r| EffectRect::new(r.x, r.y, r.width, r.height))
                .and_then(|r| r.intersect(output))
            else {
                continue;
            };
            let mut coverage = smallvec::SmallVec::<[EffectRect; 8]>::new();
            for &(upper, cover) in covers {
                if upper <= index
                    || self.surfaces[upper].presentation_owner_root_surface_id
                        == surface.presentation_owner_root_surface_id
                {
                    continue;
                }
                let Some(cover) = cover.intersect(target) else {
                    continue;
                };
                let exclusions = protected
                    .iter()
                    .filter_map(|(source_end, halo)| {
                        source_end
                            .is_none_or(|end| index < end && end <= upper)
                            .then_some(*halo)
                    })
                    .collect::<smallvec::SmallVec<[_; 8]>>();
                let Some(parts) = subtract_occlusion_rects(vec![cover], &exclusions) else {
                    continue;
                };
                coverage.extend(parts);
                if coverage.len() > 32 {
                    break;
                }
            }
            if coverage.len() <= 32 && occlusion_rect_fully_covered(target, &coverage) {
                ids.push(surface.surface_id);
            }
        }
        ids.sort_unstable();
        ids
    }

    /// Exact full-output certificate for client scheduling. The per-surface
    /// cover already excludes every protected backdrop footprint.
    fn compute_fully_occluded_surface_ids(&self, width: u32, height: u32) -> Vec<u32> {
        use oblivion_one::effects::{EffectRect, occlusion_rect_fully_covered};
        let mut ids = Vec::new();
        for (id, cover) in self.surface_occlusion.iter() {
            let Some(bounds) = self
                .surfaces
                .iter()
                .find(|s| s.surface_id == *id)
                .and_then(|s| s.bounds)
                .and_then(|r| r.clipped_to_output(width, height))
                .and_then(|r| EffectRect::new(r.x, r.y, r.width, r.height))
            else {
                continue;
            };
            let rects: smallvec::SmallVec<[EffectRect; 8]> = cover
                .iter()
                .filter_map(|r| EffectRect::new(r.x, r.y, r.width, r.height))
                .collect();
            if occlusion_rect_fully_covered(bounds, &rects) {
                ids.push(*id);
            }
        }
        ids.sort_unstable();
        ids
    }

    pub(crate) fn identity_signature(&self) -> u64 {
        let mut signature = 0xcbf2_9ce4_8422_2325_u64;
        let mut mix = |value: u64| {
            signature ^= value;
            signature = signature.wrapping_mul(0x1000_0000_01b3);
        };
        for surface in &self.surfaces {
            mix(1);
            mix(u64::from(surface.surface_id));
            mix(u64::from(surface.visual_root_surface_id));
            mix(u64::from(surface.presentation_owner_root_surface_id));
            if let Some(bounds) = surface.bounds {
                mix(1);
                mix(bounds.x as u64);
                mix(bounds.y as u64);
                mix(u64::from(bounds.width));
                mix(u64::from(bounds.height));
            } else {
                mix(0);
            }
            mix(surface.content_generation);
            mix(surface.commit_sequence);
            match &surface.damage {
                NativeSurfaceDamageEvidence::AuthoritativeEmpty => mix(0),
                NativeSurfaceDamageEvidence::HistoryLost => mix(1),
                NativeSurfaceDamageEvidence::Known(damage) => {
                    mix(2);
                    for damage in damage {
                        mix(damage.x as u64);
                        mix(damage.y as u64);
                        mix(u64::from(damage.width));
                        mix(u64::from(damage.height));
                    }
                }
            }
        }
        for decoration in &self.decorations {
            mix(2);
            let (window_id, root_surface_id) = decoration.identity();
            mix(window_id.get());
            mix(u64::from(root_surface_id));
            let (x, y, width, height) = decoration.bounds();
            mix(x as u64);
            mix(y as u64);
            mix(u64::from(width));
            mix(u64::from(height));
            mix(decoration.visual_signature());
        }
        for surface_id in &self.popup_surface_ids {
            mix(3);
            mix(u64::from(*surface_id));
        }
        for surface_id in &self.external_overlay_surface_ids {
            mix(4);
            mix(u64::from(*surface_id));
        }
        for rect in self.background_occlusion.iter() {
            mix(5);
            mix(rect.x as u64);
            mix(rect.y as u64);
            mix(u64::from(rect.width));
            mix(u64::from(rect.height));
        }
        for (id, cover) in self.surface_occlusion.iter() {
            mix(6);
            mix(u64::from(*id));
            for rect in cover.iter() {
                mix(rect.x as u64);
                mix(rect.y as u64);
                mix(u64::from(rect.width));
                mix(u64::from(rect.height));
            }
        }
        mix(self.visibility_signature);
        mix(self.surface_order_signature);
        signature
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BackgroundOcclusionSurfaceKey {
    id: u32,
    visual_root: u32,
    owner_root: u32,
    bounds: Option<NativeDamageRect>,
    eligible: bool,
    opaque: oblivion_one::compositor::SurfaceOpaqueRegion,
}

struct BackgroundOcclusionMemo {
    size: (u32, u32),
    surfaces: Vec<BackgroundOcclusionSurfaceKey>,
    decorations: Vec<(u32, (i32, i32, u32, u32))>,
    popup_ids: Vec<u32>,
    translucent_owners: Vec<u32>,
    exact_backdrop_ids: Vec<oblivion_one::effects::EffectInstanceId>,
    masks: Vec<oblivion_one::window_corners::WindowCornerMask>,
    effects: NativeEffectDamageFrameSnapshot,
    cover: std::sync::Arc<[NativeDamageRect]>,
    surface_cover: std::sync::Arc<[(u32, std::sync::Arc<[NativeDamageRect]>)]>,
    occluded_surface_ids: std::sync::Arc<[u32]>,
}

thread_local! {
    static BACKGROUND_OCCLUSION_MEMO: std::cell::RefCell<Option<BackgroundOcclusionMemo>> = const { std::cell::RefCell::new(None) };
}

fn bounded_occluder_region(
    region: &oblivion_one::compositor::SurfaceOpaqueRegion,
) -> &oblivion_one::compositor::SurfaceOpaqueRegion {
    use oblivion_one::compositor::SurfaceOpaqueRegion;
    match region {
        SurfaceOpaqueRegion::Partial(rects) if rects.len() > 16 => &SurfaceOpaqueRegion::None,
        _ => region,
    }
}

impl BackgroundOcclusionMemo {
    fn new(
        scene: &NativeSceneSnapshot,
        surfaces: &[RenderableSurface],
        masks: &[oblivion_one::window_corners::WindowCornerMask],
        translucent_owners: &[u32],
        exact_backdrop_ids: &[oblivion_one::effects::EffectInstanceId],
        size: (u32, u32),
    ) -> Self {
        Self {
            size,
            surfaces: scene
                .surfaces
                .iter()
                .zip(surfaces)
                .map(|(s, r)| BackgroundOcclusionSurfaceKey {
                    id: s.surface_id,
                    visual_root: s.visual_root_surface_id,
                    owner_root: s.presentation_owner_root_surface_id,
                    bounds: s.bounds,
                    eligible: s.opaque_geometry_valid,
                    opaque: bounded_occluder_region(r.opaque_region_ref()).clone(),
                })
                .collect(),
            decorations: scene
                .decorations
                .iter()
                .map(|d| (d.identity().1, d.bounds()))
                .collect(),
            popup_ids: scene.popup_surface_ids.clone(),
            translucent_owners: translucent_owners.to_vec(),
            exact_backdrop_ids: exact_backdrop_ids.to_vec(),
            masks: masks.to_vec(),
            effects: scene.physical_effect_damage.clone(),
            cover: scene.background_occlusion.clone(),
            surface_cover: scene.surface_occlusion.clone(),
            occluded_surface_ids: scene.occluded_surface_ids.clone(),
        }
    }
    fn matches(
        &self,
        scene: &NativeSceneSnapshot,
        surfaces: &[RenderableSurface],
        masks: &[oblivion_one::window_corners::WindowCornerMask],
        translucent_owners: &[u32],
        exact_backdrop_ids: &[oblivion_one::effects::EffectInstanceId],
        size: (u32, u32),
    ) -> bool {
        self.size == size
            && self.decorations.iter().copied().eq(scene
                .decorations
                .iter()
                .map(|d| (d.identity().1, d.bounds())))
            && self.popup_ids == scene.popup_surface_ids
            && self.translucent_owners == translucent_owners
            && self.exact_backdrop_ids == exact_backdrop_ids
            && self.masks.len() == masks.len()
            && self.masks.iter().zip(masks).all(|(a, b)| {
                a.root_surface_id == b.root_surface_id
                    && a.radius == b.radius
                    && a.insets == b.insets
            })
            && self.effects == scene.physical_effect_damage
            && self.surfaces.len() == surfaces.len()
            && self
                .surfaces
                .iter()
                .zip(scene.surfaces.iter().zip(surfaces))
                .all(|(key, (s, r))| {
                    key.id == s.surface_id
                        && key.visual_root == s.visual_root_surface_id
                        && key.owner_root == s.presentation_owner_root_surface_id
                        && key.bounds == s.bounds
                        && key.eligible == s.opaque_geometry_valid
                        && &key.opaque == bounded_occluder_region(r.opaque_region_ref())
                })
    }
}

fn surface_order_signature(surface_ids: impl IntoIterator<Item = u32>) -> u64 {
    surface_ids
        .into_iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |signature, surface_id| {
            (signature ^ u64::from(surface_id)).wrapping_mul(0x1000_0000_01b3)
        })
}

impl NativeDamageRect {
    pub(crate) fn from_render_element_bounds(element: &RenderSceneElement) -> Option<Self> {
        let target = element.visible_target();
        let visible = (target.width() > 0 && target.height() > 0).then_some(Self {
            x: target.x(),
            y: target.y(),
            width: target.width(),
            height: target.height(),
        });
        element
            .backing_target()
            .and_then(|backing| {
                (backing.width() > 0 && backing.height() > 0).then_some(Self {
                    x: backing.x(),
                    y: backing.y(),
                    width: backing.width(),
                    height: backing.height(),
                })
            })
            .or(visible)
    }

    pub(crate) fn from_render_element_damage(
        element: &RenderSceneElement,
        rect: oblivion_one::compositor::SurfaceDamageRect,
    ) -> Vec<Self> {
        element
            .output_damage_targets_for_buffer_rect(rect)
            .into_iter()
            .map(|target| Self {
                x: target.x(),
                y: target.y(),
                width: target.width(),
                height: target.height(),
            })
            .collect()
    }

    pub(crate) fn clipped_to_output(self, output_width: u32, output_height: u32) -> Option<Self> {
        let left = i64::from(self.x).clamp(0, i64::from(output_width));
        let top = i64::from(self.y).clamp(0, i64::from(output_height));
        let right = i64::from(self.x)
            .saturating_add(i64::from(self.width))
            .clamp(0, i64::from(output_width));
        let bottom = i64::from(self.y)
            .saturating_add(i64::from(self.height))
            .clamp(0, i64::from(output_height));
        (right > left && bottom > top).then_some(Self {
            x: left as i32,
            y: top as i32,
            width: (right - left) as u32,
            height: (bottom - top) as u32,
        })
    }

    pub(crate) const fn pixels(self) -> u64 {
        (self.width as u64).saturating_mul(self.height as u64)
    }

    pub(crate) fn left(self) -> i64 {
        i64::from(self.x)
    }

    pub(crate) fn top(self) -> i64 {
        i64::from(self.y)
    }

    pub(crate) fn right(self) -> i64 {
        self.left().saturating_add(i64::from(self.width))
    }

    pub(crate) fn bottom(self) -> i64 {
        self.top().saturating_add(i64::from(self.height))
    }

    fn horizontal_union(self, other: Self) -> (i32, u32) {
        let left = self.x.min(other.x);
        let right = self.right().max(other.right());
        (
            left,
            u32::try_from(right - i64::from(left)).unwrap_or(u32::MAX),
        )
    }

    pub(crate) fn union(self, other: Self) -> Self {
        let (left, width) = self.horizontal_union(other);
        let top = self.y.min(other.y);
        let bottom = self.bottom().max(other.bottom());
        Self {
            x: left,
            y: top,
            width,
            height: u32::try_from(bottom.saturating_sub(i64::from(top))).unwrap_or(u32::MAX),
        }
    }
}

pub(crate) fn coalesce_native_damage_rects(
    mut rects: Vec<NativeDamageRect>,
) -> Vec<NativeDamageRect> {
    // The compacted prefix never overtakes unread input. Replace a merged
    // entry with its last element to preserve the previous swap_remove order.
    let mut used = 0;
    for read in 0..rects.len() {
        let mut pending = rects[read];
        if pending.width == 0 || pending.height == 0 {
            continue;
        }
        let mut i = 0;
        while i < used {
            let existing = rects[i];
            // Reject horizontal gaps before computing the vertical extent.
            // Compare saturated widths to match union() at extreme coordinates.
            let (left, width) = existing.horizontal_union(pending);
            if width > existing.width.saturating_add(pending.width) {
                i += 1;
                continue;
            }
            // Equal heights on the same scanlines cancel in the area test.
            if existing.y != pending.y || existing.height != pending.height {
                let union = existing.union(pending);
                if union.height > existing.height.saturating_add(pending.height)
                    || union.pixels() > existing.pixels().saturating_add(pending.pixels())
                {
                    i += 1;
                    continue;
                }
                pending = union;
            } else {
                pending.x = left;
                pending.width = width;
            }
            used -= 1;
            rects[i] = rects[used];
            i = 0;
        }
        rects[used] = pending;
        used += 1;
    }
    rects.truncate(used);
    rects
}

#[test]
fn native_damage_compaction_skips_empty_and_rechecks_swapped_rects() {
    let a = NativeDamageRect {
        x: 0,
        y: 0,
        width: 10,
        height: 10,
    };
    let b = NativeDamageRect { x: 20, ..a };
    let c = NativeDamageRect { x: 60, ..a };
    let bridge = NativeDamageRect { x: 10, ..a };
    let empty = NativeDamageRect { width: 0, ..a };
    let wide = NativeDamageRect {
        x: i32::MIN,
        width: u32::MAX - 10,
        ..a
    };
    let far = NativeDamageRect { x: i32::MAX, ..a };
    assert_eq!(
        coalesce_native_damage_rects(vec![wide, far]),
        vec![wide.union(far)]
    );
    assert_eq!(
        coalesce_native_damage_rects(vec![empty, a, b, c, bridge, empty]),
        vec![c, a.union(b)]
    );
}

#[derive(Debug, Clone)]
pub(crate) struct NativeDamageAccumulator {
    pub(crate) output_width: u32,
    pub(crate) output_height: u32,
    pub(crate) rects: Vec<NativeDamageRect>,
}

impl NativeDamageAccumulator {
    pub(crate) const fn for_output(output_width: u32, output_height: u32) -> Self {
        Self {
            output_width,
            output_height,
            rects: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_surfaces(
        output_width: u32,
        output_height: u32,
        surfaces: &[RenderableSurface],
    ) -> Self {
        let elements = render_scene_elements_for_surfaces(surfaces, 1.0);
        Self::from_render_elements(output_width, output_height, &elements)
    }

    #[cfg(test)]
    pub(crate) fn from_render_elements(
        output_width: u32,
        output_height: u32,
        elements: &[RenderSceneElement],
    ) -> Self {
        let mut accumulator = Self::for_output(output_width, output_height);
        for element in elements {
            accumulator.add_render_element(element);
        }
        accumulator
    }

    #[cfg(test)]
    pub(crate) fn from_surface_bounds_changes(
        output_width: u32,
        output_height: u32,
        previous_surfaces: &[RenderableSurface],
        current_surfaces: &[RenderableSurface],
    ) -> Self {
        let previous_elements = render_scene_elements_for_surfaces(previous_surfaces, 1.0);
        let current_elements = render_scene_elements_for_surfaces(current_surfaces, 1.0);
        Self::from_render_element_bounds_changes(
            output_width,
            output_height,
            &previous_elements,
            &current_elements,
        )
    }

    pub(crate) fn from_decoration_bounds_changes(
        output_width: u32,
        output_height: u32,
        previous_decorations: &[DecorationSceneSnapshot],
        current_decorations: &[DecorationSceneSnapshot],
    ) -> Self {
        let previous_bounds = native_decoration_bounds_by_id(previous_decorations);
        let current_bounds = native_decoration_bounds_by_id(current_decorations);
        let previous_signatures = previous_decorations
            .iter()
            .map(|snapshot| (snapshot.identity(), snapshot.visual_signature()))
            .collect::<HashMap<_, _>>();
        let current_signatures = current_decorations
            .iter()
            .map(|snapshot| (snapshot.identity(), snapshot.visual_signature()))
            .collect::<HashMap<_, _>>();

        let mut accumulator = Self::for_output(output_width, output_height);
        for (identity, previous_rect) in &previous_bounds {
            let current_rect = current_bounds.get(identity).copied();
            let visual_changed =
                current_signatures.get(identity) != previous_signatures.get(identity);
            if current_rect != Some(*previous_rect) || visual_changed {
                if let Some(previous_rect) =
                    previous_rect.clipped_to_output(output_width, output_height)
                {
                    accumulator.rects.push(previous_rect);
                }
                if let Some(current_rect) = current_rect
                    && let Some(current_rect) =
                        current_rect.clipped_to_output(output_width, output_height)
                {
                    accumulator.rects.push(current_rect);
                }
            }
        }
        for (identity, current_rect) in current_bounds {
            if !previous_bounds.contains_key(&identity)
                && let Some(current_rect) =
                    current_rect.clipped_to_output(output_width, output_height)
            {
                accumulator.rects.push(current_rect);
            }
        }
        accumulator
    }

    #[cfg(test)]
    pub(crate) fn from_render_element_bounds_changes(
        output_width: u32,
        output_height: u32,
        previous_elements: &[RenderSceneElement],
        current_elements: &[RenderSceneElement],
    ) -> Self {
        let previous_rects =
            native_element_bounds_by_id(output_width, output_height, previous_elements);
        let current_rects =
            native_element_bounds_by_id(output_width, output_height, current_elements);

        let mut accumulator = Self::for_output(output_width, output_height);
        for (surface_id, previous_rect) in &previous_rects {
            let current_rect = current_rects.get(surface_id).copied();
            if current_rect != Some(*previous_rect) {
                if let Some(current_rect) = current_rect {
                    accumulator.rects.push(*previous_rect);
                    accumulator.rects.push(current_rect);
                } else {
                    accumulator.rects.push(*previous_rect);
                }
            }
        }
        for (surface_id, current_rect) in current_rects {
            if !previous_rects.contains_key(&surface_id) {
                accumulator.rects.push(current_rect);
            }
        }
        accumulator
    }

    pub(crate) fn extend(&mut self, other: Self) {
        debug_assert_eq!(self.output_width, other.output_width);
        debug_assert_eq!(self.output_height, other.output_height);
        self.rects.extend(other.rects);
    }

    #[cfg(test)]
    pub(crate) fn add_surface(&mut self, surface: &RenderableSurface, origin: (i32, i32)) {
        let element = RenderSceneElement::from_surface(
            surface,
            oblivion_one::compositor::SurfaceTargetRect::new(
                origin.0,
                origin.1,
                surface.width,
                surface.height,
            ),
        );
        self.add_render_element(&element);
    }

    #[cfg(test)]
    pub(crate) fn add_render_element(&mut self, element: &RenderSceneElement) {
        let buffer_size = element.buffer_size();
        for rect in element
            .damage()
            .clipped_rects(buffer_size.width, buffer_size.height)
        {
            for rect in NativeDamageRect::from_render_element_damage(element, rect) {
                if let Some(rect) = rect.clipped_to_output(self.output_width, self.output_height) {
                    self.rects.push(rect);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn rects(&self) -> &[NativeDamageRect] {
        &self.rects
    }

    #[cfg(test)]
    pub(crate) fn summary(&self) -> NativeDamageSummary {
        if self.rects.is_empty() {
            return NativeDamageSummary {
                kind: NativeDamageKind::Empty,
                rects: 0,
                pixels: 0,
            };
        }

        NativeDamageSummary {
            kind: NativeDamageKind::SurfaceDamage,
            rects: self.rects.len(),
            pixels: self
                .rects
                .iter()
                .fold(0u64, |pixels, rect| pixels.saturating_add(rect.pixels())),
        }
    }

    pub(crate) fn into_output_damage(self) -> NativeOutputDamage {
        NativeOutputDamage::surface_damage(self.rects)
    }
}

#[cfg(test)]
pub(crate) fn native_element_bounds_by_id(
    output_width: u32,
    output_height: u32,
    elements: &[RenderSceneElement],
) -> HashMap<RenderSceneElementId, NativeDamageRect> {
    elements
        .iter()
        .filter_map(|element| {
            let rect = NativeDamageRect::from_render_element_bounds(element)?
                .clipped_to_output(output_width, output_height)?;
            Some((element.id(), rect))
        })
        .collect()
}

fn native_decoration_bounds_by_id(
    decorations: &[DecorationSceneSnapshot],
) -> HashMap<(WindowId, u32), NativeDamageRect> {
    decorations
        .iter()
        .filter_map(|snapshot| {
            let (x, y, width, height) = snapshot.bounds();
            if width == 0 || height == 0 {
                return None;
            }
            Some((
                snapshot.identity(),
                NativeDamageRect {
                    x,
                    y,
                    width,
                    height,
                },
            ))
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn native_output_damage_for_repaint(
    width: u32,
    height: u32,
    previous_surfaces: &[RenderableSurface],
    surfaces: &[RenderableSurface],
    cause: RenderGenerationCause,
    render_generation_changed: bool,
) -> NativeOutputDamage {
    native_output_damage_for_repaint_with_cursor(
        width,
        height,
        previous_surfaces,
        surfaces,
        cause,
        render_generation_changed,
        NativeCursorDamageBounds::default(),
    )
}

#[cfg(test)]
pub(crate) fn native_output_damage_for_repaint_with_cursor(
    width: u32,
    height: u32,
    previous_surfaces: &[RenderableSurface],
    surfaces: &[RenderableSurface],
    cause: RenderGenerationCause,
    render_generation_changed: bool,
    cursor_damage: NativeCursorDamageBounds,
) -> NativeOutputDamage {
    let plane_delta_cause = matches!(
        cause,
        RenderGenerationCause::CursorCommit
            | RenderGenerationCause::CursorMotion
            | RenderGenerationCause::CursorState
    );
    let mut damage = if render_generation_changed {
        let mut damage = NativeDamageAccumulator::from_surfaces(width, height, surfaces);
        damage.extend(NativeDamageAccumulator::from_surface_bounds_changes(
            width,
            height,
            previous_surfaces,
            surfaces,
        ));
        let damage = damage.into_output_damage();
        if damage.rects.is_empty() {
            if plane_delta_cause {
                NativeOutputDamage::empty()
            } else if cause.uses_surface_damage()
                || matches!(
                    cause,
                    RenderGenerationCause::WindowMove
                        | RenderGenerationCause::WindowResize
                        | RenderGenerationCause::SurfacePlacement
                )
            {
                NativeOutputDamage::full_output(width, height)
            } else {
                damage
            }
        } else {
            damage
        }
    } else if plane_delta_cause {
        // Cursor overlays are tracked independently by the renderer.  Returning
        // full-output damage here defeats that tracker and turns pointer motion
        // into a primary repaint.  Native callers add the old/new cursor bounds
        // when a software cursor needs a copied framebuffer region.
        NativeOutputDamage::empty()
    } else {
        NativeOutputDamage::full_output(width, height)
    };
    if client_cursor_damage_changed(
        cursor_damage.previous_client.as_ref(),
        cursor_damage.client.as_ref(),
    ) || cursor_damage.previous_software != cursor_damage.software
    {
        damage = damage.union_surface_rects(
            cursor_damage
                .previous_client
                .and_then(|state| state.rect)
                .into_iter()
                .chain(cursor_damage.client.and_then(|state| state.rect))
                .chain(cursor_damage.previous_software)
                .chain(cursor_damage.software),
        );
    }
    damage
}

fn client_cursor_damage_changed(
    previous: Option<&NativeClientCursorDamageState>,
    current: Option<&NativeClientCursorDamageState>,
) -> bool {
    previous.zip(current).map_or(
        previous.is_some() || current.is_some(),
        |(previous, current)| !previous.same_visual_state(current),
    )
}
#[cfg(test)]
pub(crate) fn native_output_damage_for_scene_and_cursor(
    width: u32,
    height: u32,
    previous_surfaces: &[RenderableSurface],
    surfaces: &[RenderableSurface],
    scene_changed: bool,
    cursor_damage: NativeCursorDamageBounds,
) -> NativeOutputDamage {
    native_output_damage_for_scene_and_cursor_with_decorations(
        width,
        height,
        previous_surfaces,
        surfaces,
        &[],
        &[],
        scene_changed,
        cursor_damage,
    )
}

#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "damage test helper mirrors the independent scene and decoration inputs"
)]
pub(crate) fn native_output_damage_for_scene_and_cursor_with_decorations(
    width: u32,
    height: u32,
    previous_surfaces: &[RenderableSurface],
    surfaces: &[RenderableSurface],
    previous_decorations: &[DecorationSceneSnapshot],
    decorations: &[DecorationSceneSnapshot],
    scene_changed: bool,
    cursor_damage: NativeCursorDamageBounds,
) -> NativeOutputDamage {
    let decorations_changed = previous_decorations != decorations;
    let mut damage = if scene_changed {
        let mut scene = NativeDamageAccumulator::from_surfaces(width, height, surfaces);
        scene.extend(NativeDamageAccumulator::from_surface_bounds_changes(
            width,
            height,
            previous_surfaces,
            surfaces,
        ));
        scene.extend(NativeDamageAccumulator::from_decoration_bounds_changes(
            width,
            height,
            previous_decorations,
            decorations,
        ));
        let damage = scene.into_output_damage();
        if damage.is_empty() {
            NativeOutputDamage::full_output(width, height)
        } else {
            damage
        }
    } else if decorations_changed {
        NativeDamageAccumulator::from_decoration_bounds_changes(
            width,
            height,
            previous_decorations,
            decorations,
        )
        .into_output_damage()
    } else {
        NativeOutputDamage::empty()
    };
    if client_cursor_damage_changed(
        cursor_damage.previous_client.as_ref(),
        cursor_damage.client.as_ref(),
    ) || cursor_damage.previous_software != cursor_damage.software
    {
        damage = damage.union_surface_rects(
            cursor_damage
                .previous_client
                .and_then(|state| state.rect)
                .into_iter()
                .chain(cursor_damage.client.and_then(|state| state.rect))
                .chain(cursor_damage.previous_software)
                .chain(cursor_damage.software),
        );
    }
    damage
}

/// Computes repaint from the visual transition between the scene that is
/// actually presented and the exact scene captured for the current frame.
///
/// Logical render-generation bookkeeping may say that a retry is unchanged,
/// but a rejected retry still targets a buffer containing the older presented
/// scene.  Presentation-relative snapshot identity is therefore the damage
/// authority; scheduling generation state must not suppress this transition.
pub(crate) fn native_output_damage_for_scene_snapshots(
    width: u32,
    height: u32,
    previous: &NativeSceneSnapshot,
    current: &NativeSceneSnapshot,
    cursor_damage: NativeCursorDamageBounds,
) -> NativeOutputDamage {
    // Popup/subsurface membership is represented by the exact ordered surface
    // snapshots below. External overlay membership and visibility can change
    // the sampled output outside a bounded surface footprint, so they remain
    // explicit conservative global invalidations.
    if previous.external_overlay_surface_ids != current.external_overlay_surface_ids
        || previous.visibility_signature != current.visibility_signature
        || previous.natural_scale_presentation
        || current.natural_scale_presentation
    {
        return NativeOutputDamage::full_output(width, height);
    }
    let background_matches = !current.background_occlusion.is_empty()
        && previous.background_occlusion == current.background_occlusion;
    let surfaces_match = !current.surface_occlusion.is_empty()
        && previous.surface_occlusion == current.surface_occlusion;
    let stable =
        (background_matches || surfaces_match) && stable_occlusion_scene(previous, current);
    let background = if stable && background_matches {
        current
            .surfaces
            .first()
            .map(|s| (s.surface_id, current.background_occlusion.as_ref()))
    } else {
        None
    };
    let surface_cover = if stable && surfaces_match {
        current.surface_occlusion.as_ref()
    } else {
        &[]
    };
    let mut scene = native_scene_surface_transition_damage(
        width,
        height,
        &previous.surfaces,
        &current.surfaces,
        &previous.decorations,
        &current.decorations,
        background,
        surface_cover,
    );
    // A changed proof may reveal pixels previously omitted from the journal.
    // Conservatively repair the old covered pixels, even if the client did
    // not publish new content damage on this frame.
    if previous.background_occlusion != current.background_occlusion {
        let convert = |r: &NativeDamageRect| {
            r.clipped_to_output(width, height)
                .and_then(|r| oblivion_one::effects::EffectRect::new(r.x, r.y, r.width, r.height))
        };
        if let Some(exposed) = oblivion_one::effects::subtract_occlusion_rects(
            previous
                .background_occlusion
                .iter()
                .filter_map(convert)
                .collect(),
            &current
                .background_occlusion
                .iter()
                .filter_map(convert)
                .collect::<Vec<_>>(),
        ) {
            scene
                .rects
                .extend(exposed.into_iter().map(|r| NativeDamageRect {
                    x: r.x,
                    y: r.y,
                    width: r.width,
                    height: r.height,
                }));
        } else {
            for rect in previous.background_occlusion.iter() {
                push_clipped_scene_rect(&mut scene, width, height, Some(*rect));
            }
        }
    }
    // On any loss of a per-surface proof, repair its old covered pixels.
    // This also handles opacity changes without a client content commit.
    if surface_cover.is_empty() && !previous.surface_occlusion.is_empty() {
        use oblivion_one::effects::{EffectRect, subtract_occlusion_rects};
        let convert = |r: &NativeDamageRect| {
            r.clipped_to_output(width, height)
                .and_then(|r| EffectRect::new(r.x, r.y, r.width, r.height))
        };
        for (id, old_cover) in previous.surface_occlusion.iter() {
            let new_cover = current
                .surface_occlusion
                .iter()
                .find(|(new_id, _)| new_id == id)
                .map_or(&[][..], |(_, cover)| cover.as_ref());
            if old_cover.as_ref() == new_cover {
                continue;
            }
            let exposed = subtract_occlusion_rects(
                old_cover.iter().filter_map(convert).collect(),
                &new_cover
                    .iter()
                    .filter_map(convert)
                    .collect::<smallvec::SmallVec<[_; 8]>>(),
            );
            if let Some(exposed) = exposed {
                scene
                    .rects
                    .extend(exposed.into_iter().map(|r| NativeDamageRect {
                        x: r.x,
                        y: r.y,
                        width: r.width,
                        height: r.height,
                    }));
            } else {
                for rect in old_cover.iter() {
                    push_clipped_scene_rect(&mut scene, width, height, Some(*rect));
                }
            }
        }
    }
    push_surface_membership_transition_damage(
        &mut scene,
        width,
        height,
        &previous.popup_surface_ids,
        &current.popup_surface_ids,
        &previous.surfaces,
        &current.surfaces,
    );
    scene.extend(NativeDamageAccumulator::from_decoration_bounds_changes(
        width,
        height,
        &previous.decorations,
        &current.decorations,
    ));
    push_shadow_transition_damage(
        &mut scene,
        width,
        height,
        &previous.shadows,
        &current.shadows,
    );
    let mut damage = scene.into_output_damage();
    let effect_transition = oblivion_one::effects::effect_transition_damage(
        &oblivion_one::effects::EffectDamageSnapshot::new(
            previous.effect_identity_signature,
            previous.effect_damage.clone(),
        ),
        &oblivion_one::effects::EffectDamageSnapshot::new(
            current.effect_identity_signature,
            current.effect_damage.clone(),
        ),
    );
    if !effect_transition.is_empty() {
        if effect_transition.bounding_rect().is_none() {
            return NativeOutputDamage::full_output(width, height);
        }
        // Old and new effect shapes are scanline regions when rounded; the
        // repaint only needs a cover of them.
        let effect_transition = effect_transition.coarsened();
        damage = damage.union_surface_rects(effect_transition.rects().iter().copied().filter_map(
            |rect| {
                NativeDamageRect {
                    x: rect.x,
                    y: rect.y,
                    width: rect.width,
                    height: rect.height,
                }
                .clipped_to_output(width, height)
            },
        ));
    }
    if client_cursor_damage_changed(
        cursor_damage.previous_client.as_ref(),
        cursor_damage.client.as_ref(),
    ) || cursor_damage.previous_software != cursor_damage.software
    {
        damage = damage.union_surface_rects(
            cursor_damage
                .previous_client
                .and_then(|state| state.rect)
                .into_iter()
                .chain(cursor_damage.client.and_then(|state| state.rect))
                .chain(cursor_damage.previous_software)
                .chain(cursor_damage.software),
        );
    }
    damage
}

fn stable_occlusion_scene(previous: &NativeSceneSnapshot, current: &NativeSceneSnapshot) -> bool {
    !(previous.surfaces.len() != current.surfaces.len()
        || previous.popup_surface_ids != current.popup_surface_ids
        || previous.effect_identity_signature != current.effect_identity_signature
        || previous.physical_effect_damage != current.physical_effect_damage
        || previous
            .surfaces
            .iter()
            .zip(&current.surfaces)
            .any(|(a, b)| {
                a.surface_id != b.surface_id
                    || a.scene_node_id != b.scene_node_id
                    || a.bounds != b.bounds
                    || a.visual_root_surface_id != b.visual_root_surface_id
                    || a.presentation_owner_root_surface_id != b.presentation_owner_root_surface_id
            }))
}

fn push_background_visible_damage(
    accumulator: &mut NativeDamageAccumulator,
    width: u32,
    height: u32,
    surface: &NativeSceneSurfaceSnapshot,
    covers: &[NativeDamageRect],
) -> bool {
    use oblivion_one::effects::EffectRect;
    let input = match &surface.damage {
        NativeSurfaceDamageEvidence::AuthoritativeEmpty => return true,
        NativeSurfaceDamageEvidence::Known(r) => r.as_slice(),
        // Unknown lineage is not suitable for this optimization.
        NativeSurfaceDamageEvidence::HistoryLost => return false,
    };
    if input.len() > 32 {
        return false;
    }
    let convert = |r: &NativeDamageRect| {
        r.clipped_to_output(width, height)
            .and_then(|r| EffectRect::new(r.x, r.y, r.width, r.height))
    };
    let Some(visible) = oblivion_one::effects::subtract_occlusion_rects(
        input.iter().filter_map(convert).collect(),
        &covers.iter().filter_map(convert).collect::<Vec<_>>(),
    ) else {
        return false;
    };
    accumulator
        .rects
        .extend(visible.into_iter().map(|r| NativeDamageRect {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }));
    true
}

fn native_scene_surface_transition_damage(
    output_width: u32,
    output_height: u32,
    previous: &[NativeSceneSurfaceSnapshot],
    current: &[NativeSceneSurfaceSnapshot],
    previous_decorations: &[DecorationSceneSnapshot],
    current_decorations: &[DecorationSceneSnapshot],
    background: Option<(u32, &[NativeDamageRect])>,
    surface_cover: &[(u32, std::sync::Arc<[NativeDamageRect]>)],
) -> NativeDamageAccumulator {
    let previous_by_id = previous
        .iter()
        .map(|surface| (surface.surface_id, surface))
        .collect::<HashMap<_, _>>();
    let current_by_id = current
        .iter()
        .map(|surface| (surface.surface_id, surface))
        .collect::<HashMap<_, _>>();
    let mut accumulator = NativeDamageAccumulator::for_output(output_width, output_height);
    push_order_transition_damage(
        &mut accumulator,
        output_width,
        output_height,
        previous,
        current,
        previous_decorations,
        current_decorations,
    );
    for (surface_id, previous_surface) in &previous_by_id {
        let Some(current_surface) = current_by_id.get(surface_id) else {
            push_clipped_scene_rect(
                &mut accumulator,
                output_width,
                output_height,
                previous_surface.bounds,
            );
            continue;
        };

        // Content identity is deliberately not a footprint authority. An
        // authoritative Empty journal entry means that this same-geometry
        // surface contributes no logical output damage. Output-buffer repair
        // is owned by the target buffer's age/history, not by this identity.
        let visual_changed = previous_surface.bounds != current_surface.bounds;
        if visual_changed {
            push_clipped_scene_rect(
                &mut accumulator,
                output_width,
                output_height,
                previous_surface.bounds,
            );
            push_clipped_scene_rect(
                &mut accumulator,
                output_width,
                output_height,
                current_surface.bounds,
            );
            push_clipped_scene_damage(
                &mut accumulator,
                output_width,
                output_height,
                current_surface,
            );
        } else if !background.is_some_and(|(id, covers)| {
            id == *surface_id
                && push_background_visible_damage(
                    &mut accumulator,
                    output_width,
                    output_height,
                    current_surface,
                    covers,
                )
        }) && !surface_cover
            .iter()
            .find(|(id, _)| *id == *surface_id)
            .is_some_and(|(_, covers)| {
                push_background_visible_damage(
                    &mut accumulator,
                    output_width,
                    output_height,
                    current_surface,
                    covers,
                )
            })
        {
            push_clipped_scene_damage(
                &mut accumulator,
                output_width,
                output_height,
                current_surface,
            );
        }
    }
    for (surface_id, current_surface) in &current_by_id {
        if !previous_by_id.contains_key(surface_id) {
            push_clipped_scene_rect(
                &mut accumulator,
                output_width,
                output_height,
                current_surface.bounds,
            );
            push_clipped_scene_damage(
                &mut accumulator,
                output_width,
                output_height,
                current_surface,
            );
        }
    }
    accumulator
}

fn push_clipped_scene_rect(
    accumulator: &mut NativeDamageAccumulator,
    output_width: u32,
    output_height: u32,
    rect: Option<NativeDamageRect>,
) {
    if let Some(rect) = rect.and_then(|rect| rect.clipped_to_output(output_width, output_height)) {
        accumulator.rects.push(rect);
    }
}

fn push_clipped_scene_damage(
    accumulator: &mut NativeDamageAccumulator,
    output_width: u32,
    output_height: u32,
    surface: &NativeSceneSurfaceSnapshot,
) {
    match &surface.damage {
        NativeSurfaceDamageEvidence::AuthoritativeEmpty => {}
        NativeSurfaceDamageEvidence::Known(damage) => {
            for rect in damage {
                push_clipped_scene_rect(accumulator, output_width, output_height, Some(*rect));
            }
        }
        NativeSurfaceDamageEvidence::HistoryLost => {
            push_clipped_scene_rect(accumulator, output_width, output_height, surface.bounds);
        }
    }
}

fn push_order_transition_damage(
    accumulator: &mut NativeDamageAccumulator,
    output_width: u32,
    output_height: u32,
    previous: &[NativeSceneSurfaceSnapshot],
    current: &[NativeSceneSurfaceSnapshot],
    previous_decorations: &[DecorationSceneSnapshot],
    current_decorations: &[DecorationSceneSnapshot],
) {
    let previous_ids = previous
        .iter()
        .map(|surface| surface.surface_id)
        .collect::<Vec<_>>();
    let current_ids = current
        .iter()
        .map(|surface| surface.surface_id)
        .collect::<Vec<_>>();
    if previous_ids == current_ids {
        return;
    }

    let prefix = previous_ids
        .iter()
        .zip(&current_ids)
        .take_while(|(previous, current)| previous == current)
        .count();
    let maximum_suffix = previous_ids
        .len()
        .saturating_sub(prefix)
        .min(current_ids.len().saturating_sub(prefix));
    let suffix = (0..maximum_suffix)
        .take_while(|offset| {
            previous_ids[previous_ids.len() - 1 - offset]
                == current_ids[current_ids.len() - 1 - offset]
        })
        .count();

    let previous_by_id = previous
        .iter()
        .map(|surface| (surface.surface_id, surface))
        .collect::<HashMap<_, _>>();
    let current_by_id = current
        .iter()
        .map(|surface| (surface.surface_id, surface))
        .collect::<HashMap<_, _>>();
    let changed_previous_ids = &previous_ids[prefix..previous_ids.len().saturating_sub(suffix)];
    let changed_current_ids = &current_ids[prefix..current_ids.len().saturating_sub(suffix)];
    let affected_visual_roots = changed_previous_ids
        .iter()
        .filter_map(|surface_id| {
            previous_by_id
                .get(surface_id)
                .map(|surface| surface.visual_root_surface_id)
        })
        .chain(changed_current_ids.iter().filter_map(|surface_id| {
            current_by_id
                .get(surface_id)
                .map(|surface| surface.visual_root_surface_id)
        }))
        .collect::<HashSet<_>>();

    for surface_id in changed_previous_ids {
        push_clipped_scene_rect(
            accumulator,
            output_width,
            output_height,
            previous_by_id
                .get(surface_id)
                .and_then(|surface| surface.bounds),
        );
    }
    for surface_id in changed_current_ids {
        push_clipped_scene_rect(
            accumulator,
            output_width,
            output_height,
            current_by_id
                .get(surface_id)
                .and_then(|surface| surface.bounds),
        );
    }

    // A visual group owns more than its client surfaces: a decorated root
    // also owns the SSD pixels around the client footprint. Include the old
    // and current bounds of every surface and decoration in an affected
    // group, while keeping popup groups independent from their parent SSD.
    for surface in previous
        .iter()
        .filter(|surface| affected_visual_roots.contains(&surface.visual_root_surface_id))
    {
        push_clipped_scene_rect(accumulator, output_width, output_height, surface.bounds);
    }
    for surface in current
        .iter()
        .filter(|surface| affected_visual_roots.contains(&surface.visual_root_surface_id))
    {
        push_clipped_scene_rect(accumulator, output_width, output_height, surface.bounds);
    }
    for decoration in previous_decorations
        .iter()
        .filter(|decoration| affected_visual_roots.contains(&decoration.identity().1))
    {
        push_clipped_decoration_rect(accumulator, output_width, output_height, decoration);
    }
    for decoration in current_decorations
        .iter()
        .filter(|decoration| affected_visual_roots.contains(&decoration.identity().1))
    {
        push_clipped_decoration_rect(accumulator, output_width, output_height, decoration);
    }
}

fn push_clipped_decoration_rect(
    accumulator: &mut NativeDamageAccumulator,
    output_width: u32,
    output_height: u32,
    decoration: &DecorationSceneSnapshot,
) {
    let (x, y, width, height) = decoration.bounds();
    push_clipped_scene_rect(
        accumulator,
        output_width,
        output_height,
        Some(NativeDamageRect {
            x,
            y,
            width,
            height,
        }),
    );
}

fn push_surface_membership_transition_damage(
    accumulator: &mut NativeDamageAccumulator,
    output_width: u32,
    output_height: u32,
    previous_ids: &[u32],
    current_ids: &[u32],
    previous_surfaces: &[NativeSceneSurfaceSnapshot],
    current_surfaces: &[NativeSceneSurfaceSnapshot],
) {
    let previous_ids = previous_ids.iter().copied().collect::<HashSet<_>>();
    let current_ids = current_ids.iter().copied().collect::<HashSet<_>>();
    let previous_by_id = previous_surfaces
        .iter()
        .map(|surface| (surface.surface_id, surface))
        .collect::<HashMap<_, _>>();
    let current_by_id = current_surfaces
        .iter()
        .map(|surface| (surface.surface_id, surface))
        .collect::<HashMap<_, _>>();
    for surface_id in previous_ids.symmetric_difference(&current_ids) {
        push_clipped_scene_rect(
            accumulator,
            output_width,
            output_height,
            previous_by_id
                .get(surface_id)
                .and_then(|surface| surface.bounds),
        );
        push_clipped_scene_rect(
            accumulator,
            output_width,
            output_height,
            current_by_id
                .get(surface_id)
                .and_then(|surface| surface.bounds),
        );
    }
}

pub(crate) fn native_repaint_cause_label(
    render_generation_cause: RenderGenerationCause,
    render_generation_changed: bool,
    accepted_clients: usize,
    pending_frame_work: bool,
    redraw_requested: bool,
) -> &'static str {
    if render_generation_changed {
        return render_generation_cause.as_str();
    }
    if redraw_requested {
        return "redraw_requested";
    }
    if pending_frame_work {
        return "pending_frame_work";
    }
    if accepted_clients > 0 {
        return "accepted_client";
    }
    "unknown"
}

#[cfg(test)]
#[test]
fn native_scene_snapshot_clone_shares_evidence_and_mutation_detaches() {
    let mut original = NativeSceneSnapshot::default();
    original.popup_surface_ids = vec![1, 2];
    let frozen = original.clone();
    assert!(std::sync::Arc::ptr_eq(&original.0, &frozen.0));
    original.popup_surface_ids.push(3);
    assert_eq!(frozen.popup_surface_ids, [1, 2]);
    assert_eq!(original.popup_surface_ids, [1, 2, 3]);
    assert!(!std::sync::Arc::ptr_eq(&original.0, &frozen.0));
}

#[cfg(test)]
mod background_occlusion_tests {
    use super::*;
    use oblivion_one::effects::EffectRect;
    fn snapshot(cover: Vec<NativeDamageRect>) -> NativeSceneSnapshot {
        let mut scene = NativeSceneSnapshot::default();
        let output = NativeDamageRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let window = NativeDamageRect {
            x: 320,
            y: 180,
            width: 1280,
            height: 720,
        };
        for (id, rect, damage) in [
            (1, output, NativeSurfaceDamageEvidence::Known(vec![output])),
            (2, window, NativeSurfaceDamageEvidence::AuthoritativeEmpty),
        ] {
            scene.surfaces.push(NativeSceneSurfaceSnapshot {
                dmabuf_buffer_id: None,
                scene_node_id: SceneNodeId::from_raw(id as u64).unwrap(),
                surface_id: id,
                visual_root_surface_id: id,
                presentation_owner_root_surface_id: id,
                bounds: Some(rect),
                damage,
                opaque_geometry_valid: false,
                content_generation: 1,
                commit_sequence: 1,
            });
        }
        scene.background_occlusion = cover.into();
        scene
    }
    #[test]
    fn stable_cover_reduces_background_damage_and_exposure_is_repaired() {
        let cover = NativeDamageRect {
            x: 320,
            y: 180,
            width: 1280,
            height: 720,
        };
        let old = snapshot(vec![cover]);
        let mut new = old.clone();
        let damage = native_output_damage_for_scene_snapshots(
            1920,
            1080,
            &old,
            &new,
            NativeCursorDamageBounds::default(),
        );
        assert_eq!(damage.pixels, 1920 * 1080 - 1280 * 720);
        new.surfaces[0].damage = NativeSurfaceDamageEvidence::AuthoritativeEmpty;
        new.background_occlusion = Default::default();
        let damage = native_output_damage_for_scene_snapshots(
            1920,
            1080,
            &old,
            &new,
            NativeCursorDamageBounds::default(),
        );
        assert!(damage.rects.iter().any(|r| r.left() <= cover.left()
            && r.right() >= cover.right()
            && r.top() <= cover.top()
            && r.bottom() >= cover.bottom()));
    }
    #[test]
    fn shrinking_cover_repairs_only_exposed_strip() {
        let old_cover = NativeDamageRect {
            x: 320,
            y: 180,
            width: 1280,
            height: 720,
        };
        let new_cover = NativeDamageRect {
            x: 320,
            y: 180,
            width: 1180,
            height: 720,
        };
        let mut old = snapshot(vec![old_cover]);
        old.surfaces[0].damage = NativeSurfaceDamageEvidence::AuthoritativeEmpty;
        let mut new = old.clone();
        new.background_occlusion = vec![new_cover].into();
        let damage = native_output_damage_for_scene_snapshots(
            1920,
            1080,
            &old,
            &new,
            NativeCursorDamageBounds::default(),
        );
        assert_eq!(damage.pixels, 100 * 720);
        assert_eq!(
            damage.rects,
            vec![NativeDamageRect {
                x: 1500,
                y: 180,
                width: 100,
                height: 720
            }]
        );
    }
    #[test]
    fn moving_or_unknown_background_does_not_lose_damage() {
        let cover = NativeDamageRect {
            x: 320,
            y: 180,
            width: 1280,
            height: 720,
        };
        let old = snapshot(vec![cover]);
        let mut new = old.clone();
        new.surfaces[1].bounds.as_mut().unwrap().x += 10;
        assert!(!stable_occlusion_scene(&old, &new));
        new = old.clone();
        new.surfaces[0].damage = NativeSurfaceDamageEvidence::HistoryLost;
        let damage = native_output_damage_for_scene_snapshots(
            1920,
            1080,
            &old,
            &new,
            NativeCursorDamageBounds::default(),
        );
        assert_eq!(damage.pixels, 1920 * 1080);
    }
    #[test]
    fn intermediate_shrinking_cover_repairs_only_newly_exposed_strip() {
        let old_cover = NativeDamageRect {
            x: 320,
            y: 180,
            width: 1280,
            height: 720,
        };
        let new_cover = NativeDamageRect {
            width: 1180,
            ..old_cover
        };
        let mut old = snapshot(Vec::new());
        for surface in &mut old.surfaces {
            surface.damage = NativeSurfaceDamageEvidence::AuthoritativeEmpty;
        }
        old.surface_occlusion = vec![(2, std::sync::Arc::from([old_cover]))].into();
        let mut new = old.clone();
        new.surface_occlusion = vec![(2, std::sync::Arc::from([new_cover]))].into();
        let damage = native_output_damage_for_scene_snapshots(
            1920,
            1080,
            &old,
            &new,
            NativeCursorDamageBounds::default(),
        );
        assert_eq!(damage.pixels, 100 * 720);
    }

    #[test]
    fn intermediate_window_damage_is_culled_and_exposure_repaired() {
        let covered = NativeDamageRect {
            x: 320,
            y: 180,
            width: 1280,
            height: 720,
        };
        let mut old = snapshot(Vec::new());
        old.surfaces[0].damage = NativeSurfaceDamageEvidence::AuthoritativeEmpty;
        old.surfaces[1].damage = NativeSurfaceDamageEvidence::Known(vec![covered]);
        old.surface_occlusion = vec![(2, std::sync::Arc::from([covered]))].into();
        let new = old.clone();
        let damage = native_output_damage_for_scene_snapshots(
            1920,
            1080,
            &old,
            &new,
            NativeCursorDamageBounds::default(),
        );
        assert_eq!(damage.pixels, 0);
        let mut revealed = new;
        revealed.surfaces[1].damage = NativeSurfaceDamageEvidence::AuthoritativeEmpty;
        revealed.surface_occlusion = Default::default();
        let damage = native_output_damage_for_scene_snapshots(
            1920,
            1080,
            &old,
            &revealed,
            NativeCursorDamageBounds::default(),
        );
        assert_eq!(damage.pixels, 1280 * 720);
    }

    #[test]
    fn exact_subtraction_keeps_every_uncovered_pixel() {
        let r = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let c = EffectRect::new(320, 180, 1280, 720).unwrap();
        let visible = oblivion_one::effects::subtract_occlusion_rects(vec![r], &[c]).unwrap();
        assert_eq!(visible.len(), 4);
        assert_eq!(
            visible
                .iter()
                .map(|r| u64::from(r.width) * u64::from(r.height))
                .sum::<u64>(),
            1920 * 1080 - 1280 * 720
        );
        assert!(visible.iter().all(|r| r.intersect(c).is_none()));
    }
    #[test]
    fn capture_hole_is_never_claimed_opaque() {
        let cover = EffectRect::new(100, 100, 1000, 700).unwrap();
        let protected = EffectRect::new(300, 200, 400, 300).unwrap();
        let proof =
            oblivion_one::effects::subtract_occlusion_rects(vec![cover], &[protected]).unwrap();
        let visible = oblivion_one::effects::subtract_occlusion_rects(
            vec![EffectRect::new(0, 0, 1920, 1080).unwrap()],
            &proof,
        )
        .unwrap();
        assert!(visible.iter().any(|r| r.contains_rect(protected)));
        assert!(
            oblivion_one::effects::subtract_occlusion_rects(vec![cover], &[protected; 33])
                .is_none()
        );
    }
}
