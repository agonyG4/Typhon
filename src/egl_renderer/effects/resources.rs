use rustc_hash::FxHashMap as HashMap;
use std::{
    collections::{VecDeque, hash_map::Entry},
    io,
    ops::Deref,
};

use glow::HasContext;
use oblivion_one::compositor::{EffectAnchorScope, VisualGroupId};
use oblivion_one::effects::{
    CompiledFrameGraph, DualKawaseBlurSpec, EffectInstanceId, EffectWorkingSpace, GraphTextureId,
    GraphTexturePlan, GraphTextureSource, RenderPassKind,
};

use super::super::CheckpointCausalState;
use super::super::checkpoint::EglCheckpointCommandCausalSnapshot;

mod gpu_completion;
pub(crate) use gpu_completion::GpuResidencyStats;
mod admission_churn;
mod graph_eviction;
pub(crate) use admission_churn::AdmissionChurn;
mod incremental_admission;
pub(crate) use incremental_admission::IncrementalAdmissionEnvelope;
mod physical_plan;
pub(crate) use physical_plan::{ChainStructure, PhysicalResourcePlan, SharingTopology};
mod scratch_gl;
mod scratch_pool;
mod scratch_residency;

pub const DEFAULT_EFFECT_RESOURCE_HARD_BUDGET_BYTES: u64 = 128 * 1024 * 1024;
pub const DEFAULT_EFFECT_CHECKPOINT_CACHE_BUDGET_BYTES: u64 = 64 * 1024 * 1024;

const BYTES_PER_MIB: u64 = 1024 * 1024;
const EFFECT_RESOURCE_BUDGET_ENV: &str = "TYPHON_EFFECT_RESOURCE_BUDGET_MIB";
const EFFECT_CHECKPOINT_CACHE_BUDGET_ENV: &str = "TYPHON_EFFECT_CHECKPOINT_CACHE_BUDGET_MIB";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EffectResourceBudgetConfig {
    hard_budget_bytes: u64,
    checkpoint_cache_budget_bytes: u64,
}

impl EffectResourceBudgetConfig {
    pub(crate) fn from_env() -> Self {
        let hard_budget_bytes = budget_override_or_default(
            EFFECT_RESOURCE_BUDGET_ENV,
            DEFAULT_EFFECT_RESOURCE_HARD_BUDGET_BYTES,
        );
        let requested_checkpoint_budget_bytes = budget_override_or_default(
            EFFECT_CHECKPOINT_CACHE_BUDGET_ENV,
            DEFAULT_EFFECT_CHECKPOINT_CACHE_BUDGET_BYTES,
        );
        let checkpoint_cache_budget_bytes =
            requested_checkpoint_budget_bytes.min(hard_budget_bytes);
        if checkpoint_cache_budget_bytes != requested_checkpoint_budget_bytes {
            eprintln!(
                "warning: {EFFECT_CHECKPOINT_CACHE_BUDGET_ENV} exceeds the effective Effects hard budget; clamping checkpoint cache to {} MiB",
                checkpoint_cache_budget_bytes / BYTES_PER_MIB
            );
        }
        Self {
            hard_budget_bytes,
            checkpoint_cache_budget_bytes,
        }
    }
}

impl Default for EffectResourceBudgetConfig {
    fn default() -> Self {
        Self {
            hard_budget_bytes: DEFAULT_EFFECT_RESOURCE_HARD_BUDGET_BYTES,
            checkpoint_cache_budget_bytes: DEFAULT_EFFECT_CHECKPOINT_CACHE_BUDGET_BYTES,
        }
    }
}

fn budget_override_or_default(name: &str, default_bytes: u64) -> u64 {
    match parse_budget_override(name) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => default_bytes,
        Err(()) => {
            eprintln!(
                "warning: invalid {name}; using default of {} MiB",
                default_bytes / BYTES_PER_MIB
            );
            default_bytes
        }
    }
}

