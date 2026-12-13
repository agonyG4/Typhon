use serde::de::Error as _;
use std::{
    collections::HashSet,
    error::Error,
    fmt,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};

use crate::control::{
    ControlCodecError, ControlError, ControlRequest, ControlResponse, MAX_RESPONSE_BYTES,
    decode_response, encode_request,
};
use crate::control_snapshots::{
    ActiveWindowSnapshot, AstreactlResult, CursorSnapshot, DecorationThemeListSnapshot,
    DecorationThemeSnapshot, DoctorSnapshot, KeyboardConfigurationSnapshot, KeyboardLayoutSnapshot,
    OutputListSnapshot, PerformanceSnapshot, StatusSnapshot, TrustedEffectsReloadSnapshot,
    VersionSnapshot, WindowDecorationPolicySnapshot, WindowListSnapshot,
};
use crate::cursor_theme::CursorConfiguration;

#[derive(Debug)]
pub enum AstreactlError {
    Usage(String),
    EndpointNotFound(String),
    Transport(io::Error),
    Timeout,
    ResponseTooLarge,
    MalformedResponse,
    ProtocolMismatch,
    ResponseIdMismatch { expected: u64, actual: u64 },
    Server(ControlError),
    Paper { code: String, message: String },
}

impl fmt::Display for AstreactlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) => write!(formatter, "{message}"),
            Self::EndpointNotFound(message) => write!(formatter, "{message}"),
            Self::Transport(error) => write!(formatter, "transport failed: {error}"),
            Self::Timeout => write!(formatter, "control request timed out"),
            Self::ResponseTooLarge => write!(formatter, "control response exceeds 1 MiB"),
            Self::MalformedResponse => write!(formatter, "malformed control response"),
            Self::ProtocolMismatch => write!(formatter, "incompatible control response"),
            Self::ResponseIdMismatch { expected, actual } => write!(
                formatter,
                "control response id mismatch: expected {expected}, got {actual}"
            ),
            Self::Server(error) => write!(
                formatter,
                "{}: {}",
                error.code.as_str(),
                error.detail.as_deref().unwrap_or(&error.message)
            ),
            Self::Paper { code, message } => write!(formatter, "{code}: {message}"),
        }
    }
}

impl Error for AstreactlError {}

