//! Thread-owned libinput acquisition. Semantic input remains reactor-owned.
//! Direct backend pilot: libseat needs its own ownership-safe device broker.
use super::*;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};

const CHUNK_CAPACITY: usize = 4;

struct InputChunk {
    events: Vec<NativeHardwareInputEvent>,
    more: bool,
}

#[derive(Default)]
struct Queue {
    chunks: VecDeque<InputChunk>,
    spare: Vec<Vec<NativeHardwareInputEvent>>,
    stopped: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    available: Condvar,
    data_fd: OwnedFd,
    control_fd: OwnedFd,
}

enum Command {
    Suspend,
    Resume,
    Discard,
    Stop,
}

pub(crate) struct ThreadedDirectInput {
    shared: Arc<Shared>,
    commands: mpsc::Sender<(Command, mpsc::SyncSender<io::Result<()>>)>,
    join: Option<JoinHandle<()>>,
    width: u32,
    height: u32,
    suspended: bool,
}

impl Shared {
    fn new() -> io::Result<Self> {
        Ok(Self {
            queue: Mutex::new(Queue {
                chunks: VecDeque::with_capacity(CHUNK_CAPACITY),
                spare: (0..CHUNK_CAPACITY)
                    .map(|_| Vec::with_capacity(NATIVE_INPUT_DRAIN_BUDGET))
                    .collect(),
                stopped: false,
            }),
            available: Condvar::new(),
            data_fd: eventfd()?,
            control_fd: eventfd()?,
        })
    }

    fn clear(&self) {
        let mut queue = self.queue.lock().unwrap();
        while let Some(mut chunk) = queue.chunks.pop_front() {
            chunk.events.clear();
            queue.spare.push(chunk.events);
        }
        let _ = drain(&self.data_fd);
    }

    fn stop(&self) {
        let mut queue = self.queue.lock().unwrap();
        queue.stopped = true;
        let _ = signal(&self.data_fd);
        self.available.notify_all();
    }

    fn push(&self, chunk: InputChunk) -> io::Result<()> {
        let mut queue = self.queue.lock().unwrap();
        debug_assert!(queue.chunks.len() < CHUNK_CAPACITY);
        let was_empty = queue.chunks.is_empty();
        queue.chunks.push_back(chunk);
        if was_empty {
            signal(&self.data_fd)?;
        }
        self.available.notify_one();
        Ok(())
    }
}

