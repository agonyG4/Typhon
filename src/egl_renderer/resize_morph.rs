//! Dissolves a window's old content into its new one while it changes size.
//!
//! The first frame of a morph still has the previous frame's draw commands and
//! textures, so the old window is drawn from them into a texture of its own.
//! Every morph frame then draws the live window off screen, mixes the two and
//! blurs the mix. The scene shows the result as one quad on top of the
//! window's own commands, which stay in the scene with zero opacity so their
//! textures and backdrop effects are kept current.

use std::{collections::HashMap, io};

use glow::HasContext;
use oblivion_one::compositor::ResizeMorphSample;
use oblivion_one::presentation_animation::PresentationRect;

use super::geometry::{
    EglDrawCommand, EglDrawLayer, EglRect, EglTexturedVertex, EglUvRect, SurfaceSampling,
    push_draw_command_with_uv,
};
use super::program::create_program_from_sources;
use super::resources::RendererResourceState;
use super::scene_state::SceneRenderState;
use super::{GlProgram, OutputFramebufferOrigin, RendererResult};
use crate::gpu_residency::{
    GpuResourceClass, record_gpu_resource_allocation, record_gpu_resource_retirement,
};

const BLUR_LEVELS: usize = 4;
// The blur has its own clock, in seconds at normal speed. Tied to the distance
// covered, it snapped in with the spring's fast start and lingered on its tail.
/// The contents swap only while the blur is at its strongest. Any earlier or
/// later, both layouts would show through each other.
const DISSOLVE_START: f32 = 0.07;
const DISSOLVE_END: f32 = 0.19;
const BLUR_PEAK_START: f32 = 0.08;
const BLUR_PEAK_END: f32 = 0.18;
/// The new content comes into focus as the window arrives, at about 0.26. From
/// here on the window is drawn directly.
const BLUR_END: f32 = 0.36;
/// A side changing by this many logical pixels gets the whole blur.
const FULL_BLUR_CHANGE: f64 = 160.0;
/// The strongest blur leaves colours but few shapes, so its depth follows the
/// window: this many pixels of the shorter side per level 0.
const BLUR_BASE_SIDE: f32 = 32.0;

const SURFACE_VERTEX_SHADER: &str = r#"#version 300 es
layout(location = 0) in vec2 a_position;
layout(location = 1) in vec2 a_uv;
uniform vec4 u_region;
out vec2 v_uv;
void main() {
    v_uv = a_uv;
    gl_Position = vec4(a_position * u_region.xy + u_region.zw, 0.0, 1.0);
}
"#;

const SURFACE_FRAGMENT_SHADER: &str = r#"#version 300 es
precision highp float;
uniform sampler2D u_texture;
uniform float u_opacity;
in vec2 v_uv;
out vec4 out_color;
void main() {
    out_color = texture(u_texture, v_uv) * clamp(u_opacity, 0.0, 1.0);
}
"#;

const PASS_VERTEX_SHADER: &str = r#"#version 300 es
out vec2 v_unit;
void main() {
    vec2 corner = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    v_unit = corner;
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}
"#;

// Both contents are stretched to the window's passing size, so that what sits
// at the same place in the two of them melts together. The blur hides that
// they are out of proportion. The frame around the content (titlebar, client
// shadow) keeps its thickness.
const DISSOLVE_FRAGMENT_SHADER: &str = r#"#version 300 es
precision highp float;
uniform sampler2D u_new;
uniform sampler2D u_old;
uniform vec2 u_box_size;
uniform vec4 u_box_margins;
uniform vec2 u_new_size;
uniform vec2 u_new_storage;
uniform vec4 u_new_margins;
uniform vec2 u_old_size;
uniform vec4 u_old_margins;
uniform float u_mix;
in vec2 v_unit;
out vec4 out_color;

// Holds the rounded corners a client draws itself.
const float CORNER = 32.0;
// Far enough in from two edges to be inside such a corner.
const float INSET = 10.0;

vec4 content(sampler2D source, vec2 size, vec2 storage, vec4 margins) {
    vec2 box_low = u_box_margins.xz;
    vec2 box_high = u_box_margins.yw;
    vec2 low = margins.xz;
    vec2 high = margins.yw;
    vec2 box = max(u_box_size - box_low - box_high, vec2(1.0));
    vec2 inner = max(size - low - high, vec2(1.0));
    vec2 p = v_unit * u_box_size;
    vec2 local = p - box_low;

    vec2 q = low + clamp(local / box * inner, vec2(0.5), inner - 0.5);

    // Frame: measured from the nearest edge instead.
    bvec2 before = lessThan(local, vec2(0.0));
    bvec2 after = greaterThan(local, box);
    if (before.x) q.x = p.x / box_low.x * low.x;
    if (before.y) q.y = p.y / box_low.y * low.y;
    if (after.x) q.x = size.x - (u_box_size.x - p.x) / box_high.x * high.x;
    if (after.y) q.y = size.y - (u_box_size.y - p.y) / box_high.y * high.y;
    vec4 color = texture(source, clamp(q, vec2(0.5), size - 0.5) / storage);
    if (any(before) || any(after)) {
        return color;
    }

    // A stretched rounded corner is out of shape: fill it with the colour from
    // just inside the curve, then cut the real one.
    vec2 pulled = clamp(q, low + min(vec2(INSET), inner * 0.5),
                        low + max(inner - INSET, inner * 0.5));
    if (pulled.x != q.x || pulled.y != q.y) {
        vec4 filled = texture(source, pulled / storage);
        if (color.a < filled.a) color = filled;
    }
    // The window's own corners.
    vec2 edge = min(local, box - local);
    if (edge.x < CORNER && edge.y < CORNER) {
        vec2 side = step(box * 0.5, local);
        vec2 pinned = mix(low + edge, size - high - edge, side);
        vec2 beside = mix(low + CORNER, size - high - CORNER, side);
        float full = texture(source, clamp(beside, vec2(0.5), size - 0.5) / storage).a;
        float corner = texture(source, clamp(pinned, vec2(0.5), size - 0.5) / storage).a;
        color *= min(corner / max(full, 0.01), 1.0);
    }
    return color;
}

