use crate::egl_renderer::GlProgram;

use super::*;

#[cfg(test)]
std::thread_local! {
    static TEST_OFFSCREEN_DITHER_POLICY: std::cell::Cell<Option<bool>> = const {
        std::cell::Cell::new(None)
    };
}

#[cfg(test)]
pub(crate) fn with_test_offscreen_dither_policy<T>(
    policy: Option<bool>,
    run: impl FnOnce() -> T,
) -> T {
    let previous = TEST_OFFSCREEN_DITHER_POLICY.with(|current| current.replace(policy));
    let _restore = TestOffscreenDitherPolicyRestore(previous);
    run()
}

#[cfg(test)]
struct TestOffscreenDitherPolicyRestore(Option<bool>);

#[cfg(test)]
impl Drop for TestOffscreenDitherPolicyRestore {
    fn drop(&mut self) {
        TEST_OFFSCREEN_DITHER_POLICY.with(|current| current.set(self.0));
    }
}

#[cfg(test)]
pub(super) type TestOffscreenDitherStateRestore<'a> = DitherStateRestore<'a>;

#[cfg(test)]
pub(super) fn establish_test_offscreen_dither_state(
    gl: &glow::Context,
) -> Option<TestOffscreenDitherStateRestore<'_>> {
    TEST_OFFSCREEN_DITHER_POLICY.with(|policy| {
        policy
            .get()
            .map(|enabled| set_dither_state_with_restore(gl, enabled))
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EffectPassBlendMode {
    Replace,
    PremultipliedSourceOver,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DiagnosticFullscreenShader {
    TerminalKawaseOnly,
    TerminalKawaseQ1Only,
    TerminalKawaseRawBlueBits,
    TerminalKawaseRawRedBits,
    TerminalKawaseRawGreenBits,
    TerminalKawaseQ1BlueBits,
    TerminalKawaseQ1RedBits,
    TerminalKawaseQ1GreenBits,
    LegacyCanonicalUp2,
    CanonicalMaterial,
    LegacyUp2AndFragment,
    TerminalUp2AndFragment,
    #[allow(dead_code, reason = "Reserved for diagnostic tests")]
    MaterialOnly,
    MaterialOnlyQ2,
    MaterialRawBlueBits,
    MaterialRawRedBits,
    MaterialRawGreenBits,
    MaterialQ2BlueBits,
    MaterialQ2RedBits,
    MaterialQ2GreenBits,
    MaterialAndComposite,
    TerminalQ1Only,
    TerminalQ2Only,
    TerminalQ1Q2,
    CanonicalTerminalQ1Q2,
    CanonicalTerminalQ1Capture,
    CanonicalTerminalQ2Capture,
    CanonicalNoiseField,
}

#[cfg(test)]
impl DiagnosticFullscreenShader {
    fn cache_variant(self) -> u64 {
        match self {
            Self::TerminalKawaseOnly => 0xD101,
            Self::LegacyUp2AndFragment => 0xD102,
            Self::TerminalUp2AndFragment => 0xD103,
            Self::MaterialOnly => 0xD104,
            Self::MaterialAndComposite => 0xD105,
            Self::TerminalKawaseQ1Only => 0xD106,
            Self::TerminalKawaseRawBlueBits => 0xD107,
            Self::TerminalKawaseRawRedBits => 0xD110,
            Self::TerminalKawaseRawGreenBits => 0xD111,
            Self::TerminalKawaseQ1BlueBits => 0xD108,
            Self::TerminalKawaseQ1RedBits => 0xD112,
            Self::TerminalKawaseQ1GreenBits => 0xD113,
            Self::LegacyCanonicalUp2 => 0xD109,
            Self::MaterialOnlyQ2 => 0xD10A,
            Self::MaterialRawBlueBits => 0xD10E,
            Self::MaterialRawRedBits => 0xD114,
            Self::MaterialRawGreenBits => 0xD115,
            Self::MaterialQ2BlueBits => 0xD10F,
            Self::MaterialQ2RedBits => 0xD116,
            Self::MaterialQ2GreenBits => 0xD117,
            Self::TerminalQ1Only => 0xD10B,
            Self::TerminalQ2Only => 0xD10C,
            Self::TerminalQ1Q2 => 0xD10D,
            Self::CanonicalMaterial => 0xD118,
            Self::CanonicalTerminalQ1Capture => 0xD119,
            Self::CanonicalTerminalQ2Capture => 0xD11A,
            Self::CanonicalNoiseField => 0xD11B,
            Self::CanonicalTerminalQ1Q2 => 0xD11C,
        }
    }

    fn source(self) -> String {
        match self {
            Self::TerminalKawaseOnly => DIAGNOSTIC_KAWASE_ONLY_FRAGMENT_SHADER.to_owned(),
            Self::TerminalKawaseQ1Only => diagnostic_kawase_only_shader(true, false),
            Self::TerminalKawaseRawBlueBits => diagnostic_kawase_only_shader(false, true),
            Self::TerminalKawaseRawRedBits => {
                diagnostic_kawase_only_channel_bits_shader(false, Some("r"))
            }
            Self::TerminalKawaseRawGreenBits => {
                diagnostic_kawase_only_channel_bits_shader(false, Some("g"))
            }
            Self::TerminalKawaseQ1BlueBits => diagnostic_kawase_only_shader(true, true),
            Self::TerminalKawaseQ1RedBits => {
                diagnostic_kawase_only_channel_bits_shader(true, Some("r"))
            }
            Self::TerminalKawaseQ1GreenBits => {
                diagnostic_kawase_only_channel_bits_shader(true, Some("g"))
            }
            Self::LegacyCanonicalUp2 => diagnostic_legacy_up2_canonical_shader(),
            Self::CanonicalMaterial => super::shaders::diagnostic_canonical_material_shader(),
            Self::LegacyUp2AndFragment => DIAGNOSTIC_LEGACY_UP2_FRAGMENT_SHADER.to_owned(),
            Self::TerminalUp2AndFragment => {
                DIAGNOSTIC_TERMINAL_UP2_FRAGMENT_STAGE_SHADER.to_owned()
            }
            Self::MaterialOnly => FRAGMENT_STAGE_FRAGMENT_SHADER.to_owned(),
            Self::MaterialOnlyQ2 => diagnostic_fragment_stage_q2_shader(),
            Self::MaterialRawBlueBits => {
                diagnostic_fragment_stage_boundary_probe_shader(false, "b")
            }
            Self::MaterialRawRedBits => diagnostic_fragment_stage_boundary_probe_shader(false, "r"),
            Self::MaterialRawGreenBits => {
                diagnostic_fragment_stage_boundary_probe_shader(false, "g")
            }
            Self::MaterialQ2BlueBits => diagnostic_fragment_stage_boundary_probe_shader(true, "b"),
            Self::MaterialQ2RedBits => diagnostic_fragment_stage_boundary_probe_shader(true, "r"),
            Self::MaterialQ2GreenBits => diagnostic_fragment_stage_boundary_probe_shader(true, "g"),
            Self::MaterialAndComposite => DIAGNOSTIC_MATERIAL_COMPOSITE_FRAGMENT_SHADER.to_owned(),
            Self::TerminalQ1Only => diagnostic_terminal_shader_with_virtual_boundaries(true, false),
            Self::TerminalQ2Only => diagnostic_terminal_shader_with_virtual_boundaries(false, true),
            Self::TerminalQ1Q2 => diagnostic_terminal_shader_with_virtual_boundaries(true, true),
            Self::CanonicalTerminalQ1Q2 => {
                super::shaders::diagnostic_canonical_terminal_shader_with_virtual_boundaries(
                    true, true,
                )
            }
            Self::CanonicalTerminalQ1Capture => {
                super::shaders::diagnostic_canonical_terminal_q1_capture_shader()
            }
            Self::CanonicalTerminalQ2Capture => {
                super::shaders::diagnostic_canonical_terminal_q2_capture_shader()
            }
            Self::CanonicalNoiseField => super::shaders::diagnostic_canonical_noise_field_shader(),
        }
    }

    fn vertex_source(self) -> &'static str {
        match self {
            Self::MaterialAndComposite => DIAGNOSTIC_MATERIAL_COMPOSITE_VERTEX_SHADER,
            _ => blur::DUAL_KAWASE_VERTEX_SHADER,
        }
    }
}

/// Opacity for a framebuffer composite. An instance-supplied composite opacity
/// replaces the visual group's presentation opacity; otherwise the group's
/// opacity applies.
pub(super) fn composite_presentation_opacity(
    composite_opacity: Option<f32>,
    visual_group_opacity: impl FnOnce() -> f32,
) -> f32 {
    match composite_opacity {
        Some(opacity) => opacity.clamp(0.0, 1.0),
        None => visual_group_opacity(),
    }
}

pub(super) fn effect_pass_blend_mode(
    kind: RenderPassKind,
    output_is_framebuffer: bool,
    alpha_mode: EffectAlphaMode,
    presentation_opacity: f32,
    coverage_enabled: bool,
) -> EffectPassBlendMode {
    if output_is_framebuffer
        && matches!(
            kind,
            RenderPassKind::Composite | RenderPassKind::OutputPostProcess
        )
        && (coverage_enabled
            || alpha_mode == EffectAlphaMode::Preserve
            || presentation_opacity < 1.0)
    {
        EffectPassBlendMode::PremultipliedSourceOver
    } else {
        EffectPassBlendMode::Replace
    }
}

pub(crate) fn establish_effect_pass_blend_state(gl: &glow::Context, mode: EffectPassBlendMode) {
    unsafe {
        match mode {
            EffectPassBlendMode::Replace => gl.disable(glow::BLEND),
            EffectPassBlendMode::PremultipliedSourceOver => {
                gl.enable(glow::BLEND);
                gl.blend_func_separate(
                    glow::ONE,
                    glow::ONE_MINUS_SRC_ALPHA,
                    glow::ONE,
                    glow::ONE_MINUS_SRC_ALPHA,
                );
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct FullscreenTextureLayout {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) origin: oblivion_one::effects::GraphTextureOrigin,
}

impl From<&oblivion_one::effects::GraphTexturePlan> for FullscreenTextureLayout {
    fn from(plan: &oblivion_one::effects::GraphTexturePlan) -> Self {
        Self {
            width: plan.width,
            height: plan.height,
            origin: plan.origin,
        }
    }
}

/// Program authority is confined to one sequential backdrop build.
/// Texture realization, attachment, release and timing queries do not
/// select programs. Standalone graph passes never inherit this state.
#[derive(Default)]
pub(super) struct KawaseChainState {
    program: Option<GlProgram>,
    fixed_state_established: bool,
    uniforms: Option<KawaseUniformValues>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KawaseUniformValues {
    target_flip: bool,
    input_flip: bool,
    texel: [u32; 2],
    radius: u32,
    output_size: Option<[u32; 2]>,
}

impl KawaseUniformValues {
    // Uniform values are exact IEEE bits, not approximate comparisons.
    fn writes_since(self, previous: Option<Self>) -> [bool; 6] {
        [
            previous.is_none_or(|p| p.target_flip != self.target_flip),
            previous.is_none_or(|p| p.input_flip != self.input_flip),
            previous.is_none(), // sampler is always texture unit zero
            previous.is_none_or(|p| p.texel != self.texel),
            previous.is_none_or(|p| p.radius != self.radius),
            self.output_size.is_some()
                && previous.is_none_or(|p| p.output_size != self.output_size),
        ]
    }
}

impl KawaseChainState {
    fn needs_program(&mut self, program: GlProgram) -> bool {
        if self.program == Some(program) {
            false
        } else {
            self.program = Some(program);
            self.uniforms = None;
            true
        }
    }

    fn take_fixed_state(&mut self) -> bool {
        !std::mem::replace(&mut self.fixed_state_established, true)
    }

    fn uniform_writes(&mut self, values: KawaseUniformValues) -> [bool; 6] {
        values.writes_since(self.uniforms.replace(values))
    }

    pub(super) fn finish(&self, gl: &glow::Context) {
        if self.fixed_state_established {
            unsafe {
                gl.bind_vertex_array(None);
                gl.bind_texture(glow::TEXTURE_2D, None);
            }
        }
    }
}

pub(super) enum KawasePassBoundary<'a> {
    Restore(EffectFramebufferTarget),
    SharedChain(&'a mut KawaseChainState),
}

/// Exact ordinary downsample shader identity, shared by execution and P14.
pub(super) fn ordinary_downsample_variant(
    graph: &CompiledFrameGraph,
    pass: &CompiledRenderPass,
) -> u8 {
    let first_downsample = pass.kind == RenderPassKind::DualKawaseDownsample
        && graph
            .passes
            .iter()
            .find(|candidate| {
                candidate.kind == RenderPassKind::DualKawaseDownsample
                    && candidate.instance == pass.instance
            })
            .is_some_and(|candidate| candidate.id == pass.id);
    let input_is_linear = pass
        .inputs
        .first()
        .and_then(|input| graph.textures.iter().find(|texture| texture.id == *input))
        .is_some_and(|texture| {
            texture.working_space == oblivion_one::effects::EffectWorkingSpace::LinearSrgb
        });
    u8::from(!first_downsample || input_is_linear)
}

/// Shared fullscreen Kawase draw primitive. Ordinary graph passes translate
/// their plans into this texture-only input; frame-shared builds provide the
/// same texture metadata without a graph pass or an effect instance owner.
#[allow(clippy::too_many_arguments)]
pub(super) fn execute_kawase_texture_stage(
    renderer: &mut EffectExecutionContext<'_>,
    input_texture: glow::Texture,
    input_layout: FullscreenTextureLayout,
    output_texture: &PooledEffectTexture,
    output_layout: FullscreenTextureLayout,
    kind: RenderPassKind,
    blur_radius: f32,
    shader_variant: u8,
    framebuffer_origin: OutputFramebufferOrigin,
    damage: Option<(&EffectRegion, &oblivion_one::effects::GraphTexturePlan)>,
    mut boundary: KawasePassBoundary<'_>,
) -> RendererResult<()> {
    let module = match kind {
        RenderPassKind::DualKawaseDownsample => {
            oblivion_one::effects::INTERNAL_EFFECT_SHADER_MODULE_DOWNSAMPLE
        }
        RenderPassKind::DualKawaseUpsample => {
            oblivion_one::effects::INTERNAL_EFFECT_SHADER_MODULE_UPSAMPLE
        }
        RenderPassKind::GaussianDownsample
        | RenderPassKind::GaussianHorizontal
        | RenderPassKind::GaussianVertical => {
            oblivion_one::effects::INTERNAL_EFFECT_SHADER_MODULE_GAUSSIAN
        }
        _ => return Err(io::Error::other("fullscreen Kawase stage has invalid kind").into()),
    };
    let module = ShaderModuleId::new(module)
        .ok_or_else(|| io::Error::other("fullscreen Kawase shader id is zero"))?;
    let shader_key = ShaderProgramKey::new(
        module,
        u64::from(shader_variant),
        oblivion_one::effects::EffectWorkingSpace::LinearSrgb,
    );
    if module.get() == oblivion_one::effects::INTERNAL_EFFECT_SHADER_MODULE_GAUSSIAN {
        // Gaussian programs are built on first use, not prewarmed with the
        // builtins, so a session that never blurs this way compiles none.
        let variant = GaussianVariant::from_key(u64::from(shader_variant))
            .ok_or_else(|| io::Error::other("Gaussian shader variant is unknown"))?;
        renderer.runtime.effect_shaders.get_or_compile(
            renderer.gl,
            shader_key,
            blur::DUAL_KAWASE_VERTEX_SHADER,
            variant.fragment(),
        )?;
    }
    let (program, locations) = renderer
        .runtime
        .effect_shaders
        .lookup_kawase(renderer.gl, shader_key)?;
    let (vertex_array, _) = renderer.ensure_effect_quad()?;
    let shared_chain = matches!(&boundary, KawasePassBoundary::SharedChain(_));
    let _canonical_dither_restore = canonical_offscreen_dither_restore(
        renderer.gl,
        renderer.runtime.canonical_blur_semantics_policy,
        true,
    );
    renderer
        .runtime
        .effect_resources
        .bind_render_target(renderer.gl, output_texture)?;
    #[cfg(test)]
    let _dither_restore = establish_test_offscreen_dither_state(renderer.gl);
    let establish_fixed_state = match &mut boundary {
        KawasePassBoundary::Restore(_) => true,
        KawasePassBoundary::SharedChain(state) => {
            debug_assert!(damage.is_none(), "shared chain owns full-target draws");
            state.take_fixed_state()
        }
    };
    if establish_fixed_state {
        establish_effect_pass_blend_state(renderer.gl, EffectPassBlendMode::Replace);
    }
    let target_flip_y = effect_target_requires_logical_y_flip(false, framebuffer_origin);
    let input_flip_y = effect_input_requires_sample_y_flip(input_layout.origin);
    unsafe {
        renderer.gl.viewport(
            0,
            0,
            output_layout.width as i32,
            output_layout.height as i32,
        );
        let select_program = match &mut boundary {
            KawasePassBoundary::Restore(_) => true,
            KawasePassBoundary::SharedChain(state) => state.needs_program(program),
        };
        if select_program {
            renderer.gl.use_program(Some(program));
        }
        let texel = [
            1.0 / input_layout.width.max(1) as f32,
            1.0 / input_layout.height.max(1) as f32,
        ];
        let output_size =
            (kind == RenderPassKind::DualKawaseUpsample && shader_variant == 1).then(|| {
                [
                    output_layout.width.max(1) as f32,
                    output_layout.height.max(1) as f32,
                ]
            });
        let values = KawaseUniformValues {
            target_flip: target_flip_y,
            input_flip: input_flip_y,
            texel: texel.map(f32::to_bits),
            radius: blur_radius.to_bits(),
            output_size: output_size.map(|size| size.map(f32::to_bits)),
        };
        let writes = match &mut boundary {
            KawasePassBoundary::Restore(_) => values.writes_since(None),
            KawasePassBoundary::SharedChain(state) => state.uniform_writes(values),
        };
        if writes[0]
            && let Some(location) = locations.target_flip_y
        {
            renderer
                .gl
                .uniform_1_i32(Some(&location), i32::from(target_flip_y));
        }
        if writes[1]
            && let Some(location) = locations.input_flip_y
        {
            renderer
                .gl
                .uniform_1_i32(Some(&location), i32::from(input_flip_y));
        }
        if establish_fixed_state {
            renderer.gl.active_texture(glow::TEXTURE0);
        }
        renderer
            .gl
            .bind_texture(glow::TEXTURE_2D, Some(input_texture));
        if writes[2]
            && let Some(location) = locations.input
        {
            renderer.gl.uniform_1_i32(Some(&location), 0);
        }
        if writes[3]
            && let Some(location) = locations.texel_size
        {
            renderer
                .gl
                .uniform_2_f32(Some(&location), texel[0], texel[1]);
        }
        if writes[4]
            && let Some(location) = locations.blur_radius
        {
            renderer.gl.uniform_1_f32(Some(&location), blur_radius);
        }
        if writes[5]
            && let Some(size) = output_size
            && let Some(location) = locations.output_size
        {
            renderer.gl.uniform_2_f32(Some(&location), size[0], size[1]);
        }
        if establish_fixed_state {
            renderer.gl.bind_vertex_array(Some(vertex_array));
        }
        if let Some((damage, output_plan)) = damage {
            draw_damage_scissors(renderer.gl, damage, output_plan, framebuffer_origin, None);
        } else {
            if establish_fixed_state {
                renderer.gl.disable(glow::SCISSOR_TEST);
            }
            renderer.gl.draw_arrays(glow::TRIANGLES, 0, 6);
        }
        if !shared_chain {
            renderer.gl.bind_vertex_array(None);
        }
        // Resource realization can bind a newly allocated texture between
        // stages; never cache input bindings across that boundary.
        renderer.gl.bind_texture(glow::TEXTURE_2D, None);
    }
    // Establishing composition replaces both framebuffer bindings and restores
    // viewport, scissor and blend state; no intermediate default FBO is needed.
    // A standalone graph pass restores the scene; the sequential shared
    // backdrop chain owns this boundary and restores once after the chain.
    if let KawasePassBoundary::Restore(target) = boundary {
        renderer.establish_effect_composition_state(target);
    }
    Ok(())
}

pub(super) fn capture_blend_mode() -> EffectPassBlendMode {
    EffectPassBlendMode::PremultipliedSourceOver
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_pass(
    renderer: &mut EffectExecutionContext<'_>,
    graph: &CompiledFrameGraph,
    textures: &rustc_hash::FxHashMap<GraphTextureId, GraphTextureBinding>,
    pass: &CompiledRenderPass,
    targets: EffectExecutionTargets,
    framebuffer_origin: OutputFramebufferOrigin,
    execution_damage: &EffectRegion,
    scene_baseline_authority: SceneBaselineAuthority,
    debug_config: EffectDebugConfig,
    capture_plan: CheckpointCaptureExecutionPlan,
    causal_stability: &CheckpointCausalStabilityPlan,
    host_timing_enabled: bool,
    capture_downsample_fusion: Option<CaptureDownsampleFusion>,
    stats: &mut EffectExecutionStats,
) -> RendererResult<Option<ReplayCaptureExecutionDetail>> {
    match pass.kind {
        RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture => {
            let replay_execution = execute_capture(
                renderer,
                graph,
                textures,
                pass,
                targets,
                framebuffer_origin,
                execution_damage,
                scene_baseline_authority,
                debug_config,
                capture_plan,
                causal_stability,
                host_timing_enabled,
                capture_downsample_fusion.filter(|fusion| fusion.capture_pass == pass.id),
                stats,
            )?;
            stats.scene_captures = stats.scene_captures.saturating_add(1);
            return Ok(replay_execution);
        }
        RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample => {
            if capture_downsample_fusion.is_some_and(|fusion| {
                fusion.consumer_pass == pass.id
                    && pass.inputs.as_slice() != [fusion.capture_texture]
            }) {
                return Err(
                    io::Error::other("fused downsample input changed after planning").into(),
                );
            }
            let fused_downsample = capture_downsample_fusion.filter(|fusion| {
                fusion.consumer_pass == pass.id
                    && pass.inputs.as_slice() == [fusion.capture_texture]
            });
            let downsample_variant = ordinary_downsample_variant(graph, pass);
            let fragment = match pass.kind {
                RenderPassKind::DualKawaseDownsample if fused_downsample.is_some() => {
                    blur::DUAL_KAWASE_DOWNSAMPLE_FUSED_CAPTURE_SHADER
                }
                RenderPassKind::DualKawaseDownsample if downsample_variant == 0 => {
                    blur::DUAL_KAWASE_DOWNSAMPLE_SHADER
                }
                RenderPassKind::DualKawaseDownsample => blur::DUAL_KAWASE_DOWNSAMPLE_LINEAR_SHADER,
                RenderPassKind::DualKawaseUpsample => blur::DUAL_KAWASE_UPSAMPLE_SHADER,
                _ => unreachable!(),
            };
            execute_fullscreen_pass(
                renderer,
                graph,
                textures,
                pass,
                targets,
                fragment,
                framebuffer_origin,
                true,
                execution_damage,
                fused_downsample,
            )?;
            match pass.kind {
                RenderPassKind::DualKawaseDownsample => {
                    stats.blur_downsamples = stats.blur_downsamples.saturating_add(1)
                }
                RenderPassKind::DualKawaseUpsample => {
                    stats.blur_upsamples = stats.blur_upsamples.saturating_add(1)
                }
                _ => unreachable!(),
            }
        }
        RenderPassKind::GaussianDownsample
        | RenderPassKind::GaussianHorizontal
        | RenderPassKind::GaussianVertical => {
            execute_gaussian_pass(
                renderer,
                graph,
                textures,
                pass,
                targets,
                framebuffer_origin,
                execution_damage,
            )?;
            stats.blur_downsamples = stats
                .blur_downsamples
                .saturating_add(usize::from(pass.kind == RenderPassKind::GaussianDownsample));
            stats.blur_upsamples = stats
                .blur_upsamples
                .saturating_add(usize::from(pass.kind != RenderPassKind::GaussianDownsample));
        }
        RenderPassKind::NormalizeInput => {
            execute_fullscreen_pass(
                renderer,
                graph,
                textures,
                pass,
                targets,
                NORMALIZE_FRAGMENT_SHADER,
                framebuffer_origin,
                false,
                execution_damage,
                None,
            )?;
        }
        RenderPassKind::Fragment | RenderPassKind::Blend | RenderPassKind::Mask => {
            let Some(stage) = pass.stage.as_ref() else {
                return Err(io::Error::other("effect stage has no lowering metadata").into());
            };
            let (module, fragment) = match stage {
                EffectNodeKind::Mask(_) => (
                    INTERNAL_EFFECT_SHADER_MODULE_MASK,
                    MASK_STAGE_FRAGMENT_SHADER,
                ),
                EffectNodeKind::Blend(_) => (
                    INTERNAL_EFFECT_SHADER_MODULE_BLEND,
                    BLEND_STAGE_FRAGMENT_SHADER,
                ),
                EffectNodeKind::CustomFragment(spec) => (spec.shader.get(), ""),
                EffectNodeKind::ColorMatrix(_)
                | EffectNodeKind::Tint(_)
                | EffectNodeKind::Noise(_) => (
                    INTERNAL_EFFECT_SHADER_MODULE_FRAGMENT,
                    FRAGMENT_STAGE_FRAGMENT_SHADER,
                ),
                EffectNodeKind::Source(_)
                | EffectNodeKind::DualKawaseBlur(_)
                | EffectNodeKind::GaussianBlur(_) => {
                    return Err(io::Error::other("invalid effect stage kind").into());
                }
            };
            execute_fullscreen_stage(
                renderer,
                graph,
                textures,
                pass,
                targets,
                stage,
                fragment,
                module,
                framebuffer_origin,
                execution_damage,
            )?;
        }
        RenderPassKind::Composite | RenderPassKind::OutputPostProcess => {
            let fragment_shader = if pass.terminal_kawase.is_some() {
                match renderer.runtime.canonical_blur_semantics_policy {
                    CanonicalBlurSemanticsPolicy::Legacy => {
                        TERMINAL_KAWASE_COMPOSITE_FRAGMENT_SHADER
                    }
                    CanonicalBlurSemanticsPolicy::Canonical => {
                        TERMINAL_KAWASE_COMPOSITE_CANONICAL_FRAGMENT_SHADER
                    }
                }
            } else {
                COMPOSITE_FRAGMENT_SHADER
            };
            execute_fullscreen_pass(
                renderer,
                graph,
                textures,
                pass,
                targets,
                fragment_shader,
                framebuffer_origin,
                false,
                execution_damage,
                None,
            )?;
            stats.composites = stats.composites.saturating_add(1);
        }
    }
    Ok(None)
}

/// Runs one pass of a Gaussian blur chain through the shared Kawase draw
/// primitive. The sigma is in texels of the pass input; the reduction passes
/// carry none.
fn execute_gaussian_pass(
    renderer: &mut EffectExecutionContext<'_>,
    graph: &CompiledFrameGraph,
    textures: &rustc_hash::FxHashMap<GraphTextureId, GraphTextureBinding>,
    pass: &CompiledRenderPass,
    targets: EffectExecutionTargets,
    framebuffer_origin: OutputFramebufferOrigin,
    execution_damage: &EffectRegion,
) -> RendererResult<()> {
    let input = pass
        .inputs
        .first()
        .copied()
        .ok_or_else(|| io::Error::other("Gaussian pass has no input texture"))?;
    let output = pass
        .output
        .ok_or_else(|| io::Error::other("Gaussian pass has no output target"))?;
    let input_plan = graph_texture(graph, input)?;
    let output_plan = graph_texture(graph, output)?;
    let input_binding = textures
        .get(&input)
        .ok_or_else(|| io::Error::other("Gaussian input texture is not realized"))?;
    let input_texture = renderer
        .runtime
        .effect_resources
        .texture(input_binding)
        .ok_or_else(|| io::Error::other("Gaussian input texture is not realized"))?;
    let output_binding = textures
        .get(&output)
        .ok_or_else(|| io::Error::other("Gaussian output texture is not allocated"))?;
    // Only the first pass of a chain can see a texture that is not yet linear.
    let input_is_linear =
        input_plan.working_space == oblivion_one::effects::EffectWorkingSpace::LinearSrgb;
    let variant = match (pass.kind, input_is_linear) {
        (RenderPassKind::GaussianDownsample, true) => GaussianVariant::ReduceLinear,
        (RenderPassKind::GaussianDownsample, false) => GaussianVariant::ReduceSrgb,
        (RenderPassKind::GaussianHorizontal, true) => GaussianVariant::HorizontalLinear,
        (RenderPassKind::GaussianHorizontal, false) => GaussianVariant::HorizontalSrgb,
        (RenderPassKind::GaussianVertical, true) => GaussianVariant::Vertical,
        (RenderPassKind::GaussianVertical, false) => {
            return Err(io::Error::other("vertical Gaussian input must be linear").into());
        }
        _ => return Err(io::Error::other("not a Gaussian pass").into()),
    };
    execute_kawase_texture_stage(
        renderer,
        input_texture,
        FullscreenTextureLayout::from(input_plan),
        output_binding,
        FullscreenTextureLayout::from(output_plan),
        pass.kind,
        pass.blur_radius.unwrap_or(1.0),
        variant.key() as u8,
        framebuffer_origin,
        Some((execution_damage, output_plan)),
        KawasePassBoundary::Restore(targets.composition_draw),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_fullscreen_stage(
    renderer: &mut EffectExecutionContext<'_>,
    graph: &CompiledFrameGraph,
    textures: &rustc_hash::FxHashMap<GraphTextureId, GraphTextureBinding>,
    pass: &CompiledRenderPass,
    targets: EffectExecutionTargets,
    stage: &EffectNodeKind,
    fragment_shader: &str,
    module: u64,
    framebuffer_origin: OutputFramebufferOrigin,
    execution_damage: &EffectRegion,
) -> RendererResult<()> {
    let input = pass
        .inputs
        .first()
        .copied()
        .ok_or_else(|| io::Error::other("effect stage has no input"))?;
    let input_texture = textures
        .get(&input)
        .and_then(|texture| renderer.runtime.effect_resources.texture(texture))
        .ok_or_else(|| io::Error::other("effect stage input is not realized"))?;
    let output = pass
        .output
        .ok_or_else(|| io::Error::other("effect stage has no output"))?;
    let input_plan = graph_texture(graph, input)?;
    let output_plan = graph_texture(graph, output)?;
    let output_texture = textures
        .get(&output)
        .ok_or_else(|| io::Error::other("effect stage output is not realized"))?;
    let built_in_fragment = module == INTERNAL_EFFECT_SHADER_MODULE_FRAGMENT
        && matches!(
            stage,
            EffectNodeKind::ColorMatrix(_) | EffectNodeKind::Tint(_) | EffectNodeKind::Noise(_)
        )
        && !pass
            .fused_stages
            .iter()
            .any(|fused| matches!(fused, EffectNodeKind::CustomFragment(_)));
    let contains_noise = std::iter::once(stage)
        .chain(pass.fused_stages.iter())
        .any(|stage| matches!(stage, EffectNodeKind::Noise(_)));
    let fragment_variant = fragment_shader_variant(
        renderer.runtime.canonical_blur_semantics_policy,
        built_in_fragment,
        contains_noise,
    );
    let _canonical_dither_restore = canonical_offscreen_dither_restore(
        renderer.gl,
        renderer.runtime.canonical_blur_semantics_policy,
        output_plan.source != GraphTextureSource::Output,
    );
    renderer
        .runtime
        .effect_resources
        .bind_render_target(renderer.gl, output_texture)?;
    #[cfg(test)]
    let _dither_restore = establish_test_offscreen_dither_state(renderer.gl);
    let module = ShaderModuleId::new(module)
        .ok_or_else(|| io::Error::other("effect stage shader id is zero"))?;
    let shader_key = ShaderProgramKey::new(
        module,
        fragment_variant,
        oblivion_one::effects::EffectWorkingSpace::LinearSrgb,
    );
    let program = renderer.runtime.effect_shaders.lookup(shader_key)?;
    if fragment_variant == 1 {
        for name in [
            "u_effect_target_flip_y",
            "u_effect_output_size",
            "u_effect_input_domain",
            "u_effect_output_domain",
        ] {
            if uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                name,
            )
            .is_none()
            {
                return Err(io::Error::other(format!(
                    "canonical Fragment shader is missing uniform {name}"
                ))
                .into());
            }
        }
    }
    let (vertex_array, _) = renderer.ensure_effect_quad()?;
    let target_flip_y = effect_target_requires_logical_y_flip(false, framebuffer_origin);
    let input_flip_y = effect_input_requires_sample_y_flip(input_plan.origin);
    establish_effect_pass_blend_state(renderer.gl, EffectPassBlendMode::Replace);
    unsafe {
        renderer
            .gl
            .viewport(0, 0, output_plan.width as i32, output_plan.height as i32);
        renderer.gl.use_program(Some(program));
        if let Some(location) = uniform_location(
            &mut renderer.runtime.effect_shaders,
            renderer.gl,
            shader_key,
            program,
            "u_effect_target_flip_y",
        ) {
            renderer
                .gl
                .uniform_1_i32(Some(&location), i32::from(target_flip_y));
        }
        if fragment_variant == 1 {
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_output_size",
            ) {
                renderer.gl.uniform_2_f32(
                    Some(&location),
                    output_plan.width.max(1) as f32,
                    output_plan.height.max(1) as f32,
                );
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_input_domain",
            ) {
                renderer.gl.uniform_4_f32(
                    Some(&location),
                    input_plan.domain.x as f32,
                    input_plan.domain.y as f32,
                    input_plan.domain.width.max(1) as f32,
                    input_plan.domain.height.max(1) as f32,
                );
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_output_domain",
            ) {
                renderer.gl.uniform_4_f32(
                    Some(&location),
                    output_plan.domain.x as f32,
                    output_plan.domain.y as f32,
                    output_plan.domain.width.max(1) as f32,
                    output_plan.domain.height.max(1) as f32,
                );
            }
        }
        if matches!(stage, EffectNodeKind::CustomFragment(_))
            && let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_typhon_input_flip_y",
            )
        {
            renderer
                .gl
                .uniform_1_i32(Some(&location), i32::from(input_flip_y));
        }
        if let Some(location) = uniform_location(
            &mut renderer.runtime.effect_shaders,
            renderer.gl,
            shader_key,
            program,
            "u_effect_input_flip_y",
        ) {
            renderer
                .gl
                .uniform_1_i32(Some(&location), i32::from(input_flip_y));
        }
        renderer.gl.active_texture(glow::TEXTURE0);
        renderer
            .gl
            .bind_texture(glow::TEXTURE_2D, Some(input_texture));
        if let Some(location) = uniform_location(
            &mut renderer.runtime.effect_shaders,
            renderer.gl,
            shader_key,
            program,
            "u_effect_input",
        ) {
            renderer.gl.uniform_1_i32(Some(&location), 0);
        }
        for (unit, input_id) in pass.inputs.iter().copied().enumerate().skip(1) {
            let texture = textures
                .get(&input_id)
                .and_then(|texture| renderer.runtime.effect_resources.texture(texture))
                .ok_or_else(|| io::Error::other("secondary effect input is not realized"))?;
            let unit =
                u32::try_from(unit).map_err(|_| io::Error::other("too many effect inputs"))?;
            renderer.gl.active_texture(glow::TEXTURE0 + unit);
            renderer.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            let name = if unit == 1 {
                "u_effect_input_secondary"
            } else {
                "u_effect_input_aux"
            };
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                name,
            ) {
                renderer.gl.uniform_1_i32(Some(&location), unit as i32);
            }
            if matches!(stage, EffectNodeKind::CustomFragment(_)) {
                let aux_index = unit.saturating_sub(1);
                let aux_name = format!("u_typhon_aux{aux_index}");
                if let Some(location) = uniform_location(
                    &mut renderer.runtime.effect_shaders,
                    renderer.gl,
                    shader_key,
                    program,
                    &aux_name,
                ) {
                    renderer.gl.uniform_1_i32(Some(&location), unit as i32);
                }
            }
        }
        if matches!(stage, EffectNodeKind::CustomFragment(_))
            && let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_typhon_aux_count",
            )
        {
            renderer.gl.uniform_1_i32(
                Some(&location),
                pass.inputs.len().saturating_sub(1).min(8) as i32,
            );
        }
        if let Some(location) = uniform_location(
            &mut renderer.runtime.effect_shaders,
            renderer.gl,
            shader_key,
            program,
            "u_effect_decode_srgb",
        ) {
            renderer.gl.uniform_1_i32(
                Some(&location),
                i32::from(pass.color_conversion == EffectColorConversion::DecodeSrgbToLinear),
            );
        }
        if let Some(location) = uniform_location(
            &mut renderer.runtime.effect_shaders,
            renderer.gl,
            shader_key,
            program,
            "u_effect_encode_srgb",
        ) {
            renderer.gl.uniform_1_i32(
                Some(&location),
                i32::from(pass.color_conversion == EffectColorConversion::EncodeLinearToSrgb),
            );
        }
        set_stage_uniforms(
            &mut renderer.runtime.effect_shaders,
            renderer.gl,
            shader_key,
            program,
            stage,
            StageUniformContext {
                parameters: &pass.parameter_block,
                input_plan,
                output_size: trusted_effect_output_size(
                    renderer.scene.current_size,
                    (output_plan.width, output_plan.height),
                ),
                output_scale: renderer.runtime.effect_output_scale,
                effect_time_seconds: renderer.runtime.effect_time_seconds,
                effect_delta_seconds: renderer.runtime.effect_delta_seconds,
                color_conversion: pass.color_conversion,
                fused_stages: &pass.fused_stages,
            },
        );
        renderer.gl.bind_vertex_array(Some(vertex_array));
        draw_damage_scissors(
            renderer.gl,
            execution_damage,
            output_plan,
            framebuffer_origin,
            None,
        );
        renderer.gl.bind_vertex_array(None);
        for unit in 0..=pass.inputs.len() {
            let unit = u32::try_from(unit).unwrap_or(u32::MAX);
            if unit == u32::MAX {
                break;
            }
            renderer.gl.active_texture(glow::TEXTURE0 + unit);
            renderer.gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }
    // Establishing composition replaces both framebuffer bindings and restores
    // viewport, scissor and blend state; no intermediate default FBO is needed.
    renderer.establish_effect_composition_state(targets.composition_draw);
    let _ = fragment_shader;
    Ok(())
}

pub(super) fn uniform_location(
    shaders: &mut ShaderProgramCache,
    gl: &glow::Context,
    key: ShaderProgramKey,
    program: glow::NativeProgram,
    name: &str,
) -> Option<glow::UniformLocation> {
    shaders.uniform_location(gl, key, program, name)
}

struct StageUniformContext<'a> {
    parameters: &'a oblivion_one::effects::EffectParameterBlock,
    input_plan: &'a oblivion_one::effects::GraphTexturePlan,
    output_size: (f32, f32),
    output_scale: f32,
    effect_time_seconds: f32,
    effect_delta_seconds: f32,
    color_conversion: EffectColorConversion,
    fused_stages: &'a [EffectNodeKind],
}

fn set_stage_uniforms(
    shaders: &mut ShaderProgramCache,
    gl: &glow::Context,
    shader_key: ShaderProgramKey,
    program: glow::NativeProgram,
    stage: &EffectNodeKind,
    context: StageUniformContext<'_>,
) {
    let StageUniformContext {
        parameters,
        input_plan,
        output_size,
        output_scale,
        effect_time_seconds,
        effect_delta_seconds,
        color_conversion,
        fused_stages,
    } = context;
    unsafe {
        if matches!(
            stage,
            EffectNodeKind::ColorMatrix(_) | EffectNodeKind::Tint(_) | EffectNodeKind::Noise(_)
        ) {
            set_identity_color_matrix(shaders, gl, shader_key, program);
            if let Some(location) =
                uniform_location(shaders, gl, shader_key, program, "u_effect_tint_color")
            {
                gl.uniform_4_f32(Some(&location), 1.0, 1.0, 1.0, 1.0);
            }
            if let Some(location) =
                uniform_location(shaders, gl, shader_key, program, "u_effect_tint_amount")
            {
                gl.uniform_1_f32(Some(&location), 0.0);
            }
            if let Some(location) =
                uniform_location(shaders, gl, shader_key, program, "u_effect_noise_amount")
            {
                gl.uniform_1_f32(Some(&location), 0.0);
            }
            for stage in std::iter::once(stage).chain(fused_stages.iter()) {
                match stage {
                    EffectNodeKind::ColorMatrix(spec) => {
                        if let Some(location) = uniform_location(
                            shaders,
                            gl,
                            shader_key,
                            program,
                            "u_effect_color_matrix",
                        ) {
                            gl.uniform_matrix_4_f32_slice(Some(&location), false, &spec.matrix);
                        }
                        if let Some(location) = uniform_location(
                            shaders,
                            gl,
                            shader_key,
                            program,
                            "u_effect_color_bias",
                        ) {
                            gl.uniform_4_f32(
                                Some(&location),
                                spec.bias[0],
                                spec.bias[1],
                                spec.bias[2],
                                spec.bias[3],
                            );
                        }
                    }
                    EffectNodeKind::Tint(spec) => {
                        if let Some(location) = uniform_location(
                            shaders,
                            gl,
                            shader_key,
                            program,
                            "u_effect_tint_color",
                        ) {
                            gl.uniform_4_f32(
                                Some(&location),
                                spec.color[0],
                                spec.color[1],
                                spec.color[2],
                                spec.color[3],
                            );
                        }
                        if let Some(location) = uniform_location(
                            shaders,
                            gl,
                            shader_key,
                            program,
                            "u_effect_tint_amount",
                        ) {
                            gl.uniform_1_f32(Some(&location), spec.amount);
                        }
                    }
                    EffectNodeKind::Noise(spec) => {
                        if let Some(location) = uniform_location(
                            shaders,
                            gl,
                            shader_key,
                            program,
                            "u_effect_noise_amount",
                        ) {
                            gl.uniform_1_f32(Some(&location), spec.amount);
                        }
                    }
                    _ => {}
                }
            }
            return;
        }
        match stage {
            EffectNodeKind::ColorMatrix(spec) => {
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_effect_color_matrix")
                {
                    gl.uniform_matrix_4_f32_slice(Some(&location), false, &spec.matrix);
                }
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_effect_color_bias")
                {
                    gl.uniform_4_f32(
                        Some(&location),
                        spec.bias[0],
                        spec.bias[1],
                        spec.bias[2],
                        spec.bias[3],
                    );
                }
            }
            EffectNodeKind::Tint(spec) => {
                set_identity_color_matrix(shaders, gl, shader_key, program);
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_effect_tint_color")
                {
                    gl.uniform_4_f32(
                        Some(&location),
                        spec.color[0],
                        spec.color[1],
                        spec.color[2],
                        spec.color[3],
                    );
                }
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_effect_tint_amount")
                {
                    gl.uniform_1_f32(Some(&location), spec.amount);
                }
            }
            EffectNodeKind::Noise(spec) => {
                set_identity_color_matrix(shaders, gl, shader_key, program);
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_effect_noise_amount")
                {
                    gl.uniform_1_f32(Some(&location), spec.amount);
                }
            }
            // Gaussian passes run through the Kawase draw primitive and set
            // their own uniforms there.
            EffectNodeKind::GaussianBlur(_) => {}
            EffectNodeKind::Mask(spec) => {
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_effect_inverted")
                {
                    gl.uniform_1_i32(
                        Some(&location),
                        i32::from(matches!(
                            spec.mode,
                            oblivion_one::effects::MaskMode::InvertedAlpha
                        )),
                    );
                }
            }
            EffectNodeKind::Blend(spec) => {
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_effect_blend_mode")
                {
                    gl.uniform_1_i32(
                        Some(&location),
                        match spec.mode {
                            oblivion_one::effects::BlendMode::SourceOver => 0,
                            oblivion_one::effects::BlendMode::Add => 1,
                            oblivion_one::effects::BlendMode::Multiply => 2,
                            oblivion_one::effects::BlendMode::Screen => 3,
                        },
                    );
                }
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_effect_blend_opacity")
                {
                    gl.uniform_1_f32(Some(&location), spec.opacity);
                }
            }
            EffectNodeKind::CustomFragment(spec) => {
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_typhon_decode_srgb")
                {
                    gl.uniform_1_i32(
                        Some(&location),
                        i32::from(color_conversion == EffectColorConversion::DecodeSrgbToLinear),
                    );
                }
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_typhon_encode_srgb")
                {
                    gl.uniform_1_i32(
                        Some(&location),
                        i32::from(color_conversion == EffectColorConversion::EncodeLinearToSrgb),
                    );
                }
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_typhon_primary")
                {
                    gl.uniform_1_i32(Some(&location), 0);
                }
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_typhon_texture_size")
                {
                    gl.uniform_2_f32(
                        Some(&location),
                        input_plan.width.max(1) as f32,
                        input_plan.height.max(1) as f32,
                    );
                }
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_typhon_content_rect")
                {
                    gl.uniform_4_f32(
                        Some(&location),
                        input_plan.domain.x as f32,
                        input_plan.domain.y as f32,
                        input_plan.domain.width.max(1) as f32,
                        input_plan.domain.height.max(1) as f32,
                    );
                }
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_typhon_output_size")
                {
                    gl.uniform_2_f32(Some(&location), output_size.0, output_size.1);
                }
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_typhon_scale")
                {
                    gl.uniform_1_f32(Some(&location), output_scale);
                }
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_typhon_time")
                {
                    gl.uniform_1_f32(Some(&location), effect_time_seconds);
                }
                if let Some(location) =
                    uniform_location(shaders, gl, shader_key, program, "u_typhon_delta")
                {
                    gl.uniform_1_f32(Some(&location), effect_delta_seconds);
                }
                for binding in &spec.uniforms {
                    let Some(value) = parameters
                        .values()
                        .iter()
                        .find(|value| value.id == binding.parameter)
                        .map(|value| value.value)
                    else {
                        continue;
                    };
                    let Some(location) =
                        uniform_location(shaders, gl, shader_key, program, &binding.shader_name)
                    else {
                        continue;
                    };
                    match value {
                        oblivion_one::effects::EffectUniformValue::Float(value) => {
                            gl.uniform_1_f32(Some(&location), value);
                        }
                        oblivion_one::effects::EffectUniformValue::Vec2(value) => {
                            gl.uniform_2_f32(Some(&location), value[0], value[1]);
                        }
                        oblivion_one::effects::EffectUniformValue::Vec3(value) => {
                            gl.uniform_3_f32(Some(&location), value[0], value[1], value[2]);
                        }
                        oblivion_one::effects::EffectUniformValue::Vec4(value) => {
                            gl.uniform_4_f32(
                                Some(&location),
                                value[0],
                                value[1],
                                value[2],
                                value[3],
                            );
                        }
                        oblivion_one::effects::EffectUniformValue::Int(value) => {
                            gl.uniform_1_i32(Some(&location), value);
                        }
                    }
                }
            }
            EffectNodeKind::Source(_) | EffectNodeKind::DualKawaseBlur(_) => {}
        }
    }
}

pub(super) fn set_identity_color_matrix(
    shaders: &mut ShaderProgramCache,
    gl: &glow::Context,
    shader_key: ShaderProgramKey,
    program: glow::NativeProgram,
) {
    unsafe {
        if let Some(location) =
            uniform_location(shaders, gl, shader_key, program, "u_effect_color_matrix")
        {
            gl.uniform_matrix_4_f32_slice(
                Some(&location),
                false,
                &[
                    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
                ],
            );
        }
        if let Some(location) =
            uniform_location(shaders, gl, shader_key, program, "u_effect_color_bias")
        {
            gl.uniform_4_f32(Some(&location), 0.0, 0.0, 0.0, 0.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_fullscreen_pass(
    renderer: &mut EffectExecutionContext<'_>,
    graph: &CompiledFrameGraph,
    textures: &rustc_hash::FxHashMap<GraphTextureId, GraphTextureBinding>,
    pass: &CompiledRenderPass,
    targets: EffectExecutionTargets,
    fragment_shader: &str,
    framebuffer_origin: OutputFramebufferOrigin,
    blur_shader: bool,
    execution_damage: &EffectRegion,
    capture_fusion: Option<CaptureDownsampleFusion>,
) -> RendererResult<()> {
    execute_fullscreen_pass_impl(
        renderer,
        graph,
        textures,
        pass,
        targets,
        fragment_shader,
        framebuffer_origin,
        blur_shader,
        execution_damage,
        capture_fusion,
        None,
        None,
        None,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn execute_fullscreen_pass_diagnostic(
    renderer: &mut EffectExecutionContext<'_>,
    graph: &CompiledFrameGraph,
    textures: &rustc_hash::FxHashMap<GraphTextureId, GraphTextureBinding>,
    pass: &CompiledRenderPass,
    targets: EffectExecutionTargets,
    diagnostic_shader: DiagnosticFullscreenShader,
    diagnostic_stage: Option<(&EffectNodeKind, &[EffectNodeKind])>,
    output_plan_override: Option<&oblivion_one::effects::GraphTexturePlan>,
    framebuffer_origin: OutputFramebufferOrigin,
    blur_shader: bool,
    execution_damage: &EffectRegion,
) -> RendererResult<()> {
    execute_fullscreen_pass_impl(
        renderer,
        graph,
        textures,
        pass,
        targets,
        "",
        framebuffer_origin,
        blur_shader,
        execution_damage,
        None,
        Some(diagnostic_shader),
        diagnostic_stage,
        output_plan_override,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_fullscreen_pass_impl(
    renderer: &mut EffectExecutionContext<'_>,
    graph: &CompiledFrameGraph,
    textures: &rustc_hash::FxHashMap<GraphTextureId, GraphTextureBinding>,
    pass: &CompiledRenderPass,
    targets: EffectExecutionTargets,
    fragment_shader: &str,
    framebuffer_origin: OutputFramebufferOrigin,
    blur_shader: bool,
    execution_damage: &EffectRegion,
    capture_fusion: Option<CaptureDownsampleFusion>,
    #[cfg(test)] diagnostic_shader: Option<DiagnosticFullscreenShader>,
    #[cfg(not(test))] _diagnostic_shader: Option<()>,
    #[cfg(test)] diagnostic_stage: Option<(&EffectNodeKind, &[EffectNodeKind])>,
    #[cfg(not(test))] _diagnostic_stage: Option<()>,
    #[cfg(test)] output_plan_override: Option<&oblivion_one::effects::GraphTexturePlan>,
    #[cfg(not(test))] _output_plan_override: Option<&oblivion_one::effects::GraphTexturePlan>,
) -> RendererResult<()> {
    let input = pass
        .inputs
        .first()
        .copied()
        .ok_or_else(|| io::Error::other("effect pass has no input texture"))?;
    let input_texture = if let Some(fusion) = capture_fusion {
        if fusion.capture_texture != input {
            return Err(
                io::Error::other("fused downsample input does not match its capture").into(),
            );
        }
        renderer
            .scene
            .active_output_texture
            .ok_or_else(|| io::Error::other("fused downsample has no active output texture"))?
    } else {
        textures
            .get(&input)
            .and_then(|texture| renderer.runtime.effect_resources.texture(texture))
            .ok_or_else(|| io::Error::other("effect input texture is not realized"))?
    };
    let output = pass
        .output
        .ok_or_else(|| io::Error::other("effect pass has no output target"))?;
    let input_plan = graph_texture(graph, input)?;
    let output_plan = {
        #[cfg(test)]
        {
            output_plan_override.unwrap_or(graph_texture(graph, output)?)
        }
        #[cfg(not(test))]
        {
            graph_texture(graph, output)?
        }
    };
    let output_is_framebuffer = output_plan.source == GraphTextureSource::Output;
    let upsample_variant = upsample_shader_variant(
        renderer.runtime.canonical_blur_semantics_policy,
        pass.kind == RenderPassKind::DualKawaseUpsample,
        pass.final_kawase_upsample,
    ) as u8;
    let canonical_final_upsample = upsample_variant == 1;
    if blur_shader
        && {
            #[cfg(test)]
            {
                diagnostic_shader.is_none()
            }
            #[cfg(not(test))]
            {
                true
            }
        }
        && capture_fusion.is_none()
        && !output_is_framebuffer
        && matches!(
            pass.kind,
            RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
        )
    {
        let input_binding = textures
            .get(&input)
            .ok_or_else(|| io::Error::other("effect input texture is not realized"))?;
        let input_texture = renderer
            .runtime
            .effect_resources
            .texture(input_binding)
            .ok_or_else(|| io::Error::other("effect input texture is not realized"))?;
        let output_binding = textures
            .get(&output)
            .ok_or_else(|| io::Error::other("effect output texture is not allocated"))?;
        let variant = match pass.kind {
            RenderPassKind::DualKawaseDownsample => {
                u8::from(fragment_shader == blur::DUAL_KAWASE_DOWNSAMPLE_LINEAR_SHADER)
            }
            RenderPassKind::DualKawaseUpsample => upsample_variant,
            _ => 0,
        };
        return execute_kawase_texture_stage(
            renderer,
            input_texture,
            FullscreenTextureLayout::from(input_plan),
            output_binding,
            FullscreenTextureLayout::from(output_plan),
            pass.kind,
            pass.blur_radius.unwrap_or(1.0),
            variant,
            framebuffer_origin,
            Some((execution_damage, output_plan)),
            KawasePassBoundary::Restore(targets.composition_draw),
        );
    }
    let module = if blur_shader {
        match pass.kind {
            RenderPassKind::DualKawaseDownsample => {
                oblivion_one::effects::INTERNAL_EFFECT_SHADER_MODULE_DOWNSAMPLE
            }
            RenderPassKind::DualKawaseUpsample => {
                oblivion_one::effects::INTERNAL_EFFECT_SHADER_MODULE_UPSAMPLE
            }
            _ => 1000,
        }
    } else if output_is_framebuffer {
        oblivion_one::effects::INTERNAL_EFFECT_SHADER_MODULE_COMPOSITE
    } else {
        oblivion_one::effects::INTERNAL_EFFECT_SHADER_MODULE_COPY
    };
    let shader_key = ShaderProgramKey::new(
        ShaderModuleId::new(module).expect("static effect shader ids are non-zero"),
        if pass.terminal_kawase.is_some() {
            super::super::terminal_composite_shader_variant(
                renderer.runtime.canonical_blur_semantics_policy,
            )
        } else if capture_fusion.is_some() {
            2
        } else if pass.kind == RenderPassKind::DualKawaseUpsample {
            u64::from(upsample_variant)
        } else if pass.kind == RenderPassKind::NormalizeInput
            || (pass.kind == RenderPassKind::DualKawaseDownsample
                && fragment_shader == blur::DUAL_KAWASE_DOWNSAMPLE_LINEAR_SHADER)
        {
            1
        } else {
            0
        },
        oblivion_one::effects::EffectWorkingSpace::LinearSrgb,
    );
    #[cfg(test)]
    let (shader_key, program) = if let Some(diagnostic_shader) = diagnostic_shader {
        renderer.runtime.effect_shaders.reserve_test_entries(32);
        let key = ShaderProgramKey::new(
            ShaderModuleId::new(oblivion_one::effects::INTERNAL_EFFECT_SHADER_MODULE_COPY)
                .expect("copy shader id is non-zero"),
            diagnostic_shader.cache_variant(),
            oblivion_one::effects::EffectWorkingSpace::LinearSrgb,
        );
        let diagnostic_source = diagnostic_shader.source();
        let program = renderer.runtime.effect_shaders.get_or_compile(
            renderer.gl,
            key,
            diagnostic_shader.vertex_source(),
            &diagnostic_source,
        )?;
        (key, program)
    } else {
        let program = renderer.runtime.effect_shaders.lookup(shader_key)?;
        (shader_key, program)
    };
    #[cfg(not(test))]
    let program = renderer.runtime.effect_shaders.lookup(shader_key)?;
    let canonical_terminal_composite = pass.terminal_kawase.is_some()
        && renderer.runtime.canonical_blur_semantics_policy
            == CanonicalBlurSemanticsPolicy::Canonical;
    if pass.terminal_kawase.is_some() && {
        #[cfg(test)]
        {
            diagnostic_shader.is_none()
        }
        #[cfg(not(test))]
        {
            true
        }
    } {
        for name in [
            "u_effect_input",
            "u_effect_input_flip_y",
            "u_effect_texel_size",
            "u_effect_blur_radius",
            "u_effect_input_domain",
            "u_effect_output_size",
            "u_effect_encode_srgb",
            "u_effect_force_opaque",
            "u_presentation_opacity",
            "u_effect_coverage_enabled",
            "u_effect_coverage_has_rounded_rect",
            "u_effect_coverage_rounded_rect",
            "u_effect_coverage_radius",
            "u_effect_coverage_has_triangle",
            "u_effect_coverage_triangle_a",
            "u_effect_coverage_triangle_b",
            "u_effect_coverage_triangle_c",
            "u_effect_color_matrix",
            "u_effect_color_bias",
            "u_effect_tint_color",
            "u_effect_tint_amount",
            "u_effect_noise_amount",
        ] {
            if uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                name,
            )
            .is_none()
            {
                return Err(io::Error::other(format!(
                    "terminal composite shader is missing uniform {name}"
                ))
                .into());
            }
        }
    }
    if canonical_terminal_composite && {
        #[cfg(test)]
        {
            diagnostic_shader.is_none()
        }
        #[cfg(not(test))]
        {
            true
        }
    } {
        for name in ["u_effect_target_flip_y", "u_effect_output_domain"] {
            if uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                name,
            )
            .is_none()
            {
                return Err(io::Error::other(format!(
                    "canonical terminal composite shader is missing uniform {name}"
                ))
                .into());
            }
        }
    }
    let (vertex_array, _) = renderer.ensure_effect_quad()?;
    if capture_fusion.is_some() {
        for name in [
            "u_effect_input",
            "u_effect_target_flip_y",
            "u_effect_input_flip_y",
            "u_effect_texel_size",
            "u_effect_blur_radius",
            "u_effect_output_size",
            "u_effect_capture_domain",
            "u_effect_capture_size",
            "u_effect_capture_origin_bottom_left",
        ] {
            if uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                name,
            )
            .is_none()
            {
                return Err(io::Error::other(format!(
                    "fused downsample shader is missing uniform {name}"
                ))
                .into());
            }
        }
    }
    let output_texture = if output_is_framebuffer {
        None
    } else {
        Some(
            textures
                .get(&output)
                .ok_or_else(|| io::Error::other("effect output texture is not allocated"))?,
        )
    };
    let _canonical_dither_restore = canonical_offscreen_dither_restore(
        renderer.gl,
        renderer.runtime.canonical_blur_semantics_policy,
        output_texture.is_some(),
    );
    #[cfg(test)]
    let _dither_restore =
        output_texture.and_then(|_| establish_test_offscreen_dither_state(renderer.gl));
    if output_is_framebuffer {
        renderer.establish_effect_composition_state(targets.composition_draw);
    }
    if let Some(texture) = output_texture {
        renderer
            .runtime
            .effect_resources
            .bind_render_target(renderer.gl, texture)?;
    }
    let presentation_opacity = if output_is_framebuffer
        && matches!(
            pass.kind,
            RenderPassKind::Composite | RenderPassKind::OutputPostProcess
        ) {
        composite_presentation_opacity(pass.composite_opacity, || {
            renderer.presentation_opacity_for_visual_group(pass.visual_group)
        }) * pass
            .coverage
            .as_ref()
            .filter(|coverage| coverage.is_enabled())
            .map_or(
                1.0,
                oblivion_one::effects::EffectCoverage::composite_opacity,
            )
    } else {
        1.0
    };
    let presentation_clip = if output_is_framebuffer && pass.kind == RenderPassKind::Composite {
        renderer.presentation_clip_for_visual_group(pass.visual_group)
    } else {
        None
    };
    let blend_mode = effect_pass_blend_mode(
        pass.kind,
        output_is_framebuffer,
        pass.alpha_mode,
        presentation_opacity,
        pass.coverage
            .as_ref()
            .is_some_and(oblivion_one::effects::EffectCoverage::is_enabled),
    );
    establish_effect_pass_blend_state(renderer.gl, blend_mode);
    let target_flip_y =
        effect_target_requires_logical_y_flip(output_is_framebuffer, framebuffer_origin);
    unsafe {
        renderer
            .gl
            .viewport(0, 0, output_plan.width as i32, output_plan.height as i32);
    }
    let input_flip_y = effect_input_requires_sample_y_flip(input_plan.origin);
    unsafe {
        renderer.gl.use_program(Some(program));
        if matches!(
            pass.kind,
            RenderPassKind::Composite | RenderPassKind::OutputPostProcess
        ) && let Some(location) = uniform_location(
            &mut renderer.runtime.effect_shaders,
            renderer.gl,
            shader_key,
            program,
            "u_presentation_opacity",
        ) {
            renderer
                .gl
                .uniform_1_f32(Some(&location), presentation_opacity);
        }
        if matches!(
            pass.kind,
            RenderPassKind::Composite | RenderPassKind::OutputPostProcess
        ) {
            let coverage = pass
                .coverage
                .as_ref()
                .filter(|coverage| coverage.is_enabled());
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_coverage_enabled",
            ) {
                renderer
                    .gl
                    .uniform_1_i32(Some(&location), i32::from(coverage.is_some()));
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_coverage_has_rounded_rect",
            ) {
                renderer.gl.uniform_1_i32(
                    Some(&location),
                    i32::from(coverage.and_then(|value| value.rounded_rect).is_some()),
                );
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_coverage_rounded_rect",
            ) {
                let rect = coverage.and_then(|value| value.rounded_rect);
                renderer.gl.uniform_4_f32(
                    Some(&location),
                    rect.map_or(0.0, |value| value.x as f32),
                    rect.map_or(0.0, |value| value.y as f32),
                    rect.map_or(0.0, |value| value.width as f32),
                    rect.map_or(0.0, |value| value.height as f32),
                );
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_coverage_radius",
            ) {
                renderer.gl.uniform_1_f32(
                    Some(&location),
                    coverage
                        .and_then(|value| value.rounded_rect)
                        .map_or(0.0, |value| value.radius as f32),
                );
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_coverage_has_triangle",
            ) {
                renderer.gl.uniform_1_i32(
                    Some(&location),
                    i32::from(coverage.and_then(|value| value.triangle).is_some()),
                );
            }
            for (name, point) in [
                (
                    "u_effect_coverage_triangle_a",
                    coverage.map_or([0.0, 0.0], |value| {
                        value.triangle.map_or([0.0, 0.0], |t| t.a)
                    }),
                ),
                (
                    "u_effect_coverage_triangle_b",
                    coverage.map_or([0.0, 0.0], |value| {
                        value.triangle.map_or([0.0, 0.0], |t| t.b)
                    }),
                ),
                (
                    "u_effect_coverage_triangle_c",
                    coverage.map_or([0.0, 0.0], |value| {
                        value.triangle.map_or([0.0, 0.0], |t| t.c)
                    }),
                ),
            ] {
                if let Some(location) = uniform_location(
                    &mut renderer.runtime.effect_shaders,
                    renderer.gl,
                    shader_key,
                    program,
                    name,
                ) {
                    renderer
                        .gl
                        .uniform_2_f32(Some(&location), point[0] as f32, point[1] as f32);
                }
            }
        }
        if let Some(location) = uniform_location(
            &mut renderer.runtime.effect_shaders,
            renderer.gl,
            shader_key,
            program,
            "u_effect_target_flip_y",
        ) {
            renderer
                .gl
                .uniform_1_i32(Some(&location), i32::from(target_flip_y));
        }
        if let Some(location) = uniform_location(
            &mut renderer.runtime.effect_shaders,
            renderer.gl,
            shader_key,
            program,
            "u_effect_input_flip_y",
        ) {
            renderer
                .gl
                .uniform_1_i32(Some(&location), i32::from(input_flip_y));
        }
        renderer.gl.active_texture(glow::TEXTURE0);
        renderer
            .gl
            .bind_texture(glow::TEXTURE_2D, Some(input_texture));
        if let Some(location) = uniform_location(
            &mut renderer.runtime.effect_shaders,
            renderer.gl,
            shader_key,
            program,
            "u_effect_input",
        ) {
            renderer.gl.uniform_1_i32(Some(&location), 0);
        }
        if (blur_shader || pass.terminal_kawase.is_some())
            && let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_texel_size",
            )
        {
            renderer.gl.uniform_2_f32(
                Some(&location),
                1.0 / input_plan.width.max(1) as f32,
                1.0 / input_plan.height.max(1) as f32,
            );
        }
        if (blur_shader || pass.terminal_kawase.is_some())
            && let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_blur_radius",
            )
        {
            renderer.gl.uniform_1_f32(
                Some(&location),
                pass.terminal_kawase.as_ref().map_or_else(
                    || pass.blur_radius.unwrap_or(1.0),
                    |terminal| terminal.blur_radius,
                ),
            );
        }
        if let Some(fusion) = capture_fusion {
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_output_size",
            ) {
                renderer.gl.uniform_2_f32(
                    Some(&location),
                    renderer.scene.current_size.0 as f32,
                    renderer.scene.current_size.1 as f32,
                );
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_capture_domain",
            ) {
                renderer.gl.uniform_4_f32(
                    Some(&location),
                    fusion.capture_domain.x as f32,
                    fusion.capture_domain.y as f32,
                    fusion.capture_domain.width as f32,
                    fusion.capture_domain.height as f32,
                );
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_capture_size",
            ) {
                renderer.gl.uniform_2_f32(
                    Some(&location),
                    input_plan.width as f32,
                    input_plan.height as f32,
                );
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_capture_origin_bottom_left",
            ) {
                renderer.gl.uniform_1_i32(
                    Some(&location),
                    i32::from(matches!(
                        framebuffer_origin,
                        OutputFramebufferOrigin::BottomLeft
                    )),
                );
            }
        }
        if !blur_shader
            && let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_input_domain",
            )
        {
            renderer.gl.uniform_4_f32(
                Some(&location),
                input_plan.domain.x as f32,
                input_plan.domain.y as f32,
                input_plan.domain.width.max(1) as f32,
                input_plan.domain.height.max(1) as f32,
            );
        }
        if let Some(terminal) = pass.terminal_kawase.as_ref() {
            set_stage_uniforms(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                &terminal.local_stage,
                StageUniformContext {
                    parameters: &pass.parameter_block,
                    input_plan,
                    output_size: trusted_effect_output_size(
                        renderer.scene.current_size,
                        (output_plan.width, output_plan.height),
                    ),
                    output_scale: renderer.runtime.effect_output_scale,
                    effect_time_seconds: renderer.runtime.effect_time_seconds,
                    effect_delta_seconds: renderer.runtime.effect_delta_seconds,
                    color_conversion: EffectColorConversion::None,
                    fused_stages: &terminal.fused_local_stages,
                },
            );
        }
        #[cfg(test)]
        if let Some((stage, fused_stages)) = diagnostic_stage {
            set_stage_uniforms(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                stage,
                StageUniformContext {
                    parameters: &pass.parameter_block,
                    input_plan,
                    output_size: trusted_effect_output_size(
                        renderer.scene.current_size,
                        (output_plan.width, output_plan.height),
                    ),
                    output_scale: renderer.runtime.effect_output_scale,
                    effect_time_seconds: renderer.runtime.effect_time_seconds,
                    effect_delta_seconds: renderer.runtime.effect_delta_seconds,
                    color_conversion: pass.color_conversion,
                    fused_stages,
                },
            );
        }
        if !blur_shader
            && let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_decode_srgb",
            )
        {
            renderer.gl.uniform_1_i32(
                Some(&location),
                i32::from(pass.color_conversion == EffectColorConversion::DecodeSrgbToLinear),
            );
        }
        if !blur_shader
            && let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_encode_srgb",
            )
        {
            renderer.gl.uniform_1_i32(
                Some(&location),
                i32::from(
                    pass.encode_output
                        || pass.color_conversion == EffectColorConversion::EncodeLinearToSrgb,
                ),
            );
        }
        if output_is_framebuffer {
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_encode_srgb",
            ) {
                renderer
                    .gl
                    .uniform_1_i32(Some(&location), i32::from(pass.encode_output));
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_force_opaque",
            ) {
                renderer.gl.uniform_1_i32(
                    Some(&location),
                    i32::from(pass.alpha_mode == oblivion_one::effects::EffectAlphaMode::Opaque),
                );
            }
            if pass.alpha_mode == oblivion_one::effects::EffectAlphaMode::Preserve {
                renderer.gl.enable(glow::BLEND);
                renderer.gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            }
        }
        if !blur_shader {
            if pass.kind == RenderPassKind::NormalizeInput {
                if let Some(location) = uniform_location(
                    &mut renderer.runtime.effect_shaders,
                    renderer.gl,
                    shader_key,
                    program,
                    "u_effect_output_domain",
                ) {
                    renderer.gl.uniform_4_f32(
                        Some(&location),
                        output_plan.domain.x as f32,
                        output_plan.domain.y as f32,
                        output_plan.domain.width.max(1) as f32,
                        output_plan.domain.height.max(1) as f32,
                    );
                }
            } else if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_output_size",
            ) {
                renderer.gl.uniform_2_f32(
                    Some(&location),
                    output_plan.domain.width.max(1) as f32,
                    output_plan.domain.height.max(1) as f32,
                );
            }
        }
        if canonical_terminal_composite {
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_output_size",
            ) {
                renderer.gl.uniform_2_f32(
                    Some(&location),
                    output_plan.width.max(1) as f32,
                    output_plan.height.max(1) as f32,
                );
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_output_domain",
            ) {
                renderer.gl.uniform_4_f32(
                    Some(&location),
                    output_plan.domain.x as f32,
                    output_plan.domain.y as f32,
                    output_plan.domain.width.max(1) as f32,
                    output_plan.domain.height.max(1) as f32,
                );
            }
        }
        if canonical_final_upsample
            && let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_output_size",
            )
        {
            renderer.gl.uniform_2_f32(
                Some(&location),
                output_plan.width.max(1) as f32,
                output_plan.height.max(1) as f32,
            );
        }
        #[cfg(test)]
        if diagnostic_shader.is_some() {
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_output_size",
            ) {
                renderer.gl.uniform_2_f32(
                    Some(&location),
                    output_plan.width.max(1) as f32,
                    output_plan.height.max(1) as f32,
                );
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_input_domain",
            ) {
                renderer.gl.uniform_4_f32(
                    Some(&location),
                    input_plan.domain.x as f32,
                    input_plan.domain.y as f32,
                    input_plan.domain.width.max(1) as f32,
                    input_plan.domain.height.max(1) as f32,
                );
            }
            if let Some(location) = uniform_location(
                &mut renderer.runtime.effect_shaders,
                renderer.gl,
                shader_key,
                program,
                "u_effect_output_domain",
            ) {
                renderer.gl.uniform_4_f32(
                    Some(&location),
                    output_plan.domain.x as f32,
                    output_plan.domain.y as f32,
                    output_plan.domain.width.max(1) as f32,
                    output_plan.domain.height.max(1) as f32,
                );
            }
        }
        renderer.gl.bind_vertex_array(Some(vertex_array));
        draw_damage_scissors(
            renderer.gl,
            execution_damage,
            output_plan,
            framebuffer_origin,
            presentation_clip,
        );
        renderer.gl.bind_vertex_array(None);
        renderer.gl.bind_texture(glow::TEXTURE_2D, None);
        if output_texture.is_none() {
            // The terminal output pass has no subsequent scene-state restore.
            renderer.gl.disable(glow::SCISSOR_TEST);
            renderer.gl.disable(glow::BLEND);
        }
    }
    if output_texture.is_some() {
        renderer.establish_effect_composition_state(targets.composition_draw);
    }
    Ok(())
}