fn decode_command_result(
    command: &str,
    response: ControlResponse,
) -> Result<AstreactlResult, AstreactlError> {
    if !response.ok {
        return Err(AstreactlError::Server(response.error.unwrap_or_else(
            || ControlError::new(crate::control::ControlErrorCode::Internal, "command failed"),
        )));
    }
    let value = response.result.ok_or(AstreactlError::MalformedResponse)?;
    let decoded = match command {
        "version" => serde_json::from_value::<VersionSnapshot>(value).map(AstreactlResult::Version),
        "status" => serde_json::from_value::<StatusSnapshot>(value).map(AstreactlResult::Status),
        "performance" => serde_json::from_value::<PerformanceSnapshot>(value)
            .map(|snapshot| AstreactlResult::Performance(Box::new(snapshot))),
        "doctor" => serde_json::from_value::<DoctorSnapshot>(value).map(AstreactlResult::Doctor),
        "outputs" => {
            serde_json::from_value::<OutputListSnapshot>(value).map(AstreactlResult::Outputs)
        }
        "windows" => {
            serde_json::from_value::<WindowListSnapshot>(value).map(AstreactlResult::Windows)
        }
        "window.decoration-policy.set" => {
            serde_json::from_value::<WindowDecorationPolicySnapshot>(value)
                .map(AstreactlResult::WindowDecorationPolicy)
        }
        "window.move" => {
            serde_json::from_value::<crate::control_snapshots::WindowMoveSnapshot>(value)
                .map(AstreactlResult::WindowMove)
        }
        "active-window" => {
            serde_json::from_value::<ActiveWindowSnapshot>(value).map(AstreactlResult::ActiveWindow)
        }
        "keyboard.layout.get"
        | "keyboard.layout.next"
        | "keyboard.layout.previous"
        | "keyboard.layout.set" => serde_json::from_value::<KeyboardLayoutSnapshot>(value)
            .and_then(|snapshot| {
                validate_keyboard_layout_snapshot(&snapshot)?;
                Ok(snapshot)
            })
            .map(AstreactlResult::KeyboardLayout),
        "keyboard.config.get" | "keyboard.config.set" => {
            serde_json::from_value::<KeyboardConfigurationSnapshot>(value)
                .and_then(|snapshot| {
                    validate_keyboard_layout_snapshot(&snapshot.layout)?;
                    let configuration = &snapshot.configuration;
                    if configuration.layout.is_empty()
                        || configuration.repeat_rate < 0
                        || configuration.repeat_delay < 0
                    {
                        return Err(serde_json::Error::custom(
                            "invalid keyboard configuration values",
                        ));
                    }
                    Ok(snapshot)
                })
                .map(AstreactlResult::KeyboardConfiguration)
        }
        "cursor.get" | "cursor.set-theme" | "cursor.set-size" | "cursor.set" | "cursor.reload" => {
            serde_json::from_value::<CursorSnapshot>(value)
                .and_then(|snapshot| {
                    CursorConfiguration::new(&snapshot.desired_theme, snapshot.desired_size_px)
                        .map_err(|_| serde_json::Error::custom("invalid desired cursor state"))?;
                    CursorConfiguration::new(&snapshot.active_theme, snapshot.active_size_px)
                        .map_err(|_| serde_json::Error::custom("invalid active cursor state"))?;
                    Ok(snapshot)
                })
                .map(AstreactlResult::Cursor)
        }
        "decoration.status" | "decoration.set-theme" | "decoration.reload" => {
            serde_json::from_value::<DecorationThemeSnapshot>(value)
                .map(AstreactlResult::DecorationTheme)
        }
        "decoration.list" => serde_json::from_value::<DecorationThemeListSnapshot>(value)
            .map(AstreactlResult::DecorationThemes),
        "effects.reload" => serde_json::from_value::<TrustedEffectsReloadSnapshot>(value)
            .map(AstreactlResult::TrustedEffects),
        "effects.planner.set" => {
            serde_json::from_value::<crate::control_snapshots::EffectsPlannerSnapshot>(value)
                .map(AstreactlResult::EffectsPlanner)
        }
        "effects.retained" => {
            serde_json::from_value::<crate::control_snapshots::EffectsRetainedSnapshot>(value)
                .map(AstreactlResult::EffectsRetained)
        }
        "effects.passes" => {
            serde_json::from_value::<crate::control_snapshots::EffectsPassesSnapshot>(value)
                .map(AstreactlResult::EffectsPasses)
        }
        "corners.get" | "corners.set" => {
            serde_json::from_value::<crate::control_snapshots::WindowCornersSnapshot>(value)
                .map(AstreactlResult::Corners)
        }
        "blur.status" | "blur.reload" => {
            serde_json::from_value::<crate::blur_policy::BlurPolicySnapshot>(value)
                .map(AstreactlResult::Blur)
        }
        "presentation.module.get" | "presentation.module.load" | "presentation.module.reset" | "presentation.module.rollback" => Ok(AstreactlResult::CursorProgram(value)),
        "presentation.cursor-program.get" | "presentation.cursor-program.load" | "presentation.cursor-program.reset" => Ok(AstreactlResult::CursorProgram(value)),
        "presentation.policy.get" | "presentation.policy.set" => {
            serde_json::from_value::<crate::control_snapshots::PresentationPolicySnapshot>(value)
                .map(AstreactlResult::PresentationPolicy)
        }
        "presentation.trace.start" | "presentation.trace.stop" => {
            serde_json::from_value::<crate::control_snapshots::PresentationTraceSnapshot>(value)
                .map(AstreactlResult::PresentationTrace)
        }
        "wallpaper.color.set" => Ok(AstreactlResult::WallpaperColor(value)),
        "wallframe.snapshot" => {
            serde_json::from_value::<crate::control_snapshots::WallframeSnapshot>(value)
                .map(AstreactlResult::WallframeSnapshot)
        }
        "display.whitepoint.get" | "display.whitepoint.set" => {
            serde_json::from_value::<crate::control_snapshots::DisplayWhitepointSnapshot>(value)
                .map(AstreactlResult::DisplayWhitepoint)
        }
        "display.nightshift.get" | "display.nightshift.set" => {
            serde_json::from_value::<crate::control_snapshots::DisplayNightShiftSnapshot>(value)
                .map(AstreactlResult::DisplayNightShift)
        }
        "display.saturation.get" | "display.saturation.set" => {
            serde_json::from_value::<crate::control_snapshots::DisplaySaturationSnapshot>(value)
                .map(AstreactlResult::DisplaySaturation)
        }
        "display.vrr.get" | "display.vrr.set" => {
            serde_json::from_value::<crate::control_snapshots::DisplayVrrSnapshot>(value)
                .map(AstreactlResult::DisplayVrr)
        }
        "animation.config.get" | "animation.config.set" => {
            serde_json::from_value::<crate::animation_control::AnimationControlSnapshot>(value)
                .map(AstreactlResult::Animation)
        }
        _ => return Err(AstreactlError::Usage("unknown control command".to_string())),
    };
    decoded.map_err(|_| AstreactlError::MalformedResponse)
}