void main() {
    vec4 old_color = content(u_old, u_old_size, u_old_size, u_old_margins);
    vec4 new_color = content(u_new, u_new_size, u_new_storage, u_new_margins);
    out_color = mix(old_color, new_color, u_mix);
}
"#;

const DOWN_FRAGMENT_SHADER: &str = r#"#version 300 es
precision highp float;
uniform sampler2D u_texture;
uniform vec2 u_used;
uniform vec2 u_storage;
in vec2 v_unit;
out vec4 out_color;
vec4 tap(vec2 p) {
    return texture(u_texture, clamp(p, vec2(0.5), u_used - 0.5) / u_storage);
}
void main() {
    vec2 p = v_unit * u_used;
    vec4 sum = tap(p) * 4.0;
    sum += tap(p + vec2(-1.0, -1.0));
    sum += tap(p + vec2( 1.0, -1.0));
    sum += tap(p + vec2(-1.0,  1.0));
    sum += tap(p + vec2( 1.0,  1.0));
    out_color = sum / 8.0;
}
"#;

const UP_FRAGMENT_SHADER: &str = r#"#version 300 es
precision highp float;
uniform sampler2D u_texture;
uniform sampler2D u_sharper;
uniform vec2 u_used;
uniform vec2 u_storage;
uniform float u_blurred;
// Set for the pass that ends on screen.
uniform bool u_last;
uniform vec2 u_box_size;
uniform vec4 u_box_margins;
in vec2 v_unit;
out vec4 out_color;
vec4 tap(vec2 p) {
    return texture(u_texture, clamp(p, vec2(0.5), u_used - 0.5) / u_storage);
}
void main() {
    vec2 p = v_unit * u_used;
    vec4 sum = tap(p + vec2(-1.0, 0.0)) + tap(p + vec2(1.0, 0.0));
    sum += tap(p + vec2(0.0, -1.0)) + tap(p + vec2(0.0, 1.0));
    sum += (tap(p + vec2(-0.5, -0.5)) + tap(p + vec2(0.5, -0.5))) * 2.0;
    sum += (tap(p + vec2(-0.5, 0.5)) + tap(p + vec2(0.5, 0.5))) * 2.0;
    sum /= 12.0;
    if (u_last || u_blurred < 1.0) {
        vec4 sharp = texelFetch(u_sharper, ivec2(gl_FragCoord.xy), 0);
        if (u_last) {
            // Only colours blur: the window keeps its outline, and its shadow
            // takes no colour from it.
            vec2 at = v_unit * u_box_size;
            bool frame = any(lessThan(at, u_box_margins.xz)) ||
                any(greaterThan(at, u_box_size - u_box_margins.yw));
            sum = frame && sharp.a < 0.9 ? sharp : sum * (sharp.a / max(sum.a, 0.01));
            sum.rgb = min(sum.rgb, vec3(sum.a));
        }
        sum = mix(sharp, sum, u_blurred);
    }
    out_color = sum;
}
"#;

/// How many halvings deep the blur goes; fractions blend two depths.
fn blur_depth(elapsed: f32, strength: f32, size: (u32, u32)) -> f32 {
    let deepest = (size.0.min(size.1) as f32 / BLUR_BASE_SIDE)
        .log2()
        .clamp(1.0, BLUR_LEVELS as f32);
    blur_amount(elapsed) * strength * deepest
}

