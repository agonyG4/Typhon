//! Memoized structural schedule and exact shared-prefix LRU shadow.
use super::*;
use smallvec::SmallVec;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Event {
    Acquire(usize),
    Release(usize),
}

pub(in crate::egl_renderer::effects::resources) struct ChurnTopology {
    positions: HashMap<GraphPassId, usize>,
    refs: Vec<SmallVec<[usize; 4]>>,
    keys: Vec<EffectTextureKey>,
}

impl ChurnTopology {
    pub(in crate::egl_renderer::effects::resources) fn new(
        graph: &CompiledFrameGraph,
    ) -> Option<Self> {
        let items = graph.passes.iter().fold(
            graph.passes.len().saturating_add(graph.textures.len()),
            |n, p| n.saturating_add(p.inputs.len()),
        );
        if items > MAX_ITEMS || graph.passes.is_empty() {
            return None;
        }
        let positions = graph
            .passes
            .iter()
            .enumerate()
            .map(|(i, p)| (p.id, i))
            .collect::<HashMap<_, _>>();
        let textures = graph
            .textures
            .iter()
            .enumerate()
            .map(|(i, t)| (t.id, i))
            .collect::<HashMap<_, _>>();
        if positions.len() != graph.passes.len() || textures.len() != graph.textures.len() {
            return None;
        }
        let mut refs = Vec::with_capacity(graph.passes.len());
        for p in &graph.passes {
            refs.push(
                p.inputs
                    .iter()
                    .copied()
                    .chain(p.output)
                    .map(|id| textures.get(&id).copied())
                    .collect::<Option<SmallVec<[usize; 4]>>>()?,
            );
        }
        Some(Self {
            positions,
            refs,
            keys: graph.textures.iter().map(texture_key).collect(),
        })
    }

    fn events(
        &self,
        graph: &CompiledFrameGraph,
        skipped: &FxHashSet<GraphPassId>,
        aliases: &FxHashSet<GraphTextureId>,
        mut retire: impl FnMut(&GraphTexturePlan, GraphPassId) -> GraphPassId,
    ) -> Option<Vec<Event>> {
        let mut ends = vec![None; graph.textures.len()];
        let mut releases = vec![SmallVec::<[usize; 4]>::new(); graph.passes.len()];
        let mut acquisitions = vec![SmallVec::<[usize; 4]>::new(); graph.passes.len()];
        for (i, p) in graph.passes.iter().enumerate() {
            if skipped.contains(&p.id) {
                continue;
            }
            for &index in &self.refs[i] {
                let t = &graph.textures[index];
                if t.source == GraphTextureSource::Output || aliases.contains(&t.id) {
                    continue;
                }
                if t.source == GraphTextureSource::PrecomputedBackdrop {
                    return None;
                }
                if let Some(end) = ends[index] {
                    if end < i {
                        return None;
                    }
                    continue;
                }
                if t.first_use != Some(p.id) {
                    return None;
                }
                let end = *self.positions.get(&retire(t, t.last_use?))?;
                if end < i {
                    return None;
                }
                ends[index] = Some(end);
                acquisitions[i].push(index);
                releases[end].push(index);
            }
        }
        let mut events = Vec::with_capacity(graph.textures.len() * 2);
        for (i, p) in graph.passes.iter().enumerate() {
            if skipped.contains(&p.id) {
                continue;
            }
            events.extend(acquisitions[i].iter().copied().map(Event::Acquire));
            // Preserve original texture order for equal retirement positions.
            releases[i].sort_unstable();
            events.extend(releases[i].iter().copied().map(Event::Release));
        }
        // P28 leaves these leases busy through the last executed pass.
        // Cleanup order cannot change any forecast metric.
        for (i, end) in ends.into_iter().enumerate() {
            if end.is_some_and(|e| skipped.contains(&graph.passes[e].id)) {
                events.push(Event::Release(i));
            }
        }
        Some(events)
    }

    pub(in crate::egl_renderer::effects::resources) fn pair(
        &self,
        pool: &EffectResourcePool,
        graph: &CompiledFrameGraph,
        base: (&FxHashSet<GraphPassId>, &FxHashSet<GraphTextureId>),
        alternative: Option<(&FxHashSet<GraphPassId>, &FxHashSet<GraphTextureId>)>,
        mut retire: impl FnMut(bool, &GraphTexturePlan, GraphPassId) -> GraphPassId,
    ) -> Option<(AdmissionChurn, AdmissionChurn, usize)> {
        let first = self.events(graph, base.0, base.1, |t, last| retire(false, t, last))?;
        let second = match alternative {
            Some((skip, alias)) => {
                Some(self.events(graph, skip, alias, |t, last| retire(true, t, last))?)
            }
            None => None,
        };
        let mut sim = IndexedShadow::new(pool, self.keys.len())?;
        let Some(second) = second else {
            sim.run(&first, &self.keys)?;
            return Some((sim.stats, sim.stats, first.len()));
        };
        let prefix = first
            .iter()
            .zip(&second)
            .take_while(|(a, b)| a == b)
            .count();
        sim.run(&first[..prefix], &self.keys)?;
        if prefix == first.len() && prefix == second.len() {
            return Some((sim.stats, sim.stats, prefix));
        }
        let mut branch = sim.clone();
        sim.run(&first[prefix..], &self.keys)?;
        branch.run(&second[prefix..], &self.keys)?;
        Some((sim.stats, branch.stats, prefix))
    }
}

