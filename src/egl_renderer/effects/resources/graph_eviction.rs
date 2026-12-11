//! Bounded frame-local allocation forecast. Hints only affect idle victim order.
use super::*;
use oblivion_one::effects::GraphPassId;
use rustc_hash::FxHashSet;
use smallvec::SmallVec;

const MAX_FORECAST_ITEMS: usize = 8192;

const MAX_COST_KEYS: usize = 64;
const MAX_COST_AGE: u64 = 4096;

/// Host allocation submission cost only. This is not a GPU stall estimate.
#[derive(Debug, Default)]
pub(super) struct RecreationHistory {
    samples: HashMap<EffectTextureKey, (u64, u32, u64)>,
}
impl RecreationHistory {
    pub(super) fn observe(&mut self, key: EffectTextureKey, ns: u64, clock: u64) {
        if ns == 0 || ns > 100_000_000 {
            return;
        }
        if !self.samples.contains_key(&key) && self.samples.len() >= MAX_COST_KEYS {
            if let Some(oldest) = self
                .samples
                .iter()
                .min_by_key(|(_, v)| v.2)
                .map(|(k, _)| *k)
            {
                self.samples.remove(&oldest);
            }
        }
        let entry = self.samples.entry(key).or_insert((ns, 0, clock));
        if clock < entry.2 {
            return;
        }
        if clock - entry.2 > MAX_COST_AGE {
            *entry = (ns, 0, clock);
        }
        entry.0 = (entry.0 * 7 + ns) / 8;
        entry.1 = entry.1.saturating_add(1);
        entry.2 = clock;
    }

    pub(super) fn estimate(&self, key: EffectTextureKey, bytes: u64, clock: u64) -> u64 {
        // Cold prior combines fixed object overhead and backing size.
        let prior = 4000u64.saturating_add(bytes / 16);
        self.samples
            .get(&key)
            .filter(|&&(_, n, last)| n >= 4 && clock >= last && clock - last <= MAX_COST_AGE)
            .map_or(prior, |&(ns, _, _)| {
                ns.clamp(prior / 4, prior.saturating_mul(16))
            })
    }
}

#[derive(Debug)]
pub(super) struct GraphEvictionForecast {
    positions: HashMap<EffectTextureKey, SmallVec<[usize; 4]>>,
    cursor: usize,
    pub(super) cost_aware: bool,
}

impl GraphEvictionForecast {
    pub(super) fn prepare(
        graph: &CompiledFrameGraph,
        selected: &[GraphPassId],
        bound: &HashMap<GraphTextureId, GraphTextureBinding>,
        resident: u64,
        budget: u64,
        cost_aware: bool,
        compact: &FxHashSet<GraphTextureId>,
    ) -> Option<Self> {
        // Cheap sufficient bound: when every logical texture could coexist
        // with the current pool, no ordinary graph checkout needs eviction.
        if graph.passes.len().saturating_add(graph.textures.len()) > MAX_FORECAST_ITEMS {
            return None;
        }
        let key_for = |t: &GraphTexturePlan| {
            if compact.contains(&t.id) {
                scalar_texture_key(t)
            } else {
                texture_key(t)
            }
        };
        let mut total = resident;
        for texture in &graph.textures {
            if matches!(
                texture.source,
                GraphTextureSource::Output | GraphTextureSource::PrecomputedBackdrop
            ) || bound.contains_key(&texture.id)
            {
                continue;
            }
            total = total.checked_add(key_for(texture).estimated_bytes().ok()?)?;
        }
        if total <= budget {
            return None;
        }
        let selected = selected.iter().copied().collect::<FxHashSet<_>>();
        let mut seen = FxHashSet::default();
        let mut positions = HashMap::<EffectTextureKey, SmallVec<[usize; 4]>>::default();
        let mut items = graph.passes.len().saturating_add(graph.textures.len());
        for (index, pass) in graph.passes.iter().enumerate() {
            if !selected.contains(&pass.id) {
                continue;
            }
            items = items.saturating_add(pass.inputs.len() + usize::from(pass.output.is_some()));
            if items > MAX_FORECAST_ITEMS {
                return None;
            }
            for id in pass.inputs.iter().copied().chain(pass.output) {
                if bound.contains_key(&id) || !seen.insert(id) {
                    continue;
                }
                let texture = find_graph_texture(graph, id)?;
                if matches!(
                    texture.source,
                    GraphTextureSource::Output | GraphTextureSource::PrecomputedBackdrop
                ) {
                    continue;
                }
                positions.entry(key_for(texture)).or_default().push(index);
            }
        }
        if positions.is_empty() {
            return None;
        }
        Some(Self {
            positions,
            cursor: 0,
            cost_aware,
        })
    }

