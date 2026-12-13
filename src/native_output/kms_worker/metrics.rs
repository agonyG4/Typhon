//! Bounded, lock-free aggregate timing data for the KMS worker.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use super::timing::{KmsServiceClass, KmsWorkerDispatchTailObservation};

const UNSIGNED_BUCKET_LIMITS_NS: [u64; 14] = [
    50_000,
    100_000,
    150_000,
    250_000,
    375_000,
    500_000,
    750_000,
    1_000_000,
    1_500_000,
    2_000_000,
    5_000_000,
    10_000_000,
    25_000_000,
    u64::MAX,
];

const SIGNED_BUCKET_LIMITS_NS: [i64; 28] = [
    -25_000_000,
    -10_000_000,
    -5_000_000,
    -2_000_000,
    -1_500_000,
    -1_000_000,
    -750_000,
    -500_000,
    -375_000,
    -250_000,
    -150_000,
    -100_000,
    -50_000,
    0,
    50_000,
    100_000,
    150_000,
    250_000,
    375_000,
    500_000,
    750_000,
    1_000_000,
    1_500_000,
    2_000_000,
    5_000_000,
    10_000_000,
    25_000_000,
    i64::MAX,
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TimingSummarySnapshot {
    pub(crate) count: u64,
    pub(crate) total_ns: u64,
    pub(crate) last_ns: u64,
    pub(crate) mean_ns: u64,
    pub(crate) p50_ns: u64,
    pub(crate) p95_ns: u64,
    pub(crate) p99_ns: u64,
    pub(crate) max_ns: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SignedTimingSummarySnapshot {
    pub(crate) count: u64,
    pub(crate) total_ns: i64,
    pub(crate) last_ns: i64,
    pub(crate) mean_ns: i64,
    pub(crate) p50_ns: i64,
    pub(crate) p95_ns: i64,
    pub(crate) p99_ns: i64,
    pub(crate) min_ns: i64,
    pub(crate) max_ns: i64,
}

#[derive(Debug)]
struct AtomicTimingSummary {
    count: AtomicU64,
    total_ns: AtomicU64,
    last_ns: AtomicU64,
    max_ns: AtomicU64,
    buckets: [AtomicU64; UNSIGNED_BUCKET_LIMITS_NS.len()],
}

impl Default for AtomicTimingSummary {
    fn default() -> Self {
        Self {
            count: AtomicU64::new(0),
            total_ns: AtomicU64::new(0),
            last_ns: AtomicU64::new(0),
            max_ns: AtomicU64::new(0),
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }
}

impl AtomicTimingSummary {
    fn record(&self, elapsed_ns: u64) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.total_ns.fetch_add(elapsed_ns, Ordering::Relaxed);
        self.last_ns.store(elapsed_ns, Ordering::Relaxed);
        update_max(&self.max_ns, elapsed_ns);
        let bucket = UNSIGNED_BUCKET_LIMITS_NS
            .iter()
            .position(|limit| elapsed_ns <= *limit)
            .unwrap_or(UNSIGNED_BUCKET_LIMITS_NS.len() - 1);
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> TimingSummarySnapshot {
        let count = self.count.load(Ordering::Relaxed);
        let total_ns = self.total_ns.load(Ordering::Relaxed);
        let [p50_ns, p95_ns, p99_ns] =
            percentile_buckets(count, UNSIGNED_BUCKET_LIMITS_NS, 0, |index| {
                self.buckets[index].load(Ordering::Relaxed)
            });
        TimingSummarySnapshot {
            count,
            total_ns,
            last_ns: self.last_ns.load(Ordering::Relaxed),
            mean_ns: if count == 0 { 0 } else { total_ns / count },
            p50_ns,
            p95_ns,
            p99_ns,
            max_ns: self.max_ns.load(Ordering::Relaxed),
        }
    }
}

#[derive(Debug)]
struct AtomicSignedTimingSummary {
    count: AtomicU64,
    total_ns: AtomicI64,
    last_ns: AtomicI64,
    min_ns: AtomicI64,
    max_ns: AtomicI64,
    buckets: [AtomicU64; SIGNED_BUCKET_LIMITS_NS.len()],
}

impl Default for AtomicSignedTimingSummary {
    fn default() -> Self {
        Self {
            count: AtomicU64::new(0),
            total_ns: AtomicI64::new(0),
            last_ns: AtomicI64::new(0),
            min_ns: AtomicI64::new(i64::MAX),
            max_ns: AtomicI64::new(i64::MIN),
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }
}

impl AtomicSignedTimingSummary {
    fn record(&self, value_ns: i64) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.total_ns.fetch_add(value_ns, Ordering::Relaxed);
        self.last_ns.store(value_ns, Ordering::Relaxed);
        update_min(&self.min_ns, value_ns);
        update_max_signed(&self.max_ns, value_ns);
        let bucket = SIGNED_BUCKET_LIMITS_NS
            .iter()
            .position(|limit| value_ns <= *limit)
            .unwrap_or(SIGNED_BUCKET_LIMITS_NS.len() - 1);
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> SignedTimingSummarySnapshot {
        let count = self.count.load(Ordering::Relaxed);
        let total_ns = self.total_ns.load(Ordering::Relaxed);
        let [p50_ns, p95_ns, p99_ns] =
            percentile_buckets(count, SIGNED_BUCKET_LIMITS_NS, 0, |index| {
                self.buckets[index].load(Ordering::Relaxed)
            });
        SignedTimingSummarySnapshot {
            count,
            total_ns,
            last_ns: self.last_ns.load(Ordering::Relaxed),
            mean_ns: if count == 0 {
                0
            } else {
                total_ns / i64::try_from(count).unwrap_or(i64::MAX)
            },
            p50_ns,
            p95_ns,
            p99_ns,
            min_ns: if count == 0 {
                0
            } else {
                self.min_ns.load(Ordering::Relaxed)
            },
            max_ns: if count == 0 {
                0
            } else {
                self.max_ns.load(Ordering::Relaxed)
            },
        }
    }
}

/// Read each atomic histogram bucket at most once, rather than rescanning
/// the shared cache lines separately for each reported quantile.
fn percentile_buckets<T: Copy, const N: usize>(
    count: u64,
    limits: [T; N],
    empty: T,
    read_bucket: impl Fn(usize) -> u64,
) -> [T; 3] {
    if count == 0 {
        return [empty; 3];
    }
    let ranks = [50, 95, 99].map(|p| count.saturating_mul(p).saturating_add(99) / 100);
    let mut result = [limits[N - 1]; 3];
    let mut seen = 0u64;
    let mut next = 0;
    for (index, limit) in limits.into_iter().enumerate() {
        seen = seen.saturating_add(read_bucket(index));
        while next < ranks.len() && seen >= ranks[next] {
            result[next] = limit;
            next += 1;
        }
        if next == ranks.len() {
            break;
        }
    }
    result
}

#[test]
fn histogram_percentiles_share_one_bucket_pass() {
    let reads = std::cell::Cell::new(0);
    let values = percentile_buckets(100, [10, 20, 30, 40], 0, |i| {
        reads.set(reads.get() + 1);
        [50, 45, 4, 1][i]
    });
    assert_eq!(values, [10, 20, 30]);
    assert_eq!(reads.get(), 3);
    assert_eq!(
        percentile_buckets(0, [-10, 0, 10], 0, |_| panic!("empty histogram")),
        [0; 3]
    );
}

/// Single-writer publication, bounded lock-free readers. A scheduler can
/// never pair a new budget with an old output generation. If publication
/// races a read, keep the conservative caller fallback instead of spinning.
#[derive(Debug, Default)]
struct PublishedDispatchBudget {
    sequence: AtomicU64,
    generation: AtomicU64,
    budget: AtomicU64,
    tail: AtomicU64,
}

impl PublishedDispatchBudget {
    fn publish(&self, generation: u64, budget: u64, tail: u64) {
        self.sequence.fetch_add(1, Ordering::SeqCst);
        self.generation.store(generation, Ordering::SeqCst);
        self.budget.store(budget, Ordering::SeqCst);
        self.tail.store(tail, Ordering::SeqCst);
        self.sequence.fetch_add(1, Ordering::SeqCst);
    }

    fn read(&self) -> Option<(u64, u64, u64)> {
        let before = self.sequence.load(Ordering::SeqCst);
        if before & 1 != 0 { return None; }
        let sample = (
            self.generation.load(Ordering::SeqCst),
            self.budget.load(Ordering::SeqCst),
            self.tail.load(Ordering::SeqCst),
        );
        (before == self.sequence.load(Ordering::SeqCst)).then_some(sample)
    }

    fn budget_for(&self, generation: u64) -> u64 {
        self.read().filter(|sample| sample.0 == generation).map_or(0, |sample| sample.1)
    }
}

#[derive(Debug, Default)]
pub(crate) struct WorkerTimingMetrics {
    submit_wake_lateness: AtomicSignedTimingSummary,
    pre_submit_duration: AtomicTimingSummary,
    dispatch_duration: AtomicTimingSummary,
    ioctl_duration: AtomicTimingSummary,
    queue_residency: AtomicTimingSummary,
    deferred_publish: AtomicTimingSummary,
    submit_earliness: AtomicSignedTimingSummary,
    submit_return_earliness: AtomicSignedTimingSummary,
    submit_ack_delay: AtomicTimingSummary,
    pageflip_ack_delay: AtomicTimingSummary,
    hol_pageflip_release_delay: AtomicTimingSummary,
    test_only_duration: AtomicTimingSummary,
    published_test_budget_ns: AtomicU64,
    // Same worker/DRM lane, generation scoped, bounded by the actual busy event.
    optional_congestion: PublishedDispatchBudget,
    timing_pressure: PublishedDispatchBudget,
    dispatch_budget_ns: AtomicU64,
    dispatch_tail_guard_ns: AtomicU64,
    dispatch_deadline_overrun_ns: AtomicU64,
    dispatch_tail_guard_increases: AtomicU64,
    dispatch_tail_guard_decays: AtomicU64,
    dispatch_tail_guard_cap_hits: AtomicU64,
    primary_dispatch: PublishedDispatchBudget,
    cursor_dispatch: PublishedDispatchBudget,
    direct_dispatch: PublishedDispatchBudget,
    overlay_dispatch: PublishedDispatchBudget,
    late_before_ioctl: AtomicU64,
    late_after_ioctl: AtomicU64,
    test_only_count: AtomicU64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WorkerTimingSnapshot {
    pub(crate) submit_wake_lateness: SignedTimingSummarySnapshot,
    pub(crate) pre_submit_duration: TimingSummarySnapshot,
    pub(crate) dispatch_duration: TimingSummarySnapshot,
    pub(crate) ioctl_duration: TimingSummarySnapshot,
    pub(crate) queue_residency: TimingSummarySnapshot,
    pub(crate) deferred_publish: TimingSummarySnapshot,
    pub(crate) submit_earliness: SignedTimingSummarySnapshot,
    pub(crate) submit_return_earliness: SignedTimingSummarySnapshot,
    pub(crate) submit_ack_delay: TimingSummarySnapshot,
    pub(crate) pageflip_ack_delay: TimingSummarySnapshot,
    pub(crate) hol_pageflip_release_delay: TimingSummarySnapshot,
    pub(crate) test_only_duration: TimingSummarySnapshot,
    pub(crate) dispatch_budget_ns: u64,
    pub(crate) dispatch_tail_guard_ns: u64,
    pub(crate) dispatch_deadline_overrun_ns: u64,
    pub(crate) dispatch_tail_guard_increases: u64,
    pub(crate) dispatch_tail_guard_decays: u64,
    pub(crate) dispatch_tail_guard_cap_hits: u64,
    pub(crate) primary_dispatch_budget_ns: u64,
    pub(crate) primary_dispatch_tail_guard_ns: u64,
    pub(crate) cursor_dispatch_budget_ns: u64,
    pub(crate) cursor_dispatch_tail_guard_ns: u64,
    pub(crate) cursor_dispatch_generation: u64,
    pub(crate) direct_dispatch_budget_ns: u64,
    pub(crate) direct_dispatch_tail_guard_ns: u64,
    pub(crate) overlay_dispatch_budget_ns: u64,
    pub(crate) overlay_dispatch_tail_guard_ns: u64,
    pub(crate) late_before_ioctl: u64,
    pub(crate) late_after_ioctl: u64,
    pub(crate) test_only_count: u64,
}

impl WorkerTimingMetrics {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_submission(
        &self,
        planned_worker_wake_ns: u64,
        actual_worker_wait_returned_ns: u64,
        fixed_commit_complete_deadline_ns: Option<u64>,
        telemetry_present_ns: Option<u64>,
        submit_started_ns: u64,
        submit_returned_ns: u64,
        queue_residency_ns: u64,
        pre_submit_duration_ns: u64,
        ioctl_duration_ns: u64,
        dispatch_duration_ns: u64,
        dispatch_budget_ns: u64,
    ) {
        let wake_delta_ns = signed_delta(actual_worker_wait_returned_ns, planned_worker_wake_ns);
        self.submit_wake_lateness.record(wake_delta_ns);
        self.pre_submit_duration.record(pre_submit_duration_ns);
        self.dispatch_duration.record(dispatch_duration_ns);
        if let Some(telemetry_present_ns) = telemetry_present_ns {
            self.submit_earliness
                .record(signed_delta(telemetry_present_ns, submit_started_ns));
            self.submit_return_earliness
                .record(signed_delta(telemetry_present_ns, submit_returned_ns));
        }
        self.ioctl_duration.record(ioctl_duration_ns);
        self.queue_residency.record(queue_residency_ns);
        self.dispatch_budget_ns
            .store(dispatch_budget_ns, Ordering::Relaxed);
        if wake_delta_ns > 0 {
            self.late_before_ioctl.fetch_add(1, Ordering::Relaxed);
        }
        if fixed_commit_complete_deadline_ns
            .is_some_and(|deadline_ns| submit_returned_ns > deadline_ns)
        {
            self.late_after_ioctl.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn record_dispatch_tail(&self, observation: KmsWorkerDispatchTailObservation) {
        self.dispatch_tail_guard_ns
            .store(observation.guard_ns, Ordering::Relaxed);
        self.dispatch_deadline_overrun_ns
            .store(observation.deadline_overrun_ns, Ordering::Relaxed);
        if observation.increased {
            self.dispatch_tail_guard_increases
                .fetch_add(1, Ordering::Relaxed);
        }
        if observation.decayed {
            self.dispatch_tail_guard_decays
                .fetch_add(1, Ordering::Relaxed);
        }
        if observation.cap_hit {
            self.dispatch_tail_guard_cap_hits
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn record_service_class_dispatch(
        &self,
        class: KmsServiceClass,
        generation: u64,
        budget_ns: u64,
        tail_guard_ns: u64,
    ) {
        self.service_dispatch(class).publish(generation, budget_ns, tail_guard_ns);
    }

    pub(crate) fn record_pageflip_ack_delay(&self, delay_ns: u64) {
        self.pageflip_ack_delay.record(delay_ns);
    }

    pub(super) fn record_hol_pageflip_release_delay(&self, delay_ns: u64) {
        self.hol_pageflip_release_delay.record(delay_ns);
    }

    pub(crate) fn record_submit_ack_delay(&self, delay_ns: u64) {
        self.submit_ack_delay.record(delay_ns);
    }

    /// Admission-only estimate of pageflip settlement tail. A large observed
    /// tail can close the optional bypass window, never clamp it into safety.
    pub(super) fn hol_release_guard_ns(&self) -> u64 {
        let history = self.hol_pageflip_release_delay.snapshot();
        hol_release_guard(history)
    }

    pub(super) fn speculative_test_budget_ns(&self) -> u64 {
        let cached = self.published_test_budget_ns.load(Ordering::Acquire);
        if cached == 0 { 500_000 } else { cached }
    }

    pub(crate) fn record_test_only(&self, duration_ns: u64) {
        self.test_only_count.fetch_add(1, Ordering::Relaxed);
        self.test_only_duration.record(duration_ns);
        let history = self.test_only_duration.snapshot();
        let budget = if history.count < 8 {
            500_000u64.max(history.max_ns)
        } else {
            history.p95_ns.max(history.last_ns).max(100_000)
        };
        self.published_test_budget_ns.store(budget, Ordering::Release);
    }

    /// Dispatch already includes validation; use a floor rather than adding
    /// the same TEST_ONLY cost twice. Cold overlay work reserves a test plus
    /// a conservative 500 us remainder for submission and bookkeeping.
    pub(super) fn optional_dispatch_budget_ns(&self, class: KmsServiceClass, generation: u64) -> u64 {
        let measured = self.service_dispatch_budget_ns(class, generation);
        if class == KmsServiceClass::OverlayDelta {
            measured.max(1_000_000).max(self.speculative_test_budget_ns().saturating_add(500_000))
        } else { measured.max(super::timing::DISPATCH_GUARD_NS) }
    }

    pub(super) fn record_optional_congestion(&self, generation: u64, now: u64) {
        self.optional_congestion.publish(generation, now.saturating_add(250_000_000), 0);
    }

    pub(super) fn record_timing_pressure(&self, generation: u64, drain_until: u64, recovery_until: u64) {
        self.timing_pressure.publish(generation, drain_until, recovery_until);
    }

    // 0 normal, 1 recovery, 2 drain, 3 explicit driver busy. Busy keeps
    // priority over timing recovery. No poll or histogram read here.
    pub(super) fn queue_pressure_phase(&self, generation: u64, now: u64) -> u8 {
        if self.optional_congestion.read().is_some_and(|(epoch, until, _)|
            epoch == generation && now < until) { return 3; }
        self.timing_pressure.read().filter(|sample| sample.0 == generation)
            .map_or(0, |(_, drain, recovery)| if now < drain { 2 }
                else if now < recovery { 1 } else { 0 })
    }

    pub(super) fn optional_congested_at(&self, generation: u64, now: u64) -> bool {
        self.queue_pressure_phase(generation, now) >= 2
    }

    pub(super) fn optional_overlay_blocked_at(&self, generation: u64, now: u64) -> bool {
        self.queue_pressure_phase(generation, now) != 0
    }

    fn service_dispatch(&self, class: KmsServiceClass) -> &PublishedDispatchBudget {
        match class {
            KmsServiceClass::Primary => &self.primary_dispatch,
            KmsServiceClass::CursorPlaneDelta => &self.cursor_dispatch,
            KmsServiceClass::DirectScanout => &self.direct_dispatch,
            KmsServiceClass::OverlayDelta => &self.overlay_dispatch,
        }
    }

    /// Scheduler-only read: no histograms, lock, retry, or stale generation.
    pub(crate) fn service_dispatch_budget_ns(
        &self,
        class: KmsServiceClass,
        generation: u64,
    ) -> u64 {
        self.service_dispatch(class).budget_for(generation)
    }

    pub(crate) fn record_deferred_publish(&self, ns: u64) {
        self.deferred_publish.record(ns);
    }

    pub(crate) fn snapshot(&self) -> WorkerTimingSnapshot {
        let primary = self.primary_dispatch.read().unwrap_or_default();
        let cursor = self.cursor_dispatch.read().unwrap_or_default();
        let direct = self.direct_dispatch.read().unwrap_or_default();
        let overlay = self.overlay_dispatch.read().unwrap_or_default();
        WorkerTimingSnapshot {
            submit_wake_lateness: self.submit_wake_lateness.snapshot(),
            pre_submit_duration: self.pre_submit_duration.snapshot(),
            dispatch_duration: self.dispatch_duration.snapshot(),
            ioctl_duration: self.ioctl_duration.snapshot(),
            queue_residency: self.queue_residency.snapshot(),
            deferred_publish: self.deferred_publish.snapshot(),
            submit_earliness: self.submit_earliness.snapshot(),
            submit_return_earliness: self.submit_return_earliness.snapshot(),
            submit_ack_delay: self.submit_ack_delay.snapshot(),
            pageflip_ack_delay: self.pageflip_ack_delay.snapshot(),
            hol_pageflip_release_delay: self.hol_pageflip_release_delay.snapshot(),
            test_only_duration: self.test_only_duration.snapshot(),
            dispatch_budget_ns: self.dispatch_budget_ns.load(Ordering::Relaxed),
            dispatch_tail_guard_ns: self.dispatch_tail_guard_ns.load(Ordering::Relaxed),
            dispatch_deadline_overrun_ns: self.dispatch_deadline_overrun_ns.load(Ordering::Relaxed),
            dispatch_tail_guard_increases: self
                .dispatch_tail_guard_increases
                .load(Ordering::Relaxed),
            dispatch_tail_guard_decays: self.dispatch_tail_guard_decays.load(Ordering::Relaxed),
            dispatch_tail_guard_cap_hits: self.dispatch_tail_guard_cap_hits.load(Ordering::Relaxed),
            primary_dispatch_budget_ns: primary.1,
            primary_dispatch_tail_guard_ns: primary.2,
            cursor_dispatch_budget_ns: cursor.1,
            cursor_dispatch_tail_guard_ns: cursor.2,
            cursor_dispatch_generation: cursor.0,
            direct_dispatch_budget_ns: direct.1,
            direct_dispatch_tail_guard_ns: direct.2,
            overlay_dispatch_budget_ns: overlay.1,
            overlay_dispatch_tail_guard_ns: overlay.2,
            late_before_ioctl: self.late_before_ioctl.load(Ordering::Relaxed),
            late_after_ioctl: self.late_after_ioctl.load(Ordering::Relaxed),
            test_only_count: self.test_only_count.load(Ordering::Relaxed),
        }
    }
}

fn signed_delta(lhs: u64, rhs: u64) -> i64 {
    if lhs >= rhs {
        i64::try_from(lhs - rhs).unwrap_or(i64::MAX)
    } else {
        -i64::try_from(rhs - lhs).unwrap_or(i64::MAX)
    }
}

fn update_max(target: &AtomicU64, value: u64) {
    let mut current = target.load(Ordering::Relaxed);
    while current < value {
        match target.compare_exchange_weak(current, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(observed) => current = observed,
        }
    }
}

fn update_min(target: &AtomicI64, value: i64) {
    let mut current = target.load(Ordering::Relaxed);
    while current > value {
        match target.compare_exchange_weak(current, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(observed) => current = observed,
        }
    }
}

fn update_max_signed(target: &AtomicI64, value: i64) {
    let mut current = target.load(Ordering::Relaxed);
    while current < value {
        match target.compare_exchange_weak(current, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(observed) => current = observed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_timing_keeps_early_and_late_values() {
        let metrics = WorkerTimingMetrics::default();
        metrics.record_submission(
            11_000,
            10_000,
            Some(20_000),
            Some(20_000),
            9_000,
            21_000,
            100,
            300,
            200,
            500,
            1_000,
        );
        let snapshot = metrics.snapshot();
        assert_eq!(snapshot.submit_wake_lateness.last_ns, -1_000);
        assert_eq!(snapshot.submit_earliness.last_ns, 11_000);
        assert_eq!(snapshot.submit_return_earliness.last_ns, -1_000);
        assert_eq!(snapshot.late_before_ioctl, 0);
        assert_eq!(snapshot.late_after_ioctl, 1);
    }

    #[test]
    fn variable_submission_keeps_generic_telemetry_without_fixed_deadline_miss() {
        let metrics = WorkerTimingMetrics::default();
        metrics.record_submission(100, 100, None, Some(150), 110, 175, 40, 30, 20, 65, 500);

        let snapshot = metrics.snapshot();
        assert_eq!(snapshot.queue_residency.last_ns, 40);
        assert_eq!(snapshot.pre_submit_duration.last_ns, 30);
        assert_eq!(snapshot.ioctl_duration.last_ns, 20);
        assert_eq!(snapshot.dispatch_duration.last_ns, 65);
        assert_eq!(snapshot.submit_earliness.last_ns, 40);
        assert_eq!(snapshot.submit_return_earliness.last_ns, -25);
        assert_eq!(snapshot.late_after_ioctl, 0);
    }
}

#[cfg(test)]
mod scheduler_budget_tests {
    use super::*;

    #[test]
    fn concurrent_generation_publication_never_mixes_samples() {
        let budget = PublishedDispatchBudget::default();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for generation in 1..10_000 {
                    budget.publish(generation, generation * 100, generation * 10);
                }
            });
            for _ in 0..10_000 {
                if let Some((generation, cost, tail)) = budget.read() {
                    assert_eq!(cost, generation * 100);
                    assert_eq!(tail, generation * 10);
                }
            }
        });
    }

    #[test]
    fn fast_budget_matches_full_snapshot_and_preserves_all_generations() {
        let metrics = WorkerTimingMetrics::default();
        assert_eq!(
            metrics.service_dispatch_budget_ns(KmsServiceClass::Primary, 1),
            0
        );
        metrics.record_service_class_dispatch(KmsServiceClass::Primary, 1, 123_000, 9_000);
        metrics.record_service_class_dispatch(KmsServiceClass::CursorPlaneDelta, 7, 234_000, 8_000);
        metrics.record_service_class_dispatch(KmsServiceClass::DirectScanout, 1, 345_000, 7_000);
        let snapshot = metrics.snapshot();
        for class in [KmsServiceClass::Primary, KmsServiceClass::DirectScanout, KmsServiceClass::OverlayDelta] {
            assert_eq!(metrics.service_dispatch_budget_ns(class, 99), 0);
        }
        metrics.record_service_class_dispatch(KmsServiceClass::OverlayDelta, 7, 333_000, 1);
        assert_eq!(metrics.service_dispatch_budget_ns(KmsServiceClass::OverlayDelta, 7), 333_000);
        assert_eq!(metrics.service_dispatch_budget_ns(KmsServiceClass::OverlayDelta, 8), 0);
        assert_eq!(
            metrics.service_dispatch_budget_ns(KmsServiceClass::Primary, 1),
            snapshot.primary_dispatch_budget_ns
        );
        assert_eq!(
            metrics.service_dispatch_budget_ns(KmsServiceClass::CursorPlaneDelta, 7),
            snapshot.cursor_dispatch_budget_ns
        );
        assert_eq!(
            metrics.service_dispatch_budget_ns(KmsServiceClass::CursorPlaneDelta, 8),
            0
        );
        assert_eq!(
            metrics.service_dispatch_budget_ns(KmsServiceClass::DirectScanout, 1),
            snapshot.direct_dispatch_budget_ns
        );
        metrics.record_service_class_dispatch(KmsServiceClass::CursorPlaneDelta, 8, 456_000, 0);
        assert_eq!(
            metrics.service_dispatch_budget_ns(KmsServiceClass::CursorPlaneDelta, 7),
            0
        );
        assert_eq!(
            metrics.service_dispatch_budget_ns(KmsServiceClass::CursorPlaneDelta, 8),
            456_000
        );
    }
}

fn hol_release_guard(history: TimingSummarySnapshot) -> u64 {
    let observed = if history.count < 8 { history.max_ns } else { history.p95_ns.max(history.last_ns) };
    super::timing::DISPATCH_GUARD_NS.saturating_add(observed.max(100_000))
}

#[cfg(test)]
#[test]
fn hol_guard_reserves_observed_tail_without_truncating_congestion() {
    let floor = super::timing::DISPATCH_GUARD_NS;
    assert_eq!(hol_release_guard(TimingSummarySnapshot::default()), floor + 100_000);
    assert_eq!(hol_release_guard(TimingSummarySnapshot { count: 3, max_ns: 3_000_000, ..Default::default() }), floor + 3_000_000);
    assert_eq!(hol_release_guard(TimingSummarySnapshot { count: 9, p95_ns: 500_000, last_ns: 9_000_000, ..Default::default() }), floor + 9_000_000);
    assert_eq!(hol_release_guard(TimingSummarySnapshot { count: 9, p95_ns: u64::MAX, ..Default::default() }), u64::MAX);
}

#[cfg(test)]
#[test]
fn optional_budget_and_congestion_preserve_class_and_generation_boundaries() {
    let metrics = WorkerTimingMetrics::default();
    assert_eq!(metrics.optional_dispatch_budget_ns(KmsServiceClass::OverlayDelta, 7), 1_000_000);
    metrics.record_test_only(2_000_000);
    assert!(metrics.speculative_test_budget_ns() >= 2_000_000);
    assert!(metrics.optional_dispatch_budget_ns(KmsServiceClass::OverlayDelta, 7) >= 2_500_000);
    metrics.record_service_class_dispatch(KmsServiceClass::OverlayDelta, 7, 4_000_000, 0);
    assert_eq!(metrics.optional_dispatch_budget_ns(KmsServiceClass::OverlayDelta, 7), 4_000_000);
    assert!(metrics.optional_dispatch_budget_ns(KmsServiceClass::OverlayDelta, 8) < 4_000_000);
    assert_eq!(metrics.optional_dispatch_budget_ns(KmsServiceClass::CursorPlaneDelta, 7), super::timing::DISPATCH_GUARD_NS);
    metrics.record_optional_congestion(7, 100);
    assert!(metrics.optional_congested_at(7, 250_000_099));
    assert!(!metrics.optional_congested_at(8, 250_000_099));
    assert!(!metrics.optional_congested_at(7, 250_000_100));
}

#[cfg(test)]
#[test]
fn queue_pressure_recovery_prioritizes_primary_and_cursor_over_maintenance() {
    let m = WorkerTimingMetrics::default();
    m.record_timing_pressure(7, 100, 200);
    assert_eq!(m.queue_pressure_phase(7, 99), 2);
    assert!(m.optional_congested_at(7, 99));
    assert!(!m.optional_congested_at(7, 100));
    assert!(m.optional_overlay_blocked_at(7, 100));
    assert_eq!(m.queue_pressure_phase(7, 199), 1);
    assert_eq!(m.queue_pressure_phase(7, 200), 0);
    assert!(!m.optional_overlay_blocked_at(7, 200));
    assert_eq!(m.queue_pressure_phase(8, 50), 0);
    m.record_optional_congestion(7, 90);
    assert_eq!(m.queue_pressure_phase(7, 200), 3);
    assert_eq!(m.queue_pressure_phase(7, 250_000_090), 0);
}
