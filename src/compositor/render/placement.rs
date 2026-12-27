use super::*;

pub fn server_frame_rects_by_surface(surfaces: &[RenderableSurface]) -> Vec<Vec<ServerFrameRect>> {
    surfaces
        .iter()
        .map(server_frame_rects_for_surface)
        .collect()
}

pub fn server_frame_rects_for_surface(surface: &RenderableSurface) -> Vec<ServerFrameRect> {
    if let Some(bounds) = xwayland_visual_backing_target(surface, surface.visual_clip.as_ref()) {
        return vec![ServerFrameRect {
            color: ServerFrameColor::XwaylandBacking,
            x: 0,
            y: 0,
            width: bounds.width(),
            height: bounds.height(),
        }];
    }
    Vec::new()
}

pub fn surface_origins(surfaces: &[RenderableSurface]) -> Vec<(i32, i32)> {
    if surfaces
        .iter()
        .all(|surface| surface.placement.parent_surface_id.is_none())
    {
        return surfaces
            .iter()
            .enumerate()
            .map(|(index, surface)| root_surface_origin_for_ordinal(index, surface))
            .collect();
    }

    let index_by_id: rustc_hash::FxHashMap<u32, usize> = surfaces
        .iter()
        .enumerate()
        .map(|(index, surface)| (surface.surface_id, index))
        .collect();
    let root_ordinals = root_surface_ordinals(surfaces, &index_by_id);
    let mut origins = vec![None; surfaces.len()];
    let mut resolving = vec![false; surfaces.len()];

    for index in 0..surfaces.len() {
        let origin = resolve_surface_origin(
            index,
            surfaces,
            &index_by_id,
            &root_ordinals,
            &mut origins,
            &mut resolving,
        );
        origins[index] = Some(origin);
    }

    origins
        .into_iter()
        .enumerate()
        .map(|(index, origin)| origin.unwrap_or_else(|| surface_origin(index, &surfaces[index])))
        .collect()
}

pub(super) fn surface_root_indices(surfaces: &[RenderableSurface]) -> Vec<usize> {
    if surfaces
        .iter()
        .all(|surface| surface.placement.parent_surface_id.is_none())
    {
        return (0..surfaces.len()).collect();
    }

    let index_by_id: rustc_hash::FxHashMap<u32, usize> = surfaces
        .iter()
        .enumerate()
        .map(|(index, surface)| (surface.surface_id, index))
        .collect();
    let mut roots = vec![None; surfaces.len()];
    let mut resolving = vec![false; surfaces.len()];

    for index in 0..surfaces.len() {
        let root =
            resolve_surface_root_index(index, surfaces, &index_by_id, &mut roots, &mut resolving);
        roots[index] = Some(root);
    }

    roots
        .into_iter()
        .enumerate()
        .map(|(index, root)| root.unwrap_or(index))
        .collect()
}

fn resolve_surface_root_index(
    index: usize,
    surfaces: &[RenderableSurface],
    index_by_id: &rustc_hash::FxHashMap<u32, usize>,
    roots: &mut [Option<usize>],
    resolving: &mut [bool],
) -> usize {
    if let Some(root) = roots[index] {
        return root;
    }
    if resolving[index] {
        return index;
    }

    resolving[index] = true;
    let placement = surfaces[index]
        .render_placement
        .unwrap_or(surfaces[index].placement);
    let root = placement
        .parent_surface_id
        .and_then(|parent_id| index_by_id.get(&parent_id).copied())
        .filter(|parent_index| *parent_index != index)
        .map(|parent_index| {
            resolve_surface_root_index(parent_index, surfaces, index_by_id, roots, resolving)
        })
        .unwrap_or(index);
    resolving[index] = false;
    roots[index] = Some(root);
    root
}

fn root_surface_ordinals(
    surfaces: &[RenderableSurface],
    index_by_id: &rustc_hash::FxHashMap<u32, usize>,
) -> rustc_hash::FxHashMap<u32, usize> {
    let mut root_ordinals = rustc_hash::FxHashMap::default();
    let mut root_count = 0;

    for surface in surfaces {
        let has_visible_parent = surface
            .placement
            .parent_surface_id
            .is_some_and(|parent_id| index_by_id.contains_key(&parent_id));
        if has_visible_parent {
            continue;
        }

        root_ordinals.insert(surface.surface_id, root_count);
        root_count += 1;
    }

    root_ordinals
}

