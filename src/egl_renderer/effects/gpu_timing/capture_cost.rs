//! Bounded, context-local cost history for certified Replay cache updates.
//! This model chooses between two correct materializations, never validity.
use rustc_hash::FxHashMap;
const MAX_BUCKETS: usize = 128;
const MAX_AGE: u64 = 120;
const MIN_SCOPES: u32 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct CaptureCostKey {
    pub(crate) instance: u64,
    pub(crate) domain: (i32, i32, u32, u32),
    pub(crate) commands: usize,
    pub(crate) canonical: bool,
    // Separate full transient target replay from persistent scene repair.
    pub(crate) transient_target: bool,
}

impl CaptureCostKey {
    fn pixels(self) -> u64 {
        u64::from(self.domain.2) * u64::from(self.domain.3)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct Bucket {
    key: CaptureCostKey,
    area_band: u8,
    pixel_band: u8,
    rect_band: u8,
}

impl Bucket {
    fn new(key: CaptureCostKey, pixels: u64, rects: usize) -> Option<Self> {
        let full = key.pixels();
        if pixels == 0 || pixels > full || rects == 0 {
            return None;
        }
        let area_band = if pixels == full {
            16
        } else {
            ((u128::from(pixels) * 16 / u128::from(full)) as u8).min(15)
        };
        Some(Self {
            key,
            area_band,
            pixel_band: pixels.ilog2() as u8,
            rect_band: rects.ilog2().min(15) as u8,
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct Rate {
    gpu_ns: u64,
    host_ns: u64,
    scopes: u32,
    last_scope: u64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CaptureCostSample {
    pub(super) key: CaptureCostKey,
    pub(super) pixels: u64,
    pub(super) rects: usize,
    pub(super) gpu_ns: u64,
    pub(super) host_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaptureCostChoice {
    Regional,
    FullGeometry,
    FullHistory,
}

/// Cold policy: prefer one full draw only if the estimated extra per-region
/// clear/scissor/command work outweighs the pixels saved. Units are pixel
/// equivalents, NOT measured nanoseconds. Small repairs stay regional.
pub(crate) fn geometric_capture_choice(
    key: CaptureCostKey,
    pixels: u64,
    rects: usize,
) -> CaptureCostChoice {
    let full = key.pixels();
    if pixels == 0 || rects == 0 {
        return CaptureCostChoice::Regional;
    }
    let overhead = 256u64.saturating_add((key.commands as u64).saturating_mul(64));
    let extra = (rects.saturating_sub(1) as u64).saturating_mul(overhead);
    if pixels >= full || (rects > 1 && pixels.saturating_add(extra) >= full) {
        CaptureCostChoice::FullGeometry
    } else {
        CaptureCostChoice::Regional
    }
}

#[derive(Debug, Default)]
pub(super) struct CaptureCostModel {
    rates: FxHashMap<Bucket, Rate>,
}

impl CaptureCostModel {
    fn recent(&self, bucket: Bucket, scope: u64) -> Option<Rate> {
        let rate = *self.rates.get(&bucket)?;
        (rate.scopes >= MIN_SCOPES && scope > rate.last_scope && scope - rate.last_scope <= MAX_AGE)
            .then_some(rate)
    }

    pub(super) fn predict_full_target(&self, key: CaptureCostKey, scope: u64) -> Option<u64> {
        if !key.transient_target {
            return None;
        }
        let bucket = Bucket::new(key, key.pixels(), 1)?;
        Some(self.recent(bucket, scope)?.gpu_ns)
    }

    pub(super) fn choose(
        &self,
        key: CaptureCostKey,
        pixels: u64,
        rects: usize,
        scope: u64,
    ) -> CaptureCostChoice {
        let cold = geometric_capture_choice(key, pixels, rects);
        let Some(partial) = Bucket::new(key, pixels, rects) else {
            return cold;
        };
        let Some(full) = Bucket::new(key, key.pixels(), 1) else {
            return cold;
        };
        if partial == full {
            return cold;
        }
        let (Some(p), Some(f)) = (self.recent(partial, scope), self.recent(full, scope)) else {
            return cold;
        };
        // CPU submission and GPU work may overlap; compare the dominant
        // measured component, not their sum. Require a 20% margin.
        let partial_ns = p.gpu_ns.max(p.host_ns);
        let full_ns = f.gpu_ns.max(f.host_ns);
        if u128::from(full_ns) * 5 < u128::from(partial_ns) * 4 {
            CaptureCostChoice::FullHistory
        } else if u128::from(partial_ns) * 5 < u128::from(full_ns) * 4 {
            CaptureCostChoice::Regional
        } else {
            cold
        }
    }

    pub(super) fn observe(&mut self, scope: u64, sample: CaptureCostSample) {
        if sample.gpu_ns == 0
            || sample.gpu_ns > 1_000_000_000
            || sample.host_ns == 0
            || sample.host_ns > 1_000_000_000
        {
            return;
        }
        let Some(bucket) = Bucket::new(sample.key, sample.pixels, sample.rects) else {
            return;
        };
        if !self.rates.contains_key(&bucket) && self.rates.len() >= MAX_BUCKETS {
            if let Some(oldest) = self
                .rates
                .iter()
                .min_by_key(|(_, r)| r.last_scope)
                .map(|(k, _)| *k)
            {
                self.rates.remove(&oldest);
            }
        }
        let rate = self.rates.entry(bucket).or_insert(Rate {
            gpu_ns: sample.gpu_ns,
            host_ns: sample.host_ns,
            scopes: 0,
            last_scope: 0,
        });
        if scope < rate.last_scope {
            return;
        }
        if scope - rate.last_scope > MAX_AGE {
            *rate = Rate {
                gpu_ns: sample.gpu_ns,
                host_ns: sample.host_ns,
                scopes: 0,
                last_scope: 0,
            };
        }
        rate.gpu_ns = (rate.gpu_ns * 7 + sample.gpu_ns) / 8;
        rate.host_ns = (rate.host_ns * 7 + sample.host_ns) / 8;
        if scope != rate.last_scope {
            rate.scopes = rate.scopes.saturating_add(1);
            rate.last_scope = scope;
        }
    }
    pub(super) fn reset(&mut self) {
        self.rates.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key() -> CaptureCostKey {
        CaptureCostKey {
            instance: 1,
            domain: (0, 0, 160, 120),
            commands: 1,
            canonical: true,
            transient_target: false,
        }
    }
    fn sample(
        key: CaptureCostKey,
        pixels: u64,
        rects: usize,
        gpu_ns: u64,
        host_ns: u64,
    ) -> CaptureCostSample {
        CaptureCostSample {
            key,
            pixels,
            rects,
            gpu_ns,
            host_ns,
        }
    }
    #[test]
    fn capture_aware_admission_cost_requires_recent_full_target_history() {
        let mut model = CaptureCostModel::default();
        let k = CaptureCostKey {
            transient_target: true,
            ..key()
        };
        for scope in 1..=4 {
            model.observe(scope, sample(key(), 19200, 1, 500, 100));
            model.observe(scope, sample(k, 1000, 1, 1000, 100));
        }
        assert_eq!(model.predict_full_target(k, 5), None);
        for scope in 5..=8 {
            model.observe(scope, sample(k, 19200, 1, 3000, 100));
        }
        assert_eq!(model.predict_full_target(k, 9), Some(3000));
        assert_eq!(model.predict_full_target(key(), 9), None);
        assert_eq!(
            model.predict_full_target(CaptureCostKey { commands: 2, ..k }, 9),
            None
        );
        assert_eq!(model.predict_full_target(k, 8), None);
        assert_eq!(model.predict_full_target(k, 129), None);
        model.reset();
        assert_eq!(model.predict_full_target(k, 9), None);
    }

    #[test]
    fn capture_cost_geometry_handles_small_dense_and_fragmented_repairs() {
        assert_eq!(
            geometric_capture_choice(key(), 36, 1),
            CaptureCostChoice::Regional
        );
        assert_eq!(
            geometric_capture_choice(key(), 19200, 1),
            CaptureCostChoice::FullGeometry
        );
        assert_eq!(
            geometric_capture_choice(key(), 18000, 8),
            CaptureCostChoice::FullGeometry
        );
        assert_eq!(
            geometric_capture_choice(key(), 200, 8),
            CaptureCostChoice::Regional
        );
        assert_eq!(
            geometric_capture_choice(key(), 0, 0),
            CaptureCostChoice::Regional
        );
    }
    #[test]
    fn capture_cost_history_requires_independent_recent_matching_samples() {
        let mut model = CaptureCostModel::default();
        let k = key();
        let full = sample(k, 19200, 1, 1000, 2000);
        let partial = sample(k, 1000, 2, 1000, 10000);
        for _ in 0..10 {
            model.observe(1, full);
            model.observe(1, partial);
        }
        assert_eq!(model.choose(k, 1000, 2, 2), CaptureCostChoice::Regional);
        for scope in 2..=4 {
            model.observe(scope, full);
            model.observe(scope, partial);
        }
        assert_eq!(model.choose(k, 1000, 2, 5), CaptureCostChoice::FullHistory);
        assert_eq!(model.choose(k, 1000, 2, 125), CaptureCostChoice::Regional);
        assert_eq!(
            model.choose(CaptureCostKey { commands: 2, ..k }, 1000, 2, 5),
            CaptureCostChoice::Regional
        );
        assert_eq!(model.choose(k, 1000, 4, 5), CaptureCostChoice::Regional);
        model.reset();
        assert_eq!(model.choose(k, 1000, 2, 5), CaptureCostChoice::Regional);
    }
    #[test]
    fn capture_cost_history_trains_only_after_successful_graph_completion() {
        use super::super::*;
        fn submit(
            state: &mut TimingState,
            sample: CaptureCostSample,
            invalid: bool,
            dropped: bool,
        ) {
            let scope = state.begin_scope(Some(1)).unwrap();
            let metadata = TimingSpanMetadata {
                scope_id: scope.scope_id,
                frame_id: Some(1),
                pass_id: Some(1),
                instance_id: Some(1),
                purpose: TimingSpanPurpose::Pass,
                kind: Some(RenderPassKind::SceneCapture),
                work: PassTimingWork::default(),
                capture: Some(CaptureTimingMetadata {
                    mode: CaptureTimingMode::Replay,
                    checkpoint_count: 0,
                }),
                replay_execution: None,
                host_timing: None,
                scene_replay: None,
                scene_replay_execution: None,
                checkpoint_command: None,
            };
            let token = state.begin_pass(scope, metadata).unwrap();
            assert!(state.finish(token));
            assert!(state.attach_replay_execution_detail(
                token,
                Some(ReplayCaptureExecutionDetail {
                    capture_cost_key: Some(sample.key),
                    execution_pixels: sample.pixels,
                    execution_regions: sample.rects,
                    host_cpu_ns: sample.host_ns,
                    ..Default::default()
                })
            ));
            assert!(matches!(
                state.poll_front(true, Some((10, 10 + sample.gpu_ns))),
                PollOutcome::Ready { .. }
            ));
            if invalid {
                state.invalidate_cost_scope(scope.scope_id);
            }
            if dropped {
                state.aggregates[0].dropped_passes += 1;
            }
            assert!(state.finish(scope.total));
            assert!(matches!(
                state.poll_front(true, Some((0, 20 + sample.gpu_ns))),
                PollOutcome::Ready {
                    record: Some(_),
                    ..
                }
            ));
        }
        let k = key();
        let full = sample(k, 19200, 1, 1000, 1000);
        let partial = sample(k, 1000, 2, 10000, 10000);
        let mut state = TimingState::active_for_test(8).with_capture_cost_model(true);
        for _ in 0..4 {
            submit(&mut state, full, false, false);
        }
        for _ in 0..4 {
            submit(&mut state, partial, true, false);
            submit(&mut state, partial, false, true);
        }
        assert_eq!(
            state.capture_cost_choice(k, 1000, 2),
            CaptureCostChoice::Regional
        );
        for _ in 0..4 {
            submit(&mut state, partial, false, false);
        }
        assert_eq!(
            state.capture_cost_choice(k, 1000, 2),
            CaptureCostChoice::FullHistory
        );
        state.invalidate_pending_for_test();
        assert_eq!(
            state.capture_cost_choice(k, 1000, 2),
            CaptureCostChoice::Regional
        );
    }

    #[test]
    fn capture_cost_history_can_prefer_fragmented_repair_and_is_bounded() {
        let mut model = CaptureCostModel::default();
        let k = key();
        for scope in 1..=4 {
            model.observe(scope, sample(k, 19200, 1, 10000, 1000));
            model.observe(scope, sample(k, 18000, 8, 1000, 1000));
        }
        assert_eq!(model.choose(k, 18000, 8, 5), CaptureCostChoice::Regional);
        model.observe(5, sample(k, 18000, 8, 0, 1000));
        assert_eq!(model.choose(k, 18000, 8, 5), CaptureCostChoice::Regional);
        for i in 0..200 {
            model.observe(
                6 + i,
                sample(
                    CaptureCostKey {
                        instance: 2 + i,
                        ..k
                    },
                    19200,
                    1,
                    1000,
                    1000,
                ),
            );
        }
        assert_eq!(model.rates.len(), MAX_BUCKETS);
        assert_eq!(
            model.choose(k, 18000, 8, 210),
            CaptureCostChoice::FullGeometry
        );
    }
}
