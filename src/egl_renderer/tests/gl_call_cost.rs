//! Driver CPU cost per redundant GL state call, alone and followed by a draw
//! (drivers often defer validation to the draw). Ignored: run with
//! `cargo test --release --bin oblivion-one gl_call_cost -- --ignored --nocapture`.

use glow::HasContext;

use super::GlesEffectTestHarness;

const ITERATIONS: u32 = 20_000;

unsafe fn quad_program(gl: &glow::Context) -> (glow::Program, glow::VertexArray) {
    unsafe {
        let vs = gl.create_shader(glow::VERTEX_SHADER).unwrap();
        gl.shader_source(
            vs,
            "#version 300 es\nvoid main(){vec2 p=vec2(gl_VertexID&1,gl_VertexID>>1);gl_Position=vec4(p*0.1,0.0,1.0);}",
        );
        gl.compile_shader(vs);
        let fs = gl.create_shader(glow::FRAGMENT_SHADER).unwrap();
        gl.shader_source(
            fs,
            "#version 300 es\nprecision mediump float;uniform sampler2D t;uniform float a;out vec4 o;void main(){o=texture(t,vec2(0.5))*a;}",
        );
        gl.compile_shader(fs);
        let program = gl.create_program().unwrap();
        gl.attach_shader(program, vs);
        gl.attach_shader(program, fs);
        gl.link_program(program);
        assert!(gl.get_program_link_status(program));
        (program, gl.create_vertex_array().unwrap())
    }
}

fn thread_cpu_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn time(gl: &glow::Context, mut body: impl FnMut(u32)) -> f64 {
    for i in 0..1000 {
        body(i);
    }
    unsafe { gl.finish() };
    // Thread CPU time, so a driver blocked on the GPU does not count.
    let start = thread_cpu_ns();
    for i in 0..ITERATIONS {
        body(i);
    }
    let cpu = thread_cpu_ns() - start;
    unsafe { gl.finish() };
    cpu as f64 / f64::from(ITERATIONS)
}

