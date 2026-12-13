//! Last presentation-mode decision and per-blocker counters for `astreactl doctor`.
//!
//! The decision itself is made every frame; this only keeps what it found so
//! a fullscreen game can be checked for why it did not get async or VRR.
//! Recording is a few `Cell` stores: no allocation, no lock.

use std::cell::Cell;

use oblivion_one::compositor::{AsyncBlocker, DrmContentType, OutputPresentationMode, VrrBlocker};

/// Which presentation path made the decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PresentationDecisionPath {
    Composited,
    Direct,
}

impl PresentationDecisionPath {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Composited => "composited",
            Self::Direct => "direct",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PresentationDecision {
    pub(crate) path: PresentationDecisionPath,
    pub(crate) mode: OutputPresentationMode,
    pub(crate) content_type: DrmContentType,
    pub(crate) fullscreen: bool,
    pub(crate) vrr_blocker: Option<VrrBlocker>,
    pub(crate) async_blocker: Option<AsyncBlocker>,
}

const ASYNC_BLOCKERS: usize = AsyncBlocker::ALL.len();
const VRR_BLOCKERS: usize = VrrBlocker::ALL.len();
const MODES: usize = OutputPresentationMode::ALL.len();

/// Counters cover fullscreen decisions only (a frame whose direct attempt falls back to composition records twice): on the desktop every frame is
/// blocked for the expected reasons (no fullscreen tree, no tearing hint),
/// which would bury the ones that matter for a game.
#[derive(Debug, Default)]
pub(crate) struct PresentationDecisionRecorder {
    last: Cell<Option<PresentationDecision>>,
    fullscreen_decisions: Cell<u64>,
    modes: [Cell<u64>; MODES],
    async_blocked: [Cell<u64>; ASYNC_BLOCKERS],
    vrr_blocked: [Cell<u64>; VRR_BLOCKERS],
}

fn bump(counter: Option<&Cell<u64>>) {
    if let Some(counter) = counter {
        counter.set(counter.get().saturating_add(1));
    }
}

impl PresentationDecisionRecorder {
    pub(crate) fn record(&self, decision: PresentationDecision) {
        self.last.set(Some(decision));
        if !decision.fullscreen {
            return;
        }
        bump(Some(&self.fullscreen_decisions));
        bump(self.modes.get(decision.mode.index()));
        if let Some(blocker) = decision.async_blocker {
            bump(self.async_blocked.get(blocker.index()));
        }
        if let Some(blocker) = decision.vrr_blocker {
            bump(self.vrr_blocked.get(blocker.index()));
        }
    }

    pub(crate) fn last(&self) -> Option<PresentationDecision> {
        self.last.get()
    }

    /// One line for the doctor check detail. Zero counters are left out.
    pub(crate) fn detail(&self) -> String {
        use std::fmt::Write;
        let mut out = String::with_capacity(256);
        match self.last.get() {
            Some(last) => {
                let _ = write!(
                    out,
                    "last_path={} last_mode={} last_content_type={} last_fullscreen={} last_vrr_blocker={} last_async_blocker={}",
                    last.path.as_str(),
                    last.mode.as_str(),
                    last.content_type.as_str(),
                    last.fullscreen,
                    last.vrr_blocker.map_or("none", VrrBlocker::as_str),
                    last.async_blocker.map_or("none", AsyncBlocker::as_str),
                );
            }
            None => out.push_str("last_path=none"),
        }
        let _ = write!(
            out,
            " fullscreen_decisions={}",
            self.fullscreen_decisions.get()
        );
        write_counts(
            &mut out,
            "fullscreen_modes",
            OutputPresentationMode::ALL.iter().map(|mode| mode.as_str()),
            &self.modes,
        );
        write_counts(
            &mut out,
            "fullscreen_async_blockers",
            AsyncBlocker::ALL.iter().map(|blocker| blocker.as_str()),
            &self.async_blocked,
        );
        write_counts(
            &mut out,
            "fullscreen_vrr_blockers",
            VrrBlocker::ALL.iter().map(|blocker| blocker.as_str()),
            &self.vrr_blocked,
        );
        out
    }
}

fn write_counts<'a>(
    out: &mut String,
    label: &str,
    names: impl Iterator<Item = &'a str>,
    counters: &[Cell<u64>],
) {
    use std::fmt::Write;
    let _ = write!(out, " {label}={{");
    let mut first = true;
    for (name, counter) in names.zip(counters) {
        let count = counter.get();
        if count == 0 {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        let _ = write!(out, "{name}:{count}");
    }
    out.push('}');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision(fullscreen: bool) -> PresentationDecision {
        PresentationDecision {
            path: PresentationDecisionPath::Direct,
            mode: OutputPresentationMode::AdaptiveSync,
            content_type: DrmContentType::Game,
            fullscreen,
            vrr_blocker: None,
            async_blocker: Some(AsyncBlocker::HardwareCursorVisible),
        }
    }

    #[test]
    fn desktop_frames_update_last_but_not_counters() {
        let recorder = PresentationDecisionRecorder::default();
        recorder.record(decision(false));
        assert_eq!(recorder.last(), Some(decision(false)));
        let detail = recorder.detail();
        assert!(detail.contains("fullscreen_decisions=0"), "{detail}");
        assert!(detail.contains("fullscreen_async_blockers={}"), "{detail}");
    }

    #[test]
    fn fullscreen_decisions_count_mode_and_blockers() {
        let recorder = PresentationDecisionRecorder::default();
        recorder.record(decision(true));
        recorder.record(decision(true));
        let detail = recorder.detail();
        assert!(
            detail.starts_with("last_path=direct last_mode=adaptive_sync"),
            "{detail}"
        );
        assert!(detail.contains("fullscreen_decisions=2"), "{detail}");
        assert!(
            detail.contains("fullscreen_modes={adaptive_sync:2}"),
            "{detail}"
        );
        assert!(
            detail.contains("fullscreen_async_blockers={hardware_cursor_visible:2}"),
            "{detail}"
        );
        assert!(detail.contains("fullscreen_vrr_blockers={}"), "{detail}");
    }
}
