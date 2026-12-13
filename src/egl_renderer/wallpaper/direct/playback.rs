//! Isolated Pulse-compatible playback graph. The renderer never receives
//! the host Pulse/PipeWire socket. Only the private graph's own audio is
//! forwarded to the host sink by a trusted native playback tunnel.
use std::{
    fs, io,
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const CORE: &str = r#"
context.properties = { core.daemon = true core.name = pipewire-0 support.dbus = false }
context.spa-libs = { audio.convert.* = audioconvert/libspa-audioconvert support.* = support/libspa-support }
context.modules = [
 { name = libpipewire-module-protocol-native }
 { name = libpipewire-module-client-node }
 { name = libpipewire-module-client-device }
 { name = libpipewire-module-access args = { access.socket = { pipewire-0 = unrestricted pipewire-0-manager = unrestricted } } }
 { name = libpipewire-module-spa-node-factory }
 { name = libpipewire-module-adapter }
 { name = libpipewire-module-metadata }
 { name = libpipewire-module-link-factory }
 { name = libpipewire-module-session-manager }
 { name = libpipewire-module-protocol-pulse }
]
context.objects = [
 { factory = spa-node-factory args = { factory.name = support.node.driver node.name = Dummy-Driver priority.driver = 200000 } }
 { factory = adapter args = { factory.name = support.null-audio-sink node.name = astrea_wallpaper_sink media.class = Audio/Sink audio.position = [ FL FR ] object.linger = true } }
]
"#;
const PULSE_PROPERTIES: &str = r#"
pulse.properties = {
 server.address = [ { address = "unix:native" max-clients = 16 } ]
 pulse.allow-module-loading = false
 pulse.default.tlength = 2400/48000
 pulse.default.req = 480/48000
 pulse.default.frag = 960/48000
}
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum AudioState {
    Disabled,
    Starting,
    Connected,
    Paused,
    Reconnecting,
    Unavailable,
    Unverified,
}
pub(crate) struct AudioControl {
    state: AtomicU8,
    hidden: AtomicBool,
}
impl AudioControl {
    pub(super) fn new() -> Self {
        Self {
            state: AtomicU8::new(AudioState::Disabled as u8),
            hidden: AtomicBool::new(false),
        }
    }
    pub(crate) fn label(&self) -> &'static str {
        match self.state.load(Ordering::Acquire) {
            1 => "Starting",
            2 => "Connected",
            3 => "Paused",
            4 => "Reconnecting",
            5 => "Unavailable",
            6 => "Unverified",
            _ => "Disabled",
        }
    }
    pub(super) fn set(&self, state: AudioState) {
        if self.state.swap(state as u8, Ordering::AcqRel) != state as u8 {
            super::managed::audio_status_changed();
        }
    }
    pub(super) fn visibility(&self, hidden: bool) {
        self.hidden.store(hidden, Ordering::Release);
    }
}