    pub(super) fn advance(&mut self, position: usize) {
        self.cursor = position;
    }

    /// Cost of giving up reusable backing, in heuristic nanosecond units.
    /// A short horizon protects near requests; warm keys retain some value
    /// across graph boundaries. Never treats an idle texture as pinned.
    pub(super) fn loss(
        &self,
        texture: &PooledEffectTexture,
        history: Option<&RecreationHistory>,
        clock: u64,
        protected: bool,
    ) -> u64 {
        self.loss_for(
            texture.key,
            texture.bytes,
            texture.scratch_reused_across_frames,
            history,
            clock,
            protected,
        )
    }

    pub(super) fn loss_for(
        &self,
        key: EffectTextureKey,
        bytes: u64,
        recurring: bool,
        history: Option<&RecreationHistory>,
        clock: u64,
        protected: bool,
    ) -> u64 {
        let prior = 4000u64.saturating_add(bytes / 16);
        let cost = history.map_or(prior, |h| h.estimate(key, bytes, clock));
        let next = self.next_use(key);
        let weight = if next == usize::MAX {
            if protected || recurring { 2 } else { 1 }
        } else {
            16u64.saturating_sub((next.saturating_sub(self.cursor) as u64).min(12))
        };
        cost.saturating_mul(weight)
    }

    /// No predicted future acquisition is the least valuable class.
    /// Include same-pass requests (several textures may be checked out).
    pub(super) fn next_use(&self, key: EffectTextureKey) -> usize {
        let Some(positions) = self.positions.get(&key) else {
            return usize::MAX;
        };
        positions
            .get(positions.partition_point(|&p| p < self.cursor))
            .copied()
            .unwrap_or(usize::MAX)
    }
}

pub(super) type EvictionCandidate = (std::cmp::Reverse<usize>, u8, u64, u64, u64, bool, u64, bool);

