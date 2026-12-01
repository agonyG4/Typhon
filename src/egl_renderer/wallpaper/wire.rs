//! Wallframe v9 stream framing. Deliberately independent of EGL and the
//! wallpaper provider's C ABI. All received descriptors are owned immediately.
use smallvec::SmallVec;
use std::{
    collections::VecDeque,
    io, mem,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::net::UnixStream,
};

const HEADER: usize = 4;
const MAX_FDS: usize = 64;
const MAX_QUEUE_BYTES: usize = 256 * 1024;
const MAX_QUEUE_MESSAGES: usize = 256;

/// AF_UNIX connect must not block the compositor when the daemon's listen
/// backlog is full. Such failures are retried by the existing discovery gate.
pub(super) fn connect(path: &std::path::Path) -> io::Result<UnixStream> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    let mut address: libc::sockaddr_un = unsafe { mem::zeroed() };
    if bytes.is_empty() || bytes.contains(&0) || bytes.len() >= address.sun_path.len() {
        return Err(invalid("invalid Wallframe socket path"));
    }
    address.sun_family = libc::AF_UNIX as _;
    for (dst, &src) in address.sun_path.iter_mut().zip(bytes) {
        *dst = src as _;
    }
    let raw = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let len = (mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    if unsafe { libc::connect(raw, (&address as *const libc::sockaddr_un).cast(), len) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut peer: libc::ucred = unsafe { mem::zeroed() };
    let mut len = mem::size_of::<libc::ucred>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            raw,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut peer as *mut libc::ucred).cast(),
            &mut len,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    if peer.uid != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Wallframe peer UID mismatch",
        ));
    }
    Ok(UnixStream::from(fd))
}

#[derive(Debug)]
pub(super) struct Message {
    pub(super) opcode: u16,
    pub(super) body: SmallVec<[u8; 32]>,
    pub(super) fds: SmallVec<[OwnedFd; 2]>,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Default)]
struct Receive {
    header: [u8; HEADER],
    filled: usize,
    body: SmallVec<[u8; 32]>,
    body_filled: usize,
    fds: SmallVec<[OwnedFd; 2]>,
}

struct Send {
    bytes: SmallVec<[u8; 32]>,
    offset: usize,
}

pub(super) struct Wire {
    socket: UnixStream,
    rx: Receive,
    tx: VecDeque<Send>,
    queued_bytes: usize,
}