#[test]
#[ignore = "driver microbenchmark"]
fn gl_call_cost() {
    let harness = GlesEffectTestHarness::new(64, 64);
    let gl = &harness.gl;
    let (program, vao) = unsafe { quad_program(gl) };
    let texture = unsafe { gl.create_texture().unwrap() };
    let fbo_texture = unsafe { gl.create_texture().unwrap() };
    let fbo = unsafe { gl.create_framebuffer().unwrap() };
    unsafe {
        for tex in [texture, fbo_texture] {
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                64,
                64,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
        }
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(fbo_texture),
            0,
        );
        gl.viewport(0, 0, 64, 64);
        gl.use_program(Some(program));
        gl.bind_vertex_array(Some(vao));
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
    }
    let alpha = unsafe { gl.get_uniform_location(program, "a") };
    let sampler = unsafe { gl.get_uniform_location(program, "t") };
    let draw = || unsafe { gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4) };
    let other_program = unsafe { quad_program(gl).0 };

    type Case<'a> = (&'a str, Box<dyn Fn(u32) + 'a>);
    let cases: Vec<Case> = vec![
        ("nothing", Box::new(|_| {})),
        (
            "enable+disable SCISSOR (redundant pair)",
            Box::new(|_| unsafe {
                gl.disable(glow::SCISSOR_TEST);
                gl.disable(glow::SCISSOR_TEST);
            }),
        ),
        (
            "enable BLEND (same)",
            Box::new(|_| unsafe { gl.enable(glow::BLEND) }),
        ),
        (
            "toggle BLEND on/off",
            Box::new(|i| unsafe {
                if i & 1 == 0 {
                    gl.enable(glow::BLEND)
                } else {
                    gl.disable(glow::BLEND)
                }
            }),
        ),
        (
            "is_enabled DITHER",
            Box::new(|_| unsafe {
                let _ = gl.is_enabled(glow::DITHER);
            }),
        ),
        (
            "tex_parameter MIN+MAG (same)",
            Box::new(|_| unsafe {
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MIN_FILTER,
                    glow::LINEAR as i32,
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MAG_FILTER,
                    glow::LINEAR as i32,
                );
            }),
        ),
        (
            "uniform1i sampler (same)",
            Box::new(|_| unsafe { gl.uniform_1_i32(sampler.as_ref(), 0) }),
        ),
        (
            "uniform1f (changing)",
            Box::new(|i| unsafe { gl.uniform_1_f32(alpha.as_ref(), i as f32 * 1e-6) }),
        ),
        (
            "use_program (same)",
            Box::new(|_| unsafe { gl.use_program(Some(program)) }),
        ),
        (
            "bind_framebuffer (same)",
            Box::new(|_| unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo)) }),
        ),
        (
            "viewport+scissor (same)",
            Box::new(|_| unsafe {
                gl.viewport(0, 0, 64, 64);
                gl.scissor(0, 0, 64, 64);
            }),
        ),
        (
            "bind_texture (same)",
            Box::new(|_| unsafe { gl.bind_texture(glow::TEXTURE_2D, Some(texture)) }),
        ),
        (
            "bind_vertex_array (same)",
            Box::new(|_| unsafe { gl.bind_vertex_array(Some(vao)) }),
        ),
    ];
    println!("{:<44} {:>10} {:>14}", "call", "alone ns", "+draw ns");
    let base_draw = time(gl, |_| draw());
    for (name, body) in &cases {
        let alone = time(gl, |i| body(i));
        let with_draw = time(gl, |i| {
            body(i);
            draw();
        });
        println!("{name:<44} {alone:>10.1} {:>14.1}", with_draw - base_draw);
    }
    println!("draw alone: {base_draw:.1} ns");
    let swap = time(gl, |i| unsafe {
        gl.use_program(Some(if i & 1 == 0 { program } else { other_program }));
        draw();
    });
    println!(
        "switch program + draw: {:.1} ns over draw",
        swap - base_draw
    );

    let fbo2_texture = unsafe { gl.create_texture().unwrap() };
    let fbo2 = unsafe { gl.create_framebuffer().unwrap() };
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(fbo2_texture));
        let half = std::env::var("GL_COST_HALF").is_ok_and(|v| v == "1");
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA as i32,
            if half { 32 } else { 64 },
            if half { 32 } else { 64 },
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo2));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(fbo2_texture),
            0,
        );
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.use_program(Some(program));
    }
    let fbos = [fbo, fbo2];
    let textures = [texture, fbo_texture];
    let switch_fbo = time(gl, |i| unsafe {
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbos[(i & 1) as usize]));
        draw();
    });
    println!(
        "switch FBO + draw: {:.1} ns over draw",
        switch_fbo - base_draw
    );
    unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo2)) };
    let switch_texture = time(gl, |i| unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(textures[(i & 1) as usize]));
        draw();
    });
    println!(
        "switch texture + draw: {:.1} ns over draw",
        switch_texture - base_draw
    );
    // A ping-pong blur pass: target FBO, source texture, same program.
    let pass = time(gl, |i| unsafe {
        let k = (i & 1) as usize;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbos[k]));
        gl.bind_texture(glow::TEXTURE_2D, Some([fbo2_texture, fbo_texture][k]));
        gl.uniform_1_f32(alpha.as_ref(), 0.5);
        draw();
    });
    println!("ping-pong pass (fbo+tex+uniform+draw): {pass:.1} ns");
    let pass_with_program = time(gl, |i| unsafe {
        let k = (i & 1) as usize;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbos[k]));
        gl.use_program(Some(program));
        gl.bind_texture(glow::TEXTURE_2D, Some([fbo2_texture, fbo_texture][k]));
        gl.uniform_1_f32(alpha.as_ref(), 0.5);
        draw();
    });
    println!("same pass + redundant use_program: {pass_with_program:.1} ns");
    // The pre-15ece12a scheme: one FBO, re-attach the target and check it.
    let reattach = time(gl, |i| unsafe {
        let k = (i & 1) as usize;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some([fbo_texture, fbo2_texture][k]),
            0,
        );
        let _ = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        gl.bind_texture(glow::TEXTURE_2D, Some([fbo2_texture, fbo_texture][k]));
        gl.uniform_1_f32(alpha.as_ref(), 0.5);
        draw();
    });
    println!("same pass via re-attach on one FBO: {reattach:.1} ns");
    let reattach_unchecked = time(gl, |i| unsafe {
        let k = (i & 1) as usize;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some([fbo_texture, fbo2_texture][k]),
            0,
        );
        gl.bind_texture(glow::TEXTURE_2D, Some([fbo2_texture, fbo_texture][k]));
        gl.uniform_1_f32(alpha.as_ref(), 0.5);
        draw();
    });
    println!("same pass via re-attach, no status check: {reattach_unchecked:.1} ns");
}
