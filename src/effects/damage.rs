use super::{EffectFootprint, MAX_EFFECT_REGION_RECTS};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EffectRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl EffectRect {
    pub fn new(x: i32, y: i32, width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let right = i64::from(x) + i64::from(width);
        let bottom = i64::from(y) + i64::from(height);
        if right > i64::from(i32::MAX) || bottom > i64::from(i32::MAX) {
            return None;
        }
        Some(Self {
            x,
            y,
            width,
            height,
        })
    }

    pub fn right(self) -> i32 {
        (i64::from(self.x) + i64::from(self.width)) as i32
    }

    pub fn bottom(self) -> i32 {
        (i64::from(self.y) + i64::from(self.height)) as i32
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        (right > left && bottom > top).then(|| {
            Self::new(
                left,
                top,
                (i64::from(right) - i64::from(left)) as u32,
                (i64::from(bottom) - i64::from(top)) as u32,
            )
            .expect("intersection of valid effect rectangles must be valid")
        })
    }

    pub(crate) fn union(self, other: Self) -> Option<Self> {
        let left = self.x.min(other.x);
        let top = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        let width = i64::from(right) - i64::from(left);
        let height = i64::from(bottom) - i64::from(top);
        (width > 0 && height > 0 && width <= i64::from(u32::MAX) && height <= i64::from(u32::MAX))
            .then(|| Self::new(left, top, width as u32, height as u32))
            .flatten()
    }

    fn expanded(self, radius_x: u32, radius_y: u32, bounds: Self) -> Option<Self> {
        let left = (i64::from(self.x) - i64::from(radius_x)).max(i64::from(bounds.x));
        let top = (i64::from(self.y) - i64::from(radius_y)).max(i64::from(bounds.y));
        let right = (i64::from(self.right()) + i64::from(radius_x)).min(i64::from(bounds.right()));
        let bottom =
            (i64::from(self.bottom()) + i64::from(radius_y)).min(i64::from(bounds.bottom()));
        (right > left && bottom > top).then(|| {
            Self::new(
                left as i32,
                top as i32,
                (right - left) as u32,
                (bottom - top) as u32,
            )
            .expect("clipped expansion of valid effect rectangles must be valid")
        })
    }

    /// Whether `other` lies entirely inside this rect.
    pub fn contains_rect(self, other: Self) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }

    pub fn contains_point(self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
}

// Exact half-open rectangular subtraction, bounded before allocating more
// than 32 fragments. On overflow the caller retains the original damage.
pub fn subtract_occlusion_rects(
    mut remaining: Vec<EffectRect>,
    excluded: &[EffectRect],
) -> Option<Vec<EffectRect>> {
    if remaining.len() > 32 || excluded.len() > 32 {
        return None;
    }
    let mut next = Vec::with_capacity(remaining.len().max(4));
    for cover in excluded {
        next.clear();
        for r in remaining.drain(..) {
            if let Some(i) = r.intersect(*cover) {
                let candidates = [
                    (r.x, r.y, r.width, (i64::from(i.y) - i64::from(r.y)) as u32),
                    (
                        r.x,
                        i.bottom(),
                        r.width,
                        (i64::from(r.bottom()) - i64::from(i.bottom())) as u32,
                    ),
                    (r.x, i.y, (i64::from(i.x) - i64::from(r.x)) as u32, i.height),
                    (
                        i.right(),
                        i.y,
                        (i64::from(r.right()) - i64::from(i.right())) as u32,
                        i.height,
                    ),
                ];
                next.extend(
                    candidates
                        .into_iter()
                        .filter_map(|(x, y, w, h)| EffectRect::new(x, y, w, h)),
                );
            } else {
                next.push(r);
            }
            if next.len() > 32 {
                return None;
            }
        }
        std::mem::swap(&mut remaining, &mut next);
        if remaining.is_empty() {
            break;
        }
    }
    Some(remaining)
}

