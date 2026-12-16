//! `astreactl computer`: an agent's access to the windows of this session.

use std::{path::Path, process::Command, thread, time::Duration};

use serde_json::{Value, json};

use super::client::{self, AstreactlError};

pub const USAGE: &str = "computer status | allow APP_ID | revoke [APP_ID] | windows | \
shot ID PATH.png | move ID X Y | click ID X Y [left|right|middle] | drag ID X Y TO_X TO_Y | \
scroll ID X Y NOTCHES | type ID TEXT | key ID COMBO";

const TERMINALS: [&str; 8] = [
    "kitty",
    "alacritty",
    "foot",
    "konsole",
    "ghostty",
    "wezterm",
    "terminal",
    "xterm",
];
const TIMEOUT: Duration = Duration::from_secs(5);
/// A woken window needs a moment to paint before it is captured.
const PAINT_DELAY: Duration = Duration::from_millis(400);
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Matches how long the compositor keeps a request pending.
const CONFIRM_POLLS: u32 = 60;

fn usage() -> AstreactlError {
    AstreactlError::Usage(USAGE.to_string())
}

fn number<T: std::str::FromStr>(text: &str) -> Result<T, AstreactlError> {
    text.parse()
        .map_err(|_| AstreactlError::Usage(format!("`{text}` is not a valid number")))
}

/// The control command and arguments of a one-request subcommand.
fn request_for(args: &[&str]) -> Result<(&'static str, Value), AstreactlError> {
    Ok(match *args {
        ["status"] => ("agent.status", json!({})),
        ["revoke"] => ("agent.revoke", json!({})),
        ["revoke", app_id] => ("agent.revoke", json!({"app_id": app_id})),
        ["windows"] => ("agent.windows", json!({})),
        ["click", id, x, y] | ["click", id, x, y, "left"] => (
            "agent.click",
            json!({"window": number::<u64>(id)?, "x": number::<f64>(x)?, "y": number::<f64>(y)?}),
        ),
        ["click", id, x, y, button @ ("right" | "middle")] => (
            "agent.click",
            json!({
                "window": number::<u64>(id)?,
                "x": number::<f64>(x)?,
                "y": number::<f64>(y)?,
                "button": button,
            }),
        ),
        ["move", id, x, y] => (
            "agent.move",
            json!({"window": number::<u64>(id)?, "x": number::<f64>(x)?, "y": number::<f64>(y)?}),
        ),
        ["drag", id, x, y, to_x, to_y] => (
            "agent.drag",
            json!({
                "window": number::<u64>(id)?,
                "x": number::<f64>(x)?,
                "y": number::<f64>(y)?,
                "to_x": number::<f64>(to_x)?,
                "to_y": number::<f64>(to_y)?,
            }),
        ),
        ["scroll", id, x, y, notches] => (
            "agent.scroll",
            json!({
                "window": number::<u64>(id)?,
                "x": number::<f64>(x)?,
                "y": number::<f64>(y)?,
                "dy": number::<i32>(notches)?,
            }),
        ),
        ["type", id, text] => (
            "agent.type",
            json!({"window": number::<u64>(id)?, "text": text}),
        ),
        ["key", id, keys] => (
            "agent.key",
            json!({"window": number::<u64>(id)?, "keys": keys}),
        ),
        _ => return Err(usage()),
    })
}

/// Runs one `computer` subcommand and returns what to print.
pub fn run(socket: &Path, args: &[&str]) -> Result<Value, AstreactlError> {
    match *args {
        ["allow", app_id] => allow(socket, app_id),
        ["shot", id, path] => shot(socket, number(id)?, path),
        _ => {
            let (command, arguments) = request_for(args)?;
            if matches!(command, "agent.click" | "agent.scroll" | "agent.drag") {
                arrive(socket, &arguments)?;
            }
            client::request_value(socket, command, arguments, TIMEOUT)
        }
    }
}

/// Lets the agent's pointer travel to where the action happens, so the user
/// sees it arrive first. A drag starts from its first point.
fn arrive(socket: &Path, action: &Value) -> Result<(), AstreactlError> {
    let target = json!({"window": action["window"], "x": action["x"], "y": action["y"]});
    let moved = client::request_value(socket, "agent.move", target, TIMEOUT)?;
    thread::sleep(Duration::from_millis(
        moved["duration_ms"].as_u64().unwrap_or(0),
    ));
    Ok(())
}

/// Files the request and waits for the user to answer it on their keyboard.
fn allow(socket: &Path, app_id: &str) -> Result<Value, AstreactlError> {
    client::request_value(socket, "agent.allow", json!({"app_id": app_id}), TIMEOUT)?;
    let mut question = format!("An agent asks to see and control {app_id}");
    if TERMINALS
        .iter()
        .any(|name| app_id.to_ascii_lowercase().contains(name))
    {
        question.push_str(" (a terminal gives it a full shell)");
    }
    let answer = "Super+Shift+Enter allows; Super+Shift+Esc refuses and ends all agent access";
    eprintln!("{question}. {answer}.");
    // Best effort: the request stands whether or not a notification shows.
    let _ = Command::new("notify-send")
        .args([
            "--app-name=Typhon",
            "--expire-time=30000",
            &question,
            answer,
        ])
        .status();
    for _ in 0..CONFIRM_POLLS {
        thread::sleep(POLL_INTERVAL);
        let status = client::request_value(socket, "agent.status", json!({}), TIMEOUT)?;
        let granted = status["granted"]
            .as_array()
            .is_some_and(|granted| granted.iter().any(|entry| entry == app_id));
        if granted {
            return Ok(json!({"granted": app_id}));
        }
        if status["pending"] != app_id {
            break;
        }
    }
    Ok(json!({"denied": app_id}))
}

/// Captures one window through ext-image-copy-capture.
fn shot(socket: &Path, window: u64, path: &str) -> Result<Value, AstreactlError> {
    let woken = client::request_value(socket, "agent.capture", json!({"window": window}), TIMEOUT)?;
    let identifier = woken["identifier"]
        .as_str()
        .ok_or(AstreactlError::MalformedResponse)?;
    thread::sleep(PAINT_DELAY);
    let status = Command::new("grim")
        .args(["-T", identifier, path])
        .status()
        .map_err(AstreactlError::Transport)?;
    if !status.success() {
        return Err(AstreactlError::Transport(std::io::Error::other(
            "grim could not capture the window",
        )));
    }
    Ok(json!({"path": path}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subcommands_map_to_control_requests() {
        let (command, args) = request_for(&["click", "3", "10", "20.5"]).expect("click");
        assert_eq!(command, "agent.click");
        assert_eq!(args, json!({"window": 3, "x": 10.0, "y": 20.5}));
        let (command, args) = request_for(&["scroll", "3", "1", "2", "-4"]).expect("scroll");
        assert_eq!(command, "agent.scroll");
        assert_eq!(args["dy"], -4);
        assert_eq!(request_for(&["revoke"]).expect("revoke").1, json!({}));
        assert!(request_for(&["click", "x", "1", "2"]).is_err());
        assert!(request_for(&["confirm"]).is_err(), "confirming is physical");
    }
}
