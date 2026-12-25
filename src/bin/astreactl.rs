mod support {
    pub use oblivion_one::astreactl::*;
}

use oblivion_one::cursor_theme::{validate_cursor_size, validate_cursor_theme};
use std::{path::PathBuf, process::ExitCode, time::Duration};
use support::{
    client::{self, AstreactlError},
    discovery, output, wallpaper,
};

#[derive(Debug, Default)]
struct KeyboardConfigureOptions {
    rules: Option<String>,
    model: Option<String>,
    layout: Option<String>,
    variant: Option<String>,
    options: Option<String>,
    repeat_rate: Option<String>,
    repeat_delay: Option<String>,
    default_layout_index: Option<String>,
    num_lock: Option<String>,
    clear_rules: bool,
    clear_model: bool,
    clear_variant: bool,
    clear_options: bool,
}

impl KeyboardConfigureOptions {
    fn has_any(&self) -> bool {
        self.rules.is_some()
            || self.model.is_some()
            || self.layout.is_some()
            || self.variant.is_some()
            || self.options.is_some()
            || self.repeat_rate.is_some()
            || self.repeat_delay.is_some()
            || self.default_layout_index.is_some()
            || self.num_lock.is_some()
            || self.clear_rules
            || self.clear_model
            || self.clear_variant
            || self.clear_options
    }
}

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("astreactl: {error}");
            ExitCode::from(exit_code(&error))
        }
    }
}

/// `astreactl call [--socket PATH] METHOD [JSON]`: one raw control request.
fn run_call(args: &[String]) -> Result<u8, AstreactlError> {
    let mut socket = None;
    let mut rest = Vec::new();
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--socket" {
            index += 1;
            let value = args
                .get(index)
                .ok_or_else(|| AstreactlError::Usage("missing value for --socket".to_string()))?;
            socket = Some(PathBuf::from(value));
        } else {
            rest.push(args[index].clone());
        }
        index += 1;
    }
    let (method, payload) = match rest.as_slice() {
        [method] => (method.as_str(), serde_json::json!({})),
        [method, payload] => (
            method.as_str(),
            serde_json::from_str(payload)
                .map_err(|_| AstreactlError::Usage("call arguments must be JSON".to_string()))?,
        ),
        _ => {
            return Err(AstreactlError::Usage(
                "usage: astreactl call [--socket PATH] METHOD [JSON]".to_string(),
            ));
        }
    };
    let path = discovery::discover_socket(None, socket.as_deref())?;
    let result = client::request_value(&path, method, payload, Duration::from_secs(5))?;
    println!(
        "{}",
        serde_json::to_string(&result).map_err(|_| AstreactlError::MalformedResponse)?
    );
    Ok(0)
}

