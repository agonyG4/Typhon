//! Display white point via the CRTC color transformation matrix (CTM).
//!
//! The compositor never touches `CTM` until a white point is requested, so
//! outputs keep whatever the driver programmed until then. Once managed, every
//! presentation request carries the current blob ID (0 = no transform).

use std::sync::atomic::{AtomicU64, Ordering};

use super::BlobId;

/// `u64::MAX` = unmanaged; otherwise the CTM blob ID to program (0 = none).
static MANAGED_CRTC_CTM: AtomicU64 = AtomicU64::new(u64::MAX);
// The native reactor is the sole color-state publisher. Odd revisions
// indicate publication in progress; even revisions qualify cache evidence.
static MANAGED_CRTC_CTM_REVISION: AtomicU64 = AtomicU64::new(0);

pub fn managed_crtc_ctm_revision() -> Option<u64> {
    let revision = MANAGED_CRTC_CTM_REVISION.load(Ordering::Acquire);
    (revision & 1 == 0).then_some(revision)
}

/// The CTM value presentation requests must carry, or `None` while the
/// compositor has never managed the white point.
pub fn managed_crtc_ctm() -> Option<u64> {
    match MANAGED_CRTC_CTM.load(Ordering::Acquire) {
        u64::MAX => None,
        blob => Some(blob),
    }
}

/// Publish the CTM blob for every following presentation (`None` = identity).
pub fn set_managed_crtc_ctm(blob: Option<BlobId>) {
    MANAGED_CRTC_CTM_REVISION.fetch_add(1, Ordering::AcqRel);
    MANAGED_CRTC_CTM.store(
        blob.map_or(0, |blob| u64::from(blob.get())),
        Ordering::Release,
    );
    MANAGED_CRTC_CTM_REVISION.fetch_add(1, Ordering::Release);
}

/// Revoke the compositor's managed CTM authority after a successful
/// terminal restore. Distinct from publishing explicit identity (zero).
pub fn clear_managed_crtc_ctm() {
    MANAGED_CRTC_CTM_REVISION.fetch_add(1, Ordering::AcqRel);
    MANAGED_CRTC_CTM.store(u64::MAX, Ordering::Release);
    MANAGED_CRTC_CTM_REVISION.fetch_add(1, Ordering::Release);
}

/// CIE 1931 xy of D65, the white point an sRGB panel shows with no transform.
pub const D65_XY: (f64, f64) = (0.3127, 0.3290);

/// Planckian-locus chromaticity (Kim et al. cubic spline, valid 1667 K..25000 K).
fn planckian_xy(t: f64) -> (f64, f64) {
    let (t1, t2, t3) = (1e3 / t, 1e6 / (t * t), 1e9 / (t * t * t));
    let x = if t <= 4000.0 {
        -0.2661239 * t3 - 0.2343589 * t2 + 0.8776956 * t1 + 0.179910
    } else {
        -3.0258469 * t3 + 2.1070379 * t2 + 0.2226347 * t1 + 0.240390
    };
    let (x2, x3) = (x * x, x * x * x);
    let y = if t <= 2222.0 {
        -1.1063814 * x3 - 1.34811020 * x2 + 2.18555832 * x - 0.20219683
    } else if t <= 4000.0 {
        -0.9549476 * x3 - 1.37418593 * x2 + 2.09137015 * x - 0.16748867
    } else {
        3.0817580 * x3 - 5.87338670 * x2 + 3.75112997 * x - 0.37001483
    };
    (x, y)
}

/// CIE D-series daylight-locus chromaticity (valid 4000 K..25000 K).
///
/// Matches `D65_XY` at ~6504 K so dimming from D65 avoids the green drop
/// (magenta tint) of the lower Planckian locus around 6160 K..6500 K.
fn daylight_xy(t: f64) -> (f64, f64) {
    let (t1, t2, t3) = (1e3 / t, 1e6 / (t * t), 1e9 / (t * t * t));
    let x = if t <= 7000.0 {
        -4.6070 * t3 + 2.9678 * t2 + 0.09911 * t1 + 0.244063
    } else {
        -2.0064 * t3 + 1.9018 * t2 + 0.24748 * t1 + 0.237040
    };
    let y = -3.000 * x * x + 2.870 * x - 0.275;
    (x, y)
}

/// Chromaticity for a correlated color temperature (clamped to 1667 K..25000 K).
///
/// Uses the CIE daylight locus at >= 5000 K so 6500 K meets sRGB's D65 white
/// point without a magenta jump, the Planckian locus at <= 4000 K where warm
/// illuminants are defined, and a smoothstep blend between them.
pub fn kelvin_to_xy(kelvin: f64) -> (f64, f64) {
    let t = kelvin.clamp(1667.0, 25000.0);
    if t <= 4000.0 {
        planckian_xy(t)
    } else if t >= 5000.0 {
        daylight_xy(t)
    } else {
        let u = (t - 4000.0) / 1000.0;
        let w = u * u * (3.0 - 2.0 * u);
        let (px, py) = planckian_xy(t);
        let (dx, dy) = daylight_xy(t);
        (px + (dx - px) * w, py + (dy - py) * w)
    }
}