fn parse_budget_override(name: &str) -> Result<Option<u64>, ()> {
    let Some(value) = std::env::var_os(name) else {
        return Ok(None);
    };
    let value = value.to_str().ok_or(())?;
    let mib = value.parse::<u64>().map_err(|_| ())?;
    if mib == 0 {
        return Err(());
    }
    mib.checked_mul(BYTES_PER_MIB).map(Some).ok_or(())
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum EffectTextureFormat {
    Rgba8,
    Rgba16Float,
    /// Scalar FP16 storage, sampled with RRRR texture swizzle.
    R16FloatReplicated,
}

impl EffectTextureFormat {
    const fn bytes_per_pixel(self) -> u64 {
        match self {
            Self::Rgba8 => 4,
            Self::Rgba16Float => 8,
            Self::R16FloatReplicated => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum EffectTextureFilter {
    Nearest,
    Linear,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct EffectTextureKey {
    pub width: u32,
    pub height: u32,
    pub format: EffectTextureFormat,
    pub filter: EffectTextureFilter,
    pub working_space: EffectWorkingSpace,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct CheckpointDependencySemanticIdentity {
    instance: EffectInstanceId,
    semantic_signature: u64,
    composition: CheckpointCompositionIdentity,
    capture_layout: CheckpointCaptureLayoutIdentity,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum CheckpointAnchorIdentity {
    BeforeSurface(u32),
    ReplaceSurface(u32),
    AfterSurface(u32),
    OutputPostProcess,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct CheckpointCompositionIdentity {
    anchor: CheckpointAnchorIdentity,
    anchor_scope: EffectAnchorScope,
    visual_group: Option<VisualGroupId>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct CheckpointCaptureLayoutIdentity {
    domain: (i32, i32, u32, u32),
    texture: EffectTextureKey,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct CheckpointCaptureCacheKey {
    consumer: EffectInstanceId,
    consumer_semantic_signature: u64,
    consumer_composition: CheckpointCompositionIdentity,
    capture_domain: (i32, i32, u32, u32),
    width: u32,
    height: u32,
    format: EffectTextureFormat,
    working_space: EffectWorkingSpace,
    dependencies: Vec<CheckpointDependencySemanticIdentity>,
}

/// Non-authoritative grouping for identity-churn classification.
///
/// Backdrop source nodes compiled within one effect instance share the same
/// capture domain and ordered checkpoint dependencies, so source-node identity
/// does not distinguish their captured-scene semantics. This family key never
/// authorizes checkpoint pixel reuse; `CheckpointCaptureCacheKey` remains the
/// cache authority.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct CheckpointCaptureFamilyKey {
    consumer: EffectInstanceId,
    consumer_composition: CheckpointCompositionIdentity,
    format: EffectTextureFormat,
    working_space: EffectWorkingSpace,
    dependencies: Vec<CheckpointDependencySemanticIdentity>,
}

impl CheckpointCaptureCacheKey {
    fn family(&self) -> CheckpointCaptureFamilyKey {
        CheckpointCaptureFamilyKey {
            consumer: self.consumer,
            consumer_composition: self.consumer_composition,
            format: self.format,
            working_space: self.working_space,
            dependencies: self.dependencies.clone(),
        }
    }
}

fn checkpoint_composition_identity(
    pass: &oblivion_one::effects::CompiledRenderPass,
) -> CheckpointCompositionIdentity {
    let anchor = match pass.anchor {
        oblivion_one::compositor::EffectAnchor::BeforeSurface(surface) => {
            CheckpointAnchorIdentity::BeforeSurface(surface)
        }
        oblivion_one::compositor::EffectAnchor::ReplaceSurface(surface) => {
            CheckpointAnchorIdentity::ReplaceSurface(surface)
        }
        oblivion_one::compositor::EffectAnchor::AfterSurface(surface) => {
            CheckpointAnchorIdentity::AfterSurface(surface)
        }
        oblivion_one::compositor::EffectAnchor::OutputPostProcess => {
            CheckpointAnchorIdentity::OutputPostProcess
        }
    };
    let visual_group = match pass.anchor_scope {
        EffectAnchorScope::Surface => None,
        EffectAnchorScope::VisualGroup => pass.visual_group,
    };
    CheckpointCompositionIdentity {
        anchor,
        anchor_scope: pass.anchor_scope,
        visual_group,
    }
}

/// Build a cross-frame identity from compositor-owned effect semantics and
/// capture texture layout. Frame-local graph IDs are resolved to producer
/// instances and never become part of the returned key.
pub(crate) fn checkpoint_capture_cache_key(
    graph: &CompiledFrameGraph,
    pass: &oblivion_one::effects::CompiledRenderPass,
) -> Option<CheckpointCaptureCacheKey> {
    if pass.kind != RenderPassKind::SceneCapture {
        return None;
    }
    let consumer = graph
        .instances
        .iter()
        .find(|instance| instance.id == pass.instance)?;
    let output = pass.output?;
    let capture_texture = graph.textures.iter().find(|texture| texture.id == output)?;
    let capture_key = texture_key(capture_texture);
    let mut dependencies = Vec::with_capacity(pass.checkpoint_dependencies.len());
    for dependency in &pass.checkpoint_dependencies {
        let producer = graph
            .passes
            .iter()
            .find(|candidate| candidate.id == *dependency)?;
        let producer_instance = graph
            .instances
            .iter()
            .find(|instance| instance.id == producer.instance)?;
        let producer_capture = graph.passes.iter().find(|candidate| {
            candidate.instance == producer_instance.id
                && candidate.kind == RenderPassKind::SceneCapture
        })?;
        let producer_capture_output = producer_capture.output?;
        let producer_capture_texture = graph
            .textures
            .iter()
            .find(|texture| texture.id == producer_capture_output)?;
        dependencies.push(CheckpointDependencySemanticIdentity {
            instance: producer_instance.id,
            semantic_signature: producer_instance.semantic_signature,
            composition: checkpoint_composition_identity(producer),
            capture_layout: CheckpointCaptureLayoutIdentity {
                domain: (
                    producer_capture_texture.domain.x,
                    producer_capture_texture.domain.y,
                    producer_capture_texture.domain.width,
                    producer_capture_texture.domain.height,
                ),
                texture: texture_key(producer_capture_texture),
            },
        });
    }
    Some(CheckpointCaptureCacheKey {
        consumer: consumer.id,
        consumer_semantic_signature: consumer.semantic_signature,
        consumer_composition: checkpoint_composition_identity(pass),
        capture_domain: (
            capture_texture.domain.x,
            capture_texture.domain.y,
            capture_texture.domain.width,
            capture_texture.domain.height,
        ),
        width: capture_texture.width,
        height: capture_texture.height,
        format: capture_key.format,
        working_space: capture_texture.working_space,
        dependencies,
    })
}

impl EffectTextureKey {
    pub const fn new(
        width: u32,
        height: u32,
        format: EffectTextureFormat,
        filter: EffectTextureFilter,
        working_space: EffectWorkingSpace,
    ) -> Self {
        Self {
            width,
            height,
            format,
            filter,
            working_space,
        }
    }

    pub fn estimated_bytes(self) -> Result<u64, EffectResourceError> {
        if self.width == 0 || self.height == 0 {
            return Err(EffectResourceError::InvalidDimensions);
        }
        u64::from(self.width)
            .checked_mul(u64::from(self.height))
            .and_then(|pixels| pixels.checked_mul(self.format.bytes_per_pixel()))
            .ok_or(EffectResourceError::SizeOverflow)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectResourceError {
    InvalidBudget,
    InvalidDimensions,
    SizeOverflow,
    TextureIdOverflow,
    InvalidGraphLifetime,
    BudgetExceeded {
        requested_bytes: u64,
        current_bytes: u64,
        budget_bytes: u64,
    },
    UnknownTexture(u64),
    TextureAlreadyReturned(u64),
}

impl std::fmt::Display for EffectResourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for EffectResourceError {}

static NEXT_EFFECT_POOL_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PooledEffectTexture {
    pub id: u64,
    pub key: EffectTextureKey,
    pub bytes: u64,
    last_used: u64,
    last_graph_scope: u64,
    checked_out: bool,
    purpose: EffectTexturePurpose,
    scratch_epoch: u64,
    scratch_reused_across_frames: bool,
    last_scratch_use: Option<std::time::Instant>,
    identity: crate::gpu_residency::GpuResourceIdentity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum EffectTexturePurpose {
    #[default]
    Scratch,
    Checkpoint,
    LifecycleRetained,
    Capture,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GraphTextureBindingOwnership {
    FrameTransient,
    CheckpointCache,
    PrecomputedBackdropAlias,
    /// Borrowed from a frame-local capture owner; never releases the lease.
    SharedCaptureAlias,
    /// Owned by the retained effect output cache; never returned to the pool
    /// by graph texture release.
    RetainedOutput,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GraphTextureBinding {
    texture: PooledEffectTexture,
    ownership: GraphTextureBindingOwnership,
}

impl GraphTextureBinding {
    pub(crate) fn transient(texture: PooledEffectTexture) -> Self {
        Self {
            texture,
            ownership: GraphTextureBindingOwnership::FrameTransient,
        }
    }

    pub(crate) fn checkpoint_cache(texture: PooledEffectTexture) -> Self {
        Self {
            texture,
            ownership: GraphTextureBindingOwnership::CheckpointCache,
        }
    }

    pub(crate) fn shared_capture_alias(texture: PooledEffectTexture) -> Self {
        Self {
            texture,
            ownership: GraphTextureBindingOwnership::SharedCaptureAlias,
        }
    }

    pub(crate) fn retained_output(texture: PooledEffectTexture) -> Self {
        Self {
            texture,
            ownership: GraphTextureBindingOwnership::RetainedOutput,
        }
    }

    pub(crate) fn storage_bytes_per_pixel(&self) -> u8 {
        self.texture.key.format.bytes_per_pixel() as u8
    }

    pub(crate) fn ownership(&self) -> GraphTextureBindingOwnership {
        self.ownership
    }

    pub(crate) fn precomputed_backdrop_alias(texture: PooledEffectTexture) -> Self {
        Self {
            texture,
            ownership: GraphTextureBindingOwnership::PrecomputedBackdropAlias,
        }
    }

    pub(crate) fn into_texture(self) -> PooledEffectTexture {
        self.texture
    }

    pub(crate) fn into_transient(self) -> Option<PooledEffectTexture> {
        (self.ownership == GraphTextureBindingOwnership::FrameTransient).then_some(self.texture)
    }

    pub(crate) fn is_checkpoint_cache(&self) -> bool {
        self.ownership == GraphTextureBindingOwnership::CheckpointCache
    }

    #[cfg(test)]
    pub(crate) fn is_precomputed_backdrop_alias(&self) -> bool {
        self.ownership == GraphTextureBindingOwnership::PrecomputedBackdropAlias
    }
}

impl Deref for GraphTextureBinding {
    type Target = PooledEffectTexture;

    fn deref(&self) -> &Self::Target {
        &self.texture
    }
}

/// Total bytes the retained effect output cache may hold. Retained textures
/// stay checked out of the pool, so checkpoint admission already sees them.
pub(crate) const RETAINED_EFFECT_OUTPUT_BUDGET_BYTES: u64 = 32 * 1024 * 1024;

/// What a retained effect output was rendered for: the instance semantics and
/// the exact texture layout the composite samples.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RetainedEffectOutputIdentity {
    pub(crate) semantic_signature: u64,
    pub(crate) texture: GraphTexturePlan,
}

impl RetainedEffectOutputIdentity {
    pub(crate) fn new(semantic_signature: u64, texture: &GraphTexturePlan) -> Self {
        let mut texture = texture.clone();
        // Graph-local ids and lifetimes change every compile; the layout does not.
        texture.id = GraphTextureId::new(1).expect("non-zero texture id");
        texture.first_use = None;
        texture.last_use = None;
        Self {
            semantic_signature,
            texture,
        }
    }
}

/// The last pre-composite texture of an effect instance, kept across frames
/// while the causal stability plan proves the instance output unchanged.
#[derive(Debug)]
struct RetainedEffectOutput {
    texture: PooledEffectTexture,
    identity: RetainedEffectOutputIdentity,
    /// Logical texture region holding current pixels.
    valid: oblivion_one::effects::EffectRegion,
    frame_serial: u64,
    bytes: u64,
    /// Invalidated this frame: still bound by graphs already planned for this
    /// frame, dropped by the next refresh.
    expired: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CheckpointCacheCompatibility {
    pub(crate) output_size: (u32, u32),
    pub(crate) framebuffer_origin_top_left: bool,
    pub(crate) effect_registry_generation: u64,
}

#[derive(Debug)]
struct CachedCheckpointCapture {
    texture: PooledEffectTexture,
    last_populated_frame_serial: Option<u64>,
}

/// Identity of a shared window-blur backdrop. The blurred texture is reused only while the
/// replayed scene prefix below the earliest shared blur is identical, compared through the
/// causal snapshot of each command.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PrecomputedBackdropCacheKey {
    output_size: (u32, u32),
    blur: DualKawaseBlurSpec,
    working_space: EffectWorkingSpace,
    prefix: Vec<EglCheckpointCommandCausalSnapshot>,
}

impl PrecomputedBackdropCacheKey {
    /// Whether this key was built from the same output and scene prefix.
    pub(in crate::egl_renderer) fn matches_prefix(
        &self,
        output_size: (u32, u32),
        prefix: &[EglCheckpointCommandCausalSnapshot],
    ) -> bool {
        self.output_size == output_size && self.prefix == prefix
    }

    pub(in crate::egl_renderer) fn matches_blur(
        &self,
        blur: DualKawaseBlurSpec,
        working_space: EffectWorkingSpace,
    ) -> bool {
        self.blur == blur && self.working_space == working_space
    }

    pub(in crate::egl_renderer) fn new(
        output_size: (u32, u32),
        blur: DualKawaseBlurSpec,
        working_space: EffectWorkingSpace,
        prefix: Vec<EglCheckpointCommandCausalSnapshot>,
    ) -> Self {
        Self {
            output_size,
            blur,
            working_space,
            prefix,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CheckpointCacheAdmissionStats {
    pub(crate) candidates_total: usize,
    pub(crate) candidates_considered: usize,
    pub(crate) resident_candidates: usize,
    pub(crate) newly_admitted_candidates: usize,
    pub(crate) skipped_entry_limit: usize,
    pub(crate) skipped_graph_peak_unknown: usize,
    pub(crate) skipped_graph_pressure: usize,
    pub(crate) skipped_budget: usize,
    pub(crate) skipped_hard_budget: usize,
    pub(crate) skipped_checkpoint_budget: usize,
    pub(crate) skipped_size: usize,
    pub(crate) skipped_allocation: usize,
    pub(crate) skipped_budget_bytes: u64,
    pub(crate) skipped_hard_budget_bytes: u64,
    pub(crate) skipped_checkpoint_budget_bytes: u64,
    pub(crate) graph_peak_known: bool,
    pub(crate) graph_peak_bytes: u64,
    pub(crate) base_checked_out_bytes: u64,
    pub(crate) hard_budget_bytes: u64,
    pub(crate) checkpoint_cache_soft_budget_bytes: u64,
    pub(crate) checkpoint_cache_bytes_at_admission: u64,
    // Historical telemetry meaning: this remains the global pool hard budget.
    pub(crate) budget_bytes: u64,
    pub(crate) additional_budget_needed_for_all_candidates_bytes: u64,
    pub(crate) additional_budget_needed_known: bool,
    pub(crate) additional_checkpoint_budget_needed_for_all_candidates_bytes: u64,
    pub(crate) additional_checkpoint_budget_needed_known: bool,
    pub(crate) cache_cleared_for_graph_pressure: bool,
}

pub(crate) struct PreparedCheckpointCaptures {
    pub(crate) bindings: HashMap<GraphTextureId, GraphTextureBinding>,
    pub(crate) preparations: HashMap<GraphTextureId, CheckpointCapturePreparation>,
    pub(crate) admission: CheckpointCacheAdmissionStats,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CheckpointCapturePreparation {
    pub(crate) newly_admitted: bool,
    pub(crate) identity_churn: bool,
}

#[derive(Debug)]
struct CheckpointCacheCausalBaseline {
    frame_serial: u64,
    state: CheckpointCausalState,
}

const MAX_CHECKPOINT_CACHE_ENTRIES: usize = 32;

#[derive(Debug)]
pub struct EffectResourcePool {
    textures: HashMap<EffectTextureKey, Vec<PooledEffectTexture>>,
    current_bytes: u64,
    peak_bytes: u64,
    budget_bytes: u64,
    next_id: u64,
    clock: u64,
    pending_evicted_ids: VecDeque<u64>,
    eviction_count: usize,
    pressure_evicted_estimated_bytes: u64,
    protected_pressure_eviction_count: u64,
    protected_pressure_evicted_estimated_bytes: u64,
    allocation_count: usize,
    reuse_count: usize,
    retirement_count: usize,
    event_counters: crate::gpu_residency::GenerationEventCounters,
    scratch_residency: scratch_residency::ScratchResidencyState,
    graph_eviction_forecast: Option<graph_eviction::GraphEvictionForecast>,
    recreation_history: Option<Box<graph_eviction::RecreationHistory>>,
    gpu_residency: Option<Box<gpu_completion::GpuResidency>>,
    #[cfg(test)]
    graph_allocation_formats: [u64; 2],
}

impl EffectResourcePool {
    pub fn new() -> Self {
        Self::with_budget(DEFAULT_EFFECT_RESOURCE_HARD_BUDGET_BYTES)
            .expect("stable default effect resource budget is non-zero")
    }

    pub fn with_budget(budget_bytes: u64) -> Result<Self, EffectResourceError> {
        if budget_bytes == 0 {
            return Err(EffectResourceError::InvalidBudget);
        }
        let generation = NEXT_EFFECT_POOL_GENERATION
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .max(1);
        Ok(Self {
            textures: HashMap::default(),
            current_bytes: 0,
            peak_bytes: 0,
            budget_bytes,
            next_id: 1,
            clock: 0,
            pending_evicted_ids: VecDeque::new(),
            eviction_count: 0,
            pressure_evicted_estimated_bytes: 0,
            protected_pressure_eviction_count: 0,
            protected_pressure_evicted_estimated_bytes: 0,
            allocation_count: 0,
            reuse_count: 0,
            retirement_count: 0,
            event_counters: crate::gpu_residency::GenerationEventCounters::new(generation),
            scratch_residency: scratch_residency::ScratchResidencyState::default(),
            graph_eviction_forecast: None,
            recreation_history: None,
            gpu_residency: None,
            #[cfg(test)]
            graph_allocation_formats: [0; 2],
        })
    }

    #[cfg(test)]
    pub fn checkout(
        &mut self,
        key: EffectTextureKey,
    ) -> Result<PooledEffectTexture, EffectResourceError> {
        self.checkout_with_purpose(key, EffectTexturePurpose::Scratch)
    }

    #[allow(dead_code)]
    pub fn cleanup_size_history(&mut self) -> Vec<u64> {
        let mut removed = Vec::new();
        self.textures.retain(|_, textures| {
            textures.retain(|texture| {
                if texture.checked_out {
                    true
                } else {
                    removed.push(texture.id);
                    false
                }
            });
            !textures.is_empty()
        });
        self.retirement_count = self.retirement_count.saturating_add(removed.len());
        for id in &removed {
            self.event_counters
                .record_retirement(crate::gpu_residency::GpuResourceIdentity::new(
                    self.event_counters.generation(),
                    *id,
                ));
        }
        self.recalculate_current_bytes();
        removed
    }

    #[allow(dead_code)]
    pub fn budget_bytes(&self) -> u64 {
        self.budget_bytes
    }

    #[allow(dead_code)]
    pub fn current_bytes(&self) -> u64 {
        self.current_bytes
    }

    fn checked_out_bytes(&self) -> u64 {
        self.textures
            .values()
            .flatten()
            .filter(|texture| texture.checked_out)
            .map(|texture| texture.bytes)
            .fold(0, u64::saturating_add)
    }

    #[allow(dead_code)]
    pub fn peak_bytes(&self) -> u64 {
        self.peak_bytes
    }

    pub fn cached_key_count(&self) -> usize {
        self.textures.len()
    }

    #[allow(dead_code)]
    pub fn is_checked_out(&self, id: u64) -> bool {
        self.textures
            .values()
            .flatten()
            .any(|texture| texture.id == id && texture.checked_out)
    }

    #[cfg(test)]
    pub(super) fn contains_texture(&self, id: u64) -> bool {
        self.textures
            .values()
            .flatten()
            .any(|texture| texture.id == id)
    }

    #[allow(dead_code)]
    pub fn evicted_texture_ids(&self) -> Vec<u64> {
        self.pending_evicted_ids.iter().copied().collect()
    }

    pub fn drain_evicted_texture_ids(&mut self) -> Vec<u64> {
        self.pending_evicted_ids.drain(..).collect()
    }

    fn evict_until_fits(&mut self, requested_bytes: u64) {
        if self.current_bytes.saturating_add(requested_bytes) <= self.budget_bytes {
            return;
        }
        // Rank idle candidates once, using the existing pressure policy.
        // Never select checked-out textures, including retained/cache owners.
        let mut candidates = smallvec::SmallVec::<
            [(std::cmp::Reverse<usize>, u8, u64, u64, u64, bool, u64, bool); 8],
        >::new();
        let cost_forecast = self
            .graph_eviction_forecast
            .as_ref()
            .filter(|f| f.cost_aware);
        for texture in self
            .textures
            .values()
            .flatten()
            .filter(|texture| !texture.checked_out)
        {
            let protected_scratch = texture.purpose == EffectTexturePurpose::Scratch
                && self.scratch_residency.protects_epoch(texture.scratch_epoch);
            let tier = match (texture.purpose, protected_scratch) {
                (EffectTexturePurpose::Scratch, false) => 0,
                (EffectTexturePurpose::Scratch, true) => 2,
                _ => 1,
            };
            let next_use = self
                .graph_eviction_forecast
                .as_ref()
                .map_or(0, |forecast| forecast.next_use(texture.key));
            let unobserved = self
                .gpu_residency
                .as_ref()
                .is_some_and(|r| r.is_unobserved(texture));
            candidates.push((
                std::cmp::Reverse(next_use),
                tier,
                texture.last_used,
                texture.id,
                texture.bytes,
                protected_scratch,
                cost_forecast.map_or(0, |f| {
                    f.loss(
                        texture,
                        self.recreation_history.as_deref(),
                        self.clock,
                        protected_scratch,
                    )
                }),
                unobserved,
            ));
        }
        let (count, projected) = graph_eviction::select_victims(
            &mut candidates,
            self.current_bytes,
            self.budget_bytes,
            requested_bytes,
            cost_forecast.is_some(),
        );
        let selected = &candidates[..count];
        if selected.is_empty() {
            return;
        }
        // Small retirement batches avoid hash allocation; large batches
        // compact the pool in one traversal with constant-time membership.
        let indexed = (selected.len() > 8).then(|| {
            selected
                .iter()
                .map(|entry| entry.3)
                .collect::<rustc_hash::FxHashSet<_>>()
        });
        self.textures.retain(|_, textures| {
            textures.retain(|texture| {
                let remove = indexed.as_ref().map_or_else(
                    || selected.iter().any(|entry| entry.3 == texture.id),
                    |ids| ids.contains(&texture.id),
                );
                debug_assert!(!remove || !texture.checked_out);
                !remove
            });
            !textures.is_empty()
        });
        self.current_bytes = projected;
        for &(_, _, _, id, bytes, protected_scratch, _, unobserved) in selected {
            if let Some(r) = self.gpu_residency.as_mut() {
                r.record_eviction(unobserved);
            }
            self.event_counters
                .record_retirement(crate::gpu_residency::GpuResourceIdentity::new(
                    self.event_counters.generation(),
                    id,
                ));
            self.retirement_count = self.retirement_count.saturating_add(1);
            self.pending_evicted_ids.push_back(id);
            self.eviction_count = self.eviction_count.saturating_add(1);
            self.pressure_evicted_estimated_bytes =
                self.pressure_evicted_estimated_bytes.saturating_add(bytes);
            if protected_scratch {
                self.protected_pressure_eviction_count =
                    self.protected_pressure_eviction_count.saturating_add(1);
                self.protected_pressure_evicted_estimated_bytes = self
                    .protected_pressure_evicted_estimated_bytes
                    .saturating_add(bytes);
            }
        }
    }

    fn recalculate_current_bytes(&mut self) {
        self.current_bytes = self
            .textures
            .values()
            .flatten()
            .map(|texture| texture.bytes)
            .sum();
    }
}

impl Default for EffectResourcePool {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
pub(crate) struct EffectGlResourceCache {
    pool: EffectResourcePool,
    physical_plan_memo: Option<Box<physical_plan::PhysicalResourceMemo>>,
    checkpoint_cache_budget_bytes: u64,
    gl_textures: HashMap<u64, glow::Texture>,
    gl_texture_bytes: HashMap<u64, u64>,
    scratch_fbo: Option<glow::Framebuffer>,
    scratch_fbo_attachment: Option<u64>,
    lifecycle_composition_fbo: Option<glow::Framebuffer>,
    lifecycle_composition_fbo_attachment: Option<u64>,
    checkpoint_captures: HashMap<CheckpointCaptureCacheKey, CachedCheckpointCapture>,
    checkpoint_compatibility: Option<CheckpointCacheCompatibility>,
    checkpoint_frame_serial: u64,
    cache_use_deadlines: HashMap<u64, std::time::Instant>,
    checkpoint_causal_baseline: Option<CheckpointCacheCausalBaseline>,
    precomputed_backdrop: Option<(PrecomputedBackdropCacheKey, PooledEffectTexture)>,
    retained_outputs: HashMap<EffectInstanceId, RetainedEffectOutput>,
    scratch_residency_publisher:
        Option<std::sync::Arc<crate::gpu_residency::AtomicEffectScratchResidencySnapshot>>,
}

#[allow(dead_code)]
impl EffectGlResourceCache {
    pub(crate) fn new() -> Self {
        Self::with_budget_config(EffectResourceBudgetConfig::default())
            .expect("default Effects resource budgets are valid")
    }

    pub(crate) fn with_budget_config(
        config: EffectResourceBudgetConfig,
    ) -> Result<Self, EffectResourceError> {
        debug_assert!(config.checkpoint_cache_budget_bytes <= config.hard_budget_bytes);
        Ok(Self {
            pool: EffectResourcePool::with_budget(config.hard_budget_bytes)?,
            physical_plan_memo: None,
            checkpoint_cache_budget_bytes: config.checkpoint_cache_budget_bytes,
            gl_textures: HashMap::default(),
            gl_texture_bytes: HashMap::default(),
            scratch_fbo: None,
            scratch_fbo_attachment: None,
            lifecycle_composition_fbo: None,
            lifecycle_composition_fbo_attachment: None,
            checkpoint_captures: HashMap::default(),
            checkpoint_compatibility: None,
            checkpoint_frame_serial: 0,
            cache_use_deadlines: HashMap::default(),
            checkpoint_causal_baseline: None,
            precomputed_backdrop: None,
            retained_outputs: HashMap::default(),
            scratch_residency_publisher: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_budget(budget_bytes: u64) -> Result<Self, EffectResourceError> {
        Self::with_budgets(budget_bytes, budget_bytes)
    }

    pub(crate) fn with_budgets(
        hard_budget_bytes: u64,
        checkpoint_cache_budget_bytes: u64,
    ) -> Result<Self, EffectResourceError> {
        if hard_budget_bytes == 0
            || checkpoint_cache_budget_bytes == 0
            || checkpoint_cache_budget_bytes > hard_budget_bytes
        {
            return Err(EffectResourceError::InvalidBudget);
        }
        Self::with_budget_config(EffectResourceBudgetConfig {
            hard_budget_bytes,
            checkpoint_cache_budget_bytes,
        })
    }

    pub(crate) fn acquire(
        &mut self,
        gl: &glow::Context,
        key: EffectTextureKey,
    ) -> Result<PooledEffectTexture, Box<dyn std::error::Error>> {
        self.acquire_with_purpose(gl, key, EffectTexturePurpose::Scratch)
    }

    fn acquire_with_purpose(
        &mut self,
        gl: &glow::Context,
        key: EffectTextureKey,
        purpose: EffectTexturePurpose,
    ) -> Result<PooledEffectTexture, Box<dyn std::error::Error>> {
        let checkout = self.pool.checkout_with_purpose(key, purpose);
        // A failed admission may already have retired reusable backing.
        // Drain physical retirements even on the error path.
        for id in self.pool.drain_evicted_texture_ids() {
            self.delete_effect_texture(gl, id);
        }
        let texture = checkout?;
        if let Entry::Vacant(entry) = self.gl_textures.entry(texture.id) {
            let started = self
                .pool
                .graph_eviction_forecast
                .as_ref()
                .is_some_and(|f| f.cost_aware)
                .then(std::time::Instant::now);

            let gl_texture = match unsafe { gl.create_texture() } {
                Ok(texture) => texture,
                Err(error) => {
                    let _ = self.pool.return_texture(texture);
                    return Err(io::Error::other(error).into());
                }
            };
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(gl_texture));
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MIN_FILTER,
                    match key.filter {
                        EffectTextureFilter::Nearest => glow::NEAREST as i32,
                        EffectTextureFilter::Linear => glow::LINEAR as i32,
                    },
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MAG_FILTER,
                    match key.filter {
                        EffectTextureFilter::Nearest => glow::NEAREST as i32,
                        EffectTextureFilter::Linear => glow::LINEAR as i32,
                    },
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_WRAP_S,
                    glow::CLAMP_TO_EDGE as i32,
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_WRAP_T,
                    glow::CLAMP_TO_EDGE as i32,
                );
                let internal_format = match key.format {
                    EffectTextureFormat::Rgba8 => glow::RGBA8,
                    EffectTextureFormat::Rgba16Float => glow::RGBA16F,
                    EffectTextureFormat::R16FloatReplicated => glow::R16F,
                };
                if key.format == EffectTextureFormat::R16FloatReplicated {
                    for channel in [
                        glow::TEXTURE_SWIZZLE_R,
                        glow::TEXTURE_SWIZZLE_G,
                        glow::TEXTURE_SWIZZLE_B,
                        glow::TEXTURE_SWIZZLE_A,
                    ] {
                        gl.tex_parameter_i32(glow::TEXTURE_2D, channel, glow::RED as i32);
                    }
                }
                gl.tex_storage_2d(
                    glow::TEXTURE_2D,
                    1,
                    internal_format,
                    key.width as i32,
                    key.height as i32,
                );
            }
            crate::gpu_residency::record_gpu_resource_allocation(
                crate::gpu_residency::GpuResourceClass::EffectTextureBacking,
                Some(texture.bytes),
            );
            crate::gpu_residency::record_gpu_resource_allocation(
                crate::gpu_residency::GpuResourceClass::GlTextureObject,
                None,
            );
            self.gl_texture_bytes.insert(texture.id, texture.bytes);
            entry.insert(gl_texture);
            #[cfg(test)]
            {
                if key.format != EffectTextureFormat::R16FloatReplicated {
                    let i = usize::from(key.format == EffectTextureFormat::Rgba16Float);
                    self.pool.graph_allocation_formats[i] += 1;
                }
            }
            if let Some(start) = started {
                let ns = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
                self.pool
                    .recreation_history
                    .get_or_insert_with(Default::default)
                    .observe(key, ns, self.pool.clock);
            }
        }
        Ok(texture)
    }

    pub(super) fn delete_effect_texture(&mut self, gl: &glow::Context, id: u64) {
        let Some(gl_texture) = self.gl_textures.remove(&id) else {
            return;
        };
        self.detach_retired_effect_texture(gl, id);
        unsafe { gl.delete_texture(gl_texture) };
        if let Some(bytes) = self.gl_texture_bytes.remove(&id) {
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::EffectTextureBacking,
                Some(bytes),
            );
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::GlTextureObject,
                None,
            );
        }
    }

    /// An unbound FBO can retain deleted texture storage. Detach only
    /// matching attachments, preserving the object and both GL bindings.
    fn detach_retired_effect_texture(&mut self, gl: &glow::Context, id: u64) {
        let scratch = (self.scratch_fbo_attachment == Some(id))
            .then_some(self.scratch_fbo)
            .flatten();
        let lifecycle = (self.lifecycle_composition_fbo_attachment == Some(id))
            .then_some(self.lifecycle_composition_fbo)
            .flatten();
        if scratch.is_none() && lifecycle.is_none() {
            return;
        }
        if scratch.is_some() {
            self.scratch_fbo_attachment = None;
        }
        if lifecycle.is_some() {
            self.lifecycle_composition_fbo_attachment = None;
        }
        unsafe {
            let draw = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
            for framebuffer in [scratch, lifecycle].into_iter().flatten() {
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(framebuffer));
                gl.framebuffer_texture_2d(
                    glow::DRAW_FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    None,
                    0,
                );
            }
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, draw);
        }
    }

    pub(super) fn delete_effect_framebuffer(
        &mut self,
        gl: &glow::Context,
        framebuffer: glow::Framebuffer,
    ) {
        unsafe { gl.delete_framebuffer(framebuffer) };
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::FramebufferObject,
            None,
        );
    }

    pub(crate) fn physical_resource_plan(
        &mut self,
        graph: &CompiledFrameGraph,
        enabled: bool,
    ) -> (Option<std::sync::Arc<PhysicalResourcePlan>>, bool) {
        if !enabled {
            return (None, false);
        }
        self.physical_plan_memo
            .get_or_insert_with(Default::default)
            .get(graph)
    }

    pub(crate) fn prepare_graph(
        &mut self,
        gl: &glow::Context,
        graph: &CompiledFrameGraph,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut live = HashMap::default();
        let releases = GraphTextureReleaseSchedule::new(graph);
        let result = (|| {
            for pass in &graph.passes {
                for texture_id in pass.inputs.iter().copied().chain(pass.output) {
                    let plan = graph_texture_plan(graph, texture_id)?;
                    if matches!(
                        plan.source,
                        GraphTextureSource::Output | GraphTextureSource::PrecomputedBackdrop
                    ) || live.contains_key(&texture_id)
                    {
                        continue;
                    }
                    let texture = self.acquire_plan(gl, plan)?;
                    live.insert(texture_id, GraphTextureBinding::transient(texture));
                }
                releases.release(self, pass.id, &mut live)?;
            }
            Ok::<(), Box<dyn std::error::Error>>(())
        })();
        // Always return graph-owned leases, even when preflight fails midway.
        // The exact fallback must not inherit checked-out scratch resources.
        let cleanup = self.release_graph(live);
        result.and(cleanup)
    }

    /// Only the first active graph owns the advisory pool scope. Nested
    /// lifecycle work may use the same pool but cannot overwrite its owner.
    #[cfg(test)]
    pub(crate) fn begin_gpu_residency(
        &mut self,
        scope: u64,
        history: super::gpu_timing::GraphCompletionHistory,
    ) -> bool {
        self.begin_gpu_residency_with_policy(scope, history, false)
    }

    pub(crate) fn begin_gpu_residency_with_policy(
        &mut self,
        scope: u64,
        history: super::gpu_timing::GraphCompletionHistory,
        opportunity_only: bool,
    ) -> bool {
        if scope == 0 {
            return false;
        }
        let residency = self.pool.gpu_residency.get_or_insert_with(Default::default);
        if residency.scope() != 0 {
            return false;
        }
        residency.begin_with_policy(scope, history, opportunity_only);
        true
    }

    pub(crate) fn end_gpu_residency(&mut self, scope: u64) -> GpuResidencyStats {
        self.pool
            .gpu_residency
            .as_mut()
            .filter(|r| scope != 0 && r.scope() == scope)
            .map_or_else(Default::default, |r| r.end())
    }

    #[cfg(test)]
    pub(crate) fn gpu_residency_active(&self) -> bool {
        self.pool
            .gpu_residency
            .as_ref()
            .is_some_and(|r| r.scope() != 0)
    }

    pub(crate) fn begin_graph_eviction_forecast(
        &mut self,
        graph: &CompiledFrameGraph,
        selected: &[oblivion_one::effects::GraphPassId],
        bound: &HashMap<GraphTextureId, GraphTextureBinding>,
        cost_aware: bool,
        compact: &rustc_hash::FxHashSet<GraphTextureId>,
    ) -> bool {
        debug_assert!(self.pool.graph_eviction_forecast.is_none());
        self.pool.graph_eviction_forecast = graph_eviction::GraphEvictionForecast::prepare(
            graph,
            selected,
            bound,
            self.pool.current_bytes,
            self.pool.budget_bytes,
            cost_aware,
            compact,
        );
        self.pool.graph_eviction_forecast.is_some()
    }

    pub(crate) fn advance_graph_eviction_forecast(&mut self, position: usize) {
        if let Some(forecast) = self.pool.graph_eviction_forecast.as_mut() {
            forecast.advance(position);
        }
    }

    pub(crate) fn end_graph_eviction_forecast(&mut self) {
        self.pool.graph_eviction_forecast = None;
    }

    #[cfg(test)]
    pub(crate) fn graph_allocation_formats(&self) -> [u64; 2] {
        self.pool.graph_allocation_formats
    }

    #[cfg(test)]
    pub(crate) fn has_graph_eviction_forecast(&self) -> bool {
        self.pool.graph_eviction_forecast.is_some()
    }

    pub(crate) fn forecast_admission_churn(
        &self,
        graph: &CompiledFrameGraph,
        skipped: &rustc_hash::FxHashSet<oblivion_one::effects::GraphPassId>,
        aliases: &rustc_hash::FxHashSet<GraphTextureId>,
        retire: impl FnMut(
            &GraphTexturePlan,
            oblivion_one::effects::GraphPassId,
        ) -> oblivion_one::effects::GraphPassId,
    ) -> Option<AdmissionChurn> {
        admission_churn::forecast(&self.pool, graph, skipped, aliases, retire)
    }

    pub(crate) fn forecast_policy_admission_churn(
        &self,
        graph: &CompiledFrameGraph,
        skipped: &rustc_hash::FxHashSet<oblivion_one::effects::GraphPassId>,
        aliases: &rustc_hash::FxHashSet<GraphTextureId>,
        cost_aware: bool,
        retire: impl FnMut(
            &GraphTexturePlan,
            oblivion_one::effects::GraphPassId,
        ) -> oblivion_one::effects::GraphPassId,
    ) -> Option<AdmissionChurn> {
        admission_churn::forecast_policy(&self.pool, graph, skipped, aliases, cost_aware, retire)
    }

    pub(crate) fn forecast_incremental_admission_churn(
        &self,
        physical: &PhysicalResourcePlan,
        graph: &CompiledFrameGraph,
        base: (
            &rustc_hash::FxHashSet<oblivion_one::effects::GraphPassId>,
            &rustc_hash::FxHashSet<GraphTextureId>,
        ),
        alternative: Option<(
            &rustc_hash::FxHashSet<oblivion_one::effects::GraphPassId>,
            &rustc_hash::FxHashSet<GraphTextureId>,
        )>,
        retire: impl FnMut(
            bool,
            &GraphTexturePlan,
            oblivion_one::effects::GraphPassId,
        ) -> oblivion_one::effects::GraphPassId,
    ) -> Option<(AdmissionChurn, AdmissionChurn, usize)> {
        physical
            .churn_topology(graph)?
            .pair(&self.pool, graph, base, alternative, retire)
    }

    pub(crate) fn graph_resident_budget(&self) -> (u64, u64) {
        (self.pool.current_bytes(), self.pool.budget_bytes())
    }

    /// Only checked-out leases are non-evictable under hard budget pressure.
    pub(crate) fn graph_admission_budget(&self) -> (u64, u64) {
        (self.pool.checked_out_bytes(), self.pool.budget_bytes())
    }

    pub(crate) fn supports_scalar_fp16(gl: &glow::Context) -> bool {
        // Conservative GLES capability gate. Core GLES3 provides swizzles
        // and half-float sampling; this extension adds R16F rendering.
        gl.supported_extensions()
            .contains("GL_EXT_color_buffer_float")
    }

    pub(crate) fn acquire_compact_plan(
        &mut self,
        gl: &glow::Context,
        plan: &GraphTexturePlan,
    ) -> Result<PooledEffectTexture, Box<dyn std::error::Error>> {
        self.acquire(gl, scalar_texture_key(plan))
    }

    pub(crate) fn acquire_plan(
        &mut self,
        gl: &glow::Context,
        plan: &GraphTexturePlan,
    ) -> Result<PooledEffectTexture, Box<dyn std::error::Error>> {
        self.acquire(gl, texture_key(plan))
    }

    fn acquire_plan_with_purpose(
        &mut self,
        gl: &glow::Context,
        plan: &GraphTexturePlan,
        purpose: EffectTexturePurpose,
    ) -> Result<PooledEffectTexture, Box<dyn std::error::Error>> {
        self.acquire_with_purpose(gl, texture_key(plan), purpose)
    }

    pub(crate) fn begin_checkpoint_frame(&mut self) -> u64 {
        if self.checkpoint_frame_serial == u64::MAX {
            self.checkpoint_frame_serial = 1;
            self.invalidate_checkpoint_capture_contents();
        } else {
            self.checkpoint_frame_serial += 1;
        }
        self.checkpoint_frame_serial
    }

    pub(crate) fn checkpoint_frame_serial(&self) -> u64 {
        self.checkpoint_frame_serial
    }

    pub(crate) fn checkpoint_causal_state_for_frame(
        &self,
        frame_serial: u64,
    ) -> Option<&CheckpointCausalState> {
        self.checkpoint_causal_baseline
            .as_ref()
            .filter(|baseline| baseline.frame_serial.checked_add(1) == Some(frame_serial))
            .map(|baseline| &baseline.state)
    }

    pub(crate) fn promote_checkpoint_causal_state(
        &mut self,
        frame_serial: u64,
        scene: &super::super::EglCheckpointSceneCausalSnapshot,
        effects: HashMap<EffectInstanceId, super::super::checkpoint::CheckpointEffectCausalState>,
        ordinary_prefix_occlusion_allowed: bool,
        arena: &mut super::super::checkpoint::CheckpointCommandArena,
    ) -> bool {
        if frame_serial != self.checkpoint_frame_serial {
            self.invalidate_checkpoint_causal_state();
            return false;
        }
        if let Some(baseline) = self.checkpoint_causal_baseline.as_mut() {
            baseline.state.scene.copy_from_arena(scene, arena);
            baseline.state.effects = effects;
            baseline.state.ordinary_prefix_occlusion_allowed = ordinary_prefix_occlusion_allowed;
            baseline.frame_serial = frame_serial;
            // Trim large retained evidence at a bounded cadence, not each frame.
            if frame_serial % 1024 == 0 {
                baseline.state.scene.trim_spare_capacity();
            }
        } else {
            let mut snapshot = super::super::EglCheckpointSceneCausalSnapshot {
                output_size: scene.output_size,
                commands: Vec::new(),
                presentation_visual_group_owners: Default::default(),
            };
            snapshot.copy_from_arena(scene, arena);
            self.checkpoint_causal_baseline = Some(CheckpointCacheCausalBaseline {
                frame_serial,
                state: CheckpointCausalState {
                    ordinary_prefix_occlusion_allowed,
                    scene: snapshot,
                    effects,
                },
            });
        }
        true
    }

    pub(crate) fn invalidate_checkpoint_causal_state(&mut self) {
        self.checkpoint_causal_baseline = None;
    }

    pub(crate) fn checkpoint_cache_stats(&self) -> (usize, u64) {
        let entries = self.checkpoint_captures.len();
        let bytes = self
            .checkpoint_captures
            .values()
            .map(|capture| capture.texture.bytes)
            .fold(0, u64::saturating_add);
        (entries, bytes)
    }

    pub(crate) fn prepare_checkpoint_captures(
        &mut self,
        gl: &glow::Context,
        compatibility: CheckpointCacheCompatibility,
        graph_peak_bytes: Option<u64>,
        candidates: &[(CheckpointCaptureCacheKey, GraphTexturePlan)],
    ) -> PreparedCheckpointCaptures {
        let candidates_considered = candidates.len().min(MAX_CHECKPOINT_CACHE_ENTRIES);
        let mut admission = CheckpointCacheAdmissionStats {
            candidates_total: candidates.len(),
            candidates_considered,
            skipped_entry_limit: candidates.len().saturating_sub(candidates_considered),
            graph_peak_known: graph_peak_bytes.is_some(),
            graph_peak_bytes: graph_peak_bytes.unwrap_or_default(),
            hard_budget_bytes: self.pool.budget_bytes(),
            checkpoint_cache_soft_budget_bytes: self.checkpoint_cache_budget_bytes,
            // Legacy telemetry field: this remains the global pool hard budget.
            budget_bytes: self.pool.budget_bytes(),
            ..Default::default()
        };
        self.update_checkpoint_compatibility(compatibility);
        let resident_families = self
            .checkpoint_captures
            .keys()
            .map(CheckpointCaptureCacheKey::family)
            .collect::<rustc_hash::FxHashSet<_>>();
        let identity_churn_keys = candidates
            .iter()
            .take(candidates_considered)
            .filter_map(|(key, _)| {
                (!self.checkpoint_captures.contains_key(key)
                    && resident_families.contains(&key.family()))
                .then_some(key.clone())
            })
            .collect::<rustc_hash::FxHashSet<_>>();
        self.retain_checkpoint_captures(
            candidates
                .iter()
                .take(candidates_considered)
                .map(|(key, _)| key),
        );

        if let Some(graph_peak_bytes) = graph_peak_bytes {
            if self
                .pool
                .checked_out_bytes()
                .saturating_add(graph_peak_bytes)
                > self.pool.budget_bytes()
            {
                admission.cache_cleared_for_graph_pressure = true;
                self.clear_checkpoint_capture_cache();
            }
        } else {
            self.clear_checkpoint_capture_cache();
            admission.skipped_graph_peak_unknown = candidates_considered;
        }

        let base_checked_out_bytes = self.pool.checked_out_bytes();
        admission.base_checked_out_bytes = base_checked_out_bytes;
        let checkpoint_cache_bytes = self.checkpoint_cache_stats().1;
        admission.checkpoint_cache_bytes_at_admission = checkpoint_cache_bytes;
        let mut missing_candidate_bytes = Some(0_u64);
        for (key, plan) in candidates.iter().take(candidates_considered) {
            if self.checkpoint_captures.contains_key(key) {
                continue;
            }
            missing_candidate_bytes = missing_candidate_bytes.and_then(|required| {
                texture_key(plan)
                    .estimated_bytes()
                    .ok()
                    .and_then(|bytes| required.checked_add(bytes))
            });
        }

        if let Some(required_bytes) =
            missing_candidate_bytes.and_then(|bytes| checkpoint_cache_bytes.checked_add(bytes))
        {
            admission.additional_checkpoint_budget_needed_for_all_candidates_bytes =
                required_bytes.saturating_sub(admission.checkpoint_cache_soft_budget_bytes);
            admission.additional_checkpoint_budget_needed_known = true;
        }

        if let Some(graph_peak_bytes) = graph_peak_bytes {
            let required_bytes_for_all_candidates = base_checked_out_bytes
                .checked_add(graph_peak_bytes)
                .and_then(|required| {
                    missing_candidate_bytes.and_then(|bytes| required.checked_add(bytes))
                });
            if let Some(required_bytes) = required_bytes_for_all_candidates {
                admission.additional_budget_needed_for_all_candidates_bytes =
                    required_bytes.saturating_sub(admission.budget_bytes);
                admission.additional_budget_needed_known = true;
            }
        }

        let Some(graph_peak_bytes) = graph_peak_bytes else {
            return PreparedCheckpointCaptures {
                bindings: HashMap::default(),
                preparations: HashMap::default(),
                admission,
            };
        };

        if base_checked_out_bytes.saturating_add(graph_peak_bytes) > self.pool.budget_bytes() {
            admission.skipped_graph_pressure = candidates_considered;
            return PreparedCheckpointCaptures {
                bindings: HashMap::default(),
                preparations: HashMap::default(),
                admission,
            };
        }

        let mut checkpoint_cache_bytes = checkpoint_cache_bytes;
        let mut bindings = HashMap::default();
        let mut preparations = HashMap::default();
        for (key, plan) in candidates.iter().take(candidates_considered) {
            let was_resident = self.checkpoint_captures.contains_key(key);
            let mut newly_admitted = false;
            if !was_resident {
                let bytes = match texture_key(plan).estimated_bytes() {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        admission.skipped_size = admission.skipped_size.saturating_add(1);
                        continue;
                    }
                };
                if self
                    .pool
                    .checked_out_bytes()
                    .saturating_add(graph_peak_bytes)
                    .saturating_add(bytes)
                    > self.pool.budget_bytes()
                {
                    admission.skipped_budget = admission.skipped_budget.saturating_add(1);
                    admission.skipped_budget_bytes =
                        admission.skipped_budget_bytes.saturating_add(bytes);
                    admission.skipped_hard_budget = admission.skipped_hard_budget.saturating_add(1);
                    admission.skipped_hard_budget_bytes =
                        admission.skipped_hard_budget_bytes.saturating_add(bytes);
                    continue;
                }
                let Some(new_checkpoint_cache_bytes) = checkpoint_cache_bytes.checked_add(bytes)
                else {
                    admission.skipped_budget = admission.skipped_budget.saturating_add(1);
                    admission.skipped_budget_bytes =
                        admission.skipped_budget_bytes.saturating_add(bytes);
                    admission.skipped_checkpoint_budget =
                        admission.skipped_checkpoint_budget.saturating_add(1);
                    admission.skipped_checkpoint_budget_bytes = admission
                        .skipped_checkpoint_budget_bytes
                        .saturating_add(bytes);
                    continue;
                };
                if new_checkpoint_cache_bytes > self.checkpoint_cache_budget_bytes {
                    admission.skipped_budget = admission.skipped_budget.saturating_add(1);
                    admission.skipped_budget_bytes =
                        admission.skipped_budget_bytes.saturating_add(bytes);
                    admission.skipped_checkpoint_budget =
                        admission.skipped_checkpoint_budget.saturating_add(1);
                    admission.skipped_checkpoint_budget_bytes = admission
                        .skipped_checkpoint_budget_bytes
                        .saturating_add(bytes);
                    continue;
                }
                let texture = match self.acquire_plan_with_purpose(
                    gl,
                    plan,
                    EffectTexturePurpose::Checkpoint,
                ) {
                    Ok(texture) => texture,
                    Err(_) => {
                        admission.skipped_allocation =
                            admission.skipped_allocation.saturating_add(1);
                        continue;
                    }
                };
                self.insert_checkpoint_capture(
                    key.clone(),
                    CachedCheckpointCapture {
                        texture,
                        last_populated_frame_serial: None,
                    },
                );
                checkpoint_cache_bytes = new_checkpoint_cache_bytes;
                admission.newly_admitted_candidates =
                    admission.newly_admitted_candidates.saturating_add(1);
                newly_admitted = true;
            } else {
                admission.resident_candidates = admission.resident_candidates.saturating_add(1);
            }
            if let Some(cached) = self.checkpoint_captures.get(key) {
                bindings.insert(
                    plan.id,
                    GraphTextureBinding::checkpoint_cache(cached.texture.clone()),
                );
                preparations.insert(
                    plan.id,
                    CheckpointCapturePreparation {
                        newly_admitted,
                        identity_churn: newly_admitted && identity_churn_keys.contains(key),
                    },
                );
            }
        }
        PreparedCheckpointCaptures {
            bindings,
            preparations,
            admission,
        }
    }

    fn update_checkpoint_compatibility(
        &mut self,
        compatibility: CheckpointCacheCompatibility,
    ) -> bool {
        if self.checkpoint_compatibility == Some(compatibility) {
            return false;
        }
        self.clear_checkpoint_capture_cache();
        self.checkpoint_compatibility = Some(compatibility);
        true
    }

    fn retain_checkpoint_captures<'a>(
        &mut self,
        live_keys: impl IntoIterator<Item = &'a CheckpointCaptureCacheKey>,
    ) {
        let live_keys = live_keys.into_iter().collect::<rustc_hash::FxHashSet<_>>();
        let stale_keys = self
            .checkpoint_captures
            .keys()
            .filter(|key| !live_keys.contains(key))
            .cloned()
            .collect::<Vec<_>>();
        for key in stale_keys {
            self.evict_checkpoint_capture(&key);
        }
    }

    pub(crate) fn checkpoint_capture_texture(
        &self,
        key: &CheckpointCaptureCacheKey,
    ) -> Option<PooledEffectTexture> {
        self.checkpoint_captures
            .get(key)
            .map(|cached| cached.texture.clone())
    }

    pub(crate) fn checkpoint_capture_needs_full_refresh(
        &self,
        key: &CheckpointCaptureCacheKey,
        frame_serial: u64,
    ) -> bool {
        !self.checkpoint_captures.get(key).is_some_and(|cached| {
            cached
                .last_populated_frame_serial
                .and_then(|serial| serial.checked_add(1))
                == Some(frame_serial)
        })
    }

    pub(crate) fn checkpoint_capture_populated_in_frame(
        &self,
        key: &CheckpointCaptureCacheKey,
        serial: u64,
    ) -> bool {
        self.checkpoint_captures
            .get(key)
            .is_some_and(|entry| entry.last_populated_frame_serial == Some(serial))
    }

    pub(crate) fn mark_checkpoint_capture_populated(
        &mut self,
        key: &CheckpointCaptureCacheKey,
        frame_serial: u64,
    ) {
        if let Some(cached) = self.checkpoint_captures.get_mut(key) {
            cached.last_populated_frame_serial = Some(frame_serial);
        }
    }

    pub(crate) fn invalidate_checkpoint_capture(&mut self, key: &CheckpointCaptureCacheKey) {
        if let Some(cached) = self.checkpoint_captures.get_mut(key) {
            cached.last_populated_frame_serial = None;
        }
    }

    pub(crate) fn invalidate_checkpoint_capture_contents(&mut self) {
        self.invalidate_checkpoint_causal_state();
        self.clear_precomputed_backdrop();
        self.expire_retained_effect_outputs();
        for cached in self.checkpoint_captures.values_mut() {
            cached.last_populated_frame_serial = None;
        }
    }

    /// Retained outputs stop being reused from the next frame on. Their
    /// textures stay owned until then: graphs planned for this frame removed
    /// the passes that would rebuild them and still composite from them.
    pub(crate) fn expire_retained_effect_outputs(&mut self) {
        for entry in self.retained_outputs.values_mut() {
            entry.expired = true;
        }
    }

    pub(crate) fn clear_retained_effect_outputs(&mut self) {
        let entries = std::mem::take(&mut self.retained_outputs);
        for entry in entries.into_values() {
            let _ = self.release(entry.texture);
        }
    }

    /// Keeps only entries proven current: refreshed on the previous (or this)
    /// frame, not expired, and accepted by `keep` (causally unchanged, same identity). Every other
    /// entry is released.
    pub(crate) fn refresh_retained_effect_outputs(
        &mut self,
        mut keep: impl FnMut(EffectInstanceId, &RetainedEffectOutputIdentity) -> bool,
    ) {
        let frame_serial = self.checkpoint_frame_serial;
        let stale = self
            .retained_outputs
            .iter()
            .filter(|(id, entry)| {
                entry.expired
                    || (entry.frame_serial != frame_serial
                        && entry.frame_serial.checked_add(1) != Some(frame_serial))
                    || !keep(**id, &entry.identity)
            })
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in stale {
            if let Some(entry) = self.retained_outputs.remove(&id) {
                let _ = self.release(entry.texture);
            }
        }
        for entry in self.retained_outputs.values_mut() {
            entry.frame_serial = frame_serial;
        }
    }

    /// Drops `region` from the instance's retained valid pixels. Returns
    /// whether a retained output was there.
    pub(crate) fn invalidate_retained_effect_output_region(
        &mut self,
        instance: EffectInstanceId,
        region: &oblivion_one::effects::EffectRegion,
    ) -> bool {
        let frame_serial = self.checkpoint_frame_serial;
        let Some(entry) = self
            .retained_outputs
            .get_mut(&instance)
            .filter(|entry| entry.frame_serial == frame_serial)
        else {
            return false;
        };
        entry.valid = entry.valid.subtract(region);
        true
    }

    /// The retained texture and its valid region, when refreshed this frame.
    pub(crate) fn retained_effect_output(
        &self,
        instance: EffectInstanceId,
    ) -> Option<(&PooledEffectTexture, &oblivion_one::effects::EffectRegion)> {
        self.retained_outputs
            .get(&instance)
            .filter(|entry| entry.frame_serial == self.checkpoint_frame_serial)
            .map(|entry| (&entry.texture, &entry.valid))
    }

    /// Records `texture` as the instance's retained output with `valid`
    /// current pixels. A different previously retained texture is released.
    /// Returns the texture when it cannot be retained (over budget); the
    /// caller then releases it as a frame transient.
    pub(crate) fn store_retained_effect_output(
        &mut self,
        instance: EffectInstanceId,
        identity: RetainedEffectOutputIdentity,
        texture: PooledEffectTexture,
        valid: oblivion_one::effects::EffectRegion,
    ) -> Result<Option<PooledEffectTexture>, EffectResourceError> {
        let frame_serial = self.checkpoint_frame_serial;
        if let Some(entry) = self.retained_outputs.get_mut(&instance)
            && entry.texture == texture
        {
            entry.identity = identity;
            entry.valid = valid;
            entry.frame_serial = frame_serial;
            self.note_cache_texture_use(texture.id, std::time::Instant::now());
            return Ok(None);
        }
        if let Some(previous) = self.retained_outputs.remove(&instance) {
            self.release(previous.texture)?;
        }
        let bytes = texture_key(&identity.texture).estimated_bytes()?;
        let retained_bytes = self
            .retained_outputs
            .values()
            .map(|entry| entry.bytes)
            .sum::<u64>();
        if retained_bytes.saturating_add(bytes) > RETAINED_EFFECT_OUTPUT_BUDGET_BYTES {
            return Ok(Some(texture));
        }
        self.note_cache_texture_use(texture.id, std::time::Instant::now());
        self.retained_outputs.insert(
            instance,
            RetainedEffectOutput {
                texture,
                identity,
                valid,
                frame_serial,
                bytes,
                expired: false,
            },
        );
        Ok(None)
    }

    pub(crate) fn retained_effect_output_stats(&self) -> (usize, u64) {
        (
            self.retained_outputs.len(),
            self.retained_outputs
                .values()
                .map(|entry| entry.bytes)
                .sum(),
        )
    }

    pub(crate) fn clear_checkpoint_capture_cache(&mut self) {
        self.invalidate_checkpoint_causal_state();
        self.clear_precomputed_backdrop();
        self.expire_retained_effect_outputs();
        let entries = std::mem::take(&mut self.checkpoint_captures);
        for cached in entries.into_values() {
            let _ = self.release(cached.texture);
        }
    }

    /// Takes the cached shared backdrop out of the cache. The texture is returned only when its
    /// key matches; a mismatched entry is released.
    pub(crate) fn take_precomputed_backdrop(
        &mut self,
        key: &PrecomputedBackdropCacheKey,
    ) -> Option<PooledEffectTexture> {
        let (stored_key, texture) = self.precomputed_backdrop.take()?;
        self.cache_use_deadlines.remove(&texture.id);
        if stored_key == *key {
            return Some(texture);
        }
        let _ = self.release(texture);
        None
    }

    pub(crate) fn stored_precomputed_backdrop_key(&self) -> Option<&PrecomputedBackdropCacheKey> {
        self.precomputed_backdrop.as_ref().map(|(key, _)| key)
    }

    pub(crate) fn store_precomputed_backdrop(
        &mut self,
        key: PrecomputedBackdropCacheKey,
        texture: PooledEffectTexture,
    ) {
        self.clear_precomputed_backdrop();
        self.pool
            .set_purpose(&texture, EffectTexturePurpose::Checkpoint);
        self.note_cache_texture_use(texture.id, std::time::Instant::now());
        self.precomputed_backdrop = Some((key, texture));
    }

    pub(crate) fn clear_precomputed_backdrop(&mut self) {
        if let Some((_, texture)) = self.precomputed_backdrop.take() {
            let _ = self.release(texture);
        }
    }

    fn evict_checkpoint_capture(&mut self, key: &CheckpointCaptureCacheKey) {
        if let Some(cached) = self.checkpoint_captures.remove(key) {
            let _ = self.release(cached.texture);
        }
    }

    pub(crate) fn acquire_graph(
        &mut self,
        gl: &glow::Context,
        graph: &CompiledFrameGraph,
    ) -> Result<HashMap<GraphTextureId, GraphTextureBinding>, Box<dyn std::error::Error>> {
        let mut checked_out = HashMap::default();
        for texture in &graph.textures {
            if matches!(
                texture.source,
                GraphTextureSource::Output | GraphTextureSource::PrecomputedBackdrop
            ) {
                continue;
            }
            match self.acquire(gl, texture_key(texture)) {
                Ok(realized) => {
                    checked_out.insert(texture.id, GraphTextureBinding::transient(realized));
                }
                Err(error) => {
                    let _ = self.release_graph(checked_out);
                    return Err(error);
                }
            }
        }
        Ok(checked_out)
    }

    pub(crate) fn release_graph(
        &mut self,
        textures: HashMap<GraphTextureId, GraphTextureBinding>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut first_error = None;
        for texture in textures.into_values() {
            if let Some(texture) = texture.into_transient()
                && let Err(error) = self.release(texture)
            {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), |error| Err(error.into()))
    }

    pub(crate) fn texture(&self, texture: &PooledEffectTexture) -> Option<glow::Texture> {
        self.gl_textures.get(&texture.id).copied()
    }

    pub(crate) fn physical_texture_id(&self, texture: &PooledEffectTexture) -> Option<u64> {
        self.gl_textures
            .contains_key(&texture.id)
            .then_some(texture.id)
    }

    pub(crate) fn scratch_framebuffer_identity(&self) -> Option<String> {
        self.scratch_fbo
            .as_ref()
            .map(|framebuffer| format!("{framebuffer:?}"))
    }

    pub(crate) fn bind_render_target(
        &mut self,
        gl: &glow::Context,
        texture: &PooledEffectTexture,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.bind_render_target_to(gl, texture, glow::FRAMEBUFFER)
            .map(|_| ())
    }

    pub(crate) fn bind_draw_target(
        &mut self,
        gl: &glow::Context,
        texture: &PooledEffectTexture,
    ) -> Result<glow::Framebuffer, Box<dyn std::error::Error>> {
        self.bind_render_target_to(gl, texture, glow::DRAW_FRAMEBUFFER)
    }

    pub(crate) fn bind_lifecycle_composition_target(
        &mut self,
        gl: &glow::Context,
        texture: &PooledEffectTexture,
    ) -> Result<glow::Framebuffer, Box<dyn std::error::Error>> {
        let framebuffer = if let Some(framebuffer) = self.lifecycle_composition_fbo {
            framebuffer
        } else {
            let framebuffer = unsafe { gl.create_framebuffer().map_err(io::Error::other)? };
            crate::gpu_residency::record_gpu_resource_allocation(
                crate::gpu_residency::GpuResourceClass::FramebufferObject,
                None,
            );
            self.lifecycle_composition_fbo = Some(framebuffer);
            framebuffer
        };
        self.attach_render_target_to_framebuffer(gl, texture, glow::FRAMEBUFFER, framebuffer)
    }

    pub(crate) fn bind_read_target(
        &mut self,
        gl: &glow::Context,
        texture: &PooledEffectTexture,
    ) -> Result<glow::Framebuffer, Box<dyn std::error::Error>> {
        self.bind_render_target_to(gl, texture, glow::READ_FRAMEBUFFER)
    }

    #[cfg(test)]
    pub(crate) fn read_effect_texture_rgba_f32(
        &mut self,
        gl: &glow::Context,
        texture: &PooledEffectTexture,
        width: u32,
        height: u32,
    ) -> Result<Vec<[f32; 4]>, Box<dyn std::error::Error>> {
        self.bind_read_target(gl, texture)?;
        let mut bytes =
            vec![0_u8; width as usize * height as usize * 4 * std::mem::size_of::<f32>()];
        unsafe {
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.read_pixels(
                0,
                0,
                width as i32,
                height as i32,
                glow::RGBA,
                glow::FLOAT,
                glow::PixelPackData::Slice(Some(&mut bytes)),
            );
        }
        Ok(bytes
            .chunks_exact(4 * std::mem::size_of::<f32>())
            .map(|pixel| {
                std::array::from_fn(|channel| {
                    let start = channel * std::mem::size_of::<f32>();
                    f32::from_ne_bytes(pixel[start..start + 4].try_into().unwrap())
                })
            })
            .collect())
    }

    fn bind_render_target_to(
        &mut self,
        gl: &glow::Context,
        texture: &PooledEffectTexture,
        framebuffer_target: u32,
    ) -> Result<glow::Framebuffer, Box<dyn std::error::Error>> {
        let framebuffer = if let Some(framebuffer) = self.scratch_fbo {
            framebuffer
        } else {
            let framebuffer = unsafe { gl.create_framebuffer().map_err(io::Error::other)? };
            crate::gpu_residency::record_gpu_resource_allocation(
                crate::gpu_residency::GpuResourceClass::FramebufferObject,
                None,
            );
            self.scratch_fbo = Some(framebuffer);
            framebuffer
        };
        self.attach_render_target_to_framebuffer(gl, texture, framebuffer_target, framebuffer)
    }

    fn attach_render_target_to_framebuffer(
        &mut self,
        gl: &glow::Context,
        texture: &PooledEffectTexture,
        framebuffer_target: u32,
        framebuffer: glow::Framebuffer,
    ) -> Result<glow::Framebuffer, Box<dyn std::error::Error>> {
        let gl_texture = self
            .texture(texture)
            .ok_or_else(|| io::Error::other("effect texture was not realized"))?;
        unsafe {
            gl.bind_framebuffer(framebuffer_target, Some(framebuffer));
            gl.framebuffer_texture_2d(
                framebuffer_target,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(gl_texture),
                0,
            );
            if self.scratch_fbo == Some(framebuffer) {
                self.scratch_fbo_attachment = Some(texture.id);
            } else if self.lifecycle_composition_fbo == Some(framebuffer) {
                self.lifecycle_composition_fbo_attachment = Some(texture.id);
            }
            if gl.check_framebuffer_status(framebuffer_target) != glow::FRAMEBUFFER_COMPLETE {
                gl.bind_framebuffer(framebuffer_target, None);
                return Err(io::Error::other("effect framebuffer is incomplete").into());
            }
        }
        Ok(framebuffer)
    }

    pub(crate) fn unbind_render_target(&self, gl: &glow::Context) {
        unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, None) };
    }

    pub(crate) fn release(
        &mut self,
        texture: PooledEffectTexture,
    ) -> Result<(), EffectResourceError> {
        self.cache_use_deadlines.remove(&texture.id);
        self.pool.return_texture(texture)
    }

    pub(crate) fn acquire_lifecycle(
        &mut self,
        gl: &glow::Context,
        key: EffectTextureKey,
    ) -> Result<PooledEffectTexture, Box<dyn std::error::Error>> {
        self.acquire_with_purpose(gl, key, EffectTexturePurpose::LifecycleRetained)
    }

    pub(crate) fn acquire_capture(
        &mut self,
        gl: &glow::Context,
        key: EffectTextureKey,
    ) -> Result<PooledEffectTexture, Box<dyn std::error::Error>> {
        self.acquire_with_purpose(gl, key, EffectTexturePurpose::Capture)
    }

    fn insert_checkpoint_capture(
        &mut self,
        key: CheckpointCaptureCacheKey,
        capture: CachedCheckpointCapture,
    ) {
        self.pool
            .set_purpose(&capture.texture, EffectTexturePurpose::Checkpoint);
        self.note_cache_texture_use(capture.texture.id, std::time::Instant::now());
        self.checkpoint_captures.insert(key, capture);
    }

    pub(crate) fn cleanup_size_history(&mut self, gl: &glow::Context) {
        for id in self.pool.cleanup_size_history() {
            self.delete_effect_texture(gl, id);
        }
    }

    pub(crate) fn destroy(&mut self, gl: &glow::Context) {
        self.clear_checkpoint_capture_cache();
        self.clear_retained_effect_outputs();
        let texture_ids = self.gl_textures.keys().copied().collect::<Vec<_>>();
        for id in texture_ids {
            self.delete_effect_texture(gl, id);
        }
        if let Some(framebuffer) = self.scratch_fbo.take() {
            self.delete_effect_framebuffer(gl, framebuffer);
        }
        if let Some(framebuffer) = self.lifecycle_composition_fbo.take() {
            self.delete_effect_framebuffer(gl, framebuffer);
        }
        self.scratch_fbo_attachment = None;
        self.lifecycle_composition_fbo_attachment = None;
        self.pool.cleanup_size_history();
    }

    #[cfg(test)]
    pub(crate) fn poison_cached_textures(&mut self, gl: &glow::Context, color: [f32; 4]) -> usize {
        let cached = self
            .pool
            .textures
            .values()
            .flatten()
            .filter(|texture| !texture.checked_out)
            .cloned()
            .collect::<Vec<_>>();
        let cached_count = cached.len();
        unsafe {
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::BLEND);
            gl.clear_color(color[0], color[1], color[2], color[3]);
        }
        for texture in cached {
            self.bind_render_target(gl, &texture)
                .expect("cached effect texture is a valid poison target");
            unsafe {
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
        }
        self.unbind_render_target(gl);
        cached_count
    }
}

fn texture_key(texture: &GraphTexturePlan) -> EffectTextureKey {
    let format = if texture.source == GraphTextureSource::Intermediate {
        EffectTextureFormat::Rgba16Float
    } else {
        EffectTextureFormat::Rgba8
    };
    let filter = if matches!(texture.source, GraphTextureSource::Static(_)) {
        EffectTextureFilter::Nearest
    } else {
        EffectTextureFilter::Linear
    };
    EffectTextureKey::new(
        texture.width,
        texture.height,
        format,
        filter,
        texture.working_space,
    )
}

fn scalar_texture_key(texture: &GraphTexturePlan) -> EffectTextureKey {
    let mut key = texture_key(texture);
    key.format = EffectTextureFormat::R16FloatReplicated;
    key
}

/// Dense compiler IDs keep slots stable after fusion; diagnostic graphs
/// may use sparse/reordered IDs, so retain a checked lookup fallback.
pub(crate) fn find_graph_texture(
    graph: &CompiledFrameGraph,
    id: GraphTextureId,
) -> Option<&GraphTexturePlan> {
    let index = usize::from(id.get() - 1);
    if let Some(plan) = graph.textures.get(index).filter(|plan| plan.id == id) {
        Some(plan)
    } else {
        graph.textures.iter().find(|plan| plan.id == id)
    }
}

fn graph_texture_plan(
    graph: &CompiledFrameGraph,
    id: GraphTextureId,
) -> Result<&GraphTexturePlan, Box<dyn std::error::Error>> {
    find_graph_texture(graph, id)
        .ok_or_else(|| io::Error::other("effect graph references an unknown texture").into())
}

/// Frame-local retirement schedule. Preserve texture order within each pass,
/// including cache aliases (removed logically but never returned by them).
/// Tiny graphs avoid building an index; sparse IDs use the same scan path.
pub(crate) enum GraphTextureReleaseSchedule<'a> {
    Direct(&'a CompiledFrameGraph),
    Indexed {
        offsets: Vec<usize>,
        ids: Vec<GraphTextureId>,
    },
    Memoized {
        offsets: std::sync::Arc<[usize]>,
        ids: std::sync::Arc<[GraphTextureId]>,
    },
}

impl<'a> GraphTextureReleaseSchedule<'a> {
    pub(crate) fn new(graph: &'a CompiledFrameGraph) -> Self {
        if graph.textures.len() <= 16 {
            return Self::Direct(graph);
        }
        let max_id = graph
            .textures
            .iter()
            .filter_map(|texture| texture.last_use)
            .map(|id| usize::from(id.get()))
            .max()
            .unwrap_or(0);
        if max_id > graph.passes.len().saturating_mul(4).saturating_add(16) {
            return Self::Direct(graph);
        }
        let mut offsets = vec![0usize; max_id + 2];
        for last in graph.textures.iter().filter_map(|texture| texture.last_use) {
            offsets[usize::from(last.get()) + 1] += 1;
        }
        for index in 1..offsets.len() {
            offsets[index] += offsets[index - 1];
        }
        let total = offsets.last().copied().unwrap_or(0);
        let mut ids = vec![graph.textures[0].id; total];
        let mut cursor = offsets.clone();
        for texture in &graph.textures {
            if let Some(last) = texture.last_use {
                let position = &mut cursor[usize::from(last.get())];
                ids[*position] = texture.id;
                *position += 1;
            }
        }
        Self::Indexed { offsets, ids }
    }

    fn for_each_dead<E>(
        &self,
        pass: oblivion_one::effects::GraphPassId,
        mut visit: impl FnMut(GraphTextureId) -> Result<(), E>,
    ) -> Result<(), E> {
        match self {
            Self::Direct(graph) => {
                for texture in &graph.textures {
                    if texture.last_use == Some(pass) {
                        visit(texture.id)?;
                    }
                }
            }
            Self::Indexed { offsets, ids } => {
                let index = usize::from(pass.get());
                if let Some(range) = offsets.get(index..index + 2) {
                    for &id in &ids[range[0]..range[1]] {
                        visit(id)?;
                    }
                }
            }
            Self::Memoized { offsets, ids } => {
                let index = usize::from(pass.get());
                if let Some(range) = offsets.get(index..index + 2) {
                    for &id in &ids[range[0]..range[1]] {
                        visit(id)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn release(
        &self,
        cache: &mut EffectGlResourceCache,
        pass: oblivion_one::effects::GraphPassId,
        live: &mut HashMap<GraphTextureId, GraphTextureBinding>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.release_unheld(cache, pass, live, |_| false)
    }

    pub(crate) fn release_unheld(
        &self,
        cache: &mut EffectGlResourceCache,
        pass: oblivion_one::effects::GraphPassId,
        live: &mut HashMap<GraphTextureId, GraphTextureBinding>,
        held: impl Fn(GraphTextureId) -> bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.for_each_dead(pass, |id| {
            if held(id) {
                return Ok(());
            }
            if let Some(texture) = live
                .remove(&id)
                .and_then(GraphTextureBinding::into_transient)
            {
                cache.release(texture)?;
            }
            Ok(())
        })
    }
}

/// Validated original inclusive lifetimes. Only frame-specific extensions
/// and the sweep are recomputed for each admission trial.
struct PreparedFallbackLifetimes {
    positions: HashMap<oblivion_one::effects::GraphPassId, usize>,
    intervals: Vec<Option<(usize, usize, i128)>>,
}
impl PreparedFallbackLifetimes {
    fn new(graph: &CompiledFrameGraph) -> Result<Self, EffectResourceError> {
        let invalid = EffectResourceError::InvalidGraphLifetime;
        let mut positions = HashMap::default();
        for (i, p) in graph.passes.iter().enumerate() {
            if positions.insert(p.id, i).is_some() {
                return Err(invalid);
            }
        }
        let mut ids = HashMap::default();
        let mut intervals = Vec::with_capacity(graph.textures.len());
        for (i, t) in graph.textures.iter().enumerate() {
            let interval = match (t.first_use, t.last_use) {
                (Some(first), Some(last)) => {
                    let start = *positions.get(&first).ok_or(invalid)?;
                    let end = *positions.get(&last).ok_or(invalid)?;
                    if start > end {
                        return Err(invalid);
                    }
                    let bytes = if t.source == GraphTextureSource::Output {
                        0
                    } else {
                        i128::from(texture_key(t).estimated_bytes()?)
                    };
                    Some((start, end, bytes))
                }
                (None, None) => None,
                _ => return Err(invalid),
            };
            if ids.insert(t.id, i).is_some() {
                return Err(invalid);
            }
            intervals.push(interval);
        }
        for (i, p) in graph.passes.iter().enumerate() {
            for id in p.inputs.iter().copied().chain(p.output) {
                let index = *ids.get(&id).ok_or(invalid)?;
                if graph.textures[index].source != GraphTextureSource::Output
                    && !intervals[index].is_some_and(|(a, b, _)| a <= i && i <= b)
                {
                    return Err(invalid);
                }
            }
        }
        Ok(Self {
            positions,
            intervals,
        })
    }
    fn estimate(
        &self,
        graph: &CompiledFrameGraph,
        mut release_at: impl FnMut(
            &GraphTexturePlan,
            oblivion_one::effects::GraphPassId,
        ) -> oblivion_one::effects::GraphPassId,
    ) -> Result<u64, EffectResourceError> {
        let invalid = EffectResourceError::InvalidGraphLifetime;
        let overflow = EffectResourceError::SizeOverflow;
        let mut delta = vec![0i128; graph.passes.len() + 1];
        for (texture, interval) in graph.textures.iter().zip(&self.intervals) {
            if let Some((start, end, bytes)) = *interval {
                let last = texture.last_use.ok_or(invalid)?;
                let extended = *self
                    .positions
                    .get(&release_at(texture, last))
                    .ok_or(invalid)?;
                if extended < end {
                    return Err(invalid);
                }
                delta[start] = delta[start].checked_add(bytes).ok_or(overflow)?;
                delta[extended + 1] = delta[extended + 1].checked_sub(bytes).ok_or(overflow)?;
            }
        }
        let (mut live, mut peak) = (0i128, 0i128);
        for change in delta.into_iter().take(graph.passes.len()) {
            live = live.checked_add(change).ok_or(overflow)?;
            if live < 0 {
                return Err(invalid);
            }
            peak = peak.max(live);
        }
        u64::try_from(peak).map_err(|_| overflow)
    }
}
/// Conservative upper envelope, including all independent fallback allocations.
pub(crate) fn estimate_graph_fallback_peak(
    graph: &CompiledFrameGraph,
    release_at: impl FnMut(
        &GraphTexturePlan,
        oblivion_one::effects::GraphPassId,
    ) -> oblivion_one::effects::GraphPassId,
) -> Result<u64, EffectResourceError> {
    if graph.passes.is_empty() {
        return Ok(0);
    }
    PreparedFallbackLifetimes::new(graph)?.estimate(graph, release_at)
}

pub(crate) fn estimate_graph_peak_bytes(
    graph: &CompiledFrameGraph,
) -> Result<u64, EffectResourceError> {
    if graph.passes.is_empty() {
        return Ok(0);
    }

    let max_pass_id = graph
        .passes
        .iter()
        .map(|pass| usize::from(pass.id.get()))
        .max()
        .unwrap_or(0);
    let mut position_by_id = vec![None; max_pass_id.saturating_add(1)];
    for (position, pass) in graph.passes.iter().enumerate() {
        let id = usize::from(pass.id.get());
        let Some(mapped_position) = position_by_id.get_mut(id) else {
            return Err(EffectResourceError::InvalidGraphLifetime);
        };
        if mapped_position.is_some() {
            return Err(EffectResourceError::InvalidGraphLifetime);
        }
        *mapped_position = Some(position);
    }

    let mut delta = vec![0_i128; graph.passes.len().saturating_add(1)];
    for texture in &graph.textures {
        if texture.source == GraphTextureSource::Output {
            continue;
        }
        let (Some(first), Some(last)) = (texture.first_use, texture.last_use) else {
            continue;
        };
        let first = position_by_id
            .get(usize::from(first.get()))
            .copied()
            .flatten()
            .ok_or(EffectResourceError::InvalidGraphLifetime)?;
        let last = position_by_id
            .get(usize::from(last.get()))
            .copied()
            .flatten()
            .ok_or(EffectResourceError::InvalidGraphLifetime)?;
        if first > last {
            return Err(EffectResourceError::InvalidGraphLifetime);
        }
        let bytes = i128::from(texture_key(texture).estimated_bytes()?);
        delta[first] = delta[first]
            .checked_add(bytes)
            .ok_or(EffectResourceError::SizeOverflow)?;
        delta[last + 1] = delta[last + 1]
            .checked_sub(bytes)
            .ok_or(EffectResourceError::SizeOverflow)?;
    }

    let mut live = 0_i128;
    let mut peak = 0_i128;
    for change in delta.into_iter().take(graph.passes.len()) {
        live = live
            .checked_add(change)
            .ok_or(EffectResourceError::SizeOverflow)?;
        if live < 0 {
            return Err(EffectResourceError::InvalidGraphLifetime);
        }
        peak = peak.max(live);
    }
    u64::try_from(peak).map_err(|_| EffectResourceError::SizeOverflow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::effects::{
        CompiledRenderPass, EffectInstanceId, EffectRegion, EffectWorkingSpace, RenderPassKind,
    };
    use std::{
        ffi::{OsStr, OsString},
        sync::{Mutex, MutexGuard},
    };

    const HARD_BUDGET_ENV: &str = "TYPHON_EFFECT_RESOURCE_BUDGET_MIB";
    const CHECKPOINT_BUDGET_ENV: &str = "TYPHON_EFFECT_CHECKPOINT_CACHE_BUDGET_MIB";

    struct BudgetEnvGuard {
        _lock: MutexGuard<'static, ()>,
        hard_budget: Option<OsString>,
        checkpoint_budget: Option<OsString>,
    }

    impl BudgetEnvGuard {
        fn new() -> Self {
            static ENV_LOCK: Mutex<()> = Mutex::new(());
            let lock = ENV_LOCK.lock().unwrap();
            Self {
                _lock: lock,
                hard_budget: std::env::var_os(HARD_BUDGET_ENV),
                checkpoint_budget: std::env::var_os(CHECKPOINT_BUDGET_ENV),
            }
        }

        fn set(&self, hard_budget: Option<&OsStr>, checkpoint_budget: Option<&OsStr>) {
            // SAFETY: all budget-configuration tests serialize environment mutation with ENV_LOCK.
            unsafe {
                match hard_budget {
                    Some(value) => std::env::set_var(HARD_BUDGET_ENV, value),
                    None => std::env::remove_var(HARD_BUDGET_ENV),
                }
                match checkpoint_budget {
                    Some(value) => std::env::set_var(CHECKPOINT_BUDGET_ENV, value),
                    None => std::env::remove_var(CHECKPOINT_BUDGET_ENV),
                }
            }
        }

        fn set_strs(&self, hard_budget: Option<&str>, checkpoint_budget: Option<&str>) {
            self.set(
                hard_budget.map(OsStr::new),
                checkpoint_budget.map(OsStr::new),
            );
        }
    }

    impl Drop for BudgetEnvGuard {
        fn drop(&mut self) {
            // SAFETY: this guard still owns ENV_LOCK while restoring the process environment.
            unsafe {
                match &self.hard_budget {
                    Some(value) => std::env::set_var(HARD_BUDGET_ENV, value),
                    None => std::env::remove_var(HARD_BUDGET_ENV),
                }
                match &self.checkpoint_budget {
                    Some(value) => std::env::set_var(CHECKPOINT_BUDGET_ENV, value),
                    None => std::env::remove_var(CHECKPOINT_BUDGET_ENV),
                }
            }
        }
    }

    unsafe extern "system" fn test_gl_get_string(name: u32) -> *const u8 {
        static VERSION: &[u8] = b"2.1 test\0";
        static EXTENSIONS: &[u8] = b"\0";
        match name {
            glow::VERSION => VERSION.as_ptr(),
            glow::EXTENSIONS => EXTENSIONS.as_ptr(),
            _ => std::ptr::null(),
        }
    }

    fn test_gl_context() -> glow::Context {
        unsafe {
            glow::Context::from_loader_function(|name| {
                if name == "glGetString" {
                    test_gl_get_string as *const () as *const std::ffi::c_void
                } else {
                    std::ptr::null()
                }
            })
        }
    }

    #[test]
    fn effect_resource_budget_config_uses_two_level_defaults() {
        let env = BudgetEnvGuard::new();
        env.set_strs(None, None);

        let deterministic_default = EffectResourceBudgetConfig::default();
        assert_eq!(deterministic_default.hard_budget_bytes, 128 * 1024 * 1024);
        assert_eq!(
            deterministic_default.checkpoint_cache_budget_bytes,
            64 * 1024 * 1024
        );

        let config = EffectResourceBudgetConfig::from_env();

        assert_eq!(config.hard_budget_bytes, 128 * 1024 * 1024);
        assert_eq!(config.checkpoint_cache_budget_bytes, 64 * 1024 * 1024);
    }

    #[test]
    fn effect_resource_budget_config_parses_valid_overrides_and_clamps_soft_limit() {
        let env = BudgetEnvGuard::new();

        env.set_strs(Some("96"), None);
        let config = EffectResourceBudgetConfig::from_env();
        assert_eq!(config.hard_budget_bytes, 96 * 1024 * 1024);
        assert_eq!(config.checkpoint_cache_budget_bytes, 64 * 1024 * 1024);

        env.set_strs(None, Some("24"));
        let config = EffectResourceBudgetConfig::from_env();
        assert_eq!(config.hard_budget_bytes, 128 * 1024 * 1024);
        assert_eq!(config.checkpoint_cache_budget_bytes, 24 * 1024 * 1024);

        env.set_strs(Some("128"), Some("80"));
        let config = EffectResourceBudgetConfig::from_env();
        assert_eq!(config.hard_budget_bytes, 128 * 1024 * 1024);
        assert_eq!(config.checkpoint_cache_budget_bytes, 80 * 1024 * 1024);

        env.set_strs(Some("32"), Some("48"));
        let config = EffectResourceBudgetConfig::from_env();
        assert_eq!(config.hard_budget_bytes, 32 * 1024 * 1024);
        assert_eq!(config.checkpoint_cache_budget_bytes, 32 * 1024 * 1024);

        env.set_strs(Some("32"), None);
        let config = EffectResourceBudgetConfig::from_env();
        assert_eq!(config.hard_budget_bytes, 32 * 1024 * 1024);
        assert_eq!(config.checkpoint_cache_budget_bytes, 32 * 1024 * 1024);
    }

    #[test]
    fn effect_resource_budget_config_rejects_invalid_overrides_independently() {
        let env = BudgetEnvGuard::new();
        let hard_invalid_values = ["0", "not-a-number", "18446744073709551615"];
        for value in hard_invalid_values {
            env.set_strs(Some(value), Some("16"));
            let config = EffectResourceBudgetConfig::from_env();
            assert_eq!(config.hard_budget_bytes, 128 * 1024 * 1024, "{value}");
            assert_eq!(config.checkpoint_cache_budget_bytes, 16 * 1024 * 1024);
        }

        let checkpoint_invalid_values = ["0", "not-a-number", "18446744073709551615"];
        for value in checkpoint_invalid_values {
            env.set_strs(Some("96"), Some(value));
            let config = EffectResourceBudgetConfig::from_env();
            assert_eq!(config.hard_budget_bytes, 96 * 1024 * 1024);
            assert_eq!(
                config.checkpoint_cache_budget_bytes,
                64 * 1024 * 1024,
                "{value}"
            );
        }

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            env.set(
                Some(OsString::from_vec(vec![0xff]).as_os_str()),
                Some(OsStr::new("16")),
            );
            let config = EffectResourceBudgetConfig::from_env();
            assert_eq!(config.hard_budget_bytes, 128 * 1024 * 1024);
            assert_eq!(config.checkpoint_cache_budget_bytes, 16 * 1024 * 1024);

            env.set(
                Some(OsStr::new("96")),
                Some(OsString::from_vec(vec![0xff]).as_os_str()),
            );
            let config = EffectResourceBudgetConfig::from_env();
            assert_eq!(config.hard_budget_bytes, 96 * 1024 * 1024);
            assert_eq!(config.checkpoint_cache_budget_bytes, 64 * 1024 * 1024);
        }
    }

    fn backdrop_stack_graph(generation: u64, source_damage: EffectRegion) -> CompiledFrameGraph {
        use oblivion_one::{
            compositor::{
                EffectAnchor, EffectAnchorScope, EffectSceneOrder, ResolvedEffectInstance,
                ResolvedEffectScene,
            },
            effects::{
                DualKawaseBlurSpec, EffectAlphaMode, EffectFailurePolicy, EffectFrameDemand,
                EffectNode, EffectNodeId, EffectOutsets, EffectParameterBlock, EffectProgram,
                EffectProgramId, EffectSource, EffectWorkingSpace, FrameExecutionPlan,
                compile_frame_execution_plan, validate_effect_program,
            },
        };

        let source = EffectNodeId::new(1).unwrap();
        let blur = EffectNodeId::new(2).unwrap();
        let program = EffectProgram {
            id: EffectProgramId::new(1).unwrap(),
            nodes: vec![
                EffectNode::source(source, EffectSource::Backdrop),
                EffectNode::dual_kawase(
                    blur,
                    source,
                    DualKawaseBlurSpec::new(4.0, 2, 1.0).unwrap(),
                ),
            ],
            output: blur,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Opaque,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        };
        let mut registry = oblivion_one::effects::EffectRegistry::empty();
        registry
            .insert(validate_effect_program(program).unwrap())
            .unwrap();
        let region = EffectRegion::from_rect(
            oblivion_one::effects::EffectRect::new(100, 80, 320, 180).unwrap(),
        );
        let instances = (1..=3)
            .map(|id| {
                let anchor = EffectAnchor::BeforeSurface(1);
                ResolvedEffectInstance {
                    stable_backdrop_signature: None,
                    composite_opacity: None,
                    id: EffectInstanceId::new(id).unwrap(),
                    program: EffectProgramId::new(1).unwrap(),
                    anchor,
                    target_bounds: region.bounding_rect().unwrap(),
                    region: region.clone(),
                    parameter_block: EffectParameterBlock::default(),
                    coverage: None,
                    signature: 100 + id,
                    frame_demand: EffectFrameDemand::OnDamage,
                    visual_group: None,
                    anchor_scope: EffectAnchorScope::VisualGroup,
                    backdrop_reuse: oblivion_one::compositor::EffectBackdropReuse::Exact,
                    scene_order: EffectSceneOrder::for_anchor(anchor),
                }
            })
            .collect();
        let scene = ResolvedEffectScene::new(generation, instances);
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &source_damage,
            oblivion_one::effects::EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("three backdrop instances must compile to a graph");
        };
        graph
    }

    fn key(width: u32, height: u32) -> EffectTextureKey {
        EffectTextureKey::new(
            width,
            height,
            EffectTextureFormat::Rgba8,
            EffectTextureFilter::Linear,
            EffectWorkingSpace::LinearSrgb,
        )
    }

    fn resource_cache_with_checkpoint(
        cache_key: CheckpointCaptureCacheKey,
        last_populated_frame_serial: Option<u64>,
    ) -> EffectGlResourceCache {
        let mut cache = EffectGlResourceCache::with_budget(1024 * 1024).unwrap();
        let texture = cache.pool.checkout(key(8, 8)).unwrap();
        cache.insert_checkpoint_capture(
            cache_key,
            CachedCheckpointCapture {
                texture,
                last_populated_frame_serial,
            },
        );
        cache
    }

    fn first_checkpoint_candidate(
        graph: &CompiledFrameGraph,
    ) -> (CheckpointCaptureCacheKey, GraphTexturePlan) {
        let pass = graph
            .passes
            .iter()
            .find(|pass| {
                pass.kind == RenderPassKind::SceneCapture
                    && !pass.checkpoint_dependencies.is_empty()
            })
            .unwrap();
        let key = checkpoint_capture_cache_key(graph, pass).unwrap();
        let plan = graph
            .textures
            .iter()
            .find(|texture| Some(texture.id) == pass.output)
            .unwrap()
            .clone();
        (key, plan)
    }

    fn assert_checkpoint_admission_partition(admission: CheckpointCacheAdmissionStats) {
        assert_eq!(
            admission.candidates_considered + admission.skipped_entry_limit,
            admission.candidates_total
        );
        assert_eq!(
            admission.resident_candidates
                + admission.newly_admitted_candidates
                + admission.skipped_graph_peak_unknown
                + admission.skipped_graph_pressure
                + admission.skipped_budget
                + admission.skipped_size
                + admission.skipped_allocation,
            admission.candidates_considered
        );
        assert_eq!(
            admission.skipped_budget,
            admission.skipped_hard_budget + admission.skipped_checkpoint_budget
        );
        assert_eq!(
            admission.skipped_budget_bytes,
            admission
                .skipped_hard_budget_bytes
                .saturating_add(admission.skipped_checkpoint_budget_bytes)
        );
    }

    pub(super) fn sample_checkpoint_key() -> CheckpointCaptureCacheKey {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let checkpoint = graph
            .passes
            .iter()
            .find(|pass| {
                pass.kind == RenderPassKind::SceneCapture
                    && pass.instance == EffectInstanceId::new(3).unwrap()
                    && !pass.checkpoint_dependencies.is_empty()
            })
            .unwrap();
        checkpoint_capture_cache_key(&graph, checkpoint).unwrap()
    }

    fn stacked_checkpoint(
        graph: &CompiledFrameGraph,
        consumer: EffectInstanceId,
    ) -> &CompiledRenderPass {
        graph
            .passes
            .iter()
            .find(|pass| {
                pass.kind == RenderPassKind::SceneCapture
                    && pass.instance == consumer
                    && !pass.checkpoint_dependencies.is_empty()
            })
            .expect("third stacked checkpoint")
    }

    fn checkpoint_key_with_composition(
        mut graph: CompiledFrameGraph,
        consumer: EffectInstanceId,
        anchor: oblivion_one::compositor::EffectAnchor,
        anchor_scope: oblivion_one::compositor::EffectAnchorScope,
        visual_group: Option<oblivion_one::compositor::VisualGroupId>,
    ) -> CheckpointCaptureCacheKey {
        let pass = graph
            .passes
            .iter_mut()
            .find(|pass| pass.kind == RenderPassKind::SceneCapture && pass.instance == consumer)
            .expect("checkpoint capture");
        pass.anchor = anchor;
        pass.anchor_scope = anchor_scope;
        pass.visual_group = visual_group;
        checkpoint_capture_cache_key(&graph, stacked_checkpoint(&graph, consumer))
            .expect("eligible checkpoint capture")
    }

    #[test]
    fn checkpoint_capture_key_ignores_scene_generation_damage_and_pass_ids() {
        let first = backdrop_stack_graph(
            1,
            EffectRegion::from_rect(oblivion_one::effects::EffectRect::new(101, 81, 2, 3).unwrap()),
        );
        let mut second = backdrop_stack_graph(
            9,
            EffectRegion::from_rect(
                oblivion_one::effects::EffectRect::new(139, 113, 3, 2).unwrap(),
            ),
        );
        let consumer = EffectInstanceId::new(3).unwrap();
        let first_key = checkpoint_capture_cache_key(&first, stacked_checkpoint(&first, consumer))
            .expect("eligible third checkpoint");

        for pass in &mut second.passes {
            pass.id = oblivion_one::effects::GraphPassId::new(pass.id.get() + 100).unwrap();
            for dependency in &mut pass.checkpoint_dependencies {
                *dependency =
                    oblivion_one::effects::GraphPassId::new(dependency.get() + 100).unwrap();
            }
        }
        for texture in &mut second.textures {
            texture.first_use = texture
                .first_use
                .map(|id| oblivion_one::effects::GraphPassId::new(id.get() + 100).unwrap());
            texture.last_use = texture
                .last_use
                .map(|id| oblivion_one::effects::GraphPassId::new(id.get() + 100).unwrap());
        }
        let second_key =
            checkpoint_capture_cache_key(&second, stacked_checkpoint(&second, consumer))
                .expect("renumbered eligible third checkpoint");

        assert_ne!(first.final_damage, second.final_damage);
        assert_eq!(first_key, second_key);
    }

    #[test]
    fn dependent_checkpoint_key_preserves_ordered_dependency_identity() {
        let mut graph = backdrop_stack_graph(1, EffectRegion::empty());
        let capture = graph
            .passes
            .iter()
            .find(|pass| {
                pass.kind == RenderPassKind::SceneCapture
                    && pass.instance == EffectInstanceId::new(3).unwrap()
                    && pass.checkpoint_dependencies.len() > 1
            })
            .expect("third stacked capture has ordered dependencies");
        let baseline = checkpoint_capture_cache_key(&graph, capture).unwrap();
        let capture_id = capture.id;

        let capture = graph
            .passes
            .iter_mut()
            .find(|pass| pass.id == capture_id)
            .unwrap();
        capture.checkpoint_dependencies.reverse();
        let reordered = checkpoint_capture_cache_key(
            &graph,
            graph
                .passes
                .iter()
                .find(|pass| pass.kind == RenderPassKind::SceneCapture && pass.instance.get() == 3)
                .unwrap(),
        )
        .unwrap();

        assert_ne!(baseline.dependencies, reordered.dependencies);
        assert_ne!(baseline, reordered);
    }

    #[test]
    fn checkpoint_capture_key_changes_with_consumer_anchor_scope() {
        let mut surface_graph = backdrop_stack_graph(1, EffectRegion::empty());
        let consumer = EffectInstanceId::new(3).unwrap();
        let visual_group = oblivion_one::compositor::VisualGroupId::new(7).unwrap();
        let surface_pass = surface_graph
            .passes
            .iter_mut()
            .find(|pass| pass.kind == RenderPassKind::SceneCapture && pass.instance == consumer)
            .expect("third checkpoint capture");
        surface_pass.anchor_scope = oblivion_one::compositor::EffectAnchorScope::Surface;
        surface_pass.visual_group = Some(visual_group);
        let surface_key = checkpoint_capture_cache_key(
            &surface_graph,
            stacked_checkpoint(&surface_graph, consumer),
        )
        .expect("surface-scoped checkpoint");

        let mut visual_group_graph = surface_graph.clone();
        visual_group_graph
            .passes
            .iter_mut()
            .find(|pass| pass.kind == RenderPassKind::SceneCapture && pass.instance == consumer)
            .expect("third checkpoint capture")
            .anchor_scope = oblivion_one::compositor::EffectAnchorScope::VisualGroup;
        let visual_group_key = checkpoint_capture_cache_key(
            &visual_group_graph,
            stacked_checkpoint(&visual_group_graph, consumer),
        )
        .expect("visual-group-scoped checkpoint");

        assert_eq!(
            surface_key.consumer_semantic_signature,
            visual_group_key.consumer_semantic_signature
        );
        assert_ne!(surface_key, visual_group_key);
    }

    #[test]
    fn checkpoint_capture_key_preserves_anchor_identity() {
        use oblivion_one::compositor::{EffectAnchor, EffectAnchorScope};

        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let consumer = EffectInstanceId::new(3).unwrap();
        let visual_group = oblivion_one::compositor::VisualGroupId::new(7);
        let before_10 = checkpoint_key_with_composition(
            graph.clone(),
            consumer,
            EffectAnchor::BeforeSurface(10),
            EffectAnchorScope::Surface,
            visual_group,
        );
        let before_11 = checkpoint_key_with_composition(
            graph.clone(),
            consumer,
            EffectAnchor::BeforeSurface(11),
            EffectAnchorScope::Surface,
            visual_group,
        );
        let replace_10 = checkpoint_key_with_composition(
            graph.clone(),
            consumer,
            EffectAnchor::ReplaceSurface(10),
            EffectAnchorScope::Surface,
            visual_group,
        );
        let after_10 = checkpoint_key_with_composition(
            graph.clone(),
            consumer,
            EffectAnchor::AfterSurface(10),
            EffectAnchorScope::Surface,
            visual_group,
        );
        let output_post_process = checkpoint_key_with_composition(
            graph,
            consumer,
            EffectAnchor::OutputPostProcess,
            EffectAnchorScope::Surface,
            visual_group,
        );

        assert_ne!(before_10, before_11);
        assert_ne!(before_10, replace_10);
        assert_ne!(before_10, after_10);
        assert_ne!(after_10, output_post_process);
    }

    #[test]
    fn checkpoint_capture_key_preserves_visual_group_identity() {
        use oblivion_one::compositor::{EffectAnchor, EffectAnchorScope};

        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let consumer = EffectInstanceId::new(3).unwrap();
        let anchor = EffectAnchor::BeforeSurface(10);
        let group_7 = oblivion_one::compositor::VisualGroupId::new(7);
        let group_8 = oblivion_one::compositor::VisualGroupId::new(8);
        let none = checkpoint_key_with_composition(
            graph.clone(),
            consumer,
            anchor,
            EffectAnchorScope::VisualGroup,
            None,
        );
        let some_7 = checkpoint_key_with_composition(
            graph.clone(),
            consumer,
            anchor,
            EffectAnchorScope::VisualGroup,
            group_7,
        );
        let some_8 = checkpoint_key_with_composition(
            graph,
            consumer,
            anchor,
            EffectAnchorScope::VisualGroup,
            group_8,
        );

        assert_ne!(none, some_7);
        assert_ne!(some_7, some_8);
    }

    #[test]
    fn checkpoint_capture_key_ignores_visual_group_for_surface_scope() {
        use oblivion_one::compositor::{EffectAnchor, EffectAnchorScope};

        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let consumer = EffectInstanceId::new(3).unwrap();
        let anchor = EffectAnchor::BeforeSurface(10);
        let group_7 = oblivion_one::compositor::VisualGroupId::new(7);
        let group_8 = oblivion_one::compositor::VisualGroupId::new(8);
        let surface_7 = checkpoint_key_with_composition(
            graph.clone(),
            consumer,
            anchor,
            EffectAnchorScope::Surface,
            group_7,
        );
        let surface_8 = checkpoint_key_with_composition(
            graph,
            consumer,
            anchor,
            EffectAnchorScope::Surface,
            group_8,
        );

        assert_eq!(surface_7, surface_8);
    }

    #[test]
    fn checkpoint_capture_key_tracks_dependency_composition_identity() {
        use oblivion_one::compositor::{EffectAnchor, EffectAnchorScope};

        let mut surface_graph = backdrop_stack_graph(1, EffectRegion::empty());
        let consumer = EffectInstanceId::new(3).unwrap();
        let dependency_id = stacked_checkpoint(&surface_graph, consumer).checkpoint_dependencies[0];
        let group_7 = oblivion_one::compositor::VisualGroupId::new(7).unwrap();
        let group_8 = oblivion_one::compositor::VisualGroupId::new(8).unwrap();
        let dependency = surface_graph
            .passes
            .iter_mut()
            .find(|pass| pass.id == dependency_id)
            .expect("checkpoint dependency producer");
        dependency.anchor = EffectAnchor::BeforeSurface(10);
        dependency.anchor_scope = EffectAnchorScope::Surface;
        dependency.visual_group = Some(group_7);
        let base = checkpoint_capture_cache_key(
            &surface_graph,
            stacked_checkpoint(&surface_graph, consumer),
        )
        .expect("consumer checkpoint key");

        let mut visual_group_graph = surface_graph.clone();
        visual_group_graph
            .passes
            .iter_mut()
            .find(|pass| pass.id == dependency_id)
            .expect("checkpoint dependency producer")
            .anchor_scope = EffectAnchorScope::VisualGroup;
        let changed_scope = checkpoint_capture_cache_key(
            &visual_group_graph,
            stacked_checkpoint(&visual_group_graph, consumer),
        )
        .expect("consumer checkpoint key with visual-group dependency");

        let mut other_group_graph = visual_group_graph.clone();
        other_group_graph
            .passes
            .iter_mut()
            .find(|pass| pass.id == dependency_id)
            .expect("checkpoint dependency producer")
            .visual_group = Some(group_8);
        let changed_group = checkpoint_capture_cache_key(
            &other_group_graph,
            stacked_checkpoint(&other_group_graph, consumer),
        )
        .expect("consumer checkpoint key with another dependency group");

        assert_eq!(
            base.consumer_semantic_signature,
            changed_scope.consumer_semantic_signature
        );
        assert_eq!(
            base.consumer_semantic_signature,
            changed_group.consumer_semantic_signature
        );
        assert_ne!(base, changed_scope);
        assert_ne!(changed_scope, changed_group);
    }

    #[test]
    fn dependency_free_scene_capture_has_deterministic_exact_cache_key() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let root_capture = graph
            .passes
            .iter()
            .find(|pass| {
                pass.kind == RenderPassKind::SceneCapture && pass.checkpoint_dependencies.is_empty()
            })
            .expect("root SceneCapture has no checkpoint dependencies");
        let key = checkpoint_capture_cache_key(&graph, root_capture)
            .expect("dependency-free SceneCapture is cacheable");

        assert!(key.dependencies.is_empty());
        let identical_key = checkpoint_capture_cache_key(&graph.clone(), root_capture)
            .expect("identical root SceneCapture remains cacheable");
        assert_eq!(key, identical_key);

        let changed_semantics = {
            let mut changed = graph.clone();
            changed
                .instances
                .iter_mut()
                .find(|instance| instance.id == root_capture.instance)
                .unwrap()
                .semantic_signature += 1;
            checkpoint_capture_cache_key(
                &changed,
                changed
                    .passes
                    .iter()
                    .find(|pass| {
                        pass.kind == RenderPassKind::SceneCapture
                            && pass.checkpoint_dependencies.is_empty()
                    })
                    .unwrap(),
            )
            .expect("semantic change retains a distinct root key")
        };
        assert_ne!(key, changed_semantics);

        let changed_domain = {
            let mut changed = graph.clone();
            let output = root_capture.output.unwrap();
            let texture = changed
                .textures
                .iter_mut()
                .find(|texture| texture.id == output)
                .unwrap();
            texture.domain = oblivion_one::effects::EffectRect::new(
                texture.domain.x + 1,
                texture.domain.y,
                texture.domain.width,
                texture.domain.height,
            )
            .unwrap();
            checkpoint_capture_cache_key(
                &changed,
                changed
                    .passes
                    .iter()
                    .find(|pass| {
                        pass.kind == RenderPassKind::SceneCapture
                            && pass.checkpoint_dependencies.is_empty()
                    })
                    .unwrap(),
            )
            .expect("domain change retains a distinct root key")
        };
        assert_ne!(key, changed_domain);
    }

    #[test]
    fn checkpoint_capture_key_changes_with_semantics_and_texture_layout() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let consumer = EffectInstanceId::new(3).unwrap();
        let checkpoint = graph
            .passes
            .iter()
            .find(|pass| {
                pass.kind == RenderPassKind::SceneCapture
                    && pass.instance == consumer
                    && !pass.checkpoint_dependencies.is_empty()
            })
            .expect("third stacked checkpoint");
        let base = checkpoint_capture_cache_key(&graph, checkpoint).unwrap();

        let changed_consumer_signature = {
            let mut graph = graph.clone();
            graph
                .instances
                .iter_mut()
                .find(|instance| instance.id == consumer)
                .unwrap()
                .semantic_signature += 1;
            checkpoint_capture_cache_key(
                &graph,
                graph
                    .passes
                    .iter()
                    .find(|pass| {
                        pass.instance == consumer && pass.kind == RenderPassKind::SceneCapture
                    })
                    .unwrap(),
            )
            .unwrap()
        };
        assert_ne!(base, changed_consumer_signature);

        let changed_domain = {
            let mut graph = graph.clone();
            let output = checkpoint.output.unwrap();
            let texture = graph
                .textures
                .iter_mut()
                .find(|texture| texture.id == output)
                .unwrap();
            texture.domain = oblivion_one::effects::EffectRect::new(
                texture.domain.x + 1,
                texture.domain.y,
                texture.domain.width,
                texture.domain.height,
            )
            .unwrap();
            checkpoint_capture_cache_key(
                &graph,
                graph
                    .passes
                    .iter()
                    .find(|pass| {
                        pass.instance == consumer && pass.kind == RenderPassKind::SceneCapture
                    })
                    .unwrap(),
            )
            .unwrap()
        };
        assert_ne!(base, changed_domain);

        let changed_width = {
            let mut graph = graph.clone();
            let output = checkpoint.output.unwrap();
            graph
                .textures
                .iter_mut()
                .find(|texture| texture.id == output)
                .unwrap()
                .width += 1;
            checkpoint_capture_cache_key(
                &graph,
                graph
                    .passes
                    .iter()
                    .find(|pass| {
                        pass.instance == consumer && pass.kind == RenderPassKind::SceneCapture
                    })
                    .unwrap(),
            )
            .unwrap()
        };
        assert_ne!(base, changed_width);

        let changed_height = {
            let mut graph = graph.clone();
            let output = checkpoint.output.unwrap();
            graph
                .textures
                .iter_mut()
                .find(|texture| texture.id == output)
                .unwrap()
                .height += 1;
            checkpoint_capture_cache_key(
                &graph,
                graph
                    .passes
                    .iter()
                    .find(|pass| {
                        pass.instance == consumer && pass.kind == RenderPassKind::SceneCapture
                    })
                    .unwrap(),
            )
            .unwrap()
        };
        assert_ne!(base, changed_height);

        let changed_format = {
            let mut graph = graph.clone();
            let output = checkpoint.output.unwrap();
            graph
                .textures
                .iter_mut()
                .find(|texture| texture.id == output)
                .unwrap()
                .source = GraphTextureSource::Intermediate;
            checkpoint_capture_cache_key(
                &graph,
                graph
                    .passes
                    .iter()
                    .find(|pass| {
                        pass.instance == consumer && pass.kind == RenderPassKind::SceneCapture
                    })
                    .unwrap(),
            )
            .unwrap()
        };
        assert_ne!(base, changed_format);

        let changed_working_space = {
            let mut graph = graph.clone();
            let output = checkpoint.output.unwrap();
            let texture = graph
                .textures
                .iter_mut()
                .find(|texture| texture.id == output)
                .unwrap();
            texture.working_space = match texture.working_space {
                EffectWorkingSpace::LinearSrgb => EffectWorkingSpace::OutputEncodedSrgb,
                EffectWorkingSpace::OutputEncodedSrgb => EffectWorkingSpace::LinearSrgb,
            };
            checkpoint_capture_cache_key(
                &graph,
                graph
                    .passes
                    .iter()
                    .find(|pass| {
                        pass.instance == consumer && pass.kind == RenderPassKind::SceneCapture
                    })
                    .unwrap(),
            )
            .unwrap()
        };
        assert_ne!(base, changed_working_space);

        let changed_dependency_signature = {
            let mut graph = graph.clone();
            let dependency_id = graph
                .passes
                .iter()
                .find(|pass| pass.id == checkpoint.checkpoint_dependencies[0])
                .unwrap()
                .instance;
            graph
                .instances
                .iter_mut()
                .find(|instance| instance.id == dependency_id)
                .unwrap()
                .semantic_signature += 1;
            checkpoint_capture_cache_key(
                &graph,
                graph
                    .passes
                    .iter()
                    .find(|pass| {
                        pass.instance == consumer && pass.kind == RenderPassKind::SceneCapture
                    })
                    .unwrap(),
            )
            .unwrap()
        };
        assert_ne!(base, changed_dependency_signature);

        let changed_dependency_identity = {
            let mut graph = graph.clone();
            let dependency_pass_id = checkpoint.checkpoint_dependencies[0];
            let old_dependency_id = graph
                .passes
                .iter()
                .find(|pass| pass.id == dependency_pass_id)
                .unwrap()
                .instance;
            let new_dependency_id = EffectInstanceId::new(99).unwrap();
            graph
                .passes
                .iter_mut()
                .filter(|pass| pass.instance == old_dependency_id)
                .for_each(|pass| pass.instance = new_dependency_id);
            graph
                .instances
                .iter_mut()
                .find(|instance| instance.id == old_dependency_id)
                .unwrap()
                .id = new_dependency_id;
            checkpoint_capture_cache_key(
                &graph,
                graph
                    .passes
                    .iter()
                    .find(|pass| {
                        pass.instance == consumer && pass.kind == RenderPassKind::SceneCapture
                    })
                    .unwrap(),
            )
            .unwrap()
        };
        assert_ne!(base, changed_dependency_identity);

        let changed_dependency_order = {
            let mut graph = graph.clone();
            let target = graph
                .passes
                .iter_mut()
                .find(|pass| pass.instance == consumer && pass.kind == RenderPassKind::SceneCapture)
                .unwrap();
            target.checkpoint_dependencies.reverse();
            checkpoint_capture_cache_key(
                &graph,
                graph
                    .passes
                    .iter()
                    .find(|pass| {
                        pass.instance == consumer && pass.kind == RenderPassKind::SceneCapture
                    })
                    .unwrap(),
            )
            .unwrap()
        };
        assert_ne!(base, changed_dependency_order);
    }

    #[test]
    fn checkpoint_cache_requires_the_immediately_preceding_frame() {
        let key = sample_checkpoint_key();
        let mut cache = resource_cache_with_checkpoint(key.clone(), None);

        assert!(cache.checkpoint_capture_needs_full_refresh(&key, 10));
        cache.mark_checkpoint_capture_populated(&key, 10);
        assert!(!cache.checkpoint_capture_needs_full_refresh(&key, 11));
        assert!(cache.checkpoint_capture_needs_full_refresh(&key, 12));

        cache.mark_checkpoint_capture_populated(&key, 12);
        cache.invalidate_checkpoint_capture_contents();
        assert!(cache.checkpoint_capture_needs_full_refresh(&key, 13));
    }

    #[test]
    fn checkpoint_soft_budget_rejects_before_allocation_when_hard_budget_has_room() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (cache_key, plan) = first_checkpoint_candidate(&graph);
        let candidate_bytes = texture_key(&plan).estimated_bytes().unwrap();
        let graph_peak = estimate_graph_peak_bytes(&graph).unwrap();
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let mut cache =
            EffectGlResourceCache::with_budgets(graph_peak + candidate_bytes, candidate_bytes - 1)
                .unwrap();
        let allocation_count = cache.pool.metrics().allocation_count;
        let gl = test_gl_context();

        let prepared = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(graph_peak),
            &[(cache_key, plan.clone())],
        );

        assert!(prepared.bindings.is_empty());
        assert_eq!(prepared.admission.skipped_budget, 1);
        assert_eq!(prepared.admission.skipped_checkpoint_budget, 1);
        assert_eq!(
            prepared.admission.skipped_checkpoint_budget_bytes,
            candidate_bytes
        );
        assert_eq!(prepared.admission.skipped_hard_budget, 0);
        assert_eq!(prepared.admission.skipped_hard_budget_bytes, 0);
        assert_eq!(prepared.admission.skipped_allocation, 0);
        assert_eq!(cache.pool.metrics().allocation_count, allocation_count);
        assert!(cache.checkpoint_captures.is_empty());
        assert_checkpoint_admission_partition(prepared.admission);
    }

    #[test]
    fn checkpoint_hard_budget_rejects_before_allocation_when_soft_budget_has_room() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (cache_key, plan) = first_checkpoint_candidate(&graph);
        let candidate_bytes = texture_key(&plan).estimated_bytes().unwrap();
        let graph_peak = estimate_graph_peak_bytes(&graph).unwrap();
        let hard_budget = graph_peak + candidate_bytes - 1;
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let mut cache = EffectGlResourceCache::with_budgets(hard_budget, hard_budget).unwrap();
        let allocation_count = cache.pool.metrics().allocation_count;
        let gl = test_gl_context();

        let prepared = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(graph_peak),
            &[(cache_key, plan)],
        );

        assert!(prepared.bindings.is_empty());
        assert_eq!(prepared.admission.skipped_budget, 1);
        assert_eq!(prepared.admission.skipped_hard_budget, 1);
        assert_eq!(
            prepared.admission.skipped_hard_budget_bytes,
            candidate_bytes
        );
        assert_eq!(prepared.admission.skipped_checkpoint_budget, 0);
        assert_eq!(prepared.admission.skipped_checkpoint_budget_bytes, 0);
        assert_eq!(prepared.admission.skipped_allocation, 0);
        assert_eq!(cache.pool.metrics().allocation_count, allocation_count);
        assert_checkpoint_admission_partition(prepared.admission);
    }

    #[test]
    fn checkpoint_admission_requires_both_budgets() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (cache_key, plan) = first_checkpoint_candidate(&graph);
        let candidate_bytes = texture_key(&plan).estimated_bytes().unwrap();
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let mut cache =
            EffectGlResourceCache::with_budgets(candidate_bytes * 2, candidate_bytes).unwrap();
        let texture_id = 77;
        cache.pool.next_id = texture_id;
        cache.gl_textures.insert(
            texture_id,
            glow::NativeTexture(std::num::NonZeroU32::new(1).unwrap()),
        );
        let gl = test_gl_context();

        let prepared = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(0),
            &[(cache_key, plan.clone())],
        );

        assert_eq!(prepared.admission.newly_admitted_candidates, 1);
        assert_eq!(prepared.admission.skipped_budget, 0);
        assert_eq!(prepared.admission.skipped_hard_budget, 0);
        assert_eq!(prepared.admission.skipped_checkpoint_budget, 0);
        assert_eq!(prepared.admission.checkpoint_cache_bytes_at_admission, 0);
        assert_eq!(cache.checkpoint_cache_stats().1, candidate_bytes);
        assert_eq!(prepared.bindings[&plan.id].texture.id, texture_id);
        assert_checkpoint_admission_partition(prepared.admission);
    }

    #[test]
    fn checkpoint_admissions_update_soft_occupancy_for_later_candidates() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (first_key, plan) = first_checkpoint_candidate(&graph);
        let candidate_bytes = texture_key(&plan).estimated_bytes().unwrap();
        let mut second_key = first_key.clone();
        second_key.consumer_semantic_signature =
            second_key.consumer_semantic_signature.wrapping_add(1);
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let mut cache =
            EffectGlResourceCache::with_budgets(candidate_bytes * 4, candidate_bytes).unwrap();
        let texture_id = 91;
        cache.pool.next_id = texture_id;
        cache.gl_textures.insert(
            texture_id,
            glow::NativeTexture(std::num::NonZeroU32::new(1).unwrap()),
        );
        let gl = test_gl_context();

        let prepared = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(0),
            &[(first_key, plan.clone()), (second_key, plan.clone())],
        );

        assert_eq!(prepared.admission.newly_admitted_candidates, 1);
        assert_eq!(prepared.admission.skipped_budget, 1);
        assert_eq!(prepared.admission.skipped_checkpoint_budget, 1);
        assert_eq!(
            prepared.admission.skipped_checkpoint_budget_bytes,
            candidate_bytes
        );
        assert_eq!(prepared.admission.skipped_hard_budget, 0);
        assert_eq!(prepared.admission.checkpoint_cache_bytes_at_admission, 0);
        assert_eq!(cache.checkpoint_captures.len(), 1);
        assert_eq!(cache.checkpoint_cache_stats().1, candidate_bytes);
        assert_eq!(cache.pool.metrics().allocation_count, 1);
        assert_eq!(prepared.bindings.len(), 1);
        assert_checkpoint_admission_partition(prepared.admission);
    }

    #[test]
    fn dependent_candidates_keep_soft_budget_priority_over_replay_roots() {
        let mut graph = backdrop_stack_graph(1, EffectRegion::empty());
        let second_capture = graph
            .passes
            .iter_mut()
            .find(|pass| {
                pass.kind == RenderPassKind::SceneCapture
                    && pass.instance == EffectInstanceId::new(2).unwrap()
            })
            .expect("second SceneCapture exists");
        second_capture.checkpoint_dependencies.clear();

        let config =
            crate::egl_renderer::effects::EffectDebugConfig::new_with_checkpoint_capture_path(
                crate::egl_renderer::effects::EffectDebugCaptureMode::Replay,
                crate::egl_renderer::effects::EffectDebugKawaseMode::Partial,
                crate::egl_renderer::effects::CheckpointCapturePath::FramebufferShaderCopy,
            );
        let candidates =
            crate::egl_renderer::effects::executor::checkpoint_capture_cache_candidates(
                &graph, &config, true,
            );
        assert_eq!(candidates.len(), 3);
        assert!(!candidates[0].0.dependencies.is_empty());
        assert!(candidates[1].0.dependencies.is_empty());
        assert!(candidates[2].0.dependencies.is_empty());

        let dependent_bytes = texture_key(&candidates[0].1).estimated_bytes().unwrap();
        let first_root_bytes = texture_key(&candidates[1].1).estimated_bytes().unwrap();
        let soft_budget = dependent_bytes + first_root_bytes;
        let all_candidate_bytes = candidates
            .iter()
            .map(|(_, plan)| texture_key(plan).estimated_bytes().unwrap())
            .sum::<u64>();
        assert!(all_candidate_bytes > soft_budget);
        let graph_peak = estimate_graph_peak_bytes(&graph).unwrap();
        let hard_budget = graph_peak + all_candidate_bytes;
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let mut cache = EffectGlResourceCache::with_budgets(hard_budget, soft_budget).unwrap();
        cache.pool.next_id = 771;
        for texture_id in 771..=772 {
            cache.gl_textures.insert(
                texture_id,
                glow::NativeTexture(std::num::NonZeroU32::new(texture_id as u32).unwrap()),
            );
        }

        let prepared = cache.prepare_checkpoint_captures(
            &test_gl_context(),
            compatibility,
            Some(graph_peak),
            &candidates,
        );

        assert!(prepared.bindings.contains_key(&candidates[0].1.id));
        assert!(prepared.bindings.contains_key(&candidates[1].1.id));
        assert!(!prepared.bindings.contains_key(&candidates[2].1.id));
        assert_eq!(prepared.admission.newly_admitted_candidates, 2);
        assert_eq!(prepared.admission.skipped_checkpoint_budget, 1);
        assert_eq!(prepared.admission.skipped_hard_budget, 0);
        assert_checkpoint_admission_partition(prepared.admission);
    }

    #[test]
    fn resident_checkpoint_counts_toward_soft_budget_without_reallocation() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (resident_key, plan) = first_checkpoint_candidate(&graph);
        let candidate_bytes = texture_key(&plan).estimated_bytes().unwrap();
        let mut missing_key = resident_key.clone();
        missing_key.consumer_semantic_signature =
            missing_key.consumer_semantic_signature.wrapping_add(1);
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let mut cache =
            EffectGlResourceCache::with_budgets(candidate_bytes * 2, candidate_bytes).unwrap();
        let lease = cache.pool.checkout(texture_key(&plan)).unwrap();
        let lease_id = lease.id;
        cache.insert_checkpoint_capture(
            resident_key.clone(),
            CachedCheckpointCapture {
                texture: lease,
                last_populated_frame_serial: Some(1),
            },
        );
        cache.checkpoint_compatibility = Some(compatibility);
        let allocations_before = cache.pool.metrics().allocation_count;
        let gl = test_gl_context();

        let prepared = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(0),
            &[(resident_key, plan.clone()), (missing_key, plan.clone())],
        );

        assert_eq!(prepared.admission.resident_candidates, 1);
        assert_eq!(prepared.admission.newly_admitted_candidates, 0);
        assert_eq!(
            prepared.admission.checkpoint_cache_bytes_at_admission,
            candidate_bytes
        );
        assert_eq!(prepared.admission.skipped_checkpoint_budget, 1);
        assert_eq!(prepared.admission.skipped_budget, 1);
        assert_eq!(prepared.admission.skipped_hard_budget, 0);
        assert_eq!(prepared.bindings[&plan.id].texture.id, lease_id);
        assert_eq!(cache.checkpoint_captures.len(), 1);
        assert_eq!(cache.checkpoint_cache_stats().1, candidate_bytes);
        assert_eq!(cache.pool.metrics().allocation_count, allocations_before);
        assert_checkpoint_admission_partition(prepared.admission);
    }

    #[test]
    fn checkpoint_compatibility_changes_release_cached_contents() {
        let base = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 4,
        };
        let variants = [
            CheckpointCacheCompatibility {
                output_size: (2560, 1440),
                ..base
            },
            CheckpointCacheCompatibility {
                framebuffer_origin_top_left: true,
                ..base
            },
            CheckpointCacheCompatibility {
                effect_registry_generation: 5,
                ..base
            },
        ];
        for changed in variants {
            let key = sample_checkpoint_key();
            let mut cache = resource_cache_with_checkpoint(key, Some(9));
            cache.checkpoint_compatibility = Some(base);
            assert!(cache.update_checkpoint_compatibility(changed));
            assert!(cache.checkpoint_captures.is_empty());
            assert_eq!(cache.pool.checked_out_bytes(), 0);
        }
    }

    #[test]
    fn removed_checkpoint_lease_returns_to_pool_once_and_can_be_reused() {
        let cache_key = sample_checkpoint_key();
        let mut cache = resource_cache_with_checkpoint(cache_key.clone(), Some(2));
        let texture_id = cache.checkpoint_captures[&cache_key].texture.id;

        cache.retain_checkpoint_captures(std::iter::empty());
        assert!(cache.checkpoint_captures.is_empty());
        assert_eq!(cache.pool.checked_out_bytes(), 0);
        cache.clear_checkpoint_capture_cache();
        assert_eq!(cache.pool.checked_out_bytes(), 0);

        let reused = cache.pool.checkout(key(8, 8)).unwrap();
        assert_eq!(reused.id, texture_id);
        cache.pool.return_texture(reused.clone()).unwrap();
        assert_eq!(
            cache.pool.return_texture(reused),
            Err(EffectResourceError::TextureAlreadyReturned(texture_id))
        );
    }

    #[test]
    fn renderer_destroy_releases_persistent_checkpoint_leases() {
        let cache_key = sample_checkpoint_key();
        let mut cache = resource_cache_with_checkpoint(cache_key, Some(1));
        assert_eq!(cache.pool.checked_out_bytes(), 8 * 8 * 4);

        let gl = test_gl_context();
        cache.destroy(&gl);

        assert!(cache.checkpoint_captures.is_empty());
        assert_eq!(cache.pool.checked_out_bytes(), 0);
        assert_eq!(cache.pool.current_bytes(), 0);
    }

    #[test]
    fn frame_local_release_keeps_a_cache_owned_texture_checked_out() {
        let cache_key = sample_checkpoint_key();
        let mut cache = resource_cache_with_checkpoint(cache_key.clone(), Some(1));
        let persistent = cache.checkpoint_captures[&cache_key].texture.clone();
        let texture_id = persistent.id;
        let graph_texture = GraphTextureId::new(7).unwrap();
        let borrowed = HashMap::from_iter([(
            graph_texture,
            GraphTextureBinding::checkpoint_cache(persistent),
        )]);

        cache.release_graph(borrowed).unwrap();
        assert!(cache.pool.is_checked_out(texture_id));
        assert_eq!(cache.pool.checked_out_bytes(), 8 * 8 * 4);
        cache.clear_checkpoint_capture_cache();
        assert!(!cache.pool.is_checked_out(texture_id));
        assert_eq!(cache.pool.checked_out_bytes(), 0);
    }

    pub(super) fn precomputed_key(output_size: (u32, u32)) -> PrecomputedBackdropCacheKey {
        PrecomputedBackdropCacheKey::new(
            output_size,
            DualKawaseBlurSpec::new(4.0, 2, 1.0).unwrap(),
            EffectWorkingSpace::LinearSrgb,
            Vec::new(),
        )
    }

    #[test]
    fn precomputed_backdrop_cache_returns_only_matching_key() {
        let mut cache = EffectGlResourceCache::with_budget(1024 * 1024).unwrap();
        assert!(
            cache
                .take_precomputed_backdrop(&precomputed_key((8, 8)))
                .is_none()
        );

        let texture = cache.pool.checkout(key(8, 8)).unwrap();
        let texture_id = texture.id;
        cache.store_precomputed_backdrop(precomputed_key((8, 8)), texture);
        assert!(cache.pool.is_checked_out(texture_id));

        let mismatched = precomputed_key((16, 8));
        assert!(cache.take_precomputed_backdrop(&mismatched).is_none());
        assert!(!cache.pool.is_checked_out(texture_id));
        assert_eq!(cache.pool.checked_out_bytes(), 0);
    }

    #[test]
    fn precomputed_backdrop_cache_hands_back_stored_texture_once() {
        let mut cache = EffectGlResourceCache::with_budget(1024 * 1024).unwrap();
        let texture = cache.pool.checkout(key(8, 8)).unwrap();
        let texture_id = texture.id;
        cache.store_precomputed_backdrop(precomputed_key((8, 8)), texture);

        let hit = cache
            .take_precomputed_backdrop(&precomputed_key((8, 8)))
            .unwrap();
        assert_eq!(hit.id, texture_id);
        assert!(cache.pool.is_checked_out(texture_id));
        assert!(
            cache
                .take_precomputed_backdrop(&precomputed_key((8, 8)))
                .is_none()
        );

        cache.release(hit).unwrap();
        assert!(!cache.pool.is_checked_out(texture_id));
    }

    #[test]
    fn precomputed_backdrop_cache_is_dropped_by_invalidation_and_clear() {
        let mut cache = EffectGlResourceCache::with_budget(1024 * 1024).unwrap();
        let texture = cache.pool.checkout(key(8, 8)).unwrap();
        let texture_id = texture.id;
        cache.store_precomputed_backdrop(precomputed_key((8, 8)), texture);
        cache.invalidate_checkpoint_capture_contents();
        assert!(!cache.pool.is_checked_out(texture_id));
        assert_eq!(cache.pool.checked_out_bytes(), 0);

        let texture = cache.pool.checkout(key(8, 8)).unwrap();
        cache.store_precomputed_backdrop(precomputed_key((8, 8)), texture);
        cache.clear_checkpoint_capture_cache();
        assert_eq!(cache.pool.checked_out_bytes(), 0);
    }

    #[test]
    fn precomputed_alias_never_releases_the_single_frame_owner() {
        let mut cache = EffectGlResourceCache::with_budget(1024 * 1024).unwrap();
        let owner = cache.pool.checkout(key(16, 12)).unwrap();
        let owner_id = owner.id;
        let alias = GraphTextureBinding::precomputed_backdrop_alias(owner.clone());
        assert!(alias.is_precomputed_backdrop_alias());
        assert!(alias.clone().into_transient().is_none());

        cache
            .release_graph(HashMap::from_iter([(
                GraphTextureId::new(9).unwrap(),
                alias,
            )]))
            .unwrap();
        assert!(cache.pool.is_checked_out(owner_id));
        assert_eq!(cache.pool.checked_out_bytes(), 16_u64 * 12 * 4);

        cache.release(owner.clone()).unwrap();
        assert!(!cache.pool.is_checked_out(owner_id));
        assert_eq!(cache.pool.checked_out_bytes(), 0);
        assert_eq!(
            cache.release(owner.clone()),
            Err(EffectResourceError::TextureAlreadyReturned(owner_id))
        );
    }

    #[test]
    fn checkpoint_budget_pressure_evicts_cache_and_leaves_room_for_graph_work() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let pass = graph
            .passes
            .iter()
            .find(|pass| {
                pass.kind == RenderPassKind::SceneCapture
                    && !pass.checkpoint_dependencies.is_empty()
            })
            .unwrap();
        let cache_key = checkpoint_capture_cache_key(&graph, pass).unwrap();
        let plan = graph
            .textures
            .iter()
            .find(|texture| texture.id == pass.output.unwrap())
            .unwrap()
            .clone();
        let graph_peak = estimate_graph_peak_bytes(&graph).unwrap();
        let checkpoint_bytes = texture_key(&plan).estimated_bytes().unwrap();
        let budget = graph_peak
            .saturating_add(checkpoint_bytes)
            .saturating_sub(1);
        assert!(budget >= checkpoint_bytes);

        let mut cache = EffectGlResourceCache::with_budget(budget).unwrap();
        let lease = cache.pool.checkout(texture_key(&plan)).unwrap();
        cache.insert_checkpoint_capture(
            cache_key.clone(),
            CachedCheckpointCapture {
                texture: lease.clone(),
                last_populated_frame_serial: Some(1),
            },
        );
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        cache.checkpoint_compatibility = Some(compatibility);
        let gl = test_gl_context();

        let prepared = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(graph_peak),
            &[(cache_key, plan.clone())],
        );

        assert!(
            prepared.bindings.is_empty(),
            "cache lease must be bypassed under pressure"
        );
        assert_eq!(prepared.admission.candidates_total, 1);
        assert_eq!(prepared.admission.candidates_considered, 1);
        assert_eq!(prepared.admission.resident_candidates, 0);
        assert_eq!(prepared.admission.newly_admitted_candidates, 0);
        assert_eq!(prepared.admission.skipped_graph_peak_unknown, 0);
        assert_eq!(prepared.admission.skipped_graph_pressure, 0);
        assert_eq!(prepared.admission.skipped_budget, 1);
        assert_eq!(prepared.admission.skipped_budget_bytes, checkpoint_bytes);
        assert_eq!(prepared.admission.skipped_hard_budget, 1);
        assert_eq!(
            prepared.admission.skipped_hard_budget_bytes,
            checkpoint_bytes
        );
        assert_eq!(prepared.admission.skipped_checkpoint_budget, 0);
        assert_eq!(prepared.admission.skipped_checkpoint_budget_bytes, 0);
        assert_eq!(prepared.admission.skipped_size, 0);
        assert_eq!(prepared.admission.skipped_allocation, 0);
        assert!(prepared.admission.graph_peak_known);
        assert_eq!(prepared.admission.graph_peak_bytes, graph_peak);
        assert_eq!(prepared.admission.base_checked_out_bytes, 0);
        assert_eq!(prepared.admission.budget_bytes, budget);
        assert_eq!(
            prepared
                .admission
                .additional_budget_needed_for_all_candidates_bytes,
            1
        );
        assert!(prepared.admission.additional_budget_needed_known);
        assert!(prepared.admission.cache_cleared_for_graph_pressure);
        assert_checkpoint_admission_partition(prepared.admission);
        assert!(cache.checkpoint_captures.is_empty());
        assert_eq!(cache.pool.checked_out_bytes(), 0);
        assert!(cache.pool.budget_bytes() >= graph_peak);
        let transient = cache.pool.checkout(texture_key(&plan)).unwrap();
        assert_eq!(
            transient.id, lease.id,
            "the released cache lease is reusable"
        );
        cache.pool.return_texture(transient).unwrap();
    }

    #[test]
    fn checkpoint_graph_pressure_clear_reports_post_clear_reservation() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (cache_key, plan) = first_checkpoint_candidate(&graph);
        let graph_peak = estimate_graph_peak_bytes(&graph).unwrap();
        let budget = graph_peak.saturating_sub(1).max(1);
        assert!(
            budget >= key(8, 8).estimated_bytes().unwrap() + key(1, 1).estimated_bytes().unwrap()
        );
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let mut cache = EffectGlResourceCache::with_budget(budget).unwrap();
        let checkpoint_lease = cache.pool.checkout(key(8, 8)).unwrap();
        cache.insert_checkpoint_capture(
            cache_key.clone(),
            CachedCheckpointCapture {
                texture: checkpoint_lease.clone(),
                last_populated_frame_serial: Some(1),
            },
        );
        let mandatory_lease = cache.pool.checkout(key(1, 1)).unwrap();
        let initial_checked_out = checkpoint_lease.bytes + mandatory_lease.bytes;
        assert!(initial_checked_out.saturating_add(graph_peak) > budget);
        cache.checkpoint_compatibility = Some(compatibility);
        let gl = test_gl_context();

        let prepared = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(graph_peak),
            &[(cache_key, plan)],
        );

        assert!(prepared.bindings.is_empty());
        assert!(prepared.admission.cache_cleared_for_graph_pressure);
        assert_eq!(
            prepared.admission.base_checked_out_bytes,
            mandatory_lease.bytes
        );
        assert_eq!(cache.pool.checked_out_bytes(), mandatory_lease.bytes);
        assert!(cache.checkpoint_captures.is_empty());
        assert_eq!(prepared.admission.graph_peak_bytes, graph_peak);
        assert_eq!(prepared.admission.budget_bytes, budget);
        assert_eq!(prepared.admission.skipped_graph_pressure, 1);
        assert_eq!(prepared.admission.skipped_budget, 0);
        assert_eq!(prepared.admission.skipped_hard_budget, 0);
        assert_eq!(prepared.admission.skipped_checkpoint_budget, 0);
        assert_eq!(prepared.admission.skipped_size, 0);
        assert_eq!(prepared.admission.skipped_allocation, 0);
        assert_checkpoint_admission_partition(prepared.admission);
        assert!(cache.pool.is_checked_out(mandatory_lease.id));
        cache.pool.return_texture(mandatory_lease).unwrap();
    }

    #[test]
    fn checkpoint_unknown_graph_peak_clears_cache_and_has_separate_attribution() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (cache_key, plan) = first_checkpoint_candidate(&graph);
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let mut cache = resource_cache_with_checkpoint(cache_key.clone(), Some(1));
        cache.checkpoint_compatibility = Some(compatibility);
        let gl = test_gl_context();

        let prepared =
            cache.prepare_checkpoint_captures(&gl, compatibility, None, &[(cache_key, plan)]);

        assert!(prepared.bindings.is_empty());
        assert!(cache.checkpoint_captures.is_empty());
        assert_eq!(cache.pool.checked_out_bytes(), 0);
        assert_eq!(prepared.admission.skipped_graph_peak_unknown, 1);
        assert_eq!(prepared.admission.skipped_graph_pressure, 0);
        assert_eq!(prepared.admission.skipped_budget, 0);
        assert!(!prepared.admission.graph_peak_known);
        assert_eq!(prepared.admission.graph_peak_bytes, 0);
        assert_eq!(prepared.admission.base_checked_out_bytes, 0);
        assert!(!prepared.admission.additional_budget_needed_known);
        assert!(prepared.admission.additional_checkpoint_budget_needed_known);
        assert_eq!(
            prepared
                .admission
                .additional_checkpoint_budget_needed_for_all_candidates_bytes,
            0
        );
        assert_checkpoint_admission_partition(prepared.admission);
    }

    #[test]
    fn checkpoint_size_overflow_is_attributed_without_binding() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (cache_key, mut plan) = first_checkpoint_candidate(&graph);
        plan.width = u32::MAX;
        plan.height = u32::MAX;
        let mut cache = EffectGlResourceCache::with_budget(1024).unwrap();
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let gl = test_gl_context();

        let prepared =
            cache.prepare_checkpoint_captures(&gl, compatibility, Some(0), &[(cache_key, plan)]);

        assert!(prepared.bindings.is_empty());
        assert_eq!(prepared.admission.skipped_size, 1);
        assert_eq!(prepared.admission.skipped_budget, 0);
        assert_eq!(prepared.admission.skipped_allocation, 0);
        assert!(!prepared.admission.additional_budget_needed_known);
        assert!(!prepared.admission.additional_checkpoint_budget_needed_known);
        assert_checkpoint_admission_partition(prepared.admission);
    }

    #[test]
    fn checkpoint_entry_limit_reports_ignored_candidates_without_reordering() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (cache_key, plan) = first_checkpoint_candidate(&graph);
        let bytes = texture_key(&plan).estimated_bytes().unwrap();
        let candidates = (0..=MAX_CHECKPOINT_CACHE_ENTRIES)
            .map(|candidate_index| {
                let mut candidate_key = cache_key.clone();
                candidate_key.consumer_semantic_signature = candidate_key
                    .consumer_semantic_signature
                    .wrapping_add(candidate_index as u64);
                (candidate_key, plan.clone())
            })
            .collect::<Vec<_>>();
        let mut cache = EffectGlResourceCache::with_budget(1).unwrap();
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let gl = test_gl_context();

        let prepared = cache.prepare_checkpoint_captures(&gl, compatibility, Some(0), &candidates);

        assert!(prepared.bindings.is_empty());
        assert_eq!(
            prepared.admission.candidates_total,
            MAX_CHECKPOINT_CACHE_ENTRIES + 1
        );
        assert_eq!(
            prepared.admission.candidates_considered,
            MAX_CHECKPOINT_CACHE_ENTRIES
        );
        assert_eq!(prepared.admission.skipped_entry_limit, 1);
        assert_eq!(
            prepared.admission.skipped_budget,
            MAX_CHECKPOINT_CACHE_ENTRIES
        );
        assert_eq!(
            prepared.admission.skipped_budget_bytes,
            bytes.saturating_mul(MAX_CHECKPOINT_CACHE_ENTRIES as u64)
        );
        assert_eq!(
            prepared.admission.skipped_hard_budget,
            MAX_CHECKPOINT_CACHE_ENTRIES
        );
        assert_eq!(
            prepared.admission.skipped_hard_budget_bytes,
            bytes.saturating_mul(MAX_CHECKPOINT_CACHE_ENTRIES as u64)
        );
        assert_eq!(prepared.admission.skipped_checkpoint_budget, 0);
        assert_checkpoint_admission_partition(prepared.admission);
    }

    #[test]
    fn checkpoint_resident_candidate_keeps_its_physical_binding() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (cache_key, plan) = first_checkpoint_candidate(&graph);
        let graph_peak = estimate_graph_peak_bytes(&graph).unwrap();
        let checkpoint_bytes = texture_key(&plan).estimated_bytes().unwrap();
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let mut cache = EffectGlResourceCache::with_budget(graph_peak + checkpoint_bytes).unwrap();
        let lease = cache.pool.checkout(texture_key(&plan)).unwrap();
        let lease_id = lease.id;
        cache.insert_checkpoint_capture(
            cache_key.clone(),
            CachedCheckpointCapture {
                texture: lease,
                last_populated_frame_serial: Some(1),
            },
        );
        cache.checkpoint_compatibility = Some(compatibility);
        let allocations_before = cache.pool.metrics().allocation_count;
        let gl = test_gl_context();

        let prepared = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(graph_peak),
            &[(cache_key, plan.clone())],
        );

        assert_eq!(prepared.admission.resident_candidates, 1);
        assert_eq!(prepared.admission.newly_admitted_candidates, 0);
        assert_eq!(prepared.admission.skipped_budget, 0);
        assert_eq!(
            prepared.admission.checkpoint_cache_bytes_at_admission,
            checkpoint_bytes
        );
        assert_eq!(prepared.bindings[&plan.id].texture.id, lease_id);
        assert_eq!(cache.pool.metrics().allocation_count, allocations_before);
        assert_eq!(prepared.admission.base_checked_out_bytes, checkpoint_bytes);
        assert_checkpoint_admission_partition(prepared.admission);
    }

    #[test]
    fn checkpoint_new_admission_reports_the_successful_candidate() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (cache_key, plan) = first_checkpoint_candidate(&graph);
        let checkpoint_bytes = texture_key(&plan).estimated_bytes().unwrap();
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let mut cache = EffectGlResourceCache::with_budget(checkpoint_bytes).unwrap();
        let texture_id = 77;
        cache.pool.next_id = texture_id;
        cache.gl_textures.insert(
            texture_id,
            glow::NativeTexture(std::num::NonZeroU32::new(1).unwrap()),
        );
        let gl = test_gl_context();

        let prepared = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(0),
            &[(cache_key, plan.clone())],
        );

        assert_eq!(prepared.admission.candidates_total, 1);
        assert_eq!(prepared.admission.resident_candidates, 0);
        assert_eq!(prepared.admission.newly_admitted_candidates, 1);
        assert_eq!(prepared.admission.skipped_budget, 0);
        assert_eq!(prepared.admission.skipped_allocation, 0);
        assert_eq!(prepared.admission.checkpoint_cache_bytes_at_admission, 0);
        assert_eq!(cache.checkpoint_cache_stats().1, checkpoint_bytes);
        assert!(prepared.admission.additional_budget_needed_known);
        assert_eq!(
            prepared
                .admission
                .additional_budget_needed_for_all_candidates_bytes,
            0
        );
        assert_eq!(prepared.bindings[&plan.id].texture.id, texture_id);
        assert_checkpoint_admission_partition(prepared.admission);
    }

    #[test]
    fn checkpoint_preparation_marks_only_replaced_family_identity_as_churn() {
        let first_graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (first_key, first_plan) = first_checkpoint_candidate(&first_graph);
        let mut moved_graph = first_graph.clone();
        let capture = moved_graph
            .passes
            .iter()
            .find(|pass| {
                pass.kind == RenderPassKind::SceneCapture
                    && !pass.checkpoint_dependencies.is_empty()
            })
            .unwrap();
        let output = capture.output.unwrap();
        let texture = moved_graph
            .textures
            .iter_mut()
            .find(|texture| texture.id == output)
            .unwrap();
        texture.domain.x += 7;
        texture.domain.y += 5;
        let moved_key = checkpoint_capture_cache_key(&moved_graph, capture).unwrap();
        let moved_plan = moved_graph
            .textures
            .iter()
            .find(|texture| texture.id == output)
            .unwrap()
            .clone();
        assert_ne!(first_key, moved_key);

        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let mut cache = EffectGlResourceCache::with_budget(1024 * 1024).unwrap();
        cache.pool.next_id = 77;
        cache.gl_textures.insert(
            77,
            glow::NativeTexture(std::num::NonZeroU32::new(1).unwrap()),
        );
        let gl = test_gl_context();

        let first = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(0),
            &[(first_key.clone(), first_plan.clone())],
        );
        let first_output = first.preparations.get(&first_plan.id).unwrap();
        assert!(first_output.newly_admitted);
        assert!(
            !first_output.identity_churn,
            "first admission has no predecessor"
        );

        let moved = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(0),
            &[(moved_key.clone(), moved_plan.clone())],
        );
        let moved_output = moved.preparations.get(&moved_plan.id).unwrap();
        assert!(moved_output.newly_admitted);
        assert!(moved_output.identity_churn);

        let stable = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(0),
            &[(moved_key, moved_plan.clone())],
        );
        let stable_output = stable.preparations.get(&moved_plan.id).unwrap();
        assert!(!stable_output.newly_admitted);
        assert!(!stable_output.identity_churn);
    }

    #[test]
    fn checkpoint_capture_family_ignores_layout_and_consumer_signature_only() {
        let graph_a = backdrop_stack_graph(1, EffectRegion::empty());
        let (key_a, _) = first_checkpoint_candidate(&graph_a);
        let mut graph_b = graph_a.clone();
        let pass_index = graph_b
            .passes
            .iter()
            .position(|pass| {
                pass.kind == RenderPassKind::SceneCapture
                    && !pass.checkpoint_dependencies.is_empty()
            })
            .unwrap();
        let consumer_instance_id = graph_b.passes[pass_index].instance;
        let texture_id = graph_b.passes[pass_index].output.unwrap();
        let texture = graph_b
            .textures
            .iter_mut()
            .find(|texture| texture.id == texture_id)
            .unwrap();
        texture.domain.x += 3;
        texture.domain.y += 2;
        texture.domain.width += 1;
        texture.domain.height += 1;
        texture.width += 1;
        texture.height += 1;
        let consumer = graph_b
            .instances
            .iter_mut()
            .find(|instance| instance.id == consumer_instance_id)
            .unwrap();
        consumer.semantic_signature = consumer.semantic_signature.wrapping_add(1);
        let key_b = checkpoint_capture_cache_key(&graph_b, &graph_b.passes[pass_index]).unwrap();

        assert_ne!(
            key_a, key_b,
            "persistent cache identity retains layout and signature"
        );
        assert_eq!(key_a.family(), key_b.family());

        let mut changed_dependency = graph_b.clone();
        let dependency = changed_dependency.passes[pass_index].checkpoint_dependencies[0];
        let dependency_instance = changed_dependency
            .passes
            .iter()
            .find(|pass| pass.id == dependency)
            .unwrap()
            .instance;
        let dependency_instance = changed_dependency
            .instances
            .iter_mut()
            .find(|instance| instance.id == dependency_instance)
            .unwrap();
        dependency_instance.semantic_signature =
            dependency_instance.semantic_signature.wrapping_add(1);
        let changed_key = checkpoint_capture_cache_key(
            &changed_dependency,
            &changed_dependency.passes[pass_index],
        )
        .unwrap();
        assert_ne!(key_b.family(), changed_key.family());

        let mut changed_format = graph_b.clone();
        changed_format
            .textures
            .iter_mut()
            .find(|texture| texture.id == texture_id)
            .unwrap()
            .source = GraphTextureSource::Intermediate;
        let changed_format_key =
            checkpoint_capture_cache_key(&changed_format, &changed_format.passes[pass_index])
                .unwrap();
        assert_ne!(key_b.family(), changed_format_key.family());

        let mut changed_working_space = graph_b.clone();
        changed_working_space
            .textures
            .iter_mut()
            .find(|texture| texture.id == texture_id)
            .unwrap()
            .working_space = EffectWorkingSpace::LinearSrgb;
        let changed_working_space_key = checkpoint_capture_cache_key(
            &changed_working_space,
            &changed_working_space.passes[pass_index],
        )
        .unwrap();
        assert_ne!(key_b.family(), changed_working_space_key.family());

        let mut changed_composition = graph_b.clone();
        changed_composition.passes[pass_index].anchor =
            oblivion_one::compositor::EffectAnchor::OutputPostProcess;
        let changed_composition_key = checkpoint_capture_cache_key(
            &changed_composition,
            &changed_composition.passes[pass_index],
        )
        .unwrap();
        assert_ne!(key_b.family(), changed_composition_key.family());
    }

    #[test]
    fn fused_unpopulated_checkpoint_uses_materialization_on_next_stable_frame() {
        let graph_a = backdrop_stack_graph(1, EffectRegion::empty());
        let (key_a, plan_a) = first_checkpoint_candidate(&graph_a);
        let output = plan_a.id;
        let mut graph_b = graph_a.clone();
        let texture_b = graph_b
            .textures
            .iter_mut()
            .find(|texture| texture.id == output)
            .unwrap();
        texture_b.domain.x += 7;
        texture_b.domain.y += 5;
        let pass_b = graph_b
            .passes
            .iter()
            .find(|pass| pass.output == Some(output))
            .unwrap();
        let key_b = checkpoint_capture_cache_key(&graph_b, pass_b).unwrap();
        let plan_b = graph_b
            .textures
            .iter()
            .find(|texture| texture.id == output)
            .unwrap()
            .clone();
        let mut graph_c = graph_b.clone();
        let texture_c = graph_c
            .textures
            .iter_mut()
            .find(|texture| texture.id == output)
            .unwrap();
        texture_c.domain.x += 11;
        texture_c.domain.y += 3;
        let pass_c = graph_c
            .passes
            .iter()
            .find(|pass| pass.output == Some(output))
            .unwrap();
        let key_c = checkpoint_capture_cache_key(&graph_c, pass_c).unwrap();
        let plan_c = graph_c
            .textures
            .iter()
            .find(|texture| texture.id == output)
            .unwrap()
            .clone();
        let graph_peak_bytes = estimate_graph_peak_bytes(&graph_a).unwrap();
        assert_eq!(estimate_graph_peak_bytes(&graph_b), Ok(graph_peak_bytes));
        assert_eq!(estimate_graph_peak_bytes(&graph_c), Ok(graph_peak_bytes));
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let checkpoint_bytes = texture_key(&plan_a).estimated_bytes().unwrap();
        let mut cache =
            EffectGlResourceCache::with_budget(graph_peak_bytes.saturating_add(checkpoint_bytes))
                .unwrap();
        cache.pool.next_id = 91;
        cache.gl_textures.insert(
            91,
            glow::NativeTexture(std::num::NonZeroU32::new(1).unwrap()),
        );
        let gl = test_gl_context();

        let admitted_a = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(graph_peak_bytes),
            &[(key_a.clone(), plan_a.clone())],
        );
        assert!(admitted_a.preparations[&output].newly_admitted);
        assert!(!admitted_a.preparations[&output].identity_churn);
        assert_eq!(admitted_a.admission.newly_admitted_candidates, 1);
        assert_eq!(admitted_a.admission.skipped_hard_budget, 0);
        assert_eq!(admitted_a.admission.skipped_checkpoint_budget, 0);
        let hard_budget_bytes = admitted_a.admission.hard_budget_bytes;
        let soft_budget_bytes = admitted_a.admission.checkpoint_cache_soft_budget_bytes;
        assert_eq!(cache.pool.metrics().allocation_count, 1);
        cache.mark_checkpoint_capture_populated(&key_a, 1);
        assert!(!cache.checkpoint_capture_needs_full_refresh(&key_a, 2));

        let churn_frame_b = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(graph_peak_bytes),
            &[(key_b.clone(), plan_b.clone())],
        );
        assert!(churn_frame_b.preparations[&output].newly_admitted);
        assert!(churn_frame_b.preparations[&output].identity_churn);
        assert_eq!(churn_frame_b.admission.newly_admitted_candidates, 1);
        assert_eq!(churn_frame_b.admission.skipped_hard_budget, 0);
        assert_eq!(churn_frame_b.admission.skipped_checkpoint_budget, 0);
        assert_eq!(churn_frame_b.admission.hard_budget_bytes, hard_budget_bytes);
        assert_eq!(
            churn_frame_b.admission.checkpoint_cache_soft_budget_bytes,
            soft_budget_bytes
        );
        assert_eq!(cache.pool.metrics().allocation_count, 1);
        assert_eq!(cache.checkpoint_cache_stats().0, 1);
        assert_eq!(
            cache.checkpoint_captures[&key_b].last_populated_frame_serial, None,
            "a fused frame leaves the newly admitted checkpoint unpublished"
        );
        assert!(cache.checkpoint_capture_needs_full_refresh(&key_b, 2));

        let churn_frame_c = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(graph_peak_bytes),
            &[(key_c.clone(), plan_c.clone())],
        );
        assert!(churn_frame_c.preparations[&output].newly_admitted);
        assert!(churn_frame_c.preparations[&output].identity_churn);
        assert_eq!(churn_frame_c.admission.newly_admitted_candidates, 1);
        assert_eq!(churn_frame_c.admission.skipped_hard_budget, 0);
        assert_eq!(churn_frame_c.admission.skipped_checkpoint_budget, 0);
        assert_eq!(churn_frame_c.admission.hard_budget_bytes, hard_budget_bytes);
        assert_eq!(
            churn_frame_c.admission.checkpoint_cache_soft_budget_bytes,
            soft_budget_bytes
        );
        assert_eq!(cache.pool.metrics().allocation_count, 1);
        assert_eq!(cache.checkpoint_cache_stats().0, 1);
        assert_eq!(
            cache.checkpoint_captures[&key_c].last_populated_frame_serial, None,
            "continued churn also leaves each new checkpoint unpublished"
        );

        let stable_frame = cache.prepare_checkpoint_captures(
            &gl,
            compatibility,
            Some(graph_peak_bytes),
            &[(key_c.clone(), plan_c.clone())],
        );
        assert!(!stable_frame.preparations[&output].newly_admitted);
        assert!(!stable_frame.preparations[&output].identity_churn);
        assert!(cache.checkpoint_capture_needs_full_refresh(&key_c, 4));
        cache.mark_checkpoint_capture_populated(&key_c, 4);
        assert!(!cache.checkpoint_capture_needs_full_refresh(&key_c, 5));
    }

    #[test]
    fn checkpoint_allocation_failure_is_not_reported_as_budget_pressure() {
        let graph = backdrop_stack_graph(1, EffectRegion::empty());
        let (cache_key, plan) = first_checkpoint_candidate(&graph);
        let checkpoint_bytes = texture_key(&plan).estimated_bytes().unwrap();
        let mut cache = EffectGlResourceCache::with_budget(checkpoint_bytes).unwrap();
        cache.pool.next_id = u64::MAX;
        let compatibility = CheckpointCacheCompatibility {
            output_size: (1920, 1080),
            framebuffer_origin_top_left: false,
            effect_registry_generation: 1,
        };
        let gl = test_gl_context();

        let prepared =
            cache.prepare_checkpoint_captures(&gl, compatibility, Some(0), &[(cache_key, plan)]);

        assert!(prepared.bindings.is_empty());
        assert_eq!(prepared.admission.skipped_allocation, 1);
        assert_eq!(prepared.admission.skipped_budget, 0);
        assert_eq!(prepared.admission.skipped_size, 0);
        assert_eq!(prepared.admission.newly_admitted_candidates, 0);
        assert_checkpoint_admission_partition(prepared.admission);
    }

    #[test]
    fn texture_key_includes_all_allocation_dimensions() {
        let base = key(64, 64);
        assert_ne!(base, key(32, 64));
        assert_ne!(
            base,
            EffectTextureKey::new(
                64,
                64,
                EffectTextureFormat::Rgba16Float,
                EffectTextureFilter::Linear,
                EffectWorkingSpace::LinearSrgb,
            )
        );
        assert_ne!(
            base,
            EffectTextureKey::new(
                64,
                64,
                EffectTextureFormat::Rgba8,
                EffectTextureFilter::Nearest,
                EffectWorkingSpace::LinearSrgb,
            )
        );
    }

    #[test]
    fn byte_estimation_is_checked() {
        assert_eq!(key(10, 20).estimated_bytes().unwrap(), 800);
        assert!(
            EffectTextureKey::new(
                u32::MAX,
                u32::MAX,
                EffectTextureFormat::Rgba16Float,
                EffectTextureFilter::Linear,
                EffectWorkingSpace::LinearSrgb,
            )
            .estimated_bytes()
            .is_err()
        );
    }

    #[test]
    fn budget_rejects_live_allocation_without_eviction() {
        let mut pool = EffectResourcePool::with_budget(1024).unwrap();
        let first = pool.checkout(key(16, 16)).unwrap();
        let second = pool.checkout(key(16, 16));
        assert!(matches!(
            second,
            Err(EffectResourceError::BudgetExceeded { .. })
        ));
        pool.return_texture(first).unwrap();
    }

    #[test]
    fn idle_eviction_order_is_deterministic() {
        let mut pool = EffectResourcePool::with_budget(2048).unwrap();
        let old = pool.checkout(key(16, 16)).unwrap();
        pool.return_texture(old.clone()).unwrap();
        let newer = pool.checkout(key(16, 16)).unwrap();
        pool.return_texture(newer.clone()).unwrap();
        let replacement = pool.checkout(key(32, 16)).unwrap();
        assert_eq!(pool.evicted_texture_ids(), vec![old.id]);
        pool.return_texture(replacement).unwrap();
    }

    #[test]
    fn eviction_notifications_are_consumable_without_losing_cumulative_stats() {
        let mut pool = EffectResourcePool::with_budget(2048).unwrap();
        let old = pool.checkout(key(16, 16)).unwrap();
        pool.return_texture(old.clone()).unwrap();
        let replacement = pool.checkout(key(32, 16)).unwrap();

        assert_eq!(pool.drain_evicted_texture_ids(), vec![old.id]);
        assert!(pool.drain_evicted_texture_ids().is_empty());
        assert_eq!(pool.metrics().eviction_count, 1);

        pool.return_texture(replacement).unwrap();
    }

    #[test]
    fn eviction_notifications_stay_consumable_during_repeated_churn() {
        let mut pool = EffectResourcePool::with_budget(2048).unwrap();
        let keys = [key(16, 16), key(32, 16)];
        let initial = pool.checkout(keys[0]).unwrap();
        pool.return_texture(initial).unwrap();

        const CHURN_COUNT: usize = 512;
        for index in 0..CHURN_COUNT {
            let texture = pool.checkout(keys[(index + 1) % keys.len()]).unwrap();
            assert_eq!(pool.drain_evicted_texture_ids().len(), 1);
            assert!(pool.evicted_texture_ids().is_empty());
            assert_eq!(pool.metrics().eviction_count, index + 1);
            pool.return_texture(texture).unwrap();
        }

        for _ in 0..16 {
            let texture = pool.checkout(keys[0]).unwrap();
            assert!(pool.drain_evicted_texture_ids().is_empty());
            pool.return_texture(texture).unwrap();
        }
        assert_eq!(pool.metrics().eviction_count, CHURN_COUNT);
    }

    #[test]
    fn failed_oversized_acquisition_retains_eviction_notification() {
        let mut pool = EffectResourcePool::with_budget(2048).unwrap();
        let idle = pool.checkout(key(16, 16)).unwrap();
        pool.return_texture(idle.clone()).unwrap();

        assert!(matches!(
            pool.checkout(key(64, 64)),
            Err(EffectResourceError::BudgetExceeded { .. })
        ));
        assert_eq!(pool.evicted_texture_ids(), vec![idle.id]);
        assert_eq!(pool.metrics().eviction_count, 1);

        assert_eq!(pool.drain_evicted_texture_ids(), vec![idle.id]);
        assert!(pool.drain_evicted_texture_ids().is_empty());
        assert_eq!(pool.metrics().eviction_count, 1);
    }

    #[test]
    fn size_history_cleanup_removes_idle_entries_but_keeps_live_textures() {
        let mut pool = EffectResourcePool::with_budget(16 * 1024).unwrap();
        let idle = pool.checkout(key(8, 8)).unwrap();
        pool.return_texture(idle).unwrap();
        let live = pool.checkout(key(16, 16)).unwrap();
        pool.cleanup_size_history();
        assert_eq!(pool.cached_key_count(), 1);
        assert!(pool.is_checked_out(live.id));
        pool.return_texture(live).unwrap();
    }

    #[test]
    fn compatible_lifetimes_alias_a_single_physical_target() {
        let mut pool = EffectResourcePool::new();
        let full = EffectTextureKey::new(
            1920,
            1080,
            EffectTextureFormat::Rgba16Float,
            EffectTextureFilter::Linear,
            EffectWorkingSpace::LinearSrgb,
        );
        let first = pool.checkout(full).unwrap();
        pool.return_texture(first.clone()).unwrap();
        let second = pool.checkout(full).unwrap();
        assert_eq!(first.id, second.id);
        assert!(pool.peak_bytes() <= DEFAULT_EFFECT_RESOURCE_HARD_BUDGET_BYTES);
        pool.return_texture(second).unwrap();
    }

    #[test]
    fn same_key_concurrent_checkouts_have_distinct_physical_ids() {
        let mut pool = EffectResourcePool::new();
        let key = key(32, 32);
        let first = pool.checkout(key).unwrap();
        let second = pool.checkout(key).unwrap();

        assert_ne!(first.id, second.id);

        pool.return_texture(first).unwrap();
        pool.return_texture(second).unwrap();
    }

    #[test]
    fn same_key_reuse_is_allowed_only_after_return() {
        let mut pool = EffectResourcePool::new();
        let key = key(32, 32);
        let first = pool.checkout(key).unwrap();
        pool.return_texture(first.clone()).unwrap();

        let reused = pool.checkout(key).unwrap();
        assert_eq!(reused.id, first.id);
        pool.return_texture(reused).unwrap();
    }

    fn fullscreen_blur_graph(width: u32, height: u32) -> CompiledFrameGraph {
        let effect = EffectInstanceId::new(1).unwrap();
        let anchor = oblivion_one::compositor::EffectAnchor::OutputPostProcess;
        let ids = (1..=6)
            .map(GraphTextureId::new)
            .collect::<Option<Vec<_>>>()
            .unwrap();
        let pass_ids = (1..=6)
            .map(oblivion_one::effects::GraphPassId::new)
            .collect::<Option<Vec<_>>>()
            .unwrap();
        let mut textures = vec![GraphTexturePlan {
            id: ids[0],
            source: GraphTextureSource::CapturedScene,
            width,
            height,
            domain: oblivion_one::effects::EffectRect::new(0, 0, width, height).unwrap(),
            working_space: EffectWorkingSpace::OutputEncodedSrgb,
            origin: oblivion_one::effects::GraphTextureOrigin::BottomLeft,
            first_use: Some(pass_ids[0]),
            last_use: Some(pass_ids[1]),
        }];
        for (index, (texture_width, texture_height, first, last)) in [
            (width / 2, height / 2, 1, 2),
            (width / 4, height / 4, 2, 3),
            (width / 2, height / 2, 3, 4),
            (width, height, 4, 5),
        ]
        .into_iter()
        .enumerate()
        {
            textures.push(GraphTexturePlan {
                id: ids[index + 1],
                source: GraphTextureSource::Intermediate,
                width: texture_width,
                height: texture_height,
                domain: oblivion_one::effects::EffectRect::new(0, 0, width, height).unwrap(),
                working_space: EffectWorkingSpace::LinearSrgb,
                origin: oblivion_one::effects::GraphTextureOrigin::BottomLeft,
                first_use: Some(pass_ids[first]),
                last_use: Some(pass_ids[last]),
            });
        }
        textures.push(GraphTexturePlan {
            id: ids[5],
            source: GraphTextureSource::Output,
            width,
            height,
            domain: oblivion_one::effects::EffectRect::new(0, 0, width, height).unwrap(),
            working_space: EffectWorkingSpace::OutputEncodedSrgb,
            origin: oblivion_one::effects::GraphTextureOrigin::BottomLeft,
            first_use: Some(pass_ids[5]),
            last_use: Some(pass_ids[5]),
        });
        let input_output = [
            (vec![], ids[0]),
            (vec![ids[0]], ids[1]),
            (vec![ids[1]], ids[2]),
            (vec![ids[2]], ids[3]),
            (vec![ids[3]], ids[4]),
            (vec![ids[4]], ids[5]),
        ];
        let passes = input_output
            .into_iter()
            .zip(pass_ids)
            .map(|((inputs, output), id)| CompiledRenderPass {
                composite_opacity: None,
                id,
                kind: RenderPassKind::Composite,
                final_kawase_upsample: false,
                inputs,
                output: Some(output),
                damage: EffectRegion::empty(),
                instance: effect,
                anchor,
                blur_radius: None,
                stage: None,
                fused_stages: Vec::new(),
                parameter_block: oblivion_one::effects::EffectParameterBlock::default(),
                coverage: None,
                alpha_mode: oblivion_one::effects::EffectAlphaMode::Preserve,
                encode_output: false,
                color_conversion: oblivion_one::effects::EffectColorConversion::None,
                checkpoint_dependencies: Vec::new(),
                visual_group: None,
                anchor_scope: oblivion_one::compositor::EffectAnchorScope::VisualGroup,
                visible_clip_fallback: None,
                terminal_kawase: None,
            })
            .collect();
        CompiledFrameGraph {
            passes,
            textures,
            instances: Vec::new(),
            final_damage: EffectRegion::empty(),
            stats: Default::default(),
        }
    }

    fn repeated_lifetime_graph(windows: usize) -> CompiledFrameGraph {
        let mut graph = fullscreen_blur_graph(80, 60);
        let base = graph.clone();
        for window in 1..windows {
            let offset = u16::try_from(window * 6).unwrap();
            let texture_id = |id: GraphTextureId| GraphTextureId::new(id.get() + offset).unwrap();
            let pass_id = |id: oblivion_one::effects::GraphPassId| {
                oblivion_one::effects::GraphPassId::new(id.get() + offset).unwrap()
            };
            graph
                .textures
                .extend(base.textures.iter().cloned().map(|mut texture| {
                    texture.id = texture_id(texture.id);
                    texture.first_use = texture.first_use.map(pass_id);
                    texture.last_use = texture.last_use.map(pass_id);
                    texture
                }));
            graph
                .passes
                .extend(base.passes.iter().cloned().map(|mut pass| {
                    pass.id = pass_id(pass.id);
                    pass.inputs.iter_mut().for_each(|id| *id = texture_id(*id));
                    pass.output = pass.output.map(texture_id);
                    pass
                }));
        }
        graph
    }

    #[test]
    fn policy_residency_forecast_matches_live_metadata_pool_with_frozen_history() {
        use rustc_hash::FxHashSet;
        for windows in [2, 3, 8] {
            let mut graph = repeated_lifetime_graph(windows);
            graph.textures.reverse();
            let selected = graph.passes.iter().map(|p| p.id).collect::<Vec<_>>();
            for budget in [60_000, 90_000, 160_000] {
                for cost_aware in [false, true] {
                    let mut pool = EffectResourcePool::with_budget(budget).unwrap();
                    let external = pool.checkout(key(8, 8)).unwrap();
                    let mut history = graph_eviction::RecreationHistory::default();
                    for t in &graph.textures {
                        if t.source != GraphTextureSource::Output {
                            for _ in 0..4 {
                                history.observe(
                                    texture_key(t),
                                    9000 + u64::from(t.width) * 40,
                                    pool.clock,
                                );
                            }
                        }
                    }
                    pool.recreation_history = Some(Box::new(history));
                    for round in 0..4 {
                        pool.scratch_residency.begin_frame();
                        let extra = pool.checkout(key(12 + round, 16)).unwrap();
                        pool.return_texture(extra).unwrap();
                        if round % 2 == 0 {
                            pool.scratch_residency.begin_frame();
                        }
                        let none = FxHashSet::default();
                        let no_alias = FxHashSet::<GraphTextureId>::default();
                        let predicted = admission_churn::forecast_policy(
                            &pool,
                            &graph,
                            &none,
                            &no_alias,
                            cost_aware,
                            |_, last| last,
                        )
                        .unwrap();
                        let before = (
                            pool.allocation_count,
                            pool.eviction_count,
                            pool.pressure_evicted_estimated_bytes,
                        );
                        pool.graph_eviction_forecast =
                            graph_eviction::GraphEvictionForecast::prepare(
                                &graph,
                                &selected,
                                &HashMap::default(),
                                pool.current_bytes,
                                pool.budget_bytes,
                                cost_aware,
                                &no_alias,
                            );
                        let mut leases = HashMap::default();
                        for (i, p) in graph.passes.iter().enumerate() {
                            if let Some(f) = pool.graph_eviction_forecast.as_mut() {
                                f.advance(i);
                            }
                            for id in p.inputs.iter().copied().chain(p.output) {
                                let t = find_graph_texture(&graph, id).unwrap();
                                if t.source != GraphTextureSource::Output
                                    && !leases.contains_key(&id)
                                {
                                    leases.insert(id, pool.checkout(texture_key(t)).unwrap());
                                }
                            }
                            for t in &graph.textures {
                                if t.last_use == Some(p.id)
                                    && let Some(l) = leases.remove(&t.id)
                                {
                                    pool.return_texture(l).unwrap();
                                }
                            }
                        }
                        assert!(leases.is_empty());
                        pool.graph_eviction_forecast = None;
                        assert_eq!(
                            predicted.allocations,
                            (pool.allocation_count - before.0) as u64
                        );
                        assert_eq!(predicted.evictions, (pool.eviction_count - before.1) as u64);
                        assert_eq!(
                            predicted.evicted_bytes,
                            pool.pressure_evicted_estimated_bytes - before.2
                        );
                        assert!(pool.is_checked_out(external.id));
                    }
                }
            }
        }
    }

    #[test]
    fn incremental_residency_forecast_matches_reference_with_sparse_ids_and_changed_pool() {
        use rustc_hash::FxHashSet;
        for windows in [2, 3, 8] {
            let mut graph = repeated_lifetime_graph(windows);
            graph.textures.reverse();
            let old = graph.passes[0].id;
            let sparse = oblivion_one::effects::GraphPassId::new(u16::MAX).unwrap();
            graph.passes[0].id = sparse;
            for t in &mut graph.textures {
                if t.first_use == Some(old) {
                    t.first_use = Some(sparse);
                }
                if t.last_use == Some(old) {
                    t.last_use = Some(sparse);
                }
            }
            let topology = admission_churn::ChurnTopology::new(&graph).unwrap();
            let none = FxHashSet::default();
            let no_alias = FxHashSet::default();
            let skip = graph.passes[graph.passes.len() - 6..graph.passes.len() - 1]
                .iter()
                .map(|p| p.id)
                .collect::<FxHashSet<_>>();
            let alias = [graph.passes.last().unwrap().inputs[0]]
                .into_iter()
                .collect::<FxHashSet<_>>();
            let end = graph.passes.last().unwrap().id;
            for budget in [60_000, 90_000, 160_000, 256_000] {
                let mut pool = EffectResourcePool::with_budget(budget).unwrap();
                let external = pool.checkout(key(8, 8)).unwrap();
                for round in 0..3 {
                    let t = pool.checkout(key(16 + round, 16)).unwrap();
                    pool.return_texture(t).unwrap();
                    let retire = |alternative: bool, t: &GraphTexturePlan, last| {
                        if alternative && t.id.get() == 5 {
                            end
                        } else {
                            last
                        }
                    };
                    let a =
                        admission_churn::forecast(&pool, &graph, &none, &no_alias, |t, last| {
                            retire(false, t, last)
                        });
                    let b = admission_churn::forecast(&pool, &graph, &skip, &alias, |t, last| {
                        retire(true, t, last)
                    });
                    let pair = topology.pair(
                        &pool,
                        &graph,
                        (&none, &no_alias),
                        Some((&skip, &alias)),
                        retire,
                    );
                    assert_eq!(pair.map(|(a, b, _)| (a, b)), a.zip(b));
                    let identical = topology.pair(&pool, &graph, (&none, &no_alias), None, retire);
                    assert_eq!(identical.map(|(a, b, _)| (a, b)), a.map(|a| (a, a)));
                    assert!(pool.is_checked_out(external.id));
                }
            }
        }
    }

    #[test]
    #[ignore = "manual incremental residency forecast CPU A/B"]
    fn benchmark_incremental_residency_forecast() {
        use rustc_hash::FxHashSet;
        use std::hint::black_box;
        for windows in [2, 4, 8, 12] {
            let graph = repeated_lifetime_graph(windows);
            let topology = admission_churn::ChurnTopology::new(&graph).unwrap();
            let pool = EffectResourcePool::with_budget(90_000).unwrap();
            let none = FxHashSet::default();
            let no_alias = FxHashSet::default();
            let skip = graph.passes[graph.passes.len() - 6..graph.passes.len() - 1]
                .iter()
                .map(|p| p.id)
                .collect::<FxHashSet<_>>();
            let alias = [graph.passes.last().unwrap().inputs[0]]
                .into_iter()
                .collect::<FxHashSet<_>>();
            let a =
                admission_churn::forecast(&pool, &graph, &none, &no_alias, |_, last| last).unwrap();
            let b =
                admission_churn::forecast(&pool, &graph, &skip, &alias, |_, last| last).unwrap();
            let pair = topology
                .pair(
                    &pool,
                    &graph,
                    (&none, &no_alias),
                    Some((&skip, &alias)),
                    |_, _, last| last,
                )
                .unwrap();
            assert_eq!((pair.0, pair.1), (a, b));
            for enabled in [false, true, true, false] {
                let start = std::time::Instant::now();
                for _ in 0..1024 {
                    if enabled {
                        black_box(
                            topology
                                .pair(
                                    black_box(&pool),
                                    &graph,
                                    (&none, &no_alias),
                                    Some((&skip, &alias)),
                                    |_, _, last| last,
                                )
                                .unwrap(),
                        );
                    } else {
                        black_box(
                            admission_churn::forecast(
                                black_box(&pool),
                                &graph,
                                &none,
                                &no_alias,
                                |_, last| last,
                            )
                            .unwrap(),
                        );
                        black_box(
                            admission_churn::forecast(&pool, &graph, &skip, &alias, |_, last| last)
                                .unwrap(),
                        );
                    }
                }
                println!(
                    "incremental_residency windows={windows} enabled={enabled} prefix={} ns_per_pair={}",
                    pair.2,
                    start.elapsed().as_nanos() / 1024
                );
            }
        }
    }

    #[test]
    fn render_graph_audit_nested_residency_scope_cannot_replace_or_end_owner() {
        use crate::egl_renderer::effects::gpu_timing::GraphCompletionHistory;
        let mut cache = EffectGlResourceCache::with_budget(128 * 1024 * 1024).unwrap();
        assert!(!cache.begin_gpu_residency(0, GraphCompletionHistory::default()));
        assert!(cache.begin_gpu_residency(1, GraphCompletionHistory::default()));
        assert!(!cache.begin_gpu_residency(2, GraphCompletionHistory::default()));
        assert_eq!(cache.end_gpu_residency(2), GpuResidencyStats::default());
        assert!(cache.gpu_residency_active());
        assert_eq!(cache.end_gpu_residency(0), GpuResidencyStats::default());
        assert!(cache.gpu_residency_active());
        cache.end_gpu_residency(1);
        assert!(!cache.gpu_residency_active());
        assert!(cache.begin_gpu_residency(3, GraphCompletionHistory::default()));
        assert_eq!(cache.end_gpu_residency(1), GpuResidencyStats::default());
        assert!(cache.gpu_residency_active());
        cache.end_gpu_residency(3);
        assert!(!cache.gpu_residency_active());
    }

    #[test]
    fn render_graph_audit_empty_graph_memo_matches_reference() {
        let mut graph = repeated_lifetime_graph(2);
        graph.passes.clear();
        let mut cache = EffectGlResourceCache::with_budget(128 * 1024 * 1024).unwrap();
        let (plan, _) = cache.physical_resource_plan(&graph, true);
        let plan = plan.unwrap();
        assert_eq!(plan.peak(), Ok(0));
        assert_eq!(
            plan.fallback_peak(&graph, |_, last| last),
            estimate_graph_fallback_peak(&graph, |_, last| last)
        );
        assert_eq!(
            plan.fallback_peak(&graph, |_, _| panic!("empty execution has no releases")),
            Ok(0)
        );
    }

    #[test]
    fn physical_plan_memo_reuses_only_matching_semantics_and_layout() {
        let graph = repeated_lifetime_graph(15);
        let mut cache = EffectGlResourceCache::with_budget(128 * 1024 * 1024).unwrap();
        let (a, hit) = cache.physical_resource_plan(&graph, true);
        assert!(!hit);
        let a = a.unwrap();
        let mut damage = graph.clone();
        damage.passes[0].damage = oblivion_one::effects::EffectRegion::empty();
        let (b, hit) = cache.physical_resource_plan(&damage, true);
        assert!(hit && std::sync::Arc::ptr_eq(&a, &b.unwrap()));
        assert_eq!(a.peak(), estimate_graph_peak_bytes(&graph));
        let end = graph.passes.last().unwrap().id;
        for stride in [2, 3, 7] {
            let extend =
                |t: &GraphTexturePlan, last| if t.id.get() % stride == 0 { end } else { last };
            assert_eq!(
                a.fallback_peak(&graph, extend),
                estimate_graph_fallback_peak(&graph, extend)
            );
        }
        for pass in &graph.passes {
            let mut expected = Vec::new();
            let mut actual = Vec::new();
            GraphTextureReleaseSchedule::new(&graph)
                .for_each_dead(pass.id, |id| {
                    expected.push(id);
                    Ok::<(), ()>(())
                })
                .unwrap();
            a.releases(&graph)
                .for_each_dead(pass.id, |id| {
                    actual.push(id);
                    Ok::<(), ()>(())
                })
                .unwrap();
            assert_eq!(expected, actual);
        }
        let mut geometry = graph.clone();
        geometry.textures[0].width += 1;
        assert!(!cache.physical_resource_plan(&geometry, true).1);
        let mut invalid = graph.clone();
        invalid.passes[0]
            .inputs
            .push(GraphTextureId::new(u16::MAX).unwrap());
        let (bad, hit) = cache.physical_resource_plan(&invalid, true);
        assert!(!hit);
        assert!(
            bad.unwrap()
                .fallback_peak(&invalid, |_, last| last)
                .is_err()
        );
        let mut semantic = graph.clone();
        semantic.passes[0].color_conversion =
            oblivion_one::effects::EffectColorConversion::EncodeLinearToSrgb;
        assert!(!cache.physical_resource_plan(&semantic, true).1);
        assert!(
            !cache.physical_resource_plan(&graph, true).1,
            "LRU evicts fourth layout"
        );
        assert!(cache.physical_resource_plan(&graph, false).0.is_none());
    }

    #[test]
    #[ignore = "manual physical resource planning benchmark"]
    fn benchmark_physical_plan_memo() {
        use std::hint::black_box;
        for windows in [3, 15, 32, 128] {
            let graph = repeated_lifetime_graph(windows);
            let end = graph.passes.last().unwrap().id;
            let mut cache = EffectGlResourceCache::with_budget(128 * 1024 * 1024).unwrap();
            let iterations = 256;
            for enabled in [false, true, true, false] {
                let start = std::time::Instant::now();
                for _ in 0..iterations {
                    let (p, _) = cache.physical_resource_plan(black_box(&graph), enabled);
                    let peak = p
                        .as_ref()
                        .map_or_else(|| estimate_graph_peak_bytes(&graph), |p| p.peak())
                        .unwrap();
                    black_box(peak);
                    black_box(p.as_ref().map_or_else(
                        || GraphTextureReleaseSchedule::new(&graph),
                        |p| p.releases(&graph),
                    ));
                    for stride in [2, 3, 7, 11] {
                        let extend = |t: &GraphTexturePlan, last| {
                            if t.id.get() % stride == 0 { end } else { last }
                        };
                        black_box(
                            p.as_ref()
                                .map_or_else(
                                    || estimate_graph_fallback_peak(&graph, extend),
                                    |p| p.fallback_peak(&graph, extend),
                                )
                                .unwrap(),
                        );
                    }
                }
                println!(
                    "physical_memo windows={windows} enabled={enabled} ns_per_plan={}",
                    start.elapsed().as_nanos() / iterations
                );
            }
        }
    }

    #[test]
    fn incremental_resource_admission_matches_full_envelope_and_rolls_back() {
        for windows in [1, 3, 15, 128] {
            let mut graph = repeated_lifetime_graph(windows);
            let old = graph.passes[0].id;
            let sparse = oblivion_one::effects::GraphPassId::new(u16::MAX).unwrap();
            graph.passes[0].id = sparse;
            for t in &mut graph.textures {
                if t.first_use == Some(old) {
                    t.first_use = Some(sparse);
                }
                if t.last_use == Some(old) {
                    t.last_use = Some(sparse);
                }
            }
            graph.textures.reverse();
            let end = graph.passes.last().unwrap().id;
            let plan = PreparedFallbackLifetimes::new(&graph).unwrap();
            let base = |t: &GraphTexturePlan, last| if t.id.get() % 11 == 0 { end } else { last };
            let candidates = graph
                .textures
                .iter()
                .filter(|t| t.source != GraphTextureSource::Output && t.last_use.is_some())
                .map(|t| t.id)
                .collect::<Vec<_>>();
            let base_peak = plan.estimate(&graph, base).unwrap();
            let full_peak = plan.estimate(&graph, |_, _| end).unwrap();
            for budget in [
                base_peak.saturating_sub(1),
                base_peak,
                base_peak + (full_peak - base_peak) / 2,
                full_peak,
            ] {
                let mut envelope =
                    IncrementalAdmissionEnvelope::new(&plan, &graph, base, |_, _| Some(end))
                        .unwrap();
                let mut accepted = rustc_hash::FxHashSet::default();
                assert_eq!(envelope.peak(), Some(base_peak));
                for group in candidates.chunks(3) {
                    let mut trial = accepted.clone();
                    trial.extend(group.iter().copied());
                    let expected = plan
                        .estimate(&graph, |t, last| {
                            if trial.contains(&t.id) {
                                end
                            } else {
                                base(t, last)
                            }
                        })
                        .unwrap();
                    let previous = envelope.peak();
                    let previous_exposure = envelope.exposure();
                    assert_eq!(
                        envelope.try_group(group, budget),
                        (expected <= budget).then_some(expected)
                    );
                    if expected <= budget {
                        accepted = trial;
                        assert_eq!(envelope.peak(), Some(expected));
                        let exposure = graph
                            .textures
                            .iter()
                            .zip(&plan.intervals)
                            .filter(|(t, _)| accepted.contains(&t.id))
                            .filter_map(|(t, interval)| {
                                interval.map(|(_, _, bytes)| {
                                    let start = plan.positions[&base(t, t.last_use.unwrap())];
                                    bytes as u128 * (plan.positions[&end] - start) as u128
                                })
                            })
                            .sum::<u128>();
                        assert_eq!(envelope.exposure(), exposure);
                    } else {
                        assert_eq!(envelope.peak(), previous);
                        assert_eq!(envelope.exposure(), previous_exposure);
                    }
                }
            }
        }
    }

    #[test]
    fn incremental_resource_admission_rejects_invalid_updates_without_mutating_peak() {
        let graph = repeated_lifetime_graph(3);
        let plan = PreparedFallbackLifetimes::new(&graph).unwrap();
        let end = graph.passes.last().unwrap().id;
        let ids = graph
            .textures
            .iter()
            .filter(|t| t.source != GraphTextureSource::Output)
            .map(|t| t.id)
            .collect::<Vec<_>>();
        assert!(
            IncrementalAdmissionEnvelope::new(&plan, &graph, |_, _| end, |_, last| Some(last))
                .is_err()
        );
        let mut envelope =
            IncrementalAdmissionEnvelope::new(&plan, &graph, |_, last| last, |_, _| Some(end))
                .unwrap();
        let base = envelope.peak();
        assert_eq!(envelope.try_group(&[ids[0], ids[0]], u64::MAX), None);
        assert_eq!(envelope.peak(), base);
        assert_eq!(
            envelope.try_group(&[ids[0], GraphTextureId::new(u16::MAX).unwrap()], u64::MAX),
            None
        );
        assert_eq!(envelope.peak(), base);
        let committed = envelope.try_group(&ids[..1], u64::MAX).unwrap();
        assert_eq!(envelope.try_group(&[ids[1], ids[0]], u64::MAX), None);
        assert_eq!(envelope.peak(), Some(committed));
        assert!(envelope.try_group(&ids[1..2], u64::MAX).is_some());
    }

    #[test]
    #[ignore = "manual incremental admission CPU A/B"]
    fn benchmark_incremental_resource_admission() {
        use rustc_hash::FxHashSet;
        use std::hint::black_box;
        for (windows, trials) in [(3, 2), (15, 8), (32, 16), (128, 32)] {
            let graph = repeated_lifetime_graph(windows);
            let plan = PreparedFallbackLifetimes::new(&graph).unwrap();
            let end = graph.passes.last().unwrap().id;
            let candidates = graph
                .textures
                .iter()
                .filter(|t| t.source != GraphTextureSource::Output && t.last_use.is_some())
                .step_by(3)
                .map(|t| t.id)
                .take(trials * 2)
                .collect::<Vec<_>>();
            let groups = candidates.chunks(2).take(trials).collect::<Vec<_>>();
            let all = candidates.iter().copied().collect::<FxHashSet<_>>();
            let base = plan.estimate(&graph, |_, last| last).unwrap();
            let full = plan
                .estimate(
                    &graph,
                    |t, last| if all.contains(&t.id) { end } else { last },
                )
                .unwrap();
            let budget = base + (full - base) / 2;
            let iterations = 256;
            for enabled in [false, true, true, false] {
                let start = std::time::Instant::now();
                let mut decisions = 0;
                for _ in 0..iterations {
                    let mut accepted = FxHashSet::default();
                    if enabled {
                        let mut envelope = IncrementalAdmissionEnvelope::new(
                            &plan,
                            black_box(&graph),
                            |_, last| last,
                            |t, _| all.contains(&t.id).then_some(end),
                        )
                        .unwrap();
                        for group in &groups {
                            if let Some(peak) = black_box(envelope.try_group(group, budget)) {
                                black_box(peak);
                                decisions += 1;
                            }
                        }
                    } else {
                        for group in &groups {
                            accepted.extend(group.iter().copied());
                            let peak = black_box(
                                plan.estimate(black_box(&graph), |t, last| {
                                    if accepted.contains(&t.id) { end } else { last }
                                })
                                .unwrap(),
                            );
                            if peak <= budget {
                                decisions += 1;
                            } else {
                                for id in *group {
                                    accepted.remove(id);
                                }
                            }
                        }
                    }
                }
                println!(
                    "incremental_admission windows={windows} trials={} enabled={enabled} ns_per_selection={} accepted={}",
                    groups.len(),
                    start.elapsed().as_nanos() / iterations,
                    decisions / iterations
                );
            }
        }
    }

    #[test]
    fn adaptive_graph_resources_fallback_peak_matches_interval_reference() {
        for windows in [1, 3, 15, 128] {
            let graph = repeated_lifetime_graph(windows);
            let end = graph.passes.last().unwrap().id;
            for stride in [2, 3, 7, usize::MAX] {
                let extend = |t: &GraphTexturePlan, last| {
                    if usize::from(t.id.get()) % stride == 0 {
                        end
                    } else {
                        last
                    }
                };
                let intervals: Vec<_> = graph
                    .textures
                    .iter()
                    .filter(|t| t.source != GraphTextureSource::Output)
                    .filter_map(|t| {
                        let first = graph
                            .passes
                            .iter()
                            .position(|p| Some(p.id) == t.first_use)?;
                        let last_id = extend(t, t.last_use?);
                        let last = graph.passes.iter().position(|p| p.id == last_id)?;
                        Some((first, last, texture_key(t).estimated_bytes().unwrap()))
                    })
                    .collect();
                let expected = (0..graph.passes.len())
                    .map(|i| {
                        intervals
                            .iter()
                            .filter(|(first, last, _)| *first <= i && i <= *last)
                            .map(|(_, _, bytes)| *bytes)
                            .sum::<u64>()
                    })
                    .max()
                    .unwrap();
                assert_eq!(
                    estimate_graph_fallback_peak(&graph, extend).unwrap(),
                    expected
                );
                assert!(expected >= estimate_graph_peak_bytes(&graph).unwrap());
            }
        }
    }

    #[test]
    fn adaptive_graph_resources_fallback_peak_rejects_inconsistent_lifetimes() {
        let graph = fullscreen_blur_graph(80, 60);
        let identity = |_: &GraphTexturePlan, last| last;
        assert_eq!(
            estimate_graph_fallback_peak(&graph, identity).unwrap(),
            estimate_graph_peak_bytes(&graph).unwrap()
        );
        for case in 0..5 {
            let mut broken = graph.clone();
            match case {
                0 => broken.textures[0].last_use = None,
                1 => broken.passes[1].id = broken.passes[0].id,
                2 => broken.textures[1].id = broken.textures[0].id,
                3 => broken.textures[0].last_use = broken.textures[0].first_use,
                4 => broken.passes[0].output = Some(GraphTextureId::new(u16::MAX).unwrap()),
                _ => unreachable!(),
            }
            assert!(
                estimate_graph_fallback_peak(&broken, identity).is_err(),
                "case={case}"
            );
        }
    }

    #[test]
    fn adaptive_graph_resources_fallback_peak_uses_execution_order_and_inclusive_ends() {
        let mut graph = fullscreen_blur_graph(80, 60);
        let original = estimate_graph_peak_bytes(&graph).unwrap();
        let old = graph.passes[0].id;
        let new = oblivion_one::effects::GraphPassId::new(u16::MAX).unwrap();
        graph.passes[0].id = new;
        for t in &mut graph.textures {
            if t.first_use == Some(old) {
                t.first_use = Some(new);
            }
            if t.last_use == Some(old) {
                t.last_use = Some(new);
            }
        }
        graph.textures.reverse();
        assert_eq!(
            estimate_graph_fallback_peak(&graph, |_, last| last).unwrap(),
            original
        );
        assert!(estimate_graph_fallback_peak(&graph, |_, _| new).is_err());
        let end = graph.passes.last().unwrap().id;
        let all = graph
            .textures
            .iter()
            .filter(|t| t.source != GraphTextureSource::Output)
            .map(|t| texture_key(t).estimated_bytes().unwrap())
            .sum::<u64>();
        assert_eq!(
            estimate_graph_fallback_peak(&graph, |_, _| end).unwrap(),
            all
        );
    }

    #[test]
    fn p6_release_schedule_matches_reference_with_gaps_and_unused_textures() {
        for windows in [1, 3, 15, 128] {
            let mut graph = repeated_lifetime_graph(windows);
            graph.textures[1].last_use = None;
            graph.textures[3].last_use = graph.textures[2].last_use;
            graph.textures.reverse();
            for sparse in [false, true] {
                if sparse {
                    graph.passes[0].id = oblivion_one::effects::GraphPassId::new(u16::MAX).unwrap();
                    graph.textures[0].last_use = Some(graph.passes[0].id);
                }
                let schedule = GraphTextureReleaseSchedule::new(&graph);
                for pass in &graph.passes {
                    let expected: Vec<_> = graph
                        .textures
                        .iter()
                        .filter(|texture| texture.last_use == Some(pass.id))
                        .map(|texture| texture.id)
                        .collect();
                    let mut actual = Vec::new();
                    schedule
                        .for_each_dead(pass.id, |id| {
                            actual.push(id);
                            Ok::<(), ()>(())
                        })
                        .unwrap();
                    assert_eq!(actual, expected);
                }
                for texture in &graph.textures {
                    assert_eq!(find_graph_texture(&graph, texture.id), Some(texture));
                }
            }
        }
    }

    #[test]
    fn p6_release_schedule_preserves_cache_ownership_and_aliasing() {
        let graph = repeated_lifetime_graph(3);
        let schedule = GraphTextureReleaseSchedule::new(&graph);
        let mut cache = EffectGlResourceCache::with_budget(1024 * 1024).unwrap();
        let last = graph.textures[0].last_use.unwrap();
        let transient = cache.pool.checkout(key(16, 16)).unwrap();
        let retained = cache.pool.checkout(key(16, 16)).unwrap();
        let mut graph = graph.clone();
        graph.textures[1].last_use = Some(last);
        let schedule2 = GraphTextureReleaseSchedule::new(&graph);
        let mut live = HashMap::default();
        live.insert(
            graph.textures[0].id,
            GraphTextureBinding::transient(transient.clone()),
        );
        live.insert(
            graph.textures[1].id,
            GraphTextureBinding::precomputed_backdrop_alias(retained.clone()),
        );
        schedule2.release(&mut cache, last, &mut live).unwrap();
        assert!(!cache.pool.is_checked_out(transient.id));
        assert!(cache.pool.is_checked_out(retained.id));
        assert!(live.is_empty());
        let reused = cache.pool.checkout(key(16, 16)).unwrap();
        assert_eq!(reused.id, transient.id);
        cache.release(reused).unwrap();
        cache.release(retained).unwrap();
        drop(schedule);
    }

    #[test]
    fn p6_failed_preflight_releases_all_graph_owned_leases() {
        let gl = test_gl_context();
        for missing in [false, true] {
            let mut graph = fullscreen_blur_graph(16, 16);
            let first_key = texture_key(&graph.textures[0]);
            let budget = first_key.estimated_bytes().unwrap();
            let mut cache = EffectGlResourceCache::with_budget(budget).unwrap();
            let first = cache.pool.checkout(first_key).unwrap();
            cache.gl_textures.insert(
                first.id,
                glow::NativeTexture(std::num::NonZeroU32::new(1).unwrap()),
            );
            cache.release(first.clone()).unwrap();
            if missing {
                graph.passes[1].output = Some(GraphTextureId::new(60000).unwrap());
            }
            assert!(cache.prepare_graph(&gl, &graph).is_err());
            assert_eq!(cache.pool.metrics().checked_out_texture_count, 0);
            let reused = cache.pool.checkout(first_key).unwrap();
            assert_eq!(first.id, reused.id);
            cache.release(reused).unwrap();
        }
    }

    // Exact prior eviction ranking and repeated removal, retained as a
    // test-only oracle for policy equivalence and CPU cost.
    fn p6_reference_evict(pool: &mut EffectResourcePool, request: u64) {
        while pool.current_bytes.saturating_add(request) > pool.budget_bytes {
            let candidate = pool
                .textures
                .values()
                .flatten()
                .filter(|texture| !texture.checked_out)
                .map(|texture| {
                    let protected = texture.purpose == EffectTexturePurpose::Scratch
                        && pool.scratch_residency.protects_epoch(texture.scratch_epoch);
                    let tier = match (texture.purpose, protected) {
                        (EffectTexturePurpose::Scratch, false) => 0u8,
                        (EffectTexturePurpose::Scratch, true) => 2,
                        _ => 1,
                    };
                    (
                        tier,
                        texture.last_used,
                        texture.id,
                        texture.bytes,
                        protected,
                    )
                })
                .min();
            let Some((_, _, id, bytes, protected)) = candidate else {
                break;
            };
            pool.textures.retain(|_, textures| {
                textures.retain(|texture| texture.id != id);
                !textures.is_empty()
            });
            pool.recalculate_current_bytes();
            pool.event_counters
                .record_retirement(crate::gpu_residency::GpuResourceIdentity::new(
                    pool.event_counters.generation(),
                    id,
                ));
            pool.retirement_count += 1;
            pool.pending_evicted_ids.push_back(id);
            pool.eviction_count += 1;
            pool.pressure_evicted_estimated_bytes += bytes;
            if protected {
                pool.protected_pressure_eviction_count += 1;
                pool.protected_pressure_evicted_estimated_bytes += bytes;
            }
        }
    }

    fn p6_pressure_fixture(count: usize) -> EffectResourcePool {
        let mut pool = EffectResourcePool::with_budget(1024 * 1024).unwrap();
        let now = std::time::Instant::now();
        let mut leases = Vec::new();
        for index in 0..count {
            leases.push(
                pool.checkout_with_purpose_at(
                    key(8 + (index % 4) as u32, 8),
                    EffectTexturePurpose::Scratch,
                    Some(now),
                )
                .unwrap(),
            );
        }
        for (index, lease) in leases.into_iter().enumerate() {
            if index % 11 != 0 {
                pool.return_texture_at(lease, now).unwrap();
            }
        }
        // Populate all eviction tiers and deterministic last-used ties.
        for texture in pool.textures.values_mut().flatten() {
            if !texture.checked_out {
                match texture.id % 3 {
                    0 => texture.scratch_epoch = 0,
                    1 => texture.purpose = EffectTexturePurpose::Checkpoint,
                    _ => {}
                }
            }
        }
        pool.budget_bytes = pool.current_bytes;
        pool
    }

    #[test]
    fn p6_batched_eviction_preserves_order_accounting_and_live_owners() {
        for count in [1, 8, 32, 128] {
            for request in [0, 1, 512, 8192, u64::MAX] {
                let mut old = p6_pressure_fixture(count);
                let mut new = p6_pressure_fixture(count);
                p6_reference_evict(&mut old, request);
                new.evict_until_fits(request);
                assert_eq!(old.evicted_texture_ids(), new.evicted_texture_ids());
                assert_eq!(old.current_bytes, new.current_bytes);
                assert_eq!(old.eviction_count, new.eviction_count);
                assert_eq!(old.retirement_count, new.retirement_count);
                assert_eq!(
                    old.pressure_evicted_estimated_bytes,
                    new.pressure_evicted_estimated_bytes
                );
                assert_eq!(
                    old.protected_pressure_eviction_count,
                    new.protected_pressure_eviction_count
                );
                assert_eq!(
                    old.protected_pressure_evicted_estimated_bytes,
                    new.protected_pressure_evicted_estimated_bytes
                );
                assert_eq!(old.checked_out_bytes(), new.checked_out_bytes());
                assert_eq!(
                    new.current_bytes,
                    new.textures
                        .values()
                        .flatten()
                        .map(|texture| texture.bytes)
                        .sum::<u64>()
                );
            }
        }
    }

    #[test]
    #[ignore = "manual CPU transient-resource benchmark"]
    fn benchmark_p6_transient_resources() {
        use std::{hint::black_box, time::Instant};
        for windows in [1, 3, 15, 32, 128] {
            let graph = repeated_lifetime_graph(windows);
            let run = |old: bool| {
                let start = Instant::now();
                for _ in 0..200 {
                    if old {
                        for pass in &graph.passes {
                            black_box(
                                graph
                                    .textures
                                    .iter()
                                    .filter(|texture| texture.last_use == Some(pass.id))
                                    .map(|texture| texture.id)
                                    .collect::<Vec<_>>(),
                            );
                        }
                    } else {
                        let schedule = GraphTextureReleaseSchedule::new(black_box(&graph));
                        for pass in &graph.passes {
                            schedule
                                .for_each_dead(pass.id, |id| {
                                    black_box(id);
                                    Ok::<(), ()>(())
                                })
                                .unwrap();
                        }
                    }
                }
                start.elapsed().as_nanos() as f64 / 200.0
            };
            let mut a = Vec::new();
            let mut b = Vec::new();
            for round in 0..5 {
                if round % 2 == 0 {
                    a.push(run(true));
                    b.push(run(false));
                } else {
                    b.push(run(false));
                    a.push(run(true));
                }
            }
            a.sort_by(f64::total_cmp);
            b.sort_by(f64::total_cmp);
            println!(
                "release {windows} windows: old {:.2} us new {:.2} us {:.2}x",
                a[2] / 1000.,
                b[2] / 1000.,
                a[2] / b[2]
            );
        }
        for count in [8, 64, 256, 1024] {
            let run = |old: bool| {
                let mut elapsed = std::time::Duration::ZERO;
                for _ in 0..30 {
                    let mut pool = p6_pressure_fixture(count);
                    let request = pool.current_bytes / 2;
                    let start = Instant::now();
                    if old {
                        p6_reference_evict(&mut pool, request);
                    } else {
                        pool.evict_until_fits(request);
                    }
                    elapsed += start.elapsed();
                    black_box(pool);
                }
                elapsed.as_nanos() as f64 / 30.0
            };
            let mut a = Vec::new();
            let mut b = Vec::new();
            for round in 0..5 {
                if round % 2 == 0 {
                    a.push(run(true));
                    b.push(run(false));
                } else {
                    b.push(run(false));
                    a.push(run(true));
                }
            }
            a.sort_by(f64::total_cmp);
            b.sort_by(f64::total_cmp);
            println!(
                "pressure {count} textures: old {:.2} us new {:.2} us {:.2}x",
                a[2] / 1000.,
                b[2] / 1000.,
                a[2] / b[2]
            );
        }
    }

    #[test]
    fn fullscreen_blur_peak_bytes_scale_with_output_size() {
        let peak_1080p = estimate_graph_peak_bytes(&fullscreen_blur_graph(1920, 1080)).unwrap();
        let peak_1440p = estimate_graph_peak_bytes(&fullscreen_blur_graph(2560, 1440)).unwrap();
        let peak_4k = estimate_graph_peak_bytes(&fullscreen_blur_graph(3840, 2160)).unwrap();

        assert_eq!(peak_1080p, 20_736_000);
        assert_eq!(peak_1440p, 36_864_000);
        assert_eq!(peak_4k, 82_944_000);
        assert_eq!(peak_1440p, peak_1080p * 16 / 9);
        assert_eq!(peak_4k, peak_1080p * 4);
        assert_eq!(
            DEFAULT_EFFECT_RESOURCE_HARD_BUDGET_BYTES - peak_1080p,
            113_481_728
        );
        assert!(peak_4k < DEFAULT_EFFECT_RESOURCE_HARD_BUDGET_BYTES);
        assert!(peak_4k > DEFAULT_EFFECT_CHECKPOINT_CACHE_BUDGET_BYTES);
    }

    #[test]
    fn pool_reuse_reduces_allocations_without_changing_graph_demand() {
        let graph = fullscreen_blur_graph(1920, 1080);
        let demand = estimate_graph_peak_bytes(&graph).unwrap();
        assert_eq!(
            graph
                .textures
                .iter()
                .filter(|texture| texture.width == 960 && texture.height == 540)
                .count(),
            2
        );
        let mut pool = EffectResourcePool::new();
        let reusable = key(960, 540);
        let first = pool.checkout(reusable).unwrap();
        pool.return_texture(first).unwrap();
        let second = pool.checkout(reusable).unwrap();
        pool.return_texture(second).unwrap();

        assert_eq!(pool.metrics().allocation_count, 1);
        assert_eq!(pool.metrics().reuse_count, 1);
        assert_eq!(demand, 20_736_000);
    }

    #[test]
    fn fullscreen_1080p_blur_liveness_stays_inside_the_default_budget() {
        let effect = EffectInstanceId::new(1).unwrap();
        let anchor = oblivion_one::compositor::EffectAnchor::OutputPostProcess;
        let ids = (1..=6)
            .map(GraphTextureId::new)
            .collect::<Option<Vec<_>>>()
            .unwrap();
        let pass_ids = (1..=6)
            .map(oblivion_one::effects::GraphPassId::new)
            .collect::<Option<Vec<_>>>()
            .unwrap();
        let mut textures = Vec::new();
        textures.push(GraphTexturePlan {
            id: ids[0],
            source: GraphTextureSource::CapturedScene,
            width: 1920,
            height: 1080,
            domain: oblivion_one::effects::EffectRect::new(0, 0, 1920, 1080).unwrap(),
            working_space: EffectWorkingSpace::OutputEncodedSrgb,
            origin: oblivion_one::effects::GraphTextureOrigin::BottomLeft,
            first_use: Some(pass_ids[0]),
            last_use: Some(pass_ids[1]),
        });
        for (index, (width, height, first, last)) in [
            (960, 540, 1, 2),
            (480, 270, 2, 3),
            (960, 540, 3, 4),
            (1920, 1080, 4, 5),
        ]
        .into_iter()
        .enumerate()
        {
            textures.push(GraphTexturePlan {
                id: ids[index + 1],
                source: GraphTextureSource::Intermediate,
                width,
                height,
                domain: oblivion_one::effects::EffectRect::new(0, 0, 1920, 1080).unwrap(),
                working_space: EffectWorkingSpace::LinearSrgb,
                origin: oblivion_one::effects::GraphTextureOrigin::BottomLeft,
                first_use: Some(pass_ids[first]),
                last_use: Some(pass_ids[last]),
            });
        }
        textures.push(GraphTexturePlan {
            id: ids[5],
            source: GraphTextureSource::Output,
            width: 1920,
            height: 1080,
            domain: oblivion_one::effects::EffectRect::new(0, 0, 1920, 1080).unwrap(),
            working_space: EffectWorkingSpace::OutputEncodedSrgb,
            origin: oblivion_one::effects::GraphTextureOrigin::BottomLeft,
            first_use: Some(pass_ids[5]),
            last_use: Some(pass_ids[5]),
        });
        let input_output = [
            (vec![], ids[0]),
            (vec![ids[0]], ids[1]),
            (vec![ids[1]], ids[2]),
            (vec![ids[2]], ids[3]),
            (vec![ids[3]], ids[4]),
            (vec![ids[4]], ids[5]),
        ];
        let passes = input_output
            .into_iter()
            .zip(pass_ids)
            .map(|((inputs, output), id)| CompiledRenderPass {
                composite_opacity: None,
                id,
                kind: RenderPassKind::Composite,
                final_kawase_upsample: false,
                inputs,
                output: Some(output),
                damage: EffectRegion::empty(),
                instance: effect,
                anchor,
                blur_radius: None,
                stage: None,
                fused_stages: Vec::new(),
                parameter_block: oblivion_one::effects::EffectParameterBlock::default(),
                coverage: None,
                alpha_mode: oblivion_one::effects::EffectAlphaMode::Preserve,
                encode_output: false,
                color_conversion: oblivion_one::effects::EffectColorConversion::None,
                checkpoint_dependencies: Vec::new(),
                visual_group: None,
                anchor_scope: oblivion_one::compositor::EffectAnchorScope::VisualGroup,
                visible_clip_fallback: None,
                terminal_kawase: None,
            })
            .collect();
        let graph = CompiledFrameGraph {
            passes,
            textures,
            instances: Vec::new(),
            final_damage: EffectRegion::empty(),
            stats: Default::default(),
        };
        assert!(
            estimate_graph_peak_bytes(&graph).unwrap() < DEFAULT_EFFECT_RESOURCE_HARD_BUDGET_BYTES
        );
    }

    #[test]
    fn resource_metrics_distinguish_allocations_from_reuses() {
        let mut pool = EffectResourcePool::new();
        let texture = pool.checkout(key(16, 16)).unwrap();
        let live_metrics = pool.metrics();
        assert_eq!(live_metrics.allocation_count, 1);
        assert_eq!(live_metrics.reuse_count, 0);
        assert_eq!(live_metrics.current_bytes, 16 * 16 * 4);
        assert_eq!(live_metrics.peak_bytes, live_metrics.current_bytes);
        assert_eq!(
            live_metrics.budget_bytes,
            DEFAULT_EFFECT_RESOURCE_HARD_BUDGET_BYTES
        );
        assert_eq!(live_metrics.cached_key_count, 1);
        assert_eq!(live_metrics.cached_texture_count, 1);
        assert_eq!(live_metrics.checked_out_texture_count, 1);
        assert_eq!(live_metrics.active_scratch_count, 1);
        assert_eq!(
            live_metrics.active_scratch_bytes,
            live_metrics.current_bytes
        );
        assert_eq!(live_metrics.reusable_scratch_count, 0);
        pool.return_texture(texture).unwrap();
        let warm_metrics = pool.metrics();
        assert_eq!(warm_metrics.active_scratch_count, 0);
        assert_eq!(warm_metrics.reusable_scratch_count, 1);
        assert_eq!(
            warm_metrics.reusable_scratch_bytes,
            warm_metrics.current_bytes
        );
        let reused = pool.checkout(key(16, 16)).unwrap();
        let reused_metrics = pool.metrics();
        assert_eq!(reused_metrics.allocation_count, 1);
        assert_eq!(reused_metrics.reuse_count, 1);
        assert_eq!(reused_metrics.current_bytes, live_metrics.current_bytes);
        assert_eq!(reused_metrics.peak_bytes, live_metrics.peak_bytes);
        pool.return_texture(reused).unwrap();
        assert_eq!(pool.cleanup_size_history().len(), 1);
        let torn_down_metrics = pool.metrics();
        assert_eq!(torn_down_metrics.allocation_count, 1);
        assert_eq!(torn_down_metrics.retirement_count, 1);
        assert_eq!(torn_down_metrics.current_bytes, 0);
        assert_eq!(pool.event_counters.live_count(), 0);
        assert_eq!(
            pool.event_counters.allocation_count(),
            pool.event_counters.retirement_count()
        );
    }

    #[test]
    fn checkpoint_and_lifecycle_leases_have_distinct_accounting_domains() {
        let mut pool = EffectResourcePool::new();
        let checkpoint = pool.checkout(key(16, 16)).unwrap();
        pool.set_purpose(&checkpoint, EffectTexturePurpose::Checkpoint);
        let lifecycle = pool.checkout(key(8, 8)).unwrap();
        pool.set_purpose(&lifecycle, EffectTexturePurpose::LifecycleRetained);

        let retained_metrics = pool.metrics();
        assert_eq!(retained_metrics.checkpoint_count, 1);
        assert_eq!(retained_metrics.checkpoint_bytes, 16 * 16 * 4);
        assert_eq!(retained_metrics.lifecycle_retained_count, 1);
        assert_eq!(retained_metrics.lifecycle_retained_bytes, 8 * 8 * 4);
        assert_eq!(retained_metrics.active_scratch_count, 0);

        pool.return_texture(checkpoint).unwrap();
        pool.return_texture(lifecycle).unwrap();
        let returned_metrics = pool.metrics();
        assert_eq!(returned_metrics.checkpoint_count, 0);
        assert_eq!(returned_metrics.lifecycle_retained_count, 0);
        assert_eq!(returned_metrics.reusable_scratch_count, 2);
    }

    #[test]
    fn stale_pool_lease_cannot_return_over_a_reused_local_id() {
        let mut old_pool = EffectResourcePool::new();
        let stale = old_pool.checkout(key(16, 16)).unwrap();
        let mut current_pool = EffectResourcePool::new();
        let current = current_pool.checkout(key(16, 16)).unwrap();
        assert_eq!(stale.id, current.id);
        assert_ne!(stale.identity.generation(), current.identity.generation());

        assert!(current_pool.return_texture(stale).is_err());
        assert!(current_pool.is_checked_out(current.id));
        assert_eq!(current_pool.event_counters.live_count(), 1);
        assert_eq!(current_pool.event_counters.stale_event_count(), 1);
        current_pool.return_texture(current).unwrap();
        current_pool.cleanup_size_history();
        assert_eq!(current_pool.event_counters.live_count(), 0);
    }

    #[test]
    fn disabled_accounting_does_not_change_effect_texture_reuse_or_lifetime() {
        let mut pool = EffectResourcePool::new();
        pool.event_counters = crate::gpu_residency::GenerationEventCounters::disabled(
            pool.event_counters.generation(),
        );
        let lease = pool.checkout(key(16, 16)).unwrap();
        assert_eq!(pool.event_counters.allocation_count(), 0);
        pool.return_texture(lease.clone()).unwrap();
        let reused = pool.checkout(key(16, 16)).unwrap();

        assert_eq!(reused.id, lease.id);
        assert_eq!(pool.metrics().allocation_count, 1);
        assert_eq!(pool.metrics().reuse_count, 1);
        assert!(pool.is_checked_out(reused.id));
        pool.return_texture(reused).unwrap();
    }

    #[test]
    fn cleanup_size_history_removes_idle_dimensions_but_preserves_live_textures() {
        let mut pool = EffectResourcePool::new();
        let old = pool.checkout(key(64, 64)).unwrap();
        pool.return_texture(old.clone()).unwrap();
        let live = pool.checkout(key(32, 32)).unwrap();
        let removed = pool.cleanup_size_history();
        assert_eq!(removed, vec![old.id]);
        assert_eq!(pool.cached_key_count(), 1);
        assert!(pool.is_checked_out(live.id));
        pool.return_texture(live).unwrap();
    }
}
