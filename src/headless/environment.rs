//! Private session environment of a headless instance.
//!
//! Everything a desktop shell or app keys off the session lives in a private
//! tree under the real runtime directory, so the agent's Eclipse and apps
//! never touch the user's: `XDG_RUNTIME_DIR` (Wayland socket, Astrea shell
//! capability, `astrea-shell/` sockets), `TMPDIR` (Qt local sockets such as
//! `astrea-shell-v1`) and the D-Bus session bus (tray watcher names,
//! single-instance apps). Audio sockets are linked through so apps can still
//! play sound.

use std::{
    fs::{self, OpenOptions},
    io,
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const SHARED_RUNTIME_ENTRIES: &[&str] = &["pipewire-0", "pipewire-0.lock", "pulse"];
const BUS_STARTUP_TIMEOUT: Duration = Duration::from_secs(3);
const MESA_EGL_VENDOR: &str = "/usr/share/glvnd/egl_vendor.d/50_mesa.json";
const CAPABILITY_FILE_ENV: &str = "ASTREA_SHELL_CAPABILITY_FILE";

pub struct AgentEnvironment {
    root: PathBuf,
    runtime: PathBuf,
    tmp: PathBuf,
    log: PathBuf,
    bus: Option<Child>,
    bus_address: Option<String>,
}

impl AgentEnvironment {
    /// Creates `<runtime>/<socket>.agent/{runtime,tmp}` and starts a private
    /// session bus. A leftover tree from a crashed run is replaced.
    pub fn prepare(real_runtime: &Path, socket: &str) -> io::Result<Self> {
        let root = real_runtime.join(format!("{socket}.agent"));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        let runtime = root.join("runtime");
        let tmp = root.join("tmp");
        for dir in [&root, &runtime, &tmp] {
            fs::DirBuilder::new().mode(0o700).create(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        for entry in SHARED_RUNTIME_ENTRIES {
            let source = real_runtime.join(entry);
            if source.exists() {
                let _ = symlink(&source, runtime.join(entry));
            }
        }
        Ok(Self {
            root,
            runtime,
            tmp,
            log: real_runtime.join(format!("{socket}.log")),
            bus: None,
            bus_address: None,
        })
    }

    /// The private runtime directory (`XDG_RUNTIME_DIR` of the instance).
    pub fn runtime(&self) -> &Path {
        &self.runtime
    }

    pub fn capability_file(&self) -> PathBuf {
        self.runtime.join("astrea-shell").join("capability")
    }

    pub fn log(&self) -> &Path {
        &self.log
    }

    /// Starts the private session bus and points this process at the private
    /// tree. Must run before the compositor binds its socket and writes the
    /// shell capability, and before any other thread exists.
    pub fn enter(&mut self) {
        self.start_bus();
        // SAFETY: called from `run_headless` before the compositor or any
        // helper thread starts, so no other thread reads the environment.
        unsafe {
            std::env::set_var("XDG_RUNTIME_DIR", &self.runtime);
            std::env::set_var(CAPABILITY_FILE_ENV, self.capability_file());
            std::env::set_var("TMPDIR", &self.tmp);
            match &self.bus_address {
                Some(address) => std::env::set_var("DBUS_SESSION_BUS_ADDRESS", address),
                None => std::env::remove_var("DBUS_SESSION_BUS_ADDRESS"),
            }
        }
    }

    /// Builds a command for a client of the instance on `socket`.
    pub fn command(&self, socket: &str, argv: &[String], gpu: bool) -> io::Result<Command> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty command"))?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)?;
        let mut command = Command::new(program);
        command
            .args(args)
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("WAYLAND_DISPLAY", socket)
            .env("TMPDIR", &self.tmp)
            .env(CAPABILITY_FILE_ENV, self.capability_file())
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", "Astrea")
            .env("XDG_SESSION_DESKTOP", "Astrea")
            .env("DESKTOP_SESSION", "Astrea")
            .env("ASTREA_COMPOSITOR", "TYPHON")
            .env("ASTREA_COMPOSITOR_BACKEND", "typhon")
            .env("GDK_BACKEND", "wayland")
            .env("QT_QPA_PLATFORM", "wayland")
            .env("MOZ_ENABLE_WAYLAND", "1")
            // Never inherit a handle onto the user's own session.
            .env_remove("DISPLAY")
            .env_remove("XAUTHORITY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("XDG_ACTIVATION_TOKEN")
            .env_remove("DESKTOP_STARTUP_ID")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .process_group(0);
        if !gpu {
            // The CPU instance only takes SHM buffers.
            command
                .env("GSK_RENDERER", "cairo")
                .env("LIBGL_ALWAYS_SOFTWARE", "1");
            if Path::new(MESA_EGL_VENDOR).exists() {
                command.env("__EGL_VENDOR_LIBRARY_FILENAMES", MESA_EGL_VENDOR);
            }
        }
        match &self.bus_address {
            Some(address) => command.env("DBUS_SESSION_BUS_ADDRESS", address),
            None => command.env_remove("DBUS_SESSION_BUS_ADDRESS"),
        };
        Ok(command)
    }

    /// A session bus without service activation: anything D-Bus would
    /// auto-start (portals, FUSE document store, gamemode) would otherwise
    /// run against the user's real runtime directory and mounts. Apps on the
    /// agent bus own names among themselves only.
    fn start_bus(&mut self) {
        let socket = self.runtime.join("bus");
        let address = format!("unix:path={}", socket.display());
        let config = self.root.join("bus.conf");
        if let Err(error) = fs::write(&config, bus_config(&address)) {
            eprintln!(
                "headless: no private session bus ({}: {error})",
                config.display()
            );
            return;
        }
        let spawned = Command::new("dbus-daemon")
            .args(["--nofork", "--nopidfile", "--nosyslog"])
            .arg(format!("--config-file={}", config.display()))
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("TMPDIR", &self.tmp)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                eprintln!("headless: no private session bus (dbus-daemon: {error})");
                return;
            }
        };
        let deadline = Instant::now() + BUS_STARTUP_TIMEOUT;
        while !socket.exists() {
            if Instant::now() >= deadline || matches!(child.try_wait(), Ok(Some(_))) {
                eprintln!("headless: private session bus did not start");
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.bus = Some(child);
        self.bus_address = Some(address);
    }
}

fn bus_config(address: &str) -> String {
    format!(
        r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <keep_umask/>
  <listen>{address}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#
    )
}

impl Drop for AgentEnvironment {
    fn drop(&mut self) {
        if let Some(mut bus) = self.bus.take() {
            let _ = bus.kill();
            let _ = bus.wait();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_environment_isolates_runtime_tmp_and_capability() {
        let base = std::env::temp_dir().join(format!("headless-env-{}", std::process::id()));
        fs::create_dir_all(&base).expect("base");
        let environment = AgentEnvironment::prepare(&base, "agent-test").expect("prepare");
        assert!(bus_config("unix:path=/x/bus").contains("<listen>unix:path=/x/bus</listen>"));
        assert!(!bus_config("unix:path=/x/bus").contains("servicedir"));
        let runtime = environment.runtime().to_path_buf();
        assert_eq!(runtime, base.join("agent-test.agent/runtime"));
        assert!(runtime.is_dir());
        assert!(environment.capability_file().starts_with(&runtime));
        let command = environment
            .command("agent-test", &["true".to_string()], false)
            .expect("command");
        let envs: Vec<_> = command.get_envs().collect();
        let value = |name: &str| {
            envs.iter()
                .find(|(key, _)| *key == name)
                .and_then(|(_, value)| *value)
                .map(|value| value.to_owned())
        };
        assert_eq!(value("XDG_RUNTIME_DIR"), Some(runtime.clone().into()));
        assert_eq!(value("WAYLAND_DISPLAY"), Some("agent-test".into()));
        assert!(
            envs.iter()
                .any(|(key, value)| *key == "DISPLAY" && value.is_none())
        );
        drop(environment);
        assert!(!base.join("agent-test.agent").exists());
        let _ = fs::remove_dir_all(&base);
    }
}
