//! Same-device native-video and opt-in stateless Web producer sharing. EGL ownership remains
//! with each output. The broker owns only protocol state and DMA-BUF references.
//! No producer slot is released until every delivered lease has been retired.
use super::super::protocol::{DisplayMetrics, Event, Frame, Pool, Registration};
use super::{Direct, invalid, worker::Work};
use smallvec::SmallVec;
use std::{
    collections::{HashMap, VecDeque},
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    time::{Duration, Instant},
};

const MAX_OUTPUTS: usize = 8;
const MAX_LEASES: usize = 16;
const LEASE_TIMEOUT: Duration = Duration::from_secs(5);
type Fences = SmallVec<[OwnedFd; 4]>;

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_WALLPAPER_SHARED_VIDEO").is_some_and(|v| v == "1")
            && std::env::var_os("TYPHON_WALLPAPER_VIDEO_PATH").is_some()
            && std::env::var_os("TYPHON_WALLPAPER_EXTERNAL_RENDERER").is_none()
            && std::env::var_os("TYPHON_WALLPAPER_ENGINE_PROJECT").is_none()
            && std::env::var_os("TYPHON_WALLPAPER_VIDEO_FIXED_RESOLUTION").is_none_or(|v| v != "1")
    })
}

// Source selection and worker options are immutable per process; include the
// source path explicitly and require identical format tables/sync capabilities.
#[derive(Hash, PartialEq, Eq)]
struct Key {
    source: std::ffi::OsString,
    web_viewport: Option<(u32, u32)>,
    fps: u64,
    node: (u32, u32),
    formats: Vec<(u32, u64)>,
    sync: u32,
}
static HUBS: OnceLock<Mutex<HashMap<Key, Weak<Hub>>>> = OnceLock::new();
// Only failed shared imports use this bounded, session-local cooldown.
static FALLBACKS: OnceLock<Mutex<HashMap<(String, (u32, u32)), Instant>>> = OnceLock::new();
// Sharing a Web browser changes JavaScript/profile semantics. Require an
// explicit developer opt-in, matching viewport, exact selection, and no
// network, pointer, audio or media permissions. Scene requires assets.
fn shareable_web(selection: &super::selection::Selection) -> bool {
    matches!(selection, super::selection::Selection::Engine {
        assets: None, permissions, settings, ..
    } if *permissions == super::selection::Permissions::default()
        && settings.get("enable_audio").is_some_and(|v|matches!(v.as_str(),"false"|"0"))
        && settings.get("audio_response").is_none_or(|v|matches!(v.as_str(),"false"|"0")))
}
pub(super) fn web_allowed_selected(
    reg: &Registration,
    selection: &super::selection::Selection,
) -> bool {
    std::env::var_os("TYPHON_WALLPAPER_SHARED_WEB").is_some_and(|v| v == "1")
        && shareable_web(selection)
        && allowed_selected(reg)
}
pub(super) fn allowed(reg: &Registration) -> bool {
    enabled() && allowed_selected(reg)
}
pub(super) fn allowed_selected(reg: &Registration) -> bool {
    let Some(fallbacks) = FALLBACKS.get() else {
        return true;
    };
    let Ok(mut map) = fallbacks.lock() else {
        return false;
    };
    map.retain(|_, until| *until > Instant::now());
    !map.contains_key(&(reg.name.clone(), reg.drm_node))
}
fn prefer_independent(name: &(String, (u32, u32))) {
    if let Ok(mut map) = FALLBACKS.get_or_init(Default::default).lock() {
        map.retain(|_, until| *until > Instant::now());
        if map.len() >= 64 {
            if let Some(old) = map
                .iter()
                .min_by_key(|(_, until)| **until)
                .map(|(k, _)| k.clone())
            {
                map.remove(&old);
            }
        }
        map.insert(name.clone(), Instant::now() + Duration::from_secs(300));
    }
}
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn eventfd(semaphore: bool) -> io::Result<OwnedFd> {
    let fd = unsafe {
        libc::eventfd(
            0,
            libc::EFD_CLOEXEC
                | libc::EFD_NONBLOCK
                | if semaphore { libc::EFD_SEMAPHORE } else { 0 },
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}
fn notify(fd: &OwnedFd) -> io::Result<()> {
    loop {
        let val = 1u64;
        let n = unsafe { libc::write(fd.as_raw_fd(), (&val as *const u64).cast(), 8) };
        if n == 8 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(e);
    }
}
fn drain(fd: &OwnedFd) -> io::Result<bool> {
    loop {
        let mut val = 0u64;
        let n = unsafe { libc::read(fd.as_raw_fd(), (&mut val as *mut u64).cast(), 8) };
        if n == 8 {
            return Ok(true);
        }
        let e = io::Error::last_os_error();
        match e.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock => return Ok(false),
            _ => return Err(e),
        }
    }
}

// A mailbox owns at most one pending generation and two unread frames.
// Replacing it can retire only frames still owned by the mailbox, never
// frames already moved into an EGL consumer. Pool descriptors are cloned
// on consumption, outside the mutex.
enum Delivery {
    Pool(Arc<Pool>),
    Frame(Frame),
    Error(String),
}
struct Mailbox {
    wake: OwnedFd,
    queue: Mutex<VecDeque<Delivery>>,
}
impl Mailbox {
    fn new() -> io::Result<Self> {
        Ok(Self {
            wake: eventfd(false)?,
            queue: Mutex::new(VecDeque::with_capacity(3)),
        })
    }
    fn lock(&self) -> io::Result<std::sync::MutexGuard<'_, VecDeque<Delivery>>> {
        self.queue
            .lock()
            .map_err(|_| invalid("shared mailbox poisoned"))
    }
    fn push(&self, item: Delivery) -> io::Result<()> {
        let mut q = self.lock()?;
        if q.len() >= 3 {
            return Err(invalid("shared mailbox invariant exceeded"));
        }
        let empty = q.is_empty();
        q.push_back(item);
        if empty {
            notify(&self.wake)?;
        }
        Ok(())
    }
    fn replace_pool(&self, pool: Arc<Pool>) -> io::Result<SmallVec<[u64; 2]>> {
        let mut q = self.lock()?;
        let empty = q.is_empty();
        let mut retired = SmallVec::new();
        while let Some(item) = q.pop_front() {
            if let Delivery::Frame(f) = item {
                retired.push(f.seq);
            }
        }
        q.push_back(Delivery::Pool(pool));
        if empty {
            notify(&self.wake)?;
        }
        Ok(retired)
    }
    fn discard_frames(&self) -> io::Result<SmallVec<[u64; 2]>> {
        let mut q = self.lock()?;
        let mut retired = SmallVec::new();
        q.retain(|item| match item {
            Delivery::Frame(f) => {
                retired.push(f.seq);
                false
            }
            _ => true,
        });
        if q.is_empty() {
            drain(&self.wake)?;
        }
        Ok(retired)
    }
    fn pop(&self) -> io::Result<Option<Delivery>> {
        // Never wait on a background broker while rendering. Leave eventfd
        // armed when contended; the next dispatch will retry.
        let mut q = match self.queue.try_lock() {
            Ok(q) => q,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(invalid("shared mailbox poisoned"));
            }
        };
        let result = q.pop_front();
        if result.is_some() && q.is_empty() {
            drain(&self.wake)?;
        }
        Ok(result)
    }
}
struct Hub {
    tx: SyncSender<Command>,
    wake: Arc<OwnedFd>,
    dead: Arc<AtomicBool>,
    notified: Arc<AtomicBool>,
    state_changed: Arc<AtomicBool>,
}
impl Hub {
    fn send(&self, cmd: Command) -> io::Result<()> {
        if self.dead.load(Ordering::Acquire) {
            return Err(invalid("shared producer stopped"));
        }
        if self.tx.try_send(cmd).is_err() {
            self.dead.store(true, Ordering::Release);
            let _ = notify(&self.wake);
            return Err(invalid("shared producer control queue unavailable"));
        }
        self.wake()
    }
    fn wake(&self) -> io::Result<()> {
        if !self.notified.swap(true, Ordering::AcqRel) {
            notify(&self.wake)?;
        }
        Ok(())
    }
    fn state_changed(&self) -> io::Result<()> {
        if self.dead.load(Ordering::Acquire) {
            return Err(invalid("shared producer stopped"));
        }
        self.state_changed.store(true, Ordering::Release);
        self.wake()
    }
}
#[derive(Clone, Copy)]
struct Desired {
    metrics: DisplayMetrics,
    hidden: bool,
}
impl Desired {
    // 14 bits per dimension (MAX_EXTENT=8192), 32 bits of refresh and
    // one hidden bit. A single store publishes a coherent snapshot.
    fn packed(self) -> io::Result<u64> {
        if self.metrics.width == 0
            || self.metrics.height == 0
            || self.metrics.width > super::super::protocol::MAX_EXTENT
            || self.metrics.height > super::super::protocol::MAX_EXTENT
            || self.metrics.refresh_millihz < 1000
        {
            return Err(invalid("invalid shared output metrics"));
        }
        Ok(u64::from(self.metrics.width)
            | u64::from(self.metrics.height) << 14
            | u64::from(self.metrics.refresh_millihz) << 28
            | u64::from(self.hidden) << 63)
    }
    fn unpack(value: u64) -> Self {
        Self {
            metrics: DisplayMetrics {
                width: (value & 0x3fff) as u32,
                height: ((value >> 14) & 0x3fff) as u32,
                refresh_millihz: ((value >> 28) & 0xffff_ffff) as u32,
            },
            hidden: value >> 63 != 0,
        }
    }
}
enum Command {
    Join(u64, Subscriber),
    Release(u64, u64, Option<OwnedFd>),
    Leave(u64),
}
struct Subscriber {
    mailbox: Arc<Mailbox>,
    desired: Arc<AtomicU64>,
    metrics: DisplayMetrics,
    hidden: bool,
    outstanding: usize,
}
pub(in crate::egl_renderer::wallpaper) struct Client {
    id: u64,
    hub: Arc<Hub>,
    mailbox: Arc<Mailbox>,
    detached: bool,
    fallback_key: (String, (u32, u32)),
    desired: Arc<AtomicU64>,
    ready: bool,
    metrics: DisplayMetrics,
    hidden: bool,
    interval_ns: u64,
    web_shared: bool,
}
impl Client {
    pub(super) fn connect(reg: Registration, node: PathBuf) -> io::Result<Self> {
        Self::connect_selected(reg, node, None)
    }
    pub(super) fn connect_selected(
        mut reg: Registration,
        node: PathBuf,
        selected: Option<Arc<super::selection::Selection>>,
    ) -> io::Result<Self> {
        let web_shared = selected.as_deref().is_some_and(shareable_web);
        let (source, interval_ns) = match selected.as_deref() {
            Some(super::selection::Selection::Video { path, fps, .. }) => (
                path.as_os_str().to_owned(),
                1_000_000_000u64.div_ceil(u64::from(*fps).clamp(1, 60)),
            ),
            Some(selection) if web_shared => (
                serde_json::to_string(selection)?.into(),
                selection
                    .interval_ns()
                    .unwrap_or_else(super::super::frame_interval_ns),
            ),
            None => (
                std::env::var_os("TYPHON_WALLPAPER_VIDEO_PATH")
                    .ok_or_else(|| invalid("missing video source"))?,
                super::super::frame_interval_ns(),
            ),
            _ => return Err(invalid("shared producer requires a video selection")),
        };
        reg.formats.sort_unstable();
        reg.formats.dedup();
        let key = Key {
            source,
            web_viewport: web_shared.then_some((reg.metrics.width, reg.metrics.height)),
            fps: interval_ns,
            node: reg.drm_node,
            formats: reg.formats.clone(),
            sync: reg.sync_caps,
        };
        let metrics = reg.metrics;
        let mailbox = Arc::new(Mailbox::new()?);
        let desired = Arc::new(AtomicU64::new(
            Desired {
                metrics,
                hidden: false,
            }
            .packed()?,
        ));
        let fallback_key = (reg.name.clone(), reg.drm_node);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let sub = Subscriber {
            mailbox: mailbox.clone(),
            desired: desired.clone(),
            metrics,
            hidden: false,
            outstanding: 0,
        };
        use oblivion_one::native::scheduling_qos as qos;
        qos::inhibit_render_worker_rt(qos::render_rt_worker(unsafe { libc::gettid() }));
        let mut registry = HUBS
            .get_or_init(Default::default)
            .lock()
            .map_err(|_| invalid("shared producer registry poisoned"))?;
        registry.retain(|_, h| h.upgrade().is_some_and(|h| !h.dead.load(Ordering::Acquire)));
        let hub = if let Some(h) = registry.get(&key).and_then(Weak::upgrade) {
            h.send(Command::Join(id, sub))?;
            h
        } else {
            let (tx, commands) = mpsc::sync_channel(128);
            let control = Arc::new(eventfd(false)?);
            let dead = Arc::new(AtomicBool::new(false));
            let notified = Arc::new(AtomicBool::new(false));
            let state_changed = Arc::new(AtomicBool::new(false));
            let h = Arc::new(Hub {
                tx,
                wake: control.clone(),
                dead: dead.clone(),
                notified: notified.clone(),
                state_changed: state_changed.clone(),
            });
            h.send(Command::Join(id, sub))?;
            qos::spawn_background("typhon-shared-wallpaper", move || {
                let mut broker = Broker::new(commands, control, dead, notified, state_changed);
                if let Err(e) = broker.run(reg, node, selected) {
                    eprintln!("shared wallpaper producer: {e}");
                }
            })?;
            registry.insert(key, Arc::downgrade(&h));
            h
        };
        Ok(Self {
            id,
            hub,
            mailbox,
            detached: false,
            fallback_key,
            desired,
            ready: false,
            metrics,
            hidden: false,
            interval_ns,
            web_shared,
        })
    }
    pub(super) fn frame_interval(&self) -> u64 {
        self.interval_ns
    }
    pub(super) fn fd(&self) -> i32 {
        self.mailbox.wake.as_raw_fd()
    }
    pub(super) fn ready(&self) -> bool {
        self.ready
    }
    pub(super) fn advance(&mut self) -> io::Result<Option<Option<Event>>> {
        if self.hub.dead.load(Ordering::Acquire) {
            if self.web_shared {
                prefer_independent(&self.fallback_key);
            }
            return Err(invalid("shared producer disconnected"));
        }
        let Some(item) = self.mailbox.pop()? else {
            if self.hub.dead.load(Ordering::Acquire) {
                if self.web_shared {
                    prefer_independent(&self.fallback_key);
                }
                return Err(invalid("shared producer disconnected"));
            }
            return Ok(None);
        };
        let event = match item {
            Delivery::Pool(pool) => {
                let p = clone_pool(&pool)?;
                self.ready = true;
                Event::Bind(p)
            }
            Delivery::Frame(frame) => Event::Frame(frame),
            Delivery::Error(message) => {
                prefer_independent(&self.fallback_key);
                Event::Error(1, message)
            }
        };
        Ok(Some(Some(event)))
    }
    pub(super) fn metrics(&mut self, metrics: DisplayMetrics) -> io::Result<()> {
        if self.web_shared
            && (self.metrics.width, self.metrics.height) != (metrics.width, metrics.height)
        {
            // Never resize a browser shared with another connector. The
            // render owner retires its leases and reconnects independently.
            prefer_independent(&self.fallback_key);
            return Err(invalid(
                "shared Web viewport changed; use independent renderer",
            ));
        }
        if (
            self.metrics.width,
            self.metrics.height,
            self.metrics.refresh_millihz,
        ) == (metrics.width, metrics.height, metrics.refresh_millihz)
        {
            return Ok(());
        }
        self.desired.store(
            Desired {
                metrics,
                hidden: self.hidden,
            }
            .packed()?,
            Ordering::Release,
        );
        self.hub.state_changed()?;
        self.metrics = metrics;
        Ok(())
    }
    pub(super) fn hidden(&mut self, hidden: bool) -> io::Result<()> {
        if self.hidden == hidden {
            return Ok(());
        }
        self.desired.store(
            Desired {
                metrics: self.metrics,
                hidden,
            }
            .packed()?,
            Ordering::Release,
        );
        self.hub.state_changed()?;
        self.hidden = hidden;
        Ok(())
    }
    pub(super) fn release(&self, point: u64, fence: Option<OwnedFd>) -> io::Result<()> {
        self.hub.send(Command::Release(self.id, point, fence))
    }
    pub(super) fn import_failed(&self, _generation: u64) -> io::Result<()> {
        // Do not force every healthy EGL context to change format. The owner
        // tears down its leases and retries independently after this error.
        prefer_independent(&self.fallback_key);
        Err(invalid(
            "shared EGL import failed; retry with independent producer",
        ))
    }
    pub(super) fn shutdown(&mut self) {
        if !self.detached {
            self.detached = true;
            let _ = self.hub.send(Command::Leave(self.id));
        }
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Lease {
    point: u64,
    waiting: SmallVec<[u64; 4]>,
    fences: Fences,
    deadline: Instant,
}
impl Lease {
    fn release(&mut self, id: u64, fence: Option<OwnedFd>) -> io::Result<bool> {
        let index = self
            .waiting
            .iter()
            .position(|&x| x == id)
            .ok_or_else(|| invalid("duplicate or unknown shared release"))?;
        self.waiting.swap_remove(index);
        if let Some(f) = fence {
            self.fences.push(f);
        }
        Ok(self.waiting.is_empty())
    }
}
fn clone_pool(pool: &Pool) -> io::Result<Pool> {
    Ok(Pool {
        generation: pool.generation,
        count: pool.count,
        width: pool.width,
        height: pool.height,
        fourcc: pool.fourcc,
        modifier: pool.modifier,
        planes: pool.planes,
        strides: pool.strides.clone(),
        offsets: pool.offsets.clone(),
        sizes: pool.sizes.clone(),
        composition: pool.composition,
        presentation_generation: pool.presentation_generation,
        fds: pool
            .fds
            .iter()
            .map(OwnedFd::try_clone)
            .collect::<io::Result<_>>()?,
    })
}
const PRESSURE_WINDOW: Duration = Duration::from_secs(2);
const POOL_COOLDOWN: Duration = Duration::from_secs(10);
const MAX_EXTRA_BUFFER: u64 = 32 * 1024 * 1024;
struct PoolPolicy {
    since: Instant,
    pressure: u32,
    last_pressure: Instant,
    next_change: Instant,
}
impl PoolPolicy {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            pressure: 0,
            last_pressure: now,
            next_change: now,
        }
    }
    fn record(&mut self, now: Instant) {
        if now.saturating_duration_since(self.since) > PRESSURE_WINDOW {
            self.since = now;
            self.pressure = 0;
        }
        self.pressure = self.pressure.saturating_add(1);
        self.last_pressure = now;
    }
    fn choose(&mut self, now: Instant, visible: usize, bytes: u64, current: u32) -> Option<u32> {
        if now < self.next_change || visible == 0 {
            return None;
        }
        let grow = current == 3
            && visible >= 2
            && bytes <= MAX_EXTRA_BUFFER
            && now.saturating_duration_since(self.since) <= PRESSURE_WINDOW
            && self.pressure >= 8;
        let shrink = current == 4
            && (bytes > MAX_EXTRA_BUFFER
                || visible == 1
                || now.saturating_duration_since(self.last_pressure) >= POOL_COOLDOWN);
        if grow || shrink {
            self.next_change = now + POOL_COOLDOWN;
            self.pressure = 0;
            self.since = now;
            Some(if grow { 4 } else { 3 })
        } else {
            None
        }
    }
}
struct Broker {
    commands: Receiver<Command>,
    wake: Arc<OwnedFd>,
    dead: Arc<AtomicBool>,
    outputs: HashMap<u64, Subscriber>,
    pool: Option<Arc<Pool>>,
    leases: [Option<Lease>; MAX_LEASES],
    metrics: Option<(u32, u32, u32)>,
    hidden: Option<bool>,
    notified: Arc<AtomicBool>,
    demand_dirty: bool,
    pool_policy: PoolPolicy,
    visible_count: usize,
    drained_revision: Option<u64>,
    last_frame_at: Option<Instant>,
    producer_starvation: u32,
    state_changed: Arc<AtomicBool>,
}
impl Drop for Broker {
    fn drop(&mut self) {
        self.dead.store(true, Ordering::Release);
        for sub in self.outputs.values() {
            let _ = notify(&sub.mailbox.wake);
        }
        // Wake joiners still queued when a producer fails.
        while let Ok(cmd) = self.commands.try_recv() {
            if let Command::Join(_, sub) = cmd {
                let _ = notify(&sub.mailbox.wake);
            }
        }
    }
}
impl Broker {
    fn new(
        commands: Receiver<Command>,
        wake: Arc<OwnedFd>,
        dead: Arc<AtomicBool>,
        notified: Arc<AtomicBool>,
        state_changed: Arc<AtomicBool>,
    ) -> Self {
        Self {
            commands,
            wake,
            dead,
            outputs: HashMap::new(),
            pool: None,
            leases: std::array::from_fn(|_| None),
            metrics: None,
            hidden: None,
            notified,
            demand_dirty: true,
            pool_policy: PoolPolicy::new(Instant::now()),
            visible_count: 0,
            drained_revision: None,
            last_frame_at: None,
            producer_starvation: 0,
            state_changed,
        }
    }
    fn release(
        &mut self,
        direct: &Direct,
        id: u64,
        point: u64,
        fence: Option<OwnedFd>,
    ) -> io::Result<()> {
        let entry = &mut self.leases[point as usize % MAX_LEASES];
        let lease = entry
            .as_mut()
            .filter(|l| l.point == point)
            .ok_or_else(|| invalid("unknown shared lease point"))?;
        let done = lease.release(id, fence)?;
        let sub = self
            .outputs
            .get_mut(&id)
            .ok_or_else(|| invalid("release from detached output"))?;
        sub.outstanding = sub
            .outstanding
            .checked_sub(1)
            .ok_or_else(|| invalid("shared lease underflow"))?;
        if done {
            let lease = entry.take().unwrap();
            direct.worker.send(Work::ReleaseShared {
                point,
                fences: lease.fences,
            })?;
        }
        Ok(())
    }
    fn discard_unread(&mut self, direct: &Direct, id: u64) -> io::Result<()> {
        let Some(sub) = self.outputs.get(&id) else {
            return Ok(());
        };
        let points = sub.mailbox.discard_frames()?;
        for point in points {
            self.release(direct, id, point, None)?;
        }
        Ok(())
    }
    fn control(&mut self, direct: &mut Direct, cmd: Command) -> io::Result<()> {
        match cmd {
            Command::Join(id, sub) => {
                if self.outputs.len() >= MAX_OUTPUTS {
                    sub.mailbox
                        .push(Delivery::Error("too many shared outputs".into()))?;
                    return Ok(());
                }
                if let Some(pool) = &self.pool {
                    sub.mailbox.replace_pool(pool.clone())?;
                }
                self.outputs.insert(id, sub);
                self.demand_dirty = true;
            }
            Command::Release(id, point, fence) => self.release(direct, id, point, fence)?,
            Command::Leave(id) => {
                // The client has stopped popping before Leave. Unread frames
                // are unsampled; delivered leases require their real fences.
                self.discard_unread(direct, id)?;
                if self.outputs.get(&id).is_some_and(|s| s.outstanding != 0) {
                    return Err(invalid("shared output detached with live GPU leases"));
                }
                self.outputs.remove(&id);
                self.demand_dirty = true;
            }
        }
        Ok(())
    }
    fn reconcile_state(&mut self, direct: &Direct) -> io::Result<()> {
        // State changes are coalesced outside the bounded lease/control queue.
        // A resize or fullscreen storm cannot consume release capacity.
        if !self.state_changed.swap(false, Ordering::AcqRel) && !self.demand_dirty {
            return Ok(());
        }
        let mut hidden = SmallVec::<[u64; 8]>::new();
        for (&id, sub) in &mut self.outputs {
            let desired = Desired::unpack(sub.desired.load(Ordering::Acquire));
            if desired.hidden != sub.hidden || desired.metrics != sub.metrics {
                if desired.hidden && !sub.hidden {
                    hidden.push(id);
                }
                sub.hidden = desired.hidden;
                sub.metrics = desired.metrics;
                self.demand_dirty = true;
            }
        }
        for id in hidden {
            self.discard_unread(direct, id)?;
        }
        Ok(())
    }
    fn reconcile(&mut self, direct: &mut Direct) -> io::Result<()> {
        if !std::mem::take(&mut self.demand_dirty) {
            return Ok(());
        }
        let demand = self
            .outputs
            .values()
            .filter(|s| !s.hidden)
            .max_by_key(|s| {
                (
                    s.metrics.width.min(s.metrics.height),
                    s.metrics.width,
                    s.metrics.height,
                    s.metrics.refresh_millihz,
                )
            })
            .or_else(|| {
                self.outputs.values().max_by_key(|s| {
                    (
                        s.metrics.width.min(s.metrics.height),
                        s.metrics.width,
                        s.metrics.height,
                        s.metrics.refresh_millihz,
                    )
                })
            });
        if let Some(s) = demand {
            let metrics = s.metrics;
            let key = (metrics.width, metrics.height, metrics.refresh_millihz);
            if self.metrics != Some(key) {
                direct.registration.metrics = metrics;
                if let Some(t) = &mut direct.target {
                    t.update((metrics.width, metrics.height), Instant::now())?;
                }
                self.metrics = Some(key);
            }
        }
        self.visible_count = self.outputs.values().filter(|s| !s.hidden).count();
        let hidden = self.visible_count == 0;
        if self.hidden != Some(hidden) {
            self.last_frame_at = None;
            direct.visibility(hidden)?;
            self.hidden = Some(hidden);
        }
        Ok(())
    }
    fn deliver(&mut self, direct: &Direct, event: Event) -> io::Result<()> {
        match event {
            Event::Bind(pool) => {
                let pool = Arc::new(pool);
                let mut retired: SmallVec<[(u64, u64); 16]> = SmallVec::new();
                for (&id, sub) in &self.outputs {
                    for point in sub.mailbox.replace_pool(pool.clone())? {
                        retired.push((id, point));
                    }
                }
                for (id, point) in retired {
                    self.release(direct, id, point, None)?;
                }
                self.pool = Some(pool);
            }
            Event::Frame(frame) => {
                if direct.awaiting_pool
                    && direct.target.as_ref().is_some_and(|t| t.flight.is_some())
                {
                    return direct.worker.send(Work::ReleaseShared {
                        point: frame.seq,
                        fences: Fences::new(),
                    });
                }
                // Replace a slow output's unread backlog before deciding
                // eligibility. A popped/sampled frame is never revoked.
                let slow: SmallVec<[u64; 8]> = self
                    .outputs
                    .iter()
                    .filter(|(_, s)| !s.hidden && s.outstanding >= 2)
                    .map(|(&id, _)| id)
                    .collect();
                let now = Instant::now();
                let interval = Duration::from_nanos(direct.interval_ns);
                let completed = direct.worker.completed.load(Ordering::Acquire);
                let busy = direct
                    .slots
                    .iter()
                    .filter(|point| **point > completed)
                    .count();
                if self.last_frame_at.is_some_and(|last| {
                    now.saturating_duration_since(last) > interval.saturating_mul(2)
                }) && self
                    .pool
                    .as_ref()
                    .is_some_and(|pool| busy >= pool.count as usize)
                {
                    self.producer_starvation = self.producer_starvation.saturating_add(1);
                }
                self.last_frame_at = Some(now);
                // Do not grow for occupancy alone: receiving the final
                // available slot is normal operation. Require recurring
                // consumer backlog. Busy-slot delay is diagnostic telemetry.
                if !slow.is_empty() {
                    self.pool_policy.record(now);
                }
                for id in slow {
                    self.discard_unread(direct, id)?;
                }
                let mut waiting = SmallVec::new();
                let mut eligible = self
                    .outputs
                    .values()
                    .filter(|s| !s.hidden && s.outstanding < 2)
                    .count();
                let mut acquire = Some(frame.acquire);
                for (&id, sub) in &mut self.outputs {
                    // A slow output keeps at most two leases (active+pending).
                    // Bound its backlog; the shared ordered timeline can still
                    // backpressure everyone if an output retains a lease.
                    if sub.hidden || sub.outstanding >= 2 {
                        continue;
                    }
                    eligible -= 1;
                    let fd = if eligible == 0 {
                        acquire.take().unwrap()
                    } else {
                        acquire.as_ref().unwrap().try_clone()?
                    };
                    sub.mailbox.push(Delivery::Frame(Frame {
                        generation: frame.generation,
                        index: frame.index,
                        seq: frame.seq,
                        acquire: fd,
                        release: None,
                    }))?;
                    sub.outstanding += 1;
                    waiting.push(id);
                }
                if waiting.is_empty() {
                    direct.worker.send(Work::ReleaseShared {
                        point: frame.seq,
                        fences: Fences::new(),
                    })?;
                } else {
                    let slot = &mut self.leases[frame.seq as usize % MAX_LEASES];
                    if slot.is_some() {
                        return Err(invalid("shared producer lease window exhausted"));
                    }
                    *slot = Some(Lease {
                        point: frame.seq,
                        waiting,
                        fences: Fences::new(),
                        deadline: Instant::now() + LEASE_TIMEOUT,
                    });
                }
            }
            _ => return Err(invalid("unexpected shared native video event")),
        }
        Ok(())
    }
    fn tune_pool(&mut self, direct: &mut Direct) {
        let (Some(pool), Some(target)) = (&self.pool, &mut direct.target) else {
            return;
        };
        if target.flight.is_some() {
            return;
        }
        let now = Instant::now();
        // Bound growth using actual allocated buffer lengths, not just RGBA area.
        let bytes = pool.sizes.iter().copied().max().unwrap_or(u64::MAX);
        let desired_bytes = target
            .desired_size()
            .map_or(bytes, |(w, h)| u64::from(w) * u64::from(h) * 4);
        let bytes = bytes.max(desired_bytes);
        if bytes > MAX_EXTRA_BUFFER && target.count() == 4 {
            // The budget takes priority over the hysteresis cooldown when
            // the resolution increases. No new oversized four-slot pool.
            target.set_count(3, now);
            return;
        }
        if let Some(count) = self
            .pool_policy
            .choose(now, self.visible_count, bytes, target.count())
        {
            eprintln!(
                "shared wallpaper pool: request {count} slots, visible={}, delayed frames with busy pool={}",
                self.visible_count, self.producer_starvation
            );
            self.producer_starvation = 0;
            target.set_count(count, now);
        }
    }
    fn drain_for_reconfigure(&mut self, direct: &Direct) -> io::Result<()> {
        if !direct.awaiting_pool {
            return Ok(());
        }
        let Some(revision) = direct
            .target
            .as_ref()
            .and_then(|t| t.flight.as_ref())
            .map(|f| f.revision)
        else {
            return Ok(());
        };
        if self.drained_revision == Some(revision) {
            return Ok(());
        }
        let ids: SmallVec<[u64; 8]> = self.outputs.keys().copied().collect();
        for id in ids {
            self.discard_unread(direct, id)?;
        }
        self.drained_revision = Some(revision);
        Ok(())
    }
    fn run(
        &mut self,
        reg: Registration,
        node: PathBuf,
        selected: Option<Arc<super::selection::Selection>>,
    ) -> io::Result<()> {
        let web = selected.as_deref().is_some_and(shareable_web);
        let mut direct = Direct::new_selected(reg, node, selected)?;
        let startup_deadline = Instant::now() + Duration::from_secs(if web { 60 } else { 15 });
        loop {
            if self.dead.load(Ordering::Acquire) {
                return Err(invalid("shared producer aborted"));
            }
            drain(&self.wake)?;
            self.notified.store(false, Ordering::Release);
            let mut budget_exhausted = true;
            for _ in 0..128 {
                match self.commands.try_recv() {
                    Ok(c) => self.control(&mut direct, c)?,
                    Err(TryRecvError::Empty) => {
                        budget_exhausted = false;
                        break;
                    }
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }
            if self.outputs.is_empty() {
                // Connect holds this same registry lock through Join. Seal
                // a last-leave group only after draining any racing Join.
                let registry = HUBS
                    .get()
                    .expect("shared registry initialized")
                    .lock()
                    .map_err(|_| invalid("shared registry poisoned"))?;
                while let Ok(c) = self.commands.try_recv() {
                    self.control(&mut direct, c)?;
                }
                if self.outputs.is_empty() {
                    self.dead.store(true, Ordering::Release);
                    drop(registry);
                    if direct.wire.is_some() {
                        let _ = direct.queue(super::p::EventIn::Shutdown, false);
                        let _ = direct.flush();
                    }
                    return Ok(());
                }
                drop(registry);
            }
            self.reconcile_state(&direct)?;
            self.reconcile(&mut direct)?;
            self.tune_pool(&mut direct);
            for _ in 0..32 {
                let event = direct.advance()?;
                self.drain_for_reconfigure(&direct)?;
                match event {
                    Some(Some(e)) => self.deliver(&direct, e)?,
                    Some(None) => {}
                    None => break,
                }
            }
            direct.flush()?;
            let now = Instant::now();
            if self.pool.is_none() && now >= startup_deadline {
                return Err(invalid("shared producer handshake timeout"));
            }
            if self.leases.iter().flatten().any(|l| l.deadline <= now) {
                return Err(invalid("shared output lease timed out"));
            }
            let mut deadline = direct.maintenance_deadline();
            if self.pool.is_none() {
                deadline = deadline.into_iter().chain(Some(startup_deadline)).min();
            }
            deadline = deadline
                .into_iter()
                .chain(self.leases.iter().flatten().map(|l| l.deadline))
                .min();
            let wire = direct.wire.as_ref();
            let mut fds = [
                libc::pollfd {
                    fd: self.wake.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wire.map_or_else(|| direct.worker.startup_fd(), |w| w.fd()),
                    events: libc::POLLIN
                        | if wire.is_some_and(|w| w.wants_write()) {
                            libc::POLLOUT
                        } else {
                            0
                        },
                    revents: 0,
                },
            ];
            let timeout = deadline.map_or(-1, |d| {
                d.saturating_duration_since(now)
                    .as_millis()
                    .clamp(1, i32::MAX as u128) as i32
            });
            let timeout = if budget_exhausted { 0 } else { timeout };
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
            if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(io::Error::last_os_error());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_slot_waits_for_every_consumer() {
        let mut l = Lease {
            point: 1,
            waiting: smallvec::smallvec![11, 22],
            fences: Fences::new(),
            deadline: Instant::now() + LEASE_TIMEOUT,
        };
        assert!(!l.release(22, Some(eventfd(false).unwrap())).unwrap());
        assert_eq!(l.fences.len(), 1);
        assert!(l.release(22, None).is_err());
        assert!(l.release(11, Some(eventfd(false).unwrap())).unwrap());
        assert_eq!(l.fences.len(), 2);
    }
    fn mock_pool(generation: u64) -> Arc<Pool> {
        Arc::new(Pool {
            generation,
            count: 3,
            width: 640,
            height: 360,
            fourcc: 1,
            modifier: 0,
            planes: 1,
            strides: vec![2560; 3],
            offsets: vec![0; 3],
            sizes: vec![921600; 3],
            composition: super::super::super::protocol::Composition {
                generation,
                buffer_generation: generation,
            },
            presentation_generation: 1,
            fds: (0..3).map(|_| eventfd(false).unwrap()).collect(),
        })
    }
    fn mock_frame(generation: u64, seq: u64) -> Delivery {
        Delivery::Frame(Frame {
            generation,
            index: 0,
            seq,
            acquire: eventfd(false).unwrap(),
            release: None,
        })
    }
    #[test]
    fn hidden_mailbox_keeps_only_newest_generation() {
        let box_ = Mailbox::new().unwrap();
        let old = mock_pool(1);
        let weak = Arc::downgrade(&old);
        box_.replace_pool(old).unwrap();
        box_.push(mock_frame(1, 1)).unwrap();
        box_.push(mock_frame(1, 2)).unwrap();
        assert_eq!(&box_.replace_pool(mock_pool(2)).unwrap()[..], &[1, 2]);
        assert!(weak.upgrade().is_none());
        for g in 3..=100 {
            assert!(box_.replace_pool(mock_pool(g)).unwrap().is_empty());
        }
        assert_eq!(box_.lock().unwrap().len(), 1);
        assert!(matches!(box_.pop().unwrap(),Some(Delivery::Pool(pool)) if pool.generation==100));
        assert!(box_.pop().unwrap().is_none());
        assert!(!drain(&box_.wake).unwrap());
    }
    #[test]
    fn eviction_never_releases_already_delivered_frame() {
        let m = Mailbox::new().unwrap();
        m.push(mock_frame(1, 1)).unwrap();
        m.push(mock_frame(1, 2)).unwrap();
        assert!(matches!(m.pop().unwrap(),Some(Delivery::Frame(f)) if f.seq==1));
        assert_eq!(&m.discard_frames().unwrap()[..], &[2]);
        assert!(m.discard_frames().unwrap().is_empty());
    }
    #[test]
    fn pool_policy_grows_only_on_pressure_and_has_cooldown() {
        let now = Instant::now();
        let mut policy = PoolPolicy::new(now);
        for _ in 0..7 {
            policy.record(now);
        }
        assert_eq!(policy.choose(now, 2, 1024, 3), None);
        policy.record(now);
        assert_eq!(policy.choose(now, 1, 1024, 3), None);
        assert_eq!(policy.choose(now, 2, MAX_EXTRA_BUFFER + 1, 3), None);
        assert_eq!(policy.choose(now, 2, 1024, 3), Some(4));
        assert_eq!(policy.choose(now, 1, 1024, 4), None);
        assert_eq!(policy.choose(now + POOL_COOLDOWN, 1, 1024, 4), Some(3));
    }
    #[test]
    fn mailbox_pop_does_not_block_on_broker() {
        let m = Mailbox::new().unwrap();
        m.push(mock_frame(1, 1)).unwrap();
        let locked = m.lock().unwrap();
        assert!(m.pop().unwrap().is_none());
        drop(locked);
        assert!(matches!(m.pop().unwrap(),Some(Delivery::Frame(f)) if f.seq==1));
    }
    #[test]
    fn desired_state_roundtrips_full_refresh_and_dimensions() {
        let d = Desired {
            metrics: DisplayMetrics {
                width: 8192,
                height: 8192,
                refresh_millihz: u32::MAX,
            },
            hidden: true,
        };
        let restored = Desired::unpack(d.packed().unwrap());
        assert_eq!(restored.metrics, d.metrics);
        assert!(restored.hidden);
    }
    #[test]
    fn notifications_are_counted_without_losing_readiness() {
        let fd = eventfd(true).unwrap();
        assert!(!drain(&fd).unwrap());
        notify(&fd).unwrap();
        notify(&fd).unwrap();
        assert!(drain(&fd).unwrap());
        assert!(drain(&fd).unwrap());
        assert!(!drain(&fd).unwrap());
    }
}

#[cfg(test)]
mod gpu_tests;