fn run(args: Vec<String>) -> Result<u8, AstreactlError> {
    // The agent workspace has its own argument grammar (`--size`, `--count`,
    // `run -- CMD`), so it is routed before the global option parser.
    if args.first().map(String::as_str) == Some("agent") {
        return run_agent(&args[1..]);
    }
    // Text and key combos may start with `-`, so this one skips the global
    // option parser as well.
    if args.first().map(String::as_str) == Some("computer") {
        return run_computer(&args[1..]);
    }
    // `call METHOD [JSON]` sends any control method and prints its JSON result,
    // so tuning tools can drive controls that have no dedicated subcommand.
    if args.first().map(String::as_str) == Some("call") {
        return run_call(&args[1..]);
    }
    let mut json = false;
    let mut instance = None;
    let mut socket = None;
    let mut timeout = Duration::from_secs(2);
    let mut timeout_supplied = false;
    let mut positionals = Vec::new();
    let mut cursor_theme = None;
    let mut cursor_size = None;
    let mut wallpaper_fit = None;
    let mut keyboard_configure = KeyboardConfigureOptions::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => {
                if json {
                    return Err(AstreactlError::Usage("duplicate --json".to_string()));
                }
                json = true;
            }
            "--instance" => {
                index += 1;
                if instance.is_some() {
                    return Err(AstreactlError::Usage("duplicate --instance".to_string()));
                }
                let value = args.get(index).ok_or_else(|| {
                    AstreactlError::Usage("missing value for --instance".to_string())
                })?;
                if value.starts_with('-') {
                    return Err(AstreactlError::Usage(
                        "missing value for --instance".to_string(),
                    ));
                }
                instance = Some(value.clone());
            }
            "--socket" => {
                index += 1;
                if socket.is_some() {
                    return Err(AstreactlError::Usage("duplicate --socket".to_string()));
                }
                let value = args.get(index).ok_or_else(|| {
                    AstreactlError::Usage("missing value for --socket".to_string())
                })?;
                if value.starts_with('-') {
                    return Err(AstreactlError::Usage(
                        "missing value for --socket".to_string(),
                    ));
                }
                socket = Some(PathBuf::from(value));
            }
            "--timeout" => {
                index += 1;
                if timeout_supplied {
                    return Err(AstreactlError::Usage("duplicate --timeout".to_string()));
                }
                let value = args.get(index).ok_or_else(|| {
                    AstreactlError::Usage("missing value for --timeout".to_string())
                })?;
                if value.starts_with('-') {
                    return Err(AstreactlError::Usage(
                        "missing value for --timeout".to_string(),
                    ));
                }
                timeout = parse_timeout(value)?;
                timeout_supplied = true;
            }
            "-h" | "--help" => {
                println!(
                    "astreactl [global options] <version|status|doctor|performance|outputs|windows|activewindow|window decoration-policy ID server|client-preference|keyboard config|keyboard configure|keyboard layout|keyboard next|keyboard previous|keyboard set INDEX|cursor ...|decoration ...|effects reload|effects planner legacy|regional|effects retained [on|off]|blur ...|corners get|corners set RADIUS|animation get|animation set JSON|presentation get|presentation set triple=MODE worker=MODE|presentation trace start PATH|presentation trace stop|saturation get|reset|set PERCENT|display-power get|on|off|vrr get [connector=NAME|app=ID]|vrr capabilities connector=NAME|vrr set off|auto|on|inherit [connector=NAME|app=ID]|wallpaper ...|wallframe snapshot PATH|computer status|allow APP|revoke|windows|shot|click|scroll|type|key|agent start|stop|view|screenshot PATH|click X Y|type TEXT|key COMBO|shortcut NAME|run -- CMD|info ...>"
                );
                return Ok(0);
            }
            "-V" | "--version" => {
                if args.len() != 1 {
                    return Err(AstreactlError::Usage(
                        "--version cannot be combined with a command".to_string(),
                    ));
                }
                println!("astreactl {}", env!("CARGO_PKG_VERSION"));
                return Ok(0);
            }
            value if value.starts_with('-') => {
                if matches!(
                    value,
                    "--theme"
                        | "--size"
                        | "--fit"
                        | "--rules"
                        | "--model"
                        | "--layout"
                        | "--variant"
                        | "--options"
                        | "--repeat-rate"
                        | "--repeat-delay"
                        | "--num-lock"
                        | "--default-layout-index"
                        | "--default-layout"
                ) {
                    index += 1;
                    let argument = args.get(index).ok_or_else(|| {
                        AstreactlError::Usage(format!("missing value for {value}"))
                    })?;
                    if argument.starts_with('-') {
                        return Err(AstreactlError::Usage(format!("missing value for {value}")));
                    }
                    if value == "--theme" {
                        if cursor_theme.is_some() {
                            return Err(AstreactlError::Usage(
                                "duplicate cursor --theme".to_string(),
                            ));
                        }
                        cursor_theme = Some(argument.clone());
                    } else if value == "--size" {
                        if cursor_size.is_some() {
                            return Err(AstreactlError::Usage(
                                "duplicate cursor --size".to_string(),
                            ));
                        }
                        cursor_size = Some(argument.clone());
                    } else if value == "--fit" {
                        if wallpaper_fit.is_some() {
                            return Err(AstreactlError::Usage(
                                "duplicate wallpaper --fit".to_string(),
                            ));
                        }
                        wallpaper_fit = Some(argument.clone());
                    } else {
                        let destination = match value {
                            "--rules" => &mut keyboard_configure.rules,
                            "--model" => &mut keyboard_configure.model,
                            "--layout" => &mut keyboard_configure.layout,
                            "--variant" => &mut keyboard_configure.variant,
                            "--options" => &mut keyboard_configure.options,
                            "--repeat-rate" => &mut keyboard_configure.repeat_rate,
                            "--repeat-delay" => &mut keyboard_configure.repeat_delay,
                            "--num-lock" => &mut keyboard_configure.num_lock,
                            "--default-layout-index" | "--default-layout" => {
                                &mut keyboard_configure.default_layout_index
                            }
                            _ => unreachable!("matched keyboard configuration option"),
                        };
                        if destination.is_some() {
                            return Err(AstreactlError::Usage(format!(
                                "duplicate keyboard option {value}"
                            )));
                        }
                        *destination = Some(argument.clone());
                    }
                } else if matches!(
                    value,
                    "--clear-rules" | "--clear-model" | "--clear-variant" | "--clear-options"
                ) {
                    let destination = match value {
                        "--clear-rules" => &mut keyboard_configure.clear_rules,
                        "--clear-model" => &mut keyboard_configure.clear_model,
                        "--clear-variant" => &mut keyboard_configure.clear_variant,
                        "--clear-options" => &mut keyboard_configure.clear_options,
                        _ => unreachable!("matched keyboard clear option"),
                    };
                    if *destination {
                        return Err(AstreactlError::Usage(format!(
                            "duplicate keyboard option {value}"
                        )));
                    }
                    *destination = true;
                } else {
                    return Err(AstreactlError::Usage(format!("unknown option {value}")));
                }
            }
            value => positionals.push(value.to_string()),
        }
        index += 1;
    }
    if instance.is_some() && socket.is_some() {
        return Err(AstreactlError::Usage(
            "--instance and --socket cannot be combined".to_string(),
        ));
    }
    let command = positionals
        .first()
        .ok_or_else(|| AstreactlError::Usage("missing command".to_string()))?;
    if command == "wallpaper" {
        if keyboard_configure.has_any() {
            return Err(AstreactlError::Usage(
                "keyboard configuration options require a keyboard command".to_string(),
            ));
        }
        if instance.is_some() || socket.is_some() {
            return Err(AstreactlError::Usage(
                "wallpaper commands use the secure Paper endpoint and do not accept Typhon socket options".to_string(),
            ));
        }
        if cursor_theme.is_some() || cursor_size.is_some() {
            return Err(AstreactlError::Usage(
                "wallpaper commands do not accept cursor options".to_string(),
            ));
        }
        let (action, arguments) = parse_wallpaper_command(&positionals[1..], wallpaper_fit)?;
        let wallpaper_timeout = if timeout_supplied {
            timeout
        } else {
            wallpaper::DEFAULT_WALLPAPER_TIMEOUT
        };
        let result = wallpaper::request(action, arguments, wallpaper_timeout)?;
        if json {
            println!(
                "{}",
                serde_json::to_string(&result).map_err(|_| AstreactlError::MalformedResponse)?
            );
        } else {
            println!("{}", output::human(&result));
        }
        return Ok(0);
    }
    let (display_command, wire_command, request_args) = if command == "cursor" {
        if keyboard_configure.has_any() {
            return Err(AstreactlError::Usage(
                "keyboard configuration options require a keyboard command".to_string(),
            ));
        }
        parse_cursor_command(&positionals[1..], cursor_theme, cursor_size)?
    } else if command == "decoration" {
        if keyboard_configure.has_any() {
            return Err(AstreactlError::Usage(
                "keyboard configuration options require a keyboard command".to_string(),
            ));
        }
        if cursor_theme.is_some() || cursor_size.is_some() {
            return Err(AstreactlError::Usage(
                "decoration command does not accept cursor options".to_string(),
            ));
        }
        parse_decoration_command(&positionals[1..])?
    } else if command == "window" {
        if keyboard_configure.has_any()
            || cursor_theme.is_some()
            || cursor_size.is_some()
            || wallpaper_fit.is_some()
        {
            return Err(AstreactlError::Usage(
                "window commands do not accept unrelated options".to_string(),
            ));
        }
        parse_window_command(&positionals[1..])?
    } else if command == "effects" {
        if keyboard_configure.has_any() {
            return Err(AstreactlError::Usage(
                "keyboard configuration options require a keyboard command".to_string(),
            ));
        }
        if cursor_theme.is_some() || cursor_size.is_some() || wallpaper_fit.is_some() {
            return Err(AstreactlError::Usage(
                "effects commands do not accept cursor or wallpaper options".to_string(),
            ));
        }
        parse_effects_command(&positionals[1..])?
    } else if command == "corners" {
        if positionals.len() == 1 && positionals[0] == "get" {
            ("corners", "corners.get", serde_json::json!({}))
        } else if positionals.len() == 2 && positionals[0] == "set" {
            let radius = positionals[1].parse::<f32>().map_err(|_| {
                AstreactlError::Usage("corners set requires a numeric radius".to_string())
            })?;
            (
                "corners",
                "corners.set",
                serde_json::json!({ "radius": radius }),
            )
        } else {
            return Err(AstreactlError::Usage(
                "corners command requires get or set RADIUS".to_string(),
            ));
        }
    } else if command == "blur" {
        if keyboard_configure.has_any() {
            return Err(AstreactlError::Usage(
                "keyboard configuration options require a keyboard command".to_string(),
            ));
        }
        if cursor_theme.is_some() || cursor_size.is_some() || wallpaper_fit.is_some() {
            return Err(AstreactlError::Usage(
                "blur commands do not accept cursor or wallpaper options".to_string(),
            ));
        }
        parse_blur_command(&positionals[1..])?
    } else if command == "presentation" {
        if keyboard_configure.has_any()
            || cursor_theme.is_some()
            || cursor_size.is_some()
            || wallpaper_fit.is_some()
        {
            return Err(AstreactlError::Usage(
                "presentation commands do not accept unrelated options".to_string(),
            ));
        }
        parse_presentation_command(&positionals[1..])?
    } else if command == "nightshift" {
        if keyboard_configure.has_any()
            || cursor_theme.is_some()
            || cursor_size.is_some()
            || wallpaper_fit.is_some()
        {
            return Err(AstreactlError::Usage(
                "nightshift commands do not accept unrelated options".to_string(),
            ));
        }
        parse_nightshift_command(&positionals[1..])?
    } else if command == "saturation" {
        if keyboard_configure.has_any()
            || cursor_theme.is_some()
            || cursor_size.is_some()
            || wallpaper_fit.is_some()
        {
            return Err(AstreactlError::Usage(
                "saturation commands do not accept unrelated options".to_string(),
            ));
        }
        parse_saturation_command(&positionals[1..])?
    } else if command == "wallframe" {
        if keyboard_configure.has_any()
            || cursor_theme.is_some()
            || cursor_size.is_some()
            || wallpaper_fit.is_some()
        {
            return Err(AstreactlError::Usage(
                "wallframe commands do not accept unrelated options".to_string(),
            ));
        }
        parse_wallframe_command(&positionals[1..])?
    } else if command == "vrr" {
        if keyboard_configure.has_any()
            || cursor_theme.is_some()
            || cursor_size.is_some()
            || wallpaper_fit.is_some()
        {
            return Err(AstreactlError::Usage(
                "vrr commands do not accept unrelated options".to_string(),
            ));
        }
        parse_vrr_command(&positionals[1..])?
    } else if command == "display-power" {
        if keyboard_configure.has_any()
            || cursor_theme.is_some()
            || cursor_size.is_some()
            || wallpaper_fit.is_some()
        {
            return Err(AstreactlError::Usage(
                "display-power commands do not accept unrelated options".to_string(),
            ));
        }
        parse_display_power_command(&positionals[1..])?
    } else if command == "whitepoint" {
        if keyboard_configure.has_any()
            || cursor_theme.is_some()
            || cursor_size.is_some()
            || wallpaper_fit.is_some()
        {
            return Err(AstreactlError::Usage(
                "whitepoint commands do not accept unrelated options".to_string(),
            ));
        }
        parse_whitepoint_command(&positionals[1..])?
    } else if command == "animation" {
        if keyboard_configure.has_any()
            || cursor_theme.is_some()
            || cursor_size.is_some()
            || wallpaper_fit.is_some()
        {
            return Err(AstreactlError::Usage(
                "animation commands do not accept unrelated options".to_string(),
            ));
        }
        parse_animation_command(&positionals[1..])?
    } else if command == "keyboard" {
        if cursor_theme.is_some() || cursor_size.is_some() || wallpaper_fit.is_some() {
            return Err(AstreactlError::Usage(
                "keyboard commands do not accept cursor or wallpaper options".to_string(),
            ));
        }
        if positionals
            .get(1)
            .is_some_and(|subcommand| subcommand == "configure")
        {
            parse_keyboard_configure_command(&positionals[1..], keyboard_configure)?
        } else {
            if keyboard_configure.has_any() {
                return Err(AstreactlError::Usage(
                    "keyboard configuration options require keyboard configure".to_string(),
                ));
            }
            parse_keyboard_command(&positionals[1..])?
        }
    } else {
        if positionals.len() != 1
            || cursor_theme.is_some()
            || cursor_size.is_some()
            || wallpaper_fit.is_some()
            || keyboard_configure.has_any()
        {
            return Err(AstreactlError::Usage(
                "multiple commands are not allowed".to_string(),
            ));
        }
        let wire_command = match command.as_str() {
            "activewindow" => "active-window",
            "version" | "status" | "doctor" | "performance" | "outputs" | "windows" => {
                command.as_str()
            }
            _ => return Err(AstreactlError::Usage(format!("unknown command {command}"))),
        };
        (command.as_str(), wire_command, serde_json::json!({}))
    };
    let path = discovery::discover_socket(instance.as_deref(), socket.as_deref())?;
    let request_args = if command == "keyboard"
        && positionals
            .get(1)
            .is_some_and(|subcommand| subcommand == "configure")
    {
        merge_keyboard_configuration(&path, request_args, timeout)?
    } else {
        request_args
    };
    let result = client::request_with_args(&path, wire_command, request_args, timeout)?;
    if json {
        println!(
            "{}",
            serde_json::to_string(&result).map_err(|_| AstreactlError::MalformedResponse)?
        );
    } else {
        println!("{}", output::human(&result));
    }
    if display_command == "doctor"
        && matches!(&result, oblivion_one::control_snapshots::AstreactlResult::Doctor(snapshot) if !snapshot.healthy)
    {
        return Ok(7);
    }
    Ok(0)
}

