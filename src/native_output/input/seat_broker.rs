//! A reactor-owned libseat authority and a thread-owned libinput interface.
//! Only paths and owned descriptors cross the thread boundary.
use super::*;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, mpsc};

// The common motion path only loads an atomic. Device lifecycle callbacks
// are rare, so serialize notification/acknowledgement on the slow path.
struct BrokerWake {
    fd: OwnedFd,
    pending: AtomicBool,
    gate: Mutex<()>,
}

impl BrokerWake {
    fn new() -> io::Result<Self> {
        Ok(Self {
            fd: super::threaded::eventfd()?,
            pending: AtomicBool::new(false),
            gate: Mutex::new(()),
        })
    }

    fn notify(&self) -> io::Result<()> {
        let _gate = self.gate.lock().unwrap();
        if !self.pending.load(Ordering::Relaxed) {
            super::threaded::signal(&self.fd)?;
            self.pending.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn acknowledge(&self) -> io::Result<bool> {
        if !self.pending.load(Ordering::Acquire) {
            return Ok(false);
        }
        let _gate = self.gate.lock().unwrap();
        super::threaded::drain(&self.fd)?;
        self.pending.store(false, Ordering::Release);
        Ok(true)
    }
}

enum Request {
    Open(PathBuf, mpsc::SyncSender<Result<OwnedFd, i32>>),
    Close(OwnedFd, mpsc::SyncSender<()>),
}

trait DeviceAuthority {
    fn open(&self, path: &Path) -> Result<OwnedFd, i32>;
    fn close(&self, key: RawFd);
}

impl DeviceAuthority for NativeSeatSession {
    fn open(&self, path: &Path) -> Result<OwnedFd, i32> {
        self.open_device_fd(path)
    }
    fn close(&self, key: RawFd) {
        self.close_device_key(key);
    }
}

pub(super) struct SeatDeviceBroker {
    authority: Box<dyn DeviceAuthority>,
    requests: mpsc::Receiver<Request>,
    wake: Arc<BrokerWake>,
    leases: RefCell<HashSet<RawFd>>,
}

pub(super) struct BrokeredSeatInterface {
    requests: mpsc::Sender<Request>,
    wake: Arc<BrokerWake>,
}

impl SeatDeviceBroker {
    pub(super) fn new(session: NativeSeatSession) -> io::Result<(Self, BrokeredSeatInterface)> {
        Self::with_authority(Box::new(session))
    }

    fn with_authority(
        authority: Box<dyn DeviceAuthority>,
    ) -> io::Result<(Self, BrokeredSeatInterface)> {
        let wake = Arc::new(BrokerWake::new()?);
        let (tx, rx) = mpsc::channel();
        Ok((
            Self {
                authority,
                requests: rx,
                wake: wake.clone(),
                leases: RefCell::new(HashSet::new()),
            },
            BrokeredSeatInterface { requests: tx, wake },
        ))
    }

    pub(super) fn fd(&self) -> RawFd {
        self.wake.fd.as_raw_fd()
    }

    pub(super) fn service(&self) -> io::Result<()> {
        // Clear before draining so a concurrent new request cannot lose its wake.
        if !self.wake.acknowledge()? {
            return Ok(());
        }
        while let Ok(request) = self.requests.try_recv() {
            match request {
                Request::Open(path, response) => {
                    let result = self.authority.open(&path);
                    if let Ok(fd) = &result {
                        self.leases.borrow_mut().insert(fd.as_raw_fd());
                    }
                    if let Err(mpsc::SendError(Ok(fd))) = response.send(result) {
                        self.close(fd);
                    }
                }
                Request::Close(fd, response) => {
                    self.close(fd);
                    let _ = response.send(());
                }
            }
        }
        Ok(())
    }

    fn close(&self, fd: OwnedFd) {
        let key = fd.as_raw_fd();
        // Retain the descriptor until the lease has been removed. Its number
        // cannot be recycled for a different open while we release this lease.
        if self.leases.borrow_mut().remove(&key) {
            self.authority.close(key);
        }
        drop(fd);
    }

    pub(super) fn wait<T>(&self, response: &mpsc::Receiver<T>) -> io::Result<T> {
        loop {
            self.service()?;
            match response.recv_timeout(Duration::from_millis(2)) {
                Ok(result) => return Ok(result),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("input worker exited"));
                }
            }
        }
    }
}

impl Drop for SeatDeviceBroker {
    fn drop(&mut self) {
        // The input worker is joined before the broker is destroyed.
        for key in self.leases.get_mut().drain() {
            self.authority.close(key);
        }
    }
}

