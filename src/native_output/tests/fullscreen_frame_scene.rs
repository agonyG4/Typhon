use super::output::test_renderable_surface;
use super::*;
use crate::egl_renderer::{
    BufferAge, EglPartialRepaintCapabilities, OutputDamage, PartialRepaintPlanner, RepaintMode,
};
use oblivion_one::compositor::{
    AnimationTime, FullscreenRenderPlanMetrics, PresentationSceneSample, ResolvedEffectScene,
    SceneNodeId,
};
use oblivion_one::effects::{EffectRect, EffectRegion};
use oblivion_one::presentation_animation::PresentationFrameSnapshot;
use oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot;
use oblivion_one::window_lifecycle_animation::LifecycleSceneSample;
use std::borrow::Cow;

#[test]
fn solitary_fullscreen_snapshot_matches_the_filtered_renderer_scene() {
    let rear = test_renderable_surface(101, 80, 80, 500, 300, RenderableSurfaceDamage::Empty);
    let owner = test_renderable_surface(102, 0, 0, 1280, 800, RenderableSurfaceDamage::Full);
    let renderer_surfaces = vec![owner.clone()];
    let raw_surfaces = vec![rear.clone(), owner.clone()];
    let raw_decorations = vec![
        DecorationSceneSnapshot::from_bounds(
            WindowId::from_raw(101).unwrap(),
            rear.surface_id,
            74,
            54,
            512,
            328,
            1,
        ),
        DecorationSceneSnapshot::from_bounds(
            WindowId::from_raw(102).unwrap(),
            owner.surface_id,
            0,
            0,
            1280,
            800,
            1,
        ),
    ];
    let snapshot = NativeSceneSnapshot::from_surfaces(&renderer_surfaces, Vec::new());
    let output_id = OutputId::from_raw(1).expect("test output id");
    let resolved_scene = ResolvedNativeFrameScene {
        window_preview: None,
        surfaces: Cow::Owned(renderer_surfaces.clone()),
        surface_scene_node_ids: Cow::Owned(vec![SceneNodeId::from_raw(1).unwrap()]),
        presentation_owner_root_surface_ids: Cow::Owned(vec![901]),
        decorations: Vec::new(),
        window_corners: Vec::new(),
        window_shadow_style: None,
        popup_surface_ids: Cow::Owned(Vec::new()),
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: oblivion_one::compositor::SpecialWorkspaceDim::default(),
        wallpaper_echo: None,
        resize_morphs: Vec::new(),
        render_generation: 1,
        visibility: FullscreenRenderPlanMetrics {
            fullscreen_active: true,
            owner_root_surface_id: Some(owner.surface_id),
            fullscreen_composition_active: true,
            fullscreen_transition_pending: false,
            solitary_tree_active: true,
            cadence_owner_active: true,
            culled_surface_count: 1,
            wallpaper_culled: true,
            visible_overlay_count: 0,
            fullscreen_allowed_application_roots: 0,
            fullscreen_allowed_layer_roots: 0,
            fullscreen_culled_application_roots: 1,
            fullscreen_culled_layer_roots: 0,
            fullscreen_above_reason: None,
            rejection: None,
        },
        scene_identity_signature: snapshot.identity_signature(),
        snapshot,
        canonical_scene_evidence: None,
        effects: ResolvedEffectScene::default(),
        workspace_presentation_sample: None,
        special_workspace_presentation: None,
        effect_scene_resolution_ns: None,
        effect_scene_visible_instances: 0,
        presentation: PresentationSceneSample {
            output_id,
            sampled_at: AnimationTime::from_nanos(0),
            sample_time_source:
                oblivion_one::compositor::PresentationSampleTimeSource::ZeroFallback,
            windows: Vec::new(),
            transforms: Vec::new(),
            opacities: Vec::new(),
            clips: Vec::new(),
            active_transitions: 0,
            sampled_windows: 0,
        },
        presentation_snapshot: PresentationFrameSnapshot::empty_for_output(output_id),
        lifecycle: LifecycleSceneSample {
            sampled_at: AnimationTime::from_nanos(0),
            samples: Vec::new(),
            minimized_visual_resource_payload_ids: Vec::new(),
        },
        lifecycle_marker_insertions: Vec::new(),
        lifecycle_surfaces: Vec::new(),
        lifecycle_decorations: Vec::new(),
        lifecycle_snapshot: LifecycleFrameSnapshot::default(),
        window_exit_evidence: Vec::new(),
    };
    let snapshot = NativeFrameSceneSnapshot::from_resolved_frame_scene(
        output_id,
        1,
        &resolved_scene,
        NativeCursorDamageBounds::default(),
    );
    let renderer_ids = renderer_surfaces
        .iter()
        .map(|surface| surface.surface_id)
        .collect::<Vec<_>>();
    let snapshot_ids = snapshot
        .scene
        .surfaces
        .iter()
        .map(|surface| surface.surface_id)
        .collect::<Vec<_>>();

    let raw_snapshot = NativeSceneSnapshot::from_surfaces(&raw_surfaces, raw_decorations);
    assert_ne!(
        renderer_ids,
        raw_snapshot
            .surfaces
            .iter()
            .map(|surface| surface.surface_id)
            .collect::<Vec<_>>()
    );
    assert_eq!(renderer_ids, snapshot_ids);
    assert!(snapshot.scene.decorations.is_empty());
    assert_eq!(raw_snapshot.decorations.len(), 2);
}