fn parse_nightshift_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    const USAGE: &str = "nightshift takes get, off, or set kelvin=K";
    match positionals.first().map(String::as_str) {
        Some("get") if positionals.len() == 1 => Ok((
            "nightshift",
            "display.nightshift.get",
            serde_json::json!({}),
        )),
        Some("off") if positionals.len() == 1 => Ok((
            "nightshift",
            "display.nightshift.set",
            serde_json::json!({"off": true}),
        )),
        Some("set") if positionals.len() == 2 => {
            let kelvin: f64 = positionals[1]
                .strip_prefix("kelvin=")
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| AstreactlError::Usage(USAGE.to_string()))?;
            Ok((
                "nightshift",
                "display.nightshift.set",
                serde_json::json!({"kelvin": kelvin}),
            ))
        }
        _ => Err(AstreactlError::Usage(USAGE.to_string())),
    }
}

fn parse_display_power_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    let (wire, args) = match positionals {
        [get] if get == "get" => ("display.power.get", serde_json::json!({})),
        [on] if on == "on" => ("display.power.set", serde_json::json!({"on": true})),
        [off] if off == "off" => ("display.power.set", serde_json::json!({"on": false})),
        _ => {
            return Err(AstreactlError::Usage(
                "display-power takes get, on or off".to_string(),
            ));
        }
    };
    Ok(("display-power", wire, args))
}

fn parse_saturation_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    const USAGE: &str = "saturation takes get, reset, or set PERCENT (0-200)";
    match positionals {
        [get] if get == "get" => Ok((
            "saturation",
            "display.saturation.get",
            serde_json::json!({}),
        )),
        [reset] if reset == "reset" => Ok((
            "saturation",
            "display.saturation.set",
            serde_json::json!({"reset": true}),
        )),
        [set, percent] if set == "set" => {
            let percent: f64 = percent
                .trim_end_matches('%')
                .parse()
                .ok()
                .filter(|value: &f64| (0.0..=200.0).contains(value))
                .ok_or_else(|| AstreactlError::Usage(USAGE.to_string()))?;
            Ok((
                "saturation",
                "display.saturation.set",
                serde_json::json!({"saturation": percent / 100.0}),
            ))
        }
        _ => Err(AstreactlError::Usage(USAGE.to_string())),
    }
}

fn parse_vrr_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    const USAGE: &str = "vrr get [connector=NAME|app=ID] | capabilities connector=NAME | set off|auto|on|inherit [connector=NAME|app=ID]";
    let mut values: Vec<&str> = positionals.iter().map(String::as_str).collect();
    let scope = values.last().and_then(|v| {
        v.strip_prefix("connector=")
            .map(|name| ("connector", name))
            .or_else(|| v.strip_prefix("app=").map(|id| ("appId", id)))
    });
    if let Some((key, value)) = scope {
        let valid = if key == "connector" {
            oblivion_one::display_vrr::valid_vrr_connector(value)
        } else {
            oblivion_one::display_vrr::valid_vrr_app_id(value)
        };
        if !valid {
            return Err(AstreactlError::Usage(USAGE.into()));
        }
        values.pop();
    }
    let mut args = serde_json::Map::new();
    if let Some((key, value)) = scope {
        args.insert(key.into(), serde_json::json!(value));
    }
    let policy = match values[..] {
        ["get"] => return Ok(("vrr", "display.vrr.get", serde_json::Value::Object(args))),
        ["capabilities"] if scope.is_some_and(|(key, _)| key == "connector") => {
            args.insert("capabilities".into(), serde_json::json!(true));
            return Ok(("vrr", "display.vrr.get", serde_json::Value::Object(args)));
        }
        ["set", policy] | [policy] => policy,
        _ => return Err(AstreactlError::Usage(USAGE.into())),
    };
    if oblivion_one::display_vrr::parse_vrr_policy(policy).is_none()
        && !(policy == "inherit" && scope.is_some())
    {
        return Err(AstreactlError::Usage(USAGE.into()));
    }
    args.insert("policy".into(), serde_json::json!(policy));
    Ok(("vrr", "display.vrr.set", serde_json::Value::Object(args)))
}

