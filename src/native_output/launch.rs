use super::*;
use oblivion_one::astrea_shell_control::server::astrea_launch_request_v1;
use oblivion_one::{
    compositor_app_command_from_argv, compositor_app_spawn_argv_for_policy,
    configure_compositor_app_command_with_xwayland_environment,
};
use std::process::Command;

const MAX_PROCESS_LAUNCHES_PER_CYCLE: usize = 2;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[derive(Debug, Default)]
pub(crate) struct AstreaLaunchLifecycleTracker {
    observers: HashMap<u32, astrea_launch_request_v1::AstreaLaunchRequestV1>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AstreaShortcutFallbackKind {
    Spotlight,
    AltTab,
}

impl AstreaShortcutFallbackKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Spotlight => "spotlight",
            Self::AltTab => "alt_tab",
        }
    }

    pub(crate) fn command(self) -> Option<Vec<String>> {
        match self {
            Self::Spotlight => external_spotlight_command(),
            Self::AltTab => external_alt_tab_command(),
        }
    }

    pub(crate) const fn source(self) -> NativeLaunchSource {
        match self {
            Self::Spotlight => NativeLaunchSource::Spotlight,
            Self::AltTab => NativeLaunchSource::AltTab,
        }
    }
}

#[cfg(test)]
pub(crate) fn astrea_shortcut_fallback_kind(
    shortcut: &AstreaShortcutEvent,
    protocol_clients: usize,
) -> Option<AstreaShortcutFallbackKind> {
    astrea_shortcut_fallback_kind_parts(
        &shortcut.namespace,
        &shortcut.name,
        shortcut.phase,
        protocol_clients,
    )
}

pub(crate) fn astrea_shortcut_fallback_kind_parts(
    namespace: &str,
    name: &str,
    phase: AstreaShortcutPhase,
    protocol_clients: usize,
) -> Option<AstreaShortcutFallbackKind> {
    if protocol_clients > 0 || phase != AstreaShortcutPhase::Pressed {
        return None;
    }
    match (namespace, name) {
        ("astrea-shell", "spotlight_toggle") => Some(AstreaShortcutFallbackKind::Spotlight),
        ("astrea-shell", "alt_tab_next") => Some(AstreaShortcutFallbackKind::AltTab),
        _ => None,
    }
}

impl AstreaLaunchLifecycleTracker {
    pub(crate) fn track(
        &mut self,
        pid: u32,
        request: astrea_launch_request_v1::AstreaLaunchRequestV1,
    ) {
        self.observers.insert(pid, request);
    }

    pub(crate) fn complete(&mut self, pid: u32, status: std::process::ExitStatus) -> bool {
        let Some(request) = self.observers.remove(&pid) else {
            return false;
        };
        if request.is_alive() {
            request.finished(astrea_launch_finished_status(status));
        }
        true
    }

    pub(crate) fn prune_dead(&mut self) {
        self.observers.retain(|_, request| request.is_alive());
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.observers.len()
    }
}

pub(crate) fn astrea_launch_finished_status(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return -signal;
    }
    -255
}

/// Starts `astrea-sessiond`, the executor for media/volume/brightness keys,
/// connected to this compositor's system-action socket. It is restarted if it
/// fails; it exits cleanly when another executor already owns the slot.
/// `TYPHON_SESSIOND=0` disables it.
pub(crate) fn launch_session_executor(supervisor: &mut ChildSupervisor, socket: &std::path::Path) {
    if std::env::var("TYPHON_SESSIOND").is_ok_and(|value| value == "0") {
        return;
    }
    let program = oblivion_one::session_executor_path();
    let socket = socket.to_path_buf();
    let options = ProcessOptions::new(ProcessKind::SessionService)
        .with_restart_policy(RestartPolicy::OnFailure)
        .with_label("astrea-sessiond".to_string());
    let factory_program = program.clone();
    match supervisor.spawn_restartable(
        move || {
            let mut command = std::process::Command::new(&factory_program);
            command.arg(&socket).stdin(std::process::Stdio::null());
            oblivion_one::process::prepare_child_signal_mask(&mut command);
            Ok(command)
        },
        options,
    ) {
        Ok(pid) => println!("spawned `{program}` system-action executor as pid {pid}"),
        Err(error) => eprintln!("astrea-sessiond launch failed ({program}): {error}"),
    }
}

