#![allow(dead_code, missing_docs, unused_imports, clippy::all)]

//! Session-side executor for Typhon system actions (media keys, volume,
//! brightness). Typhon is the socket server; this service connects, advertises
//! the capabilities whose backing tool exists, and runs each received intent.
//! It owns reconnect/backoff, as described in docs/system-action-transport-k4b1.md.

#[path = "../system_action.rs"]
mod system_action;
#[path = "../system_action_protocol.rs"]
mod system_action_protocol;

use std::{
    env, fs, io,
    io::BufRead,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::Duration,
};

use system_action::{AstreaSystemAction, AstreaSystemActionCapabilities};
use system_action_protocol::{
    PACKET_SIZE, PROTOCOL_MAJOR, PROTOCOL_MINOR, SystemActionMessage, decode, encode,
};

const VOLUME_STEP: &str = "5%";
const BRIGHTNESS_STEP: &str = "5%";
const SEEK_SECONDS: &str = "10";
const MAX_OCCURRENCES: u32 = 32;
const RECONNECT_DELAY: Duration = Duration::from_secs(1);

/// Instance of the player that most recently reported `Playing`; play/pause
/// with nothing playing resumes this one (what playerctld would pick).
static LAST_PLAYING: Mutex<Option<String>> = Mutex::new(None);

const REJECT_BUSY: u16 = 2;

fn main() {
    let explicit = env::args().nth(1).map(PathBuf::from);
    let capabilities = detect_capabilities();
    if capabilities.wire_bits() == 0 {
        eprintln!("astrea-sessiond: no supported backend (playerctl/wpctl/brightnessctl) found");
    }
    if have("playerctl") {
        thread::spawn(follow_players);
    }
    // Launched by Typhon with its socket path: Typhon supervises the process,
    // so serve one connection and exit instead of reconnecting.
    if let Some(path) = explicit.as_deref() {
        match session(Some(path), capabilities) {
            Err(error) if error.kind() == io::ErrorKind::ResourceBusy => {
                eprintln!("astrea-sessiond: another executor is already connected");
                std::process::exit(0);
            }
            Err(error) => {
                eprintln!("astrea-sessiond: {error}");
                std::process::exit(1);
            }
            Ok(()) => std::process::exit(0),
        }
    }
    let mut last_error = String::new();
    loop {
        match session(explicit.as_deref(), capabilities) {
            Ok(()) => last_error.clear(),
            Err(error) => {
                let text = error.to_string();
                if text != last_error {
                    eprintln!("astrea-sessiond: {text}");
                    last_error = text;
                }
            }
        }
        thread::sleep(RECONNECT_DELAY);
    }
}

fn session(
    explicit: Option<&Path>,
    capabilities: AstreaSystemActionCapabilities,
) -> io::Result<()> {
    let path = match explicit {
        Some(path) => path.to_path_buf(),
        None => discover_socket()?,
    };
    let fd = connect(&path)?;
    send(
        fd,
        SystemActionMessage::Hello {
            major: PROTOCOL_MAJOR,
            minor: PROTOCOL_MINOR,
            capabilities: capabilities.wire_bits(),
        },
    )?;
    eprintln!("astrea-sessiond: connected to {}", path.display());
    let result = serve(fd);
    unsafe { libc::close(fd) };
    result
}

fn serve(fd: libc::c_int) -> io::Result<()> {
    let mut buffer = [0_u8; PACKET_SIZE * 2];
    let mut welcomed = false;
    loop {
        let read = unsafe { libc::recv(fd, buffer.as_mut_ptr().cast(), buffer.len(), 0) };
        if read < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            // Typhon closes a second peer right after its best-effort Reject,
            // so a reset before Welcome means the slot is taken.
            if !welcomed {
                return Err(io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    error.to_string(),
                ));
            }
            return Err(error);
        }
        if read == 0 && !welcomed {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "closed before Welcome",
            ));
        }
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "Typhon closed the connection",
            ));
        }
        match decode(&buffer[..read as usize]) {
            Ok(SystemActionMessage::Welcome { .. }) => welcomed = true,
            Ok(SystemActionMessage::Action {
                action,
                occurrences,
                ..
            }) => {
                if env::var_os("ASTREA_SESSIOND_TRACE").is_some() {
                    eprintln!("astrea-sessiond: {action:?} x{occurrences}");
                }
                execute(action, occurrences.min(MAX_OCCURRENCES));
            }
            Ok(SystemActionMessage::Reject { reason }) => {
                if reason == REJECT_BUSY {
                    return Err(io::Error::new(
                        io::ErrorKind::ResourceBusy,
                        "executor slot busy",
                    ));
                }
                return Err(io::Error::other(format!(
                    "rejected by Typhon (reason {reason})"
                )));
            }
            Ok(_) => {}
            Err(error) => return Err(io::Error::other(format!("protocol error: {error:?}"))),
        }
    }
}

