//! Ownership of client buffers scanned out on overlay planes.
//!
//! The primary plane's direct scanout is tracked by `DirectPrimaryOwnership`.
//! Overlay planes need the same guarantee, per plane: a client buffer stays
//! alive and its DRM framebuffer stays registered from submit until a later
//! page flip proves the plane no longer scans it out. This type owns only
//! submitted, presented, or suspended overlay leases; logical obligations stay
//! in the transaction ledger.

use std::{
    collections::BTreeMap,
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use oblivion_one::native::kms::AtomicPlaneGeometry;
use oblivion_one::render_backend::buffer::DmabufBufferHandle;

use super::*;

#[derive(Debug)]
pub(crate) struct OverlayPlaneLease {
    plane_id: u32,
    surface_id: u32,
    geometry: AtomicPlaneGeometry,
    equivalent_primary: Option<PageFlipToken>,
    refresh_primary: Option<PageFlipToken>,
    _buffer: DmabufBufferHandle,
    framebuffer: Arc<ImportedDirectFramebuffer>,
    live_lease_count: Arc<AtomicU64>,
    _buffer_use: super::KmsBufferUse,
}

impl OverlayPlaneLease {
    pub(crate) fn new(
        plane_id: u32,
        surface_id: u32,
        geometry: AtomicPlaneGeometry,
        buffer: DmabufBufferHandle,
        framebuffer: Arc<ImportedDirectFramebuffer>,
        live_lease_count: Arc<AtomicU64>,
        owners: &super::KmsBufferOwners,
    ) -> Self {
        let buffer_use = owners.acquire(framebuffer.key.buffer_id().get());
        live_lease_count.fetch_add(1, Ordering::AcqRel);
        Self {
            plane_id,
            surface_id,
            geometry,
            equivalent_primary: None,
            refresh_primary: None,
            _buffer: buffer,
            framebuffer,
            live_lease_count,
            _buffer_use: buffer_use,
        }
    }

    /// The planner has matched this buffer and exact placement against
    /// the immutable composed primary. The proof travels with the lease,
    /// and becomes usable only after that primary's confirmed pageflip.
    pub(crate) fn with_equivalent_primary(mut self, token: PageFlipToken) -> Self {
        self.equivalent_primary = Some(token);
        self
    }

    pub(crate) fn with_refresh_primary(mut self, token: PageFlipToken) -> Self {
        self.refresh_primary = Some(token);
        self
    }

    pub(crate) fn set_refresh_primary(&mut self, token: PageFlipToken) {
        self.refresh_primary = Some(token);
    }

    pub(crate) fn refresh_matches(&self, token: PageFlipToken, surface: u32, geometry: AtomicPlaneGeometry) -> bool {
        self.refresh_primary == Some(token) && self.surface_id == surface && self.geometry == geometry
    }

    pub(crate) fn buffer_id(&self) -> u64 {
        self.framebuffer.key.buffer_id().get()
    }

    pub(crate) const fn plane_id(&self) -> u32 {
        self.plane_id
    }

    pub(crate) const fn surface_id(&self) -> u32 {
        self.surface_id
    }

    pub(crate) const fn geometry(&self) -> AtomicPlaneGeometry {
        self.geometry
    }

    pub(crate) fn framebuffer_id(&self) -> u32 {
        self.framebuffer.framebuffer.get()
    }

    pub(crate) fn disarm_drm_cleanup(&self) {
        self.framebuffer.disarm_drm_cleanup();
    }
}

impl Drop for OverlayPlaneLease {
    fn drop(&mut self) {
        let _ = self
            .live_lease_count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                Some(count.saturating_sub(1))
            });
    }
}

/// The overlay half of one atomic commit: the leases it attaches and the planes
/// it detaches.
#[derive(Debug)]
pub(crate) struct SubmittedOverlayFlip {
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) token: PageFlipToken,
    pub(crate) attached: Vec<OverlayPlaneLease>,
    pub(crate) detached_planes: Vec<u32>,
}

#[derive(Debug)]
pub(crate) struct SubmittedOverlayFlipError {
    pub(crate) error: io::Error,
    pub(crate) submitted: SubmittedOverlayFlip,
}

