//! Persistent structural metadata, independent of frame damage and sampling.
//! The owned graph API permits mutation, so identity is proven by exact,
//! ordered structural comparison, never by a graph pointer or hash alone.
use std::{
    cell::{OnceCell, RefCell},
    collections::VecDeque,
    rc::Rc,
};

use super::*;

type RegionalProgram =
    Result<super::super::render_graph_demand::RegionalTopology, EffectDemandRegionalFallbackReason>;

pub(crate) struct PreparedGraphTopology {
    pub(crate) metadata: GraphMetadataIndex,
    preflight: OnceCell<Option<GraphExecutionMetadataIssue>>,
    producers: OnceCell<Vec<TextureProducer>>,
    legacy_final_passes: OnceCell<smallvec::SmallVec<[Option<usize>; 16]>>,
    regional_program: OnceCell<RegionalProgram>,
}

impl PreparedGraphTopology {
    pub(super) fn new(graph: &CompiledFrameGraph) -> Self {
        Self {
            metadata: GraphMetadataIndex::new(graph),
            preflight: OnceCell::new(),
            producers: OnceCell::new(),
            legacy_final_passes: OnceCell::new(),
            regional_program: OnceCell::new(),
        }
    }

    pub(crate) fn preflight(
        &self,
        graph: &CompiledFrameGraph,
    ) -> Option<GraphExecutionMetadataIssue> {
        *self
            .preflight
            .get_or_init(|| graph_execution_metadata_issue_indexed(graph, &self.metadata))
    }

    pub(crate) fn producers(&self, graph: &CompiledFrameGraph) -> &[TextureProducer] {
        self.producers.get_or_init(|| texture_producers(graph))
    }

    pub(super) fn legacy_final_passes(&self, graph: &CompiledFrameGraph) -> &[Option<usize>] {
        self.legacy_final_passes.get_or_init(|| {
            let mut result = smallvec::SmallVec::from_elem(None, graph.instances.len());
            for (position, pass) in graph.passes.iter().enumerate() {
                if matches!(
                    pass.kind,
                    RenderPassKind::Composite | RenderPassKind::OutputPostProcess
                ) && let Some(instance) = self.metadata.instances.first(pass.instance)
                {
                    // Preserve the legacy last-final-pass behavior.
                    result[instance] = Some(position);
                }
            }
            result
        })
    }

    pub(crate) fn regional_topology(
        &self,
        graph: &CompiledFrameGraph,
    ) -> Result<
        &super::super::render_graph_demand::RegionalTopology,
        EffectDemandRegionalFallbackReason,
    > {
        self.regional_program
            .get_or_init(|| {
                if self.preflight(graph).is_some() {
                    return Err(EffectDemandRegionalFallbackReason::GraphMetadataIncomplete);
                }
                super::super::render_graph_demand::prepare_regional_graph(
                    graph,
                    &self.metadata,
                    self.producers(graph),
                )
            })
            .as_ref()
            .map_err(|reason| *reason)
    }
}

struct InstanceKey {
    id: EffectInstanceId,
    dependency_count: usize,
}

struct PassKey {
    id: GraphPassId,
    kind: RenderPassKind,
    instance: EffectInstanceId,
    output: Option<GraphTextureId>,
    input_count: usize,
    checkpoint_count: usize,
}

/// Exactly the structural fields read by GraphMetadataIndex, texture_producers,
/// graph_execution_metadata_issue_indexed and prepare_regional_graph.
/// If any of these consumers starts reading another field, it must be added
/// here. Regions, domains, stages and parameters are deliberately not cached:
/// execution continues to read them from the current frame.
struct GraphTopologyKey {
    instances: Vec<InstanceKey>,
    passes: Vec<PassKey>,
    textures: Vec<(GraphTextureId, GraphTextureSource)>,
    instance_edges: Vec<EffectInstanceId>,
    texture_edges: Vec<GraphTextureId>,
    checkpoint_edges: Vec<GraphPassId>,
}

impl GraphTopologyKey {
    fn new(graph: &CompiledFrameGraph) -> Self {
        Self {
            instances: graph
                .instances
                .iter()
                .map(|instance| InstanceKey {
                    id: instance.id,
                    dependency_count: instance.dependencies.len(),
                })
                .collect(),
            passes: graph
                .passes
                .iter()
                .map(|pass| PassKey {
                    id: pass.id,
                    kind: pass.kind,
                    instance: pass.instance,
                    output: pass.output,
                    input_count: pass.inputs.len(),
                    checkpoint_count: pass.checkpoint_dependencies.len(),
                })
                .collect(),
            textures: graph
                .textures
                .iter()
                .map(|texture| (texture.id, texture.source))
                .collect(),
            instance_edges: graph
                .instances
                .iter()
                .flat_map(|instance| instance.dependencies.iter().copied())
                .collect(),
            texture_edges: graph
                .passes
                .iter()
                .flat_map(|pass| pass.inputs.iter().copied())
                .collect(),
            checkpoint_edges: graph
                .passes
                .iter()
                .flat_map(|pass| pass.checkpoint_dependencies.iter().copied())
                .collect(),
        }
    }

