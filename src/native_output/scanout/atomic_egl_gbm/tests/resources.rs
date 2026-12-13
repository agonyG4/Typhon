use super::*;

#[test]
fn render_domain_is_destroyed_before_physical_pool_release() {
    let order = RefCell::new(Vec::new());
    teardown_render_before_physical(
        || order.borrow_mut().push("render"),
        || order.borrow_mut().push("physical"),
    );
    assert_eq!(order.into_inner(), ["render", "physical"]);
}

#[derive(Default)]
struct FutureRenderAdmissionState {
    worker_busy: bool,
    render_demand: bool,
}

impl FutureRenderAdmissionState {
    fn dispatch(&mut self) {
        assert!(!self.worker_busy);
        self.worker_busy = true;
        self.render_demand = false;
    }

    fn visual_change(&mut self) {
        if self.worker_busy {
            self.render_demand = true;
        }
    }

    fn worker_completed(&mut self) -> bool {
        self.worker_busy = false;
        if self.render_demand {
            self.dispatch();
            true
        } else {
            false
        }
    }
}

#[test]
fn future_busy_worker_coalesces_many_visual_changes_to_one_newest_admission() {
    let mut state = FutureRenderAdmissionState::default();
    state.dispatch();

    for _ in 0..4 {
        state.visual_change();
    }
    assert!(state.worker_busy);
    assert!(state.render_demand);

    assert!(state.worker_completed());
    assert!(state.worker_busy);
    assert!(!state.render_demand);
    assert!(!state.worker_completed());
}

#[test]
fn empty_composited_damage_is_forced_for_unrepresented_kms_state() {
    let vsync = OutputPresentationStateKey {
        mode: OutputPresentationMode::Vsync,
        content_type: DrmContentType::Graphics,
        output_generation: 7,
    };
    let adaptive = OutputPresentationStateKey {
        mode: OutputPresentationMode::AdaptiveSync,
        ..vsync
    };
    let transitions = [
        (vsync, adaptive),
        (adaptive, vsync),
        (
            vsync,
            OutputPresentationStateKey {
                content_type: DrmContentType::Game,
                ..vsync
            },
        ),
    ];

    for (confirmed, desired) in transitions {
        let transition_required = !kms_presentation_state_is_represented(desired, confirmed, None);
        assert!(transition_required);
        let damage = damage_for_physical_presentation_state(
            &crate::native_output::NativeOutputDamage::empty(),
            transition_required,
            1920,
            1080,
        );
        assert_eq!(
            damage.kind,
            crate::native_output::NativeDamageKind::FullOutput
        );
        assert_eq!(damage.pixels, 1920 * 1080);
    }
}

#[test]
fn empty_composited_damage_stays_suppressed_when_state_is_confirmed_or_pending() {
    let confirmed = OutputPresentationStateKey {
        mode: OutputPresentationMode::Vsync,
        content_type: DrmContentType::Graphics,
        output_generation: 7,
    };
    let adaptive = OutputPresentationStateKey {
        mode: OutputPresentationMode::AdaptiveAsync,
        ..confirmed
    };

    for pending in [None, Some(confirmed), Some(adaptive)] {
        let desired = pending.unwrap_or(confirmed);
        assert!(kms_presentation_state_is_represented(
            desired, confirmed, pending
        ));
        let damage = damage_for_physical_presentation_state(
            &crate::native_output::NativeOutputDamage::empty(),
            false,
            1920,
            1080,
        );
        assert!(damage.is_empty());
    }
}

#[test]
fn direct_scanout_capability_filter_keeps_exact_opaque_rgb_pairs() {
    let xrgb = DrmFormatModifierPair {
        fourcc: DrmFormat::XRGB8888_FOURCC,
        modifier: 7,
    };
    let xbgr = DrmFormatModifierPair {
        fourcc: DrmFormat::XBGR8888_FOURCC,
        modifier: 9,
    };
    let argb = DrmFormatModifierPair {
        fourcc: DrmFormat::ARGB8888_FOURCC,
        modifier: 11,
    };
    let invalid = DrmFormatModifierPair {
        fourcc: DrmFormat::XBGR8888_FOURCC,
        modifier: DrmModifier::INVALID.0,
    };
    let feedback = EglGlesDmabufFeedback::with_scanout_tranche(
        [],
        [
            EglGlesDmabufFormat::new(DrmFormat::Xrgb8888, DrmModifier(7)),
            EglGlesDmabufFormat::new(DrmFormat::Xbgr8888, DrmModifier(9)),
            EglGlesDmabufFormat::new(DrmFormat::Argb8888, DrmModifier(11)),
        ],
    );
    let capabilities =
        discover_direct_scanout_capabilities(&[xrgb, xbgr, argb, invalid], &feedback);

    assert_eq!(
        capabilities,
        vec![
            DirectScanoutFormatCapability {
                format: xrgb.fourcc,
                modifier: xrgb.modifier,
            },
            DirectScanoutFormatCapability {
                format: xbgr.fourcc,
                modifier: xbgr.modifier,
            },
        ]
    );
}

