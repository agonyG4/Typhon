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
