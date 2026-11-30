use super::*;

#[test]
fn reusable_framebuffer_proof_checks_split_pool_and_framebuffer_identity() {
    let physical = (0..EXPLICIT_OUTPUT_SLOT_CAPACITY)
        .map(|index| (OutputSlotId::new(index as u8).unwrap(), 7))
        .collect::<Vec<_>>();
    let render = physical.clone();
    let framebuffer = FramebufferId::new(81).unwrap();
    let current_slot = OutputSlotId::new(1).unwrap();

    assert_eq!(
        prove_reusable_compositor_framebuffer(
            &physical,
            &render,
            7,
            7,
            current_slot,
            true,
            framebuffer,
            Some(framebuffer),
            1920,
            1080,
        )
        .unwrap(),
        ReusableAtomicCompositorFramebuffer {
            framebuffer,
            slot: current_slot,
            pool_generation: 7,
            swapchain_pool_generation: 7,
            framebuffer_sidecar: Some(framebuffer),
            width: 1920,
            height: 1080,
        }
    );
    assert!(
        prove_reusable_compositor_framebuffer(
            &physical,
            &render,
            8,
            8,
            current_slot,
            true,
            framebuffer,
            None,
            1920,
            1080,
        )
        .is_err()
    );
    let mut mismatched_render = render.clone();
    mismatched_render[1].1 = 6;
    assert!(
        prove_reusable_compositor_framebuffer(
            &physical,
            &mismatched_render,
            7,
            7,
            current_slot,
            true,
            framebuffer,
            None,
            1920,
            1080,
        )
        .is_err()
    );
    assert!(
        prove_reusable_compositor_framebuffer(
            &physical,
            &render,
            7,
            7,
            current_slot,
            true,
            framebuffer,
            Some(FramebufferId::new(82).unwrap()),
            1920,
            1080,
        )
        .is_err()
    );
    assert!(
        prove_reusable_compositor_framebuffer(
            &physical,
            &render,
            7,
            6,
            current_slot,
            true,
            framebuffer,
            None,
            1920,
            1080,
        )
        .is_err()
    );
    assert!(
        prove_reusable_compositor_framebuffer(
            &physical,
            &render,
            7,
            7,
            current_slot,
            false,
            framebuffer,
            None,
            1920,
            1080,
        )
        .is_err()
    );
}

#[test]
fn reusable_storage_unavailability_is_classified_without_becoming_an_error() {
    assert_eq!(
        reusable_storage_availability(false, false).unwrap(),
        ReusableStorageAvailability::Unavailable(
            ReusableStorageUnavailableReason::PhysicalPoolUnavailable
        ),
    );
    assert_eq!(
        reusable_storage_availability(true, false).unwrap(),
        ReusableStorageAvailability::Unavailable(
            ReusableStorageUnavailableReason::SwapchainUnavailable
        ),
    );
    assert_eq!(
        reusable_storage_availability(true, true).unwrap(),
        ReusableStorageAvailability::Available,
    );
    assert_eq!(
        reusable_storage_availability(false, true)
            .unwrap_err()
            .to_string(),
        "active Atomic swapchain has no physical output pool",
    );
}
