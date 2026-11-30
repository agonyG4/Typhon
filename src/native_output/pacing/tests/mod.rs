
use super::*;
use std::time::Instant;

fn ticket_frame_id(ticket: Option<WorkerPacingTicket>) -> Option<NativeOutputFrameId> {
    ticket.map(WorkerPacingTicket::frame_id)
}

fn predictive_physical_identity(
    frame_id: u64,
    render_generation: u64,
) -> OutputFrameIdentitySnapshot {
    OutputFrameIdentitySnapshot {
        output_id: oblivion_one::core::OutputId::from_raw(1).unwrap(),
        frame_id,
        protocol_batch_id: oblivion_one::compositor::CompositorFrameBatchId::new(
            std::num::NonZeroU64::new(frame_id).unwrap(),
        ),
        transaction_id: crate::native_output::OutputTransactionId::new(
            std::num::NonZeroU64::new(frame_id).unwrap(),
        ),
        slot: crate::native_output::scanout::OutputSlotId::new(1).unwrap(),
        framebuffer_id: oblivion_one::native::kms::FramebufferId::new(frame_id as u32).unwrap(),
        render_generation,
        pool_generation: 1,
        reservation: crate::native_output::presentation::transaction::test_deferred_o1_reservation(
        ),
    }
}

mod ownership_and_basics;
mod presentation_and_cadence;
mod ready_and_lifecycle;
mod worker_ownership;
