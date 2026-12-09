//! Conservative, immutable geometry proof for future independent cursor motion.
//! A region is not a submission permit. Its domain must be revalidated by
//! the authoritative compositor, and admission must separately be revocable.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticMotionDomain {
    pub hit_generation: u64,
    pub cursor_generation: u64,
    pub lock_generation: u64,
    pub surface_id: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SemanticMotionRegion {
    domain: SemanticMotionDomain,
    bounds: [f64; 4],
}

impl SemanticMotionRegion {
    pub(super) fn new(domain: SemanticMotionDomain, bounds: [f64; 4]) -> Option<Self> {
        let [left, top, right, bottom] = bounds;
        (domain.surface_id != 0
            && bounds.iter().all(|value| value.is_finite())
            && left < right
            && top < bottom)
            .then_some(Self { domain, bounds })
    }

    pub fn domain(self) -> SemanticMotionDomain {
        self.domain
    }

    pub fn bounds(self) -> [f64; 4] {
        self.bounds
    }

    pub fn contains(self, (x, y): (f64, f64)) -> bool {
        let [left, top, right, bottom] = self.bounds;
        x.is_finite() && y.is_finite() && x > left && x < right && y > top && y < bottom
    }

    /// The open rectangle is convex: if both endpoints are strictly inside,
    /// the entire straight segment is inside. Every intermediate input sample
    /// must still be checked; never authorize a whole path by its final point.
    pub fn allows_segment(
        self,
        domain: SemanticMotionDomain,
        from: (f64, f64),
        to: (f64, f64),
    ) -> bool {
        self.domain == domain && self.contains(from) && self.contains(to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn domain() -> SemanticMotionDomain {
        SemanticMotionDomain {
            hit_generation: 1,
            cursor_generation: 2,
            lock_generation: 3,
            surface_id: 4,
        }
    }

    #[test]
    fn strict_region_rejects_edges_and_nonfinite_motion() {
        let region = SemanticMotionRegion::new(domain(), [-20.0, 10.0, 30.0, 40.0]).unwrap();
        assert!(region.allows_segment(domain(), (0.0, 20.0), (29.99, 39.99)));
        for point in [
            (-20.0, 20.0),
            (30.0, 20.0),
            (0.0, 10.0),
            (0.0, 40.0),
            (f64::NAN, 20.0),
            (0.0, f64::INFINITY),
        ] {
            assert!(!region.allows_segment(domain(), (0.0, 20.0), point));
            assert!(!region.allows_segment(domain(), point, (0.0, 20.0)));
        }
    }

    #[test]
    fn region_rejects_changed_domain() {
        let d = domain();
        let region = SemanticMotionRegion::new(d, [0.0, 0.0, 10.0, 10.0]).unwrap();
        for changed in [
            SemanticMotionDomain {
                hit_generation: 2,
                ..d
            },
            SemanticMotionDomain {
                cursor_generation: 3,
                ..d
            },
            SemanticMotionDomain {
                lock_generation: 4,
                ..d
            },
            SemanticMotionDomain { surface_id: 5, ..d },
        ] {
            assert!(!region.allows_segment(changed, (1.0, 1.0), (2.0, 2.0)));
        }
    }

    #[test]
    fn region_fails_closed_on_invalid_geometry() {
        for bounds in [
            [0.0, 0.0, 0.0, 1.0],
            [2.0, 0.0, 1.0, 1.0],
            [0.0, 0.0, 1.0, f64::INFINITY],
        ] {
            assert!(SemanticMotionRegion::new(domain(), bounds).is_none());
        }
    }
}
