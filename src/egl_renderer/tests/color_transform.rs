use super::GlesEffectTestHarness;
use crate::egl_renderer::color_transform::{GlesRgbTransform, OPAQUE_RGB_GLSL};
use glow::HasContext;
use oblivion_one::native::kms::{
    PlaneId, PropertyId,
    color_equivalence::compare_renderer_samples,
    color_pipeline::{ColorOp, ColorOpKind, ColorPipeline, PlaneColorPipelines},
    color_program::{ColorProgram, ColorTransformOp},
    color_transform::{Gamut, RgbEncoding, RgbTransform, Transfer},
};
fn enc(gamut: Gamut, transfer: Transfer) -> RgbEncoding {
    RgbEncoding {
        gamut,
        transfer,
        peak_nits: 100.,
    }
}
fn inventory() -> PlaneColorPipelines {
    PlaneColorPipelines {
        plane: PlaneId::new(65).unwrap(),
        selector: PropertyId::new(90).unwrap(),
        rejected_roots: vec![],
        pipelines: vec![ColorPipeline {
            root: 70,
            name: "test".into(),
            ops: vec![
                ColorOp {
                    id: 70,
                    bypass: PropertyId::new(1),
                    kind: ColorOpKind::Curve {
                        property: PropertyId::new(2).unwrap(),
                        choices: vec![
                            oblivion_one::native::kms::DrmPropertyEnum {
                                value: 1,
                                name: "sRGB EOTF".into(),
                            },
                            oblivion_one::native::kms::DrmPropertyEnum {
                                value: 2,
                                name: "Gamma 2.2".into(),
                            },
                        ],
                    },
                },
                ColorOp {
                    id: 71,
                    bypass: PropertyId::new(1),
                    kind: ColorOpKind::Matrix3x4 {
                        data: PropertyId::new(2).unwrap(),
                    },
                },
                ColorOp {
                    id: 72,
                    bypass: PropertyId::new(1),
                    kind: ColorOpKind::Curve {
                        property: PropertyId::new(2).unwrap(),
                        choices: vec![
                            oblivion_one::native::kms::DrmPropertyEnum {
                                value: 1,
                                name: "sRGB Inverse EOTF".into(),
                            },
                            oblivion_one::native::kms::DrmPropertyEnum {
                                value: 2,
                                name: "Gamma 2.2 Inverse".into(),
                            },
                        ],
                    },
                },
            ],
        }],
    }
}
fn bytes(values: &[[f32; 4]]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|p| p.iter().flat_map(|v| v.to_ne_bytes()))
        .collect()
}
#[test]
fn gles_color_transform_readback_matches_encoded_program() {
    let h = GlesEffectTestHarness::new(1024, 1);
    let gl = &h.gl;
    let vertex = "#version 300 es\nvoid main(){vec2 p=vec2(float((gl_VertexID<<1)&2),float(gl_VertexID&2));gl_Position=vec4(p*2.0-1.0,0.0,1.0);}";
    let fragment = format!(
        "#version 300 es\nprecision highp float;precision highp int;uniform highp sampler2D u_source;layout(location=0) out highp uvec4 result;\n{OPAQUE_RGB_GLSL}\nvoid main(){{vec3 src=texelFetch(u_source,ivec2(gl_FragCoord.xy),0).rgb;result=floatBitsToUint(vec4(typhon_opaque_rgb_transform(src),1.0));}}"
    );
    let program =
        crate::egl_renderer::program::create_program_from_sources(gl, vertex, &fragment).unwrap();
    let quantized_fragment = format!(
        "#version 300 es\nprecision highp float;precision highp int;uniform highp sampler2D u_source;layout(location=0) out highp vec4 result;\n{OPAQUE_RGB_GLSL}\nvoid main(){{vec3 src=texelFetch(u_source,ivec2(gl_FragCoord.xy),0).rgb;result=vec4(typhon_opaque_rgb_transform(src),1.0);}}"
    );
    let quantized_program =
        crate::egl_renderer::program::create_program_from_sources(gl, vertex, &quantized_fragment)
            .unwrap();
    let readback_program=crate::egl_renderer::program::create_program_from_sources(gl,vertex,
        "#version 300 es\nprecision highp float;precision highp int;uniform highp sampler2D u_source;layout(location=0) out highp uvec4 result;void main(){result=floatBitsToUint(texelFetch(u_source,ivec2(gl_FragCoord.xy),0));}").unwrap();
    let inv = inventory();
    let source = enc(Gamut::Srgb, Transfer::Linear);
    let transform = RgbTransform::new(source, enc(Gamut::Bt2020, Transfer::Linear)).unwrap();
    let m = transform.linear_matrix();
    let compiled = ColorProgram::compile(
        &inv,
        &[ColorTransformOp::Matrix3x4(std::array::from_fn(|i| {
            if i % 4 == 3 { 0. } else { m[i / 4][i % 4] }
        }))],
    )
    .unwrap();
    let identity = RgbTransform::new(source, source).unwrap();
    let bypass = ColorProgram::compile(&inv, &[]).unwrap();
    let nonlinear = RgbTransform::new(
        enc(Gamut::Srgb, Transfer::Srgb),
        enc(Gamut::Bt2020, Transfer::Gamma22),
    )
    .unwrap();
    let nonlinear_program = ColorProgram::compile(
        &inv,
        &[
            ColorTransformOp::Curve("sRGB EOTF"),
            ColorTransformOp::Matrix3x4(std::array::from_fn(|i| {
                if i % 4 == 3 { 0. } else { m[i / 4][i % 4] }
            })),
            ColorTransformOp::Curve("Gamma 2.2 Inverse"),
        ],
    )
    .unwrap();
    let gamma = RgbTransform::new(
        enc(Gamut::Srgb, Transfer::Gamma22),
        enc(Gamut::Srgb, Transfer::Srgb),
    )
    .unwrap();
    let gamma_program = ColorProgram::compile(
        &inv,
        &[
            ColorTransformOp::Curve("Gamma 2.2"),
            ColorTransformOp::Curve("sRGB Inverse EOTF"),
        ],
    )
    .unwrap();
    assert!(
        GlesRgbTransform::new(
            &RgbTransform::new(enc(Gamut::Bt2020, Transfer::Linear), source).unwrap()
        )
        .is_none()
    );

    unsafe {
        let vao = gl.create_vertex_array().unwrap();
        let input = gl.create_texture().unwrap();
        let output = gl.create_texture().unwrap();
        let fbo = gl.create_framebuffer().unwrap();
        let quantized = gl.create_texture().unwrap();
        let quantized_fbo = gl.create_framebuffer().unwrap();

        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(output));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA32UI as i32,
            1024,
            1,
            0,
            glow::RGBA_INTEGER,
            glow::UNSIGNED_INT,
            glow::PixelUnpackData::Slice(None),
        );
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(output),
            0,
        );
        assert_eq!(
            gl.check_framebuffer_status(glow::FRAMEBUFFER),
            glow::FRAMEBUFFER_COMPLETE
        );
        gl.bind_texture(glow::TEXTURE_2D, Some(input));
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::NEAREST as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::NEAREST as i32,
        );
        gl.disable(glow::BLEND);
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::DITHER);
        gl.color_mask(true, true, true, true);
        gl.viewport(0, 0, 1024, 1);
        gl.bind_vertex_array(Some(vao));
        gl.use_program(Some(program));
        let uniform = |n: &str| gl.get_uniform_location(program, n).unwrap();
        gl.uniform_1_i32(Some(&uniform("u_source")), 0);
        eprintln!(
            "GLES color probe renderer: {}",
            gl.get_parameter_string(glow::RENDERER)
        );
        for (reference, compiled) in [
            (&identity, &bypass),
            (&transform, &compiled),
            (&nonlinear, &nonlinear_program),
            (&gamma, &gamma_program),
        ] {
            let state = GlesRgbTransform::new(reference).unwrap();
            gl.uniform_1_i32(Some(&uniform("u_decode")), state.decode);
            gl.uniform_1_i32(Some(&uniform("u_encode")), state.encode);
            gl.uniform_1_i32(Some(&uniform("u_identity")), i32::from(state.identity));
            for (i, row) in state.rows.iter().enumerate() {
                gl.uniform_3_f32_slice(Some(&uniform(["u_row0", "u_row1", "u_row2"][i])), row);
            }
            for bits in [8, 10] {
                let levels = (1u32 << bits) - 1;
                let pixels: Vec<[f32; 4]> = (0..1024)
                    .map(|i| {
                        let code = |v: u32| (v % (levels + 1)) as f32 / levels as f32;
                        [code(i), code(i * 317), code(i * 691), 1.]
                    })
                    .collect();
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA32F as i32,
                    1024,
                    1,
                    0,
                    glow::RGBA,
                    glow::FLOAT,
                    glow::PixelUnpackData::Slice(Some(&bytes(&pixels))),
                );
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                let mut read = vec![0; 1024 * 16];
                gl.read_pixels(
                    0,
                    0,
                    1024,
                    1,
                    glow::RGBA_INTEGER,
                    glow::UNSIGNED_INT,
                    glow::PixelPackData::Slice(Some(&mut read)),
                );
                assert_eq!(gl.get_error(), glow::NO_ERROR);
                let samples: Vec<_> = pixels
                    .iter()
                    .zip(read.chunks_exact(16))
                    .map(|(src, p)| {
                        let dst = std::array::from_fn(|c| {
                            f32::from_ne_bytes(p[c * 4..c * 4 + 4].try_into().unwrap())
                        });
                        ([src[0], src[1], src[2]], dst)
                    })
                    .collect();
                let report = compare_renderer_samples(&inv, compiled, &samples, bits).unwrap();
                eprintln!(
                    "{bits}-bit GLES readback identity={}: {report:?}",
                    state.identity
                );
                assert!(report.max_normalized_error <= 2e-6);
                assert!(report.max_output_code_delta <= 1);
                if state.identity {
                    assert_eq!(report.max_output_code_delta, 0);
                }
                // Store the transformed RGB into an actual normalized
                // 8/10-bit attachment, then sample its stored values.
                gl.bind_texture(glow::TEXTURE_2D, Some(quantized));
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MIN_FILTER,
                    glow::NEAREST as i32,
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MAG_FILTER,
                    glow::NEAREST as i32,
                );
                let (format, ty) = if bits == 8 {
                    (glow::RGBA8, glow::UNSIGNED_BYTE)
                } else {
                    (glow::RGB10_A2, glow::UNSIGNED_INT_2_10_10_10_REV)
                };
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    format as i32,
                    1024,
                    1,
                    0,
                    glow::RGBA,
                    ty,
                    glow::PixelUnpackData::Slice(None),
                );
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(quantized_fbo));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(quantized),
                    0,
                );
                assert_eq!(
                    gl.check_framebuffer_status(glow::FRAMEBUFFER),
                    glow::FRAMEBUFFER_COMPLETE
                );
                gl.use_program(Some(quantized_program));
                let q = |n: &str| gl.get_uniform_location(quantized_program, n).unwrap();
                gl.uniform_1_i32(Some(&q("u_source")), 0);
                gl.uniform_1_i32(Some(&q("u_decode")), state.decode);
                gl.uniform_1_i32(Some(&q("u_encode")), state.encode);
                gl.uniform_1_i32(Some(&q("u_identity")), i32::from(state.identity));
                for (i, row) in state.rows.iter().enumerate() {
                    gl.uniform_3_f32_slice(Some(&q(["u_row0", "u_row1", "u_row2"][i])), row);
                }
                gl.bind_texture(glow::TEXTURE_2D, Some(input));
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                gl.use_program(Some(readback_program));
                gl.uniform_1_i32(
                    gl.get_uniform_location(readback_program, "u_source")
                        .as_ref(),
                    0,
                );
                gl.bind_texture(glow::TEXTURE_2D, Some(quantized));
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.read_pixels(
                    0,
                    0,
                    1024,
                    1,
                    glow::RGBA_INTEGER,
                    glow::UNSIGNED_INT,
                    glow::PixelPackData::Slice(Some(&mut read)),
                );
                assert_eq!(gl.get_error(), glow::NO_ERROR);
                let stored: Vec<_> = pixels
                    .iter()
                    .zip(read.chunks_exact(16))
                    .map(|(src, p)| {
                        let dst = std::array::from_fn(|c| {
                            f32::from_ne_bytes(p[c * 4..c * 4 + 4].try_into().unwrap())
                        });
                        ([src[0], src[1], src[2]], dst)
                    })
                    .collect();
                let report = compare_renderer_samples(&inv, compiled, &stored, bits).unwrap();
                eprintln!(
                    "{bits}-bit UNORM target readback identity={}: {report:?}",
                    state.identity
                );
                assert!(report.max_output_code_delta <= 1);
                if state.identity {
                    assert_eq!(report.max_output_code_delta, 0);
                }
                gl.bind_texture(glow::TEXTURE_2D, Some(input));
                gl.use_program(Some(program));
            }
        }
        gl.use_program(None);
        gl.bind_vertex_array(None);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.delete_framebuffer(fbo);
        gl.delete_framebuffer(quantized_fbo);
        gl.delete_texture(quantized);
        gl.delete_program(quantized_program);
        gl.delete_program(readback_program);

        gl.delete_texture(input);
        gl.delete_texture(output);
        gl.delete_vertex_array(vao);
        gl.delete_program(program);
    }
}

