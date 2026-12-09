//! Physical primary completeness is distinct from logical scene damage.
//! Split coverage requires inseparable KMS overlay ownership.
//! A per-target physical repair debt is independent of logical damage.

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
    excluded: smallvec::SmallVec<[EffectRect; 8]>,
}

impl PrimaryCoverage {
    /// Construct a bounded, exact complement of opaque 1:1 overlay regions.
    /// The caller must separately prove opacity, color, stacking and ownership.
    #[allow(dead_code, reason = "split primary renderer qualification before KMS admission")]
    pub(crate) fn split(width: u32, height: u32, updates: &[AtomicOverlayUpdate]) -> Option<Self> {
        Self::split_with_geometry(width, height, updates, false)
    }

    /// Coverage is the destination rectangle, independent of its source
    /// orientation. The frozen candidate must independently prove mapping
    /// and opacity, and the exact attachment must be mandatory at commit.
    pub(crate) fn split_with_geometry(width: u32, height: u32, updates: &[AtomicOverlayUpdate],
        allow_offload: bool) -> Option<Self> {
        let output = EffectRect::new(0, 0, width, height)?;
        if updates.is_empty() || updates.len() > 8 { return None; }
        let mut regions = smallvec::SmallVec::<[EffectRect; 8]>::new();
        for (index, update) in updates.iter().enumerate() {
            let AtomicOverlayUpdate::Attach { geometry, .. } = update else { return None; };
            if updates[..index].iter().any(|other| other.plane_id() == update.plane_id())
                || !geometry.has_integer_source()
                || geometry.with_rotation(geometry.rotation).is_err()
                || (!allow_offload && !geometry.is_untransformed_one_to_one())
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
            excluded: regions,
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

    pub(super) fn missing_pixels(&self) -> OutputDamage {
        match self {
            Self::Complete => OutputDamage::Empty,
            Self::Split(split) => OutputDamage::Rects(split.excluded.iter()
                .map(|r| OutputRect::new(r.x,r.y,r.width,r.height)).collect()),
        }
    }

    /// Apply the age-journal repair plus physical holes left by the last
    /// render of this exact target, then subtract the *new* overlay coverage.
    /// A complexity fallback paints the full complement, never a bounding
    /// rectangle that crosses a hole. Logical damage remains unchanged.
    pub(super) fn constrain_repaint(&self, plan: &mut RepaintPlan, size: (u32, u32),
        previous_holes: OutputDamage) -> bool {
        let Self::Split(split) = self else { return true; };
        if size != split.size { return false; }
        let repair = std::mem::replace(&mut plan.repair_damage, OutputDamage::Empty)
            .union(previous_holes,size.0,size.1);
        plan.repair_damage = match repair {
            OutputDamage::Empty => OutputDamage::Empty,
            OutputDamage::Full => OutputDamage::Rects(split.remaining.clone()),
            OutputDamage::Rects(rects) => {
                let regions = rects.into_iter().map(|r| EffectRect::new(r.x,r.y,r.width,r.height))
                    .collect::<Option<Vec<_>>>();
                match regions.and_then(|regions| subtract_occlusion_rects(regions,&split.excluded)) {
                    Some(remaining) if remaining.is_empty() => OutputDamage::Empty,
                    Some(remaining) => OutputDamage::Rects(remaining.into_iter()
                        .map(|r| OutputRect::new(r.x,r.y,r.width,r.height)).collect()),
                    None => OutputDamage::Rects(split.remaining.clone()),
                }
            }
        };
        // Empty physical damage still needs a rendered commit and fence
        // for the logical frame and its required overlay leases.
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
        plan.render_damage = OutputDamage::Full;
        plan.repair_damage = OutputDamage::Full;
        assert!(coverage.constrain_repaint(&mut plan, (100,100),OutputDamage::Empty));
        assert_eq!(plan.render_damage, OutputDamage::Full);
        assert_eq!(plan.repair_damage.pixels(100,100), Some(8600));
        assert!(!coverage.constrain_repaint(&mut plan, (101,100),OutputDamage::Empty));
    }

    #[test]
    fn incremental_split_repair_covers_exposed_holes_and_changed_pixels_only() {
        let old = PrimaryCoverage::split(100,100,&[attach(8,70,10,10,30,40)]).unwrap();
        let new = PrimaryCoverage::split(100,100,&[attach(8,71,20,10,30,40)]).unwrap();
        let logical = OutputDamage::Rects(vec![OutputRect::new(0,0,5,5),OutputRect::new(25,20,5,5)]);
        let mut plan = RepaintPlan::default();
        plan.render_damage = logical.clone();
        plan.repair_damage = logical.clone();
        assert!(new.constrain_repaint(&mut plan,(100,100),old.missing_pixels()));
        assert_eq!(plan.render_damage,logical);
        assert_eq!(plan.repair_damage.pixels(100,100),Some(425));
        for y in 0..100 { for x in 0..100 {
            let expected = (x<5 && y<5) || ((10..20).contains(&x) && (10..50).contains(&y));
            let count = plan.repair_damage.rects_slice().iter().filter(|r|
                x>=r.x && x<r.x+r.width as i32 && y>=r.y && y<r.y+r.height as i32).count();
            assert_eq!(count,usize::from(expected));
        }}
        plan.repair_damage = OutputDamage::Rects(vec![OutputRect::new(25,20,5,5)]);
        assert!(new.constrain_repaint(&mut plan,(100,100),new.missing_pixels()));
        assert_eq!(plan.repair_damage,OutputDamage::Empty);
        assert_eq!(plan.mode,RepaintMode::Partial);
    }

    #[test]
    fn required_commit_repairs_age_history_even_without_logical_damage() {
        use super::super::damage::{BufferAge, PartialRepaintPlanner, EglPartialRepaintCapabilities};
        let mut planner = PartialRepaintPlanner::new((100,100),EglPartialRepaintCapabilities {
            buffer_age:true,partial_render_repair:true,swap_buffers_with_damage:true,
        });
        let damage = OutputDamage::Rects(vec![OutputRect::new(1,1,5,5)]);
        planner.commit_presented_transition(damage.clone());
        assert_eq!(planner.plan_required_commit(OutputDamage::Empty,BufferAge::Value(0)).repair_damage,OutputDamage::Full);
        assert_eq!(planner.plan_required_commit(OutputDamage::Empty,BufferAge::Value(2)).repair_damage,damage);
        assert_eq!(planner.plan_required_commit(OutputDamage::Empty,BufferAge::Value(1)).repair_damage,OutputDamage::Empty);
        assert_eq!(planner.plan(OutputDamage::Empty,BufferAge::Value(0)).mode,RepaintMode::Skip);
    }

    #[test]
    fn split_offload_excludes_exact_destination_and_requires_exact_transform() {
        let mut geometry = AtomicPlaneGeometry::full_source_to_output(80,60,30,40).unwrap()
            .with_rotation(8).unwrap();
        geometry.crtc_x=10;
        geometry.crtc_y=20;
        let update = |geometry| AtomicOverlayUpdate::Attach {
            plane_id: PlaneId::new(8).unwrap(), framebuffer: FramebufferId::new(70).unwrap(),geometry,
        };
        let a = update(geometry);
        assert!(PrimaryCoverage::split(100,100,&[a]).is_none());
        let coverage = PrimaryCoverage::split_with_geometry(100,100,&[a],true).unwrap();
        assert!(coverage.covers_with(&[a]));
        assert!(!coverage.covers_with(&[update(AtomicPlaneGeometry { rotation: 1, ..geometry })]));
        assert!(!coverage.covers_with(&[update(AtomicPlaneGeometry { src_x: 1<<16, ..geometry })]));
        assert_eq!(coverage.missing_pixels().pixels(100,100),Some(1200));
        assert!(PrimaryCoverage::split_with_geometry(100,100,&[update(AtomicPlaneGeometry {src_w: 1, ..geometry})],true).is_none());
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