// Owns the private graph and tunnel on an ordinary background thread.
// Neither probes nor process reaping run on the EGL/GPU release path.
pub(super) struct Supervisor {
    stop: Option<mpsc::Sender<()>>,
    cancelled: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Supervisor {
    pub(super) fn start(mut bridge: Playback, control: Arc<AudioControl>) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = cancelled.clone();
        let thread = std::thread::Builder::new()
            .name("typhon-wallpaper-audio".into())
            .spawn(move || {
                let mut retry_at = Instant::now();
                let mut failures = 0u32;
                let mut stable_since = None;
                let mut next_probe = Instant::now();
                loop {
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                    if bridge.private_exited().unwrap_or(true) {
                        control.set(AudioState::Unavailable);
                        break;
                    }
                    let now = Instant::now();
                    if control.hidden.load(Ordering::Acquire) {
                        bridge.stop_tunnel();
                        control.set(AudioState::Paused);
                        stable_since = None;
                        retry_at = now;
                    } else {
                        let changed = bridge.tunnel_stale().unwrap_or(true);
                        if changed {
                            bridge.stop_tunnel();
                            stable_since = None;
                        }
                        if bridge.children.len() == 1 && now >= retry_at {
                            control.set(AudioState::Reconnecting);
                            let result = bridge
                                .start_tunnel()
                                .and_then(|_| bridge.wait_connected(&cancel));
                            match result {
                                Ok(()) => {
                                    control.set(AudioState::Connected);
                                    stable_since = Some(Instant::now());
                                    next_probe = Instant::now() + Duration::from_secs(10);
                                }
                                Err(error) => {
                                    bridge.stop_tunnel();
                                    if !cancel.load(Ordering::Acquire) {
                                        eprintln!("wallpaper audio reconnect: {error}");
                                    }
                                    failures = failures.saturating_add(1);
                                    retry_at = Instant::now()
                                        + Duration::from_secs((1u64 << failures.min(5)).min(30));
                                    stable_since = None;
                                }
                            }
                        } else if bridge.children.len() == 2 && now >= next_probe {
                            next_probe = now + Duration::from_secs(10);
                            if bridge.connected().unwrap_or(false) {
                                control.set(AudioState::Connected);
                                let since = *stable_since.get_or_insert(now);
                                if now.saturating_duration_since(since) >= Duration::from_secs(30) {
                                    failures = 0;
                                }
                            } else {
                                bridge.stop_tunnel();
                                control.set(AudioState::Reconnecting);
                                failures = failures.saturating_add(1);
                                retry_at =
                                    now + Duration::from_secs((1u64 << failures.min(5)).min(30));
                                stable_since = None;
                            }
                        }
                    }
                    match rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
                drop(bridge);
            })?;
        Ok(Self {
            stop: Some(tx),
            cancelled,
            thread: Some(thread),
        })
    }
}
impl Drop for Supervisor {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(super) struct Playback {
    dir: PathBuf,
    children: Vec<Child>,
    tunnel_config: PathBuf,
    node_name: String,
    host_socket_identity: Option<(u64, u64)>,
}
impl Playback {
    pub(super) fn socket(&self) -> PathBuf {
        self.dir.join("private/pulse/native")
    }

    fn private_command(&self, program: &str) -> Command {
        let private = self.dir.join("private");
        let mut c = Command::new("/usr/bin/bwrap");
        c.env_clear()
            .args([
                "--unshare-all",
                "--die-with-parent",
                "--new-session",
                "--cap-drop",
                "ALL",
                "--clearenv",
                "--ro-bind",
                "/usr",
                "/usr",
                "--symlink",
                "usr/lib",
                "/lib",
                "--symlink",
                "usr/lib",
                "/lib64",
                "--ro-bind-try",
                "/etc/ld.so.cache",
                "/etc/ld.so.cache",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
                "/tmp",
                "--tmpfs",
                "/dev/shm",
                "--bind",
            ])
            .arg(&private)
            .arg(&private);
        for (key, value) in [
            ("PATH", "/usr/bin".to_owned()),
            ("LANG", "C.UTF-8".to_owned()),
            ("HOME", private.join("home").display().to_string()),
            (
                "XDG_CONFIG_HOME",
                private.join("config").display().to_string(),
            ),
            (
                "XDG_STATE_HOME",
                private.join("state").display().to_string(),
            ),
            (
                "XDG_CACHE_HOME",
                private.join("cache").display().to_string(),
            ),
            ("XDG_RUNTIME_DIR", private.display().to_string()),
            ("PIPEWIRE_RUNTIME_DIR", private.display().to_string()),
            ("PIPEWIRE_REMOTE", "pipewire-0".to_owned()),
            (
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/nonexistent".to_owned(),
            ),
            ("PULSE_SERVER", format!("unix:{}", self.socket().display())),
        ] {
            c.args(["--setenv", key, &value]);
        }
        c.args(["--", program]);
        c
    }