#[test]
fn gles_surface_rgb_metadata_realizes_and_draws_normal_composition() {
    use super::*;
    use crate::egl_renderer::{
        geometry::SurfaceConsumerPlan,
        resources::{ResourceTelemetry, surface::SurfaceResourceInputs},
    };
    use oblivion_one::render_backend::buffer::{
        CommittedSurfaceBuffer, DrmFormat, SurfaceRgbTransfer,
    };
    let mut h = GlesEffectTestHarness::new(2, 2);
    let mut surface = test_shm_surface(RenderableSurfaceDamage::Full);
    assert!(surface.buffer.set_rgb_transfer(SurfaceRgbTransfer::Linear)); // premultiplied SHM
    surface.buffer = CommittedSurfaceBuffer::shm_snapshot_with_format(
        surface.buffer_identity().clone(),
        surface.buffer_size(),
        vec![0xff404040; 4],
        DrmFormat::Xrgb8888,
    );
    assert_eq!(surface.buffer.rgb_transfer(), SurfaceRgbTransfer::Srgb);
    let mut consumers = SurfaceConsumerPlan::default();
    consumers.add_surface(surface.surface_id);
    consumers.finish();
    let mut stats = Default::default();
    let realize =
        |h: &mut GlesEffectTestHarness, s: &RenderableSurface, stats: &mut GlesSceneFrameStats| {
            h.renderer
                .resources
                .reconcile_surface_resource_lifetimes(
                    &h.gl,
                    &h.egl,
                    h.display,
                    std::slice::from_ref(s),
                    &[],
                    None,
                    &mut ResourceTelemetry::new(stats),
                )
                .unwrap();
            h.renderer
                .resources
                .realize_surface_resources_for_consumers(
                    &h.gl,
                    &h.egl,
                    h.display,
                    SurfaceResourceInputs {
                        canonical: std::slice::from_ref(s),
                        lifecycle: &[],
                        client_cursor: None,
                    },
                    &consumers,
                    || false,
                    &[],
                    &mut ResourceTelemetry::new(stats),
                )
                .unwrap();
            h.renderer
                .resources
                .texture_view()
                .texture_for_surface(s.surface_id)
                .unwrap()
        };
    let original = realize(&mut h, &surface, &mut stats);
    assert!(surface.buffer.set_rgb_transfer(SurfaceRgbTransfer::Linear));
    let converted = realize(&mut h, &surface, &mut stats);
    assert_ne!(converted, original);
    assert_eq!(converted, realize(&mut h, &surface, &mut stats));
    let scene = &mut h.renderer.scene_state;
    scene.vertices.clear();
    scene.commands.clear();
    push_draw_command(
        &mut scene.vertices,
        &mut scene.commands,
        EglDrawLayer::Surface(surface.surface_id),
        EglRect::new(0., 0., 2., 2.),
        2,
        2,
        OutputFramebufferOrigin::BottomLeft,
    );
    scene.presentation_opacities = vec![1.];
    scene
        .scene_region_plan
        .build(&scene.commands, &[OutputRect::new(0, 0, 2, 2)]);
    unsafe {
        h.gl.disable(glow::SCISSOR_TEST);
        h.gl.clear_color(0., 0., 0., 0.);
        h.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    h.renderer
        .effect_execution_context()
        .draw_scene_region_plan()
        .unwrap();
    let pixels = read_effect_test_pixels(&h.gl, 2, 2);
    let reference = RgbTransform::new(
        enc(Gamut::Srgb, Transfer::Linear),
        enc(Gamut::Srgb, Transfer::Srgb),
    )
    .unwrap();
    let expected = (reference.evaluate([64. / 255.; 3]).unwrap()[0] * 255.).round() as u8;
    eprintln!(
        "opaque SHM linear -> sRGB normal composition: expected {expected}, actual {:?}",
        &pixels[..4]
    );
    for p in pixels.chunks_exact(4) {
        assert!(p[..3].iter().all(|v| v.abs_diff(expected) <= 1));
        assert_eq!(p[3], 255);
    }
    assert!(surface.buffer.set_rgb_transfer(SurfaceRgbTransfer::Gamma22));
    // Transfer is part of the cache identity; the destination may be reused.
    assert_eq!(converted, realize(&mut h, &surface, &mut stats));
    assert!(surface.buffer.set_rgb_transfer(SurfaceRgbTransfer::Srgb));
    assert_eq!(original, realize(&mut h, &surface, &mut stats));
}

#[test]
fn gles_rgb_shm_journal_upload_and_conversion_stay_coherent() {
    use super::*;
    use crate::egl_renderer::{
        geometry::SurfaceConsumerPlan,
        resources::{ResourceTelemetry, surface::SurfaceResourceInputs},
    };
    use oblivion_one::{
        compositor::{SurfaceCommitCounter, SurfaceDamageRect, SurfaceResourceSyncState},
        render_backend::buffer::{
            BufferSize, CommittedSurfaceBuffer, DrmFormat, SurfaceRgbTransfer,
        },
    };

    let (w, height) = (64, 48);
    let mut h = GlesEffectTestHarness::new(w, height);
    let mut s = test_shm_surface(RenderableSurfaceDamage::Full);
    s.width = w;
    s.height = height;
    let size = BufferSize::new(w, height).unwrap();
    let id = s.buffer_identity().clone();
    let mut plan = SurfaceConsumerPlan::default();
    plan.add_surface(s.surface_id);
    plan.finish();
    let fbo = unsafe { h.gl.create_framebuffer().unwrap() };

    let realize = |h: &mut GlesEffectTestHarness,
                   s: &RenderableSurface,
                   current: u64,
                   floor: Option<u64>,
                   authoritative: bool| {
        let mut stats = GlesSceneFrameStats::default();
        h.renderer
            .resources
            .reconcile_surface_resource_lifetimes(
                &h.gl,
                &h.egl,
                h.display,
                std::slice::from_ref(s),
                &[],
                None,
                &mut ResourceTelemetry::new(&mut stats),
            )
            .unwrap();
        h.renderer
            .resources
            .realize_surface_resources_for_consumers(
                &h.gl,
                &h.egl,
                h.display,
                SurfaceResourceInputs {
                    canonical: std::slice::from_ref(s),
                    lifecycle: &[],
                    client_cursor: None,
                },
                &plan,
                || false,
                &[SurfaceResourceSyncState {
                    surface_id: s.surface_id,
                    current_commit: SurfaceCommitCounter(current),
                    complete_since: floor.map(SurfaceCommitCounter),
                    authoritative,
                }],
                &mut ResourceTelemetry::new(&mut stats),
            )
            .unwrap();
        let texture = h
            .renderer
            .resources
            .texture_view()
            .texture_for_surface(s.surface_id)
            .unwrap();
        let pixels = unsafe {
            let old =
                h.gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
            h.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(fbo));
            h.gl.framebuffer_texture_2d(
                glow::READ_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            assert_eq!(
                h.gl.check_framebuffer_status(glow::READ_FRAMEBUFFER),
                glow::FRAMEBUFFER_COMPLETE
            );
            let pixels = read_effect_test_pixels(&h.gl, w, height);
            h.gl.framebuffer_texture_2d(
                glow::READ_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                None,
                0,
            );
            h.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, old);
            assert_eq!(h.gl.get_error(), glow::NO_ERROR);
            pixels
        };
        (texture, pixels, stats)
    };

    for (index, (format, transfer)) in [
        (DrmFormat::Argb8888, SurfaceRgbTransfer::Linear),
        (DrmFormat::Xrgb8888, SurfaceRgbTransfer::Gamma22),
    ]
    .into_iter()
    .enumerate()
    {
        let base = 1 + index as u64 * 10;
        let mut cpu = vec![0xff20_3040; (w * height) as usize];
        let publish = |s: &mut RenderableSurface, cpu: &[u32], damage| {
            s.generation += 1;
            s.commit_sequence.0 += 1;
            s.buffer = CommittedSurfaceBuffer::shm_snapshot_with_format(
                id.clone(),
                size,
                cpu.to_vec(),
                format,
            );
            assert!(s.buffer.set_rgb_transfer(transfer));
            s.damage = damage;
        };
        publish(&mut s, &cpu, RenderableSurfaceDamage::Full);
        let (texture, before, _) = realize(&mut h, &s, base, None, true);

        let rects = [
            SurfaceDamageRect {
                x: 1,
                y: 2,
                width: 2,
                height: 3,
            },
            SurfaceDamageRect {
                x: w - 3,
                y: height - 4,
                width: 2,
                height: 3,
            },
        ];
        for r in rects {
            for y in r.y..r.y + r.height {
                for x in r.x..r.x + r.width {
                    cpu[(y * w + x) as usize] = if format == DrmFormat::Argb8888 {
                        0x8040_2010
                    } else {
                        0xff80_4020
                    };
                }
            }
        }
        publish(
            &mut s,
            &cpu,
            RenderableSurfaceDamage::Partial(rects.to_vec()),
        );
        let (reused, after, stats) = realize(&mut h, &s, base + 1, Some(base), true);
        assert_eq!(reused, texture);
        assert_eq!(stats.shm_upload_bytes, 48);
        assert_eq!(stats.shm_full_resyncs, 0);
        for y in 0..height {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let changed = rects.iter().any(|r| {
                    (r.x..r.x + r.width).contains(&x) && (r.y..r.y + r.height).contains(&y)
                });
                if changed {
                    assert_ne!(&before[i..i + 4], &after[i..i + 4]);
                    assert_eq!(
                        after[i + 3],
                        if format == DrmFormat::Argb8888 {
                            128
                        } else {
                            255
                        }
                    );
                } else {
                    assert_eq!(&before[i..i + 4], &after[i..i + 4]);
                }
            }
        }

        publish(&mut s, &cpu, RenderableSurfaceDamage::Empty);
        let (reused, empty, stats) = realize(&mut h, &s, base + 2, Some(base + 1), true);
        assert_eq!(reused, texture);
        assert_eq!(empty, after);
        assert_eq!(stats.shm_upload_bytes, 0);
        assert_eq!(stats.shm_full_resyncs, 0);

        publish(&mut s, &cpu, RenderableSurfaceDamage::HistoryLost);
        let (_, full, stats) = realize(&mut h, &s, base + 3, None, true);
        assert_eq!(full, after);
        assert_eq!(stats.shm_upload_bytes, (w * height * 4) as usize);
        assert_eq!(stats.shm_full_resyncs, 1);

        // History loss must also refresh pixels outside all earlier damage.
        cpu[(w * height / 2) as usize] = 0xffa0_5020;
        publish(&mut s, &cpu, RenderableSurfaceDamage::HistoryLost);
        let (_, recovered, stats) = realize(&mut h, &s, base + 4, None, true);
        assert_ne!(recovered, full);
        assert_eq!(stats.shm_full_resyncs, 1);
        assert_eq!(stats.shm_upload_bytes, (w * height * 4) as usize);
    }
    unsafe {
        h.gl.delete_framebuffer(fbo);
    }
}

