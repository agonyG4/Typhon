use super::ViewportSourceRect;
use crate::render_backend::buffer::{
    BufferId, BufferIdentity, BufferSize, CommittedSurfaceBuffer, DmabufBufferHandle,
    SurfaceBufferSource,
};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct SurfaceCommitCounter(pub u64);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SurfaceCommitSequence(pub u64);

impl SurfaceCommitSequence {
    pub const fn initial() -> Self {
        Self(0)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DamageSince {
    Empty,
    Known(RenderableSurfaceDamage),
    HistoryLost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SurfaceDamageEntry {
    commit: SurfaceCommitCounter,
    commit_sequence: Option<SurfaceCommitSequence>,
    damage: RenderableSurfaceDamage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceDamageJournal {
    current_commit: SurfaceCommitCounter,
    entries: VecDeque<SurfaceDamageEntry>,
    capacity: usize,
}

/// Authoritative per-surface damage bounds for renderer resource sync.
///
/// `complete_since` is the journal commit from which `RenderableSurface::damage`
/// is complete through `current_commit`. Its presentation-lifetime identity is
/// validated separately from `RenderableSurface::generation`. `None` means
/// that the renderer must conservatively upload a complete SHM snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceResourceSyncState {
    pub surface_id: u32,
    pub complete_since: Option<SurfaceCommitCounter>,
    pub current_commit: SurfaceCommitCounter,
    pub authoritative: bool,
}

impl SurfaceDamageJournal {
    pub fn new(capacity: usize) -> Self {
        Self {
            current_commit: SurfaceCommitCounter::default(),
            entries: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    pub const fn current_commit(&self) -> SurfaceCommitCounter {
        self.current_commit
    }

    pub fn record(
        &mut self,
        damage: RenderableSurfaceDamage,
        width: u32,
        height: u32,
    ) -> SurfaceCommitCounter {
        self.record_with_sequence(None, damage, width, height)
    }

    pub fn record_for_surface_commit(
        &mut self,
        commit_sequence: SurfaceCommitSequence,
        damage: RenderableSurfaceDamage,
        width: u32,
        height: u32,
    ) -> SurfaceCommitCounter {
        self.record_with_sequence(Some(commit_sequence), damage, width, height)
    }

    pub(crate) fn record_with_sequence(
        &mut self,
        commit_sequence: Option<SurfaceCommitSequence>,
        damage: RenderableSurfaceDamage,
        width: u32,
        height: u32,
    ) -> SurfaceCommitCounter {
        self.current_commit = SurfaceCommitCounter(self.current_commit.0.wrapping_add(1).max(1));
        self.entries.push_back(SurfaceDamageEntry {
            commit: self.current_commit,
            commit_sequence,
            damage: damage.normalized_for_surface(width, height),
        });
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
        }
        self.current_commit
    }

    pub fn commit_counter_for_sequence(
        &self,
        commit_sequence: SurfaceCommitSequence,
    ) -> Option<SurfaceCommitCounter> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.commit_sequence == Some(commit_sequence))
            .map(|entry| entry.commit)
    }

    /// Coverage query, without cloning or merging damage rectangles.
    /// Keep the exact same journal availability predicate as damage_since.
    pub(crate) fn has_history_since(&self, last_seen: SurfaceCommitCounter) -> bool {
        last_seen == self.current_commit
            || (last_seen < self.current_commit
                && self
                    .entries
                    .front()
                    .is_none_or(|oldest| last_seen.0.saturating_add(1) >= oldest.commit.0))
    }

    pub fn damage_since(
        &self,
        last_seen: SurfaceCommitCounter,
        width: u32,
        height: u32,
    ) -> DamageSince {
        if last_seen == self.current_commit {
            return DamageSince::Empty;
        }
        if !self.has_history_since(last_seen) {
            return DamageSince::HistoryLost;
        }
        let damage = self
            .entries
            .iter()
            .filter(|entry| entry.commit > last_seen)
            .fold(RenderableSurfaceDamage::Empty, |damage, entry| {
                damage.union(entry.damage.clone(), width, height)
            });
        if damage.is_empty() {
            DamageSince::Empty
        } else {
            DamageSince::Known(damage)
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SurfaceRenderBackend {
    #[default]
    NativeWayland,
    Xwayland,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SurfaceOpaqueRegion {
    #[default]
    None,
    Full,
    Partial(Vec<SurfaceOpaqueRect>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceOpaqueRect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl SurfaceOpaqueRect {
    pub(crate) const fn new(x: i32, y: i32, width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            None
        } else {
            Some(Self {
                x,
                y,
                width,
                height,
            })
        }
    }

    pub const fn x(self) -> i32 {
        self.x
    }

    pub const fn y(self) -> i32 {
        self.y
    }

    pub const fn width(self) -> u32 {
        self.width
    }

    pub const fn height(self) -> u32 {
        self.height
    }
}

impl SurfaceOpaqueRegion {
    pub(crate) fn from_rects(
        mut rects: Vec<SurfaceOpaqueRect>,
        surface_width: u32,
        surface_height: u32,
    ) -> Self {
        rects.retain(|rect| rect.width > 0 && rect.height > 0);
        if rects.is_empty() {
            return Self::None;
        }
        if rects.len() == 1 {
            let rect = rects[0];
            let right = i64::from(rect.x).saturating_add(i64::from(rect.width));
            let bottom = i64::from(rect.y).saturating_add(i64::from(rect.height));
            if rect.x <= 0
                && rect.y <= 0
                && right >= i64::from(surface_width)
                && bottom >= i64::from(surface_height)
            {
                return Self::Full;
            }
        }
        Self::Partial(rects)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContentUvExtent {
    pub width: f32,
    pub height: f32,
    pub edge_extend: bool,
}

#[derive(Debug, Clone)]
pub struct RenderableSurface {
    pub surface_id: u32,
    pub alpha_multiplier: u32,
    pub x: i32,
    pub y: i32,
    // Logical extent of the currently committed wl_surface content.
    // Pointer resize, configure ACK, and visual window changes must not mutate it.
    pub width: u32,
    // Logical extent of the currently committed wl_surface content.
    // Pointer resize, configure ACK, and visual window changes must not mutate it.
    pub height: u32,
    pub placement: SurfacePlacement,
    pub render_backend: SurfaceRenderBackend,
    pub render_placement: Option<SurfacePlacement>,
    pub visual_clip: Option<super::render::SurfaceVisualAperture>,
    // Optional compositor-side destination extent. X11 clients can resize their
    // window before Xwayland commits a matching wl_surface buffer; keeping this
    // separate lets the renderer scale the last committed content meanwhile.
    pub render_target_size: Option<BufferSize>,
    // Fraction of the content extent drawn into the render target, from its
    // top-left corner. `None` stretches all of it over the target; below 1
    // crops, above 1 extends the edge texels or, without edge extension,
    // leaves the rest of the target uncovered. Mode transitions use it to
    // keep client content at its natural scale while the window box animates.
    pub content_uv_extent: Option<ContentUvExtent>,
    pub generation: u64,
    pub commit_sequence: SurfaceCommitSequence,
    pub buffer: CommittedSurfaceBuffer,
    pub buffer_scale: u32,
    pub buffer_transform: wayland_server::protocol::wl_output::Transform,
    pub viewport_source: Option<ViewportSourceRect>,
    pub viewport_destination: Option<BufferSize>,
    #[cfg(not(test))]
    pub opaque_region: SurfaceOpaqueRegion,
    pub damage: RenderableSurfaceDamage,
}

impl RenderableSurface {
    pub fn alpha_factor(&self) -> f32 {
        (f64::from(self.alpha_multiplier) / f64::from(u32::MAX)) as f32
    }

    pub fn alpha_is_identity(&self) -> bool {
        self.alpha_multiplier == u32::MAX
    }

    pub fn effective_alpha_capability(&self) -> crate::blur_policy::SurfaceAlphaCapability {
        if self.alpha_is_identity() {
            self.buffer.alpha_capability()
        } else {
            crate::blur_policy::SurfaceAlphaCapability::AlphaCapable
        }
    }

    #[allow(dead_code)]
    pub fn opaque_region(&self) -> SurfaceOpaqueRegion {
        self.opaque_region_ref().clone()
    }

    /// Borrow the committed opacity proof without cloning its rectangles.
    pub fn opaque_region_ref(&self) -> &SurfaceOpaqueRegion {
        if !self.alpha_is_identity() {
            return &SurfaceOpaqueRegion::None;
        }
        #[cfg(not(test))]
        {
            &self.opaque_region
        }
        #[cfg(test)]
        {
            &SurfaceOpaqueRegion::None
        }
    }

    pub(crate) fn set_opaque_region(&mut self, region: SurfaceOpaqueRegion) {
        #[cfg(not(test))]
        {
            self.opaque_region = region;
        }
        #[cfg(test)]
        let _ = region;
    }

    pub(crate) fn mark_xwayland(&mut self) {
        self.render_backend = SurfaceRenderBackend::Xwayland;
    }

    pub const fn buffer_id(&self) -> BufferId {
        self.buffer.buffer_id()
    }

    pub fn buffer_identity(&self) -> &BufferIdentity {
        self.buffer.buffer_identity()
    }

    pub const fn buffer_source(&self) -> SurfaceBufferSource {
        self.buffer.source()
    }

    pub fn cpu_pixels(&self) -> Option<&[u32]> {
        self.buffer.cpu_pixels()
    }

    pub fn dmabuf_handle(&self) -> Option<&DmabufBufferHandle> {
        self.buffer.dmabuf_handle_ref()
    }

    pub const fn buffer_size(&self) -> BufferSize {
        self.buffer.size()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderableSurfaceDamage {
    Empty,
    Full,
    Partial(Vec<SurfaceDamageRect>),
    /// The journal could not prove the damage between the sampled and
    /// presented commits. This is conservative surface-local evidence, not
    /// an authoritative full-output invalidation.
    HistoryLost,
}

impl RenderableSurfaceDamage {
    pub const fn empty() -> Self {
        Self::Empty
    }

    pub const fn full() -> Self {
        Self::Full
    }

    pub fn from_rects(rects: Vec<SurfaceDamageRect>) -> Self {
        if rects.is_empty() {
            Self::Empty
        } else {
            Self::Partial(rects)
        }
    }

    pub const fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub const fn is_full(&self) -> bool {
        matches!(self, Self::Full)
    }

    pub const fn is_history_lost(&self) -> bool {
        matches!(self, Self::HistoryLost)
    }

    pub fn normalized_for_surface(self, surface_width: u32, surface_height: u32) -> Self {
        if matches!(self, Self::HistoryLost) {
            return Self::HistoryLost;
        }
        if self.covers_surface(surface_width, surface_height) {
            return Self::Full;
        }

        match self {
            Self::Empty => Self::Empty,
            Self::Full => Self::Full,
            Self::HistoryLost => Self::HistoryLost,
            Self::Partial(rects) => {
                let clipped_rects = rects
                    .into_iter()
                    .filter_map(|rect| rect.clipped_to_surface(surface_width, surface_height))
                    .collect::<Vec<_>>();
                Self::from_rects(clipped_rects)
            }
        }
    }

    pub fn covers_surface(&self, surface_width: u32, surface_height: u32) -> bool {
        if surface_width == 0 || surface_height == 0 {
            return false;
        }

        match self {
            Self::Empty => false,
            Self::Full => true,
            Self::HistoryLost => true,
            Self::Partial(rects) => {
                let surface_pixels = u64::from(surface_width) * u64::from(surface_height);
                rects.iter().any(|rect| {
                    rect.clipped_to_surface(surface_width, surface_height)
                        .is_some_and(|rect| rect.covers_surface(surface_width, surface_height))
                }) || rects
                    .iter()
                    .filter_map(|rect| rect.clipped_to_surface(surface_width, surface_height))
                    .fold(0u64, |pixels, rect| {
                        pixels.saturating_add(u64::from(rect.width) * u64::from(rect.height))
                    })
                    >= surface_pixels
            }
        }
    }

    pub fn clipped_rects(&self, surface_width: u32, surface_height: u32) -> Vec<SurfaceDamageRect> {
        match self {
            Self::Empty => Vec::new(),
            Self::Full => vec![SurfaceDamageRect::full(surface_width, surface_height)],
            Self::HistoryLost => vec![SurfaceDamageRect::full(surface_width, surface_height)],
            Self::Partial(rects) => rects
                .iter()
                .filter_map(|rect| rect.clipped_to_surface(surface_width, surface_height))
                .collect(),
        }
    }

    pub fn union(self, other: Self, surface_width: u32, surface_height: u32) -> Self {
        match (self, other) {
            (Self::HistoryLost, _) | (_, Self::HistoryLost) => Self::HistoryLost,
            (Self::Full, _) | (_, Self::Full) => Self::Full,
            (Self::Empty, damage) | (damage, Self::Empty) => {
                damage.normalized_for_surface(surface_width, surface_height)
            }
            (Self::Partial(mut older), Self::Partial(newer)) => {
                older.extend(newer);
                Self::Partial(older).normalized_for_surface(surface_width, surface_height)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceDamageRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl SurfaceDamageRect {
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    pub fn from_wayland_rect(x: i32, y: i32, width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }

        let left = i64::from(x);
        let top = i64::from(y);
        let right = left.saturating_add(i64::from(width));
        let bottom = top.saturating_add(i64::from(height));
        if right <= 0 || bottom <= 0 {
            return None;
        }

        let clipped_left = left.max(0);
        let clipped_top = top.max(0);
        let clipped_right = right.max(clipped_left);
        let clipped_bottom = bottom.max(clipped_top);

        Some(Self {
            x: clipped_left.try_into().ok()?,
            y: clipped_top.try_into().ok()?,
            width: (clipped_right - clipped_left).try_into().ok()?,
            height: (clipped_bottom - clipped_top).try_into().ok()?,
        })
    }

    fn clipped_to_surface(self, surface_width: u32, surface_height: u32) -> Option<Self> {
        let left = self.x.min(surface_width);
        let top = self.y.min(surface_height);
        let right = self.x.saturating_add(self.width).min(surface_width);
        let bottom = self.y.saturating_add(self.height).min(surface_height);
        (right > left && bottom > top).then_some(Self {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        })
    }

    fn covers_surface(self, surface_width: u32, surface_height: u32) -> bool {
        self.x == 0 && self.y == 0 && self.width == surface_width && self.height == surface_height
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootPlacementMode {
    CascadedWindow,
    Absolute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfacePlacement {
    pub parent_surface_id: Option<u32>,
    pub local_x: i32,
    pub local_y: i32,
    pub root_mode: RootPlacementMode,
}

impl SurfacePlacement {
    pub const fn root() -> Self {
        Self {
            parent_surface_id: None,
            local_x: 0,
            local_y: 0,
            root_mode: RootPlacementMode::CascadedWindow,
        }
    }

    pub const fn root_at(local_x: i32, local_y: i32) -> Self {
        Self {
            parent_surface_id: None,
            local_x,
            local_y,
            root_mode: RootPlacementMode::CascadedWindow,
        }
    }

    pub const fn absolute_root_at(local_x: i32, local_y: i32) -> Self {
        Self {
            parent_surface_id: None,
            local_x,
            local_y,
            root_mode: RootPlacementMode::Absolute,
        }
    }

    pub const fn subsurface(parent_surface_id: u32, local_x: i32, local_y: i32) -> Self {
        Self {
            parent_surface_id: Some(parent_surface_id),
            local_x,
            local_y,
            root_mode: RootPlacementMode::CascadedWindow,
        }
    }
}

impl Default for SurfacePlacement {
    fn default() -> Self {
        Self::root()
    }
}

#[cfg(test)]
mod history_coverage_tests {
    use super::*;

    #[test]
    fn coverage_matches_damage_query_for_empty_retained_evicted_and_future_commits() {
        let mut journal = SurfaceDamageJournal::new(3);
        for n in 0..8 {
            for baseline in 0..=n + 1 {
                let baseline = SurfaceCommitCounter(baseline);
                assert_eq!(
                    journal.has_history_since(baseline),
                    !matches!(
                        journal.damage_since(baseline, 32, 32),
                        DamageSince::HistoryLost
                    )
                );
            }
            journal.record(RenderableSurfaceDamage::Full, 32, 32);
        }
    }
}
