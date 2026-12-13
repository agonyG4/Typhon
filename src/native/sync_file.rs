#![allow(dead_code)] // Production timing watches are integrated with the Atomic runtime in Task 12.

use std::{
    io, mem,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
};

#[repr(C)]
struct RawSyncMergeData {
    name: [u8; 32],
    fd2: i32,
    fence: i32,
    flags: u32,
    pad: u32,
}

/// Merge independent GPU completion dependencies. Inputs remain owned by
/// the caller, including on failure. No CPU wait is introduced.
pub fn merge_sync_files(first: BorrowedFd<'_>, second: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    let mut data = RawSyncMergeData {
        name: [0; 32],
        fd2: second.as_raw_fd(),
        fence: -1,
        flags: 0,
        pad: 0,
    };
    data.name[..14].copy_from_slice(b"typhon-release");
    // SAFETY: initialized Linux sync_merge_data and two borrowed live FDs.
    if unsafe {
        libc::ioctl(
            first.as_raw_fd(),
            sync_iowr::<RawSyncMergeData>(3),
            &mut data,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    if data.fence < 0 {
        return Err(io::Error::other("sync-file merge returned an invalid FD"));
    }
    // SAFETY: successful ioctl returns a new owned sync-file descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(data.fence) })
}

/// Non-consuming poll evidence. Readable is a scheduling hint, not a
/// successful sync-file status ioctl or proof of safe buffer retirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FenceReadiness {
    Pending,
    Readable,
    Failed,
    Hangup,
    Invalid,
}

impl FenceReadiness {
    pub const fn from_poll_events(events: i16) -> Self {
        if events & libc::POLLNVAL != 0 { Self::Invalid }
        else if events & libc::POLLERR != 0 { Self::Failed }
        else if events & libc::POLLHUP != 0 { Self::Hangup }
        else if events & libc::POLLIN != 0 { Self::Readable }
        else { Self::Pending }
    }
}

