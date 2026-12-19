//! Reactor-published desired selection; EGL never reads or parses config files.
use super::selection::{self, Document, Selection};
pub(crate) use super::selection::{FullscreenAction, WindowConditions, Preferences};
use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
};
pub(crate) const NOTIFY_FILE: &str = "astrea-wallpaper-selection.changed";
static ACTIVE: AtomicBool = AtomicBool::new(false);
pub(crate) fn preferences() -> Arc<Preferences> {
    state().lock().unwrap_or_else(|e| e.into_inner()).preferences.clone()
}
pub(crate) fn plays_while_locked() -> bool {
    active() && preferences().locked == selection::LockedAction::PlayMuted
}
fn configure_system_policy(prefs: &Preferences) {
    super::system_policy::configure(prefs.gamemode != FullscreenAction::Continue, prefs.on_battery != FullscreenAction::Continue);
}
pub(crate) fn system_policy_conditions() -> (bool, bool) { super::system_policy::current() }
pub(crate) fn system_policy_wake_fd() -> Option<std::os::fd::RawFd> { super::system_policy::wake_fd() }
pub(crate) fn system_policy_drain() -> bool { super::system_policy::drain() }
pub(crate) fn continue_fullscreen(output: u64) -> bool {
    super::super::published_visibility(output) == Some(true)
        && binding(output).is_some_and(|b| !b.off() && !b.legacy())
}

