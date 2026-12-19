//! Bounded, on-demand media feeds for the explicit direct-renderer session.
//! The default sink monitor is the only audio source. No capture unless
//! the user enabled it and the renderer subscribed.
use super::p;
use std::{
    io,
    io::Read,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
const FRAMES: usize = 4096;
const SAMPLES: usize = FRAMES * 2;
fn now_ns() -> u64 {
    let mut t: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t);
    }
    (t.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(t.tv_nsec as u64)
}
fn enabled(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|v| v == "1")
}
fn command(program: &str) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null()).stderr(Stdio::null());
    oblivion_one::process::prepare_child_signal_mask(&mut c);
    oblivion_one::native::scheduling_qos::prepare_child_scheduling(&mut c);
    use std::os::unix::process::CommandExt;
    let parent = std::process::id() as libc::pid_t;
    unsafe {
        c.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(super::invalid("media parent exited"));
            }
            Ok(())
        });
    }
    c
}
struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn output(program: &str, args: &[&str]) -> Option<String> {
    let mut child = ChildGuard(
        command("/usr/bin/timeout")
            .args(["-k", "0.2s", "1s", program])
            .args(args)
            .stdout(Stdio::piped())
            .spawn()
            .ok()?,
    );
    let mut bytes = Vec::new();
    child
        .0
        .stdout
        .take()?
        .take(8193)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 8192 || !child.0.wait().ok()?.success() {
        return None;
    }
    String::from_utf8(bytes)
        .ok()
        .map(|s| s.trim_end().to_owned())
}
// Level-triggered cancellation: no periodic stop polling when idle.
struct Stop {
    flag: AtomicBool,
    fd: OwnedFd,
}
impl Stop {
    fn new() -> io::Result<Self> {
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            flag: AtomicBool::new(false),
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }
    fn stopped(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }
    fn signal(&self) {
        self.flag.store(true, Ordering::Release);
        let one = 1u64;
        loop {
            if unsafe { libc::write(self.fd.as_raw_fd(), (&one as *const u64).cast(), 8) } == 8 {
                return;
            }
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return;
            }
        }
    }
}
type Latest<T> = Arc<Mutex<Option<(u64, Arc<T>)>>>;
struct Feed<T> {
    latest: Latest<T>,
    stop: Arc<Stop>,
}
impl<T> Drop for Feed<T> {
    fn drop(&mut self) {
        self.stop.signal();
    }
}
struct Slot<T> {
    feed: Arc<Feed<T>>,
    seen: u64,
}
impl<T: Clone> Slot<T> {
    fn take(&mut self) -> Option<T> {
        let latest = self.feed.latest.try_lock().ok()?;
        let (seq, value) = latest.as_ref()?;
        if *seq == self.seen {
            return None;
        }
        self.seen = *seq;
        let value = value.clone();
        drop(latest);
        Some((*value).clone())
    }
}
fn publish<T>(slot: &Latest<T>, value: T) {
    if let Ok(mut s) = slot.lock() {
        let seq = s.as_ref().map_or(1, |(n, _)| n.wrapping_add(1));
        *s = Some((seq, Arc::new(value)));
    }
}
fn subscribe<T: Send + Sync + 'static>(
    registry: &OnceLock<Mutex<Weak<Feed<T>>>>,
    name: &'static str,
    run: impl FnOnce(Latest<T>, Arc<Stop>) + Send + 'static,
) -> io::Result<Slot<T>> {
    use oblivion_one::native::scheduling_qos as qos;
    qos::inhibit_render_worker_rt(qos::render_rt_worker(unsafe { libc::gettid() }));
    let mut registry = registry
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| super::invalid("media registry poisoned"))?;
    if let Some(feed) = registry.upgrade() {
        return Ok(Slot { feed, seen: 0 });
    }
    let latest = Arc::new(Mutex::new(None));
    let stop = Arc::new(Stop::new()?);
    let l = latest.clone();
    let s = stop.clone();
    qos::spawn_background(name, move || run(l, s))?;
    let feed = Arc::new(Feed { latest, stop });
    *registry = Arc::downgrade(&feed);
    Ok(Slot { feed, seen: 0 })
}
fn cancellable_sleep(stop: &Stop, duration: Duration) {
    let until = Instant::now() + duration;
    let mut poll = libc::pollfd {
        fd: stop.fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    while !stop.stopped() {
        let now = Instant::now();
        if now >= until {
            return;
        }
        let ms = until
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, i32::MAX as u128) as i32;
        let rc = unsafe { libc::poll(&mut poll, 1, ms) };
        if rc >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return;
        }
    }
}
fn audio_command() -> io::Result<Command> {
    if let Some(path) = std::env::var_os("TYPHON_WALLPAPER_AUDIO_WORKER") {
        let path = std::path::PathBuf::from(path);
        if !path.is_absolute() {
            return Err(super::invalid("audio worker path must be absolute"));
        }
        return Ok(command(path.to_str().ok_or_else(|| {
            super::invalid("audio worker path is not UTF-8")
        })?));
    }
    let path = std::env::current_exe()?.with_file_name("typhon-audio-monitor");
    if path.is_file() {
        return Ok(command(path.to_str().ok_or_else(|| {
            super::invalid("audio worker path is not UTF-8")
        })?));
    }
    // Explicit migration fallback; don't silently invoke extra processes.
    if !enabled("TYPHON_WALLPAPER_MEDIA_LEGACY") {
        return Err(super::invalid("native audio worker not installed"));
    }
    let sink = output("/usr/bin/pactl", &["get-default-sink"])
        .ok_or_else(|| super::invalid("no default audio sink"))?;
    if sink.is_empty() || sink.contains('\n') {
        return Err(super::invalid("invalid default audio sink"));
    }
    let mut c = command("/usr/bin/parec");
    c.args([
        "--raw",
        "--format=float32le",
        "--rate=48000",
        "--channels=2",
        "--latency-msec=40",
    ])
    .arg(format!("--device={sink}.monitor"));
    Ok(c)
}
#[derive(Clone)]
struct EncodedAudio {
    body: Arc<[u8]>,
}
impl EncodedAudio {
    fn encode(window: p::AudioWindow) -> Self {
        let mut body = Vec::with_capacity(64 + window.samples.len() * 4);
        p::EventIn::AudioWindow { window }.encode(&mut body);
        Self { body: body.into() }
    }
}
fn audio_end(revision: u64, generation: u64, sequence: u64) -> p::AudioWindow {
    p::AudioWindow {
        subscription_revision: revision,
        generation,
        sequence,
        captured_at_ns: now_ns(),
        end_sample_frame: 0,
        format: p::AudioStreamFormat {
            sample_rate_hz: 0,
            channels: 0,
        },
        frames: 0,
        flags: 1,
        samples: vec![],
    }
}
fn audio() -> io::Result<Slot<EncodedAudio>> {
    static AUDIO: OnceLock<Mutex<Weak<Feed<EncodedAudio>>>> = OnceLock::new();
    static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    subscribe(&AUDIO, "wallpaper-audio", move |slot, stop| {
        let mut backoff = 1u64;
        while !stop.stopped() {
            let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
            let revision = 0;
            let mut seq = 0;
            let result = (|| -> io::Result<()> {
                let mut child = ChildGuard(audio_command()?.stdout(Stdio::piped()).spawn()?);
                let mut pipe = child
                    .0
                    .stdout
                    .take()
                    .ok_or_else(|| super::invalid("missing capture pipe"))?;
                let fd = pipe.as_raw_fd();
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                if flags < 0
                    || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
                {
                    return Err(io::Error::last_os_error());
                }
                let mut bytes = [0u8; 8192];
                let mut ring = vec![0f32; SAMPLES];
                let mut head = 0usize;
                let mut total = 0u64;
                let mut partial = [0u8; 4];
                let mut used = 0;
                let mut last = Instant::now();
                let mut last_pcm = last;
                let mut samples = Vec::with_capacity(SAMPLES);
                while !stop.stopped() {
                    let mut polls = [
                        libc::pollfd {
                            fd,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: stop.fd.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    let remain = Duration::from_secs(5).saturating_sub(last_pcm.elapsed());
                    if remain.is_zero() {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "audio monitor produced no PCM",
                        ));
                    }
                    let ms = remain.as_millis().clamp(1, 5000) as i32;
                    let rc = unsafe { libc::poll(polls.as_mut_ptr(), 2, ms) };
                    if rc < 0 {
                        let e = io::Error::last_os_error();
                        if e.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(e);
                    }
                    if polls[1].revents != 0 || stop.stopped() {
                        break;
                    }
                    if rc == 0 {
                        continue;
                    }
                    let n = match pipe.read(&mut bytes) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                        Err(e) => return Err(e),
                    };
                    last_pcm = Instant::now();
                    for &b in &bytes[..n] {
                        partial[used] = b;
                        used += 1;
                        if used == 4 {
                            let v = f32::from_le_bytes(partial);
                            ring[head] = if v.is_finite() { v.clamp(-1., 1.) } else { 0. };
                            head = (head + 1) % SAMPLES;
                            total += 1;
                            used = 0;
                        }
                    }
                    if total >= SAMPLES as u64
                        && head % 2 == 0
                        && last.elapsed() >= Duration::from_millis(50)
                    {
                        last = Instant::now();
                        seq += 1;
                        samples.clear();
                        samples.extend_from_slice(&ring[head..]);
                        samples.extend_from_slice(&ring[..head]);
                        let window = p::AudioWindow {
                            subscription_revision: revision,
                            generation,
                            sequence: seq,
                            captured_at_ns: now_ns(),
                            end_sample_frame: total / 2,
                            format: p::AudioStreamFormat {
                                sample_rate_hz: 48000,
                                channels: 2,
                            },
                            frames: FRAMES as u32,
                            flags: 0,
                            samples: std::mem::take(&mut samples),
                        };
                        let mut body = Vec::with_capacity(64 + SAMPLES * 4);
                        let event = p::EventIn::AudioWindow { window };
                        event.encode(&mut body);
                        let p::EventIn::AudioWindow { window } = event else {
                            unreachable!()
                        };
                        samples = window.samples;
                        publish(&slot, EncodedAudio { body: body.into() });
                        backoff = 1;
                    }
                }
                Ok(())
            })();
            if stop.stopped() {
                break;
            }
            if let Err(e) = result {
                eprintln!("wallpaper audio monitor: {e}");
            }
            publish(
                &slot,
                EncodedAudio::encode(audio_end(revision, generation, seq + 1)),
            );
            cancellable_sleep(&stop, Duration::from_secs(backoff));
            backoff = (backoff * 2).min(10);
        }
    })
}
fn empty_media() -> p::MprisV2Snapshot {
    p::MprisV2Snapshot {
        media: p::MprisSnapshot {
            state: p::MediaPlaybackState::Stopped,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            album_artist: String::new(),
            art_url: String::new(),
            previous_art_url: String::new(),
        },
        timeline: p::MprisTimeline {
            position_us: 0,
            duration_us: 0,
            rate: 1.,
        },
    }
}
/// The player a snapshot was taken from is returned with it, so that the
/// position can be refreshed by asking that one player for that one property.
async fn native_snapshot(
    connection: &zbus::Connection,
) -> Option<(p::MprisV2Snapshot, Option<String>)> {
    use std::collections::HashMap;
    use zbus::{Proxy, zvariant::OwnedValue};
    let bus = Proxy::new(
        connection,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .await
    .ok()?;
    let names: Vec<String> = bus.call("ListNames", &()).await.ok()?;
    let mut names: Vec<_> = names
        .into_iter()
        .filter(|n| n.starts_with("org.mpris.MediaPlayer2."))
        .collect();
    names.sort();
    let mut best = None;
    let mut best_name = None;
    let mut best_rank = 0;
    let clean = |s: String| {
        s.chars()
            .filter(|c| *c != '\0')
            .take(1024)
            .collect::<String>()
    };
    for name in names.into_iter().take(16) {
        let Ok(proxy) = Proxy::new(
            connection,
            name.as_str(),
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties",
        )
        .await
        else {
            continue;
        };
        let Ok(props): Result<HashMap<String, OwnedValue>, _> = proxy
            .call("GetAll", &("org.mpris.MediaPlayer2.Player",))
            .await
        else {
            continue;
        };
        let string = |map: &HashMap<String, OwnedValue>, key: &str| {
            map.get(key)
                .and_then(|v| v.try_clone().ok())
                .and_then(|v| String::try_from(v).ok())
                .map(&clean)
                .unwrap_or_default()
        };
        let mut value = empty_media();
        let rank = match string(&props, "PlaybackStatus").as_str() {
            "Playing" => {
                value.media.state = p::MediaPlaybackState::Playing;
                3
            }
            "Paused" => {
                value.media.state = p::MediaPlaybackState::Paused;
                2
            }
            _ => 1,
        };
        if rank <= best_rank {
            continue;
        }
        if let Some(meta) = props
            .get("Metadata")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| HashMap::<String, OwnedValue>::try_from(v).ok())
        {
            let artists = |key: &str| {
                meta.get(key)
                    .and_then(|v| v.try_clone().ok())
                    .and_then(|v| Vec::<String>::try_from(v).ok())
                    .map(|v| clean(v.into_iter().take(16).collect::<Vec<_>>().join(", ")))
                    .unwrap_or_default()
            };
            value.media.title = string(&meta, "xesam:title");
            value.media.artist = artists("xesam:artist");
            value.media.album = string(&meta, "xesam:album");
            value.media.album_artist = artists("xesam:albumArtist");
            value.media.art_url = string(&meta, "mpris:artUrl");
            value.timeline.duration_us = meta
                .get("mpris:length")
                .and_then(|v| i64::try_from(v).ok())
                .unwrap_or(0)
                .max(0);
        }
        value.timeline.position_us = props
            .get("Position")
            .and_then(|v| i64::try_from(v).ok())
            .unwrap_or(0)
            .max(0);
        value.timeline.rate = props
            .get("Rate")
            .and_then(|v| f64::try_from(v).ok())
            .filter(|v| v.is_finite() && *v > 0.)
            .unwrap_or(1.);
        best_rank = rank;
        best = Some(value);
        best_name = Some(name);
        if rank == 3 {
            break;
        }
    }
    Some((best.unwrap_or_else(empty_media), best_name))
}
/// The position of one player, in microseconds, without listing or querying
/// every player on the bus.
async fn native_position(connection: &zbus::Connection, name: &str) -> Option<i64> {
    use zbus::Proxy;
    let proxy = Proxy::new(
        connection,
        name,
        "/org/mpris/MediaPlayer2",
        "org.freedesktop.DBus.Properties",
    )
    .await
    .ok()?;
    let position: zbus::zvariant::OwnedValue = proxy
        .call("Get", &("org.mpris.MediaPlayer2.Player", "Position"))
        .await
        .ok()?;
    i64::try_from(position).ok().map(|us| us.max(0))
}
async fn mpris_session(slot: &Latest<p::MprisV2Snapshot>, stop: &Stop) -> zbus::Result<()> {
    use futures_lite::{StreamExt, future::race};
    use zbus::{MatchRule, MessageStream, message::Type};
    let connection = zbus::connection::Builder::session()?
        .method_timeout(Duration::from_millis(500))
        .build()
        .await?;
    let owner = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg0ns("org.mpris.MediaPlayer2")?
        .build();
    let props = MatchRule::builder()
        .msg_type(Type::Signal)
        .path("/org/mpris/MediaPlayer2")?
        .build();
    let mut owners = MessageStream::for_match_rule(owner, &connection, 32.into()).await?;
    let mut changes = MessageStream::for_match_rule(props, &connection, 32.into()).await?;
    let cancel = async_io::Async::new(
        stop.fd
            .try_clone()
            .map_err(|e| zbus::Error::Failure(e.to_string()))?,
    )
    .map_err(|e| zbus::Error::Failure(e.to_string()))?;
    let mut previous = None;
    // Everything is queried when a player appears, goes or changes. The
    // position of a playing one only drifts, and is the one thing asked of the
    // one player in between.
    let mut refresh = true;
    let mut chosen: Option<String> = None;
    let mut next_position = None;
    while !stop.stopped() {
        if refresh {
            let (value, name) = native_snapshot(&connection)
                .await
                .ok_or(zbus::Error::Failure("MPRIS query failed".into()))?;
            let playing = value.media.state == p::MediaPlaybackState::Playing;
            chosen = name;
            if previous.as_ref() != Some(&value) {
                previous = Some(value.clone());
                publish(slot, value);
            }
            next_position = playing.then(|| Instant::now() + Duration::from_secs(1));
        } else if let (Some(name), Some(current)) = (chosen.as_deref(), previous.as_ref()) {
            let Some(position_us) = native_position(&connection, name).await else {
                // The player went away without a signal reaching us.
                refresh = true;
                continue;
            };
            let mut value = current.clone();
            value.timeline.position_us = position_us;
            if previous.as_ref() != Some(&value) {
                previous = Some(value.clone());
                publish(slot, value);
            }
            next_position = Some(Instant::now() + Duration::from_secs(1));
        } else {
            refresh = true;
            continue;
        }
        let signal = race(
            async { owners.next().await.map(|r| r.map(|_| true)) },
            async { changes.next().await.map(|r| r.map(|_| true)) },
        );
        let timer = async {
            if let Some(at) = next_position {
                async_io::Timer::after(at.saturating_duration_since(Instant::now())).await;
                Some(Ok(false))
            } else {
                std::future::pending::<Option<zbus::Result<bool>>>().await
            }
        };
        let event = race(race(signal, timer), async {
            match cancel.readable().await {
                Ok(()) => None,
                Err(e) => Some(Err(zbus::Error::Failure(e.to_string()))),
            }
        })
        .await;
        if stop.stopped() {
            break;
        }
        match event {
            Some(Ok(changed)) => refresh = changed,
            Some(Err(e)) => return Err(e),
            None => return Err(zbus::Error::Failure("MPRIS stream disconnected".into())),
        }
    }
    Ok(())
}
fn mpris() -> io::Result<Slot<p::MprisV2Snapshot>> {
    static MPRIS: OnceLock<Mutex<Weak<Feed<p::MprisV2Snapshot>>>> = OnceLock::new();
    subscribe(&MPRIS, "wallpaper-mpris", move |slot, stop| {
        while !stop.stopped() {
            if let Err(e) = futures_lite::future::block_on(mpris_session(&slot, &stop)) {
                eprintln!("wallpaper MPRIS: {e}");
                publish(&slot, empty_media());
            }
            cancellable_sleep(&stop, Duration::from_secs(2));
        }
    })
}
pub(super) enum Delivery {
    Audio { revision: u64, body: Arc<[u8]> },
    Event(p::EventIn),
}
#[derive(Default)]
pub(super) struct Media {
    permissions: Option<super::selection::Permissions>,
    revision: u64,
    kinds: Vec<String>,
    hidden: bool,
    audio: Option<Slot<EncodedAudio>>,
    mpris: Option<Slot<p::MprisV2Snapshot>>,
    next: Option<Instant>,
}
impl Media {
    pub fn with_permissions(permissions: Option<super::selection::Permissions>) -> Self {
        Self {
            permissions,
            ..Self::default()
        }
    }
    pub fn pointer_allowed(&self) -> bool {
        self.subscribed("pointer") && self.permitted("pointer")
    }

