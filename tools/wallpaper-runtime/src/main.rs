//! Display-protocol qualification. No GPU sampling or compositor mutation.
mod egl;
use ::waywallen_display::*;
use std::{
    env,
    ffi::{CString, c_void},
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    ptr,
    time::{Duration, Instant},
};

#[derive(Default)]
struct State {
    display: *mut waywallen_display_t,
    frames: u64,
    generation: u64,
    slots: u32,
    last_seq: u64,
    failed: bool,
    disconnected: bool,
    egl: bool,
    imported_frames: u64,
}

unsafe extern "C" fn binding(data: *mut c_void, value: *const waywallen_binding_t) {
    let state = unsafe { &mut *data.cast::<State>() };
    let textures = &unsafe { &*value }.textures;
    state.generation = textures.buffer_generation;
    state.slots = textures.count;
    state.last_seq = 0;
    eprintln!(
        "binding generation={} slots={} size={}x{} fourcc={:#x} modifier={:#x}",
        state.generation,
        state.slots,
        textures.tex_width,
        textures.tex_height,
        textures.fourcc,
        textures.modifier
    );
}

unsafe extern "C" fn releasing(data: *mut c_void, _: *const waywallen_textures_t) {
    let state = unsafe { &mut *data.cast::<State>() };
    state.generation = 0;
    state.slots = 0;
}

unsafe extern "C" fn frame(data: *mut c_void, value: *const waywallen_frame_t) {
    let state = unsafe { &mut *data.cast::<State>() };
    let f = unsafe { &*value };
    if f.buffer_generation != state.generation
        || f.buffer_index >= state.slots
        || f.seq <= state.last_seq
    {
        state.failed = true;
    }
    if state.egl && !state.failed {
        let mut texture = 0;
        if unsafe {
            waywallen_display_create_gl_texture(state.display, f.buffer_index, &mut texture)
        } != WAYWALLEN_OK
            || !egl::is_texture(texture)
        {
            state.failed = true;
        } else {
            state.imported_frames += 1;
        }
    }
    // A probe never reads a GPU texture. Release is immediate ONLY in this
    // qualification mode. A real presenter must arm release after GPU completion.
    if f.release_syncobj_fd >= 0
        && (unsafe { waywallen_display_signal_release_syncobj(f.release_syncobj_fd) }
            != WAYWALLEN_OK
            || unsafe {
                waywallen_display_frame_release_armed(state.display, f.buffer_generation, f.seq)
            } != WAYWALLEN_OK)
    {
        state.failed = true;
    }
    state.last_seq = f.seq;
    state.frames += 1;
}

unsafe extern "C" fn disconnected(data: *mut c_void, code: i32, _: *const libc::c_char) {
    unsafe { &mut *data.cast::<State>() }.disconnected = true;
    eprintln!("disconnected code={code}");
}

struct Session {
    raw: *mut waywallen_display_t,
    state: Box<State>,
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe { waywallen_display_shutdown(self.raw) };
    }
}

fn check(code: i32, action: &str) -> Result<(), String> {
    if code < 0 {
        Err(format!("{action}: {code}"))
    } else {
        Ok(())
    }
}

impl Session {
    fn new() -> Result<Self, String> {
        let mut state = Box::<State>::default();
        let callbacks = waywallen_display_callbacks_t {
            on_binding_ready: Some(binding),
            on_textures_releasing: Some(releasing),
            on_composition_config: None,
            on_frame_ready: Some(frame),
            on_presentation_snapshot: None,
            on_presentation_state: None,
            on_disconnected: Some(disconnected),
            user_data: ptr::from_mut(&mut *state).cast(),
        };
        let raw = unsafe { waywallen_display_new(&callbacks) };
        if raw.is_null() {
            return Err("display allocation failed".into());
        }
        state.display = raw;
        Ok(Self { raw, state })
    }

    fn connect(&mut self, path: &Path, name: &str, deadline: Instant) -> Result<(), String> {
        use std::os::unix::ffi::OsStrExt;
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        let name = CString::new(name).map_err(|e| e.to_string())?;
        let metrics = waywallen_display_metrics_t {
            width: 1920,
            height: 1080,
            refresh_mhz: 165_000,
        };
        check(
            unsafe {
                waywallen_display_begin_connect(
                    self.raw,
                    path.as_ptr(),
                    name.as_ptr(),
                    ptr::null(),
                    &metrics,
                )
            },
            "connect",
        )?;
        loop {
            let step = unsafe { waywallen_display_advance_handshake(self.raw) };
            check(step, "handshake")?;
            if step == WAYWALLEN_HS_DONE {
                return Ok(());
            }
            let events = match step {
                WAYWALLEN_HS_NEED_READ => libc::POLLIN,
                WAYWALLEN_HS_NEED_WRITE => libc::POLLOUT,
                WAYWALLEN_HS_PROGRESS => {
                    if Instant::now() >= deadline {
                        return Err("handshake timeout".into());
                    }
                    continue;
                }
                _ => return Err(format!("unexpected handshake state {step}")),
            };
            poll_fd(
                unsafe { waywallen_display_get_fd(self.raw) },
                events,
                deadline,
            )?;
        }
    }

