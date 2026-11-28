//! Bounded online calibration for simple repaint scenes. No forced exploration.
const DEFAULT_COST: u64 = 16_384;
const MIN_COST: u64 = 4_096;
const MAX_COST: u64 = 65_536;
const MAX_AGE: u64 = 256;
const MIN_SLOPES: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FeedbackKey {
    pub size: (u32, u32),
    pub topology: u64,
    pub commands: usize,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RepaintGpuSample {
    pub key: FeedbackKey,
    pub epoch: u64,
    pub pixels: u64,
    pub rects: usize,
    pub draws: usize,
    pub legacy: bool,
    pub ns: u64,
}

#[derive(Clone, Debug, Default)]
pub(super) struct RepaintFeedback {
    key: Option<FeedbackKey>,
    samples: [Option<RepaintGpuSample>; 16],
    next: usize,
    pixel_ns: f64,
    rect_ns: f64,
    pixel_count: u32,
    rect_count: u32,
    weight: Option<u64>,
    last_epoch: u64,
    last_pixel_epoch: u64,
    last_rect_epoch: u64,
    last_ns: u64,
}

impl RepaintFeedback {
    pub(super) fn set_key(&mut self, key: FeedbackKey) {
        if self.key != Some(key) {
            *self = Self {
                key: Some(key),
                ..Self::default()
            };
        }
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn weight(&self, epoch: u64) -> u64 {
        if epoch.saturating_sub(self.last_pixel_epoch) > MAX_AGE
            || epoch.saturating_sub(self.last_rect_epoch) > MAX_AGE
        {
            DEFAULT_COST
        } else {
            self.weight.unwrap_or(DEFAULT_COST)
        }
    }

    pub(super) fn stats(&self, epoch: u64) -> (u32, u64) {
        if epoch.saturating_sub(self.last_epoch) > MAX_AGE {
            (0, 0)
        } else {
            let count = if epoch.saturating_sub(self.last_pixel_epoch) > MAX_AGE
                || epoch.saturating_sub(self.last_rect_epoch) > MAX_AGE
            {
                0
            } else {
                self.pixel_count.min(self.rect_count)
            };
            (count, self.last_ns)
        }
    }

    pub(super) fn observe(&mut self, s: RepaintGpuSample, epoch: u64) {
        if self.key != Some(s.key)
            || epoch.saturating_sub(s.epoch) > MAX_AGE
            || s.ns < 100
            || s.ns > 50_000_000
            || s.pixels == 0
            || s.rects == 0
            || s.rects > 32
            || s.draws == 0
            || s.draws > 4096
            || s.epoch > epoch
            || s.pixels > u64::from(s.key.size.0) * u64::from(s.key.size.1)
        {
            return;
        }
        if epoch.saturating_sub(self.last_epoch) > MAX_AGE {
            let key = s.key;
            *self = Self {
                key: Some(key),
                ..Self::default()
            };
        }
        if epoch.saturating_sub(self.last_pixel_epoch) > MAX_AGE {
            self.pixel_count = 0;
            self.weight = None;
        }
        if epoch.saturating_sub(self.last_rect_epoch) > MAX_AGE {
            self.rect_count = 0;
            self.weight = None;
        }
        // One nearest valid comparison of each kind per sample, preventing a
        // single outlier from counting as many independent observations.
        let mut pixel = None;
        let mut rect = None;
        for old in self
            .samples
            .iter()
            .flatten()
            .filter(|p| s.epoch.saturating_sub(p.epoch) <= MAX_AGE && p.epoch < s.epoch)
        {
            if s.legacy != old.legacy {
                continue;
            }
            let dp = s.pixels as f64 - old.pixels as f64;
            let dr = s.rects as f64 - old.rects as f64;
            let dt = s.ns as f64 - old.ns as f64;
            if dr == 0.0
                && s.draws == old.draws
                && dp.abs() >= 4096.0
                && dp.abs() >= s.pixels.max(old.pixels) as f64 * 0.15
            {
                let slope = dt / dp;
                if (0.001..=20.0).contains(&slope) && pixel.is_none_or(|(e, _)| old.epoch > e) {
                    pixel = Some((old.epoch, slope));
                }
            }
            // Comparable draw density: a change in occlusion or command mix
            // must not be attributed entirely to the number of repairs.
            let density_a = s.draws as u64 * old.rects as u64;
            let density_b = old.draws as u64 * s.rects as u64;
            let comparable_density =
                density_a.abs_diff(density_b).saturating_mul(4) <= density_a.max(density_b);
            if comparable_density
                && dp.abs() <= 1024.0
                && dr.abs() >= 2.0
                && (dp == 0.0 || self.pixel_count >= MIN_SLOPES)
            {
                let slope = (dt - dp * self.pixel_ns) / dr;
                if (10.0..=100_000.0).contains(&slope) && rect.is_none_or(|(e, _)| old.epoch > e) {
                    rect = Some((old.epoch, slope));
                }
            }
        }
        fn update(value: &mut f64, count: &mut u32, slope: f64) {
            *value = if *count == 0 {
                slope
            } else {
                *value * 0.875 + slope * 0.125
            };
            *count = count.saturating_add(1);
        }
        if let Some((_, slope)) = pixel {
            update(&mut self.pixel_ns, &mut self.pixel_count, slope);
            self.last_pixel_epoch = epoch;
        }
        if let Some((_, slope)) = rect {
            update(&mut self.rect_ns, &mut self.rect_count, slope);
            self.last_rect_epoch = epoch;
        }
        self.samples[self.next] = Some(s);
        self.next = (self.next + 1) % self.samples.len();
        self.last_epoch = epoch;
        self.last_ns = s.ns;
        if (pixel.is_some() || rect.is_some())
            && self.pixel_count >= MIN_SLOPES
            && self.rect_count >= MIN_SLOPES
        {
            let target =
                (self.rect_ns / self.pixel_ns).clamp(MIN_COST as f64, MAX_COST as f64) as u64;
            let current = self.weight.unwrap_or(DEFAULT_COST);
            // Rate limit and deadband prevent frame-to-frame policy oscillation.
            if target.abs_diff(current) > current / 10 {
                self.weight = Some(
                    target
                        .clamp(current - current / 8, current + current / 8)
                        .clamp(MIN_COST, MAX_COST),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key() -> FeedbackKey {
        FeedbackKey {
            size: (1920, 1080),
            topology: 1,
            commands: 8,
        }
    }
    #[test]
    fn learns_from_matched_samples_and_expires() {
        let mut model = RepaintFeedback::default();
        model.set_key(key());
        for i in 1..80 {
            let (pixels, rects) = match i % 3 {
                0 => (20_000, 1),
                1 => (80_000, 1),
                _ => (20_000, 5),
            };
            let ns = 1000 + pixels / 10 + rects as u64 * 4000;
            model.observe(
                RepaintGpuSample {
                    key: key(),
                    epoch: i,
                    pixels,
                    rects,
                    draws: rects * 2,
                    legacy: false,
                    ns,
                },
                i,
            );
        }
        assert!(model.weight(80) > 30_000);
        assert!(model.weight(80) <= MAX_COST);
        assert_eq!(model.weight(400), DEFAULT_COST);
        for i in 80..400 {
            model.observe(
                RepaintGpuSample {
                    key: key(),
                    epoch: i,
                    pixels: 20_000,
                    rects: 1,
                    draws: 2,
                    legacy: false,
                    ns: 7000,
                },
                i,
            );
        }
        assert_eq!(model.weight(400), DEFAULT_COST);
        model.set_key(FeedbackKey {
            topology: 2,
            ..key()
        });
        assert_eq!(model.weight(80), DEFAULT_COST);
    }
    #[test]
    fn occlusion_and_execution_mode_changes_are_not_matched() {
        let mut model = RepaintFeedback::default();
        model.set_key(key());
        for i in 1..100 {
            let (pixels, rects, draws, legacy) = match i % 3 {
                0 => (20_000, 1, 2, false),
                1 => (80_000, 1, 10, false),
                _ => (20_000, 5, 2, true),
            };
            model.observe(
                RepaintGpuSample {
                    key: key(),
                    epoch: i,
                    pixels,
                    rects,
                    draws,
                    legacy,
                    ns: 1000 + pixels / 10 + rects as u64 * 4000,
                },
                i,
            );
        }
        assert_eq!(model.weight(100), DEFAULT_COST);
        assert_eq!(model.stats(100).0, 0);
    }

    #[test]
    fn insufficient_or_invalid_samples_keep_default() {
        let mut model = RepaintFeedback::default();
        model.set_key(key());
        for i in 1..30 {
            model.observe(
                RepaintGpuSample {
                    key: key(),
                    epoch: i,
                    pixels: 20_000,
                    rects: 1,
                    draws: 2,
                    legacy: false,
                    ns: 1000,
                },
                i,
            );
        }
        model.observe(
            RepaintGpuSample {
                key: key(),
                epoch: 30,
                pixels: 20_000,
                rects: 4,
                draws: 8,
                legacy: false,
                ns: 0,
            },
            30,
        );
        assert_eq!(model.weight(30), DEFAULT_COST);
        assert_eq!(model.stats(30).0, 0);
        model.clear();
        assert_eq!(model.stats(30), (0, 0));
    }
}