fn smoothstep(from: f32, to: f32, value: f32) -> f32 {
    let t = ((value - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A small change moves little, so it needs less blur to hide the swap.
fn blur_strength(sample: &ResizeMorphSample) -> f32 {
    let (width, height) = sample.target_size;
    let change = (width - sample.source_rect.width())
        .abs()
        .max((height - sample.source_rect.height()).abs());
    (change / FULL_BLUR_CHANGE).clamp(0.0, 1.0).sqrt() as f32
}

/// How much of the new content shows.
fn dissolve_amount(elapsed: f32) -> f32 {
    smoothstep(DISSOLVE_START, DISSOLVE_END, elapsed)
}

/// 0 at both ends, 1 while the contents swap.
fn blur_amount(elapsed: f32) -> f32 {
    let rise = smoothstep(0.0, BLUR_PEAK_START, elapsed);
    let fall = 1.0 - smoothstep(BLUR_PEAK_END, BLUR_END, elapsed);
    rise.min(fall)
}

/// An RGBA8 texture and the framebuffer that draws into it.
struct Target {
    texture: glow::Texture,
    framebuffer: glow::Framebuffer,
    size: (u32, u32),
}

impl Target {
    fn new(gl: &glow::Context, size: (u32, u32)) -> RendererResult<Self> {
        unsafe {
            let texture = gl.create_texture().map_err(io::Error::other)?;
            let framebuffer = match gl.create_framebuffer() {
                Ok(framebuffer) => framebuffer,
                Err(error) => {
                    gl.delete_texture(texture);
                    return Err(io::Error::other(error).into());
                }
            };
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (parameter, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, parameter, value as i32);
            }
            gl.tex_storage_2d(
                glow::TEXTURE_2D,
                1,
                glow::RGBA8,
                size.0 as i32,
                size.1 as i32,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status != glow::FRAMEBUFFER_COMPLETE {
                gl.delete_framebuffer(framebuffer);
                gl.delete_texture(texture);
                return Err(io::Error::other(format!(
                    "resize morph framebuffer incomplete: 0x{status:x}"
                ))
                .into());
            }
            let target = Self {
                texture,
                framebuffer,
                size,
            };
            record_gpu_resource_allocation(
                GpuResourceClass::EffectTextureBacking,
                Some(target.bytes()),
            );
            record_gpu_resource_allocation(GpuResourceClass::FramebufferObject, None);
            Ok(target)
        }
    }

    fn bytes(&self) -> u64 {
        u64::from(self.size.0) * u64::from(self.size.1) * 4
    }

    fn destroy(self, gl: &glow::Context) {
        unsafe {
            gl.delete_framebuffer(self.framebuffer);
            gl.delete_texture(self.texture);
        }
        record_gpu_resource_retirement(GpuResourceClass::EffectTextureBacking, Some(self.bytes()));
        record_gpu_resource_retirement(GpuResourceClass::FramebufferObject, None);
    }
}

/// Everything a morph draws into, sized for its largest frame.
struct WorkTargets {
    /// The live window, then the finished mix.
    output: Target,
    sharp: Target,
    /// Halved copies of the mix, then the blurred way back up. The second set
    /// has no deepest level.
    down: Vec<Target>,
    up: Vec<Target>,
}

impl WorkTargets {
    fn new(gl: &glow::Context, size: (u32, u32)) -> RendererResult<Self> {
        let output = Target::new(gl, size)?;
        let sharp = match Target::new(gl, size) {
            Ok(target) => target,
            Err(error) => {
                output.destroy(gl);
                return Err(error);
            }
        };
        let mut targets = Self {
            output,
            sharp,
            down: Vec::with_capacity(BLUR_LEVELS),
            up: Vec::with_capacity(BLUR_LEVELS - 1),
        };
        let down = (1..=BLUR_LEVELS).map(|level| (level, true));
        let up = (1..BLUR_LEVELS).map(|level| (level, false));
        for (level, is_down) in down.chain(up) {
            match Target::new(gl, level_size(size, level)) {
                Ok(target) if is_down => targets.down.push(target),
                Ok(target) => targets.up.push(target),
                Err(error) => {
                    targets.destroy(gl);
                    return Err(error);
                }
            }
        }
        Ok(targets)
    }

    fn destroy(self, gl: &glow::Context) {
        self.output.destroy(gl);
        self.sharp.destroy(gl);
        for level in self.down.into_iter().chain(self.up) {
            level.destroy(gl);
        }
    }
}

fn level_size(size: (u32, u32), level: usize) -> (u32, u32) {
    let divisor = 1_u32 << level;
    (size.0.div_ceil(divisor), size.1.div_ceil(divisor))
}

/// Whole output pixels covered by a window's draw commands.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Region {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl Region {
    fn covering<'a>(commands: impl Iterator<Item = &'a EglDrawCommand>) -> Option<Self> {
        let mut edges: Option<[f32; 4]> = None;
        for command in commands {
            let bounds = command.bounds;
            let rect = [
                bounds.x(),
                bounds.y(),
                bounds.x() + bounds.width(),
                bounds.y() + bounds.height(),
            ];
            edges = Some(edges.map_or(rect, |edges| {
                [
                    edges[0].min(rect[0]),
                    edges[1].min(rect[1]),
                    edges[2].max(rect[2]),
                    edges[3].max(rect[3]),
                ]
            }));
        }
        let [left, top, right, bottom] = edges?;
        let (x, y) = (left.floor() as i32, top.floor() as i32);
        let (right, bottom) = (right.ceil() as i32, bottom.ceil() as i32);
        (right > x && bottom > y).then(|| Self {
            x,
            y,
            width: (right - x) as u32,
            height: (bottom - y) as u32,
        })
    }

    fn size(self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Scale and offset from output NDC to the NDC of a texture holding just
    /// this region.
    fn ndc_transform(self, output: (u32, u32), origin: OutputFramebufferOrigin) -> [f32; 4] {
        let (w, h) = (self.width as f32, self.height as f32);
        let (output_w, output_h) = (output.0 as f32, output.1 as f32);
        let x_offset = (output_w - 2.0 * self.x as f32) / w - 1.0;
        let y_offset = match origin {
            OutputFramebufferOrigin::BottomLeft => {
                (2.0 * self.y as f32 + 2.0 * h - output_h) / h - 1.0
            }
            OutputFramebufferOrigin::TopLeftScanout => (output_h - 2.0 * self.y as f32) / h - 1.0,
        };
        [output_w / w, output_h / h, x_offset, y_offset]
    }

    /// Pixels around `content` as low x, high x, low y, high y in texture rows.
    fn margins(
        self,
        content: PresentationRect,
        scale: f64,
        origin: OutputFramebufferOrigin,
    ) -> [f32; 4] {
        let left = (content.x() * scale) as f32 - self.x as f32;
        let top = (content.y() * scale) as f32 - self.y as f32;
        let right = self.width as f32 - left - (content.width() * scale) as f32;
        let bottom = self.height as f32 - top - (content.height() * scale) as f32;
        let fit = |low: f32, high: f32, size: u32| {
            let (low, high) = (low.round().max(0.0), high.round().max(0.0));
            if low + high < size as f32 {
                (low, high)
            } else {
                (0.0, 0.0)
            }
        };
        let (left, right) = fit(left, right, self.width);
        let (top, bottom) = fit(top, bottom, self.height);
        match origin {
            OutputFramebufferOrigin::BottomLeft => [left, right, bottom, top],
            OutputFramebufferOrigin::TopLeftScanout => [left, right, top, bottom],
        }
    }
}

struct Morph {
    id: u64,
    origin: OutputFramebufferOrigin,
    old: Target,
    old_margins: [f32; 4],
    work: Option<WorkTargets>,
}

impl Morph {
    fn destroy(self, gl: &glow::Context) {
        self.old.destroy(gl);
        if let Some(work) = self.work {
            work.destroy(gl);
        }
    }

    /// Makes sure this frame fits, allocating for the whole morph up front.
    fn reserve(
        &mut self,
        gl: &glow::Context,
        needed: (u32, u32),
        expected: (u32, u32),
        limit: u32,
    ) -> bool {
        let current = self.work.as_ref().map(|work| work.output.size);
        if current.is_some_and(|size| size.0 >= needed.0 && size.1 >= needed.1) {
            return true;
        }
        let largest = current.unwrap_or(expected);
        let size = (needed.0.max(largest.0), needed.1.max(largest.1));
        if let Some(work) = self.work.take() {
            work.destroy(gl);
        }
        if size.0 > limit || size.1 > limit {
            return false;
        }
        self.work = WorkTargets::new(gl, size).ok();
        self.work.is_some()
    }
}

/// One window to draw and mix before the scene is.
struct PendingMorph {
    root_surface_id: u32,
    region: Region,
    margins: [f32; 4],
    /// Size the live window is drawn at: its own, whatever it has on screen.
    natural: (u32, u32),
    elapsed: f32,
    strength: f32,
    commands: Vec<EglDrawCommand>,
}

impl PendingMorph {
    fn natural_margins(&self) -> [f32; 4] {
        let x = self.natural.0 as f32 / self.region.width as f32;
        let y = self.natural.1 as f32 / self.region.height as f32;
        let [left, right, low, high] = self.margins;
        [left * x, right * x, low * y, high * y]
    }
}

struct Programs {
    surface: GlProgram,
    dissolve: GlProgram,
    down: GlProgram,
    up: GlProgram,
    vertex_array: glow::VertexArray,
    empty_vertex_array: glow::VertexArray,
    vertex_buffer: glow::Buffer,
    texture_limit: u32,
}

impl Programs {
    fn new(gl: &glow::Context) -> RendererResult<Self> {
        let mut programs = Vec::with_capacity(4);
        for (vertex, fragment) in [
            (SURFACE_VERTEX_SHADER, SURFACE_FRAGMENT_SHADER),
            (PASS_VERTEX_SHADER, DISSOLVE_FRAGMENT_SHADER),
            (PASS_VERTEX_SHADER, DOWN_FRAGMENT_SHADER),
            (PASS_VERTEX_SHADER, UP_FRAGMENT_SHADER),
        ] {
            match create_program_from_sources(gl, vertex, fragment) {
                Ok(program) => programs.push(program),
                Err(error) => {
                    destroy_programs(gl, &programs);
                    return Err(error);
                }
            }
        }
        let geometry = unsafe {
            (|| {
                let vertex_array = gl.create_vertex_array()?;
                let empty_vertex_array = gl.create_vertex_array()?;
                let vertex_buffer = gl.create_buffer()?;
                Ok::<_, String>((vertex_array, empty_vertex_array, vertex_buffer))
            })()
        };
        let (vertex_array, empty_vertex_array, vertex_buffer) = match geometry {
            Ok(geometry) => geometry,
            Err(error) => {
                destroy_programs(gl, &programs);
                return Err(io::Error::other(error).into());
            }
        };
        let stride = std::mem::size_of::<EglTexturedVertex>() as i32;
        unsafe {
            gl.bind_vertex_array(Some(vertex_array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertex_buffer));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, stride, 8);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
        }
        record_gpu_resource_allocation(GpuResourceClass::VertexArrayObject, None);
        record_gpu_resource_allocation(GpuResourceClass::VertexArrayObject, None);
        record_gpu_resource_allocation(GpuResourceClass::GlBufferObject, None);
        let texture_limit = unsafe { gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) }.max(0) as u32;
        Ok(Self {
            surface: programs[0],
            dissolve: programs[1],
            down: programs[2],
            up: programs[3],
            vertex_array,
            empty_vertex_array,
            vertex_buffer,
            texture_limit,
        })
    }

    fn destroy(self, gl: &glow::Context) {
        destroy_programs(gl, &[self.surface, self.dissolve, self.down, self.up]);
        unsafe {
            gl.delete_vertex_array(self.vertex_array);
            gl.delete_vertex_array(self.empty_vertex_array);
            gl.delete_buffer(self.vertex_buffer);
        }
        record_gpu_resource_retirement(GpuResourceClass::VertexArrayObject, None);
        record_gpu_resource_retirement(GpuResourceClass::VertexArrayObject, None);
        record_gpu_resource_retirement(GpuResourceClass::GlBufferObject, None);
    }

    /// Draws window commands into a texture that holds just their region, at
    /// `size` pixels.
    #[allow(clippy::too_many_arguments)]
    fn draw_window(
        &self,
        gl: &glow::Context,
        target: &Target,
        region: Region,
        size: (u32, u32),
        output: (u32, u32),
        origin: OutputFramebufferOrigin,
        vertices: &[EglTexturedVertex],
        draws: &[(glow::Texture, &EglDrawCommand)],
        samplers: Option<[glow::Sampler; 2]>,
    ) {
        let mut window_vertices = Vec::new();
        let mut ranges = Vec::with_capacity(draws.len());
        for (texture, command) in draws {
            let start = command.vertex_start as usize;
            let Some(source) = vertices.get(start..start + command.vertex_count as usize) else {
                continue;
            };
            ranges.push((
                *texture,
                *command,
                window_vertices.len() as i32,
                source.len() as i32,
            ));
            window_vertices.extend_from_slice(source);
        }
        let [scale_x, scale_y, offset_x, offset_y] = region.ndc_transform(output, origin);
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target.framebuffer));
            gl.viewport(0, 0, size.0 as i32, size.1 as i32);
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.enable(glow::BLEND);
            gl.blend_func_separate(
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );
            gl.use_program(Some(self.surface));
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(uniform(gl, self.surface, "u_texture").as_ref(), 0);
            gl.uniform_4_f32(
                uniform(gl, self.surface, "u_region").as_ref(),
                scale_x,
                scale_y,
                offset_x,
                offset_y,
            );
            let opacity = uniform(gl, self.surface, "u_opacity");
            gl.bind_vertex_array(Some(self.vertex_array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vertex_buffer));
            gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck::cast_slice(&window_vertices),
                glow::STREAM_DRAW,
            );
            for (texture, command, first, count) in ranges {
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.bind_sampler(
                    0,
                    samplers.map(|pair| {
                        pair[usize::from(command.sampling == SurfaceSampling::ScaledLinear)]
                    }),
                );
                gl.uniform_1_f32(opacity.as_ref(), command.surface_alpha);
                gl.draw_arrays(glow::TRIANGLES, first, count);
            }
            gl.bind_sampler(0, None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_vertex_array(None);
        }
    }

    /// Mixes old and new content, then blurs the mix into the output texture.
    fn mix(&self, gl: &glow::Context, morph: &Morph, work: &WorkTargets, frame: &PendingMorph) {
        let used = frame.region.size();
        unsafe {
            gl.disable(glow::BLEND);
            gl.bind_vertex_array(Some(self.empty_vertex_array));

            let program = self.dissolve;
            gl.use_program(Some(program));
            bind_texture_unit(gl, program, "u_new", 0, work.output.texture);
            bind_texture_unit(gl, program, "u_old", 1, morph.old.texture);
            set_size(gl, program, "u_box_size", used);
            set_vec4(gl, program, "u_box_margins", frame.margins);
            set_size(gl, program, "u_new_size", frame.natural);
            set_size(gl, program, "u_new_storage", work.output.size);
            set_size(gl, program, "u_old_size", morph.old.size);
            set_vec4(gl, program, "u_new_margins", frame.natural_margins());
            set_vec4(gl, program, "u_old_margins", morph.old_margins);
            gl.uniform_1_f32(
                uniform(gl, program, "u_mix").as_ref(),
                dissolve_amount(frame.elapsed),
            );
            draw_pass(gl, &work.sharp, used);

            let depth = blur_depth(frame.elapsed, frame.strength, used);
            let levels = (depth.ceil() as usize).clamp(1, BLUR_LEVELS);
            let program = self.down;
            gl.use_program(Some(program));
            for level in 1..=levels {
                let source = if level == 1 {
                    &work.sharp
                } else {
                    &work.down[level - 2]
                };
                bind_texture_unit(gl, program, "u_texture", 0, source.texture);
                set_size(gl, program, "u_used", level_size(used, level - 1));
                set_size(gl, program, "u_storage", source.size);
                draw_pass(gl, &work.down[level - 1], level_size(used, level));
            }

            // Each step up keeps part of the sharper copy it passes, so the
            // blur widens and narrows instead of fading over a sharp window.
            let program = self.up;
            gl.use_program(Some(program));
            for level in (1..=levels).rev() {
                let source = if level == levels {
                    &work.down[level - 1]
                } else {
                    &work.up[level - 1]
                };
                let (sharper, target) = if level == 1 {
                    (&work.sharp, &work.output)
                } else {
                    (&work.down[level - 2], &work.up[level - 2])
                };
                bind_texture_unit(gl, program, "u_sharper", 1, sharper.texture);
                bind_texture_unit(gl, program, "u_texture", 0, source.texture);
                set_size(gl, program, "u_used", level_size(used, level));
                set_size(gl, program, "u_storage", source.size);
                gl.uniform_1_f32(
                    uniform(gl, program, "u_blurred").as_ref(),
                    (depth - (level - 1) as f32).clamp(0.0, 1.0),
                );
                gl.uniform_1_i32(
                    uniform(gl, program, "u_last").as_ref(),
                    i32::from(level == 1),
                );
                set_size(gl, program, "u_box_size", used);
                set_vec4(gl, program, "u_box_margins", frame.margins);
                draw_pass(gl, target, level_size(used, level - 1));
            }

            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_vertex_array(None);
        }
    }
}