/// Prove full coverage without replacing a fragmented region with its bounds.
pub fn occlusion_rect_fully_covered(target: EffectRect, covers: &[EffectRect]) -> bool {
    if covers.iter().any(|cover| cover.contains_rect(target)) {
        return true;
    }
    subtract_occlusion_rects(vec![target], covers).is_some_and(|r| r.is_empty())
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EffectRegion {
    rects: Vec<EffectRect>,
    conservative_full: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundedRegionIntersection {
    pub region: EffectRegion,
    pub overflowed: bool,
    pub input_rect_count: usize,
    pub clip_rect_count: usize,
    pub duplicate_rects_removed: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundedRegionDisjointification {
    pub region: EffectRegion,
    pub overflowed: bool,
    pub duplicate_rects_removed: usize,
    pub overlap_fragments_generated: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct EffectRegionClipFallback {
    pub(crate) input_rect_count: usize,
    pub(crate) clip_rect_count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EffectDamageSnapshot {
    pub identity: u64,
    pub region: EffectRegion,
}

impl EffectDamageSnapshot {
    pub const fn new(identity: u64, region: EffectRegion) -> Self {
        Self { identity, region }
    }
}

pub trait EffectTransitionSource {
    fn effect_identity(&self) -> Option<u64>;
    fn effect_region(&self) -> &EffectRegion;
}

impl EffectTransitionSource for EffectRegion {
    fn effect_identity(&self) -> Option<u64> {
        None
    }

    fn effect_region(&self) -> &EffectRegion {
        self
    }
}

impl EffectTransitionSource for EffectDamageSnapshot {
    fn effect_identity(&self) -> Option<u64> {
        Some(self.identity)
    }

    fn effect_region(&self) -> &EffectRegion {
        &self.region
    }
}

impl EffectRegion {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_rect(rect: EffectRect) -> Self {
        Self {
            rects: vec![rect],
            conservative_full: false,
        }
    }

    pub fn rects(&self) -> &[EffectRect] {
        &self.rects
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty() && !self.conservative_full
    }

    pub fn push(&mut self, rect: EffectRect) {
        if self.conservative_full {
            return;
        }
        if self.rects.contains(&rect) {
            return;
        }
        if self.rects.len() < MAX_EFFECT_REGION_RECTS {
            self.rects.push(rect);
            return;
        }
        let mut bounds = rect;
        for existing in &self.rects {
            match bounds.union(*existing) {
                Some(union) => bounds = union,
                None => {
                    self.rects.clear();
                    self.conservative_full = true;
                    return;
                }
            }
        }
        self.rects.clear();
        self.rects.push(bounds);
    }

    /// Pushes every rect in order, exactly as repeated [`Self::push`] would.
    pub fn extend_rects(&mut self, rects: impl IntoIterator<Item = EffectRect>) {
        for rect in rects {
            if self.conservative_full {
                return;
            }
            self.push(rect);
        }
    }

    /// Like [`Self::push`], but treats the region as a coverage set: a rect
    /// already covered adds nothing, and rects the new one covers are
    /// dropped. Used where expanded sampling footprints produce many nested
    /// rects, so later region operations stay small.
    pub fn push_covering(&mut self, rect: EffectRect) {
        if self.conservative_full
            || self
                .rects
                .iter()
                .any(|existing| existing.contains_rect(rect))
        {
            return;
        }
        self.rects.retain(|existing| !rect.contains_rect(*existing));
        self.push(rect);
    }

    /// A covering region with few rects, for damage planning only.
    ///
    /// Rounded effect shapes arrive as one rect per scanline band. Carrying
    /// those through damage planning multiplies every later region operation
    /// and pushes repaint damage past its rect limits, while the pixels saved
    /// are only the corner slivers. Rects are merged whenever their bounding
    /// union adds little area that neither covered. The result always covers
    /// `self`; never use it where exact effect coverage matters (masks).
    pub fn coarsened(&self) -> Self {
        if self.conservative_full || self.rects.len() <= 1 {
            return self.clone();
        }
        let mut merged = Vec::<EffectRect>::new();
        for rect in &self.rects {
            let mut pending = *rect;
            // A grown rect can reach earlier ones, so rescan after a merge.
            // `merged` stays tiny, which keeps this near linear.
            'rescan: loop {
                for index in 0..merged.len() {
                    if let Some(union) = cheap_covering_union(merged[index], pending) {
                        pending = union;
                        merged.swap_remove(index);
                        continue 'rescan;
                    }
                }
                break;
            }
            merged.push(pending);
        }
        Self {
            rects: merged,
            conservative_full: false,
        }
    }

    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        self.conservative_full || self.rects.iter().any(|rect| rect.contains_point(x, y))
    }

    pub fn bounding_rect(&self) -> Option<EffectRect> {
        if self.conservative_full {
            return None;
        }
        let mut iter = self.rects.iter().copied();
        let first = iter.next()?;
        iter.try_fold(first, |left, right| left.union(right))
    }

    pub fn union(&self, other: &Self) -> Self {
        if self.conservative_full || other.conservative_full {
            return Self {
                rects: Vec::new(),
                conservative_full: true,
            };
        }
        let mut result = self.clone();
        result.extend_rects(other.rects.iter().copied());
        result
    }

    pub(crate) fn union_with_diagnostics(&self, other: &Self) -> (Self, bool) {
        if self.conservative_full || other.conservative_full {
            return (self.union(other), false);
        }
        let mut result = self.clone();
        let mut coalesced = false;
        for rect in &other.rects {
            if result.rects.len() >= MAX_EFFECT_REGION_RECTS && !result.rects.contains(rect) {
                coalesced = true;
            }
            result.push(*rect);
        }
        (result, coalesced)
    }

    /// Same answer as `!self.intersect_rect(bounds).is_empty()`, without
    /// building the intersection.
    pub fn intersects_rect(&self, bounds: EffectRect) -> bool {
        self.conservative_full
            || self
                .rects
                .iter()
                .any(|rect| rect.intersect(bounds).is_some())
    }

    pub fn intersect_rect(&self, bounds: EffectRect) -> Self {
        if self.conservative_full {
            return Self::from_rect(bounds);
        }
        self.intersect_single_rect(bounds).0
    }

    /// Single-rectangle clipping cannot increase the rectangle count. Interior
    /// results retain their original identity; only results touching the clip
    /// boundary can collide. Keep the original order and duplicate count.
    fn intersect_single_rect(&self, bounds: EffectRect) -> (Self, usize) {
        if self.rects.len() >= 8 && self.rects.iter().all(|rect| bounds.contains_rect(*rect)) {
            return (self.clone(), 0);
        }
        let mut rects = Vec::new();
        let mut duplicates = 0;
        for rect in &self.rects {
            let Some(clipped) = rect.intersect(bounds) else {
                continue;
            };
            if (clipped.x == bounds.x
                || clipped.y == bounds.y
                || clipped.right() == bounds.right()
                || clipped.bottom() == bounds.bottom())
                && rects.contains(&clipped)
            {
                duplicates += 1;
            } else {
                rects.push(clipped);
            }
        }
        (
            Self {
                rects,
                conservative_full: false,
            },
            duplicates,
        )
    }

    pub fn intersect(&self, other: &Self) -> Self {
        if self.conservative_full {
            return other.clone();
        }
        if other.conservative_full {
            return self.clone();
        }
        let mut result = Self::empty();
        result.extend_rects(self.rects.iter().flat_map(|left| {
            other
                .rects
                .iter()
                .filter_map(move |right| left.intersect(*right))
        }));
        result
    }

    /// Intersect this region while preserving the authoritative `clip`.
    ///
    /// The exact intersection is returned while it fits the bounded region
    /// representation. If it would overflow, the authoritative clip is a
    /// conservative result that cannot expose pixels outside the clip.
    pub fn intersect_bounded_within(&self, clip: &Self) -> Self {
        self.intersect_bounded_within_result(clip).region
    }

    pub fn intersect_bounded_within_result(&self, clip: &Self) -> BoundedRegionIntersection {
        let input_rect_count = self.rects.len();
        let clip_rect_count = clip.rects.len();
        if self.conservative_full {
            return BoundedRegionIntersection {
                region: clip.clone(),
                overflowed: false,
                input_rect_count,
                clip_rect_count,
                duplicate_rects_removed: 0,
            };
        }
        if clip.conservative_full {
            return BoundedRegionIntersection {
                region: self.clone(),
                overflowed: false,
                input_rect_count,
                clip_rect_count,
                duplicate_rects_removed: 0,
            };
        }
        // With one rectangle on either side, pairwise iteration visits the
        // other region in its original order and cannot exceed the bound.
        let single = match (self.rects.as_slice(), clip.rects.as_slice()) {
            ([bounds], rects) if rects.len() >= 8 => Some(clip.intersect_single_rect(*bounds)),
            (rects, [bounds]) if rects.len() >= 8 => Some(self.intersect_single_rect(*bounds)),
            _ => None,
        };
        if let Some((region, duplicate_rects_removed)) = single {
            return BoundedRegionIntersection {
                region,
                overflowed: false,
                input_rect_count,
                clip_rect_count,
                duplicate_rects_removed,
            };
        }
        let mut rects = Vec::new();
        let mut duplicate_rects_removed: usize = 0;
        let clip_bounds = clip.bounding_rect();
        for left in &self.rects {
            if clip_bounds.is_some_and(|bounds| bounds.intersect(*left).is_none()) {
                continue;
            }
            for right in &clip.rects {
                let Some(intersection) = left.intersect(*right) else {
                    continue;
                };
                if rects.contains(&intersection) {
                    duplicate_rects_removed += 1;
                    continue;
                }
                if rects.len() == MAX_EFFECT_REGION_RECTS {
                    return BoundedRegionIntersection {
                        region: clip.clone(),
                        overflowed: true,
                        input_rect_count,
                        clip_rect_count,
                        duplicate_rects_removed,
                    };
                }
                rects.push(intersection);
            }
        }
        BoundedRegionIntersection {
            region: Self {
                rects,
                conservative_full: false,
            },
            overflowed: false,
            input_rect_count,
            clip_rect_count,
            duplicate_rects_removed,
        }
    }

    /// Convert this bounded geometric region to single-coverage rectangles.
    ///
    /// The returned rectangles have exactly the same coverage while the
    /// decomposition fits the region bound. If it would not fit, callers must
    /// choose a conservative fallback appropriate to the region's semantics;
    /// the returned region is empty in that case so an overflow cannot be used
    /// accidentally as a partial result.
    pub fn disjoint_bounded(&self) -> BoundedRegionDisjointification {
        if self.conservative_full || self.rects.len() <= 1 {
            return BoundedRegionDisjointification {
                region: self.clone(),
                overflowed: false,
                duplicate_rects_removed: 0,
                overlap_fragments_generated: 0,
            };
        }

        let rects = &self.rects;
        let mut duplicate_rects_removed: usize = 0;
        let mut overlapping = false;
        for (index, rect) in rects.iter().enumerate() {
            for earlier in &rects[..index] {
                if earlier == rect {
                    duplicate_rects_removed += 1;
                    overlapping = true;
                } else if !overlapping && earlier.intersect(*rect).is_some() {
                    overlapping = true;
                }
            }
        }
        if !overlapping {
            return BoundedRegionDisjointification {
                region: self.clone(),
                overflowed: false,
                duplicate_rects_removed: 0,
                overlap_fragments_generated: 0,
            };
        }

        // Sweep horizontal bands between consecutive rect edges. Within a
        // band the covering x-intervals are merged, and a band whose intervals
        // match the band directly above extends those rects instead of adding
        // new ones. The result has exactly the input coverage, each pixel once.
        let mut edges = Vec::with_capacity(rects.len() * 2);
        for rect in rects {
            edges.push(rect.y);
            edges.push(rect.bottom());
        }
        edges.sort_unstable();
        edges.dedup();

        let mut disjoint: Vec<EffectRect> = Vec::with_capacity(rects.len());
        let mut intervals: Vec<(i32, i32)> = Vec::with_capacity(rects.len());
        let mut previous: Vec<(i32, i32)> = Vec::with_capacity(rects.len());
        let mut previous_start = 0;
        let mut previous_bottom = None;
        for band in edges.windows(2) {
            let (top, bottom) = (band[0], band[1]);
            intervals.clear();
            for rect in rects {
                if rect.y <= top && rect.bottom() >= bottom {
                    intervals.push((rect.x, rect.right()));
                }
            }
            if intervals.is_empty() {
                previous.clear();
                previous_bottom = None;
                continue;
            }
            intervals.sort_unstable();
            let mut merged = 0;
            for index in 1..intervals.len() {
                let (left, right) = intervals[index];
                if left <= intervals[merged].1 {
                    intervals[merged].1 = intervals[merged].1.max(right);
                } else {
                    merged += 1;
                    intervals[merged] = (left, right);
                }
            }
            intervals.truncate(merged + 1);
            let height = (bottom - top) as u32;
            if previous_bottom == Some(top) && previous == intervals {
                for rect in &mut disjoint[previous_start..] {
                    rect.height += height;
                }
            } else {
                if disjoint.len() + intervals.len() > MAX_EFFECT_REGION_RECTS {
                    return BoundedRegionDisjointification {
                        region: Self::empty(),
                        overflowed: true,
                        duplicate_rects_removed,
                        overlap_fragments_generated: disjoint.len() + intervals.len(),
                    };
                }
                previous_start = disjoint.len();
                for &(left, right) in &intervals {
                    disjoint.push(EffectRect {
                        x: left,
                        y: top,
                        width: (right - left) as u32,
                        height,
                    });
                }
                std::mem::swap(&mut previous, &mut intervals);
            }
            previous_bottom = Some(bottom);
        }

        let overlap_fragments_generated = disjoint.len();
        BoundedRegionDisjointification {
            region: Self {
                rects: disjoint,
                conservative_full: false,
            },
            overflowed: false,
            duplicate_rects_removed,
            overlap_fragments_generated,
        }
    }

    pub fn subtract(&self, excluded: &Self) -> Self {
        if self.is_empty() || excluded.conservative_full {
            return Self::empty();
        }
        if excluded.is_empty() || self.conservative_full {
            return self.clone();
        }
        let mut result = Self::empty();
        for source in &self.rects {
            let mut remaining = Self::from_rect(*source);
            for excluded_rect in &excluded.rects {
                if remaining.is_empty() {
                    break;
                }
                let mut next = Self::empty();
                next.extend_rects(remaining.rects.iter().flat_map(|candidate| {
                    subtract_effect_rect(*candidate, *excluded_rect).into_iter()
                }));
                remaining = next;
            }
            result.extend_rects(remaining.rects.iter().copied());
        }
        result
    }

    pub fn intersects(&self, other: &Self) -> bool {
        if self.conservative_full || other.conservative_full {
            return !self.is_empty() && !other.is_empty();
        }
        self.rects.iter().any(|left| {
            other
                .rects
                .iter()
                .any(|right| left.intersect(*right).is_some())
        })
    }

    pub fn expand_clamped_xy(&self, radius_x: u32, radius_y: u32, bounds: EffectRect) -> Self {
        if self.conservative_full {
            return Self::from_rect(bounds);
        }
        if radius_x == 0 && radius_y == 0 {
            return self.intersect_rect(bounds);
        }
        if self.rects.len() < 8 {
            let mut result = Self::empty();
            result.extend_rects(
                self.rects
                    .iter()
                    .filter_map(|rect| rect.expanded(radius_x, radius_y, bounds)),
            );
            return result;
        }
        // EffectRegion stores unique rectangles, in insertion order, and
        // expansion never increases their count. Fixed-radius expansion is
        // injective until clamping. A strictly interior result cannot equal
        // any clamped result, which must touch an output edge. Therefore only
        // boundary rectangles require the original duplicate check.
        debug_assert!(self.rects.len() <= MAX_EFFECT_REGION_RECTS);
        let mut result = Self {
            rects: Vec::with_capacity(self.rects.len()),
            conservative_full: false,
        };
        for rect in &self.rects {
            let Some(expanded) = rect.expanded(radius_x, radius_y, bounds) else {
                continue;
            };
            if expanded.x > bounds.x
                && expanded.y > bounds.y
                && expanded.right() < bounds.right()
                && expanded.bottom() < bounds.bottom()
            {
                result.rects.push(expanded);
            } else {
                result.push(expanded);
            }
        }
        result
    }

    pub fn expand_clamped(&self, radius: u32, bounds: EffectRect) -> Self {
        self.expand_clamped_xy(radius, radius, bounds)
    }
}

/// Share of a merged rect that a coarse cover may add as uncovered area.
/// Rounded-corner bands stay far below it; rects that are merely near each
/// other stay apart.
const COARSE_COVER_WASTE_DIVISOR: u64 = 16;

/// The bounding union of two rects when it covers little that neither did.
fn cheap_covering_union(left: EffectRect, right: EffectRect) -> Option<EffectRect> {
    let union = left.union(right)?;
    let pixels = |rect: EffectRect| u64::from(rect.width) * u64::from(rect.height);
    let covered = pixels(left) + pixels(right) - left.intersect(right).map_or(0, pixels);
    let waste = pixels(union).saturating_sub(covered);
    (waste <= pixels(union) / COARSE_COVER_WASTE_DIVISOR).then_some(union)
}

/// At most four pieces remain after subtracting one rect from another.
struct SubtractedRects {
    rects: [EffectRect; 4],
    len: usize,
}

impl SubtractedRects {
    const fn new() -> Self {
        let empty = EffectRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        Self {
            rects: [empty; 4],
            len: 0,
        }
    }

    fn push(&mut self, rect: EffectRect) {
        self.rects[self.len] = rect;
        self.len += 1;
    }
}

impl IntoIterator for SubtractedRects {
    type Item = EffectRect;
    type IntoIter = std::iter::Take<std::array::IntoIter<EffectRect, 4>>;

    fn into_iter(self) -> Self::IntoIter {
        self.rects.into_iter().take(self.len)
    }
}

fn subtract_effect_rect(source: EffectRect, excluded: EffectRect) -> SubtractedRects {
    let mut result = SubtractedRects::new();
    let Some(overlap) = source.intersect(excluded) else {
        result.push(source);
        return result;
    };
    let source_right = source.right();
    let source_bottom = source.bottom();
    let overlap_right = overlap.right();
    let overlap_bottom = overlap.bottom();
    if overlap.y > source.y {
        result.push(
            EffectRect::new(
                source.x,
                source.y,
                source.width,
                (overlap.y - source.y) as u32,
            )
            .unwrap(),
        );
    }
    if overlap_bottom < source_bottom {
        result.push(
            EffectRect::new(
                source.x,
                overlap_bottom,
                source.width,
                (source_bottom - overlap_bottom) as u32,
            )
            .unwrap(),
        );
    }
    if overlap.x > source.x {
        result.push(
            EffectRect::new(
                source.x,
                overlap.y,
                (overlap.x - source.x) as u32,
                overlap.height,
            )
            .unwrap(),
        );
    }
    if overlap_right < source_right {
        result.push(
            EffectRect::new(
                overlap_right,
                overlap.y,
                (source_right - overlap_right) as u32,
                overlap.height,
            )
            .unwrap(),
        );
    }
    result
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EffectDamagePlan {
    pub output_damage: EffectRegion,
    pub source_query_region: EffectRegion,
    pub dependency_region: EffectRegion,
    pub capture_region: EffectRegion,
    pub(crate) output_clip_fallback: Option<EffectRegionClipFallback>,
}

/// Returns the bounded final output influence of an effect instance.
///
/// Sample radii describe source dependency and remain part of the capture and
/// damage plan. Only output outsets extend the pixels contributed to output.
pub fn effect_output_influence_region(
    footprint: EffectFootprint,
    visible_region: &EffectRegion,
    output_bounds: EffectRect,
) -> EffectRegion {
    visible_region.expand_clamped_xy(
        footprint
            .output_outsets
            .left
            .max(footprint.output_outsets.right),
        footprint
            .output_outsets
            .top
            .max(footprint.output_outsets.bottom),
        output_bounds,
    )
}

/// Snap `rect` outward to the output-anchored `alignment` lattice, clamped to
/// the output. Used for multi-resolution capture domains so their texel grid
/// stays fixed on screen while the effect region resizes or moves by less than
/// one lattice cell. Pixels added this way lie beyond the effect's sampling
/// footprint, so they never influence visible output and stay out of the
/// damage and dependency plan.
pub fn align_domain_to_output_lattice(
    rect: EffectRect,
    alignment: u32,
    output_bounds: EffectRect,
) -> EffectRect {
    if alignment <= 1 {
        return rect;
    }
    let step = i64::from(alignment);
    let snap_down = |value: i64, origin: i64| origin + (value - origin).div_euclid(step) * step;
    let snap_up =
        |value: i64, origin: i64| origin + (value - origin + step - 1).div_euclid(step) * step;
    let (origin_x, origin_y) = (i64::from(output_bounds.x), i64::from(output_bounds.y));
    let left = snap_down(i64::from(rect.x), origin_x).max(origin_x);
    let top = snap_down(i64::from(rect.y), origin_y).max(origin_y);
    let right = snap_up(i64::from(rect.right()), origin_x)
        .min(i64::from(output_bounds.right()))
        .max(i64::from(rect.right()));
    let bottom = snap_up(i64::from(rect.bottom()), origin_y)
        .min(i64::from(output_bounds.bottom()))
        .max(i64::from(rect.bottom()));
    let left = left.min(i64::from(rect.x));
    let top = top.min(i64::from(rect.y));
    match (
        i32::try_from(left),
        i32::try_from(top),
        u32::try_from(right - left),
        u32::try_from(bottom - top),
    ) {
        (Ok(x), Ok(y), Ok(width), Ok(height)) => {
            EffectRect::new(x, y, width, height).unwrap_or(rect)
        }
        _ => rect,
    }
}

/// Output-only damage planning for callers that do not consume capture or
/// dependency regions. The expanded source may be shared across instances
/// with the same sampling radii, provided the source and output are unchanged.
pub fn effect_output_damage_from_expanded_source(
    footprint: EffectFootprint,
    visible_region: &EffectRegion,
    expanded_source: &EffectRegion,
    output_bounds: EffectRect,
) -> EffectRegion {
    if expanded_source.is_empty() || visible_region.is_empty() {
        return EffectRegion::empty();
    }
    let influence = effect_output_influence_region(footprint, visible_region, output_bounds);
    expanded_source.intersect_bounded_within(&influence)
}

pub fn plan_effect_output_damage(
    footprint: EffectFootprint,
    visible_region: &EffectRegion,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
) -> EffectRegion {
    if source_damage.is_empty() || visible_region.is_empty() {
        return EffectRegion::empty();
    }
    let expanded = source_damage.expand_clamped_xy(
        footprint.sample_radius_x,
        footprint.sample_radius_y,
        output_bounds,
    );
    effect_output_damage_from_expanded_source(footprint, visible_region, &expanded, output_bounds)
}

/// Geometry-only portion of the effect damage plan. It contains no frame
/// damage, texture identity, checkpoint or GPU resources.
#[derive(Clone, Debug, Eq, PartialEq)]
struct EffectDependencyGeometry {
    capture_region: EffectRegion,
    influence_region: EffectRegion,
}

impl EffectDependencyGeometry {
    fn new(
        footprint: EffectFootprint,
        visible_region: &EffectRegion,
        output_bounds: EffectRect,
    ) -> Self {
        let capture_region = visible_region.expand_clamped_xy(
            footprint.sample_radius_x.saturating_add(
                footprint
                    .output_outsets
                    .left
                    .max(footprint.output_outsets.right),
            ),
            footprint.sample_radius_y.saturating_add(
                footprint
                    .output_outsets
                    .top
                    .max(footprint.output_outsets.bottom),
            ),
            output_bounds,
        );
        let influence_region =
            effect_output_influence_region(footprint, visible_region, output_bounds);
        Self {
            capture_region,
            influence_region,
        }
    }
}

const DEPENDENCY_CACHE_SLOTS: usize = 16;
const MIN_DEPENDENCY_CACHE_RECTS: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EffectDependencyCacheStats {
    pub hits: usize,
    pub misses: usize,
    pub bypasses: usize,
    pub admissions: usize,
}

struct DependencyCacheEntry {
    instance_id: u64,
    footprint: EffectFootprint,
    output_bounds: EffectRect,
    visible_region: EffectRegion,
    geometry: EffectDependencyGeometry,
}

// A cheap admission hint, not a correctness key. Actual reuse always
// compares the entire ordered region and all geometry inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DependencyAdmissionHint {
    instance_id: u64,
    footprint: EffectFootprint,
    output_bounds: EffectRect,
    rect_count: usize,
    samples: [Option<EffectRect>; 3],
}

#[derive(Clone, Copy)]
struct DependencyCacheActivity {
    hint: DependencyAdmissionHint,
    last_used: u64,
    moving_streak: u8,
}

struct EffectDependencyCache {
    entries: [Option<DependencyCacheEntry>; DEPENDENCY_CACHE_SLOTS],
    activity: [Option<DependencyCacheActivity>; DEPENDENCY_CACHE_SLOTS],
    clock: u64,
    stats: EffectDependencyCacheStats,
}

impl Default for EffectDependencyCache {
    fn default() -> Self {
        Self {
            entries: std::array::from_fn(|_| None),
            activity: [None; DEPENDENCY_CACHE_SLOTS],
            clock: 0,
            stats: EffectDependencyCacheStats::default(),
        }
    }
}

impl EffectDependencyCache {
    fn geometry(
        &mut self,
        instance_id: u64,
        footprint: EffectFootprint,
        visible_region: &EffectRegion,
        output_bounds: EffectRect,
    ) -> (EffectDependencyGeometry, bool) {
        self.clock = self.clock.saturating_add(1);
        let now = self.clock;
        let rects = visible_region.rects();
        let hint = DependencyAdmissionHint {
            instance_id,
            footprint,
            output_bounds,
            rect_count: rects.len(),
            samples: [
                rects.first().copied(),
                rects.get(rects.len() / 2).copied(),
                rects.last().copied(),
            ],
        };
        // The activity and geometry arrays share a slot. One metadata scan
        // handles both LRU lookup and admission, including moving effects.
        let mut existing = None;
        let mut victim = 0;
        let mut oldest = u64::MAX;
        for (i, activity) in self.activity.iter().enumerate() {
            if let Some(activity) = activity {
                if activity.hint.instance_id == instance_id
                    && activity.hint.output_bounds == output_bounds
                {
                    existing = Some(i);
                    break;
                }
            }
            let age = activity.map_or(0, |a| a.last_used);
            if age < oldest {
                oldest = age;
                victim = i;
            }
        }
        let slot = existing.unwrap_or(victim);
        let previous = existing.and_then(|i| self.activity[i]);
        let repeated = previous.is_some_and(|p| p.hint == hint);
        let moving_streak = previous
            .filter(|p| p.hint != hint)
            .map_or(0, |p| p.moving_streak.saturating_add(1));
        self.activity[slot] = Some(DependencyCacheActivity {
            hint,
            last_used: now,
            moving_streak,
        });
        if moving_streak >= 3 {
            // Do not even compare or copy retained regions during sustained
            // motion. A repeated hint immediately resumes exact lookup.
            self.stats.bypasses += 1;
            return (
                EffectDependencyGeometry::new(footprint, visible_region, output_bounds),
                false,
            );
        }
        if existing.is_some() {
            if let Some(entry) = self.entries[slot].as_ref().filter(|entry| {
                entry.instance_id == instance_id
                    && entry.footprint == footprint
                    && entry.output_bounds == output_bounds
                    && entry.visible_region == *visible_region
            }) {
                self.stats.hits += 1;
                return (entry.geometry.clone(), true);
            }
        }
        self.stats.misses += 1;
        let geometry = EffectDependencyGeometry::new(footprint, visible_region, output_bounds);
        if !repeated {
            return (geometry, false);
        }
        let entry = &mut self.entries[slot];
        let copy_region = |dst: &mut EffectRegion, src: &EffectRegion| {
            dst.rects.clear();
            dst.rects.extend_from_slice(src.rects());
            dst.conservative_full = src.conservative_full;
        };
        if let Some(entry) = entry.as_mut() {
            entry.instance_id = instance_id;
            entry.footprint = footprint;
            entry.output_bounds = output_bounds;
            copy_region(&mut entry.visible_region, visible_region);
            copy_region(&mut entry.geometry.capture_region, &geometry.capture_region);
            copy_region(
                &mut entry.geometry.influence_region,
                &geometry.influence_region,
            );
        } else {
            let mut key_region = EffectRegion::empty();
            copy_region(&mut key_region, visible_region);
            *entry = Some(DependencyCacheEntry {
                instance_id,
                footprint,
                output_bounds,
                visible_region: key_region,
                geometry: geometry.clone(),
            });
        }
        self.stats.admissions += 1;
        (geometry, false)
    }
}

thread_local! {
    static EFFECT_DEPENDENCY_CACHE:std::cell::RefCell<EffectDependencyCache>=std::cell::RefCell::new(EffectDependencyCache::default());
}

/// Counters are thread-local and drained around the synchronous graph compile
/// call, so graph memo hits and other outputs do not replay earlier work.
pub fn take_effect_dependency_cache_stats() -> EffectDependencyCacheStats {
    EFFECT_DEPENDENCY_CACHE.with(|cache| std::mem::take(&mut cache.borrow_mut().stats))
}

fn dependency_cache_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_BLUR_DEPENDENCY_CACHE").as_deref()
            != Some(std::ffi::OsStr::new("0"))
    })
}

