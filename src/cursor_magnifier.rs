//! Shake-to-find cursor magnification (KWin "Shake Cursor", macOS "shake
//! mouse pointer to locate").
//!
//! [`ShakeDetector`] watches the pointer path: a shake is a path much longer
//! than the box it stays in during a short window. While shaking continues
//! the cursor grows toward [`MAX_MAGNIFICATION`]; once it stops, the cursor
//! holds briefly and shrinks back. Growth and shrink follow a frame-rate
//! independent exponential approach so retargeting mid-animation is smooth.
//!
//! [`resample_premultiplied_argb`] scales the theme image. The magnified
//! frame is resampled from the largest frame of the same XCursor file when
//! one is available, so a big cursor stays sharp instead of being a blurry
//! upscale of the 24 px frame.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::cursor_theme::CompositorCursorImage;

/// Largest cursor scale reached while shaking (KWin's default is 3x).
pub const MAX_MAGNIFICATION: f64 = 3.0;
/// Motion older than this no longer counts toward the shake factor.
const SHAKE_WINDOW: Duration = Duration::from_millis(600);
/// Path length over bounding-box diagonal needed to call the motion a shake.
const SHAKE_SENSITIVITY: f64 = 4.0;
/// Bounding-box diagonal below which jitter is not a shake (logical px).
const MIN_SHAKE_DIAGONAL: f64 = 100.0;
/// How long the cursor stays big after the last shaking sample.
const HOLD_AFTER_SHAKE: Duration = Duration::from_millis(450);
/// Exponential time constants for growing and shrinking.
const GROW_TAU_SECONDS: f64 = 0.075;
const SHRINK_TAU_SECONDS: f64 = 0.11;
/// Scale steps below this are snapped to the target.
const SETTLE_EPSILON: f64 = 0.004;
/// Wake cadence while the scale animates; presentation paces the real frames.
const ANIMATION_STEP: Duration = Duration::from_millis(4);
const MAX_HISTORY: usize = 256;

#[derive(Debug, Clone, Copy)]
struct ShakeSample {
    x: f64,
    y: f64,
    at: Instant,
}

/// KWin's shake heuristic: samples continuing in the same direction collapse
/// into one, so the history only keeps turning points.
#[derive(Debug, Default)]
pub struct ShakeDetector {
    history: VecDeque<ShakeSample>,
}

impl ShakeDetector {
    /// Feeds a pointer position; returns whether the recent path is a shake.
    pub fn update(&mut self, x: f64, y: f64, now: Instant) -> bool {
        while self
            .history
            .front()
            .is_some_and(|sample| now.saturating_duration_since(sample.at) > SHAKE_WINDOW)
        {
            self.history.pop_front();
        }
        let sample = ShakeSample { x, y, at: now };
        let len = self.history.len();
        if len >= 2 {
            let last = self.history[len - 1];
            let prev = self.history[len - 2];
            if same_direction(last.x - prev.x, x - last.x)
                && same_direction(last.y - prev.y, y - last.y)
            {
                self.history[len - 1] = sample;
                return self.is_shake();
            }
        }
        if len >= MAX_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(sample);
        self.is_shake()
    }

    pub fn reset(&mut self) {
        self.history.clear();
    }

    fn is_shake(&self) -> bool {
        let Some(first) = self.history.front() else {
            return false;
        };
        let (mut left, mut right, mut top, mut bottom) = (first.x, first.x, first.y, first.y);
        let mut distance = 0.0;
        for pair in self.history.iter().zip(self.history.iter().skip(1)) {
            let (a, b) = pair;
            distance += (b.x - a.x).hypot(b.y - a.y);
            left = left.min(b.x);
            right = right.max(b.x);
            top = top.min(b.y);
            bottom = bottom.max(b.y);
        }
        let diagonal = (right - left).hypot(bottom - top);
        diagonal >= MIN_SHAKE_DIAGONAL && distance / diagonal > SHAKE_SENSITIVITY
    }
}

