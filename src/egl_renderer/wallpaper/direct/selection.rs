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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolution: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        custom_extent: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audio_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        volume: Option<u32>,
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FullscreenAction {
    Continue,
    Mute,
    #[default]
    Pause,
    Stop,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockedAction {
    #[default]
    Pause,
    Stop,
    PlayMuted,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyScope {
    #[default]
    CurrentDisplay,
    AllDisplays,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowConditions {
    pub any: bool,
    pub focused: bool,
    pub maximized: bool,
    pub fullscreen: bool,
}
impl FullscreenAction {
    pub fn rank(self) -> u8 {
        match self { Self::Continue => 0, Self::Mute => 1, Self::Pause => 2, Self::Stop => 3 }
    }
    pub fn strongest(self, other: Self) -> Self {
        if self.rank() >= other.rank() { self } else { other }
    }
    pub fn from_rank(rank: u8) -> Self {
        match rank { 1 => Self::Mute, 2 => Self::Pause, 3 => Self::Stop, _ => Self::Continue }
    }
}
fn continue_action() -> FullscreenAction { FullscreenAction::Continue }
fn pause_action() -> FullscreenAction { FullscreenAction::Pause }
fn is_pause(v: &FullscreenAction) -> bool { *v == FullscreenAction::Pause }
fn is_continue(v: &FullscreenAction) -> bool { *v == FullscreenAction::Continue }
fn is_current(v: &PolicyScope) -> bool { *v == PolicyScope::CurrentDisplay }
fn default_resume_delay(v: &u32) -> bool { *v == 250 }
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    #[serde(default = "continue_action", skip_serializing_if = "is_continue")]
    pub any_window: FullscreenAction,
    #[serde(default = "continue_action", skip_serializing_if = "is_continue")]
    pub focused: FullscreenAction,
    #[serde(default = "continue_action", skip_serializing_if = "is_continue")]
    pub maximized: FullscreenAction,
    pub fullscreen: FullscreenAction,
    #[serde(default = "pause_action", skip_serializing_if = "is_pause")]
    pub gamemode: FullscreenAction,
    #[serde(default = "continue_action", skip_serializing_if = "is_continue")]
    pub on_battery: FullscreenAction,
    #[serde(skip_serializing_if = "is_current")]
    pub any_window_scope: PolicyScope,
    #[serde(skip_serializing_if = "is_current")]
    pub focused_scope: PolicyScope,
    #[serde(skip_serializing_if = "is_current")]
    pub maximized_scope: PolicyScope,
    #[serde(skip_serializing_if = "is_current")]
    pub fullscreen_scope: PolicyScope,
    #[serde(skip_serializing_if = "default_resume_delay")]
    pub resume_delay_ms: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignored_apps: Vec<String>,
    pub locked: LockedAction,
    pub fps: Option<u32>,
    pub msaa: Option<u32>,
    pub shared_texture: Option<bool>,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            any_window: FullscreenAction::Continue, focused: FullscreenAction::Continue,
            maximized: FullscreenAction::Continue, fullscreen: FullscreenAction::Pause,
            gamemode: FullscreenAction::Pause, on_battery: FullscreenAction::Continue,
            any_window_scope: PolicyScope::CurrentDisplay, focused_scope: PolicyScope::CurrentDisplay,
            maximized_scope: PolicyScope::CurrentDisplay, fullscreen_scope: PolicyScope::CurrentDisplay,
            resume_delay_ms: 250, ignored_apps: Vec::new(),
            locked: LockedAction::Pause, fps: None, msaa: None, shared_texture: None,
        }
    }
}
impl Preferences {
    pub fn window_action(&self, local: WindowConditions, global: WindowConditions, locked: bool) -> FullscreenAction {
        if locked {
            return match self.locked {
                LockedAction::Pause => FullscreenAction::Pause,
                LockedAction::Stop => FullscreenAction::Stop,
                LockedAction::PlayMuted => FullscreenAction::Mute,
            };
        }
        let applies = |scope, local, global| match scope { PolicyScope::CurrentDisplay => local, PolicyScope::AllDisplays => global };
        let mut result = FullscreenAction::Continue;
        for (action, active) in [
            (self.any_window, applies(self.any_window_scope, local.any, global.any)),
            (self.focused, applies(self.focused_scope, local.focused, global.focused)),
            (self.maximized, applies(self.maximized_scope, local.maximized, global.maximized)),
            (self.fullscreen, applies(self.fullscreen_scope, local.fullscreen, global.fullscreen)),
        ] {
            if active { result = result.strongest(action); }
        }
        result
    }
    pub fn system_action(&self, game: bool, battery: bool) -> FullscreenAction {
        let mut action = FullscreenAction::Continue;
        if game { action = action.strongest(self.gamemode); }
        if battery { action = action.strongest(self.on_battery); }
        action
    }
    fn is_default(&self) -> bool { *self == Self::default() }