fn parse_whitepoint_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    const USAGE: &str = "whitepoint takes get, reset, or set kelvin=K | set x=X y=Y";
    match positionals.first().map(String::as_str) {
        Some("get") if positionals.len() == 1 => Ok((
            "whitepoint",
            "display.whitepoint.get",
            serde_json::json!({}),
        )),
        Some("reset") if positionals.len() == 1 => Ok((
            "whitepoint",
            "display.whitepoint.set",
            serde_json::json!({"reset": true}),
        )),
        Some("set") if positionals.len() > 1 => {
            let mut args = serde_json::Map::new();
            for assignment in &positionals[1..] {
                let (key, value) = assignment
                    .split_once('=')
                    .ok_or_else(|| AstreactlError::Usage(USAGE.to_string()))?;
                if !matches!(key, "kelvin" | "x" | "y") {
                    return Err(AstreactlError::Usage(USAGE.to_string()));
                }
                let value: f64 = value
                    .parse()
                    .map_err(|_| AstreactlError::Usage(USAGE.to_string()))?;
                args.insert(key.to_string(), serde_json::Value::from(value));
            }
            Ok((
                "whitepoint",
                "display.whitepoint.set",
                serde_json::Value::Object(args),
            ))
        }
        _ => Err(AstreactlError::Usage(USAGE.to_string())),
    }
}

fn parse_presentation_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    let subcommand = positionals
        .first()
        .ok_or_else(|| AstreactlError::Usage("missing presentation subcommand".to_string()))?;
    match subcommand.as_str() {
        "trace" => match (positionals.get(1).map(String::as_str), positionals.len()) {
            (Some("start"), 3) => {
                let path = std::path::absolute(&positionals[2]).map_err(|_| {
                    AstreactlError::Usage("presentation trace start needs a file path".to_string())
                })?;
                Ok((
                    "presentation",
                    "presentation.trace.start",
                    serde_json::json!({ "path": path.to_string_lossy() }),
                ))
            }
            (Some("stop"), 2) => Ok((
                "presentation",
                "presentation.trace.stop",
                serde_json::json!({}),
            )),
            _ => Err(AstreactlError::Usage(
                "presentation trace takes start PATH or stop".to_string(),
            )),
        },
        "get" if positionals.len() == 1 => Ok((
            "presentation",
            "presentation.policy.get",
            serde_json::json!({}),
        )),
        "set" if positionals.len() > 1 => {
            let mut args = serde_json::Map::new();
            for assignment in &positionals[1..] {
                let (key, value) = assignment.split_once('=').ok_or_else(|| {
                    AstreactlError::Usage(
                        "presentation set takes triple=, worker=, held=, grant=, start=, resize=, visual=, preready-cursor=, reactive-cursor=, motion-batch= and/or plan-reuse=VALUE"
                            .to_string(),
                    )
                })?;
                let key = match key {
                    "triple" => "tripleBuffering",
                    "worker" => "kmsWorker",
                    "held" => "heldCommits",
                    "grant" => "creditGrant",
                    "start" => "renderStart",
                    "resize" => "resizeConfigure",
                    "visual" => "resizeVisual",
                    "preready-cursor" => "preReadyCursorBypass",
                    "reactive-cursor" => "reactiveCursorLatch",
                    "motion-batch" => "pointerMotionBatching",
                    "plan-reuse" => "planReuse",
                    _ => {
                        return Err(AstreactlError::Usage(format!(
                            "unknown presentation policy {key}"
                        )));
                    }
                };
                args.insert(key.to_string(), serde_json::Value::from(value));
            }
            Ok((
                "presentation",
                "presentation.policy.set",
                serde_json::Value::Object(args),
            ))
        }
        "get" => Err(AstreactlError::Usage(
            "presentation get takes no arguments".to_string(),
        )),
        "set" => Err(AstreactlError::Usage(
            "presentation set takes triple=, worker=, held=, grant=, start=, resize=, visual=, preready-cursor=, reactive-cursor=, motion-batch= and/or plan-reuse=VALUE".to_string(),
        )),
        _ => Err(AstreactlError::Usage(format!(
            "unknown presentation subcommand {subcommand}"
        ))),
    }
}

fn parse_animation_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    let subcommand = positionals
        .first()
        .ok_or_else(|| AstreactlError::Usage("missing animation subcommand".to_string()))?;
    match subcommand.as_str() {
        "get" if positionals.len() == 1 => {
            Ok(("animation", "animation.config.get", serde_json::json!({})))
        }
        "set" if positionals.len() == 2 => {
            let value: serde_json::Value = serde_json::from_str(&positionals[1]).map_err(|_| {
                AstreactlError::Usage(
                    "animation set requires a JSON configuration object".to_string(),
                )
            })?;
            if !value.is_object() {
                return Err(AstreactlError::Usage(
                    "animation set requires a JSON configuration object".to_string(),
                ));
            }
            Ok(("animation", "animation.config.set", value))
        }
        "get" => Err(AstreactlError::Usage(
            "animation get takes no arguments".to_string(),
        )),
        "set" => Err(AstreactlError::Usage(
            "animation set requires exactly one JSON configuration object".to_string(),
        )),
        _ => Err(AstreactlError::Usage(format!(
            "unknown animation subcommand {subcommand}"
        ))),
    }
}

fn parse_keyboard_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    let subcommand = positionals
        .first()
        .ok_or_else(|| AstreactlError::Usage("missing keyboard subcommand".to_string()))?;
    match subcommand.as_str() {
        "config" => {
            if positionals.len() != 1 {
                return Err(AstreactlError::Usage(
                    "keyboard config takes no extra arguments".to_string(),
                ));
            }
            Ok(("keyboard", "keyboard.config.get", serde_json::json!({})))
        }
        "layout" => {
            if positionals.len() != 1 {
                return Err(AstreactlError::Usage(
                    "keyboard layout takes no extra arguments".to_string(),
                ));
            }
            Ok(("keyboard", "keyboard.layout.get", serde_json::json!({})))
        }
        "next" | "previous" => {
            if positionals.len() != 1 {
                return Err(AstreactlError::Usage(
                    "keyboard next/previous takes no extra arguments".to_string(),
                ));
            }
            let wire = if subcommand == "next" {
                "keyboard.layout.next"
            } else {
                "keyboard.layout.previous"
            };
            Ok(("keyboard", wire, serde_json::json!({})))
        }
        "set" => {
            if positionals.len() != 2 {
                return Err(AstreactlError::Usage(
                    "keyboard set requires exactly one non-negative index".to_string(),
                ));
            }
            let index = positionals[1].parse::<u32>().map_err(|_| {
                AstreactlError::Usage(
                    "keyboard layout index must be a non-negative integer".to_string(),
                )
            })?;
            Ok((
                "keyboard",
                "keyboard.layout.set",
                serde_json::json!({"index": index}),
            ))
        }
        _ => Err(AstreactlError::Usage(format!(
            "unknown keyboard subcommand {subcommand}"
        ))),
    }
}