fn destroy_programs(gl: &glow::Context, programs: &[GlProgram]) {
    for &program in programs {
        unsafe { gl.delete_program(program) };
        record_gpu_resource_retirement(GpuResourceClass::ShaderProgram, None);
    }
}

fn uniform(gl: &glow::Context, program: GlProgram, name: &str) -> Option<glow::UniformLocation> {
    unsafe { gl.get_uniform_location(program, name) }
}

fn set_size(gl: &glow::Context, program: GlProgram, name: &str, size: (u32, u32)) {
    let location = uniform(gl, program, name);
    unsafe { gl.uniform_2_f32(location.as_ref(), size.0 as f32, size.1 as f32) };
}

fn set_vec4(gl: &glow::Context, program: GlProgram, name: &str, value: [f32; 4]) {
    let location = uniform(gl, program, name);
    unsafe { gl.uniform_4_f32(location.as_ref(), value[0], value[1], value[2], value[3]) };
}

/// Leaves unit 0 active when `unit` is 0, so bind unit 0 last.
fn bind_texture_unit(
    gl: &glow::Context,
    program: GlProgram,
    name: &str,
    unit: u32,
    texture: glow::Texture,
) {
    let location = uniform(gl, program, name);
    unsafe {
        gl.active_texture(glow::TEXTURE0 + unit);
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.uniform_1_i32(location.as_ref(), unit as i32);
    }
}