/// Starts `astrea-powerd`, which turns the display off, suspends or shuts down
/// the computer after the idle times chosen in Settings, and runs game mode.
/// Without either there is no process; Settings starts it when one is chosen.
pub(crate) fn launch_power_daemon(supervisor: &mut ChildSupervisor, display: &str) {
    let enabled = oblivion_one::power_idle::config_path()
        .is_some_and(|path| match oblivion_one::power_idle::load(&path) {
            Ok(config) => config.enabled(),
            Err(error) => {
                eprintln!("astrea-powerd not started: {}: {error}", path.display());
                false
            }
        });
    let program = oblivion_one::power_daemon_path();
    if !enabled || !Path::new(&program).is_file() {
        return;
    }
    let display = display.to_owned();
    let options = ProcessOptions::new(ProcessKind::SessionService)
        .with_restart_policy(RestartPolicy::OnFailure)
        .with_label("astrea-powerd");
    if let Err(error) = supervisor.spawn_restartable(
        move || {
            let mut command = Command::new(&program);
            command
                .env("WAYLAND_DISPLAY", &display)
                .env_remove("WAYLAND_SOCKET")
                .env_remove("DISPLAY")
                .stdin(std::process::Stdio::null());
            oblivion_one::process::prepare_child_signal_mask(&mut command);
            Ok(command)
        },
        options,
    ) {
        eprintln!("astrea-powerd launch failed: {error}");
    }
}

/// Start the optional Eclipse persistence service as a supervised session child.
pub(crate) fn clipboard_daemon_program() -> Option<String> {
    if std::env::var("ASTREA_CLIPBOARD_PERSIST").is_ok_and(|value| value == "0") {
        return None;
    }
    let binary = "astrea-clipboardd";
    if let Some(explicit) = std::env::var_os("ASTREA_CLIPBOARD_DAEMON")
        && executable_file(Path::new(&explicit))
    {
        return Some(explicit.to_string_lossy().into_owned());
    }
    if let Some(shell) = std::env::var_os("OBLIVION_ONE_SHELL_COMMAND") {
        let shell = Path::new(&shell);
        if shell.is_file() && let Some(dir) = shell.parent() {
            let path = dir.join(binary);
            if executable_file(&path) {
                return Some(path.to_string_lossy().into_owned());
            }
        }
    }
    if let Some(root) = std::env::var_os("ASTREA_ECLIPSE_ROOT") {
        let path = Path::new(&root).join("build/release/Shell").join(binary);
        if executable_file(&path) {
            return Some(path.to_string_lossy().into_owned());
        }
    }
    if command_available(binary) {
        return Some(binary.to_owned());
    }
    None
}

pub(crate) fn launch_clipboard_daemon(supervisor: &mut ChildSupervisor, display: &str) -> bool {
    let Some(program) = clipboard_daemon_program() else { return false; };
    let display = display.to_owned();
    let options = ProcessOptions::new(ProcessKind::SessionService)
        .with_restart_policy(RestartPolicy::OnFailure)
        .with_process_group_policy(oblivion_one::process::ProcessGroupPolicy::Dedicated)
        .with_label("astrea-clipboardd");
    match supervisor.spawn_restartable(move || {
        let mut cmd = Command::new(&program);
        cmd.env("WAYLAND_DISPLAY", &display)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .stdin(std::process::Stdio::null());
        oblivion_one::process::prepare_child_signal_mask(&mut cmd);
        Ok(cmd)
    }, options) {
        Ok(_) => true,
        Err(error) => {
            eprintln!("astrea clipboard daemon unavailable: {error}");
            false
        }
    }
}

/// Optional native-session authentication agent. Do not depend on the
/// generic systemd graphical-session target: this compositor owns the child
/// and its actual logind session, including the logout boundary.
pub(crate) fn launch_session_polkit_agent(supervisor: &mut ChildSupervisor, display: &str) {
    let configured = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".config")))
        .is_some_and(|root| root.join("astrea/session-polkit-lxqt").is_file());
    if !configured || !executable_file(Path::new("/usr/bin/lxqt-policykit-agent")) {
        return;
    }
    let display = display.to_owned();
    let options = ProcessOptions::new(ProcessKind::SessionService)
        .with_restart_policy(RestartPolicy::OnFailure)
        .with_process_group_policy(oblivion_one::process::ProcessGroupPolicy::Dedicated)
        .with_label("lxqt-policykit-agent");
    if let Err(error) = supervisor.spawn_restartable(move || {
        let mut cmd = Command::new("/usr/bin/lxqt-policykit-agent");
        cmd.env("WAYLAND_DISPLAY", &display)
            .env("QT_QPA_PLATFORM", "wayland")
            .env("XDG_SESSION_TYPE", "wayland")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .stdin(std::process::Stdio::null());
        oblivion_one::process::prepare_child_signal_mask(&mut cmd);
        Ok(cmd)
    }, options) {
        eprintln!("astrea session authentication agent unavailable: {error}");
    }
}

