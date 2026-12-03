use std::collections::{HashMap, HashSet};

use crate::wm::WorkspaceLocation;

use super::{
    ActiveFifoBarrier, ActiveSceneSelection, CompositorState, FifoBarrierClaim, SceneWorkOwner,
    advance_nonzero_serial,
};

const EMPTY_COMMIT_TIMING_PLANNING_SIGNATURE: u64 = 0xcbf2_9ce4_8422_2325;

#[derive(Debug, Default)]
pub(in crate::compositor) struct SceneWorkIndex {
    prepare_by_owner: HashMap<SceneWorkOwner, usize>,
    // Unowned barriers are presentation debt, not unpublished scene content.
    // Preserve exact identity so direct admission can exempt only its own claim.
    fifo_prepare: Vec<(SceneWorkOwner, FifoBarrierClaim)>,
    // Callback-only demand needs the actual surface, not merely its workspace.
    // Mandatory publication and FIFO work remain independently indexed above.
    unowned_callback_surfaces: HashSet<u32>,
}

impl SceneWorkIndex {
    pub(in crate::compositor) fn clear(&mut self) {
        self.prepare_by_owner.clear();
        self.fifo_prepare.clear();
        self.unowned_callback_surfaces.clear();
    }

    pub(in crate::compositor) fn add_prepare_work(&mut self, owner: SceneWorkOwner) {
        *self.prepare_by_owner.entry(owner).or_default() += 1;
    }

    pub(in crate::compositor) fn add_unowned_callback(&mut self, surface_id: u32) {
        self.unowned_callback_surfaces.insert(surface_id);
    }

    pub(in crate::compositor) fn has_visible_unowned_callbacks(
        &self,
        visible: impl FnMut(u32) -> bool,
    ) -> bool {
        self.unowned_callback_surfaces.iter().copied().any(visible)
    }

    fn has_visible_owner(
        &self,
        owners: &HashMap<SceneWorkOwner, usize>,
        selection: ActiveSceneSelection,
    ) -> bool {
        owners.iter().any(|(owner, count)| {
            *count > 0
                && match owner {
                    SceneWorkOwner::Global => true,
                    SceneWorkOwner::Location(crate::wm::WorkspaceLocation::Regular(workspace)) => {
                        selection.regular.contains(*workspace)
                    }
                    SceneWorkOwner::Location(crate::wm::WorkspaceLocation::Special(special)) => {
                        selection.special == Some(*special)
                    }
                }
        })
    }

    #[cfg(test)]
    pub(in crate::compositor) fn prepare_count(&self, owner: SceneWorkOwner) -> usize {
        self.prepare_by_owner
            .get(&owner)
            .copied()
            .unwrap_or_default()
            + self
                .fifo_prepare
                .iter()
                .filter(|(entry_owner, _)| *entry_owner == owner)
                .count()
    }

    pub(in crate::compositor) fn has_visible_prepare_work(
        &self,
        selection: ActiveSceneSelection,
    ) -> bool {
        self.has_visible_prepare_work_except_fifo(selection, None)
    }

    /// Other unowned FIFO barriers and every ready publication still block.
    pub(in crate::compositor) fn has_visible_prepare_work_except_fifo(
        &self,
        selection: ActiveSceneSelection,
        sampled_fifo: Option<FifoBarrierClaim>,
    ) -> bool {
        self.has_visible_owner(&self.prepare_by_owner, selection)
            || self.fifo_prepare.iter().any(|(owner, claim)| {
                Some(*claim) != sampled_fifo
                    && match owner {
                        SceneWorkOwner::Global => true,
                        SceneWorkOwner::Location(WorkspaceLocation::Regular(workspace)) => {
                            selection.regular.contains(*workspace)
                        }
                        SceneWorkOwner::Location(WorkspaceLocation::Special(special)) => {
                            selection.special == Some(*special)
                        }
                    }
            })
    }
}

impl CompositorState {
    pub(in crate::compositor) fn has_pending_commit_timing_planning(&self) -> bool {
        self.commit_timing_planning_pending
    }