static REVISION: AtomicU64 = AtomicU64::new(0);
static BINDINGS: AtomicU64 = AtomicU64::new(0);
static STATUS: AtomicU64 = AtomicU64::new(1);
pub(super) fn audio_status_changed() { STATUS.fetch_add(1, Ordering::Release); }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Phase {
    Starting = 0,
    FrameReady = 1,
    Running = 2,
    Stopping = 3,
    Stopped = 4,
    Failed = 5,
}
pub(crate) struct Binding {
    pub(crate) selection: Arc<Selection>,
    applied: AtomicBool,
    phase: AtomicU8,
    termination: OnceLock<Arc<AtomicU8>>,
    audio: Mutex<Option<Arc<super::playback::AudioControl>>>,
}
impl Binding {
    pub(crate) fn set_audio_control(&self, audio: Option<Arc<super::playback::AudioControl>>) {
        *self.audio.lock().unwrap_or_else(|e| e.into_inner()) = audio;
        audio_status_changed();
    }
    fn audio_state(&self) -> &'static str {
        let requested = match &*self.selection {
            Selection::Video { audio_enabled, .. } => audio_enabled.unwrap_or(false),
            Selection::Engine { settings, .. } => settings.get("enable_audio").is_some_and(|v| matches!(v.as_str(),"true"|"1")),
            _ => false,
        };
        if !requested { return "Disabled"; }
        if matches!(self.phase(), Phase::Failed | Phase::Stopped | Phase::Stopping) { return "Unavailable"; }
        self.audio.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or("Starting", |a| a.label())
    }
    pub(crate) fn phase(&self) -> Phase {
        if matches!(self.phase.load(Ordering::Acquire), 3 | 5)
            && let Some(t) = self.termination.get()
        {
            match t.load(Ordering::Acquire) {
                1 => self.set_phase(Phase::Stopped),
                2 => self.set_phase(Phase::Failed),
                _ => {}
            }
        }
        match self.phase.load(Ordering::Acquire) {
            0 => Phase::Starting,
            1 => Phase::FrameReady,
            2 => Phase::Running,
            3 => Phase::Stopping,
            4 => Phase::Stopped,
            _ => Phase::Failed,
        }
    }
    pub(crate) fn set_phase(&self, value: Phase) {
        if self.phase.swap(value as u8, Ordering::AcqRel) != value as u8 {
            STATUS.fetch_add(1, Ordering::Release);
        }
    }

    pub(crate) fn stopping(&self, termination: Arc<AtomicU8>) {
        let _ = self.termination.set(termination);
        self.set_phase(Phase::Stopping);
    }
    pub(crate) fn pending(&self) -> bool {
        !self.applied.load(Ordering::Acquire)
    }
    pub(crate) fn acknowledge(&self) {
        if !self.applied.swap(true, Ordering::AcqRel) {
            STATUS.fetch_add(1, Ordering::Release);
        }
    }
    pub(crate) fn off(&self) -> bool {
        matches!(*self.selection, Selection::Off)
    }
    pub(crate) fn legacy(&self) -> bool {
        matches!(*self.selection, Selection::Legacy)
    }
}
impl Drop for Binding {
    fn drop(&mut self) {
        STATUS.fetch_add(1, Ordering::Release);
    }
}
#[derive(Default)]
struct State {
    doc: Option<Document>,
    preferences: Arc<Preferences>,
    outputs: HashMap<u64, (String, Weak<Binding>)>,
}
fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(Default::default)
}
pub(crate) fn registry_root() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")))
        .filter(|p| p.is_absolute())
        .map(|p| p.join("astrea/plugins"))
}
pub(crate) fn exists() -> bool {
    registry_root().is_some_and(|r| r.join(selection::FILE).is_file())
}
pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}
pub(crate) fn revision() -> u64 {
    REVISION.load(Ordering::Acquire)
}
pub(crate) fn binding_revision() -> u64 {
    BINDINGS.load(Ordering::Acquire)
}
fn replace_document(s: &mut State, doc: Option<Document>) -> io::Result<bool> {
    let doc = if doc.is_none() && s.doc.is_some() {
        Some(Document {
            schema: 1,
            revision: 0,
            enabled: false,
            preferences: Default::default(),
            outputs: Default::default(),
        })
    } else {
        doc
    };
    if s.doc == doc {
        return Ok(false);
    }
    if let (Some(old), Some(new)) = (&s.doc, &doc) {
        if new.revision != 0 && new.revision <= old.revision {
            return Err(io::Error::other(
                "stale or conflicting wallpaper selection revision",
            ));
        }
    }
    s.preferences = Arc::new(doc.as_ref().map(|d| d.preferences.clone()).unwrap_or_default());
    s.doc = doc;
    Ok(true)
}
#[cfg(test)]
fn desired(s: &State, connector: &str) -> Option<Selection> {
    let doc = s.doc.as_ref()?;
    Some(if doc.enabled {
        doc.preferences.apply(doc.outputs.get(connector).cloned().unwrap_or_default())
    } else {
        Selection::Off
    })
}
fn make_binding(desired: Selection, prior: Option<&Arc<Binding>>) -> Arc<Binding> {
    if let Some(prior) = prior
        && *prior.selection == desired
    {
        return prior.clone();
    }
    Arc::new(Binding {
        selection: Arc::new(desired),
        applied: AtomicBool::new(false),
        phase: AtomicU8::new(Phase::Starting as u8),
        termination: OnceLock::new(),
        audio: Mutex::new(None),
    })
}
pub(crate) fn reload() -> io::Result<bool> {
    if super::source::enabled() {
        return Ok(false);
    }
    let Some(root) = registry_root() else {
        return Ok(false);
    };
    let read = selection::read(&root.join(selection::FILE));
    let mut s = state()
        .lock()
        .map_err(|_| io::Error::other("selection state poisoned"))?;
    let doc = match read {
        Ok(doc) => doc,
        Err(e) => {
            // A malformed explicit managed configuration must not activate
            // an unrelated provider at startup.
            if s.doc.is_none() {
                s.doc = Some(Document {
                    schema: 1,
                    revision: 0,
                    enabled: false,
                    preferences: Default::default(),
                    outputs: Default::default(),
                });
                ACTIVE.store(true, Ordering::Release);
                REVISION.fetch_add(1, Ordering::Release);
            }
            return Err(e);
        }
    };
    if !replace_document(&mut s, doc)? {
        return Ok(false);
    }
    if s.doc.as_ref().is_some_and(|d| d.enabled) {
        configure_system_policy(&s.preferences);
    } else { super::system_policy::configure(false, false); }
    ACTIVE.store(s.doc.is_some(), Ordering::Release);
    REVISION.fetch_add(1, Ordering::Release);
    STATUS.fetch_add(1, Ordering::Release);
    Ok(true)
}
pub(crate) fn bind(
    output: u64,
    connector: &str,
    prior: Option<&Arc<Binding>>,
    action: FullscreenAction,
) -> Option<Arc<Binding>> {
    if !active() {
        return None;
    }
    let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
    let doc = s.doc.as_ref()?;
    let selection = if doc.enabled {
        doc.preferences.temporary_action(doc.outputs.get(connector).cloned().unwrap_or_default(), action)
    } else {
        Selection::Off
    };
    let value = make_binding(selection, prior);
    if prior.is_some_and(|p| Arc::ptr_eq(p, &value)) {
        return Some(value);
    }
    s.outputs.retain(|_, (_, v)| v.strong_count() > 0);
    s.outputs
        .insert(output, (connector.into(), Arc::downgrade(&value)));
    STATUS.fetch_add(1, Ordering::Release);
    BINDINGS.fetch_add(1, Ordering::Release);
    Some(value)
}
pub(crate) fn binding(output: u64) -> Option<Arc<Binding>> {
    if !active() {
        return None;
    }
    state().lock().ok()?.outputs.get(&output)?.1.upgrade()
}