/// McCamy's approximation of the correlated color temperature of `xy`.
pub fn xy_to_kelvin(x: f64, y: f64) -> f64 {
    let n = (x - 0.3320) / (0.1858 - y);
    449.0 * n.powi(3) + 3525.0 * n.powi(2) + 6823.3 * n + 5520.33
}

fn white_rgb(x: f64, y: f64) -> [f64; 3] {
    let (cx, cy, cz) = (x / y, 1.0, (1.0 - x - y) / y);
    [
        3.2404542 * cx - 1.5371385 * cy - 0.4985314 * cz,
        -0.9692660 * cx + 1.8760108 * cy + 0.0415560 * cz,
        0.0556434 * cx - 0.2040259 * cy + 1.0572252 * cz,
    ]
}

/// Per-channel gains that move an sRGB panel's D65 white to `xy`, normalized
/// so the brightest channel stays at 1 (never clips, only dims channels).
pub fn whitepoint_gains(x: f64, y: f64) -> Option<[f64; 3]> {
    if !(0.0..1.0).contains(&x) || !(0.01..1.0).contains(&y) || x + y >= 1.0 {
        return None;
    }
    let target = white_rgb(x, y);
    let reference = white_rgb(D65_XY.0, D65_XY.1);
    let mut gains = [0.0; 3];
    for channel in 0..3 {
        gains[channel] = (target[channel] / reference[channel]).max(0.0);
    }
    let peak = gains.iter().copied().fold(0.0_f64, f64::max);
    (peak > 0.0).then(|| gains.map(|gain| gain / peak))
}

/// Display gamma the CTM works under: with no DEGAMMA_LUT programmed, KMS
/// applies the matrix to encoded pixel values, so a linear-light gain `g`
/// must be programmed as `g^(1/gamma)`. Measured on the user's monitor with
/// the iPhone ambient sensor: raw linear gains asked for 4000 K and read
/// ~3070 K.
pub const DISPLAY_GAMMA: f64 = 2.2;

/// `drm_color_ctm` for linear-light channel gains: 3x3 row-major, S31.32
/// sign-magnitude fixed point, gains pre-encoded for `DISPLAY_GAMMA`.
pub fn ctm_from_gains(gains: [f64; 3]) -> [u64; 9] {
    ctm_from_gains_and_saturation(gains, 1.0)
}

/// BT.709 luma weights. Saturation keeps this luma and scales the chroma.
pub const BT709_LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];

/// Saturation factors the CTM accepts: 0 is grayscale, 1 leaves colors
/// unchanged, 2 doubles chroma (NVIDIA digital vibrance spans the same range).
pub const SATURATION_RANGE: std::ops::RangeInclusive<f64> = 0.0..=2.0;

/// The white-point gains followed by a saturation stage, as one CTM.
///
/// Saturation is the same transform NVIDIA's digital vibrance programs into
/// its head OCSC0 (`nvEvo3PickOCsc0`): convert to BT.709 YCbCr, scale Cb/Cr,
/// convert back. That product is `s * I + (1 - s) * [1 1 1]^T * luma`. Like
/// vibrance, it acts on the encoded values.
pub fn ctm_from_gains_and_saturation(gains: [f64; 3], saturation: f64) -> [u64; 9] {
    let saturation = saturation.clamp(*SATURATION_RANGE.start(), *SATURATION_RANGE.end());
    let encoded = gains.map(|gain| gain.max(0.0).powf(1.0 / DISPLAY_GAMMA));
    let mut matrix = [0u64; 9];
    for row in 0..3 {
        for column in 0..3 {
            let identity = if row == column { saturation } else { 0.0 };
            let value = (identity + (1.0 - saturation) * BT709_LUMA[column]) * encoded[column];
            matrix[row * 3 + column] = s31_32(value);
        }
    }
    matrix
}

/// True when `saturation` is close enough to 1 that it changes nothing.
pub fn saturation_is_identity(saturation: f64) -> bool {
    (saturation - 1.0).abs() < 1e-4
}

fn s31_32(value: f64) -> u64 {
    let magnitude = (value.abs() * 4_294_967_296.0).round() as u64 & !(1 << 63);
    if value < 0.0 {
        magnitude | (1 << 63)
    } else {
        magnitude
    }
}

