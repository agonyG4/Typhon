use rustc_hash::FxHashMap as HashMap;

use oblivion_one::compositor::VisualGroupId;

use super::{
    geometry::{EglDrawCommand, EglDrawLayer, EglRect, EglTexturedVertex, SurfaceSampling},
    scene::EglSceneSurfaceSignature,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::egl_renderer) struct EglCheckpointRectBits([u32; 4]);

impl EglCheckpointRectBits {
    pub(in crate::egl_renderer) fn from_rect(rect: EglRect) -> Self {
        Self([
            rect.x().to_bits(),
            rect.y().to_bits(),
            rect.width().to_bits(),
            rect.height().to_bits(),
        ])
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::egl_renderer) enum EglCheckpointPixelSourceIdentity {
    Layer(EglDrawLayer),
    Surface(EglSceneSurfaceSignature),
    #[cfg(feature = "wallpaper-runtime")]
    NativeWallpaper(u64),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::egl_renderer) struct EglCheckpointCommandCausalSnapshot {
    pub(in crate::egl_renderer) layer: EglDrawLayer,
    pub(in crate::egl_renderer) visual_group: Option<VisualGroupId>,
    pub(in crate::egl_renderer) bounds: EglCheckpointRectBits,
    pub(in crate::egl_renderer) opaque_regions: Vec<EglCheckpointRectBits>,
    pub(in crate::egl_renderer) presentation_clip: Option<EglCheckpointRectBits>,
    pub(in crate::egl_renderer) corner_mask: Option<[u32; 5]>,
    pub(in crate::egl_renderer) shadow_mask: Option<[u32; 11]>,
    pub(in crate::egl_renderer) vertex_start: u32,
    pub(in crate::egl_renderer) vertex_count: u32,
    pub(in crate::egl_renderer) sampling: SurfaceSampling,
    pub(in crate::egl_renderer) presentation_opacity_bits: u32,
    pub(in crate::egl_renderer) presentation_owner_root: Option<u32>,
    pub(in crate::egl_renderer) vertices: Vec<[u32; 4]>,
    pub(in crate::egl_renderer) pixel_source: Option<EglCheckpointPixelSourceIdentity>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::egl_renderer) struct EglCheckpointSceneCausalSnapshot {
    pub(in crate::egl_renderer) output_size: (u32, u32),
    pub(in crate::egl_renderer) commands: Vec<EglCheckpointCommandCausalSnapshot>,
    pub(in crate::egl_renderer) presentation_visual_group_owners:
        std::collections::HashMap<VisualGroupId, u32>,
}

// A bounded pool for temporarily inactive commands. Only empty vectors are
// retained here, never causal evidence or buffer identities.
#[derive(Default)]
pub(in crate::egl_renderer) struct CheckpointCommandArena {
    spare: Vec<(Vec<[u32; 4]>, Vec<EglCheckpointRectBits>)>,
    bytes: usize,
    last_recycle: Option<std::time::Instant>,
    pub(in crate::egl_renderer) reused: usize,
}

impl CheckpointCommandArena {
    const MAX_BYTES: usize = 256 * 1024;
    const MAX_COMMANDS: usize = 512;
    pub(in crate::egl_renderer) fn begin(&mut self, now: std::time::Instant) {
        self.reused = 0;
        if self.last_recycle.is_some_and(|last| {
            now.saturating_duration_since(last) >= std::time::Duration::from_secs(15)
        }) {
            self.spare = Vec::new();
            self.bytes = 0;
            self.last_recycle = None;
        }
    }
    fn recycle(&mut self, mut vertices: Vec<[u32; 4]>, mut opaque: Vec<EglCheckpointRectBits>) {
        let bytes = vertices
            .capacity()
            .saturating_mul(16)
            .saturating_add(opaque.capacity().saturating_mul(16));
        if bytes == 0
            || self.spare.len() >= Self::MAX_COMMANDS
            || self.bytes.saturating_add(bytes) > Self::MAX_BYTES
        {
            return;
        }
        vertices.clear();
        opaque.clear();
        self.bytes += bytes;
        self.spare.push((vertices, opaque));
    }
    fn take(&mut self) -> (Vec<[u32; 4]>, Vec<EglCheckpointRectBits>) {
        if let Some((vertices, opaque)) = self.spare.pop() {
            self.bytes -= vertices.capacity() * 16 + opaque.capacity() * 16;
            self.reused += 1;
            (vertices, opaque)
        } else {
            (Vec::new(), Vec::new())
        }
    }
    pub(in crate::egl_renderer) fn reserved_bytes(&self) -> usize {
        self.bytes
            + self.spare.capacity()
                * std::mem::size_of::<(Vec<[u32; 4]>, Vec<EglCheckpointRectBits>)>()
    }
}

/// Unchanged opaque ordinary draws overwrite earlier ordinary-prefix
/// damage. Only exact source identity, unmasked opacity and inward
/// coverage may authorize subtraction. Effect dependencies themselves
/// are accounted separately by the caller and are never subtracted here.
fn subtract_stable_opaque_prefix_coverage(
    damage: &mut oblivion_one::effects::EffectRegion,
    command: &EglCheckpointCommandCausalSnapshot,
    output: oblivion_one::effects::EffectRect,
) {
    use oblivion_one::effects::{EffectRect, EffectRegion};
    if damage.is_empty()
        || damage.rects().len() > 32
        || command.opaque_regions.is_empty()
        || command.opaque_regions.len() > 8
        || !matches!(command.layer, EglDrawLayer::Surface(_))
        || !matches!(
            command.pixel_source,
            Some(EglCheckpointPixelSourceIdentity::Surface(_))
        )
        || command.presentation_opacity_bits != 1.0_f32.to_bits()
        || command.corner_mask.is_some()
        || command.shadow_mask.is_some()
    {
        return;
    }
    // The draw path forces opaque alpha only for a whole-quad opaque
    // promise. A partial client region is not sufficient for a new causal
    // proof: scaled linear sampling can mix alpha across its edge.
    let [bx, by, bw, bh] = command.bounds.0.map(f32::from_bits);
    if !command.opaque_regions.iter().any(|bits| {
        let [x, y, w, h] = bits.0.map(f32::from_bits);
        x <= bx && y <= by && x + w >= bx + bw && y + h >= by + bh
    }) {
        return;
    }
    let inward = |bits: EglCheckpointRectBits| -> Option<EffectRect> {
        let [x, y, w, h] = bits.0.map(f32::from_bits);
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
            return None;
        }
        let left = x.ceil().max(output.x as f32);
        let top = y.ceil().max(output.y as f32);
        let right = (x + w).floor().min(output.right() as f32);
        let bottom = (y + h).floor().min(output.bottom() as f32);
        if right <= left || bottom <= top {
            return None;
        }
        EffectRect::new(
            left as i32,
            top as i32,
            (right - left) as u32,
            (bottom - top) as u32,
        )
    };
    let Some(mut bounds) = inward(command.bounds) else {
        return;
    };
    if let Some(clip) = command.presentation_clip {
        let Some(clipped) = inward(clip).and_then(|clip| bounds.intersect(clip)) else {
            return;
        };
        bounds = clipped;
    }
    for opaque in &command.opaque_regions {
        if damage.rects().len() > 32 {
            break;
        }
        if let Some(coverage) = inward(*opaque).and_then(|rect| bounds.intersect(rect))
            && damage.intersects_rect(coverage)
        {
            // Subtract one exact rectangle at a time. A bounded region
            // overflow may overestimate damage, but must never enlarge cover.
            *damage = damage.subtract(&EffectRegion::from_rect(coverage));
        }
    }
}

