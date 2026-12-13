//! Durable, session-scoped lock request and event-driven agent wakeup.
use std::{io::{self, Read, Write}, fs::{self, File, OpenOptions},
    os::{fd::{AsRawFd, FromRawFd, OwnedFd}, unix::{ffi::OsStrExt, fs::{MetadataExt, OpenOptionsExt}}},
    path::{Path, PathBuf}};
use async_io::Async;

/// Launch-time executable identity, shared with the security-service restart
/// factory. Keeping the file open prevents inode reuse while it is authorized.
#[derive(Debug, Clone, Default)]
pub struct LockAgentAuthority(std::sync::Arc<std::sync::Mutex<Option<File>>>);
impl LockAgentAuthority {
    pub fn pin(&self, executable: &Path) -> io::Result<()> {
        if !executable.ancestors().enumerate().all(|(i,p)| {
            fs::symlink_metadata(p).is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0
                && if i == 0 { m.is_file() && m.mode() & 0o111 != 0 && m.mode() & 0o6000 == 0 }
                   else { m.is_dir() })
        }) { return Err(invalid()); }
        let f = OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK).open(executable)?;
        let meta = f.metadata()?;
        if !meta.is_file() || meta.uid()!=0 || meta.mode() & 0o6022 != 0 || meta.mode() & 0o111 == 0 {
            return Err(invalid());
        }
        *self.0.lock().map_err(|_| invalid())? = Some(f);
        Ok(())
    }
    pub fn authorizes(&self, pid: u32) -> bool {
        if pid == 0 { return false; }
        (|| -> io::Result<bool> {
            let guard = self.0.lock().map_err(|_| invalid())?;
            let Some(file) = guard.as_ref() else { return Ok(false); };
            let expected = file.metadata()?;
            let live = fs::metadata(format!("/proc/{pid}/exe"))?;
            let parent = fs::read_to_string(format!("/proc/{pid}/status"))?.lines()
                .find_map(|line| line.strip_prefix("PPid:").and_then(|p| p.trim().parse::<u32>().ok()));
            Ok(expected.dev() == live.dev() && expected.ino() == live.ino()
                && parent == Some(std::process::id()))
        })().unwrap_or(false)
    }
}