impl ::input::LibinputInterface for BrokeredSeatInterface {
    fn open_restricted(&mut self, path: &Path, _flags: i32) -> Result<OwnedFd, i32> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.requests
            .send(Request::Open(path.to_owned(), tx))
            .map_err(|_| libc::EIO)?;
        self.wake.notify().map_err(|_| libc::EIO)?;
        rx.recv().map_err(|_| libc::EIO)?
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        let (tx, rx) = mpsc::sync_channel(1);
        if self.requests.send(Request::Close(fd, tx)).is_ok() && self.wake.notify().is_ok() {
            let _ = rx.recv();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct FakeAuthority {
        active: Rc<Cell<bool>>,
        live: Rc<RefCell<HashSet<RawFd>>>,
    }

    impl DeviceAuthority for FakeAuthority {
        fn open(&self, path: &Path) -> Result<OwnedFd, i32> {
            if !self.active.get() {
                return Err(libc::EACCES);
            }
            let fd: OwnedFd = fs::File::open(path).map_err(|_| libc::EIO)?.into();
            assert!(self.live.borrow_mut().insert(fd.as_raw_fd()));
            Ok(fd)
        }

        fn close(&self, key: RawFd) {
            assert!(self.live.borrow_mut().remove(&key));
            // The close request still owns the FD at this point.
            assert!(unsafe { libc::fcntl(key, libc::F_GETFD) } >= 0);
        }
    }

    #[test]
    fn broker_services_suspend_resume_and_final_close() {
        use ::input::LibinputInterface;
        let active = Rc::new(Cell::new(true));
        let live = Rc::new(RefCell::new(HashSet::new()));
        let (broker, mut interface) = SeatDeviceBroker::with_authority(Box::new(FakeAuthority {
            active: active.clone(),
            live: live.clone(),
        }))
        .unwrap();
        let (commands, command_rx) = mpsc::channel();
        let (reply, replies) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let mut fd = None;
            while let Ok(command) = command_rx.recv() {
                match command {
                    0 => {
                        fd = Some(
                            interface
                                .open_restricted(Path::new("/dev/null"), 0)
                                .unwrap(),
                        );
                    }
                    1 => {
                        interface.close_restricted(fd.take().unwrap());
                    }
                    2 => {
                        assert_eq!(
                            interface
                                .open_restricted(Path::new("/dev/null"), 0)
                                .unwrap_err(),
                            libc::EACCES
                        );
                    }
                    _ => break,
                }
                reply.send(()).unwrap();
            }
        });
        commands.send(0).unwrap();
        broker.wait(&replies).unwrap();
        assert_eq!(live.borrow().len(), 1);
        active.set(false);
        commands.send(1).unwrap();
        broker.wait(&replies).unwrap();
        assert!(live.borrow().is_empty());
        commands.send(2).unwrap();
        broker.wait(&replies).unwrap();
        active.set(true);
        commands.send(0).unwrap();
        broker.wait(&replies).unwrap();
        commands.send(1).unwrap();
        broker.wait(&replies).unwrap();
        commands.send(3).unwrap();
        worker.join().unwrap();
        assert!(broker.leases.borrow().is_empty());
        assert!(live.borrow().is_empty());
    }

    #[test]
    fn broker_interface_transfers_owned_descriptors_without_seat_context() {
        fn assert_send<T: Send>() {}
        assert_send::<BrokeredSeatInterface>();
        let wake = Arc::new(BrokerWake::new().unwrap());
        let (tx, rx) = mpsc::channel();
        let mut interface = BrokeredSeatInterface { requests: tx, wake };
        let worker = std::thread::spawn(move || {
            use ::input::LibinputInterface;
            let fd = interface
                .open_restricted(Path::new("/dev/null"), 0)
                .unwrap();
            interface.close_restricted(fd);
        });
        let opened = match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            Request::Open(path, reply) => {
                assert_eq!(path, Path::new("/dev/null"));
                let fd: OwnedFd = fs::File::open(path).unwrap().into();
                let raw = fd.as_raw_fd();
                reply.send(Ok(fd)).unwrap();
                raw
            }
            _ => panic!("expected open"),
        };
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            Request::Close(fd, reply) => {
                assert_eq!(fd.as_raw_fd(), opened);
                drop(fd);
                reply.send(()).unwrap();
            }
            _ => panic!("expected close"),
        }
        worker.join().unwrap();
    }
}