pub(crate) fn publish_status() -> io::Result<bool> {
    if !active() {
        return Ok(false);
    }
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    static STOPPING: AtomicBool = AtomicBool::new(false);
    let revision = STATUS.load(Ordering::Acquire);
    if WRITTEN.load(Ordering::Acquire) == revision && !STOPPING.load(Ordering::Acquire) {
        return Ok(false);
    }
    let s = state()
        .lock()
        .map_err(|_| io::Error::other("selection state poisoned"))?;
    let mut stopping = false;
    let outputs:Vec<_>=s.outputs.iter().filter_map(|(id,(name,b))|{
        let b=b.upgrade()?;
        let phase=b.phase();stopping|=phase==Phase::Stopping;
        Some(serde_json::json!({"output_id":id,"connector":name,"phase":format!("{phase:?}"),"selection_applied":!b.pending(),"audio_state":b.audio_state()}))
    }).collect();
    let doc_revision = s.doc.as_ref().map_or(0, |d| d.revision);
    drop(s);
    if WRITTEN.load(Ordering::Acquire) != revision {
        use std::{
            io::Write,
            os::unix::fs::{MetadataExt, OpenOptionsExt},
        };
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| io::Error::other("runtime dir missing"))?;
        let meta = std::fs::symlink_metadata(&dir)?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(io::Error::other("unsafe runtime dir"));
        }
        let tmp = dir.join(format!(
            ".astrea-wallpaper-status-{}.tmp",
            std::process::id()
        ));
        let path = dir.join("astrea-wallpaper-status.json");
        let result = (|| -> io::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&tmp)?;
            let stat = std::fs::read_to_string("/proc/self/stat")?;
            let start = stat
                .rsplit_once(')')
                .and_then(|(_, s)| s.split_whitespace().nth(19))
                .unwrap_or("")
                .to_owned();
            serde_json::to_writer(
                &mut file,
                &serde_json::json!({"pid":std::process::id(),"process_start":start,"video_resolution":true,"wallpaper_audio":true,"wallpaper_preferences":true,"wallpaper_policy_version":3,"revision":doc_revision,"outputs":outputs}),
            )?;
            file.write_all(b"\n")?;
            std::fs::rename(&tmp, &path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result?;
        WRITTEN.store(revision, Ordering::Release);
    }
    STOPPING.store(stopping, Ordering::Release);
    Ok(stopping)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn doc(revision: u64, enabled: bool) -> Document {
        Document {
            schema: 1,
            revision,
            enabled,
            preferences: Default::default(),
            outputs: [
                (
                    "DP-1".into(),
                    Selection::Video {
                        path: "/tmp/a.mp4".into(),
                        fps: 30,
                        resolution: None,
                        custom_extent: None,
                        audio_enabled: None,
                        volume: None,
                    },
                ),
                ("HDMI-A-1".into(), Selection::Legacy),
            ]
            .into_iter()
            .collect(),
        }
    }
    #[test]
    fn stop_waits_for_confirmed_termination() {
        let binding = make_binding(Selection::Off, None);
        let t = Arc::new(AtomicU8::new(0));
        binding.stopping(t.clone());
        binding.acknowledge();
        assert_eq!(binding.phase(), Phase::Stopping);
        t.store(1, Ordering::Release);
        assert_eq!(binding.phase(), Phase::Stopped);
        let binding = make_binding(Selection::Off, None);
        let t = Arc::new(AtomicU8::new(0));
        binding.stopping(t.clone());
        t.store(2, Ordering::Release);
        assert_eq!(binding.phase(), Phase::Failed);
    }
    #[test]
    fn independent_monitors_pause_resume_and_stale_revision() {
        let mut state = State::default();
        assert!(replace_document(&mut state, Some(doc(1, true))).unwrap());
        let a = make_binding(desired(&state, "DP-1").unwrap(), None);
        let b = make_binding(desired(&state, "HDMI-A-1").unwrap(), None);
        a.acknowledge();
        b.acknowledge();
        let mut next = doc(2, true);
        next.outputs.insert(
            "DP-1".into(),
            Selection::Video {
                path: "/tmp/b.mp4".into(),
                fps: 24,
                resolution: None,
                custom_extent: None,
                audio_enabled: None,
                volume: None,
            },
        );
        assert!(replace_document(&mut state, Some(next.clone())).unwrap());
        assert!(!replace_document(&mut state, Some(next)).unwrap());
        assert!(replace_document(&mut state, Some(doc(1, true))).is_err());
        let a2 = make_binding(desired(&state, "DP-1").unwrap(), Some(&a));
        let b2 = make_binding(desired(&state, "HDMI-A-1").unwrap(), Some(&b));
        assert!(a2.pending() && !Arc::ptr_eq(&a, &a2));
        assert!(Arc::ptr_eq(&b, &b2) && !b2.pending());
        let mut paused = state.doc.clone().unwrap();
        paused.enabled = false;
        paused.revision = 3;
        replace_document(&mut state, Some(paused.clone())).unwrap();
        assert!(matches!(desired(&state, "DP-1"), Some(Selection::Off)));
        paused.enabled = true;
        paused.revision = 4;
        replace_document(&mut state, Some(paused)).unwrap();
        assert_eq!(
            desired(&state, "DP-1"),
            Some(Selection::Video {
                path: "/tmp/b.mp4".into(),
                fps: 24,
                resolution: None,
                custom_extent: None,
                audio_enabled: None,
                volume: None,
            })
        );
        assert!(replace_document(&mut state, None).unwrap());
        assert_eq!(desired(&state, "HDMI-A-1"), Some(Selection::Off));
    }
}
