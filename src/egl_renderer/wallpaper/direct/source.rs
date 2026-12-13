//! Session-start selection. External executable selection is an explicit developer
//! opt-in, not a plugin trust boundary. PluginRuntime integration follows separately.
use std::{
    collections::BTreeMap,
    io,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Debug)]
pub(super) struct Source {
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub settings: Vec<(String, String)>,
    pub properties: String,
    pub property_defaults: BTreeMap<String, String>,
    pub interactive: bool,
    pub web_accelerated: bool,
    pub automatic_extent: bool,
    pub library_path: Option<PathBuf>,
    pub sandbox: Option<super::sandbox::Profile>,
    pub lease: Option<Arc<std::fs::File>>,
    pub native_canvas: bool,
    pub canvas_area_limit: bool,
    pub permissions: Option<super::selection::Permissions>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn absolute(value: PathBuf) -> io::Result<PathBuf> {
    if !value.is_absolute() {
        return Err(invalid(
            "wallpaper executable and content paths must be absolute",
        ));
    }
    Ok(value)
}

pub(in crate::egl_renderer::wallpaper) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_WALLPAPER_VIDEO_PATH").is_some()
            || std::env::var_os("TYPHON_WALLPAPER_EXTERNAL_RENDERER").is_some()
            || std::env::var_os("TYPHON_WALLPAPER_ENGINE_PROJECT").is_some()
    })
}

fn default_fps() -> u64 {
    let ns = super::super::frame_interval_ns().max(1);
    (1_000_000_000u64.saturating_add(ns / 2) / ns).clamp(1, 60)
}
// Stable lock outside the removable generation. Shared lock covers lookup,
// launch and process lifetime; registry mutations acquire exclusive locks.
fn engine_lease() -> io::Result<Arc<std::fs::File>> {
    use std::os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share")
        });
    let root = absolute(data)?.join("astrea/plugins");
    let meta = std::fs::symlink_metadata(&root)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return Err(invalid("unsafe plugin registry"));
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(root.join(".org.astrea.wallpaper.provider.direct.lock"))?;
    let m = file.metadata()?;
    if !m.is_file() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err(invalid("unsafe renderer lease"));
    }
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Arc::new(file))
}
fn load(output: (u32, u32), cancel: &Arc<AtomicBool>) -> io::Result<Source> {
    let project = std::env::var_os("TYPHON_WALLPAPER_ENGINE_PROJECT");
    let video = std::env::var_os("TYPHON_WALLPAPER_VIDEO_PATH");
    let external = std::env::var_os("TYPHON_WALLPAPER_EXTERNAL_RENDERER");
    if let Some(project) = project {
        if video.is_some() || external.is_some() {
            return Err(invalid("conflicting wallpaper sources"));
        }
        return engine(absolute(project.into())?, output, None, cancel);
    }
    match (video, external) {
        (Some(path), None) => video_source(path.into(), output, default_fps(), None, None, false, 100),
        (None, Some(path)) => {
            let args =
                std::env::var("TYPHON_WALLPAPER_EXTERNAL_ARGS").unwrap_or_else(|_| "[]".into());
            let settings =
                std::env::var("TYPHON_WALLPAPER_EXTERNAL_SETTINGS").unwrap_or_else(|_| "{}".into());
            let properties = std::env::var("TYPHON_WALLPAPER_EXTERNAL_PROPERTIES")
                .unwrap_or_else(|_| "{}".into());
            if args.len() + settings.len() + properties.len() > 24 * 1024 {
                return Err(invalid("external renderer configuration exceeds 24 KiB"));
            }
            let arguments: Vec<String> = serde_json::from_str(&args).map_err(io::Error::other)?;
            if arguments.len() > 32
                || arguments
                    .iter()
                    .any(|a| a == "--ipc" || a.starts_with("--ipc="))
            {
                return Err(invalid("invalid external renderer arguments"));
            }
            let settings: BTreeMap<String, String> =
                serde_json::from_str(&settings).map_err(io::Error::other)?;
            let automatic_extent = settings.get("resolution").is_some_and(|v| v == "-2");
            let _: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(&properties).map_err(io::Error::other)?;
            Ok(Source {
                executable: absolute(path.into())?,
                arguments,
                settings: settings.into_iter().collect(),
                properties,
                property_defaults: BTreeMap::new(),
                interactive: true,
                web_accelerated: false,
                automatic_extent,
                library_path: None,
                sandbox: None,
                lease: None,
                native_canvas: false,
                canvas_area_limit: false,
                permissions: None,
            })
        }
        _ => Err(invalid("select exactly one direct wallpaper source")),
    }
}