impl Wire {
    /// The caller establishes the connection. This type never blocks on IO.
    pub(super) fn new(socket: UnixStream) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            rx: Receive::default(),
            tx: VecDeque::new(),
            queued_bytes: 0,
        })
    }
    pub(super) fn fd(&self) -> i32 {
        self.socket.as_raw_fd()
    }
    pub(super) fn wants_write(&self) -> bool {
        !self.tx.is_empty()
    }
    /// Consumer requests in v9 carry no file descriptors.
    pub(super) fn queue(&mut self, opcode: u16, body: &[u8]) -> io::Result<()> {
        let len = HEADER
            .checked_add(body.len())
            .and_then(|n| u16::try_from(n).ok())
            .ok_or_else(|| invalid("oversized Wallframe message"))?;
        if self.tx.len() >= MAX_QUEUE_MESSAGES
            || self.queued_bytes + usize::from(len) > MAX_QUEUE_BYTES
        {
            return Err(io::Error::other("Wallframe outbox limit"));
        }
        let mut bytes = SmallVec::with_capacity(usize::from(len));
        bytes.extend_from_slice(&opcode.to_le_bytes());
        bytes.extend_from_slice(&len.to_le_bytes());
        bytes.extend_from_slice(body);
        self.queued_bytes += bytes.len();
        self.tx.push_back(Send { bytes, offset: 0 });
        Ok(())
    }
    /// Shared pre-encoded PCM. Patch the per-subscriber revision directly
    /// in the queued wire message; no sample decoding or serialization here.
    pub(super) fn queue_audio(
        &mut self,
        opcode: u16,
        body: &[u8],
        revision: u64,
    ) -> io::Result<()> {
        if body.len() < 8 {
            return Err(invalid("invalid audio body"));
        }
        self.queue(opcode, body)?;
        self.tx.back_mut().unwrap().bytes[HEADER..HEADER + 8]
            .copy_from_slice(&revision.to_le_bytes());
        Ok(())
    }
    /// Replace only a wholly unsent tail message; preserve framing and control order.
    pub(super) fn queue_latest(&mut self, opcode: u16, body: &[u8]) -> io::Result<()> {
        if let Some(last) = self.tx.back_mut()
            && last.offset == 0
            && last.bytes[..2] == opcode.to_le_bytes()
            && last.bytes.len() == HEADER + body.len()
        {
            last.bytes[HEADER..].copy_from_slice(body);
            return Ok(());
        }
        self.queue(opcode, body)
    }
    /// Bounded nonblocking write, preserving order and partial frames.
    pub(super) fn flush(&mut self) -> io::Result<()> {
        for _ in 0..16 {
            let Some(front) = self.tx.front_mut() else {
                break;
            };
            let bytes = &front.bytes[front.offset..];
            let n = unsafe {
                libc::send(
                    self.socket.as_raw_fd(),
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                )
            };
            if n < 0 {
                let error = io::Error::last_os_error();
                match error.kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => break,
                    _ => return Err(error),
                }
            }
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "Wallframe socket"));
            }
            front.offset += n as usize;
            if front.offset == front.bytes.len() {
                self.queued_bytes -= front.bytes.len();
                self.tx.pop_front();
            }
        }
        Ok(())
    }
    /// Never read across message boundaries: SCM_RIGHTS belongs to the
    /// message whose bytes were read. Partial headers/bodies survive EAGAIN.
    pub(super) fn receive(&mut self) -> io::Result<Option<Message>> {
        let result = self.receive_inner();
        if result.is_err() {
            self.rx = Receive::default();
        }
        result
    }
    fn receive_inner(&mut self) -> io::Result<Option<Message>> {
        for _ in 0..16 {
            let rx = &mut self.rx;
            if rx.filled < HEADER {
                let Some(n) = recv_part(
                    self.socket.as_raw_fd(),
                    &mut rx.header[rx.filled..],
                    &mut rx.fds,
                )?
                else {
                    return Ok(None);
                };
                rx.filled += n;
                if rx.filled < HEADER {
                    continue;
                }
                let len = usize::from(u16::from_le_bytes([rx.header[2], rx.header[3]]));
                if len < HEADER {
                    return Err(invalid("invalid Wallframe length"));
                }
                rx.body.resize(len - HEADER, 0);
            }
            if rx.body_filled < rx.body.len() {
                let Some(n) = recv_part(
                    self.socket.as_raw_fd(),
                    &mut rx.body[rx.body_filled..],
                    &mut rx.fds,
                )?
                else {
                    return Ok(None);
                };
                rx.body_filled += n;
                if rx.body_filled < rx.body.len() {
                    continue;
                }
            }
            let message = Message {
                opcode: u16::from_le_bytes([rx.header[0], rx.header[1]]),
                body: mem::take(&mut rx.body),
                fds: mem::take(&mut rx.fds),
            };
            rx.filled = 0;
            rx.body_filled = 0;
            return Ok(Some(message));
        }
        Ok(None)
    }
}

