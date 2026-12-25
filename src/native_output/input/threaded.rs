//! Thread-owned libinput acquisition. Semantic input remains reactor-owned.
//! libseat requests are brokered by the reactor without transferring seat ownership.
use super::motion_batch::MotionHold;
use super::seat_broker::{BrokeredSeatInterface, SeatDeviceBroker};
use super::*;
use oblivion_one::compositor::KeyboardLeds;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};

const CHUNK_CAPACITY: usize = 4;

fn motion_burst_recent(last_ns: Option<u64>, now_ns: u64, refresh_ns: u64) -> bool {
    let horizon = refresh_ns.saturating_mul(3).clamp(8_000_000, 50_000_000);
    last_ns
        .and_then(|last| now_ns.checked_sub(last))
        .is_some_and(|age| age <= horizon)
}

type InputBuffers = (Vec<NativeHardwareInputEvent>, Vec<NativeHardwareInputEvent>);

fn input_buffers() -> InputBuffers {
    (
        Vec::with_capacity(NATIVE_INPUT_DRAIN_BUDGET),
        Vec::with_capacity(NATIVE_INPUT_DRAIN_BUDGET),
    )
}

struct InputChunk {
    events: Vec<NativeHardwareInputEvent>,
    coalesced: Vec<NativeHardwareInputEvent>,
    has_absolute: bool,
    more: bool,
    preview: Option<MotionPreview>,
}

impl InputChunk {
    fn prepare(
        events: Vec<NativeHardwareInputEvent>,
        mut coalesced: Vec<NativeHardwareInputEvent>,
        more: bool,
    ) -> Self {
        super::batch::coalesce_motion_chunk(events.iter().copied(), &mut coalesced);
        let has_absolute = events.iter().any(|event| {
            matches!(event,
            NativeHardwareInputEvent::PointerMotion(sample) if sample.absolute.is_some())
        });
        Self {
            events,
            coalesced,
            has_absolute,
            more,
            preview: None,
        }
    }
}

#[derive(Default)]
struct Queue {
    chunks: VecDeque<InputChunk>,
    spare: Vec<InputBuffers>,
    stopped: bool,
    preview_grant: Option<MotionPreviewGrant>,
    preview_publisher: Option<crate::native_output::kms_worker::CursorPreviewPublisher>,
    deferred_cursor: Option<Arc<crate::native_output::kms_worker::DeferredCursorAdmission>>,
    last_relative_motion_ns: Option<u64>,
}

struct Shared {
    queue: Mutex<Queue>,
    available: Condvar,
    data_fd: OwnedFd,
    control_fd: OwnedFd,
    preview_enabled: bool,
    /// How long bare motion may wait for more; zero delivers it at once.
    motion_hold_ns: AtomicU64,
    /// Lights the keyboards should show; the worker applies them on its next
    /// turn, so the reactor never waits for a device write.
    keyboard_leds: Mutex<KeyboardLeds>,
}

enum Command {
    Pointer(oblivion_one::pointer_control::PointerConfiguration),
    Suspend,
    Resume,
    Discard,
    Stop,
}

pub(crate) struct ThreadedDirectInput {
    shared: Arc<Shared>,
    commands: mpsc::Sender<(Command, mpsc::SyncSender<io::Result<()>>)>,
    join: Option<JoinHandle<()>>,
    broker: Option<SeatDeviceBroker>,
    width: u32,
    height: u32,
    suspended: bool,
    keyboard_leds: KeyboardLeds,
}

impl Shared {
    fn new() -> io::Result<Self> {
        Ok(Self {
            queue: Mutex::new(Queue {
                chunks: VecDeque::with_capacity(CHUNK_CAPACITY),
                spare: (0..CHUNK_CAPACITY).map(|_| input_buffers()).collect(),
                stopped: false,
                preview_grant: None,
                preview_publisher: None,
                deferred_cursor: None,
                last_relative_motion_ns: None,
            }),
            available: Condvar::new(),
            data_fd: eventfd()?,
            control_fd: eventfd()?,
            preview_enabled: std::env::var_os("TYPHON_SEMANTIC_MOTION_PREVIEW")
                .is_none_or(|value| value == "1"),
            motion_hold_ns: AtomicU64::new(0),
            keyboard_leds: Mutex::new(KeyboardLeds::default()),
        })
    }

    fn clear(&self) {
        let mut queue = self.queue.lock().unwrap();
        queue.preview_grant = None;
        queue.preview_publisher = None;
        queue.deferred_cursor = None;
        queue.last_relative_motion_ns = None;
        while let Some(mut chunk) = queue.chunks.pop_front() {
            chunk.events.clear();
            chunk.coalesced.clear();
            queue.spare.push((chunk.events, chunk.coalesced));
        }
        let _ = drain(&self.data_fd);
    }