#[test]
fn gles_rgb_special_consumers_cannot_bypass_conversion() {
    use super::*;
    use crate::egl_renderer::{
        geometry::SurfaceConsumerPlan,
        resources::{ResourceTelemetry, surface::SurfaceResourceInputs},
    };
    use oblivion_one::render_backend::buffer::SurfaceRgbTransfer;
    let mut h = GlesEffectTestHarness::new(2, 2);
    let mut s = test_shm_surface(RenderableSurfaceDamage::Full);
    assert!(s.buffer.set_rgb_transfer(SurfaceRgbTransfer::Linear));
    let mut plan = SurfaceConsumerPlan::default();
    plan.add_surface(s.surface_id);
    plan.finish();
    let mut stats = Default::default();
    #[cfg(feature = "wallpaper-runtime")]
    let wallpaper = unsafe { h.gl.create_texture().unwrap() };
    #[cfg(feature = "wallpaper-runtime")]
    {
        h.renderer
            .resources
            .set_wallpaper_surface(Some(s.surface_id));
        h.renderer.resources.set_wallpaper_texture(Some(wallpaper));
        assert!(!h.renderer.resources.wallpaper_replaces_shm(&s));
    }
    let realize = |h: &mut GlesEffectTestHarness,
                   canonical: &[RenderableSurface],
                   lifecycle: &[RenderableSurface],
                   cursor: Option<&RenderableSurface>,
                   stats: &mut GlesSceneFrameStats| {
        h.renderer
            .resources
            .realize_surface_resources_for_consumers(
                &h.gl,
                &h.egl,
                h.display,
                SurfaceResourceInputs {
                    canonical,
                    lifecycle,
                    client_cursor: cursor,
                },
                &plan,
                || false,
                &[],
                &mut ResourceTelemetry::new(stats),
            )
    };
    realize(&mut h, std::slice::from_ref(&s), &[], None, &mut stats).unwrap();
    let converted = h
        .renderer
        .resources
        .texture_view()
        .texture_for_surface(s.surface_id)
        .unwrap();
    #[cfg(feature = "wallpaper-runtime")]
    assert_ne!(converted, wallpaper);
    // Exact duplicate snapshots are harmless; conflicting ones must
    // never overwrite a single draw-layer ID before the frame abort.
    realize(
        &mut h,
        std::slice::from_ref(&s),
        std::slice::from_ref(&s),
        None,
        &mut stats,
    )
    .unwrap();
    let mut identity = s.clone();
    assert!(identity.buffer.set_rgb_transfer(SurfaceRgbTransfer::Srgb));
    assert!(
        realize(
            &mut h,
            std::slice::from_ref(&identity),
            std::slice::from_ref(&s),
            None,
            &mut stats
        )
        .is_err()
    );
    assert!(
        h.renderer
            .resources
            .texture_view()
            .texture_for_surface(s.surface_id)
            .is_none()
    );
    realize(&mut h, std::slice::from_ref(&s), &[], None, &mut stats).unwrap();
    let mut newer = s.clone();
    newer.commit_sequence.0 += 1;
    assert!(
        realize(
            &mut h,
            std::slice::from_ref(&s),
            std::slice::from_ref(&newer),
            None,
            &mut stats
        )
        .is_err()
    );
    assert!(
        h.renderer
            .resources
            .texture_view()
            .texture_for_surface(s.surface_id)
            .is_none()
    );
    realize(&mut h, std::slice::from_ref(&s), &[], None, &mut stats).unwrap();
    assert!(realize(&mut h, &[], &[], Some(&s), &mut stats).is_err());
    assert!(
        h.renderer
            .resources
            .texture_view()
            .texture_for_surface(s.surface_id)
            .is_none()
    );
    // Restoring sRGB must clear the invalid RGB entry before a wallpaper shortcut.
    realize(
        &mut h,
        std::slice::from_ref(&identity),
        &[],
        None,
        &mut stats,
    )
    .unwrap();
    #[cfg(feature = "wallpaper-runtime")]
    {
        assert_eq!(
            h.renderer
                .resources
                .texture_view()
                .texture_for_surface(s.surface_id),
            Some(wallpaper)
        );
        h.renderer.resources.set_wallpaper_texture(None);
        unsafe {
            h.gl.delete_texture(wallpaper);
        }
    }
    #[cfg(not(feature = "wallpaper-runtime"))]
    let _ = converted;
}

#[test]
fn gles_premultiplied_shm_preserves_all_alpha_codes_and_composites() {
    use super::*;
    use crate::egl_renderer::{
        geometry::SurfaceConsumerPlan,
        resources::{ResourceTelemetry, surface::SurfaceResourceInputs},
    };
    use oblivion_one::render_backend::buffer::{
        BufferSize, CommittedSurfaceBuffer, DrmFormat, SurfaceRgbTransfer,
    };
    let mut h = GlesEffectTestHarness::new(256, 1);
    let mut surface = test_shm_surface(RenderableSurfaceDamage::Full);
    surface.width = 256;
    surface.height = 1;
    let pixels: Vec<u32> = (0..=255u32)
        .map(|a| {
            if a == 0 {
                return 0x00ffffff;
            } // malformed hidden RGB must not leak.
            (a << 24) | (a << 16) | ((a / 2) << 8) | (a / 4)
        })
        .collect();
    surface.buffer = CommittedSurfaceBuffer::shm_snapshot_with_format(
        surface.buffer_identity().clone(),
        BufferSize::new(256, 1).unwrap(),
        pixels,
        DrmFormat::Argb8888,
    );
    let mut plan = SurfaceConsumerPlan::default();
    plan.add_surface(surface.surface_id);
    plan.finish();
    let mut stats = Default::default();
    for (transfer, tf) in [
        (SurfaceRgbTransfer::Linear, Transfer::Linear),
        (SurfaceRgbTransfer::Gamma22, Transfer::Gamma22),
    ] {
        assert!(surface.buffer.set_rgb_transfer(transfer));
        h.renderer
            .resources
            .reconcile_surface_resource_lifetimes(
                &h.gl,
                &h.egl,
                h.display,
                std::slice::from_ref(&surface),
                &[],
                None,
                &mut ResourceTelemetry::new(&mut stats),
            )
            .unwrap();
        h.renderer
            .resources
            .realize_surface_resources_for_consumers(
                &h.gl,
                &h.egl,
                h.display,
                SurfaceResourceInputs {
                    canonical: std::slice::from_ref(&surface),
                    lifecycle: &[],
                    client_cursor: None,
                },
                &plan,
                || false,
                &[],
                &mut ResourceTelemetry::new(&mut stats),
            )
            .unwrap();
        let scene = &mut h.renderer.scene_state;
        scene.vertices.clear();
        scene.commands.clear();
        push_draw_command(
            &mut scene.vertices,
            &mut scene.commands,
            EglDrawLayer::Surface(surface.surface_id),
            EglRect::new(0., 0., 256., 1.),
            256,
            1,
            OutputFramebufferOrigin::BottomLeft,
        );
        scene.presentation_opacities = vec![1.];
        scene
            .scene_region_plan
            .build(&scene.commands, &[OutputRect::new(0, 0, 256, 1)]);
        let reference =
            RgbTransform::new(enc(Gamut::Srgb, tf), enc(Gamut::Srgb, Transfer::Srgb)).unwrap();
        for background in [[0u8, 0, 0, 0], [17, 83, 197, 255]] {
            unsafe {
                h.gl.disable(glow::SCISSOR_TEST);
                h.gl.disable(glow::DITHER);
                h.gl.clear_color(
                    background[0] as f32 / 255.,
                    background[1] as f32 / 255.,
                    background[2] as f32 / 255.,
                    background[3] as f32 / 255.,
                );
                h.gl.clear(glow::COLOR_BUFFER_BIT);
            }
            h.renderer
                .effect_execution_context()
                .draw_scene_region_plan()
                .unwrap();
            let actual = read_effect_test_pixels(&h.gl, 256, 1);
            let mut max_error = 0u8;
            for (a, p) in actual.chunks_exact(4).enumerate() {
                let alpha = a as f64 / 255.;
                let straight = if a == 0 {
                    [0.; 3]
                } else {
                    [1., (a / 2) as f64 / a as f64, (a / 4) as f64 / a as f64]
                };
                let converted = reference.evaluate(straight).unwrap();
                for c in 0..3 {
                    let stored = (converted[c] * a as f64).round();
                    let expected = (stored + f64::from(background[c]) * (1. - alpha)).round() as u8;
                    max_error = max_error.max(p[c].abs_diff(expected));
                    assert!(
                        p[c].abs_diff(expected) <= 1,
                        "{transfer:?} alpha {a}, channel {c}, got {p:?}, expected {expected}"
                    );
                }
                assert_eq!(
                    p[3],
                    if background[3] == 0 { a as u8 } else { 255 },
                    "alpha code {a}"
                );
            }
            eprintln!(
                "{transfer:?}: 256 alpha codes, background {background:?}, max RGB code error {max_error}"
            );
        }
    }
}

