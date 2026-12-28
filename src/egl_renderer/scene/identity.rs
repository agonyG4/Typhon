use oblivion_one::compositor::{
    DecorationRenderInstance, DecorationSceneSnapshot, RenderableSurface,
};

use super::super::OutputFramebufferOrigin;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::egl_renderer) struct EglSceneCacheKey {
    pub(in crate::egl_renderer) width: u32,
    pub(in crate::egl_renderer) height: u32,
    pub(in crate::egl_renderer) content_generation: u64,
    pub(in crate::egl_renderer) output_scale_key: u32,
    pub(in crate::egl_renderer) surface_signature_hash: u64,
    pub(in crate::egl_renderer) decoration_signature_hash: u64,
    pub(in crate::egl_renderer) popup_surface_signature_hash: u64,
    pub(in crate::egl_renderer) external_overlay_surface_signature_hash: u64,
    pub(in crate::egl_renderer) presentation_geometry_signature: u64,
    pub(in crate::egl_renderer) framebuffer_origin: OutputFramebufferOrigin,
}

impl EglSceneCacheKey {
    /// Content publication changes damage authority, not command geometry.
    pub(in crate::egl_renderer) fn same_command_geometry(self, candidate: Self) -> bool {
        Self {
            content_generation: candidate.content_generation,
            ..self
        } == candidate
    }