fn resolve_surface_origin(
    index: usize,
    surfaces: &[RenderableSurface],
    index_by_id: &rustc_hash::FxHashMap<u32, usize>,
    root_ordinals: &rustc_hash::FxHashMap<u32, usize>,
    origins: &mut [Option<(i32, i32)>],
    resolving: &mut [bool],
) -> (i32, i32) {
    if let Some(origin) = origins[index] {
        return origin;
    }
    if resolving[index] {
        return root_surface_origin(index, &surfaces[index], root_ordinals);
    }

    resolving[index] = true;
    let surface = &surfaces[index];
    let placement = surface.render_placement.unwrap_or(surface.placement);
    let origin = placement
        .parent_surface_id
        .and_then(|parent_id| index_by_id.get(&parent_id).copied())
        .filter(|parent_index| *parent_index != index)
        .map(|parent_index| {
            let parent_origin = resolve_surface_origin(
                parent_index,
                surfaces,
                index_by_id,
                root_ordinals,
                origins,
                resolving,
            );
            (
                parent_origin.0 + placement.local_x + surface.x,
                parent_origin.1 + placement.local_y + surface.y,
            )
        })
        .unwrap_or_else(|| root_surface_origin(index, surface, root_ordinals));
    resolving[index] = false;
    origins[index] = Some(origin);
    origin
}

fn root_surface_origin(
    fallback_index: usize,
    surface: &RenderableSurface,
    root_ordinals: &rustc_hash::FxHashMap<u32, usize>,
) -> (i32, i32) {
    let root_index = root_ordinals
        .get(&surface.surface_id)
        .copied()
        .unwrap_or(fallback_index);
    root_surface_origin_for_ordinal(root_index, surface)
}

fn root_surface_origin_for_ordinal(root_index: usize, surface: &RenderableSurface) -> (i32, i32) {
    let placement = surface.render_placement.unwrap_or(surface.placement);
    match placement.root_mode {
        RootPlacementMode::CascadedWindow => {
            let (root_x, root_y) = cascaded_root_position(root_index);
            (
                root_x + placement.local_x + surface.x,
                root_y + placement.local_y + surface.y,
            )
        }
        RootPlacementMode::Absolute => (
            placement.local_x.saturating_add(surface.x),
            placement.local_y.saturating_add(surface.y),
        ),
    }
}

pub fn surface_origin(index: usize, surface: &RenderableSurface) -> (i32, i32) {
    let cascade = index as i32 * SURFACE_CASCADE_STEP;
    (
        FIRST_SURFACE_OFFSET.0 + cascade + surface.x,
        FIRST_SURFACE_OFFSET.1 + cascade + surface.y,
    )
}

#[allow(dead_code, reason = "Reserved for alternate runtime paths")]
pub fn surface_local_point_at_origin(
    surface: &RenderableSurface,
    origin: (i32, i32),
    output_x: f64,
    output_y: f64,
) -> Option<(f64, f64)> {
    let (target_width, target_height) = surface
        .render_target_size
        .map(|size| (size.width, size.height))
        .unwrap_or((surface.width, surface.height));
    let assignment = SurfaceRenderSpaceAssignment {
        target: SurfaceTargetRect::new(origin.0, origin.1, target_width, target_height),
        visual_clip: surface.visual_clip.clone(),
    };
    surface_local_point_for_assignment(surface, &assignment, output_x, output_y)
}

pub fn surface_logical_extent(surface: &RenderableSurface) -> Option<(u32, u32)> {
    let extent = surface_buffer_mapping(surface)
        .map(SurfaceBufferMapping::surface_extent)
        .map(|size| (size.width, size.height))
        .unwrap_or((surface.width, surface.height));
    (extent.0 > 0 && extent.1 > 0).then_some(extent)
}

/// Invert the exact logical target and visual aperture used by scene rendering.
/// The result remains surface-local logical coordinates; it is never a buffer
/// pixel coordinate.
pub fn surface_local_point_for_assignment(
    surface: &RenderableSurface,
    assignment: &SurfaceRenderSpaceAssignment,
    output_x: f64,
    output_y: f64,
) -> Option<(f64, f64)> {
    if !output_x.is_finite() || !output_y.is_finite() {
        return None;
    }
    let target = assignment.target;
    let target_x = f64::from(target.x());
    let target_y = f64::from(target.y());
    let target_width = f64::from(target.width());
    let target_height = f64::from(target.height());
    let relative_x = output_x - target_x;
    let relative_y = output_y - target_y;
    if target_width <= 0.0
        || target_height <= 0.0
        || relative_x < 0.0
        || relative_y < 0.0
        || relative_x >= target_width
        || relative_y >= target_height
    {
        return None;
    }

    let visible =
        surface_render_plans_with_aperture(surface, target, assignment.visual_clip.as_ref())
            .into_iter()
            .filter(|plan| !plan.edge_fill)
            .any(|plan| {
                let content = plan.content_target;
                output_x >= f64::from(content.x())
                    && output_y >= f64::from(content.y())
                    && output_x < f64::from(content.right())
                    && output_y < f64::from(content.bottom())
            });
    if !visible {
        return None;
    }

    let (logical_width, logical_height) = surface_logical_extent(surface)?;
    Some((
        relative_x * f64::from(logical_width) / target_width,
        relative_y * f64::from(logical_height) / target_height,
    ))
}