fn vertex_bits(vertex: &EglTexturedVertex) -> [u32; 4] {
    [
        vertex.position[0].to_bits(),
        vertex.position[1].to_bits(),
        vertex.uv[0].to_bits(),
        vertex.uv[1].to_bits(),
    ]
}

/// Preserve allocation and content for unchanged geometry. This is an exact
/// comparison, including signed zero and NaN bits, not a topology/hash proof.
fn refresh_exact_vec<T: PartialEq>(
    target: &mut Vec<T>,
    input: impl ExactSizeIterator<Item = T> + Clone,
) -> bool {
    if target.len() == input.len()
        && target
            .iter()
            .zip(input.clone())
            .all(|(old, new)| *old == new)
    {
        return false;
    }
    target.clear();
    target.extend(input);
    true
}

impl EglCheckpointSceneCausalSnapshot {
    #[cfg(test)]
    pub(in crate::egl_renderer) fn new(
        output_size: (u32, u32),
        commands: &[EglDrawCommand],
        vertices: &[EglTexturedVertex],
        surface_signatures: &[EglSceneSurfaceSignature],
        presentation_opacities: &[f32],
        presentation_visual_group_owners: &std::collections::HashMap<VisualGroupId, u32>,
    ) -> Self {
        let mut snapshot = Self {
            output_size,
            commands: Vec::new(),
            presentation_visual_group_owners: Default::default(),
        };
        snapshot.refresh(
            output_size,
            commands,
            vertices,
            surface_signatures,
            presentation_opacities,
            presentation_visual_group_owners,
            &mut HashMap::default(),
        );
        snapshot
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::egl_renderer) fn refresh(
        &mut self,
        output_size: (u32, u32),
        commands: &[EglDrawCommand],
        vertices: &[EglTexturedVertex],
        surface_signatures: &[EglSceneSurfaceSignature],
        presentation_opacities: &[f32],
        presentation_visual_group_owners: &std::collections::HashMap<VisualGroupId, u32>,
        signatures: &mut HashMap<u32, EglSceneSurfaceSignature>,
    ) {
        self.refresh_with_arena(
            output_size,
            commands,
            vertices,
            surface_signatures,
            presentation_opacities,
            presentation_visual_group_owners,
            signatures,
            &mut CheckpointCommandArena::default(),
        );
    }

