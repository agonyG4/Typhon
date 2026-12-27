
use super::*;
use crate::compositor::{SurfaceCommitSequence, SurfacePlacement, ViewportSourceRect};
use crate::presentation_animation::{
    PresentationGeometryTransform, PresentationGroupTransform, PresentationOpacity,
    PresentationRect,
};
use crate::render_backend::buffer::{
    BufferIdAllocator, BufferIdentity, BufferSize, CommittedSurfaceBuffer,
};
use std::sync::{Arc, Mutex, OnceLock};

fn test_buffer_identity() -> BufferIdentity {
    static IDS: OnceLock<Mutex<BufferIdAllocator>> = OnceLock::new();
    IDS.get_or_init(|| Mutex::new(BufferIdAllocator::default()))
        .lock()
        .expect("test buffer identity allocator")
        .allocate()
        .expect("test buffer identity")
}

fn shm_buffer(width: u32, height: u32, pixels: Vec<u32>) -> CommittedSurfaceBuffer {
    CommittedSurfaceBuffer::shm_snapshot(
        test_buffer_identity(),
        BufferSize::new(width, height).expect("test surfaces use non-zero sizes"),
        pixels,
    )
}

fn absolute_test_surface(surface_id: u32, x: i32, y: i32) -> RenderableSurface {
    RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id,
        x: 0,
        y: 0,
        width: 1,
        height: 1,
        placement: SurfacePlacement::absolute_root_at(x, y),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(1, 1, vec![0xffff_ffff]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    }
}

fn solid_test_surface(
    surface_id: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    pixel: u32,
) -> RenderableSurface {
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
        generation: 0,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: shm_buffer(width, height, vec![pixel; (width * height) as usize]),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: crate::compositor::RenderableSurfaceDamage::full(),
    }
}

fn solid_test_decoration(
    window_id: WindowId,
    root_surface_id: u32,
    width: u32,
    height: u32,
    pixel: [u8; 4],
) -> DecorationRenderInstance {
    let outer = DecorationRect::new(0, 0, width, height);
    let layout = super::super::decoration::layout::DecorationLayout {
        outer,
        client: outer,
        titlebar: DecorationRect::new(0, 0, width, height),
        title_safe: outer,
        resize_input: outer,
        visible_border: Vec::new(),
        buttons: Vec::new(),
        extents: Default::default(),
    };
    DecorationRenderInstance {
        plan: DecorationRenderPlan {
            layout,
            primitives: vec![DecorationRenderPrimitive::SolidRect {
                rect: outer,
                color: pixel,
            }],
            theme_generation: 1,
        },
        origin_x: 0,
        origin_y: 0,
        window_id,
        root_surface_id,
        scene_node_id: SceneNodeId::from_raw(window_id.get().max(1))
            .expect("test decoration scene node"),
    }
}

fn test_decoration_instance(origin_x: i32, origin_y: i32) -> DecorationRenderInstance {
    let layout = crate::compositor::decoration::layout::DecorationLayout::for_window(
        20,
        20,
        crate::compositor::decoration::types::DecorationMode::ServerSide,
        false,
        false,
        crate::compositor::decoration::types::DecorationMetrics::mac_tahoe(),
    )
    .expect("test decoration layout");
    let plan = crate::compositor::decoration::render_plan::DecorationRenderPlan {
        layout: layout.clone(),
        primitives: std::iter::once(DecorationRenderPrimitive::SolidRect {
            rect: layout.titlebar,
            color: [51, 51, 51, 255],
        })
        .chain(
            layout
                .buttons
                .iter()
                .map(|button| DecorationRenderPrimitive::SolidRect {
                    rect: button.visual,
                    color: [204, 204, 204, 255],
                }),
        )
        .collect(),
        theme_generation: 1,
    };
    DecorationRenderInstance {
        plan,
        origin_x,
        origin_y,
        window_id: WindowId::from_raw(1).expect("test window id"),
        root_surface_id: 1,
        scene_node_id: SceneNodeId::from_raw(1).expect("test decoration scene node"),
    }
}

mod blending;
mod damage;
mod damage_projection;
mod decoration;
mod desktop_scene;
mod edge_fill;
mod input_mapping;
mod software_composition;
mod surface_geometry;
mod visual_stack;
