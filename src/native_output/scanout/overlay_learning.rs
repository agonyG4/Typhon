//! Short-lived ranking hints, never capability or validation evidence.
use oblivion_one::{core::OutputId, native::kms::AtomicPlaneGeometry};
use std::time::{Duration, Instant};

const CAPACITY: usize = 16;
const TTL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OverlayLearningKey {
    pub(crate) output: OutputId,
    pub(crate) epoch: u64,
    pub(crate) color_revision: u64,
    pub(crate) plane: u32,
    pub(crate) buffer: u64,
    pub(crate) geometry: AtomicPlaneGeometry,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct OverlayRejectionHint {
    pub(crate) key: OverlayLearningKey,
    pub(crate) observed_at: Instant,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    key: OverlayLearningKey,
    score: i8,
    updated: Instant,
}

#[derive(Debug, Default)]
pub(crate) struct OverlayLearning {
    entries: smallvec::SmallVec<[Entry; CAPACITY]>,
}

impl OverlayLearning {
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn observe(&mut self, key: OverlayLearningKey, success: bool, now: Instant) {
        self.entries
            .retain(|entry| now.saturating_duration_since(entry.updated) < TTL);
        let index = self.entries.iter().position(|entry| entry.key == key);
        let mut entry = match index {
            Some(index) => self.entries.remove(index),
            None => Entry {
                key,
                score: 0,
                updated: now,
            },
        };
        // Ignore observations delivered after a newer observation for this key.
        if now < entry.updated {
            self.entries.push(entry);
            return;
        }
        entry.score = if success {
            (entry.score + 2).min(4)
        } else {
            (entry.score - 2).max(-4)
        };
        entry.updated = now;
        if self.entries.len() == CAPACITY {
            self.entries.remove(0);
        }
        self.entries.push(entry);
    }

    fn score(&self, key: OverlayLearningKey, now: Instant) -> i8 {
        self.entries
            .iter()
            .find(|entry| entry.key == key)
            .filter(|entry| now.saturating_duration_since(entry.updated) < TTL)
            .map_or(0, |entry| entry.score)
    }

    /// Collapse soft evidence to one preferred eligible edge. Equal evidence
    /// leaves the existing assignment policy untouched. Never remove an edge.
    pub(crate) fn preferred(
        &self,
        mut key: OverlayLearningKey,
        planes: &[u32],
        retained: Option<u32>,
        now: Instant,
    ) -> Option<u32> {
        if self.entries.is_empty() || planes.len() < 2 {
            return None;
        }
        let mut best = None;
        let mut lowest = i8::MAX;
        let mut highest = i8::MIN;
        for &plane in planes {
            key.plane = plane;
            let score = self.score(key, now);
            lowest = lowest.min(score);
            if score > highest || (score == highest && retained == Some(plane)) {
                highest = score;
                best = Some(plane);
            }
        }
        if highest > lowest { best } else { None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key() -> OverlayLearningKey {
        OverlayLearningKey {
            output: OutputId::from_raw(1).unwrap(),
            epoch: 1,
            color_revision: 2,
            plane: 8,
            buffer: 5,
            geometry: AtomicPlaneGeometry::fullscreen(100, 100).unwrap(),
        }
    }
    #[test]
    fn overlay_learning_is_scoped_reversible_bounded_and_expires() {
        let now = Instant::now();
        let k = key();
        let mut history = OverlayLearning::default();
        history.observe(k, false, now);
        assert_eq!(history.preferred(k, &[8, 9], Some(8), now), Some(9));
        assert_eq!(history.preferred(k, &[8], Some(8), now), None);
        for changed in [
            OverlayLearningKey { epoch: 2, ..k },
            OverlayLearningKey {
                color_revision: 4,
                ..k
            },
            OverlayLearningKey { buffer: 6, ..k },
            OverlayLearningKey {
                geometry: AtomicPlaneGeometry::fullscreen(101, 100).unwrap(),
                ..k
            },
        ] {
            assert_eq!(history.preferred(changed, &[8, 9], None, now), None);
        }
        history.observe(k, true, now + Duration::from_millis(1));
        assert_eq!(
            history.preferred(k, &[8, 9], None, now + Duration::from_millis(1)),
            None
        );
        history.observe(k, true, now + Duration::from_millis(2));
        history.observe(k, false, now); // delayed observation cannot undo newer one
        assert_eq!(
            history.preferred(k, &[8, 9], None, now + Duration::from_millis(2)),
            Some(8)
        );
        assert_eq!(
            history.preferred(k, &[8, 9], None, now + TTL + Duration::from_millis(2)),
            None
        );
        for buffer in 10..40 {
            history.observe(OverlayLearningKey { buffer, ..k }, false, now + TTL);
        }
        assert_eq!(history.entries.len(), CAPACITY);
        assert!(!history.entries.spilled());
        history.clear();
        assert!(history.entries.is_empty());
    }
}
