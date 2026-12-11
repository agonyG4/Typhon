//! Frame-local exact fallback envelope with transactional lifetime extensions.
//! Prefix sums of inclusive lifetime deltas represent live allocation bytes.
use super::*;
use oblivion_one::effects::GraphPassId;

const MAX_ITEMS: usize = 8192;

#[derive(Clone, Copy, Default)]
struct Node {
    sum: i128,
    peak: i128,
}
impl Node {
    fn leaf(delta: i128) -> Self {
        Self {
            sum: delta,
            peak: delta.max(0),
        }
    }
    fn join(left: Self, right: Self) -> Self {
        Self {
            sum: left.sum + right.sum,
            peak: left.peak.max(left.sum + right.peak),
        }
    }
}

#[derive(Clone, Copy)]
struct Extension {
    start: usize,
    end: usize,
    bytes: i128,
    applied: bool,
}

/// All arithmetic is exact: at most MAX_ITEMS textures, each at most
/// u64::MAX bytes. Even temporary point updates are far below i128 limits.
pub(crate) struct IncrementalAdmissionEnvelope {
    tree: Vec<Node>,
    leaves: usize,
    extensions: HashMap<GraphTextureId, Extension>,
}
impl IncrementalAdmissionEnvelope {
    pub(super) fn new(
        prepared: &PreparedFallbackLifetimes,
        graph: &CompiledFrameGraph,
        mut base: impl FnMut(&GraphTexturePlan, GraphPassId) -> GraphPassId,
        mut extended: impl FnMut(&GraphTexturePlan, GraphPassId) -> Option<GraphPassId>,
    ) -> Result<Self, EffectResourceError> {
        let invalid = EffectResourceError::InvalidGraphLifetime;
        if graph.passes.is_empty()
            || graph.passes.len().saturating_add(graph.textures.len()) > MAX_ITEMS
            || prepared.intervals.len() != graph.textures.len()
        {
            return Err(invalid);
        }
        let leaves = (graph.passes.len() + 1).next_power_of_two();
        let mut tree = vec![Node::default(); 2 * leaves];
        let mut extensions = HashMap::default();
        for (texture, interval) in graph.textures.iter().zip(&prepared.intervals) {
            let Some((start, original_end, bytes)) = *interval else {
                continue;
            };
            let last = texture.last_use.ok_or(invalid)?;
            let base_end = *prepared
                .positions
                .get(&base(texture, last))
                .ok_or(invalid)?;
            if base_end < original_end {
                return Err(invalid);
            }
            tree[leaves + start].sum += bytes;
            tree[leaves + base_end + 1].sum -= bytes;
            if let Some(end) = extended(texture, last) {
                let end = *prepared.positions.get(&end).ok_or(invalid)?;
                if end < base_end {
                    return Err(invalid);
                }
                extensions.insert(
                    texture.id,
                    Extension {
                        start: base_end + 1,
                        end: end + 1,
                        bytes,
                        applied: false,
                    },
                );
            }
        }
        // A valid lifetime envelope is nonnegative and balanced at cleanup.
        let mut live = 0i128;
        for node in &mut tree[leaves..] {
            live += node.sum;
            if live < 0 {
                return Err(invalid);
            }
            *node = Node::leaf(node.sum);
        }
        if live != 0 {
            return Err(invalid);
        }
        for i in (1..leaves).rev() {
            tree[i] = Node::join(tree[2 * i], tree[2 * i + 1]);
        }
        Ok(Self {
            tree,
            leaves,
            extensions,
        })
    }

    fn change(&mut self, index: usize, delta: i128) {
        let mut i = self.leaves + index;
        self.tree[i] = Node::leaf(self.tree[i].sum + delta);
        while i > 1 {
            i /= 2;
            self.tree[i] = Node::join(self.tree[2 * i], self.tree[2 * i + 1]);
        }
    }

    fn apply(&mut self, ext: Extension, sign: i128) {
        if ext.start != ext.end && ext.bytes != 0 {
            let delta = ext.bytes * sign;
            self.change(ext.start, delta);
            self.change(ext.end, -delta);
        }
    }

    pub(crate) fn peak(&self) -> Option<u64> {
        u64::try_from(self.tree[1].peak).ok()
    }

    /// Exact extra live byte-pass exposure in the conservative fallback
    /// envelope. This is a residency proxy, not a driver allocation count.
    pub(crate) fn exposure(&self) -> u128 {
        self.extensions
            .values()
            .filter(|e| e.applied)
            .map(|e| e.bytes as u128 * (e.end - e.start) as u128)
            .sum()
    }

    /// Commit exactly one disjoint group if it fits; otherwise undo all
    /// of its updates. Unknown, duplicate or already applied IDs fail closed.
    pub(crate) fn try_group(&mut self, ids: &[GraphTextureId], available: u64) -> Option<u64> {
        let mut applied = 0;
        for id in ids {
            let Some(ext) = self.extensions.get_mut(id).filter(|e| !e.applied) else {
                break;
            };
            ext.applied = true;
            let ext = *ext;
            self.apply(ext, 1);
            applied += 1;
        }
        if applied == ids.len()
            && let Some(peak) = self.peak().filter(|&p| p <= available)
        {
            return Some(peak);
        }
        for id in ids[..applied].iter().rev() {
            let ext = self.extensions.get_mut(id).expect("applied extension");
            ext.applied = false;
            let ext = *ext;
            self.apply(ext, -1);
        }
        None
    }
}
