//! Bounded, project-private Scene cache. Only the cache leaf is writable in
//! the sandbox; the identity and lock are never mounted. Contention or unsafe
//! paths fall back to the existing ephemeral cache.
use std::{
    fs::{self, File, OpenOptions},
    hash::{Hash, Hasher},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

const BUCKETS: u64 = 32;
const MAX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 4096;
const MAX_DEPTH: usize = 16;

fn private_dir(path: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err(io::Error::other("unsafe wallpaper cache directory"));
    }
    Ok(())
}

fn bounded(path: &Path) -> io::Result<bool> {
    let mut stack = vec![(path.to_owned(), 0)];
    let mut bytes = 0u64;
    let mut entries = 0;
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Ok(false);
        }
        let meta = fs::symlink_metadata(&dir)?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
            return Ok(false);
        }
        for item in fs::read_dir(dir)? {
            let item = item?;
            entries += 1;
            if entries > MAX_ENTRIES {
                return Ok(false);
            }
            let m = fs::symlink_metadata(item.path())?;
            if m.uid() != unsafe { libc::geteuid() } {
                return Ok(false);
            }
            if m.is_dir() {
                stack.push((item.path(), depth + 1));
            } else if m.is_file() && m.nlink() == 1 {
                bytes = bytes.saturating_add(m.len().max(m.blocks().saturating_mul(512)));
                if bytes > MAX_BYTES {
                    return Ok(false);
                }
            } else {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn discard(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub(super) struct CacheLease {
    path: PathBuf,
    _lock: File,
}
impl CacheLease {
    pub(super) fn acquire(profile: &super::sandbox::Profile, node: &Path) -> io::Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| io::Error::other("HOME missing"))?;
        let base = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".cache"));
        fs::create_dir_all(&base)?;
        let base = base.canonicalize()?;
        let m = fs::symlink_metadata(&base)?;
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
            return Err(io::Error::other("unsafe XDG cache"));
        }
        let root = base.join("astrea-wallpaper-scene-cache-v1");
        private_dir(&root)?;
        // Exact identity is checked independently of the bucket hash.
        // Include generation, project, assets, device and network domain.
        let driver = fs::read_to_string("/sys/module/nvidia/version").unwrap_or_default();
        let kernel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        let identity = serde_json::to_vec(&(
            &profile.root,
            &profile.project,
            &profile.assets,
            node,
            fs::metadata(node)?.rdev(),
            profile.network,
            &profile.cache_permissions,
            driver,
            kernel,
        ))
        .map_err(io::Error::other)?;
        Self::acquire_at(&root, &identity)
    }

    fn acquire_at(root: &Path, identity: &[u8]) -> io::Result<Self> {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        identity.hash(&mut h);
        let slot = root.join(format!("{:02}", h.finish() % BUCKETS));
        private_dir(&slot)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(slot.join("lock"))?;
        let m = lock.metadata()?;
        if !m.is_file()
            || m.uid() != unsafe { libc::geteuid() }
            || m.mode() & 0o077 != 0
            || unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0
        {
            return Err(io::Error::other("wallpaper cache busy or unsafe"));
        }
        let path = slot.join("cache");
        let id = slot.join("identity");
        let mut previous = Vec::new();
        let same = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&id)
            .and_then(|f| {
                if !f.metadata()?.is_file() {
                    return Err(io::Error::other("unsafe identity"));
                }
                f.take(65537).read_to_end(&mut previous)
            })
            .is_ok()
            && previous == identity;
        if !same || !bounded(&path).unwrap_or(false) {
            discard(&path)?;
            discard(&id)?;
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&id)?;
            f.write_all(identity)?;
        }
        private_dir(&path)?;
        Ok(Self { path, _lock: lock })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}
impl Drop for CacheLease {
    fn drop(&mut self) {
        // This is an idle storage bound, not an online filesystem quota.
        // Scope retains the lease until all children have been stopped.
        if !bounded(&self.path).unwrap_or(false) {
            let _ = discard(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_lock_and_reuse() {
        let root = std::env::temp_dir().join(format!(
            "typhon-cache-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        private_dir(&root).unwrap();
        let first = CacheLease::acquire_at(&root, b"project A").unwrap();
        fs::write(first.path().join("shader"), b"shader").unwrap();
        assert!(CacheLease::acquire_at(&root, b"project A").is_err());
        drop(first);
        let next = CacheLease::acquire_at(&root, b"project A").unwrap();
        assert_eq!(fs::read(next.path().join("shader")).unwrap(), b"shader");
        std::os::unix::fs::symlink("/etc/passwd", next.path().join("escape")).unwrap();
        let path = next.path().to_owned();
        drop(next);
        assert!(!path.exists());
        let next = CacheLease::acquire_at(&root, b"project A").unwrap();
        let large = File::create(next.path().join("oversized")).unwrap();
        large.set_len(MAX_BYTES + 1).unwrap();
        drop(large);
        let path = next.path().to_owned();
        drop(next);
        assert!(!path.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
