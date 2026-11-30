use super::super::*;
use crate::wm::{WindowManagementState, WorkspaceId, WorkspaceLocation};

#[cfg(test)]
mod frame_consumption_tests {
    use std::num::NonZeroU64;

    use super::*;

    #[test]
    fn empty_submitted_frame_batch_is_still_owned_until_completion() {
        let mut state = CompositorState::default();
        state.capture_frame_callbacks_for_render();
        state.mark_prepared_frame_submitted();

        assert!(state.has_submitted_frame_batch());
        state.complete_pending_presentation_feedbacks(
            FramePresentation::software_now(state.presentation_clock).unwrap(),
        );
        assert!(!state.has_submitted_frame_batch());
        assert!(state.frame_batches.is_empty());
    }

    #[test]
    fn prepare_publication_does_not_create_a_submitted_frame_batch() {
        let mut state = CompositorState::default();
        state.commit_ready_surface_tree_transactions();
        assert!(!state.has_submitted_frame_batch());
    }

    #[test]
    fn fifo_head_publication_rechecks_next_wait_against_new_barrier() {
        let mut state = CompositorState::default();
        let mut first = empty_cached_subsurface_commit();
        first.pacing.fifo_set_barrier = true;
        let mut second = empty_cached_subsurface_commit();
        second.pacing.fifo_wait_barrier = true;
        state.surface_transactions.install_pending_trees_for_test([
            PendingSurfaceTreeTransaction {
                id: SurfaceTreeTransactionId::new(1),
                root_surface_id: 7,
                nodes: vec![(7, first)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            },
            PendingSurfaceTreeTransaction {
                id: SurfaceTreeTransactionId::new(2),
                root_surface_id: 7,
                nodes: vec![(7, second)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            },
        ]);

        state.commit_ready_surface_tree_transactions();

        assert!(state.active_fifo_barriers.contains_key(&7));
        assert_eq!(state.surface_transactions.pending_tree_count(), 1);
        assert!(
            state
                .surface_transactions
                .pending_tree_at_for_test(0)
                .expect("queued transaction")
                .nodes[0]
                .1
                .pacing
                .fifo_wait_barrier
        );
    }

    #[test]
    fn timed_head_cannot_be_superseded_by_untimed_work() {
        let mut state = CompositorState::default();
        let now = client_pacing_now_ns();
        let seconds = now / 1_000_000_000 + 60;
        let mut timed = empty_cached_subsurface_commit();
        timed.pacing.commit_timing = Some(
            CommitTimingConstraint::from_protocol(seconds, (now % 1_000_000_000) as u32).unwrap(),
        );
        state.surface_transactions.install_pending_trees_for_test([
            PendingSurfaceTreeTransaction {
                id: SurfaceTreeTransactionId::new(3),
                root_surface_id: 8,
                nodes: vec![(8, timed)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            },
            PendingSurfaceTreeTransaction {
                id: SurfaceTreeTransactionId::new(4),
                root_surface_id: 8,
                nodes: vec![(8, empty_cached_subsurface_commit())],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            },
        ]);

        state.commit_ready_surface_tree_transactions();

        assert_eq!(state.surface_transactions.pending_tree_count(), 2);
    }

    #[test]
    fn blocked_same_root_head_is_not_superseded_by_ready_successor() {
        let mut state = CompositorState::default();
        let first_id = SurfaceTreeTransactionId::new(5);
        let second_id = SurfaceTreeTransactionId::new(6);
        state.surface_transactions.install_pending_trees_for_test([
            PendingSurfaceTreeTransaction {
                id: first_id,
                root_surface_id: 9,
                nodes: vec![(9, empty_cached_subsurface_commit())],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: vec![SurfaceTreeAcquireDependency {
                    surface_commit_id: SurfaceCommitId::for_tests(7),
                    commit_id: AcquireCommitId::for_tests(8),
                    surface_id: 9,
                    owner_client_id: None,
                    surface_presentation_generation: None,
                    buffer_id: 10,
                    acquire: ExplicitSyncPoint::for_tests_with_signal_script(11, 12, [false]),
                    state: PendingAcquireState::EventfdBacked,
                }],
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            },
            PendingSurfaceTreeTransaction {
                id: second_id,
                root_surface_id: 9,
                nodes: vec![(9, empty_cached_subsurface_commit())],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            },
        ]);

        state.commit_ready_surface_tree_transactions();

        assert_eq!(
            state
                .surface_transactions
                .pending_trees()
                .map(|transaction| transaction.id)
                .collect::<Vec<_>>(),
            vec![first_id, second_id]
        );
    }

    #[test]
    fn blocked_root_does_not_block_an_independent_ready_root() {
        let mut state = CompositorState::default();
        let blocked_id = SurfaceTreeTransactionId::new(7);
        let ready_id = SurfaceTreeTransactionId::new(8);
        state.surface_transactions.install_pending_trees_for_test([
            PendingSurfaceTreeTransaction {
                id: blocked_id,
                root_surface_id: 10,
                nodes: vec![(10, empty_cached_subsurface_commit())],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: vec![SurfaceTreeAcquireDependency {
                    surface_commit_id: SurfaceCommitId::for_tests(9),
                    commit_id: AcquireCommitId::for_tests(10),
                    surface_id: 10,
                    owner_client_id: None,
                    surface_presentation_generation: None,
                    buffer_id: 11,
                    acquire: ExplicitSyncPoint::for_tests_with_signal_script(12, 13, [false]),
                    state: PendingAcquireState::EventfdBacked,
                }],
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            },
            PendingSurfaceTreeTransaction {
                id: ready_id,
                root_surface_id: 11,
                nodes: vec![(11, empty_cached_subsurface_commit())],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            },
        ]);

        state.commit_ready_surface_tree_transactions();

        assert_eq!(
            state
                .surface_transactions
                .pending_trees()
                .map(|transaction| transaction.id)
                .collect::<Vec<_>>(),
            vec![blocked_id]
        );
    }

    #[test]
    fn stale_fifo_generation_cannot_clear_the_current_barrier() {
        let mut state = CompositorState::default();
        let current = ActiveFifoBarrier {
            surface_generation: 3,
            fifo_barrier_generation: FifoBarrierGeneration::new(2),
            commit_sequence: SurfaceCommitSequence::initial(),
            fallback_deadline_ns: u64::MAX,
        };
        state.active_fifo_barriers.insert(9, current);

        state.clear_fifo_barrier_claim(
            FifoBarrierClaim {
                surface_id: 9,
                surface_generation: 3,
                fifo_barrier_generation: FifoBarrierGeneration::new(1),
                commit_sequence: SurfaceCommitSequence::initial(),
            },
            FifoBarrierClearReason::Presented,
        );

        assert_eq!(state.active_fifo_barriers.get(&9), Some(&current));
        assert_eq!(state.surface_pacing_metrics.stale_barrier_clear_attempts, 1);
    }

    #[test]
    fn scene_work_index_tracks_hidden_prepare_work_by_typed_owner() {
        let mut state = CompositorState::new(None);
        let window_id = state.allocate_window_id().expect("window id");
        state
            .insert_desktop_window(DesktopWindow::new_xdg(window_id, 907))
            .expect("window");
        state.window_mut(window_id).expect("window").management = Some(WindowManagementState::new(
            crate::wm::WorkspaceLocation::Regular(WorkspaceId::new(2).expect("workspace two")),
        ));
        state.active_fifo_barriers.insert(
            907,
            ActiveFifoBarrier {
                surface_generation: 1,
                fifo_barrier_generation: FifoBarrierGeneration::new(1),
                commit_sequence: SurfaceCommitSequence::initial(),
                fallback_deadline_ns: u64::MAX,
            },
        );
        state.rebuild_active_scene_view();

        assert_eq!(
            state.scene_work_prepare_count(crate::wm::WorkspaceLocation::Regular(
                WorkspaceId::new(2).unwrap(),
            )),
            1
        );
        assert!(!state.has_pending_frame_prepare_work());
    }

    #[test]
    fn frame_owned_fifo_barrier_is_not_perpetual_prepare_work() {
        let mut state = CompositorState::new(None);
        let claim = FifoBarrierClaim {
            surface_id: 907,
            surface_generation: 1,
            fifo_barrier_generation: FifoBarrierGeneration::new(1),
            commit_sequence: SurfaceCommitSequence::initial(),
        };
        state.active_fifo_barriers.insert(
            claim.surface_id,
            ActiveFifoBarrier {
                surface_generation: claim.surface_generation,
                fifo_barrier_generation: claim.fifo_barrier_generation,
                commit_sequence: claim.commit_sequence,
                fallback_deadline_ns: u64::MAX,
            },
        );
        let batch = state.take_frame_batch_for_render(1);
        state
            .frame_batches
            .get_mut(&batch)
            .expect("frame batch")
            .fifo_barrier_claims
            .push(claim);
        state.rebuild_active_scene_view();

        assert!(!state.has_pending_frame_prepare_work());
    }

    #[test]
    fn future_commit_timing_is_planning_work_not_scene_prepare_work() {
        let mut state = CompositorState::new(None);
        let requested =
            CommitTimingConstraint::from_protocol(client_pacing_now_ns() / 1_000_000_000 + 60, 0)
                .expect("valid commit timing");
        let mut commit = empty_cached_subsurface_commit();
        commit.pacing.commit_timing = Some(requested);
        state
            .surface_transactions
            .push_pending_tree(PendingSurfaceTreeTransaction {
                id: SurfaceTreeTransactionId::new(1),
                root_surface_id: 8,
                nodes: vec![(8, commit)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            });
        state.rebuild_scene_work_index();

        assert!(!state.has_pending_frame_prepare_work());
        assert!(state.has_pending_commit_timing_planning());
        assert!(state.next_commit_timing_planning_deadline_ns().is_some());
        assert!(state.next_surface_pacing_deadline_ns().is_none());
    }

    #[test]
    fn future_commit_timing_is_not_explicit_sync_service_work() {
        let mut state = CompositorState::new(None);
        let requested =
            CommitTimingConstraint::from_protocol(client_pacing_now_ns() / 1_000_000_000 + 60, 0)
                .expect("valid commit timing");
        let mut commit = empty_cached_subsurface_commit();
        commit.pacing.commit_timing = Some(requested);
        state
            .surface_transactions
            .push_pending_tree(PendingSurfaceTreeTransaction {
                id: SurfaceTreeTransactionId::new(11),
                root_surface_id: 12,
                nodes: vec![(12, commit)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            });
        state.rebuild_scene_work_index();

        assert!(!state.has_pending_acquire_watch_changes());
    }

    #[test]
    fn fifo_only_transaction_is_not_explicit_sync_service_work() {
        let mut state = CompositorState::new(None);
        let mut commit = empty_cached_subsurface_commit();
        commit.pacing.fifo_set_barrier = true;
        state
            .surface_transactions
            .push_pending_tree(PendingSurfaceTreeTransaction {
                id: SurfaceTreeTransactionId::new(17),
                root_surface_id: 18,
                nodes: vec![(18, commit)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            });
        state.rebuild_scene_work_index();

        assert!(!state.has_pending_acquire_watch_changes());
    }

    #[test]
    fn unreadable_external_acquire_is_passive_explicit_sync_state() {
        let mut state = CompositorState::new(None);
        state.external_acquire_readiness = true;
        let acquire = ExplicitSyncPoint::for_tests(19, 1);
        state
            .surface_transactions
            .push_pending_tree(PendingSurfaceTreeTransaction {
                id: SurfaceTreeTransactionId::new(20),
                root_surface_id: 21,
                nodes: vec![(21, empty_cached_subsurface_commit())],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: vec![SurfaceTreeAcquireDependency {
                    surface_commit_id: SurfaceCommitId::for_tests(22),
                    commit_id: AcquireCommitId::for_tests(23),
                    surface_id: 21,
                    owner_client_id: None,
                    surface_presentation_generation: None,
                    buffer_id: 24,
                    acquire,
                    state: PendingAcquireState::EventfdBacked,
                }],
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            });
        state.rebuild_scene_work_index();

        assert!(!state.has_pending_acquire_watch_changes());
    }

    #[test]
    fn acquire_watch_mutation_is_explicit_sync_service_work() {
        let mut state = CompositorState::new(None);
        state
            .pending_acquire_watch_changes
            .push(AcquireWatchChange::Cancel {
                commit_id: AcquireCommitId::for_tests(25),
                reason: AcquireWatchCancelReason::Superseded,
            });

        assert!(state.has_pending_acquire_watch_changes());
    }

    #[test]
    fn commit_timing_planning_generation_tracks_candidate_set_not_pending_boolean() {
        let mut state = CompositorState::new(None);
        let requested =
            CommitTimingConstraint::from_protocol(client_pacing_now_ns() / 1_000_000_000 + 60, 0)
                .expect("valid commit timing");
        let mut first = empty_cached_subsurface_commit();
        first.pacing.commit_timing = Some(requested);
        state
            .surface_transactions
            .push_pending_tree(PendingSurfaceTreeTransaction {
                id: SurfaceTreeTransactionId::new(26),
                root_surface_id: 27,
                nodes: vec![(27, first)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            });
        state.rebuild_scene_work_index();
        let first_generation = state.commit_timing_planning_generation();
        assert!(state.has_pending_commit_timing_planning());

        let mut second = empty_cached_subsurface_commit();
        second.pacing.commit_timing = Some(requested);
        state
            .surface_transactions
            .push_pending_tree(PendingSurfaceTreeTransaction {
                id: SurfaceTreeTransactionId::new(28),
                root_surface_id: 29,
                nodes: vec![(29, second)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            });
        state.rebuild_scene_work_index();

        assert!(state.has_pending_commit_timing_planning());
        assert_ne!(state.commit_timing_planning_generation(), first_generation);
        let second_generation = state.commit_timing_planning_generation();
        state.rebuild_scene_work_index();
        assert_eq!(state.commit_timing_planning_generation(), second_generation);
    }

    #[test]
    fn ordinary_acquire_ready_does_not_create_surface_pacing_debt() {
        let mut state = CompositorState::new(None);
        let acquire = ExplicitSyncPoint::for_tests(12, 1);
        let commit_id = AcquireCommitId::for_tests(13);
        state
            .surface_transactions
            .push_pending_tree(PendingSurfaceTreeTransaction {
                id: SurfaceTreeTransactionId::new(14),
                root_surface_id: 15,
                nodes: vec![(15, empty_cached_subsurface_commit())],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: vec![SurfaceTreeAcquireDependency {
                    surface_commit_id: SurfaceCommitId::for_tests(16),
                    commit_id,
                    surface_id: 15,
                    owner_client_id: None,
                    surface_presentation_generation: None,
                    buffer_id: 17,
                    acquire: acquire.clone(),
                    state: PendingAcquireState::EventfdBacked,
                }],
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            });
        state.rebuild_scene_work_index();
        let pacing_generation = state.surface_pacing_readiness_generation();

        assert!(state.mark_acquire_commit_ready(commit_id, 15, &acquire));
        assert_eq!(
            state.surface_pacing_readiness_generation(),
            pacing_generation
        );
    }

    #[test]
    fn callback_only_ignores_hidden_prepare_work_but_rejects_visible_prepare_work() {
        let mut state = CompositorState::new(None);
        state.visible_pending_frame_callback_count = 1;
        state
            .scene_work_index
            .add_prepare_work(SceneWorkOwner::Location(WorkspaceLocation::Regular(
                WorkspaceId::new(2).expect("workspace two"),
            )));

        assert!(state.has_only_pending_surface_frame_callbacks());

        state
            .scene_work_index
            .add_prepare_work(SceneWorkOwner::Location(WorkspaceLocation::Regular(
                WorkspaceId::new(1).expect("active workspace"),
            )));
        assert!(!state.has_only_pending_surface_frame_callbacks());
    }

    #[test]
    fn empty_frame_batch_is_explicit_and_registry_is_bounded_to_two() {
        let mut state = CompositorState::default();
        let first = state.take_frame_batch_for_render(10);
        let second = state.take_frame_batch_for_render(11);
        assert_eq!(state.frame_batches.len(), 2);
        assert!(state.frame_batches[&first].callbacks.is_empty());
        assert!(
            state.frame_batches[&second]
                .presentation_feedbacks
                .is_empty()
        );

        let overflow = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state.take_frame_batch_for_render(12)
        }));
        assert!(overflow.is_err());
        assert_eq!(state.frame_batches.len(), 2);
    }

    #[test]
    fn no_visual_change_batch_completes_without_presenting() {
        let mut state = CompositorState::default();
        let batch_id = state.take_frame_batch_for_render(12);

        state.complete_no_visual_change_frame_batch(batch_id);

        assert!(state.frame_batches.is_empty());
        assert!(!state.has_submitted_frame_batch());
    }

    #[test]
    fn no_visual_change_batch_settles_owned_surface_damage_without_presentation() {
        let mut state = CompositorState::default();
        let surface_id = 77;
        state.surface_presentation_generations.insert(surface_id, 1);
        let mut journal = SurfaceDamageJournal::new(2);
        let settled = journal.record_for_surface_commit(
            SurfaceCommitSequence(41),
            RenderableSurfaceDamage::Full,
            2,
            2,
        );
        state.surface_damage_journals.insert(surface_id, journal);
        let token = state.capture_surface_damage_presentation_for_surface_commit(
            surface_id,
            SurfaceCommitSequence(41),
        );
        let batch_id = state.take_frame_batch_for_render(13);
        state.set_frame_batch_surface_damage(batch_id, token);

        state.complete_no_visual_change_frame_batch(batch_id);

        assert_eq!(
            state.presented_surface_commits.get(&surface_id),
            Some(&settled)
        );
        assert!(matches!(
            state.surface_damage_journals[&surface_id].damage_since(settled, 2, 2,),
            DamageSince::Empty
        ));
        assert!(state.frame_batches.is_empty());
        let metrics = state.locality_metrics.get();
        assert_eq!(metrics.surface_damage_settlement_no_visual_change, 1);
        assert_eq!(metrics.surface_damage_settlement_presented, 0);
        assert!(settled.0 > 0);
    }

    #[test]
    fn no_visual_change_without_protocol_work_settles_lineage_without_a_batch() {
        let mut state = CompositorState::default();
        let surface_id = 80;
        state.surface_presentation_generations.insert(surface_id, 1);
        let mut journal = SurfaceDamageJournal::new(64);
        let settled = journal.record_for_surface_commit(
            SurfaceCommitSequence(1),
            RenderableSurfaceDamage::Empty,
            2,
            2,
        );
        state.surface_damage_journals.insert(surface_id, journal);
        let token = state.capture_surface_damage_presentation_for_surface_commit(
            surface_id,
            SurfaceCommitSequence(1),
        );

        assert!(state.settle_no_visual_change_work(Some(token), false));
        assert_eq!(
            state.presented_surface_commits.get(&surface_id),
            Some(&settled)
        );
        assert!(settled.0 > 0);
        assert!(state.frame_batches.is_empty());
        assert!(state.legacy_prepared_frame_batch.is_none());
    }

    #[test]
    fn no_visual_change_without_work_does_not_create_an_orphan_batch() {
        let mut state = CompositorState::default();

        assert!(!state.settle_no_visual_change_work(None, false));
        assert!(state.frame_batches.is_empty());
        assert!(state.legacy_prepared_frame_batch.is_none());
    }

    #[test]
    fn no_visual_change_with_protocol_work_owns_exactly_one_terminal_batch() {
        let mut state = CompositorState {
            visible_pending_frame_callback_count: 1,
            ..CompositorState::default()
        };

        assert!(state.settle_no_visual_change_work(None, true));
        assert!(state.frame_batches.is_empty());
        assert!(state.legacy_prepared_frame_batch.is_none());

        let mut state = CompositorState {
            visible_pending_frame_callback_count: 1,
            ..CompositorState::default()
        };
        assert!(state.settle_no_visual_change_work(None, true));
        assert!(state.frame_batches.is_empty());
        assert!(state.legacy_prepared_frame_batch.is_none());
    }

    #[test]
    fn no_visual_change_with_release_work_owns_one_terminal_batch() {
        let mut state = CompositorState::default();
        state.queue_dmabuf_buffer_release(test_dmabuf_release(500));

        assert!(state.has_unowned_frame_work());
        assert!(state.settle_no_visual_change_work(None, true));
        assert!(state.frame_batches.is_empty());
        assert!(state.legacy_prepared_frame_batch.is_none());
        assert!(state.pending_dmabuf_buffer_releases.is_empty());
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(state.deferred_dmabuf_buffer_releases.len(), 1);
    }

    #[test]
    fn protocol_only_tick_defers_release_work_without_gpu_proof() {
        let mut state = CompositorState::default();
        state.queue_dmabuf_buffer_release(test_dmabuf_release(501));

        assert_eq!(
            state.complete_protocol_only_frame_tick(FrameCallbackTime::new(1)),
            ProtocolOnlyCompletion::NoCallbacks
        );
        assert!(state.pending_dmabuf_buffer_releases.is_empty());
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(state.deferred_dmabuf_buffer_releases.len(), 1);
        assert!(state.frame_batches.is_empty());
    }

    #[test]
    fn repeated_surface_only_no_visual_settlement_keeps_lineage_bounded() {
        let mut state = CompositorState::default();
        let surface_id = 81;
        state.surface_presentation_generations.insert(surface_id, 1);
        state
            .surface_damage_journals
            .insert(surface_id, SurfaceDamageJournal::new(64));

        for sequence in 1..=128 {
            let commit_sequence = SurfaceCommitSequence(sequence);
            let journal_commit = state
                .surface_damage_journals
                .get_mut(&surface_id)
                .expect("test journal remains registered")
                .record_for_surface_commit(
                    commit_sequence,
                    RenderableSurfaceDamage::Empty,
                    100,
                    80,
                );
            let token = state.capture_surface_damage_presentation_for_surface_commit(
                surface_id,
                commit_sequence,
            );

            assert!(state.settle_no_visual_change_work(Some(token), false));
            assert!(state.frame_batches.is_empty());
            assert!(state.legacy_prepared_frame_batch.is_none());
            assert_eq!(
                state.presented_surface_commits.get(&surface_id),
                Some(&journal_commit)
            );
            let history = state
                .surface_damage_journals
                .get(&surface_id)
                .expect("test journal remains registered")
                .damage_since(journal_commit, 100, 80);
            assert!(matches!(history, DamageSince::Empty));
        }
        let metrics = state.surface_locality_metrics_for_test();
        assert_eq!(metrics.surface_damage_settlement_no_visual_change, 128);
        assert_eq!(metrics.surface_damage_settlement_presented, 0);

        let partial_commit = SurfaceCommitSequence(129);
        let partial = RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
            x: 7,
            y: 9,
            width: 3,
            height: 5,
        }]);
        state
            .surface_damage_journals
            .get_mut(&surface_id)
            .expect("test journal remains registered")
            .record_for_surface_commit(partial_commit, partial.clone(), 100, 80);
        let baseline = state
            .presented_surface_commits
            .get(&surface_id)
            .copied()
            .expect("latest Empty commit is the logical baseline");
        assert_eq!(
            state
                .surface_damage_journals
                .get(&surface_id)
                .expect("test journal remains registered")
                .damage_since(baseline, 100, 80),
            DamageSince::Known(partial)
        );
    }

    #[test]
    fn rejected_non_empty_frame_does_not_settle_damage_before_retry() {
        let mut state = CompositorState::default();
        let surface_id = 78;
        state.surface_presentation_generations.insert(surface_id, 1);
        let mut journal = SurfaceDamageJournal::new(8);
        let sampled = journal.record_for_surface_commit(
            SurfaceCommitSequence(1),
            RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
                x: 1,
                y: 1,
                width: 1,
                height: 1,
            }]),
            4,
            4,
        );
        state.surface_damage_journals.insert(surface_id, journal);
        let token = state.capture_surface_damage_presentation_for_surface_commit(
            surface_id,
            SurfaceCommitSequence(1),
        );
        let rejected_batch = state.take_frame_batch_for_render(1);
        state.set_frame_batch_surface_damage(rejected_batch, token);