/// Zero-time observation. EINTR is not evidence of completion. Ownership
/// remains with the caller, and no read consumes readiness.
pub fn probe_fence_readiness(fd: BorrowedFd<'_>) -> io::Result<FenceReadiness> {
    let mut entry = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: the borrowed descriptor and one initialized pollfd are live.
    if unsafe { libc::poll(&mut entry, 1, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(FenceReadiness::from_poll_events(entry.revents))
}

#[cfg(test)]
#[test]
fn scheduling_readiness_never_confuses_error_or_hangup_with_readable() {
    use FenceReadiness::*;
    assert_eq!(FenceReadiness::from_poll_events(0), Pending);
    assert_eq!(FenceReadiness::from_poll_events(libc::POLLIN), Readable);
    assert_eq!(FenceReadiness::from_poll_events(libc::POLLIN | libc::POLLERR), Failed);
    assert_eq!(FenceReadiness::from_poll_events(libc::POLLIN | libc::POLLHUP), Hangup);
    assert_eq!(FenceReadiness::from_poll_events(libc::POLLIN | libc::POLLNVAL), Invalid);
}

const MAX_SYNC_FILE_FENCES: usize = 64;
const INLINE_SYNC_FILE_FENCES: usize = 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawSyncFenceInfo {
    obj_name: [libc::c_char; 32],
    driver_name: [libc::c_char; 32],
    status: i32,
    flags: u32,
    timestamp_ns: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawSyncFileInfo {
    name: [libc::c_char; 32],
    status: i32,
    flags: u32,
    num_fences: u32,
    pad: u32,
    sync_fence_info: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawSyncSetDeadline {
    deadline_ns: u64,
    pad: u64,
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncFileInfo {
    pub fence_count: u32,
    pub signal_timestamp_ns: u64,
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncFileDeadlineHint {
    Applied,
    Unsupported,
}

trait SyncFileIoctl {
    fn file_info(&self, fd: BorrowedFd<'_>, info: &mut RawSyncFileInfo) -> io::Result<()>;
    fn set_deadline(&self, fd: BorrowedFd<'_>, deadline: &RawSyncSetDeadline) -> io::Result<()>;
}

struct RealSyncFileIoctl;

impl SyncFileIoctl for RealSyncFileIoctl {
    fn file_info(&self, fd: BorrowedFd<'_>, info: &mut RawSyncFileInfo) -> io::Result<()> {
        let result = unsafe { libc::ioctl(fd.as_raw_fd(), sync_iowr::<RawSyncFileInfo>(4), info) };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn set_deadline(&self, fd: BorrowedFd<'_>, deadline: &RawSyncSetDeadline) -> io::Result<()> {
        let result =
            unsafe { libc::ioctl(fd.as_raw_fd(), sync_iow::<RawSyncSetDeadline>(5), deadline) };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[doc(hidden)]
pub fn query_sync_file_info(fd: BorrowedFd<'_>) -> io::Result<SyncFileInfo> {
    query_sync_file_info_with(&RealSyncFileIoctl, fd)
}

fn query_sync_file_info_with(
    ioctl: &impl SyncFileIoctl,
    fd: BorrowedFd<'_>,
) -> io::Result<SyncFileInfo> {
    // The Linux ABI accepts a capacity larger than the actual fence count.
    // Most render sync-files fit inline, so fetch the timestamps in one ioctl
    // without allocating. EINVAL can indicate an undersized capacity; retry
    // the original bounded two-step query in that case.
    let mut inline = [RawSyncFenceInfo::default(); INLINE_SYNC_FILE_FENCES];
    let mut header = RawSyncFileInfo {
        num_fences: INLINE_SYNC_FILE_FENCES as u32,
        sync_fence_info: inline.as_mut_ptr() as u64,
        ..Default::default()
    };
    match ioctl.file_info(fd, &mut header) {
        Ok(()) => return decode_sync_file_info(&header, &inline),
        Err(error) if error.raw_os_error() == Some(libc::EINVAL) => {}
        Err(error) => return Err(error),
    }

    let mut header = RawSyncFileInfo::default();
    ioctl.file_info(fd, &mut header)?;
    validate_sync_file_status(header.status)?;
    let fence_count = usize::try_from(header.num_fences)
        .map_err(|_| io::Error::other("sync-file fence count overflow"))?;
    if fence_count == 0 || fence_count > MAX_SYNC_FILE_FENCES {
        return Err(io::Error::other(format!(
            "sync-file fence count {} is outside 1..={MAX_SYNC_FILE_FENCES}",
            header.num_fences
        )));
    }

    let mut fences = vec![RawSyncFenceInfo::default(); fence_count];
    header.sync_fence_info = fences.as_mut_ptr() as u64;
    ioctl.file_info(fd, &mut header)?;
    decode_sync_file_info(&header, &fences)
}

fn decode_sync_file_info(
    header: &RawSyncFileInfo,
    fences: &[RawSyncFenceInfo],
) -> io::Result<SyncFileInfo> {
    validate_sync_file_status(header.status)?;
    let returned_count = usize::try_from(header.num_fences)
        .map_err(|_| io::Error::other("sync-file returned fence count overflow"))?;
    if returned_count == 0 || returned_count > fences.len() {
        return Err(io::Error::other(
            "sync-file returned an invalid constituent fence count",
        ));
    }
    let mut maximum_timestamp = 0u64;
    for fence in &fences[..returned_count] {
        validate_sync_file_status(fence.status)?;
        if fence.timestamp_ns == 0 {
            return Err(io::Error::other(
                "signaled sync-file constituent has zero timestamp",
            ));
        }
        maximum_timestamp = maximum_timestamp.max(fence.timestamp_ns);
    }
    Ok(SyncFileInfo {
        fence_count: header.num_fences,
        signal_timestamp_ns: maximum_timestamp,
    })
}

fn validate_sync_file_status(status: i32) -> io::Result<()> {
    match status {
        1 => Ok(()),
        0 => Err(io::Error::from(io::ErrorKind::WouldBlock)),
        status => Err(io::Error::other(format!(
            "sync-file reported fence failure status {status}"
        ))),
    }
}

#[doc(hidden)]
pub fn set_sync_file_deadline(
    fd: BorrowedFd<'_>,
    deadline_ns: u64,
) -> io::Result<SyncFileDeadlineHint> {
    set_sync_file_deadline_with(&RealSyncFileIoctl, fd, deadline_ns)
}

fn set_sync_file_deadline_with(
    ioctl: &impl SyncFileIoctl,
    fd: BorrowedFd<'_>,
    deadline_ns: u64,
) -> io::Result<SyncFileDeadlineHint> {
    if deadline_ns == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "sync-file deadline must be a nonzero CLOCK_MONOTONIC timestamp",
        ));
    }
    match ioctl.set_deadline(
        fd,
        &RawSyncSetDeadline {
            deadline_ns,
            pad: 0,
        },
    ) {
        Ok(()) => Ok(SyncFileDeadlineHint::Applied),
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::ENOTTY) | Some(libc::EOPNOTSUPP)
            ) =>
        {
            Ok(SyncFileDeadlineHint::Unsupported)
        }
        Err(error) => Err(error),
    }
}

const fn sync_iowr<T>(number: u8) -> libc::c_ulong {
    ioctl_number::<T>(number, 3)
}

const fn sync_iow<T>(number: u8) -> libc::c_ulong {
    ioctl_number::<T>(number, 1)
}

const fn ioctl_number<T>(number: u8, direction: u32) -> libc::c_ulong {
    const IOC_NRBITS: u32 = 8;
    const IOC_TYPEBITS: u32 = 8;
    const IOC_SIZEBITS: u32 = 14;
    const IOC_TYPESHIFT: u32 = IOC_NRBITS;
    const IOC_SIZESHIFT: u32 = IOC_TYPESHIFT + IOC_TYPEBITS;
    const IOC_DIRSHIFT: u32 = IOC_SIZESHIFT + IOC_SIZEBITS;
    ((direction << IOC_DIRSHIFT)
        | ((b'>' as u32) << IOC_TYPESHIFT)
        | (number as u32)
        | ((mem::size_of::<T>() as u32) << IOC_SIZESHIFT)) as libc::c_ulong
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[derive(Default)]
    struct FakeIoctl {
        timestamps: Vec<u64>,
        file_info_calls: Cell<usize>,
        status: i32,
        deadline_result: RefCell<Option<io::Result<()>>>,
        observed_deadline: RefCell<Option<u64>>,
    }

    impl SyncFileIoctl for FakeIoctl {
        fn file_info(&self, _fd: BorrowedFd<'_>, info: &mut RawSyncFileInfo) -> io::Result<()> {
            self.file_info_calls.set(self.file_info_calls.get() + 1);
            if info.num_fences != 0 && (info.num_fences as usize) < self.timestamps.len() {
                return Err(io::Error::from_raw_os_error(libc::EINVAL));
            }
            info.status = self.status;
            info.num_fences = self.timestamps.len() as u32;
            if info.sync_fence_info != 0 {
                let output = unsafe {
                    std::slice::from_raw_parts_mut(
                        info.sync_fence_info as *mut RawSyncFenceInfo,
                        self.timestamps.len(),
                    )
                };
                for (fence, timestamp) in output.iter_mut().zip(&self.timestamps) {
                    fence.status = self.status;
                    fence.timestamp_ns = *timestamp;
                }
            }
            Ok(())
        }

        fn set_deadline(
            &self,
            _fd: BorrowedFd<'_>,
            deadline: &RawSyncSetDeadline,
        ) -> io::Result<()> {
            self.observed_deadline.replace(Some(deadline.deadline_ns));
            self.deadline_result.borrow_mut().take().unwrap_or(Ok(()))
        }
    }

    fn borrowed_stdin() -> BorrowedFd<'static> {
        unsafe { BorrowedFd::borrow_raw(libc::STDIN_FILENO) }
    }

    #[test]
    fn exact_sync_file_timestamp_uses_maximum_constituent_timestamp() {
        let ioctl = FakeIoctl {
            timestamps: vec![11, 37, 23],
            status: 1,
            ..Default::default()
        };
        let info = query_sync_file_info_with(&ioctl, borrowed_stdin()).unwrap();
        assert_eq!(info.fence_count, 3);
        assert_eq!(info.signal_timestamp_ns, 37);
        assert_eq!(ioctl.file_info_calls.get(), 1);
    }

    #[test]
    fn larger_sync_file_retries_with_bounded_exact_capacity() {
        let ioctl = FakeIoctl {
            timestamps: (1..=MAX_SYNC_FILE_FENCES as u64).rev().collect(),
            status: 1,
            ..Default::default()
        };
        let info = query_sync_file_info_with(&ioctl, borrowed_stdin()).unwrap();
        assert_eq!(info.fence_count, MAX_SYNC_FILE_FENCES as u32);
        assert_eq!(info.signal_timestamp_ns, MAX_SYNC_FILE_FENCES as u64);
        assert_eq!(ioctl.file_info_calls.get(), 3);
    }

    #[test]
    fn unsignaled_inline_sync_file_remains_nonblocking() {
        let ioctl = FakeIoctl {
            timestamps: vec![0],
            status: 0,
            ..Default::default()
        };
        assert_eq!(
            query_sync_file_info_with(&ioctl, borrowed_stdin())
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock,
        );
        assert_eq!(ioctl.file_info_calls.get(), 1);
    }

    #[test]
    fn sync_file_info_rejects_unbounded_zero_timestamp_and_failed_fences() {
        for ioctl in [
            FakeIoctl {
                timestamps: vec![1; MAX_SYNC_FILE_FENCES + 1],
                status: 1,
                ..Default::default()
            },
            FakeIoctl {
                timestamps: vec![0],
                status: 1,
                ..Default::default()
            },
            FakeIoctl {
                timestamps: vec![1],
                status: -libc::EIO,
                ..Default::default()
            },
        ] {
            assert!(query_sync_file_info_with(&ioctl, borrowed_stdin()).is_err());
        }
    }

    #[test]
    fn deadline_hint_preserves_absolute_monotonic_timestamp_and_unsupported_result() {
        let applied = FakeIoctl::default();
        assert_eq!(
            set_sync_file_deadline_with(&applied, borrowed_stdin(), 123_456).unwrap(),
            SyncFileDeadlineHint::Applied
        );
        assert_eq!(*applied.observed_deadline.borrow(), Some(123_456));

        let unsupported = FakeIoctl {
            deadline_result: RefCell::new(Some(Err(io::Error::from_raw_os_error(libc::ENOTTY)))),
            ..Default::default()
        };
        assert_eq!(
            set_sync_file_deadline_with(&unsupported, borrowed_stdin(), 99).unwrap(),
            SyncFileDeadlineHint::Unsupported
        );
    }
}