    fn dispatch(&mut self, deadline: Instant) -> Result<(), String> {
        let mut events = libc::POLLIN;
        if unsafe { waywallen_display_wants_writable(self.raw) } {
            events |= libc::POLLOUT;
        }
        let ready = poll_fd(
            unsafe { waywallen_display_get_fd(self.raw) },
            events,
            deadline,
        )?;
        if ready & libc::POLLIN != 0 {
            check(unsafe { waywallen_display_dispatch(self.raw) }, "dispatch")?;
        }
        if ready & libc::POLLOUT != 0 || unsafe { waywallen_display_wants_writable(self.raw) } {
            check(
                unsafe { waywallen_display_handle_writable(self.raw) },
                "flush",
            )?;
        }
        if self.state.egl {
            check(
                unsafe { waywallen_display_drain(self.raw) },
                "drain retired EGL pools",
            )?;
        }
        if self.state.failed || self.state.disconnected {
            return Err("frame validation or session failed".into());
        }
        Ok(())
    }
}

fn poll_fd(fd: i32, events: i16, deadline: Instant) -> Result<i16, String> {
    if fd < 0 {
        return Err("invalid display fd".into());
    }
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("deadline reached".into());
        }
        let mut pfd = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let n = unsafe {
            libc::poll(
                &mut pfd,
                1,
                remaining.as_millis().clamp(1, i32::MAX as u128) as i32,
            )
        };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.to_string());
        }
        if n == 0 {
            return Err("deadline reached".into());
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err("display socket closed".into());
        }
        return Ok(pfd.revents);
    }
}

fn socket() -> Result<PathBuf, String> {
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR not set")?);
    if !runtime.is_absolute() {
        return Err("runtime directory must be absolute".into());
    }
    let path = runtime.join("waywallen/display.sock");
    let meta = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    if !meta.file_type().is_socket() || meta.uid() != unsafe { libc::geteuid() } {
        return Err("display endpoint must be a same-user Unix socket".into());
    }
    Ok(path)
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1).peekable();
    let use_egl = args.peek().is_some_and(|arg| arg == "--egl");
    if use_egl {
        args.next();
    }
    let frames: u64 = args
        .next()
        .unwrap_or_else(|| "0".into())
        .parse()
        .map_err(|_| "expected frame count")?;
    let seconds: u64 = args
        .next()
        .unwrap_or_else(|| "15".into())
        .parse()
        .map_err(|_| "expected timeout seconds")?;
    if args.next().is_some() || !(1..=120).contains(&seconds) || frames > 10_000 {
        return Err("usage: typhon-wallpaper-runtime [--egl] [frames=0] [timeout=15]".into());
    }
    // Context must outlive the session; both run on the same thread.
    let context = if use_egl {
        Some(egl::Context::new()?)
    } else {
        None
    };
    let mut session = Session::new()?;
    if let Some(context) = &context {
        let ctx = waywallen_egl_ctx_t {
            egl_display: context.display(),
            get_proc_address: None,
        };
        check(
            unsafe { waywallen_display_bind_egl(session.raw, &ctx) },
            "bind EGL",
        )?;
        session.state.egl = true;
    }
    let deadline = Instant::now() + Duration::from_secs(seconds);
    session.connect(
        &socket()?,
        &format!("Typhon-runtime-probe-{}", std::process::id()),
        deadline,
    )?;
    let id = unsafe { waywallen_display_get_display_id(session.raw) };
    println!("connected display_id={id} (headless, not presented)");
    while session.state.frames < frames {
        session.dispatch(deadline)?;
    }
    println!(
        "ok frames={} imported_gl_frames={}",
        session.state.frames, session.state.imported_frames
    );
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("wallpaper runtime: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_fd() {
        assert!(poll_fd(-1, libc::POLLIN, Instant::now() + Duration::from_secs(1)).is_err());
    }

    #[test]
    fn expired_deadline_is_not_blocking() {
        use std::os::fd::AsRawFd;
        let (left, _right) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(poll_fd(left.as_raw_fd(), libc::POLLIN, Instant::now()).is_err());
    }

    #[test]
    fn detects_readable_socket() {
        use std::{io::Write, os::fd::AsRawFd};
        let (left, mut right) = std::os::unix::net::UnixStream::pair().unwrap();
        right.write_all(b"x").unwrap();
        assert_ne!(
            poll_fd(
                left.as_raw_fd(),
                libc::POLLIN,
                Instant::now() + Duration::from_secs(1)
            )
            .unwrap()
                & libc::POLLIN,
            0
        );
    }
}
