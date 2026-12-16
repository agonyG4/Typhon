//! The `astrea.control` socket that Eclipse clients (Settings) discover under
//! `$XDG_RUNTIME_DIR/astrea/typhon/<instance>/control.sock`. The headless
//! instance has no KMS heads, so it answers the read-only `outputs` query with
//! its one virtual output, lets `windows.rouse` through and refuses everything
//! else.

use std::{
    fs::DirBuilder,
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

use oblivion_one::{
    control::{ControlError, ControlErrorCode, ControlResponse, decode_request},
    control_snapshots::{
        FeatureState, FeatureStateSnapshot, ModeSnapshot, OutputListSnapshot, OutputModeSnapshot,
        OutputMutationCapabilitiesSnapshot, OutputSnapshot, OutputTransformSnapshot,
        PositionSnapshot, ScaleMutationCapabilitySnapshot, TransformMutationCapabilitySnapshot,
    },
};
use serde_json::json;

use super::control::{ControlServer, Reply};

/// The offscreen framebuffer is 8 bits per channel.
const COLOR_DEPTH_BITS: u8 = 8;

/// Binds `<runtime>/astrea/typhon/<instance>/control.sock` with the modes
/// Eclipse's discovery requires (directories 0700, socket 0600).
pub fn bind(runtime: &Path, instance: &str) -> io::Result<ControlServer> {
    let astrea = runtime.join("astrea");
    let typhon = astrea.join("typhon");
    let directory = typhon.join(instance);
    for path in [&astrea, &typhon, &directory] {
        ensure_private_directory(path)?;
    }
    let socket = directory.join("control.sock");
    let server = ControlServer::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(server)
}

fn ensure_private_directory(path: &PathBuf) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = std::fs::symlink_metadata(path)?;
    // SAFETY: geteuid has no preconditions.
    if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a directory owned by this user", path.display()),
        ));
    }
    if metadata.permissions().mode() & 0o777 != 0o700 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Maps one request line to one `astrea.control` response line.
pub fn handle(
    line: &str,
    size: (u32, u32),
    refresh_hz: u32,
    rouse: impl FnOnce(u64, serde_json::Value) -> ControlResponse,
) -> Reply {
    let response = match decode_request(line.as_bytes()) {
        Ok(request) => match request.command.as_str() {
            "outputs" => match serde_json::to_value(output_list(size, refresh_hz)) {
                Ok(result) => ControlResponse::success(request.id, result),
                Err(_) => ControlResponse::failure(
                    request.id,
                    ControlError::new(ControlErrorCode::Internal, "cannot encode outputs"),
                ),
            },
            "windows.rouse" => rouse(request.id, request.args),
            command => ControlResponse::failure(
                request.id,
                ControlError::new(
                    ControlErrorCode::InvalidCommand,
                    format!("`{command}` is not available in the agent workspace"),
                ),
            ),
        },
        Err(_) => ControlResponse::failure(
            0,
            ControlError::new(ControlErrorCode::InvalidRequest, "invalid control request"),
        ),
    };
    serde_json::to_value(response)
        .unwrap_or_else(|_| json!({"ok": false}))
        .into()
}

fn output_list((width, height): (u32, u32), refresh_hz: u32) -> OutputListSnapshot {
    let refresh_millihz = refresh_hz.saturating_mul(1000);
    let unavailable = || FeatureStateSnapshot {
        state: FeatureState::Unavailable,
    };
    let output = OutputSnapshot {
        id: "output-1".to_string(),
        name: "HEADLESS-1".to_string(),
        make: Some("Typhon".to_string()),
        model: Some("Agent workspace".to_string()),
        serial: None,
        enabled: true,
        current_mode: Some(ModeSnapshot {
            id: 1,
            width,
            height,
            refresh_millihz,
        }),
        physical_size_mm: None,
        configuration_generation: 1,
        scale_milli: 1000,
        transform: OutputTransformSnapshot::Normal,
        color_depth_bits: COLOR_DEPTH_BITS,
        mutation_capabilities: OutputMutationCapabilitiesSnapshot {
            mode_selection_supported: false,
            scale: ScaleMutationCapabilitySnapshot {
                supported: false,
                min_milli: None,
                max_milli: None,
                values_milli: Vec::new(),
            },
            transform: TransformMutationCapabilitySnapshot {
                supported: false,
                transforms: Vec::new(),
            },
            enable_disable_supported: false,
            topology_supported: false,
            vrr_mutation_supported: false,
            // Clients require the current depth to be listed even when it
            // cannot change.
            color_depth_bits: vec![COLOR_DEPTH_BITS],
        },
        position: PositionSnapshot { x: 0, y: 0 },
        focused: true,
        backend: "headless".to_string(),
        vrr: unavailable(),
        direct_scanout: unavailable(),
        modes: vec![OutputModeSnapshot {
            id: 1,
            width,
            height,
            refresh_millihz,
            preferred: true,
            interlaced: false,
        }],
        modes_truncated: false,
    };
    OutputListSnapshot {
        outputs: vec![output],
        total: 1,
        truncated: false,
        transaction: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outputs_reports_the_virtual_output() {
        let reply = handle(
            r#"{"protocol":"astrea.control","version":1,"id":4,"command":"outputs","args":{}}"#,
            (1920, 1080),
            60,
            |_, _| unreachable!(),
        );
        assert_eq!(reply.value["ok"], true);
        assert_eq!(reply.value["id"], 4);
        let output = &reply.value["result"]["outputs"][0];
        assert_eq!(output["currentMode"]["width"], 1920);
        assert_eq!(output["currentMode"]["refreshMillihz"], 60_000);
        assert_eq!(output["backend"], "headless");
        assert_eq!(output["mutationCapabilities"]["colorDepthBits"], json!([8]));
    }

    #[test]
    fn other_commands_are_refused() {
        let reply = handle(
            r#"{"protocol":"astrea.control","version":1,"id":5,"command":"vrr.get","args":{}}"#,
            (1920, 1080),
            60,
            |_, _| unreachable!(),
        );
        assert_eq!(reply.value["ok"], false);
        assert_eq!(reply.value["error"]["code"], "invalid_command");
    }

    #[test]
    fn bind_creates_private_directories_and_socket() {
        let runtime =
            std::env::temp_dir().join(format!("typhon-headless-control-{}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        let server = bind(&runtime, "agent-test").unwrap();
        let directory = runtime.join("astrea/typhon/agent-test");
        for path in [
            runtime.join("astrea"),
            runtime.join("astrea/typhon"),
            directory.clone(),
        ] {
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        let socket = directory.join("control.sock");
        assert_eq!(
            std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(server);
        assert!(!socket.exists());
        std::fs::remove_dir_all(&runtime).unwrap();
    }
}
