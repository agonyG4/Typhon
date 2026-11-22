//! TEST_ONLY probe of real client buffers on the overlay plane.
//!
//! The startup probe (`runtime/overlay_probe.rs`) proves the device accepts a
//! primary + overlay commit with a dumb framebuffer. Client buffers differ in
//! format, modifier, size and scaling, so this probe asks the exact question
//! for each distinct kind of buffer a direct-scanout candidate shows up with.
//! It never commits; each kind is tested once and cached.

use std::collections::HashMap;

/// Cached verdicts are cheap; a long-lived session sees few distinct buffer
/// kinds, but a bound keeps a pathological client from growing the map.
const OVERLAY_CLIENT_PROBE_CAPACITY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct OverlayClientProbeKey {
    pub(crate) overlay_plane_id: u32,
    pub(crate) fourcc: u32,
    pub(crate) modifier: u64,
    pub(crate) source_width: u32,
    pub(crate) source_height: u32,
    pub(crate) output_width: u32,
    pub(crate) output_height: u32,
    /// Where the buffer lands; zero for a fullscreen probe.
    pub(crate) offset_x: u32,
    pub(crate) offset_y: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OverlayClientProbeResult {
    Accepted,
    /// The overlay's `IN_FORMATS` does not list this format and modifier.
    UnsupportedFormat,
    /// The device refused the primary + overlay commit.
    Rejected(String),
}

impl OverlayClientProbeResult {
    #[cfg(test)]
    pub(crate) const fn accepted(&self) -> bool {
        matches!(self, Self::Accepted)
    }

    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Accepted => "accepted".to_string(),
            Self::UnsupportedFormat => "unsupported format/modifier".to_string(),
            Self::Rejected(reason) => format!("rejected: {reason}"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct OverlayClientProbeCounters {
    pub(crate) observations: u64,
    pub(crate) cache_hits: u64,
    pub(crate) test_only_attempts: u64,
    pub(crate) accepted: u64,
    pub(crate) unsupported_format: u64,
    pub(crate) rejected: u64,
}

#[derive(Debug, Default)]
pub(crate) struct OverlayClientProbe {
    results: HashMap<OverlayClientProbeKey, OverlayClientProbeResult>,
    counters: OverlayClientProbeCounters,
}

impl OverlayClientProbe {
    #[allow(dead_code)]
    pub(crate) const fn counters(&self) -> OverlayClientProbeCounters {
        self.counters
    }

    #[cfg(test)]
    pub(crate) fn lookup(&self, key: OverlayClientProbeKey) -> Option<&OverlayClientProbeResult> {
        self.results.get(&key)
    }

    /// Verdict for `key`, running `test` (the TEST_ONLY) at most once per
    /// key. `supports` is the cheap `IN_FORMATS` pre-filter: when it is false
    /// no commit is attempted. The bool is true when this call is the first
    /// observation of the key, i.e. the caller should log the verdict.
    pub(crate) fn observe(
        &mut self,
        key: OverlayClientProbeKey,
        supports: bool,
        test: impl FnOnce() -> Result<(), String>,
    ) -> (OverlayClientProbeResult, bool) {
        self.counters.observations = self.counters.observations.saturating_add(1);
        if let Some(result) = self.results.get(&key) {
            self.counters.cache_hits = self.counters.cache_hits.saturating_add(1);
            return (result.clone(), false);
        }
        let result = if !supports {
            self.counters.unsupported_format = self.counters.unsupported_format.saturating_add(1);
            OverlayClientProbeResult::UnsupportedFormat
        } else {
            self.counters.test_only_attempts = self.counters.test_only_attempts.saturating_add(1);
            match test() {
                Ok(()) => {
                    self.counters.accepted = self.counters.accepted.saturating_add(1);
                    OverlayClientProbeResult::Accepted
                }
                Err(reason) => {
                    self.counters.rejected = self.counters.rejected.saturating_add(1);
                    OverlayClientProbeResult::Rejected(reason)
                }
            }
        };
        if self.results.len() >= OVERLAY_CLIENT_PROBE_CAPACITY {
            self.results.clear();
        }
        self.results.insert(key, result.clone());
        (result, true)
    }

    /// Verdicts depend on the device state; forget them after a modeset or a
    /// DRM session change.
    pub(crate) fn invalidate(&mut self) {
        self.results.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(modifier: u64) -> OverlayClientProbeKey {
        OverlayClientProbeKey {
            overlay_plane_id: 8,
            fourcc: u32::from_le_bytes(*b"XR24"),
            modifier,
            source_width: 1920,
            source_height: 1080,
            output_width: 1920,
            output_height: 1080,
            offset_x: 0,
            offset_y: 0,
        }
    }

    #[test]
    fn each_kind_of_buffer_is_tested_once_and_cached() {
        let mut probe = OverlayClientProbe::default();
        let mut runs = 0;
        let (first, newly) = probe.observe(key(0), true, || {
            runs += 1;
            Ok(())
        });
        assert!(first.accepted() && newly);
        let (second, newly) = probe.observe(key(0), true, || {
            runs += 1;
            Err("must not run".to_string())
        });
        assert!(second.accepted() && !newly);
        assert_eq!(runs, 1);
        assert_eq!(probe.counters().cache_hits, 1);
        assert_eq!(probe.counters().test_only_attempts, 1);
    }

    #[test]
    fn unsupported_formats_skip_the_commit_and_rejections_are_cached() {
        let mut probe = OverlayClientProbe::default();
        let (result, _) = probe.observe(key(1), false, || panic!("no TEST_ONLY without support"));
        assert_eq!(result, OverlayClientProbeResult::UnsupportedFormat);

        let (result, newly) = probe.observe(key(2), true, || Err("EINVAL".to_string()));
        assert_eq!(result, OverlayClientProbeResult::Rejected("EINVAL".to_string()));
        assert!(newly);
        assert_eq!(result.describe(), "rejected: EINVAL");
        assert_eq!(
            probe.lookup(key(2)),
            Some(&OverlayClientProbeResult::Rejected("EINVAL".to_string()))
        );
        let counters = probe.counters();
        assert_eq!(
            (counters.unsupported_format, counters.rejected, counters.accepted),
            (1, 1, 0)
        );
    }

    #[test]
    fn invalidate_forgets_verdicts_and_capacity_is_bounded() {
        let mut probe = OverlayClientProbe::default();
        probe.observe(key(0), true, || Ok(()));
        probe.invalidate();
        assert!(probe.lookup(key(0)).is_none());

        for modifier in 0..(OVERLAY_CLIENT_PROBE_CAPACITY as u64 * 2) {
            probe.observe(key(modifier), true, || Ok(()));
        }
        assert!(probe.results.len() <= OVERLAY_CLIENT_PROBE_CAPACITY);
    }
}