    fn start_tunnel(&mut self) -> io::Result<()> {
        use std::os::unix::fs::FileTypeExt;
        use std::os::unix::fs::MetadataExt;
        let runtime = self
            .dir
            .parent()
            .ok_or_else(|| io::Error::other("invalid private runtime"))?;
        let private_socket = self.socket();
        let host_socket = runtime.join("pipewire-0");
        for socket in [&private_socket, &host_socket] {
            if !fs::symlink_metadata(socket)?.file_type().is_socket() {
                return Err(io::Error::other("wallpaper audio endpoint is not a socket"));
            }
        }
        let meta = fs::metadata(&host_socket)?;
        self.host_socket_identity = Some((meta.dev(), meta.ino()));
        // Trusted playback client runs in the host audio session. It gets
        // no renderer-controlled environment or configuration.
        let mut command = self.host_command("/usr/bin/pipewire")?;
        command
            .arg("-c")
            .arg(&self.tunnel_config)
            .stdout(Stdio::null());
        self.spawn(command)?;
        Ok(())
    }

    fn host_command(&self, program: &str) -> io::Result<Command> {
        let runtime = self
            .dir
            .parent()
            .ok_or_else(|| io::Error::other("invalid private runtime"))?;
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", "/usr/bin")
            .env("LANG", "C.UTF-8")
            .env("XDG_RUNTIME_DIR", runtime)
            .env("PIPEWIRE_RUNTIME_DIR", runtime)
            .env("PIPEWIRE_REMOTE", "pipewire-0")
            .env("HOME", self.dir.join("host-home"))
            .env("XDG_CONFIG_HOME", self.dir.join("host-config"))
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
        Ok(command)
    }

    fn connected(&self) -> io::Result<bool> {
        // Both sides must be present, not just an open private socket.
        // Query metadata only; never read samples or query host capture devices.
        let result = self
            .private_command("/usr/bin/timeout")
            .args(["1", "/usr/bin/pactl", "list", "source-outputs", "short"])
            .stderr(Stdio::null())
            .output()?;
        let linked = result.status.success()
            && String::from_utf8_lossy(&result.stdout).lines().any(|line| {
                line.split_whitespace()
                    .nth(1)
                    .is_some_and(|source| source != "4294967295")
            });
        if !linked {
            return Ok(false);
        }
        let result = self
            .host_command("/usr/bin/timeout")?
            .args(["1", "/usr/bin/pw-cli", "ls", "Node"])
            .stderr(Stdio::null())
            .output()?;
        Ok(result.status.success()
            && String::from_utf8_lossy(&result.stdout)
                .contains(&format!("node.name = \"{}\"", self.node_name)))
    }

