//! Bounded counterfactual LRU residency forecast. Metadata only, no GL.
use super::*;
use oblivion_one::effects::GraphPassId;
use rustc_hash::FxHashSet;

mod incremental;
pub(super) use incremental::ChurnTopology;

const MAX_ITEMS: usize = 256;
const MAX_RESIDENT: usize = 128;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct AdmissionChurn {
    pub allocations: u64,
    pub evictions: u64,
    pub evicted_bytes: u64,
    pub recreation_host_ns: u64,
}
impl AdmissionChurn {
    pub(crate) fn no_worse_than(self, base: Self) -> bool {
        self.allocations <= base.allocations
            && self.evictions <= base.evictions
            && self.evicted_bytes <= base.evicted_bytes
            && self.recreation_host_ns <= base.recreation_host_ns
    }
}

#[derive(Clone, Copy)]
struct Slot {
    key: EffectTextureKey,
    bytes: u64,
    id: u64,
    last: u64,
    busy: bool,
    purpose: EffectTexturePurpose,
    epoch: u64,
    recurring: bool,
}
struct Shadow<'a> {
    slots: Vec<Slot>,
    bytes: u64,
    budget: u64,
    clock: u64,
    next_id: u64,
    history: Option<&'a graph_eviction::RecreationHistory>,
    history_clock: u64,
    stats: AdmissionChurn,
    policy: Option<graph_eviction::GraphEvictionForecast>,
    policy_enabled: bool,
    epoch: u64,
    advance_epoch: bool,
}
impl<'a> Shadow<'a> {
    fn from_pool(pool: &'a EffectResourcePool) -> Option<Self> {
        if pool.textures.values().map(Vec::len).sum::<usize>() > MAX_RESIDENT {
            return None;
        }
        let mut slots = pool
            .textures
            .values()
            .flatten()
            .map(|t| Slot {
                key: t.key,
                bytes: t.bytes,
                id: t.id,
                last: t.last_used,
                busy: t.checked_out,
                purpose: t.purpose,
                epoch: t.scratch_epoch,
                recurring: t.scratch_reused_across_frames,
            })
            .collect::<Vec<_>>();
        // The real pool's per-key order is creation order.
        slots.sort_unstable_by_key(|s| s.id);
        Some(Self {
            slots,
            bytes: pool.current_bytes,
            budget: pool.budget_bytes,
            clock: pool.clock,
            next_id: pool.next_id,
            history: pool.recreation_history.as_deref(),
            history_clock: pool.clock,
            stats: Default::default(),
            policy: None,
            policy_enabled: false,
            epoch: pool.scratch_residency.epoch,
            advance_epoch: pool.scratch_residency.needs_activity_timestamp(),
        })
    }
    fn acquire(&mut self, key: EffectTextureKey) -> Option<u64> {
        self.clock = self.clock.checked_add(1)?;
        if self.policy_enabled && self.advance_epoch {
            self.advance_epoch = false;
            // Refuse rare wrap case instead of approximating reset semantics.
            self.epoch = self.epoch.checked_add(1)?;
        }

        if let Some(s) = self.slots.iter_mut().find(|s| s.key == key && !s.busy) {
            s.busy = true;
            s.last = self.clock;
            if self.policy_enabled {
                s.recurring = s.purpose == EffectTexturePurpose::Scratch
                    && s.epoch != 0
                    && s.epoch <= self.epoch
                    && (s.recurring || s.epoch < self.epoch);
                s.purpose = EffectTexturePurpose::Scratch;
                s.epoch = self.epoch;
            }
            return Some(s.id);
        }
        let bytes = key.estimated_bytes().ok()?;
        if self.policy_enabled && self.bytes.checked_add(bytes)? > self.budget {
            let mut candidates =
                smallvec::SmallVec::<[graph_eviction::EvictionCandidate; 8]>::new();
            for s in self.slots.iter().filter(|s| !s.busy) {
                let protected = s.purpose == EffectTexturePurpose::Scratch
                    && self.epoch != 0
                    && s.epoch >= self.epoch.saturating_sub(1).max(1)
                    && s.epoch <= self.epoch;
                let tier = match (s.purpose, protected) {
                    (EffectTexturePurpose::Scratch, false) => 0,
                    (EffectTexturePurpose::Scratch, true) => 2,
                    _ => 1,
                };
                let next = self.policy.as_ref().map_or(0, |f| f.next_use(s.key));
                let loss = self
                    .policy
                    .as_ref()
                    .filter(|f| f.cost_aware)
                    .map_or(0, |f| {
                        f.loss_for(
                            s.key,
                            s.bytes,
                            s.recurring,
                            self.history,
                            self.clock,
                            protected,
                        )
                    });
                candidates.push((
                    std::cmp::Reverse(next),
                    tier,
                    s.last,
                    s.id,
                    s.bytes,
                    protected,
                    loss,
                    false,
                ));
            }
            let (count, projected) = graph_eviction::select_victims(
                &mut candidates,
                self.bytes,
                self.budget,
                bytes,
                self.policy.as_ref().is_some_and(|f| f.cost_aware),
            );
            for c in &candidates[..count] {
                self.stats.evictions += 1;
                self.stats.evicted_bytes = self.stats.evicted_bytes.checked_add(c.4)?;
                self.slots.retain(|s| s.id != c.3);
            }
            self.bytes = projected;
            if self.bytes.checked_add(bytes)? > self.budget {
                return None;
            }
        }
        while self.bytes.checked_add(bytes)? > self.budget {
            let index = self
                .slots
                .iter()
                .enumerate()
                .filter(|(_, s)| !s.busy)
                .min_by_key(|(_, s)| (s.last, s.id))?
                .0;
            let victim = self.slots.remove(index);
            self.bytes = self.bytes.checked_sub(victim.bytes)?;
            self.stats.evictions += 1;
            self.stats.evicted_bytes = self.stats.evicted_bytes.checked_add(victim.bytes)?;
        }
        if self.slots.len() >= MAX_RESIDENT {
            return None;
        }
        let id = self.next_id;
        self.next_id = id.checked_add(1)?;
        self.slots.push(Slot {
            key,
            bytes,
            id,
            last: self.clock,
            busy: true,
            purpose: EffectTexturePurpose::Scratch,
            epoch: self.epoch,
            recurring: false,
        });
        self.bytes = self.bytes.checked_add(bytes)?;
        self.stats.allocations += 1;
        let prior = 4000u64.saturating_add(bytes / 16);
        let cost = self
            .history
            .map_or(prior, |h| h.estimate(key, bytes, self.history_clock));
        self.stats.recreation_host_ns = self.stats.recreation_host_ns.checked_add(cost)?;
        Some(id)
    }
    fn release(&mut self, id: u64) -> Option<()> {
        let s = self.slots.iter_mut().find(|s| s.id == id && s.busy)?;
        s.busy = false;
        s.last = self.clock;
        Some(())
    }
}

