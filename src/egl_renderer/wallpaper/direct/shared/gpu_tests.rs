//! Opt-in physical GPU qualification. Uses two independent EGL contexts,
//! no KMS outputs or production wallpaper service.
use super::*;
use crate::egl_renderer::wallpaper::direct::Transport;
use gbm::AsRaw;
use glow::HasContext;
use khronos_egl as egl;
use std::{
    os::{fd::IntoRawFd, unix::fs::MetadataExt},
    path::Path,
};
type Egl = egl::DynamicInstance<egl::EGL1_5>;

struct View {
    context: egl::Context,
    gl: glow::Context,
    framebuffer: glow::Framebuffer,
    images: Vec<(egl::Image, glow::Texture)>,
    identities: Vec<(u64, u64)>,
    size: (u32, u32),
    generation: u64,
}
impl View {
    fn new(e: &Egl, display: egl::Display, config: egl::Config) -> Self {
        let context = e
            .create_context(
                display,
                config,
                None,
                &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE],
            )
            .unwrap();
        e.make_current(display, None, None, Some(context)).unwrap();
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                e.get_proc_address(name)
                    .map_or(std::ptr::null(), |f| f as *const _)
            })
        };
        let framebuffer = unsafe { gl.create_framebuffer().unwrap() };
        Self {
            context,
            gl,
            framebuffer,
            images: Vec::new(),
            identities: Vec::new(),
            size: (0, 0),
            generation: 0,
        }
    }
    fn clear(&mut self, e: &Egl, display: egl::Display) {
        e.make_current(display, None, None, Some(self.context))
            .unwrap();
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            for (image, texture) in self.images.drain(..) {
                self.gl.delete_texture(texture);
                e.destroy_image(display, image).unwrap();
            }
        }
        self.identities.clear();
    }
    fn bind(&mut self, e: &Egl, display: egl::Display, pool: Pool) {
        self.clear(e, display);
        self.size = (pool.width, pool.height);
        self.generation = pool.generation;
        let target: unsafe extern "system" fn(u32, *mut std::ffi::c_void) = unsafe {
            std::mem::transmute(e.get_proc_address("glEGLImageTargetTexture2DOES").unwrap())
        };
        for (i, fd) in pool.fds.iter().enumerate() {
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) }, 0);
            self.identities.push((st.st_dev as u64, st.st_ino as u64));
            let a = [
                egl::WIDTH as usize,
                pool.width as usize,
                egl::HEIGHT as usize,
                pool.height as usize,
                0x3271,
                pool.fourcc as usize,
                0x3272,
                fd.as_raw_fd() as usize,
                0x3273,
                pool.offsets[i] as usize,
                0x3274,
                pool.strides[i] as usize,
                0x3443,
                pool.modifier as u32 as usize,
                0x3444,
                (pool.modifier >> 32) as usize,
                egl::ATTRIB_NONE,
            ];
            let image = e
                .create_image(
                    display,
                    unsafe { egl::Context::from_ptr(egl::NO_CONTEXT) },
                    0x3270,
                    unsafe { egl::ClientBuffer::from_ptr(std::ptr::null_mut()) },
                    &a,
                )
                .unwrap();
            unsafe {
                let tex = self.gl.create_texture().unwrap();
                self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                target(glow::TEXTURE_2D, image.as_ptr());
                assert_eq!(self.gl.get_error(), 0);
                self.images.push((image, tex));
            }
        }
    }
    fn sample(&self, e: &Egl, display: egl::Display, frame: Frame) -> (u64, u64, OwnedFd) {
        assert_eq!(frame.generation, self.generation);
        e.make_current(display, None, None, Some(self.context))
            .unwrap();
        let sync = unsafe {
            e.create_sync(
                display,
                0x3144,
                &[0x3145, frame.acquire.as_raw_fd() as usize, egl::ATTRIB_NONE],
            )
        }
        .unwrap();
        let _ = frame.acquire.into_raw_fd();
        e.wait_sync(display, sync, 0).unwrap();
        unsafe { e.destroy_sync(display, sync) }.unwrap();
        let dup: unsafe extern "system" fn(egl::EGLDisplay, egl::EGLSync) -> egl::Int = unsafe {
            std::mem::transmute(e.get_proc_address("eglDupNativeFenceFDANDROID").unwrap())
        };
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(self.images[frame.index as usize].1),
                0,
            );
            assert_eq!(
                self.gl.check_framebuffer_status(glow::FRAMEBUFFER),
                glow::FRAMEBUFFER_COMPLETE
            );
            let mut bytes = vec![0; self.size.0 as usize * self.size.1 as usize * 4];
            self.gl.read_pixels(
                0,
                0,
                self.size.0 as i32,
                self.size.1 as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut bytes)),
            );
            assert_eq!(self.gl.get_error(), 0);
            assert!(bytes.chunks_exact(4).any(|p| p[..3] != [0, 0, 0]));
            let hash = bytes.iter().fold(0xcbf29ce484222325u64, |h, &b| {
                (h ^ b as u64).wrapping_mul(0x100000001b3)
            });
            let release = e.create_sync(display, 0x3144, &[egl::ATTRIB_NONE]).unwrap();
            self.gl.flush();
            let fd = dup(display.as_ptr(), release.as_ptr());
            e.destroy_sync(display, release).unwrap();
            assert!(fd >= 0);
            (frame.seq, hash, OwnedFd::from_raw_fd(fd))
        }
    }
    fn destroy(mut self, e: &Egl, display: egl::Display) {
        self.clear(e, display);
        unsafe {
            self.gl.finish();
            self.gl.delete_framebuffer(self.framebuffer);
        }
        e.make_current(display, None, None, None).unwrap();
        e.destroy_context(display, self.context).unwrap();
    }
}
fn step(c: &mut Transport, v: &mut View, e: &Egl, d: egl::Display) -> Option<Frame> {
    c.flush().unwrap();
    match c.advance().unwrap() {
        Some(Some(Event::Bind(pool))) => {
            v.bind(e, d, pool);
            None
        }
        Some(Some(Event::Frame(frame))) => Some(frame),
        Some(Some(other)) => panic!("unexpected event {other:?}"),
        _ => None,
    }
}
#[test]
#[ignore = "requires native video worker, shared mode and a real EGL/GBM GPU"]
fn shared_two_egl_contexts() {
    let web = std::env::var_os("TYPHON_TEST_SHARED_WEB").is_some();
    let managed = if web {
        Some(Arc::new(super::super::selection::Selection::Engine {
            project: std::env::var_os("TYPHON_TEST_MANAGED_WEB").unwrap().into(),
            assets: None,
            settings: [
                ("fps".into(), "30".into()),
                ("enable_audio".into(), "false".into()),
            ]
            .into_iter()
            .collect(),
            properties: Default::default(),
            permissions: Default::default(),
            canvas_area_limit: false,
        }))
    } else {
        std::env::var_os("TYPHON_TEST_MANAGED_VIDEO").map(|path| {
            Arc::new(super::super::selection::Selection::Video {
                path: path.into(),
                fps: 24,
                resolution: None,
                custom_extent: None,
                audio_enabled: None,
                volume: None,
            })
        })
    };
    assert!(
        managed.is_some() || enabled(),
        "set managed video or developer shared-video source"
    );
    let node = PathBuf::from(
        std::env::var_os("TYPHON_TEST_DRM_NODE").unwrap_or("/dev/dri/renderD128".into()),
    );
    let identity = std::fs::metadata(&node).unwrap().rdev();
    let mut formats = Vec::new();
    for name in [*b"AB24", *b"XB24", *b"AR24", *b"XR24"] {
        let f = u32::from_le_bytes(name);
        formats.push((f, 0));
        for h in 0..=5 {
            formats.push((f, 0x0300_0000_0060_6010 | h));
        }
    }
    let reg = |name: &str| Registration {
        name: name.into(),
        metrics: DisplayMetrics {
            width: 640,
            height: 360,
            refresh_millihz: 60_000,
        },
        formats: formats.clone(),
        drm_node: (libc::major(identity), libc::minor(identity)),
        sync_caps: 6,
        window_flags: 0,
    };
    let device = gbm::Device::new(OwnedFd::from(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&node)
            .unwrap(),
    ))
    .unwrap();
    let e = unsafe { Egl::load_required() }.unwrap();
    let display = unsafe {
        e.get_platform_display(
            0x31d7,
            device.as_raw_mut() as egl::NativeDisplayType,
            &[egl::ATTRIB_NONE],
        )
    }
    .unwrap();
    e.initialize(display).unwrap();
    e.bind_api(egl::OPENGL_ES_API).unwrap();
    let attrs = [
        egl::SURFACE_TYPE,
        0,
        egl::RENDERABLE_TYPE,
        egl::OPENGL_ES3_BIT,
        egl::NONE,
    ];
    let mut configs = Vec::with_capacity(e.matching_config_count(display, &attrs).unwrap());
    e.choose_config(display, &attrs, &mut configs).unwrap();
    let mut a = View::new(&e, display, configs[0]);
    let mut b = View::new(&e, display, configs[0]);
    let mut ca = Transport::new_selected(
        Path::new(""),
        reg("shared-a"),
        node.clone(),
        managed.clone(),
    )
    .unwrap();
    let mut cb = Transport::new_selected(
        Path::new(""),
        reg("shared-b"),
        node.clone(),
        managed.clone(),
    )
    .unwrap();
    match (&ca, &cb) {
        (Transport::Shared(a), Transport::Shared(b)) => assert!(Arc::ptr_eq(&a.hub, &b.hub)),
        _ => panic!("shared producer not selected"),
    }
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut held = None;
    let mut a_hash = HashMap::new();
    let mut b_hash = HashMap::new();
    while Instant::now() < deadline && held.is_none() {
        if let Some(frame) = step(&mut ca, &mut a, &e, display) {
            let (seq, hash, fd) = a.sample(&e, display, frame);
            a_hash.insert(seq, hash);
            ca.release_direct(seq, Some(fd)).unwrap();
        }
        if let Some(frame) = step(&mut cb, &mut b, &e, display) {
            let slot = frame.index;
            let (seq, hash, fd) = b.sample(&e, display, frame);
            b_hash.insert(seq, hash);
            held = Some((slot, seq, fd));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let (slot, point, fence) = held.expect("initial held lease");
    assert_eq!(a.identities, b.identities, "different backing DMA-BUFs");
    assert_eq!(a.size, b.size);
    assert!(a.identities.iter().all(|&(_, inode)| inode != 0));
    let until = Instant::now() + Duration::from_millis(150);
    while Instant::now() < until {
        if let Some(frame) = step(&mut ca, &mut a, &e, display) {
            assert!(
                frame.seq <= point || frame.index != slot,
                "producer reused a slot while B still owned it"
            );
            let (seq, hash, fd) = a.sample(&e, display, frame);
            a_hash.insert(seq, hash);
            ca.release_direct(seq, Some(fd)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    cb.release_direct(point, Some(fence)).unwrap();
    while Instant::now() < deadline && (a_hash.len() < 40 || b_hash.len() < 40) {
        if let Some(frame) = step(&mut ca, &mut a, &e, display) {
            let (seq, hash, fd) = a.sample(&e, display, frame);
            a_hash.insert(seq, hash);
            ca.release_direct(seq, Some(fd)).unwrap();
        }
        if let Some(frame) = step(&mut cb, &mut b, &e, display) {
            let (seq, hash, fd) = b.sample(&e, display, frame);
            b_hash.insert(seq, hash);
            cb.release_direct(seq, Some(fd)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(a_hash.len() >= 40 && b_hash.len() >= 40);
    let common = a_hash
        .iter()
        .filter(|(seq, _)| b_hash.contains_key(seq))
        .count();
    assert!(common >= 20, "too few common frames: {common}");
    for (seq, hash) in &a_hash {
        if let Some(other) = b_hash.get(seq) {
            assert_eq!(hash, other, "different pixels for same frame");
        }
    }
    if web {
        assert!(
            cb.metrics(DisplayMetrics {
                width: 320,
                height: 180,
                refresh_millihz: 60_000
            })
            .is_err()
        );
        cb.shutdown();
        drop(cb);
        b.destroy(&e, display);
        // The still-visible peer must keep the original viewport and pool.
        let until = Instant::now() + Duration::from_secs(10);
        let mut frames = 0;
        while Instant::now() < until && frames < 10 {
            if let Some(frame) = step(&mut ca, &mut a, &e, display) {
                let (seq, _, fd) = a.sample(&e, display, frame);
                ca.release_direct(seq, Some(fd)).unwrap();
                assert_eq!(a.size, (640, 360));
                frames += 1;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(frames, 10);
        assert!(!allowed_selected(&reg("shared-b")));
        ca.shutdown();
        drop(ca);
        a.destroy(&e, display);
        e.terminate(display).unwrap();
        eprintln!(
            "SHARED WEB: same hub, DMA-BUF identities, {common} equal frames, all-owner fences, viewport detach preserves peer"
        );
        return;
    }
    // A smaller visible output cannot lower the shared target while a
    // larger output is visible. Hiding the latter changes the demand.
    cb.metrics(DisplayMetrics {
        width: 320,
        height: 180,
        refresh_millihz: 60_000,
    })
    .unwrap();
    ca.window_state(8).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut small_frames = 0;
    while Instant::now() < deadline && small_frames < 5 {
        if let Some(frame) = step(&mut ca, &mut a, &e, display) {
            ca.release_direct(frame.seq, None).unwrap();
        }
        if let Some(frame) = step(&mut cb, &mut b, &e, display) {
            let (seq, _, fd) = b.sample(&e, display, frame);
            cb.release_direct(seq, Some(fd)).unwrap();
            if b.size == (320, 180) {
                small_frames += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        small_frames, 5,
        "visible output did not receive smaller pool"
    );
    ca.window_state(0).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut large_frames = 0;
    while Instant::now() < deadline && large_frames < 5 {
        if let Some(frame) = step(&mut ca, &mut a, &e, display) {
            let (seq, hash, fd) = a.sample(&e, display, frame);
            ca.release_direct(seq, Some(fd)).unwrap();
            a_hash.insert(seq, hash);
            if a.size == (640, 360) {
                large_frames += 1;
            }
        }
        if let Some(frame) = step(&mut cb, &mut b, &e, display) {
            let (seq, _, fd) = b.sample(&e, display, frame);
            cb.release_direct(seq, Some(fd)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        large_frames, 5,
        "restored output did not receive larger pool"
    );
    assert_eq!(a.identities, b.identities);
    eprintln!(
        "SHARED TARGET: 640x360 -> 320x180 -> 640x360; visibility demand follows active output"
    );
    if std::env::var_os("TYPHON_TEST_SHARED_STRESS").is_some() {
        // Saturate the old control-queue design with state changes, while
        // leaving lease capacity independent of metrics/visibility updates.
        for i in 0..512 {
            cb.metrics(DisplayMetrics {
                width: 320 + 2 * (i % 32),
                height: 180,
                refresh_millihz: 60_000,
            })
            .unwrap();
            cb.window_state(if i % 2 == 0 { 8 } else { 0 }).unwrap();
        }
        cb.metrics(DisplayMetrics {
            width: 320,
            height: 180,
            refresh_millihz: 60_000,
        })
        .unwrap();
        eprintln!("SHARED CONTROL: 1024 coalesced state changes accepted");
        // Keep B completely unserviced while A changes resolution more than
        // the old eight-entry mailbox capacity.
        cb.window_state(8).unwrap();
        for i in 0..12 {
            let (w, h) = if i % 2 == 0 { (320, 180) } else { (640, 360) };
            ca.metrics(DisplayMetrics {
                width: w,
                height: h,
                refresh_millihz: 60_000,
            })
            .unwrap();
            let until = Instant::now() + Duration::from_secs(8);
            let mut frames = 0;
            while Instant::now() < until && frames < 2 {
                if let Some(frame) = step(&mut ca, &mut a, &e, display) {
                    let (seq, _, fd) = a.sample(&e, display, frame);
                    ca.release_direct(seq, Some(fd)).unwrap();
                    if a.size == (w, h) {
                        frames += 1;
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(frames, 2, "hidden consumer blocked generation {i}");
            let Transport::Shared(bc) = &cb else {
                panic!("not shared")
            };
            assert!(bc.mailbox.lock().unwrap().len() <= 1);
        }
        cb.window_state(0).unwrap();
        let until = Instant::now() + Duration::from_secs(8);
        let mut resumed = 0;
        while Instant::now() < until && resumed < 5 {
            if let Some(frame) = step(&mut ca, &mut a, &e, display) {
                let (seq, _, fd) = a.sample(&e, display, frame);
                ca.release_direct(seq, Some(fd)).unwrap();
            }
            if let Some(frame) = step(&mut cb, &mut b, &e, display) {
                let (seq, _, fd) = b.sample(&e, display, frame);
                cb.release_direct(seq, Some(fd)).unwrap();
                assert_eq!(b.size, (640, 360));
                resumed += 1;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(resumed, 5);
        assert_eq!(a.identities, b.identities);
        eprintln!(
            "SHARED STRESS: 12 resizes without servicing hidden B, latest generation resumed"
        );
        // Slow B without any delivered lease: old unread frames must be
        // retired and the healthy output should keep progressing.
        let until = Instant::now() + Duration::from_secs(8);
        let mut grown = false;
        let mut frames = 0;
        while Instant::now() < until && (!grown || frames < 40) {
            if let Some(frame) = step(&mut ca, &mut a, &e, display) {
                let (seq, _, fd) = a.sample(&e, display, frame);
                ca.release_direct(seq, Some(fd)).unwrap();
                frames += 1;
                grown |= a.identities.len() == 4;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(frames >= 40, "slow unread consumer stalled A: {frames}");
        assert!(grown, "adaptive pool did not grow under sustained pressure");
        eprintln!("SHARED PRESSURE: A={frames} frames with B stalled; four-slot pool confirmed");
        // Reject the local pool, return B's unread leases and verify that a
        // new B connection uses a dedicated producer during the cooldown.
        assert!(
            cb.import_failed(b.generation, "injected local EGL failure")
                .is_err()
        );
        cb.shutdown();
        drop(cb);
        assert!(!allowed(&reg("shared-b")));
        b.destroy(&e, display);
        let mut b = View::new(&e, display, configs[0]);
        let mut independent = Transport::new_selected(
            Path::new(""),
            reg("shared-b"),
            node.clone(),
            managed.clone(),
        )
        .unwrap();
        assert!(matches!(&independent, Transport::Direct(_)));
        let until = Instant::now() + Duration::from_secs(10);
        let mut direct_frames = 0;
        let mut shared_frames = 0;
        while Instant::now() < until && (direct_frames < 10 || shared_frames < 10) {
            if let Some(frame) = step(&mut ca, &mut a, &e, display) {
                let (seq, _, fd) = a.sample(&e, display, frame);
                ca.release_direct(seq, Some(fd)).unwrap();
                shared_frames += 1;
            }
            if let Some(frame) = step(&mut independent, &mut b, &e, display) {
                let (seq, _, fd) = b.sample(&e, display, frame);
                independent.release_direct(seq, Some(fd)).unwrap();
                direct_frames += 1;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(direct_frames >= 10 && shared_frames >= 10);
        eprintln!("SHARED ISOLATION: healthy hub continued; failed output recovered independently");
        independent.shutdown();
        drop(independent);
        b.destroy(&e, display);
        // Race immediate reconnect against last-leave closure. No accepted
        // join may be stranded on a broker already deciding to exit.
        for i in 0..3 {
            ca.shutdown();
            drop(ca);
            a.destroy(&e, display);
            ca = Transport::new_selected(
                Path::new(""),
                reg("shared-a"),
                node.clone(),
                managed.clone(),
            )
            .unwrap();
            a = View::new(&e, display, configs[0]);
            let until = Instant::now() + Duration::from_secs(10);
            let mut resumed = 0;
            while Instant::now() < until && resumed < 5 {
                if let Some(frame) = step(&mut ca, &mut a, &e, display) {
                    let (seq, _, fd) = a.sample(&e, display, frame);
                    ca.release_direct(seq, Some(fd)).unwrap();
                    resumed += 1;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(resumed, 5, "last-leave reconnect {i}");
        }
        eprintln!("SHARED HOTPLUG: three immediate last-leave reconnects passed");
        ca.shutdown();
        a.destroy(&e, display);
        e.terminate(display).unwrap();
        return;
    }
    // Both hidden: drain old mailboxes, then prove delivery remains idle.
    ca.window_state(8).unwrap();
    cb.window_state(8).unwrap();
    let until = Instant::now() + Duration::from_millis(300);
    while Instant::now() < until {
        if let Some(frame) = step(&mut ca, &mut a, &e, display) {
            ca.release_direct(frame.seq, None).unwrap();
        }
        if let Some(frame) = step(&mut cb, &mut b, &e, display) {
            cb.release_direct(frame.seq, None).unwrap();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let until = Instant::now() + Duration::from_millis(150);
    while Instant::now() < until {
        assert!(step(&mut ca, &mut a, &e, display).is_none());
        assert!(step(&mut cb, &mut b, &e, display).is_none());
        std::thread::sleep(Duration::from_millis(5));
    }
    ca.window_state(0).unwrap();
    eprintln!("SHARED VISIBILITY: all-hidden idle, resume requested");
    let deadline = Instant::now() + Duration::from_secs(15);
    // Leave without draining the mailbox; the broker may still have published
    // unsampled frames. The surviving output must continue on the same hub.
    cb.shutdown();
    drop(cb);
    b.destroy(&e, display);
    let start = a_hash.len();
    while Instant::now() < deadline && a_hash.len() < start + 20 {
        if let Some(frame) = step(&mut ca, &mut a, &e, display) {
            let (seq, hash, fd) = a.sample(&e, display, frame);
            a_hash.insert(seq, hash);
            ca.release_direct(seq, Some(fd)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(a_hash.len() >= start + 20, "surviving output stopped");
    eprintln!(
        "SHARED GPU: one hub, identical DMA-BUFs, {common} matching frames, A={} B={}, retained slot protected, detach survived",
        a_hash.len(),
        b_hash.len()
    );
    ca.shutdown();
    a.destroy(&e, display);
    e.terminate(display).unwrap();
}