pub(crate) fn plan_cached_effect_damage(
    instance_id: u64,
    footprint: EffectFootprint,
    visible_region: &EffectRegion,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
) -> GraphEffectDamagePlan {
    let geometry = if visible_region.rects().len() < MIN_DEPENDENCY_CACHE_RECTS
        || !dependency_cache_enabled()
    {
        EFFECT_DEPENDENCY_CACHE.with(|cache| cache.borrow_mut().stats.bypasses += 1);
        EffectDependencyGeometry::new(footprint, visible_region, output_bounds)
    } else {
        EFFECT_DEPENDENCY_CACHE.with(|cache| {
            cache
                .borrow_mut()
                .geometry(instance_id, footprint, visible_region, output_bounds)
                .0
        })
    };
    graph_damage_with_geometry(footprint, source_damage, output_bounds, geometry)
}

pub fn plan_effect_damage(
    footprint: EffectFootprint,
    visible_region: &EffectRegion,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
) -> EffectDamagePlan {
    let geometry = EffectDependencyGeometry::new(footprint, visible_region, output_bounds);
    plan_effect_damage_with_geometry(footprint, source_damage, output_bounds, geometry)
}

fn plan_effect_damage_with_geometry(
    footprint: EffectFootprint,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    geometry: EffectDependencyGeometry,
) -> EffectDamagePlan {
    let plan = graph_damage_with_geometry(footprint, source_damage, output_bounds, geometry);
    EffectDamagePlan {
        output_damage: plan.output_damage,
        source_query_region: plan.capture_region.clone(),
        dependency_region: plan.dependency_region,
        capture_region: plan.capture_region,
        output_clip_fallback: plan.output_clip_fallback,
    }
}