        state.restore_frame_batch_after_render_failure(rejected_batch);

        assert_eq!(state.presented_surface_commits.get(&surface_id), None);
        assert!(matches!(
            state.surface_damage_journals[&surface_id].damage_since(
                SurfaceCommitCounter::default(),
                4,
                4,
            ),
            DamageSince::Known(RenderableSurfaceDamage::Partial(_))
        ));

        let retry_token = state.capture_surface_damage_presentation_for_surface_commit(
            surface_id,
            SurfaceCommitSequence(1),
        );
        let retry_batch = state.take_frame_batch_for_render(2);
        state.set_frame_batch_surface_damage(retry_batch, retry_token);
        state.complete_presented_frame_batch(
            2,
            retry_batch,
            FramePresentation::software_now(state.presentation_clock).unwrap(),
        );

        assert_eq!(
            state.presented_surface_commits.get(&surface_id),
            Some(&sampled)
        );
        assert_eq!(
            state.surface_damage_journals[&surface_id].damage_since(sampled, 4, 4),
            DamageSince::Empty
        );
    }

    #[test]
    fn no_visual_change_batch_baseline_keeps_later_partial_damage_known() {
        let mut state = CompositorState::default();
        let surface_id = 79;
        state.surface_presentation_generations.insert(surface_id, 1);
        state
            .surface_damage_journals
            .insert(surface_id, SurfaceDamageJournal::new(64));

        for sequence in 1..=128 {
            let commit_sequence = SurfaceCommitSequence(sequence);
            let journal_commit = state
                .surface_damage_journals
                .get_mut(&surface_id)
                .expect("test journal remains registered")
                .record_for_surface_commit(
                    commit_sequence,
                    RenderableSurfaceDamage::Empty,
                    100,
                    80,
                );
            let token = state.capture_surface_damage_presentation_for_surface_commit(
                surface_id,
                commit_sequence,
            );
            let batch_id = state.take_frame_batch_for_render(sequence);
            state.set_frame_batch_surface_damage(batch_id, token);
            state.complete_no_visual_change_frame_batch(batch_id);
            assert_eq!(
                state.presented_surface_commits.get(&surface_id),
                Some(&journal_commit)
            );
        }

        let partial_commit = SurfaceCommitSequence(129);
        let partial = RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
            x: 7,
            y: 9,
            width: 3,
            height: 5,
        }]);
        let journal = state
            .surface_damage_journals
            .get_mut(&surface_id)
            .expect("test journal remains registered");
        journal.record_for_surface_commit(partial_commit, partial.clone(), 100, 80);

        let baseline = state
            .presented_surface_commits
            .get(&surface_id)
            .copied()
            .expect("latest Empty commit is the logical baseline");
        assert_eq!(
            state.surface_damage_journals[&surface_id].damage_since(baseline, 100, 80),
            DamageSince::Known(partial)
        );
    }

    #[test]
    fn unrelated_completion_cannot_consume_ready_frame_batch() {
        let mut state = CompositorState::default();
        let submitted = state.take_frame_batch_for_render(20);
        let ready = state.take_frame_batch_for_render(21);
        let presentation = FramePresentation::software_now(state.presentation_clock).unwrap();

        state.complete_presented_frame_batch(20, submitted, presentation);

        assert!(!state.frame_batches.contains_key(&submitted));
        assert!(state.frame_batches.contains_key(&ready));
        state.restore_frame_batch_after_render_failure(ready);
        assert!(state.frame_batches.is_empty());
    }

    #[test]
    fn mismatched_frame_and_batch_identity_completes_nothing() {
        let mut state = CompositorState::default();
        let batch = state.take_frame_batch_for_render(30);
        let presentation = FramePresentation::software_now(state.presentation_clock).unwrap();

        let mismatch = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state.complete_presented_frame_batch(31, batch, presentation)
        }));

        assert!(mismatch.is_err());
        assert!(state.frame_batches.contains_key(&batch));
    }

    fn test_dmabuf_release(point: u64) -> DmabufReleaseObligation {
        DmabufReleaseObligation {
            buffer_id: BufferId::for_tests(point.saturating_add(1)),
            release: SurfaceBufferRelease::ExplicitSync(ExplicitSyncPoint::for_tests(99, point)),
        }
    }

    fn test_dmabuf_release_for_buffer(buffer_id: u64, point: u64) -> DmabufReleaseObligation {
        DmabufReleaseObligation {
            buffer_id: BufferId::for_tests(buffer_id),
            release: SurfaceBufferRelease::ExplicitSync(ExplicitSyncPoint::for_tests(99, point)),
        }
    }

    fn scripted_dmabuf_release(
        buffer_id: u64,
        point: u64,
        outcomes: impl IntoIterator<Item = bool>,
    ) -> DmabufReleaseObligation {
        DmabufReleaseObligation {
            buffer_id: BufferId::for_tests(buffer_id),
            release: SurfaceBufferRelease::ExplicitSync(
                ExplicitSyncPoint::for_tests_with_signal_script(99, point, outcomes),
            ),
        }
    }

    fn test_dmabuf_points(releases: &[DmabufReleaseObligation]) -> Vec<u64> {
        releases
            .iter()
            .map(|obligation| match &obligation.release {
                SurfaceBufferRelease::ExplicitSync(point) => point.point,
                SurfaceBufferRelease::WlBuffer(_) => panic!("test release is not explicit sync"),
            })
            .collect()
    }

    #[test]
    fn frame_batch_captures_only_releases_pending_at_capture_and_restores_order() {
        let mut state = CompositorState::default();
        state.queue_dmabuf_buffer_release(test_dmabuf_release(1));
        state.queue_dmabuf_buffer_release(test_dmabuf_release(2));
        let batch = state.take_frame_batch_for_render(40);
        state.queue_dmabuf_buffer_release(test_dmabuf_release(3));

        assert_eq!(
            test_dmabuf_points(&state.frame_batches[&batch].dmabuf_releases_to_complete_on_present),
            vec![1, 2]
        );
        assert_eq!(
            test_dmabuf_points(&state.pending_dmabuf_buffer_releases),
            vec![3]
        );

        state.restore_frame_batch_after_render_failure(batch);
        assert!(state.retired_frame_batches.is_empty());
        assert_eq!(
            test_dmabuf_points(&state.pending_dmabuf_buffer_releases),
            vec![1, 2, 3]
        );
        assert_eq!(state.buffer_release_metrics.buffer_releases_restored, 2);
    }

    #[test]
    fn pending_and_ready_batches_keep_release_sets_disjoint() {
        let mut state = CompositorState::default();
        state.queue_dmabuf_buffer_release(test_dmabuf_release(10));
        let pending = state.take_frame_batch_for_render(50);
        state.queue_dmabuf_buffer_release(test_dmabuf_release(11));
        let ready = state.take_frame_batch_for_render(51);

        assert_eq!(
            test_dmabuf_points(
                &state.frame_batches[&pending].dmabuf_releases_to_complete_on_present
            ),
            vec![10]
        );
        assert_eq!(
            test_dmabuf_points(&state.frame_batches[&ready].dmabuf_releases_to_complete_on_present),
            vec![11]
        );

        let presentation = FramePresentation::software_now(state.presentation_clock).unwrap();
        state.complete_presented_frame_batch(50, pending, presentation);
        assert!(state.frame_batches.contains_key(&ready));
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
        assert_eq!(
            test_dmabuf_points(&state.frame_batches[&ready].dmabuf_releases_to_complete_on_present),
            vec![11]
        );
        state.restore_frame_batch_after_render_failure(ready);
    }

    #[test]
    fn frame_batch_completes_all_owned_dmabuf_releases_on_its_matching_presentation() {
        let mut state = CompositorState::default();
        state.queue_dmabuf_buffer_release(test_dmabuf_release(20));
        state.queue_dmabuf_buffer_release(test_dmabuf_release(21));
        let batch = state.take_frame_batch_for_render(60);
        let presentation = FramePresentation::software_now(state.presentation_clock).unwrap();
        state.complete_presented_frame_batch(60, batch, presentation);

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 2);
        assert_eq!(state.buffer_release_metrics.buffer_releases_deferred, 0);
    }

    #[test]
    fn direct_frame_batch_completion_releases_once_and_rejects_duplicate_completion() {
        let mut state = CompositorState::default();
        state.queue_dmabuf_buffer_release(test_dmabuf_release(25));
        let batch = state.take_frame_batch_for_render(65);
        let presentation =
            FramePresentation::synchronized(state.presentation_clock, 1, 0, 1).unwrap();

        state.complete_direct_presented_frame_batch(65, batch, 7, presentation);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
        assert!(state.frame_batches.is_empty());

        let duplicate = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state.complete_direct_presented_frame_batch(65, batch, 7, presentation);
        }));
        assert!(duplicate.is_err());
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn failed_frame_retains_release_until_safe_teardown_without_duplication() {
        let mut state = CompositorState::default();
        state.queue_dmabuf_buffer_release(test_dmabuf_release(30));
        let batch = state.take_frame_batch_for_render(70);
        state.discard_frame_batch(batch, FrameBatchDiscardReason::FatalOutputFailure);

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(state.retired_frame_batches.len(), 1);
        state.complete_frame_batch_after_safe_abandonment(
            batch,
            FrameBatchDiscardReason::OutputDestroyed,
        );
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
        assert!(state.retired_frame_batches.is_empty());
        state.release_client_buffers_for_shutdown();
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn superseded_dmabuf_without_in_flight_render_is_released_at_once() {
        let mut state = CompositorState::default();
        state
            .pending_dmabuf_buffer_releases
            .push(test_dmabuf_release(500));

        assert_eq!(state.release_superseded_dmabufs_at_last_use(|_| false), 1);

        assert!(state.pending_dmabuf_buffer_releases.is_empty());
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
        assert_eq!(state.buffer_release_metrics.dmabuf_releases_at_last_use, 1);
    }

    #[test]
    fn superseded_dmabuf_joins_the_newest_live_batch_not_the_next_one() {
        let mut state = CompositorState::default();
        let older = state.take_frame_batch_for_render(510);
        let newest = state.take_frame_batch_for_render(511);
        state
            .pending_dmabuf_buffer_releases
            .push(test_dmabuf_release(512));

        assert_eq!(state.release_superseded_dmabufs_at_last_use(|_| false), 1);

        assert!(state.pending_dmabuf_buffer_releases.is_empty());
        assert!(
            state.frame_batches[&older]
                .dmabuf_releases_to_complete_on_present
                .is_empty()
        );
        assert_eq!(
            test_dmabuf_points(
                &state.frame_batches[&newest].dmabuf_releases_to_complete_on_present
            ),
            vec![512]
        );
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
    }

    #[test]
    fn superseded_dmabuf_on_a_scanout_plane_waits_for_the_next_flip() {
        let mut state = CompositorState::default();
        let held = test_dmabuf_release_for_buffer(77, 520);
        let free = test_dmabuf_release_for_buffer(78, 521);
        state.pending_dmabuf_buffer_releases.push(held);
        state.pending_dmabuf_buffer_releases.push(free);

        let moved = state.release_superseded_dmabufs_at_last_use(|id| id.get() == 77);

        assert_eq!(moved, 1);
        assert_eq!(
            test_dmabuf_points(&state.pending_dmabuf_buffer_releases),
            vec![520]
        );
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn current_dmabuf_token_is_never_released_early() {
        let mut state = CompositorState::default();
        let obligation = test_dmabuf_release(530);
        state.active_dmabuf_buffers.insert(1, obligation.clone());
        state.pending_dmabuf_buffer_releases.push(obligation);

        assert_eq!(state.release_superseded_dmabufs_at_last_use(|_| false), 0);

        assert_eq!(
            test_dmabuf_points(&state.pending_dmabuf_buffer_releases),
            vec![530]
        );
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
    }

    #[test]
    fn untracked_gpu_work_keeps_the_present_gated_path() {
        let mut state = CompositorState::default();
        let lease_id = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(1).unwrap());
        state.dmabuf_gpu_release_leases.insert(
            lease_id,
            DmabufGpuReleaseLease {
                source_batch_id: None,
                obligations: Vec::new(),
            },
        );
        state
            .pending_dmabuf_buffer_releases
            .push(test_dmabuf_release(540));

        assert_eq!(state.release_superseded_dmabufs_at_last_use(|_| false), 0);

        assert_eq!(
            test_dmabuf_points(&state.pending_dmabuf_buffer_releases),
            vec![540]
        );
    }

    #[test]
    fn shutdown_deduplicates_active_and_deferred_exact_dmabuf_token() {
        let mut state = CompositorState::default();
        let obligation = test_dmabuf_release(400);
        state.active_dmabuf_buffers.insert(1, obligation.clone());
        state.deferred_dmabuf_buffer_releases.push(obligation);

        state.release_client_buffers_for_shutdown();

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn shutdown_deduplicates_active_and_frame_batch_exact_dmabuf_token() {
        let mut state = CompositorState::default();
        let obligation = test_dmabuf_release(401);
        let batch_id = state.take_frame_batch_for_render(401);
        state
            .frame_batches
            .get_mut(&batch_id)
            .expect("test frame batch exists")
            .dmabuf_releases_to_complete_on_present
            .push(obligation.clone());
        state.active_dmabuf_buffers.insert(1, obligation);

        state.release_client_buffers_for_shutdown();

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn shutdown_deduplicates_active_and_gpu_lease_exact_dmabuf_token() {
        let mut state = CompositorState::default();
        let obligation = test_dmabuf_release(402);
        let lease_id = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(1).unwrap());
        state.active_dmabuf_buffers.insert(1, obligation.clone());
        state.dmabuf_gpu_release_leases.insert(
            lease_id,
            DmabufGpuReleaseLease {
                source_batch_id: None,
                obligations: vec![obligation],
            },
        );

        state.release_client_buffers_for_shutdown();

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn shutdown_keeps_distinct_explicit_points_for_one_buffer_distinct() {
        let mut state = CompositorState::default();
        let first = test_dmabuf_release_for_buffer(403, 1);
        let second = test_dmabuf_release_for_buffer(403, 2);
        state.active_dmabuf_buffers.insert(1, first.clone());
        state
            .deferred_dmabuf_buffer_releases
            .extend([first, second]);

        state.release_client_buffers_for_shutdown();

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 2);
    }

    #[test]
    fn repeated_shutdown_release_finalization_is_idempotent() {
        let mut state = CompositorState::default();
        let obligation = test_dmabuf_release(404);
        state.active_dmabuf_buffers.insert(1, obligation.clone());
        state.deferred_dmabuf_buffer_releases.push(obligation);

        state.release_client_buffers_for_shutdown();
        let completed_after_first_shutdown = state.buffer_release_metrics.buffer_releases_completed;
        state.release_client_buffers_for_shutdown();

        assert_eq!(completed_after_first_shutdown, 1);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn three_buffer_terminal_sequence_releases_both_spares_without_a_drain_frame() {
        let mut state = CompositorState::default();
        // A is sampled. B replaces A, then C replaces B before output capture.
        state.queue_dmabuf_buffer_release(test_dmabuf_release(100));
        state.queue_dmabuf_buffer_release(test_dmabuf_release(101));
        let frame = state.take_frame_batch_for_render(1745);
        state.complete_presented_frame_batch(
            1745,
            frame,
            FramePresentation::software_now(state.presentation_clock).unwrap(),
        );

        assert_eq!(state.buffer_release_metrics.buffer_releases_captured, 2);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 2);
        assert!(state.pending_dmabuf_buffer_releases.is_empty());
        // Either released spare can be used immediately; no synthetic presentation intervenes.
        state.queue_dmabuf_buffer_release(test_dmabuf_release(102));
        assert_eq!(state.pending_dmabuf_buffer_releases.len(), 1);
    }

    #[test]
    fn release_queued_after_capture_is_not_completed_by_the_earlier_frame() {
        let mut state = CompositorState::default();
        state.queue_dmabuf_buffer_release(test_dmabuf_release(200));
        let frame_n = state.take_frame_batch_for_render(80);
        state.queue_dmabuf_buffer_release(test_dmabuf_release(201));

        state.complete_presented_frame_batch(
            80,
            frame_n,
            FramePresentation::software_now(state.presentation_clock).unwrap(),
        );

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
        assert_eq!(
            test_dmabuf_points(&state.pending_dmabuf_buffer_releases),
            vec![201]
        );
    }

    #[test]
    fn reused_buffer_with_distinct_explicit_sync_points_is_not_a_duplicate() {
        let mut state = CompositorState::default();
        let first = test_dmabuf_release(300);
        let second = match &first.release {
            SurfaceBufferRelease::ExplicitSync(point) => DmabufReleaseObligation {
                buffer_id: first.buffer_id,
                release: SurfaceBufferRelease::ExplicitSync(ExplicitSyncPoint {
                    timeline: point.timeline.clone(),
                    point: 301,
                    signal_script: None,
                }),
            },
            SurfaceBufferRelease::WlBuffer(_) => unreachable!(),
        };
        state.queue_dmabuf_buffer_release(first);
        state.queue_dmabuf_buffer_release(second);

        assert_eq!(state.pending_dmabuf_buffer_releases.len(), 2);
        assert_eq!(
            state
                .buffer_release_metrics
                .buffer_release_duplicate_attempts,
            0
        );
    }

    #[test]
    fn exact_explicit_sync_point_queued_twice_is_a_true_duplicate() {
        let mut state = CompositorState::default();
        let release = test_dmabuf_release(400);
        state.queue_dmabuf_buffer_release(release.clone());
        state.queue_dmabuf_buffer_release(release);

        assert_eq!(state.pending_dmabuf_buffer_releases.len(), 1);
        assert_eq!(
            state
                .buffer_release_metrics
                .buffer_release_duplicate_attempts,
            1
        );
    }

    #[test]
    fn shared_point_waits_for_distinct_buffer_gpu_and_kms_proofs() {
        let mut state = CompositorState::default();
        let a = test_dmabuf_release_for_buffer(901, 9);
        let b = same_explicit_token_for_buffer(&a, 902);
        let held = state.kms_buffer_owners.acquire(902);
        state.queue_dmabuf_buffer_release(a.clone());
        let batch_a = state.take_frame_batch_for_render(901);
        let lease_a = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(901).unwrap());
        assert_eq!(
            state.transfer_frame_batch_dmabuf_releases_to_gpu_lease(batch_a, lease_a),
            1
        );
        state.queue_dmabuf_buffer_release(b.clone());
        let batch_b = state.take_frame_batch_for_render(902);
        let lease_b = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(902).unwrap());
        assert_eq!(
            state.transfer_frame_batch_dmabuf_releases_to_gpu_lease(batch_b, lease_b),
            1
        );
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease_a), 0);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease_b), 0);
        assert_eq!(state.retryable_deferred_dmabuf_release_count(), 0);
        drop(held);
        let retry = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(903).unwrap());
        assert_eq!(
            state.transfer_deferred_dmabuf_releases_to_gpu_lease(retry),
            1
        );
        assert_eq!(state.complete_dmabuf_gpu_release_lease(retry), 1);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
        assert!(state.explicit_release_uses.is_empty());
    }

    #[test]
    fn gpu_release_lease_completes_exact_obligation_without_frame_presentation() {
        let mut state = CompositorState::default();
        let obligation = test_dmabuf_release(450);
        state.queue_dmabuf_buffer_release(obligation);
        let batch = state.take_frame_batch_for_render(45);
        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(1).unwrap());

        assert_eq!(
            state.transfer_frame_batch_dmabuf_releases_to_gpu_lease(batch, lease),
            1
        );
        assert!(
            state.frame_batches[&batch]
                .dmabuf_releases_to_complete_on_present
                .is_empty()
        );
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 1);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
        assert!(state.dmabuf_gpu_release_leases.is_empty());
    }

    #[test]
    fn failed_gpu_release_signal_retains_one_owner_until_retry_succeeds() {
        let mut state = CompositorState::default();
        let obligation = scripted_dmabuf_release(500, 500, [false, true]);
        state.queue_dmabuf_buffer_release(obligation.clone());
        let batch = state.take_frame_batch_for_render(500);
        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(50).unwrap());

        assert_eq!(
            state.transfer_frame_batch_dmabuf_releases_to_gpu_lease(batch, lease),
            1
        );
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 0);
        assert_eq!(state.explicit_release_signal_retry_count(), 1);
        assert!(state.buffer_release_is_owned(&obligation));
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);

        let result = state.service_explicit_release_signal_retries();
        assert_eq!(result.completed, 1);
        assert_eq!(result.remaining, 0);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn repeated_signal_failures_keep_exactly_one_retry_owner() {
        let mut state = CompositorState::default();
        let obligation = scripted_dmabuf_release(501, 501, [false, false, false, true]);
        state.queue_dmabuf_buffer_release(obligation.clone());
        let batch = state.take_frame_batch_for_render(501);
        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(51).unwrap());
        assert_eq!(
            state.transfer_frame_batch_dmabuf_releases_to_gpu_lease(batch, lease),
            1
        );
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 0);

        for _ in 0..2 {
            let result = state.service_explicit_release_signal_retries();
            assert_eq!(result.failed, 1);
            assert_eq!(state.explicit_release_signal_retry_count(), 1);
            assert_eq!(state.deferred_dmabuf_release_count(), 0);
        }
        let result = state.service_explicit_release_signal_retries();
        assert_eq!(result.completed, 1);
        assert_eq!(state.explicit_release_signal_retry_count(), 0);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn mixed_gpu_lease_signal_outcomes_preserve_only_failed_obligation() {
        let mut state = CompositorState::default();
        let obligations = vec![
            scripted_dmabuf_release(502, 502, [true]),
            scripted_dmabuf_release(503, 503, [false, true]),
            scripted_dmabuf_release(504, 504, [true]),
        ];
        for obligation in &obligations {
            state.queue_dmabuf_buffer_release(obligation.clone());
        }
        let batch = state.take_frame_batch_for_render(502);
        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(52).unwrap());
        assert_eq!(
            state.transfer_frame_batch_dmabuf_releases_to_gpu_lease(batch, lease),
            3
        );
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 2);
        assert_eq!(state.explicit_release_signal_retry_count(), 1);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 2);

        assert_eq!(state.service_explicit_release_signal_retries().completed, 1);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 3);
    }

    #[test]
    fn presentation_batch_can_capture_kms_held_debt_for_retiring_flip() {
        let mut state = CompositorState::default();
        let owner = state.kms_buffer_owners.acquire(708);
        state
            .deferred_dmabuf_buffer_releases
            .push(test_dmabuf_release_for_buffer(708, 708));
        assert_eq!(state.retryable_deferred_dmabuf_release_count(), 0);
        let batch = state.take_frame_batch_for_render(708);
        assert_eq!(
            state.frame_batches[&batch]
                .dmabuf_releases_to_complete_on_present
                .len(),
            1
        );
        drop(owner);
        let frame = state.frame_batches.remove(&batch).unwrap();
        state.complete_frame_batch_releases(batch, frame);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn terminal_release_waits_for_all_kms_owners_and_retries_after_retirement() {
        let mut state = CompositorState::default();
        let owners = state.kms_buffer_owners.clone();
        let primary = owners.acquire(707);
        let overlay = owners.acquire(707);
        state.queue_dmabuf_buffer_release(test_dmabuf_release_for_buffer(707, 707));
        let batch = state.take_frame_batch_for_render(707);
        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(75).unwrap());
        assert_eq!(
            state.transfer_frame_batch_dmabuf_releases_to_gpu_lease(batch, lease),
            1
        );
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 0);
        assert_eq!(state.buffer_release_metrics.kms_release_blocks, 1);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(state.retryable_deferred_dmabuf_release_count(), 0);
        drop(primary);
        assert_eq!(state.retryable_deferred_dmabuf_release_count(), 0);
        drop(overlay);
        assert_eq!(state.retryable_deferred_dmabuf_release_count(), 1);
        let retry = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(76).unwrap());
        assert_eq!(
            state.transfer_deferred_dmabuf_releases_to_gpu_lease(retry),
            1
        );
        assert_eq!(state.complete_dmabuf_gpu_release_lease(retry), 1);
    }

    #[test]
    fn direct_failed_release_is_reowned_without_completion_credit() {
        let mut state = CompositorState::default();
        let obligation = scripted_dmabuf_release(505, 505, [false, true]);

        assert!(matches!(
            state.complete_dmabuf_release(
                CompositorFrameBatchId::for_shutdown(),
                0,
                obligation.clone(),
            ),
            DmabufReleaseCompletion::SignalRetry
        ));
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert!(state.buffer_release_is_owned(&obligation));
        assert_eq!(state.service_explicit_release_signal_retries().completed, 1);
    }

    #[test]
    fn reactivated_exact_token_is_reclassified_to_proof_required_debt() {
        let mut state = CompositorState::default();
        let obligation = scripted_dmabuf_release(506, 506, [false, true]);
        state.queue_dmabuf_buffer_release(obligation.clone());
        let batch = state.take_frame_batch_for_render(506);
        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(53).unwrap());
        assert_eq!(
            state.transfer_frame_batch_dmabuf_releases_to_gpu_lease(batch, lease),
            1
        );
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 0);
        state.active_dmabuf_buffers.insert(506, obligation.clone());

        let result = state.service_explicit_release_signal_retries();
        assert_eq!(result.requeued_current, 1);
        assert_eq!(result.remaining, 0);
        assert_eq!(state.deferred_dmabuf_release_count(), 1);
        assert_eq!(state.explicit_release_signal_retry_count(), 0);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
    }

    #[test]
    fn reactivation_invalidates_signal_only_proof_before_retry_deadline() {
        let mut state = CompositorState::default();
        let retired = scripted_dmabuf_release(508, 508, [false, true]);
        assert!(matches!(
            state.complete_dmabuf_release(
                CompositorFrameBatchId::for_shutdown(),
                0,
                retired.clone(),
            ),
            DmabufReleaseCompletion::SignalRetry
        ));

        let reactivated = same_explicit_token_for_buffer(&retired, 509);
        state.active_dmabuf_buffers.insert(77, reactivated.clone());
        assert!(state.reclassify_reactivated_dmabuf_release(&reactivated));
        assert!(state.dmabuf_release_token_is_active(&reactivated));
        assert_eq!(state.explicit_release_signal_retry_count(), 0);
        assert_eq!(state.deferred_dmabuf_release_count(), 1);

        state.active_dmabuf_buffers.remove(&77);
        let result = state.service_explicit_release_signal_retries();
        assert_eq!(result.attempted, 0);
        assert_eq!(result.completed, 0);
        assert_eq!(state.explicit_release_signal_retry_count(), 0);
        assert_eq!(state.deferred_dmabuf_release_count(), 1);
        assert_eq!(
            state.deferred_dmabuf_buffer_releases[0].buffer_id.get(),
            509
        );

        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(54).unwrap());
        assert_eq!(
            state.transfer_deferred_dmabuf_releases_to_gpu_lease(lease),
            1
        );
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 1);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn reactivation_of_a_distinct_explicit_token_keeps_signal_retry_owned() {
        let mut state = CompositorState::default();
        let retired = scripted_dmabuf_release(510, 510, [false, true]);
        assert!(matches!(
            state.complete_dmabuf_release(
                CompositorFrameBatchId::for_shutdown(),
                0,
                retired.clone(),
            ),
            DmabufReleaseCompletion::SignalRetry
        ));

        let distinct = match &retired.release {
            SurfaceBufferRelease::ExplicitSync(point) => DmabufReleaseObligation {
                buffer_id: BufferId::for_tests(511),
                release: SurfaceBufferRelease::ExplicitSync(ExplicitSyncPoint {
                    timeline: point.timeline.clone(),
                    point: point.point.saturating_add(1),
                    signal_script: point.signal_script.clone(),
                }),
            },
            SurfaceBufferRelease::WlBuffer(_) => unreachable!(),
        };
        state.active_dmabuf_buffers.insert(78, distinct.clone());

        assert!(!state.reclassify_reactivated_dmabuf_release(&distinct));
        assert_eq!(state.explicit_release_signal_retry_count(), 1);
        assert_eq!(state.deferred_dmabuf_release_count(), 0);
    }

    fn same_explicit_token_for_buffer(
        obligation: &DmabufReleaseObligation,
        buffer_id: u64,
    ) -> DmabufReleaseObligation {
        match &obligation.release {
            SurfaceBufferRelease::ExplicitSync(point) => DmabufReleaseObligation {
                buffer_id: BufferId::for_tests(buffer_id),
                release: SurfaceBufferRelease::ExplicitSync(ExplicitSyncPoint {
                    timeline: point.timeline.clone(),
                    point: point.point,
                    signal_script: point.signal_script.clone(),
                }),
            },
            SurfaceBufferRelease::WlBuffer(_) => unreachable!(),
        }
    }

    #[test]
    fn signal_retry_ownership_is_distinct_from_other_points_and_duplicate_safe() {
        let mut state = CompositorState::default();
        let failed = scripted_dmabuf_release(507, 507, [false]);
        let distinct = scripted_dmabuf_release(507, 508, [true]);
        assert!(matches!(
            state.complete_dmabuf_release(
                CompositorFrameBatchId::for_shutdown(),
                0,
                failed.clone(),
            ),
            DmabufReleaseCompletion::SignalRetry
        ));
        state.queue_dmabuf_buffer_release(failed.clone());
        state.queue_dmabuf_buffer_release(distinct);

        assert_eq!(state.explicit_release_signal_retry_count(), 1);
        assert_eq!(state.pending_dmabuf_release_count(), 1);
        assert_eq!(
            state
                .buffer_release_metrics
                .buffer_release_duplicate_attempts,
            1
        );
        assert!(state.buffer_release_is_owned(&failed));
    }

    #[test]
    fn one_gpu_release_lease_completes_multiple_retired_obligations() {
        let mut state = CompositorState::default();
        for point in 450..454 {
            state.queue_dmabuf_buffer_release(test_dmabuf_release(point));
        }
        let batch = state.take_frame_batch_for_render(454);
        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(3).unwrap());

        assert_eq!(
            state.transfer_frame_batch_dmabuf_releases_to_gpu_lease(batch, lease),
            4
        );
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 4);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 4);
    }

    #[test]
    fn no_visual_change_defers_release_until_a_gpu_proof_is_available() {
        let mut state = CompositorState::default();
        state.queue_dmabuf_buffer_release(test_dmabuf_release(454));
        let no_visual_batch = state.take_frame_batch_for_render(455);
        state.complete_no_visual_change_frame_batch(no_visual_batch);

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(state.deferred_dmabuf_buffer_releases.len(), 1);
        assert!(!state.has_unowned_frame_work());

        let retry_batch = state.take_frame_batch_for_render(456);
        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(4).unwrap());
        assert_eq!(
            state.transfer_frame_batch_dmabuf_releases_to_gpu_lease(retry_batch, lease),
            1
        );
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 1);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn deferred_release_retry_transfers_without_creating_visual_batch_work() {
        let mut state = CompositorState::default();
        state.queue_dmabuf_buffer_release(test_dmabuf_release(457));
        let no_visual_batch = state.take_frame_batch_for_render(458);
        state.complete_no_visual_change_frame_batch(no_visual_batch);
        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(5).unwrap());

        assert_eq!(state.deferred_dmabuf_release_count(), 1);
        assert_eq!(
            state.transfer_deferred_dmabuf_releases_to_gpu_lease(lease),
            1
        );
        assert_eq!(state.deferred_dmabuf_release_count(), 0);
        assert!(!state.has_unowned_frame_work());
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 1);
    }

    #[test]
    fn gpu_release_lease_requeues_when_exact_token_is_current_again() {
        let mut state = CompositorState::default();
        let obligation = test_dmabuf_release(451);
        state.queue_dmabuf_buffer_release(obligation.clone());
        let batch = state.take_frame_batch_for_render(46);
        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(2).unwrap());
        assert_eq!(
            state.transfer_frame_batch_dmabuf_releases_to_gpu_lease(batch, lease),
            1
        );
        state.active_dmabuf_buffers.insert(99, obligation.clone());

        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 0);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(state.deferred_dmabuf_buffer_releases.len(), 1);
        assert!(state.deferred_dmabuf_buffer_releases[0].same_release_token(&obligation));
    }

    #[test]
    fn gpu_requeued_current_token_stays_protected_through_a_later_pageflip() {
        let mut state = CompositorState::default();
        let obligation = test_dmabuf_release(452);
        state.queue_dmabuf_buffer_release(obligation.clone());
        let batch = state.take_frame_batch_for_render(47);
        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(6).unwrap());
        assert_eq!(
            state.transfer_frame_batch_dmabuf_releases_to_gpu_lease(batch, lease),
            1
        );
        state.complete_no_visual_change_frame_batch(batch);
        state.active_dmabuf_buffers.insert(99, obligation.clone());

        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 0);
        let ordinary = state.take_frame_batch_for_render(48);
        assert_eq!(state.frame_batch_dmabuf_release_count(ordinary), 0);
        state.complete_presented_frame_batch(
            48,
            ordinary,
            FramePresentation::software_now(state.presentation_clock).unwrap(),
        );

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(state.deferred_dmabuf_buffer_releases.len(), 1);
        assert_eq!(
            state
                .buffer_release_metrics
                .dmabuf_release_terminal_revalidated,
            1
        );
        assert_eq!(
            state
                .buffer_release_metrics
                .dmabuf_release_terminal_requeued_current,
            1
        );
        assert!(state.dmabuf_release_token_is_active(&obligation));

        state.active_dmabuf_buffers.remove(&99);
        let final_batch = state.take_frame_batch_for_render(49);
        state.complete_presented_frame_batch(
            49,
            final_batch,
            FramePresentation::software_now(state.presentation_clock).unwrap(),
        );
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
    }

    #[test]
    fn frame_batch_pageflip_revalidates_a_token_that_becomes_current_after_capture() {
        let mut state = CompositorState::default();
        let obligation = test_dmabuf_release(453);
        state.queue_dmabuf_buffer_release(obligation.clone());
        let batch = state.take_frame_batch_for_render(50);
        state.active_dmabuf_buffers.insert(100, obligation.clone());

        state.complete_presented_frame_batch(
            50,
            batch,
            FramePresentation::software_now(state.presentation_clock).unwrap(),
        );

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(state.deferred_dmabuf_buffer_releases.len(), 1);
        assert!(state.dmabuf_release_token_is_active(&obligation));
    }

    #[test]
    fn distinct_explicit_release_token_remains_releasable_while_same_buffer_is_current() {
        let mut state = CompositorState::default();
        let first = test_dmabuf_release(454);
        let second = match &first.release {
            SurfaceBufferRelease::ExplicitSync(point) => DmabufReleaseObligation {
                buffer_id: first.buffer_id,
                release: SurfaceBufferRelease::ExplicitSync(ExplicitSyncPoint {
                    timeline: point.timeline.clone(),
                    point: 455,
                    signal_script: None,
                }),
            },
            SurfaceBufferRelease::WlBuffer(_) => unreachable!(),
        };
        state.queue_dmabuf_buffer_release(first.clone());
        let batch = state.take_frame_batch_for_render(51);
        state.active_dmabuf_buffers.insert(101, second.clone());

        state.complete_presented_frame_batch(
            51,
            batch,
            FramePresentation::software_now(state.presentation_clock).unwrap(),
        );

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 1);
        assert!(state.dmabuf_release_token_is_active(&second));
        assert!(!state.dmabuf_release_token_is_active(&first));
    }

    #[test]
    fn deferred_transfer_skips_current_tokens_but_retries_inactive_tokens() {
        let mut state = CompositorState::default();
        let obligations = (460..464).map(test_dmabuf_release).collect::<Vec<_>>();
        for obligation in &obligations {
            state.queue_dmabuf_buffer_release(obligation.clone());
        }
        let batch = state.take_frame_batch_for_render(52);
        state.complete_no_visual_change_frame_batch(batch);
        state
            .active_dmabuf_buffers
            .insert(102, obligations[0].clone());
        state
            .active_dmabuf_buffers
            .insert(103, obligations[2].clone());
        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(7).unwrap());

        assert_eq!(state.retryable_deferred_dmabuf_release_count(), 2);
        assert_eq!(
            state.transfer_deferred_dmabuf_releases_to_gpu_lease(lease),
            2
        );
        assert_eq!(state.deferred_dmabuf_release_count(), 2);
        assert_eq!(state.complete_dmabuf_gpu_release_lease(lease), 2);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 2);
        assert!(state.dmabuf_release_token_is_active(&obligations[0]));
        assert!(state.dmabuf_release_token_is_active(&obligations[2]));
        assert_eq!(state.deferred_dmabuf_release_count(), 2);
    }

    #[test]
    fn deferred_capture_preserves_order_and_reuses_current_queue() {
        let mut state = CompositorState::default();
        let obligations = (470..475).map(test_dmabuf_release).collect::<Vec<_>>();
        state.deferred_dmabuf_buffer_releases = obligations[..4].to_vec();
        let capacity = state.deferred_dmabuf_buffer_releases.capacity();
        let allocation = state.deferred_dmabuf_buffer_releases.as_ptr();
        for (surface, index) in [(201, 0), (202, 1), (203, 2), (204, 3)] {
            state
                .active_dmabuf_buffers
                .insert(surface, obligations[index].clone());
        }

        let lease = DmabufGpuReleaseLeaseId::new(NonZeroU64::new(71).unwrap());
        assert_eq!(
            state.transfer_deferred_dmabuf_releases_to_gpu_lease(lease),
            0
        );
        assert!(!state.dmabuf_gpu_release_leases.contains_key(&lease));
        assert_eq!(state.deferred_dmabuf_buffer_releases.capacity(), capacity);
        assert_eq!(state.deferred_dmabuf_buffer_releases.as_ptr(), allocation);

        state.active_dmabuf_buffers.remove(&202);
        state.active_dmabuf_buffers.remove(&204);
        state.queue_dmabuf_buffer_release(obligations[4].clone());
        let batch = state.take_frame_batch_for_render(55);
        assert_eq!(
            test_dmabuf_points(&state.deferred_dmabuf_buffer_releases),
            vec![470, 472]
        );
        assert_eq!(state.deferred_dmabuf_buffer_releases.as_ptr(), allocation);
        assert_eq!(
            test_dmabuf_points(&state.frame_batches[&batch].dmabuf_releases_to_complete_on_present),
            vec![471, 473, 474]
        );
        let presentation = FramePresentation::software_now(state.presentation_clock).unwrap();
        state.complete_presented_frame_batch(55, batch, presentation);
        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 3);
        assert_eq!(state.deferred_dmabuf_release_count(), 2);
    }

    #[test]
    fn safe_abandonment_revalidates_a_current_release_token() {
        let mut state = CompositorState::default();
        let obligation = test_dmabuf_release(465);
        state.queue_dmabuf_buffer_release(obligation.clone());
        let batch = state.take_frame_batch_for_render(53);
        state.active_dmabuf_buffers.insert(104, obligation.clone());

        state.complete_frame_batch_after_safe_abandonment(
            batch,
            FrameBatchDiscardReason::OutputDestroyed,
        );

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(state.deferred_dmabuf_release_count(), 1);
        assert!(state.dmabuf_release_token_is_active(&obligation));
    }

    #[test]
    fn direct_presentation_revalidates_a_current_release_token() {
        let mut state = CompositorState::default();
        let obligation = test_dmabuf_release(466);
        state.queue_dmabuf_buffer_release(obligation.clone());
        let batch = state.take_frame_batch_for_render(54);
        state.active_dmabuf_buffers.insert(105, obligation.clone());
        let presentation =
            FramePresentation::synchronized(state.presentation_clock, 2, 0, 1).unwrap();

        state.complete_direct_presented_frame_batch(54, batch, 7, presentation);

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(state.deferred_dmabuf_release_count(), 1);
        assert!(state.dmabuf_release_token_is_active(&obligation));
    }

    #[test]
    fn adversarial_three_buffer_client_completes_one_thousand_presentations() {
        let mut state = CompositorState::default();
        let mut reusable = [false, true, true];
        let mut current = 0usize;
        let mut next_release_point = 1_000u64;

        for frame_id in 1..=1_000 {
            let mut released_this_frame = Vec::with_capacity(2);
            for _ in 0..2 {
                let Some(next) = reusable.iter().position(|available| *available) else {
                    panic!("three-buffer client starved before presentation {frame_id}");
                };
                reusable[next] = false;
                released_this_frame.push(current);
                current = next;
                state.queue_dmabuf_buffer_release(test_dmabuf_release(next_release_point));
                next_release_point += 1;
            }

            let completed_before = state.buffer_release_metrics.buffer_releases_completed;
            let batch = state.take_frame_batch_for_render(frame_id);
            state.complete_presented_frame_batch(
                frame_id,
                batch,
                FramePresentation::software_now(state.presentation_clock).unwrap(),
            );
            assert_eq!(
                state.buffer_release_metrics.buffer_releases_completed - completed_before,
                released_this_frame.len() as u64
            );
            for released in released_this_frame {
                reusable[released] = true;
            }
            reusable[current] = false;
        }

        assert_eq!(state.buffer_release_metrics.buffer_releases_captured, 2_000);
        assert_eq!(
            state.buffer_release_metrics.buffer_releases_completed,
            2_000
        );
        assert_eq!(
            state
                .buffer_release_metrics
                .buffer_release_duplicate_attempts,
            0
        );
        assert!(state.frame_batches.is_empty());
        assert!(state.pending_dmabuf_buffer_releases.is_empty());
    }

    fn terminal_callback_batch() -> (CompositorState, CompositorFrameBatchId) {
        let mut state = CompositorState::default();
        let batch = state.take_frame_batch_for_render(900);
        (state, batch)
    }

    #[test]
    fn no_visual_change_checks_callbacks_before_batch_removal() {
        let (mut state, batch) = terminal_callback_batch();

        assert_eq!(
            state.prepare_terminal_callback_ownership(
                batch,
                TerminalCallbackDisposition::NoVisualChange,
            ),
            TerminalCallbackOwnership::None
        );
        assert!(state.frame_batches.contains_key(&batch));
        state.complete_no_visual_change_frame_batch(batch);
        assert!(!state.frame_batches.contains_key(&batch));
    }

    #[test]
    fn retryable_rejection_validates_callback_transfer_target() {
        let (mut state, batch) = terminal_callback_batch();

        assert_eq!(
            state.prepare_terminal_callback_ownership(
                batch,
                TerminalCallbackDisposition::Retryable,
            ),
            TerminalCallbackOwnership::None
        );
        state.restore_frame_batch_after_render_failure(batch);
        assert!(!state.frame_batches.contains_key(&batch));
    }

    #[test]
    fn safe_abandonment_checks_callbacks_before_cancellation() {
        let (mut state, batch) = terminal_callback_batch();

        assert_eq!(
            state.prepare_terminal_callback_ownership(
                batch,
                TerminalCallbackDisposition::Cancelled,
            ),
            TerminalCallbackOwnership::None
        );
        state.complete_frame_batch_after_safe_abandonment(
            batch,
            FrameBatchDiscardReason::OutputDestroyed,
        );
    }

    #[test]
    fn shutdown_retries_signal_debt_once_and_keeps_failed_owner_observable() {
        let mut state = CompositorState::default();
        let obligation = scripted_dmabuf_release(505, 506, [false, false, true]);
        state.queue_dmabuf_buffer_release(obligation.clone());

        state.release_client_buffers_for_shutdown();

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(
            state
                .buffer_release_metrics
                .explicit_release_signal_failures,
            1
        );
        assert_eq!(state.explicit_release_signal_retry_count(), 1);
        assert!(state.buffer_release_is_owned(&obligation));

        state.release_client_buffers_for_shutdown();

        assert_eq!(state.buffer_release_metrics.buffer_releases_completed, 0);
        assert_eq!(
            state
                .buffer_release_metrics
                .explicit_release_signal_failures,
            2
        );
        assert_eq!(state.explicit_release_signal_retry_count(), 1);
        assert_eq!(
            state
                .buffer_release_metrics
                .buffer_release_duplicate_attempts,
            0
        );
    }

    #[test]
    fn disconnect_checks_callbacks_before_owner_removal() {
        let (mut state, batch) = terminal_callback_batch();

        assert_eq!(
            state.prepare_terminal_callback_ownership(
                batch,
                TerminalCallbackDisposition::Cancelled,
            ),
            TerminalCallbackOwnership::None
        );
    }

    #[test]
    fn presented_transaction_checks_callbacks_before_completion() {
        let (mut state, batch) = terminal_callback_batch();

        assert_eq!(
            state.prepare_terminal_callback_ownership(
                batch,
                TerminalCallbackDisposition::Presented,
            ),
            TerminalCallbackOwnership::None
        );
    }

    #[test]
    fn injected_terminal_callback_leak_increments_alarm() {
        let mut state = CompositorState::default();
        let missing_batch =
            CompositorFrameBatchId::new(std::num::NonZeroU64::new(901).expect("test batch ID"));

        assert!(matches!(
            state.prepare_terminal_callback_ownership(
                missing_batch,
                TerminalCallbackDisposition::Presented,
            ),
            TerminalCallbackOwnership::Leaked {
                owner,
                unresolved: 0,
                reason: TerminalCallbackLeakReason::MissingBatch,
            } if owner == missing_batch
        ));
    }

    #[test]
    fn callback_count_mismatch_increments_leak_alarm() {
        let (mut state, batch) = terminal_callback_batch();
        state
            .frame_batches
            .get_mut(&batch)
            .expect("terminal callback batch")
            .callback_settlement
            .originally_owned = 1;

        assert!(matches!(
            state.prepare_terminal_callback_ownership(
                batch,
                TerminalCallbackDisposition::Presented,
            ),
            TerminalCallbackOwnership::Leaked {
                owner,
                unresolved: 0,
                reason: TerminalCallbackLeakReason::CountMismatch,
            } if owner == batch
        ));
    }

    #[test]
    fn valid_callback_transfer_does_not_increment_alarm() {
        let (mut state, batch) = terminal_callback_batch();

        assert_eq!(
            state.prepare_terminal_callback_ownership(
                batch,
                TerminalCallbackDisposition::Retryable,
            ),
            TerminalCallbackOwnership::None
        );
    }

    #[test]
    fn callback_leak_check_runs_exactly_once() {
        let (mut state, batch) = terminal_callback_batch();

        let first = state
            .prepare_terminal_callback_ownership(batch, TerminalCallbackDisposition::Presented);
        let second = state
            .prepare_terminal_callback_ownership(batch, TerminalCallbackDisposition::Presented);
        assert_eq!(first, second);
    }

    #[test]
    fn callback_owner_terminal_check_is_prepared_once() {
        let (mut state, batch) = terminal_callback_batch();

        assert_eq!(
            state.prepare_terminal_callback_ownership(
                batch,
                TerminalCallbackDisposition::Presented,
            ),
            TerminalCallbackOwnership::None
        );
    }
}