fn same_direction(a: f64, b: f64) -> bool {
    (a >= 0.0 && b >= 0.0) || (a <= 0.0 && b <= 0.0)
}

/// Pointer-driven magnification state.
#[derive(Debug)]
pub struct CursorMagnifier {
    enabled: bool,
    detector: ShakeDetector,
    last_shake_at: Option<Instant>,
    scale: f64,
    last_step_at: Option<Instant>,
}

impl Default for CursorMagnifier {
    fn default() -> Self {
        Self {
            enabled: std::env::var("TYPHON_SHAKE_CURSOR").map_or(true, |value| value != "0"),
            detector: ShakeDetector::default(),
            last_shake_at: None,
            scale: 1.0,
            last_step_at: None,
        }
    }
}

impl CursorMagnifier {
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.detector.reset();
            self.last_shake_at = None;
        }
    }

    /// Feeds a pointer motion sample in logical layout coordinates. Returns
    /// whether the magnifier needs a frame.
    pub fn note_motion(&mut self, x: f64, y: f64, now: Instant) -> bool {
        if !self.enabled {
            return false;
        }
        if self.detector.update(x, y, now) {
            if self.last_shake_at.is_none() && self.scale <= 1.0 {
                self.last_step_at = Some(now);
            }
            self.last_shake_at = Some(now);
            return true;
        }
        false
    }

    /// Breaks the current gesture, e.g. when a button press starts a drag.
    pub fn interrupt(&mut self) {
        self.detector.reset();
    }

    fn target(&self, now: Instant) -> f64 {
        match self.last_shake_at {
            Some(at) if now.saturating_duration_since(at) <= HOLD_AFTER_SHAKE => MAX_MAGNIFICATION,
            _ => 1.0,
        }
    }

    /// Advances the animation to `now` and returns the scale to draw.
    pub fn advance(&mut self, now: Instant) -> f64 {
        let target = self.target(now);
        let dt = self
            .last_step_at
            .map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f64());
        self.last_step_at = Some(now);
        if (self.scale - target).abs() > SETTLE_EPSILON {
            let tau = if target > self.scale {
                GROW_TAU_SECONDS
            } else {
                SHRINK_TAU_SECONDS
            };
            let blend = 1.0 - (-dt / tau).exp();
            self.scale += (target - self.scale) * blend;
        }
        if (self.scale - target).abs() <= SETTLE_EPSILON {
            self.scale = target;
        }
        if self.scale <= 1.0 && target <= 1.0 {
            self.last_shake_at = None;
            self.last_step_at = None;
        }
        self.scale
    }

    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// Whether the compositor owns the cursor image for magnification.
    pub fn engaged(&self) -> bool {
        self.scale > 1.0 || self.last_shake_at.is_some()
    }

    /// When the next animation step (or the end of the hold) is due.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let at = self.last_shake_at?;
        // Anchored on the last presented step, never on `now`: a deadline
        // derived from `now` is always in the future, so the animation would
        // only advance when pointer motion happened to request a frame.
        let next_step = self.last_step_at.map_or(now, |step| step + ANIMATION_STEP);
        let target = self.target(now);
        if (self.scale - target).abs() > SETTLE_EPSILON {
            return Some(next_step);
        }
        if target > 1.0 {
            // Holding at full size: wake when the hold expires.
            return Some(at + HOLD_AFTER_SHAKE + Duration::from_millis(1));
        }
        // Settled back at 1x: one more step clears the engagement.
        Some(next_step)
    }

    pub fn is_due(&self, now: Instant) -> bool {
        self.next_deadline(now)
            .is_some_and(|deadline| deadline <= now)
    }
}

