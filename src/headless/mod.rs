//! Isolated Typhon instance with its own Wayland socket, offscreen
//! composition, input injection and screenshots over a Unix control socket.

mod agent;
mod control;
mod environment;
mod gpu;
mod protocol;
mod screenshot;
mod sunshine_input;
mod typhon_control;
mod viewer;

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    io::{self, Write},
    os::fd::{AsRawFd, RawFd},
    path::{Path, PathBuf},
    process::Child,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use oblivion_one::{
    agent_keys::{self as keys, KeyCombo, ascii_key, parse_key_combo},
    control::ControlCommand,
    compositor::{
        AstreaShortcutPhase, KeyboardConfig, OwnCompositorServer, PresentationClock,
        RenderableSurface, WindowId,
    },
    control_snapshots::{KeyboardConfigurationPersistence, KeyboardConfigurationSource},
};
use serde_json::{Value, json};
use wayland_server::Resource;

pub use agent::{AgentOptions, parse_agent_args, run_agent};

use control::{ControlServer, Reply};
use environment::AgentEnvironment;
use protocol::{
    DEFAULT_SIZE, DEFAULT_SOCKET_NAME, Request, error_response, parse_request, parse_size,
};
use screenshot::Screenshotter;

type AppResult<T> = Result<T, Box<dyn std::error::Error>>;

const REFRESH_HZ: u32 = 60;
/// How long an agent command pumps so the window can react.
const AGENT_REACT_NS: u64 = 600_000_000;
const FRAME_INTERVAL_NS: u64 = 1_000_000_000 / REFRESH_HZ as u64;
/// Frame clock while nothing is mapped: clients still get their first
/// callbacks, but an empty instance stops waking 60 times a second.
const IDLE_FRAME_INTERVAL_NS: u64 = 250_000_000;
/// A screenshot waits for this long without any surface commit...
const SETTLE_QUIET_NS: u64 = 150_000_000;
/// ...but never longer than this (animations, video, blinking carets).
const SETTLE_MAX_NS: u64 = 2_000_000_000;
/// Shell launch requests served per loop turn; the rest wait one turn.
const MAX_SHELL_LAUNCHES_PER_TURN: usize = 8;
/// Longest a screenshot waits for a freshly started shell's first surface.
const SHELL_STARTUP_NS: u64 = 10_000_000_000;
/// How long clients get to exit on SIGTERM before SIGKILL at shutdown.
const CHILD_GRACE_NS: u64 = 1_500_000_000;
const CLICK_GAP: Duration = Duration::from_millis(30);
const MAX_CLICK_COUNT: u32 = 10;

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadlessOptions {
    pub socket: String,
    pub size: (u32, u32),
    pub control: Option<PathBuf>,
    pub render_node: Option<PathBuf>,
    pub sunshine_input: bool,
    pub shell: ShellChoice,
}

/// Which desktop shell the instance starts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ShellChoice {
    /// Eclipse's `astrea-shell` when it can be found, else none.
    #[default]
    Auto,
    None,
    Command(String),
}

const ECLIPSE_SHELL_FALLBACK: &str = "GitHub/Eclipse/build/release/Shell/astrea-shell";

impl ShellChoice {
    /// The shell argv: an explicit command runs through `sh -c`; `Auto`
    /// follows the session's `OBLIVION_ONE_SHELL_COMMAND`, then `astrea-shell`
    /// on PATH, then the Eclipse release build in the home directory.
    fn argv(&self) -> Option<Vec<String>> {
        let shell_command = |command: &str| {
            let command = command.trim();
            (!command.is_empty())
                .then(|| vec!["sh".to_string(), "-c".to_string(), command.to_string()])
        };
        match self {
            Self::None => None,
            Self::Command(command) => shell_command(command),
            Self::Auto => std::env::var("OBLIVION_ONE_SHELL_COMMAND")
                .ok()
                .and_then(|command| shell_command(&command))
                .or_else(|| {
                    let path = std::env::var_os("PATH")?;
                    std::env::split_paths(&path)
                        .map(|dir| dir.join("astrea-shell"))
                        .find(|candidate| candidate.is_file())
                        .map(|candidate| vec![candidate.display().to_string()])
                })
                .or_else(|| {
                    let candidate =
                        PathBuf::from(std::env::var_os("HOME")?).join(ECLIPSE_SHELL_FALLBACK);
                    candidate
                        .is_file()
                        .then(|| vec![candidate.display().to_string()])
                }),
        }
    }
}

