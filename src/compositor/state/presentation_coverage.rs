use super::fullscreen::CanonicalPresentationScene;
use super::*;
use crate::compositor::presentation_coverage::{
    PresentationCoverageAnalysis, PresentationCoverageOpacity, analyze_presentation_coverage,
};
use crate::compositor::surface::SurfaceRenderBackend;
use crate::render_backend::buffer::{BufferSize, DrmFormat, DrmModifier, SurfaceBufferSource};

#[derive(Clone, Copy, PartialEq, Eq)]
struct CoverageSurfaceKey {
    id: u32,
    parent: Option<u32>,
    render_parent: Option<u32>,
    target: SurfaceTargetRect,
    is_application: bool,
    is_layer: bool,
    opacity: PresentationCoverageOpacity,
    backend: SurfaceRenderBackend,
    source: SurfaceBufferSource,
    format: Option<DrmFormat>,
    modifier: Option<DrmModifier>,
}

type CoverageDecorationKey = (u32, (i32, i32, u32, u32), bool);

#[derive(PartialEq, Eq)]
struct CoverageKey {
    output_size: BufferSize,
    surfaces: smallvec::SmallVec<[CoverageSurfaceKey; 16]>,
    popups: smallvec::SmallVec<[u32; 8]>,
    decorations: smallvec::SmallVec<[CoverageDecorationKey; 8]>,
}

struct CoverageMemo {
    key: CoverageKey,
    analysis: PresentationCoverageAnalysis,
}

thread_local! {
    // One bounded entry per reactor thread, no buffer leases or eligibility
    // decisions. Every input to coverage grouping/classification is exact.
    static COVERAGE_MEMO: std::cell::RefCell<Option<Box<CoverageMemo>>> = const { std::cell::RefCell::new(None) };
}

/// Default on for the local deployment; explicit 0 disables the memo.
/// Net performance still requires representative cache-on/off comparison.
pub(super) fn coverage_cache_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_DIRECT_COVERAGE_CACHE").is_none_or(|v| v == "1")
    })
}

#[cfg(test)]
thread_local! {
    static COVERAGE_CACHE_HITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn coverage_cache_hits_for_tests() -> u64 {
    COVERAGE_CACHE_HITS.with(|hits| hits.get())
}

impl CompositorState {
    pub(in crate::compositor) fn presentation_coverage_analysis_for_scene(
        &self,
        scene: &CanonicalPresentationScene<'_>,
        render_targets: &[SurfaceTargetRect],
        allow_cache: bool,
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

        let key = (allow_cache
            && scene.surfaces.len() <= 32
            && render_targets.len() == scene.surfaces.len()
            && scene.popup_surface_ids.len() <= 16
            && decorations.len() <= 16)
            .then(|| CoverageKey {
                output_size,
                surfaces: scene
                    .surfaces
                    .iter()
                    .zip(render_targets)
                    .map(|(surface, &target)| CoverageSurfaceKey {
                        id: surface.surface_id,
                        parent: surface.placement.parent_surface_id,
                        render_parent: surface
                            .render_placement
                            .unwrap_or(surface.placement)
                            .parent_surface_id,
                        target,
                        is_application: self.window_id_for_surface(surface.surface_id).is_some(),
                        is_layer: self.layer_surfaces.contains_key(&surface.surface_id),
                        opacity: self.presentation_coverage_opacity(surface, target, output_size),
                        backend: surface.render_backend,
                        source: surface.buffer_source(),
                        format: surface.dmabuf_handle().map(|buffer| buffer.format()),
                        modifier: surface
                            .dmabuf_handle()
                            .and_then(|buffer| buffer.planes().first())
                            .map(|plane| plane.descriptor().modifier),
                    })
                    .collect(),
                popups: scene.popup_surface_ids.iter().copied().collect(),
                decorations: decorations
                    .iter()
                    .map(|decoration| {
                        (
                            decoration.root_surface_id(),
                            decoration.scene_snapshot().bounds(),
                            decoration.primitives().is_empty(),
                        )
                    })
                    .collect(),
            });
        if let Some(key) = key.as_ref()
            && let Some(hit) = COVERAGE_MEMO.with(|memo| {
                memo.borrow()
                    .as_ref()
                    .filter(|entry| entry.key == *key)
                    .map(|entry| entry.analysis.clone())
            })
        {
            #[cfg(test)]
            COVERAGE_CACHE_HITS.with(|hits| hits.set(hits.get() + 1));
            return hit;
        }
        let analysis = analyze_presentation_coverage(
            scene.surfaces.as_ref(),
            &decorations,
            render_targets,
            scene.popup_surface_ids.as_ref(),
            output_size,
            |root_surface_id| self.window_id_for_surface(root_surface_id).is_some(),
            |root_surface_id| self.layer_surfaces.contains_key(&root_surface_id),
            |surface, target| self.presentation_coverage_opacity(surface, target, output_size),
        );
        if let Some(key) = key {
            COVERAGE_MEMO.with(|memo| {
                let mut memo = memo.borrow_mut();
                let entry = CoverageMemo {
                    key,
                    analysis: analysis.clone(),
                };
                if let Some(previous) = memo.as_deref_mut() {
                    *previous = entry;
                } else {
                    *memo = Some(Box::new(entry));
                }
            });
        }
        analysis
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
                .is_some_and(|buffer| buffer.format().is_opaque_packed_rgb_scanout())
            && surface
                .dmabuf_handle()
                .is_some_and(|buffer| buffer.size() == output_size)
            && surface.visual_clip.is_none()
            && surface
                .render_placement
                .is_none_or(|placement| placement == surface.placement)
            && surface.render_target_size.is_none()
            && surface.content_uv_extent.is_none();
        if proven {
            if surface.dmabuf_handle().is_some_and(|buffer| buffer.format().is_opaque_rgb2101010()) {
                PresentationCoverageOpacity::OpaqueRgb2101010
            } else {
                PresentationCoverageOpacity::OpaqueRgb8888
            }
        } else {
            PresentationCoverageOpacity::Unknown
        }
    }
}