    fn fifo_barrier_frame_owned(&self, surface_id: u32, barrier: ActiveFifoBarrier) -> bool {
        self.frame_batches.values().any(|batch| {
            batch.fifo_barrier_claims.iter().any(|claim| {
                claim.surface_id == surface_id
                    && claim.surface_generation == barrier.surface_generation
                    && claim.fifo_barrier_generation == barrier.fifo_barrier_generation
                    && claim.commit_sequence == barrier.commit_sequence
            })
        })
    }

    pub(in crate::compositor) fn rebuild_scene_work_index(&mut self) {
        let mut index = std::mem::take(&mut self.scene_work_index);
        index.clear();
        for (surface_id, barrier) in self.active_fifo_barriers.iter() {
            if !self.fifo_barrier_frame_owned(*surface_id, *barrier) {
                index.fifo_prepare.push((
                    self.scene_work_owner_for_surface(*surface_id),
                    FifoBarrierClaim {
                        surface_id: *surface_id,
                        surface_generation: barrier.surface_generation,
                        fifo_barrier_generation: barrier.fifo_barrier_generation,
                        commit_sequence: barrier.commit_sequence,
                    },
                ));
            }
        }
        for transaction in self.surface_transactions.pending_trees() {
            let locally_signaled_acquire = !self.external_acquire_readiness
                && transaction
                    .dependencies
                    .iter()
                    .any(|dependency| dependency.acquire.is_signaled());
            if self.transaction_is_ready(transaction) || locally_signaled_acquire {
                index.add_prepare_work(
                    self.scene_work_owner_for_surface(transaction.root_surface_id),
                );
            }
            if !self.external_acquire_readiness {
                for (surface_id, commit) in &transaction.nodes {
                    if !commit.frame_callbacks.is_empty() {
                        index.add_unowned_callback(*surface_id);
                    }
                }
            }
        }
        let mut commit_timing_planning_signature = EMPTY_COMMIT_TIMING_PLANNING_SIGNATURE;
        let mut commit_timing_planning_pending = false;
        for transaction in self.surface_transactions.pending_root_heads() {
            let Some(requested) = transaction.commit_timing_request() else {
                continue;
            };
            if transaction.commit_timing_readiness.is_some() {
                continue;
            }
            commit_timing_planning_pending = true;
            commit_timing_planning_signature = commit_timing_planning_signature.rotate_left(7)
                ^ transaction.id.get().wrapping_mul(0x9e37_79b9_7f4a_7c15)
                ^ u64::from(transaction.root_surface_id);
            commit_timing_planning_signature = commit_timing_planning_signature
                .wrapping_mul(0x1000_0000_01b3)
                ^ requested.seconds
                ^ u64::from(requested.nanoseconds);
        }
        self.commit_timing_planning_pending = commit_timing_planning_pending;
        if commit_timing_planning_signature != self.commit_timing_planning_signature {
            self.commit_timing_planning_generation =
                advance_nonzero_serial(self.commit_timing_planning_generation);
            self.commit_timing_planning_signature = commit_timing_planning_signature;
        }
        self.scene_work_index = index;
    }

    #[cfg(test)]
    pub(in crate::compositor) fn scene_work_prepare_count(
        &self,
        location: WorkspaceLocation,
    ) -> usize {
        self.scene_work_index
            .prepare_count(SceneWorkOwner::Location(location))
    }
}

#[cfg(test)]
mod visibility_tests {
    use super::*;

    #[test]
    fn unowned_callbacks_follow_surface_visibility_without_removing_prepare_work() {
        let mut index = SceneWorkIndex::default();
        index.add_unowned_callback(10);
        index.add_unowned_callback(20);
        index.add_prepare_work(SceneWorkOwner::Global);
        assert!(!index.has_visible_unowned_callbacks(|_| false));
        assert!(index.has_visible_unowned_callbacks(|id| id == 20));
        assert!(
            index.has_visible_prepare_work(CompositorState::default().active_scene_selection())
        );
    }
}
