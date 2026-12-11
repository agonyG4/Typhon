//! Context-local immutable physical plan memo. No GPU leases or validity.
use super::*;
use oblivion_one::effects::{
    CompiledRenderPass, EffectColorConversion, EffectNodeKind, GraphPassId,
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
        self.fallback
            .get_or_init(|| PreparedFallbackLifetimes::new(graph))
            .as_ref()
            .map_err(|e| *e)?
            .estimate(graph, release_at)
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
        let items = g
            .passes
            .iter()
            .fold(g.passes.len().saturating_add(g.textures.len()), |n, p| {
                n.saturating_add(p.inputs.len())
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
