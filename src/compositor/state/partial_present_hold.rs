//! Opt-in workaround for suspected partial frames in newly seen buffers.
//! Disabled by default: Wayland damage describes changed content, not pixel
//! initialization, and a new buffer with partial damage can be fully valid.
//! The heuristic is not a protocol synchronization requirement.
//!
//! Firefox 160 (WebRender partial present on NVIDIA egl-wayland) recreates
//! its EGL swapchain when the toplevel size changes and can present a frame
//! it drew with the old swapchain's buffer age into the first new buffer:
//! only the damaged rectangle (a hover change) is painted and the rest is
//! transparent, so the window vanishes for one refresh. KWin shows the same
//! frame. The next commit, a full redraw, follows within a refresh or two.
//!
//! A content update that attaches a dmabuf this surface has never shown,
//! with damage covering only part of it, is held until the next update of
//! the same root is ready to publish right behind it (so the partial frame
//! is never sampled) or a short forward-progress deadline passes.

use super::surface_pacing::fifo_forward_progress_deadline;
use super::*;

/// Dmabufs remembered per surface. Swapchains rotate three or four buffers;
/// a buffer outside this window counts as fresh.
const RECENT_DMABUF_BUFFERS_PER_SURFACE: usize = 8;

/// Damage covering less than this share of the buffer marks a partial frame.
const PARTIAL_PRESENT_COVERAGE_PERCENT: u64 = 90;

/// Whether `damage` covers less than the partial-present threshold of a
/// `width`x`height` buffer. Rects are bounded by their union's bounding box,
/// which can only overstate coverage.
pub(in crate::compositor) fn damage_is_partial_present(
    damage: Option<&RenderableSurfaceDamage>,
    width: u32,
    height: u32,
) -> bool {
    let Some(RenderableSurfaceDamage::Partial(rects)) = damage else {
        return false;
    };
    let buffer_area = u64::from(width) * u64::from(height);
    if buffer_area == 0 {
        return false;
    }
    let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for rect in rects {
        left = left.min(rect.x);
        top = top.min(rect.y);
        right = right.max(rect.x.saturating_add(rect.width));
        bottom = bottom.max(rect.y.saturating_add(rect.height));
    }
    if right <= left || bottom <= top {
        return true;
    }
    let covered = u64::from(right.min(width).saturating_sub(left))
        * u64::from(bottom.min(height).saturating_sub(top));
    covered * 100 < buffer_area * PARTIAL_PRESENT_COVERAGE_PERCENT
}

impl CompositorState {
    /// Record the dmabufs attached by a client content update and hold the
    /// update when one of them is a partial frame in a buffer its surface
    /// has never shown. Every node counts: during an interactive resize a
    /// desynchronized page arrives as a child node of the root's commit.
    pub(in crate::compositor) fn note_partial_present_candidate(
        &mut self,
        nodes: &[(u32, CachedSubsurfaceCommit)],
    ) {
        for (surface_id, commit) in nodes {
            let Some(PendingSurfaceAttachment::Buffer(buffer)) = commit.attachment.as_ref() else {
                continue;
            };
            let PendingBufferData::Dmabuf(data) = &buffer.data else {
                continue;
            };
            let buffer_id = data.identity.id();
            let recent = self.recent_dmabuf_buffers.entry(*surface_id).or_default();
            if recent.contains(&buffer_id) {
                continue;
            }
            let had_content = !recent.is_empty();
            if recent.len() == RECENT_DMABUF_BUFFERS_PER_SURFACE {
                recent.pop_front();
            }
            recent.push_back(buffer_id);
            if !had_content
                || !damage_is_partial_present(commit.damage.as_ref(), data.width(), data.height())
            {
                continue;
            }
            let deadline = fifo_forward_progress_deadline(
                client_pacing_now_ns(),
                self.output_refresh.presentation_refresh_nsec(),
            );
            self.partial_present_holds
                .insert(commit.commit_id, deadline);
            self.invalidate_surface_pacing_deadline_cache();
            eprintln!(
                "typhon.partial_present event=hold surface={surface_id} buffer={}x{} damage={:?} t_ns={}",
                data.width(),
                data.height(),
                commit.damage,
                client_pacing_now_ns()
            );
        }
    }

