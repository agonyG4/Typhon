//! Optional live property control. File reads and parsing never run on EGL.
//! The owner writes an atomic JSON snapshot with a monotonically increasing
//! revision. The latest snapshot is replayed after a producer restart.
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    io,
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
const LIMIT: usize = 24 * 1024;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    revision: u64,
    #[serde(default)]
    settings: BTreeMap<String, String>,
    #[serde(default)]
    properties: BTreeMap<String, serde_json::Value>,
}
#[derive(Clone)]
pub(super) struct Update {
    pub revision: u64,
    pub settings: Vec<(String, String)>,
}
fn parse(raw: &[u8]) -> io::Result<Update> {
    let doc: Document = serde_json::from_slice(raw).map_err(io::Error::other)?;
    if doc.revision == 0 || doc.settings.len() + doc.properties.len() > 128 {
        return Err(super::invalid("invalid control revision or count"));
    }
    let mut settings = doc.settings;
    for (key, value) in doc.properties {
        if settings.contains_key(&key) {
            return Err(super::invalid("duplicate property/setting"));
        }
        settings.insert(
            key,
            serde_json::to_string(&value).map_err(io::Error::other)?,
        );
    }
    for (key, value) in &settings {
        if key.is_empty()
            || key.len() > 256
            || key.starts_with("astrea.")
            || key == "render_node"
            || matches!(key.as_str(), "resolution" | "custom_extent" | "hwdec")
            || value.contains('\0')
            || key.contains('\0')
        {
            return Err(super::invalid("invalid live control key/value"));
        }
        if key == "fps" && !value.parse::<u32>().is_ok_and(|v| (1..=60).contains(&v)) {
            return Err(super::invalid("fps must be 1..60"));
        }
    }
    Ok(Update {
        revision: doc.revision,
        settings: settings.into_iter().collect(),
    })
}
fn wake_fd() -> io::Result<OwnedFd> {
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}
fn read_update(path: &std::path::Path) -> io::Result<Update> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } {
        return Err(super::invalid("control path is not an owned regular file"));
    }
    let mut raw = Vec::new();
    file.take((LIMIT + 1) as u64).read_to_end(&mut raw)?;
    if raw.len() > LIMIT {
        return Err(super::invalid("control file exceeds limit"));
    }
    parse(&raw)
}
fn watch(path: &std::path::Path) -> io::Result<OwnedFd> {
    let dir = path
        .parent()
        .ok_or_else(|| super::invalid("control file has no parent"))?;
    let dir = std::ffi::CString::new(dir.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let raw = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mask = libc::IN_CLOSE_WRITE
        | libc::IN_MOVED_TO
        | libc::IN_CREATE
        | libc::IN_ATTRIB
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF;
    if unsafe { libc::inotify_add_watch(raw, dir.as_ptr(), mask) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}
fn run_watch_from(
    path: PathBuf,
    fd: OwnedFd,
    stop: Arc<OwnedFd>,
    latest: Arc<Mutex<Option<Update>>>,
    pending: Arc<AtomicBool>,
    seen: &mut u64,
) -> io::Result<()> {
    let mut update = || {
        if let Ok(value) = read_update(&path)
            && value.revision > *seen
        {
            *seen = value.revision;
            if let Ok(mut slot) = latest.lock() {
                *slot = Some(value);
                pending.store(true, Ordering::Release);
            }
        }
    };
    update();
    let mut bytes = [0u8; 4096];
    loop {
        let mut polls = [
            libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stop.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let rc = unsafe { libc::poll(polls.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if polls[1].revents != 0 {
            return Ok(());
        }
        if polls[0].revents & libc::POLLIN == 0 {
            return Err(super::invalid("control watch disconnected"));
        }
        let n = unsafe { libc::read(fd.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if matches!(
                e.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) {
                continue;
            }
            return Err(e);
        }
        let mut offset = 0usize;
        let mut changed = false;
        let header = std::mem::size_of::<libc::inotify_event>();
        while offset + header <= n as usize {
            let event = unsafe {
                std::ptr::read_unaligned(bytes.as_ptr().add(offset).cast::<libc::inotify_event>())
            };
            offset += header;
            let end = offset
                .checked_add(event.len as usize)
                .ok_or_else(|| super::invalid("control watch length overflow"))?;
            if end > n as usize {
                return Err(super::invalid("truncated control watch event"));
            }
            if event.mask & (libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0 {
                return Err(super::invalid("control directory moved or removed"));
            }
            let name = &bytes[offset..end];
            let name = &name[..name.iter().position(|b| *b == 0).unwrap_or(name.len())];
            changed |= event.mask & libc::IN_Q_OVERFLOW != 0
                || path.file_name().is_some_and(|v| v.as_bytes() == name);
            offset = end;
        }
        if changed {
            update();
        }
    }
}
fn run_watch(
    path: PathBuf,
    mut fd: Option<OwnedFd>,
    stop: Arc<OwnedFd>,
    latest: Arc<Mutex<Option<Update>>>,
    pending: Arc<AtomicBool>,
) -> io::Result<()> {
    let mut seen = 0;
    loop {
        if let Some(w) = fd.take() {
            match run_watch_from(
                path.clone(),
                w,
                stop.clone(),
                latest.clone(),
                pending.clone(),
                &mut seen,
            ) {
                Ok(()) => return Ok(()),
                Err(e) => eprintln!("wallpaper control: watch lost, retrying: {e}"),
            }
        }
        let mut p = libc::pollfd {
            fd: stop.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut p, 1, 500) };
        if rc > 0 {
            return Ok(());
        }
        if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return Err(io::Error::last_os_error());
        }
        fd = watch(&path).ok();
    }
}
pub(super) struct Control {
    latest: Arc<Mutex<Option<Update>>>,
    stop: Arc<OwnedFd>,
    pending: Arc<AtomicBool>,
    applied: u64,
}
impl Control {
    pub fn open() -> io::Result<Option<Self>> {
        let Some(path) = std::env::var_os("TYPHON_WALLPAPER_ENGINE_CONTROL").map(PathBuf::from)
        else {
            return Ok(None);
        };
        if !path.is_absolute() {
            return Err(super::invalid("control file must be absolute"));
        }
        let fd = watch(&path).ok();
        let latest = Arc::new(Mutex::new(None));
        let stop = Arc::new(wake_fd()?);
        let pending = Arc::new(AtomicBool::new(false));
        let (l, s, p) = (latest.clone(), stop.clone(), pending.clone());
        use oblivion_one::native::scheduling_qos as qos;
        qos::inhibit_render_worker_rt(qos::render_rt_worker(unsafe { libc::gettid() }));
        qos::spawn_background("wallpaper-control", move || {
            if let Err(e) = run_watch(path, fd, s, l, p) {
                eprintln!("wallpaper control: {e}");
            }
        })?;
        Ok(Some(Self {
            latest,
            stop,
            pending,
            applied: 0,
        }))
    }
    // The existing visible-session maintenance wake observes this flag;
    // hidden sessions replay the last revision on resume.
    pub fn deadline(&self) -> Option<Instant> {
        self.pending.load(Ordering::Acquire).then(Instant::now)
    }
    pub fn take(&mut self, _now: Instant) -> Option<Update> {
        if !self.pending.load(Ordering::Acquire) {
            return None;
        }
        let mut slot = self.latest.try_lock().ok()?;
        let update = slot.take();
        self.pending.store(false, Ordering::Release);
        let update = update?;
        if update.revision <= self.applied {
            return None;
        }
        self.applied = update.revision;
        Some(update)
    }
}
impl Drop for Control {
    fn drop(&mut self) {
        let value = 1u64;
        unsafe {
            libc::write(self.stop.as_raw_fd(), (&value as *const u64).cast(), 8);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inotify_observes_atomic_revision_replacement() {
        use std::time::Duration;
        let dir = std::env::temp_dir().join(format!("typhon-control-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("control.json");
        std::fs::write(&path, br#"{"revision":1,"settings":{"fps":"30"}}"#).unwrap();
        let fd = watch(&path).unwrap();
        let latest = Arc::new(Mutex::new(None));
        let pending = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(wake_fd().unwrap());
        let (l, p, s) = (latest.clone(), pending.clone(), stop.clone());
        let thread = std::thread::spawn(move || run_watch(path, Some(fd), s, l, p));
        let mut control = Control {
            latest,
            stop,
            pending,
            applied: 0,
        };
        let wait = |control: &mut Control| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if let Some(update) = control.take(Instant::now()) {
                    return update.revision;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            0
        };
        let first = wait(&mut control);
        let tmp = dir.join("new.json");
        std::fs::write(&tmp, br#"{"revision":2,"settings":{"fps":"45"}}"#).unwrap();
        std::fs::rename(&tmp, dir.join("control.json")).unwrap();
        let second = wait(&mut control);
        std::fs::remove_dir_all(&dir).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("control.json"),
            br#"{"revision":3,"settings":{"fps":"50"}}"#,
        )
        .unwrap();
        let third = wait(&mut control);
        assert_eq!(third, 3);

        drop(control);
        thread.join().unwrap().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!((first, second), (1, 2));
    }
    #[test]
    fn typed_values_and_reserved_keys() {
        let u=parse(br#"{"revision":2,"settings":{"fps":"45"},"properties":{"parallax":true,"amount":0.5}}"#).unwrap();
        assert_eq!(u.revision, 2);
        assert!(u.settings.contains(&("parallax".into(), "true".into())));
        assert!(parse(br#"{"revision":1,"settings":{"render_node":"/dev/null"}}"#).is_err());
        assert!(parse(br#"{"revision":1,"settings":{"fps":"0"}}"#).is_err());
    }
}