fn validate_keyboard_layout_snapshot(
    snapshot: &KeyboardLayoutSnapshot,
) -> Result<(), serde_json::Error> {
    let actual_count = u32::try_from(snapshot.layouts.len())
        .map_err(|_| serde_json::Error::custom("too many keyboard layouts"))?;
    if snapshot.layout_count != actual_count {
        return Err(serde_json::Error::custom(
            "keyboard layout count does not match entries",
        ));
    }
    if snapshot.layout_count == 0 {
        return Ok(());
    }
    if snapshot.effective_index >= snapshot.layout_count {
        return Err(serde_json::Error::custom(
            "keyboard effective layout index is out of range",
        ));
    }
    if snapshot.locked_index >= snapshot.layout_count {
        return Err(serde_json::Error::custom(
            "keyboard locked layout index is out of range",
        ));
    }
    let mut indices = HashSet::with_capacity(snapshot.layouts.len());
    for layout in &snapshot.layouts {
        if layout.index >= snapshot.layout_count || !indices.insert(layout.index) {
            return Err(serde_json::Error::custom(
                "keyboard layout entry indices are invalid",
            ));
        }
    }
    Ok(())
}

pub fn request(
    path: &Path,
    command: &str,
    timeout: Duration,
) -> Result<AstreactlResult, AstreactlError> {
    request_with_args(path, command, serde_json::json!({}), timeout)
}

pub fn request_with_args(
    path: &Path,
    command: &str,
    args: serde_json::Value,
    timeout: Duration,
) -> Result<AstreactlResult, AstreactlError> {
    decode_command_result(command, exchange(path, command, args, timeout)?)
}

