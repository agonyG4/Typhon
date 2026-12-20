#![allow(dead_code)] // The active executor consumes the cache at the effect backend boundary.

use rustc_hash::FxHashMap as HashMap;
use std::io;

use glow::HasContext;
use oblivion_one::effects::{
    EffectUniformBinding, EffectWorkingSpace, INTERNAL_EFFECT_SHADER_MODULE_BLEND,
    INTERNAL_EFFECT_SHADER_MODULE_COMPOSITE, INTERNAL_EFFECT_SHADER_MODULE_COPY,
    INTERNAL_EFFECT_SHADER_MODULE_DOWNSAMPLE, INTERNAL_EFFECT_SHADER_MODULE_FRAGMENT,
    INTERNAL_EFFECT_SHADER_MODULE_MASK, INTERNAL_EFFECT_SHADER_MODULE_UPSAMPLE,
};

use super::super::{GlProgram, RendererResult};
use super::blur;

pub const RESERVED_SHADER_NAMES: &[&str] = &[
    "u_typhon_primary",
    "u_typhon_texture_size",
    "u_typhon_content_rect",
    "u_typhon_output_size",
    "u_typhon_scale",
    "u_typhon_time",
    "u_typhon_delta",
    "u_typhon_decode_srgb",
    "u_typhon_encode_srgb",
    "u_typhon_input_flip_y",
    "u_typhon_aux0",
    "u_typhon_aux1",
    "u_typhon_aux2",
    "u_typhon_aux3",
    "u_typhon_aux4",
    "u_typhon_aux5",
    "u_typhon_aux6",
    "u_typhon_aux7",
    "u_typhon_aux_count",
    "typhon_sample_primary",
    "typhon_sample_aux",
    "typhon_effect_sample_uv",
    "v_uv",
    "out_color",
    "TyphonEffectContext",
];

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ShaderProgramKey {
    pub module: oblivion_one::effects::ShaderModuleId,
    pub variant_bits: u64,
    pub working_space: EffectWorkingSpace,
}

impl ShaderProgramKey {
    pub const fn new(
        module: oblivion_one::effects::ShaderModuleId,
        variant_bits: u64,
        working_space: EffectWorkingSpace,
    ) -> Self {
        Self {
            module,
            variant_bits,
            working_space,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShaderCacheError {
    InvalidCapacity,
    CapacityOverflow,
    CacheFull,
    MissingProgram,
}

impl std::fmt::Display for ShaderCacheError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for ShaderCacheError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShaderWrapperError {
    ReservedName(String),
    InvalidUniformName(String),
    MissingEntryPoint,
    OwnsMainFunction,
}

impl std::fmt::Display for ShaderWrapperError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for ShaderWrapperError {}

#[derive(Clone, Copy)]
pub(super) struct KawaseLocations {
    pub(super) target_flip_y: Option<glow::UniformLocation>,
    pub(super) input_flip_y: Option<glow::UniformLocation>,
    pub(super) input: Option<glow::UniformLocation>,
    pub(super) texel_size: Option<glow::UniformLocation>,
    pub(super) blur_radius: Option<glow::UniformLocation>,
    pub(super) output_size: Option<glow::UniformLocation>,
}

struct CachedShaderProgram {
    kawase: Option<KawaseLocations>,
    source_hash: u64,
    last_used: u64,
    program: Option<GlProgram>,
    compile_log: Option<String>,
    uniform_locations: HashMap<String, Option<glow::UniformLocation>>,
}

impl CachedShaderProgram {
    // Locations (including absent uniforms) belong to this linked program.
    // Replacing or evicting it drops the whole set with the cache entry.
    fn kawase_locations(
        &mut self,
        mut resolve: impl FnMut(&str) -> Option<glow::UniformLocation>,
    ) -> KawaseLocations {
        *self.kawase.get_or_insert_with(|| {
            let mut get = |name: &str| {
                self.uniform_locations
                    .get(name)
                    .copied()
                    .unwrap_or_else(|| resolve(name))
            };
            KawaseLocations {
                target_flip_y: get("u_effect_target_flip_y"),
                input_flip_y: get("u_effect_input_flip_y"),
                input: get("u_effect_input"),
                texel_size: get("u_effect_texel_size"),
                blur_radius: get("u_effect_blur_radius"),
                output_size: get("u_effect_output_size"),
            }
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ShaderProgramCacheMetrics {
    pub(crate) capacity: usize,
    pub(crate) resident_entries: usize,
    pub(crate) peak_entries: usize,
    pub(crate) eviction_count: usize,
}

pub struct ShaderProgramCache {
    entries: HashMap<ShaderProgramKey, CachedShaderProgram>,
    capacity: usize,
    peak_entries: usize,
    clock: u64,
    evicted: Vec<ShaderProgramKey>,
}

/// Names of the built-in shaders in `builtin_shader_programs` order. A file
/// `<name>.frag` in the shader override directory replaces that shader live.
pub(crate) const BUILTIN_SHADER_NAMES: [&str; 14] = [
    "downsample",
    "downsample_linear",
    "downsample_fused_capture",
    "upsample",
    "upsample_canonical",
    "copy",
    "normalize",
    "composite",
    "composite_terminal",
    "composite_terminal_canonical",
    "fragment",
    "fragment_canonical",
    "mask",
    "blend",
];

fn builtin_shader_programs() -> [(oblivion_one::effects::ShaderModuleId, u64, &'static str); 14] {
    [
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_DOWNSAMPLE)
                .expect("builtin shader ids are non-zero"),
            0,
            blur::DUAL_KAWASE_DOWNSAMPLE_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_DOWNSAMPLE)
                .expect("builtin shader ids are non-zero"),
            1,
            blur::DUAL_KAWASE_DOWNSAMPLE_LINEAR_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_DOWNSAMPLE)
                .expect("builtin shader ids are non-zero"),
            2,
            blur::DUAL_KAWASE_DOWNSAMPLE_FUSED_CAPTURE_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_UPSAMPLE)
                .expect("builtin shader ids are non-zero"),
            0,
            blur::DUAL_KAWASE_UPSAMPLE_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_UPSAMPLE)
                .expect("builtin shader ids are non-zero"),
            1,
            blur::DUAL_KAWASE_UPSAMPLE_CANONICAL_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_COPY)
                .expect("builtin shader ids are non-zero"),
            0,
            super::executor::COPY_FRAGMENT_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_COPY)
                .expect("builtin shader ids are non-zero"),
            1,
            super::executor::NORMALIZE_FRAGMENT_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_COMPOSITE)
                .expect("builtin shader ids are non-zero"),
            0,
            super::executor::COMPOSITE_FRAGMENT_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_COMPOSITE)
                .expect("builtin shader ids are non-zero"),
            1,
            super::executor::TERMINAL_KAWASE_COMPOSITE_FRAGMENT_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_COMPOSITE)
                .expect("builtin shader ids are non-zero"),
            2,
            super::executor::TERMINAL_KAWASE_COMPOSITE_CANONICAL_FRAGMENT_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_FRAGMENT)
                .expect("builtin shader ids are non-zero"),
            0,
            super::executor::FRAGMENT_STAGE_FRAGMENT_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_FRAGMENT)
                .expect("builtin shader ids are non-zero"),
            1,
            super::executor::FRAGMENT_STAGE_FRAGMENT_CANONICAL_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_MASK)
                .expect("builtin shader ids are non-zero"),
            0,
            super::executor::MASK_STAGE_FRAGMENT_SHADER,
        ),
        (
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_BLEND)
                .expect("builtin shader ids are non-zero"),
            0,
            super::executor::BLEND_STAGE_FRAGMENT_SHADER,
        ),
    ]
}