/// Scales a cursor to `scale` times its base size, using `source` (a larger
/// frame of the same cursor) for the pixels when given. The hotspot follows
/// the base image so the tip stays exactly under the pointer.
pub fn magnify_cursor_image(
    base: &CompositorCursorImage,
    source: Option<&CompositorCursorImage>,
    scale: f64,
    max_extent: u32,
) -> Option<CompositorCursorImage> {
    let max_extent = max_extent.max(1);
    let fit = f64::from(max_extent) / f64::from(base.width.max(base.height));
    let scale = scale.min(fit);
    let width = ((f64::from(base.width) * scale).round() as u32).clamp(1, max_extent);
    let height = ((f64::from(base.height) * scale).round() as u32).clamp(1, max_extent);
    if width == base.width && height == base.height {
        return None;
    }
    // A larger frame of the same cursor gives sharper pixels and a more
    // precise hotspot; its proportions must match the base frame.
    let source = source
        .filter(|source| {
            let rx = f64::from(source.width) / f64::from(base.width);
            let ry = f64::from(source.height) / f64::from(base.height);
            (rx - ry).abs() <= 0.02 * rx.max(ry)
        })
        .unwrap_or(base);
    let pixels = resample_premultiplied_argb(
        &source.pixels_argb8888,
        source.width,
        source.height,
        width,
        height,
    );
    let sx = f64::from(width) / f64::from(source.width);
    let sy = f64::from(height) / f64::from(source.height);
    let hotspot_x = (f64::from(source.hotspot_x) * sx).round() as i32;
    let hotspot_y = (f64::from(source.hotspot_y) * sy).round() as i32;
    let hotspot_x = hotspot_x.clamp(0, width as i32 - 1);
    let hotspot_y = hotspot_y.clamp(0, height as i32 - 1);
    let mut image =
        CompositorCursorImage::from_argb8888(pixels, width, height, hotspot_x, hotspot_y).ok()?;
    image.requested_size = base.requested_size;
    image.theme = base.theme.clone();
    image.source = base.source.clone();
    Some(image)
}

/// Separable tent-filter resample of premultiplied ARGB8888. The filter
/// widens with the reduction ratio, so downscaling averages area instead of
/// aliasing and upscaling is bilinear.
pub fn resample_premultiplied_argb(
    pixels: &[u32],
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
) -> Vec<u32> {
    let (sw, sh) = (src_width as usize, src_height as usize);
    let (dw, dh) = (dst_width as usize, dst_height as usize);
    // Horizontal pass into float RGBA rows.
    let x_weights = filter_weights(sw, dw);
    let mut horizontal = vec![[0.0_f32; 4]; dw * sh];
    for y in 0..sh {
        let row = &pixels[y * sw..(y + 1) * sw];
        for (x, taps) in x_weights.iter().enumerate() {
            let mut acc = [0.0_f32; 4];
            for &(index, weight) in taps {
                let channels = unpack(row[index]);
                for c in 0..4 {
                    acc[c] += channels[c] * weight;
                }
            }
            horizontal[y * dw + x] = acc;
        }
    }
    let y_weights = filter_weights(sh, dh);
    let mut out = vec![0_u32; dw * dh];
    for (y, taps) in y_weights.iter().enumerate() {
        for x in 0..dw {
            let mut acc = [0.0_f32; 4];
            for &(index, weight) in taps {
                let channels = horizontal[index * dw + x];
                for c in 0..4 {
                    acc[c] += channels[c] * weight;
                }
            }
            out[y * dw + x] = pack(acc);
        }
    }
    out
}

fn filter_weights(src: usize, dst: usize) -> Vec<Vec<(usize, f32)>> {
    let ratio = src as f64 / dst as f64;
    let support = ratio.max(1.0);
    (0..dst)
        .map(|d| {
            let center = (d as f64 + 0.5) * ratio;
            let first = ((center - support).floor().max(0.0)) as usize;
            let last = ((center + support).ceil() as usize).min(src);
            let mut taps = Vec::with_capacity(last.saturating_sub(first));
            let mut total = 0.0;
            for s in first..last {
                let distance = ((s as f64 + 0.5) - center).abs() / support;
                let weight = (1.0 - distance).max(0.0);
                if weight > 0.0 {
                    taps.push((s, weight));
                    total += weight;
                }
            }
            if taps.is_empty() {
                let nearest = (center.floor() as usize).min(src - 1);
                return vec![(nearest, 1.0)];
            }
            taps.into_iter()
                .map(|(s, w)| (s, (w / total) as f32))
                .collect()
        })
        .collect()
}