fn draw_pass(gl: &glow::Context, target: &Target, size: (u32, u32)) {
    unsafe {
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target.framebuffer));
        gl.viewport(0, 0, size.0 as i32, size.1 as i32);
        gl.draw_arrays(glow::TRIANGLES, 0, 3);
    }
}

/// The scene commands of one window, without its drop shadow or its popups.
fn window_command_indices(commands: &[EglDrawCommand], root_surface_id: u32) -> Vec<usize> {
    let Some(group) = commands
        .iter()
        .find(|command| command.layer == EglDrawLayer::Surface(root_surface_id))
        .map(|command| command.visual_group)
    else {
        return Vec::new();
    };
    commands
        .iter()
        .enumerate()
        .filter(|(_, command)| command.visual_group == group && command.shadow_mask.is_none())
        .map(|(index, _)| index)
        .collect()
}

#[derive(Default)]
pub(super) struct ResizeMorphStore {
    programs: Option<Programs>,
    programs_failed: bool,
    morphs: HashMap<u32, Morph>,
    /// Morphs whose first frame has passed; the old window is gone by then.
    started: HashMap<u32, u64>,
    pending: Vec<PendingMorph>,
}

impl ResizeMorphStore {
    pub(super) fn texture(&self, root_surface_id: u32) -> Option<glow::Texture> {
        self.morphs
            .get(&root_surface_id)
            .and_then(|morph| morph.work.as_ref())
            .map(|work| work.output.texture)
    }