fn parse_keyboard_configure_command(
    positionals: &[String],
    options: KeyboardConfigureOptions,
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    if positionals.len() != 1 {
        return Err(AstreactlError::Usage(
            "keyboard configure accepts typed configuration options only".to_string(),
        ));
    }
    if options.clear_rules && options.rules.is_some()
        || options.clear_model && options.model.is_some()
        || options.clear_variant && options.variant.is_some()
        || options.clear_options && options.options.is_some()
    {
        return Err(AstreactlError::Usage(
            "a keyboard field cannot be set and cleared together".to_string(),
        ));
    }
    let mut args = serde_json::Map::new();
    for (name, value) in [
        ("rules", options.rules),
        ("model", options.model),
        ("layout", options.layout),
        ("variant", options.variant),
        ("options", options.options),
        ("repeatRate", options.repeat_rate),
        ("repeatDelay", options.repeat_delay),
        ("defaultLayoutIndex", options.default_layout_index),
        ("numLock", options.num_lock),
    ] {
        if let Some(value) = value {
            let json_value = match name {
                "repeatRate" | "repeatDelay" => serde_json::Value::Number(
                    value
                        .parse::<i32>()
                        .map_err(|_| AstreactlError::Usage(format!("invalid keyboard {name}")))?
                        .into(),
                ),
                "defaultLayoutIndex" => serde_json::Value::Number(
                    value
                        .parse::<u32>()
                        .map_err(|_| {
                            AstreactlError::Usage(
                                "invalid keyboard default layout index".to_string(),
                            )
                        })?
                        .into(),
                ),
                "numLock" => serde_json::Value::Bool(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(AstreactlError::Usage(
                            "keyboard --num-lock takes on or off".to_string(),
                        ));
                    }
                }),
                _ => serde_json::Value::String(value),
            };
            args.insert(name.to_string(), json_value);
        }
    }
    for name in ["rules", "model", "variant", "options"] {
        let clear = match name {
            "rules" => options.clear_rules,
            "model" => options.clear_model,
            "variant" => options.clear_variant,
            "options" => options.clear_options,
            _ => false,
        };
        if clear {
            args.insert(name.to_string(), serde_json::Value::Null);
        }
    }
    Ok((
        "keyboard",
        "keyboard.config.set",
        serde_json::Value::Object(args),
    ))
}

fn merge_keyboard_configuration(
    path: &std::path::Path,
    partial: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value, AstreactlError> {
    let current =
        client::request_with_args(path, "keyboard.config.get", serde_json::json!({}), timeout)?;
    let snapshot = match current {
        oblivion_one::control_snapshots::AstreactlResult::KeyboardConfiguration(snapshot) => {
            snapshot
        }
        _ => return Err(AstreactlError::MalformedResponse),
    };
    let mut merged = serde_json::to_value(snapshot.configuration)
        .map_err(|_| AstreactlError::MalformedResponse)?;
    let Some(partial) = partial.as_object() else {
        return Err(AstreactlError::MalformedResponse);
    };
    let Some(merged) = merged.as_object_mut() else {
        return Err(AstreactlError::MalformedResponse);
    };
    for (name, value) in partial {
        merged.insert(name.clone(), value.clone());
    }
    Ok(serde_json::Value::Object(merged.clone()))
}

fn parse_wallframe_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    match positionals {
        [subcommand, json] if subcommand == "color" => {
            let args = serde_json::from_str(json).map_err(|_| {
                AstreactlError::Usage("wallframe color needs adjustment JSON".into())
            })?;
            Ok(("wallframe", "wallpaper.color.set", args))
        }
        [subcommand, path] if subcommand == "preview" || subcommand == "preview-stop" => {
            let path = std::path::absolute(path)
                .map_err(|_| AstreactlError::Usage("wallframe preview requires a path".into()))?;
            Ok((
                "wallframe",
                "wallframe.snapshot",
                serde_json::json!({"path":path.to_string_lossy(),"preview":true,"stop":subcommand=="preview-stop"}),
            ))
        }
        [subcommand, path, output] if subcommand == "snapshot" => {
            let path = std::path::absolute(path).map_err(|_| {
                AstreactlError::Usage("wallframe snapshot needs a file path".into())
            })?;
            let output_id: u64 = output.parse().map_err(|_| {
                AstreactlError::Usage(
                    "wallframe snapshot output must be a numeric output ID".into(),
                )
            })?;
            Ok((
                "wallframe",
                "wallframe.snapshot",
                serde_json::json!({"path":path.to_string_lossy(),"output_id":output_id}),
            ))
        }
        [subcommand, path] if subcommand == "snapshot" => {
            let path = std::path::absolute(path).map_err(|_| {
                AstreactlError::Usage("wallframe snapshot needs a file path".to_string())
            })?;
            Ok((
                "wallframe",
                "wallframe.snapshot",
                serde_json::json!({ "path": path.to_string_lossy() }),
            ))
        }
        _ => Err(AstreactlError::Usage(
            "wallframe takes snapshot PATH".to_string(),
        )),
    }
}

fn parse_wallpaper_command(
    positionals: &[String],
    fit: Option<String>,
) -> Result<(&'static str, serde_json::Value), AstreactlError> {
    let subcommand = positionals
        .first()
        .ok_or_else(|| AstreactlError::Usage("missing wallpaper subcommand".to_string()))?;
    match subcommand.as_str() {
        "get" | "list" | "reset" | "default" => {
            if positionals.len() != 1 || fit.is_some() {
                return Err(AstreactlError::Usage(
                    "wallpaper get/list/reset/default take no extra arguments".to_string(),
                ));
            }
            let action = match subcommand.as_str() {
                "get" => "get",
                "list" => "list",
                "reset" => "reset",
                _ => "default",
            };
            Ok((action, serde_json::json!({})))
        }
        "set" => {
            if positionals.len() != 2 {
                return Err(AstreactlError::Usage(
                    "wallpaper set requires exactly one path or ID".to_string(),
                ));
            }
            let fit = fit.unwrap_or_else(|| "cover".to_string()).to_lowercase();
            if !matches!(
                fit.as_str(),
                "cover" | "contain" | "stretch" | "center" | "tile"
            ) {
                return Err(AstreactlError::Usage("invalid wallpaper fit".to_string()));
            }
            let target = &positionals[1];
            let mut arguments = if target.starts_with("astrea://wallpaper/") {
                serde_json::json!({"id": target})
            } else {
                serde_json::json!({"source": target})
            };
            arguments["fit"] = serde_json::json!(fit);
            arguments["kind"] = serde_json::json!("image");
            arguments["scope"] = serde_json::json!("global");
            Ok(("set", arguments))
        }
        "import" => {
            if positionals.len() != 2 {
                return Err(AstreactlError::Usage(
                    "wallpaper import requires exactly one path".to_string(),
                ));
            }
            let fit = fit.unwrap_or_else(|| "cover".to_string()).to_lowercase();
            if !matches!(
                fit.as_str(),
                "cover" | "contain" | "stretch" | "center" | "tile"
            ) {
                return Err(AstreactlError::Usage("invalid wallpaper fit".to_string()));
            }
            Ok((
                "import",
                serde_json::json!({"path": positionals[1], "fit": fit}),
            ))
        }
        _ => Err(AstreactlError::Usage(format!(
            "unknown wallpaper subcommand {subcommand}"
        ))),
    }
}