/// A command whose result is passed on as JSON.
pub fn request_value(
    path: &Path,
    command: &str,
    args: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value, AstreactlError> {
    let response = exchange(path, command, args, timeout)?;
    if !response.ok {
        return Err(AstreactlError::Server(response.error.unwrap_or_else(
            || ControlError::new(crate::control::ControlErrorCode::Internal, "command failed"),
        )));
    }
    response.result.ok_or(AstreactlError::MalformedResponse)
}

fn exchange(
    path: &Path,
    command: &str,
    args: serde_json::Value,
    timeout: Duration,
) -> Result<ControlResponse, AstreactlError> {
    let request = ControlRequest::new(1, command, args)
        .map_err(|_| AstreactlError::Usage("invalid control request".to_string()))?;
    let encoded = encode_request(&request).map_err(|_| {
        AstreactlError::Usage("control request exceeds the protocol limit".to_string())
    })?;
    let deadline = Instant::now() + timeout;
    let mut stream = connect(path, deadline)?;
    stream
        .set_nonblocking(true)
        .map_err(AstreactlError::Transport)?;
    write_all_until(&mut stream, &encoded, deadline)?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .map_err(AstreactlError::Transport)?;
    let response = read_one_response(&mut stream, deadline)?;
    if response.id != request.id {
        return Err(AstreactlError::ResponseIdMismatch {
            expected: request.id,
            actual: response.id,
        });
    }
    Ok(response)
}

fn connect(path: &Path, deadline: Instant) -> Result<UnixStream, AstreactlError> {
    let path = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    if path.contains(&0) || path.len() >= 108 {
        return Err(AstreactlError::Transport(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unix socket path is too long",
        )));
    }
    // SAFETY: socket arguments are constant and the returned descriptor is owned below.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(AstreactlError::Transport(io::Error::last_os_error()));
    }
    let result = (|| {
        // SAFETY: fd is the socket created above and F_SETFL only changes its flags.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(AstreactlError::Transport(io::Error::last_os_error()));
        }
        // SAFETY: fd is the socket created above and F_SETFL only changes its flags.
        let set_flags = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
        if set_flags < 0 {
            return Err(AstreactlError::Transport(io::Error::last_os_error()));
        }
        // SAFETY: zeroed sockaddr_un is valid, and all assigned bytes stay within sun_path.
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (index, byte) in path.iter().enumerate() {
            address.sun_path[index] = *byte as libc::c_char;
        }
        // SAFETY: address and its length describe the initialized Unix socket path.
        let connect_result = unsafe {
            libc::connect(
                fd,
                (&address as *const libc::sockaddr_un).cast(),
                (std::mem::size_of_val(&address.sun_family) + path.len() + 1) as libc::socklen_t,
            )
        };
        if connect_result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(AstreactlError::Transport(error));
        }
        wait_for(fd, libc::POLLOUT, deadline)?;
        let mut socket_error = 0;
        let mut length = std::mem::size_of_val(&socket_error) as libc::socklen_t;
        // SAFETY: socket_error and length are valid writable storage for getsockopt.
        let status = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&mut socket_error as *mut i32).cast(),
                &mut length,
            )
        };
        if status < 0 {
            return Err(AstreactlError::Transport(io::Error::last_os_error()));
        }
        if socket_error != 0 {
            return Err(AstreactlError::Transport(io::Error::from_raw_os_error(
                socket_error,
            )));
        }
        Ok(())
    })();
    if let Err(error) = result {
        // SAFETY: fd is valid and still owned by this function.
        unsafe { libc::close(fd) };
        return Err(error);
    }
    // SAFETY: successful connect transfers sole descriptor ownership to UnixStream.
    Ok(unsafe { UnixStream::from_raw_fd(fd) })
}

fn write_all_until(
    stream: &mut UnixStream,
    bytes: &[u8],
    deadline: Instant,
) -> Result<(), AstreactlError> {
    let mut written = 0;
    while written < bytes.len() {
        match stream.write(&bytes[written..]) {
            Ok(0) => return Err(AstreactlError::Transport(io::ErrorKind::WriteZero.into())),
            Ok(count) => written += count,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_for(stream.as_raw_fd(), libc::POLLOUT, deadline)?;
            }
            Err(error) => return Err(AstreactlError::Transport(error)),
        }
    }
    Ok(())
}

