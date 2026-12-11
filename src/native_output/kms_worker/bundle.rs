use std::sync::Arc;

use crate::native_output::{
    CursorPlaneAssignment, OutputTransaction, OutputTransactionId,
    presentation::plane_policy::CursorCapabilityKey,
    presentation::{
        cursor_trace::CursorRevealTraceSnapshot,
        plane::{CursorRevision, CursorSidecarId},
    },
    runtime::AtomicCommitKind,
};
use oblivion_one::native::kms::PageFlipToken;

#[derive(Debug, Clone)]
pub(crate) struct KmsPrimaryOwner {
    pub(crate) transaction: Arc<OutputTransaction>,
    pub(crate) trace_reveal: Option<CursorRevealTraceSnapshot>,
}

#[derive(Debug, Clone)]
pub(crate) struct KmsCursorOwner {
    pub(crate) transaction: Arc<OutputTransaction>,
    pub(crate) sidecar_id: Option<CursorSidecarId>,
    pub(crate) revision: CursorRevision,
    pub(crate) capability_key: Option<CursorCapabilityKey>,
    pub(crate) trace_reveal: Option<CursorRevealTraceSnapshot>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct KmsBundleOwners {
    primary: Option<KmsPrimaryOwner>,
    cursor: Option<KmsCursorOwner>,
    overlay: Option<Arc<OutputTransaction>>,
    color: Option<super::color_transport::KmsColorProgram>,
    late_motion: Option<super::cursor_motion::LateCursorMotion>,
    deferred_cursor: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsBundleOwnerError {
    Empty,
    OutputMismatch,
    GenerationMismatch,
    TargetMismatch,
    CursorRevisionMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KmsCommitBundleIdentity {
    pub(crate) id: crate::native_output::presentation::plane::KmsCommitBundleId,
    pub(crate) token: PageFlipToken,
    pub(crate) output_id: oblivion_one::core::OutputId,
    pub(crate) output_generation: u64,
    pub(crate) crtc_id: u32,
    pub(crate) primary_transaction_id: Option<OutputTransactionId>,
    pub(crate) cursor_transaction_id: Option<OutputTransactionId>,
    pub(crate) overlay_transaction_id: Option<OutputTransactionId>,
}

impl KmsCommitBundleIdentity {
    /// An overlay carrier has no primary owner. A composed primary can
    /// also carry overlay writes and must retain its primary routing.
    pub(crate) const fn is_overlay_only(self) -> bool {
        self.primary_transaction_id.is_none() && self.overlay_transaction_id.is_some()
    }
}

impl KmsBundleOwners {
    pub(crate) fn new(
        primary: Option<KmsPrimaryOwner>,
        cursor: Option<KmsCursorOwner>,
    ) -> Result<Self, KmsBundleOwnerError> {
        let owners = Self { primary, cursor, overlay: None, color: None, late_motion: None, deferred_cursor: false };
        let Some(first) = owners
            .primary
            .as_ref()
            .map(|owner| owner.transaction.as_ref())
            .or_else(|| {
                owners
                    .cursor
                    .as_ref()
                    .map(|owner| owner.transaction.as_ref())
            })
        else {
            return Err(KmsBundleOwnerError::Empty);
        };
        if owners
            .cursor
            .as_ref()
            .is_some_and(|owner| owner.transaction.output_id() != first.output_id())
        {
            return Err(KmsBundleOwnerError::OutputMismatch);
        }
        if owners
            .cursor
            .as_ref()
            .is_some_and(|owner| owner.transaction.output_generation() != first.output_generation())
        {
            return Err(KmsBundleOwnerError::GenerationMismatch);
        }
        if owners
            .cursor
            .as_ref()
            .is_some_and(|owner| owner.transaction.reservation() != first.reservation())
        {
            return Err(KmsBundleOwnerError::TargetMismatch);
        }
        Ok(owners)
    }

    pub(crate) const fn legacy_unchecked() -> Self {
        Self {
            primary: None,
            cursor: None,
            overlay: None,
            color: None,
            late_motion: None,
            deferred_cursor: false,
        }
    }

    pub(crate) fn for_transaction(
        kind: AtomicCommitKind,
        transaction: Arc<OutputTransaction>,
        cursor_revision: Option<CursorRevision>,
        capability_key: Option<CursorCapabilityKey>,
    ) -> Result<Self, KmsBundleOwnerError> {
        if matches!(kind, AtomicCommitKind::OverlayDelta { .. }) {
            if cursor_revision.is_some() || capability_key.is_some()
                || !matches!(transaction.content(), crate::native_output::OutputTransactionContent::OverlayDelta { .. })
                || !matches!(transaction.planes().cursor(), CursorPlaneAssignment::Unchanged)
            {
                return Err(KmsBundleOwnerError::CursorRevisionMismatch);
            }
            return Ok(Self { primary: None, cursor: None, overlay: Some(transaction), color: None, late_motion: None, deferred_cursor: false });
        }
        let primary =
            kind.is_primary().then(|| KmsPrimaryOwner {
                transaction: Arc::clone(&transaction),
                trace_reveal: None,
            });
        let cursor = match transaction.planes().cursor() {
            CursorPlaneAssignment::Unchanged => {
                if cursor_revision.is_some() || capability_key.is_some() {
                    return Err(KmsBundleOwnerError::CursorRevisionMismatch);
                }
                None
            }
            CursorPlaneAssignment::Atomic { .. } | CursorPlaneAssignment::Disabled => {
                Some(KmsCursorOwner {
                    revision: cursor_revision.ok_or(KmsBundleOwnerError::CursorRevisionMismatch)?,
                    transaction,
                    sidecar_id: None,
                    capability_key,
                    trace_reveal: None,
                })
            }
        };
        Self::new(primary, cursor)
    }

    pub(crate) fn color(&self) -> Option<&super::color_transport::KmsColorProgram> {
        self.color.as_ref()
    }

    pub(crate) fn set_color(&mut self, program: super::color_transport::KmsColorProgram) {
        self.color = Some(program);
    }

    pub(crate) fn primary(&self) -> Option<&KmsPrimaryOwner> {
        self.primary.as_ref()
    }

    pub(crate) fn cursor(&self) -> Option<&KmsCursorOwner> {
        self.cursor.as_ref()
    }

    pub(crate) fn deferred_cursor(&self) -> bool { self.deferred_cursor }

    pub(super) fn mark_deferred_cursor(&mut self) { self.deferred_cursor = true; }

    pub(crate) fn late_motion(&self) -> Option<super::cursor_motion::LateCursorMotion> { self.late_motion }

    pub(super) fn apply_late_motion(&mut self, proof: super::cursor_motion::LateCursorMotion) {
        debug_assert!(self.late_motion.is_none());
        self.cursor.as_mut().expect("late motion requires cursor owner").revision = proof.latest.revision;
        self.late_motion = Some(proof);
    }

    pub(super) fn restore_late_motion(&mut self) -> Option<super::cursor_motion::LateCursorMotion> {
        let proof = self.late_motion.take()?;
        self.cursor.as_mut().expect("late motion requires cursor owner").revision = proof.original_revision;
        Some(proof)
    }

    pub(crate) fn set_cursor_trace_reveal(&mut self, snapshot: Option<CursorRevealTraceSnapshot>) {
        if let Some(cursor) = self.cursor.as_mut() {
            cursor.trace_reveal = snapshot;
        } else if let Some(primary) = self.primary.as_mut() {
            primary.trace_reveal = snapshot;
        }
    }

    pub(crate) fn trace_reveal(&self) -> Option<CursorRevealTraceSnapshot> {
        self.cursor
            .as_ref()
            .and_then(|owner| owner.trace_reveal)
            .or_else(|| self.primary.as_ref().and_then(|owner| owner.trace_reveal))
    }

    pub(super) fn swap_cursor_owner(&mut self, cursor: Option<KmsCursorOwner>) -> Option<KmsCursorOwner> {
        std::mem::replace(&mut self.cursor, cursor)
    }

    pub(crate) fn replace_cursor(&mut self, cursor: KmsCursorOwner) -> Option<KmsCursorOwner> {
        self.cursor.replace(cursor)
    }

    pub(crate) fn primary_transaction_id(&self) -> Option<OutputTransactionId> {
        self.primary.as_ref().map(|owner| owner.transaction.id())
    }

    pub(crate) fn cursor_transaction_id(&self) -> Option<OutputTransactionId> {
        self.cursor.as_ref().map(|owner| owner.transaction.id())
    }

    pub(crate) fn overlay(&self) -> Option<&Arc<OutputTransaction>> {
        self.overlay.as_ref()
    }

    pub(crate) fn overlay_transaction_id(&self) -> Option<OutputTransactionId> {
        self.overlay.as_ref().map(|owner| owner.id())
    }

    pub(crate) const fn is_legacy_unchecked(&self) -> bool {
        self.primary.is_none() && self.cursor.is_none() && self.overlay.is_none()
    }
}
