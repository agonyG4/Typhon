use super::*;

#[test]
fn cursor_control_storm_keeps_only_the_newest_unobserved_image() {
    let mut transport = AtomicRenderTransport::Worker(AtomicRenderWorkerHandle::test_handle());
    let mut pending = Vec::new();
    let mut epoch = 0;
    let mut overflowed = false;
    let mut newest = None;

    for revision in 0..64 {
        let image = cursor_image(revision);
        queue_worker_control(
            &mut transport,
            &mut pending,
            &mut epoch,
            &mut overflowed,
            AtomicRenderControl::SetCursorImage(std::sync::Arc::clone(&image)),
        )
        .expect("unobserved cursor revisions coalesce");
        newest = Some(image);
    }

    assert!(!overflowed);
    assert_eq!(pending.len(), 1);
    assert_eq!(epoch, 1, "replacement must not consume a new revision");
    let AtomicRenderControl::SetCursorImage(pending_image) = &pending[0].control else {
        panic!("the newest cursor image remains pending");
    };
    assert!(std::sync::Arc::ptr_eq(
        pending_image,
        newest.as_ref().expect("at least one cursor revision")
    ));
}

#[test]
fn material_control_storm_keeps_only_the_newest_complete_generation() {
    let mut transport = AtomicRenderTransport::Worker(AtomicRenderWorkerHandle::test_handle());
    let mut pending = Vec::new();
    let mut epoch = 0;
    let mut overflowed = false;
    let mut newest_revision = 0;

    for revision in 1..=64 {
        let generation = material_generation(revision);
        queue_worker_control(
            &mut transport,
            &mut pending,
            &mut epoch,
            &mut overflowed,
            AtomicRenderControl::PublishMaterialEffectGeneration(generation),
        )
        .expect("unobserved material generations coalesce");
        newest_revision = revision;
    }

    assert!(!overflowed);
    assert_eq!(pending.len(), 1);
    assert_eq!(epoch, 1);
    let AtomicRenderControl::PublishMaterialEffectGeneration(pending_generation) =
        &pending[0].control
    else {
        panic!("the newest material generation remains pending");
    };
    assert_eq!(pending_generation.generation, newest_revision);
}

#[test]
fn presented_damage_invalidation_storm_folds_to_one_unobserved_revision() {
    let mut transport = AtomicRenderTransport::Worker(AtomicRenderWorkerHandle::test_handle());
    let mut pending = Vec::new();
    let mut epoch = 0;
    let mut overflowed = false;

    for _ in 0..64 {
        queue_worker_control(
            &mut transport,
            &mut pending,
            &mut epoch,
            &mut overflowed,
            AtomicRenderControl::InvalidatePresentedDamageHistory,
        )
        .expect("unobserved damage invalidations fold together");
    }

    assert!(!overflowed);
    assert_eq!(pending.len(), 1);
    assert_eq!(epoch, 1);
    assert!(matches!(
        &pending[0].control,
        AtomicRenderControl::InvalidatePresentedDamageHistory
    ));
}

#[test]
fn reuse_damage_invalidation_is_queued_before_any_worker_acknowledgement() {
    let mut transport = AtomicRenderTransport::Worker(AtomicRenderWorkerHandle::test_handle());
    let mut pending = Vec::new();
    let mut epoch = 0;
    let mut overflowed = false;

    queue_worker_control(
        &mut transport,
        &mut pending,
        &mut epoch,
        &mut overflowed,
        AtomicRenderControl::InvalidatePresentedDamageHistory,
    )
    .expect("precommit damage invalidation is accepted into the ordered lane");

    assert!(!overflowed);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].epoch, 1);
    assert_eq!(epoch, 1);
    assert!(matches!(
        &pending[0].control,
        AtomicRenderControl::InvalidatePresentedDamageHistory
    ));
}

#[test]
fn mixed_revision_storm_keeps_latest_payloads_in_last_occurrence_order() {
    let mut transport = AtomicRenderTransport::Worker(AtomicRenderWorkerHandle::test_handle());
    let mut pending = Vec::new();
    let mut epoch = 7;
    let mut overflowed = false;
    let cursor_c3 = cursor_image(3);
    let material_m2 = material_generation(2);

    for control in [
        AtomicRenderControl::PublishMaterialEffectGeneration(material_generation(1)),
        AtomicRenderControl::SetCursorImage(cursor_image(1)),
        AtomicRenderControl::InvalidatePresentedDamageHistory,
        AtomicRenderControl::SetCursorImage(cursor_image(2)),
        AtomicRenderControl::PublishMaterialEffectGeneration(material_generation(2)),
        AtomicRenderControl::InvalidatePresentedDamageHistory,
        AtomicRenderControl::SetCursorImage(std::sync::Arc::clone(&cursor_c3)),
    ] {
        queue_worker_control(
            &mut transport,
            &mut pending,
            &mut epoch,
            &mut overflowed,
            control,
        )
        .expect("mixed unobserved revisions coalesce");
    }

    assert!(!overflowed);
    assert_eq!(pending.len(), 3);
    assert_eq!(
        pending
            .iter()
            .map(|control| control.epoch)
            .collect::<Vec<_>>(),
        vec![8, 9, 10]
    );
    assert_eq!(epoch, 10);
    assert!(matches!(
        &pending[0].control,
        AtomicRenderControl::PublishMaterialEffectGeneration(generation)
            if generation.generation == material_m2.generation
    ));
    assert!(matches!(
        &pending[1].control,
        AtomicRenderControl::InvalidatePresentedDamageHistory
    ));
    assert!(matches!(
        &pending[2].control,
        AtomicRenderControl::SetCursorImage(image)
            if std::sync::Arc::ptr_eq(image, &cursor_c3)
    ));
    assert!(validate_render_control_batch(7, &pending, 10).is_ok());
}