fn parse_decoration_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    let subcommand = positionals
        .first()
        .ok_or_else(|| AstreactlError::Usage("missing decoration subcommand".to_string()))?;
    match subcommand.as_str() {
        "status" | "reload" | "list" => {
            if positionals.len() != 1 {
                return Err(AstreactlError::Usage(
                    "decoration command takes no extra arguments".to_string(),
                ));
            }
            let wire = match subcommand.as_str() {
                "status" => "decoration.status",
                "reload" => "decoration.reload",
                _ => "decoration.list",
            };
            Ok(("decoration", wire, serde_json::json!({})))
        }
        "set-theme" => {
            if positionals.len() != 2 {
                return Err(AstreactlError::Usage(
                    "decoration set-theme requires exactly one theme".to_string(),
                ));
            }
            Ok((
                "decoration",
                "decoration.set-theme",
                serde_json::json!({"theme": positionals[1]}),
            ))
        }
        _ => Err(AstreactlError::Usage(format!(
            "unknown decoration command {subcommand}"
        ))),
    }
}

fn parse_window_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    if positionals.len() == 4 && positionals[0] == "move" {
        let id = positionals[1]
            .parse::<u64>()
            .ok()
            .filter(|id| *id != 0)
            .ok_or_else(|| AstreactlError::Usage("invalid window ID".to_string()))?;
        let coordinate = |value: &String| {
            value
                .parse::<i32>()
                .map_err(|_| AstreactlError::Usage("window move requires integer X Y".to_string()))
        };
        return Ok((
            "window.move",
            "window.move",
            serde_json::json!({"id": id, "x": coordinate(&positionals[2])?, "y": coordinate(&positionals[3])?}),
        ));
    }
    if positionals.len() != 3 || positionals[0] != "decoration-policy" {
        return Err(AstreactlError::Usage(
            "window command requires decoration-policy ID server|client-preference or move ID X Y"
                .to_string(),
        ));
    }
    let id = positionals[1]
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .ok_or_else(|| AstreactlError::Usage("invalid window ID".to_string()))?;
    let policy = match positionals[2].as_str() {
        "server" => "server",
        "client-preference" => "client_preference",
        _ => {
            return Err(AstreactlError::Usage(
                "window decoration policy must be server or client-preference".to_string(),
            ));
        }
    };
    Ok((
        "window.decoration-policy.set",
        "window.decoration-policy.set",
        serde_json::json!({"id": id, "policy": policy}),
    ))
}

fn parse_effects_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    if positionals.len() == 1 && positionals[0] == "reload" {
        return Ok(("effects", "effects.reload", serde_json::json!({})));
    }
    if positionals.len() == 2 && positionals[0] == "planner" {
        let planner = positionals[1].as_str();
        if planner != "legacy" && planner != "regional" {
            return Err(AstreactlError::Usage(
                "effects planner must be legacy or regional".to_string(),
            ));
        }
        return Ok((
            "effects",
            "effects.planner.set",
            serde_json::json!({"planner": planner}),
        ));
    }
    if positionals.first().map(String::as_str) == Some("retained")
        && let Some(release) = positionals
            .get(1)
            .and_then(|arg| arg.strip_prefix("release="))
    {
        let early = match release {
            "early" => true,
            "present" => false,
            _ => {
                return Err(AstreactlError::Usage(
                    "effects retained release=early|present".to_string(),
                ));
            }
        };
        return Ok((
            "effects",
            "effects.retained",
            serde_json::json!({"early_release": early}),
        ));
    }
    if positionals.first().map(String::as_str) == Some("retained")
        && let Some((name, value)) = positionals.get(1).and_then(|arg| {
            ["checkpoint", "fusion", "coverage"]
                .into_iter()
                .find_map(|name| {
                    arg.strip_prefix(&format!("{name}="))
                        .map(|v| (name, v.to_string()))
                })
        })
    {
        let enabled = match value.as_str() {
            "on" => true,
            "off" => false,
            _ => {
                return Err(AstreactlError::Usage(format!(
                    "effects retained {name}=on|off"
                )));
            }
        };
        return Ok((
            "effects",
            "effects.retained",
            serde_json::json!({ name: enabled }),
        ));
    }
    if positionals.first().map(String::as_str) == Some("retained")
        && let Some(shared) = positionals
            .get(1)
            .and_then(|arg| arg.strip_prefix("shared="))
    {
        let shared = match shared {
            "on" => true,
            "off" => false,
            _ => {
                return Err(AstreactlError::Usage(
                    "effects retained shared=on|off".to_string(),
                ));
            }
        };
        return Ok((
            "effects",
            "effects.retained",
            serde_json::json!({"shared": shared}),
        ));
    }
    if positionals.first().map(String::as_str) == Some("retained")
        && let Some(full) = positionals.get(1).and_then(|arg| arg.strip_prefix("full="))
    {
        let full = match full {
            "on" => true,
            "off" => false,
            _ => {
                return Err(AstreactlError::Usage(
                    "effects retained full=on|off".to_string(),
                ));
            }
        };
        return Ok((
            "effects",
            "effects.retained",
            serde_json::json!({"full_repaint": full}),
        ));
    }
    if positionals.first().map(String::as_str) == Some("retained")
        && let Some(frames) = positionals
            .get(1)
            .and_then(|arg| arg.strip_prefix("trace="))
    {
        let usage =
            || AstreactlError::Usage("effects retained trace=FRAMES[@X,Y[,W,H]]".to_string());
        let (frames, exec) = match frames.strip_suffix(",exec") {
            Some(frames) => (frames, true),
            None => (frames, false),
        };
        let (frames, probe, probe_size) = match frames.split_once('@') {
            Some((frames, probe)) => {
                let parts = probe
                    .split(',')
                    .map(|part| part.parse::<u32>().map_err(|_| usage()))
                    .collect::<Result<Vec<_>, _>>()?;
                match parts.as_slice() {
                    [x, y] => (frames, serde_json::json!([x, y]), serde_json::Value::Null),
                    [x, y, w, h] => (frames, serde_json::json!([x, y]), serde_json::json!([w, h])),
                    _ => return Err(usage()),
                }
            }
            None => (frames, serde_json::Value::Null, serde_json::Value::Null),
        };
        let frames = frames.parse::<u64>().map_err(|_| usage())?;
        return Ok((
            "effects",
            "effects.retained",
            serde_json::json!({"trace": frames, "probe": probe, "probe_size": probe_size, "exec": exec}),
        ));
    }
    if positionals.first().map(String::as_str) == Some("retained") && positionals.len() <= 2 {
        let enabled = match positionals.get(1).map(String::as_str) {
            None => serde_json::Value::Null,
            Some("on") => serde_json::Value::Bool(true),
            Some("off") => serde_json::Value::Bool(false),
            Some(_) => {
                return Err(AstreactlError::Usage(
                    "effects retained takes on or off".to_string(),
                ));
            }
        };
        return Ok((
            "effects",
            "effects.retained",
            serde_json::json!({"enabled": enabled}),
        ));
    }
    if positionals.first().map(String::as_str) == Some("passes") && positionals.len() <= 2 {
        let passes = match positionals.get(1).map(String::as_str) {
            None => serde_json::Value::Null,
            Some("default") => serde_json::json!(0),
            Some(value) => match value.parse::<u8>() {
                Ok(passes @ 1..=6) => serde_json::json!(passes),
                _ => {
                    return Err(AstreactlError::Usage(
                        "effects passes takes 1..6 or default".to_string(),
                    ));
                }
            },
        };
        return Ok((
            "effects",
            "effects.passes",
            serde_json::json!({"passes": passes}),
        ));
    }
    Err(AstreactlError::Usage(
        "effects command requires reload, planner legacy|regional, retained [on|off] or passes [1..6|default]"
            .to_string(),
    ))
}