#[derive(Debug, Default)]
pub(crate) struct OverlayPlaneOwnership {
    submitted: Option<SubmittedOverlayFlip>,
    presented: BTreeMap<u32, OverlayPlaneLease>,
    suspended: Vec<OverlayPlaneLease>,
}

impl OverlayPlaneOwnership {
    /// Whether any overlay lease is held in any state.
    pub(crate) fn is_empty(&self) -> bool {
        self.submitted.is_none() && self.presented.is_empty() && self.suspended.is_empty()
    }

    pub(crate) fn presented_plane_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.presented.keys().copied()
    }

    pub(crate) fn presented_lease(&self, plane_id: u32) -> Option<&OverlayPlaneLease> {
        self.presented.get(&plane_id)
    }

    /// Only detach planes whose current pixels are already carried by the
    /// exact primary that remains on screen. No inferred buffer equivalence.
    pub(crate) fn equivalent_retirement_planes(&self, token: PageFlipToken) -> Option<Vec<u32>> {
        if self.submitted.is_some() || !self.suspended.is_empty() || self.presented.is_empty()
            || self.presented.values().any(|lease| lease.equivalent_primary != Some(token))
        {
            return None;
        }
        Some(self.presented.keys().copied().collect())
    }

    pub(crate) fn has_submitted(&self) -> bool {
        self.submitted.is_some()
    }

    /// Take ownership of the overlay half of a submitted commit. At most one
    /// overlay flip is outstanding, and a plane can be attached or detached
    /// but never both in the same commit.
    pub(crate) fn accept_submitted(
        &mut self,
        submitted: SubmittedOverlayFlip,
    ) -> Result<(), Box<SubmittedOverlayFlipError>> {
        let error = if self.submitted.is_some() {
            Some("overlay submitted ownership already exists")
        } else if submitted.detached_planes.iter().enumerate().any(|(index, id)| {
            *id == 0 || submitted.detached_planes[..index].contains(id)
        }) || submitted.attached.iter().any(|lease| lease.plane_id == 0) {
            Some("overlay flip contains zero or repeated plane ID")
        } else if submitted.attached.iter().enumerate().any(|(index, lease)| {
            submitted.attached[..index]
                .iter()
                .any(|earlier| earlier.plane_id == lease.plane_id)
                || submitted.detached_planes.contains(&lease.plane_id)
        }) {
            Some("overlay plane is attached twice or both attached and detached")
        } else {
            None
        };
        if let Some(message) = error {
            return Err(Box::new(SubmittedOverlayFlipError {
                error: io::Error::other(message),
                submitted,
            }));
        }
        self.submitted = Some(submitted);
        Ok(())
    }

    fn validate_submitted(
        &self,
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
    ) -> io::Result<&SubmittedOverlayFlip> {
        let submitted = self
            .submitted
            .as_ref()
            .ok_or_else(|| io::Error::other("overlay flip has no submitted ownership"))?;
        if submitted.transaction_id != transaction_id || submitted.token != token {
            return Err(io::Error::other(
                "overlay flip completion does not match submitted ownership",
            ));
        }
        Ok(submitted)
    }

    /// The matching page flip completed: attached leases become presented,
    /// and the leases they replace or detach are returned so the caller can
    /// release their buffers. Nothing is released before this point.
    pub(crate) fn complete_pageflip(
        &mut self,
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
    ) -> io::Result<Vec<OverlayPlaneLease>> {
        self.validate_submitted(transaction_id, token)?;
        let submitted = self
            .submitted
            .take()
            .expect("overlay submitted ownership was validated above");
        let mut retired = Vec::new();
        for plane_id in submitted.detached_planes {
            retired.extend(self.presented.remove(&plane_id));
        }
        for lease in submitted.attached {
            retired.extend(self.presented.insert(lease.plane_id, lease));
        }
        Ok(retired)
    }

    /// A committed page flip was confirmed by the kernel. The worker path holds
    /// the lease inside its job until now, so it presents straight from the job:
    /// `attached` replaces the plane's previous lease and `detached_plane`
    /// removes it. The leases that are no longer on screen are returned so the
    /// caller releases their buffers; nothing is released before this point.
    pub(crate) fn present_completed(
        &mut self,
        attached: Option<OverlayPlaneLease>,
        detached_plane: Option<u32>,
    ) -> smallvec::SmallVec<[OverlayPlaneLease; 2]> {
        let mut retired = smallvec::SmallVec::new();
        if let Some(plane_id) = detached_plane {
            retired.extend(self.presented.remove(&plane_id));
        }
        if let Some(lease) = attached {
            retired.extend(self.presented.insert(lease.plane_id, lease));
        }
        retired
    }

    /// The commit was rejected or abandoned before it reached the screen:
    /// its attached leases are suspended, the previously presented leases stay.
    pub(crate) fn abandon_submitted_for_restore(&mut self, token: PageFlipToken) -> io::Result<()> {
        match self.submitted.as_ref() {
            None => {
                return Err(io::Error::other(
                    "overlay restore has no submitted ownership",
                ));
            }
            Some(submitted) if submitted.token != token => {
                return Err(io::Error::other(
                    "overlay restore token does not match submitted ownership",
                ));
            }
            Some(_) => {}
        }
        let submitted = self
            .submitted
            .take()
            .expect("overlay submitted ownership was validated above");
        self.suspended.extend(submitted.attached);
        Ok(())
    }

    /// Hand every held lease to the suspended list (VT switch, modeset).
    pub(crate) fn suspend_for_restore(&mut self) {
        if let Some(submitted) = self.submitted.take() {
            self.suspended.extend(submitted.attached);
        }
        self.suspended
            .extend(std::mem::take(&mut self.presented).into_values());
    }

    /// Drop suspended leases once the device no longer scans them out.
    pub(crate) fn release_suspended(&mut self) -> usize {
        let count = self.suspended.len();
        self.suspended.clear();
        count
    }

    pub(crate) fn disarm_drm_cleanup(&mut self) {
        if let Some(submitted) = self.submitted.as_ref() {
            for lease in &submitted.attached {
                lease.disarm_drm_cleanup();
            }
        }
        for lease in self.presented.values().chain(self.suspended.iter()) {
            lease.disarm_drm_cleanup();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;

    fn token(value: u64) -> PageFlipToken {
        PageFlipToken::new(value).expect("test token")
    }

    fn tx(value: u64) -> OutputTransactionId {
        OutputTransactionId::new(std::num::NonZeroU64::new(value).expect("test transaction ID"))
    }

    fn lease(
        plane_id: u32,
        framebuffer_id: u32,
        live: &Arc<AtomicU64>,
    ) -> (OverlayPlaneLease, Arc<AtomicU64>) {
        let (framebuffer, buffer, cleanup) = test_direct_primary_framebuffer(framebuffer_id);
        (
            OverlayPlaneLease::new(
                plane_id,
                plane_id + 100,
                AtomicPlaneGeometry::fullscreen(640, 360).expect("test geometry"),
                buffer,
                framebuffer,
                Arc::clone(live),
                &super::KmsBufferOwners::default(),
            ),
            cleanup,
        )
    }

    fn flip(
        transaction: u64,
        flip_token: u64,
        attached: Vec<OverlayPlaneLease>,
        detached: Vec<u32>,
    ) -> SubmittedOverlayFlip {
        SubmittedOverlayFlip {
            transaction_id: tx(transaction),
            token: token(flip_token),
            attached,
            detached_planes: detached,
        }
    }

    #[test]
    fn lease_stays_registered_until_a_later_flip_replaces_it() {
        let live = Arc::new(AtomicU64::new(0));
        let mut ownership = OverlayPlaneOwnership::default();

        let (first, first_cleanup) = lease(8, 70, &live);
        ownership
            .accept_submitted(flip(1, 1, vec![first], Vec::new()))
            .unwrap();
        assert!(ownership.has_submitted());
        assert_eq!(live.load(Ordering::Acquire), 1);

        let retired = ownership.complete_pageflip(tx(1), token(1)).unwrap();
        assert!(retired.is_empty(), "first flip replaces nothing");
        assert_eq!(ownership.presented_lease(8).unwrap().framebuffer_id(), 70);
        assert_eq!(first_cleanup.load(Ordering::Acquire), 0);

        let (second, _second_cleanup) = lease(8, 71, &live);
        ownership
            .accept_submitted(flip(2, 2, vec![second], Vec::new()))
            .unwrap();
        // The old buffer must stay held while the new flip is in flight.
        assert_eq!(ownership.presented_lease(8).unwrap().framebuffer_id(), 70);
        assert_eq!(first_cleanup.load(Ordering::Acquire), 0);

        let retired = ownership.complete_pageflip(tx(2), token(2)).unwrap();
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].framebuffer_id(), 70);
        assert_eq!(ownership.presented_lease(8).unwrap().framebuffer_id(), 71);
        drop(retired);
        assert_eq!(first_cleanup.load(Ordering::Acquire), 1);
        assert_eq!(live.load(Ordering::Acquire), 1);
    }

    #[test]
    fn independent_retirement_requires_every_plane_to_match_current_primary() {
        let live = Arc::new(AtomicU64::new(0));
        let mut ownership = OverlayPlaneOwnership::default();
        let (first, cleanup) = lease(8, 70, &live);
        let (second, _) = lease(9, 71, &live);
        ownership.present_completed(Some(first.with_equivalent_primary(token(1))), None);
        assert_eq!(ownership.equivalent_retirement_planes(token(1)), Some(vec![8]));
        assert!(ownership.equivalent_retirement_planes(token(2)).is_none());
        ownership.present_completed(Some(second), None);
        assert!(ownership.equivalent_retirement_planes(token(1)).is_none());
        drop(ownership.present_completed(None, Some(9)));
        assert_eq!(cleanup.load(Ordering::Acquire), 0);
        assert_eq!(ownership.equivalent_retirement_planes(token(1)), Some(vec![8]));
        drop(ownership.present_completed(None, Some(8)));
        assert_eq!(cleanup.load(Ordering::Acquire), 1);
        assert!(ownership.equivalent_retirement_planes(token(1)).is_none());
    }

    #[test]
    fn detaching_a_plane_retires_its_lease_only_when_the_flip_completes() {
        let live = Arc::new(AtomicU64::new(0));
        let mut ownership = OverlayPlaneOwnership::default();
        let (first, cleanup) = lease(8, 70, &live);
        ownership
            .accept_submitted(flip(1, 1, vec![first], Vec::new()))
            .unwrap();
        ownership.complete_pageflip(tx(1), token(1)).unwrap();

        ownership
            .accept_submitted(flip(2, 2, Vec::new(), vec![8]))
            .unwrap();
        assert!(ownership.presented_lease(8).is_some());
        assert_eq!(cleanup.load(Ordering::Acquire), 0);

        let retired = ownership.complete_pageflip(tx(2), token(2)).unwrap();
        assert_eq!(retired.len(), 1);
        assert!(ownership.presented_lease(8).is_none());
        drop(retired);
        assert_eq!(cleanup.load(Ordering::Acquire), 1);
        assert_eq!(live.load(Ordering::Acquire), 0);
        assert!(ownership.is_empty());
    }

    #[test]
    fn mismatched_completion_and_second_submit_are_rejected_without_losing_leases() {
        let live = Arc::new(AtomicU64::new(0));
        let mut ownership = OverlayPlaneOwnership::default();
        assert!(ownership.complete_pageflip(tx(1), token(1)).is_err());

        let (first, _) = lease(8, 70, &live);
        ownership
            .accept_submitted(flip(1, 1, vec![first], Vec::new()))
            .unwrap();
        assert!(ownership.complete_pageflip(tx(9), token(1)).is_err());
        assert!(ownership.complete_pageflip(tx(1), token(9)).is_err());
        assert!(
            ownership.has_submitted(),
            "a bad completion keeps ownership"
        );

        let (second, _) = lease(12, 72, &live);
        let error = ownership
            .accept_submitted(flip(2, 2, vec![second], Vec::new()))
            .unwrap_err();
        assert_eq!(
            error.submitted.attached.len(),
            1,
            "rejected lease is returned"
        );
    }

    #[test]
    fn worker_path_presents_from_the_completed_job_and_retires_the_previous_lease() {
        let live = Arc::new(AtomicU64::new(0));
        let mut ownership = OverlayPlaneOwnership::default();
        let (first, first_cleanup) = lease(8, 70, &live);
        assert!(ownership.present_completed(Some(first), None).is_empty());
        assert_eq!(ownership.presented_lease(8).unwrap().framebuffer_id(), 70);

        let (second, _second_cleanup) = lease(8, 71, &live);
        let retired = ownership.present_completed(Some(second), None);
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].framebuffer_id(), 70);
        drop(retired);
        assert_eq!(first_cleanup.load(Ordering::Acquire), 1);

        let retired = ownership.present_completed(None, Some(8));
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].framebuffer_id(), 71);
        assert!(ownership.is_empty());
        assert!(ownership.present_completed(None, Some(8)).is_empty());
    }

    #[test]
    fn a_plane_cannot_be_attached_twice_or_attached_and_detached() {
        let live = Arc::new(AtomicU64::new(0));
        let mut ownership = OverlayPlaneOwnership::default();
        let (a, _) = lease(8, 70, &live);
        let (b, _) = lease(8, 71, &live);
        assert!(
            ownership
                .accept_submitted(flip(1, 1, vec![a, b], Vec::new()))
                .is_err()
        );
        let (c, _) = lease(8, 72, &live);
        assert!(
            ownership
                .accept_submitted(flip(1, 1, vec![c], vec![8]))
                .is_err()
        );
        assert!(!ownership.has_submitted());
    }

    #[test]
    fn several_overlays_retire_together_and_repeated_detaches_are_rejected() {
        let live = Arc::new(AtomicU64::new(0));
        let mut ownership = OverlayPlaneOwnership::default();
        let (first, first_cleanup) = lease(8, 70, &live);
        let (second, second_cleanup) = lease(9, 71, &live);
        ownership.accept_submitted(flip(1, 1, vec![first, second], vec![])).unwrap();
        ownership.complete_pageflip(tx(1), token(1)).unwrap();
        assert!(ownership.accept_submitted(flip(2, 2, vec![], vec![8, 8])).is_err());
        ownership.accept_submitted(flip(3, 3, vec![], vec![8, 9])).unwrap();
        assert_eq!(live.load(Ordering::Acquire), 2);
        let retired = ownership.complete_pageflip(tx(3), token(3)).unwrap();
        assert_eq!(retired.len(), 2);
        assert_eq!(first_cleanup.load(Ordering::Acquire), 0);
        assert_eq!(second_cleanup.load(Ordering::Acquire), 0);
        drop(retired);
        assert_eq!(first_cleanup.load(Ordering::Acquire), 1);
        assert_eq!(second_cleanup.load(Ordering::Acquire), 1);
        assert!(ownership.is_empty());
    }

    #[test]
    fn abandoned_and_suspended_leases_are_held_until_released() {
        let live = Arc::new(AtomicU64::new(0));
        let mut ownership = OverlayPlaneOwnership::default();
        let (presented, presented_cleanup) = lease(8, 70, &live);
        ownership
            .accept_submitted(flip(1, 1, vec![presented], Vec::new()))
            .unwrap();
        ownership.complete_pageflip(tx(1), token(1)).unwrap();

        let (pending, pending_cleanup) = lease(12, 71, &live);
        ownership
            .accept_submitted(flip(2, 2, vec![pending], Vec::new()))
            .unwrap();
        assert!(ownership.abandon_submitted_for_restore(token(9)).is_err());
        ownership.abandon_submitted_for_restore(token(2)).unwrap();
        assert!(!ownership.has_submitted());
        assert_eq!(pending_cleanup.load(Ordering::Acquire), 0);

        ownership.suspend_for_restore();
        assert!(ownership.presented_lease(8).is_none());
        assert_eq!(presented_cleanup.load(Ordering::Acquire), 0);
        assert_eq!(live.load(Ordering::Acquire), 2);

        assert_eq!(ownership.release_suspended(), 2);
        assert_eq!(presented_cleanup.load(Ordering::Acquire), 1);
        assert_eq!(pending_cleanup.load(Ordering::Acquire), 1);
        assert_eq!(live.load(Ordering::Acquire), 0);
        assert!(ownership.is_empty());
    }
}