impl ThreadedDirectInput {
    pub(crate) fn open(width: u32, height: u32) -> io::Result<Self> {
        let shared = Arc::new(Shared::new()?);
        let (commands, rx) = mpsc::channel();
        let (started, startup) = mpsc::sync_channel(1);
        let worker = shared.clone();
        let join = thread::Builder::new()
            .name("typhon-input".into())
            .spawn(move || {
                // Never transfer libinput's !Send context or device objects.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    // Absolute coordinates are captured in normalized output space.
                    match LibinputInputBackend::open_direct("seat0", 1, 1).and_then(|backend| {
                        backend.ensure_initial_devices()?;
                        Ok(backend)
                    }) {
                        Ok(mut backend) => {
                            if started.send(Ok(())).is_ok() {
                                if let Err(error) = run(&worker, &rx, &mut backend) {
                                    eprintln!("native input worker: {error}");
                                }
                            }
                        }
                        Err(error) => {
                            let _ = started.send(Err(error));
                        }
                    }
                }));
                if result.is_err() {
                    eprintln!("native input worker panicked");
                }
                worker.stop();
            })?;
        match startup.recv() {
            Ok(Ok(())) => Ok(Self {
                shared,
                commands,
                join: Some(join),
                width: width.max(1),
                height: height.max(1),
                suspended: false,
            }),
            result => {
                let _ = join.join();
                Err(result
                    .ok()
                    .and_then(Result::err)
                    .unwrap_or_else(|| io::Error::other("input worker startup failed")))
            }
        }
    }

    pub(crate) fn event_fd(&self) -> RawFd {
        self.shared.data_fd.as_raw_fd()
    }
    pub(crate) fn ready_nonblocking(&self) -> io::Result<bool> {
        let queue = self.shared.queue.lock().unwrap();
        if queue.stopped {
            return Err(io::Error::other("input worker stopped"));
        }
        Ok(!self.suspended && !queue.chunks.is_empty())
    }
    pub(crate) fn reconfigure(&mut self, width: u32, height: u32) {
        self.width = width.max(1);
        self.height = height.max(1);
    }
    pub(crate) fn begin_epoch(&self) -> bool {
        match self.ready_nonblocking() {
            Ok(ready) => ready,
            Err(error) => {
                // A stopped worker must not leave the level-triggered reactor
                // spinning on a permanently readable failure notification.
                let _ = drain(&self.shared.data_fd);
                eprintln!("native input: {error}");
                false
            }
        }
    }
    pub(crate) fn drain_chunk(&self, batch: &mut NativeInputBatch) {
        let mut queue = self.shared.queue.lock().unwrap();
        // A continuation belongs to the same libinput dispatch. Do not let
        // Wayland constraint changes reinterpret it while the producer fills it.
        while queue.chunks.is_empty() && !queue.stopped && !self.suspended {
            queue = self.shared.available.wait(queue).unwrap();
        }
        let was_full = queue.chunks.len() == CHUNK_CAPACITY;
        if let Some(mut chunk) = queue.chunks.pop_front() {
            // Exchange the preallocated buffers instead of copying every event.
            debug_assert!(batch.raw.is_empty());
            std::mem::swap(&mut batch.raw, &mut chunk.events);
            batch.budget_exhausted = chunk.more;
            queue.spare.push(chunk.events);
            if queue.chunks.is_empty() {
                let _ = drain(&self.shared.data_fd);
            }
            drop(queue);
            if was_full {
                // Only wake the producer if backpressure may have parked it.
                let _ = signal(&self.shared.control_fd);
            }
            for event in &mut batch.raw {
                if let NativeHardwareInputEvent::PointerMotion(sample) = event
                    && let Some((x, y)) = sample.absolute.as_mut()
                {
                    *x *= f64::from(self.width);
                    *y *= f64::from(self.height);
                }
            }
        }
    }
    fn request(&self, command: Command) -> io::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send((command, reply))
            .map_err(|_| io::Error::other("input worker unavailable"))?;
        signal(&self.shared.control_fd)?;
        response
            .recv()
            .map_err(|_| io::Error::other("input worker exited"))?
    }
    pub(crate) fn suspend(&mut self) {
        self.suspended = true;
        if let Err(error) = self.request(Command::Suspend) {
            eprintln!("native input worker suspend: {error}");
        }
    }
    pub(crate) fn resume(&mut self) -> io::Result<()> {
        self.request(Command::Resume)?;
        self.suspended = false;
        Ok(())
    }
    pub(crate) fn discard(&mut self) {
        if let Err(error) = self.request(Command::Discard) {
            eprintln!("native input worker discard: {error}");
        }
    }
}

