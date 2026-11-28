mod commands;
mod identity;

pub(in crate::egl_renderer) use commands::{
    SurfaceQuadCache, rgba_to_pixel, surface_quad_cache_enabled,
};
pub(in crate::egl_renderer) use commands::{
    push_egl_decoration_instance, push_egl_surface_commands, push_output_background_command,
    push_special_workspace_dim_command,
};
pub(in crate::egl_renderer) use identity::{
    EglSceneCacheKey, EglSceneSurfaceSignature, fill_scene_surface_signatures,
};

#[cfg(test)]
pub(in crate::egl_renderer) use identity::egl_scene_surface_signatures;