    pub fn subscribed(&self, key: &str) -> bool {
        self.kinds.iter().any(|k| k == key)
    }
    pub fn apply(&mut self, sub: p::EventSubscription) -> io::Result<p::EventSubscriptionResult> {
        use p::EventSubscriptionStatus as S;
        let mut kinds = sub.kinds;
        kinds.sort();
        kinds.dedup();
        let status = if sub.revision == 0
            || kinds.len() > 4
            || kinds
                .iter()
                .any(|k| !matches!(k.as_str(), "pointer" | "audio" | "mpris" | "mpris-v2"))
        {
            S::Invalid
        } else if sub.revision < self.revision {
            S::StaleRevision
        } else if sub.revision == self.revision && kinds != self.kinds {
            S::RevisionConflict
        } else {
            S::Applied
        };
        if status == S::Applied && sub.revision > self.revision {
            self.revision = sub.revision;
            let mpris_changed = self.subscribed("mpris") != kinds.iter().any(|k| k == "mpris")
                || self.subscribed("mpris-v2") != kinds.iter().any(|k| k == "mpris-v2");
            self.kinds = kinds;
            if let Some(slot) = &mut self.audio {
                slot.seen = 0;
            }
            if mpris_changed && let Some(slot) = &mut self.mpris {
                slot.seen = 0;
            }
            // Keep the shared services across unrelated subscription changes.
            // A new revision is stamped on outgoing audio windows.
            self.restart()?;
        }
        Ok(p::EventSubscriptionResult {
            revision: sub.revision,
            status,
            kinds: if status == S::Applied {
                self.kinds
                    .iter()
                    .filter(|k| self.permitted(k))
                    .cloned()
                    .collect()
            } else {
                vec![]
            },
            reason: String::new(),
        })
    }
    fn permitted(&self, key: &str) -> bool {
        if let Some(p) = &self.permissions {
            return match key {
                "audio" => p.audio_response,
                "mpris" | "mpris-v2" => p.mpris,
                "pointer" => p.pointer,
                _ => false,
            };
        }
        match key {
            "audio" => enabled("TYPHON_WALLPAPER_ENGINE_AUDIO_RESPONSE"),
            "mpris" | "mpris-v2" => enabled("TYPHON_WALLPAPER_ENGINE_MPRIS"),
            "pointer" => true,
            _ => false,
        }
    }
    fn restart(&mut self) -> io::Result<()> {
        let want_audio = !self.hidden && self.subscribed("audio") && self.permitted("audio");
        let want_mpris = !self.hidden
            && (self.subscribed("mpris") || self.subscribed("mpris-v2"))
            && self.permitted("mpris");
        if !want_audio {
            self.audio = None;
        } else if self.audio.is_none() {
            self.audio = Some(audio()?);
        }
        if !want_mpris {
            self.mpris = None;
        } else if self.mpris.is_none() {
            self.mpris = Some(mpris()?);
        }
        self.next = (self.audio.is_some() || self.mpris.is_some()).then(Instant::now);
        Ok(())
    }
    pub fn visibility(&mut self, hidden: bool) -> io::Result<()> {
        if hidden == self.hidden {
            return Ok(());
        }
        self.hidden = hidden;
        self.audio = None;
        self.mpris = None;
        self.restart()
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.next
    }
    pub fn defer(&mut self, now: Instant) {
        if self.next.is_some_and(|n| n <= now) {
            self.next = Some(now + Duration::from_millis(50));
        }
    }
    pub fn take(&mut self, now: Instant) -> smallvec::SmallVec<[Delivery; 3]> {
        if self.next.is_none_or(|n| n > now) {
            return smallvec::SmallVec::new();
        }
        self.next = Some(
            now + if self.audio.is_some() {
                Duration::from_millis(50)
            } else {
                Duration::from_millis(250)
            },
        );
        let mut events = smallvec::SmallVec::new();
        if let Some(window) = self.audio.as_mut().and_then(Slot::take) {
            events.push(Delivery::Audio {
                revision: self.revision,
                body: window.body,
            });
        }
        if let Some(snapshot) = self.mpris.as_mut().and_then(Slot::take) {
            if self.subscribed("mpris") {
                events.push(Delivery::Event(p::EventIn::Mpris {
                    snapshot: snapshot.media.clone(),
                }));
            }
            if self.subscribed("mpris-v2") {
                events.push(Delivery::Event(p::EventIn::MprisV2 { snapshot }));
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn managed_permissions_deny_optional_events_by_default() {
        let mut m = Media::with_permissions(Some(super::super::selection::Permissions::default()));
        let r = m
            .apply(p::EventSubscription {
                revision: 1,
                kinds: vec!["pointer".into(), "audio".into(), "mpris-v2".into()],
            })
            .unwrap();
        assert!(r.kinds.is_empty());
        assert!(!m.pointer_allowed());
        assert!(m.deadline().is_none());
    }
    #[test]
    fn shared_snapshot_is_independently_consumed() {
        let latest = Arc::new(Mutex::new(None));
        let stop = Arc::new(Stop::new().unwrap());
        let feed = Arc::new(Feed {
            latest: latest.clone(),
            stop: stop.clone(),
        });
        let mut a = Slot {
            feed: feed.clone(),
            seen: 0,
        };
        let mut b = Slot { feed, seen: 0 };
        publish(&latest, 42);
        assert_eq!(a.take(), Some(42));
        assert_eq!(b.take(), Some(42));
        assert_eq!(a.take(), None);
        publish(&latest, 43);
        publish(&latest, 44);
        assert_eq!(a.take(), Some(44));
        assert_eq!(b.take(), Some(44));
        drop(a);
        assert!(!stop.stopped());
        drop(b);
        assert!(stop.stopped());
    }
    #[test]
    #[ignore = "requires explicitly authorized native sink-monitor capture"]
    fn native_shared_audio_monitor() {
        assert!(std::env::var_os("TYPHON_WALLPAPER_AUDIO_WORKER").is_some());
        let mut a = audio().unwrap();
        let mut b = audio().unwrap();
        assert!(Arc::ptr_eq(&a.feed, &b.feed));
        let until = Instant::now() + Duration::from_secs(5);
        let mut a_frames = 0;
        let mut b_frames = 0;
        while Instant::now() < until && (a_frames < 3 || b_frames < 3) {
            if let Some(w) = a.take() {
                let p::EventIn::AudioWindow { window: w } =
                    p::EventIn::decode(p::opcode::event_in::AUDIO_WINDOW, &w.body).unwrap()
                else {
                    unreachable!()
                };
                if w.frames == FRAMES as u32 {
                    assert_eq!(w.samples.len(), SAMPLES);
                    a_frames += 1;
                }
            }
            if let Some(w) = b.take() {
                let p::EventIn::AudioWindow { window: w } =
                    p::EventIn::decode(p::opcode::event_in::AUDIO_WINDOW, &w.body).unwrap()
                else {
                    unreachable!()
                };
                if w.frames == FRAMES as u32 {
                    assert_eq!(w.samples.len(), SAMPLES);
                    b_frames += 1;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            a_frames >= 3 && b_frames >= 3,
            "native capture did not produce windows"
        );
        let stop = a.feed.stop.clone();
        drop(a);
        assert!(!stop.stopped());
        drop(b);
        assert!(stop.stopped());
        eprintln!("NATIVE AUDIO: shared feed, A={a_frames} B={b_frames}, no PCM retained");
    }
    #[test]
    fn revisions_conflict_and_stale() {
        let mut m = Media::default();
        m.hidden = true;
        let sub = |revision, kinds: Vec<&str>| p::EventSubscription {
            revision,
            kinds: kinds.into_iter().map(str::to_owned).collect(),
        };
        use p::EventSubscriptionStatus as S;
        assert_eq!(m.apply(sub(1, vec!["pointer"])).unwrap().status, S::Applied);
        assert_eq!(
            m.apply(sub(1, vec!["audio"])).unwrap().status,
            S::RevisionConflict
        );
        assert_eq!(m.apply(sub(0, vec![])).unwrap().status, S::Invalid);
        assert_eq!(
            m.apply(sub(2, vec!["pointer", "mpris-v2"])).unwrap().status,
            S::Applied
        );
        assert_eq!(
            m.apply(sub(1, vec!["pointer"])).unwrap().status,
            S::StaleRevision
        );
        assert!(m.deadline().is_none());
    }
}