#[test]
fn freezing_a_resolved_scene_shares_shm_payload_backing() {
    let surface =
        super::output::test_renderable_surface(901, 0, 0, 16, 12, RenderableSurfaceDamage::Full);
    let original_pixels = surface
        .buffer
        .cpu_pixels()
        .expect("test surface uses SHM")
        .as_ptr();
    let surfaces = vec![surface];
    let snapshot = NativeSceneSnapshot::from_surfaces(&surfaces, Vec::new());
    let output_id = OutputId::from_raw(1).expect("test output id");
    let resolved_scene = ResolvedNativeFrameScene {
        window_preview: None,
        surfaces: Cow::Borrowed(&surfaces),
        surface_scene_node_ids: Cow::Borrowed(&[SceneNodeId::from_raw(1).unwrap()]),
        presentation_owner_root_surface_ids: Cow::Borrowed(&[901]),
        decorations: Vec::new(),
        window_corners: Vec::new(),
        window_shadow_style: None,
        popup_surface_ids: Cow::Borrowed(&[]),
        external_overlay_surface_ids: Vec::new(),
        special_workspace_dim: oblivion_one::compositor::SpecialWorkspaceDim::default(),
        wallpaper_echo: None,
        resize_morphs: Vec::new(),
        render_generation: 1,
        visibility: FullscreenRenderPlanMetrics::default(),
        scene_identity_signature: snapshot.identity_signature(),
        snapshot,
        canonical_scene_evidence: None,
        effects: ResolvedEffectScene::default(),
        workspace_presentation_sample: None,
        special_workspace_presentation: None,
        effect_scene_resolution_ns: None,
        effect_scene_visible_instances: 0,
        presentation: PresentationSceneSample::empty_for_output(
            output_id,
            AnimationTime::from_nanos(7),
            oblivion_one::compositor::PresentationSampleTimeSource::ZeroFallback,
        ),
        presentation_snapshot: PresentationFrameSnapshot::empty_for_output(output_id),
        lifecycle: LifecycleSceneSample {
            sampled_at: AnimationTime::from_nanos(7),
            samples: Vec::new(),
            minimized_visual_resource_payload_ids: Vec::new(),
        },
        lifecycle_marker_insertions: Vec::new(),
        lifecycle_surfaces: Vec::new(),
        lifecycle_decorations: Vec::new(),
        lifecycle_snapshot: LifecycleFrameSnapshot::default(),
        window_exit_evidence: Vec::new(),
    };
    let frozen = resolved_scene.into_owned();
    assert_eq!(
        frozen.surfaces[0]
            .buffer
            .cpu_pixels()
            .expect("frozen surface uses SHM")
            .as_ptr(),
        original_pixels,
        "freezing a frame scene must clone surface metadata, not SHM pixels"
    );
}

#[test]
fn fullscreen_restore_damage_repairs_the_culled_window_and_ssd() {
    let rear = test_renderable_surface(201, 80, 80, 500, 300, RenderableSurfaceDamage::Empty);
    let owner = test_renderable_surface(202, 0, 0, 1280, 800, RenderableSurfaceDamage::Empty);
    let fullscreen = NativeSceneSnapshot::from_surfaces(std::slice::from_ref(&owner), Vec::new());
    let restore_decoration = DecorationSceneSnapshot::from_bounds(
        WindowId::from_raw(201).unwrap(),
        rear.surface_id,
        74,
        54,
        512,
        328,
        1,
    );
    let restored = NativeSceneSnapshot::from_surfaces(&[rear, owner], vec![restore_decoration]);
    let damage = native_output_damage_for_scene_snapshots(
        1280,
        800,
        &fullscreen,
        &restored,
        NativeCursorDamageBounds::default(),
    );

    assert!(!damage.is_empty());
    assert!(
        damage.rects.iter().any(|rect| {
            rect.x <= 74
                && rect.y <= 54
                && rect.x.saturating_add(rect.width as i32) >= 586
                && rect.y.saturating_add(rect.height as i32) >= 382
        }),
        "restore damage must include the rear window's returning SSD"
    );
}

