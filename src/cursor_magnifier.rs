//! Shake-to-find cursor magnification (KWin "Shake Cursor", macOS "shake
//! mouse pointer to locate").
//!
//! [`ShakeDetector`] watches the pointer path: a shake is a path much longer
//! than the box it stays in during a short window. Like macOS, the cursor
//! does not jump to its full size: every shaking sample adds "shake energy"
//! in proportion to the distance travelled, and the target size follows that
//! energy, so the cursor keeps growing while the shake goes on. Once the
//! shake stops the energy drains after a short hold and the cursor shrinks.
//!
//! The drawn scale follows the target through a critically damped spring,
//! integrated in closed form: it starts and lands with zero velocity, never
//! overshoots, and retargets smoothly while the user is still shaking.
//!
//! [`magnify_cursor_image`] resamples the theme image around the hotspot:
//! the hotspot always lands on an exact destination pixel corner, so the tip
//! stays perfectly still while the body grows. The pixels come from the
//! largest frame of the same XCursor file when one is available, so a big
//! cursor stays sharp instead of being a blurry upscale of the 24 px frame.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::cursor_theme::CompositorCursorImage;

/// User-tunable shake behaviour, stored with the animation configuration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ShakeCursorSettings {
    pub enabled: bool,
    /// Largest cursor scale reached while shaking.
    pub max_scale: f64,
    /// 0..=1: how far toward `max_scale` a shake jumps when first recognised.
    pub initial_growth: f64,
    /// Multiplier on the grow and shrink animation.
    pub animation_speed: f64,
    /// How long the cursor keeps its size after the shake stops.
    pub hold_ms: u32,
    /// Above 1 a gentler shake is enough.
    pub sensitivity: f64,
}

impl Default for ShakeCursorSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_scale: 4.0,
            initial_growth: 0.6,
            animation_speed: 1.0,
            hold_ms: 2000,
            sensitivity: 1.0,
        }
    }
}

impl ShakeCursorSettings {
    pub fn is_valid(&self) -> bool {
        (1.5..=8.0).contains(&self.max_scale)
            && (0.0..=1.0).contains(&self.initial_growth)
            && (0.5..=2.0).contains(&self.animation_speed)
            && (200..=5000).contains(&self.hold_ms)
            && (0.5..=2.0).contains(&self.sensitivity)
    }

    fn hold(&self) -> Duration {
        Duration::from_millis(u64::from(self.hold_ms))
    }

    /// The shake energy whose eased size is `initial_growth`.
    fn onset_energy(&self) -> f64 {
        1.0 - (1.0 - self.initial_growth.clamp(0.0, 1.0)).sqrt()
    }
}

/// Motion older than this no longer counts toward the shake factor.
const SHAKE_WINDOW: Duration = Duration::from_millis(600);
/// Path length over bounding-box diagonal needed to call the motion a shake.
const SHAKE_SENSITIVITY: f64 = 4.0;
/// Bounding-box diagonal below which jitter is not a shake (logical px).
const MIN_SHAKE_DIAGONAL: f64 = 100.0;
/// Shaking path (logical px) that takes the cursor from its onset size to
/// full size; a brisk shake covers it in roughly a third of a second.
const FULL_SHAKE_DISTANCE: f64 = 1100.0;
/// Spring stiffness (rad/s) while growing and while shrinking; critically
/// damped, these settle in about 6.6 / omega seconds (~0.41 s growing,
/// ~0.53 s shrinking) at animation speed 1. Softer than KWin's 200 ms
/// InOutCubic on purpose.
const GROW_OMEGA: f64 = 16.0;
const SHRINK_OMEGA: f64 = 12.5;
/// Below these the spring counts as settled and snaps to its target.
const SETTLE_DISTANCE: f64 = 0.002;
const SETTLE_VELOCITY: f64 = 0.02;
/// Wake cadence while the scale animates; presentation paces the real frames.
const ANIMATION_STEP: Duration = Duration::from_millis(4);
/// Cached magnified frames are keyed on the scale in 1/256 steps.
const SCALE_KEY_STEPS: f64 = 256.0;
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
    sensitivity: Option<f64>,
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
        for (a, b) in self.history.iter().zip(self.history.iter().skip(1)) {
            distance += (b.x - a.x).hypot(b.y - a.y);
            left = left.min(b.x);
            right = right.max(b.x);
            top = top.min(b.y);
            bottom = bottom.max(b.y);
        }
        let diagonal = (right - left).hypot(bottom - top);
        diagonal >= MIN_SHAKE_DIAGONAL
            && distance / diagonal > SHAKE_SENSITIVITY / self.sensitivity.unwrap_or(1.0)
    }
}

