//! Native video render-target policy. A resize updates the producer's pool,
//! not the decoder or the renderer process.
use super::{generated as p, invalid};
use std::{
    io,
    time::{Duration, Instant},
};

const DEBOUNCE: Duration = Duration::from_millis(150);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) type Size = (u32, u32);

pub(super) fn select(caps: &p::RenderTargetCapabilities, output: Size) -> io::Result<Size> {
    select_scaled(caps, output, false)
}
fn select_scaled(
    caps: &p::RenderTargetCapabilities,
    output: Size,
    area_limit: bool,
) -> io::Result<Size> {
    if !matches!(caps.mode, 1 | 2) || caps.revision == 0 || output.0 == 0 || output.1 == 0 {
        return Err(invalid("invalid native render target capabilities"));
    }
    let axes = [
        (
            caps.reference_width,
            caps.min_width,
            caps.max_width,
            caps.width_alignment,
        ),
        (
            caps.reference_height,
            caps.min_height,
            caps.max_height,
            caps.height_alignment,
        ),
    ];
    let mut lower = 0.0_f64;
    let mut upper = if caps.mode == 1 {
        1.0_f64
    } else {
        f64::INFINITY
    };
    for (reference, min, max, alignment) in axes {
        if reference == 0
            || min == 0
            || min > max
            || alignment == 0
            || alignment > super::protocol::MAX_EXTENT
        {
            return Err(invalid("invalid native render target axis"));
        }
        let max = (if caps.mode == 1 {
            reference.min(max)
        } else {
            max
        })
        .min(super::protocol::MAX_EXTENT)
            / alignment
            * alignment;
        let min = u64::from(min).div_ceil(u64::from(alignment)) * u64::from(alignment);
        lower = lower.max(min as f64 / f64::from(reference));
        upper = upper.min(f64::from(max) / f64::from(reference));
    }
    if lower > upper || upper <= 0.0 {
        return Err(invalid("incompatible native render target limits"));
    }
    // Keep the advertised reference ratio. Cover both output axes for
    // scalable canvases rather than using the short edge on portrait/ultrawide.
    let demand = if caps.mode == 2 && area_limit {
        ((f64::from(output.0) * f64::from(output.1))
            / (f64::from(caps.reference_width) * f64::from(caps.reference_height)))
        .sqrt()
    } else if caps.mode == 2 {
        (f64::from(output.0) / f64::from(caps.reference_width))
            .max(f64::from(output.1) / f64::from(caps.reference_height))
    } else {
        f64::from(output.0.min(output.1))
            / f64::from(caps.reference_width.min(caps.reference_height))
    };
    let scale = demand.clamp(lower, upper);
    let axis = |(reference, _, max, alignment): (u32, u32, u32, u32)| {
        let bound = (if caps.mode == 1 {
            reference.min(max)
        } else {
            max
        })
        .min(super::protocol::MAX_EXTENT)
            / alignment
            * alignment;
        let pixels = (f64::from(reference) * scale).ceil() as u64;
        (pixels.div_ceil(u64::from(alignment)) * u64::from(alignment)).min(u64::from(bound)) as u32
    };
    Ok((axis(axes[0]), axis(axes[1])))
}