pub struct LockIntent { path: PathBuf, ready: PathBuf }
fn invalid() -> io::Error { io::Error::other("invalid private lock intent") }
fn valid_file(m: &fs::Metadata) -> bool {
    m.is_file() && m.uid() == unsafe { libc::geteuid() }
        && m.mode() & 0o077 == 0 && m.nlink() == 1
}
fn open_marker(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new().write(true).create(true).truncate(false)
        .mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(path)?;
    if !valid_file(&file.metadata()?) { return Err(invalid()); }
    Ok(file)
}
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}
impl LockIntent {
    pub fn new(session: &str) -> io::Result<Self> {
        if session.is_empty() || session.len() > 64
            || !session.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
            return Err(invalid());
        }
        let uid = unsafe { libc::geteuid() };
        let runtime = PathBuf::from(format!("/run/user/{uid}"));
        if uid == 0 || std::env::var_os("XDG_RUNTIME_DIR").as_deref() != Some(runtime.as_os_str())
            || !fs::symlink_metadata(&runtime).is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o777 == 0o700) {
            return Err(invalid());
        }
        Ok(Self { path: runtime.join(format!("astrea-lock-intent-{session}")),
            ready: runtime.join(format!("astrea-lock-agent-{session}.ready")) })
    }
    pub fn pending(&self) -> bool {
        fs::symlink_metadata(&self.path).is_ok_and(|m| valid_file(&m))
    }
    pub fn set(&self) -> io::Result<()> { open_marker(&self.path).map(drop) }
    pub fn clear(&self) -> io::Result<()> { remove(&self.path) }
    pub fn publish_ready(&self) -> io::Result<()> {
        let mut file = open_marker(&self.ready)?;
        file.set_len(0)?;
        write!(file, "{}", std::process::id())
    }
    pub fn retire_ready(&self) -> io::Result<()> { remove(&self.ready) }
    // The marker is only a liveness signal; the compositor verifies the
    // peer against the launch-time authority, never against a replaced path.
    pub fn ready_pid(&self) -> Option<u32> {
        (|| -> io::Result<u32> {
            let file = OpenOptions::new().read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(&self.ready)?;
            let meta = file.metadata()?;
            if !valid_file(&meta) || meta.len() > 16 { return Err(invalid()); }
            let mut value = String::new();
            file.take(17).read_to_string(&mut value)?;
            let pid: u32 = value.parse().map_err(|_| invalid())?;
            if pid == 0 { return Err(invalid()); }
            Ok(pid)
        })().ok()
    }
    pub fn watch(&self) -> io::Result<Async<OwnedFd>> {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 { return Err(io::Error::last_os_error()); }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let dir = std::ffi::CString::new(self.path.parent().ok_or_else(invalid)?.as_os_str().as_bytes())?;
        let mask = libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_ONLYDIR | libc::IN_DONT_FOLLOW;
        if unsafe { libc::inotify_add_watch(fd.as_raw_fd(), dir.as_ptr(), mask) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Async::new(fd)
    }
    pub async fn wait(&self, watch: &Async<OwnedFd>) -> io::Result<()> {
        loop {
            if self.pending() { return Ok(()); }
            watch.read_with(|fd| {
                let mut data = [0u8;4096];
                let n = unsafe { libc::read(fd.as_raw_fd(), data.as_mut_ptr().cast(), data.len()) };
                if n < 0 { return Err(io::Error::last_os_error()); }
                if n == 0 { return Err(invalid()); }
                let mut i = 0;
                while i + size_of::<libc::inotify_event>() <= n as usize {
                    let event = unsafe { std::ptr::read_unaligned(data.as_ptr().add(i).cast::<libc::inotify_event>()) };
                    if event.mask & (libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0 { return Err(invalid()); }
                    i += size_of::<libc::inotify_event>() + event.len as usize;
                }
                Ok(())
            }).await?;
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn pinned_authority_requires_matching_direct_child() {
        let authority = LockAgentAuthority::default();
        let mut child = std::process::Command::new("/usr/bin/sleep").arg("5").spawn().unwrap();
        let pid = child.id();
        assert!(!authority.authorizes(pid));
        authority.pin(Path::new("/usr/bin/sleep")).unwrap();
        assert!(authority.authorizes(pid));
        assert!(!authority.authorizes(std::process::id()));
        authority.pin(Path::new("/usr/bin/true")).unwrap();
        assert!(!authority.authorizes(pid));
        child.kill().unwrap();
        child.wait().unwrap();
    }
    #[test]
    fn marker_wakes_an_idle_agent_and_survives_until_cleared() {
        // A unique isolated directory, never the actual login runtime.
        let dir = std::env::temp_dir().join(format!("astrea-intent-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
        let _cleanup = Cleanup(dir.clone());
        let intent = LockIntent { path: dir.join("intent"), ready: dir.join("ready") };
        let watch = intent.watch().unwrap();
        assert!(!intent.pending());
        let producer = LockIntent { path: intent.path.clone(), ready: intent.ready.clone() };
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            producer.set().unwrap();
        });
        let woke = futures_lite::future::block_on(futures_lite::future::race(
            async { intent.wait(&watch).await.is_ok() },
            async { async_io::Timer::after(Duration::from_secs(2)).await; false },
        ));
        thread.join().unwrap();
        assert!(woke && intent.pending());
        assert!(futures_lite::future::block_on(intent.wait(&watch)).is_ok());
        intent.clear().unwrap();
        assert!(!intent.pending());
        std::os::unix::fs::symlink("/dev/null", &intent.path).unwrap();
        assert!(!intent.pending());
        assert!(intent.set().is_err());
    }
}