pub(super) fn forecast(
    pool: &EffectResourcePool,
    graph: &CompiledFrameGraph,
    skipped: &FxHashSet<GraphPassId>,
    aliases: &FxHashSet<GraphTextureId>,
    retire: impl FnMut(&GraphTexturePlan, GraphPassId) -> GraphPassId,
) -> Option<AdmissionChurn> {
    forecast_impl(pool, graph, skipped, aliases, retire, None)
}

pub(super) fn forecast_policy(
    pool: &EffectResourcePool,
    graph: &CompiledFrameGraph,
    skipped: &FxHashSet<GraphPassId>,
    aliases: &FxHashSet<GraphTextureId>,
    cost_aware: bool,
    retire: impl FnMut(&GraphTexturePlan, GraphPassId) -> GraphPassId,
) -> Option<AdmissionChurn> {
    // P20's completed-first reuse is not modeled. Refuse rather than
    // supply a misleading counterfactual to the admission guard.
    if pool.gpu_residency.as_ref().is_some_and(|r| r.scope() != 0)
        || pool.graph_eviction_forecast.is_some()
    {
        return None;
    }
    forecast_impl(pool, graph, skipped, aliases, retire, Some(cost_aware))
}

fn forecast_impl(
    pool: &EffectResourcePool,
    graph: &CompiledFrameGraph,
    skipped: &FxHashSet<GraphPassId>,
    aliases: &FxHashSet<GraphTextureId>,
    mut retire: impl FnMut(&GraphTexturePlan, GraphPassId) -> GraphPassId,
    policy: Option<bool>,
) -> Option<AdmissionChurn> {
    let items = graph.passes.iter().fold(
        graph.passes.len().saturating_add(graph.textures.len()),
        |n, p| n.saturating_add(p.inputs.len()),
    );
    if items > MAX_ITEMS || graph.passes.is_empty() {
        return None;
    }
    let mut shadow = Shadow::from_pool(pool)?;
    if let Some(cost_aware) = policy {
        shadow.policy_enabled = true;
        let selected = graph.passes.iter().map(|p| p.id).collect::<Vec<_>>();
        shadow.policy = graph_eviction::GraphEvictionForecast::prepare(
            graph,
            &selected,
            &HashMap::default(),
            pool.current_bytes,
            pool.budget_bytes,
            cost_aware,
            &FxHashSet::default(),
        );
    }

    let positions = graph
        .passes
        .iter()
        .enumerate()
        .map(|(i, p)| (p.id, i))
        .collect::<HashMap<_, _>>();
    if positions.len() != graph.passes.len() {
        return None;
    }
    let mut leases = HashMap::<GraphTextureId, (u64, usize)>::default();
    let mut seen = FxHashSet::default();
    for (i, pass) in graph.passes.iter().enumerate() {
        if skipped.contains(&pass.id) {
            continue;
        }
        if let Some(f) = shadow.policy.as_mut() {
            f.advance(i);
        }
        for id in pass.inputs.iter().copied().chain(pass.output) {
            let plan = find_graph_texture(graph, id)?;
            if plan.source == GraphTextureSource::Output || aliases.contains(&id) {
                continue;
            }
            if plan.source == GraphTextureSource::PrecomputedBackdrop {
                return None;
            }
            if let Some(&(_, end)) = leases.get(&id) {
                if end < i {
                    return None;
                }
                continue;
            }
            if !seen.insert(id) || plan.first_use != Some(pass.id) {
                return None;
            }
            let end = *positions.get(&retire(plan, plan.last_use?))?;
            if end < i {
                return None;
            }
            let slot = shadow.acquire(texture_key(plan))?;
            leases.insert(id, (slot, end));
        }
        // Stable logical texture order matches indexed release order.
        for t in &graph.textures {
            if leases.get(&t.id).is_some_and(|&(_, end)| end == i) {
                shadow.release(leases.remove(&t.id)?.0)?;
            }
        }
    }
    // Extended releases whose pass is skipped remain until cleanup. Reject
    // invalid unclosed schedules rather than inventing reuse opportunities.
    for (_, (slot, end)) in leases {
        if !skipped.contains(&graph.passes.get(end)?.id) {
            return None;
        }
        shadow.release(slot)?;
    }
    Some(shadow.stats)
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
    fn residency_aware_allocation_cost_shadow_reuses_and_never_evicts_busy() {
        let mut pool = EffectResourcePool::with_budget(32).unwrap();
        let a = pool.checkout(key(2)).unwrap();
        let b = pool.checkout(key(3)).unwrap();
        pool.return_texture(b.clone()).unwrap();
        let before = pool.current_bytes;
        let mut shadow = Shadow::from_pool(&pool).unwrap();
        let reused = shadow.acquire(key(3)).unwrap();
        assert_eq!(reused, b.id);
        shadow.release(reused).unwrap();
        let c = shadow.acquire(key(5)).unwrap();
        assert!(shadow.slots.iter().any(|s| s.id == a.id && s.busy));
        assert!(!shadow.slots.iter().any(|s| s.id == b.id));
        assert_eq!(shadow.stats.allocations, 1);
        assert_eq!(shadow.stats.evictions, 1);
        assert_eq!(shadow.stats.evicted_bytes, 12);
        assert_eq!(shadow.stats.recreation_host_ns, 4001);
        assert!(shadow.acquire(key(2)).is_none());
        shadow.release(c).unwrap();
        assert_eq!(pool.current_bytes, before);
        assert!(pool.contains_texture(b.id));
    }

    #[test]
    fn residency_aware_allocation_cost_uses_recent_host_history_and_comparable_metrics() {
        let mut pool = EffectResourcePool::with_budget(64).unwrap();
        let mut h = graph_eviction::RecreationHistory::default();
        for clock in 1..=4 {
            h.observe(key(4), 20000, clock);
        }
        pool.clock = 5;
        pool.recreation_history = Some(Box::new(h));
        let mut shadow = Shadow::from_pool(&pool).unwrap();
        shadow.acquire(key(4)).unwrap();
        assert_eq!(shadow.stats.recreation_host_ns, 20000);
        let base = shadow.stats;
        assert!(base.no_worse_than(base));
        assert!(
            !AdmissionChurn {
                evicted_bytes: 1,
                ..base
            }
            .no_worse_than(base)
        );
        assert!(
            !AdmissionChurn {
                recreation_host_ns: 20001,
                ..base
            }
            .no_worse_than(base)
        );
    }
}
