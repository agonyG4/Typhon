use std::{
    fmt,
    fs::File,
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    os::unix::fs::MetadataExt,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

#[cfg(test)]
use std::fs::OpenOptions;

#[derive(Clone)]
pub struct DrmSyncobjDevice {
    file: Arc<File>,
    imports: Arc<Mutex<TimelineImportRegistry>>,
}

// Linux F_DUPFD_QUERY compares open file descriptions (not inode numbers).
// It provides a positive alias proof only. Two separate exports of a single
// syncobj may have different open file descriptions.
const F_DUPFD_QUERY_LINUX: libc::c_int = 1027;
const MAX_TRACKED_IMPORTS: usize = 256;

#[derive(Default)]
struct TimelineImportRegistry {
    supported: Option<bool>,
    entries: Vec<Weak<DrmSyncobjTimelineInner>>,
}

fn same_open_file(a: BorrowedFd<'_>, b: BorrowedFd<'_>) -> io::Result<bool> {
    // SAFETY: both descriptors are borrowed and live during this ioctl-like fcntl.
    match unsafe { libc::fcntl(a.as_raw_fd(), F_DUPFD_QUERY_LINUX, b.as_raw_fd()) } {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(io::Error::last_os_error()),
    }
}

impl fmt::Debug for DrmSyncobjDevice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DrmSyncobjDevice")
            .finish_non_exhaustive()
    }
}

impl DrmSyncobjDevice {
    #[cfg(test)]
    pub fn open_available() -> Option<Self> {
        syncobj_device_candidates()
            .into_iter()
            .filter_map(|path| OpenOptions::new().read(true).write(true).open(path).ok())
            .map(|file| Self {
                file: Arc::new(file),
                imports: Default::default(),
            })
            .find(device_supports_timeline_contract)
    }