fn same_direction(a: f64, b: f64) -> bool {
    (a >= 0.0 && b >= 0.0) || (a <= 0.0 && b <= 0.0)
}

/// Pointer-driven magnification state.
#[derive(Debug)]
pub struct CursorMagnifier {
    /// False when `TYPHON_SHAKE_CURSOR=0` overrides the settings.
    enabled: bool,
    settings: ShakeCursorSettings,
    detector: ShakeDetector,
    last_position: Option<(f64, f64)>,
    /// 0..=1; how far the shake has pushed the cursor toward full size.
    energy: f64,
    last_shake_at: Option<Instant>,
    scale: f64,
    velocity: f64,
    last_step_at: Option<Instant>,
}

impl Default for CursorMagnifier {
    fn default() -> Self {
        Self {
            enabled: std::env::var("TYPHON_SHAKE_CURSOR").map_or(true, |value| value != "0"),
            settings: ShakeCursorSettings::default(),
            detector: ShakeDetector::default(),
            last_position: None,
            energy: 0.0,
            last_shake_at: None,
            scale: 1.0,
            velocity: 0.0,
            last_step_at: None,
        }
    }
}

impl CursorMagnifier {
    /// Applies the user's settings; cheap enough to call per motion sample. A
    /// cursor already grown finishes its hold and shrinks as usual.
    pub fn apply_settings(&mut self, settings: ShakeCursorSettings) {
        if self.settings == settings {
            return;
        }
        self.settings = settings;
        self.detector.sensitivity = Some(settings.sensitivity);
        if !settings.enabled {
            self.interrupt();
        }
    }

    pub fn max_scale(&self) -> f64 {
        self.settings.max_scale
    }

    /// Feeds a pointer motion sample in logical layout coordinates. Returns
    /// whether the magnifier needs a frame.
    pub fn note_motion(&mut self, x: f64, y: f64, now: Instant) -> bool {
        let step = self
            .last_position
            .map_or(0.0, |(last_x, last_y)| (x - last_x).hypot(y - last_y));
        self.last_position = Some((x, y));
        if !self.enabled || !self.settings.enabled || !self.detector.update(x, y, now) {
            return false;
        }
        if !self.holding(now) {
            // A new shake: start from a visible size, keeping any energy a
            // shrinking cursor still has.
            self.energy = self.energy.max(self.settings.onset_energy());
        }
        self.energy = (self.energy + step / FULL_SHAKE_DISTANCE).min(1.0);
        if self.last_step_at.is_none() {
            self.last_step_at = Some(now);
        }
        self.last_shake_at = Some(now);
        true
    }

    /// Relinquish the cursor immediately when its owner changes or a drag/lock
    /// starts. Do not resume a stale hold when the pointer returns.
    pub fn interrupt(&mut self) {
        self.detector.reset();
        self.last_position = None;
        self.energy = 0.0;
        self.last_shake_at = None;
        self.scale = 1.0;
        self.velocity = 0.0;
        self.last_step_at = None;
    }

    /// Stops detecting new shakes (a button is held) without touching a cursor
    /// that is already grown: a click must not shrink it. It keeps its hold
    /// and shrinks on its own deadline.
    pub fn pause_detection(&mut self) {
        self.detector.reset();
        self.last_position = None;
    }

    fn holding(&self, now: Instant) -> bool {
        self.last_shake_at
            .is_some_and(|at| now.saturating_duration_since(at) <= self.settings.hold())
    }

    fn target(&self, now: Instant) -> f64 {
        if self.holding(now) {
            // Ease-out on the energy: the first strokes count the most.
            let energy = self.energy.clamp(0.0, 1.0);
            let eased = 1.0 - (1.0 - energy) * (1.0 - energy);
            1.0 + (self.settings.max_scale - 1.0) * eased
        } else {
            1.0
        }
    }