/// Dispatch from the compositor's own logind session, not an application
/// scope or shell process. logind resolves the caller's session itself.
pub(crate) fn request_session_lock(server: &mut OwnCompositorServer, supervisor: &mut ChildSupervisor) -> bool {
    if server.greeter_mode() || server.session_content_hidden() { return false; }
    if let Some(intent) = crate::greeter_session::desktop_lock_intent()
        && intent.ready_pid().is_some_and(|pid| server.lock_agent_authority().authorizes(pid))
        && intent.set().is_ok()
    {
        // The agent watches the durable marker; no loginctl subprocess on
        // this path. An agent restart still sees the pending request.
        return server.begin_local_session_lock();
    }
    // Older/missing agent: preserve the standard logind path.
    let mut command = Command::new("/usr/bin/loginctl");
    command.arg("lock-session").stdin(std::process::Stdio::null());
    oblivion_one::process::prepare_child_signal_mask(&mut command);
    let options = ProcessOptions::new(ProcessKind::SessionService)
        .with_label("astrea-lock-request");
    if let Err(error) = supervisor.spawn(command, options) {
        eprintln!("astrea lock request failed: {error}");
    }
    false
}

/// Subscribe to logind Lock on the current desktop, not the greeter.
pub(crate) fn launch_lock_agent(supervisor:&mut ChildSupervisor, server: &OwnCompositorServer) {
    let Ok(exe)=std::env::current_exe() else{return;};
    let program=exe.with_file_name("astrea-lock-agent");
    if !program.is_file() || !exe.with_file_name("astrea-lock").is_file(){
        eprintln!("astrea lock: agent or lock client missing; session lock is not integrated");
        return;
    }
    let display=server.socket_name().to_owned();
    let authority=server.lock_agent_authority();
    let options=ProcessOptions::new(ProcessKind::SessionService)
        .with_restart_policy(RestartPolicy::SecurityService)
        .with_process_group_policy(oblivion_one::process::ProcessGroupPolicy::Dedicated)
        .with_label("astrea-lock-agent");
    if let Err(e)=supervisor.spawn_restartable(move||{
        authority.pin(&program)?;
        let mut cmd=Command::new(&program);
        cmd.env("WAYLAND_DISPLAY",&display).env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY").env_remove("ASTREA_LOCK_NATIVE_WALLPAPER")
            .stdin(std::process::Stdio::null());
        #[cfg(feature = "wallpaper-runtime")]
        if crate::egl_renderer::wallpaper::runtime_enabled() && crate::egl_renderer::static_wallpaper::enabled() {
            cmd.env("ASTREA_LOCK_NATIVE_WALLPAPER", "1");
        }
        // The locker inherits this environment; without it the lock screen
        // falls back to a cursor theme other than the desktop's.
        let cursor = oblivion_one::cursor_persistence::CursorConfigurationStore::from_environment()
            .and_then(|store| store.read())
            .unwrap_or_else(|_| oblivion_one::cursor_theme::default_cursor_configuration());
        oblivion_one::configure_cursor_environment(&mut cmd, &cursor);
        oblivion_one::process::prepare_child_signal_mask(&mut cmd);
        Ok(cmd)
    },options){eprintln!("astrea lock agent unavailable: {e}");}
}

pub(crate) fn launch_native_shell_command_with_xwayland_environment(
    server: &OwnCompositorServer,
    supervisor: &mut ChildSupervisor,
    command: Vec<String>,
    app_gpu_policy: EffectiveCompositorAppGpuPolicy,
    source: NativeLaunchSource,
    xwayland: Option<&oblivion_one::xwayland::XwaylandAppEnvironment>,
    cursor: Option<&oblivion_one::cursor_theme::CursorConfiguration>,
) -> NativeResult<Option<NativeAppLaunchPerf>> {
    launch_native_shell_command_with_xwayland_environment_and_cursor(
        server,
        supervisor,
        command,
        app_gpu_policy,
        source,
        xwayland,
        cursor.cloned(),
        false,
        false,
    )
}