/// Shared live/shadow batch selection. All callers supply idle candidates only.
pub(super) fn select_victims(
    candidates: &mut [EvictionCandidate],
    current_bytes: u64,
    budget_bytes: u64,
    requested_bytes: u64,
    cost_aware: bool,
) -> (usize, u64) {
    if cost_aware {
        // Greedy lost recreation value per byte freed. Exact integer
        // ratios avoid floating point and preserve a stable tie-break.
        candidates.sort_unstable_by(|a, b| {
            (u128::from(a.6) * u128::from(b.4))
                .cmp(&(u128::from(b.6) * u128::from(a.4)))
                .then_with(|| a.cmp(b))
        });
    } else {
        candidates.sort_unstable();
    }
    let mut projected = current_bytes;
    let mut count = 0;
    for &(_, _, _, _, bytes, _, _, _) in candidates.iter() {
        if projected.saturating_add(requested_bytes) <= budget_bytes {
            break;
        }
        projected = projected
            .checked_sub(bytes)
            .expect("idle bytes are included in pool accounting");
        count += 1;
    }
    if cost_aware && count > 1 {
        let needed = current_bytes
            .saturating_add(requested_bytes)
            .saturating_sub(budget_bytes);
        let prefix_loss = candidates[..count]
            .iter()
            .map(|c| u128::from(c.6))
            .sum::<u128>();
        // A single sufficient victim can avoid the fixed recreation
        // cost and overshoot of a greedy multi-texture batch.
        if let Some((i, _)) = candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| c.4 >= needed && u128::from(c.6) < prefix_loss)
            .min_by_key(|(_, c)| (c.6, c.4, c.0, c.1, c.2, c.3))
        {
            candidates.swap(0, i);
            count = 1;
            projected = current_bytes - candidates[0].4;
        }
    }
    (count, projected)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(w: u32) -> EffectTextureKey {
        EffectTextureKey::new(
            w,
            1,
            EffectTextureFormat::Rgba8,
            EffectTextureFilter::Linear,
            EffectWorkingSpace::OutputEncodedSrgb,
        )
    }
    #[test]
    fn graph_eviction_forecast_prefers_idle_without_future_use() {
        let mut pool = EffectResourcePool::with_budget(24).unwrap();
        let near = pool.checkout(key(2)).unwrap();
        let far = pool.checkout(key(3)).unwrap();
        pool.return_texture(near.clone()).unwrap();
        pool.return_texture(far.clone()).unwrap();
        let mut positions = HashMap::default();
        positions.insert(key(2), smallvec::smallvec![1]);
        positions.insert(key(3), smallvec::smallvec![8]);
        pool.graph_eviction_forecast = Some(GraphEvictionForecast {
            positions,
            cursor: 0,
            cost_aware: false,
        });
        let active = pool.checkout(key(1)).unwrap();
        let replacement = pool.checkout(key(2 + 2)).unwrap();
        assert!(pool.contains_texture(active.id));
        assert!(pool.contains_texture(replacement.id));
        // Request requires both idle victims (16+4 active > remaining budget
        // after evicting only 12). Far future must retire first.
        assert_eq!(pool.evicted_texture_ids(), vec![far.id, near.id]);
        assert_eq!(pool.current_bytes(), 20);
    }
    #[test]
    fn cost_aware_eviction_history_is_bounded_and_requires_recent_samples() {
        let mut h = RecreationHistory::default();
        let k = key(100);
        let prior = h.estimate(k, 400, 0);
        for clock in 1..4 {
            h.observe(k, 20_000, clock);
        }
        assert_eq!(h.estimate(k, 400, 4), prior);
        h.observe(k, 20_000, 4);
        assert_eq!(h.estimate(k, 400, 5), 20_000);
        assert_eq!(h.estimate(k, 400, 4101), prior);
        for i in 1..100 {
            h.observe(key(i), 1000, 4101 + i as u64);
        }
        assert_eq!(h.samples.len(), MAX_COST_KEYS);
    }

    #[test]
    fn cost_aware_eviction_chooses_one_sufficient_victim_without_touching_active() {
        let mut pool = EffectResourcePool::with_budget(64).unwrap();
        let a = pool.checkout(key(2)).unwrap();
        let b = pool.checkout(key(3)).unwrap();
        let large = pool.checkout(key(7)).unwrap();
        let active = pool.checkout(key(4)).unwrap();
        for t in [&a, &b, &large] {
            pool.return_texture(t.clone()).unwrap();
        }
        pool.graph_eviction_forecast = Some(GraphEvictionForecast {
            positions: HashMap::default(),
            cursor: 0,
            cost_aware: true,
        });
        let replacement = pool.checkout(key(5)).unwrap();
        assert_eq!(pool.evicted_texture_ids(), [large.id]);
        assert!(
            pool.contains_texture(a.id)
                && pool.contains_texture(b.id)
                && pool.contains_texture(active.id)
        );
        assert!(pool.contains_texture(replacement.id));
        assert!(pool.current_bytes() <= pool.budget_bytes());
    }

    #[test]
    fn graph_eviction_forecast_preserves_soon_needed_key_and_hard_limit() {
        let mut pool = EffectResourcePool::with_budget(20).unwrap();
        let near = pool.checkout(key(2)).unwrap();
        let dead = pool.checkout(key(3)).unwrap();
        pool.return_texture(near.clone()).unwrap();
        pool.return_texture(dead.clone()).unwrap();
        let mut positions = HashMap::default();
        positions.insert(key(2), smallvec::smallvec![2, 7]);
        pool.graph_eviction_forecast = Some(GraphEvictionForecast {
            positions,
            cursor: 0,
            cost_aware: false,
        });
        let replacement = pool.checkout(key(1)).unwrap();
        assert_eq!(pool.evicted_texture_ids(), vec![dead.id]);
        let reused = pool.checkout(key(2)).unwrap();
        assert_eq!(reused.id, near.id);
        assert!(pool.current_bytes() <= pool.budget_bytes());
        assert!(pool.contains_texture(replacement.id));
        pool.graph_eviction_forecast.as_mut().unwrap().advance(3);
        assert_eq!(
            pool.graph_eviction_forecast
                .as_ref()
                .unwrap()
                .next_use(key(2)),
            7
        );
        pool.graph_eviction_forecast.as_mut().unwrap().advance(8);
        assert_eq!(
            pool.graph_eviction_forecast
                .as_ref()
                .unwrap()
                .next_use(key(2)),
            usize::MAX
        );
    }
}