fn read_one_response(
    stream: &mut UnixStream,
    deadline: Instant,
) -> Result<ControlResponse, AstreactlError> {
    let mut response = Vec::with_capacity(MAX_RESPONSE_BYTES.min(4096));
    let mut chunk = [0_u8; 4096];
    loop {
        wait_for(stream.as_raw_fd(), libc::POLLIN, deadline)?;
        match stream.read(&mut chunk) {
            Ok(0) => return Err(AstreactlError::MalformedResponse),
            Ok(count) => {
                if let Some(response) = response_chunk(&mut response, &chunk[..count])? {
                    return Ok(response);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(AstreactlError::Transport(error)),
        }
    }
}

fn response_chunk(
    response: &mut Vec<u8>,
    chunk: &[u8],
) -> Result<Option<ControlResponse>, AstreactlError> {
    let available = MAX_RESPONSE_BYTES.saturating_sub(response.len());
    if chunk.len() > available {
        return Err(AstreactlError::ResponseTooLarge);
    }
    response.extend_from_slice(chunk);
    if let Some(newline) = response.iter().position(|byte| *byte == b'\n') {
        if response[newline + 1..]
            .iter()
            .any(|byte| !byte.is_ascii_whitespace())
        {
            return Err(AstreactlError::MalformedResponse);
        }
        return decode_framed_response(&response[..=newline]).map(Some);
    }
    Ok(None)
}

fn decode_framed_response(bytes: &[u8]) -> Result<ControlResponse, AstreactlError> {
    decode_response(bytes).map_err(|error| match error {
        ControlCodecError::ResponseTooLarge => AstreactlError::ResponseTooLarge,
        ControlCodecError::UnsupportedVersion(_) => AstreactlError::ProtocolMismatch,
        ControlCodecError::MalformedJson | ControlCodecError::InvalidResponse => {
            AstreactlError::MalformedResponse
        }
        _ => AstreactlError::ProtocolMismatch,
    })
}

fn wait_for(fd: i32, events: i16, deadline: Instant) -> Result<(), AstreactlError> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(AstreactlError::Timeout);
        }
        let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut pollfd = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        // SAFETY: pollfd points to one initialized descriptor record.
        let result = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(AstreactlError::Transport(error));
        }
        if result == 0 {
            return Err(AstreactlError::Timeout);
        }
        if pollfd.revents & libc::POLLNVAL != 0 {
            return Err(AstreactlError::Transport(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "control socket closed",
            )));
        }
        return Ok(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_snapshots::AstreactlResult;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
        sync::mpsc,
        thread,
    };

    const VALID_STATUS_RESPONSE: &[u8] = br#"{"protocol":"astrea.control","version":1,"id":1,"ok":true,"result":{"instance":"test","waylandDisplay":"wayland-1","uptimeMs":1,"sessionState":"active","shutdownState":"running","outputCount":1,"mappedWindowCount":0,"minimizedWindowCount":0,"activeWindow":null,"xwayland":{"configured":false,"state":"disabled","generation":null},"control":{"endpointActive":true,"clientCount":0,"accepted":1}}}