    /// Whether a partial-present hold still keeps `transaction` back.
    pub(in crate::compositor) fn partial_present_hold_blocks(
        &self,
        transaction: &PendingSurfaceTreeTransaction,
    ) -> bool {
        if self.partial_present_holds.is_empty() {
            return false;
        }
        let now = client_pacing_now_ns();
        transaction.nodes.iter().any(|(_, commit)| {
            self.partial_present_holds
                .get(&commit.commit_id)
                .is_some_and(|deadline| now < *deadline)
        })
    }

    /// Release holds whose successor in the same root queue is ready, so
    /// the partial frame publishes immediately followed by its replacement
    /// in one readiness pass. Expired holds are dropped.
    pub(in crate::compositor) fn release_partial_present_holds(
        &mut self,
        transactions: &[PendingSurfaceTreeTransaction],
    ) {
        if self.partial_present_holds.is_empty() {
            return;
        }
        let now = client_pacing_now_ns();
        self.partial_present_holds.retain(|commit_id, deadline| {
            let live = now < *deadline;
            if !live {
                eprintln!("typhon.partial_present event=expired commit={commit_id:?} t_ns={now}");
            }
            live
        });
        let mut released = Vec::new();
        for (index, transaction) in transactions.iter().enumerate() {
            let held = transaction
                .nodes
                .iter()
                .filter(|(_, commit)| self.partial_present_holds.contains_key(&commit.commit_id))
                .map(|(_, commit)| commit.commit_id)
                .collect::<Vec<_>>();
            if held.is_empty() {
                continue;
            }
            // The successor of a FIFO-paced update depends on the held
            // update itself; both publish in this pass, so that dependency
            // counts as met.
            let successor_ready = transactions[index + 1..]
                .iter()
                .find(|later| later.root_surface_id == transaction.root_surface_id)
                .is_some_and(|later| self.transaction_is_ready_after(later, Some(transaction)));
            if successor_ready {
                released.extend(held);
            }
        }
        for commit_id in released {
            self.partial_present_holds.remove(&commit_id);
            eprintln!("typhon.partial_present event=released commit={commit_id:?} t_ns={now}");
        }
        self.invalidate_surface_pacing_deadline_cache();
    }

    pub(in crate::compositor) fn next_partial_present_hold_deadline_ns(&self) -> Option<u64> {
        self.partial_present_holds.values().copied().min()
    }

    pub(in crate::compositor) fn forget_partial_present_surface(&mut self, surface_id: u32) {
        self.recent_dmabuf_buffers.remove(&surface_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn partial(rects: &[(u32, u32, u32, u32)]) -> RenderableSurfaceDamage {
        RenderableSurfaceDamage::Partial(
            rects
                .iter()
                .map(|&(x, y, width, height)| SurfaceDamageRect {
                    x,
                    y,
                    width,
                    height,
                })
                .collect(),
        )
    }

    #[test]
    fn hover_rect_in_a_full_buffer_is_partial_present() {
        // Zen 1.24.2b: the first buffer of a new swapchain at 1403x817
        // carried only the hovered side panel.
        let damage = partial(&[(1034, 256, 314, 241)]);
        assert!(damage_is_partial_present(Some(&damage), 1403, 817));
    }

    #[test]
    fn near_full_damage_during_resize_is_not_partial_present() {
        let damage = partial(&[(0, 0, 1343, 776)]);
        assert!(!damage_is_partial_present(Some(&damage), 1351, 779));
        assert!(!damage_is_partial_present(
            Some(&RenderableSurfaceDamage::Full),
            1351,
            779
        ));
        assert!(!damage_is_partial_present(None, 1351, 779));
    }
}
