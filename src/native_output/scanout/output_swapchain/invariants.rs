use super::*;

impl AtomicOutputSwapchain {
    pub(crate) fn validate_invariants(&self) -> io::Result<()> {
        self.validate_invariants_diagnostic()
            .map_err(io::Error::other)
    }

    pub(crate) fn validate_invariants_diagnostic(
        &self,
    ) -> Result<(), OutputSwapchainInvariantError> {
        let roles = [
            (OutputSwapchainRole::Current, Some(self.current)),
            (OutputSwapchainRole::WorkerQueued, self.worker_queued_slot()),
            (OutputSwapchainRole::KernelSubmitted, self.pending_slot()),
            (OutputSwapchainRole::Ready, self.ready_slot()),
            (OutputSwapchainRole::Rendering, self.rendering),
            (OutputSwapchainRole::Quarantined, self.quarantine_slot_id()),
        ];
        let mut owner_count = 0;
        for (index, (role, maybe_slot)) in roles.iter().enumerate() {
            let Some(slot) = maybe_slot else {
                continue;
            };
            owner_count += 1;
            if !self.slots.contains(*slot) {
                return Err(OutputSwapchainInvariantError::SlotOutsidePool {
                    role: *role,
                    slot: *slot,
                });
            }
            for (first_role, first_slot) in &roles[..index] {
                if *first_slot == Some(*slot) {
                    return Err(OutputSwapchainInvariantError::SlotAliasing {
                        slot: *slot,
                        first_role: *first_role,
                        second_role: *role,
                    });
                }
            }
        }
        for (index, maybe_suspended) in self.suspended.iter().enumerate() {
            let Some(suspended) = maybe_suspended else {
                continue;
            };
            owner_count += 1;
            let role = OutputSwapchainRole::Suspended { index };
            if !self.slots.contains(suspended.slot) {
                return Err(OutputSwapchainInvariantError::SlotOutsidePool {
                    role,
                    slot: suspended.slot,
                });
            }
            for (first_role, first_slot) in &roles {
                if *first_slot == Some(suspended.slot) {
                    return Err(OutputSwapchainInvariantError::SlotAliasing {
                        slot: suspended.slot,
                        first_role: *first_role,
                        second_role: role,
                    });
                }
            }
            for (first_index, previous) in self.suspended[..index].iter().enumerate() {
                if previous
                    .as_ref()
                    .is_some_and(|previous| previous.slot == suspended.slot)
                {
                    return Err(OutputSwapchainInvariantError::SlotAliasing {
                        slot: suspended.slot,
                        first_role: OutputSwapchainRole::Suspended { index: first_index },
                        second_role: role,
                    });
                }
            }
        }
        if owner_count > EXPLICIT_OUTPUT_SLOT_CAPACITY {
            return Err(OutputSwapchainInvariantError::OwnershipCapacityExceeded {
                owner_count,
                capacity: EXPLICIT_OUTPUT_SLOT_CAPACITY,
            });
        }
        if let (Some(ready_slot), Some(rendering_slot)) = (self.ready_slot(), self.rendering) {
            return Err(OutputSwapchainInvariantError::MultiplePreparedFrames {
                ready_slot,
                rendering_slot,
            });
        }
        match (self.rendering, self.rendering_reservation) {
            (None, Some(_)) => {
                return Err(OutputSwapchainInvariantError::RenderingReservationWithoutSlot);
            }
            (Some(_), Some(reservation)) => {
                let generation = match reservation {
                    FramePresentationReservation::DeferredVrr(intent) => {
                        Some(intent.predecessor().opportunity.clock_generation())
                    }
                    _ => reservation
                        .physical_opportunity_id()
                        .map(|id| id.clock_generation()),
                };
                if let Some(actual_generation) = generation
                    && actual_generation != self.pool_generation
                {
                    return Err(
                        OutputSwapchainInvariantError::RenderingReservationGenerationMismatch {
                            expected_pool_generation: self.pool_generation,
                            actual_generation,
                        },
                    );
                }
            }
            _ => {}
        }
        if self.pending.is_some()
            && self.worker_queued.is_some()
            && (self.ready.is_some() || self.rendering.is_some())
        {
            return Err(
                OutputSwapchainInvariantError::FuturePrimaryOwnershipExceeded {
                    pending: true,
                    worker_queued: true,
                    prepared: true,
                },
            );
        }
        for (role, frame) in [
            (
                OutputSwapchainRole::KernelSubmitted,
                self.pending.as_ref().map(|pending| &pending.frame),
            ),
            (
                OutputSwapchainRole::WorkerQueued,
                self.worker_queued.as_ref().map(|queued| &queued.frame),
            ),
            (OutputSwapchainRole::Ready, self.ready.as_ref()),
        ] {
            let Some(frame) = frame else {
                continue;
            };
            let identity = OutputFrameIdentitySnapshot::from(frame);
            frame.validate_presentation_domain().map_err(|error| {
                OutputSwapchainInvariantError::FramePresentationDomainInvalid {
                    role,
                    identity,
                    cause: error.to_string(),
                }
            })?;
            if frame.pool_generation != self.pool_generation {
                return Err(OutputSwapchainInvariantError::FramePoolGenerationMismatch {
                    role,
                    identity,
                    expected_pool_generation: self.pool_generation,
                    actual_pool_generation: frame.pool_generation,
                });
            }
            match frame.reservation {
                FramePresentationReservation::Fixed(target) => {
                    self.validate_target_claim(target).map_err(|error| {
                        OutputSwapchainInvariantError::FrameTargetClaimInvalid {
                            role,
                            identity,
                            cause: error.to_string(),
                        }
                    })?;
                    let claim_generation = target.physical_claim().clock_generation;
                    if target.clock_generation != self.pool_generation
                        || claim_generation != self.pool_generation
                    {
                        return Err(
                            OutputSwapchainInvariantError::FrameTargetGenerationMismatch {
                                role,
                                identity,
                                pool_generation: self.pool_generation,
                                target_generation: target.clock_generation,
                                claim_generation,
                            },
                        );
                    }
                }
                FramePresentationReservation::Variable(reservation) => {
                    let actual_generation = reservation.opportunity().id().clock_generation();
                    if actual_generation != self.pool_generation {
                        return Err(
                            OutputSwapchainInvariantError::VariableOpportunityGenerationMismatch {
                                role,
                                identity,
                                expected_pool_generation: self.pool_generation,
                                actual_generation,
                            },
                        );
                    }
                }
                FramePresentationReservation::DeferredO1(_) => {}
                FramePresentationReservation::DeferredVrr(intent) => {
                    let actual_generation = intent.predecessor().opportunity.clock_generation();
                    if actual_generation != self.pool_generation {
                        return Err(
                            OutputSwapchainInvariantError::VariableOpportunityGenerationMismatch {
                                role,
                                identity,
                                expected_pool_generation: self.pool_generation,
                                actual_generation,
                            },
                        );
                    }
                }
            }
        }
        for (index, maybe_suspended) in self.suspended.iter().enumerate() {
            let Some(suspended) = maybe_suspended else {
                continue;
            };
            if suspended.pool_generation != self.pool_generation {
                return Err(
                    OutputSwapchainInvariantError::SuspendedPoolGenerationMismatch {
                        slot: suspended.slot,
                        expected_pool_generation: self.pool_generation,
                        actual_pool_generation: suspended.pool_generation,
                    },
                );
            }
            if let Some(frame) = suspended.abandoned_frame.as_ref()
                && (frame.pool_generation != self.pool_generation || frame.slot != suspended.slot)
            {
                return Err(OutputSwapchainInvariantError::SuspendedFrameOwnerMismatch {
                    slot: suspended.slot,
                    identity: OutputFrameIdentitySnapshot::from(frame),
                    expected_pool_generation: self.pool_generation,
                });
            }
            let _role = OutputSwapchainRole::Suspended { index };
        }
        let claims = [
            self.pending.as_ref().and_then(|pending| {
                pending
                    .frame
                    .reservation
                    .physical_opportunity()
                    .map(|opportunity| opportunity.id())
            }),
            self.worker_queued.as_ref().and_then(|queued| {
                queued
                    .frame
                    .reservation
                    .physical_opportunity()
                    .map(|opportunity| opportunity.id())
            }),
            self.ready.as_ref().and_then(|ready| {
                ready
                    .reservation
                    .physical_opportunity()
                    .map(|opportunity| opportunity.id())
            }),
        ];
        let frontier = PresentationOpportunityFrontier::from_claims(claims.into_iter().flatten())
            .map_err(|error| {
            OutputSwapchainInvariantError::PresentationOpportunityFrontierInvalid {
                cause: format!("{error:?}"),
            }
        })?;
        let _latest_claim = frontier.latest();
        self.validate_live_future_primary_claims_diagnostic()
    }

    /// Pacing mode controls admission; it does not change which existing
    /// swapchain ownership states are structurally valid.
    pub(crate) fn validate_invariants_for(
        &self,
        _pacing_mode: NativeOutputPacingMode,
    ) -> io::Result<()> {
        self.validate_invariants()
    }
}