#[cfg(feature = "vulkan-yuv")]
#[path = "rgb_pending_gate.rs"]
mod rgb_pending_gate;

/// Exercise the production conversion shader with a real imported texture.
/// For layouts not yet admitted by the internal surface contract, this
/// remains a diagnostic and does not publish a converted surface.
pub(crate) fn qualify_native_rgb_source(
    renderer: &mut crate::egl_renderer::GlesSceneRenderer,
    gl: &glow::Context,
    egl: &crate::egl_renderer::EglInstance,
    display: khronos_egl::Display,
    functions: crate::egl_renderer::native_fence::NativeFenceFunctions,
    handle: &oblivion_one::render_backend::buffer::DmabufBufferHandle,
    early_target: Option<&crate::egl_renderer::screencopy_blit::DmabufRenderTarget>,
) -> crate::egl_renderer::RendererResult<()> {
    use super::*;
    use crate::egl_renderer::native_fence::{NativeRenderFence, wait_native_acquire};
    use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
    // Attach the producer's write fence to the DMA-BUF reservation before
    // consuming it. No glFinish between the producer and conversion.
    #[repr(C)]
    struct SyncFile {
        flags: u32,
        fd: i32,
    }
    let source_fd = handle.planes()[0].fd();
    let size = handle.size();
    let (w, h) = (size.width, size.height);
    let (wi, hi) = (i32::try_from(w)?, i32::try_from(h)?);
    let preserve_alpha =
        handle.format() == oblivion_one::render_backend::buffer::DrmFormat::Argb8888;
    // Integer premultiplied codes: alpha ramp spans every code on large
    // extents. Include transparent, low-alpha and fully opaque samples.
    let input = move |x: u32, y: u32, iteration: usize| -> [u8; 4] {
        let quadrant = usize::from(x >= w / 2) + 2 * usize::from(y >= h / 2);
        let index = (quadrant + iteration) % 4;
        let rgb = [[64u8, 128, 192], [192, 32, 96], [17, 231, 53], [251, 89, 7]][index];
        let alpha = if preserve_alpha {
            ((x + 17 * y + iteration as u32 * 53) % 256) as u8
        } else {
            255
        };
        [
            ((u16::from(rgb[0]) * u16::from(alpha) + 127) / 255) as u8,
            ((u16::from(rgb[1]) * u16::from(alpha) + 127) / 255) as u8,
            ((u16::from(rgb[2]) * u16::from(alpha) + 127) / 255) as u8,
            alpha,
        ]
    };

    let import = |fence: &OwnedFd, flags: u32| -> std::io::Result<()> {
        let mut data = SyncFile {
            flags,
            fd: fence.as_raw_fd(),
        };
        if unsafe {
            libc::ioctl(
                source_fd.as_raw_fd(),
                (1 << 30) | (8 << 16) | (98 << 8) | 3,
                &mut data,
            )
        } < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    };
    let export = |flags: u32| -> std::io::Result<OwnedFd> {
        let mut data = SyncFile { flags, fd: -1 };
        if unsafe {
            libc::ioctl(
                source_fd.as_raw_fd(),
                (3u64 << 30) | (8 << 16) | (98 << 8) | 2,
                &mut data,
            )
        } < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        if data.fd < 0 {
            return Err(std::io::Error::other("invalid exported fence"));
        }
        Ok(unsafe { OwnedFd::from_raw_fd(data.fd) })
    };
    // Keep the consumer current on this thread. The producer uses a
    // distinct, non-shared EGL context on a scoped worker thread.
    let consumer_context = egl
        .get_current_context()
        .ok_or_else(|| std::io::Error::other("missing consumer context"))?;
    let config_id = egl.query_context(display, consumer_context, khronos_egl::CONFIG_ID)?;
    let mut configs = Vec::with_capacity(1);
    egl.choose_config(
        display,
        &[khronos_egl::CONFIG_ID, config_id, khronos_egl::NONE],
        &mut configs,
    )?;
    let config_bits = configs
        .first()
        .ok_or_else(|| std::io::Error::other("missing producer config"))?
        .as_ptr() as usize;
    let display_bits = display.as_ptr() as usize;
    let reference = RgbTransform::new(
        enc(Gamut::Srgb, Transfer::Linear),
        enc(Gamut::Srgb, Transfer::Srgb),
    )
    .unwrap();
    let expected_pixel = |x, y, iteration| {
        let p = input(x, y, iteration);
        let a = p[3];
        if a == 0 {
            return [0; 4];
        }
        let rgb = reference
            .evaluate([
                f64::from(p[0]) / f64::from(a),
                f64::from(p[1]) / f64::from(a),
                f64::from(p[2]) / f64::from(a),
            ])
            .unwrap();
        [
            (rgb[0] * f64::from(a)).round() as u8,
            (rgb[1] * f64::from(a)).round() as u8,
            (rgb[2] * f64::from(a)).round() as u8,
            a,
        ]
    };
    let state = GlesRgbTransform::new(&reference).unwrap();
    let vertex = "#version 300 es\nvoid main(){vec2 p=vec2(float((gl_VertexID<<1)&2),float(gl_VertexID&2));gl_Position=vec4(p*2.0-1.0,0.0,1.0);}";
    let fragment = format!(
        "#version 300 es\nprecision highp float;precision highp int;uniform highp sampler2D u_source;uniform highp int u_preserve_alpha;out vec4 result;\n{OPAQUE_RGB_GLSL}\nvoid main(){{vec4 src=texelFetch(u_source,ivec2(gl_FragCoord.xy),0);result=u_preserve_alpha!=0?typhon_premultiplied_rgb_transform(src):vec4(typhon_opaque_rgb_transform(src.rgb),1.0);}}"
    );
    let program = crate::egl_renderer::program::create_program_from_sources(gl, vertex, &fragment)?;
    let vao = unsafe { gl.create_vertex_array().map_err(std::io::Error::other)? };
    let output = unsafe { gl.create_texture().map_err(std::io::Error::other)? };
    let fbo = unsafe { gl.create_framebuffer().map_err(std::io::Error::other)? };
    // Separate opt-in instrumentation: producer readback is deliberately
    // serializing; consumer capture adds a GPU draw but no CPU wait
    // before the read fence is published.
    let trace_producer = std::env::var_os("TYPHON_TEST_RGB_TRACE_PRODUCER").is_some();
    let trace_async_producer = std::env::var_os("TYPHON_TEST_RGB_TRACE_ASYNC_PRODUCER").is_some();
    assert!(
        !(trace_producer && trace_async_producer),
        "choose one producer capture mode"
    );
    let trace_source = std::env::var_os("TYPHON_TEST_RGB_TRACE_SOURCE").is_some();
    let trace_fences = std::env::var_os("TYPHON_TEST_RGB_TRACE_FENCES").is_some();
    let raw_output = if trace_source {
        Some(unsafe { gl.create_texture().map_err(std::io::Error::other)? })
    } else {
        None
    };
    let fence_state = |fd: &OwnedFd| {
        let mut p = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut p, 1, 0) };
        let info = oblivion_one::native::sync_file::query_sync_file_info(fd.as_fd());
        format!("poll={ready}, revents={:#x}, info={info:?}", p.revents)
    };
    let post_failure = std::env::var_os("TYPHON_TEST_RGB_POST_FAILURE").is_some();
    let consumer_first_retry = std::env::var_os("TYPHON_TEST_RGB_CONSUMER_FIRST_RETRY").is_some();
    assert!(
        !consumer_first_retry || post_failure,
        "consumer-first retry requires post-failure inspection"
    );
    assert!(
        !post_failure || (trace_source && !trace_producer && !trace_async_producer),
        "post-failure capture requires raw consumer tracing without prior producer capture"
    );
    // Diagnostic-only interventions. The delay starts after the acquire
    // wait has been queued, not necessarily after GPU completion.
    let pre_sample_delay_us = std::env::var("TYPHON_TEST_RGB_PRE_SAMPLE_DELAY_US")
        .map(|s| s.parse::<u64>().expect("invalid pre-sample delay"))
        .unwrap_or(0);
    assert!(
        pre_sample_delay_us <= 10_000,
        "pre-sample delay exceeds diagnostic bound"
    );
    let pre_sample_finish = std::env::var_os("TYPHON_TEST_RGB_PRE_SAMPLE_FINISH").is_some();
    let retry_probe =
        std::env::var("TYPHON_TEST_RGB_RETRY_PROBE").unwrap_or_else(|_| "none".into());
    assert!(matches!(retry_probe.as_str(), "none" | "stored" | "source"));
    assert!(
        retry_probe == "none" || consumer_first_retry,
        "retry probe requires consumer-first retry"
    );
    let serialized = std::env::var_os("TYPHON_TEST_RGB_SERIALIZED_CONTROL").is_some();
    // Split the two effects of the serialized diagnostic. Neither
    // independent control changes the reservation fence exchange.
    let defer_next_write = post_failure
        || serialized
        || std::env::var_os("TYPHON_TEST_RGB_DEFER_NEXT_WRITE").is_some();
    let finish_producer =
        serialized || std::env::var_os("TYPHON_TEST_RGB_FINISH_PRODUCER").is_some();
    let producer_submit =
        std::env::var("TYPHON_TEST_RGB_PRODUCER_SUBMIT").unwrap_or_else(|_| "baseline".into());
    assert!(matches!(
        producer_submit.as_str(),
        "baseline" | "flush" | "unbind"
    ));

    // Reservation-only is the baseline. Direct controls keep the exact
    // exported producer/consumer sync-files in addition to the reservation
    // dependencies, not a substitute for external ownership ordering.
    let direct = std::env::var_os("TYPHON_TEST_RGB_DIRECT_FENCES").is_some();
    let host_wait = std::env::var_os("TYPHON_TEST_RGB_HOST_FENCES").is_some();
    assert!(!(serialized && (direct || host_wait)) && !(direct && host_wait));
    let wait_exact =
        |egl: &crate::egl_renderer::EglInstance, display, fence: OwnedFd| -> RendererResult<()> {
            if host_wait {
                let mut poll = libc::pollfd {
                    fd: fence.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let ready = unsafe { libc::poll(&mut poll, 1, 2000) };
                if ready <= 0
                    || poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
                    || poll.revents & libc::POLLIN == 0
                {
                    return Err(std::io::Error::other("exact fence host wait failed").into());
                }
                Ok(())
            } else {
                wait_native_acquire(egl, display, fence)
            }
        };
    let import_timing =
        std::env::var("TYPHON_TEST_RGB_IMPORT_TIMING").unwrap_or_else(|_| "early".into());
    assert!(matches!(
        import_timing.as_str(),
        "early" | "producer-first" | "submitted" | "completed"
    ));
    assert_eq!(early_target.is_some(), import_timing == "early");
    let initial_clear = std::env::var_os("TYPHON_TEST_RGB_INITIAL_CLEAR").is_some();
    let producer_first = import_timing == "producer-first";
    let report_raw = |stage: &str, iteration: usize, pixels: &[u8]| {
        let mut count = 0;
        let mut first = None;
        for (index, p) in pixels.chunks_exact(4).enumerate() {
            let (x, y) = (index as u32 % w, index as u32 / w);
            let want = input(x, y, iteration);
            if p != want {
                count += 1;
                first.get_or_insert((x, y, want, [p[0], p[1], p[2], p[3]]));
            }
        }
        eprintln!(
            "RGB post-failure {stage} iteration {iteration}: {count}/{} raw mismatches; first {first:?}",
            w * h
        );
    };
    enum ProducerCommand {
        Write(usize, Option<OwnedFd>),
        Inspect(usize),
    }
    let mut late_target = None;
    let result = std::thread::scope(|scope| -> RendererResult<()> {
        let (commands_tx, commands_rx) = std::sync::mpsc::channel::<ProducerCommand>();
        let (inspected_tx, inspected_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let (submitted_tx, submitted_rx) = std::sync::mpsc::channel::<Result<OwnedFd, String>>();
        let (imported_tx, imported_rx) = std::sync::mpsc::channel::<()>();

        // EGL display/config handles are valid throughout the scope;
        // each context and its GL objects are used on their own thread.
        let producer=scope.spawn(move || -> Result<(),String>{
            let run=||->RendererResult<()>{
                let egl=unsafe{crate::egl_renderer::EglInstance::load_required()}
                    .map_err(|e|std::io::Error::other(e.to_string()))?;
                let display=unsafe{khronos_egl::Display::from_ptr(display_bits as _)};
                let config=unsafe{khronos_egl::Config::from_ptr(config_bits as _)};
                egl.bind_api(khronos_egl::OPENGL_ES_API)?;
                let producer_context=egl.create_context(display,config,None,&[khronos_egl::CONTEXT_CLIENT_VERSION,3,khronos_egl::NONE])?;
                struct ContextOwner<'a>{egl:&'a crate::egl_renderer::EglInstance,display:khronos_egl::Display,context:khronos_egl::Context}
                impl Drop for ContextOwner<'_>{
                    fn drop(&mut self){
                        let _=self.egl.make_current(self.display,None,None,None);
                        let _=self.egl.destroy_context(self.display,self.context);
                    }
                }
                let _owner=ContextOwner{egl:&egl,display,context:producer_context};
                egl.make_current(display,None,None,Some(producer_context))?;
                let functions=crate::egl_renderer::native_fence::NativeFenceFunctions::load(&egl,display)?;
    let producer_gl = unsafe {
        glow::Context::from_loader_function(|name| {
            egl.get_proc_address(name)
                .map(|p| p as *const std::ffi::c_void)
                .unwrap_or(std::ptr::null())
        })
    };
    let producer_target = crate::egl_renderer::screencopy_blit::DmabufRenderTarget::import(
        &egl,
        display,
        &producer_gl,
        crate::egl_renderer::load_egl_image_target_texture_2d(&egl)
            .ok_or_else(|| std::io::Error::other("producer image import unavailable"))?,
        handle,
    )?;
    if producer_first {
        imported_tx.send(()).map_err(std::io::Error::other)?;
    }
    let producer_pattern = unsafe {
        producer_gl
            .create_texture()
            .map_err(std::io::Error::other)?
    };
    let producer_vao = unsafe {
        producer_gl
            .create_vertex_array()
            .map_err(std::io::Error::other)?
    };
    let producer_program = crate::egl_renderer::program::create_program_from_sources(
        &producer_gl,
        "#version 300 es\nvoid main(){vec2 p=vec2(float((gl_VertexID<<1)&2),float(gl_VertexID&2));gl_Position=vec4(p*2.0-1.0,0.0,1.0);}",
        "#version 300 es\nprecision highp float;uniform highp sampler2D u_source;out vec4 result;void main(){result=texelFetch(u_source,ivec2(gl_FragCoord.xy),0);}",
    )?;

                // Keep one PBO per submission: iteration one cannot
                // overwrite the evidence from iteration zero. Mapping is
                // deferred until the consumer closes the command channel.
                let mut captures=Vec::new();
                let capture_bytes=i32::try_from(u64::from(w)*u64::from(h)*4)?;
                if trace_async_producer {
                    unsafe{
                        for _ in 0..2 {
                            let pbo=producer_gl.create_buffer().map_err(std::io::Error::other)?;
                            producer_gl.bind_buffer(glow::PIXEL_PACK_BUFFER,Some(pbo));
                            producer_gl.buffer_data_size(glow::PIXEL_PACK_BUFFER,capture_bytes,glow::STREAM_READ);
                            captures.push((pbo,false));
                        }
                        producer_gl.bind_buffer(glow::PIXEL_PACK_BUFFER,None);
                    }
                }
                let worker_result=(||->RendererResult<()>{
                    while let Ok(command)=commands_rx.recv(){
                        let (iteration,previous_read)=match command {
                            ProducerCommand::Write(iteration, previous_read)=>(iteration,previous_read),
                            ProducerCommand::Inspect(iteration)=>{
                                // Consumer has already completed readback; no next write
                                // has been queued. This is the first added producer GPU work.
                                let result=unsafe {
                                    producer_gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(producer_target.framebuffer()));
                                    let pixels=read_effect_test_pixels(&producer_gl,w,h);
                                    let error=producer_gl.get_error();
                                    if error==glow::NO_ERROR {
                                        report_raw("producer framebuffer",iteration,&pixels);
                                        Ok(())
                                    } else {
                                        Err(format!("producer post-failure readback GL {error:#x}"))
                                    }
                                };
                                if inspected_tx.send(result).is_err(){break;}
                                continue;
                            }
                        };
                        let result=(||->RendererResult<OwnedFd>{
                            unsafe{
                // A new write must also wait for any previous readers.
                wait_native_acquire(&egl, display, export(3)?)?;
                if let Some(fence)=previous_read{wait_exact(&egl,display,fence)?;}
                producer_gl
                    .bind_framebuffer(glow::FRAMEBUFFER, Some(producer_target.framebuffer()));
                producer_gl.viewport(0, 0, wi, hi);
                producer_gl.disable(glow::DITHER);
                producer_gl.disable(glow::BLEND);
                producer_gl.color_mask(true, true, true, true);
                producer_gl.disable(glow::SCISSOR_TEST);
                // Private diagnostic allocation only: initialize before
                // the first pattern draw, in the same command stream.
                // No CPU wait or new fence is introduced.
                if iteration==0 && initial_clear {
                    producer_gl.clear_color(0.125,0.25,0.5,1.0);
                    producer_gl.clear(glow::COLOR_BUFFER_BIT);
                }
                let pattern: Vec<u8> = (0..h)
                    .flat_map(|y| (0..w).flat_map(move |x| input(x, y, iteration)))
                    .collect();
                producer_gl.active_texture(glow::TEXTURE0);
                producer_gl.bind_texture(glow::TEXTURE_2D, Some(producer_pattern));
                producer_gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MIN_FILTER,
                    glow::NEAREST as i32,
                );
                producer_gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MAG_FILTER,
                    glow::NEAREST as i32,
                );
                producer_gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    wi,
                    hi,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&pattern)),
                );
                producer_gl.use_program(Some(producer_program));
                producer_gl.bind_vertex_array(Some(producer_vao));
                producer_gl.uniform_1_i32(
                    producer_gl
                        .get_uniform_location(producer_program, "u_source")
                        .as_ref(),
                    0,
                );
                producer_gl.draw_arrays(glow::TRIANGLES, 0, 3);
                if producer_gl.get_error() != glow::NO_ERROR {
                    return Err(std::io::Error::other("producer pattern draw failed").into());
                }
                if trace_producer {
                    let raw=read_effect_test_pixels(&producer_gl,w,h);
                    let count=raw.chunks_exact(4).zip(pattern.chunks_exact(4))
                        .filter(|(a,b)|a!=b).count();
                    if count!=0 || producer_gl.get_error()!=glow::NO_ERROR {
                        let first=raw.chunks_exact(4).zip(pattern.chunks_exact(4)).enumerate()
                            .find(|(_, (a,b))|a!=b);
                        return Err(std::io::Error::other(format!("producer local iteration {iteration}: {count}/{} raw mismatches; first {first:?}",w*h)).into());
                    }
                    eprintln!("RGB producer local iteration {iteration}: {} raw pixels exact",w*h);
                }
                if trace_async_producer {
                    let (pbo,queued)=&mut captures[iteration];
                    producer_gl.bind_buffer(glow::PIXEL_PACK_BUFFER,Some(*pbo));
                    producer_gl.pixel_store_i32(glow::PACK_ALIGNMENT,1);
                    producer_gl.pixel_store_i32(glow::PACK_ROW_LENGTH,0);
                    producer_gl.pixel_store_i32(glow::PACK_SKIP_ROWS,0);
                    producer_gl.pixel_store_i32(glow::PACK_SKIP_PIXELS,0);
                    producer_gl.read_pixels(0,0,wi,hi,glow::RGBA,glow::UNSIGNED_BYTE,glow::PixelPackData::BufferOffset(0));
                    producer_gl.bind_buffer(glow::PIXEL_PACK_BUFFER,None);
                    if producer_gl.get_error()!=glow::NO_ERROR{
                        return Err(std::io::Error::other("producer PBO capture failed").into());
                    }
                    *queued=true;
                }
                // Diagnostic only: distinguish an extra nonblocking
                // submission from ending the draw-FBO binding before the fence.
                match producer_submit.as_str() {
                    "flush" => producer_gl.flush(),
                    "unbind" => producer_gl.bind_framebuffer(glow::FRAMEBUFFER,None),
                    _ => {}
                }
                let producer =
                    NativeRenderFence::export_submission_fd(&egl, display, &producer_gl, functions)?;
                import(&producer, 2)?; // DMA_BUF_SYNC_WRITE
                if finish_producer {producer_gl.finish();} // diagnostic control only
                Ok(producer)
                            }
                        })();
                        let failed=result.is_err();
                        if submitted_tx.send(result.map_err(|e|e.to_string())).is_err()||failed{break;}
                    }
                    Ok(())
                })();
    // No mapping, polling or glFinish before the consumer submissions
    // in this mode. A PBO read can still change driver scheduling.
    let mut capture_error=None;
    unsafe {
        for (iteration,(pbo,queued)) in captures.into_iter().enumerate(){
            if queued{
                producer_gl.bind_buffer(glow::PIXEL_PACK_BUFFER,Some(pbo));
                let ptr=producer_gl.map_buffer_range(glow::PIXEL_PACK_BUFFER,0,capture_bytes,glow::MAP_READ_BIT);
                if ptr.is_null(){
                    capture_error=Some(std::io::Error::other("producer PBO map failed"));
                }else{
                    let raw=std::slice::from_raw_parts(ptr,capture_bytes as usize);
                    let mut count=0;let mut first=None;
                    for (index,p) in raw.chunks_exact(4).enumerate(){
                        let (x,y)=(index as u32%w,index as u32/w);
                        let want=input(x,y,iteration);
                        if p!=want{count+=1;first.get_or_insert((x,y,want,[p[0],p[1],p[2],p[3]]));}
                    }
                    producer_gl.unmap_buffer(glow::PIXEL_PACK_BUFFER);
                    eprintln!("RGB producer deferred iteration {iteration}: {count}/{} mismatches; first {first:?}",w*h);
                    if count!=0{
                        capture_error=Some(std::io::Error::other(format!("producer deferred capture iteration {iteration}: {count}/{} mismatches",w*h)));
                    }
                }
                producer_gl.bind_buffer(glow::PIXEL_PACK_BUFFER,None);
            }
            producer_gl.delete_buffer(pbo);
        }
        if producer_gl.get_error()!=glow::NO_ERROR && trace_async_producer {
            capture_error=Some(std::io::Error::other("producer deferred capture GL error"));
        }
        producer_gl.use_program(None);
        producer_gl.bind_vertex_array(None);
        producer_gl.delete_program(producer_program);
        producer_gl.delete_vertex_array(producer_vao);
        producer_gl.delete_texture(producer_pattern);
    }
    producer_target.destroy(&producer_gl, &egl, display);

                worker_result?;
                if let Some(error)=capture_error{return Err(error.into());}
                Ok(())
            };
            let result=run().map_err(|e|e.to_string());
            result
        });
        if producer_first {
            imported_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .map_err(|e| {
                    std::io::Error::other(format!("producer import acknowledgement: {e}"))
                })?;
            late_target = Some(
                crate::egl_renderer::screencopy_blit::DmabufRenderTarget::import(
                    egl,
                    display,
                    gl,
                    crate::egl_renderer::load_egl_image_target_texture_2d(egl).ok_or_else(
                        || std::io::Error::other("producer-first consumer import unavailable"),
                    )?,
                    handle,
                )?,
            );
        }
        // Queue the first producer before beginning consumer work.
        commands_tx
            .send(ProducerCommand::Write(0, None))
            .map_err(std::io::Error::other)?;
        let result = (|| -> RendererResult<()> {
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(output));
                gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, wi, hi);
                if let Some(raw) = raw_output {
                    gl.bind_texture(glow::TEXTURE_2D, Some(raw));
                    gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, wi, hi);
                }
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(output),
                    0,
                );
                if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                    return Err(std::io::Error::other("qualification output incomplete").into());
                }
                gl.disable(glow::BLEND);
                gl.disable(glow::SCISSOR_TEST);
                gl.disable(glow::DITHER);
                gl.color_mask(true, true, true, true);
                for iteration in 0..2 {
                    let producer_fence = submitted_rx
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .map_err(|e| {
                            std::io::Error::other(format!("producer acknowledgement: {e}"))
                        })?
                        .map_err(std::io::Error::other)?;
                    let acquire = export(1)?;
                    let trace = if trace_fences {
                        eprintln!(
                            "RGB iteration {iteration} before wait: producer [{}], reservation [{}]",
                            fence_state(&producer_fence),
                            fence_state(&acquire)
                        );
                        Some((producer_fence.try_clone()?, acquire.try_clone()?))
                    } else {
                        None
                    };

                    let mut poll = libc::pollfd {
                        fd: acquire.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let status = libc::poll(&mut poll, 1, 0);
                    if status < 0
                        || poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
                    {
                        return Err(std::io::Error::other("producer fence poll failed").into());
                    }
                    if status == 0 {
                        eprintln!(
                            "RGB producer reservation fence observed pending before EGL GPU wait"
                        );
                    }
                    // This control changes only the first consumer import.
                    // Keep the producer and reservation path identical.
                    if iteration == 0 && early_target.is_none() && late_target.is_none() {
                        if import_timing == "completed" {
                            let mut p = libc::pollfd {
                                fd: producer_fence.as_raw_fd(),
                                events: libc::POLLIN,
                                revents: 0,
                            };
                            let ready = libc::poll(&mut p, 1, 2000);
                            if ready <= 0
                                || p.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
                                || p.revents & libc::POLLIN == 0
                            {
                                return Err(std::io::Error::other(
                                    "late import producer wait failed",
                                )
                                .into());
                            }
                        }
                        late_target = Some(
                            crate::egl_renderer::screencopy_blit::DmabufRenderTarget::import(
                                egl,
                                display,
                                gl,
                                crate::egl_renderer::load_egl_image_target_texture_2d(egl)
                                    .ok_or_else(|| {
                                        std::io::Error::other("late RGB import unavailable")
                                    })?,
                                handle,
                            )?,
                        );
                        eprintln!(
                            "RGB consumer import timing {import_timing}: producer [{}]",
                            fence_state(&producer_fence)
                        );
                    }
                    wait_native_acquire(egl, display, acquire)?;
                    if direct || host_wait {
                        wait_exact(egl, display, producer_fence)?;
                    }
                    if pre_sample_delay_us != 0 {
                        std::thread::sleep(std::time::Duration::from_micros(pre_sample_delay_us));
                    }
                    if pre_sample_finish {
                        gl.finish(); // diagnostic consumer-side queue drain
                    }
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                    // Viewport is per-context, not shared with the producer.
                    gl.viewport(0, 0, wi, hi);
                    gl.use_program(Some(program));
                    gl.bind_vertex_array(Some(vao));
                    gl.active_texture(glow::TEXTURE0);
                    let target = early_target
                        .or(late_target.as_ref())
                        .ok_or_else(|| std::io::Error::other("consumer import missing"))?;
                    gl.bind_texture(glow::TEXTURE_2D, Some(target.texture()));
                    gl.tex_parameter_i32(
                        glow::TEXTURE_2D,
                        glow::TEXTURE_MIN_FILTER,
                        glow::NEAREST as i32,
                    );
                    gl.tex_parameter_i32(
                        glow::TEXTURE_2D,
                        glow::TEXTURE_MAG_FILTER,
                        glow::NEAREST as i32,
                    );
                    let loc = |n: &str| gl.get_uniform_location(program, n);
                    gl.uniform_1_i32(loc("u_source").as_ref(), 0);
                    gl.uniform_1_i32(loc("u_preserve_alpha").as_ref(), i32::from(preserve_alpha));
                    gl.uniform_1_i32(loc("u_decode").as_ref(), state.decode);
                    gl.uniform_1_i32(loc("u_encode").as_ref(), state.encode);
                    gl.uniform_1_i32(loc("u_identity").as_ref(), i32::from(state.identity));
                    for (i, row) in state.rows.iter().enumerate() {
                        gl.uniform_3_f32_slice(
                            loc(["u_row0", "u_row1", "u_row2"][i]).as_ref(),
                            row,
                        );
                    }
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                    // Capture raw sampling in a private attachment before
                    // releasing the source to the next producer. Readback
                    // happens only after the shared read fence is submitted.
                    if let Some(raw) = raw_output {
                        gl.framebuffer_texture_2d(
                            glow::FRAMEBUFFER,
                            glow::COLOR_ATTACHMENT0,
                            glow::TEXTURE_2D,
                            Some(raw),
                            0,
                        );
                        if gl.check_framebuffer_status(glow::FRAMEBUFFER)
                            != glow::FRAMEBUFFER_COMPLETE
                        {
                            return Err(std::io::Error::other("raw capture incomplete").into());
                        }
                        gl.uniform_1_i32(loc("u_identity").as_ref(), 1);
                        gl.draw_arrays(glow::TRIANGLES, 0, 3);
                        gl.framebuffer_texture_2d(
                            glow::FRAMEBUFFER,
                            glow::COLOR_ATTACHMENT0,
                            glow::TEXTURE_2D,
                            Some(output),
                            0,
                        );
                    }
                    let consumer =
                        NativeRenderFence::export_submission_fd(egl, display, gl, functions)?;
                    import(&consumer, 1)?;
                    let completion_trace = if trace_fences {
                        Some(consumer.try_clone()?)
                    } else {
                        None
                    };
                    if let Some(fd) = completion_trace.as_ref() {
                        eprintln!(
                            "RGB iteration {iteration} after read submit: [{}]",
                            fence_state(fd)
                        );
                    }
                    let deferred_read =
                        if iteration == 0 && defer_next_write && (direct || host_wait) {
                            Some(consumer.try_clone()?)
                        } else {
                            None
                        };
                    if iteration == 0 && !defer_next_write {
                        commands_tx
                            .send(ProducerCommand::Write(
                                1,
                                (direct || host_wait).then_some(consumer),
                            ))
                            .map_err(std::io::Error::other)?;
                    }
                    let pixels = read_effect_test_pixels(gl, w, h);
                    let mut raw_mismatch = 0;
                    if let Some(raw) = raw_output {
                        gl.framebuffer_texture_2d(
                            glow::FRAMEBUFFER,
                            glow::COLOR_ATTACHMENT0,
                            glow::TEXTURE_2D,
                            Some(raw),
                            0,
                        );
                        let sampled = read_effect_test_pixels(gl, w, h);
                        gl.framebuffer_texture_2d(
                            glow::FRAMEBUFFER,
                            glow::COLOR_ATTACHMENT0,
                            glow::TEXTURE_2D,
                            Some(output),
                            0,
                        );
                        let mut count = 0;
                        let mut first = None;
                        for (index, p) in sampled.chunks_exact(4).enumerate() {
                            let (x, y) = (index as u32 % w, index as u32 / w);
                            let want = input(x, y, iteration);
                            if p != want {
                                count += 1;
                                first.get_or_insert((x, y, want, [p[0], p[1], p[2], p[3]]));
                            }
                        }
                        raw_mismatch = count;
                        eprintln!(
                            "RGB consumer raw iteration {iteration}: {count}/{} mismatches; first {first:?}",
                            w * h
                        );
                    }
                    if let (Some((producer, reservation)), Some(completion)) =
                        (trace.as_ref(), completion_trace.as_ref())
                    {
                        eprintln!(
                            "RGB iteration {iteration} after readback: producer [{}], reservation [{}], consumer [{}]",
                            fence_state(producer),
                            fence_state(reservation),
                            fence_state(completion)
                        );
                    }
                    let mut count = 0;
                    let mut first = None;
                    let mut max_delta = 0u8;
                    for (index, pixel) in pixels.chunks_exact(4).enumerate() {
                        let (x, y) = ((index as u32) % w, (index as u32) / w);
                        let want = expected_pixel(x, y, iteration);
                        let delta = (0..3).map(|c| pixel[c].abs_diff(want[c])).max().unwrap();
                        max_delta = max_delta.max(delta);
                        if delta > 1 || pixel[3] != want[3] {
                            count += 1;
                            first.get_or_insert((
                                x,
                                y,
                                want,
                                [pixel[0], pixel[1], pixel[2], pixel[3]],
                            ));
                        }
                    }
                    let error = gl.get_error();
                    if error != glow::NO_ERROR || count != 0 || raw_mismatch != 0 {
                        if post_failure && raw_mismatch != 0 && error == glow::NO_ERROR {
                            // Keep the original rejection even if a subsequent read
                            // makes the content visible or the diagnostic itself fails.
                            let inspect = (|| -> RendererResult<()> {
                                let raw = raw_output.expect("post-failure raw output");
                                let sample =
                                    |stage: &str, texture: glow::Texture| -> RendererResult<()> {
                                        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                                        gl.framebuffer_texture_2d(
                                            glow::FRAMEBUFFER,
                                            glow::COLOR_ATTACHMENT0,
                                            glow::TEXTURE_2D,
                                            Some(raw),
                                            0,
                                        );
                                        gl.viewport(0, 0, wi, hi);
                                        gl.use_program(Some(program));
                                        gl.bind_vertex_array(Some(vao));
                                        gl.active_texture(glow::TEXTURE0);
                                        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                                        gl.tex_parameter_i32(
                                            glow::TEXTURE_2D,
                                            glow::TEXTURE_MIN_FILTER,
                                            glow::NEAREST as i32,
                                        );
                                        gl.tex_parameter_i32(
                                            glow::TEXTURE_2D,
                                            glow::TEXTURE_MAG_FILTER,
                                            glow::NEAREST as i32,
                                        );
                                        gl.uniform_1_i32(loc("u_identity").as_ref(), 1);
                                        gl.draw_arrays(glow::TRIANGLES, 0, 3);
                                        let pixels = read_effect_test_pixels(gl, w, h);
                                        let error = gl.get_error();
                                        if error != glow::NO_ERROR {
                                            return Err(std::io::Error::other(format!(
                                                "{stage} readback GL {error:#x}"
                                            ))
                                            .into());
                                        }
                                        report_raw(stage, iteration, &pixels);
                                        Ok(())
                                    };
                                // No producer command, new import, or new write before this
                                // optional retry. Keep the original failure regardless.
                                if consumer_first_retry {
                                    // Read either the already-produced private capture or
                                    // the existing source FBO without submitting a new draw.
                                    // These probes run only after the initial mismatch.
                                    if retry_probe != "none" {
                                        let previous = gl.get_parameter_framebuffer(
                                            glow::READ_FRAMEBUFFER_BINDING,
                                        );
                                        if retry_probe == "stored" {
                                            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(fbo));
                                            gl.framebuffer_texture_2d(
                                                glow::READ_FRAMEBUFFER,
                                                glow::COLOR_ATTACHMENT0,
                                                glow::TEXTURE_2D,
                                                Some(raw),
                                                0,
                                            );
                                        } else {
                                            gl.bind_framebuffer(
                                                glow::READ_FRAMEBUFFER,
                                                Some(target.framebuffer()),
                                            );
                                        }
                                        let pixels = read_effect_test_pixels(gl, w, h);
                                        let error = gl.get_error();
                                        if retry_probe == "stored" {
                                            gl.framebuffer_texture_2d(
                                                glow::READ_FRAMEBUFFER,
                                                glow::COLOR_ATTACHMENT0,
                                                glow::TEXTURE_2D,
                                                Some(output),
                                                0,
                                            );
                                        }
                                        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, previous);
                                        if error != glow::NO_ERROR {
                                            return Err(std::io::Error::other(format!(
                                                "retry probe GL {error:#x}"
                                            ))
                                            .into());
                                        }
                                        report_raw(
                                            if retry_probe == "stored" {
                                                "stored capture reread"
                                            } else {
                                                "consumer source FBO read"
                                            },
                                            iteration,
                                            &pixels,
                                        );
                                    }
                                    sample("consumer-only original retry", target.texture())?;
                                }
                                commands_tx
                                    .send(ProducerCommand::Inspect(iteration))
                                    .map_err(std::io::Error::other)?;
                                inspected_rx
                                    .recv_timeout(std::time::Duration::from_secs(5))
                                    .map_err(std::io::Error::other)?
                                    .map_err(std::io::Error::other)?;
                                sample("original import retry", target.texture())?;
                                let fresh=crate::egl_renderer::screencopy_blit::DmabufRenderTarget::import(
                                    egl,display,gl,
                                    crate::egl_renderer::load_egl_image_target_texture_2d(egl)
                                        .ok_or_else(|| std::io::Error::other("fresh RGB import unavailable"))?,
                                    handle,
                                )?;
                                let result = sample("fresh import", fresh.texture());
                                fresh.destroy(gl, egl, display);
                                result
                            })();
                            if let Err(error) = inspect {
                                eprintln!("RGB post-failure inspection incomplete: {error}");
                            }
                        }
                        return Err(std::io::Error::other(format!("RGB iteration {iteration} mismatch {count}/{} pixels; raw mismatches {raw_mismatch}; max code delta {max_delta}; first {first:?}; GL {error:#x}",w*h)).into());
                    }
                    eprintln!(
                        "{} pixels matched four-quadrant pattern {iteration}; max code delta {max_delta}",
                        w * h
                    );
                    if iteration == 0 && defer_next_write {
                        commands_tx
                            .send(ProducerCommand::Write(1, deferred_read))
                            .map_err(std::io::Error::other)?;
                    }
                }
            }
            // Admit the exact allocation that passed readback, in this
            // renderer domain only. Then exercise the real resource path.
            if handle.rgb_transfer_candidate() {
                use crate::egl_renderer::{
                    geometry::SurfaceConsumerPlan,
                    resources::{ResourceTelemetry, surface::SurfaceResourceInputs},
                };
                use oblivion_one::render_backend::buffer::{
                    CommittedSurfaceBuffer, DmabufBufferHandle, DmabufPlane, SurfaceRgbTransfer,
                };
                let mut surface = test_shm_surface(RenderableSurfaceDamage::Full);
                surface.width = w;
                surface.height = h;
                surface.buffer = CommittedSurfaceBuffer::dmabuf_handle(
                    surface.buffer_identity().clone(),
                    handle.clone(),
                );
                assert!(
                    surface
                        .buffer
                        .set_rgb_transfer_candidate(SurfaceRgbTransfer::Linear)
                );
                let mut plan = SurfaceConsumerPlan::default();
                plan.add_surface(surface.surface_id);
                plan.finish();
                let mut stats = Default::default();
                let realize = |renderer: &mut GlesSceneRenderer,
                               surface: &RenderableSurface,
                               stats: &mut GlesSceneFrameStats| {
                    renderer.resources.realize_surface_resources_for_consumers(
                        gl,
                        egl,
                        display,
                        SurfaceResourceInputs {
                            canonical: std::slice::from_ref(surface),
                            lifecycle: &[],
                            client_cursor: None,
                        },
                        &plan,
                        || false,
                        &[],
                        &mut ResourceTelemetry::new(stats),
                    )
                };
                renderer.resources.reconcile_surface_resource_lifetimes(
                    gl,
                    egl,
                    display,
                    std::slice::from_ref(&surface),
                    &[],
                    None,
                    &mut ResourceTelemetry::new(&mut stats),
                )?;
                assert!(
                    realize(renderer, &surface, &mut stats).is_err(),
                    "unqualified source admitted"
                );
                renderer
                    .resources
                    .record_qualified_rgb_source(gl, egl, display, handle)?;
                #[cfg(feature = "vulkan-yuv")]
                if std::env::var_os("TYPHON_TEST_RGB_PENDING_GATE").is_some() {
                    use std::os::fd::AsFd;
                    let (gate, pending) = rgb_pending_gate::PendingGate::new()?;
                    let wait_ready = |fd: &OwnedFd, timeout: i32| -> std::io::Result<bool> {
                        let mut p = libc::pollfd {
                            fd: fd.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        let status = unsafe { libc::poll(&mut p, 1, timeout) };
                        if status < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        if p.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                            return Err(std::io::Error::other("controlled fence poll failed"));
                        }
                        Ok(status > 0 && p.revents & libc::POLLIN != 0)
                    };
                    let merged = oblivion_one::native::sync_file::merge_sync_files(
                        export(1)?.as_fd(),
                        pending.as_fd(),
                    )?;
                    import(&merged, 2)?;
                    gate.with_watchdog(|| {
                        assert!(!wait_ready(&export(1)?, 0)?, "writer fence was not pending");
                        realize(renderer, &surface, &mut stats)?;
                        let completion =
                            NativeRenderFence::export_submission_fd(egl, display, gl, functions)?;
                        assert!(
                            !wait_ready(&completion, 20)?,
                            "consumer completed before gate opened"
                        );
                        eprintln!(
                            "controlled pending DMA-BUF writer held GLES completion for 20 ms"
                        );
                        Ok(())
                    })?;
                } else {
                    realize(renderer, &surface, &mut stats)?;
                }
                #[cfg(not(feature = "vulkan-yuv"))]
                realize(renderer, &surface, &mut stats)?;
                let converted = renderer
                    .resources
                    .texture_view()
                    .texture_for_surface(surface.surface_id)
                    .ok_or_else(|| std::io::Error::other("qualified conversion missing"))?;
                let target = early_target
                    .or(late_target.as_ref())
                    .ok_or_else(|| std::io::Error::other("consumer import missing"))?;
                assert_ne!(converted, target.texture());
                // Copy the actual RGB10_A2 resource to the RGBA8 diagnostic
                // framebuffer without transforming it a second time.
                unsafe {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                    gl.viewport(0, 0, wi, hi);
                    gl.use_program(Some(program));
                    gl.bind_vertex_array(Some(vao));
                    gl.active_texture(glow::TEXTURE0);
                    gl.bind_texture(glow::TEXTURE_2D, Some(converted));
                    gl.uniform_1_i32(gl.get_uniform_location(program, "u_identity").as_ref(), 1);
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                    let pixels = read_effect_test_pixels(gl, w, h);
                    for (index, pixel) in pixels.chunks_exact(4).enumerate() {
                        let (x, y) = ((index as u32) % w, (index as u32) / w);
                        let want = expected_pixel(x, y, 1);
                        if (0..3).any(|c| pixel[c].abs_diff(want[c]) > 1) || pixel[3] != want[3] {
                            return Err(std::io::Error::other(format!("resource conversion mismatch at {x},{y}: expected {want:?}, actual {pixel:?}")).into());
                        }
                    }
                    if gl.get_error() != glow::NO_ERROR {
                        return Err(std::io::Error::other("resource conversion GL error").into());
                    }
                }
                // Even a separately owned alias to the same DMA-BUF with
                // identical metadata cannot borrow this authorization.
                let alias = DmabufBufferHandle::new(
                    handle.size(),
                    handle.format(),
                    vec![DmabufPlane::new(
                        handle.planes()[0].fd().try_clone_to_owned()?,
                        handle.planes()[0].descriptor(),
                    )],
                )
                .unwrap();
                let mut other = surface.clone();
                other.buffer =
                    CommittedSurfaceBuffer::dmabuf_handle(surface.buffer_identity().clone(), alias);
                assert!(
                    other
                        .buffer
                        .set_rgb_transfer_candidate(SurfaceRgbTransfer::Linear)
                );
                assert!(
                    realize(renderer, &other, &mut stats).is_err(),
                    "independent alias admitted"
                );
                renderer.resources.reconcile_surface_resource_lifetimes(
                    gl,
                    egl,
                    display,
                    &[],
                    &[],
                    None,
                    &mut ResourceTelemetry::new(&mut stats),
                )?;
                assert!(
                    realize(renderer, &surface, &mut stats).is_err(),
                    "retired proof reused"
                );
                eprintln!(
                    "{} actual packed resource pixels matched; unqualified, aliased and retired sources rejected",
                    w * h
                );
                if preserve_alpha {
                    // The independent producer has stopped writing. Its
                    // known CPU reference is independent of the consumer.
                    let mut expected = Vec::with_capacity((w * h * 4) as usize);
                    for y in 0..h {
                        for x in 0..w {
                            expected.extend_from_slice(&expected_pixel(x, y, 1));
                        }
                    }
                    let mut wrong = expected.clone();
                    wrong[3] ^= 255;
                    assert!(
                        renderer
                            .resources
                            .qualify_external_rgb_snapshot(
                                gl,
                                egl,
                                display,
                                &surface,
                                &wrong,
                                &mut ResourceTelemetry::new(&mut stats)
                            )
                            .is_err()
                    );
                    assert!(
                        realize(renderer, &surface, &mut stats).is_err(),
                        "mismatched reference admitted"
                    );
                    renderer.resources.qualify_external_rgb_snapshot(
                        gl,
                        egl,
                        display,
                        &surface,
                        &expected,
                        &mut ResourceTelemetry::new(&mut stats),
                    )?;
                    realize(renderer, &surface, &mut stats)?;
                    let mut next = surface.clone();
                    next.commit_sequence.0 += 1;
                    renderer.resources.reconcile_surface_resource_lifetimes(
                        gl,
                        egl,
                        display,
                        std::slice::from_ref(&next),
                        &[],
                        None,
                        &mut ResourceTelemetry::new(&mut stats),
                    )?;
                    assert!(
                        renderer
                            .resources
                            .texture_view()
                            .texture_for_surface(surface.surface_id)
                            .is_none(),
                        "stale conversion visible"
                    );
                    assert!(
                        realize(renderer, &next, &mut stats).is_err(),
                        "new commit inherited external proof"
                    );
                    renderer.resources.reconcile_surface_resource_lifetimes(
                        gl,
                        egl,
                        display,
                        &[],
                        &[],
                        None,
                        &mut ResourceTelemetry::new(&mut stats),
                    )?;
                    eprintln!(
                        "{w}x{h} read-only reference qualification passed; mismatch and new commit rejected"
                    );
                }
            }
            Ok(())
        })();
        drop(commands_tx);
        let producer_result = producer
            .join()
            .map_err(|_| std::io::Error::other("RGB producer panicked"))?
            .map_err(std::io::Error::other);
        match (result, producer_result) {
            (Err(consumer), Err(producer)) => Err(std::io::Error::other(format!(
                "consumer: {consumer}; producer: {producer}"
            ))
            .into()),
            (Err(error), _) => Err(error),
            (_, Err(error)) => Err(error.into()),
            _ => Ok(()),
        }
    });
    egl.make_current(display, None, None, Some(consumer_context))?;
    unsafe {
        gl.finish();
        gl.use_program(None);
        gl.bind_vertex_array(None);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.delete_framebuffer(fbo);
        gl.delete_texture(output);
        if let Some(raw) = raw_output {
            gl.delete_texture(raw);
        }
        gl.delete_vertex_array(vao);
        gl.delete_program(program);
    }
    if let Some(target) = late_target.take() {
        target.destroy(gl, egl, display);
    }
    if result.is_ok() {
        eprintln!("concurrent non-shared EGL producer/consumer reservation roundtrip passed");
    }
    result
}

