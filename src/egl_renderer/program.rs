#![allow(clippy::items_after_test_module)]

use std::io;

use glow::HasContext;

use super::{GlProgram, RendererResult};

pub(super) fn create_texture_program(gl: &glow::Context) -> RendererResult<GlProgram> {
    create_program_from_sources(gl, EGL_VERTEX_SHADER, EGL_FRAGMENT_SHADER)
}

/// Minimal ordinary scene program for quads without corner/shadow masks.
pub(super) fn create_plain_texture_program(gl: &glow::Context) -> RendererResult<GlProgram> {
    create_program_from_sources(
        gl,
        EGL_VERTEX_SHADER,
        r#"#version 300 es
precision highp float;
uniform sampler2D u_texture;
uniform float u_opacity;
in vec2 v_uv;
out vec4 out_color;
void main() {
    out_color = texture(u_texture, v_uv) * clamp(u_opacity, 0.0, 1.0);
}
"#,
    )
}

/// Clipped rectangular quads, one instance per disjoint repair. UVs remain
/// affine in output NDC; no fragment discard or whole-quad overdraw.
pub(super) fn create_instanced_region_program(gl: &glow::Context) -> RendererResult<GlProgram> {
    create_program_from_sources(
        gl,
        r#"#version 300 es
layout(location=0) in vec2 a_position;
layout(location=1) in vec2 a_uv;
uniform vec4 u_rects[16];
uniform vec2 u_uv_dx;
uniform vec2 u_uv_dy;
out vec2 v_uv;
void main() {
    vec4 rect = u_rects[gl_InstanceID];
    vec2 p = clamp(a_position, rect.xy, rect.zw);
    vec2 delta = p - a_position;
    v_uv = a_uv + delta.x * u_uv_dx + delta.y * u_uv_dy;
    gl_Position = vec4(p, 0.0, 1.0);
}
"#,
        r#"#version 300 es
precision highp float;
uniform sampler2D u_texture;
uniform float u_opacity;
in vec2 v_uv;
out vec4 out_color;
void main() {
    out_color = texture(u_texture, v_uv) * clamp(u_opacity, 0.0, 1.0);
}
"#,
    )
}

#[cfg(feature = "vulkan-yuv")]
pub(super) fn create_external_texture_program(
    gl: &glow::Context,
    capture: bool,
) -> RendererResult<GlProgram> {
    let fragment = EGL_FRAGMENT_SHADER
        .replacen(
            "#version 300 es",
            "#version 300 es
#extension GL_OES_EGL_image_external_essl3 : require",
            1,
        )
        .replacen("sampler2D u_texture", "samplerExternalOES u_texture", 1);
    create_program_from_sources(
        gl,
        if capture {
            CAPTURE_VERTEX_SHADER
        } else {
            EGL_VERTEX_SHADER
        },
        &fragment,
    )
}

pub(super) fn create_lamp_program(gl: &glow::Context) -> RendererResult<GlProgram> {
    create_program_from_sources(gl, LAMP_VERTEX_SHADER, LAMP_FRAGMENT_SHADER)
}

pub(super) fn create_capture_program(gl: &glow::Context) -> RendererResult<GlProgram> {
    create_program_from_sources(gl, CAPTURE_VERTEX_SHADER, EGL_FRAGMENT_SHADER)
}

pub(super) fn create_capture_copy_program(gl: &glow::Context) -> RendererResult<GlProgram> {
    create_program_from_sources(gl, EGL_VERTEX_SHADER, CAPTURE_COPY_FRAGMENT_SHADER)
}