#[test]
fn ordered_controls_split_revision_segments_for_cursor_and_material_state() {
    let mut transport = AtomicRenderTransport::Worker(AtomicRenderWorkerHandle::test_handle());
    let mut pending = Vec::new();
    let mut epoch = 0;
    let mut overflowed = false;
    let cursor_c1 = cursor_image(1);
    let cursor_c2 = cursor_image(2);
    let material_m1 = material_generation(1);
    let material_m2 = material_generation(2);

    for control in [
        AtomicRenderControl::SetCursorImage(std::sync::Arc::clone(&cursor_c1)),
        AtomicRenderControl::FrameSwapFailed,
        AtomicRenderControl::SetCursorImage(std::sync::Arc::clone(&cursor_c2)),
        AtomicRenderControl::PublishMaterialEffectGeneration(material_m1.clone()),
        AtomicRenderControl::FrameSwapFailed,
        AtomicRenderControl::PublishMaterialEffectGeneration(material_m2.clone()),
    ] {
        queue_worker_control(
            &mut transport,
            &mut pending,
            &mut epoch,
            &mut overflowed,
            control,
        )
        .expect("ordered barriers preserve both state revisions");
    }

    assert!(!overflowed);
    assert_eq!(pending.len(), 6);
    assert!(matches!(
        &pending[0].control,
        AtomicRenderControl::SetCursorImage(image)
            if std::sync::Arc::ptr_eq(image, &cursor_c1)
    ));
    assert!(matches!(
        &pending[1].control,
        AtomicRenderControl::FrameSwapFailed
    ));
    assert!(matches!(
        &pending[2].control,
        AtomicRenderControl::SetCursorImage(image)
            if std::sync::Arc::ptr_eq(image, &cursor_c2)
    ));
    assert!(matches!(
        &pending[3].control,
        AtomicRenderControl::PublishMaterialEffectGeneration(generation)
            if generation.generation == material_m1.generation
    ));
    assert!(matches!(
        &pending[4].control,
        AtomicRenderControl::FrameSwapFailed
    ));
    assert!(matches!(
        &pending[5].control,
        AtomicRenderControl::PublishMaterialEffectGeneration(generation)
            if generation.generation == material_m2.generation
    ));
}

#[test]
fn effect_registry_publication_barriers_material_generation_coalescing() {
    let mut transport = AtomicRenderTransport::Worker(AtomicRenderWorkerHandle::test_handle());
    let mut pending = Vec::new();
    let mut epoch = 0;
    let mut overflowed = false;
    let material_m1 = material_generation(1);
    let registry_r1 = material_generation(10);
    let material_m2 = material_generation(2);

    for control in [
        AtomicRenderControl::PublishMaterialEffectGeneration(material_m1.clone()),
        AtomicRenderControl::PublishEffectRegistryGeneration(registry_r1.clone()),
        AtomicRenderControl::PublishMaterialEffectGeneration(material_m2.clone()),
    ] {
        queue_worker_control(
            &mut transport,
            &mut pending,
            &mut epoch,
            &mut overflowed,
            control,
        )
        .expect("registry publication remains an ordered barrier");
    }

    assert!(!overflowed);
    assert_eq!(pending.len(), 3);
    assert!(matches!(
        &pending[0].control,
        AtomicRenderControl::PublishMaterialEffectGeneration(generation)
            if generation.generation == material_m1.generation
    ));
    assert!(matches!(
        &pending[1].control,
        AtomicRenderControl::PublishEffectRegistryGeneration(generation)
            if generation.generation == registry_r1.generation
    ));
    assert!(matches!(
        &pending[2].control,
        AtomicRenderControl::PublishMaterialEffectGeneration(generation)
            if generation.generation == material_m2.generation
    ));
}