fn parse_blur_command(
    positionals: &[String],
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    if positionals.len() != 1 {
        return Err(AstreactlError::Usage(
            "blur command requires status or reload".to_string(),
        ));
    }
    match positionals[0].as_str() {
        "status" => Ok(("blur", "blur.status", serde_json::json!({}))),
        "reload" => Ok(("blur", "blur.reload", serde_json::json!({}))),
        _ => Err(AstreactlError::Usage(
            "blur command requires status or reload".to_string(),
        )),
    }
}

fn parse_cursor_command(
    positionals: &[String],
    theme: Option<String>,
    size: Option<String>,
) -> Result<(&'static str, &'static str, serde_json::Value), AstreactlError> {
    let subcommand = positionals
        .first()
        .ok_or_else(|| AstreactlError::Usage("missing cursor subcommand".to_string()))?;
    match subcommand.as_str() {
        "get" | "reload" => {
            if positionals.len() != 1 || theme.is_some() || size.is_some() {
                return Err(AstreactlError::Usage(
                    "cursor command does not accept these arguments".to_string(),
                ));
            }
            if subcommand == "get" {
                Ok(("cursor", "cursor.get", serde_json::json!({})))
            } else {
                Ok(("cursor", "cursor.reload", serde_json::json!({})))
            }
        }
        "set-theme" => {
            if positionals.len() != 2 || theme.is_some() || size.is_some() {
                return Err(AstreactlError::Usage(
                    "cursor set-theme requires exactly one theme".to_string(),
                ));
            }
            validate_cursor_theme(&positionals[1])
                .map_err(|_| AstreactlError::Usage("invalid cursor theme".to_string()))?;
            Ok((
                "cursor",
                "cursor.set-theme",
                serde_json::json!({"theme": positionals[1]}),
            ))
        }
        "set-size" => {
            if positionals.len() != 2 || theme.is_some() || size.is_some() {
                return Err(AstreactlError::Usage(
                    "cursor set-size requires exactly one size".to_string(),
                ));
            }
            let size_px = parse_cursor_size(&positionals[1])?;
            Ok((
                "cursor",
                "cursor.set-size",
                serde_json::json!({"sizePx": size_px}),
            ))
        }
        "set" => {
            if positionals.len() != 1 {
                return Err(AstreactlError::Usage(
                    "cursor set accepts only --theme and --size".to_string(),
                ));
            }
            let theme = theme
                .ok_or_else(|| AstreactlError::Usage("cursor set requires --theme".to_string()))?;
            let size = size
                .ok_or_else(|| AstreactlError::Usage("cursor set requires --size".to_string()))?;
            validate_cursor_theme(&theme)
                .map_err(|_| AstreactlError::Usage("invalid cursor theme".to_string()))?;
            let size_px = parse_cursor_size(&size)?;
            Ok((
                "cursor",
                "cursor.set",
                serde_json::json!({"theme": theme, "sizePx": size_px}),
            ))
        }
        _ => Err(AstreactlError::Usage(format!(
            "unknown cursor subcommand {subcommand}"
        ))),
    }
}

fn parse_cursor_size(value: &str) -> Result<u32, AstreactlError> {
    let size = value
        .parse::<u32>()
        .map_err(|_| AstreactlError::Usage("invalid cursor size".to_string()))?;
    validate_cursor_size(size)
        .map_err(|_| AstreactlError::Usage("invalid cursor size".to_string()))?;
    Ok(size)
}

fn parse_timeout(value: &str) -> Result<Duration, AstreactlError> {
    let value = value.trim();
    let (number, unit) = if let Some(number) = value.strip_suffix("ms") {
        (number, "ms")
    } else if let Some(number) = value.strip_suffix('s') {
        (number, "s")
    } else {
        return Err(AstreactlError::Usage(
            "timeout must use ms or s".to_string(),
        ));
    };
    let amount: u64 = number
        .parse()
        .map_err(|_| AstreactlError::Usage("invalid timeout".to_string()))?;
    let duration = if unit == "ms" {
        Duration::from_millis(amount)
    } else {
        Duration::from_secs(amount)
    };
    if duration.is_zero() || duration > Duration::from_secs(60) {
        return Err(AstreactlError::Usage(
            "timeout must be between 1ms and 60s".to_string(),
        ));
    }
    Ok(duration)
}

/// `astreactl agent ...` drives the headless agent workspace through the
/// `oblivion-one agent` client next to this binary (or `OBLIVION_ONE_BINARY`,
/// or `oblivion-one` on PATH), replacing this process so exit codes, output
/// and the long-running `view` window behave exactly like the client's.
fn run_agent(args: &[String]) -> Result<u8, AstreactlError> {
    use std::os::unix::process::CommandExt;

    let binary = agent_client_binary();
    let error = std::process::Command::new(&binary)
        .arg("agent")
        .args(args)
        .exec();
    Err(AstreactlError::Usage(format!(
        "cannot run {} agent: {error}",
        binary.display()
    )))
}

/// Access to the windows of the running session, behind the user's approval.
fn run_computer(args: &[String]) -> Result<u8, AstreactlError> {
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let socket = discovery::discover_socket(None, None)?;
    let result = support::computer::run(&socket, &args)?;
    println!("{result}");
    Ok(u8::from(result.get("denied").is_some()))
}

fn agent_client_binary() -> PathBuf {
    if let Some(explicit) =
        std::env::var_os("OBLIVION_ONE_BINARY").filter(|value| !value.is_empty())
    {
        return PathBuf::from(explicit);
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("oblivion-one")))
        .filter(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from("oblivion-one"))
}