    pub(super) fn is_active(&self) -> bool {
        !self.morphs.is_empty()
    }

    pub(super) fn destroy(&mut self, gl: &glow::Context) {
        self.pending.clear();
        for (_, morph) in self.morphs.drain() {
            morph.destroy(gl);
        }
        if let Some(programs) = self.programs.take() {
            programs.destroy(gl);
        }
    }

    fn remove(&mut self, gl: &glow::Context, root_surface_id: u32) {
        if let Some(morph) = self.morphs.remove(&root_surface_id) {
            morph.destroy(gl);
        }
    }

    fn retire_finished(&mut self, gl: &glow::Context, samples: &[ResizeMorphSample]) {
        let running = |root: &u32| samples.iter().any(|sample| sample.root_surface_id == *root);
        self.started.retain(|root, _| running(root));
        let finished = self
            .morphs
            .keys()
            .copied()
            .filter(|root| !running(root))
            .collect::<Vec<_>>();
        for root in finished {
            self.remove(gl, root);
        }
        if samples.is_empty()
            && let Some(programs) = self.programs.take()
        {
            programs.destroy(gl);
        }
    }

    fn ensure_programs(&mut self, gl: &glow::Context) -> bool {
        if self.programs.is_none() && !self.programs_failed {
            match Programs::new(gl) {
                Ok(programs) => self.programs = Some(programs),
                Err(error) => {
                    eprintln!("oblivion-one resize morph: unavailable: {error}");
                    self.programs_failed = true;
                }
            }
        }
        self.programs.is_some()
    }

    /// Folds what decides whether, and how, a window is replaced.
    pub(super) fn fold_signature(&self, samples: &[ResizeMorphSample], signature: u64) -> u64 {
        const PRIME: u64 = 0x1000_0000_01b3;
        samples.iter().fold(signature, |signature, sample| {
            let held = self
                .morphs
                .get(&sample.root_surface_id)
                .is_some_and(|morph| morph.id == sample.id);
            [
                sample.id,
                u64::from(sample.root_surface_id),
                u64::from(sample.elapsed.to_bits()),
                u64::from(held),
            ]
            .into_iter()
            .fold(signature, |signature, value| {
                (signature ^ value).wrapping_mul(PRIME)
            })
        })
    }
}

/// Keeps the old look of windows that start morphing in this frame. Runs
/// before the frame touches any texture or draw command.
pub(super) fn capture_old_windows(
    gl: &glow::Context,
    scene: &SceneRenderState,
    resources: &mut RendererResourceState,
    samples: &[ResizeMorphSample],
    output_scale: f64,
) {
    if samples.is_empty() && !resources.resize_morphs.is_active() {
        return;
    }
    resources.resize_morphs.retire_finished(gl, samples);
    let mut touched_gl = false;
    for sample in samples {
        let root = sample.root_surface_id;
        if resources.resize_morphs.started.insert(root, sample.id) == Some(sample.id) {
            continue;
        }
        let captured = scene.scene_cache_key.and_then(|key| {
            touched_gl = true;
            capture_old_window(gl, scene, resources, sample, output_scale, key)
        });
        resources.resize_morphs.remove(gl, root);
        if let Some(morph) = captured {
            resources.resize_morphs.morphs.insert(root, morph);
        }
    }
    if touched_gl {
        scene.establish_scene_state_for_framebuffer(gl, scene.active_output_framebuffer);
    }
}

