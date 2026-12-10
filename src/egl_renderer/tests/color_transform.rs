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
    assert!(!surface.buffer.set_rgb_transfer(SurfaceRgbTransfer::Linear)); // ARGB rejected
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

/// Real render-node DMA-BUF, EGL import and reservation-fence roundtrip.
/// No DRM master, scanout or output modeset required.
#[test]
#[ignore = "requires a real GBM/EGL DMA-BUF device"]
fn gles_rgb_dmabuf_real_import_conversion_and_recommit() {
    use super::*;
    use crate::egl_renderer::{
        geometry::SurfaceConsumerPlan,
        resources::{RendererResourceState, ResourceTelemetry, surface::SurfaceResourceInputs},
    };
    use oblivion_one::{
        compositor::{SurfaceCommitCounter, SurfaceResourceSyncState},
        render_backend::buffer::{
            BufferSize, CommittedSurfaceBuffer, DmabufBufferHandle, DmabufPlane,
            DmabufPlaneDescriptor, DrmFormat, DrmModifier, SurfaceRgbTransfer,
        },
    };
    use std::os::fd::OwnedFd;
    let path = std::env::var("TYPHON_TEST_COLOR_RENDER_NODE")
        .unwrap_or_else(|_| "/dev/dri/renderD128".into());
    let fd: OwnedFd = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap()
        .into();
    let device = gbm::Device::new(fd).unwrap();
    let mut h = GlesEffectTestHarness::new(2, 2);
    eprintln!("RGB DMA-BUF qualification GPU: {}", unsafe {
        h.gl.get_parameter_string(glow::RENDERER)
    });
    h.renderer.resources = RendererResourceState::new(
        crate::egl_renderer::load_egl_image_target_texture_2d(&h.egl),
    );
    let mut surface = test_shm_surface(RenderableSurfaceDamage::Full);
    let mut plan = SurfaceConsumerPlan::default();
    plan.add_surface(surface.surface_id);
    plan.finish();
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
                    &plan,
                    || false,
                    &[SurfaceResourceSyncState {
                        surface_id: s.surface_id,
                        complete_since: None,
                        current_commit: SurfaceCommitCounter(s.commit_sequence.0),
                        authoritative: true,
                    }],
                    &mut ResourceTelemetry::new(stats),
                )
                .unwrap();
            h.renderer
                .resources
                .texture_view()
                .texture_for_surface(s.surface_id)
                .unwrap()
        };
    let reference = RgbTransform::new(
        enc(Gamut::Srgb, Transfer::Linear),
        enc(Gamut::Srgb, Transfer::Srgb),
    )
    .unwrap();
    let mut identities = BufferIdAllocator::default();
    for (format, gbm_format) in [
        (DrmFormat::Xrgb8888, gbm::Format::Xrgb8888),
        (DrmFormat::Xbgr8888, gbm::Format::Xbgr8888),
    ] {
        // The driver can impose minimum allocation extents and reject
        // RENDERING on an explicitly linear BO. Try only linear layouts;
        // actual EGL renderability is checked independently below.
        let extent = 64;
        let bo = [
            gbm::BufferObjectFlags::SCANOUT | gbm::BufferObjectFlags::RENDERING,
            gbm::BufferObjectFlags::SCANOUT,
            gbm::BufferObjectFlags::RENDERING,
        ]
        .into_iter()
        .find_map(|flags| {
            device
                .create_buffer_object_with_modifiers2::<()>(
                    extent,
                    extent,
                    gbm_format,
                    std::iter::once(gbm::Modifier::from(0u64)),
                    flags,
                )
                .map_err(|error| {
                    eprintln!("GBM {format:?} LINEAR {flags:?}: {error}");
                })
                .ok()
        })
        .or_else(|| {
            device
                .create_buffer_object::<()>(
                    extent,
                    extent,
                    gbm_format,
                    gbm::BufferObjectFlags::LINEAR | gbm::BufferObjectFlags::RENDERING,
                )
                .ok()
        })
        .expect("no explicit linear GBM allocation");
        assert_eq!(bo.plane_count(), 1);
        let handle = DmabufBufferHandle::new(
            BufferSize::new(extent, extent).unwrap(),
            format,
            vec![DmabufPlane::new(
                bo.fd_for_plane(0).unwrap(),
                DmabufPlaneDescriptor {
                    plane_index: 0,
                    offset: bo.offset(0),
                    stride: bo.stride_for_plane(0),
                    modifier: DrmModifier(u64::from(bo.modifier())),
                },
            )],
        )
        .unwrap();
        assert!(handle.supports_opaque_rgb_transfer());
        surface.buffer =
            CommittedSurfaceBuffer::dmabuf_handle(identities.allocate().unwrap(), handle);
        surface.generation += 1;
        surface.commit_sequence.0 += 1;
        let raw = realize(&mut h, &surface, &mut stats);
        let fbo = unsafe { h.gl.create_framebuffer().unwrap() };
        let fill = |h: &mut GlesEffectTestHarness, rgb: [u8; 3]| unsafe {
            h.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            h.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(raw),
                0,
            );
            assert_eq!(
                h.gl.check_framebuffer_status(glow::FRAMEBUFFER),
                glow::FRAMEBUFFER_COMPLETE
            );
            h.gl.disable(glow::SCISSOR_TEST);
            h.gl.disable(glow::DITHER);
            h.gl.color_mask(true, true, true, true);
            h.gl.clear_color(
                rgb[0] as f32 / 255.,
                rgb[1] as f32 / 255.,
                rgb[2] as f32 / 255.,
                1.,
            );
            h.gl.clear(glow::COLOR_BUFFER_BIT);
            h.gl.finish(); // test producer; production uses the reservation writer fence.
            h.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        };
        let mut previous = None;
        for rgb in [[64, 128, 192], [192, 32, 96]] {
            fill(&mut h, rgb);
            surface.generation += 1;
            surface.commit_sequence.0 += 1;
            assert!(surface.buffer.set_rgb_transfer(SurfaceRgbTransfer::Linear));
            let converted = realize(&mut h, &surface, &mut stats);
            assert_ne!(converted, raw);
            if let Some(previous) = previous {
                assert_eq!(converted, previous);
            }
            previous = Some(converted);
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
            h.renderer
                .effect_execution_context()
                .draw_scene_region_plan()
                .unwrap();
            let pixels = read_effect_test_pixels(&h.gl, 2, 2);
            let expected = reference
                .evaluate(rgb.map(|v| f64::from(v) / 255.))
                .unwrap()
                .map(|v| (v * 255.).round() as u8);
            eprintln!(
                "{format:?} {rgb:?} => expected {expected:?}, actual {:?}",
                &pixels[..4]
            );
            for pixel in pixels.chunks_exact(4) {
                for c in 0..3 {
                    assert!(pixel[c].abs_diff(expected[c]) <= 1);
                }
                assert_eq!(pixel[3], 255);
            }
        }
        assert!(surface.buffer.set_rgb_transfer(SurfaceRgbTransfer::Srgb));
        assert_eq!(raw, realize(&mut h, &surface, &mut stats));
        unsafe {
            h.gl.delete_framebuffer(fbo);
        }
        drop(bo);
    }
}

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
    target: &crate::egl_renderer::screencopy_blit::DmabufRenderTarget,
) -> crate::egl_renderer::RendererResult<()> {
    use super::*;
    use crate::egl_renderer::native_fence::{NativeRenderFence, wait_native_acquire};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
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
    let export = || -> std::io::Result<OwnedFd> {
        let mut data = SyncFile { flags: 1, fd: -1 };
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
    let reference = RgbTransform::new(
        enc(Gamut::Srgb, Transfer::Linear),
        enc(Gamut::Srgb, Transfer::Srgb),
    )
    .unwrap();
    let state = GlesRgbTransform::new(&reference).unwrap();
    let vertex = "#version 300 es\nvoid main(){vec2 p=vec2(float((gl_VertexID<<1)&2),float(gl_VertexID&2));gl_Position=vec4(p*2.0-1.0,0.0,1.0);}";
    let fragment = format!(
        "#version 300 es\nprecision highp float;precision highp int;uniform highp sampler2D u_source;out vec4 result;\n{OPAQUE_RGB_GLSL}\nvoid main(){{result=vec4(typhon_opaque_rgb_transform(texelFetch(u_source,ivec2(gl_FragCoord.xy),0).rgb),1.0);}}"
    );
    let program = crate::egl_renderer::program::create_program_from_sources(gl, vertex, &fragment)?;
    let vao = unsafe { gl.create_vertex_array().map_err(std::io::Error::other)? };
    let output = unsafe { gl.create_texture().map_err(std::io::Error::other)? };
    let fbo = unsafe { gl.create_framebuffer().map_err(std::io::Error::other)? };
    let result = (|| -> RendererResult<()> {
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(output));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, wi, hi);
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
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target.framebuffer()));
                gl.viewport(0, 0, wi, hi);
                let colors = [[64u8, 128, 192], [192, 32, 96], [17, 231, 53], [251, 89, 7]];
                let regions = [
                    (0, 0, wi / 2, hi / 2),
                    (wi / 2, 0, wi - wi / 2, hi / 2),
                    (0, hi / 2, wi / 2, hi - hi / 2),
                    (wi / 2, hi / 2, wi - wi / 2, hi - hi / 2),
                ];
                gl.enable(glow::SCISSOR_TEST);
                for (index, (x, y, width, height)) in regions.into_iter().enumerate() {
                    let rgb = colors[(index + iteration) % 4];
                    gl.scissor(x, y, width, height);
                    gl.clear_color(
                        rgb[0] as f32 / 255.,
                        rgb[1] as f32 / 255.,
                        rgb[2] as f32 / 255.,
                        1.,
                    );
                    gl.clear(glow::COLOR_BUFFER_BIT);
                }
                gl.disable(glow::SCISSOR_TEST);
                let producer =
                    NativeRenderFence::export_submission_fd(egl, display, gl, functions)?;
                import(&producer, 2)?; // DMA_BUF_SYNC_WRITE
                wait_native_acquire(egl, display, export()?)?;
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                gl.use_program(Some(program));
                gl.bind_vertex_array(Some(vao));
                gl.active_texture(glow::TEXTURE0);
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
                gl.uniform_1_i32(loc("u_decode").as_ref(), state.decode);
                gl.uniform_1_i32(loc("u_encode").as_ref(), state.encode);
                gl.uniform_1_i32(loc("u_identity").as_ref(), i32::from(state.identity));
                for (i, row) in state.rows.iter().enumerate() {
                    gl.uniform_3_f32_slice(loc(["u_row0", "u_row1", "u_row2"][i]).as_ref(), row);
                }
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                let consumer =
                    NativeRenderFence::export_submission_fd(egl, display, gl, functions)?;
                import(&consumer, 1)?;
                let pixels = read_effect_test_pixels(gl, w, h);
                let expected = colors.map(|rgb| {
                    reference
                        .evaluate(rgb.map(|v| f64::from(v) / 255.))
                        .unwrap()
                        .map(|v| (v * 255.).round() as u8)
                });
                let mut count = 0;
                let mut first = None;
                let mut max_delta = 0u8;
                for (index, pixel) in pixels.chunks_exact(4).enumerate() {
                    let (x, y) = ((index as u32) % w, (index as u32) / w);
                    let quadrant = usize::from(x >= w / 2) + 2 * usize::from(y >= h / 2);
                    let want = expected[(quadrant + iteration) % 4];
                    let delta = (0..3).map(|c| pixel[c].abs_diff(want[c])).max().unwrap();
                    max_delta = max_delta.max(delta);
                    if delta > 1 || pixel[3] != 255 {
                        count += 1;
                        first.get_or_insert((x, y, want, [pixel[0], pixel[1], pixel[2], pixel[3]]));
                    }
                }
                let error = gl.get_error();
                if error != glow::NO_ERROR || count != 0 {
                    return Err(std::io::Error::other(format!("RGB mismatch {count}/{} pixels; max code delta {max_delta}; first {first:?}; GL {error:#x}",w*h)).into());
                }
                eprintln!(
                    "{} pixels matched four-quadrant pattern {iteration}; max code delta {max_delta}",
                    w * h
                );
            }
        }
        // The actual resource planner admits LINEAR only. Exercise the
        // normal resource path for those layouts, not an artificial tag
        // on unsupported tiled buffers.
        if handle.supports_opaque_rgb_transfer() {
            use crate::egl_renderer::{
                geometry::SurfaceConsumerPlan,
                resources::{ResourceTelemetry, surface::SurfaceResourceInputs},
            };
            use oblivion_one::render_backend::buffer::{
                CommittedSurfaceBuffer, SurfaceRgbTransfer,
            };
            let mut surface = test_shm_surface(RenderableSurfaceDamage::Full);
            surface.buffer = CommittedSurfaceBuffer::dmabuf_handle(
                surface.buffer_identity().clone(),
                handle.clone(),
            );
            assert!(surface.buffer.set_rgb_transfer(SurfaceRgbTransfer::Linear));
            let mut plan = SurfaceConsumerPlan::default();
            plan.add_surface(surface.surface_id);
            plan.finish();
            let mut stats = Default::default();
            renderer.resources.reconcile_surface_resource_lifetimes(
                gl,
                egl,
                display,
                std::slice::from_ref(&surface),
                &[],
                None,
                &mut ResourceTelemetry::new(&mut stats),
            )?;
            renderer.resources.realize_surface_resources_for_consumers(
                gl,
                egl,
                display,
                SurfaceResourceInputs {
                    canonical: std::slice::from_ref(&surface),
                    lifecycle: &[],
                    client_cursor: None,
                },
                &plan,
                || false,
                &[],
                &mut ResourceTelemetry::new(&mut stats),
            )?;
            assert!(
                renderer
                    .resources
                    .texture_view()
                    .texture_for_surface(surface.surface_id)
                    .is_some()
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
        }
        Ok(())
    })();
    unsafe {
        gl.finish();
        gl.use_program(None);
        gl.bind_vertex_array(None);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.delete_framebuffer(fbo);
        gl.delete_texture(output);
        gl.delete_vertex_array(vao);
        gl.delete_program(program);
    }
    result
}