fn select_canvas(caps: &p::RenderTargetCapabilities, output: Size) -> io::Result<Size> {
    // Validate all capability fields first using the established selector.
    select(caps, output)?;
    let axis = |demand: u32, min: u32, max: u32, align: u32| -> io::Result<u32> {
        let a = u64::from(align);
        let lo = u64::from(min).div_ceil(a) * a;
        let hi = u64::from(max.min(super::protocol::MAX_EXTENT)) / a * a;
        if lo > hi {
            return Err(invalid("incompatible canvas limits"));
        }
        Ok((u64::from(demand).div_ceil(a) * a).clamp(lo, hi) as u32)
    };
    Ok((
        axis(
            output.0,
            caps.min_width,
            caps.max_width,
            caps.width_alignment,
        )?,
        axis(
            output.1,
            caps.min_height,
            caps.max_height,
            caps.height_alignment,
        )?,
    ))
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Flight {
    pub revision: u64,
    pub size: Size,
    pub directive: p::BufferDirective,
    pub deadline: Instant,
    pub bound_generation: Option<u64>,
}
pub(super) struct Target {
    pub native_canvas: bool,
    pub canvas_area_limit: bool,
    pub interactive: bool,
    pub caps: Option<p::RenderTargetCapabilities>,
    pub flight: Option<Flight>,
    pub applied: Option<Size>,
    desired: Option<(Size, Instant)>,
    rejected: Option<(Size, u32)>,
    desired_count: u32,
    applied_count: u32,
    revision: u64,
}
impl Default for Target {
    fn default() -> Self {
        Self {
            native_canvas: false,
            canvas_area_limit: false,
            interactive: false,
            caps: None,
            flight: None,
            applied: None,
            desired: None,
            rejected: None,
            revision: 0,
            desired_count: 3,
            applied_count: 3,
        }
    }
}
impl Target {
    pub(super) fn desired_size(&self) -> Option<Size> {
        self.desired.map(|(size, _)| size)
    }
    pub(super) fn count(&self) -> u32 {
        self.desired_count
    }
    pub(super) fn set_count(&mut self, count: u32, now: Instant) {
        debug_assert!((3..=4).contains(&count));
        if self.desired_count != count {
            self.desired_count = count;
            if let Some((size, _)) = self.desired {
                self.desired = Some((size, now));
            }
            self.rejected = None;
        }
    }

    pub fn update(&mut self, output: Size, now: Instant) -> io::Result<()> {
        let Some(caps) = &self.caps else {
            return Ok(());
        };
        let size = if self.native_canvas && caps.mode == 2 {
            select_canvas(caps, output)?
        } else {
            select_scaled(caps, output, self.canvas_area_limit)?
        };
        if self.desired.is_none_or(|(old, _)| old != size) {
            self.desired = Some((size, now));
            self.rejected = None;
        }
        Ok(())
    }
    pub fn deadline(&self, hidden: bool) -> Option<Instant> {
        if let Some(flight) = self.flight {
            return Some(flight.deadline);
        }
        let (size, since) = self.desired?;
        if (self.applied == Some(size) && self.applied_count == self.desired_count)
            || self.rejected == Some((size, self.desired_count))
            || (hidden && self.applied.is_some())
        {
            return None;
        }
        Some(if self.applied.is_none() {
            since
        } else {
            since + DEBOUNCE
        })
    }
    pub fn begin(
        &mut self,
        mut directive: p::BufferDirective,
        hidden: bool,
        now: Instant,
    ) -> io::Result<Option<p::RenderTargetConfig>> {
        if self.flight.is_some() || self.deadline(hidden).is_none_or(|d| d > now) {
            return Ok(None);
        }
        let caps = self
            .caps
            .as_ref()
            .ok_or_else(|| invalid("missing target capabilities"))?;
        let (width, height) = self
            .desired
            .ok_or_else(|| invalid("missing desired render target"))?
            .0;
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("target revision overflow"))?;
        directive.count = self.desired_count;
        let config = p::RenderTargetConfig {
            revision: self.revision,
            capabilities_revision: caps.revision,
            width,
            height,
            fourcc: directive.format.fourcc,
            modifier: directive.format.modifier,
            plane_count: directive.format.plane_count,
            sync_mode: directive.sync_mode,
            color: directive.color,
            mem_hint: directive.mem_hint,
            count: directive.count,
            path: directive.path,
            memory_source: directive.memory_source,
        };
        self.flight = Some(Flight {
            revision: self.revision,
            size: (width, height),
            directive,
            deadline: now
                + if self.interactive {
                    Duration::from_secs(12)
                } else {
                    REQUEST_TIMEOUT
                },
            bound_generation: None,
        });
        Ok(Some(config))
    }
    pub fn bound(&mut self, generation: u64, size: Size) -> io::Result<p::BufferDirective> {
        let f = self
            .flight
            .as_mut()
            .ok_or_else(|| invalid("unsolicited target buffer pool"))?;
        if f.bound_generation.is_some() || f.size != size {
            return Err(invalid("unexpected target pool extent"));
        }
        f.bound_generation = Some(generation);
        if self.interactive {
            f.deadline = f.deadline.max(Instant::now() + Duration::from_secs(3));
        }
        Ok(f.directive)
    }
    pub fn finish(&mut self, result: &p::RenderTargetOutcome) -> io::Result<bool> {
        let f = self
            .flight
            .take()
            .ok_or_else(|| invalid("unsolicited render target result"))?;
        if result.revision != f.revision {
            return Err(invalid("render target revision mismatch"));
        }
        if result.status == 0 {
            if f.bound_generation != Some(result.pool_generation)
                || f.size != (result.width, result.height)
            {
                return Err(invalid("render target result does not match bound pool"));
            }
            self.applied = Some(f.size);
            self.applied_count = f.directive.count;
            self.rejected = None;
            Ok(true)
        } else {
            if f.bound_generation.is_some() {
                return Err(invalid("render target failed after publication"));
            }
            self.rejected = Some((f.size, f.directive.count));
            Ok(false)
        }
    }
    pub fn retry(&mut self) {
        self.rejected = None;
        self.applied = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn caps() -> p::RenderTargetCapabilities {
        p::RenderTargetCapabilities {
            revision: 1,
            reference_width: 3840,
            reference_height: 2160,
            mode: 1,
            min_width: 2,
            min_height: 2,
            max_width: 3840,
            max_height: 2160,
            width_alignment: 2,
            height_alignment: 2,
        }
    }
    #[test]
    fn scalable_canvas_covers_ultrawide_and_portrait() {
        let caps = p::RenderTargetCapabilities {
            revision: 1,
            reference_width: 1920,
            reference_height: 1080,
            mode: 2,
            min_width: 2,
            min_height: 2,
            max_width: 8192,
            max_height: 8192,
            width_alignment: 2,
            height_alignment: 2,
        };
        assert_eq!(select(&caps, (3440, 1440)).unwrap(), (3440, 1936));
        assert_eq!(select(&caps, (1080, 1920)).unwrap(), (3414, 1920));
        assert_eq!(select_canvas(&caps, (1080, 1920)).unwrap(), (1080, 1920));
        assert_eq!(
            select_scaled(&caps, (1080, 1920), true).unwrap(),
            (1920, 1080)
        );
    }
    #[test]
    fn native_extent_is_bounded_and_aligned() {
        let mut c = caps();
        assert_eq!(select(&c, (1920, 1080)).unwrap(), (1920, 1080));
        assert_eq!(select(&c, (7680, 4320)).unwrap(), (3840, 2160));
        assert_eq!(select(&c, (1280, 720)).unwrap(), (1280, 720));
        c.width_alignment = 0;
        assert!(select(&c, (1920, 1080)).is_err());
    }
    #[test]
    fn coalesces_changes_without_repeated_failed_requests() {
        let now = Instant::now();
        let mut t = Target {
            caps: Some(caps()),
            applied: Some((1920, 1080)),
            ..Default::default()
        };
        t.update((1920, 1080), now).unwrap();
        assert!(t.deadline(false).is_none());
        t.update((1280, 720), now).unwrap();
        assert_eq!(t.deadline(false), Some(now + DEBOUNCE));
        assert!(t.deadline(true).is_none());
        t.update((1600, 900), now + Duration::from_millis(50))
            .unwrap();
        assert_eq!(
            t.deadline(false),
            Some(now + Duration::from_millis(50) + DEBOUNCE)
        );
        t.rejected = Some(((1600, 900), 3));
        assert!(t.deadline(false).is_none());
    }
}