    /// Refresh the current frame's evidence in place. Retained checkpoints own
    /// independent snapshots; no historical evidence is mutated by this call.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::egl_renderer) fn refresh_with_arena(
        &mut self,
        output_size: (u32, u32),
        commands: &[EglDrawCommand],
        vertices: &[EglTexturedVertex],
        surface_signatures: &[EglSceneSurfaceSignature],
        presentation_opacities: &[f32],
        presentation_visual_group_owners: &std::collections::HashMap<VisualGroupId, u32>,
        signatures: &mut HashMap<u32, EglSceneSurfaceSignature>,
        arena: &mut CheckpointCommandArena,
    ) {
        signatures.clear();
        signatures.extend(
            surface_signatures
                .iter()
                .map(|signature| (signature.surface_id, *signature)),
        );
        self.output_size = output_size;
        self.recycle_tail(commands.len(), arena);
        self.commands
            .reserve(commands.len().saturating_sub(self.commands.len()));
        for (command_index, command) in commands.iter().enumerate() {
            let (mut command_vertices, mut opaque_regions) =
                if let Some(previous) = self.commands.get_mut(command_index) {
                    (
                        std::mem::take(&mut previous.vertices),
                        std::mem::take(&mut previous.opaque_regions),
                    )
                } else {
                    arena.take()
                };
            let start = usize::try_from(command.vertex_start).ok();
            let end = start.and_then(|start| {
                usize::try_from(command.vertex_count)
                    .ok()
                    .and_then(|count| start.checked_add(count))
            });
            let source_vertices = start
                .zip(end)
                .and_then(|(start, end)| vertices.get(start..end));
            refresh_exact_vec(
                &mut command_vertices,
                source_vertices.unwrap_or(&[]).iter().map(vertex_bits),
            );
            refresh_exact_vec(
                &mut opaque_regions,
                command
                    .opaque_regions
                    .iter()
                    .copied()
                    .map(EglCheckpointRectBits::from_rect),
            );
            let pixel_source = match command.layer {
                EglDrawLayer::Surface(surface_id) => signatures
                    .get(&surface_id)
                    .copied()
                    .map(EglCheckpointPixelSourceIdentity::Surface),
                EglDrawLayer::Solid(_)
                | EglDrawLayer::SolidRgba(_)
                | EglDrawLayer::DecorationAsset(_) => {
                    Some(EglCheckpointPixelSourceIdentity::Layer(command.layer))
                }
                EglDrawLayer::LifecycleOverlay(_)
                | EglDrawLayer::LifecycleResolvedVisual(_)
                | EglDrawLayer::ResizeMorph(_)
                | EglDrawLayer::Cursor => None,
            };
            let refreshed = EglCheckpointCommandCausalSnapshot {
                layer: command.layer,
                visual_group: command.visual_group,
                bounds: EglCheckpointRectBits::from_rect(command.bounds),
                opaque_regions,
                presentation_clip: command
                    .presentation_clip
                    .map(EglCheckpointRectBits::from_rect),
                corner_mask: command.corner_mask.map(|mask| mask.bits()),
                shadow_mask: command.shadow_mask.map(|mask| mask.bits()),
                vertex_start: command.vertex_start,
                vertex_count: command.vertex_count,
                sampling: command.sampling,
                presentation_opacity_bits: (presentation_opacities
                    .get(command_index)
                    .copied()
                    .unwrap_or(1.0)
                    * command.surface_alpha)
                    .to_bits(),
                presentation_owner_root: command
                    .visual_group
                    .and_then(|group| presentation_visual_group_owners.get(&group).copied()),
                vertices: command_vertices,
                pixel_source: pixel_source.filter(|_| source_vertices.is_some()),
            };
            if let Some(previous) = self.commands.get_mut(command_index) {
                *previous = refreshed;
            } else {
                self.commands.push(refreshed);
            }
        }
        self.presentation_visual_group_owners.clear();
        self.presentation_visual_group_owners.extend(
            presentation_visual_group_owners
                .iter()
                .map(|(&group, &owner)| (group, owner)),
        );
        signatures.clear();
    }

    /// The native wallpaper substitutes this exact draw layer without
    /// updating the Wayland commit sequence. Mark all copies (including a
    /// workspace echo) so ordinary prefix/region proofs see the new pixels.
    #[cfg(feature = "wallpaper-runtime")]
    pub(in crate::egl_renderer) fn mark_native_wallpaper(
        &mut self,
        layer: EglDrawLayer,
        revision: u64,
    ) -> bool {
        let mut proven = true;
        for command in self
            .commands
            .iter_mut()
            .filter(|command| command.layer == layer)
        {
            if command.pixel_source.is_some() {
                command.pixel_source =
                    Some(EglCheckpointPixelSourceIdentity::NativeWallpaper(revision));
            } else {
                proven = false;
            }
        }
        proven
    }

    pub(in crate::egl_renderer) fn recycle_tail(
        &mut self,
        len: usize,
        arena: &mut CheckpointCommandArena,
    ) {
        if self.commands.len() > len {
            arena.last_recycle = Some(std::time::Instant::now());
            // Reverse order so an unchanged index preferentially receives its
            // original buffers when the scene grows again.
            for command in self.commands.drain(len..).rev() {
                arena.recycle(command.vertices, command.opaque_regions);
            }
        }
    }

    pub(in crate::egl_renderer) fn copy_from_arena(
        &mut self,
        source: &Self,
        arena: &mut CheckpointCommandArena,
    ) {
        self.output_size = source.output_size;
        self.recycle_tail(source.commands.len(), arena);
        self.commands
            .reserve(source.commands.len().saturating_sub(self.commands.len()));
        for (i, src) in source.commands.iter().enumerate() {
            // Content-only changes are common (video/game buffer commits).
            // Avoid comparing large geometry twice when source identity differs.
            if self
                .commands
                .get(i)
                .is_some_and(|dst| dst.pixel_source == src.pixel_source && dst == src)
            {
                continue;
            }
            let (mut vertices, mut opaque_regions) = if let Some(dst) = self.commands.get_mut(i) {
                (
                    std::mem::take(&mut dst.vertices),
                    std::mem::take(&mut dst.opaque_regions),
                )
            } else {
                arena.take()
            };
            refresh_exact_vec(&mut vertices, src.vertices.iter().copied());
            refresh_exact_vec(&mut opaque_regions, src.opaque_regions.iter().copied());
            let command = EglCheckpointCommandCausalSnapshot {
                layer: src.layer,
                visual_group: src.visual_group,
                bounds: src.bounds,
                opaque_regions,
                presentation_clip: src.presentation_clip,
                corner_mask: src.corner_mask,
                shadow_mask: src.shadow_mask,
                vertex_start: src.vertex_start,
                vertex_count: src.vertex_count,
                sampling: src.sampling,
                presentation_opacity_bits: src.presentation_opacity_bits,
                presentation_owner_root: src.presentation_owner_root,
                vertices,
                pixel_source: src.pixel_source,
            };
            if let Some(dst) = self.commands.get_mut(i) {
                *dst = command;
            } else {
                self.commands.push(command);
            }
        }
        self.presentation_visual_group_owners.clear();
        self.presentation_visual_group_owners.extend(
            source
                .presentation_visual_group_owners
                .iter()
                .map(|(&g, &o)| (g, o)),
        );
    }

    pub(in crate::egl_renderer) fn trim_spare_capacity(&mut self) {
        for c in &mut self.commands {
            if c.vertices.capacity() > c.vertices.len().saturating_mul(2).max(128) {
                c.vertices.shrink_to_fit();
            }
            if c.opaque_regions.capacity() > c.opaque_regions.len().saturating_mul(2).max(128) {
                c.opaque_regions.shrink_to_fit();
            }
        }
        if self.commands.capacity() > self.commands.len().saturating_mul(2).max(512) {
            self.commands.shrink_to_fit();
        }
        if self.presentation_visual_group_owners.capacity()
            > self
                .presentation_visual_group_owners
                .len()
                .saturating_mul(2)
                .max(512)
        {
            self.presentation_visual_group_owners.shrink_to_fit();
        }
    }

    pub(in crate::egl_renderer) fn presentation_owner_for_visual_group(
        &self,
        visual_group: Option<VisualGroupId>,
    ) -> Option<u32> {
        visual_group.and_then(|group| self.presentation_visual_group_owners.get(&group).copied())
    }

    pub(in crate::egl_renderer) fn unchanged_command_prefix_len(&self, current: &Self) -> usize {
        if self.output_size != current.output_size {
            return 0;
        }
        self.commands
            .iter()
            .zip(&current.commands)
            .take_while(|(previous, current)| {
                previous.pixel_source.is_some()
                    && current.pixel_source.is_some()
                    && previous == current
            })
            .count()
    }

    /// Whether the first `end` commands differ from `current` only in the
    /// pixels of surfaces drawn with unchanged geometry, clip, opacity and
    /// opaque regions. Where those pixels changed is then bounded by the
    /// frame's surface damage.
    pub(in crate::egl_renderer) fn only_surface_content_changed_before(
        &self,
        current: &Self,
        end: usize,
    ) -> bool {
        if self.output_size != current.output_size
            || self.commands.len() < end
            || current.commands.len() < end
        {
            return false;
        }
        self.commands[..end]
            .iter()
            .zip(&current.commands[..end])
            .all(|(previous, current)| {
                let same_pixels_or_surface_content =
                    match (previous.pixel_source, current.pixel_source) {
                        (Some(previous_source), Some(current_source)) => {
                            previous_source == current_source
                                || match (previous_source, current_source) {
                                    (
                                        EglCheckpointPixelSourceIdentity::Surface(previous),
                                        EglCheckpointPixelSourceIdentity::Surface(current),
                                    ) => previous.same_placement_as(&current),
                                    _ => false,
                                }
                        }
                        _ => false,
                    };
                same_pixels_or_surface_content
                    && previous.layer == current.layer
                    && previous.visual_group == current.visual_group
                    && previous.bounds == current.bounds
                    && previous.opaque_regions == current.opaque_regions
                    && previous.presentation_clip == current.presentation_clip
                    && previous.corner_mask == current.corner_mask
                    && previous.shadow_mask == current.shadow_mask
                    && previous.vertex_start == current.vertex_start
                    && previous.vertex_count == current.vertex_count
                    && previous.sampling == current.sampling
                    && previous.presentation_opacity_bits == current.presentation_opacity_bits
                    && previous.presentation_owner_root == current.presentation_owner_root
                    && previous.vertices == current.vertices
            })
    }

    /// Where the first `end` commands may draw different pixels in `current`,
    /// in output pixels. A command whose only change is its surface's
    /// committed content contributes that surface's damage; any other change
    /// contributes its previous and current bounds, which hold everything it
    /// draws. Later unchanged opaque surfaces can overwrite earlier damage.
    /// `None` when the commands cannot be paired one to one (count,
    /// layer or group changed) or a change has no bounded evidence.
    pub(in crate::egl_renderer) fn prefix_change_damage(
        &self,
        current: &Self,
        end: usize,
        surface_damage: &rustc_hash::FxHashMap<u32, oblivion_one::effects::EffectRegion>,
        allow_opaque_overwrite: bool,
    ) -> Option<oblivion_one::effects::EffectRegion> {
        use oblivion_one::effects::{EffectRect, EffectRegion};
        if self.output_size != current.output_size
            || self.commands.len() < end
            || current.commands.len() < end
        {
            return None;
        }
        let output = EffectRect::new(0, 0, self.output_size.0, self.output_size.1)?;
        let bounds_rect = |bits: EglCheckpointRectBits| {
            let [x, y, width, height] = bits.0.map(f32::from_bits);
            if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite()) {
                return None;
            }
            let left = x.floor().max(0.0);
            let top = y.floor().max(0.0);
            let right = (x + width).ceil().min(self.output_size.0 as f32);
            let bottom = (y + height).ceil().min(self.output_size.1 as f32);
            Some(
                (right > left && bottom > top)
                    .then(|| {
                        EffectRect::new(
                            left as i32,
                            top as i32,
                            (right - left) as u32,
                            (bottom - top) as u32,
                        )
                    })
                    .flatten()
                    .and_then(|rect| rect.intersect(output)),
            )
        };
        let mut damage = EffectRegion::empty();
        for (previous, current) in self.commands[..end].iter().zip(&current.commands[..end]) {
            if previous.layer != current.layer || previous.visual_group != current.visual_group {
                return None;
            }
            let (Some(previous_source), Some(current_source)) =
                (previous.pixel_source, current.pixel_source)
            else {
                return None;
            };
            // A shifted vertex range alone draws the same pixels.
            let same_drawing = previous.bounds == current.bounds
                && previous.opaque_regions == current.opaque_regions
                && previous.presentation_clip == current.presentation_clip
                && previous.corner_mask == current.corner_mask
                && previous.shadow_mask == current.shadow_mask
                && previous.vertex_count == current.vertex_count
                && previous.sampling == current.sampling
                && previous.presentation_opacity_bits == current.presentation_opacity_bits
                && previous.presentation_owner_root == current.presentation_owner_root
                && previous.vertices == current.vertices;
            if same_drawing && previous_source == current_source {
                if allow_opaque_overwrite {
                    subtract_stable_opaque_prefix_coverage(&mut damage, current, output);
                }
                continue;
            }
            let same_placement = match (previous_source, current_source) {
                (
                    EglCheckpointPixelSourceIdentity::Surface(previous),
                    EglCheckpointPixelSourceIdentity::Surface(current),
                ) => previous
                    .same_placement_as(&current)
                    .then_some(current.surface_id),
                _ => None,
            };
            if same_drawing && let Some(surface_id) = same_placement {
                damage = damage.union(surface_damage.get(&surface_id)?);
                continue;
            }
            for bits in [previous.bounds, current.bounds] {
                if let Some(rect) = bounds_rect(bits)? {
                    damage.push(rect);
                }
            }
        }
        Some(damage)
    }

    /// Names the first field that ends the unchanged prefix at `index`, for
    /// the causal trace.
    pub(in crate::egl_renderer) fn command_difference(
        &self,
        current: &Self,
        index: usize,
    ) -> &'static str {
        if self.output_size != current.output_size {
            return "output_size";
        }
        let (Some(previous), Some(current)) =
            (self.commands.get(index), current.commands.get(index))
        else {
            return "command_count";
        };
        if previous.pixel_source.is_none() || current.pixel_source.is_none() {
            "no_pixel_source"
        } else if previous.layer != current.layer {
            "layer"
        } else if previous.pixel_source != current.pixel_source {
            "pixel_source"
        } else if previous.bounds != current.bounds {
            "bounds"
        } else if previous.vertices != current.vertices
            || previous.vertex_start != current.vertex_start
            || previous.vertex_count != current.vertex_count
        {
            "vertices"
        } else if previous.presentation_opacity_bits != current.presentation_opacity_bits {
            "opacity"
        } else if previous.presentation_clip != current.presentation_clip
            || previous.corner_mask != current.corner_mask
            || previous.shadow_mask != current.shadow_mask
        {
            "clip"
        } else if previous.opaque_regions != current.opaque_regions {
            "opaque_regions"
        } else if previous.visual_group != current.visual_group
            || previous.presentation_owner_root != current.presentation_owner_root
        {
            "visual_group"
        } else {
            "sampling"
        }
    }

    pub(in crate::egl_renderer) fn command_layer_debug(&self, index: usize) -> String {
        self.commands.get(index).map_or_else(
            || "none".to_owned(),
            |command| format!("{:?}", command.layer),
        )
    }
}