fn exit_code(error: &AstreactlError) -> u8 {
    match error {
        AstreactlError::Usage(_) => 2,
        AstreactlError::EndpointNotFound(_) => 3,
        AstreactlError::Transport(_) => 4,
        AstreactlError::Timeout => 5,
        AstreactlError::ResponseTooLarge
        | AstreactlError::MalformedResponse
        | AstreactlError::ProtocolMismatch
        | AstreactlError::ResponseIdMismatch { .. } => 6,
        AstreactlError::Server(_) | AstreactlError::Paper { .. } => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        KeyboardConfigureOptions, parse_keyboard_command, parse_keyboard_configure_command,
        parse_vrr_command, parse_wallpaper_command, parse_window_command,
    };
    use oblivion_one::astreactl::wallpaper::DEFAULT_WALLPAPER_TIMEOUT;
    use oblivion_one::control_snapshots::AstreactlResult;

    #[test]
    fn wallpaper_parser_preserves_source_and_fit() {
        let source = "/tmp/snow & café.png".to_string();
        let (action, args) = parse_wallpaper_command(
            &["set".to_string(), source.clone()],
            Some("contain".to_string()),
        )
        .unwrap();
        assert_eq!(action, "set");
        assert_eq!(args["source"], source);
        assert_eq!(args["fit"], "contain");
        assert_eq!(args["kind"], "image");
        assert_eq!(args["scope"], "global");
    }

    #[test]
    fn wallpaper_parser_rejects_invalid_fit_and_typhon_socket_is_not_in_parser() {
        assert!(
            parse_wallpaper_command(
                &["set".to_string(), "/tmp/wallpaper.png".to_string()],
                Some("invalid".to_string()),
            )
            .is_err()
        );
        let (action, args) = parse_wallpaper_command(&["default".to_string()], None).unwrap();
        assert_eq!(action, "default");
        assert!(args.is_object());
        let _ = std::mem::size_of::<AstreactlResult>();
        assert!(DEFAULT_WALLPAPER_TIMEOUT >= std::time::Duration::from_secs(6));
    }

    #[test]
    fn wallpaper_parser_supports_catalog_ids_and_imports() {
        let (action, args) = parse_wallpaper_command(
            &["set".to_string(), "astrea://wallpaper/user/abc".to_string()],
            Some("center".to_string()),
        )
        .unwrap();
        assert_eq!(action, "set");
        assert_eq!(args["id"], "astrea://wallpaper/user/abc");
        assert!(args.get("source").is_none());
        let (action, args) =
            parse_wallpaper_command(&["import".to_string(), "/tmp/source.png".to_string()], None)
                .unwrap();
        assert_eq!(action, "import");
        assert_eq!(args["path"], "/tmp/source.png");
    }

    #[test]
    fn keyboard_parser_maps_runtime_layout_commands() {
        let (display, wire, args) = parse_keyboard_command(&["layout".to_string()]).unwrap();
        assert_eq!((display, wire), ("keyboard", "keyboard.layout.get"));
        assert_eq!(args, serde_json::json!({}));

        let (_, wire, args) = parse_keyboard_command(&["next".to_string()]).unwrap();
        assert_eq!(wire, "keyboard.layout.next");
        assert_eq!(args, serde_json::json!({}));

        let (_, wire, args) = parse_keyboard_command(&["previous".to_string()]).unwrap();
        assert_eq!(wire, "keyboard.layout.previous");
        assert_eq!(args, serde_json::json!({}));

        let (_, wire, args) =
            parse_keyboard_command(&["set".to_string(), "1".to_string()]).unwrap();
        assert_eq!(wire, "keyboard.layout.set");
        assert_eq!(args, serde_json::json!({"index": 1}));

        let (_, wire, args) = parse_keyboard_command(&["config".to_string()]).unwrap();
        assert_eq!(wire, "keyboard.config.get");
        assert_eq!(args, serde_json::json!({}));
    }

    #[test]
    fn window_decoration_policy_parser_builds_typed_runtime_request() {
        let (display, wire, args) = parse_window_command(&[
            "decoration-policy".to_string(),
            "109".to_string(),
            "server".to_string(),
        ])
        .unwrap();
        assert_eq!(display, "window.decoration-policy.set");
        assert_eq!(wire, "window.decoration-policy.set");
        assert_eq!(args, serde_json::json!({"id": 109, "policy": "server"}));

        let (_, wire, args) = parse_window_command(&[
            "decoration-policy".to_string(),
            "109".to_string(),
            "client-preference".to_string(),
        ])
        .unwrap();
        assert_eq!(wire, "window.decoration-policy.set");
        assert_eq!(
            args,
            serde_json::json!({
                "id": 109,
                "policy": "client_preference"
            })
        );

        for arguments in [
            vec![
                "decoration-policy".to_string(),
                "0".to_string(),
                "server".to_string(),
            ],
            vec![
                "decoration-policy".to_string(),
                "109".to_string(),
                "shadow".to_string(),
            ],
            vec![
                "decoration-policy".to_string(),
                "109".to_string(),
                "server".to_string(),
                "extra".to_string(),
            ],
        ] {
            assert!(parse_window_command(&arguments).is_err());
        }
    }

    #[test]
    fn keyboard_configure_parser_emits_only_typed_overrides_and_clears() {
        let options = KeyboardConfigureOptions {
            layout: Some("us,br".to_string()),
            repeat_rate: Some("30".to_string()),
            clear_variant: true,
            ..KeyboardConfigureOptions::default()
        };
        let (_, wire, args) =
            parse_keyboard_configure_command(&["configure".to_string()], options).unwrap();
        assert_eq!(wire, "keyboard.config.set");
        assert_eq!(
            args,
            serde_json::json!({
                "layout": "us,br",
                "repeatRate": 30,
                "variant": null
            })
        );
    }

    #[test]
    fn vrr_parser_maps_get_set_and_shorthand() {
        let args = |values: &[&str]| -> Vec<String> {
            values.iter().map(|value| value.to_string()).collect()
        };
        let (display, wire, request) = parse_vrr_command(&args(&["get"])).unwrap();
        assert_eq!((display, wire), ("vrr", "display.vrr.get"));
        assert_eq!(request, serde_json::json!({}));
        for policy in ["off", "auto", "on"] {
            for arguments in [args(&["set", policy]), args(&[policy])] {
                let (_, wire, request) = parse_vrr_command(&arguments).unwrap();
                assert_eq!(wire, "display.vrr.set");
                assert_eq!(request, serde_json::json!({"policy": policy}));
            }
        }
        let (_, wire, request) =
            parse_vrr_command(&args(&["capabilities", "connector=DP-1"])).unwrap();
        assert_eq!(wire, "display.vrr.get");
        assert_eq!(
            request,
            serde_json::json!({"connector":"DP-1","capabilities":true})
        );
        assert!(parse_vrr_command(&args(&["capabilities"])).is_err());
        assert!(parse_vrr_command(&args(&["capabilities", "app=game"])).is_err());
        let (_, wire, request) = parse_vrr_command(&args(&["get", "connector=DP-1"])).unwrap();
        assert_eq!(wire, "display.vrr.get");
        assert_eq!(request, serde_json::json!({"connector":"DP-1"}));
        let (_, wire, request) =
            parse_vrr_command(&args(&["set", "inherit", "connector=HDMI-A-1"])).unwrap();
        assert_eq!(wire, "display.vrr.set");
        assert_eq!(
            request,
            serde_json::json!({"policy":"inherit","connector":"HDMI-A-1"})
        );
        let (_, wire, request) =
            parse_vrr_command(&args(&["set", "on", "app=org.vinegarhq.Sober"])).unwrap();
        assert_eq!(wire, "display.vrr.set");
        assert_eq!(
            request,
            serde_json::json!({"appId":"org.vinegarhq.Sober","policy":"on"})
        );
        let (_, wire, request) = parse_vrr_command(&args(&["get", "app=game"])).unwrap();
        assert_eq!(wire, "display.vrr.get");
        assert_eq!(request, serde_json::json!({"appId":"game"}));
        assert!(parse_vrr_command(&args(&["set", "off", "app=game", "connector=DP-1"])).is_err());
        for arguments in [
            args(&[]),
            args(&["set"]),
            args(&["set", "1"]),
            args(&["set", "ON"]),
            args(&["enable"]),
            args(&["get", "extra"]),
            args(&["set", "on", "extra"]),
        ] {
            assert!(parse_vrr_command(&arguments).is_err(), "args={arguments:?}");
        }
    }

    #[test]
    fn keyboard_parser_rejects_invalid_arity_and_indices() {
        for args in [
            vec!["layout".to_string(), "extra".to_string()],
            vec!["next".to_string(), "extra".to_string()],
            vec!["set".to_string()],
            vec!["set".to_string(), "-1".to_string()],
            vec!["set".to_string(), "one".to_string()],
        ] {
            assert!(parse_keyboard_command(&args).is_err(), "args={args:?}");
        }
    }
}
