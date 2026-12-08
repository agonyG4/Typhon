//! Physical primary completeness is distinct from logical scene damage.
//! The split representation is intentionally not admitted to KMS yet:
//! the renderer may produce it, but the runtime needs an inseparable
//! required-overlay owner and a rejection/repair continuation first.

use super::damage::{OutputDamage, OutputRect, RepaintMode, RepaintPlan};
use oblivion_one::effects::{EffectRect, subtract_occlusion_rects};
use oblivion_one::native::kms::AtomicOverlayUpdate;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum PrimaryCoverage {
    #[default]
    Complete,
    Split(Box<SplitPrimaryCoverage>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SplitPrimaryCoverage {
    size: (u32, u32),
    required: smallvec::SmallVec<[AtomicOverlayUpdate; 4]>,
    remaining: Vec<OutputRect>,
}

impl PrimaryCoverage {
    /// Construct a bounded, exact complement of opaque 1:1 overlay regions.
    /// The caller must separately prove opacity, color, stacking and ownership.
    #[allow(dead_code, reason = "split primary renderer qualification before KMS admission")]
    pub(crate) fn split(width: u32, height: u32, updates: &[AtomicOverlayUpdate]) -> Option<Self> {
        let output = EffectRect::new(0, 0, width, height)?;
        if updates.is_empty() || updates.len() > 8 { return None; }
        let mut regions = smallvec::SmallVec::<[EffectRect; 8]>::new();
        for (index, update) in updates.iter().enumerate() {
            let AtomicOverlayUpdate::Attach { geometry, .. } = update else { return None; };
            if updates[..index].iter().any(|other| other.plane_id() == update.plane_id())
                || geometry.src_x & 0xffff != 0 || geometry.src_y & 0xffff != 0
                || geometry.crtc_w.checked_mul(65536) != Some(geometry.src_w)
                || geometry.crtc_h.checked_mul(65536) != Some(geometry.src_h)
            { return None; }
            let region = EffectRect::new(
                i32::try_from(geometry.crtc_x).ok()?, i32::try_from(geometry.crtc_y).ok()?,
                u32::try_from(geometry.crtc_w).ok()?, u32::try_from(geometry.crtc_h).ok()?,
            )?;
            if !output.contains_rect(region) || regions.iter().any(|other| other.intersect(region).is_some()) {
                return None;
            }
            regions.push(region);
        }
        let remaining = subtract_occlusion_rects(vec![output], &regions)?;
        // A wholly covered output should be handled by direct scanout, not
        // a frame whose renderer produces no primary pixels at all.
        if remaining.is_empty() { return None; }
        Some(Self::Split(Box::new(SplitPrimaryCoverage {
            size: (width, height),
            required: updates.iter().copied().collect(),
            remaining: remaining.into_iter().map(|r| OutputRect::new(r.x, r.y, r.width, r.height)).collect(),
        })))
    }

    pub(crate) const fn is_complete(&self) -> bool { matches!(self, Self::Complete) }

    /// A split frame cannot silently drop or substitute a required plane.
    pub(crate) fn covers_with(&self, actual: &[AtomicOverlayUpdate]) -> bool {
        match self {
            Self::Complete => true,
            Self::Split(split) => actual.iter().filter(|update|
                matches!(update, AtomicOverlayUpdate::Attach { .. })).count() == split.required.len()
                && split.required.iter().all(|required|
                    actual.iter().filter(|update| update.plane_id() == required.plane_id()).count() == 1
                        && actual.contains(required)),
        }
    }

    /// Retain logical damage, but constrain physical drawing to the exact
    /// complement. Do not coalesce these rectangles: doing so could fill a hole.
    pub(super) fn constrain_repaint(&self, plan: &mut RepaintPlan, size: (u32, u32)) -> bool {
        let Self::Split(split) = self else { return true; };
        if size != split.size { return false; }
        plan.render_damage = OutputDamage::Full;
        plan.repair_damage = OutputDamage::Rects(split.remaining.clone());
        plan.mode = RepaintMode::Partial;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::native::kms::{AtomicPlaneGeometry, FramebufferId, PlaneId};
    fn attach(id: u32, fb: u32, x: u32, y: u32, w: u32, h: u32) -> AtomicOverlayUpdate {
        AtomicOverlayUpdate::Attach {
            plane_id: PlaneId::new(id).unwrap(), framebuffer: FramebufferId::new(fb).unwrap(),
            geometry: AtomicPlaneGeometry::window_at(x,y,w,h).unwrap(),
        }
    }

    #[test]
    fn split_primary_coverage_is_exact_and_requires_every_attachment() {
        let a = attach(8, 70, 10, 10, 30, 40);
        let b = attach(9, 71, 60, 20, 20, 10);
        let coverage = PrimaryCoverage::split(100, 100, &[a,b]).unwrap();
        let PrimaryCoverage::Split(split) = &coverage else { unreachable!() };
        for y in 0..100 {
            for x in 0..100 {
                let covered = (10..40).contains(&x) && (10..50).contains(&y)
                    || (60..80).contains(&x) && (20..30).contains(&y);
                let count = split.remaining.iter().filter(|r| x >= r.x && x < r.x + r.width as i32
                    && y >= r.y && y < r.y + r.height as i32).count();
                assert_eq!(count, usize::from(!covered));
            }
        }
        assert!(coverage.covers_with(&[b,a]));
        assert!(!coverage.covers_with(&[a]));
        assert!(!coverage.covers_with(&[a,b, AtomicOverlayUpdate::Detach { plane_id: PlaneId::new(9).unwrap() }]));
        assert!(!coverage.covers_with(&[a,attach(9,72,60,20,20,10)]));
        assert!(!coverage.covers_with(&[a,b,attach(10,73,80,80,5,5)]));
        let mut plan = RepaintPlan::default();
        assert!(coverage.constrain_repaint(&mut plan, (100,100)));
        assert_eq!(plan.render_damage, OutputDamage::Full);
        assert_eq!(plan.repair_damage.pixels(100,100), Some(8600));
        assert!(!coverage.constrain_repaint(&mut plan, (101,100)));
    }

    #[test]
    fn split_primary_refuses_ambiguous_or_unbounded_coverage() {
        let a = attach(8,70,10,10,30,40);
        assert!(PrimaryCoverage::split(100,100,&[a,attach(9,71,20,20,30,30)]).is_none());
        assert!(PrimaryCoverage::split(100,100,&[a,attach(8,71,60,60,10,10)]).is_none());
        assert!(PrimaryCoverage::split(100,100,&[attach(8,70,90,90,20,20)]).is_none());
        assert!(PrimaryCoverage::split(100,100,&[attach(8,70,0,0,100,100)]).is_none());
        assert!(PrimaryCoverage::split(100,100,&[]).is_none());
    }
}