    fn take_buffers(&self) -> InputBuffers {
        let spare = self.queue.lock().unwrap().spare.pop();
        spare.unwrap_or_else(input_buffers)
    }

    fn stop(&self) {
        let mut queue = self.queue.lock().unwrap();
        queue.stopped = true;
        queue.preview_grant = None;
        queue.preview_publisher = None;
        queue.deferred_cursor = None;
        queue.last_relative_motion_ns = None;
        let _ = signal(&self.data_fd);
        self.available.notify_all();
    }

    fn push(&self, mut chunk: InputChunk) -> io::Result<()> {
        let mut queue = self.queue.lock().unwrap();
        debug_assert!(queue.chunks.len() < CHUNK_CAPACITY);
        let was_empty = queue.chunks.is_empty();
        // Track active motion bursts only when the experimental path is enabled.
        // A non-motion barrier or continuation invalidates the burst history.
        let now = self
            .preview_enabled
            .then(crate::native_output::monotonic_now_ns)
            .and_then(Result::ok);
        if self.preview_enabled && !chunk.events.is_empty() {
            queue.last_relative_motion_ns = if !chunk.more
                && matches!(chunk.coalesced.as_slice(),
                [NativeHardwareInputEvent::PointerMotion(sample)] if sample.absolute.is_none() && sample.relative.is_some())
            {
                now
            } else {
                None
            };
        }
        // One grant covers exactly one queue admission. A non-motion batch
        // or continuation consumes it too, preventing reordering.
        let publisher = queue.preview_publisher.take();
        let deferred = queue.deferred_cursor.take();
        if let Some(grant) = queue.preview_grant.take() {
            if was_empty {
                chunk.preview = grant.preview(&chunk.events, &chunk.coalesced, chunk.more);
                if let (Some(preview), Some(publisher)) = (&mut chunk.preview, publisher) {
                    preview.published_to_kms = publisher.publish(preview.position);
                    if preview.published_to_kms
                        && let Some(ticket) = deferred
                    {
                        if let Some(now) = now {
                            ticket.enqueue_if_preview(now);
                        }
                    }
                }
            }
        }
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
        Self::open_inner(width, height, None, None, "seat0".into())
    }

    pub(crate) fn open_seat(
        width: u32,
        height: u32,
        session: NativeSeatSession,
    ) -> io::Result<Self> {
        let seat = session.seat_name().unwrap_or_else(|| "seat0".into());
        let (broker, interface) = SeatDeviceBroker::new(session)?;
        Self::open_inner(width, height, Some(broker), Some(interface), seat)
    }