pub(crate) fn builtin_shader_program_count() -> usize {
    builtin_shader_programs().len()
}

pub(crate) fn shader_cache_capacity_for_custom_shaders(
    custom_shader_count: usize,
) -> Result<usize, ShaderCacheError> {
    builtin_shader_program_count()
        .checked_add(custom_shader_count)
        .ok_or(ShaderCacheError::CapacityOverflow)
}

impl ShaderProgramCache {
    pub(crate) fn new(capacity: usize) -> Result<Self, ShaderCacheError> {
        if capacity == 0 {
            return Err(ShaderCacheError::InvalidCapacity);
        }
        Ok(Self {
            entries: HashMap::default(),
            capacity,
            peak_entries: 0,
            clock: 0,
            evicted: Vec::new(),
        })
    }

    #[cfg(test)]
    pub(crate) fn reserve_test_entries(&mut self, additional: usize) {
        self.capacity = self
            .capacity
            .max(self.entries.len().saturating_add(additional));
    }

    pub(crate) fn remember_source(
        &mut self,
        key: ShaderProgramKey,
        source: &str,
    ) -> Result<(), ShaderCacheError> {
        self.clock = self.clock.saturating_add(1);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.source_hash = shader_source_hash(source);
            entry.last_used = self.clock;
            return Ok(());
        }
        self.evict_until_room(None);
        if self.entries.len() >= self.capacity {
            return Err(ShaderCacheError::CacheFull);
        }
        self.entries.insert(
            key,
            CachedShaderProgram {
                source_hash: shader_source_hash(source),
                last_used: self.clock,
                program: None,
                compile_log: None,
                uniform_locations: HashMap::default(),
                kawase: None,
            },
        );
        self.peak_entries = self.peak_entries.max(self.entries.len());
        Ok(())
    }

    pub(crate) fn touch(&mut self, key: ShaderProgramKey) -> Result<(), ShaderCacheError> {
        self.clock = self.clock.saturating_add(1);
        let entry = self
            .entries
            .get_mut(&key)
            .ok_or(ShaderCacheError::CacheFull)?;
        entry.last_used = self.clock;
        Ok(())
    }

    pub(crate) fn evicted_keys(&self) -> Vec<ShaderProgramKey> {
        self.evicted.clone()
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn metrics(&self) -> ShaderProgramCacheMetrics {
        ShaderProgramCacheMetrics {
            capacity: self.capacity,
            resident_entries: self.entries.len(),
            peak_entries: self.peak_entries,
            eviction_count: self.evicted.len(),
        }
    }

    pub(crate) fn get_or_compile(
        &mut self,
        gl: &glow::Context,
        key: ShaderProgramKey,
        vertex_source: &str,
        fragment_source: &str,
    ) -> RendererResult<GlProgram> {
        self.clock = self.clock.saturating_add(1);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = self.clock;
            if let Some(program) = entry.program {
                return Ok(program);
            }
        }

        let program = match super::super::program::create_program_from_sources(
            gl,
            vertex_source,
            fragment_source,
        ) {
            Ok(program) => program,
            Err(error) => {
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.compile_log = Some(error.to_string());
                }
                return Err(error);
            }
        };
        self.evict_until_room(Some(gl));
        if self.entries.len() >= self.capacity && !self.entries.contains_key(&key) {
            unsafe { gl.delete_program(program) };
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ShaderProgram,
                None,
            );
            return Err(io::Error::other("effect shader cache is full").into());
        }
        self.entries.insert(
            key,
            CachedShaderProgram {
                source_hash: shader_source_hash(fragment_source),
                last_used: self.clock,
                program: Some(program),
                compile_log: None,
                uniform_locations: HashMap::default(),
                kawase: None,
            },
        );
        self.peak_entries = self.peak_entries.max(self.entries.len());
        Ok(program)
    }

    pub(crate) fn lookup(&mut self, key: ShaderProgramKey) -> RendererResult<GlProgram> {
        self.lookup_entry(key).map(|(program, _)| program)
    }

    fn lookup_entry(
        &mut self,
        key: ShaderProgramKey,
    ) -> RendererResult<(GlProgram, &mut CachedShaderProgram)> {
        self.clock = self.clock.saturating_add(1);
        let entry = self
            .entries
            .get_mut(&key)
            .ok_or_else(|| io::Error::other(ShaderCacheError::MissingProgram))?;
        entry.last_used = self.clock;
        let program = entry
            .program
            .ok_or_else(|| io::Error::other("effect shader was not prewarmed"))?;
        Ok((program, entry))
    }

    pub(super) fn lookup_kawase(
        &mut self,
        gl: &glow::Context,
        key: ShaderProgramKey,
    ) -> RendererResult<(GlProgram, KawaseLocations)> {
        let (program, entry) = self.lookup_entry(key)?;
        let locations =
            entry.kawase_locations(|name| unsafe { gl.get_uniform_location(program, name) });
        Ok((program, locations))
    }

    pub(crate) fn uniform_location(
        &mut self,
        gl: &glow::Context,
        key: ShaderProgramKey,
        program: GlProgram,
        name: &str,
    ) -> Option<glow::UniformLocation> {
        self.uniform_location_with(key, name, || unsafe {
            gl.get_uniform_location(program, name)
        })
    }

    #[cfg(test)]
    pub(crate) fn force_uniform_missing_for_test(
        &mut self,
        key: ShaderProgramKey,
        name: &str,
    ) -> Result<(), ShaderCacheError> {
        let entry = self
            .entries
            .get_mut(&key)
            .ok_or(ShaderCacheError::MissingProgram)?;
        entry.kawase = None;
        entry.uniform_locations.insert(name.to_owned(), None);
        Ok(())
    }

    fn uniform_location_with<F>(
        &mut self,
        key: ShaderProgramKey,
        name: &str,
        resolve: F,
    ) -> Option<glow::UniformLocation>
    where
        F: FnOnce() -> Option<glow::UniformLocation>,
    {
        let entry = self.entries.get_mut(&key)?;
        if let Some(location) = entry.uniform_locations.get(name) {
            return *location;
        }
        let location = resolve();
        entry.uniform_locations.insert(name.to_owned(), location);
        location
    }

    pub(crate) fn prewarm(
        &mut self,
        gl: &glow::Context,
        key: ShaderProgramKey,
        vertex_source: &str,
        fragment_source: &str,
    ) -> RendererResult<GlProgram> {
        self.get_or_compile(gl, key, vertex_source, fragment_source)
    }

    pub(crate) fn prewarm_trusted_custom(
        &mut self,
        gl: &glow::Context,
        asset: &oblivion_one::effects::TrustedShaderAsset,
    ) -> RendererResult<()> {
        let fragment =
            generate_fragment_wrapper(&asset.source, &asset.uniforms).map_err(io::Error::other)?;
        let key = ShaderProgramKey::new(asset.module, 0, EffectWorkingSpace::LinearSrgb);
        self.prewarm(gl, key, blur::DUAL_KAWASE_VERTEX_SHADER, &fragment)?;
        Ok(())
    }

    pub(crate) fn prewarm_builtins(&mut self, gl: &glow::Context) -> RendererResult<()> {
        let vertex = blur::DUAL_KAWASE_VERTEX_SHADER;
        for (module, variant, fragment) in builtin_shader_programs() {
            let key = ShaderProgramKey::new(module, variant, EffectWorkingSpace::LinearSrgb);
            self.prewarm(gl, key, vertex, fragment)?;
        }
        Ok(())
    }

    pub(crate) fn last_compile_log(&self, key: ShaderProgramKey) -> Option<&str> {
        self.entries
            .get(&key)
            .and_then(|entry| entry.compile_log.as_deref())
    }

    /// Compile `fragment_source` and, only if it links, swap it in for `key`.
    /// A failing source leaves the running program untouched.
    pub(crate) fn replace_program(
        &mut self,
        gl: &glow::Context,
        key: ShaderProgramKey,
        vertex_source: &str,
        fragment_source: &str,
    ) -> RendererResult<()> {
        let program =
            super::super::program::create_program_from_sources(gl, vertex_source, fragment_source)?;
        let Some(entry) = self.entries.get_mut(&key) else {
            unsafe { gl.delete_program(program) };
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ShaderProgram,
                None,
            );
            return Err(io::Error::other("effect shader is not resident").into());
        };
        if let Some(old) = entry.program.replace(program) {
            unsafe { gl.delete_program(old) };
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ShaderProgram,
                None,
            );
        }
        entry.source_hash = shader_source_hash(fragment_source);
        entry.compile_log = None;
        entry.uniform_locations.clear();
        entry.kawase = None;
        Ok(())
    }

    pub(crate) fn clear(&mut self, gl: &glow::Context) {
        for (_, entry) in self.entries.drain() {
            if let Some(program) = entry.program {
                unsafe { gl.delete_program(program) };
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::ShaderProgram,
                    None,
                );
            }
        }
    }

    fn evict_until_room(&mut self, gl: Option<&glow::Context>) {
        while self.entries.len() >= self.capacity {
            let Some(key) = self.oldest_key() else {
                break;
            };
            let Some(entry) = self.entries.remove(&key) else {
                break;
            };
            if let (Some(gl), Some(program)) = (gl, entry.program) {
                unsafe { gl.delete_program(program) };
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::ShaderProgram,
                    None,
                );
            }
            self.evicted.push(key);
        }
    }

    fn oldest_key(&self) -> Option<ShaderProgramKey> {
        self.entries
            .iter()
            .min_by_key(|(key, entry)| {
                (
                    entry.last_used,
                    key.module.get(),
                    key.variant_bits,
                    working_space_rank(key.working_space),
                )
            })
            .map(|(key, _)| *key)
    }
}