fn capture_old_window(
    gl: &glow::Context,
    scene: &SceneRenderState,
    resources: &mut RendererResourceState,
    sample: &ResizeMorphSample,
    output_scale: f64,
    key: super::EglSceneCacheKey,
) -> Option<Morph> {
    if !resources.resize_morphs.ensure_programs(gl) {
        return None;
    }
    let indices = window_command_indices(&scene.commands, sample.root_surface_id);
    let commands = || indices.iter().map(|&index| &scene.commands[index]);
    let region = Region::covering(commands())?;
    let textures = resources.texture_view();
    // Toolkits destroy the old buffer as they resize, so it may be gone already.
    let draws = commands()
        .filter_map(|command| {
            Some((
                textures.drawn_texture_for_draw_layer(command.layer)?,
                command,
            ))
        })
        .collect::<Vec<_>>();
    if !draws
        .iter()
        .any(|(_, command)| command.layer == EglDrawLayer::Surface(sample.root_surface_id))
    {
        return None;
    }
    let programs = resources.resize_morphs.programs.as_ref()?;
    if region.width.max(region.height) > programs.texture_limit {
        return None;
    }
    let old = Target::new(gl, region.size()).ok()?;
    programs.draw_window(
        gl,
        &old,
        region,
        region.size(),
        (key.width, key.height),
        key.framebuffer_origin,
        &scene.vertices,
        &draws,
        scene.scene_samplers,
    );
    Some(Morph {
        id: sample.id,
        origin: key.framebuffer_origin,
        old,
        old_margins: region.margins(sample.source_rect, output_scale, key.framebuffer_origin),
        work: None,
    })
}

/// Replaces each morphing window in the freshly built scene commands by the
/// quad that will show its mix.
pub(super) fn replace_window_commands(
    gl: &glow::Context,
    scene: &mut SceneRenderState,
    resources: &mut RendererResourceState,
    samples: &[ResizeMorphSample],
    output_scale: f64,
    output: (u32, u32),
    origin: OutputFramebufferOrigin,
) {
    let store = &mut resources.resize_morphs;
    store.pending.clear();
    let Some(limit) = store
        .programs
        .as_ref()
        .map(|programs| programs.texture_limit)
    else {
        return;
    };
    let mut touched_gl = false;
    for sample in samples {
        let root = sample.root_surface_id;
        let Some(morph) = store
            .morphs
            .get_mut(&root)
            .filter(|morph| morph.id == sample.id && morph.origin == origin)
            .filter(|_| sample.elapsed < BLUR_END)
        else {
            continue;
        };
        let indices = window_command_indices(&scene.commands, root);
        let Some(region) = Region::covering(indices.iter().map(|&index| &scene.commands[index]))
        else {
            continue;
        };
        let margins = region.margins(sample.presented_rect, output_scale, origin);
        let final_side = |target: f64, low: f32, high: f32| {
            ((target * output_scale) as f32 + low + high)
                .ceil()
                .max(0.0) as u32
        };
        // One spare pixel per side for a frame between whole pixels, and room
        // for the spring to go past the target.
        let spare = |target: u32, old: u32| target.max(old) + target.abs_diff(old) / 32 + 2;
        let largest = (
            spare(
                final_side(sample.target_size.0, margins[0], margins[1]),
                morph.old.size.0,
            ),
            spare(
                final_side(sample.target_size.1, margins[2], margins[3]),
                morph.old.size.1,
            ),
        );
        let natural_side = |side: u32, target: f64, presented: f64| {
            ((f64::from(side) * target / presented.max(1.0)).round() as u32).max(1)
        };
        let natural = (
            natural_side(
                region.width,
                sample.target_size.0,
                sample.presented_rect.width(),
            ),
            natural_side(
                region.height,
                sample.target_size.1,
                sample.presented_rect.height(),
            ),
        );
        let needed = (region.width.max(natural.0), region.height.max(natural.1));
        touched_gl = true;
        if !morph.reserve(gl, needed, largest, limit) {
            continue;
        }
        let storage = morph
            .work
            .as_ref()
            .map_or(region.size(), |work| work.output.size);
        store.pending.push(PendingMorph {
            root_surface_id: root,
            region,
            margins,
            natural,
            elapsed: sample.elapsed,
            strength: blur_strength(sample),
            commands: indices
                .iter()
                .map(|&index| EglDrawCommand {
                    opaque_regions: Vec::new(),
                    ..scene.commands[index].clone()
                })
                .collect(),
        });
        for &index in &indices {
            scene.commands[index].surface_alpha = 0.0;
            scene.commands[index].opaque_regions.clear();
        }
        push_morph_quad(scene, root, &indices, region, storage, output, origin);
    }
    if touched_gl {
        scene.establish_scene_state_for_framebuffer(gl, scene.active_output_framebuffer);
    }
}