impl Default for HeadlessOptions {
    fn default() -> Self {
        Self {
            socket: DEFAULT_SOCKET_NAME.to_string(),
            size: DEFAULT_SIZE,
            control: None,
            render_node: None,
            sunshine_input: false,
            shell: ShellChoice::Auto,
        }
    }
}

pub fn parse_headless_args(args: &[String]) -> Result<HeadlessOptions, io::Error> {
    let mut options = HeadlessOptions::default();
    let mut index = 0;
    while index < args.len() {
        let (name, inline) = split_inline(&args[index]);
        match name {
            "--socket" => options.socket = next_value(args, &mut index, inline, name)?,
            "--size" => {
                let text = next_value(args, &mut index, inline, name)?;
                options.size = parse_size(&text).map_err(invalid)?;
            }
            "--control" => {
                options.control = Some(PathBuf::from(next_value(args, &mut index, inline, name)?));
            }
            "--render-node" => {
                options.render_node =
                    Some(PathBuf::from(next_value(args, &mut index, inline, name)?));
            }
            "--sunshine-input" => options.sunshine_input = true,
            "--no-shell" => options.shell = ShellChoice::None,
            "--shell" => {
                options.shell = ShellChoice::Command(next_value(args, &mut index, inline, name)?);
            }
            other => return Err(invalid(format!("unknown headless option `{other}`"))),
        }
        index += 1;
    }
    Ok(options)
}

pub fn run_headless(options: HeadlessOptions) -> AppResult<()> {
    if options.sunshine_input && options.render_node.is_none() {
        return Err(invalid("--sunshine-input requires --render-node").into());
    }
    let control_path = match options.control.clone() {
        Some(path) => path,
        None => protocol::default_control_path(&options.socket)?,
    };
    let (width, height) = options.size;
    let real_runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or("XDG_RUNTIME_DIR is not set")?;
    // Before the compositor exists: it binds its socket and writes the shell
    // capability under whatever XDG_RUNTIME_DIR says, and the user's live
    // session owns the real one.
    let mut environment = AgentEnvironment::prepare(&real_runtime, &options.socket)?;
    environment.enter();
    install_shutdown_handlers();

    let mut server = if options.sunshine_input {
        OwnCompositorServer::bind_with_capabilities(
            options.socket.clone(),
            false,
            oblivion_one::compositor::InputProtocolCapabilities::native_libinput(),
            oblivion_one::compositor::SelectionProtocolCapabilities::core_clipboard(),
            oblivion_one::compositor::RendererProtocolCapabilities::unsupported(),
        )?
    } else {
        OwnCompositorServer::bind_cpu_composition(options.socket.clone())?
    };
    server.set_output_size(width, height);
    server.set_output_refresh_hz(REFRESH_HZ);
    server.set_presentation_clock(PresentationClock::Monotonic);
    // An isolated instance has no user to ask.
    server.agent_allow_all();
    let gpu = options
        .render_node
        .as_deref()
        .map(|node| gpu::GpuSession::new(node, options.size, &mut server))
        .transpose()?;
    server
        .initialize_keyboard_state_with_config(
            // `type` maps characters onto US key positions, so the agent
            // seat is US whatever the user's own layout is.
            KeyboardConfig {
                layout: "us".to_string(),
                variant: None,
                ..KeyboardConfig::default()
            },
            KeyboardConfigurationSource::Default,
            KeyboardConfigurationPersistence::Missing,
            false,
        )
        .map_err(|error| io::Error::other(format!("keyboard init: {error:?}")))?;

    let mut control = ControlServer::bind(&control_path)?;
    // Settings and other Eclipse clients find the compositor through this.
    let typhon_control = typhon_control::bind(environment.runtime(), &options.socket)?;
    let mut session = HeadlessSession {
        server,
        socket: options.socket.clone(),
        size: options.size,
        pointer: (0.0, 0.0),
        screenshots: Screenshotter::default(),
        next_frame_ns: monotonic_ns(),
        environment,
        typhon_control,
        gpu,
        sunshine_input: options
            .sunshine_input
            .then(sunshine_input::SunshineInput::default),
        children: Vec::new(),
        shell_startup_deadline_ns: None,
        frame_cache: None,
    };
    let shell = options.shell.argv();

    println!(
        "headless: WAYLAND_DISPLAY={} XDG_RUNTIME_DIR={} control={} size={width}x{height} log={}",
        options.socket,
        session.environment.runtime().display(),
        control_path.display(),
        session.environment.log().display()
    );
    if let Some(argv) = shell {
        match session.spawn(&argv) {
            Ok(pid) => {
                // The shell and its descendants (launch bridges, Spotlight)
                // may use the Astrea shell-control protocols.
                session.server.authorize_astrea_shell_pid(pid);
                session.shell_startup_deadline_ns = Some(monotonic_ns() + SHELL_STARTUP_NS);
                println!("headless: shell pid={pid}: {}", argv.join(" "));
            }
            Err(error) => eprintln!("headless: shell did not start: {error}"),
        }
    }
    io::stdout().flush()?;

    let result = (|| {
        while !SHUTDOWN.load(Ordering::SeqCst) {
            let ready = session.pump(&control.poll_fds())?;
            control.service(&ready, &mut |line| session.handle_line(line));
            session.serve_shell_launches();
            session.reap_children();
        }
        Ok(())
    })();
    session.terminate_children();
    // Dropping `control` removes the control socket file.
    result
}