fn unpack(pixel: u32) -> [f32; 4] {
    [
        ((pixel >> 24) & 0xff) as f32,
        ((pixel >> 16) & 0xff) as f32,
        ((pixel >> 8) & 0xff) as f32,
        (pixel & 0xff) as f32,
    ]
}

fn pack(channels: [f32; 4]) -> u32 {
    let alpha = channels[0].round().clamp(0.0, 255.0);
    // Premultiplied color can never exceed alpha.
    let channel = |value: f32| value.round().clamp(0.0, alpha) as u32;
    ((alpha as u32) << 24)
        | (channel(channels[1]) << 16)
        | (channel(channels[2]) << 8)
        | channel(channels[3])
}

/// Caches the magnified frame so an unchanged pixel size reuses the same
/// `Arc` (no cursor plane re-upload) and the large source frame per file.
#[derive(Debug, Default)]
pub struct MagnifiedCursorCache {
    last: Option<(Arc<CompositorCursorImage>, u32, Arc<CompositorCursorImage>)>,
    source: Option<(std::path::PathBuf, u32, Option<Arc<CompositorCursorImage>>)>,
}

impl MagnifiedCursorCache {
    pub fn magnified(
        &mut self,
        base: Arc<CompositorCursorImage>,
        scale: f64,
        max_extent: u32,
    ) -> Arc<CompositorCursorImage> {
        if scale <= 1.0 {
            return base;
        }
        let key_width = (f64::from(base.width) * scale).round() as u32;
        if let Some((cached_base, width, image)) = &self.last
            && Arc::ptr_eq(cached_base, &base)
            && *width == key_width
        {
            return image.clone();
        }
        let wanted =
            (f64::from(base.requested_size.max(base.width)) * MAX_MAGNIFICATION).round() as u32;
        let source = if base.is_animated() {
            None
        } else {
            self.large_source(&base, wanted)
        };
        let Some(image) = magnify_cursor_image(&base, source.as_deref(), scale, max_extent) else {
            return base;
        };
        let image = Arc::new(image);
        self.last = Some((base, key_width, image.clone()));
        image
    }