fn push_morph_quad(
    scene: &mut SceneRenderState,
    root_surface_id: u32,
    indices: &[usize],
    region: Region,
    storage: (u32, u32),
    output: (u32, u32),
    origin: OutputFramebufferOrigin,
) {
    let Some(&last) = indices.last() else {
        return;
    };
    let right = region.width as f32 / storage.0 as f32;
    let used_v = region.height as f32 / storage.1 as f32;
    let uv = match origin {
        OutputFramebufferOrigin::BottomLeft => EglUvRect::new(0.0, used_v, right, 0.0),
        OutputFramebufferOrigin::TopLeftScanout => EglUvRect::new(0.0, 0.0, right, used_v),
    };
    push_draw_command_with_uv(
        &mut scene.vertices,
        &mut scene.commands,
        EglDrawLayer::ResizeMorph(root_surface_id),
        EglRect::new(
            region.x as f32,
            region.y as f32,
            region.width as f32,
            region.height as f32,
        ),
        uv,
        // The texture is as large as the window on screen, pixel for pixel.
        SurfaceSampling::ExactNearest,
        output.0,
        output.1,
        origin,
    );
    let Some(mut quad) = scene.commands.pop() else {
        return;
    };
    quad.visual_group = scene.commands[last].visual_group;
    quad.presentation_clip = scene.commands[last].presentation_clip;
    quad.corner_mask = scene.commands[last].corner_mask;
    let opacity = scene
        .presentation_opacities
        .get(last)
        .copied()
        .unwrap_or(1.0);
    scene.commands.insert(last + 1, quad);
    scene.presentation_opacities.insert(last + 1, opacity);
    scene.scene_geometry_dirty = true;
    scene.scene_command_topology_generation =
        scene.scene_command_topology_generation.wrapping_add(1);
    scene.ensure_capture_command_metadata();
}

/// Draws the live windows and mixes them with their old look. Runs once the
/// frame's surface textures are in place.
pub(super) fn render_pending(
    gl: &glow::Context,
    scene: &SceneRenderState,
    resources: &mut RendererResourceState,
    output: (u32, u32),
) {
    if resources.resize_morphs.pending.is_empty() {
        return;
    }
    let pending = std::mem::take(&mut resources.resize_morphs.pending);
    for frame in &pending {
        let store = &resources.resize_morphs;
        let (Some(programs), Some(morph)) = (
            store.programs.as_ref(),
            store.morphs.get(&frame.root_surface_id),
        ) else {
            continue;
        };
        let Some(work) = morph.work.as_ref() else {
            continue;
        };
        let textures = resources.texture_view();
        let draws = frame
            .commands
            .iter()
            .filter_map(|command| Some((textures.texture_for_draw_layer(command.layer)?, command)))
            .collect::<Vec<_>>();
        programs.draw_window(
            gl,
            &work.output,
            frame.region,
            frame.natural,
            output,
            morph.origin,
            &scene.vertices,
            &draws,
            scene.scene_samplers,
        );
        programs.mix(gl, morph, work, frame);
    }
    scene.establish_scene_state_for_framebuffer(gl, scene.active_output_framebuffer);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_ends_of_a_morph_are_sharp() {
        assert_eq!(dissolve_amount(0.0), 0.0);
        assert_eq!(blur_amount(0.0), 0.0);
        assert_eq!(dissolve_amount(0.2), 1.0);
        assert_eq!(blur_amount(BLUR_END), 0.0);
    }

    #[test]
    fn contents_only_overlap_under_the_full_blur() {
        for step in 0..=360 {
            let elapsed = step as f32 / 1000.0;
            let mix = dissolve_amount(elapsed);
            if mix > 0.02 && mix < 0.98 {
                assert!(blur_amount(elapsed) > 0.98, "at {elapsed}");
            }
        }
    }

    #[test]
    fn a_small_change_blurs_less() {
        let strength = |width: f64| {
            blur_strength(&ResizeMorphSample {
                id: 1,
                root_surface_id: 1,
                elapsed: 0.1,
                presented_rect: PresentationRect::new(0.0, 0.0, 340.0, 560.0).unwrap(),
                source_rect: PresentationRect::new(0.0, 0.0, 340.0, 560.0).unwrap(),
                target_size: (width, 560.0),
            })
        };
        assert!(strength(350.0) < 0.3);
        assert!(strength(350.0) > 0.0);
        assert_eq!(strength(600.0), 1.0);
        assert_eq!(strength(80.0), 1.0);
    }

    #[test]
    fn margins_follow_the_texture_rows() {
        let region = Region {
            x: 10,
            y: 20,
            width: 100,
            height: 130,
        };
        let content = PresentationRect::new(10.0, 50.0, 100.0, 100.0).unwrap();
        assert_eq!(
            region.margins(content, 1.0, OutputFramebufferOrigin::TopLeftScanout),
            [0.0, 0.0, 30.0, 0.0]
        );
        assert_eq!(
            region.margins(content, 1.0, OutputFramebufferOrigin::BottomLeft),
            [0.0, 0.0, 0.0, 30.0]
        );
    }

    #[test]
    fn region_transform_maps_its_corners_to_the_whole_texture() {
        let region = Region {
            x: 40,
            y: 30,
            width: 80,
            height: 50,
        };
        let output = (200, 160);
        let left = 40.0 / 200.0 * 2.0 - 1.0;
        for (origin, top) in [
            (
                OutputFramebufferOrigin::BottomLeft,
                1.0 - 30.0 / 160.0 * 2.0,
            ),
            (
                OutputFramebufferOrigin::TopLeftScanout,
                30.0 / 160.0 * 2.0 - 1.0,
            ),
        ] {
            let [sx, sy, ox, oy] = region.ndc_transform(output, origin);
            let expected_top = if origin == OutputFramebufferOrigin::BottomLeft {
                1.0
            } else {
                -1.0
            };
            assert!((left * sx + ox + 1.0).abs() < 1e-5);
            assert!((top * sy + oy - expected_top).abs() < 1e-5);
        }
    }
}