"#;

    fn socket() -> (std::path::PathBuf, UnixListener) {
        let path = std::env::temp_dir().join(format!(
            "astreactl-client-test-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        (path.clone(), UnixListener::bind(path).unwrap())
    }

    #[test]
    fn command_specific_result_decoding_rejects_empty_null_and_wrong_shapes() {
        let status = serde_json::json!({
            "instance": "test",
            "waylandDisplay": "wayland-1",
            "uptimeMs": 1,
            "sessionState": "active",
            "shutdownState": "running",
            "outputCount": 1,
            "mappedWindowCount": 0,
            "minimizedWindowCount": 0,
            "activeWindow": null,
            "xwayland": {"configured": false, "state": "disabled", "generation": null},
            "control": {"endpointActive": true, "clientCount": 0, "accepted": 1}
        });
        let valid = ControlResponse::success(1, status.clone());
        assert!(matches!(
            decode_command_result("status", valid),
            Ok(AstreactlResult::Status(_))
        ));
        for result in [
            serde_json::json!({}),
            serde_json::Value::Null,
            status["xwayland"].clone(),
        ] {
            let response = ControlResponse::success(1, result);
            assert!(matches!(
                decode_command_result("status", response),
                Err(AstreactlError::MalformedResponse)
            ));
        }
    }

    #[test]
    fn vrr_capabilities_response_reports_transport_without_claiming_instantaneous_hz() {
        let wire=serde_json::json!({
            "policy":"auto","source":"saved","connector":"DP-1","supported":true,"active":false,
            "refreshControl":{
                "method":"pageflip_driven","explicitRateSupported":false,"passiveSignallingSupported":false,
                "activeModeMillihz":164999,"configuredMinHz":48,"rangeSource":"edid"
            }
        });
        let decoded=decode_command_result("display.vrr.get",ControlResponse::success(1,wire.clone())).unwrap();
        assert_eq!(serde_json::to_value(&decoded).unwrap(),wire);
        let human=crate::astreactl::output::human(&decoded);
        assert!(human.contains("pageflip_driven"));
        assert!(human.contains("explicit target: false"));
        assert!(human.contains("164.999 Hz"));
    }

    #[test]
    fn display_vrr_response_round_trips_to_the_same_json_line() {
        for command in ["display.vrr.get", "display.vrr.set"] {
            let wire = serde_json::json!({"policy": "auto", "source": "saved"});
            let decoded = decode_command_result(command, ControlResponse::success(1, wire.clone()))
                .expect("display vrr response");
            assert!(matches!(decoded, AstreactlResult::DisplayVrr(_)));
            assert_eq!(
                serde_json::to_string(&decoded).unwrap(),
                r#"{"policy":"auto","source":"saved"}"#
            );
            assert_eq!(
                crate::astreactl::output::human(&decoded),
                "VRR: auto (saved)"
            );
        }
        let unexpected = serde_json::json!({"policy": "auto", "source": "saved", "extra": 1});
        assert!(matches!(
            decode_command_result("display.vrr.get", ControlResponse::success(1, unexpected)),
            Err(AstreactlError::MalformedResponse)
        ));
    }

    #[test]
    fn window_decoration_policy_response_decodes_to_its_command_type() {
        let response = ControlResponse::success(
            1,
            serde_json::json!({
                "id": 7,
                "policy": "server",
                "effectiveMode": "ServerSide"
            }),
        );

        let decoded = decode_command_result("window.decoration-policy.set", response)
            .expect("window decoration policy response");
        match decoded {
            AstreactlResult::WindowDecorationPolicy(snapshot) => {
                assert_eq!(snapshot.id.0, 7);
                assert_eq!(snapshot.policy, "server");
                assert_eq!(snapshot.effective_mode, "ServerSide");
            }
            _ => panic!("window policy command returned the wrong typed result"),
        }
    }

    #[test]
    fn astreactl_request_accepts_a_window_decoration_policy_v1_response() {
        let (path, listener) = socket();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request_bytes = Vec::new();
            stream.read_to_end(&mut request_bytes).unwrap();
            let request: ControlRequest = serde_json::from_slice(&request_bytes).unwrap();
            assert_eq!(request.command, "window.decoration-policy.set");
            assert_eq!(
                request.args,
                serde_json::json!({"id": 7, "policy": "server"})
            );
            let response = ControlResponse::success(
                request.id,
                serde_json::json!({
                    "id": 7,
                    "policy": "server",
                    "effectiveMode": "ServerSide"
                }),
            );
            stream
                .write_all(&crate::control::encode_response(&response).unwrap())
                .unwrap();
        });

        let result = request_with_args(
            &path,
            "window.decoration-policy.set",
            serde_json::json!({"id": 7, "policy": "server"}),
            Duration::from_secs(1),
        )
        .expect("server result must be accepted by astreactl");

        assert!(matches!(result, AstreactlResult::WindowDecorationPolicy(_)));
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn keyboard_layout_result_decoding_rejects_invalid_snapshot_invariants() {
        let valid = serde_json::json!({
            "effectiveIndex": 1,
            "lockedIndex": 1,
            "layoutCount": 2,
            "layouts": [
                {"index": 0, "name": "Portuguese (Brazil)"},
                {"index": 1, "name": "English (US)"}
            ]
        });
        assert!(matches!(
            decode_command_result(
                "keyboard.layout.get",
                ControlResponse::success(1, valid.clone())
            ),
            Ok(AstreactlResult::KeyboardLayout(_))
        ));

        let mut invalid = valid.clone();
        invalid["layoutCount"] = serde_json::json!(1);
        assert!(matches!(
            decode_command_result("keyboard.layout.get", ControlResponse::success(1, invalid)),
            Err(AstreactlError::MalformedResponse)
        ));

        let mut invalid = valid.clone();
        invalid["layouts"][0]["index"] = serde_json::json!(2);
        assert!(matches!(
            decode_command_result("keyboard.layout.get", ControlResponse::success(1, invalid)),
            Err(AstreactlError::MalformedResponse)
        ));

        let mut invalid = valid.clone();
        invalid["layouts"][1]["index"] = serde_json::json!(0);
        assert!(matches!(
            decode_command_result("keyboard.layout.get", ControlResponse::success(1, invalid)),
            Err(AstreactlError::MalformedResponse)
        ));

        let mut invalid = valid.clone();
        invalid["effectiveIndex"] = serde_json::json!(2);
        assert!(matches!(
            decode_command_result("keyboard.layout.get", ControlResponse::success(1, invalid)),
            Err(AstreactlError::MalformedResponse)
        ));

        let mut invalid = valid;
        invalid["lockedIndex"] = serde_json::json!(2);
        assert!(matches!(
            decode_command_result("keyboard.layout.get", ControlResponse::success(1, invalid)),
            Err(AstreactlError::MalformedResponse)
        ));
    }

    #[test]
    fn keyboard_configuration_result_decoding_validates_nested_layout_and_values() {
        let valid = serde_json::json!({
            "generation": 3,
            "source": "persisted",
            "persistence": "persisted",
            "environmentOverrideActive": false,
            "pending": false,
            "configuration": {
                "rules": null,
                "model": null,
                "layout": "br,us",
                "variant": "abnt2,",
                "options": null,
                "repeatRate": 25,
                "repeatDelay": 600,
                "defaultLayoutIndex": 0
            },
            "layout": {
                "effectiveIndex": 0,
                "lockedIndex": 0,
                "layoutCount": 2,
                "layouts": [
                    {"index": 0, "name": "Portuguese (Brazil)"},
                    {"index": 1, "name": "English (US)"}
                ]
            }
        });
        assert!(matches!(
            decode_command_result(
                "keyboard.config.get",
                ControlResponse::success(1, valid.clone())
            ),
            Ok(AstreactlResult::KeyboardConfiguration(_))
        ));

        let mut invalid = valid.clone();
        invalid["configuration"]["layout"] = serde_json::json!("");
        assert!(matches!(
            decode_command_result("keyboard.config.get", ControlResponse::success(1, invalid)),
            Err(AstreactlError::MalformedResponse)
        ));

        let mut invalid = valid;
        invalid["layout"]["lockedIndex"] = serde_json::json!(2);
        assert!(matches!(
            decode_command_result("keyboard.config.get", ControlResponse::success(1, invalid)),
            Err(AstreactlError::MalformedResponse)
        ));
    }

    #[test]
    fn response_boundary_accepts_exact_frame_and_rejects_same_chunk_overflow() {
        let prefix = br#"{"protocol":"astrea.control","version":1,"id":1,"ok":true,"result":""#;
        let mut exact = Vec::with_capacity(MAX_RESPONSE_BYTES);
        exact.extend_from_slice(prefix);
        exact.resize(MAX_RESPONSE_BYTES - 3, b'a');
        exact.extend_from_slice(b"\"}\n");
        let mut retained = Vec::new();
        assert!(response_chunk(&mut retained, &exact).unwrap().is_some());

        let mut overflow = exact;
        overflow.push(b'x');
        let mut retained = Vec::new();
        assert!(matches!(
            response_chunk(&mut retained, &overflow),
            Err(AstreactlError::ResponseTooLarge)
        ));
    }

    #[test]
    fn accepts_a_complete_newline_frame_without_waiting_for_eof() {
        let (path, listener) = socket();
        let (release_tx, release_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).unwrap();
            stream.write_all(VALID_STATUS_RESPONSE).unwrap();
            let _ = release_rx.recv();
        });
        let response = request(&path, "status", Duration::from_secs(1)).unwrap();
        assert!(matches!(response, AstreactlResult::Status(_)));
        release_tx.send(()).unwrap();
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_a_response_id_mismatch() {
        let (path, listener) = socket();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).unwrap();
            stream
                .write_all(
                    br#"{"protocol":"astrea.control","version":1,"id":2,"ok":true,"result":{} }
"#,
                )
                .unwrap();
        });
        assert!(matches!(
            request(&path, "status", Duration::from_secs(1)),
            Err(AstreactlError::ResponseIdMismatch { .. })
        ));
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_a_response_without_a_newline() {
        let (path, listener) = socket();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).unwrap();
            stream
                .write_all(
                    br#"{"protocol":"astrea.control","version":1,"id":1,"ok":true,"result":{}}"#,
                )
                .unwrap();
        });
        assert!(matches!(
            request(&path, "status", Duration::from_secs(1)),
            Err(AstreactlError::MalformedResponse)
        ));
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_an_endless_response_at_the_bound() {
        let (path, listener) = socket();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).unwrap();
            let bytes = vec![b'x'; MAX_RESPONSE_BYTES + 1];
            let _ = stream.write_all(&bytes);
        });
        assert!(matches!(
            request(&path, "status", Duration::from_secs(2)),
            Err(AstreactlError::ResponseTooLarge)
        ));
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_non_whitespace_after_the_first_frame() {
        let (path, listener) = socket();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).unwrap();
            stream
                .write_all(
                    br#"{"protocol":"astrea.control","version":1,"id":1,"ok":true,"result":{}}
{}"#,
                )
                .unwrap();
        });
        assert!(matches!(
            request(&path, "status", Duration::from_secs(1)),
            Err(AstreactlError::MalformedResponse)
        ));
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_an_unsupported_response_version() {
        let (path, listener) = socket();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).unwrap();
            stream
                .write_all(
                    br#"{"protocol":"astrea.control","version":2,"id":1,"ok":true,"result":{} }
"#,
                )
                .unwrap();
        });
        assert!(matches!(
            request(&path, "status", Duration::from_secs(1)),
            Err(AstreactlError::ProtocolMismatch)
        ));
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn read_timeout_is_a_typed_total_deadline() {
        let (path, listener) = socket();
        let (release_tx, release_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).unwrap();
            let _ = release_rx.recv();
        });
        let result = request(&path, "status", Duration::from_millis(20));
        release_tx.send(()).unwrap();
        assert!(matches!(result, Err(AstreactlError::Timeout)));
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn slow_drip_cannot_extend_the_total_deadline() {
        let (path, listener) = socket();
        let (release_tx, release_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).unwrap();
            let _ = stream.write_all(b"{");
            let _ = release_rx.recv();
        });
        let result = request(&path, "status", Duration::from_millis(30));
        release_tx.send(()).unwrap();
        assert!(matches!(result, Err(AstreactlError::Timeout)));
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }
}
