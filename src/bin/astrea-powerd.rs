//! Turns the display off, suspends and shuts down the computer once nobody has
//! used it for the times chosen in Settings (`AstreaOS/typhon/power.json`).
//!
//! The compositor keeps the idle clock (`ext_idle_notifier_v1`, which already
//! honours apps playing video) and owns the panel (`display.power.set`); logind
//! does the rest. Game controllers, requests over D-Bus and GameMode, which the
//! compositor does not follow, are looked after here.
//!
//! It also runs game mode: the computer is set up for a game registered with
//! GameMode, or recognised in a fullscreen window, until it ends.
//!
//! The daemon sleeps between events and exits when every time is "never" and
//! game mode is off; Settings starts it again.

use std::ffi::CString;
use std::os::fd::{AsFd, AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use oblivion_one::astreactl::{client, discovery};
use oblivion_one::power_idle::controllers::Controllers;
use oblivion_one::power_idle::games::{GameSession, GameWatch, is_game};
use oblivion_one::power_idle::inhibit::Inhibitors;
use oblivion_one::power_idle::video_memory::{GameWindow, Reservation, release_leftovers};
use oblivion_one::power_idle::{
    Action, Config, Planner, SHUTDOWN_NOTICE, Stage, blocked_by_logind, config_path, load,
};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop, event_created_child,
};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
/// Awake and asleep clocks drifting apart by this much means the computer slept.
const SLEPT: Duration = Duration::from_secs(1);

#[derive(Default)]
struct State {
    planner: Planner,
    actions: Vec<Action>,
    /// The panel is off because of this daemon.
    display_off: bool,
    /// The open windows, while game mode is on.
    windows: Vec<Window>,
}

impl State {
    /// The applications of the fullscreen games.
    fn fullscreen_games(&mut self) -> Vec<String> {
        let mut games: Vec<String> = self
            .windows
            .iter_mut()
            .filter_map(|window| {
                (window.fullscreen && *window.game.get_or_insert_with(|| is_game(&window.app_id)))
                    .then(|| window.app_id.clone())
            })
            .collect();
        games.sort_unstable();
        games
    }

    fn forget_windows(&mut self) {
        for window in self.windows.drain(..) {
            window.handle.destroy();
        }
    }
}

struct Window {
    handle: ZwlrForeignToplevelHandleV1,
    app_id: String,
    fullscreen: bool,
    /// Looked up the first time the window is fullscreen.
    game: Option<bool>,
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            state.windows.push(Window {
                handle: toplevel,
                app_id: String::new(),
                fullscreen: false,
                game: None,
            });
        }
    }

    event_created_child!(State, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Event;
        let Some(index) = state
            .windows
            .iter()
            .position(|window| window.handle.id() == handle.id())
        else {
            // Game mode was turned off with events on their way.
            return;
        };
        match event {
            Event::AppId { app_id } => {
                state.windows[index].app_id = app_id;
                state.windows[index].game = None;
            }
            Event::State { state: states } => {
                let fullscreen =
                    (zwlr_foreign_toplevel_handle_v1::State::Fullscreen as u32).to_ne_bytes();
                state.windows[index].fullscreen =
                    states.chunks_exact(4).any(|one| one == fullscreen);
            }
            Event::Closed => {
                state.windows.swap_remove(index);
                handle.destroy();
            }
            _ => {}
        }
    }
}

/// Looks out for games and sets the computer up while there is one.
#[derive(Default)]
struct GameMode {
    watch: Option<GameWatch>,
    windows: Option<ZwlrForeignToplevelManagerV1>,
    registered: bool,
    session: Option<GameSession>,
    /// The fullscreen games `reservation` was made for; nothing if it has to
    /// be made again.
    reserved_for: Option<Vec<String>>,
    reservation: Option<Reservation>,
}

impl GameMode {
    fn start(state: &mut State, globals: &GlobalList, handle: &QueueHandle<State>) -> Self {
        // Any that was announced while game mode was being turned off.
        state.forget_windows();
        Self {
            watch: GameWatch::new()
                .inspect_err(|error| eprintln!("astrea-powerd: GameMode is not followed: {error}"))
                .ok(),
            windows: globals
                .bind(handle, 1..=3, ())
                .inspect_err(|error| eprintln!("astrea-powerd: windows are not followed: {error}"))
                .ok(),
            ..Self::default()
        }
    }

    fn wake_fd(&self) -> RawFd {
        self.watch.as_ref().map_or(-1, GameWatch::wake_fd)
    }

    fn registrations_changed(&mut self) {
        if let Some(playing) = self.watch.as_ref().and_then(GameWatch::playing) {
            self.registered = playing;
            self.reserved_for = None;
        }
    }