    fn settled(&self, target: f64) -> bool {
        (self.scale - target).abs() <= SETTLE_DISTANCE && self.velocity.abs() <= SETTLE_VELOCITY
    }

    /// Advances the animation to `now` and returns the scale to draw.
    pub fn advance(&mut self, now: Instant) -> f64 {
        if !self.holding(now) {
            self.energy = 0.0;
        }
        let target = self.target(now);
        let dt = self
            .last_step_at
            .map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f64())
            .min(0.1);
        self.last_step_at = Some(now);
        if !self.settled(target) {
            let omega = self.settings.animation_speed
                * if target >= self.scale {
                    GROW_OMEGA
                } else {
                    SHRINK_OMEGA
                };
            // Critically damped spring toward `target`, exact for constant
            // target: x(t) = target + (c1 + c2 t) e^(-omega t).
            let c1 = self.scale - target;
            let c2 = self.velocity + omega * c1;
            let decay = (-omega * dt).exp();
            self.scale = target + (c1 + c2 * dt) * decay;
            self.velocity = (c2 - omega * (c1 + c2 * dt)) * decay;
        }
        if self.settled(target) {
            self.scale = target;
            self.velocity = 0.0;
        }
        // A spring from rest never undershoots its target, but keep the
        // cursor from ever drawing below its own size.
        self.scale = self.scale.max(1.0);
        if self.scale <= 1.0 && target <= 1.0 && self.velocity == 0.0 {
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
        if !self.settled(target) {
            return Some(next_step);
        }
        if target > 1.0 {
            // Holding at size: wake when the hold expires.
            return Some(at + self.settings.hold() + Duration::from_millis(1));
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
/// frame of the same cursor) for the pixels when given.
///
/// The scaling is anchored at the hotspot: the hotspot maps to an integer
/// destination pixel corner and every other pixel is sampled relative to it,
/// so successive frames of a size animation keep the tip exactly still.
pub fn magnify_cursor_image(
    base: &CompositorCursorImage,
    source: Option<&CompositorCursorImage>,
    scale: f64,
    max_extent: u32,
) -> Option<CompositorCursorImage> {
    if scale <= 1.0 {
        return None;
    }
    let max_extent = max_extent.max(1);
    // A larger frame of the same cursor gives sharper pixels and a more
    // precise hotspot; its proportions must match the base frame.
    let source = source
        .filter(|source| {
            let rx = f64::from(source.width) / f64::from(base.width);
            let ry = f64::from(source.height) / f64::from(base.height);
            (rx - ry).abs() <= 0.02 * rx.max(ry)
        })
        .unwrap_or(base);
    // Destination pixels per source pixel.
    let mut k = scale * f64::from(base.width) / f64::from(source.width);
    let mut layout = AnchoredLayout::new(source, k);
    for _ in 0..4 {
        let largest = layout.width.max(layout.height);
        if largest <= max_extent {
            break;
        }
        k *= f64::from(max_extent) / f64::from(largest) * 0.999;
        layout = AnchoredLayout::new(source, k);
    }
    let width = layout.width.min(max_extent);
    let height = layout.height.min(max_extent);
    let pixels = resample_anchored(
        &source.pixels_argb8888,
        (source.width, source.height),
        (f64::from(source.hotspot_x), f64::from(source.hotspot_y)),
        (width, height),
        (f64::from(layout.hotspot_x), f64::from(layout.hotspot_y)),
        k,
    );
    let hotspot_x = (layout.hotspot_x as i32).clamp(0, width as i32 - 1);
    let hotspot_y = (layout.hotspot_y as i32).clamp(0, height as i32 - 1);
    let mut image =
        CompositorCursorImage::from_argb8888(pixels, width, height, hotspot_x, hotspot_y).ok()?;
    image.requested_size = base.requested_size;
    image.theme = base.theme.clone();
    image.source = base.source.clone();
    Some(image)
}

/// Destination size and hotspot for a source scaled by `k` around its
/// hotspot: just enough pixels to hold the scaled image on both sides.
struct AnchoredLayout {
    width: u32,
    height: u32,
    hotspot_x: u32,
    hotspot_y: u32,
}

impl AnchoredLayout {
    fn new(source: &CompositorCursorImage, k: f64) -> Self {
        let axis = |hotspot: i32, extent: u32| {
            let before = f64::from(hotspot) * k;
            let after = f64::from(extent as i32 - hotspot) * k;
            let anchor = (before - 1e-6).ceil().max(0.0);
            let total = (anchor + after - 1e-6).ceil().max(anchor + 1.0);
            (anchor as u32, total as u32)
        };
        let (hotspot_x, width) = axis(source.hotspot_x, source.width);
        let (hotspot_y, height) = axis(source.hotspot_y, source.height);
        Self {
            width,
            height,
            hotspot_x,
            hotspot_y,
        }
    }
}

/// Separable tent-filter resample of premultiplied ARGB8888 with an explicit
/// mapping: destination coordinate `d` samples source coordinate
/// `(d - dst_anchor) / k + src_anchor`. The filter widens with the reduction
/// ratio, so downscaling averages area and upscaling is bilinear; samples
/// falling outside the source are transparent.
fn resample_anchored(
    pixels: &[u32],
    (src_width, src_height): (u32, u32),
    (src_anchor_x, src_anchor_y): (f64, f64),
    (dst_width, dst_height): (u32, u32),
    (dst_anchor_x, dst_anchor_y): (f64, f64),
    k: f64,
) -> Vec<u32> {
    let (sw, sh) = (src_width as usize, src_height as usize);
    let (dw, dh) = (dst_width as usize, dst_height as usize);
    let x_weights = anchored_weights(sw, dw, k, dst_anchor_x, src_anchor_x);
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
    let y_weights = anchored_weights(sh, dh, k, dst_anchor_y, src_anchor_y);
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

/// Resample without an anchor: the whole source stretched onto the whole
/// destination.
pub fn resample_premultiplied_argb(
    pixels: &[u32],
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
) -> Vec<u32> {
    let (sw, sh) = (src_width as usize, src_height as usize);
    let (dw, dh) = (dst_width as usize, dst_height as usize);
    let x_weights = anchored_weights(sw, dw, dw as f64 / sw as f64, 0.0, 0.0);
    let y_weights = anchored_weights(sh, dh, dh as f64 / sh as f64, 0.0, 0.0);
    let mut horizontal = vec![[0.0_f32; 4]; dw * sh];
    for y in 0..sh {
        for (x, taps) in x_weights.iter().enumerate() {
            let mut acc = [0.0_f32; 4];
            for &(index, weight) in taps {
                let channels = unpack(pixels[y * sw + index]);
                for c in 0..4 {
                    acc[c] += channels[c] * weight;
                }
            }
            horizontal[y * dw + x] = acc;
        }
    }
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

/// Tent-filter taps per destination pixel for the mapping
/// `src = (dst - dst_anchor) / k + src_anchor`. Weights are normalised over
/// the whole kernel, including taps outside the source, so edges fade into
/// transparency instead of smearing the border pixels outward.
fn anchored_weights(
    src: usize,
    dst: usize,
    k: f64,
    dst_anchor: f64,
    src_anchor: f64,
) -> Vec<Vec<(usize, f32)>> {
    let support = (1.0 / k).max(1.0);
    (0..dst)
        .map(|d| {
            let center = (d as f64 + 0.5 - dst_anchor) / k + src_anchor;
            let first = (center - support).floor() as i64;
            let last = (center + support).ceil() as i64;
            let mut taps = Vec::new();
            let mut total = 0.0;
            for s in first..=last {
                let distance = ((s as f64 + 0.5) - center).abs() / support;
                let weight = 1.0 - distance;
                if weight <= 0.0 {
                    continue;
                }
                total += weight;
                if s >= 0 && (s as usize) < src {
                    taps.push((s as usize, weight));
                }
            }
            if total <= 0.0 {
                return Vec::new();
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

/// Caches the magnified frame so an unchanged scale reuses the same `Arc`
/// (no cursor plane re-upload) and the large source frame per file.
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
        max_scale: f64,
    ) -> Arc<CompositorCursorImage> {
        let key = (scale * SCALE_KEY_STEPS).round() as u32;
        if key <= SCALE_KEY_STEPS as u32 {
            return base;
        }
        if let Some((cached_base, cached_key, image)) = &self.last
            && Arc::ptr_eq(cached_base, &base)
            && *cached_key == key
        {
            return image.clone();
        }
        let wanted = (f64::from(base.requested_size.max(base.width)) * max_scale).round() as u32;
        let source = if base.is_animated() {
            None
        } else {
            self.large_source(&base, wanted)
        };
        let quantized = f64::from(key) / SCALE_KEY_STEPS;
        let Some(image) = magnify_cursor_image(&base, source.as_deref(), quantized, max_extent)
        else {
            return base;
        };
        let image = Arc::new(image);
        self.last = Some((base, key, image.clone()));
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

    /// Shakes `strokes` times (175 px each, 8 ms samples), advancing the
    /// animation like presentation does; returns the largest scale drawn.
    fn shake(magnifier: &mut CursorMagnifier, now: &mut Instant, strokes: usize) -> f64 {
        let mut largest: f64 = 1.0;
        for stroke in 0..strokes {
            for step in 0..8 {
                let progress = step as f64 * 25.0;
                let x = if stroke % 2 == 0 {
                    progress
                } else {
                    200.0 - progress
                };
                *now += Duration::from_millis(8);
                magnifier.note_motion(x, 0.0, *now);
                largest = largest.max(magnifier.advance(*now));
            }
        }
        largest
    }

    fn enabled_magnifier() -> CursorMagnifier {
        CursorMagnifier {
            enabled: true,
            ..CursorMagnifier::default()
        }
    }

    const MAX_SCALE: f64 = 4.0;

    #[test]
    fn settings_drive_size_and_hold() {
        let mut magnifier = enabled_magnifier();
        magnifier.apply_settings(ShakeCursorSettings {
            max_scale: 6.0,
            initial_growth: 1.0,
            hold_ms: 3000,
            ..ShakeCursorSettings::default()
        });
        let mut now = Instant::now();
        shake(&mut magnifier, &mut now, 10);
        // Still held at full size just before the hold ends, shrunk after it.
        let mut held = 1.0;
        for _ in 0..250 {
            now += Duration::from_millis(10);
            held = magnifier.advance(now);
        }
        assert!(held > 5.9, "held {held}");
        for _ in 0..200 {
            now += Duration::from_millis(10);
            magnifier.advance(now);
        }
        assert!(!magnifier.engaged());
    }

    #[test]
    fn pausing_detection_keeps_a_grown_cursor_for_clicks() {
        let mut magnifier = enabled_magnifier();
        let mut now = Instant::now();
        let grown = shake(&mut magnifier, &mut now, 10);
        assert!(grown > 1.0);
        magnifier.pause_detection();
        assert!(magnifier.engaged());
        assert!(magnifier.advance(now) >= grown - 0.01);
        assert!(!magnifier.note_motion(300.0, 100.0, now));
        assert!(magnifier.engaged());
    }

    #[test]
    fn interruption_relinquishes_active_magnification_immediately() {
        let mut magnifier = enabled_magnifier();
        let mut now = Instant::now();
        assert!(shake(&mut magnifier, &mut now, 10) > 1.0);
        assert!(magnifier.engaged());
        magnifier.interrupt();
        assert!(!magnifier.engaged());
        assert_eq!(magnifier.advance(now), 1.0);
        assert!(!magnifier.note_motion(300.0, 100.0, now));
        assert_eq!(magnifier.advance(now), 1.0);
        assert!(magnifier.next_deadline(now).is_none());
    }

    #[test]
    fn disabled_settings_ignore_shakes() {
        let mut magnifier = enabled_magnifier();
        magnifier.apply_settings(ShakeCursorSettings {
            enabled: false,
            ..ShakeCursorSettings::default()
        });
        let mut now = Instant::now();
        shake(&mut magnifier, &mut now, 10);
        assert!(!magnifier.engaged());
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
    fn longer_shakes_grow_the_cursor_further() {
        let mut short = enabled_magnifier();
        let mut long = enabled_magnifier();
        let (mut now_short, mut now_long) = (Instant::now(), Instant::now());
        let short_peak = shake(&mut short, &mut now_short, 6);
        let long_peak = shake(&mut long, &mut now_long, 14);
        assert!(short.engaged() && long.engaged());
        assert!(short_peak > 1.2, "a shake must visibly grow the cursor");
        assert!(long_peak > short_peak + 0.3, "{long_peak} vs {short_peak}");
        assert!(long_peak > MAX_SCALE - 0.25);
        assert!(long_peak <= MAX_SCALE + 1e-9);
    }

    #[test]
    fn growth_starts_and_ends_without_a_jump() {
        let mut magnifier = enabled_magnifier();
        let mut now = Instant::now();
        let mut previous = 1.0;
        let mut largest_step: f64 = 0.0;
        for stroke in 0..14 {
            for step in 0..8 {
                let progress = step as f64 * 25.0;
                let x = if stroke % 2 == 0 {
                    progress
                } else {
                    200.0 - progress
                };
                now += Duration::from_millis(6);
                magnifier.note_motion(x, 0.0, now);
                let scale = magnifier.advance(now);
                largest_step = largest_step.max((scale - previous).abs());
                previous = scale;
            }
        }
        // At 6 ms frames the spring never moves the size abruptly.
        assert!(largest_step < 0.17, "largest per-frame step {largest_step}");
    }

    #[test]
    fn still_pointer_shrinks_on_its_own_deadlines() {
        let mut magnifier = enabled_magnifier();
        let mut now = Instant::now();
        shake(&mut magnifier, &mut now, 10);
        // No more motion: only the magnifier's own deadlines drive frames,
        // the way the runtime wakes and presents for it.
        let mut frames = 0;
        let mut previous = magnifier.scale();
        let mut shrinking = false;
        for _ in 0..2000 {
            let Some(deadline) = magnifier.next_deadline(now) else {
                break;
            };
            now = now.max(deadline);
            assert!(magnifier.is_due(now));
            let scale = magnifier.advance(now);
            // The spring may still finish growing during the hold; once the
            // shrink starts it must go down monotonically, without a bounce.
            if shrinking {
                assert!(scale <= previous + 1e-9, "shrink must not bounce");
            }
            shrinking |= scale < previous;
            previous = scale;
            frames += 1;
        }
        assert_eq!(magnifier.scale(), 1.0);
        assert!(!magnifier.engaged());
        assert_eq!(magnifier.next_deadline(now), None);
        assert!(frames > 30, "shrink should animate over many frames");
    }

    #[test]
    fn magnified_image_scales_hotspot_and_respects_extent() {
        let base =
            CompositorCursorImage::from_argb8888(vec![0xff00_0000; 24 * 24], 24, 24, 4, 2).unwrap();
        let image = magnify_cursor_image(&base, None, 3.0, 256).unwrap();
        assert_eq!((image.width, image.height), (72, 72));
        assert_eq!((image.hotspot_x, image.hotspot_y), (12, 6));
        let capped = magnify_cursor_image(&base, None, 3.0, 64).unwrap();
        assert!(capped.width <= 64 && capped.height <= 64);
        assert!(capped.width >= 62);
        assert!(magnify_cursor_image(&base, None, 1.0, 256).is_none());
    }

    #[test]
    fn tip_stays_on_the_hotspot_at_every_scale() {
        // Only the hotspot pixel and the pixels right/below it are opaque,
        // like an arrow tip at (4, 2).
        let mut pixels = vec![0_u32; 24 * 24];
        for y in 2..24 {
            for x in 4..24 {
                pixels[y * 24 + x] = 0xffff_ffff;
            }
        }
        let base = CompositorCursorImage::from_argb8888(pixels, 24, 24, 4, 2).unwrap();
        for step in 1..=80 {
            let scale = 1.0 + f64::from(step) * 0.025;
            let image = magnify_cursor_image(&base, None, scale, 256).unwrap();
            let (hx, hy) = (image.hotspot_x as u32, image.hotspot_y as u32);
            let at = |x: u32, y: u32| image.pixels_argb8888[(y * image.width + x) as usize] >> 24;
            assert!(at(hx + 1, hy + 1) > 200, "scale {scale}: tip moved");
            assert!(
                at(hx - 1, hy - 1) < 60,
                "scale {scale}: content left of tip"
            );
        }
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
        assert_eq!(out[24 + 1], 0xff20_4060);
        assert_eq!(out[24 + 23], 0);
        let down = resample_premultiplied_argb(&out, 24, 24, 8, 8);
        assert_eq!(down[8 + 1], 0xff20_4060);
        assert_eq!(down[8 + 7], 0);
    }
}