#[test]
fn direct_scanout_10bit_capability_requires_exact_renderer_and_plane_pair() {
    let format = DrmFormat::from_fourcc(u32::from_le_bytes(*b"XB30"));
    let pair = DrmFormatModifierPair { fourcc: format.as_fourcc(), modifier: 7 };
    let wrong = DrmFormatModifierPair { modifier: 9, ..pair };
    let alpha = DrmFormat::from_fourcc(u32::from_le_bytes(*b"AB30"));
    let alpha_pair = DrmFormatModifierPair { fourcc: alpha.as_fourcc(), modifier: 7 };
    let feedback = EglGlesDmabufFeedback::with_scanout_tranche([], [
        EglGlesDmabufFormat::new(format, DrmModifier(7)),
        EglGlesDmabufFormat::new(alpha, DrmModifier(7)),
    ]);
    assert_eq!(
        discover_direct_scanout_capabilities(&[pair, wrong, alpha_pair], &feedback),
        vec![DirectScanoutFormatCapability { format: pair.fourcc, modifier: pair.modifier }],
    );
}

#[test]
fn direct_scanout_capability_filter_uses_plane_and_renderer_intersection_only() {
    let xrgb = DrmFormatModifierPair {
        fourcc: DrmFormat::XRGB8888_FOURCC,
        modifier: 7,
    };
    let xbgr = DrmFormatModifierPair {
        fourcc: DrmFormat::XBGR8888_FOURCC,
        modifier: 9,
    };
    let feedback = EglGlesDmabufFeedback::with_scanout_tranche(
        [],
        [EglGlesDmabufFormat::new(
            DrmFormat::Xrgb8888,
            DrmModifier(7),
        )],
    );
    let capabilities = discover_direct_scanout_capabilities(&[xrgb, xbgr], &feedback);

    assert_eq!(
        capabilities,
        vec![DirectScanoutFormatCapability {
            format: xrgb.fourcc,
            modifier: xrgb.modifier,
        }]
    );
}

#[test]
fn kms_presentable_client_formats_are_broader_than_direct_scanout_capabilities() {
    let argb = DrmFormatModifierPair {
        fourcc: DrmFormat::ARGB8888_FOURCC,
        modifier: 11,
    };
    let feedback = EglGlesDmabufFeedback::with_scanout_tranche(
        [],
        [EglGlesDmabufFormat::new(
            DrmFormat::Argb8888,
            DrmModifier(11),
        )],
    );

    let kms_presentable = discover_kms_presentable_client_formats(&[argb], feedback.formats());
    let direct = discover_direct_scanout_capabilities(&[argb], &feedback);

    assert_eq!(kms_presentable, vec![argb]);
    assert!(direct.is_empty());
}

#[test]
fn kms_preferred_feedback_uses_selected_renderer_set() {
    let safe = EglGlesDmabufFormat::new(DrmFormat::Xbgr8888, DrmModifier(2));
    let unsafe_modifier = EglGlesDmabufFormat::new(DrmFormat::Xbgr8888, DrmModifier(3));
    let selection = resolve_kms_preferred_dmabuf_policy(
        KmsPreferredDmabufPolicy::Force,
        "test vendor",
        &[safe, unsafe_modifier],
        &[DrmFormatModifierPair {
            fourcc: DrmFormat::XBGR8888_FOURCC,
            modifier: 2,
        }],
    );
    let feedback = EglGlesDmabufFeedback::with_scanout_tranche(
        [],
        selection.advertised_renderer_formats.clone(),
    );

    assert_eq!(feedback.formats(), &[safe]);
    assert_eq!(feedback.format_table_formats(), &[safe]);
    assert!(!feedback.advertises(DrmFormat::Xbgr8888, DrmModifier(3)));
}

#[test]
fn worker_transport_keeps_scratch_deadline_ownership_off_the_reactor() {
    let deadline = Instant::now() + Duration::from_secs(2);

    assert_eq!(
        reactor_scratch_maintenance_deadline(
            AtomicRenderTransportKind::Synchronous,
            Some(deadline),
        ),
        Some(deadline)
    );
    assert_eq!(
        reactor_scratch_maintenance_deadline(AtomicRenderTransportKind::Worker, Some(deadline),),
        None
    );
}