    fn update(&mut self, state: &mut State) {
        let games = state.fullscreen_games();
        let playing = self.registered || !games.is_empty();
        if playing != self.session.is_some() {
            eprintln!(
                "astrea-powerd: game mode {}",
                if playing { "on" } else { "off" }
            );
            self.session = playing.then(GameSession::start);
        }
        if !playing {
            self.reservation = None;
            self.reserved_for = None;
        } else if self.reserved_for.as_ref() != Some(&games) {
            // Dropped first: it lifts the limits the next one starts from.
            self.reservation = None;
            self.reservation = Reservation::start(&game_windows(&games));
            self.reserved_for = Some(games);
        }
        if let Some(reservation) = &mut self.reservation {
            reservation.check(Instant::now());
        }
    }

    fn next_check(&self) -> Option<Instant> {
        self.reservation.as_ref()?.next_check()
    }

    fn stop(self, state: &mut State) {
        if let Some(windows) = self.windows {
            windows.stop();
        }
        state.forget_windows();
    }
}

impl Dispatch<ExtIdleNotificationV1, Stage> for State {
    fn event(
        state: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        stage: &Stage,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => state.planner.idled(*stage, Instant::now()),
            ext_idle_notification_v1::Event::Resumed => {
                state.actions.extend(state.planner.resumed(*stage));
                // The activity that resumed the timer woke the panel as well.
                state.display_off &= *stage != Stage::DisplayOff;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ExtIdleNotifierV1);

/// The idle timers the compositor runs for the current policy.
struct Timers {
    notifier: ExtIdleNotifierV1,
    seat: wl_seat::WlSeat,
    active: Vec<(Stage, ExtIdleNotificationV1)>,
}

impl Timers {
    /// Replace every timer; they count again from now.
    fn arm(&mut self, config: &Config, state: &mut State, handle: &QueueHandle<State>) {
        for (stage, notification) in self.active.drain(..) {
            notification.destroy();
            state.actions.extend(state.planner.resumed(stage));
        }
        for stage in Stage::ALL {
            let minutes = config.minutes(stage);
            if minutes == 0 {
                continue;
            }
            let mut timeout = minute().saturating_mul(minutes);
            if stage == Stage::Shutdown {
                timeout = timeout.saturating_sub(SHUTDOWN_NOTICE);
            }
            let timeout = u32::try_from(timeout.as_millis())
                .unwrap_or(u32::MAX)
                .max(1);
            let notification = self
                .notifier
                .get_idle_notification(timeout, &self.seat, handle, stage);
            self.active.push((stage, notification));
        }
    }
}

/// One minute, or less to try the daemon out without waiting.
fn minute() -> Duration {
    static MINUTE: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *MINUTE.get_or_init(|| {
        std::env::var("ASTREA_POWERD_MINUTE_MS")
            .ok()
            .and_then(|value| value.parse().ok())
            .map_or(Duration::from_secs(60), Duration::from_millis)
    })
}

/// How long the computer has spent asleep since it started.
fn time_asleep() -> Duration {
    let read = |clock| {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `time` is a valid timespec for the call to fill in.
        unsafe { libc::clock_gettime(clock, &mut time) };
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    };
    read(libc::CLOCK_BOOTTIME).saturating_sub(read(libc::CLOCK_MONOTONIC))
}

fn output_of(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn run(program: &str, args: &[&str]) -> Result<(), String> {
    match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .status()
    {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("{program} {}: {status}", args.join(" "))),
        Err(error) => Err(format!("{program}: {error}")),
    }
}

/// Something is using the computer while nobody touches it. Sound keeps it
/// awake, as in macOS and Windows, but not the display.
fn held(stage: Stage, inhibitors: Option<&Inhibitors>) -> bool {
    if inhibitors.is_some_and(|inhibitors| inhibitors.hold(stage)) {
        return true;
    }
    let inhibited = output_of(
        "busctl",
        &[
            "get-property",
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "BlockInhibited",
        ],
    )
    .unwrap_or_default();
    // busctl prints `s "idle:sleep"`.
    let inhibited = inhibited.split('"').nth(1).unwrap_or_default();
    blocked_by_logind(stage, inhibited)
        || (stage != Stage::DisplayOff
            && output_of("pactl", &["list", "short", "sinks"])
                .is_some_and(|sinks| sinks.lines().any(|sink| sink.ends_with("RUNNING"))))
}

/// The windows of these applications that are fullscreen, with their processes.
fn game_windows(games: &[String]) -> Vec<GameWindow> {
    let listed = || {
        let socket = discovery::discover_socket(None, None).ok()?;
        client::request_value(&socket, "windows", serde_json::json!({}), REQUEST_TIMEOUT).ok()
    };
    let windows = if games.is_empty() { None } else { listed() };
    games
        .iter()
        .map(|app_id| GameWindow {
            app_id: app_id.clone(),
            pid: windows
                .as_ref()
                .and_then(|windows| windows.get("windows")?.as_array())
                .and_then(|windows| {
                    windows.iter().find(|window| {
                        window["appId"] == app_id.as_str() && window["fullscreen"] == true
                    })
                })
                .and_then(|window| u32::try_from(window["pid"].as_u64()?).ok()),
        })
        .collect()
}

fn turn_display(on: bool) -> Result<(), String> {
    let socket = discovery::discover_socket(None, None).map_err(|error| error.to_string())?;
    client::request_with_args(
        &socket,
        "display.power.set",
        serde_json::json!({"on": on}),
        REQUEST_TIMEOUT,
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

fn interface_is_portuguese() -> bool {
    let chosen = config_path()
        .and_then(|path| Some(path.parent()?.parent()?.join("system/settings.json")))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|settings| Some(settings.get("language")?.as_str()?.to_owned()))
        .filter(|language| !language.is_empty() && language != "system");
    chosen
        .or_else(|| {
            std::env::var("LC_ALL")
                .ok()
                .filter(|value| !value.is_empty())
        })
        .or_else(|| {
            std::env::var("LC_MESSAGES")
                .ok()
                .filter(|value| !value.is_empty())
        })
        .or_else(|| std::env::var("LANG").ok())
        .is_some_and(|language| language.starts_with("pt"))
}

/// Shows the shutdown notice; returns its id so it can be taken back.
fn show_shutdown_notice() -> Option<String> {
    let (title, body) = if interface_is_portuguese() {
        (
            "O computador vai desligar em 1 minuto",
            "Ninguém está usando. Mova o mouse ou aperte uma tecla para continuar.",
        )
    } else {
        (
            "The computer will shut down in 1 minute",
            "Nobody is using it. Move the mouse or press a key to keep it on.",
        )
    };
    let timeout = SHUTDOWN_NOTICE.as_millis().to_string();
    let args = [
        "--print-id",
        "--app-name=Astrea",
        "--icon=system-shutdown",
        "--urgency=critical",
        "--expire-time",
        &timeout,
        title,
        body,
    ];
    output_of("notify-send", &args)
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
}

fn withdraw_notice(id: &str) {
    let _ = output_of(
        "busctl",
        &[
            "--user",
            "call",
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "CloseNotification",
            "u",
            id,
        ],
    );
}

/// Held for the life of the process: one daemon per Wayland session.
fn acquire_instance_lock(display: &str) -> Option<std::fs::File> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    let name: String = display
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(runtime.join(format!("astrea-powerd-{name}.lock")))
        .ok()?;
    // SAFETY: the descriptor is owned by `file`, which outlives the call.
    (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(file)
}

/// Watches the directory: Settings replaces the file instead of editing it.
fn watch_config(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::fd::FromRawFd;
    let directory = path.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(directory)?;
    let directory = CString::new(directory.as_os_str().as_bytes())?;
    // SAFETY: plain syscalls; the descriptor is checked and then owned by the
    // returned file, and the path is NUL-terminated.
    unsafe {
        let fd = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let file = std::fs::File::from_raw_fd(fd);
        let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_DELETE;
        if libc::inotify_add_watch(fd, directory.as_ptr(), mask) < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(file)
    }
}

fn readable(fd: RawFd) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

fn main() {
    if let Err(error) = serve() {
        eprintln!("astrea-powerd: {error}");
        std::process::exit(1);
    }
}

fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let display = std::env::var("WAYLAND_DISPLAY").map_err(|_| "WAYLAND_DISPLAY is not set")?;
    let Some(_instance_lock) = acquire_instance_lock(&display) else {
        return Ok(());
    };
    release_leftovers();
    let path = config_path().ok_or("no home directory")?;
    // Watched before it is read, so that no change is missed.
    let watch = watch_config(&path)?;
    let mut config = load(&path)?;
    if !config.enabled() {
        return Ok(());
    }
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let handle = queue.handle();
    let mut state = State::default();
    let mut timers = Timers {
        notifier: globals.bind(&handle, 1..=2, ())?,
        seat: globals.bind(&handle, 1..=1, ())?,
        active: Vec::new(),
    };
    let mut inhibitors = None;
    let mut controllers = None;
    let mut game_mode = None;
    let mut applied = None;
    let mut controllers_read = Instant::now();
    let mut asleep = time_asleep();
    let mut notice: Option<String> = None;
    loop {
        if applied != Some(config) {
            applied = Some(config);
            timers.arm(&config, &mut state, &handle);
            if !config.has_idle_times() {
                inhibitors = None;
                controllers = None;
            } else if inhibitors.is_none() && controllers.is_none() {
                inhibitors = Inhibitors::serve()
                    .inspect_err(|error| eprintln!("astrea-powerd: no D-Bus requests: {error}"))
                    .ok();
                controllers = Controllers::new()
                    .inspect_err(|error| eprintln!("astrea-powerd: no controllers: {error}"))
                    .ok();
            }
            if !config.game_mode {
                if let Some(mode) = game_mode.take() {
                    GameMode::stop(mode, &mut state);
                }
            } else if game_mode.is_none() {
                game_mode = Some(GameMode::start(&mut state, &globals, &handle));
            }
        }
        queue.dispatch_pending(&mut state)?;
        let slept = time_asleep();
        if slept.saturating_sub(asleep) > SLEPT {
            // Waking up starts a new stretch of use.
            asleep = slept;
            timers.arm(&config, &mut state, &handle);
        }
        while let Some(action) = state.actions.pop().or_else(|| {
            state
                .planner
                .next_action(Instant::now(), |stage| held(stage, inhibitors.as_ref()))
        }) {
            eprintln!("astrea-powerd: {action:?}");
            let result = match action {
                Action::DisplayOff => turn_display(false)
                    .inspect(|()| state.display_off = true)
                    .inspect_err(|_| state.planner.display_off_failed(Instant::now())),
                Action::Suspend => run("systemctl", &["suspend"]),
                Action::Shutdown => run("systemctl", &["poweroff"]),
                Action::WarnShutdown => {
                    notice = show_shutdown_notice();
                    Ok(())
                }
                Action::WithdrawWarning => {
                    if let Some(id) = notice.take() {
                        withdraw_notice(&id);
                    }
                    Ok(())
                }
            };
            if let Err(error) = result {
                eprintln!("astrea-powerd: {error}");
            }
            // The user may be back already, before the next action is decided.
            connection.flush()?;
            queue.roundtrip(&mut state)?;
        }
        // After everything that may have read events, so that no game is missed.
        if let Some(mode) = &mut game_mode {
            mode.update(&mut state);
        }
        connection.flush()?;
        if !config.enabled() {
            return Ok(());
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        // While a game is played its controller is looked at now and then; it
        // is only followed closely when the user may be coming back.
        let waiting = state.display_off || state.planner.next_deadline().is_some();
        let pause = minute() / if waiting { 60 } else { 6 };
        let read_after = controllers_read + pause;
        let follow = read_after <= Instant::now();
        let recheck = controllers
            .as_ref()
            .filter(|controllers| !follow && !controllers.is_empty())
            .map(|_| read_after);
        let memory = game_mode.as_ref().and_then(GameMode::next_check);
        let deadline = [state.planner.next_deadline(), recheck, memory];
        let timeout = deadline.into_iter().flatten().min().map_or(-1, |deadline| {
            let wait = deadline.saturating_duration_since(Instant::now());
            i32::try_from(wait.as_millis()).map_or(i32::MAX, |ms| ms.saturating_add(1))
        });
        // poll(2) skips negative descriptors, which keeps the positions fixed.
        let mut fds = vec![
            readable(guard.connection_fd().as_raw_fd()),
            readable(watch.as_fd().as_raw_fd()),
            readable(inhibitors.as_ref().map_or(-1, Inhibitors::wake_fd)),
            readable(controllers.as_ref().map_or(-1, Controllers::watch_fd)),
            readable(game_mode.as_ref().map_or(-1, GameMode::wake_fd)),
        ];
        let first_controller = fds.len();
        if follow && let Some(controllers) = &controllers {
            fds.extend(controllers.device_fds().map(readable));
        }
        // SAFETY: `fds` is a valid array of that many pollfd for the call.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if ready < 0 {
            // Interrupted: the results are not meaningful.
            continue;
        }
        if fds[0].revents != 0 {
            if guard.read().is_err() {
                // The session ended.
                return Ok(());
            }
        } else {
            drop(guard);
        }
        if fds[1].revents != 0 {
            let mut buffer = [0u8; 4096];
            while std::io::Read::read(&mut &watch, &mut buffer).is_ok_and(|read| read > 0) {}
            match load(&path) {
                Ok(next) => config = next,
                Err(error) => eprintln!("astrea-powerd: {}: {error}", path.display()),
            }
        }
        if fds[4].revents != 0
            && let Some(mode) = &mut game_mode
        {
            mode.registrations_changed();
        }
        let mut activity =
            fds[2].revents != 0 && inhibitors.as_ref().is_some_and(Inhibitors::take_activity);
        if let Some(controllers) = &mut controllers {
            if fds[first_controller..].iter().any(|fd| fd.revents != 0) {
                controllers_read = Instant::now();
                if controllers.used() {
                    activity = true;
                    if std::mem::take(&mut state.display_off)
                        && let Err(error) = turn_display(true)
                    {
                        eprintln!("astrea-powerd: {error}");
                    }
                }
            }
            if fds[3].revents != 0 {
                controllers.rescan();
            }
        }
        if activity {
            timers.arm(&config, &mut state, &handle);
        }
    }
}
