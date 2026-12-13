use super::*;
use crate::compositor::{PendingDirectPreparation, PendingDirectReservation};

/// Do not extend on repeated observation. A stalled client never owns the
/// display queue and cannot keep renewing a preparation reservation.
const PENDING_PREPARATION_LIMIT: std::time::Duration = std::time::Duration::from_millis(16);

impl CompositorState {
    pub(in crate::compositor) fn pending_direct_preparation(
        &self,
        root: u32,
        now: Instant,
    ) -> Option<PendingDirectPreparation<'_>> {
        let mut pending = self
            .surface_transactions
            .pending_trees()
            .filter(|tree| tree.root_surface_id == root);
        let tree = pending.next()?;
        if pending.next().is_some()
            || !tree.external_content_update_dependencies.is_empty()
            || tree.commit_timing_readiness.is_some()
            || self.partial_present_hold_blocks(tree)
            || self
                .surface_tree_async_publication_rejection(tree)
                .is_some()
        {
            return None;
        }
        let [(surface, commit)] = tree.nodes.as_slice() else {
            return None;
        };
        let [lifetime] = tree.publication_lifetimes.captured()? else {
            return None;
        };
        let [dependency] = tree.dependencies.as_slice() else {
            return None;
        };
        if *surface != root
            || lifetime.surface_id != root
            || dependency.surface_id != root
            || dependency.surface_commit_id != commit.commit_id
            || dependency.owner_client_id.as_ref() != Some(&lifetime.owner_client_id)
            || dependency.surface_presentation_generation
                != Some(lifetime.surface_presentation_generation)
            || dependency.state != PendingAcquireState::EventfdBacked
            || commit.pacing.is_boundary()
            || self.active_fifo_barriers.contains_key(&root)
            || commit.explicit_sync.is_some()
            || commit.resize_commit.is_some()
            || commit.window_geometry.is_some()
            || self.surface_publication_decision(
                root,
                commit.commit_sequence,
                SurfacePublicationContext::ImmediateLatestAttachment,
            ) != SurfacePublicationDecision::Publish
        {
            return None;
        }
        let Some(PendingSurfaceAttachment::Buffer(buffer)) = commit.attachment.as_ref() else {
            return None;
        };
        let PendingBufferData::Dmabuf(data) = &buffer.data else {
            return None;
        };
        if buffer.resource.id().protocol_id() != dependency.buffer_id
            || !buffer.resource.is_alive()
            || buffer.explicit_release.is_none()
            || buffer.commit_sequence != commit.commit_sequence
            || buffer.x != 0
            || buffer.y != 0
            || buffer.resize_commit.is_some()
            || buffer.buffer_scale != 1
            || buffer.buffer_transform != wl_output::Transform::Normal
            || buffer.alpha_multiplier != u32::MAX
            || buffer.color_conversion.is_some()
            || buffer.viewport_source.is_some()
            || buffer.viewport_destination.is_some()
            || !data.handle.format().is_opaque_packed_rgb_scanout()
        {
            return None;
        }
        let reservation = PendingDirectReservation {
            tree_id: tree.id.get(),
            commit_id: commit.commit_id.get(),
            acquire_id: dependency.commit_id.get(),
            surface_id: root,
            surface_generation: lifetime.surface_presentation_generation,
            sequence: commit.commit_sequence,
            buffer_id: data.identity.id(),
            expires_at: tree.received_at.checked_add(PENDING_PREPARATION_LIMIT)?,
        };
        if reservation.expired(now) {
            return None;
        }
        Some(PendingDirectPreparation {
            reservation,
            identity: &data.identity,
            buffer: &data.handle,
        })
    }
}