fn fullscreen_scene(owner_generation: u64) -> NativeSceneSnapshot {
    let mut owner = test_renderable_surface(302, 0, 0, 64, 40, RenderableSurfaceDamage::Empty);
    owner.generation = owner_generation;
    NativeSceneSnapshot::from_surfaces(std::slice::from_ref(&owner), Vec::new())
}

fn restored_scene() -> NativeSceneSnapshot {
    let rear = test_renderable_surface(301, 5, 7, 22, 14, RenderableSurfaceDamage::Empty);
    let owner = test_renderable_surface(302, 37, 9, 22, 25, RenderableSurfaceDamage::Empty);
    NativeSceneSnapshot::from_surfaces(
        &[rear, owner],
        vec![
            DecorationSceneSnapshot::from_bounds(
                WindowId::from_raw(301).unwrap(),
                301,
                4,
                4,
                24,
                18,
                1,
            ),
            DecorationSceneSnapshot::from_bounds(
                WindowId::from_raw(302).unwrap(),
                302,
                36,
                5,
                24,
                29,
                1,
            ),
        ],
    )
}

fn scene_pixel(scene: &NativeSceneSnapshot, x: i32, y: i32) -> u32 {
    let mut pixel = 0xff10_1018;
    for surface in &scene.surfaces {
        if surface.bounds.is_some_and(|bounds| {
            x >= bounds.x
                && y >= bounds.y
                && x < bounds.x.saturating_add(bounds.width as i32)
                && y < bounds.y.saturating_add(bounds.height as i32)
        }) {
            pixel = 0xff00_0000
                | ((surface.surface_id & 0xff) << 8)
                | (surface.content_generation as u32 & 0xff);
        }
    }
    for decoration in &scene.decorations {
        let (window_id, _) = decoration.identity();
        let (decoration_x, decoration_y, width, height) = decoration.bounds();
        if x >= decoration_x
            && y >= decoration_y
            && x < decoration_x.saturating_add(width as i32)
            && y < decoration_y.saturating_add(height as i32)
        {
            pixel = 0xffff_0000 | (window_id.get() as u32 & 0xff);
        }
    }
    if scene.effect_damage.contains_point(x, y) {
        let red = (x.saturating_mul(17).saturating_add(y.saturating_mul(5)) & 0xff) as u32;
        let green = (x.saturating_mul(3).saturating_add(y.saturating_mul(19)) & 0xff) as u32;
        return 0xff00_0000 | (red << 16) | (green << 8) | 0x40;
    }
    pixel
}

fn paint_scene(
    pixels: &mut [u32],
    width: u32,
    height: u32,
    scene: &NativeSceneSnapshot,
    damage: Option<&[NativeDamageRect]>,
) {
    let full = [NativeDamageRect {
        x: 0,
        y: 0,
        width,
        height,
    }];
    for rect in damage.unwrap_or(&full) {
        let Some(rect) = rect.clipped_to_output(width, height) else {
            continue;
        };
        for y in rect.y..rect.y.saturating_add(rect.height as i32) {
            for x in rect.x..rect.x.saturating_add(rect.width as i32) {
                pixels[y as usize * width as usize + x as usize] = scene_pixel(scene, x, y);
            }
        }
    }
}