pub(super) fn create_program_from_sources(
    gl: &glow::Context,
    vertex_source: &str,
    fragment_source: &str,
) -> RendererResult<GlProgram> {
    let vertex_shader = compile_shader(gl, glow::VERTEX_SHADER, vertex_source)?;
    let fragment_shader = match compile_shader(gl, glow::FRAGMENT_SHADER, fragment_source) {
        Ok(shader) => shader,
        Err(error) => {
            unsafe {
                gl.delete_shader(vertex_shader);
            }
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ShaderObject,
                None,
            );
            return Err(error);
        }
    };
    let program = match unsafe { gl.create_program() } {
        Ok(program) => program,
        Err(error) => {
            unsafe {
                gl.delete_shader(vertex_shader);
                gl.delete_shader(fragment_shader);
            }
            for _ in 0..2 {
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::ShaderObject,
                    None,
                );
            }
            return Err(io::Error::other(error).into());
        }
    };
    crate::gpu_residency::record_gpu_resource_allocation(
        crate::gpu_residency::GpuResourceClass::ShaderProgram,
        None,
    );
    unsafe {
        gl.attach_shader(program, vertex_shader);
        gl.attach_shader(program, fragment_shader);
        gl.link_program(program);
        gl.detach_shader(program, vertex_shader);
        gl.detach_shader(program, fragment_shader);
        gl.delete_shader(vertex_shader);
        gl.delete_shader(fragment_shader);
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::ShaderObject,
            None,
        );
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::ShaderObject,
            None,
        );
        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            gl.delete_program(program);
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ShaderProgram,
                None,
            );
            return Err(io::Error::other(format!("EGL/GLES shader link failed: {log}")).into());
        }
    }
    Ok(program)
}

fn compile_shader(
    gl: &glow::Context,
    shader_type: u32,
    source: &str,
) -> RendererResult<<glow::Context as HasContext>::Shader> {
    let shader = unsafe { gl.create_shader(shader_type).map_err(io::Error::other)? };
    crate::gpu_residency::record_gpu_resource_allocation(
        crate::gpu_residency::GpuResourceClass::ShaderObject,
        None,
    );
    unsafe {
        gl.shader_source(shader, source);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ShaderObject,
                None,
            );
            return Err(io::Error::other(format!("EGL/GLES shader compile failed: {log}")).into());
        }
    }
    Ok(shader)
}

pub(super) const EGL_VERTEX_SHADER: &str = r#"#version 300 es
layout(location = 0) in vec2 a_position;
layout(location = 1) in vec2 a_uv;
out vec2 v_uv;
out vec2 v_ndc;

void main() {
    gl_Position = vec4(a_position, 0.0, 1.0);
    v_uv = a_uv;
    v_ndc = a_position;
}
"#;

const EGL_FRAGMENT_SHADER: &str = r#"#version 300 es
precision highp float;
uniform sampler2D u_texture;
uniform float u_opacity;
// Window corner mask: centre and half-size in NDC, radius in pixels. A radius
// of zero (the default) leaves the quad untouched.
uniform vec4 u_corner_rect;
uniform float u_corner_radius;
// Window drop shadow (solid-colour quad): shadow rectangle and window
// rectangle as centre and half-size in NDC, then radius px, falloff range px,
// falloff power and an enable flag. The flag is zero for every other command.
uniform vec4 u_shadow_box;
uniform vec4 u_shadow_window;
uniform vec4 u_shadow_params;
in vec2 v_uv;
in vec2 v_ndc;
out vec4 out_color;

float rounded_box_sd(vec2 p, vec2 half_size, float r) {
    r = min(r, min(half_size.x, half_size.y));
    vec2 q = abs(p) - (half_size - vec2(r));
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    vec4 color = texture(u_texture, v_uv) * clamp(u_opacity, 0.0, 1.0);
    if (u_corner_radius > 0.0) {
        vec2 pixels_per_ndc = 1.0 / max(abs(dFdx(v_ndc)) + abs(dFdy(v_ndc)), vec2(1e-9));
        vec2 p = (v_ndc - u_corner_rect.xy) * pixels_per_ndc;
        vec2 half_size = u_corner_rect.zw * pixels_per_ndc;
        vec2 q = abs(p) - (half_size - vec2(u_corner_radius));
        float sd = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - u_corner_radius;
        color *= clamp(0.5 - sd, 0.0, 1.0);
    }
    if (u_shadow_params.w > 0.0) {
        vec2 pixels_per_ndc = 1.0 / max(abs(dFdx(v_ndc)) + abs(dFdy(v_ndc)), vec2(1e-9));
        float radius = u_shadow_params.x;
        float range = max(u_shadow_params.y, 1e-3);
        float sd_shadow = rounded_box_sd((v_ndc - u_shadow_box.xy) * pixels_per_ndc, u_shadow_box.zw * pixels_per_ndc, radius);
        float falloff = pow(clamp(1.0 - max(sd_shadow, 0.0) / range, 0.0, 1.0), u_shadow_params.z);
        float sd_window = rounded_box_sd((v_ndc - u_shadow_window.xy) * pixels_per_ndc, u_shadow_window.zw * pixels_per_ndc, radius);
        float outside_window = clamp(sd_window + 0.5, 0.0, 1.0);
        color *= falloff * outside_window;
    }
    out_color = color;
}
"#;