/// Evidence for the final contribution, separate from the region-free retained
/// texture identity used during interactive resize.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::egl_renderer) struct CheckpointCompositeEvidence {
    pub(in crate::egl_renderer) region: oblivion_one::effects::EffectRegion,
    /// Draw position of a composite that samples the shared backdrop. The
    /// composition boundary only covers instances with their own capture.
    pub(in crate::egl_renderer) shared_backdrop_draw_end: Option<usize>,
    capture_domain: oblivion_one::effects::EffectRect,
    capture_size: (u32, u32),
    capture_space: oblivion_one::effects::EffectWorkingSpace,
    capture_origin: oblivion_one::effects::GraphTextureOrigin,
    sample_radius: (u32, u32),
    input_domain: oblivion_one::effects::EffectRect,
    input_size: (u32, u32),
    input_space: oblivion_one::effects::EffectWorkingSpace,
    input_origin: oblivion_one::effects::GraphTextureOrigin,
    color_conversion: oblivion_one::effects::EffectColorConversion,
    encode_output: bool,
    visual_group: Option<VisualGroupId>,
    coverage: Option<oblivion_one::effects::EffectCoverage>,
    opacity_bits: u32,
    clip: Option<EglCheckpointRectBits>,
    alpha_mode: oblivion_one::effects::EffectAlphaMode,
    terminal: Option<oblivion_one::effects::CompiledTerminalKawaseComposite>,
}