pub(super) fn trusted_effect_output_size(
    renderer_size: (u32, u32),
    _stage_texture_size: (u32, u32),
) -> (f32, f32) {
    (renderer_size.0 as f32, renderer_size.1 as f32)
}

#[cfg(test)]
mod kawase_chain_state_tests {
    use super::*;
    use std::num::NonZeroU32;

    #[test]
    fn chain_state_reuses_fixed_state_and_bit_exact_uniforms() {
        let mut chain = KawaseChainState::default();
        let a = glow::NativeProgram(NonZeroU32::new(1).unwrap());
        let b = glow::NativeProgram(NonZeroU32::new(2).unwrap());
        let values = KawaseUniformValues {
            target_flip: false,
            input_flip: false,
            texel: [1, 2],
            radius: 3,
            output_size: Some([4, 5]),
        };
        assert!(chain.take_fixed_state());
        assert!(!chain.take_fixed_state());
        assert!(chain.needs_program(a));
        assert_eq!(chain.uniform_writes(values), [true; 6]);
        assert!(!chain.needs_program(a));
        assert_eq!(chain.uniform_writes(values), [false; 6]);
        let changed = KawaseUniformValues {
            texel: [6, 7],
            ..values
        };
        assert_eq!(
            chain.uniform_writes(changed),
            [false, false, false, true, false, false]
        );
        assert!(chain.needs_program(b));
        assert_eq!(chain.uniform_writes(changed), [true; 6]);
        assert!(chain.needs_program(a));
        assert_eq!(chain.uniform_writes(values), [true; 6]);
    }

    #[test]
    fn selects_only_program_transitions_and_never_inherits_an_old_chain() {
        let a = glow::NativeProgram(NonZeroU32::new(1).unwrap());
        let b = glow::NativeProgram(NonZeroU32::new(2).unwrap());
        let c = glow::NativeProgram(NonZeroU32::new(3).unwrap());
        let mut chain = KawaseChainState::default();
        let actual = [a, b, b, b, c, c, c, c].map(|p| chain.needs_program(p));
        assert_eq!(
            actual,
            [true, true, false, false, true, false, false, false]
        );
        assert!(KawaseChainState::default().needs_program(c));
    }
}
