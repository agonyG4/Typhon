//! Verify the actual local logind session, not caller-supplied environment.
use std::{
    ffi::{CStr, CString},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
};
#[link(name = "systemd")]
unsafe extern "C" {
    fn sd_pid_get_session(pid: libc::pid_t, out: *mut *mut libc::c_char) -> i32;
    fn sd_session_get_class(id: *const libc::c_char, out: *mut *mut libc::c_char) -> i32;
    fn sd_session_get_type(id: *const libc::c_char, out: *mut *mut libc::c_char) -> i32;
    fn sd_session_get_seat(id: *const libc::c_char, out: *mut *mut libc::c_char) -> i32;
    fn sd_session_get_uid(id: *const libc::c_char, uid: *mut libc::uid_t) -> i32;
    fn sd_session_get_vt(id: *const libc::c_char, vt: *mut u32) -> i32;
    fn sd_session_is_active(id: *const libc::c_char) -> i32;
    fn sd_session_is_remote(id: *const libc::c_char) -> i32;
}
fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "greeter requires trusted executables and an active local dedicated logind session",
    )
}
fn get_string(call: impl FnOnce(*mut *mut libc::c_char) -> i32) -> io::Result<CString> {
    let mut out = std::ptr::null_mut();
    let rc = call(&mut out);
    if rc < 0 || out.is_null() {
        return Err(denied());
    }
    let s = unsafe { CStr::from_ptr(out) }.to_owned();
    unsafe {
        libc::free(out.cast());
    }
    Ok(s)
}
fn trusted(s: &str, name: &str) -> bool {
    let p = Path::new(s);
    p.is_absolute()
        && p.file_name().and_then(|s| s.to_str()) == Some(name)
        && p.canonicalize().is_ok_and(|canonical| {
            canonical == p
                && canonical.ancestors().enumerate().all(|(i, a)| {
                    std::fs::symlink_metadata(a).is_ok_and(|m| {
                        m.uid() == 0
                            && m.mode() & 0o022 == 0
                            && if i == 0 {
                                m.is_file() && m.mode() & 0o111 != 0 && m.mode() & 0o6000 == 0
                            } else {
                                m.is_dir()
                            }
                    })
                })
        })
}
pub fn validate(app: &[String]) -> io::Result<()> {
    let uid = unsafe { libc::geteuid() };
    let account = unsafe { libc::getpwnam(c"astrea-greeter".as_ptr()) };
    if uid == 0
        || account.is_null()
        || unsafe { (*account).pw_uid } != uid
        || !matches!(app,[p,flag,s] if flag=="--session"&&trusted(p,"astrea-login")&&trusted(s,"astrea-session"))
    {
        return Err(denied());
    }
    let id = get_string(|p| unsafe { sd_pid_get_session(0, p) })?;
    let p = id.as_ptr();
    let mut owner = 0;
    let mut vt = 0;
    if unsafe { sd_session_get_uid(p, &mut owner) } < 0
        || owner != uid
        || unsafe { sd_session_get_vt(p, &mut vt) } < 0
        || !(1..=63).contains(&vt)
        || unsafe { sd_session_is_active(p) } != 1
        || unsafe { sd_session_is_remote(p) } != 0
        || get_string(|o| unsafe { sd_session_get_class(p, o) })?.as_c_str() != c"greeter"
        || get_string(|o| unsafe { sd_session_get_type(p, o) })?.as_c_str() != c"wayland"
        || get_string(|o| unsafe { sd_session_get_seat(p, o) })?.as_c_str() != c"seat0"
    {
        return Err(denied());
    }
    let runtime = format!("/run/user/{uid}");
    if std::env::var("XDG_RUNTIME_DIR").as_deref() != Ok(runtime.as_str())
        || !std::fs::symlink_metadata(&runtime)
            .is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o777 == 0o700)
    {
        return Err(denied());
    }
    Ok(())
}
/// In the authenticated staged path, report that the Wayland server has
/// been constructed. The privileged worker alone chooses whether to switch.
pub fn prepared_wait_for_activation() -> io::Result<Option<crate::native_output::NativeSeatSession>> {
    use std::{io::Write, os::fd::FromRawFd, time::{Duration, Instant}};
    if std::env::var_os("ASTREA_STAGED_HANDOFF").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return Ok(None);
    }
    if std::env::var_os("ASTREA_PREPARE_FD").as_deref() != Some(std::ffi::OsStr::new("5")) {
        return Err(denied());
    }
    let id = get_string(|p| unsafe { sd_pid_get_session(0, p) })?;
    let p = id.as_ptr();
    let uid = unsafe { libc::geteuid() };
    let mut owner = 0;
    let mut vt = 0;
    if uid < 1000 || unsafe { sd_session_get_uid(p, &mut owner) } < 0 || owner != uid
        || unsafe { sd_session_get_vt(p, &mut vt) } < 0 || !(8..=15).contains(&vt)
        || unsafe { sd_session_is_remote(p) } != 0
        || get_string(|o| unsafe { sd_session_get_class(p, o) })?.as_c_str() != c"user"
        || get_string(|o| unsafe { sd_session_get_type(p, o) })?.as_c_str() != c"wayland"
        || get_string(|o| unsafe { sd_session_get_seat(p, o) })?.as_c_str() != c"seat0" {
        return Err(denied());
    }
    // Verify fd type and write-only access before taking ownership.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let flags = unsafe { libc::fcntl(5, libc::F_GETFL) };
    if unsafe { libc::fstat(5, &mut st) } != 0 || st.st_mode & libc::S_IFMT != libc::S_IFIFO
        || flags < 0 || flags & libc::O_ACCMODE != libc::O_WRONLY || flags & libc::O_NONBLOCK == 0 {
        return Err(denied());
    }
    if std::env::var_os("LIBSEAT_BACKEND").as_deref() != Some(std::ffi::OsStr::new("logind"))
        || std::env::var("XDG_SESSION_ID").ok().as_deref() != id.to_str().ok()
        || unsafe { sd_session_is_active(p) } != 0 {
        return Err(denied());
    }
    // TakeControl on the *inactive* destination asks logind to prepare
    // KD_GRAPHICS. No device is opened before activation.
    let seat = crate::native_output::NativeSeatSession::open_unactivated()?;
    if seat.seat_name().as_deref() != Some("seat0") { return Err(denied()); }
    let mut ready = unsafe { std::fs::File::from_raw_fd(5) };
    // Never leak the readiness capability to the shell or other children.
    if unsafe { libc::fcntl(5, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    ready.write_all(b"R")?;
    oblivion_one::compositor::login_handoff::install_presentation_notice(ready)?;
    eprintln!("astrea-handoff event=wayland_prepared vt={vt}");
    let activation_start = Instant::now();
    let deadline = activation_start + Duration::from_secs(10);
    let event_fd = seat.event_fd()?;
    while Instant::now() < deadline {
        seat.dispatch()?;
        // No device exists yet, so an initial disable is safe to acknowledge.
        if seat.disable_pending.get() { seat.acknowledge_disable()?; }
        match unsafe { sd_session_is_active(p) } {
            1 if seat.active.get() => {
                eprintln!("astrea-handoff event=seat_activated vt={vt} wait_ms={}", activation_start.elapsed().as_millis());
                return Ok(Some(seat));
            }
            0 | 1 => {
                // libseat delivers enable/disable on this fd. Recheck logind
                // periodically as its session state is an independent authority.
                // Never open a DRM device until both authorities agree.
                let mut event = libc::pollfd {
                    fd: event_fd, events: libc::POLLIN, revents: 0,
                };
                let timeout = deadline.saturating_duration_since(Instant::now())
                    .as_millis().clamp(1, 50) as i32;
                let result = unsafe { libc::poll(&mut event, 1, timeout) };
                if result < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted { return Err(error); }
                } else if event.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    return Err(io::Error::other("libseat event transport lost during handoff"));
                }
            }
            _ => return Err(denied()),
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}

/// Resolve this compositor's actual logind session, not a supplied environment.
pub fn desktop_lock_intent() -> Option<oblivion_one::lock_intent::LockIntent> {
    let id = get_string(|p| unsafe { sd_pid_get_session(0, p) }).ok()?;
    let mut owner = 0;
    if unsafe { sd_session_get_uid(id.as_ptr(), &mut owner) } < 0
        || owner != unsafe { libc::geteuid() }
        || unsafe { sd_session_is_remote(id.as_ptr()) } != 0
        || get_string(|p| unsafe { sd_session_get_class(id.as_ptr(), p) }).ok()?.as_c_str() != c"user"
        || get_string(|p| unsafe { sd_session_get_type(id.as_ptr(), p) }).ok()?.as_c_str() != c"wayland" {
        return None;
    }
    oblivion_one::lock_intent::LockIntent::new(id.to_str().ok()?).ok()
}

/// Only the root login supervisor may authorize preserving a scanout.
pub fn handoff_authorization()->Option<String>{
    use std::{io::Read,fs::OpenOptions,os::unix::fs::OpenOptionsExt};
    let path=Path::new("/run/astrea-login/handoff");
    let Ok(id)=get_string(|p|unsafe{sd_pid_get_session(0,p)}) else{return None;};
    if unsafe{sd_session_is_active(id.as_ptr())}!=1 ||
        get_string(|p|unsafe{sd_session_get_class(id.as_ptr(),p)}).ok().as_deref()!=Some(c"greeter"){
        return None;
    }
    if !path.ancestors().skip(1).all(|p|std::fs::symlink_metadata(p).is_ok_and(|m|m.is_dir()&&m.uid()==0&&m.mode()&0o022==0)){
        return None;
    }
    let Ok(file)=OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK|libc::O_CLOEXEC).open(path) else{return None;};
    if !file.metadata().is_ok_and(|m|m.is_file()&&m.uid()==0&&m.mode()&0o022==0&&m.len()<=128){return None;}
    let mut bytes=Vec::new();
    if file.take(129).read_to_end(&mut bytes).is_err(){return None;}
    let text=std::str::from_utf8(&bytes).ok()?;
    let mut lines=text.lines();
    if lines.next()?.as_bytes()!=id.as_bytes(){return None;}
    let attempt=lines.next()?;
    if lines.next().is_some()||attempt.len()>32||!attempt.starts_with("vt")||
        !attempt[2..].bytes().all(|b|b.is_ascii_digit()||b==b'-'){return None;}
    Some(attempt.to_string())
}

