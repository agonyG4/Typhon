//! Versioned, bounded selection contract shared with the Typhon host.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
pub const FILE: &str = "wallpaper-selection.json";
pub const LIMIT: usize = 256 * 1024;
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    pub network: bool,
    pub audio_response: bool,
    pub mpris: bool,
    pub pointer: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Selection {
    #[default]
    Off,
    Legacy,
    Video {
        path: PathBuf,
        #[serde(default = "fps")]
        fps: u32,
    },
    Engine {
        project: PathBuf,
        #[serde(default)]
        assets: Option<PathBuf>,
        #[serde(default)]
        settings: BTreeMap<String, String>,
        #[serde(default)]
        properties: BTreeMap<String, serde_json::Value>,
        #[serde(default)]
        permissions: Permissions,
        #[serde(default)]
        canvas_area_limit: bool,
    },
}
fn fps() -> u32 {
    30
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub schema: u32,
    pub revision: u64,
    pub enabled: bool,
    pub outputs: BTreeMap<String, Selection>,
}
impl Default for Document {
    fn default() -> Self {
        Self {
            schema: 1,
            revision: 0,
            enabled: true,
            outputs: BTreeMap::new(),
        }
    }
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
pub fn valid_connector(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn path(p: &Path) -> io::Result<()> {
    if !p.is_absolute() || p.as_os_str().len() > 4096 {
        return Err(invalid("selection paths must be bounded and absolute"));
    }
    Ok(())
}
pub(super) fn validate_mount(p: &Path) -> io::Result<()> {
    let p = p.canonicalize()?;
    if p.components().count() < 3
        || [
            "/dev", "/proc", "/sys", "/run", "/etc", "/usr", "/boot", "/var",
        ]
        .iter()
        .any(|root| p.starts_with(root))
    {
        return Err(invalid("overbroad wallpaper mount"));
    }
    if let Some(home) = std::env::var_os("HOME").and_then(|v| PathBuf::from(v).canonicalize().ok())
    {
        if home.starts_with(&p)
            || [
                ".ssh",
                ".gnupg",
                ".config",
                ".local/state",
                ".local/share/keyrings",
                ".mozilla",
            ]
            .iter()
            .any(|name| {
                let private = home.join(name);
                p.starts_with(&private) || private.starts_with(&p)
            })
        {
            return Err(invalid("wallpaper mount exposes private user data"));
        }
    }
    if let Some(runtime) =
        std::env::var_os("XDG_RUNTIME_DIR").and_then(|v| PathBuf::from(v).canonicalize().ok())
    {
        if runtime.starts_with(&p) || p.starts_with(&runtime) {
            return Err(invalid("wallpaper mount exposes runtime sockets"));
        }
    }
    Ok(())
}
impl Selection {
    #[allow(dead_code)]
    pub fn interval_ns(&self) -> Option<u64> {
        let fps = match self {
            Self::Video { fps, .. } => Some(*fps),
            Self::Engine { settings, .. } => settings.get("fps").and_then(|v| v.parse().ok()),
            _ => None,
        }?;
        Some(1_000_000_000u64.div_ceil(u64::from(fps).clamp(1, 60)))
    }
    // Only changes with explicit live-wire semantics. Removing an override
    // requires recreating the producer to restore its original default.
    #[allow(dead_code)]
    pub fn live_patch(&self, next: &Self) -> Option<Vec<(String, String)>> {
        let (
            Self::Engine {
                project: a,
                assets: aa,
                settings: as_,
                properties: ap,
                permissions: perm,
                canvas_area_limit: cap,
            },
            Self::Engine {
                project: b,
                assets: ba,
                settings: bs,
                properties: bp,
                permissions: bp_,
                canvas_area_limit: bc,
            },
        ) = (self, next)
        else {
            return None;
        };
        if a != b
            || aa != ba
            || perm != bp_
            || cap != bc
            || as_.keys().any(|k| !bs.contains_key(k))
            || ap.keys().any(|k| !bp.contains_key(k))
        {
            return None;
        }
        let mut result = Vec::new();
        for (k, v) in bs {
            if as_.get(k) == Some(v) {
                continue;
            }
            if !matches!(
                k.as_str(),
                "fps" | "volume" | "playback_rate" | "mouse_parallax"
            ) {
                return None;
            }
            result.push((k.clone(), v.clone()));
        }
        for (k, v) in bp {
            if ap.get(k) == Some(v) {
                continue;
            }
            if bs.contains_key(k)
                || matches!(
                    k.as_str(),
                    "enable_audio"
                        | "audio_response"
                        | "msaa"
                        | "fill_mode"
                        | "volume"
                        | "playback_rate"
                        | "mouse_parallax"
                )
            {
                return None;
            }
            result.push((k.clone(), serde_json::to_string(v).ok()?));
        }
        Some(result)
    }
    // A session-local retry override. Never persist it to the desired
    // configuration: a new selection/generation may work with acceleration.
    #[allow(dead_code)]
    pub fn with_web_cpu_fallback(&self) -> Option<Self> {
        let mut next = self.clone();
        let Self::Engine { settings, .. } = &mut next else {
            return None;
        };
        settings.insert("shared_texture_enabled".into(), "false".into());
        next.validate().ok()?;
        Some(next)
    }
    pub fn validate(&self) -> io::Result<()> {
        match self {
            Self::Video { path: p, fps } => {
                path(p)?;
                if !(1..=60).contains(fps) {
                    return Err(invalid("fps must be 1..60"));
                }
            }
            Self::Engine {
                project,
                assets,
                settings,
                properties,
                ..
            } => {
                path(project)?;
                if let Some(p) = assets {
                    path(p)?;
                }
                if settings.len() + properties.len() > 128
                    || serde_json::to_vec(&(settings, properties))?.len() > 24 * 1024
                {
                    return Err(invalid("engine settings exceed limit"));
                }
                for (k, v) in settings {
                    if !matches!(
                        k.as_str(),
                        "fps"
                            | "volume"
                            | "playback_rate"
                            | "mouse_parallax"
                            | "fill_mode"
                            | "resolution"
                            | "custom_extent"
                            | "enable_audio"
                            | "audio_response"
                            | "msaa"
                            | "shared_texture_enabled"
                    ) || v.len() > 256
                        || v.contains('\0')
                    {
                        return Err(invalid("unsupported engine setting"));
                    }
                    if k == "shared_texture_enabled"
                        && !matches!(v.as_str(), "true" | "false" | "1" | "0")
                    {
                        return Err(invalid("shared_texture_enabled must be boolean"));
                    }
                    if k == "fps" && !v.parse::<u32>().is_ok_and(|f| (1..=60).contains(&f)) {
                        return Err(invalid("fps must be 1..60"));
                    }
                }
                for k in properties.keys() {
                    if k.is_empty()
                        || k.len() > 256
                        || k.starts_with("astrea.")
                        || k.contains('\0')
                        || matches!(
                            k.as_str(),
                            "render_node"
                                | "remote_debugging_port"
                                | "resolution"
                                | "custom_extent"
                                | "fps"
                                | "hwdec"
                                | "shared_texture_enabled"
                        )
                    {
                        return Err(invalid("reserved property key"));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub fn validate_content(&self) -> io::Result<()> {
        self.validate()?;
        match self {
            Self::Video { path, .. } => {
                if !path.canonicalize()?.is_file() {
                    return Err(invalid("video file missing"));
                }
            }
            Self::Engine {
                project, assets, ..
            } => {
                let project = project.canonicalize()?;
                validate_mount(&project)?;
                if !project.is_dir() {
                    return Err(invalid("project must be a directory"));
                }
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                    .open(project.join("project.json"))?;
                if !file.metadata()?.is_file() {
                    return Err(invalid("project manifest must be a regular file"));
                }
                let mut raw = Vec::new();
                file.take(1024 * 1024 + 1).read_to_end(&mut raw)?;
                if raw.len() > 1024 * 1024 {
                    return Err(invalid("project manifest exceeds limit"));
                }
                let meta: serde_json::Value = serde_json::from_slice(&raw)?;
                let kind = meta
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                match kind.as_str() {
                    "scene" => {
                        let assets = assets
                            .as_ref()
                            .ok_or_else(|| invalid("Scene assets required"))?
                            .canonicalize()?;
                        validate_mount(&assets)?;
                        if !assets.is_dir() || assets.parent().is_none() {
                            return Err(invalid("invalid Scene assets directory"));
                        }
                        if std::env::var_os("HOME")
                            .and_then(|p| PathBuf::from(p).canonicalize().ok())
                            .as_ref()
                            == Some(&assets)
                        {
                            return Err(invalid("Scene assets must not expose the home directory"));
                        }
                        let entry = meta
                            .get("file")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| invalid("Scene project missing entry"))?;
                        let entry = project.join(entry);
                        let entry = if entry.is_file() {
                            entry
                        } else {
                            entry.with_extension("pkg")
                        }
                        .canonicalize()?;
                        if !entry.starts_with(&project) || !entry.is_file() {
                            return Err(invalid("Scene entry escapes project"));
                        }
                    }
                    "web" => {
                        if let Some(entry) = meta.get("file").and_then(|v| v.as_str()) {
                            let entry = project.join(entry).canonicalize()?;
                            if !entry.starts_with(&project) || !entry.is_file() {
                                return Err(invalid("Web entry escapes project"));
                            }
                        }
                    }
                    _ => return Err(invalid("expected a Scene or Web project")),
                }
            }
            _ => {}
        }
        Ok(())
    }
}
impl Document {
    pub fn validate(&self) -> io::Result<()> {
        if self.schema != 1 || self.revision == 0 || self.outputs.len() > 32 {
            return Err(invalid("unsupported wallpaper selection document"));
        }
        for (k, v) in &self.outputs {
            if !valid_connector(k) {
                return Err(invalid("invalid connector"));
            }
            v.validate()?;
        }
        Ok(())
    }
}
pub fn read(path: &Path) -> io::Result<Option<Document>> {
    let f = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let m = f.metadata()?;
    if !m.is_file() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err(invalid("unsafe wallpaper selection permissions"));
    }
    let mut bytes = Vec::new();
    f.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err(invalid("wallpaper selection document too large"));
    }
    let value: Document = serde_json::from_slice(&bytes)?;
    value.validate()?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn engine() -> Selection {
        Selection::Engine {
            project: "/tmp/wallpapers/a".into(),
            assets: None,
            settings: [("fps".into(), "30".into())].into_iter().collect(),
            properties: Default::default(),
            permissions: Permissions::default(),
            canvas_area_limit: false,
        }
    }
    #[test]
    fn patch_only_changes_compatible_overrides() {
        let a = engine();
        let mut b = a.clone();
        if let Selection::Engine {
            settings,
            properties,
            ..
        } = &mut b
        {
            settings.insert("fps".into(), "45".into());
            properties.insert("color".into(), serde_json::json!(true));
        }
        assert_eq!(b.interval_ns(), Some(1_000_000_000u64.div_ceil(45)));
        assert_eq!(
            a.live_patch(&b).unwrap(),
            vec![("fps".into(), "45".into()), ("color".into(), "true".into())]
        );
        assert!(b.live_patch(&a).is_none());
        if let Selection::Engine { permissions, .. } = &mut b {
            permissions.network = true;
        }
        assert!(a.live_patch(&b).is_none());
    }
    #[test]
    fn cpu_fallback_is_respawn_only_and_not_persistent() {
        let desired = engine();
        let retry = desired.with_web_cpu_fallback().unwrap();
        assert!(retry.validate().is_ok());
        assert!(desired.live_patch(&retry).is_none());
        assert_ne!(desired, retry);
        if let Selection::Engine { settings, .. } = retry {
            assert_eq!(
                settings.get("shared_texture_enabled").map(String::as_str),
                Some("false")
            );
        }
        assert!(Selection::Off.with_web_cpu_fallback().is_none());
    }
    #[test]
    fn mount_rejects_broad_host_paths() {
        assert!(validate_mount(Path::new("/")).is_err());
        assert!(validate_mount(Path::new("/run")).is_err());
        assert!(validate_mount(Path::new("/etc")).is_err());
        if let Some(home) = std::env::var_os("HOME") {
            assert!(validate_mount(Path::new(&home)).is_err());
        }
    }
}
