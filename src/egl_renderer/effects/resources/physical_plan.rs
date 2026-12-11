//! Context-local immutable physical plan memo. No GPU leases or validity.
use super::*;
use oblivion_one::effects::{
    CompiledRenderPass, EffectColorConversion, EffectInstanceId, EffectNodeKind, GraphPassId,
};
use rustc_hash::FxHashSet;
use std::sync::{Arc, OnceLock};

const MAX_ITEMS: usize = 8192;
const CAPACITY: usize = 3;

#[derive(Clone, PartialEq, Eq)]
struct PassKey {
    id: GraphPassId,
    inputs: Vec<GraphTextureId>,
    output: Option<GraphTextureId>,
    kind: RenderPassKind,
    // Match exactly the predicates read by the scalar format proof.
    stage_class: u8,
    ordinary: bool,
    checkpoint_free: bool,
    instance: EffectInstanceId,
    checkpoint_dependencies: Vec<GraphPassId>,
    conversion: EffectColorConversion,
    radius_valid: bool,
}
impl PassKey {
    fn stage_class(p: &CompiledRenderPass) -> u8 {
        match &p.stage {
            None=>0,
            Some(EffectNodeKind::ColorMatrix(spec)) if crate::egl_renderer::effects::executor::texture_formats::equal_matrix_channels(spec)=>1,
            _=>2,
        }
    }
    fn ordinary(p: &CompiledRenderPass) -> bool {
        p.fused_stages.is_empty()
            && p.terminal_kawase.is_none()
            && p.checkpoint_dependencies.is_empty()
    }
    fn radius_valid(p: &CompiledRenderPass) -> bool {
        p.blur_radius.is_some_and(|r| r.is_finite() && r >= 0.)
    }
    fn new(p: &CompiledRenderPass) -> Self {
        Self {
            id: p.id,
            inputs: p.inputs.clone(),
            output: p.output,
            kind: p.kind,
            stage_class: Self::stage_class(p),
            ordinary: Self::ordinary(p),
            checkpoint_free: p.checkpoint_dependencies.is_empty(),
            instance: p.instance,
            checkpoint_dependencies: p.checkpoint_dependencies.clone(),
            conversion: p.color_conversion,
            radius_valid: Self::radius_valid(p),
        }
    }
    fn matches(&self, p: &CompiledRenderPass) -> bool {
        self.id == p.id
            && self.inputs == p.inputs
            && self.output == p.output
            && self.kind == p.kind
            && self.stage_class == Self::stage_class(p)
            && self.ordinary == Self::ordinary(p)
            && self.checkpoint_free == p.checkpoint_dependencies.is_empty()
            && self.instance == p.instance
            && self.checkpoint_dependencies == p.checkpoint_dependencies
            && self.conversion == p.color_conversion
            && self.radius_valid == Self::radius_valid(p)
    }
}