/// Bounded independent GPU pressure; no DMA-BUF or display ownership.
/// Run in a separate test process and record actual GPU utilization.
#[test]
#[ignore = "bounded GPU load for native RGB diagnostics"]
fn rgb_independent_gpu_pressure() {
    let h = GlesEffectTestHarness::new(2, 2);
    let gl = &h.gl;
    let seconds = std::env::var("TYPHON_TEST_RGB_PRESSURE_SECONDS")
        .map(|s| s.parse::<u64>().expect("invalid pressure duration"))
        .unwrap_or(15);
    assert!((1..=30).contains(&seconds));
    unsafe {
        let program = crate::egl_renderer::program::create_program_from_sources(
            gl,
            "#version 300 es\nvoid main(){vec2 p=vec2(float((gl_VertexID<<1)&2),float(gl_VertexID&2));gl_Position=vec4(p*2.0-1.0,0.0,1.0);}",
            "#version 300 es\nprecision highp float;uniform float u_phase;out vec4 result;void main(){vec3 v=vec3(gl_FragCoord.xy*0.001,u_phase);for(int i=0;i<24;i++){v=sin(v.yzx*2.17+v*1.31+0.07);}result=vec4(v*0.5+0.5,1.0);}",
        ).unwrap();
        let texture = gl.create_texture().unwrap();
        let fbo = gl.create_framebuffer().unwrap();
        let vao = gl.create_vertex_array().unwrap();
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, 1024, 1024);
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        assert_eq!(
            gl.check_framebuffer_status(glow::FRAMEBUFFER),
            glow::FRAMEBUFFER_COMPLETE
        );
        gl.viewport(0, 0, 1024, 1024);
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::BLEND);
        gl.use_program(Some(program));
        gl.bind_vertex_array(Some(vao));
        let phase = gl.get_uniform_location(program, "u_phase");
        eprintln!(
            "RGB pressure GPU: {}",
            gl.get_parameter_string(glow::RENDERER)
        );
        let start = std::time::Instant::now();
        let mut batches = 0u32;
        while start.elapsed() < std::time::Duration::from_secs(seconds) {
            for i in 0..4 {
                gl.uniform_1_f32(phase.as_ref(), ((batches % 1000) * 4 + i) as f32 * 0.001);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
            }
            gl.finish();
            batches += 1;
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(gl.get_error(), glow::NO_ERROR);
        eprintln!(
            "RGB pressure completed {batches} batches in {:?}",
            start.elapsed()
        );
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.bind_vertex_array(None);
        gl.use_program(None);
        gl.delete_framebuffer(fbo);
        gl.delete_vertex_array(vao);
        gl.delete_texture(texture);
        gl.delete_program(program);
    }
}