fn working_space_rank(space: EffectWorkingSpace) -> u8 {
    match space {
        EffectWorkingSpace::OutputEncodedSrgb => 0,
        EffectWorkingSpace::LinearSrgb => 1,
    }
}

pub fn generate_fragment_wrapper(
    body: &str,
    uniforms: &[EffectUniformBinding],
) -> Result<String, ShaderWrapperError> {
    if !body.contains("typhon_effect_main") {
        return Err(ShaderWrapperError::MissingEntryPoint);
    }
    if body.contains("void main") {
        return Err(ShaderWrapperError::OwnsMainFunction);
    }
    for binding in uniforms {
        validate_uniform_name(binding)?;
    }
    for name in RESERVED_SHADER_NAMES {
        if matches!(
            *name,
            "TyphonEffectContext" | "typhon_sample_primary" | "typhon_sample_aux"
        ) {
            continue;
        }
        if body.contains(name) {
            return Err(ShaderWrapperError::ReservedName((*name).to_owned()));
        }
    }
    let mut source = String::from(
        r#"#version 300 es
precision mediump float;
uniform sampler2D u_typhon_primary;
uniform vec2 u_typhon_texture_size;
uniform vec4 u_typhon_content_rect;
uniform vec2 u_typhon_output_size;
uniform float u_typhon_scale;
uniform float u_typhon_time;
uniform float u_typhon_delta;
uniform int u_typhon_decode_srgb;
uniform int u_typhon_encode_srgb;
uniform int u_typhon_input_flip_y;
uniform sampler2D u_typhon_aux0;
uniform sampler2D u_typhon_aux1;
uniform sampler2D u_typhon_aux2;
uniform sampler2D u_typhon_aux3;
uniform sampler2D u_typhon_aux4;
uniform sampler2D u_typhon_aux5;
uniform sampler2D u_typhon_aux6;
uniform sampler2D u_typhon_aux7;
uniform int u_typhon_aux_count;
in vec2 v_uv;
out vec4 out_color;

struct TyphonEffectContext {
    vec2 texture_size;
    vec4 content_rect;
    vec2 output_size;
    float scale;
    float time;
    float delta;
    int aux_count;
    vec2 uv;
};

vec4 typhon_decode_premultiplied_srgb(vec4 value);
vec4 typhon_encode_premultiplied_srgb(vec4 value);

vec2 typhon_effect_sample_uv(vec2 logical_uv) {
    return u_typhon_input_flip_y != 0
        ? vec2(logical_uv.x, 1.0 - logical_uv.y)
        : logical_uv;
}

vec4 typhon_sample_primary(vec2 uv) {
    vec4 result = texture(u_typhon_primary, typhon_effect_sample_uv(uv));
    if (u_typhon_decode_srgb != 0) result = typhon_decode_premultiplied_srgb(result);
    return result;
}

vec4 typhon_sample_aux(int index, vec2 uv) {
    vec4 result = vec4(0.0);
    vec2 sample_uv = typhon_effect_sample_uv(uv);
    if (index == 0) result = texture(u_typhon_aux0, sample_uv);
    if (index == 1) result = texture(u_typhon_aux1, sample_uv);
    if (index == 2) result = texture(u_typhon_aux2, sample_uv);
    if (index == 3) result = texture(u_typhon_aux3, sample_uv);
    if (index == 4) result = texture(u_typhon_aux4, sample_uv);
    if (index == 5) result = texture(u_typhon_aux5, sample_uv);
    if (index == 6) result = texture(u_typhon_aux6, sample_uv);
    if (index == 7) result = texture(u_typhon_aux7, sample_uv);
    if (u_typhon_decode_srgb != 0) result = typhon_decode_premultiplied_srgb(result);
    return result;
}

float typhon_decode_srgb_channel(float value) {
    value = max(value, 0.0);
    // Blending stays in the encoded values, like the blurs of iOS and
    // Hyprland: mixing in linear light lifts the dark around light text.
    return value;
}

float typhon_encode_srgb_channel(float value) {
    value = max(value, 0.0);
    return value;
}

vec4 typhon_sanitize_premultiplied(vec4 value) {
    if (any(isnan(value)) || any(isinf(value))) return vec4(0.0);
    float alpha = clamp(value.a, 0.0, 1.0);
    return vec4(clamp(value.rgb, vec3(0.0), vec3(alpha)), alpha);
}

vec4 typhon_decode_premultiplied_srgb(vec4 value) {
    value = typhon_sanitize_premultiplied(value);
    if (value.a <= 0.00001) return vec4(0.0);
    vec3 straight = clamp(value.rgb / value.a, vec3(0.0), vec3(1.0));
    vec3 linear = vec3(typhon_decode_srgb_channel(straight.r), typhon_decode_srgb_channel(straight.g), typhon_decode_srgb_channel(straight.b));
    return typhon_sanitize_premultiplied(vec4(linear * value.a, value.a));
}

vec4 typhon_encode_premultiplied_srgb(vec4 value) {
    value = typhon_sanitize_premultiplied(value);
    if (value.a <= 0.00001) return vec4(0.0);
    vec3 straight = clamp(value.rgb / value.a, vec3(0.0), vec3(1.0));
    vec3 encoded = vec3(typhon_encode_srgb_channel(straight.r), typhon_encode_srgb_channel(straight.g), typhon_encode_srgb_channel(straight.b));
    return typhon_sanitize_premultiplied(vec4(encoded * value.a, value.a));
}

"#,
    );
    source.push_str(body);
    source.push_str(
        r#"

void main() {
    TyphonEffectContext ctx;
    ctx.texture_size = u_typhon_texture_size;
    ctx.content_rect = u_typhon_content_rect;
    ctx.output_size = u_typhon_output_size;
    ctx.scale = u_typhon_scale;
    ctx.time = u_typhon_time;
    ctx.delta = u_typhon_delta;
    ctx.aux_count = clamp(u_typhon_aux_count, 0, 8);
    ctx.uv = v_uv;
    out_color = typhon_effect_main(ctx);
    if (u_typhon_encode_srgb != 0) out_color = typhon_encode_premultiplied_srgb(out_color);
}
"#,
    );
    Ok(source)
}

