//! `oblivion-one agent`: client for a running headless instance.

use std::{
    fs::OpenOptions,
    io::{self, BufRead, BufReader, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::{
    invalid, next_value,
    protocol::{DEFAULT_SOCKET_NAME, MouseButton, default_control_path},
    split_inline,
};

const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long `start` (and auto-start) waits for a new instance's control
/// socket; the shell and its first frames come up within this.
const START_TIMEOUT: Duration = Duration::from_secs(15);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentAction {
    /// One protocol request, sent to the control socket. A missing instance
    /// is started first with default options.
    Send(Value),
    /// Start the instance (no-op when it already runs) with these extra
    /// `headless` arguments.
    Start(Vec<String>),
    /// Stop the instance and everything running on it.
    Stop,
    /// Show the workspace live in a window of the caller's session.
    View,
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
        "shortcut" => {
            let [name] = positional::<1>(rest, "shortcut NAME (e.g. spotlight_toggle)")?;
            AgentAction::Send(json!({"cmd": "shortcut", "name": name}))
        }
        "windows" => {
            positional::<0>(rest, "windows")?;
            agent_command("agent.windows", json!({}))
        }
        "window-shot" => {
            let [window, path] = positional::<2>(rest, "window-shot ID PATH")?;
            let path = absolute_path(&path)?;
            AgentAction::Send(
                json!({"cmd": "windowshot", "window": window_id(&window)?, "path": path}),
            )
        }
        "window-click" => {
            let [window, x, y] = positional::<3>(rest, "window-click ID X Y")?;
            agent_command(
                "agent.click",
                json!({"window": window_id(&window)?, "x": number(&x)?, "y": number(&y)?}),
            )
        }
        "window-move" => {
            let [window, x, y] = positional::<3>(rest, "window-move ID X Y")?;
            agent_command(
                "agent.move",
                json!({"window": window_id(&window)?, "x": number(&x)?, "y": number(&y)?}),
            )
        }
        "window-drag" => {
            let [window, x, y, to_x, to_y] =
                positional::<5>(rest, "window-drag ID X Y TO_X TO_Y")?;
            agent_command(
                "agent.drag",
                json!({
                    "window": window_id(&window)?,
                    "x": number(&x)?,
                    "y": number(&y)?,
                    "to_x": number(&to_x)?,
                    "to_y": number(&to_y)?,
                }),
            )
        }
        "window-scroll" => {
            let [window, x, y, dy] = positional::<4>(rest, "window-scroll ID X Y NOTCHES")?;
            let dy: i32 = dy
                .parse()
                .map_err(|_| invalid(format!("`{dy}` is not a number of notches")))?;
            agent_command(
                "agent.scroll",
                json!({"window": window_id(&window)?, "x": number(&x)?, "y": number(&y)?, "dy": dy}),
            )
        }
        "window-type" => {
            let [window, text] = positional::<2>(rest, "window-type ID TEXT")?;
            agent_command(
                "agent.type",
                json!({"window": window_id(&window)?, "text": text}),
            )
        }
        "window-key" => {
            let [window, keys] = positional::<2>(rest, "window-key ID COMBO")?;
            agent_command(
                "agent.key",
                json!({"window": window_id(&window)?, "keys": keys}),
            )
        }
        "minimize" => {
            let [window] = positional::<1>(rest, "minimize ID")?;
            AgentAction::Send(json!({"cmd": "minimize", "window": window_id(&window)?}))
        }
        "info" => {
            positional::<0>(rest, "info")?;
            AgentAction::Send(json!({"cmd": "info"}))
        }
        "start" => AgentAction::Start(parse_start(rest)?),
        "stop" => {
            positional::<0>(rest, "stop")?;
            AgentAction::Stop
        }
        "view" => {
            positional::<0>(rest, "view")?;
            AgentAction::View
        }
        "run" => {
            let command = rest.strip_prefix(&["--".to_string()][..]).unwrap_or(rest);
            if command.is_empty() {
                return Err(invalid("run needs a command: run -- CMD ARGS..."));
            }
            AgentAction::Send(json!({"cmd": "run", "argv": command}))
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
<start [--size WxH] [--render-node PATH] [--sunshine-input] [--shell CMD | --no-shell] | stop | view | move X Y | click X Y [--button B] [--count N] | button B down|up | scroll DX DY \
| key COMBO | type TEXT | shortcut NAME | screenshot PATH [--no-settle] | info | run -- CMD ARGS...>";

/// `start` accepts the `headless` options that shape a new instance.
fn parse_start(rest: &[String]) -> Result<Vec<String>, io::Error> {
    let mut forwarded = Vec::new();
    let mut index = 0;
    while index < rest.len() {
        let (name, inline) = split_inline(&rest[index]);
        match name {
            "--size" | "--shell" | "--render-node" => {
                let value = next_value(rest, &mut index, inline, name)?;
                if name == "--size" {
                    super::protocol::parse_size(&value).map_err(invalid)?;
                }
                forwarded.push(name.to_string());
                forwarded.push(value);
            }
            "--no-shell" | "--sunshine-input" => forwarded.push(name.to_string()),
            other => return Err(invalid(format!("unknown start option `{other}`"))),
        }
        index += 1;
    }
    Ok(forwarded)
}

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

fn agent_command(command: &str, args: Value) -> AgentAction {
    AgentAction::Send(json!({"cmd": "agent", "command": command, "args": args}))
}

fn window_id(text: &str) -> Result<u64, io::Error> {
    text.parse()
        .map_err(|_| invalid(format!("`{text}` is not a window id")))
}

/// Numeric arguments are validated here so the server only sees numbers.
fn number(text: &str) -> Result<f64, io::Error> {
    text.parse::<f64>()
        .map_err(|_| invalid(format!("`{text}` is not a number")))
}

pub fn run_agent(options: AgentOptions) -> i32 {
    let result = control_path(&options).and_then(|path| match options.action {
        AgentAction::Send(request) => {
            let stream = match connect(&path) {
                Some(stream) => stream,
                None => {
                    let pid = start_instance(&options.socket, &path, &[])?;
                    eprintln!("agent: started headless instance pid={pid}");
                    connect(&path).ok_or("instance started but its control socket is gone")?
                }
            };
            send_request(stream, request)
        }
        AgentAction::Start(arguments) => {
            if connect(&path).is_some() {
                println!("{}", json!({"ok": true, "started": false, "running": true}));
                return Ok(true);
            }
            let pid = start_instance(&options.socket, &path, &arguments)?;
            println!("{}", json!({"ok": true, "started": true, "pid": pid}));
            Ok(true)
        }
        AgentAction::Stop => stop_instance(&path),
        AgentAction::View => {
            if connect(&path).is_none() {
                let pid = start_instance(&options.socket, &path, &[])?;
                eprintln!("agent: started headless instance pid={pid}");
            }
            super::viewer::run_viewer(&path).map(|()| true)
        }
    });
    match result {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(message) => {
            println!("{}", json!({"ok": false, "error": message}));
            1
        }
    }
}

fn control_path(options: &AgentOptions) -> Result<PathBuf, String> {
    match &options.control {
        Some(path) => Ok(path.clone()),
        None => default_control_path(&options.socket).map_err(|error| error.to_string()),
    }
}

/// A live instance's control connection, or `None` when nothing listens.
fn connect(path: &Path) -> Option<UnixStream> {
    UnixStream::connect(path).ok()
}

/// Starts `oblivion-one headless` detached in its own session and waits
/// until it accepts control connections. Returns its pid.
fn start_instance(socket: &str, control: &Path, arguments: &[String]) -> Result<u32, String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let log_path = control.with_file_name(format!("{socket}.headless.log"));
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|error| format!("cannot open {}: {error}", log_path.display()))?;
    let log_err = log.try_clone().map_err(|error| error.to_string())?;
    let mut command = Command::new(executable);
    command
        .arg("headless")
        .arg("--socket")
        .arg(socket)
        .arg("--control")
        .arg(control)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    // SAFETY: setsid is async-signal-safe; it detaches the instance from
    // the caller's terminal and process group so it outlives the caller.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start headless instance: {error}"))?;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if connect(control).is_some() {
            return Ok(child.id());
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "headless instance exited ({status}); see {}",
                log_path.display()
            ));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "headless instance did not open {} within {}s; see {}",
                control.display(),
                START_TIMEOUT.as_secs(),
                log_path.display()
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Asks the instance to shut down and waits until its control socket is
/// gone (it removes the socket after its clients exit).
fn stop_instance(path: &Path) -> Result<bool, String> {
    let Some(stream) = connect(path) else {
        println!("{}", json!({"ok": true, "running": false}));
        return Ok(true);
    };
    let mut stream = stream;
    stream
        .set_read_timeout(Some(RESPONSE_TIMEOUT))
        .map_err(|error| error.to_string())?;
    stream
        .write_all(b"{\"cmd\":\"shutdown\"}\n")
        .map_err(|error| error.to_string())?;
    let mut response = String::new();
    let _ = BufReader::new(stream).read_line(&mut response);
    let deadline = Instant::now() + STOP_TIMEOUT;
    while path.exists() {
        if Instant::now() >= deadline {
            return Err(format!(
                "instance did not stop within {}s",
                STOP_TIMEOUT.as_secs()
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
    println!("{}", json!({"ok": true, "stopped": true}));
    Ok(true)
}

/// Sends one request and prints the response. Returns the server's `ok`.
fn send_request(mut stream: UnixStream, request: Value) -> Result<bool, String> {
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
        assert_eq!(
            send(&["shortcut", "spotlight_toggle"]),
            json!({"cmd":"shortcut","name":"spotlight_toggle"})
        );
    }

    #[test]
    fn headless_agent_start_forwards_instance_options() {
        let action = |args: &[&str]| parse_agent_args(&strings(args)).expect("parse").action;
        assert_eq!(action(&["start"]), AgentAction::Start(Vec::new()));
        assert_eq!(
            action(&["start", "--size=1280x720", "--no-shell"]),
            AgentAction::Start(strings(&["--size", "1280x720", "--no-shell"]))
        );
        assert_eq!(action(&["stop"]), AgentAction::Stop);
        assert_eq!(action(&["view"]), AgentAction::View);
        assert!(parse_agent_args(&strings(&["start", "--size", "huge"])).is_err());
        assert!(parse_agent_args(&strings(&["start", "--bogus"])).is_err());
        assert!(parse_agent_args(&strings(&["stop", "now"])).is_err());
    }

    #[test]
    fn headless_agent_start_forwards_render_node() {
        let options = parse_agent_args(&strings(&[
            "start",
            "--render-node=/dev/dri/renderD128",
            "--sunshine-input",
        ]))
        .expect("GPU instance options");
        let AgentAction::Start(forwarded) = options.action else {
            panic!("expected a start request");
        };
        assert_eq!(
            forwarded,
            strings(&["--render-node", "/dev/dri/renderD128", "--sunshine-input"])
        );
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
            AgentAction::Send(json!({"cmd": "run", "argv": ["zenity", "--info"]}))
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