const CAPTURE_COPY_FRAGMENT_SHADER: &str = r#"#version 300 es
precision highp float;
precision highp int;

uniform sampler2D u_output_texture;
uniform vec2 u_capture_output_size;
uniform vec4 u_capture_domain;
uniform vec2 u_capture_target_size;
uniform int u_capture_origin_bottom_left;

out vec4 out_color;

void main() {
    ivec2 destination = ivec2(gl_FragCoord.xy);
    int logical_y = int(u_capture_target_size.y) - 1 - destination.y;
    int source_x = int(u_capture_domain.x) + destination.x;
    int source_y = u_capture_origin_bottom_left != 0
        ? int(u_capture_output_size.y) - 1 - int(u_capture_domain.y) - logical_y
        : int(u_capture_domain.y) + logical_y;
    out_color = texelFetch(u_output_texture, ivec2(source_x, source_y), 0);
}
"#;

const LAMP_VERTEX_SHADER: &str = r#"#version 300 es
layout(location = 0) in vec2 a_position;
layout(location = 1) in vec2 a_uv;
out vec2 v_uv;
out vec2 v_group;

uniform vec2 u_output_size;
uniform vec4 u_canonical_visual_rect;
uniform vec4 u_source_visual_rect;
uniform vec4 u_portal_rect;
uniform float u_progress;
uniform int u_direction;
uniform float u_bump_distance;
uniform float u_contraction_progress;
uniform float u_translation_progress;
uniform float u_near_translation_progress;
uniform float u_fill_progress;
uniform float u_retreat_progress;
uniform int u_framebuffer_origin_bottom_left;
uniform int u_capture_target;
uniform vec4 u_capture_domain;

// All temporal channels (curve, far/near slide, retreat) arrive from the CPU.

float axis_position(vec4 rectangle, float normalized) {
    if (u_direction == 0) {
        return rectangle.y + rectangle.w * (1.0 - normalized);
    }
    if (u_direction == 1) {
        return rectangle.x + rectangle.z * normalized;
    }
    if (u_direction == 2) {
        return rectangle.y + rectangle.w * normalized;
    }
    return rectangle.x + rectangle.z * (1.0 - normalized);
}

float cross_position(vec4 rectangle, float normalized) {
    if (u_direction == 0 || u_direction == 2) {
        return rectangle.x + rectangle.z * normalized;
    }
    return rectangle.y + rectangle.w * normalized;
}

float movement_extent(vec4 rectangle) {
    return max((u_direction == 0 || u_direction == 2) ? rectangle.w : rectangle.z, 1.0);
}