// The graph compiler never consumes source_query_region, so avoid cloning
// the capture geometry a third time just to discard it.
pub(crate) struct GraphEffectDamagePlan {
    pub(crate) output_damage: EffectRegion,
    pub(crate) dependency_region: EffectRegion,
    pub(crate) capture_region: EffectRegion,
    pub(crate) output_clip_fallback: Option<EffectRegionClipFallback>,
}

fn graph_damage_with_geometry(
    footprint: EffectFootprint,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    geometry: EffectDependencyGeometry,
) -> GraphEffectDamagePlan {
    let EffectDependencyGeometry {
        capture_region,
        influence_region: output_influence_region,
    } = geometry;
    let (output_damage, output_clip_fallback) = graph_output_damage(
        footprint,
        source_damage,
        output_bounds,
        &output_influence_region,
    );
    GraphEffectDamagePlan {
        output_damage,
        dependency_region: output_influence_region,
        capture_region,
        output_clip_fallback,
    }
}

/// Recompute only frame-varying output damage against proven static influence
/// geometry. Both full lowering and incremental refresh use this operation.
pub(crate) fn graph_output_damage(
    footprint: EffectFootprint,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    output_influence_region: &EffectRegion,
) -> (EffectRegion, Option<EffectRegionClipFallback>) {
    let output_damage_result = source_damage
        .expand_clamped_xy(
            footprint.sample_radius_x,
            footprint.sample_radius_y,
            output_bounds,
        )
        .intersect_bounded_within_result(output_influence_region);
    let output_clip_fallback =
        output_damage_result
            .overflowed
            .then_some(EffectRegionClipFallback {
                input_rect_count: output_damage_result.input_rect_count,
                clip_rect_count: output_damage_result.clip_rect_count,
            });
    let output_damage = output_damage_result.region;
    (output_damage, output_clip_fallback)
}