pub(crate) fn launch_native_shell_command_with_xwayland_environment_and_cursor(
    server: &OwnCompositorServer,
    supervisor: &mut ChildSupervisor,
    command: Vec<String>,
    app_gpu_policy: EffectiveCompositorAppGpuPolicy,
    source: NativeLaunchSource,
    xwayland: Option<&oblivion_one::xwayland::XwaylandAppEnvironment>,
    cursor: Option<oblivion_one::cursor_theme::CursorConfiguration>,
    clipboard_supervised: bool,
    native_wallpaper_ready: bool,
) -> NativeResult<Option<NativeAppLaunchPerf>> {
    let Some(request) = native_launch_request(command, app_gpu_policy, source) else {
        return Ok(None);
    };
    let socket_name = server.socket_name().to_string();
    let spawn_start = Instant::now();
    let process_options = native_process_options(&request);
    let spawn_result = match request.source {
        NativeLaunchSource::ExternalShell => {
            let socket_name = socket_name.clone();
            let argv = request.argv.clone();
            let gpu_policy = request.gpu_policy;
            let xwayland = xwayland.cloned();
            let cursor = cursor.clone();
            let initial_shell = std::sync::atomic::AtomicBool::new(true);
            supervisor.spawn_restartable(
                move || {
                    let mut command = compositor_app_command_with_policy_and_xwayland_and_cursor(
                        &socket_name,
                        &argv,
                        gpu_policy,
                        xwayland.as_ref(),
                        cursor.as_ref(),
                    )?
                    .ok_or_else(|| io::Error::other("native shell command is empty"))?;
                    configure_astrea_shell_runtime(&mut command);
                    let first = initial_shell.swap(false,std::sync::atomic::Ordering::Relaxed);
                    command.env_remove("ASTREA_NATIVE_WALLPAPER_READY");
                    if first && native_wallpaper_ready {
                        command.env("ASTREA_NATIVE_WALLPAPER_READY","1");
                    }
                    if !first {
                        command.env_remove("ASTREA_SESSION_HANDOFF");
                    }
                    if clipboard_supervised {
                        command.env("ASTREA_CLIPBOARD_SUPERVISED", "1");
                    }
                    Ok(command)
                },
                process_options,
            )
        }
        _ => match native_application_command(&request, &socket_name, xwayland, cursor.as_ref())? {
            Some(launch) => spawn_native_process(
                supervisor,
                launch.command,
                process_options,
                &launch.scope_plan,
            ),
            None => return Ok(None),
        },
    };
    match spawn_result {
        Ok(pid) => {
            let spawn_us = elapsed_micros(spawn_start);
            println!(
                "spawned `{}` from native {} on Oblivion Wayland socket `{socket_name}` as pid {pid} (gpu policy {})",
                request.program,
                request.source.as_str(),
                request.gpu_policy.as_str()
            );
            Ok(Some(NativeAppLaunchPerf {
                program: request.program,
                command: request.command,
                pid,
                spawn_us,
                started_at: spawn_start,
                gpu_policy: request.gpu_policy,
                source: request.source,
            }))
        }
        Err(error) => Err(io::Error::other(format!(
            "failed to spawn `{}` from native {} with app policy {}: {error}",
            request.program,
            request.source.as_str(),
            request.gpu_policy.as_str()
        ))
        .into()),
    }
}