    fn open_inner(
        width: u32,
        height: u32,
        mut broker: Option<SeatDeviceBroker>,
        interface: Option<BrokeredSeatInterface>,
        seat: String,
    ) -> io::Result<Self> {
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
                    let backend = match interface {
                        Some(interface) => {
                            LibinputInputBackend::open_with_interface(interface, &seat, 1, 1)
                        }
                        None => LibinputInputBackend::open_direct(&seat, 1, 1),
                    };
                    match backend.and_then(|backend| {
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
        let startup_result = if let Some(broker) = &broker {
            broker.wait(&startup)
        } else {
            startup
                .recv()
                .map_err(|_| io::Error::other("input worker startup failed"))
        };
        match startup_result {
            Ok(Ok(())) => Ok(Self {
                shared,
                commands,
                join: Some(join),
                broker,
                width: width.max(1),
                height: height.max(1),
                suspended: false,
                keyboard_leds: KeyboardLeds::default(),
            }),
            result => {
                // A failed startup must disconnect the command channel and
                // wake any worker that entered its poll loop.
                drop(commands);
                let _ = signal(&shared.control_fd);
                join_worker(join, &mut broker);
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
    pub(crate) fn broker_fd(&self) -> Option<RawFd> {
        self.broker.as_ref().map(SeatDeviceBroker::fd)
    }

    pub(crate) const fn uses_libseat(&self) -> bool {
        self.broker.is_some()
    }

    pub(crate) fn ready_nonblocking(&self) -> io::Result<bool> {
        if let Some(broker) = &self.broker {
            broker.service()?;
        }
        let queue = self.shared.queue.lock().unwrap();
        if queue.stopped {
            return Err(io::Error::other("input worker stopped"));
        }
        Ok(!self.suspended && !queue.chunks.is_empty())
    }
    /// Renew opportunistically during a motion burst. No periodic idle wake.
    pub(crate) fn can_renew_deferred_cursor(&self, now_ns: u64, refresh_ns: u64) -> bool {
        if self.suspended || !self.shared.preview_enabled {
            return false;
        }
        let Ok(queue) = self.shared.queue.try_lock() else {
            return false;
        };
        !queue.stopped
            && queue.chunks.is_empty()
            && motion_burst_recent(queue.last_relative_motion_ns, now_ns, refresh_ns)
    }

    pub(crate) fn motion_preview_enabled(&self) -> bool {
        self.shared.preview_enabled
    }

    pub(crate) fn set_motion_preview_grant(
        &self,
        grant: Option<MotionPreviewGrant>,
        publisher: Option<crate::native_output::kms_worker::CursorPreviewPublisher>,
    ) {
        self.set_motion_preview_grant_with_deferred(grant, publisher, None);
    }

    pub(crate) fn set_motion_preview_grant_with_deferred(
        &self,
        grant: Option<MotionPreviewGrant>,
        publisher: Option<crate::native_output::kms_worker::CursorPreviewPublisher>,
        deferred: Option<Arc<crate::native_output::kms_worker::DeferredCursorAdmission>>,
    ) {
        if !self.shared.preview_enabled {
            return;
        }
        let mut queue = self.shared.queue.lock().unwrap();
        queue.preview_grant =
            grant.filter(|_| !self.suspended && !queue.stopped && queue.chunks.is_empty());
        queue.preview_publisher = publisher.filter(|_| queue.preview_grant.is_some());
        queue.deferred_cursor = deferred.filter(|_| queue.preview_publisher.is_some());
    }

    /// Set by the reactor before it waits. Lifting the hold wakes the worker,
    /// so motion it already has does not wait out the old interval.
    pub(crate) fn set_motion_hold_ns(&self, hold_ns: u64) {
        let previous = self.shared.motion_hold_ns.load(Ordering::Relaxed);
        if previous == hold_ns {
            return;
        }
        self.shared.motion_hold_ns.store(hold_ns, Ordering::Relaxed);
        if hold_ns == 0
            && let Err(error) = signal(&self.shared.control_fd)
        {
            eprintln!("native input worker motion hold: {error}");
        }
    }

    pub(crate) fn reconfigure(&mut self, width: u32, height: u32) {
        self.set_motion_preview_grant(None, None);
        self.shared.queue.lock().unwrap().last_relative_motion_ns = None;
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
        batch.reset();
        let mut queue = self.shared.queue.lock().unwrap();
        // A continuation belongs to the same libinput dispatch. Do not let
        // Wayland constraint changes reinterpret it while the producer fills it.
        while queue.chunks.is_empty() && !queue.stopped && !self.suspended {
            if let Some(broker) = &self.broker {
                // A continuation can encounter hotplug callbacks. Do not
                // hold the queue mutex while servicing their device requests.
                drop(queue);
                if let Err(error) = broker.service() {
                    eprintln!("native input broker: {error}");
                    return;
                }
                queue = self.shared.queue.lock().unwrap();
                if queue.chunks.is_empty() && !queue.stopped {
                    drop(queue);
                    if let Err(error) = wait_for_input_or_broker(self.event_fd(), broker.fd()) {
                        eprintln!("native input broker wait: {error}");
                        return;
                    }
                    queue = self.shared.queue.lock().unwrap();
                }
            } else {
                queue = self.shared.available.wait(queue).unwrap();
            }
        }
        let was_full = queue.chunks.len() == CHUNK_CAPACITY;
        if let Some(mut chunk) = queue.chunks.pop_front() {
            // Exchange the preallocated buffers instead of copying every event.
            debug_assert!(batch.raw.is_empty());
            std::mem::swap(&mut batch.raw, &mut chunk.events);
            std::mem::swap(&mut batch.coalesced, &mut chunk.coalesced);
            batch.coalesced_prepared = true;
            batch.budget_exhausted = chunk.more;
            batch.motion_preview = chunk.preview;
            queue.spare.push((chunk.events, chunk.coalesced));
            if queue.chunks.is_empty() {
                let _ = drain(&self.shared.data_fd);
            }
            drop(queue);
            if was_full {
                // Only wake the producer if backpressure may have parked it.
                let _ = signal(&self.shared.control_fd);
            }
            // Relative-only batches require no second traversal on the reactor.
            if chunk.has_absolute {
                for event in batch.raw.iter_mut().chain(batch.coalesced.iter_mut()) {
                    if let NativeHardwareInputEvent::PointerMotion(sample) = event
                        && let Some((x, y)) = sample.absolute.as_mut()
                    {
                        *x *= f64::from(self.width);
                        *y *= f64::from(self.height);
                    }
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
        if let Some(broker) = &self.broker {
            broker.wait(&response)?
        } else {
            response
                .recv()
                .map_err(|_| io::Error::other("input worker exited"))?
        }
    }
    pub(crate) fn set_pointer_configuration(
        &self,
        configuration: oblivion_one::pointer_control::PointerConfiguration,
    ) -> io::Result<()> {
        self.request(Command::Pointer(configuration))
    }

    pub(crate) fn set_keyboard_leds(&mut self, leds: KeyboardLeds) {
        if self.keyboard_leds == leds {
            return;
        }
        self.keyboard_leds = leds;
        *self.shared.keyboard_leds.lock().unwrap() = leds;
        if let Err(error) = signal(&self.shared.control_fd) {
            eprintln!("native input worker keyboard lights: {error}");
        }
    }

    pub(crate) fn suspend(&mut self) {
        self.suspended = true;
        self.set_motion_preview_grant(None, None);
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
            join_worker(join, &mut self.broker);
        }
    }
}

fn wait_for_input_or_broker(input: RawFd, broker: RawFd) -> io::Result<()> {
    let mut fds = [
        libc::pollfd {
            fd: input,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: broker,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        // SAFETY: both descriptors remain owned for the duration of the call.
        let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if result >= 0 {
            if fds
                .iter()
                .any(|fd| fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0)
            {
                return Err(io::Error::other("input broker descriptor lost"));
            }
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn join_worker(join: JoinHandle<()>, broker: &mut Option<SeatDeviceBroker>) {
    // The final libinput_unref may close devices after the Stop reply.
    // Keep servicing callbacks until the owning thread has actually exited.
    while !join.is_finished() {
        let Some(active) = broker.as_ref() else {
            break;
        };
        if active.service().is_err() {
            // Disconnect the callback channel before joining on failure.
            broker.take();
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    let _ = join.join();
}

fn run(
    shared: &Shared,
    commands: &mpsc::Receiver<(Command, mpsc::SyncSender<io::Result<()>>)>,
    backend: &mut LibinputInputBackend,
) -> io::Result<()> {
    let mut more = false;
    let mut hold = MotionHold::new();
    loop {
        loop {
            let (command, reply) = match commands.try_recv() {
                Ok(command) => command,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
            };
            let result = match command {
                // Device configuration leaves queued input alone.
                Command::Pointer(configuration) => {
                    backend.set_pointer_configuration(configuration);
                    let _ = reply.send(Ok(()));
                    continue;
                }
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
            hold.clear();
            shared.clear();
            let _ = reply.send(result);
        }
        // After the commands: a pending light change is applied before polling.
        backend.set_keyboard_leds(*shared.keyboard_leds.lock().unwrap());
        let room = shared.queue.lock().unwrap().chunks.len() < CHUNK_CAPACITY;
        let hold_ns = shared.motion_hold_ns.load(Ordering::Relaxed);
        if !backend.suspended && room {
            if !hold.is_empty() {
                let now_ns = crate::native_output::monotonic_now_ns()?;
                if hold.due(hold_ns, now_ns) {
                    let (mut events, coalesced) = shared.take_buffers();
                    hold.release_due(&mut events, now_ns);
                    shared.push(InputChunk::prepare(events, coalesced, false))?;
                    continue;
                }
            }
            if more || backend.ready_nonblocking()? {
                if !more && !backend.begin_semantic_epoch() {
                    return Err(io::Error::other("libinput dispatch failed"));
                }
                let (mut events, coalesced) = shared.take_buffers();
                more = backend.drain_epoch_chunk_into(&mut events);
                if hold_ns != 0 || !hold.is_empty() {
                    let now_ns = crate::native_output::monotonic_now_ns()?;
                    if !hold.admit(&mut events, more, hold_ns, now_ns) {
                        shared.queue.lock().unwrap().spare.push((events, coalesced));
                        continue;
                    }
                }
                shared.push(InputChunk::prepare(events, coalesced, more))?;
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
        // With a full queue the reactor's wake is what makes room, so only a
        // deliverable hold bounds the wait.
        let timeout = if room && !backend.suspended && !hold.is_empty() {
            hold.remaining_ns(hold_ns, crate::native_output::monotonic_now_ns()?)
                .map(|remaining| libc::timespec {
                    tv_sec: (remaining / 1_000_000_000) as libc::time_t,
                    tv_nsec: (remaining % 1_000_000_000) as libc::c_long,
                })
        } else {
            None
        };
        // SAFETY: both descriptors are owned by this worker/shared state, and
        // the timeout outlives the call.
        let status = unsafe {
            libc::ppoll(
                fds.as_mut_ptr(),
                fds.len() as libc::nfds_t,
                timeout.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
                std::ptr::null(),
            )
        };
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

pub(super) fn eventfd() -> io::Result<OwnedFd> {
    // SAFETY: eventfd returns a fresh owned descriptor on success.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

pub(super) fn signal(fd: &OwnedFd) -> io::Result<()> {
    eventfd_io(fd, true)
}
pub(super) fn drain(fd: &OwnedFd) -> io::Result<()> {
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
            broker: None,
            width: 1920,
            height: 1080,
            suspended: false,
            keyboard_leds: KeyboardLeds::default(),
        };
        let (mut events, coalesced) = shared.queue.lock().unwrap().spare.pop().unwrap();
        events.push(NativeHardwareInputEvent::PointerMotion(
            PointerMotionSample::absolute(9, 0.5, 0.25),
        ));
        let allocation = events.as_ptr();
        shared
            .push(InputChunk::prepare(events, coalesced, true))
            .unwrap();
        let (mut events, coalesced) = shared.queue.lock().unwrap().spare.pop().unwrap();
        events.push(NativeHardwareInputEvent::PointerButton {
            button: 272,
            pressed: true,
        });
        shared
            .push(InputChunk::prepare(events, coalesced, false))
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
    fn deferred_motion_burst_renewal_is_bounded_and_never_uses_future_samples() {
        assert!(!motion_burst_recent(None, 100_000_000, 6_000_000));
        assert!(motion_burst_recent(
            Some(100_000_000),
            118_000_000,
            6_000_000
        ));
        assert!(!motion_burst_recent(
            Some(100_000_000),
            118_000_001,
            6_000_000
        ));
        assert!(!motion_burst_recent(Some(101), 100, 6_000_000));
        assert!(motion_burst_recent(Some(0), 8_000_000, 1));
        assert!(!motion_burst_recent(Some(0), 50_000_001, u64::MAX));
    }

    #[test]
    fn prepared_chunk_matches_reactor_coalescing_and_keeps_raw_events() {
        let motion = |t, dx| {
            NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
                t,
                RelativeMotion::accelerated_only(dx, 0.0),
            ))
        };
        let absolute = |t, x| {
            NativeHardwareInputEvent::PointerMotion(PointerMotionSample::absolute(t, x, 0.25))
        };
        let button = NativeHardwareInputEvent::PointerButton {
            button: 272,
            pressed: true,
        };
        let events = vec![
            motion(1, 1.0),
            motion(2, 2.0),
            button,
            motion(3, 3.0),
            absolute(4, 0.25),
            absolute(5, 0.5),
            motion(6, 1.0),
        ];
        let chunk = InputChunk::prepare(events.clone(), input_buffers().1, false);
        assert!(chunk.has_absolute);
        assert_eq!(chunk.events, events);
        let mut reactor = NativeInputBatch::default();
        reactor.raw.extend(events);
        reactor.coalesce_pointer_motion_events();
        assert_eq!(chunk.coalesced, reactor.coalesced);
        assert_eq!(
            chunk.coalesced,
            vec![
                motion(2, 3.0),
                button,
                motion(3, 3.0),
                absolute(5, 0.5),
                motion(6, 1.0)
            ]
        );
        let mut batch = NativeInputBatch::default();
        batch.raw = chunk.events;
        batch.coalesced = chunk.coalesced;
        batch.coalesced_prepared = true;
        let allocation = batch.coalesced.as_ptr();
        batch.coalesce_pointer_motion_events();
        assert!(batch.raw.is_empty());
        assert_eq!(batch.coalesced.as_ptr(), allocation);
        assert_eq!(batch.coalesced, reactor.coalesced);
        assert!(!batch.coalesced_prepared);
        batch.raw.push(motion(7, 4.0));
        batch.coalesce_pointer_motion_events();
        assert_eq!(batch.coalesced, vec![motion(7, 4.0)]);
    }

    #[test]
    fn threaded_queue_preserves_order_and_clears_notification() {
        let shared = Shared::new().unwrap();
        for i in 0..CHUNK_CAPACITY {
            shared
                .push(InputChunk::prepare(
                    vec![NativeHardwareInputEvent::PointerButton {
                        button: i as u32,
                        pressed: true,
                    }],
                    Vec::new(),
                    i + 1 < CHUNK_CAPACITY,
                ))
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