fn video_source(path: PathBuf, output: (u32, u32), fps: u64, resolution: Option<i32>, custom_extent: Option<u32>, audio_enabled: bool, volume: u32) -> io::Result<Source> {
    let path = absolute(path)?;
    let path = path
        .to_str()
        .ok_or_else(|| invalid("video path is not UTF-8"))?;
    let executable = match std::env::var_os("TYPHON_WALLPAPER_VIDEO_WORKER") {
        Some(path) => absolute(path.into())?,
        None => std::env::current_exe()?
            .with_file_name("typhon-video-worker")
            .join("typhon-video-worker"),
    };
    let resolution = resolution.unwrap_or_else(|| {
        if std::env::var_os("TYPHON_WALLPAPER_VIDEO_FIXED_RESOLUTION").is_some_and(|v| v == "1") { -1 } else { -2 }
    });
    let automatic_extent = resolution == -2;
    Ok(Source {
        executable,
        arguments: vec!["--path".into(), path.into()],
        settings: vec![
            ("hwdec".into(), "auto".into()),
            ("loop_file".into(), "inf".into()),
            // Downscale only; preserve native aspect ratio. The cap is
            // negotiated at startup, not a dynamic resize policy.
            (
                "resolution".into(),
                resolution.to_string(),
            ),
            (
                "custom_extent".into(),
                custom_extent.unwrap_or_else(|| output.0.min(output.1).clamp(2, 8192)).to_string(),
            ),
            ("enable_audio".into(), audio_enabled.to_string()),
            ("volume".into(), volume.to_string()),
            ("fps".into(), fps.to_string()),
        ],
        properties: "{}".into(),
        property_defaults: BTreeMap::new(),
        interactive: false,
        web_accelerated: false,
        automatic_extent,
        library_path: None,
        sandbox: None,
        lease: None,
        native_canvas: false,
        canvas_area_limit: false,
        permissions: None,
    })
}
pub(super) fn load_selected(
    output: (u32, u32),
    selected: Option<&super::selection::Selection>,
    cancel: &Arc<AtomicBool>,
) -> io::Result<Source> {
    use super::selection::Selection;
    match selected {
        None => load(output, cancel),
        Some(s) => {
            s.validate_content()?;
            match s {
                Selection::Video { path, fps, resolution, custom_extent, audio_enabled, volume } => {
                    video_source(path.canonicalize()?, output, u64::from(*fps), *resolution, *custom_extent, audio_enabled.unwrap_or(false), volume.unwrap_or(100))
                }
                Selection::Engine { project, .. } => {
                    engine(project.clone(), output, Some(s), cancel)
                }
                _ => Err(invalid("selection does not launch a direct renderer")),
            }
        }
    }
}
/// Explicit developer launch of an installed OWE bundle. Runtime package
/// authorization and installation selection are a later PluginRuntime phase.
#[derive(Clone, serde::Deserialize)]
struct Installed {
    root: PathBuf,
    executable: PathBuf,
    network: bool,
}
struct Verification {
    result: std::sync::Mutex<Option<Result<Installed, String>>>,
    ready: std::sync::Condvar,
    waiters: std::sync::Mutex<VerificationWaiters>,
}
struct VerificationWaiters {
    open: bool,
    entries: Vec<std::sync::Weak<AtomicBool>>,
}
impl VerificationWaiters {
    fn active(&mut self) -> bool {
        self.entries
            .retain(|c| c.upgrade().is_some_and(|c| !c.load(Ordering::Acquire)));
        !self.entries.is_empty()
    }
    fn join(&mut self, cancel: &Arc<AtomicBool>) -> bool {
        if !self.open || !self.active() || cancel.load(Ordering::Acquire) {
            return false;
        }
        self.entries.push(Arc::downgrade(cancel));
        true
    }
}
/// Only coalesce overlapping verification requests. No permanent trust cache:
/// a later launch rehashes the generation, even if mtimes are unchanged.
fn authorize_cancel(
    cli: &std::path::Path,
    kind: &str,
    cancel: &Arc<AtomicBool>,
) -> io::Result<Installed> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "verification cancelled",
        ));
    }
    static FLIGHT: OnceLock<
        std::sync::Mutex<
            std::collections::HashMap<(PathBuf, String), std::sync::Weak<Verification>>,
        >,
    > = OnceLock::new();
    let key = (cli.to_owned(), kind.to_owned());
    let (flight, leader) = {
        let mut slot = FLIGHT
            .get_or_init(Default::default)
            .lock()
            .map_err(|_| invalid("verification registry poisoned"))?;
        slot.retain(|_, f| f.strong_count() > 0);
        if let Some(f) = slot
            .get(&key)
            .and_then(std::sync::Weak::upgrade)
            .filter(|f| f.waiters.lock().is_ok_and(|mut w| w.join(cancel)))
        {
            (f, false)
        } else {
            let f = Arc::new(Verification {
                result: Default::default(),
                ready: Default::default(),
                waiters: std::sync::Mutex::new(VerificationWaiters {
                    open: true,
                    entries: vec![Arc::downgrade(cancel)],
                }),
            });
            slot.insert(key, Arc::downgrade(&f));
            (f, true)
        }
    };
    if leader {
        let result = (|| -> io::Result<Installed> {
            use std::{
                io::Read,
                os::{fd::AsRawFd, unix::process::CommandExt},
                process::{Command, Stdio},
                time::{Duration, Instant},
            };
            {
                let mut waiters = flight
                    .waiters
                    .lock()
                    .map_err(|_| invalid("verification waiters poisoned"))?;
                if !waiters.active() {
                    waiters.open = false;
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "verification cancelled",
                    ));
                }
            }
            let mut child = Command::new(cli)
                .args(["resolve-wallpaper-renderer", kind])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()?;
            let mut pipe = child.stdout.take().unwrap();
            let flags = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL) };
            let result = (|| -> io::Result<Vec<u8>> {
                if flags < 0
                    || unsafe {
                        libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK)
                    } < 0
                {
                    return Err(io::Error::last_os_error());
                }
                let deadline = Instant::now() + Duration::from_secs(30);
                let mut bytes = Vec::new();
                let mut buf = [0u8; 4096];
                let mut eof = false;
                loop {
                    {
                        let mut waiters = flight
                            .waiters
                            .lock()
                            .map_err(|_| invalid("verification waiters poisoned"))?;
                        if !waiters.active() {
                            // Make abandonment and admission mutually exclusive.
                            // A newer selection starts a fresh verification.
                            waiters.open = false;
                            return Err(io::Error::new(
                                io::ErrorKind::Interrupted,
                                "verification cancelled",
                            ));
                        }
                    }
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "verification timeout",
                        ));
                    }
                    match pipe.read(&mut buf) {
                        Ok(0) => eof = true,
                        Ok(n) => {
                            bytes.extend_from_slice(&buf[..n]);
                            if bytes.len() > 16384 {
                                return Err(invalid("verification reply exceeds limit"));
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                            ) => {}
                        Err(e) => return Err(e),
                    }
                    if let Some(status) = child.try_wait()? {
                        if !status.success() {
                            return Err(io::Error::other(format!(
                                "PluginRuntime authorization failed: {status}"
                            )));
                        }
                        loop {
                            match pipe.read(&mut buf) {
                                Ok(0) => return Ok(bytes),
                                Ok(n) => {
                                    bytes.extend_from_slice(&buf[..n]);
                                    if bytes.len() > 16384 {
                                        return Err(invalid("verification reply exceeds limit"));
                                    }
                                }
                                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                                Err(e) => return Err(e),
                            }
                        }
                    }
                    if eof {
                        // stdout can close just before exit; avoid spinning on HUP.
                        std::thread::sleep(Duration::from_millis(1));
                    } else {
                        let mut fd = libc::pollfd {
                            fd: pipe.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        let rc = unsafe { libc::poll(&mut fd, 1, 25) };
                        if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
                        {
                            return Err(io::Error::last_os_error());
                        }
                    }
                }
            })();
            if result.is_err() {
                if child.try_wait().is_ok_and(|status| status.is_none()) {
                    unsafe {
                        libc::kill(-(child.id() as i32), libc::SIGKILL);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            let bytes = result?;
            serde_json::from_slice(&bytes).map_err(io::Error::other)
        })()
        .map_err(|e| e.to_string());
        flight
            .waiters
            .lock()
            .map_err(|_| invalid("verification waiters poisoned"))?
            .open = false;
        *flight
            .result
            .lock()
            .map_err(|_| invalid("verification state poisoned"))? = Some(result);
        flight.ready.notify_all();
    }
    let result = flight
        .result
        .lock()
        .map_err(|_| invalid("verification state poisoned"))?;
    let mut result = result;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(32);
    while result.is_none() {
        if cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "verification cancelled",
            ));
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        result = flight
            .ready
            .wait_timeout(result, std::time::Duration::from_millis(25))
            .map_err(|_| invalid("verification wait poisoned"))?
            .0;
    }
    if cancel.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "verification cancelled",
        ));
    }
    result
        .as_ref()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "shared package verification timeout",
            )
        })?
        .clone()
        .map_err(io::Error::other)
}
fn engine(
    project: PathBuf,
    output: (u32, u32),
    selected: Option<&super::selection::Selection>,
    cancel: &Arc<AtomicBool>,
) -> io::Result<Source> {
    let managed = match selected {
        Some(super::selection::Selection::Engine {
            assets,
            settings,
            properties,
            permissions,
            canvas_area_limit,
            ..
        }) => Some((
            assets,
            settings,
            properties,
            permissions,
            *canvas_area_limit,
        )),
        _ => None,
    };
    use std::io::Read;
    let project = project.canonicalize()?;
    super::selection::validate_mount(&project)?;
    let mut raw = Vec::new();
    use std::os::unix::fs::OpenOptionsExt;
    let manifest = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(project.join("project.json"))?;
    if !manifest.metadata()?.is_file() {
        return Err(invalid("project manifest is not a regular file"));
    }
    manifest.take(1024 * 1024 + 1).read_to_end(&mut raw)?;
    if raw.len() > 1024 * 1024 {
        return Err(invalid("project metadata exceeds limit"));
    }
    let meta: serde_json::Value = serde_json::from_slice(&raw).map_err(io::Error::other)?;
    let kind = meta
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(kind.as_str(), "scene" | "web") {
        return Err(invalid("expected a scene or web Workshop project"));
    }
    let cli = std::env::var_os("TYPHON_WALLPAPER_PLUGIN_RUNTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let installed = PathBuf::from("/usr/local/bin/astrea-plugin");
            if installed.is_file() {
                installed
            } else {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                    .join(".local/bin/astrea-plugin")
            }
        });
    let cli = absolute(cli)?;
    let lease = engine_lease()?;
    let installed = authorize_cancel(&cli, &kind, cancel)?;
    let root = absolute(installed.root)?.canonicalize()?;
    if managed.is_none()
        && let Some(requested) = std::env::var_os("TYPHON_WALLPAPER_ENGINE_ROOT")
    {
        if absolute(requested.into())?.canonicalize()? != root {
            return Err(invalid(
                "ENGINE_ROOT differs from selected signed generation",
            ));
        }
    }
    let executable = absolute(installed.executable)?.canonicalize()?;
    if !executable.starts_with(&root) {
        return Err(invalid("renderer executable escapes bundle"));
    }
    let mut scene_assets = None;
    let mut arguments = Vec::new();
    let utf8 = |path: &std::path::Path| {
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| invalid("non UTF-8 project path"))
    };
    match kind.as_str() {
        "scene" => {
            let relative = meta
                .get("file")
                .and_then(|v| v.as_str())
                .ok_or_else(|| invalid("scene project missing file"))?;
            let file = project.join(relative);
            // Workshop scene.json may be packaged in scene.pkg.
            let source = if file.is_file() {
                file
            } else {
                file.with_extension("pkg")
            }
            .canonicalize()?;
            if !source.starts_with(&project) || !source.is_file() {
                return Err(invalid("scene path escapes project"));
            }
            let assets = if let Some((assets, ..)) = managed {
                assets
                    .clone()
                    .ok_or_else(|| invalid("Scene assets required"))?
            } else {
                std::env::var_os("TYPHON_WALLPAPER_ENGINE_ASSETS")
                    .ok_or_else(|| invalid("ENGINE_ASSETS is required for Scene"))?
                    .into()
            };
            let assets = absolute(assets)?.canonicalize()?;
            super::selection::validate_mount(&assets)?;
            if !assets.is_dir() {
                return Err(invalid("invalid Scene assets directory"));
            }
            arguments.extend([
                "--path".into(),
                utf8(&source)?,
                "--assets".into(),
                utf8(&assets)?,
            ]);
            scene_assets = Some(assets);
        }
        "web" => {
            arguments.extend(["--path".into(), utf8(&project)?]);
        }
        _ => return Err(invalid("expected a scene or web Workshop project")),
    };
    let id = project
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or("0");
    arguments.extend(["--workshop_id".into(), id.into()]);
    let (settings, properties) = if let Some((_, settings, properties, ..)) = managed {
        (
            serde_json::to_string(settings)?,
            serde_json::to_string(properties)?,
        )
    } else {
        (
            std::env::var("TYPHON_WALLPAPER_EXTERNAL_SETTINGS").unwrap_or_else(|_| "{}".into()),
            std::env::var("TYPHON_WALLPAPER_EXTERNAL_PROPERTIES").unwrap_or_else(|_| "{}".into()),
        )
    };
    if settings.len() + properties.len() > 24 * 1024 {
        return Err(invalid("wallpaper settings exceed 24 KiB"));
    }
    let mut settings: BTreeMap<String, String> =
        serde_json::from_str(&settings).map_err(io::Error::other)?;
    let _: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&properties).map_err(io::Error::other)?;
    if let Some(fps) = settings.get("fps") {
        if !fps.parse::<u32>().is_ok_and(|v| (1..=60).contains(&v)) {
            return Err(invalid("fps must be 1..60"));
        }
    }
    settings.remove("remote_debugging_port");
    settings.entry("resolution".into()).or_insert("-2".into());
    settings
        .entry("custom_extent".into())
        .or_insert(output.0.min(output.1).to_string());
    settings
        .entry("fps".into())
        .or_insert(default_fps().to_string());
    settings
        .entry("enable_audio".into())
        .or_insert("false".into());
    let audio_playback = settings.get("enable_audio").is_some_and(|v| matches!(v.as_str(), "true" | "1"));
    let automatic_extent = settings.get("resolution").is_some_and(|v| v == "-2");
    let web_accelerated = managed.is_some()
        && kind == "web"
        && settings
            .get("shared_texture_enabled")
            .is_none_or(|v| !matches!(v.as_str(), "false" | "0"));
    if kind != "web" {
        settings.remove("shared_texture_enabled");
    }
    Ok(Source {
        executable,
        arguments,
        settings: settings.into_iter().collect(),
        properties,
        property_defaults: super::selection::property_defaults(&meta),
        interactive: true,
        web_accelerated,
        automatic_extent,
        library_path: Some(root.join("lib")),
        lease: Some(lease),
        // The existing bridge validates proportional extents even in mode 2.
        // Exact output aspect is an explicit experiment, never the default.
        native_canvas: managed.is_none()
            && std::env::var_os("TYPHON_WALLPAPER_SCENE_NATIVE_CANVAS").is_some_and(|v| v == "1"),
        canvas_area_limit: managed.map_or_else(
            || {
                std::env::var_os("TYPHON_WALLPAPER_ENGINE_CANVAS_AREA_LIMIT")
                    .is_some_and(|v| v == "1")
            },
            |v| v.4,
        ),
        permissions: managed.map(|v| v.3.clone()),
        sandbox: Some(super::sandbox::Profile {
            root,
            project,
            assets: scene_assets,
            scene_cache: kind == "scene",
            audio_playback,
            cache_permissions: managed.map(|v| v.3.clone()),
            network: installed.network
                && managed.map_or_else(
                    || {
                        std::env::var_os("TYPHON_WALLPAPER_ENGINE_NETWORK")
                            .is_some_and(|v| v == "1")
                    },
                    |v| v.3.network,
                ),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn authorize(cli: &std::path::Path, kind: &str) -> io::Result<Installed> {
        authorize_cancel(cli, kind, &Arc::new(AtomicBool::new(false)))
    }
    #[test]
    fn verification_waiters_do_not_reopen_abandoned_or_completed_flights() {
        let old = Arc::new(AtomicBool::new(false));
        let next = Arc::new(AtomicBool::new(false));
        let mut waiters = VerificationWaiters {
            open: true,
            entries: vec![Arc::downgrade(&old)],
        };
        assert!(waiters.join(&next));
        old.store(true, Ordering::Release);
        assert!(waiters.active());
        assert_eq!(waiters.entries.len(), 1);
        next.store(true, Ordering::Release);
        assert!(!waiters.active());
        let replacement = Arc::new(AtomicBool::new(false));
        assert!(!waiters.join(&replacement));
        waiters.open = false;
        assert!(!waiters.join(&replacement));
        assert!(waiters.entries.is_empty());
    }

    #[test]
    fn abandoned_verification_cancels_promptly() {
        use std::{
            os::unix::fs::PermissionsExt,
            time::{Duration, Instant},
        };
        let dir = std::env::temp_dir().join(format!("typhon-auth-cancel-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let cli = dir.join("resolver");
        let started = dir.join("started");
        std::fs::write(
            &cli,
            format!(
                "#!/bin/sh\nprintf 'started' > '{}'\nsleep 30\n",
                started.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        let worker = std::thread::spawn(move || authorize_cancel(&cli, "scene", &c));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !started.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(started.exists());
        let now = Instant::now();
        cancel.store(true, Ordering::Release);
        assert!(worker.join().unwrap().is_err());
        assert!(now.elapsed() < Duration::from_secs(1));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn overlapping_authorizations_share_one_invocation() {
        use std::{os::unix::fs::PermissionsExt, sync::Barrier};
        let dir = std::env::temp_dir().join(format!("typhon-auth-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let cli = dir.join("resolver");
        let calls = dir.join("calls");
        std::fs::write(&cli,format!("#!/bin/sh\nprintf '1\\n' >> '{}'\nsleep 0.2\nprintf '%s' '{{\"root\":\"/tmp\",\"executable\":\"/tmp/renderer\",\"network\":false}}'\n",calls.display())).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let cli = cli.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    authorize(&cli, "scene").unwrap()
                })
            })
            .collect();
        barrier.wait();
        for h in handles {
            assert_eq!(h.join().unwrap().root, PathBuf::from("/tmp"));
        }
        assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
        authorize(&cli, "scene").unwrap();
        assert_eq!(
            std::fs::read_to_string(&calls).unwrap().lines().count(),
            2,
            "later startup must reverify"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