fn recv_part(
    fd: i32,
    target: &mut [u8],
    descriptors: &mut SmallVec<[OwnedFd; 2]>,
) -> io::Result<Option<usize>> {
    // usize alignment is sufficient for cmsghdr on Linux. Allocate the
    // actual CMSG_SPACE rounded to words rather than guessing its layout.
    const CONTROL_BYTES: usize =
        unsafe { libc::CMSG_SPACE((MAX_FDS * mem::size_of::<i32>()) as u32) as usize };
    let mut control = [0usize; CONTROL_BYTES.div_ceil(mem::size_of::<usize>())];
    let mut iov = libc::iovec {
        iov_base: target.as_mut_ptr().cast(),
        iov_len: target.len(),
    };
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = CONTROL_BYTES;
    let n = unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        let error = io::Error::last_os_error();
        return match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(None),
            _ => Err(error),
        };
    }
    // Adopt even the descriptors that fit in a truncated control message;
    // receive() drops them on failure. Linux closes any excess descriptors.
    let mut unknown = false;
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            let header = &*cmsg;
            if header.cmsg_level == libc::SOL_SOCKET && header.cmsg_type == libc::SCM_RIGHTS {
                let base = libc::CMSG_LEN(0) as usize;
                let payload = header
                    .cmsg_len
                    .checked_sub(base)
                    .ok_or_else(|| invalid("short ancillary header"))?;
                if payload % mem::size_of::<i32>() != 0 {
                    return Err(invalid("invalid SCM_RIGHTS length"));
                }
                let raw = libc::CMSG_DATA(cmsg).cast::<i32>();
                for index in 0..payload / mem::size_of::<i32>() {
                    descriptors.push(OwnedFd::from_raw_fd(raw.add(index).read_unaligned()));
                }
            } else {
                unknown = true;
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    if unknown
        || msg.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) != 0
        || descriptors.len() > MAX_FDS
    {
        return Err(invalid("invalid or excessive Wallframe ancillary data"));
    }
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Wallframe peer closed",
        ));
    }
    Ok(Some(n as usize))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    #[test]
    fn fragmented_messages_and_back_to_back_frames() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut wire = Wire::new(a).unwrap();
        b.write_all(&[5, 0]).unwrap();
        assert!(wire.receive().unwrap().is_none());
        b.write_all(&[7, 0, 42]).unwrap();
        assert!(wire.receive().unwrap().is_none());
        b.write_all(&[43, 44, 6, 0, 4, 0]).unwrap();
        let m = wire.receive().unwrap().unwrap();
        assert_eq!((m.opcode, m.body.as_slice()), (5, &[42, 43, 44][..]));
        let m = wire.receive().unwrap().unwrap();
        assert_eq!((m.opcode, m.body.as_slice()), (6, &[][..]));
    }
    #[test]
    fn steady_state_frame_and_release_storage_is_inline() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut wire = Wire::new(a).unwrap();
        wire.queue(13, &[0; 16]).unwrap();
        assert!(!wire.tx.front().unwrap().bytes.spilled());
        wire.flush().unwrap();
        let mut release = [0; 20];
        b.read_exact(&mut release).unwrap();
        b.write_all(&[5, 0, 24, 0]).unwrap();
        b.write_all(&[0; 20]).unwrap();
        let frame = wire.receive().unwrap().unwrap();
        assert!(!frame.body.spilled());
        assert!(!frame.fds.spilled());
        // Large control messages retain the normal bounded heap fallback.
        wire.queue(2, &[0; 128]).unwrap();
        assert!(wire.tx.front().unwrap().bytes.spilled());
    }

    #[test]
    fn motion_coalescing_preserves_partial_and_control_messages() {
        let (a, _b) = UnixStream::pair().unwrap();
        let mut wire = Wire::new(a).unwrap();
        wire.queue_latest(8, &[1; 20]).unwrap();
        wire.queue_latest(8, &[2; 20]).unwrap();
        assert_eq!(wire.tx.len(), 1);
        assert_eq!(wire.queued_bytes, 24);
        assert_eq!(&wire.tx[0].bytes[4..], &[2; 20]);
        assert!(!wire.tx[0].bytes.spilled());
        wire.tx[0].offset = 1;
        wire.queue_latest(8, &[3; 20]).unwrap();
        wire.queue(13, &[0; 16]).unwrap();
        wire.queue_latest(8, &[4; 20]).unwrap();
        wire.queue_latest(8, &[5; 20]).unwrap();
        assert_eq!(wire.tx.len(), 4);
        assert_eq!(&wire.tx[0].bytes[4..], &[2; 20]);
        assert_eq!(&wire.tx[1].bytes[4..], &[3; 20]);
        assert_eq!(&wire.tx[2].bytes[..2], &13u16.to_le_bytes());
        assert_eq!(&wire.tx[3].bytes[4..], &[5; 20]);
    }
    #[test]
    fn bounded_outbox_preserves_order() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut wire = Wire::new(a).unwrap();
        for i in 0..256 {
            wire.queue(i, &[1, 2]).unwrap();
        }
        assert!(wire.queue(0, &[]).is_err());
        let mut data = [0; 6];
        for i in 0u16..256 {
            if i % 16 == 0 {
                wire.flush().unwrap();
            }
            b.read_exact(&mut data).unwrap();
            assert_eq!(&data[..2], &i.to_le_bytes());
            assert_eq!(&data[2..], &[6, 0, 1, 2]);
        }
        assert!(wire.queue(1, &vec![0; 65532]).is_err());
    }
    #[test]
    fn invalid_frame_and_eof_are_errors() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut wire = Wire::new(a).unwrap();
        b.write_all(&[1, 0, 3, 0]).unwrap();
        assert_eq!(
            wire.receive().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        drop(b);
        assert_eq!(
            wire.receive().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
    #[test]
    fn descriptor_ownership_and_cloexec() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut wire = Wire::new(a).unwrap();
        let file = std::fs::File::open("/dev/null").unwrap();
        let mut bytes = [5u8, 0, 5, 0, 17];
        let mut iov = libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: bytes.len(),
        };
        const SPACE: usize = unsafe { libc::CMSG_SPACE(4) as usize };
        let mut control = [0usize; SPACE.div_ceil(mem::size_of::<usize>())];
        let mut msg: libc::msghdr = unsafe { mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = SPACE;
        unsafe {
            let h = libc::CMSG_FIRSTHDR(&msg);
            (*h).cmsg_level = libc::SOL_SOCKET;
            (*h).cmsg_type = libc::SCM_RIGHTS;
            (*h).cmsg_len = libc::CMSG_LEN(4) as usize;
            libc::CMSG_DATA(h)
                .cast::<i32>()
                .write_unaligned(file.as_raw_fd());
            assert_eq!(libc::sendmsg(b.as_raw_fd(), &msg, libc::MSG_NOSIGNAL), 5);
        }
        let m = wire.receive().unwrap().unwrap();
        assert_eq!(m.body.as_slice(), [17]);
        assert_eq!(m.fds.len(), 1);
        assert_ne!(
            unsafe { libc::fcntl(m.fds[0].as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
    }
}