    pub fn from_active_drm_file(file: &File) -> io::Result<Self> {
        let file = duplicate_file_cloexec(file.as_fd())?;
        let device = Self {
            file: Arc::new(file),
            imports: Default::default(),
        };
        if !device_supports_timeline_contract(&device) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "active DRM device does not support timeline create/import",
            ));
        }
        Ok(device)
    }

    pub fn import_timeline_fd(&self, fd: OwnedFd) -> io::Result<DrmSyncobjTimeline> {
        // Serialize import matching; weak entries cannot keep DRM handles
        // or client timelines alive. Holding an original FD is bounded.
        let mut imports = self.imports.lock().unwrap_or_else(|e| e.into_inner());
        if imports.supported.is_none() {
            imports.supported = Some(same_open_file(fd.as_fd(), fd.as_fd()).is_ok_and(|same| same));
        }
        if imports.supported == Some(true) {
            imports.entries.retain(|entry| entry.strong_count() != 0);
            for existing in imports.entries.iter().filter_map(Weak::upgrade) {
                if existing.import_fd.as_ref().is_some_and(|original| {
                    same_open_file(original.as_fd(), fd.as_fd()).is_ok_and(|same| same)
                }) {
                    return Ok(DrmSyncobjTimeline { inner: existing });
                }
            }
        }
        let mut args = drm_sys::drm_syncobj_handle {
            handle: 0,
            flags: drm_sys::DRM_SYNCOBJ_FD_TO_HANDLE_FLAGS_TIMELINE,
            fd: fd.as_raw_fd(),
            pad: 0,
            point: 0,
        };
        raw_drm_ioctl(
            self.file.as_fd().as_raw_fd(),
            drm_iowr::<drm_sys::drm_syncobj_handle>(0xC2),
            &mut args,
        )?;
        let track = imports.supported == Some(true) && imports.entries.len() < MAX_TRACKED_IMPORTS;
        let timeline =
            DrmSyncobjTimeline::from_handle(self.clone(), args.handle, track.then_some(fd));
        if track {
            imports.entries.push(Arc::downgrade(&timeline.inner));
        }
        Ok(timeline)
    }

    pub fn device_identity(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.rdev())
    }

    pub fn create_timeline(&self) -> io::Result<DrmSyncobjTimeline> {
        let handle = drm_ffi::syncobj::create(self.file.as_fd(), false)?.handle;
        Ok(DrmSyncobjTimeline::from_handle(self.clone(), handle, None))
    }

    #[cfg(test)]
    pub fn create_timeline_for_tests(&self) -> io::Result<DrmSyncobjTimeline> {
        self.create_timeline()
    }

    fn destroy_handle(&self, handle: u32) {
        let _ = drm_ffi::syncobj::destroy(self.file.as_fd(), handle);
    }

    fn signal_point(&self, handle: u32, point: u64) -> io::Result<()> {
        drm_ffi::syncobj::timeline_signal(self.file.as_fd(), &[handle], &[point])?;
        Ok(())
    }

    fn point_signaled(&self, handle: u32, point: u64) -> io::Result<bool> {
        match drm_ffi::syncobj::timeline_wait(
            self.file.as_fd(),
            &[handle],
            &[point],
            0,
            true,
            false,
            false,
        ) {
            Ok(_) => Ok(true),
            Err(error) if syncobj_wait_timed_out(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub fn as_file(&self) -> &File {
        &self.file
    }
}

/// Resolve a binary release syncobj imported from a producer. If a sync-file
/// is supplied, attach its fence directly to the existing object (without
/// waiting on the CPU). The caller retains both FDs, including on failure.
#[cfg(feature = "wallpaper-runtime")]
pub fn release_binary_syncobj(
    drm: BorrowedFd<'_>,
    release: BorrowedFd<'_>,
    fence: Option<BorrowedFd<'_>>,
) -> io::Result<()> {
    let handle = drm_ffi::syncobj::fd_to_handle(drm, release, false)?.handle;
    let result = if let Some(fence) = fence {
        let mut args = drm_sys::drm_syncobj_handle {
            handle,
            flags: drm_sys::DRM_SYNCOBJ_FD_TO_HANDLE_FLAGS_IMPORT_SYNC_FILE,
            fd: fence.as_raw_fd(),
            pad: 0,
            point: 0,
        };
        raw_drm_ioctl(
            drm.as_raw_fd(),
            drm_iowr::<drm_sys::drm_syncobj_handle>(0xC2),
            &mut args,
        )
    } else {
        drm_ffi::syncobj::signal(drm, &[handle]).map(|_| ())
    };
    let _ = drm_ffi::syncobj::destroy(drm, handle);
    result
}

fn duplicate_file_cloexec(file: BorrowedFd<'_>) -> io::Result<File> {
    let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: F_DUPFD_CLOEXEC returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[derive(Clone)]
pub struct DrmSyncobjTimeline {
    inner: Arc<DrmSyncobjTimelineInner>,
}

impl fmt::Debug for DrmSyncobjTimeline {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DrmSyncobjTimeline")
            .field("handle", &self.handle())
            .finish()
    }
}

impl DrmSyncobjTimeline {
    fn from_handle(device: DrmSyncobjDevice, handle: u32, import_fd: Option<OwnedFd>) -> Self {
        // This is an import identity, NOT a kernel syncobj identity. Distinct
        // imports can alias. Never recycle it: callbacks may outlive handles.
        static NEXT_IMPORT: AtomicU64 = AtomicU64::new(1);
        let import_id = NEXT_IMPORT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("DRM syncobj import identity exhausted");
        Self {
            inner: Arc::new(DrmSyncobjTimelineInner {
                device,
                handle,
                import_id,
                import_fd,
            }),
        }
    }

    pub(crate) fn import_identity(&self) -> u64 {
        self.inner.import_id
    }

    pub fn handle(&self) -> u32 {
        self.inner.handle
    }

    pub fn same_timeline(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Stable identity of the canonical import, not a universal kernel
    /// syncobj identity. Never recycle it even after all references drop.
    pub(crate) fn release_index_identity(&self) -> u64 {
        self.import_identity()
    }

    pub fn signal_point(&self, point: u64) -> io::Result<()> {
        self.inner.device.signal_point(self.inner.handle, point)
    }

    pub fn point_signaled(&self, point: u64) -> io::Result<bool> {
        self.inner.device.point_signaled(self.inner.handle, point)
    }

    /// Export the fence already materialized at this exact timeline point.
    /// Never wait for a future submission, and never signal the source.
    /// A missing point or unsupported driver returns an error; the caller
    /// must retain its normal acquire-readiness path in that case.
    pub fn export_acquire_fence(&self, point: u64) -> io::Result<OwnedFd> {
        let device = &self.inner.device;
        let temporary = device.create_timeline()?;
        drm_ffi::syncobj::transfer(
            device.as_file().as_fd(), self.handle(), temporary.handle(), point, 0,
        )?;
        let exported = drm_ffi::syncobj::handle_to_fd(
            device.as_file().as_fd(), temporary.handle(), true,
        )?;
        if exported.fd < 0 {
            return Err(io::Error::other("syncobj export returned invalid FD"));
        }
        // SAFETY: successful handle_to_fd transfers a new descriptor; its
        // fence reference survives destruction of the temporary syncobj.
        Ok(unsafe { OwnedFd::from_raw_fd(exported.fd) })
    }

    /// Attach a submitted sync-file fence to this timeline point without
    /// waiting for it to signal. The kernel retains the fence on success.
    ///
    /// The caller must prove that the fence covers every remaining use of
    /// the buffer and that the release point cannot be reactivated. This
    /// operation is irreversible; a failed import/transfer does not authorize
    /// signalling the point from the CPU.
    pub fn import_release_fence(&self, point: u64, fence: BorrowedFd<'_>) -> io::Result<()> {
        // Import into a private binary syncobj on the same DRM file. Using
        // an owned temporary handle also cleans up on either ioctl failure.
        let device = &self.inner.device;
        let temporary = device.create_timeline()?;
        let mut args = drm_sys::drm_syncobj_handle {
            handle: temporary.handle(),
            flags: drm_sys::DRM_SYNCOBJ_FD_TO_HANDLE_FLAGS_IMPORT_SYNC_FILE,
            fd: fence.as_raw_fd(),
            pad: 0,
            point: 0,
        };
        raw_drm_ioctl(
            device.as_file().as_raw_fd(),
            drm_iowr::<drm_sys::drm_syncobj_handle>(0xC2),
            &mut args,
        )?;
        drm_ffi::syncobj::transfer(
            device.as_file().as_fd(),
            temporary.handle(),
            self.handle(),
            0,
            point,
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn invalid_for_tests(handle: u32) -> Self {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/null")
            .expect("open /dev/null for fake syncobj timeline");
        Self::from_handle(
            DrmSyncobjDevice {
                file: Arc::new(file),
                imports: Default::default(),
            },
            handle,
            None,
        )
    }

    #[doc(hidden)]
    pub fn register_eventfd(
        &self,
        point: u64,
        event_fd: BorrowedFd<'_>,
    ) -> Result<(), SyncobjEventfdError> {
        drm_ffi::syncobj::eventfd(
            self.inner.device.as_file().as_fd(),
            self.handle(),
            point,
            event_fd,
            false,
        )
        .map(|_| ())
        .map_err(classify_syncobj_eventfd_error)
    }

    pub fn export_timeline_fd(&self) -> io::Result<File> {
        let mut args = drm_sys::drm_syncobj_handle {
            handle: self.handle(),
            flags: drm_sys::DRM_SYNCOBJ_HANDLE_TO_FD_FLAGS_TIMELINE,
            fd: -1,
            pad: 0,
            point: 0,
        };
        raw_drm_ioctl(
            self.inner.device.as_file().as_fd().as_raw_fd(),
            drm_iowr::<drm_sys::drm_syncobj_handle>(0xC1),
            &mut args,
        )?;
        // SAFETY: DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD returns a newly owned file
        // descriptor on success, and this File takes over that ownership.
        Ok(unsafe { File::from_raw_fd(args.fd) })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncobjEventfdErrnoClass {
    Unsupported,
    Failure(i32),
}

#[derive(Debug)]
pub struct SyncobjEventfdError {
    source: io::Error,
    class: SyncobjEventfdErrnoClass,
}

impl SyncobjEventfdError {
    pub const fn class(&self) -> SyncobjEventfdErrnoClass {
        self.class
    }

    pub fn raw_os_error(&self) -> Option<i32> {
        self.source.raw_os_error()
    }

    pub fn into_io_error(self) -> io::Error {
        self.source
    }

    #[cfg(test)]
    pub(crate) fn from_errno(errno: i32) -> Self {
        classify_syncobj_eventfd_error(io::Error::from_raw_os_error(errno))
    }
}

impl fmt::Display for SyncobjEventfdError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.source.fmt(formatter)
    }
}

impl std::error::Error for SyncobjEventfdError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

fn classify_syncobj_eventfd_error(error: io::Error) -> SyncobjEventfdError {
    let class = error
        .raw_os_error()
        .map(classify_syncobj_eventfd_errno)
        .unwrap_or(SyncobjEventfdErrnoClass::Failure(0));
    SyncobjEventfdError {
        source: error,
        class,
    }
}

const fn classify_syncobj_eventfd_errno(errno: i32) -> SyncobjEventfdErrnoClass {
    if errno == libc::ENOTTY || errno == libc::EOPNOTSUPP || errno == libc::ENOSYS {
        SyncobjEventfdErrnoClass::Unsupported
    } else {
        SyncobjEventfdErrnoClass::Failure(errno)
    }
}

#[cfg(test)]
fn build_syncobj_eventfd_request(
    handle: u32,
    point: u64,
    event_fd: libc::c_int,
) -> io::Result<drm_sys::drm_syncobj_eventfd> {
    if event_fd < 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "syncobj eventfd must be nonnegative",
        ));
    }
    Ok(drm_sys::drm_syncobj_eventfd {
        handle,
        flags: 0,
        point,
        fd: event_fd,
        pad: 0,
    })
}

struct DrmSyncobjTimelineInner {
    device: DrmSyncobjDevice,
    handle: u32,
    import_id: u64,
    import_fd: Option<OwnedFd>,
}

impl Drop for DrmSyncobjTimelineInner {
    fn drop(&mut self) {
        self.device.destroy_handle(self.handle);
    }
}

#[cfg(test)]
fn syncobj_device_candidates() -> Vec<String> {
    (128..144)
        .map(|index| format!("/dev/dri/renderD{index}"))
        .chain((0..16).map(|index| format!("/dev/dri/card{index}")))
        .collect()
}

fn device_supports_timeline_syncobj(file: &File) -> bool {
    let fd = file.as_fd();
    let syncobj = drm_ffi::get_capability(fd, u64::from(drm_sys::DRM_CAP_SYNCOBJ))
        .is_ok_and(|cap| cap.value != 0);
    let timeline = drm_ffi::get_capability(fd, u64::from(drm_sys::DRM_CAP_SYNCOBJ_TIMELINE))
        .is_ok_and(|cap| cap.value != 0);
    syncobj && timeline
}

fn device_supports_timeline_contract(device: &DrmSyncobjDevice) -> bool {
    if !device_supports_timeline_syncobj(device.as_file()) {
        return false;
    }
    let Ok(timeline) = device.create_timeline() else {
        return false;
    };
    let Ok(exported) = timeline.export_timeline_fd() else {
        return false;
    };
    device.import_timeline_fd(exported.into()).is_ok()
}

fn syncobj_wait_timed_out(error: &io::Error) -> bool {
    // Some drivers report EINVAL while a timeline point has no submitted
    // fence yet; for non-blocking compositor polling that means "not ready".
    matches!(
        error.raw_os_error(),
        Some(code)
            if code == libc::ETIME
                || code == libc::EBUSY
                || code == libc::EAGAIN
                || code == libc::EINVAL
    )
}

fn raw_drm_ioctl<T>(fd: libc::c_int, request: libc::c_ulong, data: &mut T) -> io::Result<()> {
    // SAFETY: The request code matches the concrete DRM UAPI struct type T,
    // and the pointer remains valid for the duration of the ioctl call.
    let result = unsafe { libc::ioctl(fd, request, data) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn drm_iowr<T>(nr: u8) -> libc::c_ulong {
    const IOC_NRBITS: libc::c_ulong = 8;
    const IOC_TYPEBITS: libc::c_ulong = 8;
    const IOC_SIZEBITS: libc::c_ulong = 14;
    const IOC_WRITE: libc::c_ulong = 1;
    const IOC_READ: libc::c_ulong = 2;
    const IOC_NRSHIFT: libc::c_ulong = 0;
    const IOC_TYPESHIFT: libc::c_ulong = IOC_NRSHIFT + IOC_NRBITS;
    const IOC_SIZESHIFT: libc::c_ulong = IOC_TYPESHIFT + IOC_TYPEBITS;
    const IOC_DIRSHIFT: libc::c_ulong = IOC_SIZESHIFT + IOC_SIZEBITS;

    ((IOC_READ | IOC_WRITE) << IOC_DIRSHIFT)
        | ((std::mem::size_of::<T>() as libc::c_ulong) << IOC_SIZESHIFT)
        | ((b'd' as libc::c_ulong) << IOC_TYPESHIFT)
        | ((nr as libc::c_ulong) << IOC_NRSHIFT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syncobj_eventfd_request_matches_kernel_layout() {
        assert_eq!(std::mem::size_of::<drm_sys::drm_syncobj_eventfd>(), 24);
        assert_eq!(std::mem::align_of::<drm_sys::drm_syncobj_eventfd>(), 8);
        assert_eq!(
            std::mem::offset_of!(drm_sys::drm_syncobj_eventfd, handle),
            0
        );
        assert_eq!(std::mem::offset_of!(drm_sys::drm_syncobj_eventfd, flags), 4);
        assert_eq!(std::mem::offset_of!(drm_sys::drm_syncobj_eventfd, point), 8);
        assert_eq!(std::mem::offset_of!(drm_sys::drm_syncobj_eventfd, fd), 16);
        assert_eq!(std::mem::offset_of!(drm_sys::drm_syncobj_eventfd, pad), 20);
    }

    #[test]
    fn syncobj_eventfd_request_waits_for_signal_and_preserves_fields() {
        let point = 0xfedc_ba98_7654_3210;
        let request = build_syncobj_eventfd_request(0x89ab_cdef, point, 17).unwrap();

        assert_eq!(request.handle, 0x89ab_cdef);
        assert_eq!(request.point, point);
        assert_eq!(request.fd, 17);
        assert_eq!(request.flags, 0);
        assert_ne!(
            request.flags,
            drm_sys::DRM_SYNCOBJ_WAIT_FLAGS_WAIT_AVAILABLE
        );
        assert_eq!(request.pad, 0);
    }

    #[test]
    fn syncobj_eventfd_request_rejects_negative_fd() {
        let error = build_syncobj_eventfd_request(1, 2, -1).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn syncobj_eventfd_unsupported_errno_classification_is_narrow() {
        for errno in [libc::ENOTTY, libc::EOPNOTSUPP, libc::ENOSYS] {
            assert_eq!(
                classify_syncobj_eventfd_errno(errno),
                SyncobjEventfdErrnoClass::Unsupported
            );
        }
        for errno in [libc::EINVAL, libc::EBADF, libc::EMFILE, libc::ENOMEM] {
            assert_eq!(
                classify_syncobj_eventfd_errno(errno),
                SyncobjEventfdErrnoClass::Failure(errno)
            );
        }
    }

    #[test]
    fn syncobj_eventfd_error_preserves_errno() {
        let error = io::Error::from_raw_os_error(libc::ENOMEM);
        let classified = classify_syncobj_eventfd_error(error);

        assert_eq!(classified.raw_os_error(), Some(libc::ENOMEM));
        assert_eq!(
            classified.class(),
            SyncobjEventfdErrnoClass::Failure(libc::ENOMEM)
        );
    }

    #[test]
    fn active_drm_file_duplicate_is_owned_and_close_on_exec() {
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        assert!(fd >= 0);
        let source = unsafe { File::from_raw_fd(fd) };

        let duplicate = duplicate_file_cloexec(source.as_fd()).unwrap();
        drop(source);

        let flags = unsafe { libc::fcntl(duplicate.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0);
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
    }

    #[test]
    fn duplicate_export_fd_shares_import_identity() {
        let Some(device) = DrmSyncobjDevice::open_available() else {
            assert!(std::env::var_os("TYPHON_REQUIRE_SYNCOBJ_RELEASE_TEST").is_none());
            return;
        };
        let original = device.create_timeline().unwrap();
        let fd = original.export_timeline_fd().unwrap();
        if !same_open_file(fd.as_fd(), fd.as_fd()).is_ok_and(|same| same) {
            assert!(std::env::var_os("TYPHON_REQUIRE_SYNCOBJ_RELEASE_TEST").is_none());
            return;
        }
        let first = device
            .import_timeline_fd(fd.try_clone().unwrap().into())
            .unwrap();
        let second = device
            .clone()
            .import_timeline_fd(fd.try_clone().unwrap().into())
            .unwrap();
        assert!(first.same_timeline(&second));
        assert_eq!(first.import_identity(), second.import_identity());
        assert_eq!(first.handle(), second.handle());
        let old_identity = first.import_identity();
        drop(first);
        drop(second);
        let reimport = device.import_timeline_fd(fd.into()).unwrap();
        assert_ne!(reimport.import_identity(), old_identity);
    }

    #[test]
    fn independent_external_imports_can_alias_one_kernel_timeline() {
        let Some(device) = DrmSyncobjDevice::open_available() else {
            assert!(std::env::var_os("TYPHON_REQUIRE_SYNCOBJ_RELEASE_TEST").is_none());
            return;
        };
        let original = device.create_timeline().unwrap();
        let first = device
            .import_timeline_fd(original.export_timeline_fd().unwrap().into())
            .unwrap();
        let second = device
            .import_timeline_fd(original.export_timeline_fd().unwrap().into())
            .unwrap();
        assert_ne!(first.import_identity(), second.import_identity());
        first.signal_point(9).unwrap();
        assert!(second.point_signaled(9).unwrap());
        assert!(original.point_signaled(9).unwrap());
    }

    #[test]
    fn equal_numeric_handles_from_distinct_imports_are_not_the_same_timeline() {
        let first = DrmSyncobjTimeline::invalid_for_tests(7);
        let second = DrmSyncobjTimeline::invalid_for_tests(7);

        assert!(!first.same_timeline(&second));
        assert!(first.same_timeline(&first.clone()));
    }

    #[test]
    fn syncobj_eventfd_notifies_a_signaled_timeline_point_when_supported() {
        let Some(device) = DrmSyncobjDevice::open_available() else {
            return;
        };
        let timeline = device.create_timeline_for_tests().unwrap();
        let event_fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        assert!(event_fd >= 0);
        let event_fd = unsafe { OwnedFd::from_raw_fd(event_fd) };
        if let Err(error) = timeline.register_eventfd(9, event_fd.as_fd()) {
            if error.class() == SyncobjEventfdErrnoClass::Unsupported {
                assert!(
                    std::env::var_os("TYPHON_REQUIRE_SYNCOBJ_EVENTFD_TEST").is_none(),
                    "syncobj eventfd support was required for this hardware smoke test"
                );
                return;
            }
            panic!("syncobj eventfd registration failed: {error}");
        }

        timeline.signal_point(9).unwrap();
        let mut counter = 0u64;
        let read = unsafe {
            libc::read(
                event_fd.as_raw_fd(),
                (&mut counter as *mut u64).cast(),
                std::mem::size_of::<u64>(),
            )
        };

        assert_eq!(read, std::mem::size_of::<u64>() as isize);
        assert_eq!(counter, 1);
    }

    #[test]
    fn release_fence_import_transfers_signaled_sync_file_and_preserves_fd() {
        let Some(device) = DrmSyncobjDevice::open_available() else {
            assert!(
                std::env::var_os("TYPHON_REQUIRE_SYNCOBJ_RELEASE_TEST").is_none(),
                "DRM timeline support required for release fence test"
            );
            return;
        };
        let source = device.create_timeline().unwrap();
        source.signal_point(1).unwrap();
        let binary = device.create_timeline().unwrap();
        drm_ffi::syncobj::transfer(
            device.as_file().as_fd(),
            source.handle(),
            binary.handle(),
            1,
            0,
        )
        .unwrap();
        let exported =
            drm_ffi::syncobj::handle_to_fd(device.as_file().as_fd(), binary.handle(), true)
                .unwrap();
        // SAFETY: successful handle_to_fd returns an owned sync-file FD.
        let fence = unsafe { OwnedFd::from_raw_fd(exported.fd) };
        let destination = device.create_timeline().unwrap();
        assert!(!destination.point_signaled(7).unwrap());
        destination.import_release_fence(7, fence.as_fd()).unwrap();
        assert!(destination.point_signaled(7).unwrap());
        assert!(!destination.point_signaled(8).unwrap());
        // The caller still owns the sync file and can attach it elsewhere.
        let another = device.create_timeline().unwrap();
        another.import_release_fence(3, fence.as_fd()).unwrap();
        assert!(another.point_signaled(3).unwrap());
    }

    #[test]
    fn acquire_fence_export_is_nonblocking_and_owns_exact_point() {
        let Some(device) = DrmSyncobjDevice::open_available() else {
            assert!(std::env::var_os("TYPHON_REQUIRE_SYNCOBJ_ACQUIRE_TEST").is_none(),
                "DRM timeline support required for acquire fence test");
            return;
        };
        let source = device.create_timeline().unwrap();
        assert!(source.export_acquire_fence(7).is_err());
        source.signal_point(7).unwrap();
        let fence = source.export_acquire_fence(7).unwrap();
        assert!(!source.point_signaled(8).unwrap());
        drop(source);
        let destination = device.create_timeline().unwrap();
        destination.import_release_fence(3, fence.as_fd()).unwrap();
        assert!(destination.point_signaled(3).unwrap());
        assert!(!destination.point_signaled(4).unwrap());
    }

    #[test]
    fn acquire_export_invalid_drm_device_fails_closed() {
        let source = DrmSyncobjTimeline::invalid_for_tests(7);
        assert!(source.export_acquire_fence(1).is_err());
    }

    #[test]
    fn release_fence_import_failure_does_not_signal_destination() {
        let Some(device) = DrmSyncobjDevice::open_available() else {
            assert!(
                std::env::var_os("TYPHON_REQUIRE_SYNCOBJ_RELEASE_TEST").is_none(),
                "DRM timeline support required for release fence test"
            );
            return;
        };
        let destination = device.create_timeline().unwrap();
        let invalid = File::open("/dev/null").unwrap();
        assert!(
            destination
                .import_release_fence(5, invalid.as_fd())
                .is_err()
        );
        assert!(!destination.point_signaled(5).unwrap());
        assert!(!destination.point_signaled(6).unwrap());
    }

    #[test]
    fn syncobj_device_opens_when_kernel_reports_timeline_support() {
        if let Some(device) = DrmSyncobjDevice::open_available() {
            let timeline = device.create_timeline_for_tests().unwrap();
            assert!(!timeline.point_signaled(1).unwrap());
            timeline.signal_point(1).unwrap();
            assert!(timeline.point_signaled(1).unwrap());
        }
    }
}