    fn wait_connected(&mut self, cancelled: &AtomicBool) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "playback cancelled",
                ));
            }
            for child in &mut self.children {
                if child.try_wait()?.is_some() {
                    return Err(io::Error::other("wallpaper audio service exited"));
                }
            }
            if self.connected()? {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("wallpaper audio tunnel did not connect"));
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    fn private_exited(&mut self) -> io::Result<bool> {
        self.children
            .first_mut()
            .map_or(Ok(true), |child| child.try_wait().map(|s| s.is_some()))
    }
    fn tunnel_stale(&mut self) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        if self.children.len() != 2 {
            return Ok(false);
        }
        let identity = self
            .dir
            .parent()
            .and_then(|p| fs::metadata(p.join("pipewire-0")).ok())
            .map(|m| (m.dev(), m.ino()));
        Ok(self.children[1].try_wait()?.is_some() || identity != self.host_socket_identity)
    }
    fn stop_tunnel(&mut self) {
        if self.children.len() == 2 {
            let mut child = self.children.pop().unwrap();
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn spawn(&mut self, mut command: Command) -> io::Result<usize> {
        command.stdin(Stdio::null()).stderr(Stdio::inherit());
        // No descendants may outlive the compositor/worker which owns them.
        let parent = std::process::id() as libc::pid_t;
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
                    || libc::getppid() != parent
                {
                    return Err(io::Error::other("playback parent exited"));
                }
                let memory = libc::rlimit {
                    rlim_cur: 768 * 1024 * 1024,
                    rlim_max: 768 * 1024 * 1024,
                };
                let files = libc::rlimit {
                    rlim_cur: 256,
                    rlim_max: 256,
                };
                if libc::setrlimit(libc::RLIMIT_AS, &memory) != 0
                    || libc::setrlimit(libc::RLIMIT_NOFILE, &files) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        self.children.push(child);
        Ok(self.children.len() - 1)
    }

    fn wait_socket(&mut self, path: &Path, cancelled: &AtomicBool) -> io::Result<()> {
        use std::os::unix::fs::FileTypeExt;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "playback cancelled",
                ));
            }
            if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
                return Ok(());
            }
            for child in &mut self.children {
                if child.try_wait()?.is_some() {
                    return Err(io::Error::other("private audio service exited"));
                }
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("private audio socket timeout"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub(super) fn start_private(socket_dir: &Path, cancelled: &AtomicBool) -> io::Result<Self> {
        let dir = socket_dir.with_extension("audio");
        let tunnel_config = dir.join("tunnel.conf");
        let name = socket_dir
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(|| io::Error::other("invalid audio identity"))?;
        if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            let _ = fs::remove_dir(&dir);
            return Err(io::Error::other("invalid audio identity"));
        }
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let node_name = format!("astrea_wallpaper_playback_{name}");
        let mut this = Self {
            dir,
            tunnel_config,
            node_name,
            host_socket_identity: None,
            children: Vec::new(),
        };
        let private = this.dir.join("private");
        fs::create_dir(&private)?;
        fs::create_dir(this.dir.join("host-home"))?;
        fs::create_dir(this.dir.join("host-config"))?;
        for sub in ["home", "state", "config", "cache"] {
            fs::create_dir(private.join(sub))?;
        }
        fs::write(
            private.join("core.conf"),
            format!("{CORE}\n{PULSE_PROPERTIES}"),
        )?;
        // PipeWire's native pulse-tunnel provides a single trusted host
        // playback stream and its own clock/latency handling. The private
        // Pulse server sees only its synthetic sink/monitor.
        let address = serde_json::to_string(&format!("unix:{}", this.socket().display()))?;
        let node_name = &this.node_name;
        let tunnel = format!(
            r#"
context.properties = {{ core.daemon = false support.dbus = false }}
context.spa-libs = {{ audio.convert.* = audioconvert/libspa-audioconvert support.* = support/libspa-support }}
context.modules = [
 {{ name = libpipewire-module-protocol-native }}
 {{ name = libpipewire-module-client-node }}
 {{ name = libpipewire-module-adapter }}
 {{ name = libpipewire-module-pulse-tunnel args = {{
    tunnel.mode = source
    pulse.server.address = {address}
    pulse.latency = 60
    reconnect.interval.ms = 500
    target.object = astrea_wallpaper_sink.monitor
    audio.rate = 48000
    audio.channels = 2
    audio.position = [ FL FR ]
    stream.props = {{
        node.name = "{node_name}"
        node.description = "Wallpaper"
        application.name = "Wallpaper"
        application.id = "org.astrea.wallpaper"
        media.name = "Wallpaper playback"
        media.class = "Stream/Output/Audio"
        media.role = Music
        node.autoconnect = true
    }}
 }} }}
]
"#
        );
        fs::write(&this.tunnel_config, tunnel)?;
        // The server and policy manager share a PID/IPC namespace and
        // private /dev/shm. Separate PID namespaces hide peer identities
        // from the access and linking policy.
        let mut core = this.private_command("/usr/bin/bash");
        core.args([
            "-c",
            r#"
set -eu
/usr/bin/pipewire -c "$XDG_RUNTIME_DIR/core.conf" &
core=$!
policy=
trap 'kill "$core" ${policy:-} 2>/dev/null || :; wait || :' EXIT
for ((i=0;i<100;i++)); do
    [ -S "$XDG_RUNTIME_DIR/pipewire-0" ] && break
    kill -0 "$core" 2>/dev/null || exit 1
    sleep .02
done
/usr/bin/wireplumber -p policy -c wireplumber.conf &
policy=$!
wait -n "$core" "$policy"
"#,
        ])
        .stdout(Stdio::null());
        this.spawn(core)?;
        this.wait_socket(&private.join("pipewire-0"), cancelled)?;
        this.wait_socket(&this.socket(), cancelled)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "playback cancelled",
                ));
            }
            let mut probe = this.private_command("/usr/bin/timeout");
            let result = probe
                .args(["1", "/usr/bin/pactl", "list", "sinks", "short"])
                .stderr(Stdio::null())
                .output()?;
            if result.status.success()
                && String::from_utf8_lossy(&result.stdout).contains("astrea_wallpaper_sink")
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("private playback sink unavailable"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(this)
    }
}
impl Drop for Playback {
    fn drop(&mut self) {
        for child in self.children.iter_mut().rev() {
            let _ = child.kill();
        }
        for child in self.children.iter_mut().rev() {
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn await_state(control: &AudioControl, expected: &str) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while control.label() != expected && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(control.label(), expected);
    }

    #[test]
    #[ignore = "requires a running user audio session"]
    fn supervisor_survives_tunnel_crash_and_pauses_without_graph_restart() {
        let root = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
        let dir = root.join(format!("astrea-supervisor-{}", std::process::id()));
        let bridge = Playback::start_private(&dir, &AtomicBool::new(false)).unwrap();
        let socket = bridge.socket();
        let node = bridge.node_name.clone();
        let private_pid = bridge.children[0].id();
        let control = Arc::new(AudioControl::new());
        let supervisor = Supervisor::start(bridge, control.clone()).unwrap();
        await_state(&control, "Connected");
        // The unique node resolves the tunnel owned by this test only.
        let tunnel_pid = || -> i32 {
            let dump = Command::new("/usr/bin/pw-dump").output().unwrap();
            let objects: serde_json::Value = serde_json::from_slice(&dump.stdout).unwrap();
            let objects = objects.as_array().unwrap();
            let node = objects
                .iter()
                .find(|x| x["info"]["props"]["node.name"] == node)
                .unwrap();
            let client = node["info"]["props"]["client.id"].as_u64().unwrap();
            objects
                .iter()
                .find(|x| x["id"].as_u64() == Some(client))
                .unwrap()["info"]["props"]["application.process.id"]
                .as_u64()
                .unwrap() as i32
        };
        let pid = tunnel_pid();
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        std::thread::sleep(Duration::from_millis(700));
        await_state(&control, "Connected");
        assert_ne!(pid, tunnel_pid());
        control.visibility(true);
        await_state(&control, "Paused");
        assert!(socket.exists());
        assert_eq!(unsafe { libc::kill(private_pid as i32, 0) }, 0);
        control.visibility(false);
        await_state(&control, "Connected");
        // A private graph failure is terminal for this audio instance,
        // not for the caller or the graphical worker.
        assert_eq!(unsafe { libc::kill(private_pid as i32, libc::SIGKILL) }, 0);
        await_state(&control, "Unavailable");
        drop(supervisor);
        assert!(!socket.exists());
    }

    // Requires PipeWire/PulseAudio and a user session. Only the private
    // graph is queried; never open a microphone or host monitor.
    #[test]
    #[ignore = "requires a running user audio session"]
    fn private_graph_has_no_host_capture_devices() {
        let root = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("user runtime"));
        let dir = root.join(format!("astrea-audio-qualification-{}", std::process::id()));
        let mut bridge = Playback::start_private(&dir, &AtomicBool::new(false)).unwrap();
        bridge.start_tunnel().unwrap();
        bridge.wait_connected(&AtomicBool::new(false)).unwrap();
        let socket = bridge.socket();
        let run = |args: &[&str]| {
            Command::new("/usr/bin/timeout")
                .args(["4", "/usr/bin/pactl"])
                .args(args)
                .env("PULSE_SERVER", format!("unix:{}", socket.display()))
                .output()
                .unwrap()
        };
        let sources = run(&["list", "sources", "short"]);
        assert!(sources.status.success());
        let sources = String::from_utf8_lossy(&sources.stdout);
        assert_eq!(sources.lines().count(), 1);
        assert!(sources.contains("astrea_wallpaper_sink.monitor"));
        assert!(!run(&["load-module", "module-null-sink"]).status.success());
        drop(bridge);
        assert!(!socket.exists());
    }
}
