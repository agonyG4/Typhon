//! Advisory completion-aware reuse. Never changes lease validity or budget.
use super::*;
use crate::egl_renderer::effects::gpu_timing::GraphCompletionHistory;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct GpuResidencyStats {
    pub(crate) ready_reuses: u64,
    pub(crate) unobserved_reuses: u64,
    pub(crate) unknown_reuses: u64,
    pub(crate) preferred_reuses: u64,
    pub(crate) unobserved_evictions: u64,
    pub(crate) bypassed_reuses: u64,
    pub(crate) choice_opportunities: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Completion {
    Ready,
    Unobserved,
    Unknown,
}
#[derive(Debug, Default)]
pub(super) struct GpuResidency {
    scope: u64,
    completed: GraphCompletionHistory,
    stats: GpuResidencyStats,
    opportunity_only: bool,
}
impl GpuResidency {
    #[cfg(test)]
    pub(super) fn begin(&mut self, scope: u64, completed: GraphCompletionHistory) {
        self.begin_with_policy(scope, completed, false);
    }
    pub(super) fn begin_with_policy(
        &mut self,
        scope: u64,
        completed: GraphCompletionHistory,
        opportunity_only: bool,
    ) {
        self.opportunity_only = opportunity_only;
        self.scope = scope;
        self.completed = completed;
        self.stats = GpuResidencyStats::default();
    }
    pub(super) fn end(&mut self) -> GpuResidencyStats {
        self.scope = 0;
        std::mem::take(&mut self.stats)
    }
    pub(super) fn scope(&self) -> u64 {
        self.scope
    }
    pub(super) fn classify(&self, t: &PooledEffectTexture) -> Completion {
        let stamp = t.last_graph_scope;
        if self.scope == 0 || stamp == 0 || stamp > self.scope {
            return Completion::Unknown;
        }
        let latest = self.completed.latest();
        if stamp == latest || (stamp < latest && self.completed.contains(stamp)) {
            Completion::Ready
        } else if stamp > latest && self.scope - stamp <= 32 {
            Completion::Unobserved
        } else {
            Completion::Unknown
        }
    }
    pub(super) fn choose(&mut self, textures: &[PooledEffectTexture]) -> Option<usize> {
        let first = textures.iter().position(|t| !t.checked_out)?;
        if self.scope == 0 {
            return Some(first);
        }
        let tail = &textures[first + 1..];
        let stamp = textures[first].last_graph_scope;
        // Equal stamps have identical completion classifications. No
        // candidate with distinct evidence means the original first idle
        // choice is already optimal under this policy.
        let start = if self.opportunity_only {
            let Some(offset) = tail
                .iter()
                .position(|t| !t.checked_out && t.last_graph_scope != stamp)
            else {
                self.stats.bypassed_reuses = self.stats.bypassed_reuses.saturating_add(1);
                return Some(first);
            };
            self.stats.choice_opportunities = self.stats.choice_opportunities.saturating_add(1);
            first + 1 + offset
        } else {
            first + 1
        };
        let first_completion = self.classify(&textures[first]);
        let preferred = if first_completion == Completion::Ready {
            first
        } else {
            textures
                .iter()
                .enumerate()
                .skip(start)
                .find(|(_, t)| {
                    !t.checked_out
                        && (!self.opportunity_only || t.last_graph_scope != stamp)
                        && self.classify(t) == Completion::Ready
                })
                .map_or(first, |(i, _)| i)
        };
        if preferred != first {
            self.stats.preferred_reuses = self.stats.preferred_reuses.saturating_add(1);
        }
        match if preferred == first {
            first_completion
        } else {
            Completion::Ready
        } {
            Completion::Ready => {
                self.stats.ready_reuses = self.stats.ready_reuses.saturating_add(1)
            }
            Completion::Unobserved => {
                self.stats.unobserved_reuses = self.stats.unobserved_reuses.saturating_add(1)
            }
            Completion::Unknown => {
                self.stats.unknown_reuses = self.stats.unknown_reuses.saturating_add(1)
            }
        }
        Some(preferred)
    }
    // Equivalent to the Unobserved branch of classify, without searching
    // the completion ring for older stamps. Eviction uses this for telemetry.
    pub(super) fn is_unobserved(&self, t: &PooledEffectTexture) -> bool {
        let stamp = t.last_graph_scope;
        self.scope != 0
            && stamp > self.completed.latest()
            && stamp <= self.scope
            && self.scope - stamp <= 32
    }
    pub(super) fn record_eviction(&mut self, unobserved: bool) {
        if self.scope != 0 && unobserved {
            self.stats.unobserved_evictions = self.stats.unobserved_evictions.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key() -> EffectTextureKey {
        EffectTextureKey::new(
            4,
            4,
            EffectTextureFormat::Rgba8,
            EffectTextureFilter::Linear,
            EffectWorkingSpace::OutputEncodedSrgb,
        )
    }
    #[test]
    fn gpu_residency_prefers_completed_same_key_and_never_allocates_to_avoid_pending() {
        let mut pool = EffectResourcePool::with_budget(128).unwrap();
        let a = pool.checkout(key()).unwrap();
        let b = pool.checkout(key()).unwrap();
        let mut completed = GraphCompletionHistory::default();
        completed.observe(1);
        pool.gpu_residency = Some(Box::default());
        pool.gpu_residency
            .as_mut()
            .unwrap()
            .begin(1, GraphCompletionHistory::default());
        pool.return_texture(b.clone()).unwrap();
        pool.gpu_residency.as_mut().unwrap().begin(2, completed);
        pool.return_texture(a.clone()).unwrap();
        let ready = pool.checkout(key()).unwrap();
        assert_eq!(ready.id, b.id);
        let pending = pool.checkout(key()).unwrap();
        assert_eq!(pending.id, a.id);
        assert_eq!(pool.allocation_count, 2);
        let stats = pool.gpu_residency.as_mut().unwrap().end();
        assert_eq!(
            (
                stats.ready_reuses,
                stats.unobserved_reuses,
                stats.preferred_reuses
            ),
            (1, 1, 1)
        );
        pool.return_texture(pending).unwrap();
        pool.return_texture(ready).unwrap();
        pool.gpu_residency.as_mut().unwrap().begin(3, completed);
        let _ = pool.checkout(key()).unwrap();
        assert_eq!(pool.gpu_residency.as_mut().unwrap().end().unknown_reuses, 1);
    }
    #[test]
    fn opportunity_residency_matches_reference_for_busy_slots_and_all_stamp_classes() {
        let mut pool = EffectResourcePool::with_budget(512).unwrap();
        let template = pool.checkout(key()).unwrap();
        let mut completed = GraphCompletionHistory::default();
        completed.observe(3);
        completed.observe(8);
        let stamps = [0, 2, 3, 8, 9, 10, 11, 50];
        for a in stamps {
            for b in stamps {
                for c in stamps {
                    for busy in 0..8 {
                        let textures = [a, b, c]
                            .into_iter()
                            .enumerate()
                            .map(|(i, stamp)| {
                                let mut t = template.clone();
                                t.last_graph_scope = stamp;
                                t.checked_out = busy & (1 << i) != 0;
                                t
                            })
                            .collect::<Vec<_>>();
                        let mut reference = GpuResidency::default();
                        let mut optimized = GpuResidency::default();
                        reference.begin(10, completed);
                        optimized.begin_with_policy(10, completed, true);
                        assert_eq!(reference.choose(&textures), optimized.choose(&textures));
                        for t in &textures {
                            assert_eq!(
                                optimized.is_unobserved(t),
                                optimized.classify(t) == Completion::Unobserved
                            );
                        }
                        let a = reference.end();
                        let b = optimized.end();
                        assert_eq!(a.preferred_reuses, b.preferred_reuses);
                        assert_eq!(
                            a.ready_reuses + a.unobserved_reuses + a.unknown_reuses,
                            b.ready_reuses
                                + b.unobserved_reuses
                                + b.unknown_reuses
                                + b.bypassed_reuses
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn render_graph_audit_residency_end_does_not_repeat_previous_scope() {
        let mut pool = EffectResourcePool::with_budget(128).unwrap();
        let texture = pool.checkout(key()).unwrap();
        pool.return_texture(texture).unwrap();
        let mut residency = GpuResidency::default();
        residency.begin(1, GraphCompletionHistory::default());
        assert_eq!(residency.choose(&pool.textures[&key()]), Some(0));
        assert_eq!(residency.end().unknown_reuses, 1);
        assert_eq!(residency.end(), GpuResidencyStats::default());
        residency.begin(2, GraphCompletionHistory::default());
        assert_eq!(residency.end(), GpuResidencyStats::default());
    }

    #[test]
    fn gpu_residency_history_expiry_is_unknown_and_unobserved_is_advisory() {
        let mut pool = EffectResourcePool::with_budget(64).unwrap();
        let mut t = pool.checkout(key()).unwrap();
        let mut r = GpuResidency::default();
        let mut completed = GraphCompletionHistory::default();
        completed.observe(1);
        r.begin(40, completed);
        t.last_graph_scope = 1;
        assert_eq!(r.classify(&t), Completion::Ready);
        t.last_graph_scope = 2;
        assert_eq!(r.classify(&t), Completion::Unknown);
        t.last_graph_scope = 40;
        assert_eq!(r.classify(&t), Completion::Unobserved);
        r.begin(40, GraphCompletionHistory::default());
        assert_eq!(r.classify(&t), Completion::Unobserved);
    }
}