impl Drop for ThreadedDirectInput {
    fn drop(&mut self) {
        let _ = self.request(Command::Stop);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run(
    shared: &Shared,
    commands: &mpsc::Receiver<(Command, mpsc::SyncSender<io::Result<()>>)>,
    backend: &mut LibinputInputBackend,
) -> io::Result<()> {
    let mut more = false;
    loop {
        while let Ok((command, reply)) = commands.try_recv() {
            let result = match command {
                Command::Suspend => {
                    backend.suspend_for_session();
                    Ok(())
                }
                Command::Resume => backend.resume_after_session(),
                Command::Discard => {
                    backend.discard_events_unconditionally();
                    Ok(())
                }
                Command::Stop => {
                    let _ = reply.send(Ok(()));
                    return Ok(());
                }
            };
            more = false;
            shared.clear();
            let _ = reply.send(result);
        }
        let room = shared.queue.lock().unwrap().chunks.len() < CHUNK_CAPACITY;
        if !backend.suspended && room {
            if more || backend.ready_nonblocking()? {
                if !more && !backend.begin_semantic_epoch() {
                    return Err(io::Error::other("libinput dispatch failed"));
                }
                let mut events = shared
                    .queue
                    .lock()
                    .unwrap()
                    .spare
                    .pop()
                    .unwrap_or_else(|| Vec::with_capacity(NATIVE_INPUT_DRAIN_BUDGET));
                more = backend.drain_epoch_chunk_into(&mut events);
                shared.push(InputChunk { events, more })?;
                continue;
            }
        }
        let mut fds = [
            libc::pollfd {
                fd: shared.control_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: if room && !backend.suspended {
                    backend.input.as_fd().as_raw_fd()
                } else {
                    -1
                },
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: both descriptors are owned by this worker/shared state.
        let status = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if status < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if fds[0].revents != 0 {
            drain(&shared.control_fd)?;
        }
        if fds[1].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(io::Error::other("libinput worker descriptor lost"));
        }
    }
}

fn eventfd() -> io::Result<OwnedFd> {
    // SAFETY: eventfd returns a fresh owned descriptor on success.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn signal(fd: &OwnedFd) -> io::Result<()> {
    eventfd_io(fd, true)
}
fn drain(fd: &OwnedFd) -> io::Result<()> {
    eventfd_io(fd, false)
}
fn eventfd_io(fd: &OwnedFd, write: bool) -> io::Result<()> {
    let mut value = 1u64;
    loop {
        // SAFETY: eventfd transfers exactly one u64; fd stays owned.
        let result = unsafe {
            if write {
                libc::write(fd.as_raw_fd(), (&value as *const u64).cast(), 8)
            } else {
                libc::read(fd.as_raw_fd(), (&mut value as *mut u64).cast(), 8)
            }
        };
        if result == 8 {
            return Ok(());
        }
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if error.kind() == io::ErrorKind::WouldBlock {
                return Ok(());
            }
            return Err(error);
        }
        return Err(io::Error::other("short input eventfd operation"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn threaded_input_exchanges_buffers_preserves_epoch_and_scales_absolute_motion() {
        let shared = Arc::new(Shared::new().unwrap());
        let (commands, rx) = mpsc::channel();
        drop(rx);
        let mut input = ThreadedDirectInput {
            shared: Arc::clone(&shared),
            commands,
            join: None,
            width: 1920,
            height: 1080,
            suspended: false,
        };
        let mut events = shared.queue.lock().unwrap().spare.pop().unwrap();
        events.push(NativeHardwareInputEvent::PointerMotion(
            PointerMotionSample::absolute(9, 0.5, 0.25),
        ));
        let allocation = events.as_ptr();
        shared.push(InputChunk { events, more: true }).unwrap();
        let mut events = shared.queue.lock().unwrap().spare.pop().unwrap();
        events.push(NativeHardwareInputEvent::PointerButton {
            button: 272,
            pressed: true,
        });
        shared
            .push(InputChunk {
                events,
                more: false,
            })
            .unwrap();

        let mut batch = NativeInputBatch::default();
        assert!(input.begin_epoch());
        input.drain_chunk(&mut batch);
        assert_eq!(batch.raw.as_ptr(), allocation);
        assert_eq!(
            batch.raw,
            vec![NativeHardwareInputEvent::PointerMotion(
                PointerMotionSample::absolute(9, 960.0, 270.0),
            )]
        );
        assert!(batch.budget_exhausted);
        batch.raw.clear();
        input.reconfigure(2560, 1440);
        input.drain_chunk(&mut batch);
        assert_eq!(
            batch.raw,
            vec![NativeHardwareInputEvent::PointerButton {
                button: 272,
                pressed: true
            }]
        );
        assert!(!batch.budget_exhausted);
        assert!(!input.ready_nonblocking().unwrap());
        assert_eq!(shared.queue.lock().unwrap().spare.len(), CHUNK_CAPACITY);
    }

    #[test]
    fn threaded_queue_preserves_order_and_clears_notification() {
        let shared = Shared::new().unwrap();
        for i in 0..CHUNK_CAPACITY {
            shared
                .push(InputChunk {
                    events: vec![NativeHardwareInputEvent::PointerButton {
                        button: i as u32,
                        pressed: true,
                    }],
                    more: i + 1 < CHUNK_CAPACITY,
                })
                .unwrap();
        }
        {
            let queue = shared.queue.lock().unwrap();
            assert_eq!(queue.chunks.len(), CHUNK_CAPACITY);
            for (i, chunk) in queue.chunks.iter().enumerate() {
                assert_eq!(
                    chunk.events[0],
                    NativeHardwareInputEvent::PointerButton {
                        button: i as u32,
                        pressed: true
                    }
                );
                assert_eq!(chunk.more, i + 1 < CHUNK_CAPACITY);
            }
        }
        shared.clear();
        assert!(shared.queue.lock().unwrap().chunks.is_empty());
        let mut fd = libc::pollfd {
            fd: shared.data_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 0);
    }
}