float cubic_funnel_profile(float t) {
    t = clamp(t, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

void main() {
    vec2 source_point = u_source_visual_rect.xy
        + ((a_position - u_canonical_visual_rect.xy) / u_canonical_visual_rect.zw)
        * u_source_visual_rect.zw;
    float progress = clamp(u_progress, 0.0, 1.0);
    vec2 group_uv = clamp(
        (source_point - u_source_visual_rect.xy) / u_source_visual_rect.zw,
        0.0,
        1.0
    );
    v_group = group_uv;
    vec2 target = u_portal_rect.xy + group_uv * u_portal_rect.zw;
    vec2 warped = source_point;
    if (progress >= 1.0) {
        warped = target;
    } else if (progress > 0.0) {
        float movement_normalized = (u_direction == 0)
            ? 1.0 - group_uv.y
            : ((u_direction == 1) ? group_uv.x
                : ((u_direction == 2) ? group_uv.y : 1.0 - group_uv.x));
        float cross_normalized = (u_direction == 0 || u_direction == 2)
            ? group_uv.x
            : group_uv.y;
        float retreat_distance = clamp(
            u_bump_distance,
            0.0,
            movement_extent(u_source_visual_rect)
        ) * clamp(u_retreat_progress, 0.0, 1.0);
        float retreat_sign = (u_direction == 0 || u_direction == 3) ? 1.0 : -1.0;
        float far_source = axis_position(u_source_visual_rect, 0.0)
            + retreat_sign * retreat_distance;
        float near_source = axis_position(u_source_visual_rect, 1.0)
            + retreat_sign * retreat_distance;
        float far_target = axis_position(u_portal_rect, 0.0);
        float near_target = axis_position(u_portal_rect, 1.0);
        float far_edge = mix(
            far_source, far_target, clamp(u_translation_progress, 0.0, 1.0)
        );
        float near_edge = mix(
            near_source, near_target, clamp(u_near_translation_progress, 0.0, 1.0)
        );
        // Rows past the fill line sit at their final portal position; the
        // rest spread between the far edge and the fill line (CPU mirror).
        float fill = clamp(u_fill_progress, 0.0, 1.0);
        float axis;
        if (fill >= 1.0) {
            axis = mix(far_edge, near_edge, movement_normalized);
        } else if (movement_normalized >= fill) {
            axis = axis_position(u_portal_rect, movement_normalized);
        } else {
            float fill_edge = axis_position(u_portal_rect, fill);
            axis = mix(far_edge, fill_edge, movement_normalized / fill);
        }
        float axis_sign = (u_direction == 0 || u_direction == 3) ? -1.0 : 1.0;
        float span = axis_sign * (far_target - far_source);
        float funnel = span > 1.0
            ? cubic_funnel_profile(axis_sign * (axis - far_source) / span)
            : 1.0;
        float cross_completion = clamp(
            clamp(u_contraction_progress, 0.0, 1.0) * funnel,
            0.0,
            1.0
        );
        float source_cross = cross_position(u_source_visual_rect, cross_normalized);
        float target_cross = cross_position(u_portal_rect, cross_normalized);
        float cross = mix(source_cross, target_cross, cross_completion);
        warped = (u_direction == 0 || u_direction == 2)
            ? vec2(cross, axis)
            : vec2(axis, cross);
    }
    vec2 clip;
    if (u_capture_target != 0) {
        vec2 local = (warped - u_capture_domain.xy) / u_capture_domain.zw;
        clip = vec2(local.x * 2.0 - 1.0, 1.0 - local.y * 2.0);
    } else {
        clip = vec2(warped.x / u_output_size.x * 2.0 - 1.0,
            u_framebuffer_origin_bottom_left != 0
                ? 1.0 - warped.y / u_output_size.y * 2.0
                : warped.y / u_output_size.y * 2.0 - 1.0);
    }
    gl_Position = vec4(clip, 0.0, 1.0);
    v_uv = a_uv;
}
"#;

const LAMP_FRAGMENT_SHADER: &str = r#"#version 300 es
precision mediump float;
uniform sampler2D u_texture;
uniform float u_opacity;
// As on macOS the Genie warps the window itself: no shadow and no extra
// rounding, only the window's own rounded frame (as drawn on the desktop),
// shrinking with it. Frame rect in
// group coordinates (x0, y0, x1, y1), radius in source pixels and the source
// size in pixels, so the radius scales with the window as it shrinks.
uniform vec4 u_window_frame;
uniform float u_window_radius;
uniform vec2 u_source_size;
in vec2 v_uv;
in vec2 v_group;
out vec4 out_color;

float rounded_rect_coverage(vec2 point, vec2 rect_min, vec2 rect_max, float radius) {
    vec2 half_size = (rect_max - rect_min) * 0.5;
    radius = min(radius, min(half_size.x, half_size.y));
    vec2 q = abs(point - (rect_min + half_size)) - (half_size - radius);
    float distance = length(max(q, 0.0)) - radius;
    return clamp(0.5 - distance, 0.0, 1.0);
}

void main() {
    float coverage = 1.0;
    if (u_window_radius > 0.0) {
        vec2 dx = dFdx(v_group);
        vec2 dy = dFdy(v_group);
        vec2 group_per_pixel = vec2(length(vec2(dx.x, dy.x)), length(vec2(dx.y, dy.y)));
        vec2 size = 1.0 / max(group_per_pixel, vec2(1.0e-6));
        vec2 scale = size / max(u_source_size, vec2(1.0));
        coverage *= rounded_rect_coverage(
            v_group * size,
            u_window_frame.xy * size,
            u_window_frame.zw * size,
            u_window_radius * min(scale.x, scale.y)
        );
    }
    out_color = texture(u_texture, v_uv) * (u_opacity * coverage);
}
"#;

#[cfg(test)]
mod tests {
    use super::LAMP_VERTEX_SHADER;
    use oblivion_one::presentation_animation::PresentationRect;
    use oblivion_one::window_lifecycle_animation::{LifecycleVisualGroup, lamp_warp_visual_point};

    fn rect(x: f64, y: f64, width: f64, height: f64) -> PresentationRect {
        PresentationRect::new(x, y, width, height).expect("valid test rectangle")
    }

    fn map_canonical_visual_point(
        canonical_visual: PresentationRect,
        source_visual: PresentationRect,
        point: [f64; 2],
    ) -> [f64; 2] {
        [
            source_visual.x()
                + (point[0] - canonical_visual.x()) / canonical_visual.width()
                    * source_visual.width(),
            source_visual.y()
                + (point[1] - canonical_visual.y()) / canonical_visual.height()
                    * source_visual.height(),
        ]
    }

    #[test]
    fn lamp_shader_and_cpu_reference_use_complete_visual_group_domain() {
        let canonical_client = rect(400.0, 100.0, 800.0, 600.0);
        let canonical_visual = rect(384.0, 60.0, 832.0, 640.0);
        let source_client = rect(200.0, 160.0, 960.0, 720.0);
        let anchor = rect(1500.0, 500.0, 64.0, 64.0);
        let group = LifecycleVisualGroup::from_bounds(
            canonical_client,
            canonical_visual,
            source_client,
            anchor,
            1920,
            1080,
        )
        .expect("valid visual group with SSD outside the client");
        let points = [
            [500.0, 60.0],   // SSD top edge
            [384.0, 300.0],  // SSD left edge
            [400.0, 100.0],  // client top-left
            [800.0, 400.0],  // client center
            [1200.0, 700.0], // client bottom-right
        ];

        assert!(group.presented_source_visual_rect.y() < group.presented_source_client_rect.y());
        assert!(group.presented_source_visual_rect.x() < group.presented_source_client_rect.x());
        for canonical_point in points {
            let source_point = map_canonical_visual_point(
                group.canonical_visual_rect,
                group.presented_source_visual_rect,
                canonical_point,
            );
            assert_eq!(
                lamp_warp_visual_point(group, source_point, 0.0),
                source_point
            );

            let near_start = lamp_warp_visual_point(group, source_point, 1.0e-9);
            assert!((near_start[0] - source_point[0]).abs() < 0.01);
            assert!((near_start[1] - source_point[1]).abs() < 0.01);

            let normalized = [
                (source_point[0] - group.presented_source_visual_rect.x())
                    / group.presented_source_visual_rect.width(),
                (source_point[1] - group.presented_source_visual_rect.y())
                    / group.presented_source_visual_rect.height(),
            ];
            let endpoint = lamp_warp_visual_point(group, source_point, 1.0);
            let expected_endpoint = [
                group.portal_rect.x() + normalized[0] * group.portal_rect.width(),
                group.portal_rect.y() + normalized[1] * group.portal_rect.height(),
            ];
            assert_eq!(endpoint, expected_endpoint);
        }

        assert!(LAMP_VERTEX_SHADER.contains(
            "u_source_visual_rect.xy\n        + ((a_position - u_canonical_visual_rect.xy)"
        ));
        assert!(LAMP_VERTEX_SHADER.contains("uniform vec4 u_canonical_visual_rect;"));
        assert!(LAMP_VERTEX_SHADER.contains("uniform vec4 u_portal_rect;"));
        assert!(LAMP_VERTEX_SHADER.contains("movement_extent(u_source_visual_rect)"));
        assert!(LAMP_VERTEX_SHADER.contains("axis_position(u_source_visual_rect"));
        assert!(LAMP_VERTEX_SHADER.contains("cross_position(u_source_visual_rect"));
        assert!(LAMP_VERTEX_SHADER.contains("axis_position(u_portal_rect"));
        assert!(LAMP_VERTEX_SHADER.contains("cross_position(u_portal_rect"));
        // Mirror of the CPU funnel: smoothstep S-curve evaluated at the row's
        // current axis position between the source far edge and the slot edge.
        assert!(LAMP_VERTEX_SHADER.contains("float cubic_funnel_profile(float t)"));
        assert!(LAMP_VERTEX_SHADER.contains("t * t * (3.0 - 2.0 * t)"));
        assert!(LAMP_VERTEX_SHADER.contains("mix(far_edge, near_edge, movement_normalized)"));
        assert!(LAMP_VERTEX_SHADER.contains("axis_position(u_portal_rect, movement_normalized)"));
        assert!(
            LAMP_VERTEX_SHADER.contains("mix(far_edge, fill_edge, movement_normalized / fill)")
        );
        assert!(LAMP_VERTEX_SHADER.contains("axis_sign * (axis - far_source) / span"));
        for uniform in [
            "uniform float u_progress;",
            "uniform float u_contraction_progress;",
            "uniform float u_translation_progress;",
            "uniform float u_near_translation_progress;",
            "uniform float u_fill_progress;",
            "uniform float u_retreat_progress;",
        ] {
            assert!(
                LAMP_VERTEX_SHADER.contains(uniform),
                "missing Lamp uniform {uniform}"
            );
        }
        for obsolete in [
            "u_bump_progress",
            "u_stretch_progress",
            "u_squash_progress",
            "u_sink_rect",
            "u_shape_factor",
            "LAMP_RAIL_",
            "LAMP_STRETCH_POWER",
            "smoothstep",
            "in_out_cubic",
            "u_source_rect",
            "u_full_window_rect",
            "u_anchor_rect",
        ] {
            assert!(
                !LAMP_VERTEX_SHADER.contains(obsolete),
                "obsolete Lamp shader token remains: {obsolete}"
            );
        }
    }
}

pub(super) const CAPTURE_VERTEX_SHADER: &str = r#"#version 300 es
layout(location = 0) in vec2 a_position;
layout(location = 1) in vec2 a_uv;
uniform vec2 u_capture_output_size;
uniform vec4 u_capture_domain;
uniform int u_capture_origin_bottom_left;
out vec2 v_uv;
out vec2 v_ndc;

void main() {
    v_ndc = a_position;
    vec2 output_pixel = vec2(
        (a_position.x + 1.0) * 0.5 * u_capture_output_size.x,
        u_capture_origin_bottom_left != 0
            ? (1.0 - a_position.y) * 0.5 * u_capture_output_size.y
            : (a_position.y + 1.0) * 0.5 * u_capture_output_size.y);
    vec2 local = (output_pixel - u_capture_domain.xy) / u_capture_domain.zw;
    gl_Position = vec4(local.x * 2.0 - 1.0, 1.0 - local.y * 2.0, 0.0, 1.0);
    v_uv = a_uv;
}
"#;