    #[allow(dead_code)] // Retained for focused cache-key unit tests.
    pub(in crate::egl_renderer) fn new(
        width: u32,
        height: u32,
        content_generation: u64,
        output_scale_key: u32,
        surface_signatures: &[EglSceneSurfaceSignature],
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> Self {
        Self::new_with_presentation(
            width,
            height,
            content_generation,
            output_scale_key,
            surface_signatures,
            0,
            framebuffer_origin,
        )
    }

    pub(in crate::egl_renderer) fn new_with_presentation(
        width: u32,
        height: u32,
        content_generation: u64,
        output_scale_key: u32,
        surface_signatures: &[EglSceneSurfaceSignature],
        presentation_geometry_signature: u64,
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> Self {
        Self::new_with_presentation_and_external_overlay_ids(
            width,
            height,
            content_generation,
            output_scale_key,
            surface_signatures,
            &[],
            presentation_geometry_signature,
            framebuffer_origin,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "cache-key construction keeps the explicit overlay partition authority alongside scene state"
    )]
    pub(in crate::egl_renderer) fn new_with_presentation_and_external_overlay_ids(
        width: u32,
        height: u32,
        content_generation: u64,
        output_scale_key: u32,
        surface_signatures: &[EglSceneSurfaceSignature],
        external_overlay_surface_ids: &[u32],
        presentation_geometry_signature: u64,
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> Self {
        Self {
            width,
            height,
            content_generation,
            output_scale_key,
            surface_signature_hash: egl_scene_surface_signature_hash(surface_signatures),
            decoration_signature_hash: egl_decoration_signature_hash(&[]),
            popup_surface_signature_hash: 0,
            external_overlay_surface_signature_hash: egl_external_overlay_surface_signature_hash(
                external_overlay_surface_ids,
            ),
            presentation_geometry_signature,
            framebuffer_origin,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "cache-key construction keeps each render-state component and overlay partition explicit"
    )]
    pub(in crate::egl_renderer) fn new_with_decorations_and_external_overlay_ids(
        width: u32,
        height: u32,
        content_generation: u64,
        output_scale_key: u32,
        surface_signatures: &[EglSceneSurfaceSignature],
        presentation_geometry_signature: u64,
        external_overlay_surface_ids: &[u32],
        decoration_instances: &[DecorationRenderInstance],
        popup_surface_ids: &[u32],
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> Self {
        let mut key = Self::new_with_presentation_and_external_overlay_ids(
            width,
            height,
            content_generation,
            output_scale_key,
            surface_signatures,
            external_overlay_surface_ids,
            presentation_geometry_signature,
            framebuffer_origin,
        );
        key.decoration_signature_hash = egl_decoration_signature_hash(decoration_instances);
        key.popup_surface_signature_hash = egl_popup_surface_signature_hash(popup_surface_ids);
        key
    }

    #[cfg(test)]
    pub(in crate::egl_renderer) fn new_with_decoration_snapshots(
        width: u32,
        height: u32,
        content_generation: u64,
        output_scale_key: u32,
        surface_signatures: &[EglSceneSurfaceSignature],
        decoration_snapshots: &[DecorationSceneSnapshot],
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> Self {
        let mut key = Self::new(
            width,
            height,
            content_generation,
            output_scale_key,
            surface_signatures,
            framebuffer_origin,
        );
        key.decoration_signature_hash =
            egl_decoration_snapshot_signature_hash(decoration_snapshots);
        key
    }

    #[cfg(test)]
    pub(in crate::egl_renderer) fn is_current(
        self,
        width: u32,
        height: u32,
        content_generation: u64,
        output_scale_key: u32,
        surface_signatures: &[EglSceneSurfaceSignature],
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> bool {
        self.is_current_with_decorations(
            width,
            height,
            content_generation,
            output_scale_key,
            surface_signatures,
            &[],
            &[],
            0,
            framebuffer_origin,
        )
    }

    #[cfg(test)]
    #[expect(
        clippy::too_many_arguments,
        reason = "cache-key validation keeps each render-state component explicit"
    )]
    pub(in crate::egl_renderer) fn is_current_with_decorations(
        self,
        width: u32,
        height: u32,
        _content_generation: u64,
        output_scale_key: u32,
        surface_signatures: &[EglSceneSurfaceSignature],
        decoration_instances: &[DecorationRenderInstance],
        popup_surface_ids: &[u32],
        presentation_geometry_signature: u64,
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> bool {
        self.is_current_with_decorations_and_external_overlay_ids(
            width,
            height,
            _content_generation,
            output_scale_key,
            surface_signatures,
            &[],
            decoration_instances,
            popup_surface_ids,
            presentation_geometry_signature,
            framebuffer_origin,
        )
    }

    #[cfg(test)]
    #[expect(
        clippy::too_many_arguments,
        reason = "cache-key validation keeps each render-state component and overlay partition explicit"
    )]
    pub(in crate::egl_renderer) fn is_current_with_decorations_and_external_overlay_ids(
        self,
        width: u32,
        height: u32,
        _content_generation: u64,
        output_scale_key: u32,
        surface_signatures: &[EglSceneSurfaceSignature],
        external_overlay_surface_ids: &[u32],
        decoration_instances: &[DecorationRenderInstance],
        popup_surface_ids: &[u32],
        presentation_geometry_signature: u64,
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> bool {
        let legacy = self.width == width
            && self.height == height
            && self.output_scale_key == output_scale_key
            && self.surface_signature_hash == egl_scene_surface_signature_hash(surface_signatures)
            && self.decoration_signature_hash
                == egl_decoration_signature_hash(decoration_instances)
            && self.popup_surface_signature_hash
                == egl_popup_surface_signature_hash(popup_surface_ids)
            && self.external_overlay_surface_signature_hash
                == egl_external_overlay_surface_signature_hash(external_overlay_surface_ids)
            && self.presentation_geometry_signature == presentation_geometry_signature
            && self.framebuffer_origin == framebuffer_origin;
        let candidate = Self::new_with_decorations_and_external_overlay_ids(
            width,
            height,
            _content_generation,
            output_scale_key,
            surface_signatures,
            presentation_geometry_signature,
            external_overlay_surface_ids,
            decoration_instances,
            popup_surface_ids,
            framebuffer_origin,
        );
        assert_eq!(
            self.same_command_geometry(candidate),
            legacy,
            "single-key geometry comparison diverges from legacy"
        );
        legacy
    }

    #[cfg(test)]
    #[expect(
        clippy::too_many_arguments,
        reason = "test cache-key validation mirrors the production state comparison"
    )]
    pub(in crate::egl_renderer) fn is_current_with_decoration_snapshots(
        self,
        width: u32,
        height: u32,
        _content_generation: u64,
        output_scale_key: u32,
        surface_signatures: &[EglSceneSurfaceSignature],
        decoration_snapshots: &[DecorationSceneSnapshot],
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> bool {
        self.width == width
            && self.height == height
            && self.output_scale_key == output_scale_key
            && self.surface_signature_hash == egl_scene_surface_signature_hash(surface_signatures)
            && self.decoration_signature_hash
                == egl_decoration_snapshot_signature_hash(decoration_snapshots)
            && self.framebuffer_origin == framebuffer_origin
    }
}

pub(in crate::egl_renderer) fn egl_popup_surface_signature_hash(popup_surface_ids: &[u32]) -> u64 {
    if popup_surface_ids.is_empty() {
        return 0;
    }
    popup_surface_ids
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |hash, id| {
            (hash ^ u64::from(*id)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

pub(in crate::egl_renderer) fn egl_external_overlay_surface_signature_hash(
    external_overlay_surface_ids: &[u32],
) -> u64 {
    if external_overlay_surface_ids.is_empty() {
        return 0;
    }
    external_overlay_surface_ids
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |hash, id| {
            (hash ^ u64::from(*id)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::egl_renderer) struct EglSceneSurfaceSignature {
    pub(in crate::egl_renderer) surface_id: u32,
    pub(in crate::egl_renderer) commit_sequence: u64,
    pub(in crate::egl_renderer) buffer_id: u64,
    pub(in crate::egl_renderer) buffer_width: u32,
    pub(in crate::egl_renderer) buffer_height: u32,
    pub(in crate::egl_renderer) buffer_scale: u32,
    pub(in crate::egl_renderer) buffer_transform: wayland_server::protocol::wl_output::Transform,
    pub(in crate::egl_renderer) x: i32,
    pub(in crate::egl_renderer) y: i32,
    pub(in crate::egl_renderer) width: u32,
    pub(in crate::egl_renderer) height: u32,
    pub(in crate::egl_renderer) render_x: i32,
    pub(in crate::egl_renderer) render_y: i32,
    pub(in crate::egl_renderer) clip_x: i32,
    pub(in crate::egl_renderer) clip_y: i32,
    pub(in crate::egl_renderer) clip_width: u32,
    pub(in crate::egl_renderer) clip_height: u32,
    pub(in crate::egl_renderer) opaque_region_hash: u64,
    pub(in crate::egl_renderer) geometry_extension_hash: u64,
    pub(in crate::egl_renderer) generation: u64,
}

impl EglSceneSurfaceSignature {
    /// Same surface, buffer layout and placement; only its committed content
    /// (commit, buffer object, generation) may differ.
    pub(in crate::egl_renderer) fn same_placement_as(&self, other: &Self) -> bool {
        self.surface_id == other.surface_id
            && self.buffer_width == other.buffer_width
            && self.buffer_height == other.buffer_height
            && self.buffer_scale == other.buffer_scale
            && self.buffer_transform == other.buffer_transform
            && self.x == other.x
            && self.y == other.y
            && self.width == other.width
            && self.height == other.height
            && self.render_x == other.render_x
            && self.render_y == other.render_y
            && self.clip_x == other.clip_x
            && self.clip_y == other.clip_y
            && self.clip_width == other.clip_width
            && self.clip_height == other.clip_height
            && self.opaque_region_hash == other.opaque_region_hash
            && self.geometry_extension_hash == other.geometry_extension_hash
    }
}

fn opaque_region_signature(region: &oblivion_one::compositor::SurfaceOpaqueRegion) -> u64 {
    use oblivion_one::compositor::SurfaceOpaqueRegion;
    match region {
        SurfaceOpaqueRegion::None => 0,
        SurfaceOpaqueRegion::Full => 1,
        SurfaceOpaqueRegion::Partial(rects) => {
            let mut hash = fnv1a_u64(0xcbf2_9ce4_8422_2325, 2);
            hash = fnv1a_u64(hash, rects.len() as u64);
            for r in rects {
                for word in [
                    r.x() as u64,
                    r.y() as u64,
                    u64::from(r.width()),
                    u64::from(r.height()),
                ] {
                    hash = fnv1a_u64(hash, word);
                }
            }
            hash
        }
    }
}

// These fields affect render-space assignment, mapping, group order or
// backing geometry even when the committed extent and buffer are unchanged.
fn geometry_extension_signature(surface: &RenderableSurface) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325;
    let mut mix = |word| h = fnv1a_u64(h, word);
    for p in [
        surface.placement,
        surface.render_placement.unwrap_or(surface.placement),
    ] {
        mix(p.parent_surface_id.map_or(0, |id| u64::from(id) + 1));
        mix(p.local_x as u32 as u64);
        mix(p.local_y as u32 as u64);
        mix(p.root_mode as u64);
    }
    mix(surface.render_backend as u64);
    mix(u64::from(surface.alpha_multiplier));
    // Preserve the exact legacy signature for ordinary sRGB surfaces.
    if !surface.buffer.rgb_transfer().is_identity() {
        mix(0x5247420000000000 | surface.buffer.rgb_transfer() as u64);
    }
    if let Some(conversion) = surface.buffer.yuv_conversion() {
        mix(conversion.signature());
    }
    if let Some(size) = surface.render_target_size {
        mix(1);
        mix(u64::from(size.width));
        mix(u64::from(size.height));
    } else {
        mix(0);
    }
    if let Some(source) = surface.viewport_source {
        mix(1);
        for value in [source.x, source.y, source.width, source.height] {
            mix(value.to_bits());
        }
    } else {
        mix(0);
    }
    if let Some(size) = surface.viewport_destination {
        mix(1);
        mix(u64::from(size.width));
        mix(u64::from(size.height));
    } else {
        mix(0);
    }
    if let Some(extent) = surface.content_uv_extent {
        mix(1);
        mix(u64::from(extent.width.to_bits()));
        mix(u64::from(extent.height.to_bits()));
        mix(u64::from(extent.edge_extend));
    } else {
        mix(0);
    }
    if let Some(clip) = surface.visual_clip.as_ref() {
        mix(1);
        let content = clip.committed_content_target();
        mix(u64::from(content.is_some()));
        mix(u64::from(clip.edge_fill_targets().is_some()));
        mix(clip.committed_extent_regions().len() as u64);
        for r in std::iter::once(clip.logical_target())
            .chain(content)
            .chain(clip.committed_extent_regions().iter().copied())
        {
            for word in [
                r.x() as u32 as u64,
                r.y() as u32 as u64,
                u64::from(r.width()),
                u64::from(r.height()),
            ] {
                mix(word);
            }
        }
    } else {
        mix(0);
    }
    h
}

#[cfg(test)]
pub(in crate::egl_renderer) fn egl_scene_surface_signatures(
    surfaces: &[RenderableSurface],
) -> Vec<EglSceneSurfaceSignature> {
    let mut signatures = Vec::with_capacity(surfaces.len());
    fill_scene_surface_signatures(surfaces, &mut signatures);
    signatures
}

pub(in crate::egl_renderer) fn fill_scene_surface_signatures(
    surfaces: &[RenderableSurface],
    signatures: &mut Vec<EglSceneSurfaceSignature>,
) {
    signatures.clear();
    signatures.extend(surfaces.iter().map(|surface| {
        let render_placement = surface.render_placement.unwrap_or(surface.placement);
        let clip = surface.visual_clip.as_ref();
        EglSceneSurfaceSignature {
            surface_id: surface.surface_id,
            commit_sequence: surface.commit_sequence.get(),
            buffer_id: surface.buffer_id().get(),
            buffer_width: surface.buffer_size().width,
            buffer_height: surface.buffer_size().height,
            buffer_scale: surface.buffer_scale,
            buffer_transform: surface.buffer_transform,
            x: surface.x,
            y: surface.y,
            width: surface.width,
            height: surface.height,
            render_x: render_placement.local_x,
            render_y: render_placement.local_y,
            clip_x: clip.map_or(0, |clip| clip.x()),
            clip_y: clip.map_or(0, |clip| clip.y()),
            clip_width: clip.map_or(0, |clip| clip.width()),
            clip_height: clip.map_or(0, |clip| clip.height()),
            opaque_region_hash: opaque_region_signature(surface.opaque_region_ref()),
            geometry_extension_hash: geometry_extension_signature(surface),
            generation: surface.generation,
        }
    }));
}

pub(in crate::egl_renderer) fn egl_scene_surface_signature_hash(
    signatures: &[EglSceneSurfaceSignature],
) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for signature in signatures {
        hash = fnv1a_u64(hash, u64::from(signature.surface_id));
        hash = fnv1a_u64(hash, u64::from(signature.buffer_width));
        hash = fnv1a_u64(hash, u64::from(signature.buffer_height));
        hash = fnv1a_u64(hash, u64::from(signature.buffer_scale));
        hash = fnv1a_u64(hash, signature.buffer_transform as u32 as u64);
        hash = fnv1a_u64(hash, signature.x as u32 as u64);
        hash = fnv1a_u64(hash, signature.y as u32 as u64);
        hash = fnv1a_u64(hash, u64::from(signature.width));
        hash = fnv1a_u64(hash, u64::from(signature.height));
        hash = fnv1a_u64(hash, signature.render_x as u32 as u64);
        hash = fnv1a_u64(hash, signature.render_y as u32 as u64);
        hash = fnv1a_u64(hash, signature.clip_x as u32 as u64);
        hash = fnv1a_u64(hash, signature.clip_y as u32 as u64);
        hash = fnv1a_u64(hash, u64::from(signature.clip_width));
        hash = fnv1a_u64(hash, u64::from(signature.clip_height));
        hash = fnv1a_u64(hash, signature.opaque_region_hash);
        hash = fnv1a_u64(hash, signature.geometry_extension_hash);
    }
    hash
}

pub(in crate::egl_renderer) fn egl_decoration_signature_hash(
    instances: &[DecorationRenderInstance],
) -> u64 {
    decoration_signature_hash_iter(
        instances
            .iter()
            .map(DecorationRenderInstance::scene_snapshot),
    )
}

#[cfg(test)]
pub(in crate::egl_renderer) fn egl_decoration_snapshot_signature_hash(
    snapshots: &[DecorationSceneSnapshot],
) -> u64 {
    decoration_signature_hash_iter(snapshots.iter().cloned())
}

fn decoration_signature_hash_iter(snapshots: impl Iterator<Item = DecorationSceneSnapshot>) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for snapshot in snapshots {
        let (window_id, root_surface_id) = snapshot.identity();
        let (x, y, width, height) = snapshot.bounds();
        for value in [
            window_id.get(),
            u64::from(root_surface_id),
            x as u64,
            y as u64,
            u64::from(width),
            u64::from(height),
            snapshot.visual_signature(),
        ] {
            hash = fnv1a_u64(hash, value);
        }
    }
    hash
}

pub(in crate::egl_renderer) const fn fnv1a_u64(hash: u64, value: u64) -> u64 {
    (hash ^ value).wrapping_mul(0x0000_0100_0000_01b3)
}

#[cfg(test)]
mod opacity_identity_tests {
    use super::*;
    use oblivion_one::compositor::SurfaceOpaqueRegion;
    #[test]
    fn opaque_region_identity_distinguishes_none_and_full() {
        assert_ne!(
            opaque_region_signature(&SurfaceOpaqueRegion::None),
            opaque_region_signature(&SurfaceOpaqueRegion::Full)
        );
    }
}