    fn matches(&self, graph: &CompiledFrameGraph) -> bool {
        if self.instances.len() != graph.instances.len()
            || self.passes.len() != graph.passes.len()
            || self.textures.len() != graph.textures.len()
        {
            return false;
        }
        let mut instance_edges = self.instance_edges.as_slice();
        for (key, instance) in self.instances.iter().zip(&graph.instances) {
            if key.id != instance.id || key.dependency_count != instance.dependencies.len() {
                return false;
            }
            let Some((edges, remaining)) = instance_edges.split_at_checked(key.dependency_count)
            else {
                return false;
            };
            if edges != instance.dependencies.as_slice() {
                return false;
            }
            instance_edges = remaining;
        }
        let mut texture_edges = self.texture_edges.as_slice();
        let mut checkpoint_edges = self.checkpoint_edges.as_slice();
        for (key, pass) in self.passes.iter().zip(&graph.passes) {
            if key.id != pass.id
                || key.kind != pass.kind
                || key.instance != pass.instance
                || key.output != pass.output
                || key.input_count != pass.inputs.len()
                || key.checkpoint_count != pass.checkpoint_dependencies.len()
            {
                return false;
            }
            let Some((inputs, remaining_inputs)) = texture_edges.split_at_checked(key.input_count)
            else {
                return false;
            };
            let Some((checkpoints, remaining_checkpoints)) =
                checkpoint_edges.split_at_checked(key.checkpoint_count)
            else {
                return false;
            };
            if inputs != pass.inputs.as_slice()
                || checkpoints != pass.checkpoint_dependencies.as_slice()
            {
                return false;
            }
            texture_edges = remaining_inputs;
            checkpoint_edges = remaining_checkpoints;
        }
        instance_edges.is_empty()
            && texture_edges.is_empty()
            && checkpoint_edges.is_empty()
            && self
                .textures
                .iter()
                .zip(&graph.textures)
                .all(|(key, texture)| *key == (texture.id, texture.source))
    }
}

const TOPOLOGY_CACHE_ENTRIES: usize = 3;
// Bound retained edge memory independently of the compiler's node limits.
// Oversized graphs still use the same planner but are not retained.
const TOPOLOGY_CACHE_MAX_EDGES: usize = 65_536;

#[derive(Default)]
pub(super) struct TopologyMemo {
    entries: VecDeque<(GraphTopologyKey, Rc<PreparedGraphTopology>)>,
}

impl TopologyMemo {
    pub(super) fn get(&mut self, graph: &CompiledFrameGraph) -> Rc<PreparedGraphTopology> {
        if let Some(position) = self.entries.iter().position(|(key, _)| key.matches(graph)) {
            if position != 0 {
                let entry = self
                    .entries
                    .remove(position)
                    .expect("matched topology entry");
                self.entries.push_front(entry);
            }
            return Rc::clone(&self.entries[0].1);
        }
        let prepared = Rc::new(PreparedGraphTopology::new(graph));
        if cacheable(graph) {
            if self.entries.len() == TOPOLOGY_CACHE_ENTRIES {
                self.entries.pop_back();
            }
            self.entries
                .push_front((GraphTopologyKey::new(graph), Rc::clone(&prepared)));
        }
        prepared
    }
}

fn cacheable(graph: &CompiledFrameGraph) -> bool {
    graph.passes.len() <= MAX_GRAPH_PASSES
        && graph.textures.len() <= MAX_GRAPH_TEXTURES
        && graph.instances.len() <= MAX_GRAPH_PASSES
        && graph
            .instances
            .iter()
            .map(|instance| instance.dependencies.len())
            .chain(graph.passes.iter().map(|pass| {
                pass.inputs
                    .len()
                    .saturating_add(pass.checkpoint_dependencies.len())
            }))
            .fold(0usize, usize::saturating_add)
            <= TOPOLOGY_CACHE_MAX_EDGES
}

thread_local! {
    static TOPOLOGY_MEMO: RefCell<TopologyMemo> = RefCell::new(TopologyMemo::default());
}

pub(super) fn cached_graph_topology(graph: &CompiledFrameGraph) -> Rc<PreparedGraphTopology> {
    TOPOLOGY_MEMO.with(|memo| memo.borrow_mut().get(graph))
}