fn connect(path: &Path) -> io::Result<libc::c_int> {
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() >= address.sun_path.len() {
        unsafe { libc::close(fd) };
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "socket path too long",
        ));
    }
    for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
        *slot = *byte as libc::c_char;
    }
    let result = unsafe {
        libc::connect(
            fd,
            (&raw const address).cast(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if result < 0 {
        let error = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(error);
    }
    Ok(fd)
}

fn send(fd: libc::c_int, message: SystemActionMessage) -> io::Result<()> {
    let packet = encode(message);
    let sent = unsafe { libc::send(fd, packet.as_ptr().cast(), packet.len(), libc::MSG_NOSIGNAL) };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn discover_socket() -> io::Result<PathBuf> {
    let runtime = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    let root = runtime.join("astrea/typhon");
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in fs::read_dir(&root)? {
        let candidate = entry?.path().join("system-actions.sock");
        if let Ok(modified) = fs::metadata(&candidate).and_then(|meta| meta.modified()) {
            if newest.as_ref().is_none_or(|(best, _)| modified > *best) {
                newest = Some((modified, candidate));
            }
        }
    }
    newest
        .map(|(_, path)| path)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no Typhon system-action socket"))
}

fn have(program: &str) -> bool {
    env::var_os("PATH")
        .is_some_and(|paths| env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

fn detect_capabilities() -> AstreaSystemActionCapabilities {
    let mut caps = AstreaSystemActionCapabilities::EMPTY;
    let mut add = |actions: &[AstreaSystemAction]| {
        for action in actions {
            caps = caps.union(AstreaSystemActionCapabilities::for_action(*action));
        }
    };
    if have("playerctl") {
        add(&[
            AstreaSystemAction::MediaPlayPause,
            AstreaSystemAction::MediaPlay,
            AstreaSystemAction::MediaPause,
            AstreaSystemAction::MediaStop,
            AstreaSystemAction::MediaNext,
            AstreaSystemAction::MediaPrevious,
            AstreaSystemAction::MediaRewind,
            AstreaSystemAction::MediaFastForward,
        ]);
    }
    if have("wpctl") {
        add(&[
            AstreaSystemAction::OutputVolumeUp,
            AstreaSystemAction::OutputVolumeDown,
            AstreaSystemAction::ToggleOutputMute,
            AstreaSystemAction::ToggleMicrophoneMute,
        ]);
    }
    if have("brightnessctl") {
        add(&[
            AstreaSystemAction::DisplayBrightnessUp,
            AstreaSystemAction::DisplayBrightnessDown,
        ]);
    }
    caps
}

fn run(program: &str, args: &[&str]) {
    match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(error) => eprintln!("astrea-sessiond: {program}: {error}"),
    }
}

/// Tracks which player last started playing, so a paused player can be
/// resumed even when another paused one is listed first.
fn follow_players() {
    loop {
        let child = Command::new("playerctl")
            .args(["-a", "-F", "status", "-f", "{{playerInstance}} {{status}}"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut child) = child {
            if let Some(stdout) = child.stdout.take() {
                for line in io::BufReader::new(stdout).lines().map_while(Result::ok) {
                    if let Some(instance) = line.strip_suffix(" Playing") {
                        *LAST_PLAYING.lock().unwrap() = Some(instance.to_owned());
                    }
                }
            }
            let _ = child.wait();
        }
        thread::sleep(Duration::from_secs(5));
    }
}

/// Runs a playerctl command against the player the user means: the one that
/// is playing, otherwise the one that played last, otherwise playerctl's
/// default.
fn media(args: &[&str]) {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    thread::spawn(move || {
        let listing = Command::new("playerctl")
            .args(["-a", "status", "-f", "{{playerInstance}} {{status}}"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        let playing = listing
            .lines()
            .find_map(|line| line.strip_suffix(" Playing").map(str::to_owned));
        let target = playing.or_else(|| {
            let last = LAST_PLAYING.lock().unwrap().clone()?;
            listing
                .lines()
                .any(|line| line.split(' ').next() == Some(last.as_str()))
                .then_some(last)
        });
        let mut command = Command::new("playerctl");
        // Nothing playing: let playerctl pick its default player (playerctld's
        // most recently active one when that daemon runs, else the first).
        if let Some(target) = target.as_deref() {
            command.args(["-p", target]);
        }
        let _ = command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

fn execute(action: AstreaSystemAction, occurrences: u32) {
    use AstreaSystemAction as A;
    let sink = "@DEFAULT_AUDIO_SINK@";
    let source = "@DEFAULT_AUDIO_SOURCE@";
    match action {
        A::MediaPlayPause => media(&["play-pause"]),
        A::MediaPlay => media(&["play"]),
        A::MediaPause => media(&["pause"]),
        A::MediaStop => media(&["stop"]),
        A::MediaNext => media(&["next"]),
        A::MediaPrevious => media(&["previous"]),
        A::MediaRewind => media(&["position", &format!("{SEEK_SECONDS}-")]),
        A::MediaFastForward => media(&["position", &format!("{SEEK_SECONDS}+")]),
        A::OutputVolumeUp => run(
            "wpctl",
            &[
                "set-volume",
                "-l",
                "1.0",
                sink,
                &format!("{}%+", step(VOLUME_STEP, occurrences)),
            ],
        ),
        A::OutputVolumeDown => run(
            "wpctl",
            &[
                "set-volume",
                sink,
                &format!("{}%-", step(VOLUME_STEP, occurrences)),
            ],
        ),
        A::ToggleOutputMute => run("wpctl", &["set-mute", sink, "toggle"]),
        A::ToggleMicrophoneMute => run("wpctl", &["set-mute", source, "toggle"]),
        A::DisplayBrightnessUp => run(
            "brightnessctl",
            &["set", &format!("{}%+", step(BRIGHTNESS_STEP, occurrences))],
        ),
        A::DisplayBrightnessDown => run(
            "brightnessctl",
            &["set", &format!("{}%-", step(BRIGHTNESS_STEP, occurrences))],
        ),
        A::KeyboardBrightnessUp
        | A::KeyboardBrightnessDown
        | A::ToggleKeyboardBacklight
        | A::ToggleTouchpad => {}
    }
}

/// Percent step multiplied by the coalesced occurrence count.
fn step(base: &str, occurrences: u32) -> u32 {
    base.trim_end_matches('%').parse::<u32>().unwrap_or(5) * occurrences.max(1)
}