    fn large_source(
        &mut self,
        base: &CompositorCursorImage,
        wanted: u32,
    ) -> Option<Arc<CompositorCursorImage>> {
        let path = base.source.as_ref()?;
        if let Some((cached_path, cached_wanted, image)) = &self.source
            && cached_path == path
            && *cached_wanted == wanted
        {
            return image.clone();
        }
        let image =
            crate::cursor_theme::load_largest_static_frame(path, base, wanted).map(Arc::new);
        self.source = Some((path.clone(), wanted, image.clone()));
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_shake(detector: &mut ShakeDetector, start: Instant, strokes: usize) -> bool {
        let mut shaken = false;
        for stroke in 0..strokes {
            for step in 0..8 {
                let progress = step as f64 * 25.0;
                let x = if stroke % 2 == 0 {
                    progress
                } else {
                    200.0 - progress
                };
                let at = start + Duration::from_millis((stroke * 8 + step) as u64 * 8);
                shaken |= detector.update(x, 300.0 + (step % 2) as f64, at);
            }
        }
        shaken
    }

    #[test]
    fn back_and_forth_motion_is_a_shake() {
        let mut detector = ShakeDetector::default();
        assert!(feed_shake(&mut detector, Instant::now(), 8));
    }

    #[test]
    fn straight_motion_is_not_a_shake() {
        let mut detector = ShakeDetector::default();
        let start = Instant::now();
        let shaken = (0..100).any(|step| {
            detector.update(
                f64::from(step) * 10.0,
                f64::from(step) * 3.0,
                start + Duration::from_millis(step as u64 * 5),
            )
        });
        assert!(!shaken);
    }

    #[test]
    fn small_jitter_is_not_a_shake() {
        let mut detector = ShakeDetector::default();
        let start = Instant::now();
        let shaken = (0..100).any(|step| {
            let x = if step % 2 == 0 { 0.0 } else { 20.0 };
            detector.update(x, 0.0, start + Duration::from_millis(step as u64 * 5))
        });
        assert!(!shaken);
    }

    #[test]
    fn magnifier_grows_holds_and_returns_to_normal() {
        let mut magnifier = CursorMagnifier {
            enabled: true,
            ..CursorMagnifier::default()
        };
        let start = Instant::now();
        let mut now = start;
        for stroke in 0..8 {
            for step in 0..8 {
                let progress = step as f64 * 25.0;
                let x = if stroke % 2 == 0 {
                    progress
                } else {
                    200.0 - progress
                };
                now += Duration::from_millis(8);
                magnifier.note_motion(x, 0.0, now);
                magnifier.advance(now);
            }
        }
        assert!(magnifier.engaged());
        for _ in 0..60 {
            now += Duration::from_millis(6);
            magnifier.advance(now);
        }
        assert!(magnifier.scale() > MAX_MAGNIFICATION - 0.05);
        now += HOLD_AFTER_SHAKE;
        for _ in 0..200 {
            now += Duration::from_millis(6);
            magnifier.advance(now);
        }
        assert_eq!(magnifier.scale(), 1.0);
        assert!(!magnifier.engaged());
        assert_eq!(magnifier.next_deadline(now), None);
    }

    #[test]
    fn still_pointer_shrinks_on_its_own_deadlines() {
        let mut magnifier = CursorMagnifier {
            enabled: true,
            ..CursorMagnifier::default()
        };
        let mut now = Instant::now();
        for stroke in 0..8 {
            for step in 0..8 {
                let progress = step as f64 * 25.0;
                let x = if stroke % 2 == 0 {
                    progress
                } else {
                    200.0 - progress
                };
                now += Duration::from_millis(8);
                magnifier.note_motion(x, 0.0, now);
                magnifier.advance(now);
            }
        }
        // No more motion: only the magnifier's own deadlines drive frames,
        // the way the runtime wakes and presents for it.
        let mut frames = 0;
        for _ in 0..2000 {
            let Some(deadline) = magnifier.next_deadline(now) else {
                break;
            };
            now = now.max(deadline);
            assert!(magnifier.is_due(now));
            magnifier.advance(now);
            frames += 1;
        }
        assert_eq!(magnifier.scale(), 1.0);
        assert!(!magnifier.engaged());
        assert!(frames > 10, "shrink should animate over several frames");
    }

    #[test]
    fn magnified_image_scales_hotspot_and_respects_extent() {
        let base =
            CompositorCursorImage::from_argb8888(vec![0xff00_0000; 24 * 24], 24, 24, 4, 2).unwrap();
        let image = magnify_cursor_image(&base, None, 3.0, 256).unwrap();
        assert_eq!((image.width, image.height), (72, 72));
        assert_eq!((image.hotspot_x, image.hotspot_y), (12, 6));
        let capped = magnify_cursor_image(&base, None, 3.0, 64).unwrap();
        assert_eq!((capped.width, capped.height), (64, 64));
        assert!(magnify_cursor_image(&base, None, 1.0, 256).is_none());
    }

    #[test]
    fn resample_keeps_opaque_and_transparent_regions() {
        let mut pixels = vec![0_u32; 8 * 8];
        for y in 0..8 {
            for x in 0..4 {
                pixels[y * 8 + x] = 0xff20_4060;
            }
        }
        let out = resample_premultiplied_argb(&pixels, 8, 8, 24, 24);
        assert_eq!(out[0], 0xff20_4060);
        assert_eq!(out[23], 0);
        let down = resample_premultiplied_argb(&out, 24, 24, 8, 8);
        assert_eq!(down[0], 0xff20_4060);
        assert_eq!(down[7], 0);
    }
}
