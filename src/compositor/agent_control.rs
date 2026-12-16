//! The `agent.*` control commands.

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::*;
use crate::agent_keys::{combo_sequence, parse_key_combo, text_sequence};
use crate::control::{ControlCommand, ControlError, ControlErrorCode, ControlResponse};

/// Longest text one `agent.type` accepts. Its events must fit the socket buffer
/// of a stalled client, which would otherwise be disconnected.
const MAX_TYPE_CHARS: usize = 1000;
const MAX_SCROLL_NOTCHES: i32 = 100;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AllowArgs {
    app_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeArgs {
    app_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowArgs {
    window: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClickArgs {
    window: u64,
    x: f64,
    y: f64,
    #[serde(default)]
    button: Button,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Button {
    #[default]
    Left,
    Right,
    Middle,
}

impl Button {
    /// The evdev button code.
    fn code(&self) -> u32 {
        match self {
            Self::Left => 0x110,
            Self::Right => 0x111,
            Self::Middle => 0x112,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveArgs {
    window: u64,
    x: f64,
    y: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DragArgs {
    window: u64,
    x: f64,
    y: f64,
    to_x: f64,
    to_y: f64,
    #[serde(default)]
    button: Button,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScrollArgs {
    window: u64,
    x: f64,
    y: f64,
    #[serde(default)]
    dx: i32,
    #[serde(default)]
    dy: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TypeArgs {
    window: u64,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyArgs {
    window: u64,
    keys: String,
}

struct Failure(ControlErrorCode, String);

impl From<&'static str> for Failure {
    fn from(code: &'static str) -> Self {
        let kind = match code {
            "not_granted" | "session_locked" | "application_not_grantable" => {
                ControlErrorCode::Unauthorized
            }
            _ => ControlErrorCode::InvalidRequest,
        };
        Self(kind, code.to_string())
    }
}

fn arguments<T: DeserializeOwned>(args: Value) -> Result<T, Failure> {
    serde_json::from_value(args)
        .map_err(|error| Failure(ControlErrorCode::InvalidArgument, error.to_string()))
}

fn window_id(raw: u64) -> Result<WindowId, Failure> {
    WindowId::from_raw(raw).ok_or_else(|| "not_granted".into())
}

impl OwnCompositorServer {
    pub fn dispatch_agent_control(
        &mut self,
        request_id: u64,
        command: ControlCommand,
        args: Value,
        now_ns: u64,
    ) -> ControlResponse {
        let result = self.run_agent_command(command, args, now_ns);
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wayland_clients();
        match result {
            Ok(value) => ControlResponse::success(request_id, value),
            Err(Failure(code, message)) => {
                ControlResponse::failure(request_id, ControlError::new(code, message))
            }
        }
    }

    fn run_agent_command(
        &mut self,
        command: ControlCommand,
        args: Value,
        now_ns: u64,
    ) -> Result<Value, Failure> {
        let state = &mut self.state;
        match command {
            ControlCommand::AgentStatus => {
                arguments::<NoArgs>(args)?;
                Ok(json!({
                    "granted": state.agent_granted(),
                    "pending": state.agent_pending(now_ns),
                }))
            }
            ControlCommand::AgentAllow => {
                let AllowArgs { app_id } = arguments(args)?;
                state.agent_request_grant(&app_id, now_ns)?;
                Ok(json!({"pending": app_id}))
            }
            ControlCommand::AgentRevoke => {
                let RevokeArgs { app_id } = arguments(args)?;
                state.agent_revoke(app_id.as_deref());
                Ok(json!({}))
            }
            ControlCommand::AgentWindows => {
                arguments::<NoArgs>(args)?;
                Ok(json!({
                    "windows": state
                        .agent_windows()
                        .into_iter()
                        .map(|window| json!({
                            "id": window.id.get(),
                            "app_id": window.app_id,
                            "title": window.title,
                            "minimized": window.minimized,
                            "user_busy": window.user_busy,
                        }))
                        .collect::<Vec<_>>(),
                }))
            }
            ControlCommand::AgentCapture => {
                let window = window_id(arguments::<WindowArgs>(args)?.window)?;
                state.agent_drive(window, now_ns)?;
                // The caller captures this ext-foreign-toplevel itself, after
                // giving the woken window a moment to paint.
                Ok(json!({
                    "identifier": state.ext_toplevel_identifiers.identifier(window),
                }))
            }
            ControlCommand::AgentClick => {
                let args: ClickArgs = arguments(args)?;
                let window = window_id(args.window)?;
                state.agent_drive(window, now_ns)?;
                state.agent_click(window, args.x, args.y, args.button.code())?;
                state.agent_show_pointer(window, (args.x, args.y), true, None, now_ns);
                Ok(json!({}))
            }
            ControlCommand::AgentMove => {
                let args: MoveArgs = arguments(args)?;
                let window = window_id(args.window)?;
                state.agent_drive(window, now_ns)?;
                state.agent_move(window, args.x, args.y)?;
                let duration_ns =
                    state.agent_show_pointer(window, (args.x, args.y), false, None, now_ns);
                // Lets the caller act when the pointer visibly arrives.
                Ok(json!({"duration_ms": duration_ns / 1_000_000}))
            }
            ControlCommand::AgentDrag => {
                let args: DragArgs = arguments(args)?;
                let window = window_id(args.window)?;
                if !args.to_x.is_finite() || !args.to_y.is_finite() {
                    return Err("point_out_of_range".into());
                }
                let (from, to) = ((args.x, args.y), (args.to_x, args.to_y));
                state.agent_drive(window, now_ns)?;
                state.agent_drag(window, from, to, args.button.code())?;
                let duration_ns = state.agent_show_pointer(window, from, true, Some(to), now_ns);
                Ok(json!({"duration_ms": duration_ns / 1_000_000}))
            }
            ControlCommand::AgentScroll => {
                let args: ScrollArgs = arguments(args)?;
                let window = window_id(args.window)?;
                let range = -MAX_SCROLL_NOTCHES..=MAX_SCROLL_NOTCHES;
                if !range.contains(&args.dx) || !range.contains(&args.dy) {
                    return Err("scroll_out_of_range".into());
                }
                state.agent_drive(window, now_ns)?;
                state.agent_scroll(window, args.x, args.y, args.dx, args.dy)?;
                state.agent_show_pointer(window, (args.x, args.y), false, None, now_ns);
                Ok(json!({}))
            }
            ControlCommand::AgentType => {
                let args: TypeArgs = arguments(args)?;
                let window = window_id(args.window)?;
                if args.text.chars().count() > MAX_TYPE_CHARS {
                    return Err("text_too_long".into());
                }
                let sequence = text_sequence(&args.text)
                    .map_err(|error| Failure(ControlErrorCode::InvalidArgument, error))?;
                state.agent_drive(window, now_ns)?;
                state.agent_keys(window, &sequence)?;
                // Said rather than refused: only some applications get it wrong.
                if args.text.chars().any(|ch| u32::from(ch) > 0xffff) {
                    return Ok(json!({
                        "warning": "Chromium-based applications mistype emoji and other \
                                    characters beyond U+FFFF",
                    }));
                }
                Ok(json!({}))
            }
            ControlCommand::AgentKey => {
                let args: KeyArgs = arguments(args)?;
                let window = window_id(args.window)?;
                let invalid = |error| Failure(ControlErrorCode::InvalidArgument, error);
                let sequence = parse_key_combo(&args.keys)
                    .and_then(|combo| combo_sequence(&combo))
                    .map_err(invalid)?;
                state.agent_drive(window, now_ns)?;
                state.agent_keys(window, &sequence)?;
                Ok(json!({}))
            }
            _ => Err("not_an_agent_command".into()),
        }
    }
}