#[derive(Clone)]
struct IndexedShadow<'a> {
    slots: Vec<Option<Slot>>,
    idle: HashMap<EffectTextureKey, u128>,
    idle_mask: u128,
    occupied: u128,
    bytes: u64,
    budget: u64,
    clock: u64,
    next_id: u64,
    history: Option<&'a graph_eviction::RecreationHistory>,
    history_clock: u64,
    leases: Vec<Option<usize>>,
    stats: AdmissionChurn,
}
fn indices(mut mask: u128) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let i = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        Some(i)
    })
}
impl<'a> IndexedShadow<'a> {
    fn new(pool: &'a EffectResourcePool, textures: usize) -> Option<Self> {
        if pool.textures.values().map(Vec::len).sum::<usize>() > MAX_RESIDENT {
            return None;
        }
        let mut result = Self {
            slots: Vec::new(),
            idle: HashMap::default(),
            idle_mask: 0,
            occupied: 0,
            bytes: pool.current_bytes,
            budget: pool.budget_bytes,
            clock: pool.clock,
            next_id: pool.next_id,
            history: pool.recreation_history.as_deref(),
            history_clock: pool.clock,
            leases: vec![None; textures],
            stats: Default::default(),
        };
        for t in pool.textures.values().flatten() {
            let i = result.slots.len();
            result.slots.push(Some(Slot {
                key: t.key,
                bytes: t.bytes,
                id: t.id,
                last: t.last_used,
                busy: t.checked_out,
                purpose: t.purpose,
                epoch: t.scratch_epoch,
                recurring: t.scratch_reused_across_frames,
            }));
            result.occupied |= 1u128 << i;
            if !t.checked_out {
                result.mark_idle(i, t.key);
            }
        }
        Some(result)
    }
    fn mark_idle(&mut self, i: usize, key: EffectTextureKey) {
        let bit = 1u128 << i;
        self.idle_mask |= bit;
        *self.idle.entry(key).or_default() |= bit;
    }
    fn remove_idle(&mut self, i: usize, key: EffectTextureKey) -> Option<()> {
        let bit = 1u128 << i;
        let entry = self.idle.get_mut(&key)?;
        if *entry & bit == 0 {
            return None;
        }
        *entry &= !bit;
        if *entry == 0 {
            self.idle.remove(&key);
        }
        self.idle_mask &= !bit;
        Some(())
    }
    fn acquire(&mut self, key: EffectTextureKey) -> Option<usize> {
        self.clock = self.clock.checked_add(1)?;
        if let Some(&mask) = self.idle.get(&key) {
            let i = indices(mask).min_by_key(|&i| self.slots[i].as_ref().unwrap().id)?;
            self.remove_idle(i, key)?;
            let s = self.slots[i].as_mut()?;
            s.busy = true;
            s.last = self.clock;
            return Some(i);
        }
        let bytes = key.estimated_bytes().ok()?;
        while self.bytes.checked_add(bytes)? > self.budget {
            let i = indices(self.idle_mask).min_by_key(|&i| {
                let s = self.slots[i].as_ref().unwrap();
                (s.last, s.id)
            })?;
            let victim = self.slots[i].take()?;
            self.remove_idle(i, victim.key)?;
            self.occupied &= !(1u128 << i);
            self.bytes = self.bytes.checked_sub(victim.bytes)?;
            self.stats.evictions += 1;
            self.stats.evicted_bytes = self.stats.evicted_bytes.checked_add(victim.bytes)?;
        }
        let i = (!self.occupied).trailing_zeros() as usize;
        if i >= MAX_RESIDENT {
            return None;
        }
        let id = self.next_id;
        self.next_id = id.checked_add(1)?;
        let slot = Some(Slot {
            key,
            bytes,
            id,
            last: self.clock,
            busy: true,
            purpose: EffectTexturePurpose::Scratch,
            epoch: 0,
            recurring: false,
        });
        if i == self.slots.len() {
            self.slots.push(slot);
        } else {
            self.slots[i] = slot;
        }
        self.occupied |= 1u128 << i;
        self.bytes = self.bytes.checked_add(bytes)?;
        self.stats.allocations += 1;
        let prior = 4000u64.saturating_add(bytes / 16);
        let cost = self
            .history
            .map_or(prior, |h| h.estimate(key, bytes, self.history_clock));
        self.stats.recreation_host_ns = self.stats.recreation_host_ns.checked_add(cost)?;
        Some(i)
    }
    fn run(&mut self, events: &[Event], keys: &[EffectTextureKey]) -> Option<()> {
        for &event in events {
            match event {
                Event::Acquire(t) => {
                    if self.leases[t].is_some() {
                        return None;
                    }
                    self.leases[t] = Some(self.acquire(keys[t])?);
                }
                Event::Release(t) => {
                    let i = self.leases[t].take()?;
                    let slot = self.slots[i].as_mut().filter(|s| s.busy)?;
                    slot.busy = false;
                    slot.last = self.clock;
                    let key = slot.key;
                    self.mark_idle(i, key);
                }
            }
        }
        Some(())
    }
}