/// Polls the Wayland fds and the control fds. Returns the fds with events.
fn poll_ready(
    server: &OwnCompositorServer,
    extra_fds: &[RawFd],
    timeout_ms: libc::c_int,
) -> io::Result<Vec<RawFd>> {
    let mut fds = vec![server.client_dispatch_fd().as_raw_fd()];
    if let Some(fd)=server.listener_fd(){fds.push(fd.as_raw_fd());}
    fds.extend_from_slice(extra_fds);
    let mut pollfds: Vec<libc::pollfd> = fds
        .iter()
        .map(|&fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    // SAFETY: `pollfds` is a valid, exclusively borrowed slice for the call.
    let result = unsafe {
        libc::poll(
            pollfds.as_mut_ptr(),
            pollfds.len() as libc::nfds_t,
            timeout_ms,
        )
    };
    if result < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
        return Ok(Vec::new());
    }
    Ok(pollfds
        .iter()
        .filter(|pollfd| pollfd.revents != 0)
        .map(|pollfd| pollfd.fd)
        .collect())
}

struct HeadlessSession {
    server: OwnCompositorServer,
    socket: String,
    size: (u32, u32),
    pointer: (f64, f64),
    screenshots: Screenshotter,
    next_frame_ns: u64,
    environment: AgentEnvironment,
    /// Served on every loop turn, including the inner ones that agent
    /// commands run while they wait for the desktop to settle.
    typhon_control: ControlServer,
    gpu: Option<gpu::GpuSession>,
    sunshine_input: Option<sunshine_input::SunshineInput>,
    children: Vec<Child>,
    /// Set while the shell has not mapped anything yet: a screenshot taken
    /// right after an auto-start waits for the desktop instead of
    /// capturing an empty frame.
    shell_startup_deadline_ns: Option<u64>,
    frame_cache: Option<FrameCache>,
}

/// Last viewer frame, reused while nothing visible changed.
struct FrameCache {
    signature: u64,
    serial: u64,
    size: (u32, u32),
    bytes: Vec<u8>,
}

impl HeadlessSession {
    /// Starts a client of this instance in its private environment.
    fn spawn(&mut self, argv: &[String]) -> io::Result<u32> {
        let child = self
            .environment
            .command(&self.socket, argv, self.gpu.is_some())?
            .spawn()?;
        let pid = child.id();
        self.children.push(child);
        Ok(pid)
    }

