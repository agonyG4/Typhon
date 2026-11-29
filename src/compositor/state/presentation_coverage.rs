use super::fullscreen::CanonicalPresentationScene;
use super::*;
use crate::compositor::presentation_coverage::{
    PresentationCoverageAnalysis, PresentationCoverageOpacity, analyze_presentation_coverage,
};
use crate::render_backend::buffer::{BufferSize, SurfaceBufferSource};

impl CompositorState {
    pub(in crate::compositor) fn presentation_coverage_analysis_for_scene(
        &self,
        scene: &CanonicalPresentationScene<'_>,
        render_targets: &[SurfaceTargetRect],
    ) -> PresentationCoverageAnalysis {
        let output_size = BufferSize::new(self.output_size.width, self.output_size.height)
            .expect("configured output size is nonzero");
        // A covering application group needs one application surface whose
        // target spans the whole output. Windowed desktops have none (the
        // wallpaper layer spans it but is never an application group), and
        // the decoration instances and visual grouping below cost ~5% of the
        // main thread when built every cycle only to find that out. Popups
        // may join their parent's group, so they stay candidates.
        let output_rect = SurfaceTargetRect::new(0, 0, output_size.width, output_size.height);
        let may_cover =
            scene
                .surfaces
                .iter()
                .zip(render_targets.iter())
                .any(|(surface, target)| {
                    target.intersection(output_rect) == Some(output_rect)
                        && (self
                            .window_id_for_surface(
                                self.root_surface_id_for_surface(surface.surface_id),
                            )
                            .is_some()
                            || scene.popup_surface_ids.contains(&surface.surface_id))
                });
        if !may_cover {
            return PresentationCoverageAnalysis::default();
        }
        let decorations = self.native_decoration_render_instances_for_scale_with_origins(
            scene.surfaces.as_ref(),
            scene.surface_origins.as_ref(),
            1.0,
        );

        analyze_presentation_coverage(
            scene.surfaces.as_ref(),
            &decorations,
            render_targets,
            scene.popup_surface_ids.as_ref(),
            output_size,
            |root_surface_id| self.window_id_for_surface(root_surface_id).is_some(),
            |root_surface_id| self.layer_surfaces.contains_key(&root_surface_id),
            |surface, target| self.presentation_coverage_opacity(surface, target, output_size),
        )
    }

    fn presentation_coverage_opacity(
        &self,
        surface: &RenderableSurface,
        target: SurfaceTargetRect,
        output_size: BufferSize,
    ) -> PresentationCoverageOpacity {
        let output_target = SurfaceTargetRect::new(0, 0, output_size.width, output_size.height);
        let proven = target.intersection(output_target) == Some(output_target)
            && surface.alpha_is_identity()
            && surface.buffer_source() == SurfaceBufferSource::Dmabuf
            && surface
                .dmabuf_handle()
                .is_some_and(|buffer| buffer.format().is_opaque_rgb8888())
            && surface
                .dmabuf_handle()
                .is_some_and(|buffer| buffer.size() == output_size)
            && surface.visual_clip.is_none()
            && surface
                .render_placement
                .is_none_or(|placement| placement == surface.placement)
            && surface.render_target_size.is_none();
        if proven {
            PresentationCoverageOpacity::OpaqueRgb8888
        } else {
            PresentationCoverageOpacity::Unknown
        }
    }
}
