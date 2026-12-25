use glow::HasContext;
use oblivion_one::compositor::{ServerFrameColor, VisualGroupId};
use std::sync::OnceLock;

use super::{OutputFramebufferOrigin, OutputRect};

pub(super) const MIN_VERTEX_BUFFER_BYTES: usize = 4096;
pub(super) const VERTEX_STRIDE: i32 = std::mem::size_of::<EglTexturedVertex>() as i32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SceneExecutionMode {
    Auto,
    Region,
    Legacy,
}

pub(super) fn parse_scene_execution_mode(value: Option<&str>) -> SceneExecutionMode {
    match value {
        Some("region") => SceneExecutionMode::Region,
        Some("legacy") => SceneExecutionMode::Legacy,
        _ => SceneExecutionMode::Auto,
    }
}

pub(super) fn scene_execution_mode() -> SceneExecutionMode {
    static MODE: OnceLock<SceneExecutionMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("TYPHON_SCENE_EXECUTION_MODE").ok();
        parse_scene_execution_mode(value.as_deref())
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct EglRect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl EglRect {
    pub(super) const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub(super) const fn x(self) -> f32 {
        self.x
    }

    pub(super) const fn y(self) -> f32 {
        self.y
    }

    pub(super) const fn width(self) -> f32 {
        self.width
    }

    pub(super) const fn height(self) -> f32 {
        self.height
    }

    pub(super) fn intersects_output_rect(self, rect: super::OutputRect) -> bool {
        let left = f64::from(self.x);
        let top = f64::from(self.y);
        let right = left + f64::from(self.width);
        let bottom = top + f64::from(self.height);
        let rect_left = f64::from(rect.x);
        let rect_top = f64::from(rect.y);
        let rect_right = rect_left + f64::from(rect.width);
        let rect_bottom = rect_top + f64::from(rect.height);
        self.width > 0.0
            && self.height > 0.0
            && rect.width > 0
            && rect.height > 0
            && right > rect_left
            && rect_right > left
            && bottom > rect_top
            && rect_bottom > top
    }

    fn intersection(self, other: Self) -> Option<Self> {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        (right > left && bottom > top).then_some(Self::new(left, top, right - left, bottom - top))
    }
}

const EMPTY_EGL_RECT: EglRect = EglRect::new(0.0, 0.0, 0.0, 0.0);
const MAX_OPAQUE_COVERAGE_PIECES: usize = 32;
const MAX_VISIBLE_REGION_PIECES: usize = MAX_OPAQUE_COVERAGE_PIECES;
const MAX_SCENE_REGION_REPAIRS: usize = 256;
const MAX_SCENE_REGION_COMMANDS: usize = 65_536;
const MAX_SCENE_REGION_CLIP_PIECES: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OcclusionPolicy {
    OrdinaryScene,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EglVisibilityDecision {
    Drawable,
    OutsideRemaining,
    Occluded,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct EglVisibilityPlanStats {
    pub(super) commands_visited: usize,
    pub(super) commands_drawable: usize,
    pub(super) commands_rejected_outside_remaining: usize,
    pub(super) commands_rejected_occluded: usize,
    pub(super) opaque_rectangles_subtracted: usize,
    pub(super) overflow_fallback: bool,
    pub(super) early_terminated: bool,
    pub(super) peak_region_pieces: usize,
}

#[derive(Debug, Clone, Copy)]
struct EglVisibleRegion {
    pieces: [EglRect; MAX_VISIBLE_REGION_PIECES],
    len: usize,
    occlusion_disabled: bool,
}

impl EglVisibleRegion {
    fn new(rect: EglRect) -> Self {
        let mut region = Self {
            pieces: [EMPTY_EGL_RECT; MAX_VISIBLE_REGION_PIECES],
            len: 0,
            occlusion_disabled: false,
        };
        if rect.width > 0.0 && rect.height > 0.0 {
            region.pieces[0] = rect;
            region.len = 1;
        }
        region
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn intersects(&self, rect: EglRect) -> bool {
        self.pieces[..self.len]
            .iter()
            .any(|piece| piece.intersection(rect).is_some())
    }

    fn subtract(&mut self, excluded: EglRect) -> bool {
        if self.occlusion_disabled || self.len == 0 {
            return true;
        }
        let mut residuals = [EMPTY_EGL_RECT; 4];
        if self.len == 1 {
            // The common unfragmented case cannot overflow. Avoid rebuilding
            // a 32-element scratch arena for an operation with at most four pieces.
            let count = subtract_rect(self.pieces[0], excluded, &mut residuals);
            self.pieces[..count].copy_from_slice(&residuals[..count]);
            self.len = count;
            return true;
        }
        let mut next = [EMPTY_EGL_RECT; MAX_VISIBLE_REGION_PIECES];
        let mut next_len = 0;
        for piece in &self.pieces[..self.len] {
            let count = subtract_rect(*piece, excluded, &mut residuals);
            if next_len + count > MAX_VISIBLE_REGION_PIECES {
                return false;
            }
            next[next_len..next_len + count].copy_from_slice(&residuals[..count]);
            next_len += count;
        }
        self.pieces[..next_len].copy_from_slice(&next[..next_len]);
        self.len = next_len;
        true
    }

    fn disable_occlusion(&mut self, repair: EglRect) {
        self.occlusion_disabled = true;
        self.len = 0;
        if repair.width > 0.0 && repair.height > 0.0 {
            self.pieces[0] = repair;
            self.len = 1;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SceneRegionFallback {
    OverlappingRepairs,
    TooManyRepairs,
    TooManyCommands,
    ClipArenaOverflow,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct SceneRegionRepairStats {
    pub(super) commands_visited: usize,
    pub(super) commands_drawable: usize,
    pub(super) commands_rejected_outside_remaining: usize,
    pub(super) commands_rejected_occluded: usize,
    pub(super) opaque_rectangles_subtracted: usize,
    pub(super) overflow_fallback: bool,
    pub(super) early_terminated: bool,
    pub(super) peak_region_pieces: usize,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct SceneRegionPlanStats {
    pub(super) input_rects: usize,
    pub(super) normalized_rects: usize,
    pub(super) outer_commands_visited: usize,
    pub(super) command_repair_tests: usize,
    pub(super) planned_commands: usize,
    pub(super) clip_pieces: usize,
    pub(super) occlusion_overflow_fallbacks: usize,
    pub(super) repairs: Vec<SceneRegionRepairStats>,
}

impl SceneRegionPlanStats {
    fn clear(&mut self) {
        self.input_rects = 0;
        self.normalized_rects = 0;
        self.outer_commands_visited = 0;
        self.command_repair_tests = 0;
        self.planned_commands = 0;
        self.clip_pieces = 0;
        self.occlusion_overflow_fallbacks = 0;
        self.repairs.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PlannedSceneCommand {
    pub(super) command_index: usize,
    pub(super) clips_start: usize,
    pub(super) clips_len: usize,
}

#[derive(Clone, Copy)]
enum SceneCommandSelection<'a> {
    All,
    Range { start: usize, end: usize },
    Indices(&'a [usize]),
}

impl SceneCommandSelection<'_> {
    fn len(self, command_count: usize) -> usize {
        match self {
            Self::All => command_count,
            Self::Range { start, end } => end.saturating_sub(start),
            Self::Indices(indices) => indices.len(),
        }
    }

    fn index_at(self, selected_index: usize, command_count: usize) -> Option<usize> {
        match self {
            Self::All => (selected_index < command_count).then_some(selected_index),
            Self::Range { start, end } => {
                (selected_index < end.saturating_sub(start)).then_some(start + selected_index)
            }
            Self::Indices(indices) => indices.get(selected_index).copied(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SceneRepairVisibility {
    repair: EglRect,
    remaining: EglVisibleRegion,
    terminated: bool,
}

/// Reusable command-major visibility plan for ordinary scene repair work.
/// Commands remain owned by `SceneRenderState`; this stores command indices
/// and bounded repair-index clips only.
#[derive(Debug, Default)]
pub(super) struct SceneRegionPlan {
    pub(super) repairs: Vec<OutputRect>,
    pub(super) commands: Vec<PlannedSceneCommand>,
    pub(super) clip_repair_indices: Vec<usize>,
    pub(super) consumer_plan: SurfaceConsumerPlan,
    pub(super) stats: SceneRegionPlanStats,
    pub(super) fallback: Option<SceneRegionFallback>,
    command_count: usize,
    has_lifecycle_markers: bool,
    repair_scratch: Vec<SceneRepairVisibility>,
    pub(super) incremental_reused_repairs: usize,
    pub(super) incremental_saved_pairs: usize,
    pub(super) spatial_skipped_commands: usize,
    pub(super) spatial_skipped_pairs: usize,
    pub(super) spatial_queries: usize,
    pub(super) spatial_index_builds: usize,
}

// The active plan plus two recently used exact plans cover typical double/
// triple-buffer damage patterns without retaining an unbounded region arena.
const MAX_CACHED_SCENE_COMMANDS: usize = 512;
const MAX_CACHED_SCENE_REPAIRS: usize = 32;
const MAX_CACHED_SCENE_CLIPS: usize = 2048;

#[derive(Debug, Default)]
pub(super) struct SceneRegionPlanCache {
    generation: u64,
    active_valid: bool,
    previous: std::collections::VecDeque<CachedSceneRegionPlan>,
    spatial_index: Option<SceneSpatialIndex>,
    spatial_attempted: bool,
    generation_misses: u8,
}

#[derive(Debug)]
struct CachedSceneRegionPlan {
    generation: u64,
    plan: SceneRegionPlan,
}

impl SceneRegionPlanCache {
    pub(super) fn invalidate(&mut self) {
        self.generation = 0;
        self.active_valid = false;
        self.previous.clear();
        self.spatial_index = None;
        self.spatial_attempted = false;
        self.generation_misses = 0;
    }

    /// Return true only when no visibility planning was performed. The caller
    /// supplies the authoritative generation of the ordered base commands.
    /// Capture selections and lifecycle scratch draws never use this cache.
    pub(super) fn prepare(
        &mut self,
        active: &mut SceneRegionPlan,
        commands: &[EglDrawCommand],
        repairs: &[OutputRect],
        generation: u64,
        enabled: bool,
    ) -> bool {
        self.prepare_with_incremental(
            active,
            commands,
            repairs,
            generation,
            enabled,
            scene_region_incremental_enabled(),
        )
    }

    fn prepare_with_incremental(
        &mut self,
        active: &mut SceneRegionPlan,
        commands: &[EglDrawCommand],
        repairs: &[OutputRect],
        generation: u64,
        enabled: bool,
        incremental: bool,
    ) -> bool {
        if !enabled
            || generation == 0
            || repairs.is_empty()
            || repairs.len() > MAX_CACHED_SCENE_REPAIRS
            || commands.len() > MAX_CACHED_SCENE_COMMANDS
        {
            self.invalidate();
            active.build(commands, repairs);
            return false;
        }
        if self.generation != generation {
            // Retire old plans logically, but retain their bounded arenas for
            // reuse. They cannot match the new generation.
            self.active_valid = false;
            self.generation = generation;
            self.spatial_index = None;
            self.spatial_attempted = false;
            self.generation_misses = 0;
            for entry in &mut self.previous {
                entry.generation = 0;
            }
        }
        if self.active_valid && active.repairs == repairs && active.is_executable_for(commands) {
            return true;
        }
        if let Some(index) = self.previous.iter().position(|entry| {
            entry.generation == generation
                && entry.plan.repairs == repairs
                && entry.plan.is_executable_for(commands)
        }) {
            let hit = self.previous.remove(index).expect("matched cache entry");
            let old = std::mem::replace(active, hit.plan);
            if self.active_valid {
                self.previous.push_front(CachedSceneRegionPlan {
                    generation,
                    plan: old,
                });
            } else if old.cacheable() {
                // Old active storage is reusable, never a valid plan.
                self.previous.push_back(CachedSceneRegionPlan {
                    generation: 0,
                    plan: old,
                });
            }
            self.active_valid = true;
            return true;
        }

        // Delay index construction until the topology has survived multiple
        // actual plan misses. Resize/animation churn stays on the old path.
        self.generation_misses = self.generation_misses.saturating_add(1);
        let previous_scan_expensive = self.active_valid
            && active.stats.outer_commands_visited >= 32
            && active.stats.outer_commands_visited >= commands.len() / 2;
        if self.active_valid {
            let scratch = if let Some(index) = self
                .previous
                .iter()
                .rposition(|entry| entry.generation == 0)
            {
                self.previous.remove(index).expect("retired arena").plan
            } else if self.previous.len() == 2 {
                self.previous.pop_back().expect("full cache").plan
            } else {
                SceneRegionPlan::default()
            };
            self.previous.push_front(CachedSceneRegionPlan {
                generation,
                plan: std::mem::replace(active, scratch),
            });
        }
        // Compare the two retained same-generation plans before materializing
        // any command masks. Ties favor the most recently used entry.
        let reuse = if incremental && repairs.len() >= 2 && commands.len() >= 16 {
            let mut best: Option<IncrementalRepairCandidate<'_>> = None;
            for entry in self
                .previous
                .iter()
                .filter(|entry| entry.generation == generation)
            {
                if let Some(candidate) =
                    IncrementalRepairCandidate::estimate(&entry.plan, commands, repairs)
                    && best
                        .as_ref()
                        .is_none_or(|old| candidate.net_score > old.net_score)
                {
                    best = Some(candidate);
                }
            }
            best.map(IncrementalRepairReuse::from_candidate)
        } else {
            None
        };
        let mut spatial_queries = 0;
        let mut spatial_index_builds = 0;
        let mut skipped = None;
        if commands.len() >= 64
            && previous_scan_expensive
            && self.generation_misses >= 3
            && scene_spatial_index_enabled()
        {
            if !self.spatial_attempted {
                self.spatial_attempted = true;
                spatial_index_builds = 1;
                self.spatial_index = SceneSpatialIndex::new(commands);
            }
            if let Some(index) = self.spatial_index.as_ref() {
                spatial_queries = 1;
                skipped = index.query(repairs);
                // Cached decisions are authoritative even in the combined path.
                // Never skip a command which has a cached drawable repair.
                if let (Some(mask), Some(reuse)) = (&mut skipped, reuse.as_ref()) {
                    for (i, &cached) in reuse.command_masks[..commands.len()].iter().enumerate() {
                        if cached != 0 {
                            mask.clear(i);
                        }
                    }
                }
            }
        }
        match (reuse.as_ref(), skipped) {
            (Some(reuse), Some(skips)) => active.build_selection::<true, true>(
                commands,
                repairs,
                SceneCommandSelection::All,
                OcclusionPolicy::OrdinaryScene,
                &[],
                Some(reuse),
                Some(skips),
            ),
            (Some(reuse), None) => active.build_selection::<true, false>(
                commands,
                repairs,
                SceneCommandSelection::All,
                OcclusionPolicy::OrdinaryScene,
                &[],
                Some(reuse),
                None,
            ),
            (None, Some(skips)) => active.build_selection::<false, true>(
                commands,
                repairs,
                SceneCommandSelection::All,
                OcclusionPolicy::OrdinaryScene,
                &[],
                None,
                Some(skips),
            ),
            (None, None) => active.build(commands, repairs),
        }
        active.spatial_queries = spatial_queries;
        active.spatial_index_builds = spatial_index_builds;
        self.active_valid = active.cacheable();
        false
    }
}

pub(super) fn scene_region_cache_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_SCENE_REGION_CACHE").as_deref() != Some(std::ffi::OsStr::new("0"))
    })
}

const SPATIAL_BLOCK_SIZE: usize = 8;
const SPATIAL_MAX_BLOCKS: usize = MAX_CACHED_SCENE_COMMANDS / SPATIAL_BLOCK_SIZE;

// Store endpoints directly, avoiding width reconstruction and rounding that
// could shrink the conservative bounding box. Blocks preserve painter order.
#[derive(Debug, Clone, Copy)]
struct SpatialBounds {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl SpatialBounds {
    fn from_rect(r: EglRect) -> Option<Self> {
        let b = Self {
            left: r.x,
            top: r.y,
            right: r.x + r.width,
            bottom: r.y + r.height,
        };
        [b.left, b.top, b.right, b.bottom]
            .iter()
            .all(|v| v.is_finite())
            .then_some(b)
    }
    // Dyadic endpoints on a 1/256 pixel grid are exactly representable
    // within this range, including differences of opposite endpoints.
    // Thus subtract_rect cannot expand the original repair by rounding.
    fn exact_grid_edges(self) -> bool {
        [self.left, self.top, self.right, self.bottom]
            .iter()
            .all(|v| v.abs() <= 32768.0 && (v * 256.0).fract() == 0.0)
    }

    fn nonempty(self) -> bool {
        self.right > self.left && self.bottom > self.top
    }
    fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
    fn area(self) -> f32 {
        (self.right - self.left).max(0.0) * (self.bottom - self.top).max(0.0)
    }

    fn intersection_area(self, other: Self) -> f32 {
        (self.right.min(other.right) - self.left.max(other.left)).max(0.0)
            * (self.bottom.min(other.bottom) - self.top.max(other.top)).max(0.0)
    }

    fn covers(self, other: Self) -> bool {
        self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }

    fn overlaps(self, other: Self) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }
}

const SPATIAL_WORDS: usize = MAX_CACHED_SCENE_COMMANDS / 64;
const SPATIAL_STRIPS: usize = 16;

#[derive(Debug, Clone, Copy)]
struct SpatialSkipMask([u64; SPATIAL_WORDS]);
impl SpatialSkipMask {
    fn clear(&mut self, i: usize) {
        self.0[i / 64] &= !(1u64 << (i % 64));
    }
    fn skip_run(&self, end: usize) -> usize {
        let last = end - 1;
        let bits = last % 64 + 1;
        (self.0[last / 64] << (64 - bits)).leading_ones() as usize
    }
}

/// Axis-strip bitsets are independent of painter order. A query intersects
/// the two axis masks and unions candidate commands across repair rectangles.
#[derive(Debug)]
struct SpatialStripIndex {
    x: [[u64; SPATIAL_WORDS]; SPATIAL_STRIPS],
    y: [[u64; SPATIAL_WORDS]; SPATIAL_STRIPS],
    x_edges: [f32; SPATIAL_STRIPS + 1],
    y_edges: [f32; SPATIAL_STRIPS + 1],
}
impl SpatialStripIndex {
    fn edges(low: f32, high: f32) -> [f32; SPATIAL_STRIPS + 1] {
        std::array::from_fn(|i| {
            if i == SPATIAL_STRIPS {
                high
            } else {
                (f64::from(low)
                    + (f64::from(high) - f64::from(low)) * i as f64 / SPATIAL_STRIPS as f64)
                    as f32
            }
        })
    }
    fn new(scene: SpatialBounds, commands: &[EglDrawCommand]) -> Self {
        let mut index = Self {
            x: [[0; SPATIAL_WORDS]; SPATIAL_STRIPS],
            y: [[0; SPATIAL_WORDS]; SPATIAL_STRIPS],
            x_edges: Self::edges(scene.left, scene.right),
            y_edges: Self::edges(scene.top, scene.bottom),
        };
        for (i, cmd) in commands.iter().enumerate() {
            let Some(b) = cmd
                .visible_bounds()
                .and_then(SpatialBounds::from_rect)
                .filter(|b| b.nonempty())
            else {
                continue;
            };
            let word = i / 64;
            let bit = 1u64 << (i % 64);
            for k in 0..SPATIAL_STRIPS {
                if b.left <= index.x_edges[k + 1] && index.x_edges[k] <= b.right {
                    index.x[k][word] |= bit;
                }
                if b.top <= index.y_edges[k + 1] && index.y_edges[k] <= b.bottom {
                    index.y[k][word] |= bit;
                }
            }
        }
        index
    }
    fn query(&self, bounds: &[Option<SpatialBounds>], command_count: usize) -> SpatialSkipMask {
        let words = command_count.div_ceil(64);
        let mut candidates = [0u64; SPATIAL_WORDS];
        for b in bounds.iter().flatten() {
            let mut x = [0u64; SPATIAL_WORDS];
            let mut y = [0u64; SPATIAL_WORDS];
            for k in 0..SPATIAL_STRIPS {
                if b.left <= self.x_edges[k + 1] && self.x_edges[k] <= b.right {
                    for w in 0..words {
                        x[w] |= self.x[k][w];
                    }
                }
                if b.top <= self.y_edges[k + 1] && self.y_edges[k] <= b.bottom {
                    for w in 0..words {
                        y[w] |= self.y[k][w];
                    }
                }
            }
            for w in 0..words {
                candidates[w] |= x[w] & y[w];
            }
        }
        let mut skipped = SpatialSkipMask(candidates.map(|w| !w));
        if command_count % 64 != 0 {
            skipped.0[words - 1] &= (1u64 << (command_count % 64)) - 1;
        }
        skipped.0[words..].fill(0);
        skipped
    }
}

#[derive(Debug)]
struct SceneSpatialIndex {
    blocks: [Option<SpatialBounds>; SPATIAL_MAX_BLOCKS],
    scene_bounds: Option<SpatialBounds>,
    block_count: usize,
    command_count: usize,
    strips: Option<Box<SpatialStripIndex>>,
}

impl SceneSpatialIndex {
    fn new(commands: &[EglDrawCommand]) -> Option<Self> {
        if commands.len() < 64 || commands.len() > MAX_CACHED_SCENE_COMMANDS {
            return None;
        }
        let mut index = Self {
            blocks: [None; SPATIAL_MAX_BLOCKS],
            scene_bounds: None,
            block_count: commands.len().div_ceil(SPATIAL_BLOCK_SIZE),
            command_count: commands.len(),
            strips: None,
        };
        for (i, command) in commands.iter().enumerate() {
            if matches!(command.layer, EglDrawLayer::LifecycleOverlay(_)) {
                return None;
            }
            // Reject unusual geometry, rather than rely on NaN min/max behavior.
            SpatialBounds::from_rect(command.bounds)?;
            if let Some(clip) = command.presentation_clip {
                if !SpatialBounds::from_rect(clip)?.exact_grid_edges() {
                    return None;
                }
            }
            for opaque in &command.opaque_regions {
                if !SpatialBounds::from_rect(*opaque)?.exact_grid_edges() {
                    return None;
                }
            }
            let Some(visible) = command.visible_bounds() else {
                continue;
            };
            let b = SpatialBounds::from_rect(visible)?;
            if !b.nonempty() {
                continue;
            }
            let block = &mut index.blocks[i / SPATIAL_BLOCK_SIZE];
            *block = Some(block.map_or(b, |old| old.union(b)));
            index.scene_bounds = Some(index.scene_bounds.map_or(b, |old| old.union(b)));
        }
        let scene = index.scene_bounds?;
        // If most blocks span the entire scene, no nonempty damage within
        // that scene can skip enough of them. Avoid repeated futile queries.
        let global_blocks = index.blocks[..index.block_count]
            .iter()
            .flatten()
            .filter(|b| b.covers(scene))
            .count();
        let broad_blocks = index.blocks[..index.block_count]
            .iter()
            .flatten()
            .filter(|b| b.area() >= scene.area() * 0.20)
            .count();
        if broad_blocks * 2 >= index.block_count {
            let global_commands = commands
                .iter()
                .filter(|c| {
                    c.visible_bounds()
                        .and_then(SpatialBounds::from_rect)
                        .is_some_and(|b| b.covers(scene))
                })
                .count();
            if global_commands * 2 > commands.len() {
                return None;
            }
            index.strips = Some(Box::new(SpatialStripIndex::new(scene, commands)));
        } else if global_blocks * 2 > index.block_count {
            return None;
        }
        Some(index)
    }

    fn query(&self, repairs: &[OutputRect]) -> Option<SpatialSkipMask> {
        if repairs.is_empty() || repairs.len() > 8 {
            return None;
        }
        let scene = self.scene_bounds?;
        let mut bounds = [None; 8];
        let mut repair_area = 0.0;
        for (i, r) in repairs.iter().enumerate() {
            let b = SpatialBounds::from_rect(EglRect::new(
                r.x as f32,
                r.y as f32,
                r.width as f32,
                r.height as f32,
            ))?;
            if !b.nonempty() || !b.exact_grid_edges() {
                return None;
            }
            repair_area += scene.intersection_area(b);
            bounds[i] = Some(b);
        }
        if repair_area >= scene.area() * 0.5 {
            return None;
        }
        let mut skipped = SpatialSkipMask([0; SPATIAL_WORDS]);
        let mut skipped_commands = 0;
        for (i, block) in self.blocks[..self.block_count].iter().enumerate() {
            if block.is_none_or(|b| {
                bounds[..repairs.len()]
                    .iter()
                    .flatten()
                    .all(|r| !b.overlaps(*r))
            }) {
                let start = i * SPATIAL_BLOCK_SIZE;
                let count = (self.command_count - start).min(SPATIAL_BLOCK_SIZE);
                skipped.0[start / 64] |= ((1u64 << count) - 1) << (start % 64);
                skipped_commands += count;
            }
        }
        // A broad query must not pay a second scan for negligible savings.
        if skipped_commands >= 32 && skipped_commands * 2 >= self.command_count {
            return Some(skipped);
        }
        let mask = self
            .strips
            .as_ref()?
            .query(&bounds[..repairs.len()], self.command_count);
        let count = mask
            .0
            .iter()
            .map(|w| w.count_ones() as usize)
            .sum::<usize>();
        (count >= 32 && count * 2 >= self.command_count).then_some(mask)
    }
}

fn scene_spatial_index_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_SCENE_SPATIAL_INDEX").as_deref() != Some(std::ffi::OsStr::new("0"))
    })
}

fn scene_region_incremental_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_INCREMENTAL_OCCLUSION").as_deref()
            != Some(std::ffi::OsStr::new("0"))
    })
}

/// Exact per-repair decisions from the same ordered command generation.
/// Stack-bounded masks contain only indices, never client buffers or GL state.
struct IncrementalRepairReuse<'a> {
    source: &'a SceneRegionPlan,
    old_for_new: [Option<usize>; MAX_CACHED_SCENE_REPAIRS],
    command_masks: [u32; MAX_CACHED_SCENE_COMMANDS],
    matched: usize,
    saved_pairs: usize,
    outer_visits: usize,
}

/// Estimate avoided work in inexpensive intersection-equivalent units.
/// This is deliberately conservative: dense translucent scenes have cheap
/// single-piece tests but still pay to scan and remap every old clip.
struct IncrementalRepairCandidate<'a> {
    source: &'a SceneRegionPlan,
    old_for_new: [Option<usize>; MAX_CACHED_SCENE_REPAIRS],
    old_to_new: [u32; MAX_CACHED_SCENE_REPAIRS],
    matched: usize,
    saved_pairs: usize,
    outer_visits: usize,
    net_score: usize,
}

impl<'a> IncrementalRepairCandidate<'a> {
    fn estimate(
        source: &'a SceneRegionPlan,
        commands: &[EglDrawCommand],
        repairs: &[OutputRect],
    ) -> Option<Self> {
        // Reject inexpensive or ineligible source plans before matching rects.
        if source.stats.command_repair_tests < 32
            || source.has_lifecycle_markers
            || !source.is_executable_for(commands)
            || source.repairs.len() > MAX_CACHED_SCENE_REPAIRS
            || repairs.len() < 2
            || repairs.len() > MAX_CACHED_SCENE_REPAIRS
            || commands.len() < 16
            || commands.len() > MAX_CACHED_SCENE_COMMANDS
        {
            return None;
        }
        let mut old_for_new = [None; MAX_CACHED_SCENE_REPAIRS];
        let mut old_to_new = [0u32; MAX_CACHED_SCENE_REPAIRS];
        let mut matched = 0;
        let mut saved_pairs = 0;
        let mut outer_visits = 0;
        let mut avoided_work = 0usize;
        for (index, repair) in repairs.iter().enumerate() {
            if let Some(old) = source.repairs.iter().position(|r| r == repair) {
                let stats = &source.stats.repairs[old];
                old_for_new[index] = Some(old);
                old_to_new[old] |= 1u32 << index;
                matched += 1;
                saved_pairs += stats.commands_visited;
                outer_visits = outer_visits.max(stats.commands_visited);
                // Region subtraction and fragmented remaining regions are
                // substantially more expensive than a single rectangle test.
                let fragmentation = stats.peak_region_pieces.saturating_sub(1).min(4);
                avoided_work += stats.commands_visited
                    + 3 * stats.opaque_rectangles_subtracted
                    + stats.commands_visited * fragmentation / 2;
            }
        }
        if matched == 0 || matched * 2 < repairs.len() || saved_pairs < 32 {
            return None;
        }
        // The remapper scans ALL source clips, including unmatched ones.
        // Charge for that scan, command iteration and fixed setup.
        let remap_cost =
            16 + source.commands.len() / 2 + source.clip_repair_indices.len() / 3 + saved_pairs / 4;
        if avoided_work <= remap_cost
            || repairs.iter().any(|r| r.width == 0 || r.height == 0)
            || source.repairs.iter().any(|r| r.width == 0 || r.height == 0)
        {
            return None;
        }
        Some(Self {
            source,
            old_for_new,
            old_to_new,
            matched,
            saved_pairs,
            outer_visits,
            net_score: avoided_work - remap_cost,
        })
    }
}

impl<'a> IncrementalRepairReuse<'a> {
    fn from_candidate(candidate: IncrementalRepairCandidate<'a>) -> Self {
        let mut command_masks = [0; MAX_CACHED_SCENE_COMMANDS];
        for cmd in &candidate.source.commands {
            let mut mask = 0;
            for &old in &candidate.source.clip_repair_indices
                [cmd.clips_start..cmd.clips_start + cmd.clips_len]
            {
                mask |= candidate.old_to_new[old];
            }
            command_masks[cmd.command_index] = mask;
        }
        Self {
            source: candidate.source,
            old_for_new: candidate.old_for_new,
            command_masks,
            matched: candidate.matched,
            saved_pairs: candidate.saved_pairs,
            outer_visits: candidate.outer_visits,
        }
    }
}

impl SceneRegionPlan {
    fn cacheable(&self) -> bool {
        self.fallback.is_none()
            && !self.repairs.is_empty()
            && self.command_count <= MAX_CACHED_SCENE_COMMANDS
            && self.commands.capacity() <= MAX_CACHED_SCENE_COMMANDS
            && self.repairs.capacity() <= MAX_CACHED_SCENE_REPAIRS
            && self.repair_scratch.capacity() <= MAX_CACHED_SCENE_REPAIRS
            && self.stats.repairs.capacity() <= MAX_CACHED_SCENE_REPAIRS
            && self.clip_repair_indices.capacity() <= MAX_CACHED_SCENE_CLIPS
            && self.consumer_plan.surface_ids.capacity() <= MAX_CACHED_SCENE_CLIPS
    }

    pub(super) fn clear_for_legacy(&mut self) {
        self.clear_for_build();
    }

    pub(super) fn build(&mut self, commands: &[EglDrawCommand], repairs: &[OutputRect]) {
        self.build_selected(commands, repairs, None, OcclusionPolicy::OrdinaryScene);
    }

    pub(super) fn build_range(
        &mut self,
        commands: &[EglDrawCommand],
        repairs: &[OutputRect],
        start: usize,
        end: usize,
        occlusion_policy: OcclusionPolicy,
    ) {
        let end = end.min(commands.len());
        let start = start.min(end);
        self.build_selection::<false, false>(
            commands,
            repairs,
            SceneCommandSelection::Range { start, end },
            occlusion_policy,
            &[],
            None,
            None,
        );
    }

    pub(super) fn build_selected(
        &mut self,
        commands: &[EglDrawCommand],
        repairs: &[OutputRect],
        selected_indices: Option<&[usize]>,
        occlusion_policy: OcclusionPolicy,
    ) {
        self.build_selection::<false, false>(
            commands,
            repairs,
            selected_indices.map_or(SceneCommandSelection::All, SceneCommandSelection::Indices),
            occlusion_policy,
            &[],
            None,
            None,
        );
    }

    pub(super) fn build_capture_selected(
        &mut self,
        commands: &[EglDrawCommand],
        repairs: &[OutputRect],
        selected_indices: &[usize],
        unclipped_visual_groups: &[VisualGroupId],
    ) {
        self.build_selection::<false, false>(
            commands,
            repairs,
            SceneCommandSelection::Indices(selected_indices),
            OcclusionPolicy::Disabled,
            unclipped_visual_groups,
            None,
            None,
        );
    }

    fn build_selection<const INCREMENTAL: bool, const SPATIAL: bool>(
        &mut self,
        commands: &[EglDrawCommand],
        repairs: &[OutputRect],
        selection: SceneCommandSelection<'_>,
        occlusion_policy: OcclusionPolicy,
        unclipped_visual_groups: &[VisualGroupId],
        reuse: Option<&IncrementalRepairReuse<'_>>,
        spatial_skips: Option<SpatialSkipMask>,
    ) {
        let spatial_skips = if SPATIAL { spatial_skips } else { None };
        let reuse = if INCREMENTAL { reuse } else { None };
        self.clear_for_build();
        self.stats.input_rects = repairs.len();
        if repairs.len() > MAX_SCENE_REGION_REPAIRS {
            self.fallback = Some(SceneRegionFallback::TooManyRepairs);
            return;
        }
        if repairs.iter().enumerate().any(|(index, repair)| {
            repairs[index + 1..]
                .iter()
                .any(|other| output_rects_overlap(*repair, *other))
        }) {
            self.fallback = Some(SceneRegionFallback::OverlappingRepairs);
            return;
        }
        if commands.len() > MAX_SCENE_REGION_COMMANDS
            || selection.len(commands.len()) > MAX_SCENE_REGION_COMMANDS
        {
            self.fallback = Some(SceneRegionFallback::TooManyCommands);
            return;
        }
        self.command_count = commands.len();
        let has_lifecycle_markers = commands
            .iter()
            .any(|command| matches!(command.layer, EglDrawLayer::LifecycleOverlay(_)));
        self.has_lifecycle_markers = has_lifecycle_markers;

        self.repairs.extend_from_slice(repairs);
        self.stats.normalized_rects = repairs.len();
        self.repair_scratch.reserve(repairs.len());
        for (repair_index, repair) in repairs.iter().enumerate() {
            let rect = EglRect::new(
                repair.x as f32,
                repair.y as f32,
                repair.width as f32,
                repair.height as f32,
            );
            let reused = reuse
                .and_then(|r| r.old_for_new[repair_index].map(|old| &r.source.stats.repairs[old]));
            self.repair_scratch.push(SceneRepairVisibility {
                repair: rect,
                remaining: EglVisibleRegion::new(rect),
                terminated: reused.is_some(),
            });
            self.stats
                .repairs
                .push(reused.cloned().unwrap_or_else(|| SceneRegionRepairStats {
                    peak_region_pieces: usize::from(rect.width > 0.0 && rect.height > 0.0),
                    ..Default::default()
                }));
        }

        if let Some(reuse) = reuse {
            self.incremental_reused_repairs = reuse.matched;
            self.incremental_saved_pairs = reuse.saved_pairs;
            self.stats.command_repair_tests = reuse.saved_pairs;
            self.stats.occlusion_overflow_fallbacks = reuse
                .old_for_new
                .iter()
                .flatten()
                .filter(|&&old| reuse.source.stats.repairs[old].overflow_fallback)
                .count();
        }
        let mut selection_end = selection.len(commands.len());
        while selection_end > 0 {
            let all_terminated = self.repair_scratch.iter().all(|state| state.terminated);
            if all_terminated
                && !has_lifecycle_markers
                && reuse.is_none_or(|r| self.stats.outer_commands_visited >= r.outer_visits)
            {
                break;
            }
            if let Some(skips) = spatial_skips.as_ref() {
                let mut count = skips.skip_run(selection_end);
                if INCREMENTAL && all_terminated {
                    count = count.min(reuse.map_or(0, |r| {
                        r.outer_visits
                            .saturating_sub(self.stats.outer_commands_visited)
                    }));
                }
                if count != 0 {
                    let start = selection_end - count;
                    // All bounds in this block miss the ORIGINAL repairs.
                    // Remaining visibility can only be a subset of those
                    // repairs (including the overflow reset), so no command
                    // can draw or change the occlusion state.
                    self.stats.outer_commands_visited += count;
                    self.spatial_skipped_commands += count;
                    for (state, stats) in self.repair_scratch.iter().zip(&mut self.stats.repairs) {
                        if !state.terminated {
                            debug_assert!(!state.remaining.is_empty());
                            stats.commands_visited += count;
                            stats.commands_rejected_outside_remaining += count;
                            self.stats.command_repair_tests += count;
                            self.spatial_skipped_pairs += count;
                        }
                    }
                    selection_end = start;
                    continue;
                }
            }
            selection_end -= 1;
            self.stats.outer_commands_visited += 1;
            let Some(command_index) = selection.index_at(selection_end, commands.len()) else {
                self.set_fallback(SceneRegionFallback::TooManyCommands);
                return;
            };
            if command_index >= commands.len() {
                self.set_fallback(SceneRegionFallback::TooManyCommands);
                return;
            }
            let command = &commands[command_index];
            let visible_bounds = if command
                .visual_group
                .is_some_and(|group| unclipped_visual_groups.contains(&group))
            {
                Some(command.bounds)
            } else {
                command.visible_bounds()
            };
            let clips_start = self.clip_repair_indices.len();
            let mut drawable = false;
            let lifecycle_marker = matches!(command.layer, EglDrawLayer::LifecycleOverlay(_));
            for (repair_index, state) in self.repair_scratch.iter_mut().enumerate() {
                if let Some(reuse) = reuse.filter(|r| r.old_for_new[repair_index].is_some()) {
                    if reuse.command_masks[command_index] & (1u32 << repair_index) != 0 {
                        drawable = true;
                        if self.clip_repair_indices.len() == MAX_SCENE_REGION_CLIP_PIECES {
                            self.set_fallback(SceneRegionFallback::ClipArenaOverflow);
                            return;
                        }
                        self.clip_repair_indices.push(repair_index);
                        if let EglDrawLayer::Surface(id) = command.layer {
                            self.consumer_plan.add_surface(id);
                        }
                    }
                    continue;
                }
                if state.terminated && !lifecycle_marker {
                    continue;
                }
                let repair_stats = &mut self.stats.repairs[repair_index];
                repair_stats.commands_visited += 1;
                if state.remaining.is_empty() && !lifecycle_marker {
                    repair_stats.early_terminated = true;
                    state.terminated = true;
                    continue;
                }
                self.stats.command_repair_tests += 1;
                let Some(visible_bounds) = visible_bounds else {
                    repair_stats.commands_rejected_outside_remaining += 1;
                    continue;
                };
                let intersects_repair = if lifecycle_marker {
                    state.repair.intersection(visible_bounds).is_some()
                } else {
                    state.remaining.intersects(visible_bounds)
                };
                if !intersects_repair {
                    repair_stats.commands_rejected_outside_remaining += 1;
                    continue;
                }

                drawable = true;
                repair_stats.commands_drawable += 1;
                if self.clip_repair_indices.len() == MAX_SCENE_REGION_CLIP_PIECES {
                    self.set_fallback(SceneRegionFallback::ClipArenaOverflow);
                    return;
                }
                self.clip_repair_indices.push(repair_index);
                if let EglDrawLayer::Surface(surface_id) = command.layer {
                    self.consumer_plan.add_surface(surface_id);
                }

                if lifecycle_marker
                    || occlusion_policy == OcclusionPolicy::Disabled
                    || state.remaining.occlusion_disabled
                {
                    continue;
                }
                for opaque_region in &command.opaque_regions {
                    let Some(opaque_region) = command
                        .presentation_clip
                        .map_or(Some(*opaque_region), |clip| {
                            opaque_region.intersection(clip)
                        })
                    else {
                        continue;
                    };
                    repair_stats.opaque_rectangles_subtracted += 1;
                    if !state.remaining.subtract(opaque_region) {
                        repair_stats.overflow_fallback = true;
                        self.stats.occlusion_overflow_fallbacks += 1;
                        state.remaining.disable_occlusion(state.repair);
                        break;
                    }
                    repair_stats.peak_region_pieces =
                        repair_stats.peak_region_pieces.max(state.remaining.len);
                    if state.remaining.is_empty() {
                        repair_stats.early_terminated = true;
                        state.terminated = true;
                        break;
                    }
                }
            }
            let clips_len = self.clip_repair_indices.len() - clips_start;
            if drawable {
                if self.commands.len() == MAX_SCENE_REGION_COMMANDS {
                    self.set_fallback(SceneRegionFallback::TooManyCommands);
                    return;
                }
                self.commands.push(PlannedSceneCommand {
                    command_index,
                    clips_start,
                    clips_len,
                });
            }
        }

        self.commands.reverse();
        for stats in &mut self.stats.repairs {
            stats.commands_rejected_occluded = selection
                .len(commands.len())
                .saturating_sub(stats.commands_drawable)
                .saturating_sub(stats.commands_rejected_outside_remaining);
        }
        self.consumer_plan.finish();
        self.stats.planned_commands = self.commands.len();
        self.stats.clip_pieces = self.clip_repair_indices.len();
    }

    #[cfg(test)]
    pub(super) fn repair_indices_for(&self, command: PlannedSceneCommand) -> &[usize] {
        &self.clip_repair_indices[command.clips_start..command.clips_start + command.clips_len]
    }

    pub(super) fn is_executable_for(&self, commands: &[EglDrawCommand]) -> bool {
        self.fallback.is_none()
            && self.command_count == commands.len()
            && commands.len() <= MAX_SCENE_REGION_COMMANDS
            && self.commands.len() <= MAX_SCENE_REGION_COMMANDS
            && self.repairs.len() <= MAX_SCENE_REGION_REPAIRS
            && self.clip_repair_indices.len() <= MAX_SCENE_REGION_CLIP_PIECES
    }

    #[cfg(test)]
    pub(super) fn has_command_clip(&self, command_index: usize, repair_index: usize) -> bool {
        self.commands
            .iter()
            .find(|command| command.command_index == command_index)
            .is_some_and(|command| self.repair_indices_for(*command).contains(&repair_index))
    }

    pub(super) fn surface_consumers_or_legacy(
        &self,
        commands: &[EglDrawCommand],
        repairs: &[OutputRect],
    ) -> SurfaceConsumerPlan {
        if self.fallback.is_some() || self.repairs != repairs || !self.is_executable_for(commands) {
            plan_surface_consumers(commands, repairs)
        } else {
            self.consumer_plan.clone()
        }
    }

    fn clear_for_build(&mut self) {
        self.repairs.clear();
        self.commands.clear();
        self.clip_repair_indices.clear();
        self.consumer_plan.surface_ids.clear();
        self.stats.clear();
        self.fallback = None;
        self.command_count = 0;
        self.has_lifecycle_markers = false;
        self.incremental_reused_repairs = 0;
        self.incremental_saved_pairs = 0;
        self.spatial_skipped_commands = 0;
        self.spatial_skipped_pairs = 0;
        self.spatial_queries = 0;
        self.spatial_index_builds = 0;
        self.repair_scratch.clear();
    }

    fn set_fallback(&mut self, fallback: SceneRegionFallback) {
        self.fallback = Some(fallback);
        self.incremental_reused_repairs = 0;
        self.incremental_saved_pairs = 0;
        self.repairs.clear();
        self.commands.clear();
        self.clip_repair_indices.clear();
        self.consumer_plan.surface_ids.clear();
        self.stats.planned_commands = 0;
        self.stats.clip_pieces = 0;
    }
}

fn output_rects_overlap(left: OutputRect, right: OutputRect) -> bool {
    if left.width == 0 || left.height == 0 || right.width == 0 || right.height == 0 {
        return false;
    }
    let left_x = i64::from(left.x);
    let left_y = i64::from(left.y);
    let right_x = i64::from(right.x);
    let right_y = i64::from(right.y);
    left_x < right_x + i64::from(right.width)
        && right_x < left_x + i64::from(left.width)
        && left_y < right_y + i64::from(right.height)
        && right_y < left_y + i64::from(left.height)
}

/// Wallpaper pixels change independently of wl_surface commits. Only
/// subtract opaque coverage above the last substituted command. The caller
/// must exclude effects and lifecycle replays and repair the scene transition independently.
#[cfg(feature = "wallpaper-runtime")]
pub(super) fn wallpaper_exposed_damage(
    commands: &[EglDrawCommand],
    layer: EglDrawLayer,
    width: u32,
    height: u32,
) -> super::OutputDamage {
    use super::{OutputDamage, OutputRect};
    let Some(last) = commands.iter().rposition(|command| command.layer == layer) else {
        return OutputDamage::Full;
    };
    let mut exposed = EglVisibleRegion::new(EglRect::new(0.0, 0.0, width as f32, height as f32));
    for command in commands[last + 1..].iter().rev() {
        // Only ordinary surface commands carry a client opaque-region
        // promise. Never subtract overlays, shadows or synthetic effects.
        if !matches!(command.layer, EglDrawLayer::Surface(_))
            || command.shadow_mask.is_some()
            || command.surface_alpha != 1.0
        {
            continue;
        }
        for opaque in &command.opaque_regions {
            let Some(opaque) = opaque.intersection(command.bounds).and_then(|rect| {
                command
                    .presentation_clip
                    .map_or(Some(rect), |clip| rect.intersection(clip))
            }) else {
                continue;
            };
            // Round coverage inward. Fractional pixel edges must be repainted.
            let left = opaque.x.ceil();
            let top = opaque.y.ceil();
            let right = (opaque.x + opaque.width).floor();
            let bottom = (opaque.y + opaque.height).floor();
            if right <= left || bottom <= top {
                continue;
            }
            if !exposed.subtract(EglRect::new(left, top, right - left, bottom - top)) {
                return OutputDamage::Full;
            }
        }
        if exposed.is_empty() {
            break;
        }
    }
    let damage = OutputDamage::rects(
        width,
        height,
        exposed.pieces[..exposed.len].iter().map(|rect| {
            OutputRect::new(
                rect.x as i32,
                rect.y as i32,
                rect.width as u32,
                rect.height as u32,
            )
        }),
    );
    if damage.pixels(width, height) == Some(u64::from(width) * u64::from(height)) {
        OutputDamage::Full
    } else {
        damage
    }
}

pub(super) fn plan_visibility(
    commands: &[EglDrawCommand],
    repair: EglRect,
    decisions: &mut Vec<EglVisibilityDecision>,
) -> EglVisibilityPlanStats {
    decisions.clear();
    decisions.resize(commands.len(), EglVisibilityDecision::Occluded);
    let mut stats = EglVisibilityPlanStats::default();
    let mut remaining = EglVisibleRegion::new(repair);
    stats.peak_region_pieces = remaining.len;

    for (index, command) in commands.iter().enumerate() {
        if !matches!(command.layer, EglDrawLayer::LifecycleOverlay(_)) {
            continue;
        }
        stats.commands_visited += 1;
        if command
            .visible_bounds()
            .is_some_and(|bounds| repair.intersection(bounds).is_some())
        {
            decisions[index] = EglVisibilityDecision::Drawable;
            stats.commands_drawable += 1;
        } else {
            decisions[index] = EglVisibilityDecision::OutsideRemaining;
            stats.commands_rejected_outside_remaining += 1;
        }
    }

    for index in (0..commands.len()).rev() {
        let command = &commands[index];
        if matches!(command.layer, EglDrawLayer::LifecycleOverlay(_)) {
            continue;
        }
        stats.commands_visited += 1;
        if remaining.is_empty() {
            stats.early_terminated = true;
            break;
        }
        let Some(visible_bounds) = command.visible_bounds() else {
            decisions[index] = EglVisibilityDecision::OutsideRemaining;
            stats.commands_rejected_outside_remaining += 1;
            continue;
        };
        if !remaining.intersects(visible_bounds) {
            decisions[index] = EglVisibilityDecision::OutsideRemaining;
            stats.commands_rejected_outside_remaining += 1;
            continue;
        }

        decisions[index] = EglVisibilityDecision::Drawable;
        stats.commands_drawable += 1;
        if remaining.occlusion_disabled {
            continue;
        }
        for opaque_region in &command.opaque_regions {
            let Some(opaque_region) = command
                .presentation_clip
                .map_or(Some(*opaque_region), |clip| {
                    opaque_region.intersection(clip)
                })
            else {
                continue;
            };
            stats.opaque_rectangles_subtracted += 1;
            if !remaining.subtract(opaque_region) {
                stats.overflow_fallback = true;
                remaining.disable_occlusion(repair);
                break;
            }
            stats.peak_region_pieces = stats.peak_region_pieces.max(remaining.len);
            if remaining.is_empty() {
                stats.early_terminated = true;
                break;
            }
        }
        if stats.early_terminated {
            break;
        }
    }
    stats.commands_rejected_occluded = decisions
        .iter()
        .filter(|decision| **decision == EglVisibilityDecision::Occluded)
        .count();
    stats
}

pub(super) fn plan_capture_visibility(
    commands: &[EglDrawCommand],
    command_indices: &[usize],
    repair: EglRect,
    unclipped_visual_groups: &[oblivion_one::compositor::VisualGroupId],
    decisions: &mut Vec<EglVisibilityDecision>,
) -> EglVisibilityPlanStats {
    decisions.clear();
    decisions.resize(commands.len(), EglVisibilityDecision::Occluded);
    let mut stats = EglVisibilityPlanStats::default();
    for &index in command_indices {
        let Some(command) = commands.get(index) else {
            continue;
        };
        stats.commands_visited = stats.commands_visited.saturating_add(1);
        let visible_bounds = if command
            .visual_group
            .is_some_and(|group| unclipped_visual_groups.contains(&group))
        {
            Some(command.bounds)
        } else {
            command.visible_bounds()
        };
        if visible_bounds
            .and_then(|bounds| repair.intersection(bounds))
            .is_none()
        {
            stats.commands_rejected_outside_remaining =
                stats.commands_rejected_outside_remaining.saturating_add(1);
            decisions[index] = EglVisibilityDecision::OutsideRemaining;
            continue;
        }
        decisions[index] = EglVisibilityDecision::Drawable;
        stats.commands_drawable = stats.commands_drawable.saturating_add(1);
    }
    stats.commands_rejected_occluded = decisions
        .iter()
        .filter(|decision| **decision == EglVisibilityDecision::Occluded)
        .count();
    stats.peak_region_pieces = usize::from(stats.commands_drawable > 0);
    stats
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct SurfaceConsumerPlan {
    surface_ids: Vec<u32>,
}

impl SurfaceConsumerPlan {
    pub(crate) fn surface_ids(&self) -> &[u32] {
        &self.surface_ids
    }

    pub(crate) fn add_surface(&mut self, surface_id: u32) {
        self.surface_ids.push(surface_id);
    }

    pub(crate) fn extend(&mut self, other: &Self) {
        self.surface_ids.extend_from_slice(&other.surface_ids);
    }

    pub(crate) fn finish(&mut self) {
        self.surface_ids.sort_unstable();
        self.surface_ids.dedup();
    }
}

pub(super) fn plan_surface_consumers(
    commands: &[EglDrawCommand],
    repairs: &[super::OutputRect],
) -> SurfaceConsumerPlan {
    let mut plan = SurfaceConsumerPlan::default();
    let mut decisions = Vec::new();
    for repair in repairs {
        let repair = EglRect::new(
            repair.x as f32,
            repair.y as f32,
            repair.width as f32,
            repair.height as f32,
        );
        plan_visibility(commands, repair, &mut decisions);
        for (command, decision) in commands.iter().zip(&decisions) {
            if *decision == EglVisibilityDecision::Drawable
                && let EglDrawLayer::Surface(surface_id) = command.layer
            {
                plan.add_surface(surface_id);
            }
        }
    }
    plan.finish();
    plan
}

pub(crate) fn add_surface_consumers_for_command_range(
    plan: &mut SurfaceConsumerPlan,
    commands: &[EglDrawCommand],
    start: usize,
    end: usize,
    repairs: &[super::OutputRect],
) {
    for command in commands
        .get(start.min(commands.len())..end.min(commands.len()))
        .into_iter()
        .flatten()
    {
        if repairs
            .iter()
            .any(|repair| command.bounds.intersects_output_rect(*repair))
            && let EglDrawLayer::Surface(surface_id) = command.layer
        {
            plan.add_surface(surface_id);
        }
    }
}

pub(crate) fn add_surface_consumers_for_capture_indices(
    plan: &mut SurfaceConsumerPlan,
    commands: &[EglDrawCommand],
    command_indices: &[usize],
    repairs: &[super::OutputRect],
) {
    for &index in command_indices {
        let Some(command) = commands.get(index) else {
            continue;
        };
        if repairs
            .iter()
            .any(|repair| command.bounds.intersects_output_rect(*repair))
            && let EglDrawLayer::Surface(surface_id) = command.layer
        {
            plan.add_surface(surface_id);
        }
    }
}

fn subtract_rect(source: EglRect, excluded: EglRect, pieces: &mut [EglRect; 4]) -> usize {
    let Some(intersection) = source.intersection(excluded) else {
        pieces[0] = source;
        return 1;
    };
    let source_right = source.x + source.width;
    let source_bottom = source.y + source.height;
    let intersection_right = intersection.x + intersection.width;
    let intersection_bottom = intersection.y + intersection.height;
    let mut count = 0;
    if source.y < intersection.y {
        pieces[count] = EglRect::new(source.x, source.y, source.width, intersection.y - source.y);
        count += 1;
    }
    if intersection_bottom < source_bottom {
        pieces[count] = EglRect::new(
            source.x,
            intersection_bottom,
            source.width,
            source_bottom - intersection_bottom,
        );
        count += 1;
    }
    if source.x < intersection.x {
        pieces[count] = EglRect::new(
            source.x,
            intersection.y,
            intersection.x - source.x,
            intersection.height,
        );
        count += 1;
    }
    if intersection_right < source_right {
        pieces[count] = EglRect::new(
            intersection_right,
            intersection.y,
            source_right - intersection_right,
            intersection.height,
        );
        count += 1;
    }
    count
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct EglUvRect {
    top_left: [f32; 2],
    bottom_left: [f32; 2],
    bottom_right: [f32; 2],
    top_right: [f32; 2],
}

impl EglUvRect {
    pub(super) const FULL: Self = Self {
        top_left: [0.0, 0.0],
        bottom_left: [0.0, 1.0],
        bottom_right: [1.0, 1.0],
        top_right: [1.0, 0.0],
    };

    pub(super) const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            top_left: [left, top],
            bottom_left: [left, bottom],
            bottom_right: [right, bottom],
            top_right: [right, top],
        }
    }

    pub(super) const fn from_surface_uv_quad(
        quad: oblivion_one::compositor::SurfaceUvQuad,
    ) -> Self {
        Self {
            top_left: quad.top_left,
            bottom_left: quad.bottom_left,
            bottom_right: quad.bottom_right,
            top_right: quad.top_right,
        }
    }

    pub(super) fn sample(self, u: f32, v: f32) -> [f32; 2] {
        let top = [
            self.top_left[0] + (self.top_right[0] - self.top_left[0]) * u,
            self.top_left[1] + (self.top_right[1] - self.top_left[1]) * u,
        ];
        let bottom = [
            self.bottom_left[0] + (self.bottom_right[0] - self.bottom_left[0]) * u,
            self.bottom_left[1] + (self.bottom_right[1] - self.bottom_left[1]) * u,
        ];
        [
            top[0] + (bottom[0] - top[0]) * v,
            top[1] + (bottom[1] - top[1]) * v,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EglDrawLayer {
    Solid(ServerFrameColor),
    SolidRgba(u32),
    DecorationAsset(u64),
    Surface(u32),
    LifecycleOverlay(oblivion_one::presentation_animation::PresentationRetainedVisualIdentity),
    LifecycleResolvedVisual(oblivion_one::compositor::PresentationRetainedVisualPayloadId),
    /// The blurred mix that stands in for a window while it changes size.
    ResizeMorph(u32),
    Cursor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SurfaceSampling {
    ExactNearest,
    ScaledLinear,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct EglDrawCommand {
    pub(super) surface_alpha: f32,
    pub(super) layer: EglDrawLayer,
    pub(super) visual_group: Option<oblivion_one::compositor::VisualGroupId>,
    pub(super) bounds: EglRect,
    pub(super) opaque_regions: Vec<EglRect>,
    pub(super) presentation_clip: Option<EglRect>,
    pub(super) corner_mask: Option<EglCornerMask>,
    pub(super) shadow_mask: Option<EglShadowMask>,
    pub(super) vertex_start: u32,
    pub(super) vertex_count: u32,
    pub(super) sampling: SurfaceSampling,
}

/// Rounded-rectangle alpha mask in normalized device coordinates. The
/// fragment shader converts to pixels through screen-space derivatives, so the
/// same mask works for any render target that draws the scene vertices.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct EglCornerMask {
    pub(super) center: [f32; 2],
    pub(super) half: [f32; 2],
    /// Corner radius in framebuffer pixels.
    pub(super) radius: f32,
}

impl EglCornerMask {
    pub(super) fn bits(self) -> [u32; 5] {
        [
            self.center[0].to_bits(),
            self.center[1].to_bits(),
            self.half[0].to_bits(),
            self.half[1].to_bits(),
            self.radius.to_bits(),
        ]
    }
}

/// Mask for the window frame `rect` (output pixels), or `None` when the
/// radius or frame is degenerate.
pub(super) fn corner_mask_for_rect(
    rect: EglRect,
    radius: f32,
    output_width: u32,
    output_height: u32,
    framebuffer_origin: OutputFramebufferOrigin,
) -> Option<EglCornerMask> {
    if !(radius > 0.0)
        || !(rect.width > 0.0 && rect.height > 0.0)
        || output_width == 0
        || output_height == 0
    {
        return None;
    }
    let w = output_width as f32;
    let h = output_height as f32;
    let radius = radius.min(rect.width / 2.0).min(rect.height / 2.0);
    let cx = (rect.x + rect.width / 2.0) / w * 2.0 - 1.0;
    let cy_top_down = (rect.y + rect.height / 2.0) / h * 2.0 - 1.0;
    let cy = match framebuffer_origin {
        OutputFramebufferOrigin::BottomLeft => -cy_top_down,
        OutputFramebufferOrigin::TopLeftScanout => cy_top_down,
    };
    Some(EglCornerMask {
        center: [cx, cy],
        half: [rect.width / w, rect.height / h],
        radius,
    })
}

/// Drop shadow behind an ordinary window, in NDC like `EglCornerMask`. The
/// shadow rectangle is the window frame moved down by the shadow offset. The
/// window rectangle itself is cut out, so translucent windows never show
/// their own shadow through the body.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct EglShadowMask {
    pub(super) shadow_center: [f32; 2],
    pub(super) shadow_half: [f32; 2],
    pub(super) window_center: [f32; 2],
    pub(super) window_half: [f32; 2],
    /// Corner radius in framebuffer pixels, shared by both rectangles.
    pub(super) radius: f32,
    /// Falloff distance in framebuffer pixels.
    pub(super) range: f32,
    /// Falloff exponent.
    pub(super) power: f32,
}

impl EglShadowMask {
    pub(super) fn bits(self) -> [u32; 11] {
        [
            self.shadow_center[0].to_bits(),
            self.shadow_center[1].to_bits(),
            self.shadow_half[0].to_bits(),
            self.shadow_half[1].to_bits(),
            self.window_center[0].to_bits(),
            self.window_center[1].to_bits(),
            self.window_half[0].to_bits(),
            self.window_half[1].to_bits(),
            self.radius.to_bits(),
            self.range.to_bits(),
            self.power.to_bits(),
        ]
    }
}

/// The drop-shadow quad and its mask for the window `frame` (output pixels).
/// The quad is the shadow rectangle expanded by `range`, the distance over
/// which the falloff reaches zero. `None` when the radius, range or frame is
/// degenerate.
pub(super) fn shadow_for_frame(
    frame: EglRect,
    radius: f32,
    offset_y: f32,
    range: f32,
    power: f32,
    output_width: u32,
    output_height: u32,
    framebuffer_origin: OutputFramebufferOrigin,
) -> Option<(EglRect, EglShadowMask)> {
    if !(radius > 0.0)
        || !(range > 0.0)
        || !(frame.width > 0.0 && frame.height > 0.0)
        || output_width == 0
        || output_height == 0
    {
        return None;
    }
    let w = output_width as f32;
    let h = output_height as f32;
    let radius = radius.min(frame.width / 2.0).min(frame.height / 2.0);
    let shadow_rect = EglRect::new(frame.x, frame.y + offset_y, frame.width, frame.height);
    let quad = EglRect::new(
        shadow_rect.x - range,
        shadow_rect.y - range,
        shadow_rect.width + 2.0 * range,
        shadow_rect.height + 2.0 * range,
    );
    let (shadow_center, shadow_half) = ndc_center_and_half(shadow_rect, w, h, framebuffer_origin);
    let (window_center, window_half) = ndc_center_and_half(frame, w, h, framebuffer_origin);
    Some((
        quad,
        EglShadowMask {
            shadow_center,
            shadow_half,
            window_center,
            window_half,
            radius,
            range,
            power,
        },
    ))
}

fn ndc_center_and_half(
    rect: EglRect,
    width: f32,
    height: f32,
    framebuffer_origin: OutputFramebufferOrigin,
) -> ([f32; 2], [f32; 2]) {
    let cx = (rect.x + rect.width / 2.0) / width * 2.0 - 1.0;
    let cy_top_down = (rect.y + rect.height / 2.0) / height * 2.0 - 1.0;
    let cy = match framebuffer_origin {
        OutputFramebufferOrigin::BottomLeft => -cy_top_down,
        OutputFramebufferOrigin::TopLeftScanout => cy_top_down,
    };
    ([cx, cy], [rect.width / width, rect.height / height])
}

/// Remove the four `radius`-sized corner squares of `frame` from every opaque
/// region, so occlusion culling never hides what shows through a rounded
/// corner.
pub(super) fn subtract_corner_squares(regions: &mut Vec<EglRect>, frame: EglRect, radius: f32) {
    let r = radius.min(frame.width / 2.0).min(frame.height / 2.0);
    if !(r > 0.0) {
        return;
    }
    let squares = [
        EglRect::new(frame.x, frame.y, r, r),
        EglRect::new(frame.x + frame.width - r, frame.y, r, r),
        EglRect::new(frame.x, frame.y + frame.height - r, r, r),
        EglRect::new(frame.x + frame.width - r, frame.y + frame.height - r, r, r),
    ];
    for square in squares {
        let mut next = Vec::with_capacity(regions.len() + 3);
        for region in regions.drain(..) {
            let mut pieces = [EMPTY_EGL_RECT; 4];
            let count = subtract_rect(region, square, &mut pieces);
            next.extend_from_slice(&pieces[..count]);
        }
        *regions = next;
    }
}

impl EglDrawCommand {
    /// True when the client declared its whole drawn quad opaque.
    ///
    /// wl_surface.set_opaque_region is a promise that the content there is
    /// opaque, and Typhon already culls everything beneath it. Clients still
    /// commit frames whose alpha is zero inside that region (Chromium does
    /// while a page loads), so blending with the buffer's alpha would show
    /// the culled-or-not scene behind the window for a frame. Mutter treats
    /// the region as opaque when drawing; so does Typhon.
    pub(super) fn opaque_region_covers_bounds(&self) -> bool {
        const EPSILON: f32 = 0.5;
        let bounds = self.bounds;
        bounds.width > 0.0
            && bounds.height > 0.0
            && self.opaque_regions.iter().any(|rect| {
                rect.x <= bounds.x + EPSILON
                    && rect.y <= bounds.y + EPSILON
                    && rect.x + rect.width >= bounds.x + bounds.width - EPSILON
                    && rect.y + rect.height >= bounds.y + bounds.height - EPSILON
            })
    }

    fn visible_bounds(&self) -> Option<EglRect> {
        self.presentation_clip
            .map_or(Some(self.bounds), |clip| self.bounds.intersection(clip))
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(super) struct EglTexturedVertex {
    pub(super) position: [f32; 2],
    pub(super) uv: [f32; 2],
}

unsafe impl bytemuck::Zeroable for EglTexturedVertex {}
unsafe impl bytemuck::Pod for EglTexturedVertex {}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(super) struct EglLampVertex {
    pub(super) position: [f32; 2],
    pub(super) uv: [f32; 2],
}

unsafe impl bytemuck::Zeroable for EglLampVertex {}
unsafe impl bytemuck::Pod for EglLampVertex {}

#[derive(Debug, Clone, Copy)]
pub(super) struct EglLampDrawCommand {
    pub(super) layer: EglDrawLayer,
    pub(super) bounds: EglRect,
    pub(super) vertex_start: u32,
    pub(super) vertex_count: u32,
    pub(super) sampling: SurfaceSampling,
    pub(super) presentation_identity:
        oblivion_one::presentation_animation::PresentationRetainedVisualIdentity,
}

/// Read the bound texture's alpha as 1.0 when `opaque`, as the buffer's
/// alpha otherwise. Swizzle is texture state, so every binding sets it.
///
/// # Safety
/// Requires a current GL context with the target texture bound to
/// `TEXTURE_2D`.
pub(super) unsafe fn set_bound_texture_opaque_alpha(gl: &glow::Context, opaque: bool) {
    use glow::HasContext;
    let alpha = if opaque { glow::ONE } else { glow::ALPHA } as i32;
    unsafe {
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_SWIZZLE_A, alpha);
    }
}

pub(super) fn push_draw_command(
    vertices: &mut Vec<EglTexturedVertex>,
    commands: &mut Vec<EglDrawCommand>,
    layer: EglDrawLayer,
    rect: EglRect,
    output_width: u32,
    output_height: u32,
    framebuffer_origin: OutputFramebufferOrigin,
) {
    push_draw_command_with_uv(
        vertices,
        commands,
        layer,
        rect,
        EglUvRect::FULL,
        SurfaceSampling::ScaledLinear,
        output_width,
        output_height,
        framebuffer_origin,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_draw_command_with_uv(
    vertices: &mut Vec<EglTexturedVertex>,
    commands: &mut Vec<EglDrawCommand>,
    layer: EglDrawLayer,
    rect: EglRect,
    uv: EglUvRect,
    sampling: SurfaceSampling,
    output_width: u32,
    output_height: u32,
    framebuffer_origin: OutputFramebufferOrigin,
) {
    push_draw_command_with_quad(
        vertices,
        commands,
        layer,
        rect,
        uv,
        sampling,
        output_width,
        output_height,
        framebuffer_origin,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_draw_command_with_quad(
    vertices: &mut Vec<EglTexturedVertex>,
    commands: &mut Vec<EglDrawCommand>,
    layer: EglDrawLayer,
    rect: EglRect,
    uv: EglUvRect,
    sampling: SurfaceSampling,
    output_width: u32,
    output_height: u32,
    framebuffer_origin: OutputFramebufferOrigin,
) {
    let vertex_start = vertices.len() as u32;
    push_textured_quad(
        vertices,
        rect,
        uv,
        output_width,
        output_height,
        framebuffer_origin,
    );
    let vertex_count = vertices.len() as u32 - vertex_start;
    if vertex_count > 0 {
        commands.push(EglDrawCommand {
            surface_alpha: 1.0,
            layer,
            visual_group: None,
            bounds: rect,
            opaque_regions: Vec::new(),
            presentation_clip: None,
            corner_mask: None,
            shadow_mask: None,
            vertex_start,
            vertex_count,
            sampling,
        });
    }
}

pub(super) fn surface_sampling_for_plan(
    source_width: u32,
    source_height: u32,
    _target_x: i32,
    _target_y: i32,
    target_width: u32,
    target_height: u32,
    uv: EglUvRect,
) -> SurfaceSampling {
    let points = [uv.top_left, uv.bottom_left, uv.bottom_right, uv.top_right];
    let source_left = points
        .iter()
        .map(|point| f64::from(point[0]) * f64::from(source_width))
        .fold(f64::INFINITY, f64::min);
    let source_top = points
        .iter()
        .map(|point| f64::from(point[1]) * f64::from(source_height))
        .fold(f64::INFINITY, f64::min);
    let source_right = points
        .iter()
        .map(|point| f64::from(point[0]) * f64::from(source_width))
        .fold(f64::NEG_INFINITY, f64::max);
    let source_bottom = points
        .iter()
        .map(|point| f64::from(point[1]) * f64::from(source_height))
        .fold(f64::NEG_INFINITY, f64::max);
    let horizontal_extent = edge_extent(uv.top_left, uv.top_right, source_width, source_height);
    let vertical_extent = edge_extent(uv.top_left, uv.bottom_left, source_width, source_height);
    const PIXEL_TOLERANCE: f64 = 0.0001;
    let pixel_aligned = |value: f64| (value - value.round()).abs() <= PIXEL_TOLERANCE;
    let one_to_one_crop = pixel_aligned(source_left)
        && pixel_aligned(source_top)
        && pixel_aligned(source_right)
        && pixel_aligned(source_bottom)
        && (horizontal_extent - f64::from(target_width)).abs() <= PIXEL_TOLERANCE
        && (vertical_extent - f64::from(target_height)).abs() <= PIXEL_TOLERANCE
        && target_width > 0
        && target_height > 0;
    if one_to_one_crop {
        SurfaceSampling::ExactNearest
    } else {
        SurfaceSampling::ScaledLinear
    }
}

fn edge_extent(first: [f32; 2], second: [f32; 2], width: u32, height: u32) -> f64 {
    (f64::from(first[0] - second[0]).abs() * f64::from(width))
        + (f64::from(first[1] - second[1]).abs() * f64::from(height))
}

fn push_textured_quad(
    vertices: &mut Vec<EglTexturedVertex>,
    rect: EglRect,
    uv: EglUvRect,
    output_width: u32,
    output_height: u32,
    framebuffer_origin: OutputFramebufferOrigin,
) {
    if rect.width <= 0.0 || rect.height <= 0.0 || output_width == 0 || output_height == 0 {
        return;
    }

    let output_width = output_width as f32;
    let output_height = output_height as f32;
    let left = rect.x / output_width * 2.0 - 1.0;
    let right = (rect.x + rect.width) / output_width * 2.0 - 1.0;
    let (top, bottom) = match framebuffer_origin {
        OutputFramebufferOrigin::BottomLeft => (
            1.0 - rect.y / output_height * 2.0,
            1.0 - (rect.y + rect.height) / output_height * 2.0,
        ),
        OutputFramebufferOrigin::TopLeftScanout => (
            rect.y / output_height * 2.0 - 1.0,
            (rect.y + rect.height) / output_height * 2.0 - 1.0,
        ),
    };

    vertices.extend_from_slice(&[
        EglTexturedVertex {
            position: [left, top],
            uv: uv.top_left,
        },
        EglTexturedVertex {
            position: [left, bottom],
            uv: uv.bottom_left,
        },
        EglTexturedVertex {
            position: [right, bottom],
            uv: uv.bottom_right,
        },
        EglTexturedVertex {
            position: [left, top],
            uv: uv.top_left,
        },
        EglTexturedVertex {
            position: [right, bottom],
            uv: uv.bottom_right,
        },
        EglTexturedVertex {
            position: [right, top],
            uv: uv.top_right,
        },
    ]);
}

#[cfg(test)]
mod tests {
    #[test]
    fn visible_region_keeps_dense_prefix_and_overflow_is_atomic() {
        let repair = EglRect::new(0.0, 0.0, 100.0, 100.0);
        let mut region = EglVisibleRegion::new(repair);
        assert!(region.subtract(EglRect::new(25.0, 25.0, 50.0, 50.0)));
        assert_eq!(region.len, 4);
        assert!(!region.intersects(EglRect::new(30.0, 30.0, 10.0, 10.0)));
        assert!(region.subtract(repair));
        assert!(region.is_empty());
        assert!(!region.intersects(repair));
        assert!(region.subtract(repair));

        let mut region = EglVisibleRegion::new(repair);
        let mut overflow = false;
        for row in 0..6 {
            for col in 0..6 {
                let before = region;
                if !region.subtract(EglRect::new(col as f32 * 16.0, row as f32 * 16.0, 8.0, 8.0)) {
                    assert_eq!(region.len, before.len);
                    assert_eq!(region.pieces[..region.len], before.pieces[..before.len]);
                    region.disable_occlusion(repair);
                    assert_eq!(region.len, 1);
                    assert!(region.subtract(repair));
                    assert_eq!(region.pieces[..region.len], [repair]);
                    overflow = true;
                    break;
                }
            }
            if overflow {
                break;
            }
        }
        assert!(overflow);
    }

    #[test]
    fn corner_squares_are_removed_from_opaque_regions() {
        let frame = EglRect::new(0.0, 0.0, 100.0, 60.0);
        let mut regions = vec![frame];
        subtract_corner_squares(&mut regions, frame, 10.0);
        let covered = |x: f32, y: f32| {
            regions
                .iter()
                .any(|r| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)
        };
        assert!(!covered(2.0, 2.0) && !covered(97.0, 2.0));
        assert!(!covered(2.0, 57.0) && !covered(97.0, 57.0));
        assert!(covered(50.0, 30.0) && covered(50.0, 2.0) && covered(2.0, 30.0));
        let area: f32 = regions.iter().map(|r| r.width * r.height).sum();
        assert!((area - (6000.0 - 400.0)).abs() < 0.01);
    }

    #[test]
    fn shadow_quad_is_offset_expanded_and_cuts_out_the_window() {
        let frame = EglRect::new(100.0, 50.0, 200.0, 100.0);
        let (quad, shadow) = shadow_for_frame(
            frame,
            12.0,
            8.0,
            28.0,
            3.0,
            1000,
            500,
            OutputFramebufferOrigin::TopLeftScanout,
        )
        .expect("shadow for a healthy frame");
        // Shadow rectangle is (100, 58, 200, 100); the quad adds the range on every side.
        assert_eq!(
            (quad.x, quad.y, quad.width, quad.height),
            (72.0, 30.0, 256.0, 156.0)
        );
        assert_eq!(shadow.radius, 12.0);
        assert_eq!((shadow.range, shadow.power), (28.0, 3.0));
        assert!((shadow.window_center[0] - -0.6).abs() < 1e-6);
        assert!((shadow.window_center[1] - (-0.6)).abs() < 1e-6);
        assert!((shadow.window_half[0] - 0.2).abs() < 1e-6);
        assert!((shadow.window_half[1] - 0.2).abs() < 1e-6);
        // The shadow centre sits 8 px lower than the window centre.
        assert!((shadow.shadow_center[1] - (-0.568)).abs() < 1e-6);
        assert_eq!(shadow.shadow_center[0], shadow.window_center[0]);
    }

    #[test]
    fn shadow_is_dropped_for_square_or_empty_frames() {
        let frame = EglRect::new(0.0, 0.0, 64.0, 64.0);
        let origin = OutputFramebufferOrigin::BottomLeft;
        assert!(shadow_for_frame(frame, 0.0, 8.0, 28.0, 3.0, 128, 128, origin).is_none());
        assert!(shadow_for_frame(frame, 12.0, 8.0, 0.0, 3.0, 128, 128, origin).is_none());
        assert!(
            shadow_for_frame(
                EglRect::new(0.0, 0.0, 0.0, 64.0),
                12.0,
                8.0,
                28.0,
                3.0,
                128,
                128,
                origin
            )
            .is_none()
        );
        assert!(shadow_for_frame(frame, 12.0, 8.0, 28.0, 3.0, 0, 128, origin).is_none());
    }

    use super::*;
    use crate::egl_renderer::{OutputFramebufferOrigin, OutputRect};

    fn quad_vertices(rect: EglRect, origin: OutputFramebufferOrigin) -> Vec<EglTexturedVertex> {
        let mut vertices = Vec::new();
        push_textured_quad(&mut vertices, rect, EglUvRect::FULL, 20, 100, origin);
        vertices
    }

    fn assert_y_bounds(vertices: &[EglTexturedVertex], top: f32, bottom: f32) {
        assert_eq!(vertices.len(), 6);
        assert!((vertices[0].position[1] - top).abs() < f32::EPSILON);
        assert!((vertices[1].position[1] - bottom).abs() < f32::EPSILON);
    }

    #[test]
    fn bottom_left_origin_maps_logical_top_using_legacy_ndc() {
        let vertices = quad_vertices(
            EglRect::new(0.0, 0.0, 20.0, 10.0),
            OutputFramebufferOrigin::BottomLeft,
        );

        assert_y_bounds(&vertices, 1.0, 0.8);
    }

    #[test]
    fn top_left_scanout_origin_maps_logical_top_to_first_rows() {
        let vertices = quad_vertices(
            EglRect::new(0.0, 0.0, 20.0, 10.0),
            OutputFramebufferOrigin::TopLeftScanout,
        );

        assert_y_bounds(&vertices, -1.0, -0.8);
    }

    #[test]
    fn bottom_left_origin_maps_logical_bottom_using_legacy_ndc() {
        let vertices = quad_vertices(
            EglRect::new(0.0, 90.0, 20.0, 10.0),
            OutputFramebufferOrigin::BottomLeft,
        );

        assert_y_bounds(&vertices, -0.8, -1.0);
    }

    #[test]
    fn top_left_scanout_origin_maps_logical_bottom_to_last_rows() {
        let vertices = quad_vertices(
            EglRect::new(0.0, 90.0, 20.0, 10.0),
            OutputFramebufferOrigin::TopLeftScanout,
        );

        assert_y_bounds(&vertices, 0.8, 1.0);
    }

    #[test]
    fn full_buffer_uses_nearest_sampling() {
        assert_eq!(
            surface_sampling_for_plan(800, 600, 0, 0, 800, 600, EglUvRect::FULL),
            SurfaceSampling::ExactNearest
        );
    }

    #[test]
    fn integer_aligned_crop_uses_nearest_sampling() {
        assert_eq!(
            surface_sampling_for_plan(
                800,
                600,
                120,
                100,
                620,
                480,
                EglUvRect::new(0.15, 1.0 / 6.0, 0.925, 0.9666667),
            ),
            SurfaceSampling::ExactNearest
        );
    }

    #[test]
    fn actual_scaling_and_fractional_crops_use_linear_sampling() {
        assert_eq!(
            surface_sampling_for_plan(800, 600, 0, 0, 801, 600, EglUvRect::FULL),
            SurfaceSampling::ScaledLinear
        );
        assert_eq!(
            surface_sampling_for_plan(
                800,
                600,
                0,
                0,
                620,
                480,
                EglUvRect::new(0.1505, 1.0 / 6.0, 0.925, 0.9666667),
            ),
            SurfaceSampling::ScaledLinear
        );
    }

    #[test]
    fn oriented_surface_uv_quad_is_emitted_at_all_four_output_corners() {
        let uv = EglUvRect {
            top_left: [1.0, 0.0],
            bottom_left: [0.0, 0.0],
            bottom_right: [0.0, 1.0],
            top_right: [1.0, 1.0],
        };
        let mut vertices = Vec::new();
        push_textured_quad(
            &mut vertices,
            EglRect::new(0.0, 0.0, 20.0, 10.0),
            uv,
            20,
            10,
            OutputFramebufferOrigin::TopLeftScanout,
        );

        assert_eq!(vertices.len(), 6);
        assert_eq!(vertices[0].uv, uv.top_left);
        assert_eq!(vertices[1].uv, uv.bottom_left);
        assert_eq!(vertices[2].uv, uv.bottom_right);
        assert_eq!(vertices[5].uv, uv.top_right);
    }

    #[test]
    fn all_buffer_transforms_reach_egl_quad_corners() {
        let transforms = [
            wayland_server::protocol::wl_output::Transform::Normal,
            wayland_server::protocol::wl_output::Transform::_90,
            wayland_server::protocol::wl_output::Transform::_180,
            wayland_server::protocol::wl_output::Transform::_270,
            wayland_server::protocol::wl_output::Transform::Flipped,
            wayland_server::protocol::wl_output::Transform::Flipped90,
            wayland_server::protocol::wl_output::Transform::Flipped180,
            wayland_server::protocol::wl_output::Transform::Flipped270,
        ];
        let raw_size = oblivion_one::render_backend::buffer::BufferSize::new(3, 2).unwrap();
        for transform in transforms {
            let quad = oblivion_one::compositor::SurfaceBufferMapping::new(
                raw_size, 1, transform, None, None,
            )
            .unwrap()
            .source_uv_quad()
            .unwrap();
            let uv = EglUvRect::from_surface_uv_quad(quad);
            let mut vertices = Vec::new();
            push_textured_quad(
                &mut vertices,
                EglRect::new(0.0, 0.0, 20.0, 20.0),
                uv,
                20,
                20,
                OutputFramebufferOrigin::TopLeftScanout,
            );

            assert_eq!(vertices[0].uv, uv.top_left, "transform {transform:?}");
            assert_eq!(vertices[1].uv, uv.bottom_left, "transform {transform:?}");
            assert_eq!(vertices[2].uv, uv.bottom_right, "transform {transform:?}");
            assert_eq!(vertices[5].uv, uv.top_right, "transform {transform:?}");
        }
    }

    #[test]
    fn draw_command_bounds_intersect_only_repaired_output_area() {
        let command = EglRect::new(20.0, 30.0, 40.0, 50.0);
        assert!(command.intersects_output_rect(OutputRect::new(0, 0, 25, 40)));
        assert!(!command.intersects_output_rect(OutputRect::new(0, 0, 19, 29)));
    }

    #[test]
    fn opaque_alpha_only_when_declared_region_covers_the_whole_quad() {
        let bounds = EglRect::new(0.0, 0.0, 1920.0, 955.0);
        assert!(test_command(bounds, vec![bounds]).opaque_region_covers_bounds());
        assert!(
            test_command(bounds, vec![EglRect::new(-0.25, 0.0, 1920.5, 955.0)])
                .opaque_region_covers_bounds()
        );
        // CSD shadow outside the opaque window geometry keeps buffer alpha.
        assert!(
            !test_command(
                EglRect::new(0.0, 0.0, 1952.0, 997.0),
                vec![EglRect::new(16.0, 10.0, 1920.0, 955.0)],
            )
            .opaque_region_covers_bounds()
        );
        assert!(!test_command(bounds, Vec::new()).opaque_region_covers_bounds());
    }

    fn test_command(bounds: EglRect, opaque_regions: Vec<EglRect>) -> EglDrawCommand {
        EglDrawCommand {
            surface_alpha: 1.0,
            layer: EglDrawLayer::Solid(ServerFrameColor::OutputBackground),
            visual_group: None,
            bounds,
            opaque_regions,
            presentation_clip: None,
            corner_mask: None,
            shadow_mask: None,
            vertex_start: 0,
            vertex_count: 6,
            sampling: SurfaceSampling::ScaledLinear,
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    #[test]
    fn wallpaper_damage_subtracts_only_proven_opaque_coverage() {
        use super::super::OutputDamage;
        let full = EglRect::new(0.0, 0.0, 100.0, 100.0);
        let background = test_command(full, vec![full]);
        let layer = background.layer;
        let mut opaque = test_command(
            EglRect::new(0.0, 0.0, 80.0, 100.0),
            vec![EglRect::new(0.0, 0.0, 80.0, 100.0)],
        );
        opaque.layer = EglDrawLayer::Surface(5);
        let commands = [background.clone(), opaque.clone()];
        assert_eq!(
            wallpaper_exposed_damage(&commands, layer, 100, 100).pixels(100, 100),
            Some(2000)
        );

        // Coverage below the wallpaper cannot hide it.
        assert_eq!(
            wallpaper_exposed_damage(&[opaque.clone(), background.clone()], layer, 100, 100),
            OutputDamage::Full
        );
        // Repeated wallpaper commands (workspace echo) must also be damaged.
        assert_eq!(
            wallpaper_exposed_damage(
                &[background.clone(), opaque.clone(), background.clone()],
                layer,
                100,
                100
            ),
            OutputDamage::Full
        );
        // Fractional clip edges remain in damage.
        opaque.presentation_clip = Some(EglRect::new(0.5, 0.0, 39.0, 100.0));
        assert_eq!(
            wallpaper_exposed_damage(&[background.clone(), opaque.clone()], layer, 100, 100)
                .pixels(100, 100),
            Some(6200)
        );
        opaque.surface_alpha = 0.5;
        assert_eq!(
            wallpaper_exposed_damage(&[background.clone(), opaque.clone()], layer, 100, 100),
            OutputDamage::Full
        );
        opaque.surface_alpha = 1.0;
        opaque.opaque_regions.clear();
        assert_eq!(
            wallpaper_exposed_damage(&[background.clone(), opaque], layer, 100, 100),
            OutputDamage::Full
        );
        assert_eq!(
            wallpaper_exposed_damage(&[], layer, 100, 100),
            OutputDamage::Full
        );
        let mut covering = test_command(full, vec![full]);
        covering.layer = EglDrawLayer::Surface(6);
        assert_eq!(
            wallpaper_exposed_damage(&[background, covering], layer, 100, 100),
            OutputDamage::Empty
        );
    }

    #[cfg(feature = "wallpaper-runtime")]
    #[test]
    fn wallpaper_regional_damage_preserves_independent_scene_transition() {
        use super::super::{OutputDamage, OutputRect};
        let full = EglRect::new(0.0, 0.0, 100.0, 100.0);
        let background = test_command(full, vec![full]);
        let layer = background.layer;
        let cover = EglRect::new(0.0, 0.0, 80.0, 100.0);
        let mut window = test_command(cover, vec![cover]);
        window.layer = EglDrawLayer::Surface(5);
        let wallpaper = wallpaper_exposed_damage(&[background, window], layer, 100, 100);
        let scene = OutputDamage::rects(100, 100, [OutputRect::new(0, 0, 10, 100)]);
        assert_eq!(wallpaper.pixels(100, 100), Some(2000));
        assert_eq!(
            scene.union(wallpaper, 100, 100).pixels(100, 100),
            Some(3000)
        );
    }

    fn assert_same_region_plan(a: &SceneRegionPlan, b: &SceneRegionPlan) {
        assert_eq!(a.repairs, b.repairs);
        assert_eq!(a.commands, b.commands);
        assert_eq!(a.clip_repair_indices, b.clip_repair_indices);
        assert_eq!(a.consumer_plan, b.consumer_plan);
        assert_eq!(a.stats, b.stats);
        assert_eq!(a.fallback, b.fallback);
    }

    #[test]
    fn persistent_region_cache_reuses_three_exact_plans_and_invalidates_generation() {
        let bounds = EglRect::new(0.0, 0.0, 100.0, 100.0);
        let mut commands = vec![
            test_command(bounds, vec![bounds]),
            test_command(EglRect::new(10.0, 10.0, 60.0, 60.0), vec![]),
        ];
        let repairs = [
            OutputRect::new(0, 0, 100, 100),
            OutputRect::new(10, 10, 30, 30),
            OutputRect::new(20, 20, 40, 40),
        ];
        let mut plan = SceneRegionPlan::default();
        let mut cache = SceneRegionPlanCache::default();
        for round in 0..3 {
            for repair in &repairs {
                let hit =
                    cache.prepare(&mut plan, &commands, std::slice::from_ref(repair), 1, true);
                assert_eq!(hit, round > 0);
                let mut expected = SceneRegionPlan::default();
                expected.build(&commands, std::slice::from_ref(repair));
                assert_same_region_plan(&plan, &expected);
            }
        }
        commands[1].opaque_regions = vec![commands[1].bounds];
        assert!(!cache.prepare(&mut plan, &commands, &repairs[2..], 2, true));
        let mut expected = SceneRegionPlan::default();
        expected.build(&commands, &repairs[2..]);
        assert_same_region_plan(&plan, &expected);
        assert!(cache.prepare(&mut plan, &commands, &repairs[2..], 2, true));
        assert!(!cache.prepare(&mut plan, &commands, &repairs[2..], 2, false));
        assert!(!cache.prepare(&mut plan, &commands, &repairs[2..], 0, true));
    }

    #[test]
    fn persistent_region_cache_never_reuses_fallback_or_different_repairs() {
        let bounds = EglRect::new(0.0, 0.0, 100.0, 100.0);
        let commands = vec![test_command(bounds, vec![bounds])];
        let repairs = [
            OutputRect::new(0, 0, 50, 50),
            OutputRect::new(20, 20, 50, 50),
        ];
        let mut plan = SceneRegionPlan::default();
        let mut cache = SceneRegionPlanCache::default();
        assert!(!cache.prepare(&mut plan, &commands, &repairs, 1, true));
        assert_eq!(plan.fallback, Some(SceneRegionFallback::OverlappingRepairs));
        assert!(!cache.prepare(&mut plan, &commands, &repairs, 1, true));
        assert!(!cache.prepare(&mut plan, &commands, &repairs[..1], 1, true));
        assert!(cache.prepare(&mut plan, &commands, &repairs[..1], 1, true));
        assert!(!cache.prepare(&mut plan, &commands, &repairs[1..], 1, true));
        assert!(!cache.prepare(&mut plan, &commands, &[], 1, true));
        assert!(!cache.prepare(&mut plan, &commands, &repairs[..1], 1, true));
    }

    #[test]
    fn spatial_index_preserves_plan_and_rejects_broad_queries() {
        let bounds = EglRect::new(0.0, 0.0, 1920.0, 1080.0);
        let mut commands = vec![test_command(bounds, vec![bounds])];
        for i in 0..128u32 {
            let rect = EglRect::new((i % 16 * 110) as f32, (i / 16 * 120) as f32, 90.0, 100.0);
            let mut c = test_command(rect, if i % 3 == 0 { vec![rect] } else { vec![] });
            c.layer = EglDrawLayer::Surface(i + 1);
            if i % 7 == 0 {
                c.presentation_clip = Some(EglRect::new(rect.x + 10.0, rect.y + 10.0, 50.0, 50.0));
            }
            commands.push(c);
        }
        let index = SceneSpatialIndex::new(&commands).unwrap();
        assert!(index.query(&[OutputRect::new(0, 0, 1920, 1080)]).is_none());
        let mut actual = SceneRegionPlan::default();
        let mut expected = SceneRegionPlan::default();
        let mut skipped = 0;
        for i in 0..256 {
            let repairs = [
                OutputRect::new(i * 5 % 1500, 0, 120, 90),
                OutputRect::new(i * 3 % 1500, 240, 120, 90),
            ];
            let mask = index.query(&repairs).expect("sparse query");
            actual.build_selection::<false, true>(
                &commands,
                &repairs,
                SceneCommandSelection::All,
                OcclusionPolicy::OrdinaryScene,
                &[],
                None,
                Some(mask),
            );
            expected.build(&commands, &repairs);
            assert_same_region_plan(&actual, &expected);
            skipped += actual.spatial_skipped_commands;
        }
        assert!(skipped > 16000);
        commands[1].opaque_regions = vec![EglRect::new(0.123456, 0.0, 4.0, 4.0)];
        assert!(SceneSpatialIndex::new(&commands).is_none());
    }

    #[test]
    fn spatial_index_randomized_sparse_queries_match_full_plans() {
        let full = EglRect::new(0.0, 0.0, 1920.0, 1080.0);
        let mut seed = 0x7a12_39b1u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        };
        let mut checked = 0;
        for scene in 0..64 {
            let mut commands = vec![test_command(full, vec![full])];
            for i in 0..192u32 {
                let x = (i % 16 * 115 + next() % 15) as f32;
                let y = (i / 16 * 85 + next() % 10) as f32;
                let r = EglRect::new(
                    x,
                    y,
                    40.0 + (next() % 40) as f32,
                    30.0 + (next() % 30) as f32,
                );
                let opaque = if scene % 3 == 0 || next() % 3 == 0 {
                    vec![EglRect::new(x + 2.0, y + 2.0, 8.0, 8.0)]
                } else {
                    vec![]
                };
                let mut c = test_command(r, opaque);
                c.layer = EglDrawLayer::Surface(i + 1);
                if next() % 7 == 0 {
                    c.presentation_clip = Some(EglRect::new(x + 1.0, y + 1.0, 35.0, 25.0));
                }
                commands.push(c);
            }
            let index = SceneSpatialIndex::new(&commands).unwrap();
            let mut actual = SceneRegionPlan::default();
            let mut expected = SceneRegionPlan::default();
            for _ in 0..64 {
                let repairs = [
                    OutputRect::new(
                        (next() % 1500) as i32,
                        (next() % 250) as i32,
                        80 + next() % 80,
                        70,
                    ),
                    OutputRect::new(
                        (next() % 1500) as i32,
                        600 + (next() % 250) as i32,
                        80 + next() % 80,
                        70,
                    ),
                ];
                if let Some(mask) = index.query(&repairs) {
                    actual.build_selection::<false, true>(
                        &commands,
                        &repairs,
                        SceneCommandSelection::All,
                        OcclusionPolicy::OrdinaryScene,
                        &[],
                        None,
                        Some(mask),
                    );
                    expected.build(&commands, &repairs);
                    assert_same_region_plan(&actual, &expected);
                    checked += 1;
                }
            }
        }
        assert_eq!(checked, 4096);
        let mut dense = vec![test_command(full, vec![full])];
        dense.extend((0..128).map(|_| test_command(full, vec![])));
        assert!(SceneSpatialIndex::new(&dense).is_none());
    }

    #[test]
    fn hybrid_strips_preserve_painter_order_for_interleaved_fractional_geometry() {
        let full = EglRect::new(0.0, 0.0, 1920.0, 1080.0);
        let mut commands = vec![test_command(full, vec![full])];
        for i in 0..128u32 {
            let r = EglRect::new(
                (i % 8 * 230) as f32 + 0.5,
                (i % 4 * 260) as f32 + 0.25,
                90.5,
                100.25,
            );
            let mut c = test_command(r, if i % 3 == 0 { vec![r] } else { vec![] });
            c.layer = EglDrawLayer::Surface(i + 1);
            commands.push(c);
        }
        let index = SceneSpatialIndex::new(&commands).expect("fractional grid");
        assert!(index.strips.is_some());
        let mut active = SceneRegionPlan::default();
        let mut expected = SceneRegionPlan::default();
        for i in 0..128 {
            let repairs = [OutputRect::new(i * 7, 0, 120, 90)];
            let mask = index.query(&repairs).expect("localized strip query");
            active.build_selection::<false, true>(
                &commands,
                &repairs,
                SceneCommandSelection::All,
                OcclusionPolicy::OrdinaryScene,
                &[],
                None,
                Some(mask),
            );
            expected.build(&commands, &repairs);
            assert_same_region_plan(&active, &expected);
            assert!(active.spatial_skipped_commands > 32);
        }
    }

    #[test]
    fn combined_spatial_and_incremental_plan_matches_reference() {
        let full = EglRect::new(0.0, 0.0, 1920.0, 1080.0);
        let mut commands = vec![test_command(full, vec![full])];
        for i in 0..192u32 {
            let r = EglRect::new(
                (i % 16 * 110) as f32 + 0.5,
                (i / 16 * 80) as f32 + 0.25,
                80.5,
                60.25,
            );
            let mut c = test_command(
                r,
                if i % 3 == 0 {
                    vec![EglRect::new(r.x + 5.0, r.y + 5.0, 8.0, 8.0)]
                } else {
                    vec![]
                },
            );
            c.layer = EglDrawLayer::Surface(i + 1);
            commands.push(c);
        }
        let mut active = SceneRegionPlan::default();
        let mut expected = SceneRegionPlan::default();
        let mut cache = SceneRegionPlanCache::default();
        let mut combined = 0;
        for i in 0..512 {
            let repairs = [
                OutputRect::new(20, 640, 120, 70),
                OutputRect::new(i * 7 % 1400, 0, 120, 70),
            ];
            let hit = cache.prepare_with_incremental(
                &mut active,
                &commands,
                &repairs,
                1 + (i / 128) as u64,
                true,
                true,
            );
            expected.build(&commands, &repairs);
            assert_same_region_plan(&active, &expected);
            if !hit && active.spatial_skipped_pairs > 0 && active.incremental_reused_repairs > 0 {
                combined += 1;
            }
        }
        if scene_spatial_index_enabled() {
            assert!(combined > 400, "combined={combined}");
        }
    }

    #[test]
    fn hybrid_spatial_mixed_cache_overflow_and_clips() {
        let full = EglRect::new(0., 0., 1920., 1080.);
        let mut seed = 0x83cfe123u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        };
        let mut indexed = 0;
        let mut incremental = 0;
        let mut hits = 0;
        for scene in 0..64u64 {
            let mut commands = vec![test_command(full, vec![full])];
            for i in 0..192u32 {
                let x = (i % 16 * 110 + rnd() % 10) as f32;
                let y = (i / 16 * 80 + rnd() % 10) as f32;
                let r = EglRect::new(x, y, 80., 60.);
                let mut c = test_command(
                    r,
                    if i % 3 == 0 {
                        vec![EglRect::new(x + 5., y + 5., 8., 8.)]
                    } else {
                        vec![]
                    },
                );
                c.layer = EglDrawLayer::Surface(i + 1);
                if i % 7 == 0 {
                    c.presentation_clip = Some(EglRect::new(x + 1., y + 1., 35., 30.));
                }
                commands.push(c);
            }
            let mut cache = SceneRegionPlanCache::default();
            let mut active = SceneRegionPlan::default();
            let mut reference = SceneRegionPlan::default();
            for f in 0..160u64 {
                let generation = scene * 1000 + 1 + f / 40;
                let r = OutputRect::new((rnd() % 1400) as i32, (rnd() % 200) as i32, 100, 70);
                let stable = OutputRect::new(20, 640, 120, 70);
                let mut rs = if f % 4 == 0 {
                    vec![r, stable]
                } else if f % 4 == 1 {
                    vec![stable, r]
                } else if f % 4 == 2 {
                    vec![r]
                } else {
                    vec![OutputRect::new(-20, 400, 100, 80), r]
                };
                if f % 13 == 0 {
                    rs = vec![stable];
                }
                let hit = cache.prepare_with_incremental(
                    &mut active,
                    &commands,
                    &rs,
                    generation,
                    true,
                    true,
                );
                reference.build(&commands, &rs);
                assert_same_region_plan(&active, &reference);
                if hit {
                    hits += 1;
                } else {
                    indexed += usize::from(active.spatial_skipped_commands > 0);
                    incremental += usize::from(active.incremental_reused_repairs > 0);
                }
            }
        }
        println!(
            "frames=10240 spatial_frames={indexed} incremental_frames={incremental} exact_hits={hits}"
        );
        if scene_spatial_index_enabled() {
            assert!(indexed > 100);
        }
        assert!(incremental > 100);
    }

    #[test]
    fn spatial_index_is_lazy_and_invalidates_with_generation() {
        let bounds = EglRect::new(0.0, 0.0, 1920.0, 1080.0);
        let mut commands = vec![test_command(bounds, vec![bounds])];
        for i in 0..128 {
            let r = EglRect::new((i % 16 * 110) as f32, (i / 16 * 120) as f32, 90.0, 100.0);
            commands.push(test_command(r, vec![]));
        }
        let mut cache = SceneRegionPlanCache::default();
        let mut active = SceneRegionPlan::default();
        let mut expected = SceneRegionPlan::default();
        for i in 0..8 {
            let repairs = [OutputRect::new(i * 7, 0, 120, 90)];
            assert!(!cache.prepare_with_incremental(
                &mut active,
                &commands,
                &repairs,
                1,
                true,
                false
            ));
            expected.build(&commands, &repairs);
            assert_same_region_plan(&active, &expected);
            if i < 2 {
                assert!(cache.spatial_index.is_none());
            } else if scene_spatial_index_enabled() {
                assert!(active.spatial_skipped_commands > 0);
            }
        }
        commands[120].bounds = EglRect::new(0.0, 0.0, 100.0, 100.0);
        let repairs = [OutputRect::new(0, 0, 120, 90)];
        assert!(!cache.prepare_with_incremental(&mut active, &commands, &repairs, 2, true, false));
        assert!(cache.spatial_index.is_none());
        expected.build(&commands, &repairs);
        assert_same_region_plan(&active, &expected);
    }

    #[test]
    fn adaptive_reuse_rejects_dense_single_region_and_accepts_four() {
        let bounds = EglRect::new(0.0, 0.0, 1920.0, 1080.0);
        let mut commands = vec![test_command(bounds, vec![bounds])];
        commands.extend((0..128).map(|_| test_command(bounds, vec![])));
        let mut source = SceneRegionPlan::default();
        let mut repairs = (0..5)
            .map(|i| OutputRect::new(0, i * 160, 800, 120))
            .collect::<Vec<_>>();
        source.build(&commands, &repairs[..2]);
        let mut single = repairs[..2].to_vec();
        single[1].x = 10;
        assert!(IncrementalRepairCandidate::estimate(&source, &commands, &single).is_none());
        source.build(&commands, &repairs);
        repairs[4].x = 10;
        let candidate = IncrementalRepairCandidate::estimate(&source, &commands, &repairs)
            .expect("four stable regions amortize dense remapping");
        assert_eq!(candidate.matched, 4);
    }

    #[test]
    fn adaptive_reuse_selects_older_valid_plan() {
        let bounds = EglRect::new(0.0, 0.0, 1920.0, 1080.0);
        let mut commands = vec![test_command(bounds, vec![bounds])];
        for i in 0..64 {
            let rect = EglRect::new((i % 8 * 110) as f32, (i / 8 * 120) as f32, 90.0, 100.0);
            commands.push(test_command(rect, vec![rect]));
        }
        let first = [
            OutputRect::new(0, 0, 850, 300),
            OutputRect::new(0, 400, 850, 200),
            OutputRect::new(0, 850, 300, 100),
        ];
        let second = [
            OutputRect::new(900, 0, 850, 300),
            OutputRect::new(900, 400, 850, 200),
            OutputRect::new(10, 850, 300, 100),
        ];
        let mut third = first;
        third[2].x = 20;
        let mut cache = SceneRegionPlanCache::default();
        let mut active = SceneRegionPlan::default();
        let mut expected = SceneRegionPlan::default();
        assert!(!cache.prepare_with_incremental(&mut active, &commands, &first, 1, true, true));
        assert!(!cache.prepare_with_incremental(&mut active, &commands, &second, 1, true, true));
        assert_eq!(active.incremental_reused_repairs, 0);
        assert!(!cache.prepare_with_incremental(&mut active, &commands, &third, 1, true, true));
        assert_eq!(active.incremental_reused_repairs, 2);
        expected.build(&commands, &third);
        assert_same_region_plan(&active, &expected);
        third[2].x = 30;
        assert!(!cache.prepare_with_incremental(&mut active, &commands, &third, 2, true, true));
        assert_eq!(active.incremental_reused_repairs, 0);
    }

    #[test]
    fn incremental_reuse_randomized_scenes_and_repair_permutations() {
        let mut seed = 0x9b1021u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 32) as u32
        };
        let mut reused = 0;
        let mut total = 0;
        for scene in 0..160 {
            let bounds = EglRect::new(0., 0., 1024., 1024.);
            let mut commands = vec![test_command(bounds, vec![bounds])];
            for i in 0..(16 + next() % 110) {
                let r = EglRect::new(
                    (next() % 1000) as f32,
                    (next() % 1000) as f32,
                    (1 + next() % 300) as f32,
                    (1 + next() % 300) as f32,
                );
                let mut c = test_command(
                    r,
                    if next() % 3 == 0 {
                        vec![r]
                    } else if next() % 2 == 0 {
                        vec![EglRect::new(r.x, r.y, r.width / 2., r.height / 2.)]
                    } else {
                        vec![]
                    },
                );
                c.layer = EglDrawLayer::Surface(i + 1);
                if next() % 4 == 0 {
                    c.presentation_clip = Some(EglRect::new(
                        r.x + 5.,
                        r.y + 5.,
                        r.width / 2.,
                        r.height / 2.,
                    ));
                }
                commands.push(c);
            }
            let mut active = SceneRegionPlan::default();
            let mut expected = SceneRegionPlan::default();
            let mut cache = SceneRegionPlanCache::default();
            let mut repairs = (0..(2 + next() % 12))
                .map(|i| OutputRect::new((i % 4 * 256) as i32, (i / 4 * 256) as i32, 120, 120))
                .collect::<Vec<_>>();
            for frame in 0..128 {
                if frame % 17 == 0 {
                    let k = next() as usize % commands.len();
                    commands[k].opaque_regions.clear();
                }
                let k = next() as usize % repairs.len();
                repairs[k].width = 60 + next() % 120;
                let len = repairs.len();
                repairs.rotate_left(next() as usize % len);
                let hit = cache.prepare_with_incremental(
                    &mut active,
                    &commands,
                    &repairs,
                    1 + scene * 100 + frame / 17,
                    true,
                    true,
                );
                expected.build(&commands, &repairs);
                assert_same_region_plan(&active, &expected);
                if !hit {
                    reused += active.incremental_reused_repairs;
                }
                total += 1;
            }
        }
        println!("frames={total} reused_regions={reused}");
        assert!(reused > 1000);
    }

    #[test]
    fn incremental_region_cache_reuses_exact_repairs_without_changing_plan() {
        let bounds = EglRect::new(0.0, 0.0, 1000.0, 1000.0);
        let mut commands = vec![test_command(bounds, vec![bounds])];
        for i in 0..64u32 {
            let rect = EglRect::new((i % 8 * 100) as f32, (i / 8 * 100) as f32, 80.0, 80.0);
            let mut c = test_command(rect, if i % 3 == 0 { vec![rect] } else { vec![] });
            c.layer = EglDrawLayer::Surface(i + 1);
            commands.push(c);
        }
        let mut active = SceneRegionPlan::default();
        let mut expected = SceneRegionPlan::default();
        let mut cache = SceneRegionPlanCache::default();
        let mut reuse_count = 0;
        for frame in 0..512u32 {
            let repairs = [
                OutputRect::new(0, 0, 1000, 300),
                OutputRect::new(0, 400, 1000, 200),
                OutputRect::new((frame % 200) as i32, 700, 300, 200),
            ];
            let generation = 1 + u64::from(frame / 64);
            let hit = cache.prepare_with_incremental(
                &mut active,
                &commands,
                &repairs,
                generation,
                true,
                true,
            );
            assert!(!hit);
            expected.build(&commands, &repairs);
            assert_same_region_plan(&active, &expected);
            if frame % 64 == 0 {
                assert_eq!(active.incremental_reused_repairs, 0);
            } else {
                assert_eq!(active.incremental_reused_repairs, 2);
                assert!(active.incremental_saved_pairs >= 32);
                reuse_count += 1;
            }
        }
        assert_eq!(reuse_count, 504);
    }

    #[test]
    fn incremental_region_cache_preserves_overflow_and_rejects_overlapping_repairs() {
        let bounds = EglRect::new(0.0, 0.0, 1000.0, 1000.0);
        let mut commands = vec![test_command(bounds, vec![bounds])];
        for i in 0..80u32 {
            let r = EglRect::new(
                (i % 10 * 80 + 10) as f32,
                (i / 10 * 40 + 10) as f32,
                8.0,
                8.0,
            );
            commands.push(test_command(r, vec![r]));
        }
        let mut active = SceneRegionPlan::default();
        let mut expected = SceneRegionPlan::default();
        let mut cache = SceneRegionPlanCache::default();
        let fixed = OutputRect::new(0, 0, 1000, 400);
        let first = [fixed, OutputRect::new(0, 500, 1000, 100)];
        cache.prepare_with_incremental(&mut active, &commands, &first, 1, true, true);
        assert!(active.stats.repairs[0].overflow_fallback);
        let second = [OutputRect::new(0, 650, 1000, 100), fixed];
        cache.prepare_with_incremental(&mut active, &commands, &second, 1, true, true);
        expected.build(&commands, &second);
        assert_same_region_plan(&active, &expected);
        assert_eq!(active.incremental_reused_repairs, 1);
        let overlap = [fixed, OutputRect::new(0, 200, 1000, 500)];
        cache.prepare_with_incremental(&mut active, &commands, &overlap, 1, true, true);
        assert_eq!(
            active.fallback,
            Some(SceneRegionFallback::OverlappingRepairs)
        );
        assert_eq!(active.incremental_reused_repairs, 0);
    }

    #[test]
    fn persistent_region_cache_recycles_retired_generation_storage() {
        let bounds = EglRect::new(0.0, 0.0, 100.0, 100.0);
        let commands = vec![test_command(bounds, vec![bounds])];
        let repairs = [
            OutputRect::new(0, 0, 50, 50),
            OutputRect::new(50, 50, 50, 50),
        ];
        let mut active = SceneRegionPlan::default();
        let mut cache = SceneRegionPlanCache::default();
        assert!(!cache.prepare(&mut active, &commands, &repairs[..1], 1, true));
        let first = active.repairs.as_ptr();
        assert!(!cache.prepare(&mut active, &commands, &repairs[1..], 1, true));
        let second = active.repairs.as_ptr();
        assert_ne!(first, second);
        for generation in 2..100 {
            assert!(!cache.prepare(&mut active, &commands, &repairs[..1], generation, true));
            assert_eq!(active.repairs.as_ptr(), second);
            assert!(!cache.prepare(&mut active, &commands, &repairs[1..], generation, true));
            assert_eq!(active.repairs.as_ptr(), first);
            assert!(cache.prepare(&mut active, &commands, &repairs[..1], generation, true));
            assert_eq!(active.repairs.as_ptr(), second);
        }
        cache.invalidate();
        assert!(cache.previous.is_empty());
    }

    #[test]
    fn persistent_region_cache_matches_uncached_plans_under_churn() {
        let bounds = EglRect::new(0.0, 0.0, 200.0, 160.0);
        let mut commands = vec![test_command(bounds, vec![bounds])];
        for i in 0..16u32 {
            let rect = EglRect::new((i % 4 * 40) as f32, (i / 4 * 30) as f32, 65.0, 45.0);
            let mut cmd = test_command(rect, if i % 2 == 0 { vec![rect] } else { Vec::new() });
            cmd.layer = EglDrawLayer::Surface(i + 1);
            commands.push(cmd);
        }
        let mut plan = SceneRegionPlan::default();
        let mut cache = SceneRegionPlanCache::default();
        let mut expected = SceneRegionPlan::default();
        let mut generation = 1u64;
        let mut seed = 0xa512_90f1u32;
        let mut hits = 0;
        for frame in 0..2048 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            if frame % 41 == 0 {
                generation += 1;
                commands[1].presentation_clip = if frame % 2 == 0 {
                    Some(EglRect::new(0.0, 0.0, 25.0, 30.0))
                } else {
                    None
                };
            }
            let shift = (seed % 7) * 6;
            let repairs = [
                OutputRect::new(shift as i32, 0, 70, 50),
                OutputRect::new(110, 80, 40 + shift, 40),
            ];
            hits += usize::from(cache.prepare(&mut plan, &commands, &repairs, generation, true));
            expected.build(&commands, &repairs);
            assert_same_region_plan(&plan, &expected);
            assert!(cache.previous.len() <= 2);
        }
        assert!(hits > 100);
    }

    #[test]
    fn lifecycle_marker_remains_in_scene_region_plan_when_covered() {
        let identity = oblivion_one::presentation_animation::PresentationEngine::enabled()
            .begin_retained_visual(
                oblivion_one::core::SceneNodeId::from_raw(920).expect("scene node"),
                oblivion_one::presentation_animation::PresentationRetainedVisualKind::WindowLifecycle,
                oblivion_one::presentation_animation::AnimationTime::from_nanos(1),
            )
            .expect("lifecycle identity");
        let bounds = EglRect::new(0.0, 0.0, 100.0, 100.0);
        let mut marker = test_command(bounds, Vec::new());
        marker.layer = EglDrawLayer::LifecycleOverlay(identity);
        marker.visual_group = None;
        marker.vertex_count = 0;
        let commands = vec![
            test_command(bounds, Vec::new()),
            marker,
            test_command(bounds, vec![bounds]),
        ];
        let repairs = [OutputRect::new(0, 0, 100, 100)];
        let mut plan = SceneRegionPlan::default();

        plan.build(&commands, &repairs);

        assert_eq!(plan.fallback, None);
        assert!(
            plan.has_command_clip(1, 0),
            "covered lifecycle markers still need exact physical dispatch"
        );
    }

    fn legacy_repair_plans(
        commands: &[EglDrawCommand],
        repairs: &[OutputRect],
    ) -> Vec<(Vec<EglVisibilityDecision>, EglVisibilityPlanStats)> {
        repairs
            .iter()
            .map(|repair| {
                let mut decisions = Vec::new();
                let stats = plan_visibility(
                    commands,
                    EglRect::new(
                        repair.x as f32,
                        repair.y as f32,
                        repair.width as f32,
                        repair.height as f32,
                    ),
                    &mut decisions,
                );
                (decisions, stats)
            })
            .collect()
    }

    #[test]
    fn scene_region_plan_matches_legacy_visibility_for_disjoint_repairs() {
        for command_count in [1, 4, 16, 64] {
            for repair_count in [1, 2, 4, 8, 16, 32] {
                let commands = (0..command_count)
                    .map(|index| {
                        let mut command = test_command(
                            EglRect::new(
                                (index % 4) as f32 * 32.0,
                                (index / 4) as f32 * 24.0,
                                48.0,
                                40.0,
                            ),
                            if index % 3 == 0 {
                                vec![EglRect::new(
                                    (index % 4) as f32 * 32.0,
                                    (index / 4) as f32 * 24.0,
                                    24.0,
                                    40.0,
                                )]
                            } else {
                                Vec::new()
                            },
                        );
                        if index % 5 == 0 {
                            command.presentation_clip = Some(EglRect::new(0.0, 0.0, 36.0, 24.0));
                        } else if index % 7 == 0 {
                            command.presentation_clip = Some(EglRect::new(0.0, 0.0, 0.0, 24.0));
                        }
                        if index % 4 == 0 {
                            command.layer = EglDrawLayer::Surface(index as u32 + 1);
                        }
                        command
                    })
                    .collect::<Vec<_>>();
                let repairs = (0..repair_count)
                    .map(|index| OutputRect::new(index % 8 * 40, index / 8 * 40, 32, 32))
                    .collect::<Vec<_>>();
                let oracle = legacy_repair_plans(&commands, &repairs);
                let legacy_consumers = plan_surface_consumers(&commands, &repairs);
                let mut plan = SceneRegionPlan::default();

                plan.build(&commands, &repairs);

                assert_eq!(
                    plan.fallback, None,
                    "{command_count} commands, {repair_count} repairs"
                );
                assert_eq!(plan.stats.outer_commands_visited, command_count);
                assert_eq!(
                    plan.stats.command_repair_tests,
                    oracle
                        .iter()
                        .map(|(_, stats)| stats.commands_visited)
                        .sum::<usize>()
                );
                assert_eq!(
                    plan.surface_consumers_or_legacy(&commands, &repairs)
                        .surface_ids(),
                    legacy_consumers.surface_ids()
                );
                for (repair_index, (decisions, legacy_stats)) in oracle.iter().enumerate() {
                    assert_eq!(
                        plan.stats.repairs[repair_index].commands_rejected_outside_remaining,
                        legacy_stats.commands_rejected_outside_remaining
                    );
                    assert_eq!(
                        plan.stats.repairs[repair_index].commands_rejected_occluded,
                        legacy_stats.commands_rejected_occluded
                    );
                    assert_eq!(
                        plan.stats.repairs[repair_index].overflow_fallback,
                        legacy_stats.overflow_fallback
                    );
                    for (command_index, decision) in decisions.iter().enumerate() {
                        assert_eq!(
                            plan.has_command_clip(command_index, repair_index),
                            *decision == EglVisibilityDecision::Drawable,
                            "command {command_index}, repair {repair_index}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn range_scene_plan_visits_only_requested_commands_and_reports_pair_work() {
        let commands = (0..64)
            .map(|_| test_command(EglRect::new(0.0, 0.0, 64.0, 64.0), Vec::new()))
            .collect::<Vec<_>>();
        let repairs = [
            OutputRect::new(0, 0, 8, 8),
            OutputRect::new(16, 0, 8, 8),
            OutputRect::new(32, 0, 8, 8),
        ];
        let mut plan = SceneRegionPlan::default();

        plan.build_range(&commands, &repairs, 17, 19, OcclusionPolicy::Disabled);

        assert_eq!(plan.fallback, None);
        assert_eq!(plan.stats.outer_commands_visited, 2);
        assert_eq!(plan.stats.command_repair_tests, 6);
        assert_eq!(
            plan.commands
                .iter()
                .map(|planned| planned.command_index)
                .collect::<Vec<_>>(),
            [17, 18]
        );
    }

    #[test]
    #[ignore = "optimized profile scaling benchmark; run with --release --ignored"]
    fn region_native_scaling_benchmark() {
        use std::time::Instant;

        fn percentile(sorted: &[u128], percent: usize) -> u128 {
            let index = sorted
                .len()
                .saturating_sub(1)
                .saturating_mul(percent)
                .div_ceil(100);
            sorted[index.min(sorted.len().saturating_sub(1))]
        }

        let command_counts = [1, 4, 8, 16, 32, 64, 128];
        let repair_counts = [1, 2, 4, 8, 16, 32];
        let coverage_modes = [("none", 0_u8), ("partial", 1), ("high", 2)];
        let selection_modes = ["none", "range", "sparse"];
        let mut base_plan = SceneRegionPlan::default();
        let mut selected_plan = SceneRegionPlan::default();

        eprintln!(
            "commands,repairs,coverage,effect_selection,base_builds,base_outer_commands_visited,base_command_repair_tests,base_planned_commands,base_clip_pieces,base_surface_consumers,base_texture_binds_estimate,base_draw_calls_estimate,legacy_base_scan_baseline,effect_replay_actual_visits,effect_replay_command_region_tests,legacy_effect_scan_baseline,replay_capture_actual_visits,replay_capture_command_region_tests,legacy_capture_scan_baseline,fallbacks,p50_ns,p95_ns,p99_ns"
        );

        for command_count in command_counts {
            for repair_count in repair_counts {
                for (coverage_name, coverage_kind) in coverage_modes {
                    for selection_mode in selection_modes {
                        let commands = (0..command_count)
                            .map(|index| {
                                let opaque_regions = match coverage_kind {
                                    0 => Vec::new(),
                                    1 => vec![EglRect::new(0.0, 0.0, 32.0, 32.0)],
                                    _ => vec![EglRect::new(0.0, 0.0, 256.0, 256.0)],
                                };
                                let mut command = test_command(
                                    EglRect::new(0.0, 0.0, 256.0, 256.0),
                                    opaque_regions,
                                );
                                command.layer = EglDrawLayer::Surface(index as u32 + 1);
                                command
                            })
                            .collect::<Vec<_>>();
                        let repairs = (0..repair_count)
                            .map(|index| {
                                OutputRect::new(
                                    (index % 8) as i32 * 12,
                                    (index / 8) as i32 * 12,
                                    8,
                                    8,
                                )
                            })
                            .collect::<Vec<_>>();
                        let range_start = command_count / 4;
                        let range_end = (command_count * 3 / 4).max(range_start + 1);
                        let sparse_indices = (0..command_count).step_by(8).collect::<Vec<_>>();

                        base_plan.build(&commands, &repairs);
                        match selection_mode {
                            "range" => selected_plan.build_range(
                                &commands,
                                &repairs,
                                range_start,
                                range_end.min(command_count),
                                OcclusionPolicy::Disabled,
                            ),
                            "sparse" => selected_plan.build_capture_selected(
                                &commands,
                                &repairs,
                                &sparse_indices,
                                &[],
                            ),
                            _ => selected_plan.clear_for_build(),
                        }

                        let mut samples = Vec::with_capacity(31);
                        for _ in 0..31 {
                            let started = Instant::now();
                            base_plan.build(&commands, &repairs);
                            match selection_mode {
                                "range" => selected_plan.build_range(
                                    &commands,
                                    &repairs,
                                    range_start,
                                    range_end.min(command_count),
                                    OcclusionPolicy::Disabled,
                                ),
                                "sparse" => selected_plan.build_capture_selected(
                                    &commands,
                                    &repairs,
                                    &sparse_indices,
                                    &[],
                                ),
                                _ => selected_plan.clear_for_build(),
                            }
                            std::hint::black_box((
                                base_plan.stats.outer_commands_visited,
                                selected_plan.stats.outer_commands_visited,
                                base_plan.stats.command_repair_tests,
                                selected_plan.stats.command_repair_tests,
                            ));
                            samples.push(started.elapsed().as_nanos());
                        }
                        samples.sort_unstable();

                        let effect_replay_visits = if selection_mode == "range" {
                            selected_plan
                                .stats
                                .outer_commands_visited
                                .saturating_add(selected_plan.stats.planned_commands)
                        } else {
                            0
                        };
                        let replay_capture_visits = if selection_mode == "sparse" {
                            selected_plan
                                .stats
                                .outer_commands_visited
                                .saturating_add(selected_plan.stats.planned_commands)
                        } else {
                            0
                        };
                        let fallback_count = usize::from(base_plan.fallback.is_some())
                            + usize::from(
                                selection_mode != "none" && selected_plan.fallback.is_some(),
                            );
                        let legacy_scene_scan_baseline = command_count.saturating_mul(repair_count);
                        let legacy_effect_scan_baseline = if selection_mode == "range" {
                            legacy_scene_scan_baseline
                        } else {
                            0
                        };
                        let legacy_capture_scan_baseline = if selection_mode == "sparse" {
                            legacy_scene_scan_baseline
                        } else {
                            0
                        };
                        let surface_consumers = base_plan.consumer_plan.surface_ids().len();

                        eprintln!(
                            "{command_count},{repair_count},{coverage_name},{selection_mode},1,{},{},{},{},{},{},{},{legacy_scene_scan_baseline},{effect_replay_visits},{},{legacy_effect_scan_baseline},{replay_capture_visits},{},{legacy_capture_scan_baseline},{fallback_count},{},{},{}",
                            base_plan.stats.outer_commands_visited,
                            base_plan.stats.command_repair_tests,
                            base_plan.stats.planned_commands,
                            base_plan.stats.clip_pieces,
                            surface_consumers,
                            base_plan.stats.planned_commands,
                            base_plan.stats.clip_pieces,
                            if selection_mode == "range" {
                                selected_plan.stats.command_repair_tests
                            } else {
                                0
                            },
                            if selection_mode == "sparse" {
                                selected_plan.stats.command_repair_tests
                            } else {
                                0
                            },
                            percentile(&samples, 50),
                            percentile(&samples, 95),
                            percentile(&samples, 99),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn disabled_occlusion_keeps_commands_under_opaque_effect_replay_coverage() {
        let mut front = test_command(
            EglRect::new(0.0, 0.0, 32.0, 32.0),
            vec![EglRect::new(0.0, 0.0, 32.0, 32.0)],
        );
        front.layer = EglDrawLayer::Surface(2);
        let mut back = test_command(EglRect::new(0.0, 0.0, 32.0, 32.0), Vec::new());
        back.layer = EglDrawLayer::Surface(1);
        let commands = vec![back, front];
        let repairs = [OutputRect::new(0, 0, 32, 32)];
        let mut plan = SceneRegionPlan::default();

        plan.build_range(
            &commands,
            &repairs,
            0,
            commands.len(),
            OcclusionPolicy::Disabled,
        );

        assert_eq!(plan.fallback, None);
        assert_eq!(plan.commands.len(), 2);
        assert!(plan.has_command_clip(0, 0));
        assert!(plan.has_command_clip(1, 0));
    }

    #[test]
    fn capture_plan_bypasses_only_the_selected_presentation_owner_clip() {
        let owner_group = VisualGroupId::new(71).expect("valid visual group");
        let other_group = VisualGroupId::new(72).expect("valid visual group");
        let mut owner = test_command(EglRect::new(0.0, 0.0, 32.0, 32.0), Vec::new());
        owner.visual_group = Some(owner_group);
        owner.presentation_clip = Some(EglRect::new(0.0, 0.0, 0.0, 32.0));
        let mut other = test_command(EglRect::new(0.0, 0.0, 32.0, 32.0), Vec::new());
        other.visual_group = Some(other_group);
        other.presentation_clip = Some(EglRect::new(0.0, 0.0, 0.0, 32.0));
        let commands = vec![owner, other];
        let repairs = [OutputRect::new(0, 0, 32, 32)];
        let mut plan = SceneRegionPlan::default();

        plan.build_capture_selected(&commands, &repairs, &[0, 1], &[owner_group]);

        assert_eq!(plan.fallback, None);
        assert!(plan.has_command_clip(0, 0));
        assert!(!plan.has_command_clip(1, 0));
    }

    #[test]
    fn scene_region_plan_falls_back_for_overlapping_repairs() {
        let mut surface = test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new());
        surface.layer = EglDrawLayer::Surface(31);
        let commands = vec![surface];
        let repairs = [
            OutputRect::new(0, 0, 20, 20),
            OutputRect::new(10, 10, 20, 20),
        ];
        let mut plan = SceneRegionPlan::default();

        plan.build(&commands, &repairs);

        assert_eq!(plan.fallback, Some(SceneRegionFallback::OverlappingRepairs));
        assert!(plan.commands.is_empty());
        assert!(plan.clip_repair_indices.is_empty());
        assert_eq!(
            plan.surface_consumers_or_legacy(&commands, &repairs)
                .surface_ids(),
            &[31]
        );
    }

    #[test]
    fn scene_region_plan_preserves_per_repair_occlusion_overflow_fallback() {
        let opaque_regions = (0..6)
            .flat_map(|row| {
                (0..6).map(move |column| {
                    EglRect::new(column as f32 * 16.0, row as f32 * 16.0, 8.0, 8.0)
                })
            })
            .collect();
        let commands = vec![
            test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new()),
            test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), opaque_regions),
            test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new()),
        ];
        let repairs = [
            OutputRect::new(0, 0, 100, 100),
            OutputRect::new(120, 0, 100, 100),
        ];
        let oracle = legacy_repair_plans(&commands, &repairs);
        let mut plan = SceneRegionPlan::default();

        plan.build(&commands, &repairs);

        assert_eq!(plan.fallback, None);
        assert_eq!(plan.stats.occlusion_overflow_fallbacks, 1);
        for (repair_index, (decisions, stats)) in oracle.iter().enumerate() {
            assert_eq!(
                plan.stats.repairs[repair_index].overflow_fallback,
                stats.overflow_fallback
            );
            for (command_index, decision) in decisions.iter().enumerate() {
                assert_eq!(
                    plan.has_command_clip(command_index, repair_index),
                    *decision == EglVisibilityDecision::Drawable
                );
            }
        }
        assert!(!plan.has_command_clip(0, 1));
    }

    #[test]
    fn scene_region_plan_bounds_command_clip_storage() {
        let commands = (0..=MAX_SCENE_REGION_CLIP_PIECES)
            .map(|_| test_command(EglRect::new(0.0, 0.0, 1.0, 1.0), Vec::new()))
            .collect::<Vec<_>>();
        let mut plan = SceneRegionPlan::default();

        plan.build(&commands, &[OutputRect::new(0, 0, 1, 1)]);

        assert_eq!(plan.fallback, Some(SceneRegionFallback::ClipArenaOverflow));
        assert!(plan.clip_repair_indices.is_empty());
        assert!(plan.commands.is_empty());
    }

    #[test]
    fn scene_execution_mode_invalid_values_fail_closed_to_auto() {
        assert_eq!(parse_scene_execution_mode(None), SceneExecutionMode::Auto);
        assert_eq!(
            parse_scene_execution_mode(Some("region")),
            SceneExecutionMode::Region
        );
        assert_eq!(
            parse_scene_execution_mode(Some("legacy")),
            SceneExecutionMode::Legacy
        );
        assert_eq!(
            parse_scene_execution_mode(Some("invalid")),
            SceneExecutionMode::Auto
        );
        assert_eq!(
            parse_scene_execution_mode(Some("REGION")),
            SceneExecutionMode::Auto
        );
    }

    #[test]
    fn visibility_planner_accumulates_opaque_repair_coverage() {
        let commands = vec![
            test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new()),
            test_command(
                EglRect::new(0.0, 0.0, 50.0, 100.0),
                vec![EglRect::new(0.0, 0.0, 50.0, 100.0)],
            ),
            test_command(
                EglRect::new(50.0, 0.0, 50.0, 100.0),
                vec![EglRect::new(50.0, 0.0, 50.0, 100.0)],
            ),
        ];
        let mut decisions = Vec::new();

        let stats = plan_visibility(
            &commands,
            EglRect::new(10.0, 10.0, 80.0, 80.0),
            &mut decisions,
        );

        assert_eq!(
            decisions,
            vec![
                EglVisibilityDecision::Occluded,
                EglVisibilityDecision::Drawable,
                EglVisibilityDecision::Drawable,
            ]
        );
        assert_eq!(stats.commands_visited, 2);
        assert_eq!(stats.commands_drawable, 2);
        assert_eq!(stats.commands_rejected_occluded, 1);
        assert!(stats.early_terminated);
    }

    #[test]
    fn visibility_planner_uses_only_the_repaired_part_of_large_commands() {
        let commands = vec![
            test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new()),
            test_command(
                EglRect::new(20.0, 20.0, 10.0, 10.0),
                vec![EglRect::new(20.0, 20.0, 10.0, 10.0)],
            ),
        ];
        let mut decisions = Vec::new();

        let _ = plan_visibility(
            &commands,
            EglRect::new(20.0, 20.0, 10.0, 10.0),
            &mut decisions,
        );

        assert_eq!(
            decisions,
            vec![
                EglVisibilityDecision::Occluded,
                EglVisibilityDecision::Drawable,
            ]
        );
    }

    #[test]
    fn visibility_planner_keeps_lower_content_for_transparent_upper_commands() {
        let commands = vec![
            test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new()),
            test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new()),
        ];
        let mut decisions = Vec::new();

        let _ = plan_visibility(
            &commands,
            EglRect::new(0.0, 0.0, 100.0, 100.0),
            &mut decisions,
        );

        assert_eq!(
            decisions,
            vec![
                EglVisibilityDecision::Drawable,
                EglVisibilityDecision::Drawable
            ]
        );
    }

    #[test]
    fn capture_visibility_does_not_apply_final_scene_occlusion() {
        let commands = vec![
            test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new()),
            test_command(
                EglRect::new(0.0, 0.0, 100.0, 100.0),
                vec![EglRect::new(0.0, 0.0, 100.0, 100.0)],
            ),
        ];
        let mut decisions = Vec::new();
        let stats = plan_capture_visibility(
            &commands,
            &[0],
            EglRect::new(0.0, 0.0, 100.0, 100.0),
            &[],
            &mut decisions,
        );
        assert_eq!(
            decisions,
            vec![
                EglVisibilityDecision::Drawable,
                EglVisibilityDecision::Occluded
            ]
        );
        assert_eq!(stats.commands_drawable, 1);
    }

    #[test]
    fn presentation_clip_limits_visibility_and_opaque_occlusion() {
        let lower = test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new());
        let mut upper = test_command(
            EglRect::new(0.0, 0.0, 100.0, 100.0),
            vec![EglRect::new(0.0, 0.0, 100.0, 100.0)],
        );
        upper.presentation_clip = Some(EglRect::new(0.0, 0.0, 50.0, 100.0));
        let mut decisions = Vec::new();

        plan_visibility(
            &[lower, upper],
            EglRect::new(0.0, 0.0, 100.0, 100.0),
            &mut decisions,
        );

        assert_eq!(decisions[0], EglVisibilityDecision::Drawable);
        assert_eq!(decisions[1], EglVisibilityDecision::Drawable);
    }

    #[test]
    fn same_owner_capture_bypasses_only_that_owners_final_clip() {
        let same_owner = oblivion_one::compositor::VisualGroupId::new(1).expect("group");
        let other_owner = oblivion_one::compositor::VisualGroupId::new(2).expect("group");
        let mut own = test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new());
        own.visual_group = Some(same_owner);
        own.presentation_clip = Some(EglRect::new(0.0, 0.0, 50.0, 100.0));
        let mut other = test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new());
        other.visual_group = Some(other_owner);
        other.presentation_clip = Some(EglRect::new(0.0, 0.0, 50.0, 100.0));
        let mut decisions = Vec::new();

        plan_capture_visibility(
            &[own, other],
            &[0, 1],
            EglRect::new(60.0, 0.0, 10.0, 10.0),
            &[same_owner],
            &mut decisions,
        );

        assert_eq!(decisions[0], EglVisibilityDecision::Drawable);
        assert_eq!(decisions[1], EglVisibilityDecision::OutsideRemaining);
    }

    #[test]
    fn surface_consumer_planner_discards_zero_area_clips() {
        let mut hidden = test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new());
        hidden.layer = EglDrawLayer::Surface(9);
        hidden.presentation_clip = Some(EglRect::new(10.0, 10.0, 0.0, 20.0));
        let plan = plan_surface_consumers(&[hidden], &[OutputRect::new(0, 0, 100, 100)]);

        assert!(plan.surface_ids().is_empty());
    }

    #[test]
    fn surface_consumer_plan_excludes_occluded_and_outside_surfaces() {
        let commands = vec![
            EglDrawCommand {
                surface_alpha: 1.0,
                layer: EglDrawLayer::Surface(1),
                visual_group: None,
                bounds: EglRect::new(0.0, 0.0, 100.0, 100.0),
                opaque_regions: Vec::new(),
                presentation_clip: None,
                corner_mask: None,
                shadow_mask: None,
                vertex_start: 0,
                vertex_count: 6,
                sampling: SurfaceSampling::ScaledLinear,
            },
            EglDrawCommand {
                surface_alpha: 1.0,
                layer: EglDrawLayer::Surface(2),
                visual_group: None,
                bounds: EglRect::new(0.0, 0.0, 100.0, 100.0),
                opaque_regions: vec![EglRect::new(0.0, 0.0, 100.0, 100.0)],
                presentation_clip: None,
                corner_mask: None,
                shadow_mask: None,
                vertex_start: 0,
                vertex_count: 6,
                sampling: SurfaceSampling::ScaledLinear,
            },
            EglDrawCommand {
                surface_alpha: 1.0,
                layer: EglDrawLayer::Surface(3),
                visual_group: None,
                bounds: EglRect::new(200.0, 0.0, 10.0, 10.0),
                opaque_regions: Vec::new(),
                presentation_clip: None,
                corner_mask: None,
                shadow_mask: None,
                vertex_start: 0,
                vertex_count: 6,
                sampling: SurfaceSampling::ScaledLinear,
            },
        ];

        let plan = plan_surface_consumers(&commands, &[OutputRect::new(0, 0, 100, 100)]);

        assert_eq!(plan.surface_ids(), &[2]);
    }

    #[test]
    fn surface_consumer_plan_keeps_partially_visible_surface() {
        let commands = vec![
            EglDrawCommand {
                surface_alpha: 1.0,
                layer: EglDrawLayer::Surface(1),
                visual_group: None,
                bounds: EglRect::new(0.0, 0.0, 100.0, 100.0),
                opaque_regions: Vec::new(),
                presentation_clip: None,
                corner_mask: None,
                shadow_mask: None,
                vertex_start: 0,
                vertex_count: 6,
                sampling: SurfaceSampling::ScaledLinear,
            },
            EglDrawCommand {
                surface_alpha: 1.0,
                layer: EglDrawLayer::Surface(2),
                visual_group: None,
                bounds: EglRect::new(0.0, 0.0, 50.0, 100.0),
                opaque_regions: vec![EglRect::new(0.0, 0.0, 50.0, 100.0)],
                presentation_clip: None,
                corner_mask: None,
                shadow_mask: None,
                vertex_start: 0,
                vertex_count: 6,
                sampling: SurfaceSampling::ScaledLinear,
            },
        ];

        let plan = plan_surface_consumers(&commands, &[OutputRect::new(0, 0, 100, 100)]);

        assert_eq!(plan.surface_ids(), &[1, 2]);
    }

    #[test]
    fn surface_consumer_plan_inherits_visibility_overflow_fallback() {
        let mut opaque_regions = Vec::new();
        for row in 0..6 {
            for column in 0..6 {
                opaque_regions.push(EglRect::new(
                    column as f32 * 16.0,
                    row as f32 * 16.0,
                    8.0,
                    8.0,
                ));
            }
        }
        let commands = vec![
            EglDrawCommand {
                surface_alpha: 1.0,
                layer: EglDrawLayer::Surface(1),
                visual_group: None,
                bounds: EglRect::new(0.0, 0.0, 100.0, 100.0),
                opaque_regions: Vec::new(),
                presentation_clip: None,
                corner_mask: None,
                shadow_mask: None,
                vertex_start: 0,
                vertex_count: 6,
                sampling: SurfaceSampling::ScaledLinear,
            },
            EglDrawCommand {
                surface_alpha: 1.0,
                layer: EglDrawLayer::Surface(2),
                visual_group: None,
                bounds: EglRect::new(0.0, 0.0, 100.0, 100.0),
                opaque_regions,
                presentation_clip: None,
                corner_mask: None,
                shadow_mask: None,
                vertex_start: 0,
                vertex_count: 6,
                sampling: SurfaceSampling::ScaledLinear,
            },
        ];

        let plan = plan_surface_consumers(&commands, &[OutputRect::new(0, 0, 100, 100)]);

        assert_eq!(plan.surface_ids(), &[1, 2]);
    }

    #[test]
    fn visibility_planner_falls_back_to_overdraw_on_region_fragmentation() {
        let mut opaque_regions = Vec::new();
        for row in 0..6 {
            for column in 0..6 {
                opaque_regions.push(EglRect::new(
                    column as f32 * 16.0,
                    row as f32 * 16.0,
                    8.0,
                    8.0,
                ));
            }
        }
        let commands = vec![
            test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), Vec::new()),
            test_command(EglRect::new(0.0, 0.0, 100.0, 100.0), opaque_regions),
        ];
        let mut decisions = Vec::new();

        let stats = plan_visibility(
            &commands,
            EglRect::new(0.0, 0.0, 100.0, 100.0),
            &mut decisions,
        );

        assert!(stats.overflow_fallback);
        assert_eq!(decisions, vec![EglVisibilityDecision::Drawable; 2]);
    }

    #[test]
    fn visibility_planner_visits_each_command_once() {
        let commands = (0..100)
            .map(|index| test_command(EglRect::new(index as f32, 0.0, 1.0, 1.0), Vec::new()))
            .collect::<Vec<_>>();
        let mut decisions = Vec::new();

        let stats = plan_visibility(
            &commands,
            EglRect::new(0.0, 0.0, 100.0, 1.0),
            &mut decisions,
        );

        assert_eq!(stats.commands_visited, commands.len());
        assert_eq!(stats.commands_drawable, commands.len());
    }

    #[test]
    fn fullscreen_scanout_quad_changes_only_position_orientation() {
        let legacy = quad_vertices(
            EglRect::new(0.0, 0.0, 20.0, 100.0),
            OutputFramebufferOrigin::BottomLeft,
        );
        let scanout = quad_vertices(
            EglRect::new(0.0, 0.0, 20.0, 100.0),
            OutputFramebufferOrigin::TopLeftScanout,
        );

        assert_eq!(legacy[0].position, [-1.0, 1.0]);
        assert_eq!(legacy[1].position, [-1.0, -1.0]);
        assert_eq!(scanout[0].position, [-1.0, -1.0]);
        assert_eq!(scanout[1].position, [-1.0, 1.0]);
        assert_eq!(legacy[0].uv, scanout[0].uv);
        assert_eq!(legacy[1].uv, scanout[1].uv);
    }
}

pub(super) fn ensure_vertex_buffer_capacity(
    gl: &glow::Context,
    vertex_buffer: glow::Buffer,
    current_capacity: &mut usize,
    required_size: usize,
) {
    if *current_capacity >= required_size && *current_capacity > 0 {
        return;
    }
    let capacity = required_size
        .max(MIN_VERTEX_BUFFER_BYTES)
        .next_power_of_two();
    crate::gpu_residency::record_gpu_resource_resize(
        crate::gpu_residency::GpuResourceClass::UploadBufferBacking,
        (*current_capacity > 0).then_some(*current_capacity as u64),
        Some(capacity as u64),
    );
    unsafe {
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertex_buffer));
        gl.buffer_data_size(glow::ARRAY_BUFFER, capacity as i32, glow::DYNAMIC_DRAW);
    }
    *current_capacity = capacity;
}

pub(super) fn gl_scissor_to_output_rect(
    [x, y, width, height]: [i32; 4],
    output_height: u32,
    framebuffer_origin: OutputFramebufferOrigin,
) -> Option<OutputRect> {
    let top = match framebuffer_origin {
        OutputFramebufferOrigin::BottomLeft => i32::try_from(output_height)
            .ok()?
            .checked_sub(y.checked_add(height)?)?,
        OutputFramebufferOrigin::TopLeftScanout => y,
    };
    (width > 0 && height > 0).then_some(OutputRect::new(x, top, width as u32, height as u32))
}

pub(super) fn output_rect_for_egl_clip(clip: EglRect) -> Option<OutputRect> {
    if !clip.x().is_finite()
        || !clip.y().is_finite()
        || !clip.width().is_finite()
        || !clip.height().is_finite()
        || clip.width() <= 0.0
        || clip.height() <= 0.0
    {
        return None;
    }
    let left = f64::from(clip.x()).floor();
    let top = f64::from(clip.y()).floor();
    let right = (f64::from(clip.x()) + f64::from(clip.width())).ceil();
    let bottom = (f64::from(clip.y()) + f64::from(clip.height())).ceil();
    let left = left.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let top = top.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let right = right.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let bottom = bottom.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let width = (i64::from(right) - i64::from(left)).clamp(0, i64::from(u32::MAX)) as u32;
    let height = (i64::from(bottom) - i64::from(top)).clamp(0, i64::from(u32::MAX)) as u32;
    (width > 0 && height > 0).then_some(OutputRect::new(left, top, width, height))
}

pub(super) fn intersect_output_rect(left: OutputRect, right: OutputRect) -> Option<OutputRect> {
    let x = i64::from(left.x).max(i64::from(right.x));
    let y = i64::from(left.y).max(i64::from(right.y));
    let right_edge = i64::from(left.x)
        .saturating_add(i64::from(left.width))
        .min(i64::from(right.x).saturating_add(i64::from(right.width)));
    let bottom_edge = i64::from(left.y)
        .saturating_add(i64::from(left.height))
        .min(i64::from(right.y).saturating_add(i64::from(right.height)));
    (right_edge > x && bottom_edge > y).then_some(OutputRect::new(
        x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        (right_edge - x).clamp(0, i64::from(u32::MAX)) as u32,
        (bottom_edge - y).clamp(0, i64::from(u32::MAX)) as u32,
    ))
}