#[cfg(test)]
pub(crate) fn drain_pending_process_launches(
    server: &mut OwnCompositorServer,
    supervisor: &mut ChildSupervisor,
    launch_tracker: &mut AstreaLaunchLifecycleTracker,
    app_gpu_policy: EffectiveCompositorAppGpuPolicy,
    perf: NativePerfLogger,
    pending_launches: &mut VecDeque<NativeAppLaunchPerf>,
) {
    let _ = drain_pending_process_launches_with_xwayland_environment_and_cursor(
        server,
        supervisor,
        launch_tracker,
        app_gpu_policy,
        perf,
        pending_launches,
        None,
        None,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn drain_pending_process_launches_with_xwayland_environment_and_cursor(
    server: &mut OwnCompositorServer,
    supervisor: &mut ChildSupervisor,
    launch_tracker: &mut AstreaLaunchLifecycleTracker,
    app_gpu_policy: EffectiveCompositorAppGpuPolicy,
    perf: NativePerfLogger,
    pending_launches: &mut VecDeque<NativeAppLaunchPerf>,
    xwayland: Option<&oblivion_one::xwayland::XwaylandAppEnvironment>,
    cursor: Option<&oblivion_one::cursor_theme::CursorConfiguration>,
) -> bool {
    let socket_name = server.socket_name().to_string();
    let (pending_launches_batch, backlog_pending) =
        server.take_pending_process_launches(MAX_PROCESS_LAUNCHES_PER_CYCLE);
    for pending in pending_launches_batch {
        if !pending.request.is_alive() {
            continue;
        }
        let Some(request) = native_launch_request(
            pending.argv,
            app_gpu_policy,
            NativeLaunchSource::ShellControl,
        ) else {
            pending.request.failed(5, "empty command".to_string());
            continue;
        };
        let spawn_start = Instant::now();
        let process_options = native_process_options(&request);
        let launch = match native_application_command(&request, &socket_name, xwayland, cursor) {
            Ok(Some(launch)) => launch,
            Ok(None) => {
                pending.request.failed(5, "empty command".to_string());
                continue;
            }
            Err(error) => {
                pending
                    .request
                    .failed(5, format!("spawn preparation failed: {error}"));
                continue;
            }
        };
        match spawn_native_process(
            supervisor,
            launch.command,
            process_options,
            &launch.scope_plan,
        ) {
            Ok(pid) => {
                launch_tracker.track(pid, pending.request.clone());
                pending.request.accepted(pid);
                let launch = NativeAppLaunchPerf {
                    program: request.program,
                    command: request.command,
                    pid,
                    spawn_us: elapsed_micros(spawn_start),
                    started_at: spawn_start,
                    gpu_policy: request.gpu_policy,
                    source: request.source,
                };
                log_native_app_spawn(perf, &launch);
                pending_launches.push_back(launch);
            }
            Err(error) => {
                pending.request.failed(5, format!("spawn failed: {error}"));
            }
        }
    }
    backlog_pending
}

fn native_process_options(request: &NativeLaunchRequest) -> ProcessOptions {
    match request.source {
        NativeLaunchSource::ExternalShell => ProcessOptions::new(ProcessKind::ShellSessionCritical)
            .with_restart_policy(RestartPolicy::CriticalSessionComponent)
            .with_label(request.program.clone()),
        NativeLaunchSource::Startup => ProcessOptions::new(ProcessKind::Application)
            .session_owned(false)
            .with_label(request.program.clone()),
        NativeLaunchSource::BindingApplication | NativeLaunchSource::ShellControl => {
            ProcessOptions::new(ProcessKind::Application)
                .session_owned(false)
                .with_label(request.program.clone())
        }
        NativeLaunchSource::Spotlight
        | NativeLaunchSource::AltTab
        | NativeLaunchSource::BindingSessionCommand => {
            ProcessOptions::new(ProcessKind::SessionService).with_label(request.program.clone())
        }
    }
}

#[cfg(test)]
fn native_application_argv(
    request: &NativeLaunchRequest,
    argv: &[String],
) -> io::Result<Vec<String>> {
    let eligible = application_scope_eligible(&native_process_options(request));
    Ok(oblivion_one::application_scope::application_scope_launch_plan(argv, eligible).argv)
}

struct NativeApplicationLaunch {
    command: Command,
    scope_plan: oblivion_one::application_scope::ApplicationScopeLaunchPlan,
}

fn native_application_command(
    request: &NativeLaunchRequest,
    socket_name: &str,
    xwayland: Option<&oblivion_one::xwayland::XwaylandAppEnvironment>,
    cursor: Option<&oblivion_one::cursor_theme::CursorConfiguration>,
) -> io::Result<Option<NativeApplicationLaunch>> {
    let Some(argv) = compositor_app_spawn_argv_for_policy(&request.argv, request.gpu_policy) else {
        return Ok(None);
    };
    let eligible = application_scope_eligible(&native_process_options(request));
    let scope_plan =
        oblivion_one::application_scope::application_scope_launch_plan(&argv, eligible);
    let Some(mut command) =
        compositor_app_command_from_argv(socket_name, &scope_plan.argv, request.gpu_policy)
    else {
        return Ok(None);
    };
    if let Some(xwayland) = xwayland {
        configure_compositor_app_command_with_xwayland_environment(
            &mut command,
            socket_name,
            xwayland,
        );
    }
    if let Some(cursor) = cursor {
        oblivion_one::configure_cursor_environment(&mut command, cursor);
    }
    Ok(Some(NativeApplicationLaunch {
        command,
        scope_plan,
    }))
}

fn spawn_native_process(
    supervisor: &mut ChildSupervisor,
    command: Command,
    options: ProcessOptions,
    scope_plan: &oblivion_one::application_scope::ApplicationScopeLaunchPlan,
) -> io::Result<u32> {
    oblivion_one::application_scope::prepare_application_spawn(command, scope_plan)?
        .spawn(supervisor, options)
        .map(|spawned| spawned.pid)
}

fn application_scope_eligible(options: &ProcessOptions) -> bool {
    options.kind == ProcessKind::Application && !options.session_owned
}

pub(crate) fn external_shell_command() -> Option<Vec<String>> {
    command_from_env("OBLIVION_ONE_SHELL_COMMAND")
}

pub(crate) fn external_spotlight_command() -> Option<Vec<String>> {
    resolve_astrea_utility_command(
        "OBLIVION_ONE_SPOTLIGHT_COMMAND",
        "Spotlight",
        "astrea-spotlight",
        &["--toggle"],
    )
}

pub(crate) fn external_alt_tab_command() -> Option<Vec<String>> {
    resolve_astrea_utility_command(
        "OBLIVION_ONE_ALT_TAB_COMMAND",
        "AltTab",
        "astrea-alt-tab",
        &["--next"],
    )
}

pub(crate) fn resolve_astrea_utility_command(
    explicit_env: &str,
    project: &str,
    binary: &str,
    args: &[&str],
) -> Option<Vec<String>> {
    command_from_env(explicit_env)
        .or_else(|| {
            let root = std::env::var_os("ASTREA_ECLIPSE_ROOT")?;
            (!root.is_empty()).then(|| eclipse_command(Path::new(&root), project, binary, args))?
        })
        .or_else(|| path_command(binary, args))
}

pub(crate) fn external_session_switch_command(index: u8) -> Option<Vec<String>> {
    let name = match index {
        1 => "OBLIVION_ONE_SESSION_1_COMMAND",
        2 => "OBLIVION_ONE_SESSION_2_COMMAND",
        3 => "OBLIVION_ONE_SESSION_3_COMMAND",
        _ => return None,
    };
    command_from_env(name)
}

fn command_from_env(name: &str) -> Option<Vec<String>> {
    let command = std::env::var(name).ok()?;
    let command = command.trim();
    (!command.is_empty()).then(|| vec!["sh".to_string(), "-lc".to_string(), command.to_string()])
}

fn eclipse_command(root: &Path, project: &str, binary: &str, args: &[&str]) -> Option<Vec<String>> {
    let candidates = [
        root.join(project).join("build").join(binary),
        root.join("build").join(binary),
        root.join("build").join(project).join(binary),
    ];
    candidates
        .into_iter()
        .find(|candidate| executable_file(candidate))
        .map(|path| command_with_args(path.display().to_string(), args))
}

fn path_command(binary: &str, args: &[&str]) -> Option<Vec<String>> {
    command_available(binary).then(|| command_with_args(binary.to_string(), args))
}

fn command_with_args(program: String, args: &[&str]) -> Vec<String> {
    std::iter::once(program)
        .chain(args.iter().map(|arg| (*arg).to_string()))
        .collect()
}

fn command_available(program: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| executable_file(&dir.join(program)))
}

fn executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub(crate) fn native_launch_request(
    command: Vec<String>,
    gpu_policy: EffectiveCompositorAppGpuPolicy,
    source: NativeLaunchSource,
) -> Option<NativeLaunchRequest> {
    let program = command.first()?.clone();
    let command_label = command
        .iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    Some(NativeLaunchRequest {
        argv: command,
        program,
        command: command_label,
        gpu_policy,
        source,
    })
}

pub(crate) fn log_native_app_spawn(perf: NativePerfLogger, launch: &NativeAppLaunchPerf) {
    perf.log("app.spawn", || {
        vec![
            NativePerfField::str("program", launch.program.clone()),
            NativePerfField::str("command", launch.command.clone()),
            NativePerfField::str("source", launch.source.as_str()),
            NativePerfField::u64("pid", u64::from(launch.pid)),
            NativePerfField::u64("spawn_us", launch.spawn_us),
            NativePerfField::str("app_policy", launch.gpu_policy.as_str()),
        ]
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::ExitStatus};

    fn request_for_source(source: NativeLaunchSource) -> NativeLaunchRequest {
        native_launch_request(
            vec!["app".to_string()],
            EffectiveCompositorAppGpuPolicy::CpuOnly,
            source,
        )
        .expect("launch request")
    }

    #[test]
    fn binding_application_launches_are_not_session_owned() {
        let options =
            native_process_options(&request_for_source(NativeLaunchSource::BindingApplication));

        assert_eq!(options.kind, ProcessKind::Application);
        assert!(!options.session_owned);
    }

    #[test]
    fn binding_session_commands_remain_session_owned() {
        let options = native_process_options(&request_for_source(
            NativeLaunchSource::BindingSessionCommand,
        ));

        assert_eq!(options.kind, ProcessKind::SessionService);
        assert!(options.session_owned);
    }

    #[test]
    fn shell_control_launches_are_supervised_applications() {
        let options = native_process_options(&request_for_source(NativeLaunchSource::ShellControl));

        assert_eq!(options.kind, ProcessKind::Application);
        assert!(!options.session_owned);
    }

    #[test]
    fn application_scope_wraps_only_normal_application_sources() {
        let _guard = ASTREA_ENV_LOCK.lock().unwrap();
        let previous = std::env::var_os("OBLIVION_ONE_APP_SCOPES");
        unsafe { std::env::set_var("OBLIVION_ONE_APP_SCOPES", "on") };

        let real_argv = vec!["app".to_owned(), "arg with spaces".to_owned()];
        for source in [
            NativeLaunchSource::Startup,
            NativeLaunchSource::BindingApplication,
            NativeLaunchSource::ShellControl,
        ] {
            let request = native_launch_request(
                real_argv.clone(),
                EffectiveCompositorAppGpuPolicy::CpuOnly,
                source,
            )
            .expect("request");
            let wrapped = native_application_argv(&request, &real_argv).expect("wrapped argv");
            assert_eq!(
                wrapped[1],
                oblivion_one::application_scope::INTERNAL_SCOPE_EXEC_COMMAND
            );
            assert_eq!(wrapped[3..], real_argv);
        }

        for source in [
            NativeLaunchSource::ExternalShell,
            NativeLaunchSource::Spotlight,
            NativeLaunchSource::AltTab,
            NativeLaunchSource::BindingSessionCommand,
        ] {
            let request = native_launch_request(
                real_argv.clone(),
                EffectiveCompositorAppGpuPolicy::CpuOnly,
                source,
            )
            .expect("request");
            assert_eq!(
                native_application_argv(&request, &real_argv).unwrap(),
                real_argv
            );
        }

        match previous {
            Some(value) => unsafe { std::env::set_var("OBLIVION_ONE_APP_SCOPES", value) },
            None => unsafe { std::env::remove_var("OBLIVION_ONE_APP_SCOPES") },
        }
    }

    #[test]
    fn application_scope_off_preserves_direct_argv() {
        let _guard = ASTREA_ENV_LOCK.lock().unwrap();
        let previous = std::env::var_os("OBLIVION_ONE_APP_SCOPES");
        unsafe { std::env::set_var("OBLIVION_ONE_APP_SCOPES", "off") };
        let request = request_for_source(NativeLaunchSource::Startup);
        let argv = vec!["app".to_owned(), "$(literal)".to_owned()];
        assert_eq!(native_application_argv(&request, &argv).unwrap(), argv);
        match previous {
            Some(value) => unsafe { std::env::set_var("OBLIVION_ONE_APP_SCOPES", value) },
            None => unsafe { std::env::remove_var("OBLIVION_ONE_APP_SCOPES") },
        }
    }

    #[test]
    fn astrea_fallback_is_protocol_first_and_pressed_only() {
        let pressed = AstreaShortcutEvent {
            namespace: "astrea-shell".to_string(),
            name: "spotlight_toggle".to_string(),
            phase: AstreaShortcutPhase::Pressed,
        };
        assert_eq!(
            astrea_shortcut_fallback_kind(&pressed, 0),
            Some(AstreaShortcutFallbackKind::Spotlight)
        );
        assert_eq!(astrea_shortcut_fallback_kind(&pressed, 1), None);

        for phase in [AstreaShortcutPhase::Repeated, AstreaShortcutPhase::Released] {
            let event = AstreaShortcutEvent {
                phase,
                ..pressed.clone()
            };
            assert_eq!(astrea_shortcut_fallback_kind(&event, 0), None);
        }

        for name in ["alt_tab_previous", "alt_tab_commit", "unknown"] {
            let event = AstreaShortcutEvent {
                namespace: "astrea-shell".to_string(),
                name: name.to_string(),
                phase: AstreaShortcutPhase::Pressed,
            };
            assert_eq!(astrea_shortcut_fallback_kind(&event, 0), None);
        }
    }

    #[test]
    fn astrea_finished_status_encodes_exit_code_and_signal() {
        use std::os::unix::process::ExitStatusExt;

        assert_eq!(
            astrea_launch_finished_status(ExitStatus::from_raw(7 << 8)),
            7
        );
        assert_eq!(
            astrea_launch_finished_status(ExitStatus::from_raw(libc::SIGTERM)),
            -libc::SIGTERM
        );
    }

    #[test]
    fn astrea_utility_explicit_override_wins_over_development_root() {
        let _guard = ASTREA_ENV_LOCK.lock().unwrap();
        let root = temporary_utility_root("override");
        let candidate = root
            .join("Spotlight")
            .join("build")
            .join("astrea-spotlight");
        fs::create_dir_all(candidate.parent().unwrap()).unwrap();
        write_executable(&candidate);
        unsafe {
            std::env::set_var("OBLIVION_ONE_SPOTLIGHT_COMMAND", "custom-spotlight --dev");
            std::env::set_var("ASTREA_ECLIPSE_ROOT", &root);
        }

        let command = resolve_astrea_utility_command(
            "OBLIVION_ONE_SPOTLIGHT_COMMAND",
            "Spotlight",
            "astrea-spotlight",
            &["--toggle"],
        );

        unsafe {
            std::env::remove_var("OBLIVION_ONE_SPOTLIGHT_COMMAND");
            std::env::remove_var("ASTREA_ECLIPSE_ROOT");
        }
        fs::remove_dir_all(root).unwrap();
        assert_eq!(
            command,
            Some(vec![
                "sh".to_string(),
                "-lc".to_string(),
                "custom-spotlight --dev".to_string()
            ])
        );
    }

    #[test]
    fn astrea_utility_development_root_resolves_supported_build_layout() {
        let _guard = ASTREA_ENV_LOCK.lock().unwrap();
        let root = temporary_utility_root("development");
        let previous_path = std::env::var_os("PATH");
        let candidate = root.join("build").join("astrea-alt-tab");
        fs::create_dir_all(candidate.parent().unwrap()).unwrap();
        write_executable(&candidate);
        unsafe {
            std::env::remove_var("OBLIVION_ONE_ALT_TAB_COMMAND");
            std::env::set_var("ASTREA_ECLIPSE_ROOT", &root);
            std::env::set_var("PATH", "/definitely/no/astrea-utilities");
        }

        let command = resolve_astrea_utility_command(
            "OBLIVION_ONE_ALT_TAB_COMMAND",
            "AltTab",
            "astrea-alt-tab",
            &["--next"],
        );

        unsafe {
            std::env::remove_var("ASTREA_ECLIPSE_ROOT");
            restore_env("PATH", previous_path);
        }
        fs::remove_dir_all(root).unwrap();
        assert_eq!(
            command,
            Some(vec![candidate.display().to_string(), "--next".to_string()])
        );
    }

    #[test]
    fn astrea_utility_path_resolution_requires_executable_candidate() {
        let _guard = ASTREA_ENV_LOCK.lock().unwrap();
        let root = temporary_utility_root("path");
        let previous_path = std::env::var_os("PATH");
        let candidate = root.join("astrea-spotlight");
        fs::create_dir_all(&root).unwrap();
        write_executable(&candidate);
        unsafe {
            std::env::remove_var("OBLIVION_ONE_SPOTLIGHT_COMMAND");
            std::env::remove_var("ASTREA_ECLIPSE_ROOT");
            std::env::set_var("PATH", &root);
        }

        let command = resolve_astrea_utility_command(
            "OBLIVION_ONE_SPOTLIGHT_COMMAND",
            "Spotlight",
            "astrea-spotlight",
            &["--toggle"],
        );

        restore_env("PATH", previous_path);
        fs::remove_dir_all(root).unwrap();
        assert_eq!(
            command,
            Some(vec!["astrea-spotlight".to_string(), "--toggle".to_string()])
        );
    }

    #[test]
    fn astrea_utility_resolution_returns_none_when_unavailable() {
        let _guard = ASTREA_ENV_LOCK.lock().unwrap();
        let root = temporary_utility_root("missing");
        let previous_path = std::env::var_os("PATH");
        unsafe {
            std::env::remove_var("OBLIVION_ONE_ALT_TAB_COMMAND");
            std::env::remove_var("ASTREA_ECLIPSE_ROOT");
            std::env::set_var("PATH", &root);
        }

        let command = resolve_astrea_utility_command(
            "OBLIVION_ONE_ALT_TAB_COMMAND",
            "AltTab",
            "astrea-alt-tab",
            &["--next"],
        );

        restore_env("PATH", previous_path);
        assert_eq!(command, None);
    }

    fn restore_env(name: &str, value: Option<std::ffi::OsString>) {
        match value {
            Some(value) => unsafe { std::env::set_var(name, value) },
            None => unsafe { std::env::remove_var(name) },
        }
    }

    fn temporary_utility_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "typhon-astrea-utility-{label}-{}",
            std::process::id()
        ))
    }

    fn write_executable(path: &std::path::Path) {
        fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }
}

/// Refresh the legacy screencast portal only after the activation environment
/// has been published. It is not part of the first-frame dependency chain.
pub(crate) fn launch_startup_portal_refresh(supervisor: &mut ChildSupervisor) {
    let mut command = Command::new("sh");
    command.args(["-c", "timeout 2s systemctl --user reset-failed xdg-desktop-portal-hyprland.service; exec timeout 2s systemctl --user --no-block restart xdg-desktop-portal-hyprland.service"]);
    if let Err(error) = supervisor.spawn(command,
        ProcessOptions::new(ProcessKind::Infrastructure)
            .with_process_group_policy(oblivion_one::process::ProcessGroupPolicy::Dedicated)
            .with_label("startup-portal-refresh")) {
        eprintln!("typhon startup: portal refresh launch failed: {error}");
    }
}
