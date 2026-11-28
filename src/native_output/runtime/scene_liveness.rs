use super::*;

pub(super) const fn scene_visual_debt_has_external_wake_owner(
    page_flip_pending: bool,
    atomic_commit_pending: bool,
    output_render_fence_pending: bool,
    render_worker_busy: bool,
) -> bool {
    page_flip_pending || atomic_commit_pending || output_render_fence_pending || render_worker_busy
}

#[cfg(feature = "wallpaper-runtime")]
pub(super) struct WallpaperWatch {
    token: ReactorToken,
    observation: crate::egl_renderer::wallpaper::SocketObservation,
    publication: std::sync::Arc<crate::egl_renderer::wallpaper::SocketPublication>,
    registry_revision: u64,
}

impl NativeRuntime {
    /// The FPS cap and connection bootstrap cadence. Fullscreen dominance
    /// disarms the wallpaper source; the reactor observes socket readiness
    /// once connected, without continuous idle repaints.
    fn wallpaper_tick_interval(&mut self) -> Option<u64> {
        #[cfg(feature = "wallpaper-runtime")]
        if crate::egl_renderer::wallpaper::runtime_enabled() {
            let visible = self.session.permits_output()
                && self.shutdown.is_running()
                && matches!(
                    &*self.head.scanout,
                    NativeScanoutBackend::AtomicEglGbm(_) | NativeScanoutBackend::NativeEglGbm(_)
                )
                && !self.server.wallpaper_fullscreen_dominant();
            self.publish_wallpaper_visibility(visible);
            if visible {
                return Some(crate::egl_renderer::wallpaper::frame_interval_ns());
            }
        }
        None
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn publish_wallpaper_visibility(&mut self, visible: bool) {
        if self.head.wallpaper_visibility != Some(visible) {
            crate::egl_renderer::wallpaper::publish_visibility(self.head.output_id.get(), visible);
            self.head.wallpaper_visibility = Some(visible);
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn sync_wallpaper_watch(&mut self, visible: bool) -> bool {
        use crate::egl_renderer::wallpaper;
        use std::os::fd::AsRawFd;
        let watching = visible && wallpaper::event_driven_enabled();
        // Stable sessions need only one atomic interest load. Registry lookup
        // is reserved for connection changes, not pointer/Wayland traffic.
        if watching
            && let Some(watch) = self.head.wallpaper_watch.as_mut()
            && watch.registry_revision == wallpaper::socket_registry_revision()
        {
            let (writable, sample_not_before) = watch.publication.interest();
            if watch.observation.writable == writable {
                watch.observation.sample_not_before = sample_not_before;
                return true;
            }
            let mut next = watch.observation.clone();
            next.writable = writable;
            next.sample_not_before = sample_not_before;
            if self
                .event_loop
                .modify(watch.token, next.events())
                .unwrap_or(false)
            {
                watch.observation = next;
                return true;
            }
        }
        let next = watching
            .then(|| wallpaper::socket_publication(self.head.output_id.get()))
            .flatten();
        if let (Some(watch), Some((revision, publication))) =
            (&mut self.head.wallpaper_watch, next.as_ref())
        {
            if std::sync::Arc::ptr_eq(&watch.publication, publication) {
                let (writable, sample_not_before) = publication.interest();
                let mut observation = watch.observation.clone();
                observation.writable = writable;
                observation.sample_not_before = sample_not_before;
                if watch.observation.writable == writable
                    || self
                        .event_loop
                        .modify(watch.token, observation.events())
                        .unwrap_or(false)
                {
                    watch.observation = observation;
                    watch.registry_revision = *revision;
                    return true;
                }
            }
        }
        if let Some(old) = self.head.wallpaper_watch.take() {
            if let Err(error) = self.event_loop.unregister(old.token) {
                eprintln!("wallpaper reactor unregister: {error}");
            }
        }
        let Some((registry_revision, publication)) = next else {
            return false;
        };
        let next = publication.observation();
        match self.event_loop.register_with_events(
            next.fd.as_raw_fd(),
            NativeEventSource::Wallpaper,
            next.events(),
        ) {
            Ok(token) => {
                self.head.wallpaper_watch = Some(WallpaperWatch {
                    token,
                    observation: next,
                    publication,
                    registry_revision,
                });
                true
            }
            Err(error) => {
                eprintln!("wallpaper reactor register: {error}");
                false
            }
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn wallpaper_render_not_before_ns(&self, now_ns: u64) -> Option<u64> {
        let deadline = self
            .head
            .wallpaper_watch
            .as_ref()
            .and_then(|watch| watch.observation.sample_not_before)
            .or_else(|| {
                crate::egl_renderer::wallpaper::retry_deadline(self.head.output_id.get())
            })?;
        let now = std::time::Instant::now();
        (deadline > now)
            .then(|| super::wake_plan::instant_deadline_to_monotonic_ns(deadline, now, now_ns))
    }

    pub(super) fn service_wallpaper_tick(&mut self, now_ns: u64) -> bool {
        let interval = self.wallpaper_tick_interval();
        #[cfg(feature = "wallpaper-runtime")]
        let event_driven = self.sync_wallpaper_watch(interval.is_some());
        let Some(interval) = interval else {
            self.head.wallpaper_next_tick_ns = None;
            return false;
        };
        #[cfg(feature = "wallpaper-runtime")]
        if event_driven
            && self
                .head
                .wallpaper_watch
                .as_ref()
                .is_some_and(|w| !w.observation.ready())
        {
            return false;
        }
        #[cfg(feature = "wallpaper-runtime")]
        if let Some(next) = self.wallpaper_render_not_before_ns(now_ns) {
            self.head.wallpaper_next_tick_ns = Some(next);
            return false;
        }
        if self
            .head
            .wallpaper_next_tick_ns
            .is_none_or(|next| next <= now_ns)
        {
            #[cfg(feature = "wallpaper-runtime")]
            if !event_driven
                && crate::egl_renderer::wallpaper::event_driven_enabled()
                && !crate::egl_renderer::wallpaper::daemon_socket_available()
            {
                self.head.wallpaper_next_tick_ns = Some(now_ns.saturating_add(
                    crate::egl_renderer::wallpaper::PROVIDER_DISCOVERY_INTERVAL.as_nanos() as u64,
                ));
                return false;
            }
            self.head.wallpaper_next_tick_ns = Some(now_ns.saturating_add(interval));
            true
        } else {
            false
        }
    }

    fn wallpaper_wake_deadline(&mut self, now_ns: u64) -> Option<u64> {
        let interval = self.wallpaper_tick_interval();
        #[cfg(feature = "wallpaper-runtime")]
        let event_driven = self.sync_wallpaper_watch(interval.is_some());
        let Some(interval) = interval else {
            self.head.wallpaper_next_tick_ns = None;
            return None;
        };
        #[cfg(feature = "wallpaper-runtime")]
        if event_driven
            && self
                .head
                .wallpaper_watch
                .as_ref()
                .is_some_and(|w| !w.observation.ready())
        {
            // Edge-triggered readiness will wake the reactor for the next
            // message. No timer or repaint while the producer is idle.
            return None;
        }
        #[cfg(feature = "wallpaper-runtime")]
        if let Some(next) = self.wallpaper_render_not_before_ns(now_ns) {
            return Some(next.max(now_ns.saturating_add(1_000_000)));
        }
        #[cfg(feature = "wallpaper-runtime")]
        let interval = if self.head.wallpaper_next_tick_ns.is_none()
            && !event_driven
            && crate::egl_renderer::wallpaper::event_driven_enabled()
            && !crate::egl_renderer::wallpaper::daemon_socket_available()
        {
            crate::egl_renderer::wallpaper::PROVIDER_DISCOVERY_INTERVAL.as_nanos() as u64
        } else {
            interval
        };
        let next = *self
            .head
            .wallpaper_next_tick_ns
            .get_or_insert(now_ns.saturating_add(interval));
        Some(next.max(now_ns.saturating_add(1_000_000)))
    }

    pub(super) fn suspend_wallpaper_watches(&mut self) {
        #[cfg(feature = "wallpaper-runtime")]
        {
            if !crate::egl_renderer::wallpaper::runtime_enabled() {
                return;
            }
            self.publish_wallpaper_visibility(false);
            self.sync_wallpaper_watch(false);
            self.head.wallpaper_next_tick_ns = None;
            for index in 0..self.parked_head_count() {
                self.with_parked_head(index, |runtime| {
                    runtime.publish_wallpaper_visibility(false);
                    runtime.sync_wallpaper_watch(false);
                    runtime.head.wallpaper_next_tick_ns = None;
                });
            }
        }
    }

    pub(super) fn arm_runtime_deadline(&mut self) -> NativeResult<()> {
        let now_ns = monotonic_now_ns()?;
        let mut plan = self.head_runtime_wake_plan(now_ns)?;
        for index in 0..self.parked_head_count() {
            let parked =
                self.with_parked_head(index, |runtime| runtime.head_runtime_wake_plan(now_ns))?;
            plan = plan.merge(parked);
        }
        self.install_native_wake_plan(plan, now_ns)
    }

    fn service_resize_configure_lead(&mut self, now_ns: u64) -> Option<u64> {
        if !self.server.has_pending_resize_configure_lead() {
            return None;
        }
        let (next_refresh_ns, refresh_ns) = self
            .head
            .presentation_deadline
            .next_anchored_refresh_ns(MonotonicTimestampNs::new(now_ns))?;
        self.server
            .service_resize_configure_lead(now_ns, next_refresh_ns, refresh_ns)
    }

    /// Wake plan for the active head plus the global deadlines; heads are
    /// merged by `arm_runtime_deadline`.
    fn head_runtime_wake_plan(&mut self, now_ns: u64) -> NativeResult<NativeWakePlan> {
        let pageflip_timeout_owner: NativePageflipTimeoutOwner =
            self.head.kms_commit_worker_transport.into();
        self.dmabuf_gpu_release_registry.update_retry_for_work(
            self.server.deferred_dmabuf_release_count(),
            self.server.retryable_deferred_dmabuf_release_count(),
            self.server.explicit_release_signal_retry_count(),
            DmabufReleaseRetryReason::NoGpuProofAvailable,
            now_ns,
        );
        let dmabuf_retry_deadline = self.dmabuf_gpu_release_registry.retry_deadline_ns();
        let surface_pacing_deadline = (!self.server.has_surface_pacing_readiness_pending())
            .then(|| self.server.next_surface_pacing_deadline_ns())
            .flatten();
        let control_timeout_deadline = self.control_server.next_deadline_ns();
        let system_action_transport_deadline = self.system_action_transport.next_deadline_ns();
        let scratch_deadline_now = std::time::Instant::now();
        let scratch_maintenance_deadline_ns = self
            .head
            .scanout
            .next_effect_scratch_maintenance_deadline()
            .map(|deadline| {
                super::wake_plan::instant_deadline_to_monotonic_ns(
                    deadline,
                    scratch_deadline_now,
                    now_ns,
                )
            });
        let cursor_animation_deadline_ns =
            self.cursor_manager
                .next_animation_deadline()
                .map(|deadline| {
                    super::wake_plan::instant_deadline_to_monotonic_ns(
                        deadline,
                        scratch_deadline_now,
                        now_ns,
                    )
                });
        let scheduler_wake_requirement = self.current_scheduler_wake_requirement(now_ns)?;
        let scheduler_wake_requirement = gate_scheduler_for_output_configuration(
            self.head.pending_output_configuration.is_some(),
            scheduler_wake_requirement,
        );
        let visual_scene_debt = super::commit_timing::logical_scene_changed(
            self.head.last_rendered_scene_generation,
            self.server.scene_render_generation(),
        );
        // An in-flight render-worker job wakes the reactor through its event
        // fd when it completes. Without counting it, every cycle during a
        // render re-requested an immediate continuation and the reactor spun
        // for the whole render, up to ~1 s while a game saturated the GPU.
        let scene_visual_debt_has_external_wake_owner = scene_visual_debt_has_external_wake_owner(
            self.head.scanout.page_flip_pending(),
            self.head.atomic_commit_arbiter.atomic_commit_pending(),
            self.head.output_render_fence_token.is_some(),
            self.head.scanout.render_worker_busy(),
        );
        // A held secondary-only repaint is owned by its hold deadline (or by
        // the fullscreen owner's next commit), not an immediate continuation.
        let secondary_hold_deadline_ns = self
            .head
            .vrr_cadence
            .secondary_hold()
            .wake_deadline_ns(now_ns);
        // Interactive resize configures go out timed against the next
        // refresh; this sends one that is due and reports the next instant.
        let resize_configure_lead_deadline_ns = self.service_resize_configure_lead(now_ns);
        let idle_notification_deadline_ns = self
            .server
            .service_idle_notifications(scratch_deadline_now)
            .map(|deadline| {
                super::wake_plan::instant_deadline_to_monotonic_ns(
                    deadline,
                    scratch_deadline_now,
                    now_ns,
                )
            });
        let scene_visual_debt_continuation = visual_scene_debt
            && scheduler_wake_requirement.is_none()
            && !scene_visual_debt_has_external_wake_owner
            && secondary_hold_deadline_ns.is_none();
        let wallpaper_deadline_ns = self.wallpaper_wake_deadline(now_ns);
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns,
            primary_deadline: None,
            scheduler_wake_requirement,
            atomic_commit_watchdog_deadline_ns: atomic_commit_watchdog_deadline_for_timeout_owner(
                self.head.atomic_commit_arbiter.watchdog_deadline_ns(),
                pageflip_timeout_owner,
            ),
            explicit_sync_fallback_deadline_ns: self.acquire_watches.next_fallback_deadline_ns(),
            xwayland_timeout_deadline_ns: self.xwayland.next_deadline_ns(),
            cursor_response_deadline_ns: self
                .head
                .cursor_output_arbitration
                .wake_deadline_ns(now_ns),
            cursor_planning_deadline_ns: self
                .head
                .cursor_output_arbitration
                .planning_retry_wake_deadline_ns(now_ns),
            cursor_sync_admission_deadline_ns: (self.head.kms_commit_worker_transport
                == crate::native_output::kms_worker::KmsCommitWorkerTransport::Synchronous)
                .then(|| {
                    self.head
                        .cursor_output_arbitration
                        .synchronous_physical_admission_wake_deadline_ns(now_ns)
                })
                .flatten(),
            control_timeout_deadline_ns: control_timeout_deadline
                .filter(|deadline| *deadline > now_ns),
            system_action_transport_deadline_ns: system_action_transport_deadline
                .filter(|deadline| *deadline > now_ns),
            output_configuration_deadline_ns: match (
                self.head.output_configuration_transactions.deadline_ns(),
                self.head.output_reconfiguration_rearm_retry_deadline_ns,
            ) {
                (Some(transaction), Some(retry)) => Some(transaction.min(retry)),
                (transaction, retry) => transaction.or(retry),
            },
            surface_pacing_deadline_ns: surface_pacing_deadline,
            dmabuf_retry_deadline_ns: dmabuf_retry_deadline,
            keyboard_repeat_deadline_ns: self
                .shutdown
                .is_running()
                .then(|| self.input_state.keyboard_repeat_deadline_ns())
                .flatten(),
            hot_corner_deadline_ns: (self.shutdown.is_running() && self.session.permits_output())
                .then(|| self.input_state.hot_corner_deadline_ns())
                .flatten(),
            scratch_maintenance_deadline_ns,
            cursor_animation_deadline_ns,
            wallpaper_deadline_ns,
            secondary_hold_deadline_ns,
            resize_configure_lead_deadline_ns,
            idle_notification_deadline_ns,
            input_backlog: self.input_epoch.backlog_pending(),
            astrea_publication: self.server.has_pending_astrea_toplevel_publication(),
            commit_timing_planning: self.server.has_pending_commit_timing_planning(),
            xwayland_continuation: self.xwayland.generation().is_some()
                && self.server.has_pending_xwayland_backend_commands(),
            control_timeout_pending: control_timeout_deadline
                .is_some_and(|deadline| deadline <= now_ns),
            scene_visual_debt_continuation,
        });
        if visual_scene_debt
            && plan.deadline.is_none()
            && !scene_visual_debt_has_external_wake_owner
            && !plan
                .continuation
                .contains(NativeContinuationReason::SceneVisualDebt)
        {
            self.wake_authority
                .note_scene_visual_debt_without_wake_owner();
        }
        if visual_scene_debt {
            let wake_owner = if let Some(deadline) = plan.deadline {
                match deadline.owner {
                    NativeDeadlineOwner::FrameScheduler => "deadline:frame_scheduler",
                    NativeDeadlineOwner::PresentationTarget => "deadline:presentation_target",
                    NativeDeadlineOwner::AtomicCommitWatchdog => "deadline:atomic_commit_watchdog",
                    NativeDeadlineOwner::ExplicitSyncFallback => "deadline:explicit_sync_fallback",
                    NativeDeadlineOwner::XwaylandTimeout => "deadline:xwayland_timeout",
                    NativeDeadlineOwner::CursorResponse => "deadline:cursor_response",
                    NativeDeadlineOwner::CursorPlanningRetry => "deadline:cursor_planning_retry",
                    NativeDeadlineOwner::CursorSynchronousAdmission => {
                        "deadline:cursor_sync_admission"
                    }
                    NativeDeadlineOwner::ControlTimeout => "deadline:control_timeout",
                    NativeDeadlineOwner::SystemActionTransport => {
                        "deadline:system_action_transport"
                    }
                    NativeDeadlineOwner::SurfacePacing => "deadline:surface_pacing",
                    NativeDeadlineOwner::DmabufRetry => "deadline:dmabuf_retry",
                    NativeDeadlineOwner::OutputConfiguration => "deadline:output_configuration",
                    NativeDeadlineOwner::KeyboardRepeat => "deadline:keyboard_repeat",
                    NativeDeadlineOwner::ScratchMaintenance => "deadline:scratch_maintenance",
                    NativeDeadlineOwner::CursorAnimation => "deadline:cursor_animation",
                    NativeDeadlineOwner::SecondaryHold => "deadline:secondary_hold",
                    NativeDeadlineOwner::ResizeConfigureLead => "deadline:resize_configure_lead",
                    NativeDeadlineOwner::IdleNotification => "deadline:idle_notification",
                    NativeDeadlineOwner::HotCorner => "deadline:hot_corner",
                    NativeDeadlineOwner::Wallpaper => "deadline:wallpaper",
                }
            } else if plan
                .continuation
                .contains(NativeContinuationReason::FrameScheduler)
            {
                "continuation:frame_scheduler"
            } else if plan
                .continuation
                .contains(NativeContinuationReason::SceneVisualDebt)
            {
                "continuation:scene_visual_debt"
            } else if scene_visual_debt_has_external_wake_owner {
                if self.head.scanout.page_flip_pending() {
                    "external:pageflip"
                } else if self.head.atomic_commit_arbiter.atomic_commit_pending() {
                    "external:atomic_commit"
                } else if self.head.scanout.render_worker_busy() {
                    "external:render_worker"
                } else {
                    "external:render_fence"
                }
            } else {
                "none"
            };
            self.perf.log("native.scene_liveness", || {
                vec![
                    NativePerfField::u64(
                        "last_rendered_scene_generation",
                        self.head.last_rendered_scene_generation,
                    ),
                    NativePerfField::u64(
                        "scene_render_generation",
                        self.server.scene_render_generation(),
                    ),
                    NativePerfField::bool("visual_scene_debt", true),
                    NativePerfField::str("wake_owner", wake_owner),
                ]
            });
        }
        Ok(plan)
    }
}

fn gate_scheduler_for_output_configuration(
    configuration_pending: bool,
    scheduler: NativeSchedulerWakeRequirement,
) -> NativeSchedulerWakeRequirement {
    if configuration_pending {
        NativeSchedulerWakeRequirement::None
    } else {
        scheduler
    }
}

#[cfg(test)]
mod output_configuration_scheduler_tests {
    use super::*;

    #[test]
    fn pending_output_configuration_suppresses_scheduler_admission_wakes() {
        let scheduler = NativeSchedulerWakeRequirement::ImmediatePresentation {
            action: SchedulerDecision::Render,
        };
        assert_eq!(
            gate_scheduler_for_output_configuration(true, scheduler),
            NativeSchedulerWakeRequirement::None
        );
        assert_eq!(
            gate_scheduler_for_output_configuration(false, scheduler),
            scheduler
        );
    }
}

#[cfg(test)]
mod scene_visual_debt_wake_owner_tests {
    use super::scene_visual_debt_has_external_wake_owner;

    #[test]
    fn busy_render_worker_owns_the_scene_debt_wake() {
        assert!(scene_visual_debt_has_external_wake_owner(
            false, false, false, true
        ));
        assert!(!scene_visual_debt_has_external_wake_owner(
            false, false, false, false
        ));
        assert!(scene_visual_debt_has_external_wake_owner(
            true, false, false, false
        ));
    }
}