pub(crate) struct PhysicalResourcePlan {
    textures: Vec<GraphTexturePlan>,
    passes: Vec<PassKey>,
    peak: Result<u64, EffectResourceError>,
    fallback: OnceLock<Result<PreparedFallbackLifetimes, EffectResourceError>>,
    release: Option<(Arc<[usize]>, Arc<[GraphTextureId]>)>,
    scalar_formats: OnceLock<FxHashSet<GraphTextureId>>,
    sharing: OnceLock<SharingTopology>,
    churn: OnceLock<Option<admission_churn::ChurnTopology>>,
}
impl PhysicalResourcePlan {
    fn new(graph: &CompiledFrameGraph) -> Self {
        let release = match GraphTextureReleaseSchedule::new(graph) {
            GraphTextureReleaseSchedule::Indexed { offsets, ids } => {
                Some((offsets.into(), ids.into()))
            }
            _ => None,
        };
        Self {
            textures: graph.textures.clone(),
            passes: graph.passes.iter().map(PassKey::new).collect(),
            peak: estimate_graph_peak_bytes(graph),
            fallback: OnceLock::new(),
            release,
            scalar_formats: OnceLock::new(),
            sharing: OnceLock::new(),
            churn: OnceLock::new(),
        }
    }
    fn matches(&self, g: &CompiledFrameGraph) -> bool {
        self.textures == g.textures
            && self.passes.len() == g.passes.len()
            && self.passes.iter().zip(&g.passes).all(|(a, b)| a.matches(b))
    }
    pub(crate) fn peak(&self) -> Result<u64, EffectResourceError> {
        self.peak
    }
    pub(crate) fn releases<'a>(
        &self,
        graph: &'a CompiledFrameGraph,
    ) -> GraphTextureReleaseSchedule<'a> {
        self.release.as_ref().map_or(
            GraphTextureReleaseSchedule::Direct(graph),
            |(offsets, ids)| GraphTextureReleaseSchedule::Memoized {
                offsets: Arc::clone(offsets),
                ids: Arc::clone(ids),
            },
        )
    }
    pub(crate) fn fallback_peak(
        &self,
        graph: &CompiledFrameGraph,
        release_at: impl FnMut(&GraphTexturePlan, GraphPassId) -> GraphPassId,
    ) -> Result<u64, EffectResourceError> {
        // Preserve the reference estimator's empty-execution semantics.
        if graph.passes.is_empty() {
            return Ok(0);
        }
        self.fallback
            .get_or_init(|| PreparedFallbackLifetimes::new(graph))
            .as_ref()
            .map_err(|e| *e)?
            .estimate(graph, release_at)
    }
    pub(crate) fn incremental_admission(
        &self,
        graph: &CompiledFrameGraph,
        base: impl FnMut(&GraphTexturePlan, GraphPassId) -> GraphPassId,
        extended: impl FnMut(&GraphTexturePlan, GraphPassId) -> Option<GraphPassId>,
    ) -> Result<IncrementalAdmissionEnvelope, EffectResourceError> {
        let lifetimes = self
            .fallback
            .get_or_init(|| PreparedFallbackLifetimes::new(graph))
            .as_ref()
            .map_err(|e| *e)?;
        IncrementalAdmissionEnvelope::new(lifetimes, graph, base, extended)
    }

    pub(crate) fn sharing_topology(&self, graph: &CompiledFrameGraph) -> (&SharingTopology, bool) {
        let hit = self.sharing.get().is_some();
        (
            self.sharing.get_or_init(|| SharingTopology::new(graph)),
            hit,
        )
    }

    pub(super) fn churn_topology(
        &self,
        graph: &CompiledFrameGraph,
    ) -> Option<&admission_churn::ChurnTopology> {
        self.churn
            .get_or_init(|| admission_churn::ChurnTopology::new(graph))
            .as_ref()
    }

    pub(crate) fn scalar_formats(
        &self,
        build: impl FnOnce() -> FxHashSet<GraphTextureId>,
    ) -> &FxHashSet<GraphTextureId> {
        self.scalar_formats.get_or_init(build)
    }
}
#[derive(Default)]
pub(super) struct PhysicalResourceMemo {
    entries: VecDeque<Arc<PhysicalResourcePlan>>,
}
impl PhysicalResourceMemo {
    pub(super) fn get(
        &mut self,
        g: &CompiledFrameGraph,
    ) -> (Option<Arc<PhysicalResourcePlan>>, bool) {
        let items =
            g.passes
                .iter()
                .fold(g.passes.len().saturating_add(g.textures.len()), |n, p| {
                    n.saturating_add(p.inputs.len())
                        .saturating_add(p.checkpoint_dependencies.len())
                });
        if items > MAX_ITEMS {
            return (None, false);
        }
        if let Some(i) = self.entries.iter().position(|p| p.matches(g)) {
            let p = self.entries.remove(i).unwrap();
            self.entries.push_front(Arc::clone(&p));
            return (Some(p), true);
        }
        let p = Arc::new(PhysicalResourcePlan::new(g));
        if self.entries.len() == CAPACITY {
            self.entries.pop_back();
        }
        self.entries.push_front(Arc::clone(&p));
        (Some(p), false)
    }
}

type Chain = smallvec::SmallVec<[usize; 16]>;

