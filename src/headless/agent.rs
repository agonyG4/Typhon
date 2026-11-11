//! `oblivion-one agent`: client for a running headless instance.

use std::{
    fs::OpenOptions,
    io::{self, BufRead, BufReader, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use serde_json::{Value, json};

use super::{
    invalid, next_value,
    protocol::{DEFAULT_SOCKET_NAME, MouseButton, default_control_path},
    split_inline,
};

const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentAction {
    /// One protocol request, sent to the control socket.
    Send(Value),
    /// Spawn a program on the headless display.
    Run(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentOptions {
    pub socket: String,
    pub control: Option<PathBuf>,
    pub action: AgentAction,
}

pub fn parse_agent_args(args: &[String]) -> Result<AgentOptions, io::Error> {
    let mut socket = DEFAULT_SOCKET_NAME.to_string();
    let mut control = None;
    let mut index = 0;
    while index < args.len() {
        let (name, inline) = split_inline(&args[index]);
        match name {
            "--socket" => socket = next_value(args, &mut index, inline, name)?,
            "--control" => {
                control = Some(PathBuf::from(next_value(args, &mut index, inline, name)?));
            }
            _ => break,
        }
        index += 1;
    }

    let Some(subcommand) = args.get(index).map(String::as_str) else {
        return Err(invalid(USAGE));
    };
    let rest = &args[index + 1..];
    let action = match subcommand {
        "move" => {
            let [x, y] = positional::<2>(rest, "move X Y")?;
            AgentAction::Send(json!({"cmd": "move", "x": number(&x)?, "y": number(&y)?}))
        }
        "click" => parse_click(rest)?,
        "button" => {
            let [name, state] = positional::<2>(rest, "button left|right|middle down|up")?;
            let button = MouseButton::parse(&name)
                .ok_or_else(|| invalid(format!("unknown button `{name}`")))?;
            let pressed = match state.as_str() {
                "down" => true,
                "up" => false,
                other => return Err(invalid(format!("expected down or up, got `{other}`"))),
            };
            AgentAction::Send(json!({
                "cmd": "button",
                "button": button_name(button),
                "pressed": pressed,
            }))
        }
        "scroll" => {
            let [dx, dy] = positional::<2>(rest, "scroll DX DY")?;
            AgentAction::Send(json!({"cmd": "scroll", "dx": number(&dx)?, "dy": number(&dy)?}))
        }
        "key" => {
            let [combo] = positional::<1>(rest, "key COMBO")?;
            AgentAction::Send(json!({"cmd": "key", "keys": combo}))
        }
        "type" => {
            let [text] = positional::<1>(rest, "type TEXT")?;
            AgentAction::Send(json!({"cmd": "type", "text": text}))
        }
        "screenshot" => {
            let settle = !rest.iter().any(|arg| arg == "--no-settle");
            let rest: Vec<String> = rest
                .iter()
                .filter(|arg| *arg != "--no-settle")
                .cloned()
                .collect();
            let [path] = positional::<1>(&rest, "screenshot PATH [--no-settle]")?;
            let path = absolute_path(&path)?;
            AgentAction::Send(json!({"cmd": "screenshot", "path": path, "settle": settle}))
        }
        "info" => {
            positional::<0>(rest, "info")?;
            AgentAction::Send(json!({"cmd": "info"}))
        }
        "run" => {
            let command = rest.strip_prefix(&["--".to_string()][..]).unwrap_or(rest);
            if command.is_empty() {
                return Err(invalid("run needs a command: run -- CMD ARGS..."));
            }
            AgentAction::Run(command.to_vec())
        }
        other => return Err(invalid(format!("unknown agent command `{other}`\n{USAGE}"))),
    };
    Ok(AgentOptions {
        socket,
        control,
        action,
    })
}

const USAGE: &str = "usage: oblivion-one agent [--socket NAME | --control PATH] \
<move X Y | click X Y [--button B] [--count N] | button B down|up | scroll DX DY \
| key COMBO | type TEXT | screenshot PATH [--no-settle] | info | run -- CMD ARGS...>";

fn parse_click(rest: &[String]) -> Result<AgentAction, io::Error> {
    let mut positionals = Vec::new();
    let mut button = MouseButton::Left;
    let mut count: u32 = 1;
    let mut index = 0;
    while index < rest.len() {
        match rest[index].as_str() {
            "--button" => {
                index += 1;
                let name = rest
                    .get(index)
                    .ok_or_else(|| invalid("--button needs a value"))?;
                button = MouseButton::parse(name)
                    .ok_or_else(|| invalid(format!("unknown button `{name}`")))?;
            }
            "--count" => {
                index += 1;
                let text = rest
                    .get(index)
                    .ok_or_else(|| invalid("--count needs a value"))?;
                count = text
                    .parse()
                    .map_err(|_| invalid(format!("bad count `{text}`")))?;
            }
            other => positionals.push(other.to_string()),
        }
        index += 1;
    }
    let [x, y] = positional::<2>(&positionals, "click X Y [--button B] [--count N]")?;
    Ok(AgentAction::Send(json!({
        "cmd": "click",
        "x": number(&x)?,
        "y": number(&y)?,
        "button": button_name(button),
        "count": count,
    })))
}

fn button_name(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
    }
}

/// Exactly `N` positional arguments.
fn positional<const N: usize>(values: &[String], usage: &str) -> Result<[String; N], io::Error> {
    values
        .to_vec()
        .try_into()
        .map_err(|_| invalid(format!("usage: agent {usage}")))
}

fn absolute_path(text: &str) -> Result<String, io::Error> {
    let path = Path::new(text);
    if path.is_absolute() {
        return Ok(text.to_string());
    }
    let joined = std::env::current_dir()?.join(path);
    Ok(joined.display().to_string())
}

/// Numeric arguments are validated here so the server only sees numbers.
fn number(text: &str) -> Result<f64, io::Error> {
    text.parse::<f64>()
        .map_err(|_| invalid(format!("`{text}` is not a number")))
}

pub fn run_agent(options: AgentOptions) -> i32 {
    let result = match options.action {
        AgentAction::Send(request) => send_request(&options.socket, options.control, request),
        AgentAction::Run(command) => run_program(&options.socket, &command),
    };
    match result {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(message) => {
            println!("{}", json!({"ok": false, "error": message}));
            1
        }
    }
}

/// Returns the server's `ok` flag.
fn send_request(socket: &str, control: Option<PathBuf>, request: Value) -> Result<bool, String> {
    let path = match control {
        Some(path) => path,
        None => default_control_path(socket).map_err(|error| error.to_string())?,
    };
    let mut stream = UnixStream::connect(&path).map_err(|error| {
        format!(
            "cannot connect to {}: {error} (is `oblivion-one headless` running?)",
            path.display()
        )
    })?;
    stream
        .set_read_timeout(Some(RESPONSE_TIMEOUT))
        .map_err(|error| error.to_string())?;
    let mut line = request.to_string();
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|error| error.to_string())?;

    let mut response = String::new();
    BufReader::new(stream)
        .read_line(&mut response)
        .map_err(|error| error.to_string())?;
    if response.is_empty() {
        return Err("control socket closed without a response".to_string());
    }
    let response = response.trim_end().to_string();
    let parsed: Value = serde_json::from_str(&response)
        .map_err(|error| format!("bad response `{response}`: {error}"))?;
    println!("{response}");
    Ok(parsed.get("ok") == Some(&Value::Bool(true)))
}

/// Spawns `command` detached on the headless display. Returns `ok`.
fn run_program(socket: &str, command: &[String]) -> Result<bool, String> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "XDG_RUNTIME_DIR is not set".to_string())?;
    let log_path = PathBuf::from(runtime_dir).join(format!("{socket}.run.log"));
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|error| format!("cannot open {}: {error}", log_path.display()))?;
    let log_err = log.try_clone().map_err(|error| error.to_string())?;

    let mut child = Command::new(&command[0]);
    child
        .args(&command[1..])
        .env("WAYLAND_DISPLAY", socket)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("GDK_BACKEND", "wayland")
        .env("QT_QPA_PLATFORM", "wayland")
        .env("MOZ_ENABLE_WAYLAND", "1")
        .env("GSK_RENDERER", "cairo")
        .env("LIBGL_ALWAYS_SOFTWARE", "1")
        .env_remove("DISPLAY")
        // Never inherit a handle onto the user's own session.
        .env_remove("WAYLAND_SOCKET")
        .env_remove("XDG_ACTIVATION_TOKEN")
        .env_remove("DESKTOP_STARTUP_ID")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .process_group(0);
    let spawned = child
        .spawn()
        .map_err(|error| format!("cannot start `{}`: {error}", command[0]))?;
    println!(
        "{}",
        json!({
            "ok": true,
            "pid": spawned.id(),
            "log": log_path.display().to_string(),
        })
    );
    io::stdout().flush().map_err(|error| error.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn send(args: &[&str]) -> Value {
        match parse_agent_args(&strings(args)).expect("parse").action {
            AgentAction::Send(value) => value,
            other => panic!("expected a request, got {other:?}"),
        }
    }

    #[test]
    fn headless_agent_maps_subcommands_to_requests() {
        assert_eq!(
            send(&["move", "10", "20.5"]),
            json!({"cmd":"move","x":10.0,"y":20.5})
        );
        assert_eq!(
            send(&["click", "3", "4", "--button", "right", "--count", "2"]),
            json!({"cmd":"click","x":3.0,"y":4.0,"button":"right","count":2})
        );
        assert_eq!(
            send(&["button", "left", "down"]),
            json!({"cmd":"button","button":"left","pressed":true})
        );
        assert_eq!(
            send(&["scroll", "0", "-3"]),
            json!({"cmd":"scroll","dx":0.0,"dy":-3.0})
        );
        assert_eq!(
            send(&["key", "ctrl+t"]),
            json!({"cmd":"key","keys":"ctrl+t"})
        );
        assert_eq!(send(&["info"]), json!({"cmd":"info"}));
    }

    #[test]
    fn headless_agent_honours_socket_and_control_options() {
        let options = parse_agent_args(&strings(&["--socket", "s1", "info"])).expect("parse");
        assert_eq!(options.socket, "s1");
        assert_eq!(options.control, None);
        let options =
            parse_agent_args(&strings(&["--control=/tmp/c.sock", "info"])).expect("parse");
        assert_eq!(options.control, Some(PathBuf::from("/tmp/c.sock")));
    }

    #[test]
    fn headless_agent_run_takes_command_after_separator() {
        let options =
            parse_agent_args(&strings(&["run", "--", "zenity", "--info"])).expect("parse");
        assert_eq!(
            options.action,
            AgentAction::Run(strings(&["zenity", "--info"]))
        );
        assert!(parse_agent_args(&strings(&["run", "--"])).is_err());
    }

    #[test]
    fn headless_agent_rejects_bad_arguments() {
        assert!(parse_agent_args(&strings(&["move", "1"])).is_err());
        assert!(parse_agent_args(&strings(&["move", "x", "1"])).is_err());
        assert!(parse_agent_args(&strings(&["button", "back", "down"])).is_err());
        assert!(parse_agent_args(&strings(&["button", "left", "sideways"])).is_err());
        assert!(parse_agent_args(&strings(&["click", "1", "2", "--count", "many"])).is_err());
        assert!(parse_agent_args(&strings(&["frobnicate"])).is_err());
        assert!(parse_agent_args(&[]).is_err());
    }

    #[test]
    fn headless_agent_screenshot_path_becomes_absolute() {
        let value = send(&["screenshot", "shot.png"]);
        let path = value["path"].as_str().expect("path");
        assert!(Path::new(path).is_absolute());
        assert!(path.ends_with("shot.png"));
        assert_eq!(
            send(&["screenshot", "/tmp/a.png"]),
            json!({"cmd":"screenshot","path":"/tmp/a.png","settle":true})
        );
        assert_eq!(
            send(&["screenshot", "--no-settle", "/tmp/a.png"]),
            json!({"cmd":"screenshot","path":"/tmp/a.png","settle":false})
        );
    }
}
