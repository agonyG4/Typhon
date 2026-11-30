use super::*;

pub(super) fn partial_scene_damage_rects(
    previous_snapshots: &[SceneSurfaceSnapshot],
    elements: &[RenderSceneElement],
    snapshots: &[SceneSurfaceSnapshot],
    frame_width: u32,
    frame_height: u32,
) -> Option<Vec<OutputRect>> {
    if previous_snapshots.len() != snapshots.len() || elements.len() != snapshots.len() {
        return None;
    }

    let mut damage_rects = Vec::new();
    for ((previous, element), snapshot) in previous_snapshots
        .iter()
        .zip(elements)
        .zip(snapshots.iter())
    {
        if previous.surface_id != snapshot.surface_id {
            return None;
        }

        if previous.target != snapshot.target
            || previous.visible_target != snapshot.visible_target
            || previous.backing_target != snapshot.backing_target
            || previous.content_regions != snapshot.content_regions
        {
            if let Some(rect) = previous
                .visible_target
                .output_rect()
                .clipped_to_output(frame_width, frame_height)
            {
                damage_rects.push(rect);
            }
            if let Some(rect) = snapshot
                .visible_target
                .output_rect()
                .clipped_to_output(frame_width, frame_height)
            {
                damage_rects.push(rect);
            }
            if let Some(rect) = previous.backing_target.and_then(|target| {
                target
                    .output_rect()
                    .clipped_to_output(frame_width, frame_height)
            }) {
                damage_rects.push(rect);
            }
            if let Some(rect) = snapshot.backing_target.and_then(|target| {
                target
                    .output_rect()
                    .clipped_to_output(frame_width, frame_height)
            }) {
                damage_rects.push(rect);
            }
            continue;
        }

        if previous.buffer_width != snapshot.buffer_width
            || previous.buffer_height != snapshot.buffer_height
        {
            if let Some(rect) = snapshot
                .visible_target
                .output_rect()
                .clipped_to_output(frame_width, frame_height)
            {
                damage_rects.push(rect);
            }
            continue;
        }

        if previous.generation == snapshot.generation {
            continue;
        }

        match &element.damage {
            RenderableSurfaceDamage::Empty => {}
            RenderableSurfaceDamage::Full | RenderableSurfaceDamage::HistoryLost => {
                if let Some(rect) = snapshot
                    .visible_target
                    .output_rect()
                    .clipped_to_output(frame_width, frame_height)
                {
                    damage_rects.push(rect);
                }
            }
            RenderableSurfaceDamage::Partial(_) => {
                for rect in element
                    .damage
                    .clipped_rects(element.buffer_size.width, element.buffer_size.height)
                {
                    for rect in output_damage_rects_for_element(element, rect) {
                        if let Some(rect) = rect.clipped_to_output(frame_width, frame_height) {
                            damage_rects.push(rect);
                        }
                    }
                }
            }
        }
    }

    Some(coalesce_output_rects(damage_rects))
}

pub(super) fn output_damage_rects_for_element(
    element: &RenderSceneElement,
    rect: SurfaceDamageRect,
) -> Vec<OutputRect> {
    element
        .output_damage_targets_for_buffer_rect(rect)
        .into_iter()
        .map(SurfaceTargetRect::output_rect)
        .collect()
}

pub(super) fn scale_rect_edge(
    value: u32,
    from_extent: u32,
    to_extent: u32,
    round_up: bool,
) -> Option<u32> {
    if from_extent == 0 {
        return None;
    }
    let numerator = u64::from(value).checked_mul(u64::from(to_extent))?;
    let numerator = if round_up {
        numerator.checked_add(u64::from(from_extent - 1))?
    } else {
        numerator
    };
    u32::try_from(numerator / u64::from(from_extent)).ok()
}