fn validate_uniform_name(binding: &EffectUniformBinding) -> Result<(), ShaderWrapperError> {
    if RESERVED_SHADER_NAMES.contains(&binding.shader_name.as_str()) {
        return Err(ShaderWrapperError::ReservedName(
            binding.shader_name.clone(),
        ));
    }
    if !is_glsl_identifier(&binding.shader_name) {
        return Err(ShaderWrapperError::InvalidUniformName(
            binding.shader_name.clone(),
        ));
    }
    Ok(())
}

fn is_glsl_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && chars.all(|character| character == '_' || character.is_ascii_alphanumeric())
}

fn shader_source_hash(source: &str) -> u64 {
    source
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x1000_0000_01b3)
        })
}

/// Live shader overrides for development: `<name>.frag` files in the shader
/// directory (`TYPHON_SHADER_DIR`, else `~/.config/AstreaOS/typhon/shaders`)
/// replace the built-in effect shaders and are recompiled whenever they
/// change. A source that fails to compile is reported and the previous program
/// keeps running; deleting the file restores the built-in one. The built-in
/// sources are written next to them as `<name>.default.frag` to start from.
pub(crate) struct ShaderOverrides {
    directory: Option<std::path::PathBuf>,
    next_poll: std::time::Instant,
    seen: [Option<std::time::SystemTime>; BUILTIN_SHADER_NAMES.len()],
    references_written: bool,
}