    // Global settings override only renderer-wide quality knobs. Keep the
    // selected source, authored properties, permissions and audio untouched.
    pub fn apply(&self, mut source: Selection) -> Selection {
        match &mut source {
            Selection::Video { fps, .. } => {
                if let Some(n) = self.fps { *fps = n; }
            }
            Selection::Engine { settings, assets, .. } => {
                if let Some(n) = self.fps { settings.insert("fps".into(), n.to_string()); }
                if settings.get("enable_audio").is_some_and(|v| matches!(v.as_str(), "true" | "1"))
                {
                    settings.entry("volume".into()).or_insert("100".into());
                }
                if assets.is_some() {
                    if let Some(n) = self.msaa { settings.insert("msaa".into(), n.to_string()); }
                } else if let Some(enabled) = self.shared_texture {
                    settings.insert("shared_texture_enabled".into(), enabled.to_string());
                }
            }
            _ => {}
        }
        source
    }
    // Temporary policy changes never change the persistent desired source.
    #[cfg(test)]
    pub fn temporary(&self, source: Selection, fullscreen: bool, locked: bool) -> Selection {
        let action = self.window_action(WindowConditions { fullscreen, ..Default::default() }, WindowConditions { fullscreen, ..Default::default() }, locked);
        self.temporary_action(source, action)
    }
    pub fn temporary_action(&self, source: Selection, action: FullscreenAction) -> Selection {
        let mut source = self.apply(source);
        if !matches!(&source, Selection::Video { .. } | Selection::Engine { .. }) {
            return source;
        }
        if action == FullscreenAction::Stop { return Selection::Off; }
        if action == FullscreenAction::Mute {
            match &mut source {
                Selection::Video { audio_enabled, volume, .. } if audio_enabled == &Some(true) => {
                    *volume = Some(0);
                }
                Selection::Engine { settings, .. }
                    if settings.get("enable_audio").is_some_and(|v| matches!(v.as_str(), "true" | "1")) =>
                {
                    settings.insert("volume".into(), "0".into());
                }
                _ => {}
            }
        }
        source
    }
    pub fn validate(&self) -> io::Result<()> {
        if self.resume_delay_ms > 10000 || self.ignored_apps.len() > 128
            || self.ignored_apps.iter().any(|v| v.is_empty() || v.len() > 256 || v.chars().any(char::is_control)) {
            return Err(invalid("invalid wallpaper playback preferences"));
        }
        if self.fps.is_some_and(|n| !(1..=60).contains(&n)) {
            return Err(invalid("fps must be 1..60"));
        }
        if self.msaa.is_some_and(|n| ![1, 2, 4, 8, 16].contains(&n)) {
            return Err(invalid("invalid MSAA sample count"));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub schema: u32,
    pub revision: u64,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Preferences::is_default")]
    pub preferences: Preferences,
    pub outputs: BTreeMap<String, Selection>,
}
impl Default for Document {
    fn default() -> Self {
        Self {
            schema: 1,
            revision: 0,
            enabled: true,
            preferences: Preferences::default(),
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
// Wallframe transports raw property values, not JSON-quoted strings.
// Preserve authored text and combo values exactly; colors use the
// upstream space-separated numeric representation.
#[allow(dead_code)]
pub fn property_wire_value(value: &serde_json::Value) -> Option<String> {
    use serde_json::Value;
    let wire = match value {
        Value::String(v) => v.clone(),
        Value::Bool(_) | Value::Number(_) => value.to_string(),
        Value::Array(parts) => parts.iter().map(|v| v.as_f64().map(|n| n.to_string()))
            .collect::<Option<Vec<_>>>()?.join(" "),
        _ => return None,
    };
    (!wire.contains('\0') && wire.len() <= 24*1024).then_some(wire)
}

#[allow(dead_code)]
pub fn property_defaults(meta: &serde_json::Value) -> BTreeMap<String, String> {
    let Some(schema) = meta["general"]["properties"].as_object() else { return BTreeMap::new(); };
    let mut values = BTreeMap::new();
    let mut size = 0;
    for (key, descriptor) in schema {
        if key.is_empty() || key.len() > 256 || key.contains('\0') || key.starts_with("astrea.")
            || !matches!(descriptor["type"].as_str(), Some("bool"|"slider"|"color"|"combo"|"textinput")) { continue; }
        let Some(value) = descriptor.get("value").and_then(property_wire_value) else { continue; };
        size += key.len() + value.len() + 8;
        if size > 64*1024 || values.len() >= 512 { break; }
        values.insert(key.clone(), value);
    }
    values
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
    // The renderer's startup schema is captured by the preparation worker.
    // No manifest reads or default discovery on the EGL owner.
    #[allow(dead_code)]
    pub fn live_patch(&self, next: &Self) -> Option<Vec<(String, String)>> {
        self.live_patch_with_defaults(next, &BTreeMap::new())
    }

    #[allow(dead_code)]
    pub fn live_patch_with_defaults(&self, next: &Self, defaults: &BTreeMap<String, String>) -> Option<Vec<(String, String)>> {
        if let (
            Self::Video { path: a, fps: af, resolution: ar, custom_extent: ac, audio_enabled: ae, volume: av },
            Self::Video { path: b, fps: bf, resolution: br, custom_extent: bc, audio_enabled: be, volume: bv },
        ) = (self, next) {
            if a == b && ar == br && ac == bc
                && ae.unwrap_or(false) == be.unwrap_or(false) {
                let mut delta = Vec::new();
                if af != bf { delta.push(("fps".into(), bf.to_string())); }
                if av.unwrap_or(100) != bv.unwrap_or(100) {
                    delta.push(("volume".into(), bv.unwrap_or(100).to_string()));
                }
                return Some(delta);
            }
            return None;
        }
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
        {
            return None;
        }
        let mut result = Vec::new();
        for (k, v) in bs {
            if as_.get(k) == Some(v) {
                continue;
            }
            if k == "fps" && aa.is_some()
                && v.parse::<u32>().ok()? < as_.get(k).and_then(|v| v.parse::<u32>().ok()).unwrap_or(30)
            {
                return None;
            }
            if !matches!(
                k.as_str(),
                "fps" | "volume" | "playback_rate" | "mouse_parallax"
            ) {
                return None;
            }
            result.push((k.clone(), v.clone()));
        }
        for k in ap.keys().chain(bp.keys().filter(|k| !ap.contains_key(*k))) {
            if ap.get(k) == bp.get(k) {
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
            let value = match bp.get(k) {
                Some(v) => property_wire_value(v)?,
                None => defaults.get(k)?.clone(),
            };
            result.push((k.clone(), value));
        }
        // Match the bounded selection contract, including values restored
        // from the schema. Never queue an unbounded manifest-derived patch.
        if result.len() > 128 || result.iter().map(|(k,v)| k.len()+v.len()+8).sum::<usize>() > 24*1024 {
            return None;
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
            Self::Video { path: p, fps, resolution, custom_extent, volume, .. } => {
                path(p)?;
                if !(1..=60).contains(fps) {
                    return Err(invalid("fps must be 1..60"));
                }
                if resolution.is_some_and(|r| !(-2..=4).contains(&r))
                    || custom_extent.is_some_and(|e| !(240..=8192).contains(&e))
                    || (resolution == &Some(-1)) != custom_extent.is_some()
                {
                    return Err(invalid("invalid video render resolution"));
                }
                if volume.is_some_and(|v| v > 100) { return Err(invalid("invalid video volume")); }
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
                    if k == "msaa" && !v.parse::<u32>().is_ok_and(|n| [1, 2, 4, 8, 16].contains(&n)) {
                        return Err(invalid("invalid MSAA sample count"));
                    }
                    if k == "enable_audio" && !matches!(v.as_str(), "true" | "false" | "1" | "0") {
                        return Err(invalid("enable_audio must be boolean"));
                    }
                    if k == "volume" && !v.parse::<u32>().is_ok_and(|v| v <= 100) {
                        return Err(invalid("volume must be 0..100"));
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
        self.preferences.validate()?;
        for (k, v) in &self.outputs {
            if !valid_connector(k) {
                return Err(invalid("invalid connector"));
            }
            v.validate()?;
            if !self.preferences.is_default() {
                self.preferences.apply(v.clone()).validate()?;
                self.preferences.temporary_action(v.clone(), FullscreenAction::Mute).validate()?;
            }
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
    #[test]
    fn video_volume_is_live_but_audio_enable_requires_restart() {
        let a: Selection = serde_json::from_value(serde_json::json!({"kind":"video","path":"/tmp/a.mp4","audio_enabled":true,"volume":100})).unwrap();
        let b: Selection = serde_json::from_value(serde_json::json!({"kind":"video","path":"/tmp/a.mp4","audio_enabled":true,"volume":30})).unwrap();
        let c: Selection = serde_json::from_value(serde_json::json!({"kind":"video","path":"/tmp/a.mp4"})).unwrap();
        assert_eq!(a.live_patch(&b),Some(vec![("volume".into(),"30".into())]));
        assert!(a.live_patch(&c).is_none());
        assert!(c.live_patch(&a).is_none());
    }
    #[test]
    fn video_audio_is_optional_and_bounded() {
        let v = serde_json::json!({"kind":"video","path":"/tmp/test.mp4","audio_enabled":true,"volume":50});
        let s: Selection = serde_json::from_value(v.clone()).unwrap();
        assert!(s.validate().is_ok());
        let mut v = v;
        v["volume"] = serde_json::json!(101);
        let s: Selection = serde_json::from_value(v).unwrap();
        assert!(s.validate().is_err());
    }
    #[test]
    fn video_render_resolution_contract() {
        let old = serde_json::json!({"kind":"video","path":"/tmp/test.mp4","fps":30});
        let selection: Selection = serde_json::from_value(old.clone()).unwrap();
        assert!(selection.validate().is_ok());
        assert_eq!(serde_json::to_value(selection).unwrap(), old);
        for (code, extent, valid) in [(2, None, true), (-1, Some(1080), true),
            (-1, None, false), (4, Some(1080), false), (5, None, false),
            (-1, Some(100), false)] {
            let mut v = old.clone();
            v["resolution"] = serde_json::json!(code);
            if let Some(extent) = extent { v["custom_extent"] = serde_json::json!(extent); }
            let selection: Selection = serde_json::from_value(v).unwrap();
            assert_eq!(selection.validate().is_ok(), valid);
        }
    }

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
    fn live_reset_uses_startup_defaults_and_preserves_raw_strings() {
        let mut a = engine();
        let mut b = a.clone();
        if let Selection::Engine { properties, .. } = &mut a {
            properties.insert("label".into(), serde_json::json!("hello"));
            properties.insert("color".into(), serde_json::json!("1 0 0"));
        }
        if let Selection::Engine { properties, .. } = &mut b {
            properties.insert("label".into(), serde_json::json!("a \"quoted\" value"));
        }
        let defaults = property_defaults(&serde_json::json!({"general":{"properties":{
            "color":{"type":"color","value":[0.2,0.4,1]},
            "label":{"type":"textinput","value":"Default"},
            "file":{"type":"file","value":"/tmp/a"}
        }}}));
        assert_eq!(a.live_patch_with_defaults(&b,&defaults), Some(vec![
            ("color".into(),"0.2 0.4 1".into()),("label".into(),"a \"quoted\" value".into())
        ]));
        assert!(a.live_patch(&b).is_none());
        assert_eq!(b.live_patch_with_defaults(&engine(),&defaults),Some(vec![("label".into(),"Default".into())]));
        assert!(!defaults.contains_key("file"));
        assert_eq!(property_wire_value(&serde_json::json!("0")),Some("0".into()));
    }
    #[test]
    fn independent_video_fps_can_change_live() {
        let a: Selection = serde_json::from_value(serde_json::json!({"kind":"video","path":"/tmp/a.mp4","fps":30})).unwrap();
        let b: Selection = serde_json::from_value(serde_json::json!({"kind":"video","path":"/tmp/a.mp4","fps":45})).unwrap();
        assert_eq!(a.live_patch(&b),Some(vec![("fps".into(),"45".into())]));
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


#[cfg(test)]
mod native_preferences_tests {
    use super::*;

    #[test]
    fn old_document_keeps_pause_and_omits_default_preferences() {
        let doc: Document = serde_json::from_str(r#"{"schema":1,"revision":1,"enabled":true,"outputs":{}}"#).unwrap();
        assert_eq!(doc.preferences.fullscreen, FullscreenAction::Pause);
        assert!(serde_json::to_value(doc).unwrap().get("preferences").is_none());
    }

    #[test]
    fn preferences_apply_without_changing_desired_source() {
        let source: Selection = serde_json::from_str(r#"{"kind":"video","path":"/tmp/a.mp4","fps":30,"audio_enabled":true,"volume":42}"#).unwrap();
        let prefs = Preferences { fps: Some(24), ..Default::default() };
        let effective = prefs.apply(source.clone());
        assert!(matches!(effective, Selection::Video { fps:24, audio_enabled:Some(true), volume:Some(42), .. }));
        assert!(matches!(source, Selection::Video { fps:30, .. }));
    }

    #[test]
    fn rejects_invalid_quality_and_unknown_actions() {
        assert!(Preferences { fps:Some(61), ..Default::default() }.validate().is_err());
        assert!(Preferences { msaa:Some(3), ..Default::default() }.validate().is_err());
        assert!(serde_json::from_str::<Preferences>(r#"{"fullscreen":"unknown"}"#).is_err());
    }

    #[test]
    fn temporary_policy_preserves_original_selection_and_volume() {
        let source: Selection = serde_json::from_str(r#"{"kind":"video","path":"/tmp/a.mp4","audio_enabled":true,"volume":37}"#).unwrap();
        let prefs = Preferences { fullscreen:FullscreenAction::Mute, locked:LockedAction::Stop, ..Default::default() };
        assert!(matches!(prefs.temporary(source.clone(), true, false), Selection::Video { volume:Some(0), .. }));
        assert!(matches!(prefs.temporary(source.clone(), false, false), Selection::Video { volume:Some(37), .. }));
        assert!(matches!(prefs.temporary(source.clone(), false, true), Selection::Off));
        let prefs: Preferences = serde_json::from_str(r#"{"locked":"play_muted"}"#).unwrap();
        assert_eq!(prefs.window_action(Default::default(), Default::default(), true), FullscreenAction::Mute);
        assert!(matches!(prefs.temporary(source.clone(), false, true), Selection::Video { volume:Some(0), .. }));
        assert!(matches!(source, Selection::Video { volume:Some(37), .. }));
    }

    #[test]
    fn quality_settings_are_renderer_specific() {
        let scene: Selection = serde_json::from_str(r#"{"kind":"engine","project":"/tmp/scene","assets":"/tmp/assets"}"#).unwrap();
        let web: Selection = serde_json::from_str(r#"{"kind":"engine","project":"/tmp/web"}"#).unwrap();
        let prefs = Preferences { fps:Some(45), msaa:Some(4), shared_texture:Some(false), ..Default::default() };
        let Selection::Engine {settings, ..} = prefs.apply(scene) else { panic!() };
        assert_eq!(settings.get("msaa").map(String::as_str), Some("4"));
        assert!(!settings.contains_key("shared_texture_enabled"));
        let Selection::Engine {settings, ..} = prefs.apply(web) else { panic!() };
        assert_eq!(settings.get("shared_texture_enabled").map(String::as_str), Some("false"));
        assert!(!settings.contains_key("msaa"));
    }
}

#[cfg(test)]
#[test]
fn window_policies_resolve_strongest_action_and_scope() {
    let prefs = Preferences { focused: FullscreenAction::Mute, maximized: FullscreenAction::Stop,
        maximized_scope: PolicyScope::AllDisplays, ..Default::default() };
    let local = WindowConditions { focused: true, ..Default::default() };
    let global = WindowConditions { focused: true, maximized: true, ..Default::default() };
    assert_eq!(prefs.window_action(local, global, false), FullscreenAction::Stop);
    assert_eq!(prefs.window_action(local, global, true), FullscreenAction::Pause);
    assert_eq!(prefs.window_action(local, local, false), FullscreenAction::Mute);
    let system = Preferences { gamemode: FullscreenAction::Pause, on_battery: FullscreenAction::Stop, ..Default::default() };
    assert_eq!(system.system_action(true, false), FullscreenAction::Pause);
    assert_eq!(system.system_action(true, true), FullscreenAction::Stop);
    assert_eq!(system.system_action(false, false), FullscreenAction::Continue);
    assert_eq!(Preferences::default().window_action(Default::default(), Default::default(), false), FullscreenAction::Continue);
    // Pausing for games is the default; only another choice is stored.
    assert_eq!(serde_json::from_str::<Preferences>("{}").unwrap().gamemode, FullscreenAction::Pause);
    let playing = Preferences { gamemode: FullscreenAction::Continue, ..Default::default() };
    let stored = serde_json::to_string(&playing).unwrap();
    assert_eq!(serde_json::from_str::<Preferences>(&stored).unwrap(), playing);
}