/// One shared implementation of the P15 structural proof. The memoized
/// path stores successful spans; the ordinary path proves on demand.
pub(crate) struct ChainStructure {
    consumers: HashMap<GraphTextureId, (usize, bool)>,
    pinned: FxHashSet<GraphPassId>,
    expiry: HashMap<GraphPassId, (GraphTextureId, bool)>,
}
impl ChainStructure {
    pub(crate) fn new(graph: &CompiledFrameGraph) -> Self {
        let mut result = Self {
            consumers: HashMap::default(),
            pinned: FxHashSet::default(),
            expiry: HashMap::default(),
        };
        for (i, p) in graph.passes.iter().enumerate() {
            for &id in &p.inputs {
                result
                    .consumers
                    .entry(id)
                    .and_modify(|e| e.1 = false)
                    .or_insert((i, true));
            }
            result
                .pinned
                .extend(p.checkpoint_dependencies.iter().copied());
        }
        for t in &graph.textures {
            if let Some(last) = t.last_use {
                result
                    .expiry
                    .entry(last)
                    .and_modify(|e| e.1 = false)
                    .or_insert((t.id, true));
            }
        }
        result
    }
    pub(crate) fn prove(&self, graph: &CompiledFrameGraph, start: usize) -> Option<Chain> {
        let root = graph.passes.get(start)?;
        if root.kind != RenderPassKind::SurfaceCapture || !root.inputs.is_empty() {
            return None;
        }
        let mut chain = Chain::new();
        for i in start..graph.passes.len() {
            let p = &graph.passes[i];
            if i != start
                && !matches!(
                    p.kind,
                    RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
                )
            {
                break;
            }
            if p.instance != root.instance
                || self.pinned.contains(&p.id)
                || !p.checkpoint_dependencies.is_empty()
                || chain.len() >= 16
            {
                return None;
            }
            let out = p.output?;
            let &(next, unique) = self.consumers.get(&out)?;
            if !unique || next != i + 1 || graph.passes.get(next)?.inputs.as_slice() != [out] {
                return None;
            }
            if i == start {
                if self.expiry.contains_key(&p.id) {
                    return None;
                }
            } else {
                let input = graph.passes[i - 1].output?;
                if p.inputs.as_slice() != [input] || self.expiry.get(&p.id) != Some(&(input, true))
                {
                    return None;
                }
            }
            if find_graph_texture(graph, out)?.last_use != Some(graph.passes[next].id) {
                return None;
            }
            chain.push(i);
        }
        let next = graph.passes.get(start + chain.len())?;
        if chain.len() < 3
            || !matches!(
                next.kind,
                RenderPassKind::Composite | RenderPassKind::Fragment
            )
            || next.instance != root.instance
        {
            return None;
        }
        Some(chain)
    }
}

/// Static graph-only evidence. No scene identity, damage, retained output,
/// selected-pass mask or admission decision is allowed into this cache.
pub(crate) struct SharingTopology {
    positions: HashMap<GraphPassId, usize>,
    producers: HashMap<GraphTextureId, usize>,
    terminal_inputs: FxHashSet<GraphTextureId>,
    capture_positions: Vec<usize>,
    first_downsample: HashMap<EffectInstanceId, GraphPassId>,
    chains: HashMap<usize, Chain>,
}
impl SharingTopology {
    fn new(graph: &CompiledFrameGraph) -> Self {
        let mut result = Self {
            positions: HashMap::default(),
            producers: HashMap::default(),
            terminal_inputs: FxHashSet::default(),
            capture_positions: Vec::new(),
            first_downsample: HashMap::default(),
            chains: HashMap::default(),
        };
        for (i, p) in graph.passes.iter().enumerate() {
            result.positions.entry(p.id).or_insert(i);
            if matches!(
                p.kind,
                RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
            ) && p.checkpoint_dependencies.is_empty()
            {
                result.capture_positions.push(i);
            }
            if let Some(out) = p.output {
                result.producers.entry(out).or_insert(i);
            }
            if p.kind == RenderPassKind::DualKawaseDownsample {
                result.first_downsample.entry(p.instance).or_insert(p.id);
            }
            if matches!(
                p.kind,
                RenderPassKind::Composite | RenderPassKind::OutputPostProcess
            ) {
                result.terminal_inputs.extend(p.inputs.iter().copied());
            }
        }
        let structure = ChainStructure::new(graph);
        for (i, p) in graph.passes.iter().enumerate() {
            if p.kind == RenderPassKind::SurfaceCapture
                && let Some(chain) = structure.prove(graph, i)
            {
                result.chains.insert(i, chain);
            }
        }
        result
    }
    pub(crate) fn capture_positions(&self) -> &[usize] {
        &self.capture_positions
    }
    pub(crate) fn position(&self, id: GraphPassId) -> Option<usize> {
        self.positions.get(&id).copied()
    }
    pub(crate) fn producer(&self, id: GraphTextureId) -> Option<usize> {
        self.producers.get(&id).copied()
    }
    pub(crate) fn terminal_input(&self, id: GraphTextureId) -> bool {
        self.terminal_inputs.contains(&id)
    }
    pub(crate) fn first_downsample(&self, instance: EffectInstanceId) -> Option<GraphPassId> {
        self.first_downsample.get(&instance).copied()
    }
    pub(crate) fn chain(&self, start: usize) -> Option<&Chain> {
        self.chains.get(&start)
    }
}