    /// Starts the apps the shell asked for (Dock, Spotlight, launch bridge)
    /// inside this instance, like the native runtime's launch broker does.
    fn serve_shell_launches(&mut self) {
        if !self.server.has_pending_process_launches() {
            return;
        }
        let (launches, _backlog) = self
            .server
            .take_pending_process_launches(MAX_SHELL_LAUNCHES_PER_TURN);
        for launch in launches {
            if !launch.request.is_alive() {
                continue;
            }
            match self.spawn(&launch.argv) {
                Ok(pid) => launch.request.accepted(pid),
                Err(error) => launch.request.failed(5, format!("spawn failed: {error}")),
            }
        }
    }

    fn reap_children(&mut self) {
        self.children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    /// SIGTERM every client process group, then SIGKILL what is left after a
    /// grace period. Clients run in their own groups, so this also reaches
    /// helpers they started.
    fn terminate_children(&mut self) {
        let signal_all = |children: &[Child], signal| {
            for child in children {
                // SAFETY: plain kill(2) on a process group we created.
                unsafe { libc::kill(-(child.id() as libc::pid_t), signal) };
            }
        };
        signal_all(&self.children, libc::SIGTERM);
        let deadline = monotonic_ns() + CHILD_GRACE_NS;
        while monotonic_ns() < deadline {
            self.reap_children();
            if self.children.is_empty() {
                return;
            }
            // Keep dispatching: clients often roundtrip while shutting down.
            let _ = self.pump(&[]);
        }
        signal_all(&self.children, libc::SIGKILL);
        for child in &mut self.children {
            let _ = child.wait();
        }
        self.children.clear();
    }

    /// One loop turn: waits for Wayland work, `extra_fds` or the next frame
    /// deadline, dispatches clients and presents the offscreen frame.
    /// Returns the ready fds so the caller can serve its own.
    fn pump(&mut self, extra_fds: &[RawFd]) -> AppResult<Vec<RawFd>> {
        let now = monotonic_ns();
        let mut timeout_ns = self.next_frame_ns.saturating_sub(now);
        if let Some(deadline) = self.server.next_surface_pacing_deadline_ns() {
            timeout_ns = timeout_ns.min(deadline.saturating_sub(now));
        }
        if let Some(deadline) = self.server.service_idle_notifications(Instant::now()) {
            let wait = deadline.saturating_duration_since(Instant::now());
            timeout_ns = timeout_ns.min(u64::try_from(wait.as_nanos()).unwrap_or(u64::MAX));
        }
        let timeout_ms = timeout_ns.div_ceil(1_000_000).clamp(1, 1_000) as libc::c_int;
        let mut fds = extra_fds.to_vec();
        fds.extend(self.typhon_control.poll_fds());
        let ready = if let Some(input) = &mut self.sunshine_input {
            input.refresh(now);
            fds.extend(input.fds());
            poll_ready(
                &self.server,
                &fds,
                timeout_ms.min(input.scan_timeout_ms(now)),
            )?
        } else {
            poll_ready(&self.server, &fds, timeout_ms)?
        };
        let size = self.size;
        let server = &mut self.server;
        self.typhon_control.service(&ready, &mut |line| {
            typhon_control::handle(line, size, REFRESH_HZ, |id, args| {
                server.dispatch_windows_rouse_control(id, args, monotonic_ns())
            })
        });

        self.server.tick()?;
        self.server.progress_surface_pacing(monotonic_ns())?;
        if let (Some(input), Some(gpu)) = (&mut self.sunshine_input, &mut self.gpu) {
            gpu.settle_pointer(&mut self.server, &mut self.pointer)?;
            input.dispatch(&ready, &mut self.server, gpu, &mut self.pointer, self.size);
        }

        let now = monotonic_ns();
        let mapped = !self.server.renderable_surfaces().is_empty();
        let capture_pending = self.gpu.is_some()
            && (self.server.has_pending_gpu_screencopy()
                || self.server.has_pending_screen_capture());
        let active = mapped || capture_pending;
        if now >= self.next_frame_ns {
            // Interactive moves and resizes are applied per frame, as the
            // native loop does at render admission.
            self.server.service_resize_stall(Instant::now());
            self.server
                .flush_pending_interactive_visual_state_for_render_admission(false);
            if let Some(gpu) = &mut self.gpu {
                gpu.present(&mut self.server, self.pointer)?;
            }
            self.server.finish_frame();
            let interval = if active {
                FRAME_INTERVAL_NS
            } else {
                IDLE_FRAME_INTERVAL_NS
            };
            self.next_frame_ns = next_frame_after(self.next_frame_ns, now, interval);
        } else if active {
            // A new window or capture brings the idle output to full rate.
            self.next_frame_ns = self.next_frame_ns.min(now + FRAME_INTERVAL_NS);
        }
        Ok(ready)
    }

    /// Runs the instance until no surface has committed for `SETTLE_QUIET_NS`
    /// (bounded by `SETTLE_MAX_NS`), so a screenshot taken right after input
    /// shows the clients' reaction instead of their previous frame.
    fn settle(&mut self) -> Result<bool, String> {
        let mut start = monotonic_ns();
        let mut signature = scene_signature(self.server.renderable_surfaces());
        let mut quiet_since = start;
        loop {
            let now = monotonic_ns();
            if let Some(deadline) = self.shell_startup_deadline_ns {
                if !self.server.renderable_surfaces().is_empty() || now >= deadline {
                    // The settle budget starts once the desktop exists.
                    self.shell_startup_deadline_ns = None;
                    start = now;
                } else {
                    self.pump(&[]).map_err(|error| error.to_string())?;
                    quiet_since = monotonic_ns();
                    continue;
                }
            }
            if now.saturating_sub(quiet_since) >= SETTLE_QUIET_NS {
                return Ok(true);
            }
            if now.saturating_sub(start) >= SETTLE_MAX_NS {
                return Ok(false);
            }
            self.pump(&[]).map_err(|error| error.to_string())?;
            let next = scene_signature(self.server.renderable_surfaces());
            if next != signature {
                signature = next;
                quiet_since = monotonic_ns();
            }
        }
    }

    fn handle_line(&mut self, line: &str) -> Reply {
        match parse_request(line) {
            Ok(Request::Frame {
                max_width,
                max_height,
                since,
            }) => self
                .frame((max_width, max_height), since)
                .unwrap_or_else(|message| error_response(message).into()),
            Ok(request) => self.execute(request).unwrap_or_else(error_response).into(),
            Err(message) => error_response(message).into(),
        }
    }

    /// A viewer frame. Composition only runs when the scene, the agent
    /// pointer or the requested size changed since the cached frame.
    fn frame(&mut self, max: (u32, u32), since: u64) -> Result<Reply, String> {
        if max.0 == 0
            || max.1 == 0
            || max.0 > protocol::MAX_DIMENSION
            || max.1 > protocol::MAX_DIMENSION
        {
            return Err("frame size out of range".to_string());
        }
        let size = screenshot::fit_size(self.size, max);
        let signature = {
            let mut hasher = DefaultHasher::new();
            scene_signature(self.server.renderable_surfaces()).hash(&mut hasher);
            (self.pointer.0.to_bits(), self.pointer.1.to_bits(), size).hash(&mut hasher);
            hasher.finish()
        };
        let cached = self
            .frame_cache
            .as_ref()
            .is_some_and(|cache| cache.signature == signature);
        if !cached {
            let argb;
            let source = if let Some(gpu) = &mut self.gpu {
                let rgba = gpu
                    .capture_output(&self.server, self.pointer, false)
                    .map_err(|error| error.to_string())?;
                argb = rgba
                    .chunks_exact(4)
                    .map(|pixel| u32::from_be_bytes([pixel[3], pixel[0], pixel[1], pixel[2]]))
                    .collect::<Vec<_>>();
                &argb
            } else {
                self.screenshots
                    .compose(&self.server, self.size.0, self.size.1)
            };
            let mut bytes = screenshot::scale_to_xrgb(source, self.size, size);
            let scale = f64::from(size.0) / f64::from(self.size.0.max(1));
            screenshot::draw_cursor(
                &mut bytes,
                size,
                (self.pointer.0 * scale).round() as i64,
                (self.pointer.1 * scale).round() as i64,
            );
            let serial = self
                .frame_cache
                .as_ref()
                .map_or(1, |cache| cache.serial + 1);
            self.frame_cache = Some(FrameCache {
                signature,
                serial,
                size,
                bytes,
            });
        }
        let cache = self.frame_cache.as_ref().expect("frame cache filled above");
        if cache.serial == since {
            return Ok(json!({"ok": true, "serial": cache.serial, "unchanged": true}).into());
        }
        Ok(Reply {
            value: json!({
                "ok": true,
                "serial": cache.serial,
                "width": cache.size.0,
                "height": cache.size.1,
                "bytes": cache.bytes.len(),
            }),
            payload: Some(cache.bytes.clone()),
        })
    }

    fn execute(&mut self, request: Request) -> Result<Value, String> {
        match request {
            Request::Move { x, y } => {
                self.server.notify_user_activity();
                self.move_pointer(x, y);
                Ok(self.pointer_response())
            }
            Request::Button { button, pressed } => {
                self.server.notify_user_activity();
                self.server
                    .send_pointer_button(button.evdev_code(), pressed);
                Ok(json!({"ok": true}))
            }
            Request::Click {
                x,
                y,
                button,
                count,
            } => {
                if count == 0 || count > MAX_CLICK_COUNT {
                    return Err(format!("count must be between 1 and {MAX_CLICK_COUNT}"));
                }
                self.server.notify_user_activity();
                self.move_pointer(x, y);
                for index in 0..count {
                    self.server.send_pointer_button(button.evdev_code(), true);
                    self.server.send_pointer_button(button.evdev_code(), false);
                    if index + 1 < count {
                        thread::sleep(CLICK_GAP);
                    }
                }
                Ok(self.pointer_response())
            }
            Request::Scroll { dx, dy } => {
                self.server.notify_user_activity();
                self.server.send_pointer_axis(dx, dy);
                Ok(json!({"ok": true}))
            }
            Request::Key { keys } => {
                self.server.notify_user_activity();
                let combo = parse_key_combo(&keys)?;
                self.press_combo(&combo);
                Ok(json!({"ok": true}))
            }
            Request::Type { text } => {
                self.server.notify_user_activity();
                self.type_text(&text)?;
                Ok(json!({"ok": true}))
            }
            Request::Screenshot { path, settle } => {
                let path = Path::new(&path);
                if !path.is_absolute() {
                    return Err("screenshot path must be absolute".to_string());
                }
                let settled = if settle { self.settle()? } else { true };
                let (width, height) = self.size;
                if let Some(gpu) = &mut self.gpu {
                    let rgba = gpu
                        .capture_output(&self.server, self.pointer, false)
                        .map_err(|error| error.to_string())?;
                    screenshot::write_png(path, width, height, &rgba)?;
                } else {
                    self.screenshots
                        .capture(&self.server, width, height, path)?;
                }
                Ok(json!({
                    "ok": true,
                    "path": path.display().to_string(),
                    "width": width,
                    "height": height,
                    "settled": settled,
                }))
            }
            Request::Shortcut { namespace, name } => {
                let mut dispatched = 0;
                for phase in [AstreaShortcutPhase::Pressed, AstreaShortcutPhase::Released] {
                    let timestamp = (monotonic_ns() / 1_000_000) as u32;
                    dispatched += self
                        .server
                        .emit_astrea_shortcut(&namespace, &name, phase, timestamp);
                }
                if dispatched == 0 {
                    return Err(format!("no client registered shortcut {namespace}/{name}"));
                }
                Ok(json!({"ok": true}))
            }
            Request::Run { argv } => {
                let pid = self
                    .spawn(&argv)
                    .map_err(|error| format!("cannot start {argv:?}: {error}"))?;
                Ok(json!({
                    "ok": true,
                    "pid": pid,
                    "log": self.environment.log().display().to_string(),
                }))
            }
            Request::Agent { command, args } => {
                let command = ControlCommand::parse(&command)
                    .filter(|command| command.is_agent())
                    .ok_or_else(|| format!("unknown agent command `{command}`"))?;
                let response =
                    self.server
                        .dispatch_agent_control(1, command, args, monotonic_ns());
                if let Some(error) = response.error {
                    return Err(error.message);
                }
                // Let the window react before the caller looks at it.
                self.pump_for(AGENT_REACT_NS)?;
                let mut value = response.result.unwrap_or_else(|| json!({}));
                value["ok"] = json!(true);
                Ok(value)
            }
            Request::WindowShot { window, path } => {
                let window = parse_window(window)?;
                let path = Path::new(&path);
                if !path.is_absolute() {
                    return Err("screenshot path must be absolute".to_string());
                }
                let wake = self.server.dispatch_agent_control(
                    1,
                    ControlCommand::AgentCapture,
                    json!({"window": window.get()}),
                    monotonic_ns(),
                );
                if let Some(error) = wake.error {
                    return Err(error.message);
                }
                self.pump_for(AGENT_REACT_NS)?;
                let image = self.server.agent_window_image(window)?;
                screenshot::write_window_png(&image, path)?;
                Ok(json!({
                    "ok": true,
                    "path": path.display().to_string(),
                    "width": image.width,
                    "height": image.height,
                }))
            }
            Request::Minimize { window } => {
                let window = parse_window(window)?;
                if !self.server.agent_minimize_window(window) {
                    return Err("window cannot be minimized".to_string());
                }
                Ok(json!({"ok": true}))
            }
            Request::Shutdown => {
                SHUTDOWN.store(true, Ordering::SeqCst);
                Ok(json!({"ok": true}))
            }
            Request::Frame { .. } => Err("frame is served by handle_line".to_string()),
            Request::Info => Ok(json!({
                "ok": true,
                "socket": self.socket,
                "width": self.size.0,
                "height": self.size.1,
                "pointer": {"x": self.pointer.0, "y": self.pointer.1},
                "surfaces": self.server.renderable_surfaces().len(),
                "children": self.children.iter().map(Child::id).collect::<Vec<_>>(),
                "runtime_dir": self.environment.runtime().display().to_string(),
            })),
        }
    }

    fn pump_for(&mut self, duration_ns: u64) -> Result<(), String> {
        let end = monotonic_ns() + duration_ns;
        while monotonic_ns() < end {
            self.pump(&[]).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn move_pointer(&mut self, x: f64, y: f64) {
        let max_x = f64::from(self.size.0.saturating_sub(1));
        let max_y = f64::from(self.size.1.saturating_sub(1));
        self.pointer = (x.clamp(0.0, max_x), y.clamp(0.0, max_y));
        self.server
            .send_pointer_motion(self.pointer.0, self.pointer.1);
    }

    fn pointer_response(&self) -> Value {
        json!({"ok": true, "x": self.pointer.0, "y": self.pointer.1})
    }

    fn press_combo(&mut self, combo: &KeyCombo) {
        for &modifier in &combo.modifiers {
            self.server.send_keyboard_key(modifier, true);
        }
        self.server.send_keyboard_key(combo.key, true);
        self.server.send_keyboard_key(combo.key, false);
        for &modifier in combo.modifiers.iter().rev() {
            self.server.send_keyboard_key(modifier, false);
        }
    }

    fn type_text(&mut self, text: &str) -> Result<(), String> {
        // Validate everything first so a bad character types nothing.
        let mut steps = Vec::with_capacity(text.len());
        for ch in text.chars() {
            let step = ascii_key(ch).ok_or_else(|| {
                format!("cannot type {ch:?}: only printable US-ASCII, tab and newline")
            })?;
            steps.push(step);
        }
        for (code, shift) in steps {
            if shift {
                self.server.send_keyboard_key(keys::KEY_LEFTSHIFT, true);
            }
            self.server.send_keyboard_key(code, true);
            self.server.send_keyboard_key(code, false);
            if shift {
                self.server.send_keyboard_key(keys::KEY_LEFTSHIFT, false);
            }
        }
        Ok(())
    }
}

fn parse_window(raw: u64) -> Result<WindowId, String> {
    WindowId::from_raw(raw).ok_or_else(|| "window id must not be zero".to_string())
}

/// Identity of everything the CPU compositor would draw: a change in any
/// surface's commit, placement or size changes the signature.
fn scene_signature(surfaces: &[RenderableSurface]) -> u64 {
    let mut hasher = DefaultHasher::new();
    surfaces.len().hash(&mut hasher);
    for surface in surfaces {
        (
            surface.surface_id,
            surface.x,
            surface.y,
            surface.width,
            surface.height,
            surface.generation,
            surface.commit_sequence,
        )
            .hash(&mut hasher);
    }
    hasher.finish()
}

/// Keeps the frame grid when on time; restarts it from `now` after a stall.
fn next_frame_after(previous: u64, now: u64, interval: u64) -> u64 {
    if previous + interval > now {
        previous + interval
    } else {
        now + interval
    }
}

fn monotonic_ns() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a valid out-pointer for clock_gettime.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    (time.tv_sec as u64) * 1_000_000_000 + time.tv_nsec as u64
}

extern "C" fn on_shutdown_signal(_signal: libc::c_int) {
    SHUTDOWN.store(true, Ordering::SeqCst);
}

fn install_shutdown_handlers() {
    let handler = on_shutdown_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only stores to an AtomicBool, which is async-signal-safe.
    unsafe {
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

/// Splits `--name=value` into (`--name`, Some(`value`)); other args pass through.
fn split_inline(arg: &str) -> (&str, Option<String>) {
    match arg.split_once('=') {
        Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
        _ => (arg, None),
    }
}

/// Takes the option value: inline `=value`, else the next argument.
/// On return `index` points at the value's last consumed argument.
fn next_value(
    args: &[String],
    index: &mut usize,
    inline: Option<String>,
    name: &str,
) -> Result<String, io::Error> {
    if let Some(value) = inline {
        return Ok(value);
    }
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| invalid(format!("{name} needs a value")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn headless_args_default_to_agent_socket_and_1080p() {
        let options = parse_headless_args(&[]).expect("defaults");
        assert_eq!(options.socket, "oblivion-one-agent");
        assert_eq!(options.size, (1920, 1080));
        assert_eq!(options.control, None);
    }

    #[test]
    fn headless_args_accept_separate_and_inline_values() {
        let options = parse_headless_args(&strings(&[
            "--socket",
            "test-sock",
            "--size=1280x720",
            "--control",
            "/run/user/1000/x.sock",
        ]))
        .expect("options");
        assert_eq!(options.socket, "test-sock");
        assert_eq!(options.size, (1280, 720));
        assert_eq!(
            options.control,
            Some(PathBuf::from("/run/user/1000/x.sock"))
        );
    }

    #[test]
    fn headless_args_reject_unknown_and_missing_values() {
        assert!(parse_headless_args(&strings(&["--bogus"])).is_err());
        assert!(parse_headless_args(&strings(&["--socket"])).is_err());
        assert!(parse_headless_args(&strings(&["--size", "wide"])).is_err());
    }

    #[test]
    fn headless_split_inline_only_splits_long_flags() {
        assert_eq!(split_inline("--size=1x2"), ("--size", Some("1x2".into())));
        assert_eq!(split_inline("a=b"), ("a=b", None));
    }

    #[test]
    fn headless_monotonic_clock_advances() {
        let first = monotonic_ns();
        let second = monotonic_ns();
        assert!(second >= first);
        assert!(first > 0);
    }

    #[test]
    fn headless_frame_grid_keeps_phase_and_recovers_from_stalls() {
        assert_eq!(next_frame_after(100, 105, 10), 110);
        assert_eq!(next_frame_after(100, 150, 10), 160);
    }

    #[test]
    fn headless_frame_interval_is_sixty_hertz() {
        assert_eq!(FRAME_INTERVAL_NS, 16_666_666);
    }
}