/// Explicit administrator opt-in, not a writable user preference.
pub fn acceleration_requested()->bool{
    // Recovery may only reduce privileges: never enable GPU globals from
    // an environment override. Keep the compositor's normal DRM/EGL path.
    if std::env::var_os("ASTREA_GREETER_SOFTWARE").as_deref() == Some(std::ffi::OsStr::new("1")) {
        return false;
    }
    let path=Path::new("/etc/astrea/login/accelerated");
    if !path.canonicalize().is_ok_and(|p|p==path) ||
        !path.ancestors().enumerate().all(|(i,a)|std::fs::symlink_metadata(a).is_ok_and(|m|
            m.uid()==0 && m.mode()&0o022==0 && if i==0{m.is_file()&&m.len()<=16}else{m.is_dir()})){
        return false;
    }
    std::fs::read_to_string(path).is_ok_and(|s|s.trim()=="enabled")
}
pub fn restrict_environment() {
    // SAFETY: called only from main before initialization/threads. No
    // concurrently accessed environment. Remove opt-in traces (keycodes),
    // wallpaper, desktop launch overrides, and inherited display endpoints.
    let remove: Vec<_> = std::env::vars_os()
        .filter_map(|(k, _)| {
            let key = k.to_string_lossy();
            (key.starts_with("TYPHON_")
                || key.starts_with("OBLIVION_ONE_")
                || matches!(
                    key.as_ref(),
                    "DISPLAY" | "WAYLAND_DISPLAY" | "WAYLAND_SOCKET" | "RUST_LOG" | "WAYLAND_DEBUG"
                ))
            .then_some(k)
        })
        .filter(|k| !k.to_string_lossy().starts_with("OBLIVION_ONE_XKB_"))
        .collect();
    unsafe {
        for key in remove {
            std::env::remove_var(key);
        }
        for (k, v) in [
            ("LIBSEAT_BACKEND", "logind"),
            ("OBLIVION_ONE_DRM_BACKEND", "libseat"),
            ("OBLIVION_ONE_INPUT_BACKEND", "libseat"),
            ("TYPHON_WALLPAPER_RUNTIME", "0"),
            ("TYPHON_XWAYLAND", "off"),
        ] {
            std::env::set_var(k, v);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_paths() {
        assert!(!trusted("/tmp/astrea-login", "astrea-login"));
        assert!(!trusted("/usr/bin/true", "astrea-login"));
    }
}