const SHADER_OVERRIDE_POLL: std::time::Duration = std::time::Duration::from_millis(250);
const SHADER_OVERRIDE_MAX_BYTES: u64 = 256 * 1024;

impl ShaderOverrides {
    pub(crate) fn from_environment() -> Self {
        let directory = std::env::var_os("TYPHON_SHADER_DIR")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                // Tests render with the built-in shaders, not the user's
                // live-tuning overrides.
                if cfg!(test) {
                    return None;
                }
                let base = std::env::var_os("XDG_CONFIG_HOME")
                    .map(std::path::PathBuf::from)
                    .or_else(|| {
                        std::env::var_os("HOME")
                            .map(|home| std::path::PathBuf::from(home).join(".config"))
                    })?;
                Some(base.join("AstreaOS").join("typhon").join("shaders"))
            });
        Self {
            directory,
            next_poll: std::time::Instant::now(),
            seen: [None; BUILTIN_SHADER_NAMES.len()],
            references_written: false,
        }
    }

    /// Pick up added, changed and removed override files. Cheap: one directory
    /// check per quarter second while no override directory exists.
    pub(crate) fn poll(&mut self, gl: &glow::Context, cache: &mut ShaderProgramCache) {
        let now = std::time::Instant::now();
        if now < self.next_poll {
            return;
        }
        self.next_poll = now + SHADER_OVERRIDE_POLL;
        let Some(directory) = self.directory.clone() else {
            return;
        };
        if !directory.is_dir() {
            return;
        }
        if !self.references_written {
            self.references_written = true;
            for (index, (_, _, source)) in builtin_shader_programs().iter().enumerate() {
                let path = directory.join(format!("{}.default.frag", BUILTIN_SHADER_NAMES[index]));
                let _ = std::fs::write(path, source);
            }
        }
        for (index, (module, variant, default_source)) in
            builtin_shader_programs().into_iter().enumerate()
        {
            let name = BUILTIN_SHADER_NAMES[index];
            let path = directory.join(format!("{name}.frag"));
            let modified = std::fs::metadata(&path)
                .ok()
                .filter(|metadata| {
                    metadata.is_file() && metadata.len() <= SHADER_OVERRIDE_MAX_BYTES
                })
                .and_then(|metadata| metadata.modified().ok());
            if modified == self.seen[index] {
                continue;
            }
            self.seen[index] = modified;
            let key = ShaderProgramKey::new(module, variant, EffectWorkingSpace::LinearSrgb);
            let (source, origin) = match modified {
                Some(_) => match std::fs::read_to_string(&path) {
                    Ok(source) => (source, "override"),
                    Err(error) => {
                        eprintln!("typhon: shader override {name}.frag unreadable: {error}");
                        continue;
                    }
                },
                None => (default_source.to_owned(), "built-in"),
            };
            match cache.replace_program(gl, key, blur::DUAL_KAWASE_VERTEX_SHADER, &source) {
                Ok(()) => eprintln!("typhon: shader {name} now uses the {origin} source"),
                Err(error) => eprintln!(
                    "typhon: shader override {name}.frag rejected, keeping the running one: {error}"
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn builtin_shader_names_are_unique_and_file_safe() {
        let mut seen = std::collections::HashSet::new();
        for name in super::BUILTIN_SHADER_NAMES {
            assert!(seen.insert(name), "{name} is listed twice");
            assert!(
                name.bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'_'),
                "{name} is not a plain file name"
            );
        }
        assert_eq!(seen.len(), super::builtin_shader_program_count());
    }

    use super::*;
    use oblivion_one::effects::{
        EffectParameterId, EffectUniformBinding, EffectWorkingSpace, ShaderModuleId,
    };

    fn key(module: u64, variant_bits: u64) -> ShaderProgramKey {
        ShaderProgramKey::new(
            ShaderModuleId::new(module).unwrap(),
            variant_bits,
            EffectWorkingSpace::LinearSrgb,
        )
    }

    #[test]
    fn structural_key_does_not_include_uniform_values() {
        let first = key(1, 0);
        let second = key(1, 0);
        assert_eq!(first, second);
        assert_ne!(first, key(1, 1));
        assert_ne!(first, key(2, 0));
    }

    #[test]
    fn cache_evicts_the_oldest_variant_deterministically() {
        let mut cache = ShaderProgramCache::new(2).unwrap();
        cache.remember_source(key(1, 0), "one").unwrap();
        cache.remember_source(key(2, 0), "two").unwrap();
        cache.touch(key(2, 0)).unwrap();
        cache.remember_source(key(3, 0), "three").unwrap();
        assert_eq!(cache.evicted_keys(), vec![key(1, 0)]);
    }

    #[test]
    fn undersized_generation_cache_evicts_a_required_key() {
        let required_keys = [key(1, 0), key(2, 0), key(3, 0)];
        let mut cache = ShaderProgramCache::new(2).unwrap();
        for (index, required_key) in required_keys.into_iter().enumerate() {
            cache
                .remember_source(required_key, ["one", "two", "three"][index])
                .unwrap();
        }
        assert_eq!(cache.evicted_keys(), vec![key(1, 0)]);
        assert_eq!(cache.metrics().eviction_count, 1);
    }

    #[test]
    fn builtin_shader_count_and_generation_capacity_share_one_resident_set() {
        assert_eq!(
            builtin_shader_program_count(),
            builtin_shader_programs().len()
        );
        assert_eq!(builtin_shader_program_count(), 14);
        assert_eq!(shader_cache_capacity_for_custom_shaders(0).unwrap(), 14);
        assert_eq!(shader_cache_capacity_for_custom_shaders(1).unwrap(), 15);
        assert_eq!(shader_cache_capacity_for_custom_shaders(120).unwrap(), 134);
        assert_eq!(
            shader_cache_capacity_for_custom_shaders(usize::MAX),
            Err(ShaderCacheError::CapacityOverflow)
        );
    }

    #[test]
    fn terminal_composite_variant_is_part_of_the_builtin_prewarm_set() {
        let composite =
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_COMPOSITE)
                .unwrap();
        assert!(
            builtin_shader_programs()
                .iter()
                .any(|(module, variant, source)| {
                    *module == composite
                        && *variant == 1
                        && source.contains("u_effect_blur_radius")
                        && source.contains("u_effect_noise_amount")
                })
        );
    }

    #[test]
    fn canonical_terminal_composite_variant_is_part_of_the_builtin_prewarm_set() {
        let composite =
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_COMPOSITE)
                .unwrap();
        assert!(
            builtin_shader_programs()
                .iter()
                .any(|(module, variant, source)| {
                    *module == composite
                        && *variant == 2
                        && source.contains("typhon_virtual_rgba16f_rtz(result)")
                        && source.contains("typhon_canonical_effect_noise()")
                })
        );
    }

    #[test]
    fn canonical_blur_variants_are_part_of_the_builtin_prewarm_set() {
        let upsample =
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_UPSAMPLE)
                .unwrap();
        let fragment =
            oblivion_one::effects::ShaderModuleId::new(INTERNAL_EFFECT_SHADER_MODULE_FRAGMENT)
                .unwrap();
        let programs = builtin_shader_programs();
        assert!(programs.iter().any(|(module, variant, source)| {
            *module == upsample
                && *variant == 1
                && source.contains("ivec2 storage_pixel = ivec2(floor(gl_FragCoord.xy))")
                && source.contains("(local_pixel + vec2(0.5)) / u_effect_output_size")
        }));
        assert!(programs.iter().any(|(module, variant, source)| {
            *module == fragment
                && *variant == 1
                && source.contains("uniform highp int u_effect_target_flip_y;")
                && source.contains("uniform vec2 u_effect_output_size;")
                && source.contains("uniform vec4 u_effect_input_domain;")
                && source.contains("uniform vec4 u_effect_output_domain;")
                && source.contains("texture(u_effect_input, typhon_effect_sample_uv(v_uv))")
                && source.contains("typhon_canonical_effect_noise()")
        }));
    }

    #[test]
    fn custom_shader_set_beyond_old_effective_limit_remains_resident() {
        let custom_count = 120;
        let capacity = shader_cache_capacity_for_custom_shaders(custom_count).unwrap();
        let mut cache = ShaderProgramCache::new(capacity).unwrap();
        for (index, (module, variant, _)) in builtin_shader_programs().into_iter().enumerate() {
            cache
                .remember_source(
                    ShaderProgramKey::new(module, variant, EffectWorkingSpace::LinearSrgb),
                    &format!("builtin-{index}"),
                )
                .unwrap();
        }
        for index in 0..custom_count {
            cache
                .remember_source(key(2_000 + index as u64, 0), "custom")
                .unwrap();
        }
        let metrics = cache.metrics();
        assert_eq!(metrics.capacity, capacity);
        assert_eq!(metrics.resident_entries, capacity);
        assert_eq!(metrics.peak_entries, capacity);
        assert_eq!(metrics.eviction_count, 0);
    }

    #[test]
    fn steady_state_lookup_does_not_evict_resident_entries() {
        let keys = [key(1, 0), key(2, 0), key(3, 0)];
        let mut cache = ShaderProgramCache::new(keys.len()).unwrap();
        for (index, key) in keys.into_iter().enumerate() {
            cache
                .remember_source(key, ["one", "two", "three"][index])
                .unwrap();
        }
        let before = cache.metrics();
        for key in keys {
            assert!(cache.lookup(key).is_err());
        }
        assert_eq!(cache.metrics(), before);
    }

    #[test]
    fn wrapper_rejects_reserved_names_before_compile() {
        let bindings = [EffectUniformBinding {
            parameter: EffectParameterId::new(1).unwrap(),
            shader_name: "u_typhon_primary".to_owned(),
        }];
        assert!(matches!(
            generate_fragment_wrapper(
                "vec4 typhon_effect_main(TyphonEffectContext ctx) { return vec4(1.0); }",
                &bindings
            ),
            Err(ShaderWrapperError::ReservedName(_))
        ));
    }

    #[test]
    fn wrapper_owns_main_and_context_abi() {
        let source = generate_fragment_wrapper(
            "vec4 typhon_effect_main(TyphonEffectContext ctx) { return typhon_sample_primary(ctx.uv); }",
            &[],
        )
        .unwrap();
        assert!(source.contains("void main()"));
        assert!(source.contains("u_typhon_primary"));
        assert!(source.contains("uniform int u_typhon_input_flip_y;"));
        assert!(source.contains("vec2 typhon_effect_sample_uv(vec2 logical_uv)"));
        assert!(source.contains("texture(u_typhon_primary, typhon_effect_sample_uv(uv))"));
        assert!(source.contains("struct TyphonEffectContext"));
        assert!(!source.contains("sampler2D primary"));
    }

    #[test]
    fn wrapper_exposes_bounded_auxiliary_texture_abi() {
        let source = generate_fragment_wrapper(
            "vec4 typhon_effect_main(TyphonEffectContext ctx) { return typhon_sample_aux(0, ctx.uv); }",
            &[],
        )
        .unwrap();
        assert!(source.contains("u_typhon_aux0"));
        assert!(source.contains("u_typhon_aux7"));
        assert!(source.contains("u_typhon_aux_count"));
        assert!(source.contains("ctx.aux_count"));
        assert!(source.contains("if (index == 7) result = texture(u_typhon_aux7, sample_uv);"));
        for index in 0..8 {
            assert!(source.contains(&format!("u_typhon_aux{index}")));
        }
        assert!(source.contains("ctx.time"));
        assert!(source.contains("ctx.delta"));
        assert!(!source.contains("sampler2D aux"));
    }

    #[test]
    fn wrapper_preserves_premultiplied_srgb_conversion_contract() {
        let source = generate_fragment_wrapper(
            "vec4 typhon_effect_main(TyphonEffectContext ctx) { return typhon_sample_primary(ctx.uv); }",
            &[],
        )
        .unwrap();
        assert!(source.contains("typhon_decode_premultiplied_srgb"));
        assert!(source.contains("typhon_encode_premultiplied_srgb"));
        assert!(!source.contains("result.rgb = typhon_srgb_to_linear"));
    }

    #[test]
    fn render_lookup_never_compiles_or_inserts_a_program() {
        let mut cache = ShaderProgramCache::new(2).unwrap();
        let key = key(1, 0);
        assert!(cache.lookup(key).is_err());
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn kawase_locations_cache_missing_uniforms_and_follow_program_eviction() {
        let mut cache = ShaderProgramCache::new(1).unwrap();
        let first = key(1, 0);
        cache.remember_source(first, "first").unwrap();
        let entry = cache.entries.get_mut(&first).unwrap();
        let locations = entry.kawase_locations(|name| {
            (name == "u_effect_texel_size").then_some(glow::NativeUniformLocation(7))
        });
        assert_eq!(locations.texel_size, Some(glow::NativeUniformLocation(7)));
        assert!(
            entry
                .kawase_locations(|_| panic!("cache miss"))
                .output_size
                .is_none()
        );
        cache.remember_source(key(2, 0), "second").unwrap();
        cache.remember_source(first, "replacement").unwrap();
        let entry = cache.entries.get_mut(&first).unwrap();
        assert!(entry.kawase_locations(|_| None).texel_size.is_none());
    }

    #[test]
    fn uniform_locations_cache_hits_missing_results_and_reset_with_generation() {
        let mut cache = ShaderProgramCache::new(2).unwrap();
        let key = key(1, 0);
        cache.remember_source(key, "source").unwrap();

        let mut resolved_calls = 0;
        let first = cache.uniform_location_with(key, "u_color", || {
            resolved_calls += 1;
            Some(glow::NativeUniformLocation(7))
        });
        let second = cache.uniform_location_with(key, "u_color", || {
            resolved_calls += 1;
            Some(glow::NativeUniformLocation(8))
        });
        assert_eq!(first, Some(glow::NativeUniformLocation(7)));
        assert_eq!(second, first);
        assert_eq!(resolved_calls, 1);

        let mut missing_calls = 0;
        assert_eq!(
            cache.uniform_location_with(key, "u_missing", || {
                missing_calls += 1;
                None
            }),
            None
        );
        assert_eq!(
            cache.uniform_location_with(key, "u_missing", || {
                missing_calls += 1;
                Some(glow::NativeUniformLocation(9))
            }),
            None
        );
        assert_eq!(missing_calls, 1);

        let replacement = ShaderProgramCache::new(2).unwrap();
        assert_eq!(replacement.len(), 0);
    }
}
