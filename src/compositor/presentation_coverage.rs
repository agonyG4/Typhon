use super::{
    DecorationRenderInstance, RenderableSurface, SurfaceTargetRect, VisualStackGroup,
    WindowVisualGroup, shared_visual_stack_groups,
};
use crate::compositor::surface::SurfaceRenderBackend;
use crate::render_backend::buffer::{BufferSize, DrmFormat, DrmModifier, SurfaceBufferSource};
use std::{cell::RefCell, sync::Arc};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PresentationCoverageOpacity {
    OpaqueRgb8888,
    OpaqueRgb2101010,
    #[default]
    Unknown,
}

impl PresentationCoverageOpacity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpaqueRgb8888 => "opaque_rgb8888",
            Self::OpaqueRgb2101010 => "opaque_rgb2101010",
            Self::Unknown => "unknown",
        }
    }

    pub const fn is_proven_opaque(self) -> bool {
        matches!(self, Self::OpaqueRgb8888 | Self::OpaqueRgb2101010)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationCoverageContentKind {
    Application,
    Popup,
    LayerShell,
    ServerSideDecoration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentationCoverageSurface {
    pub surface_id: u32,
    pub target: SurfaceTargetRect,
    pub opacity: PresentationCoverageOpacity,
    pub backend: SurfaceRenderBackend,
    pub buffer_source: SurfaceBufferSource,
    pub format: Option<DrmFormat>,
    pub modifier: Option<DrmModifier>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentationCoverageApplicationGroup {
    pub root_surface_id: u32,
    pub surface_ids: Vec<u32>,
    pub surface_details: Vec<PresentationCoverageSurface>,
    pub covering_surface: Option<PresentationCoverageSurface>,
    pub visible_surface_ids_above_covering: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentationCoverageContent {
    pub root_surface_id: u32,
    pub kind: PresentationCoverageContentKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PresentationCoverageAnalysis {
    pub covering_application_group: Option<PresentationCoverageApplicationGroup>,
    pub opacity: PresentationCoverageOpacity,
    pub visible_content_above: Vec<PresentationCoverageContent>,
}

impl PresentationCoverageAnalysis {
    pub fn geometrically_covers_output(&self) -> bool {
        self.covering_application_group
            .as_ref()
            .is_some_and(|group| group.covering_surface.is_some())
    }

    pub const fn can_occlude_behind_content(&self) -> bool {
        self.opacity.is_proven_opaque()
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn analyze_presentation_coverage(
    surfaces: &[RenderableSurface],
    decorations: &[DecorationRenderInstance],
    render_targets: &[SurfaceTargetRect],
    popup_surface_ids: &[u32],
    output_size: BufferSize,
    is_application_group: impl Fn(u32) -> bool,
    is_layer_group: impl Fn(u32) -> bool,
    surface_opacity: impl Fn(&RenderableSurface, SurfaceTargetRect) -> PresentationCoverageOpacity,
) -> PresentationCoverageAnalysis {
    // A single non-popup application surface with no decorations has
    // exactly one visual group. Avoid topology memo lookup, group
    // materialization and above-source scans; recompute all live metadata.
    if let ([surface], [target], []) = (surfaces, render_targets, decorations) {
        let output_rect = SurfaceTargetRect::new(0, 0, output_size.width, output_size.height);
        if popup_surface_ids.contains(&surface.surface_id)
            || !is_application_group(surface.surface_id)
            || target.intersection(output_rect) != Some(output_rect)
        {
            return PresentationCoverageAnalysis::default();
        }
        let detail = coverage_surface(surface, *target, &surface_opacity);
        return PresentationCoverageAnalysis {
            opacity: detail.opacity,
            covering_application_group: Some(PresentationCoverageApplicationGroup {
                root_surface_id: surface.surface_id,
                surface_ids: vec![surface.surface_id],
                surface_details: vec![detail.clone()],
                covering_surface: Some(detail),
                visible_surface_ids_above_covering: Vec::new(),
            }),
            visible_content_above: Vec::new(),
        };
    }
    if decorations.is_empty()
        && (2..=32).contains(&surfaces.len())
        && render_targets.len() == surfaces.len()
    {
        return analyze_incremental_coverage(
            surfaces,
            render_targets,
            popup_surface_ids,
            output_size,
            &is_application_group,
            &is_layer_group,
            &surface_opacity,
        );
    }
    analyze_grouped_presentation_coverage(
        surfaces,
        decorations,
        render_targets,
        popup_surface_ids,
        output_size,
        is_application_group,
        is_layer_group,
        surface_opacity,
    )
}

// A structural proof contains indices and classifications, never a buffer,
// publication generation, opacity, or final eligibility decision.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CoverageStructure {
    covers: u32,
    intersects: u32,
    applications: u32,
    layers: u32,
    popups: u32,
}

#[derive(Clone, Copy)]
struct CoverageProof {
    group: usize,
    source: usize,
    above_source: u32,
    above_groups: u32,
}

struct CoverageProofEntry {
    topology: Arc<Vec<VisualStackGroup>>,
    structure: CoverageStructure,
    proof: Option<CoverageProof>,
}

thread_local! {
    static STRUCTURAL_COVERAGE: RefCell<Option<CoverageProofEntry>> = const { RefCell::new(None) };
}
#[cfg(test)]
thread_local! {
    static STRUCTURAL_HITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn make_coverage_proof(
    groups: &[VisualStackGroup],
    key: CoverageStructure,
) -> Option<CoverageProof> {
    let (group, source) = groups
        .iter()
        .enumerate()
        .rev()
        .filter(|(i, _)| key.applications & (1 << i) != 0 && key.popups & (1 << i) == 0)
        .find_map(|(i, g)| {
            g.surface_indices()
                .iter()
                .copied()
                .rev()
                .find(|s| key.covers & (1 << s) != 0)
                .map(|s| (i, s))
        })?;
    let mut above_source = 0;
    let mut after_source = false;
    for &index in groups[group].surface_indices() {
        if after_source && key.intersects & (1 << index) != 0 {
            above_source |= 1 << index;
        }
        after_source |= index == source;
    }
    let mut above_groups = 0;
    for (i, g) in groups.iter().enumerate().skip(group + 1) {
        if (key.applications | key.layers | key.popups) & (1 << i) != 0
            && g.surface_indices()
                .iter()
                .any(|s| key.intersects & (1 << s) != 0)
        {
            above_groups |= 1 << i;
        }
    }
    Some(CoverageProof {
        group,
        source,
        above_source,
        above_groups,
    })
}

fn analyze_incremental_coverage(
    surfaces: &[RenderableSurface],
    targets: &[SurfaceTargetRect],
    popup_ids: &[u32],
    size: BufferSize,
    is_application: &impl Fn(u32) -> bool,
    is_layer: &impl Fn(u32) -> bool,
    opacity: &impl Fn(&RenderableSurface, SurfaceTargetRect) -> PresentationCoverageOpacity,
) -> PresentationCoverageAnalysis {
    let groups = shared_visual_stack_groups(surfaces, popup_ids);
    let output = SurfaceTargetRect::new(0, 0, size.width, size.height);
    let mut key = CoverageStructure {
        covers: 0,
        intersects: 0,
        applications: 0,
        layers: 0,
        popups: 0,
    };
    for (i, target) in targets.iter().enumerate() {
        if let Some(intersection) = target.intersection(output) {
            key.intersects |= 1 << i;
            if intersection == output {
                key.covers |= 1 << i;
            }
        }
    }
    if key.covers == 0 {
        return PresentationCoverageAnalysis::default();
    }
    for (i, g) in groups.iter().enumerate() {
        let id = g.root_surface_id();
        if is_application(id) {
            key.applications |= 1 << i;
        }
        if is_layer(id) {
            key.layers |= 1 << i;
        }
        if g.is_popup() {
            key.popups |= 1 << i;
        }
    }
    let proof = STRUCTURAL_COVERAGE.with(|memo| {
        let mut memo = memo.borrow_mut();
        if let Some(entry) = memo.as_ref() {
            if Arc::ptr_eq(&entry.topology, &groups) && entry.structure == key {
                #[cfg(test)]
                STRUCTURAL_HITS.with(|hits| hits.set(hits.get() + 1));
                return entry.proof;
            }
        }
        let proof = make_coverage_proof(&groups, key);
        *memo = Some(CoverageProofEntry {
            topology: Arc::clone(&groups),
            structure: key,
            proof,
        });
        proof
    });
    let Some(proof) = proof else {
        return PresentationCoverageAnalysis::default();
    };
    let group = &groups[proof.group];
    let indices = group.surface_indices();
    let mut ids = Vec::with_capacity(indices.len());
    let mut details = Vec::with_capacity(indices.len());
    let mut above = Vec::new();
    let mut covering = None;
    // Rebuild exact live details even when structural inputs match.
    for &index in indices {
        let surface = &surfaces[index];
        let detail = coverage_surface(surface, targets[index], opacity);
        ids.push(surface.surface_id);
        if index == proof.source {
            covering = Some(detail.clone());
        }
        if proof.above_source & (1 << index) != 0 {
            above.push(surface.surface_id);
        }
        details.push(detail);
    }
    let mut visible = Vec::with_capacity(proof.above_groups.count_ones() as usize);
    let mut remaining = proof.above_groups;
    while remaining != 0 {
        let i = remaining.trailing_zeros() as usize;
        let bit = 1 << i;
        remaining &= !bit;
        let kind = if key.popups & bit != 0 {
            PresentationCoverageContentKind::Popup
        } else if key.layers & bit != 0 {
            PresentationCoverageContentKind::LayerShell
        } else {
            PresentationCoverageContentKind::Application
        };
        visible.push(PresentationCoverageContent {
            root_surface_id: groups[i].root_surface_id(),
            kind,
        });
    }
    PresentationCoverageAnalysis {
        opacity: covering
            .as_ref()
            .map_or(PresentationCoverageOpacity::Unknown, |s| s.opacity),
        covering_application_group: Some(PresentationCoverageApplicationGroup {
            root_surface_id: group.root_surface_id(),
            surface_ids: ids,
            surface_details: details,
            covering_surface: covering,
            visible_surface_ids_above_covering: above,
        }),
        visible_content_above: visible,
    }
}

fn coverage_surface(
    surface: &RenderableSurface,
    target: SurfaceTargetRect,
    surface_opacity: &impl Fn(&RenderableSurface, SurfaceTargetRect) -> PresentationCoverageOpacity,
) -> PresentationCoverageSurface {
    let buffer = surface.dmabuf_handle();
    PresentationCoverageSurface {
        surface_id: surface.surface_id,
        target,
        opacity: surface_opacity(surface, target),
        backend: surface.render_backend,
        buffer_source: surface.buffer_source(),
        format: buffer.map(|buffer| buffer.format()),
        modifier: buffer
            .and_then(|buffer| buffer.planes().first())
            .map(|plane| plane.descriptor().modifier),
    }
}

#[allow(clippy::too_many_arguments)]
fn analyze_grouped_presentation_coverage(
    surfaces: &[RenderableSurface],
    decorations: &[DecorationRenderInstance],
    render_targets: &[SurfaceTargetRect],
    popup_surface_ids: &[u32],
    output_size: BufferSize,
    is_application_group: impl Fn(u32) -> bool,
    is_layer_group: impl Fn(u32) -> bool,
    surface_opacity: impl Fn(&RenderableSurface, SurfaceTargetRect) -> PresentationCoverageOpacity,
) -> PresentationCoverageAnalysis {
    let output_rect = SurfaceTargetRect::new(0, 0, output_size.width, output_size.height);
    let groups =
        WindowVisualGroup::stack_order_with_popups(surfaces, decorations, popup_surface_ids);
    let covering_group_index = groups.iter().enumerate().rev().find_map(|(index, group)| {
        (is_application_group(group.root_surface_id())
            && !popup_surface_ids.contains(&group.root_surface_id())
            && group.surface_indices().iter().any(|surface_index| {
                render_targets
                    .get(*surface_index)
                    .is_some_and(|target| target.intersection(output_rect) == Some(output_rect))
            }))
        .then_some(index)
    });

    let Some(covering_group_index) = covering_group_index else {
        return PresentationCoverageAnalysis::default();
    };
    let covering_group = &groups[covering_group_index];
    let covering_root_surface_id = covering_group.root_surface_id();
    let surface_details = covering_group
        .surface_indices()
        .iter()
        .filter_map(|index| {
            let surface = surfaces.get(*index)?;
            let target = render_targets.get(*index).copied()?;
            Some(coverage_surface(surface, target, &surface_opacity))
        })
        .collect::<Vec<_>>();
    let covering_order =
        surface_details
            .iter()
            .enumerate()
            .rev()
            .find_map(|(group_order, surface)| {
                surface
                    .target
                    .intersection(output_rect)
                    .is_some_and(|intersection| intersection == output_rect)
                    .then_some(group_order)
            });
    let covering_surface = covering_order.and_then(|order| surface_details.get(order).cloned());
    let visible_surface_ids_above_covering = covering_order
        .map(|covering_order| {
            surface_details
                .iter()
                .skip(covering_order.saturating_add(1))
                .filter(|surface| surface.target.intersects(output_rect))
                .map(|surface| surface.surface_id)
                .collect()
        })
        .unwrap_or_default();
    let mut analysis = PresentationCoverageAnalysis {
        covering_application_group: Some(PresentationCoverageApplicationGroup {
            root_surface_id: covering_root_surface_id,
            surface_ids: covering_group
                .surface_indices()
                .iter()
                .filter_map(|index| surfaces.get(*index).map(|surface| surface.surface_id))
                .collect(),
            surface_details,
            covering_surface: covering_surface.clone(),
            visible_surface_ids_above_covering,
        }),
        opacity: covering_surface
            .as_ref()
            .map_or(PresentationCoverageOpacity::Unknown, |surface| {
                surface.opacity
            }),
        visible_content_above: Vec::new(),
    };

    record_visible_decoration(
        &mut analysis.visible_content_above,
        covering_group,
        decorations,
        output_size,
    );
    for group in groups.iter().skip(covering_group_index + 1) {
        let intersects_output = group.surface_indices().iter().any(|index| {
            render_targets.get(*index).is_some_and(|target| {
                target.intersects(SurfaceTargetRect::new(
                    0,
                    0,
                    output_size.width,
                    output_size.height,
                ))
            })
        });
        let kind = if popup_surface_ids.contains(&group.root_surface_id()) {
            Some(PresentationCoverageContentKind::Popup)
        } else if is_layer_group(group.root_surface_id()) {
            Some(PresentationCoverageContentKind::LayerShell)
        } else if is_application_group(group.root_surface_id()) {
            Some(PresentationCoverageContentKind::Application)
        } else {
            None
        };
        if intersects_output && let Some(kind) = kind {
            analysis
                .visible_content_above
                .push(PresentationCoverageContent {
                    root_surface_id: group.root_surface_id(),
                    kind,
                });
        }
        record_visible_decoration(
            &mut analysis.visible_content_above,
            group,
            decorations,
            output_size,
        );
    }

    analysis
}

fn record_visible_decoration(
    visible_content_above: &mut Vec<PresentationCoverageContent>,
    group: &WindowVisualGroup,
    decorations: &[DecorationRenderInstance],
    output_size: BufferSize,
) {
    let Some(decoration_index) = group.decoration_index() else {
        return;
    };
    let Some(decoration) = decorations.get(decoration_index) else {
        return;
    };
    if decoration.primitives().is_empty() {
        return;
    }
    let (x, y, width, height) = decoration.scene_snapshot().bounds();
    if rect_intersects_output(x, y, width, height, output_size) {
        visible_content_above.push(PresentationCoverageContent {
            root_surface_id: group.root_surface_id(),
            kind: PresentationCoverageContentKind::ServerSideDecoration,
        });
    }
}

fn rect_intersects_output(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    output_size: BufferSize,
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let right = i64::from(x).saturating_add(i64::from(width));
    let bottom = i64::from(y).saturating_add(i64::from(height));
    right > 0
        && bottom > 0
        && i64::from(x) < i64::from(output_size.width)
        && i64::from(y) < i64::from(output_size.height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::render;
    use crate::compositor::{
        DecorationRenderInstance, RenderableSurfaceDamage, SurfaceCommitSequence, SurfacePlacement,
        SurfaceRenderBackend, WindowId,
    };
    use crate::render_backend::buffer::{
        BufferIdAllocator, BufferIdentity, CommittedSurfaceBuffer,
    };
    use std::sync::{Mutex, OnceLock};
    use wayland_server::protocol::wl_output;

    fn test_surface(surface_id: u32, x: i32, y: i32, width: u32, height: u32) -> RenderableSurface {
        static IDS: OnceLock<Mutex<BufferIdAllocator>> = OnceLock::new();
        let identity: BufferIdentity = IDS
            .get_or_init(|| Mutex::new(BufferIdAllocator::default()))
            .lock()
            .expect("test buffer identity allocator")
            .allocate()
            .expect("test buffer identity");
        RenderableSurface {
            alpha_multiplier: u32::MAX,
            surface_id,
            x: 0,
            y: 0,
            width,
            height,
            placement: SurfacePlacement::absolute_root_at(x, y),
            render_backend: SurfaceRenderBackend::NativeWayland,
            render_placement: None,
            visual_clip: None,
            render_target_size: None,
            content_uv_extent: None,
            generation: 1,
            commit_sequence: SurfaceCommitSequence::initial(),
            buffer: CommittedSurfaceBuffer::shm_snapshot(
                identity,
                BufferSize::new(width, height).expect("test surface size"),
                vec![0; (width * height) as usize],
            ),
            viewport_source: None,
            viewport_destination: None,
            buffer_scale: 1,
            buffer_transform: wl_output::Transform::Normal,
            damage: RenderableSurfaceDamage::full(),
        }
    }

    fn analyze(
        surfaces: &[RenderableSurface],
        apps: &[u32],
        layers: &[u32],
    ) -> PresentationCoverageAnalysis {
        let origins = render::surface_origins(surfaces);
        let render_targets = render::surface_render_space_targets(surfaces, &origins, 1.0);
        analyze_presentation_coverage(
            surfaces,
            &[],
            &render_targets,
            &[],
            BufferSize::new(1280, 800).expect("test output size"),
            |root| apps.contains(&root),
            |root| layers.contains(&root),
            |surface, _target| {
                if surface.surface_id == 10 {
                    PresentationCoverageOpacity::OpaqueRgb8888
                } else {
                    PresentationCoverageOpacity::Unknown
                }
            },
        )
    }

    #[test]
    fn selects_covering_group_and_ignores_behind_or_outside_content() {
        let surfaces = vec![
            test_surface(1, 0, 0, 40, 40),
            test_surface(10, 0, 0, 1280, 800),
            test_surface(20, 100, 100, 40, 40),
            test_surface(30, 2000, 0, 40, 40),
        ];
        let analysis = analyze(&surfaces, &[1, 10, 20, 30], &[]);

        assert_eq!(
            analysis.covering_application_group,
            Some(PresentationCoverageApplicationGroup {
                root_surface_id: 10,
                surface_ids: vec![10],
                surface_details: vec![PresentationCoverageSurface {
                    surface_id: 10,
                    target: SurfaceTargetRect::new(0, 0, 1280, 800),
                    opacity: PresentationCoverageOpacity::OpaqueRgb8888,
                    backend: SurfaceRenderBackend::NativeWayland,
                    buffer_source: SurfaceBufferSource::Shm,
                    format: None,
                    modifier: None,
                }],
                covering_surface: Some(PresentationCoverageSurface {
                    surface_id: 10,
                    target: SurfaceTargetRect::new(0, 0, 1280, 800),
                    opacity: PresentationCoverageOpacity::OpaqueRgb8888,
                    backend: SurfaceRenderBackend::NativeWayland,
                    buffer_source: SurfaceBufferSource::Shm,
                    format: None,
                    modifier: None,
                }),
                visible_surface_ids_above_covering: Vec::new(),
            })
        );
        assert!(analysis.can_occlude_behind_content());
        assert_eq!(
            analysis.visible_content_above,
            vec![PresentationCoverageContent {
                root_surface_id: 20,
                kind: PresentationCoverageContentKind::Application,
            }]
        );
    }

    #[test]
    fn rendered_target_bounds_keep_intersecting_content_above_visible() {
        let mut above = test_surface(20, -40, 0, 40, 40);
        above.render_target_size = Some(BufferSize::new(200, 40).expect("render target size"));
        let surfaces = vec![test_surface(10, 0, 0, 1280, 800), above];

        let analysis = analyze(&surfaces, &[10, 20], &[]);

        assert!(
            analysis
                .visible_content_above
                .contains(&PresentationCoverageContent {
                    root_surface_id: 20,
                    kind: PresentationCoverageContentKind::Application,
                })
        );
    }

    #[test]
    fn selects_highest_full_output_surface_as_visual_scanout_source() {
        let root = test_surface(10, 0, 0, 1280, 800);
        let mut source = test_surface(11, 0, 0, 1280, 800);
        source.placement = SurfacePlacement::subsurface(10, 0, 0);
        let mut above = test_surface(12, 0, 0, 32, 32);
        above.placement = SurfacePlacement::subsurface(10, 0, 0);
        let surfaces = vec![root, source, above];
        let origins = render::surface_origins(&surfaces);
        let render_targets = render::surface_render_space_targets(&surfaces, &origins, 1.0);
        let analysis = analyze_presentation_coverage(
            &surfaces,
            &[],
            &render_targets,
            &[],
            BufferSize::new(1280, 800).expect("test output size"),
            |root| root == 10,
            |_| false,
            |surface, _target| {
                if surface.surface_id == 11 {
                    PresentationCoverageOpacity::OpaqueRgb8888
                } else {
                    PresentationCoverageOpacity::Unknown
                }
            },
        );

        let group = analysis
            .covering_application_group
            .expect("covering application group");
        assert_eq!(
            group
                .covering_surface
                .as_ref()
                .map(|surface| surface.surface_id),
            Some(11)
        );
        assert_eq!(group.visible_surface_ids_above_covering, vec![12]);
        assert_eq!(
            group
                .surface_details
                .iter()
                .map(|surface| surface.surface_id)
                .collect::<Vec<_>>(),
            vec![10, 11, 12]
        );
    }

    #[test]
    fn popup_and_layer_content_above_are_recorded_separately() {
        let surfaces = vec![
            test_surface(10, 0, 0, 1280, 800),
            test_surface(40, 1, 1, 20, 20),
            test_surface(50, 2, 2, 20, 20),
        ];
        let analysis = analyze_presentation_coverage(
            &surfaces,
            &[],
            &render::surface_render_space_targets(
                &surfaces,
                &render::surface_origins(&surfaces),
                1.0,
            ),
            &[40],
            BufferSize::new(1280, 800).expect("test output size"),
            |root| root == 10 || root == 40,
            |root| root == 50,
            |surface, _target| {
                if surface.surface_id == 10 {
                    PresentationCoverageOpacity::OpaqueRgb8888
                } else {
                    PresentationCoverageOpacity::Unknown
                }
            },
        );

        assert_eq!(
            analysis.visible_content_above,
            vec![
                PresentationCoverageContent {
                    root_surface_id: 40,
                    kind: PresentationCoverageContentKind::Popup,
                },
                PresentationCoverageContent {
                    root_surface_id: 50,
                    kind: PresentationCoverageContentKind::LayerShell,
                },
            ]
        );
    }

    #[test]
    fn unknown_opacity_cannot_occlude_behind_content() {
        let surfaces = vec![
            test_surface(1, 0, 0, 40, 40),
            test_surface(10, 0, 0, 1280, 800),
        ];
        let analysis = analyze_presentation_coverage(
            &surfaces,
            &[],
            &render::surface_render_space_targets(
                &surfaces,
                &render::surface_origins(&surfaces),
                1.0,
            ),
            &[],
            BufferSize::new(1280, 800).expect("test output size"),
            |root| root == 1 || root == 10,
            |_| false,
            |_, _| PresentationCoverageOpacity::Unknown,
        );

        assert!(analysis.geometrically_covers_output());
        assert!(!analysis.can_occlude_behind_content());
    }

    #[test]
    fn visible_server_decoration_is_content_above_the_client_surface() {
        let surfaces = [test_surface(10, 0, 0, 1280, 800)];
        let decoration = DecorationRenderInstance::test_solid(
            WindowId::from_raw(1).expect("test window id"),
            10,
            0,
            0,
            1280,
            24,
            [0xff, 0, 0, 0xff],
        );
        let analysis = analyze_presentation_coverage(
            &surfaces,
            &[decoration],
            &render::surface_render_space_targets(
                &surfaces,
                &render::surface_origins(&surfaces),
                1.0,
            ),
            &[],
            BufferSize::new(1280, 800).expect("test output size"),
            |root| root == 10,
            |_| false,
            |_, _| PresentationCoverageOpacity::OpaqueRgb8888,
        );

        assert_eq!(
            analysis.visible_content_above,
            vec![PresentationCoverageContent {
                root_surface_id: 10,
                kind: PresentationCoverageContentKind::ServerSideDecoration,
            }]
        );
    }
    #[test]
    fn singleton_fast_path_matches_grouped_reference() {
        let size = BufferSize::new(1280, 800).unwrap();
        let mut surface = test_surface(10, 0, 0, 1, 1);
        let targets = [
            SurfaceTargetRect::new(0, 0, 1280, 800),
            SurfaceTargetRect::new(-20, -20, 1320, 840),
            SurfaceTargetRect::new(0, 0, 1279, 800),
            SurfaceTargetRect::new(2000, 0, 20, 20),
            SurfaceTargetRect::new(0, 0, 0, 800),
        ];
        for parent in [None, Some(10), Some(999)] {
            surface.placement.parent_surface_id = parent;
            for target in targets {
                for app in [false, true] {
                    for layer in [false, true] {
                        for popup in [false, true] {
                            for opacity in [
                                PresentationCoverageOpacity::Unknown,
                                PresentationCoverageOpacity::OpaqueRgb8888,
                            ] {
                                let popup_ids = if popup { &[10][..] } else { &[][..] };
                                let surfaces = std::slice::from_ref(&surface);
                                let actual = analyze_presentation_coverage(
                                    surfaces,
                                    &[],
                                    &[target],
                                    popup_ids,
                                    size,
                                    |_| app,
                                    |_| layer,
                                    |_, _| opacity,
                                );
                                let expected = analyze_grouped_presentation_coverage(
                                    surfaces,
                                    &[],
                                    &[target],
                                    popup_ids,
                                    size,
                                    |_| app,
                                    |_| layer,
                                    |_, _| opacity,
                                );
                                assert_eq!(
                                    actual, expected,
                                    "parent={parent:?}, target={target:?}, app={app}, layer={layer}, popup={popup}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "CPU coverage microbenchmark"]
    fn singleton_coverage_microbenchmark() {
        use std::{hint::black_box, time::Instant};
        let surface = [test_surface(10, 0, 0, 1, 1)];
        let size = BufferSize::new(1280, 800).unwrap();
        for (name, target) in [
            ("covering", SurfaceTargetRect::new(0, 0, 1280, 800)),
            ("uncovered", SurfaceTargetRect::new(0, 0, 100, 100)),
        ] {
            let targets = [target];
            let mut baseline = Vec::new();
            let mut fast = Vec::new();
            for round in 0..8 {
                for optimized in [round % 2 == 0, round % 2 != 0] {
                    let start = Instant::now();
                    for _ in 0..20_000 {
                        let surfaces = black_box(&surface);
                        let result = if optimized {
                            analyze_presentation_coverage(
                                surfaces,
                                &[],
                                black_box(&targets),
                                &[],
                                size,
                                |_| true,
                                |_| false,
                                |_, _| PresentationCoverageOpacity::OpaqueRgb8888,
                            )
                        } else {
                            analyze_grouped_presentation_coverage(
                                surfaces,
                                &[],
                                black_box(&targets),
                                &[],
                                size,
                                |_| true,
                                |_| false,
                                |_, _| PresentationCoverageOpacity::OpaqueRgb8888,
                            )
                        };
                        black_box(result);
                    }
                    let ns = start.elapsed().as_nanos() as f64 / 20_000.;
                    if optimized {
                        fast.push(ns);
                    } else {
                        baseline.push(ns);
                    }
                }
            }
            baseline.sort_by(f64::total_cmp);
            fast.sort_by(f64::total_cmp);
            eprintln!(
                "singleton coverage {name}: grouped {:.1} ns, fast {:.1} ns",
                baseline[4], fast[4]
            );
        }
    }
    #[test]
    fn incremental_coverage_matches_reference_under_mutations() {
        let mut surfaces = (0..6)
            .map(|i| test_surface(10 + i, 0, 0, 1, 1))
            .collect::<Vec<_>>();
        let size = BufferSize::new(1280, 800).unwrap();
        let mut seed = 0x982f37acu32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let options = [
            SurfaceTargetRect::new(0, 0, 1280, 800),
            SurfaceTargetRect::new(-10, -10, 1300, 820),
            SurfaceTargetRect::new(10, 10, 50, 50),
            SurfaceTargetRect::new(2000, 0, 1, 1),
            SurfaceTargetRect::new(0, 0, 0, 0),
        ];
        let hits_before = STRUCTURAL_HITS.with(|h| h.get());
        for round in 0..4096 {
            // Include cycles, absent parents, root/subsurface ordering, popup
            // splits, role changes, moving targets and live opacity changes.
            if round % 4 == 0 {
                for i in 0..surfaces.len() {
                    surfaces[i].placement.parent_surface_id = match next() % 4 {
                        0 => None,
                        1 => Some(999),
                        _ => Some(10 + next() % 6),
                    };
                    surfaces[i].render_placement = None;
                    if next() % 4 == 0 {
                        surfaces[i].render_placement = Some(
                            crate::compositor::SurfacePlacement::subsurface(10 + next() % 6, 0, 0),
                        );
                    }
                }
                surfaces.rotate_left((next() % 6) as usize);
            }
            let targets = (0..6)
                .map(|_| options[(next() % 5) as usize])
                .collect::<Vec<_>>();
            let app = next();
            let layer = next();
            let popup = next();
            let opaque = next();
            let popups = (10..16)
                .filter(|id| popup & (1 << (id - 10)) != 0)
                .collect::<Vec<_>>();
            let is_app = |id: u32| app & (1 << (id - 10)) != 0;
            let is_layer = |id: u32| layer & (1 << (id - 10)) != 0;
            for pass in 0..2 {
                let opacity = |surface: &RenderableSurface, _| {
                    if (opaque ^ if pass == 0 { 0 } else { u32::MAX })
                        & (1 << (surface.surface_id - 10))
                        != 0
                    {
                        PresentationCoverageOpacity::OpaqueRgb8888
                    } else {
                        PresentationCoverageOpacity::Unknown
                    }
                };
                let expected = analyze_grouped_presentation_coverage(
                    &surfaces,
                    &[],
                    &targets,
                    &popups,
                    size,
                    is_app,
                    is_layer,
                    opacity,
                );
                let actual = analyze_presentation_coverage(
                    &surfaces,
                    &[],
                    &targets,
                    &popups,
                    size,
                    is_app,
                    is_layer,
                    opacity,
                );
                assert_eq!(actual, expected, "round {round}, pass {pass}");
            }
        }
        assert!(STRUCTURAL_HITS.with(|h| h.get()) > hits_before);
    }

    #[test]
    #[ignore = "CPU coverage microbenchmark"]
    fn incremental_coverage_microbenchmark() {
        use std::{hint::black_box, time::Instant};
        let size = BufferSize::new(1280, 800).unwrap();
        for count in [2, 4, 8, 16, 32] {
            let surfaces = (0..count)
                .map(|i| test_surface(10 + i, 0, 0, 1, 1))
                .collect::<Vec<_>>();
            let mut targets = vec![SurfaceTargetRect::new(2000, 0, 1, 1); count as usize];
            targets[0] = SurfaceTargetRect::new(0, 0, 1280, 800);
            let mut baseline = Vec::new();
            let mut incremental = Vec::new();
            for round in 0..8 {
                for fast in [round % 2 == 0, round % 2 != 0] {
                    let start = Instant::now();
                    for _ in 0..10_000 {
                        let a = black_box(&surfaces);
                        let t = black_box(&targets);
                        let result = if fast {
                            analyze_presentation_coverage(
                                a,
                                &[],
                                t,
                                &[],
                                size,
                                |_| true,
                                |_| false,
                                |_, _| PresentationCoverageOpacity::OpaqueRgb8888,
                            )
                        } else {
                            analyze_grouped_presentation_coverage(
                                a,
                                &[],
                                t,
                                &[],
                                size,
                                |_| true,
                                |_| false,
                                |_, _| PresentationCoverageOpacity::OpaqueRgb8888,
                            )
                        };
                        black_box(result);
                    }
                    let ns = start.elapsed().as_nanos() as f64 / 10_000.;
                    if fast {
                        incremental.push(ns);
                    } else {
                        baseline.push(ns);
                    }
                }
            }
            baseline.sort_by(f64::total_cmp);
            incremental.sort_by(f64::total_cmp);
            eprintln!(
                "incremental coverage {count} surfaces: grouped {:.1} ns, incremental {:.1} ns",
                baseline[4], incremental[4]
            );
        }
    }
}
