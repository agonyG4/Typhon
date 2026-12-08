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
    submit_earliness: AtomicSignedTimingSummary,
    submit_return_earliness: AtomicSignedTimingSummary,
    submit_ack_delay: AtomicTimingSummary,
    pageflip_ack_delay: AtomicTimingSummary,
    test_only_duration: AtomicTimingSummary,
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
    pub(crate) submit_earliness: SignedTimingSummarySnapshot,
    pub(crate) submit_return_earliness: SignedTimingSummarySnapshot,
    pub(crate) submit_ack_delay: TimingSummarySnapshot,
    pub(crate) pageflip_ack_delay: TimingSummarySnapshot,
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

    pub(crate) fn record_submit_ack_delay(&self, delay_ns: u64) {
        self.submit_ack_delay.record(delay_ns);
    }

    pub(crate) fn record_test_only(&self, duration_ns: u64) {
        self.test_only_count.fetch_add(1, Ordering::Relaxed);
        self.test_only_duration.record(duration_ns);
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
            submit_earliness: self.submit_earliness.snapshot(),
            submit_return_earliness: self.submit_return_earliness.snapshot(),
            submit_ack_delay: self.submit_ack_delay.snapshot(),
            pageflip_ack_delay: self.pageflip_ack_delay.snapshot(),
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