pub fn effect_transition_damage<O, N>(old: &O, new: &N) -> EffectRegion
where
    O: EffectTransitionSource,
    N: EffectTransitionSource,
{
    if old.effect_region() == new.effect_region() && old.effect_identity() == new.effect_identity()
    {
        EffectRegion::empty()
    } else if old.effect_region() == new.effect_region()
        && old.effect_identity().is_some()
        && old.effect_identity() != new.effect_identity()
    {
        old.effect_region().clone()
    } else if old.effect_identity().is_some()
        && old.effect_identity() == new.effect_identity()
        && old.effect_region() == new.effect_region()
    {
        EffectRegion::empty()
    } else {
        old.effect_region().union(new.effect_region())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::EffectOutsets;

    fn rounded_test_region(
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        radius: u32,
        segments: u32,
    ) -> EffectRegion {
        let mut region = EffectRegion::empty();
        for band in 0..segments {
            let top = radius * band / segments;
            let bottom = radius * (band + 1) / segments;
            let distance_from_center = radius - top;
            let remaining = radius * radius - distance_from_center * distance_from_center;
            let inset = radius - (f64::from(remaining).sqrt().floor() as u32);
            region.push(
                EffectRect::new(
                    x + inset as i32,
                    y + top as i32,
                    width - 2 * inset,
                    bottom - top,
                )
                .unwrap(),
            );
        }
        region.push(EffectRect::new(x, y + radius as i32, width, height - 2 * radius).unwrap());
        for band in (0..segments).rev() {
            let top = radius * band / segments;
            let bottom = radius * (band + 1) / segments;
            let distance_from_center = radius - top;
            let remaining = radius * radius - distance_from_center * distance_from_center;
            let inset = radius - (f64::from(remaining).sqrt().floor() as u32);
            region.push(
                EffectRect::new(
                    x + inset as i32,
                    y + height as i32 - bottom as i32,
                    width - 2 * inset,
                    bottom - top,
                )
                .unwrap(),
            );
        }
        assert_eq!(
            region.rects().len(),
            usize::try_from(segments * 2 + 1).unwrap()
        );
        region
    }

    #[test]
    fn coarsened_rounded_region_is_one_covering_rect() {
        let rounded = rounded_test_region(100, 50, 640, 400, 12, 12);
        assert_eq!(rounded.rects().len(), 25);

        let coarse = rounded.coarsened();

        assert_eq!(
            coarse,
            EffectRegion::from_rect(EffectRect::new(100, 50, 640, 400).unwrap())
        );
    }

    #[test]
    fn coarsened_resize_transition_stays_within_the_grown_window() {
        // Old and new shapes of a rounded window growing by a few pixels.
        let transition = rounded_test_region(100, 50, 640, 400, 12, 12)
            .union(&rounded_test_region(100, 50, 648, 406, 12, 12));

        let coarse = transition.coarsened();

        assert_eq!(
            coarse,
            EffectRegion::from_rect(EffectRect::new(100, 50, 648, 406).unwrap())
        );
    }

    #[test]
    fn coarsened_keeps_distant_rects_apart_and_covers_the_input() {
        let mut region = rounded_test_region(0, 0, 300, 200, 10, 10);
        region.extend_rects(
            rounded_test_region(900, 600, 300, 200, 10, 10)
                .rects()
                .to_vec(),
        );

        let coarse = region.coarsened();

        assert_eq!(coarse.rects().len(), 2);
        assert!(region.subtract(&coarse).is_empty());
        // An L shape must not collapse into its bounding box.
        let mut l_shape = EffectRegion::from_rect(EffectRect::new(0, 0, 1000, 40).unwrap());
        l_shape.push(EffectRect::new(0, 40, 40, 700).unwrap());
        assert_eq!(l_shape.coarsened(), l_shape);
        // Small rects that are only near each other keep the gap between them.
        let mut near = EffectRegion::from_rect(EffectRect::new(10, 10, 10, 10).unwrap());
        near.push(EffectRect::new(40, 10, 10, 10).unwrap());
        assert_eq!(near.coarsened(), near);
    }

    #[test]
    fn coarsened_preserves_conservative_full() {
        let full =
            EffectRegion::from_rect(EffectRect::new(0, 0, 10, 10).unwrap()).union(&EffectRegion {
                rects: Vec::new(),
                conservative_full: true,
            });

        assert!(full.coarsened().bounding_rect().is_none());
        assert!(!full.coarsened().is_empty());
    }

    #[test]
    fn output_only_damage_matches_full_plan_for_fragmented_and_clipped_regions() {
        let bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let mut visible = EffectRegion::empty();
        let mut source = EffectRegion::empty();
        for i in 0..32 {
            visible.push(EffectRect::new((i % 8) * 210 - 20, (i / 8) * 200, 100, 90).unwrap());
            source.push(EffectRect::new((i % 8) * 210 + 85, (i / 8) * 200 + 20, 30, 30).unwrap());
        }
        for radius in [0, 1, 12, 64, 128] {
            let footprint = EffectFootprint::symmetric(radius);
            for src in [
                source.clone(),
                EffectRegion::empty(),
                EffectRegion::from_rect(bounds),
            ] {
                let reference = plan_effect_damage(footprint, &visible, &src, bounds);
                let actual = plan_effect_output_damage(footprint, &visible, &src, bounds);
                assert_eq!(reference.output_damage, actual);
                let expanded = src.expand_clamped_xy(radius, radius, bounds);
                assert_eq!(
                    actual,
                    effect_output_damage_from_expanded_source(
                        footprint, &visible, &expanded, bounds
                    )
                );
            }
        }
    }

    #[test]
    fn single_clip_matches_pairwise_order_and_duplicate_diagnostics() {
        let bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        for frame in 0..256 {
            let region = rounded_test_region(frame - 100, 80, 640, 400, 12, 12);
            let mut fragmented = region;
            for rect in lcg_rects(frame as u64, 64, 1000, 100) {
                fragmented.push(rect);
            }
            // Different source rectangles that collapse onto the same boundary.
            fragmented.push(EffectRect::new(-10, 20, 20, 10).unwrap());
            fragmented.push(EffectRect::new(-20, 20, 30, 10).unwrap());
            for clip in [
                bounds,
                EffectRect::new(0, 0, 800, 350).unwrap(),
                EffectRect::new(2000, 0, 20, 20).unwrap(),
            ] {
                let mut expected = EffectRegion::empty();
                let mut duplicates = 0;
                for rect in fragmented.rects() {
                    if let Some(clipped) = rect.intersect(clip) {
                        duplicates += usize::from(expected.rects.contains(&clipped));
                        expected.push(clipped);
                    }
                }
                assert_eq!(fragmented.intersect_rect(clip), expected);
                assert_eq!(fragmented.expand_clamped_xy(0, 0, clip), expected);
                let single = EffectRegion::from_rect(clip);
                for result in [
                    fragmented.intersect_bounded_within_result(&single),
                    single.intersect_bounded_within_result(&fragmented),
                ] {
                    assert_eq!(result.region, expected);
                    assert_eq!(result.duplicate_rects_removed, duplicates);
                    assert!(!result.overflowed);
                }
            }
        }
    }

    #[test]
    fn linear_expansion_matches_ordered_reference_with_clipping() {
        let mut seed = 0x1984a7c1u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        };
        let reference = |region: &EffectRegion, rx, ry, bounds| {
            if region.conservative_full {
                return EffectRegion::from_rect(bounds);
            }
            let mut result = EffectRegion::empty();
            for rect in &region.rects {
                if let Some(expanded) = rect.expanded(rx, ry, bounds) {
                    result.push(expanded);
                }
            }
            result
        };
        for i in 0..8192 {
            let bounds = EffectRect::new(-100, -50, 1920, 1080).unwrap();
            let mut region = EffectRegion::empty();
            let count = next() % 129;
            for _ in 0..count {
                region.push(
                    EffectRect::new(
                        (next() % 2400) as i32 - 350,
                        (next() % 1500) as i32 - 250,
                        1 + next() % 400,
                        1 + next() % 300,
                    )
                    .unwrap(),
                );
            }
            let rx = if i % 31 == 0 { u32::MAX } else { next() % 512 };
            let ry = if i % 17 == 0 { u32::MAX } else { next() % 512 };
            assert_eq!(
                region.expand_clamped_xy(rx, ry, bounds),
                reference(&region, rx, ry, bounds)
            );
        }
        // Distinct inputs can collapse onto the same clipped boundary rect.
        // Interleave interior rectangles to verify the exact insertion order.
        let bounds = EffectRect::new(0, 0, 100, 100).unwrap();
        let mut region = EffectRegion::empty();
        for i in 0..16 {
            region.push(EffectRect::new(-i, 10, 20 + i as u32, 10).unwrap());
            region.push(EffectRect::new(30 + i, 40, 10, 10).unwrap());
        }
        assert_eq!(
            region.expand_clamped_xy(2, 3, bounds),
            reference(&region, 2, 3, bounds)
        );
        let full = EffectRegion {
            rects: Vec::new(),
            conservative_full: true,
        };
        assert_eq!(
            full.expand_clamped_xy(100, 100, bounds),
            EffectRegion::from_rect(bounds)
        );
    }

    #[test]
    fn motion_bypass_preserves_stable_neighbors_and_resumes_on_stop() {
        let mut cache = EffectDependencyCache::default();
        let bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let fp = EffectFootprint::symmetric(24);
        let make = |shift: i32| {
            let mut r = EffectRegion::empty();
            for row in 0..32 {
                r.push(EffectRect::new(100 + shift, 100 + row * 4, 300, 4).unwrap());
            }
            r
        };
        let stable = make(0);
        for frame in 0..128 {
            let moving = make(frame);
            let (g, hit) = cache.geometry(1, fp, &moving, bounds);
            assert!(!hit);
            assert_eq!(g, EffectDependencyGeometry::new(fp, &moving, bounds));
            let (g, hit) = cache.geometry(2, fp, &stable, bounds);
            assert_eq!(g, EffectDependencyGeometry::new(fp, &stable, bounds));
            assert_eq!(hit, frame >= 2);
        }
        assert_eq!(cache.stats.bypasses, 125);
        assert_eq!(cache.stats.admissions, 1);
        let stopped = make(127);
        assert!(!cache.geometry(1, fp, &stopped, bounds).1);
        assert!(cache.geometry(1, fp, &stopped, bounds).1);
        assert!(cache.geometry(2, fp, &stable, bounds).1);
    }

    #[test]
    fn dependency_geometry_cache_matches_uncached_plans_across_changes() {
        let mut cache = EffectDependencyCache::default();
        let mut hits = 0;
        let mut comparisons = 0;
        for frame in 0..256 {
            let bounds =
                EffectRect::new(0, 0, if frame < 128 { 1920 } else { 1280 }, 1080).unwrap();
            for id in 1..=8u64 {
                let footprint = EffectFootprint::symmetric(if frame < 192 { 12 } else { 24 });
                let mut visible = EffectRegion::empty();
                for row in 0..32 {
                    visible.push(
                        EffectRect::new(id as i32 * 70 + row % 8, 100 + row * 4, 400, 4).unwrap(),
                    );
                }
                if frame % 11 == 0 {
                    visible.push(EffectRect::new(500, 500, 40, 40).unwrap());
                }
                let source = EffectRegion::from_rect(
                    EffectRect::new(frame * 3 % 1000, 100, 50, 50).unwrap(),
                );
                let (geometry, hit) = cache.geometry(id, footprint, &visible, bounds);
                let cached = plan_effect_damage_with_geometry(footprint, &source, bounds, geometry);
                assert_eq!(
                    cached,
                    plan_effect_damage(footprint, &visible, &source, bounds)
                );
                hits += usize::from(hit);
                comparisons += 1;
            }
        }
        assert_eq!(comparisons, 2048);
        assert!(hits > 1000);
    }

    #[test]
    fn dependency_geometry_cache_rejects_slot_collisions_and_changed_footprints() {
        let mut cache = EffectDependencyCache::default();
        let bounds = EffectRect::new(0, 0, 100, 100).unwrap();
        let visible = EffectRegion::from_rect(EffectRect::new(10, 10, 20, 20).unwrap());
        let a = EffectFootprint::symmetric(3);
        let b = EffectFootprint::symmetric(8);
        assert!(!cache.geometry(1, a, &visible, bounds).1);
        assert!(!cache.geometry(1, a, &visible, bounds).1);
        assert!(cache.geometry(1, a, &visible, bounds).1);
        assert!(!cache.geometry(1, b, &visible, bounds).1);
        let other = (2..1000)
            .find(|id: &u64| {
                ((id.wrapping_mul(0x9e3779b97f4a7c15) >> 60) as usize)
                    == ((1u64.wrapping_mul(0x9e3779b97f4a7c15) >> 60) as usize)
            })
            .unwrap();
        assert!(!cache.geometry(other, b, &visible, bounds).1);
        assert!(!cache.geometry(other, b, &visible, bounds).1);
        assert!(!cache.geometry(1, b, &visible, bounds).1);
        assert!(cache.geometry(other, b, &visible, bounds).1);
        assert!(cache.geometry(1, b, &visible, bounds).1);
    }

    #[test]
    fn dependency_cache_preserves_colliding_ids_and_independent_outputs() {
        let mut cache = EffectDependencyCache::default();
        let first = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let second = EffectRect::new(0, 0, 1280, 720).unwrap();
        let footprint = EffectFootprint::symmetric(24);
        let mut region = EffectRegion::empty();
        for i in 0..32 {
            region.push(EffectRect::new(10, 10 + i * 4, 200, 4).unwrap());
        }
        let slot = |id: u64| id.wrapping_mul(0x9e3779b97f4a7c15) >> 60;
        let ids = (1..1000)
            .filter(|id| slot(*id) == slot(1))
            .take(8)
            .collect::<Vec<_>>();
        for round in 0..6 {
            for bounds in [first, second] {
                for &id in &ids {
                    let (geometry, hit) = cache.geometry(id, footprint, &region, bounds);
                    assert_eq!(
                        geometry,
                        EffectDependencyGeometry::new(footprint, &region, bounds)
                    );
                    assert_eq!(hit, round >= 2);
                }
            }
        }
        assert_eq!(cache.stats.hits, 64);
        assert_eq!(cache.stats.misses, 32);
        assert_eq!(cache.stats.admissions, 16);
    }

    #[test]
    fn dependency_admission_ignores_continuous_churn_and_recovers() {
        let mut cache = EffectDependencyCache::default();
        let bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let fp = EffectFootprint::symmetric(24);
        let mut visible = EffectRegion::empty();
        for frame in 0..64 {
            visible = EffectRegion::empty();
            for row in 0..32 {
                visible.push(EffectRect::new(frame, 100 + row * 4, 200, 4).unwrap());
            }
            assert!(!cache.geometry(1, fp, &visible, bounds).1);
        }
        assert_eq!(cache.stats.admissions, 0);
        assert!(!cache.geometry(1, fp, &visible, bounds).1);
        assert!(cache.geometry(1, fp, &visible, bounds).1);
        assert_eq!(cache.stats.admissions, 1);
        assert_eq!(cache.stats.hits, 1);
    }

    #[test]
    fn graph_dependency_plan_preserves_output_and_clip_fallback() {
        let bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let fp = EffectFootprint::symmetric(24);
        let mut visible = EffectRegion::empty();
        for row in 0..64 {
            visible.push(EffectRect::new(100, 100 + row * 4, 300, 3).unwrap());
        }
        let _ = take_effect_dependency_cache_stats();
        for frame in 0..16 {
            let source =
                EffectRegion::from_rect(EffectRect::new(frame * 20, 50, 180, 400).unwrap());
            let reference = plan_effect_damage(fp, &visible, &source, bounds);
            let actual = plan_cached_effect_damage(9101, fp, &visible, &source, bounds);
            assert_eq!(actual.output_damage, reference.output_damage);
            assert_eq!(actual.dependency_region, reference.dependency_region);
            assert_eq!(actual.capture_region, reference.capture_region);
            assert_eq!(actual.output_clip_fallback, reference.output_clip_fallback);
        }
        let stats = take_effect_dependency_cache_stats();
        if dependency_cache_enabled() {
            assert_eq!(stats.hits, 14);
            assert_eq!(stats.misses, 2);
            assert_eq!(stats.admissions, 1);
        } else {
            assert_eq!(stats.bypasses, 16);
        }
        assert_eq!(
            take_effect_dependency_cache_stats(),
            EffectDependencyCacheStats::default()
        );
    }

    #[test]
    fn local_tint_does_not_expand_damage() {
        let visible = EffectRegion::from_rect(EffectRect::new(0, 0, 200, 100).unwrap());
        let source = EffectRegion::from_rect(EffectRect::new(40, 20, 10, 10).unwrap());
        let plan = plan_effect_damage(
            EffectFootprint::ZERO,
            &visible,
            &source,
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
        );
        assert_eq!(plan.output_damage, source);
    }

    #[test]
    fn blur_expands_output_influence_from_source_damage() {
        let footprint = EffectFootprint::symmetric(12);
        let visible = EffectRegion::from_rect(EffectRect::new(0, 0, 200, 100).unwrap());
        let source = EffectRegion::from_rect(EffectRect::new(40, 20, 10, 10).unwrap());
        let plan = plan_effect_damage(
            footprint,
            &visible,
            &source,
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
        );
        assert!(plan.output_damage.contains_point(30, 10));
        assert!(plan.output_damage.contains_point(61, 41));
    }

    #[test]
    fn final_output_influence_uses_outsets_without_sample_radius() {
        let footprint = EffectFootprint {
            sample_radius_x: 50,
            sample_radius_y: 70,
            output_outsets: EffectOutsets {
                left: 10,
                right: 20,
                top: 30,
                bottom: 40,
            },
            grid_alignment: 1,
        };
        let visible = EffectRegion::from_rect(EffectRect::new(100, 100, 100, 100).unwrap());

        let influence = effect_output_influence_region(
            footprint,
            &visible,
            EffectRect::new(0, 0, 400, 300).unwrap(),
        );

        assert_eq!(
            influence.rects(),
            &[EffectRect::new(80, 60, 140, 180).unwrap()]
        );
    }

    #[test]
    fn dependency_region_tracks_lower_output_influence_not_blur_sample_padding() {
        let footprint = EffectFootprint::symmetric(8);
        let visible = EffectRegion::from_rect(EffectRect::new(100, 100, 100, 40).unwrap());
        let source = visible.clone();
        let plan = plan_effect_damage(
            footprint,
            &visible,
            &source,
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
        );
        assert!(plan.dependency_region.contains_point(100, 100));
        assert!(!plan.dependency_region.contains_point(92, 92));
    }

    #[test]
    fn aligned_domain_stays_on_the_output_lattice_while_the_region_grows() {
        let bounds = EffectRect::new(0, 0, 2560, 1440).unwrap();
        let footprint = EffectFootprint::symmetric(37).with_grid_alignment(16);
        let domains: Vec<_> = (300..=316)
            .map(|height| {
                let visible =
                    EffectRegion::from_rect(EffectRect::new(981, 361, 600, height).unwrap());
                let plan = plan_effect_damage(footprint, &visible, &EffectRegion::empty(), bounds);
                let capture = plan.capture_region.bounding_rect().unwrap();
                let domain =
                    align_domain_to_output_lattice(capture, footprint.grid_alignment, bounds);
                assert!(domain.contains_rect(capture));
                domain
            })
            .collect();
        for domain in &domains {
            assert_eq!(
                (
                    domain.x % 16,
                    domain.y % 16,
                    domain.width % 16,
                    domain.height % 16
                ),
                (0, 0, 0, 0),
                "{domain:?}"
            );
        }
        // Growth inside one lattice cell keeps the domain, and so the blur
        // grid, unchanged; the origin never moves.
        assert!(domains.windows(2).filter(|pair| pair[0] != pair[1]).count() <= 2);
        assert!(
            domains
                .iter()
                .all(|domain| (domain.x, domain.y) == (domains[0].x, domains[0].y))
        );
    }

    #[test]
    fn aligned_domain_clamps_to_output_edges() {
        let bounds = EffectRect::new(100, 50, 1000, 701).unwrap();
        let rect = EffectRect::new(105, 700, 30, 40).unwrap();
        assert_eq!(
            align_domain_to_output_lattice(rect, 16, bounds),
            EffectRect::new(100, 690, 48, 61).unwrap()
        );
        assert_eq!(align_domain_to_output_lattice(rect, 1, bounds), rect);
        let on_lattice = EffectRect::new(116, 66, 32, 16).unwrap();
        assert_eq!(
            align_domain_to_output_lattice(on_lattice, 16, bounds),
            on_lattice
        );
    }

    #[test]
    fn capture_region_is_clipped_to_output_bounds() {
        let footprint = EffectFootprint::symmetric(16);
        let visible = EffectRegion::from_rect(EffectRect::new(0, 0, 80, 40).unwrap());
        let plan = plan_effect_damage(
            footprint,
            &visible,
            &visible,
            EffectRect::new(0, 0, 100, 100).unwrap(),
        );
        assert!(!plan.capture_region.contains_point(-1, 0));
        assert!(plan.capture_region.contains_point(0, 0));
    }

    #[test]
    fn effect_removal_damages_previous_visible_region() {
        let old = EffectRegion::from_rect(EffectRect::new(10, 10, 50, 20).unwrap());
        let damage = effect_transition_damage(&old, &EffectRegion::empty());
        assert_eq!(damage, old);
    }

    #[test]
    fn unchanged_effect_identity_has_no_transition_damage() {
        let region = EffectRegion::from_rect(EffectRect::new(10, 10, 50, 20).unwrap());
        let old = EffectDamageSnapshot::new(7, region.clone());
        let new = EffectDamageSnapshot::new(7, region);
        assert!(effect_transition_damage(&old, &new).is_empty());
    }

    #[test]
    fn changed_effect_identity_damages_the_affected_region() {
        let region = EffectRegion::from_rect(EffectRect::new(10, 10, 50, 20).unwrap());
        let old = EffectDamageSnapshot::new(7, region.clone());
        let new = EffectDamageSnapshot::new(8, region.clone());
        assert_eq!(effect_transition_damage(&old, &new), region);
    }

    #[test]
    fn moving_effect_repairs_old_and_new_regions_without_widening_capture_domain() {
        let bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let footprint = EffectFootprint::symmetric(12);
        let old_region = EffectRegion::from_rect(EffectRect::new(120, 200, 240, 120).unwrap());
        let new_region = EffectRegion::from_rect(EffectRect::new(136, 202, 240, 120).unwrap());
        let old = EffectDamageSnapshot::new(7, old_region.clone());
        let new = EffectDamageSnapshot::new(7, new_region.clone());

        let repair = effect_transition_damage(&old, &new);
        assert!(repair.contains_point(120, 200));
        assert!(repair.contains_point(375, 321));
        assert!(!repair.contains_point(800, 800));

        let current = plan_effect_damage(footprint, &new_region, &EffectRegion::empty(), bounds);
        assert_eq!(
            current.capture_region,
            EffectRegion::from_rect(EffectRect::new(124, 190, 264, 144).unwrap())
        );
        assert!(!current.capture_region.contains_point(100, 200));
        assert!(current.output_damage.is_empty());
    }

    #[test]
    fn large_moving_effect_transition_composites_only_the_new_visible_area() {
        let bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let footprint = EffectFootprint::symmetric(16);
        let old_region = EffectRegion::from_rect(EffectRect::new(40, 40, 180, 80).unwrap());
        let new_region = EffectRegion::from_rect(EffectRect::new(1600, 900, 180, 80).unwrap());
        let old = EffectDamageSnapshot::new(11, old_region.clone());
        let new = EffectDamageSnapshot::new(11, new_region.clone());

        let repair = effect_transition_damage(&old, &new);
        assert!(repair.contains_point(40, 40));
        assert!(repair.contains_point(1779, 979));
        assert!(!repair.contains_point(900, 500));

        let current = plan_effect_damage(footprint, &new_region, &new_region, bounds);
        assert!(current.output_damage.contains_point(1600, 900));
        assert!(!current.output_damage.contains_point(40, 40));
        assert_eq!(
            current.capture_region,
            EffectRegion::from_rect(EffectRect::new(1584, 884, 212, 112).unwrap())
        );
    }

    #[test]
    fn moving_capture_domains_clip_independently_at_all_output_edges() {
        let bounds = EffectRect::new(0, 0, 100, 80).unwrap();
        let footprint = EffectFootprint::symmetric(8);
        for visible in [
            EffectRect::new(-6, 24, 32, 20).unwrap(),
            EffectRect::new(74, 24, 32, 20).unwrap(),
            EffectRect::new(34, -6, 32, 20).unwrap(),
            EffectRect::new(34, 66, 32, 20).unwrap(),
        ] {
            let plan = plan_effect_damage(
                footprint,
                &EffectRegion::from_rect(visible),
                &EffectRegion::empty(),
                bounds,
            );
            let capture = plan
                .capture_region
                .bounding_rect()
                .expect("clipped capture");
            assert!(capture.x >= bounds.x);
            assert!(capture.y >= bounds.y);
            assert!(capture.right() <= bounds.right());
            assert!(capture.bottom() <= bounds.bottom());
            assert!(capture.width < bounds.width || capture.height < bounds.height);
        }
    }

    #[test]
    fn overflow_uses_conservative_clamped_result() {
        let visible = EffectRegion::from_rect(EffectRect::new(i32::MAX - 4, 0, 4, 4).unwrap());
        let result = visible.expand_clamped(64, EffectRect::new(0, 0, 1920, 1080).unwrap());
        assert!(result.is_empty());
    }

    #[test]
    fn region_count_is_bounded_by_conservative_coalescing() {
        let mut region = EffectRegion::empty();
        for index in 0..=MAX_EFFECT_REGION_RECTS {
            region.push(EffectRect::new(index as i32, 0, 1, 1).unwrap());
        }
        assert!(region.rects().len() <= MAX_EFFECT_REGION_RECTS);
        assert!(region.contains_point(0, 0));
        assert!(region.contains_point(MAX_EFFECT_REGION_RECTS as i32, 0));
    }

    #[test]
    fn union_treats_effect_regions_as_geometric_sets() {
        let first = EffectRect::new(10, 20, 30, 40).unwrap();
        let second = EffectRect::new(80, 20, 30, 40).unwrap();
        let region = EffectRegion::from_rect(first);

        assert_eq!(region.union(&region).rects(), &[first]);

        let repeated = region
            .union(&EffectRegion::from_rect(second))
            .union(&region);
        assert_eq!(repeated.rects(), &[first, second]);
    }

    #[test]
    fn bounded_disjointification_preserves_overlapping_region_coverage_once() {
        let first = EffectRect::new(0, 0, 10, 10).unwrap();
        let second = EffectRect::new(5, 0, 10, 10).unwrap();
        let mut region = EffectRegion::from_rect(first);
        region.push(second);

        let result = region.disjoint_bounded();

        assert!(!result.overflowed);
        assert_eq!(result.duplicate_rects_removed, 0);
        assert!(result.overlap_fragments_generated > 0);
        // The horizontal band merges both rects into one exact cover.
        assert_eq!(
            result.region.rects(),
            &[EffectRect::new(0, 0, 15, 10).unwrap()]
        );
        assert!(result.region.contains_point(5, 5));
        assert!(result.region.contains_point(14, 5));
    }

    #[test]
    fn repeated_rectangles_do_not_consume_the_region_bound() {
        let mut region = EffectRegion::empty();
        for index in 0..MAX_EFFECT_REGION_RECTS {
            region.push(EffectRect::new(index as i32 * 2, 0, 1, 1).unwrap());
        }
        let repeated = EffectRegion::from_rect(EffectRect::new(0, 0, 1, 1).unwrap());

        let (result, coalesced) = region.union_with_diagnostics(&repeated);

        assert!(!coalesced);
        assert_eq!(result.rects().len(), MAX_EFFECT_REGION_RECTS);
        assert_eq!(
            result.rects().first(),
            Some(&EffectRect::new(0, 0, 1, 1).unwrap())
        );
    }

    #[test]
    fn rounded_hover_transition_never_leaks_a_corner() {
        let bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let old = rounded_test_region(500, 100, 500, 80, 20, 16);
        let new = rounded_test_region(500, 100, 650, 80, 20, 16);
        let source_damage = old.union(&new);
        assert_eq!(old.rects().len(), 33);
        assert_eq!(new.rects().len(), 33);
        assert_eq!(source_damage.rects().len(), 66);

        let expanded_source = source_damage
            .rects()
            .iter()
            .filter_map(|rect| rect.expanded(12, 12, bounds))
            .collect::<Vec<_>>();
        let pairwise_intersections = expanded_source
            .iter()
            .flat_map(|left| {
                new.rects()
                    .iter()
                    .filter_map(|right| left.intersect(*right))
            })
            .count();
        assert!(pairwise_intersections > MAX_EFFECT_REGION_RECTS);

        let plan = plan_effect_damage(EffectFootprint::symmetric(12), &new, &source_damage, bounds);
        let corner = (500, 100);
        assert!(!new.contains_point(corner.0, corner.1));
        assert!(!plan.output_damage.contains_point(corner.0, corner.1));
        let fallback = plan
            .output_clip_fallback
            .expect("rounded transition should exercise the bounded clip fallback");
        assert_eq!(fallback.input_rect_count, 66);
        assert_eq!(fallback.clip_rect_count, 33);
    }

    #[test]
    fn bounded_intersection_overflow_returns_authoritative_clip() {
        let mut fragmented = EffectRegion::empty();
        for index in 0..MAX_EFFECT_REGION_RECTS {
            fragmented.push(EffectRect::new(0, index as i32, 500 + index as u32, 200).unwrap());
        }
        let mut clip = EffectRegion::from_rect(EffectRect::new(0, 0, 1, 200).unwrap());
        clip.push(EffectRect::new(400, 0, 1, 200).unwrap());

        let result = fragmented.intersect_bounded_within(&clip);

        assert_eq!(result, clip);
        assert!(!result.contains_point(200, 0));
    }

    #[test]
    fn bounded_intersection_reports_overflow_without_bbox_coalescing() {
        let mut fragmented = EffectRegion::empty();
        for index in 0..MAX_EFFECT_REGION_RECTS {
            fragmented.push(EffectRect::new(0, index as i32, 500 + index as u32, 200).unwrap());
        }
        let mut clip = EffectRegion::from_rect(EffectRect::new(0, 0, 1, 200).unwrap());
        clip.push(EffectRect::new(400, 0, 1, 200).unwrap());

        let result = fragmented.intersect_bounded_within_result(&clip);

        assert!(result.overflowed);
        assert_eq!(result.input_rect_count, MAX_EFFECT_REGION_RECTS);
        assert_eq!(result.clip_rect_count, 2);
        assert_eq!(result.region, clip);
    }

    #[test]
    fn internal_work_union_may_coalesce_but_stays_bounded() {
        let mut work = EffectRegion::empty();
        for index in 0..MAX_EFFECT_REGION_RECTS {
            work.push(EffectRect::new(index as i32 * 2, 0, 1, 1).unwrap());
        }
        let additional = EffectRegion::from_rect(
            EffectRect::new(MAX_EFFECT_REGION_RECTS as i32 * 2, 0, 1, 1).unwrap(),
        );

        let (result, coalesced) = work.union_with_diagnostics(&additional);

        assert!(coalesced);
        assert!(result.rects().len() <= MAX_EFFECT_REGION_RECTS);
        assert!(result.contains_point(0, 0));
        assert!(result.contains_point(MAX_EFFECT_REGION_RECTS as i32 * 2, 0));
    }

    #[test]
    fn exact_intersection_preserves_disjoint_region_holes() {
        let mut visible = EffectRegion::from_rect(EffectRect::new(0, 0, 10, 4).unwrap());
        visible.push(EffectRect::new(20, 0, 10, 4).unwrap());
        let source = EffectRegion::from_rect(EffectRect::new(0, 0, 30, 4).unwrap());
        let plan = plan_effect_damage(
            EffectFootprint::ZERO,
            &visible,
            &source,
            EffectRect::new(0, 0, 40, 10).unwrap(),
        );
        assert!(plan.output_damage.contains_point(5, 2));
        assert!(!plan.output_damage.contains_point(15, 2));
        assert!(plan.output_damage.contains_point(25, 2));
    }

    fn assert_region_is_subset_of(region: &EffectRegion, clip: &EffectRegion) {
        assert!(
            region.bounding_rect().is_some(),
            "test region must be bounded"
        );
        for rect in region.rects() {
            for y in rect.y..rect.bottom() {
                for x in rect.x..rect.right() {
                    assert!(
                        clip.contains_point(x, y),
                        "({x}, {y}) escaped the authoritative clip"
                    );
                }
            }
        }
    }

    #[test]
    fn rounded_region_variants_keep_final_damage_inside_authoritative_shape() {
        let bounds = EffectRect::new(0, 0, 800, 300).unwrap();
        let cases = [
            (
                rounded_test_region(100, 60, 500, 80, 20, 16),
                rounded_test_region(100, 60, 500, 80, 20, 16),
            ),
            (
                rounded_test_region(100, 60, 650, 80, 20, 16),
                rounded_test_region(100, 60, 500, 80, 20, 16)
                    .union(&rounded_test_region(100, 60, 650, 80, 20, 16)),
            ),
            (
                rounded_test_region(100, 60, 500, 80, 20, 16),
                rounded_test_region(100, 60, 650, 80, 20, 16)
                    .union(&rounded_test_region(100, 60, 500, 80, 20, 16)),
            ),
            (
                rounded_test_region(100, 60, 500, 80, 28, 16),
                rounded_test_region(100, 60, 500, 80, 20, 16),
            ),
            (
                rounded_test_region(220, 100, 500, 80, 20, 16),
                rounded_test_region(100, 60, 500, 80, 20, 16),
            ),
            (
                rounded_test_region(-10, 60, 500, 80, 20, 16),
                rounded_test_region(-10, 60, 500, 80, 20, 16),
            ),
        ];

        for (visible, source_damage) in cases {
            let plan = plan_effect_damage(
                EffectFootprint::symmetric(12),
                &visible,
                &source_damage,
                bounds,
            );
            assert_region_is_subset_of(&plan.output_damage, &plan.dependency_region);
        }
    }

    #[test]
    fn near_protocol_budget_fragmented_repair_falls_back_to_disconnected_clip() {
        let mut visible = EffectRegion::empty();
        for index in 0..48 {
            visible.push(EffectRect::new(0, index * 2, 80, 1).unwrap());
            visible.push(EffectRect::new(200, index * 2, 80, 1).unwrap());
        }
        let mut fragmented_repair = EffectRegion::empty();
        for index in 0..MAX_EFFECT_REGION_RECTS {
            fragmented_repair
                .push(EffectRect::new(index as i32, 0, 300 - index as u32, 96).unwrap());
        }
        let plan = plan_effect_damage(
            EffectFootprint::ZERO,
            &visible,
            &fragmented_repair,
            EffectRect::new(0, 0, 300, 100).unwrap(),
        );

        assert_eq!(plan.output_damage, visible);
        assert!(!plan.output_damage.contains_point(100, 50));
        assert!(plan.output_damage.contains_point(0, 0));
        assert!(plan.output_damage.contains_point(200, 0));
    }

    #[test]
    fn dependency_influence_reaches_higher_blur_capture_padding() {
        let lower = EffectRegion::from_rect(EffectRect::new(90, 90, 5, 5).unwrap());
        let higher_visible = EffectRegion::from_rect(EffectRect::new(100, 100, 10, 10).unwrap());
        let higher = plan_effect_damage(
            EffectFootprint::symmetric(12),
            &higher_visible,
            &higher_visible,
            EffectRect::new(0, 0, 200, 200).unwrap(),
        );
        assert!(!lower.intersects(&higher_visible));
        assert!(lower.intersects(&higher.capture_region));
    }

    #[test]
    fn subtraction_preserves_transparent_sides() {
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 10, 10).unwrap());
        let opaque = EffectRegion::from_rect(EffectRect::new(2, 2, 6, 6).unwrap());
        let result = candidate.subtract(&opaque);
        assert!(!result.contains_point(5, 5));
        assert!(result.contains_point(1, 5));
        assert!(result.contains_point(8, 5));
        assert!(result.contains_point(5, 1));
        assert!(result.contains_point(5, 8));
    }

    #[test]
    fn subtraction_is_deterministic_for_multiple_opaque_rectangles() {
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 20, 10).unwrap());
        let mut opaque = EffectRegion::from_rect(EffectRect::new(0, 0, 5, 10).unwrap());
        opaque.push(EffectRect::new(10, 0, 5, 10).unwrap());
        assert_eq!(
            candidate.subtract(&opaque).rects(),
            &[
                EffectRect::new(5, 0, 5, 10).unwrap(),
                EffectRect::new(15, 0, 5, 10).unwrap(),
            ]
        );
    }

    #[test]
    fn full_and_empty_exclusion_have_expected_results() {
        let candidate = EffectRegion::from_rect(EffectRect::new(0, 0, 10, 10).unwrap());
        assert!(candidate.subtract(&candidate).is_empty());
        assert_eq!(candidate.subtract(&EffectRegion::empty()), candidate);
    }

    fn test_rects(seed: u64, count: usize) -> Vec<EffectRect> {
        let mut state = seed;
        let mut next = move |modulo: u64| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) % modulo
        };
        (0..count)
            .map(|_| {
                EffectRect::new(
                    next(48) as i32,
                    next(48) as i32,
                    1 + next(24) as u32,
                    1 + next(24) as u32,
                )
                .unwrap()
            })
            .collect()
    }

    #[test]
    fn band_disjointification_matches_coverage_without_overlap() {
        for seed in 0..200 {
            let mut region = EffectRegion::empty();
            for rect in test_rects(seed, 1 + (seed % 12) as usize) {
                region.push(rect);
            }
            let result = region.disjoint_bounded();
            assert!(!result.overflowed);
            let rects = result.region.rects();
            for (index, rect) in rects.iter().enumerate() {
                for other in &rects[index + 1..] {
                    assert!(rect.intersect(*other).is_none(), "seed {seed}");
                }
            }
            for y in -1..74 {
                for x in -1..74 {
                    assert_eq!(
                        result.region.contains_point(x, y),
                        region.contains_point(x, y),
                        "seed {seed} at {x},{y}"
                    );
                }
            }
        }
    }

    #[test]
    fn band_disjointification_keeps_disjoint_input_unchanged() {
        let mut region = EffectRegion::from_rect(EffectRect::new(0, 0, 4, 4).unwrap());
        region.push(EffectRect::new(10, 10, 4, 4).unwrap());
        let result = region.disjoint_bounded();
        assert_eq!(result.region, region);
        assert_eq!(result.overlap_fragments_generated, 0);
    }

    #[test]
    fn push_covering_keeps_coverage_and_drops_nested_rects() {
        for seed in 0..200 {
            let rects = test_rects(seed, 1 + (seed % 16) as usize);
            let mut plain = EffectRegion::empty();
            let mut covering = EffectRegion::empty();
            for rect in &rects {
                plain.push(*rect);
                covering.push_covering(*rect);
            }
            assert!(covering.rects().len() <= plain.rects().len());
            for (index, rect) in covering.rects().iter().enumerate() {
                for (other_index, other) in covering.rects().iter().enumerate() {
                    assert!(index == other_index || !rect.contains_rect(*other));
                }
            }
            for y in -1..74 {
                for x in -1..74 {
                    assert_eq!(covering.contains_point(x, y), plain.contains_point(x, y));
                }
            }
        }
    }

    /// Pushes one rect at a time with the original linear duplicate scan.
    fn sequential_push(rects: impl IntoIterator<Item = EffectRect>) -> EffectRegion {
        let mut region = EffectRegion::empty();
        for rect in rects {
            if region.conservative_full {
                break;
            }
            if region.rects.contains(&rect) {
                continue;
            }
            if region.rects.len() < MAX_EFFECT_REGION_RECTS {
                region.rects.push(rect);
                continue;
            }
            let bounds = region
                .rects
                .iter()
                .try_fold(rect, |bounds, existing| bounds.union(*existing));
            region.rects.clear();
            match bounds {
                Some(bounds) => region.rects.push(bounds),
                None => region.conservative_full = true,
            }
        }
        region
    }

    fn lcg_rects(seed: u64, count: usize, span: u32, size: u32) -> Vec<EffectRect> {
        let mut state = seed;
        let mut next = |bound: u32| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) as u32) % bound
        };
        (0..count)
            .map(|_| {
                EffectRect::new(
                    next(span) as i32,
                    next(span) as i32,
                    1 + next(size),
                    1 + next(size),
                )
                .unwrap()
            })
            .collect()
    }

    #[test]
    fn bulk_region_operations_match_sequential_push() {
        for (seed, count, span, size) in [
            (1, 10, 8, 4),
            (2, 40, 6, 3),
            (3, 200, 12, 4),
            (4, 400, 64, 16),
            (5, 1000, 20, 5),
        ] {
            let rects = lcg_rects(seed, count, span, size);
            let mut doubled = rects.clone();
            doubled.extend(rects.iter().rev().copied());
            let expected = sequential_push(doubled.iter().copied());
            let mut extended = EffectRegion::empty();
            extended.extend_rects(doubled.iter().copied());
            assert_eq!(extended, expected, "extend_rects seed {seed}");

            let mut pushed = EffectRegion::empty();
            for rect in &doubled {
                pushed.push(*rect);
            }
            assert_eq!(pushed, expected, "push seed {seed}");

            let half = doubled.len() / 2;
            let left = sequential_push(doubled[..half].iter().copied());
            let right = sequential_push(doubled[half..].iter().copied());
            assert_eq!(
                left.union(&right),
                sequential_push(left.rects.iter().chain(&right.rects).copied()),
                "union seed {seed}"
            );

            let other = sequential_push(lcg_rects(seed + 100, count / 2 + 1, span, size));
            let naive_intersection = sequential_push(
                left.rects
                    .iter()
                    .flat_map(|l| other.rects.iter().filter_map(|r| l.intersect(*r))),
            );
            assert_eq!(
                left.intersect(&other),
                naive_intersection,
                "intersect seed {seed}"
            );

            let bounded = left.intersect_bounded_within_result(&other);
            if !bounded.overflowed {
                let mut unique = Vec::new();
                for rect in left
                    .rects
                    .iter()
                    .flat_map(|l| other.rects.iter().filter_map(|r| l.intersect(*r)))
                {
                    if !unique.contains(&rect) {
                        unique.push(rect);
                    }
                }
                assert_eq!(bounded.region.rects, unique, "bounded seed {seed}");
            }
        }
    }
}

#[cfg(test)]
mod exact_occlusion_tests {
    use super::*;
    #[test]
    fn coverage_requires_the_union_without_filling_holes() {
        let target = EffectRect::new(0, 0, 100, 100).unwrap();
        let left = EffectRect::new(0, 0, 50, 100).unwrap();
        let right = EffectRect::new(50, 0, 50, 100).unwrap();
        let gap = EffectRect::new(51, 0, 49, 100).unwrap();
        assert!(occlusion_rect_fully_covered(target, &[left, right]));
        assert!(!occlusion_rect_fully_covered(target, &[left, gap]));
        assert!(!occlusion_rect_fully_covered(target, &[left; 33]));
    }
}