#[test]
fn ordered_control_overflow_remains_fatal_without_dropping_pending_controls() {
    let mut transport = AtomicRenderTransport::Worker(AtomicRenderWorkerHandle::test_handle());
    let mut pending = Vec::new();
    let mut epoch = 0;
    let mut overflowed = false;

    for _ in 0..MAX_PENDING_RENDER_CONTROLS {
        queue_worker_control(
            &mut transport,
            &mut pending,
            &mut epoch,
            &mut overflowed,
            AtomicRenderControl::FrameSwapFailed,
        )
        .expect("the bounded ordered-control lane has room");
    }
    assert!(
        queue_worker_control(
            &mut transport,
            &mut pending,
            &mut epoch,
            &mut overflowed,
            AtomicRenderControl::FrameSwapFailed,
        )
        .is_err()
    );

    assert!(overflowed);
    assert_eq!(pending.len(), MAX_PENDING_RENDER_CONTROLS);
    assert_eq!(epoch, MAX_PENDING_RENDER_CONTROLS as u64);
    assert!(pending.iter().enumerate().all(|(index, control)| {
        control.epoch == index as u64 + 1
            && matches!(&control.control, AtomicRenderControl::FrameSwapFailed)
    }));
    let AtomicRenderTransport::Worker(worker) = &mut transport else {
        unreachable!();
    };
    assert!(matches!(
        worker.try_take_event().expect("read overflow eventfd"),
        Some(AtomicRenderWorkerEvent::Fatal {
            reason: "pending_control_overflow",
            ..
        })
    ));
}

#[test]
fn candidate_promotion_storm_is_bounded_and_feeds_the_next_worker_job() {
    let mut transport = AtomicRenderTransport::Worker(AtomicRenderWorkerHandle::test_handle());
    let mut pending = Vec::new();
    let mut epoch = 0;
    let mut overflowed = false;
    let mut promotion_coalesced = 0;
    let mut promotion_peak = 0;
    let cursor_before_promotion = cursor_image(100);
    let material_before_promotion = material_generation(100);

    enqueue_pending_render_control(
        &mut pending,
        &mut epoch,
        &mut promotion_coalesced,
        &mut promotion_peak,
        AtomicRenderControl::SetCursorImage(std::sync::Arc::clone(&cursor_before_promotion)),
    )
    .expect("pre-promotion cursor control queues");
    enqueue_pending_render_control(
        &mut pending,
        &mut epoch,
        &mut promotion_coalesced,
        &mut promotion_peak,
        AtomicRenderControl::PublishMaterialEffectGeneration(material_before_promotion.clone()),
    )
    .expect("pre-promotion material control queues");
    let (promotion_controls, promotion_epoch) =
        take_pending_render_controls_for_job(&mut pending, epoch, overflowed)
            .expect("PromoteCandidate takes the current reactor-owned suffix");
    assert_eq!(promotion_controls.len(), 2);
    assert!(validate_render_control_batch(0, &promotion_controls, promotion_epoch).is_ok());

    // The worker owns the promotion command now; only new reactor-owned
    // controls may change while teardown and candidate promotion run.
    let mut newest_cursor = None;
    let mut newest_material_revision = 0;
    for revision in 0..64 {
        let cursor = cursor_image(revision);
        let material = material_generation(u64::from(revision));
        queue_worker_control(
            &mut transport,
            &mut pending,
            &mut epoch,
            &mut overflowed,
            AtomicRenderControl::SetCursorImage(std::sync::Arc::clone(&cursor)),
        )
        .expect("cursor changes stay bounded during promotion");
        queue_worker_control(
            &mut transport,
            &mut pending,
            &mut epoch,
            &mut overflowed,
            AtomicRenderControl::PublishMaterialEffectGeneration(material),
        )
        .expect("material changes stay bounded during promotion");
        queue_worker_control(
            &mut transport,
            &mut pending,
            &mut epoch,
            &mut overflowed,
            AtomicRenderControl::InvalidatePresentedDamageHistory,
        )
        .expect("damage invalidations stay bounded during promotion");
        newest_cursor = Some(cursor);
        newest_material_revision = u64::from(revision);
    }
    assert!(!overflowed);
    assert!(pending.len() <= MAX_PENDING_RENDER_CONTROLS);

    // After CandidatePromoted, this is the same take path used by the
    // first ordinary worker command against the promoted render domain.
    let (post_promotion_controls, required_epoch) =
        take_pending_render_controls_for_job(&mut pending, epoch, overflowed)
            .expect("post-promotion command takes the accumulated suffix");
    assert_eq!(pending.len(), 0);
    assert_eq!(post_promotion_controls.len(), 3);
    assert_eq!(
        post_promotion_controls
            .iter()
            .map(|control| control.epoch)
            .collect::<Vec<_>>(),
        vec![
            promotion_epoch + 1,
            promotion_epoch + 2,
            promotion_epoch + 3
        ]
    );
    assert!(
        validate_render_control_batch(promotion_epoch, &post_promotion_controls, required_epoch)
            .is_ok()
    );
    assert!(matches!(
        &post_promotion_controls[0].control,
        AtomicRenderControl::SetCursorImage(image)
            if std::sync::Arc::ptr_eq(
                image,
                newest_cursor.as_ref().expect("cursor revisions were queued")
            )
    ));
    assert!(matches!(
        &post_promotion_controls[1].control,
        AtomicRenderControl::PublishMaterialEffectGeneration(generation)
            if generation.generation == newest_material_revision
    ));
    assert!(matches!(
        &post_promotion_controls[2].control,
        AtomicRenderControl::InvalidatePresentedDamageHistory
    ));
}