/// True when the gains are close enough to 1 that no transform is needed.
pub fn gains_are_identity(gains: [f64; 3]) -> bool {
    gains.iter().all(|gain| (gain - 1.0).abs() < 1e-4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d65_white_point_is_identity() {
        let gains = whitepoint_gains(D65_XY.0, D65_XY.1).unwrap();
        assert!(gains_are_identity(gains), "{gains:?}");
    }

    #[test]
    fn warm_white_point_dims_blue_and_keeps_red() {
        let (x, y) = kelvin_to_xy(3400.0);
        let [r, g, b] = whitepoint_gains(x, y).unwrap();
        assert!((r - 1.0).abs() < 1e-9);
        assert!(g < 1.0 && b < g, "{r} {g} {b}");
    }

    #[test]
    fn cool_white_point_dims_red() {
        let (x, y) = kelvin_to_xy(9000.0);
        let [r, _, b] = whitepoint_gains(x, y).unwrap();
        assert!(r < 1.0 && (b - 1.0).abs() < 1e-9);
    }

    #[test]
    fn kelvin_round_trips_through_mccamy() {
        for kelvin in [2700.0, 4000.0, 5000.0, 6500.0, 8000.0] {
            let (x, y) = kelvin_to_xy(kelvin);
            assert!((xy_to_kelvin(x, y) - kelvin).abs() < 60.0, "{kelvin}");
        }
    }

    #[test]
    fn ctm_is_diagonal_s31_32_gamma_encoded() {
        let half = 0.5_f64.powf(DISPLAY_GAMMA);
        let quarter = 0.25_f64.powf(DISPLAY_GAMMA);
        let matrix = ctm_from_gains([1.0, half, quarter]);
        assert_eq!(matrix[0], 1 << 32);
        assert!(matrix[4].abs_diff(1 << 31) <= 1, "{}", matrix[4]);
        assert!(matrix[8].abs_diff(1 << 30) <= 1, "{}", matrix[8]);
        assert!(
            matrix
                .iter()
                .enumerate()
                .all(|(i, v)| i % 4 == 0 || *v == 0)
        );
    }

    fn s31_32_value(raw: u64) -> f64 {
        let magnitude = (raw & !(1 << 63)) as f64 / 4_294_967_296.0;
        if raw & (1 << 63) != 0 { -magnitude } else { magnitude }
    }

    fn apply(matrix: &[u64; 9], rgb: [f64; 3]) -> [f64; 3] {
        let mut out = [0.0; 3];
        for row in 0..3 {
            for column in 0..3 {
                out[row] += s31_32_value(matrix[row * 3 + column]) * rgb[column];
            }
        }
        out
    }

    #[test]
    fn unit_saturation_matches_the_diagonal_ctm() {
        let gains = [1.0, 0.8, 0.6];
        assert_eq!(ctm_from_gains_and_saturation(gains, 1.0), ctm_from_gains(gains));
    }

    #[test]
    fn saturation_keeps_luma_and_grays() {
        for saturation in [0.0, 0.5, 1.5, 2.0] {
            let matrix = ctm_from_gains_and_saturation([1.0; 3], saturation);
            let gray = apply(&matrix, [0.4; 3]);
            assert!(gray.iter().all(|v| (v - 0.4).abs() < 1e-6), "{saturation}: {gray:?}");
            let color = [0.9, 0.3, 0.1];
            let out = apply(&matrix, color);
            let luma = |c: [f64; 3]| c.iter().zip(BT709_LUMA).map(|(v, k)| v * k).sum::<f64>();
            assert!((luma(out) - luma(color)).abs() < 1e-6, "{saturation}");
            let chroma = out[0] - luma(out);
            assert!((chroma - saturation * (color[0] - luma(color))).abs() < 1e-6);
        }
        let gray = apply(&ctm_from_gains_and_saturation([1.0; 3], 0.0), [0.9, 0.3, 0.1]);
        assert!((gray[0] - gray[1]).abs() < 1e-6 && (gray[1] - gray[2]).abs() < 1e-6);
    }

    #[test]
    fn vivid_saturation_uses_negative_coefficients() {
        let matrix = ctm_from_gains_and_saturation([1.0; 3], 2.0);
        assert!(matrix[1] & (1 << 63) != 0, "off-diagonal must be negative");
        assert!(saturation_is_identity(1.0) && !saturation_is_identity(1.01));
    }

    #[test]
    fn warming_from_d65_never_drops_green_below_blue() {
        let (x, y) = kelvin_to_xy(6500.0);
        let neutral = whitepoint_gains(x, y).unwrap();
        assert!(
            neutral.iter().all(|g| (g - 1.0).abs() < 0.005),
            "6500 K should match D65 without a magenta jump: {neutral:?}"
        );
        let mut prev = neutral;
        for step in (1900..=6490).rev().step_by(10) {
            let (x, y) = kelvin_to_xy(f64::from(step));
            let [r, g, b] = whitepoint_gains(x, y).unwrap();
            assert!((r - 1.0).abs() < 1e-9, "{step} K: {r} {g} {b}");
            assert!(g >= b, "{step} K turned magenta: R={r} G={g} B={b}");
            if step >= 3990 && step <= 5010 {
                let jump = (0..3)
                    .map(|i| ([r, g, b][i] - prev[i]).abs())
                    .fold(0.0_f64, f64::max);
                assert!(jump < 0.01, "discontinuity at {step} K: {jump}");
            }
            prev = [r, g, b];
        }
    }

    #[test]
    fn invalid_chromaticity_is_rejected() {
        assert!(whitepoint_gains(0.7, 0.5).is_none());
        assert!(whitepoint_gains(0.3, 0.0).is_none());
    }
}