#[test]
fn fullscreen_restore_matches_full_reference_for_buffer_ages_one_two_three() {
    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 40;
    let normal = NativeSceneSnapshot::from_surfaces(
        &[
            test_renderable_surface(301, 5, 7, 22, 14, RenderableSurfaceDamage::Empty),
            test_renderable_surface(302, 37, 9, 22, 25, RenderableSurfaceDamage::Empty),
        ],
        Vec::new(),
    );
    let restored = restored_scene();

    for age in 1..=3_u32 {
        let output_id = OutputId::from_raw(1).expect("nonzero output id");
        let mut history = NativeSceneHistory::new(NativeFrameSceneSnapshot {
            output_id,
            frame_id: 0,
            render_generation: 0,
            scene: normal.clone(),
            cursor_damage: NativeCursorDamageBounds::default(),
            presentation: PresentationFrameSnapshot::empty_for_output(output_id),
            lifecycle: LifecycleFrameSnapshot::default(),
            canonical_scene_evidence: None,
            window_exit_evidence: Vec::new(),
        });
        for frame_id in 1..=20_u64 {
            let scene = fullscreen_scene(frame_id);
            history.replace_ready(NativeFrameSceneSnapshot {
                output_id,
                frame_id,
                render_generation: frame_id,
                scene,
                cursor_damage: NativeCursorDamageBounds::default(),
                presentation: PresentationFrameSnapshot::empty_for_output(output_id),
                lifecycle: LifecycleFrameSnapshot::default(),
                canonical_scene_evidence: None,
                window_exit_evidence: Vec::new(),
            });
            let token = 700 + frame_id;
            assert!(history.queue_submission(token));
            assert!(history.promote_pageflip(token));
        }

        let mut planner = PartialRepaintPlanner::new(
            (WIDTH, HEIGHT),
            EglPartialRepaintCapabilities {
                buffer_age: true,
                partial_render_repair: true,
                swap_buffers_with_damage: true,
            },
        );
        for _ in 0..age {
            let plan = planner.plan(OutputDamage::Full, BufferAge::Value(0));
            planner.commit_presented_transition(plan.render_damage.clone());
        }
        let current_damage = native_output_damage_for_scene_snapshots(
            WIDTH,
            HEIGHT,
            history.presented_scene(),
            &restored,
            NativeCursorDamageBounds::default(),
        );
        let plan = planner.plan(
            current_damage.as_renderer_damage(WIDTH, HEIGHT),
            BufferAge::Value(age as i32),
        );
        let repair_rects = plan
            .repair_damage
            .rects_slice()
            .iter()
            .map(|rect| NativeDamageRect {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
            })
            .collect::<Vec<_>>();
        let fullscreen = history.presented_scene().clone();
        let mut reused = vec![0; (WIDTH * HEIGHT) as usize];
        paint_scene(&mut reused, WIDTH, HEIGHT, &fullscreen, None);
        if plan.mode == RepaintMode::Full {
            paint_scene(&mut reused, WIDTH, HEIGHT, &restored, None);
        } else {
            paint_scene(&mut reused, WIDTH, HEIGHT, &restored, Some(&repair_rects));
        }
        let mut reference = vec![0; (WIDTH * HEIGHT) as usize];
        paint_scene(&mut reference, WIDTH, HEIGHT, &restored, None);

        assert_eq!(
            reused, reference,
            "age {age} restore differs from reference"
        );
        for (x, y) in [(5, 7), (4, 4), (37, 9), (36, 5), (0, 0)] {
            assert_eq!(
                reused[y * WIDTH as usize + x],
                reference[y * WIDTH as usize + x],
                "stale pixel at ({x},{y}) for age {age}"
            );
        }
    }
}

#[test]
fn removed_nonuniform_blur_pixels_are_repaired() {
    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 40;
    let owner = test_renderable_surface(401, 0, 0, WIDTH, HEIGHT, RenderableSurfaceDamage::Empty);
    let blur_region = EffectRegion::from_rect(EffectRect::new(7, 9, 18, 12).unwrap());
    let mut previous = NativeSceneSnapshot::from_surfaces(std::slice::from_ref(&owner), Vec::new());
    previous.effect_damage = blur_region;
    previous.effect_identity_signature = 1;
    let current = NativeSceneSnapshot::from_surfaces(std::slice::from_ref(&owner), Vec::new());

    let damage = native_output_damage_for_scene_snapshots(
        WIDTH,
        HEIGHT,
        &previous,
        &current,
        NativeCursorDamageBounds::default(),
    );
    let repair_rects = damage
        .rects
        .iter()
        .map(|rect| NativeDamageRect {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        })
        .collect::<Vec<_>>();
    let mut reused = vec![0; (WIDTH * HEIGHT) as usize];
    paint_scene(&mut reused, WIDTH, HEIGHT, &previous, None);
    paint_scene(&mut reused, WIDTH, HEIGHT, &current, Some(&repair_rects));
    let mut reference = vec![0; (WIDTH * HEIGHT) as usize];
    paint_scene(&mut reference, WIDTH, HEIGHT, &current, None);

    assert_eq!(reused, reference);
    assert!(
        damage.rects.iter().any(|rect| {
            rect.x <= 7
                && rect.y <= 9
                && rect.x.saturating_add(rect.width as i32) >= 25
                && rect.y.saturating_add(rect.height as i32) >= 21
        }),
        "effect removal must repair the old blur region"
    );
}