pub(in crate::egl_renderer) fn checkpoint_composite_evidence(
    scene: &super::scene_state::SceneRenderState,
    graph: &oblivion_one::effects::CompiledFrameGraph,
    instance: &oblivion_one::effects::CompiledEffectInstance,
) -> Option<CheckpointCompositeEvidence> {
    use oblivion_one::effects::{GraphTextureSource, RenderPassKind};
    let mut passes = graph
        .passes
        .iter()
        .filter(|pass| pass.instance == instance.id);
    let capture = passes
        .clone()
        .find(|pass| pass.kind == RenderPassKind::SceneCapture);
    let mut composites = passes
        .clone()
        .filter(|pass| pass.kind == RenderPassKind::Composite);
    let composite = composites.next()?;
    if composites.next().is_some()
        || passes.any(|pass| {
            matches!(
                pass.kind,
                RenderPassKind::SurfaceCapture | RenderPassKind::OutputPostProcess
            )
        })
        || !matches!(
            composite.anchor,
            oblivion_one::compositor::EffectAnchor::BeforeSurface(_)
        )
        || composite.inputs.len() != 1
    {
        return None;
    }
    let output = graph
        .textures
        .iter()
        .find(|texture| Some(texture.id) == composite.output)?;
    if output.source != GraphTextureSource::Output {
        return None;
    }
    let captured = match capture {
        Some(capture) => graph
            .textures
            .iter()
            .find(|texture| Some(texture.id) == capture.output)?,
        None => graph.textures.iter().find(|texture| {
            texture.source == GraphTextureSource::PrecomputedBackdrop
                && graph
                    .passes
                    .iter()
                    .any(|pass| pass.instance == instance.id && pass.inputs.contains(&texture.id))
        })?,
    };
    let shared_backdrop_draw_end = capture.is_none().then(|| {
        super::effects::composition_range_with_metadata(
            &scene.commands,
            &scene.capture_layers,
            &scene.capture_visual_groups,
            composite.anchor,
            composite.visual_group,
            composite.anchor_scope,
        )
        .0
    });
    let input = graph
        .textures
        .iter()
        .find(|texture| texture.id == composite.inputs[0])?;
    Some(CheckpointCompositeEvidence {
        region: instance.output_influence_region.clone(),
        shared_backdrop_draw_end,
        capture_domain: captured.domain,
        capture_size: (captured.width, captured.height),
        capture_space: captured.working_space,
        capture_origin: captured.origin,
        sample_radius: instance.sample_radius,
        input_domain: input.domain,
        input_size: (input.width, input.height),
        input_space: input.working_space,
        input_origin: input.origin,
        color_conversion: composite.color_conversion,
        encode_output: composite.encode_output,
        visual_group: composite.visual_group,
        coverage: composite.coverage.clone(),
        opacity_bits: composite
            .composite_opacity
            .map_or_else(
                || scene.presentation_opacity_for_visual_group(composite.visual_group),
                |opacity| opacity.clamp(0.0, 1.0),
            )
            .to_bits(),
        clip: scene
            .presentation_clip_for_visual_group(composite.visual_group)
            .map(EglCheckpointRectBits::from_rect),
        alpha_mode: composite.alpha_mode,
        terminal: composite.terminal_kawase.clone(),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::egl_renderer) struct CheckpointEffectCausalState {
    pub(in crate::egl_renderer) semantic_signature: u64,
    pub(in crate::egl_renderer) composite_evidence: Option<CheckpointCompositeEvidence>,
    pub(in crate::egl_renderer) frame_demand: oblivion_one::effects::EffectFrameDemand,
    pub(in crate::egl_renderer) causal_backdrop_only: bool,
    pub(in crate::egl_renderer) capture_owner_root: Option<u32>,
    pub(in crate::egl_renderer) composition_boundary: Option<(
        usize,
        oblivion_one::compositor::EffectAnchor,
        Option<VisualGroupId>,
        oblivion_one::compositor::EffectAnchorScope,
    )>,
    pub(in crate::egl_renderer) dependencies: Vec<oblivion_one::effects::EffectInstanceId>,
}

/// Replacement composites can advance the scene cursor past ordinary
/// draws. Their opacity cannot be inferred from the ordinary command list.
pub(in crate::egl_renderer) fn graph_preserves_ordinary_prefix(
    graph: &oblivion_one::effects::CompiledFrameGraph,
) -> bool {
    use oblivion_one::{compositor::EffectAnchor, effects::RenderPassKind};
    !graph.passes.iter().any(|pass| {
        matches!(
            pass.kind,
            RenderPassKind::Composite | RenderPassKind::OutputPostProcess
        ) && matches!(pass.anchor, EffectAnchor::ReplaceSurface(_))
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::egl_renderer) struct CheckpointCausalState {
    pub(in crate::egl_renderer) ordinary_prefix_occlusion_allowed: bool,
    pub(in crate::egl_renderer) scene: EglCheckpointSceneCausalSnapshot,
    pub(in crate::egl_renderer) effects:
        HashMap<oblivion_one::effects::EffectInstanceId, CheckpointEffectCausalState>,
}

#[cfg(test)]
mod prefix_change_damage_tests {
    use super::*;
    use oblivion_one::effects::EffectRect;

    #[test]
    fn exact_geometry_refresh_avoids_writes_and_detects_bit_changes() {
        let mut bits = vec![[0u32, 1, 2, 3]];
        let ptr = bits.as_ptr();
        assert!(!refresh_exact_vec(&mut bits, [[0, 1, 2, 3]].into_iter()));
        assert_eq!(bits.as_ptr(), ptr);
        assert!(refresh_exact_vec(
            &mut bits,
            [[0x80000000, 1, 2, 3]].into_iter()
        ));
        assert_eq!(bits[0][0], 0x80000000);
        assert!(refresh_exact_vec(&mut bits, std::iter::empty()));
        assert!(bits.is_empty());
    }

    fn command(
        layer: EglDrawLayer,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) -> EglCheckpointCommandCausalSnapshot {
        EglCheckpointCommandCausalSnapshot {
            layer,
            visual_group: None,
            bounds: EglCheckpointRectBits([x.to_bits(), y.to_bits(), w.to_bits(), h.to_bits()]),
            opaque_regions: Vec::new(),
            presentation_clip: None,
            corner_mask: None,
            shadow_mask: None,
            vertex_start: 0,
            vertex_count: 6,
            sampling: super::super::geometry::SurfaceSampling::ScaledLinear,
            presentation_opacity_bits: 1.0_f32.to_bits(),
            presentation_owner_root: None,
            vertices: vec![[x.to_bits(), y.to_bits(), w.to_bits(), h.to_bits()]],
            pixel_source: Some(EglCheckpointPixelSourceIdentity::Layer(layer)),
        }
    }

    fn scene(
        commands: Vec<EglCheckpointCommandCausalSnapshot>,
    ) -> EglCheckpointSceneCausalSnapshot {
        EglCheckpointSceneCausalSnapshot {
            output_size: (1920, 1080),
            commands,
            presentation_visual_group_owners: Default::default(),
        }
    }

    #[test]
    fn incremental_baseline_promotion_preserves_independent_evidence() {
        let mut current = scene(vec![
            command(WALLPAPER, 0.0, 0.0, 1920.0, 1080.0),
            command(SHADOW, 10.0, 10.0, 30.0, 40.0),
        ]);
        let mut baseline = scene(Vec::new());
        let mut arena = CheckpointCommandArena::default();
        baseline.copy_from_arena(&current, &mut arena);
        assert_eq!(baseline, current);
        let original = baseline.commands[0].vertices.as_ptr();
        current.commands[1].pixel_source = None;
        baseline.copy_from_arena(&current, &mut arena);
        assert_eq!(baseline, current);
        assert_eq!(baseline.commands[0].vertices.as_ptr(), original);
        current.commands[0].vertices[0][0] ^= 0x80000000;
        assert_ne!(baseline, current);
        current.commands.pop();
        baseline.copy_from_arena(&current, &mut arena);
        assert_eq!(baseline, current);
        current
            .commands
            .push(command(SHADOW, 20.0, 20.0, 50.0, 60.0));
        baseline.copy_from_arena(&current, &mut arena);
        assert_eq!(baseline, current);
    }

    const WALLPAPER: EglDrawLayer = EglDrawLayer::SolidRgba(1);
    const SHADOW: EglDrawLayer = EglDrawLayer::SolidRgba(2);

    #[test]
    fn a_resized_command_damages_its_old_and_new_bounds_only() {
        let previous = scene(vec![
            command(WALLPAPER, 0.0, 0.0, 1920.0, 1080.0),
            command(SHADOW, 100.0, 100.0, 640.0, 400.0),
        ]);
        let current = scene(vec![
            command(WALLPAPER, 0.0, 0.0, 1920.0, 1080.0),
            command(SHADOW, 100.0, 100.0, 700.5, 450.0),
        ]);
        let damage = previous
            .prefix_change_damage(&current, 2, &Default::default(), true)
            .expect("paired commands give bounded damage");
        assert!(damage.intersects_rect(EffectRect::new(790, 540, 10, 10).unwrap()));
        assert!(!damage.intersects_rect(EffectRect::new(720, 1000, 480, 68).unwrap()));
    }

    #[cfg(feature = "wallpaper-runtime")]
    #[test]
    fn native_wallpaper_revision_invalidates_only_dependent_commands() {
        let layer = EglDrawLayer::Surface(123);
        let mut previous = scene(vec![
            command(SHADOW, 0.0, 0.0, 20.0, 20.0),
            command(layer, 100.0, 100.0, 300.0, 200.0),
            command(layer, 500.0, 100.0, 300.0, 200.0),
        ]);
        let mut current = previous.clone();
        assert!(previous.mark_native_wallpaper(layer, 1));
        assert!(current.mark_native_wallpaper(layer, 2));
        assert_eq!(previous.unchanged_command_prefix_len(&current), 1);
        assert!(!previous.only_surface_content_changed_before(&current, 3));
        let damage = previous
            .prefix_change_damage(&current, 3, &Default::default(), true)
            .unwrap();
        assert!(damage.intersects_rect(EffectRect::new(150, 150, 10, 10).unwrap()));
        assert!(damage.intersects_rect(EffectRect::new(550, 150, 10, 10).unwrap()));
        assert!(!damage.intersects_rect(EffectRect::new(0, 0, 20, 20).unwrap()));
        assert!(
            previous
                .prefix_change_damage(&current, 1, &Default::default(), true)
                .unwrap()
                .is_empty()
        );
        let mut fallback = scene(vec![command(layer, 100.0, 100.0, 300.0, 200.0)]);
        let static_snapshot = fallback.clone();
        assert!(fallback.mark_native_wallpaper(layer, 1));
        assert_eq!(fallback.unchanged_command_prefix_len(&static_snapshot), 0);
        fallback.commands[0].pixel_source = None;
        assert!(!fallback.mark_native_wallpaper(layer, 2));
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn opaque_test_signature(surface_id: u32, generation: u64) -> EglSceneSurfaceSignature {
        EglSceneSurfaceSignature {
            surface_id,
            commit_sequence: generation,
            buffer_id: u64::from(surface_id) * 100 + generation,
            buffer_width: 160,
            buffer_height: 120,
            buffer_scale: 1,
            buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
            x: 0,
            y: 0,
            width: 160,
            height: 120,
            render_x: 0,
            render_y: 0,
            clip_x: 0,
            clip_y: 0,
            clip_width: 160,
            clip_height: 120,
            opaque_region_hash: 0,
            geometry_extension_hash: 0,
            generation,
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    #[test]
    fn stable_opaque_prefix_hides_only_proven_wallpaper_damage() {
        let layer = EglDrawLayer::Surface(123);
        let mut cover = command(EglDrawLayer::Surface(5), 100.0, 100.0, 300.0, 200.0);
        cover.pixel_source = Some(EglCheckpointPixelSourceIdentity::Surface(
            opaque_test_signature(5, 1),
        ));
        cover.opaque_regions.push(cover.bounds);
        cover.presentation_clip = Some(EglCheckpointRectBits::from_rect(EglRect::new(
            100.5, 100.0, 298.0, 200.0,
        )));
        let mut previous = scene(vec![
            command(layer, 0.0, 0.0, 1920.0, 1080.0),
            cover.clone(),
        ]);
        let mut current = previous.clone();
        assert!(previous.mark_native_wallpaper(layer, 1));
        assert!(current.mark_native_wallpaper(layer, 2));
        let region = previous
            .prefix_change_damage(&current, 2, &Default::default(), true)
            .unwrap();
        assert!(!region.intersects_rect(EffectRect::new(101, 101, 297, 198).unwrap()));
        assert!(region.intersects_rect(EffectRect::new(100, 100, 1, 1).unwrap()));
        assert!(region.intersects_rect(EffectRect::new(398, 100, 1, 1).unwrap()));
        assert!(
            previous
                .prefix_change_damage(&current, 1, &Default::default(), true)
                .unwrap()
                .intersects_rect(EffectRect::new(150, 150, 1, 1).unwrap())
        );

        // No opaque overwrite proof in a graph with replacement composites.
        assert!(
            previous
                .prefix_change_damage(&current, 2, &Default::default(), false)
                .unwrap()
                .intersects_rect(EffectRect::new(150, 150, 1, 1).unwrap())
        );
        // A partial opaque promise cannot establish forced alpha for the quad.
        for snapshot in [&mut previous, &mut current] {
            snapshot.commands[1].opaque_regions = vec![EglCheckpointRectBits::from_rect(
                EglRect::new(110.0, 110.0, 280.0, 180.0),
            )];
        }
        assert!(
            previous
                .prefix_change_damage(&current, 2, &Default::default(), true)
                .unwrap()
                .intersects_rect(EffectRect::new(150, 150, 1, 1).unwrap())
        );
        for snapshot in [&mut previous, &mut current] {
            let bounds = snapshot.commands[1].bounds;
            snapshot.commands[1].opaque_regions = vec![bounds];
        }

        // An unchanged translucent cover still samples the changed wallpaper.
        for snapshot in [&mut previous, &mut current] {
            snapshot.commands[1].presentation_opacity_bits = 0.5_f32.to_bits();
        }
        assert!(
            previous
                .prefix_change_damage(&current, 2, &Default::default(), true)
                .unwrap()
                .intersects_rect(EffectRect::new(150, 150, 1, 1).unwrap())
        );
        // Unknown source evidence never authorizes reuse, even if opaque.
        current.commands[1].pixel_source = None;
        assert!(
            previous
                .prefix_change_damage(&current, 2, &Default::default(), true)
                .is_none()
        );
    }

    #[cfg(feature = "wallpaper-runtime")]
    #[test]
    fn stable_opaque_prefix_does_not_hide_changes_drawn_after_it() {
        let layer = EglDrawLayer::Surface(123);
        let mut cover = command(EglDrawLayer::Surface(5), 0.0, 0.0, 1920.0, 1080.0);
        cover.pixel_source = Some(EglCheckpointPixelSourceIdentity::Surface(
            opaque_test_signature(5, 1),
        ));
        cover.opaque_regions.push(cover.bounds);
        let mut previous = scene(vec![cover, command(layer, 0.0, 0.0, 1920.0, 1080.0)]);
        let mut current = previous.clone();
        previous.mark_native_wallpaper(layer, 1);
        current.mark_native_wallpaper(layer, 2);
        assert!(
            previous
                .prefix_change_damage(&current, 2, &Default::default(), true)
                .unwrap()
                .intersects_rect(EffectRect::new(150, 150, 1, 1).unwrap())
        );
    }

    #[test]
    fn a_shifted_vertex_range_is_no_change() {
        let previous = scene(vec![command(WALLPAPER, 0.0, 0.0, 1920.0, 1080.0)]);
        let mut moved = command(WALLPAPER, 0.0, 0.0, 1920.0, 1080.0);
        moved.vertex_start = 42;
        let damage = previous
            .prefix_change_damage(&scene(vec![moved]), 1, &Default::default(), true)
            .unwrap();
        assert!(damage.is_empty());
    }

    #[test]
    fn unpaired_commands_have_no_bounded_damage() {
        let previous = scene(vec![command(WALLPAPER, 0.0, 0.0, 1920.0, 1080.0)]);
        let swapped = scene(vec![command(SHADOW, 0.0, 0.0, 1920.0, 1080.0)]);
        assert!(
            previous
                .prefix_change_damage(&swapped, 1, &Default::default(), true)
                .is_none()
        );
        assert!(
            previous
                .prefix_change_damage(&scene(Vec::new()), 1, &Default::default(), true)
                .is_none()
        );
    }
}
