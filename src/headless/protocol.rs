//! Newline-delimited JSON control protocol shared by the headless server and
//! the `agent` client.

use std::{io, path::PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

/// Longest accepted request line, without the trailing newline.
pub const MAX_REQUEST_LINE_BYTES: usize = 64 * 1024;

pub const DEFAULT_SOCKET_NAME: &str = "oblivion-one-agent";
pub const DEFAULT_SIZE: (u32, u32) = (1920, 1080);
pub const MAX_DIMENSION: u32 = 16384;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

impl MouseButton {
    /// Linux evdev `BTN_*` code.
    pub const fn evdev_code(self) -> u32 {
        match self {
            Self::Left => 0x110,
            Self::Right => 0x111,
            Self::Middle => 0x112,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "middle" => Some(Self::Middle),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
pub enum Request {
    Move {
        x: f64,
        y: f64,
    },
    Button {
        button: MouseButton,
        pressed: bool,
    },
    Click {
        x: f64,
        y: f64,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "one")]
        count: u32,
    },
    Scroll {
        dx: f64,
        dy: f64,
    },
    Key {
        keys: String,
    },
    Type {
        text: String,
    },
    Screenshot {
        path: String,
        /// Wait for the clients to stop committing first (default).
        #[serde(default = "yes")]
        settle: bool,
    },
    /// Fire a shell shortcut (Spotlight, AltTab...) the way a compositor
    /// key binding would.
    Shortcut {
        #[serde(default = "astrea_shell")]
        namespace: String,
        name: String,
    },
    /// Start a program on this instance, inside its private environment.
    Run {
        argv: Vec<String>,
    },
    Info,
    /// An `agent.*` control command, as a real session serves it.
    Agent {
        command: String,
        #[serde(default)]
        args: Value,
    },
    /// Compose one window alone, minimized or covered included.
    WindowShot {
        window: u64,
        path: String,
    },
    Minimize {
        window: u64,
    },
    /// Stop the instance and everything running on it.
    Shutdown,
    /// A viewer frame scaled to fit `max_width` x `max_height`, as raw
    /// XRGB8888 after the JSON line. `since` is the serial the viewer
    /// already shows; an unchanged scene answers without pixels.
    Frame {
        max_width: u32,
        max_height: u32,
        #[serde(default)]
        since: u64,
    },
}

fn astrea_shell() -> String {
    "astrea-shell".to_string()
}

fn yes() -> bool {
    true
}

fn one() -> u32 {
    1
}

pub fn parse_request(line: &str) -> Result<Request, String> {
    serde_json::from_str::<Request>(line).map_err(|error| format!("invalid request: {error}"))
}

/// `{"ok":false,"error":...}` response.
pub fn error_response(message: impl Into<String>) -> Value {
    json!({"ok": false, "error": message.into()})
}

/// Parses `WxH`, e.g. `1920x1080`.
pub fn parse_size(text: &str) -> Result<(u32, u32), String> {
    let (width, height) = text
        .split_once('x')
        .ok_or_else(|| format!("size `{text}` must look like 1920x1080"))?;
    let width: u32 = width
        .parse()
        .map_err(|_| format!("bad width in size `{text}`"))?;
    let height: u32 = height
        .parse()
        .map_err(|_| format!("bad height in size `{text}`"))?;
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(format!(
            "size `{text}` must be between 1 and {MAX_DIMENSION} per side"
        ));
    }
    Ok((width, height))
}

/// `$XDG_RUNTIME_DIR/<socket>.agent.sock`.
pub fn default_control_path(socket_name: &str) -> io::Result<PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is not set"))?;
    Ok(PathBuf::from(runtime_dir).join(format!("{socket_name}.agent.sock")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_size_parses_width_by_height() {
        assert_eq!(parse_size("1920x1080"), Ok((1920, 1080)));
        assert_eq!(parse_size("1280x720"), Ok((1280, 720)));
        assert!(parse_size("1920").is_err());
        assert!(parse_size("1920X1080").is_err());
        assert!(parse_size("0x720").is_err());
        assert!(parse_size("axb").is_err());
        assert!(parse_size("99999x10").is_err());
    }

    #[test]
    fn headless_request_decodes_every_command() {
        assert_eq!(
            parse_request(r#"{"cmd":"move","x":10.5,"y":20}"#),
            Ok(Request::Move { x: 10.5, y: 20.0 })
        );
        assert_eq!(
            parse_request(r#"{"cmd":"button","button":"right","pressed":true}"#),
            Ok(Request::Button {
                button: MouseButton::Right,
                pressed: true
            })
        );
        assert_eq!(
            parse_request(r#"{"cmd":"click","x":1,"y":2}"#),
            Ok(Request::Click {
                x: 1.0,
                y: 2.0,
                button: MouseButton::Left,
                count: 1
            })
        );
        assert_eq!(
            parse_request(r#"{"cmd":"click","x":1,"y":2,"button":"middle","count":2}"#),
            Ok(Request::Click {
                x: 1.0,
                y: 2.0,
                button: MouseButton::Middle,
                count: 2
            })
        );
        assert_eq!(
            parse_request(r#"{"cmd":"scroll","dx":0,"dy":-3}"#),
            Ok(Request::Scroll { dx: 0.0, dy: -3.0 })
        );
        assert_eq!(
            parse_request(r#"{"cmd":"key","keys":"ctrl+shift+t"}"#),
            Ok(Request::Key {
                keys: "ctrl+shift+t".to_string()
            })
        );
        assert_eq!(
            parse_request(r#"{"cmd":"type","text":"hi"}"#),
            Ok(Request::Type {
                text: "hi".to_string()
            })
        );
        assert_eq!(
            parse_request(r#"{"cmd":"screenshot","path":"/tmp/x.png"}"#),
            Ok(Request::Screenshot {
                path: "/tmp/x.png".to_string(),
                settle: true,
            })
        );
        assert_eq!(
            parse_request(r#"{"cmd":"screenshot","path":"/tmp/x.png","settle":false}"#),
            Ok(Request::Screenshot {
                path: "/tmp/x.png".to_string(),
                settle: false,
            })
        );
        assert_eq!(parse_request(r#"{"cmd":"info"}"#), Ok(Request::Info));
    }

    #[test]
    fn headless_request_rejects_unknown_and_incomplete_commands() {
        assert!(parse_request(r#"{"cmd":"explode"}"#).is_err());
        assert!(parse_request(r#"{"cmd":"move","x":1}"#).is_err());
        assert!(parse_request(r#"{"cmd":"button","button":"back","pressed":true}"#).is_err());
        assert!(parse_request("not json").is_err());
    }
}
