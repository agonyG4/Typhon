use std::{
    collections::VecDeque,
    io,
    num::NonZeroU64,
    os::fd::{AsRawFd, OwnedFd, RawFd},
    os::unix::net::UnixStream,
    path::PathBuf,
};
use wayland_server::backend::ClientId;

use crate::process::{
    ChildExit, ChildSupervisor, ManagedProcessId, ProcessGroupPolicy, ProcessKind, ProcessOptions,
    SpawnCommand, SpawnedProcess,
};

use super::trace::{self, TraceFields};
use super::{
    XwaylandAppEnvironment, XwaylandAssociationEvent, XwaylandDndDataRequest, XwaylandDndFeedback,
    XwaylandDndIncomingTransferId, XwaylandDndSourceDataRequest, XwaylandDndSourceTransferId,
    XwaylandDndTransition, XwaylandGeneration, XwaylandMode, XwaylandProxySelectionDataRequest,
    XwaylandProxySelectionTransferId, XwaylandSelectionDataRequest,
    config::{XwaylandConfig, xwm_reactor_hot_path_logging_enabled},
    diagnostics::{StderrRing, XwaylandFailure, XwaylandFailureStage},
    display::DisplayLease,
    displayfd,
    launch::{ChildFdTarget, build_command, build_satellite_command},
    metrics::XwaylandMetrics,
    readiness::XwaylandReadinessSnapshot,
    xwm::{SelectionPayloadTransferId, Xwm, XwmCommand, XwmCommandOutcome, startup::XwmStartup},
};
use crate::compositor::{SurfaceCommitSequence, XwaylandSurfaceCommitObserved};

#[path = "displayfd_service.rs"]
mod displayfd_service;
#[path = "service_managed_dnd.rs"]
mod managed_dnd;
#[path = "service_runtime.rs"]
mod service_runtime;
#[path = "service_state.rs"]
mod service_state;
#[path = "service_support.rs"]
mod service_support;

use service_support::{StderrPipe, classify_exit, duplicate_fd, now_ns, owned_fd_from_stream};

const DISPLAYFD_MAX_BYTES: usize = 32;
const STARTUP_TIMEOUT_NS: u64 = 3_000_000_000;
const BACKOFF_NS: [u64; 3] = [250_000_000, 1_000_000_000, 4_000_000_000];
const CRASH_WINDOW_NS: u64 = 600_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XwaylandStateKind {
    Disabled,
    Armed,
    Starting,
    RunningBase,
    Running,
    Backoff,
    Failed,
    Satellite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XwaylandReactorPurpose {
    ListenFilesystem,
    ListenAbstract,
    DisplayReady,
    Xwm,
    SelectionSink(SelectionPayloadTransferId),
    SelectionSource(XwaylandProxySelectionTransferId),
    DndSource(XwaylandDndSourceTransferId),
    DndSink(XwaylandDndIncomingTransferId),
    Stderr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum XwaylandReactorOwner {
    Service,
    Startup,
    Running,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XwaylandReactorRegistration {
    pub fd: RawFd,
    pub generation: Option<XwaylandGeneration>,
    pub purpose: XwaylandReactorPurpose,
    pub writable: bool,
    pub(crate) owner: XwaylandReactorOwner,
}

#[derive(Debug)]
struct StartingResources {
    generation: XwaylandGeneration,
    process: SpawnedProcess,
    displayfd: OwnedFd,
    displayfd_child_source_fd: RawFd,
    displayfd_reactor_token: Option<u64>,
    private_wayland: Option<UnixStream>,
    wm: Option<UnixStream>,
    xwm_startup: Option<XwmStartup>,
    xwm_reactor_token: Option<u64>,
    display_ready: bool,
    displayfd_registered: bool,
    displayfd_readable: bool,
    private_wayland_endpoint_transferred: bool,
    private_client_attached: bool,
    private_client_authorized: bool,
    shell_ready: bool,
    xwm_connected: bool,
    xwm_capabilities_validated: bool,
    root_initialized: bool,
    displayfd_bytes: Vec<u8>,
    stderr: Option<StderrPipe>,
    started_ns: u64,
    deadline_ns: u64,
}

#[derive(Debug)]
struct RunningBaseResources {
    generation: XwaylandGeneration,
    process: SpawnedProcess,
    private_wayland: Option<UnixStream>,
    _wm: Option<UnixStream>,
    stderr: Option<StderrPipe>,
}

#[derive(Debug)]
struct RunningResources {
    generation: XwaylandGeneration,
    process: SpawnedProcess,
    private_wayland: Option<UnixStream>,
    xwm: Xwm,
    xwm_reactor_token: Option<u64>,
    // x11rb may have buffered events after the kernel socket has become idle.
    drain_pending: bool,
    stderr: Option<StderrPipe>,
}

/// Satellite mode owns no listener registrations and no XWM; it holds only the
/// managed `xwayland-satellite` process and its launch identity.
#[derive(Debug)]
struct SatelliteResources {
    generation: XwaylandGeneration,
    process: SpawnedProcess,
    started_ns: u64,
}

#[derive(Debug, Clone, Copy)]
struct PendingTermination {
    process_id: ManagedProcessId,
    deadline_ns: u64,
    escalated: bool,
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
enum ServiceState {
    Disabled,
    Armed,
    Starting(StartingResources),
    RunningBase(RunningBaseResources),
    Running(Box<RunningResources>),
    Satellite(SatelliteResources),
    Backoff { deadline_ns: u64 },
    Failed,
}

/// Latest outward metadata snapshot per XWayland selection kind.
/// A newer generation's offer can replace an undrained clear from an older
/// generation because each offer is a complete replacement state.
#[derive(Debug, Default)]
struct SelectionMetadataMailbox {
    clipboard: Option<super::XwaylandSelectionEvent>,
    primary: Option<super::XwaylandSelectionEvent>,
}

impl SelectionMetadataMailbox {
    fn push(&mut self, event: super::XwaylandSelectionEvent) {
        match event.kind() {
            super::XwaylandSelectionKind::Clipboard => self.clipboard = Some(event),
            super::XwaylandSelectionKind::Primary => self.primary = Some(event),
        }
    }

    fn take(&mut self) -> Vec<super::XwaylandSelectionEvent> {
        [self.clipboard.take(), self.primary.take()]
            .into_iter()
            .flatten()
            .collect()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        usize::from(self.clipboard.is_some()) + usize::from(self.primary.is_some())
    }
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
enum RetiredResources {
    Starting(StartingResources),
    RunningBase(RunningBaseResources),
    Running(Box<RunningResources>),
}

#[derive(Debug)]
pub struct XwaylandService {
    pub(crate) mode: XwaylandMode,
    pub(crate) next_generation: NonZeroU64,
    pub(crate) config: XwaylandConfig,
    pub(crate) metrics: XwaylandMetrics,
    lease: Option<DisplayLease>,
    app_environment: Option<XwaylandAppEnvironment>,
    reactor_registration_generation: u64,
    state: ServiceState,
    selection_metadata_mailbox: SelectionMetadataMailbox,
    crash_times_ns: VecDeque<u64>,
    backoff_level: usize,
    private_client: Option<(XwaylandGeneration, ClientId)>,
    retired_resources: Vec<RetiredResources>,
    retired_lease: Option<DisplayLease>,
    last_readiness: Option<XwaylandReadinessSnapshot>,
    pending_termination: Option<PendingTermination>,
    latest_failed_stderr: StderrRing,
    latest_failure: Option<XwaylandFailure>,
    satellite_wayland_display: Option<String>,
    cursor_configuration: Option<crate::cursor_theme::CursorConfiguration>,
}

impl XwaylandService {
    pub fn bootstrap() -> io::Result<Self> {
        Self::bootstrap_with_config(XwaylandConfig::from_environment())
    }

    pub fn bootstrap_with_config(config: XwaylandConfig) -> io::Result<Self> {
        let mode = config.mode;
        let lease = if mode.is_enabled() {
            #[cfg(test)]
            if let Some(root) = config.test_root.as_ref() {
                Some(DisplayLease::allocate_for_tests(
                    root,
                    config.display_min,
                    config.display_max,
                )?)
            } else {
                Some(DisplayLease::allocate(
                    config.display_min,
                    config.display_max,
                )?)
            }
            #[cfg(not(test))]
            Some(DisplayLease::allocate(
                config.display_min,
                config.display_max,
            )?)
        } else {
            None
        };
        let state = if mode.is_enabled() {
            ServiceState::Armed
        } else {
            ServiceState::Disabled
        };
        let satellite = mode.is_satellite();
        let app_environment = lease.as_ref().map(|lease| XwaylandAppEnvironment {
            display: lease.display().to_string(),
            // Satellite mode runs its Xwayland without -auth, so apps get no
            // XAUTHORITY.
            xauthority: if satellite {
                PathBuf::new()
            } else {
                lease.xauthority_path().to_owned()
            },
        });
        let mut metrics = XwaylandMetrics::default();
        if app_environment.is_some() {
            metrics.environment_materializations = 1;
        }
        Ok(Self {
            mode,
            next_generation: NonZeroU64::new(1).expect("one is nonzero"),
            config,
            metrics,
            lease,
            app_environment,
            reactor_registration_generation: 1,
            state,
            selection_metadata_mailbox: SelectionMetadataMailbox::default(),
            crash_times_ns: VecDeque::new(),
            backoff_level: 0,
            private_client: None,
            retired_resources: Vec::new(),
            retired_lease: None,
            last_readiness: None,
            pending_termination: None,
            latest_failed_stderr: StderrRing::default(),
            latest_failure: None,
            satellite_wayland_display: None,
            cursor_configuration: None,
        })
    }

    /// Cursor preference for the next Xwayland/satellite process generation.
    pub fn set_cursor_configuration(&mut self, configuration: crate::cursor_theme::CursorConfiguration) {
        self.cursor_configuration = Some(configuration);
    }

    /// Name of the compositor's Wayland socket, which the satellite connects
    /// to as `WAYLAND_DISPLAY`.
    pub fn set_satellite_wayland_display(&mut self, name: impl Into<String>) {
        self.satellite_wayland_display = Some(name.into());
    }

    pub fn bootstrap_with_supervisor(
        config: XwaylandConfig,
        supervisor: &mut ChildSupervisor,
    ) -> io::Result<Self> {
        let eager = config.mode.is_eager();
        let mut service = Self::bootstrap_with_config(config)?;
        if eager {
            service.handle_listener_readiness(supervisor)?;
        }
        Ok(service)
    }

    pub fn state_kind(&self) -> XwaylandStateKind {
        match self.state {
            ServiceState::Disabled => XwaylandStateKind::Disabled,
            ServiceState::Armed => XwaylandStateKind::Armed,
            ServiceState::Starting(_) => XwaylandStateKind::Starting,
            ServiceState::RunningBase(_) => XwaylandStateKind::RunningBase,
            ServiceState::Running(_) => XwaylandStateKind::Running,
            ServiceState::Satellite(_) => XwaylandStateKind::Satellite,
            ServiceState::Backoff { .. } => XwaylandStateKind::Backoff,
            ServiceState::Failed => XwaylandStateKind::Failed,
        }
    }

    pub fn slow_cycle_totals(&self) -> (u64, u64, u64) {
        (
            self.metrics.xwm_events_received,
            self.metrics.property_refresh_completed,
            self.metrics.xwm_drain_budget_exhaustions,
        )
    }

    pub fn readiness_snapshot(&self) -> Option<XwaylandReadinessSnapshot> {
        match &self.state {
            ServiceState::Starting(resources) => Some(self.snapshot_for_starting(resources)),
            ServiceState::RunningBase(_) | ServiceState::Running(_) => self.last_readiness,
            ServiceState::Disabled
            | ServiceState::Armed
            | ServiceState::Satellite(_)
            | ServiceState::Backoff { .. }
            | ServiceState::Failed => self.last_readiness,
        }
    }

    pub fn is_eager(&self) -> bool {
        self.mode.is_eager()
    }

    pub fn app_environment(&self) -> Option<&XwaylandAppEnvironment> {
        match self.state {
            ServiceState::Disabled | ServiceState::Failed => None,
            ServiceState::Armed
            | ServiceState::Starting(_)
            | ServiceState::RunningBase(_)
            | ServiceState::Running(_)
            | ServiceState::Satellite(_)
            | ServiceState::Backoff { .. } => self.app_environment.as_ref(),
        }
    }

    pub fn normal_app_environment(&self) -> Option<&XwaylandAppEnvironment> {
        if !(self.mode.is_managed() || self.mode.is_satellite())
            || matches!(self.state, ServiceState::Disabled | ServiceState::Failed)
        {
            return None;
        }
        self.app_environment()
    }

    pub fn is_managed(&self) -> bool {
        self.mode.is_managed()
    }

    pub fn is_satellite(&self) -> bool {
        self.mode.is_satellite()
    }

    pub fn reactor_registration_generation(&self) -> u64 {
        self.reactor_registration_generation
    }

    pub fn record_reactor_sync(&mut self, reconciled: bool) {
        self.metrics.reactor_sync_requests = self.metrics.reactor_sync_requests.saturating_add(1);
        if reconciled {
            self.metrics.reactor_reconciliations =
                self.metrics.reactor_reconciliations.saturating_add(1);
        } else {
            self.metrics.reactor_unchanged_skips =
                self.metrics.reactor_unchanged_skips.saturating_add(1);
        }
    }

    pub fn note_reactor_registration(
        &mut self,
        registration: XwaylandReactorRegistration,
        registered: bool,
    ) {
        self.note_reactor_registration_with_token(registration, registered, None);
    }

    pub fn note_reactor_registration_with_token(
        &mut self,
        registration: XwaylandReactorRegistration,
        registered: bool,
        reactor_token: Option<u64>,
    ) {
        self.note_reactor_registration_with_token_impl(registration, registered, reactor_token);
    }

    /// Resume only the live generation's budget-exhausted XWM drain. This
    /// also handles events already buffered in x11rb with no fresh EPOLLIN.
    pub fn resume_managed_xwm(&mut self, supervisor: &mut ChildSupervisor) -> bool {
        if !matches!(&self.state, ServiceState::Running(resources) if resources.drain_pending) {
            return false;
        }
        self.drain_managed_xwm(supervisor)
    }

    fn drain_managed_xwm(&mut self, supervisor: &mut ChildSupervisor) -> bool {
        let started = std::time::Instant::now();
        let outgoing_sources_before = match &self.state {
            ServiceState::Running(resources) => resources
                .xwm
                .data_bridge
                .selection_outgoing
                .source_interests()
                .collect::<Vec<_>>(),
            _ => return false,
        };
        let dnd_sources_before = match &self.state {
            ServiceState::Running(resources) => resources.xwm.dnd_source_interests(),
            _ => return false,
        };
        let dnd_sinks_before = match &self.state {
            ServiceState::Running(resources) => resources
                .xwm
                .data_bridge
                .dnd_incoming
                .sink_interests()
                .collect::<Vec<_>>(),
            _ => return false,
        };
        let drain = match &mut self.state {
            ServiceState::Running(resources) => resources
                .xwm
                .drain_events_for_frame(64, std::time::Duration::from_micros(750)),
            _ => return false,
        };
        match drain {
            Ok(drain) => {
                let outgoing_sources_after = match &self.state {
                    ServiceState::Running(resources) => resources
                        .xwm
                        .data_bridge
                        .selection_outgoing
                        .source_interests()
                        .collect::<Vec<_>>(),
                    _ => Vec::new(),
                };
                let dnd_sources_after = match &self.state {
                    ServiceState::Running(resources) => resources.xwm.dnd_source_interests(),
                    _ => Vec::new(),
                };
                let dnd_sinks_after = match &self.state {
                    ServiceState::Running(resources) => resources
                        .xwm
                        .data_bridge
                        .dnd_incoming
                        .sink_interests()
                        .collect::<Vec<_>>(),
                    _ => Vec::new(),
                };
                if outgoing_sources_before != outgoing_sources_after
                    || dnd_sources_before != dnd_sources_after
                    || dnd_sinks_before != dnd_sinks_after
                {
                    self.bump_reactor_registration_generation();
                }
                let (
                    property_metrics,
                    configure_metrics,
                    root_stack_metrics,
                    pending_events,
                    generation,
                ) = match &self.state {
                    ServiceState::Running(resources) => (
                        resources.xwm.property_metrics(),
                        resources.xwm.configure_metrics(),
                        resources.xwm.override_redirect_stack_metrics(),
                        resources.xwm.pending_event_count(),
                        resources.generation,
                    ),
                    _ => return false,
                };
                if xwm_reactor_hot_path_logging_enabled(self.config.log_stderr, trace::enabled()) {
                    eprintln!(
                        "oblivion-one xwayland: event=xwm_reactor_drain generation={generation:?} processed={} budget_exhausted={} pending_events={pending_events}",
                        drain.processed, drain.budget_exhausted,
                    );
                }
                self.metrics.property_refresh_requested = property_metrics.requested;
                self.metrics.property_refresh_completed = property_metrics.completed;
                self.metrics.property_refresh_coalesced = property_metrics.coalesced;
                self.metrics.property_refresh_rejected = property_metrics.rejected;
                self.metrics.property_refresh_stale = property_metrics.stale;
                self.metrics.x11_configure_requests_received = configure_metrics.requests_received;
                self.metrics.x11_configures_issued = configure_metrics.configures_issued;
                self.metrics.x11_configure_notifies_expected_current =
                    configure_metrics.notifies_expected_current;
                self.metrics.x11_configure_notifies_expected_older =
                    configure_metrics.notifies_expected_older;
                self.metrics.x11_configure_notifies_coalesced =
                    configure_metrics.notifies_coalesced;
                self.metrics.x11_configure_notifies_stale_ignored =
                    configure_metrics.notifies_stale_ignored;
                self.metrics.x11_configure_notifies_external_applied =
                    configure_metrics.notifies_external_applied;
                self.metrics.x11_configure_notifies_unknown_preserved =
                    configure_metrics.notifies_unknown_preserved;
                self.metrics.x11_geometry_rollbacks_prevented =
                    configure_metrics.rollbacks_prevented;
                self.metrics.x11_sequence_geometry_conflicts =
                    configure_metrics.sequence_geometry_conflicts;
                self.metrics.x11_sequence_wrap_progress = configure_metrics.sequence_wrap_progress;
                self.metrics.x11_sequence_only_matches_rejected =
                    configure_metrics.sequence_only_matches_rejected;
                self.metrics.x11_client_authoritative_retired_geometry_reuse =
                    configure_metrics.client_authoritative_retired_geometry_reuse;
                self.metrics.x11_ambiguous_identical_geometry_matches =
                    configure_metrics.ambiguous_identical_geometry_matches;
                self.metrics.x11_sequence_collision_managed_preserved =
                    configure_metrics.sequence_collision_managed_preserved;
                self.metrics
                    .x11_sequence_collision_client_authoritative_applied =
                    configure_metrics.sequence_collision_client_authoritative_applied;
                self.metrics.x11_retired_geometry_multiple_matches =
                    configure_metrics.retired_geometry_multiple_matches;
                self.metrics.x11_retired_cookie_match_stale =
                    configure_metrics.retired_cookie_match_stale;
                self.metrics.x11_retired_geometry_reuse_external =
                    configure_metrics.retired_geometry_reuse_external;
                self.metrics.x11_retired_geometry_ambiguous_managed =
                    configure_metrics.retired_geometry_ambiguous_managed;
                self.metrics.override_redirect_stack_queries_issued =
                    root_stack_metrics.queries_issued;
                self.metrics.override_redirect_stack_queries_coalesced =
                    root_stack_metrics.queries_coalesced;
                self.metrics.override_redirect_stack_replies_superseded =
                    root_stack_metrics.replies_superseded;
                self.metrics.override_redirect_stack_replies_incomplete =
                    root_stack_metrics.replies_incomplete;
                self.metrics.override_redirect_stack_snapshots_emitted =
                    root_stack_metrics.snapshots_emitted;
                self.metrics.override_redirect_stack_entries_pruned =
                    root_stack_metrics.entries_pruned;
                self.metrics.xwm_events_received = self
                    .metrics
                    .xwm_events_received
                    .saturating_add(drain.events_processed as u64);
                self.metrics.xwm_drain_max_us = self
                    .metrics
                    .xwm_drain_max_us
                    .max(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
                self.metrics.xwm_events_per_cycle_max = self
                    .metrics
                    .xwm_events_per_cycle_max
                    .max(drain.events_processed as u64);
                if drain.budget_exhausted {
                    self.metrics.xwm_drain_budget_exhaustions =
                        self.metrics.xwm_drain_budget_exhaustions.saturating_add(1);
                }
                if let ServiceState::Running(resources) = &mut self.state {
                    resources.drain_pending = drain.budget_exhausted;
                }
                drain.budget_exhausted
            }
            Err(error) => {
                self.fail_managed_xwm(
                    supervisor,
                    XwaylandFailureStage::Reactor,
                    io::Error::other(error),
                );
                false
            }
        }
    }

    fn fail_managed_xwm(
        &mut self,
        supervisor: &mut ChildSupervisor,
        stage: XwaylandFailureStage,
        error: io::Error,
    ) {
        let Some(process_id) = (match &self.state {
            ServiceState::Running(resources) => Some(resources.process.id),
            _ => return,
        }) else {
            return;
        };
        let generation = self.generation();
        self.metrics.xwm_connection_failures =
            self.metrics.xwm_connection_failures.saturating_add(1);
        self.record_failure(generation, stage, &error);
        eprintln!(
            "oblivion-one xwayland: event=xwm_failure generation={generation:?} stage={stage:?} reason={error}"
        );
        self.private_client = None;
        self.mark_stderr_failure();
        if let Err(cleanup_error) = self.request_process_termination(supervisor, process_id) {
            eprintln!(
                "oblivion-one xwayland: event=xwm_cleanup_failure generation={generation:?} reason={cleanup_error}"
            );
        }
        self.enter_failure_backoff(now_ns().unwrap_or_default());
    }

    pub fn display_number(&self) -> Option<u32> {
        self.lease.as_ref().map(DisplayLease::display_number)
    }

    pub fn recent_failure_diagnostics(&self) -> Vec<String> {
        self.latest_failed_stderr
            .lines()
            .map(|line| {
                if line.truncated {
                    format!("{} [truncated]", line.text)
                } else {
                    line.text.clone()
                }
            })
            .collect()
    }

    pub fn take_private_wayland_client(
        &mut self,
        generation: XwaylandGeneration,
    ) -> Option<UnixStream> {
        match &mut self.state {
            ServiceState::Starting(resources) if resources.generation == generation => {
                let stream = resources.private_wayland.take();
                if stream.is_some() {
                    resources.private_wayland_endpoint_transferred = true;
                }
                stream
            }
            ServiceState::RunningBase(resources) if resources.generation == generation => {
                resources.private_wayland.take()
            }
            ServiceState::Running(resources) if resources.generation == generation => {
                resources.private_wayland.take()
            }
            _ => None,
        }
    }

    pub fn handle_private_client_disconnected(
        &mut self,
        generation: XwaylandGeneration,
        supervisor: &mut ChildSupervisor,
    ) -> io::Result<()> {
        if self.generation() != Some(generation) {
            self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
            return Ok(());
        }
        self.private_client = None;
        let process_id = match &self.state {
            ServiceState::Starting(resources) => Some(resources.process.id),
            ServiceState::RunningBase(resources) => Some(resources.process.id),
            ServiceState::Running(resources) => Some(resources.process.id),
            ServiceState::Satellite(resources) => Some(resources.process.id),
            _ => None,
        };
        if let Some(process_id) = process_id {
            self.request_process_termination(supervisor, process_id)?;
        }
        self.mark_stderr_failure();
        self.enter_failure_backoff(now_ns()?);
        Ok(())
    }

    pub fn handle_listener_readiness(
        &mut self,
        supervisor: &mut ChildSupervisor,
    ) -> io::Result<bool> {
        if !matches!(self.state, ServiceState::Armed) {
            return Ok(false);
        }
        if matches!(
            self.mode,
            XwaylandMode::BaseLazy | XwaylandMode::ManagedLazy | XwaylandMode::Satellite
        ) {
            self.metrics.lazy_triggers = self.metrics.lazy_triggers.saturating_add(1);
        }
        let started = if self.mode.is_satellite() {
            self.start_satellite(supervisor)
        } else {
            self.start_generation(supervisor)
        };
        match started {
            Ok(()) => Ok(true),
            Err(error) => {
                self.enter_failure_backoff(now_ns()?);
                Err(error)
            }
        }
    }

    pub fn handle_reactor_event(
        &mut self,
        purpose: XwaylandReactorPurpose,
        generation: Option<XwaylandGeneration>,
        flags: u32,
        supervisor: &mut ChildSupervisor,
    ) -> io::Result<bool> {
        self.handle_reactor_event_with_token(purpose, generation, flags, 0, supervisor)
    }

    pub fn handle_reactor_event_with_token(
        &mut self,
        purpose: XwaylandReactorPurpose,
        generation: Option<XwaylandGeneration>,
        flags: u32,
        reactor_token: u64,
        supervisor: &mut ChildSupervisor,
    ) -> io::Result<bool> {
        let event_flags = libc::EPOLLIN as u32
            | libc::EPOLLOUT as u32
            | libc::EPOLLERR as u32
            | libc::EPOLLHUP as u32
            | libc::EPOLLRDHUP as u32;
        let error_flags = libc::EPOLLERR as u32 | libc::EPOLLHUP as u32 | libc::EPOLLRDHUP as u32;
        if flags & event_flags == 0 {
            return Ok(false);
        }
        match purpose {
            XwaylandReactorPurpose::ListenFilesystem | XwaylandReactorPurpose::ListenAbstract => {
                if flags & libc::EPOLLIN as u32 != 0 {
                    return self.handle_listener_readiness(supervisor);
                }
            }
            XwaylandReactorPurpose::DisplayReady => {
                if let Some(generation) = generation {
                    if reactor_token != 0
                        && self.displayfd_reactor_token(generation) != Some(reactor_token)
                    {
                        self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                        return Ok(false);
                    }
                    self.log_displayfd_event(
                        "displayfd_epoll",
                        None,
                        Some(generation),
                        self.process_id_for_generation(generation),
                        self.displayfd_parent_fd(generation),
                        self.displayfd_child_source_fd(generation),
                        Some(reactor_token),
                        Some(flags),
                        None,
                    );
                    self.handle_displayfd_ready_with_flags(generation, flags, supervisor)?;
                }
            }
            XwaylandReactorPurpose::Xwm => {
                let state = self.reactor_state_label();
                let fd = generation
                    .and_then(|generation| self.managed_xwm_fd(generation))
                    .unwrap_or(-1);
                if xwm_reactor_hot_path_logging_enabled(self.config.log_stderr, trace::enabled()) {
                    eprintln!(
                        "oblivion-one xwayland: event=xwm_reactor_ready state={state} generation={generation:?} fd={fd} token={reactor_token} flags=0x{flags:x}",
                    );
                }
                if generation != self.generation() {
                    self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                    eprintln!(
                        "oblivion-one xwayland: event=xwm_reactor_rejected reason=stale_generation"
                    );
                    return Ok(false);
                }
                if reactor_token != 0
                    && self.xwm_reactor_token(generation.expect("XWM event generation"))
                        != Some(reactor_token)
                {
                    self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                    eprintln!(
                        "oblivion-one xwayland: event=xwm_reactor_rejected reason=stale_token"
                    );
                    return Ok(false);
                }
                self.metrics.xwm_reactor_events = self.metrics.xwm_reactor_events.saturating_add(1);
                self.bump_reactor_registration_generation();
                let readable = flags & libc::EPOLLIN as u32 != 0;
                let writable = flags & libc::EPOLLOUT as u32 != 0;
                if matches!(self.state, ServiceState::Starting(_)) && (readable || writable) {
                    match self.initialize_managed_xwm(
                        generation.expect("XWM registration has a generation"),
                        supervisor,
                    ) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                        Err(error) => {
                            eprintln!(
                                "oblivion-one xwayland: event=xwm_startup_reactor_failure generation={generation:?} reason={error} detail={:?}",
                                match &self.state {
                                    ServiceState::Starting(resources) => resources
                                        .xwm_startup
                                        .as_ref()
                                        .and_then(XwmStartup::last_error),
                                    _ => None,
                                }
                            );
                        }
                    }
                }
                let startup_flush = if writable {
                    match &self.state {
                        ServiceState::Starting(resources) => {
                            resources.xwm_startup.as_ref().map(XwmStartup::flush_output)
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(Err(error)) = startup_flush {
                    let error = io::Error::other(error);
                    let _ = self.fail_generation_with_stage(
                        supervisor,
                        XwaylandFailureStage::StartupFlush,
                        error,
                    );
                    return Ok(false);
                }
                // A readable edge paired with HUP/RDHUP is drained first. This
                // preserves the final replies/events and only then retires the
                // generation if the connection is actually closed.
                let mut continuation = false;
                if readable && matches!(self.state, ServiceState::Running(_)) {
                    continuation = self.drain_managed_xwm(supervisor);
                }
                if writable
                    && let ServiceState::Running(resources) = &self.state
                    && let Err(error) = resources.xwm.flush_output()
                {
                    self.fail_managed_xwm(
                        supervisor,
                        XwaylandFailureStage::CommandFlush,
                        io::Error::other(error),
                    );
                    return Ok(false);
                }
                if flags & error_flags != 0 {
                    let error = io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "XWM connection reported a reactor error",
                    );
                    if matches!(self.state, ServiceState::Starting(_)) {
                        let _ = self.fail_generation_with_stage(
                            supervisor,
                            XwaylandFailureStage::Reactor,
                            error,
                        );
                    } else {
                        self.fail_managed_xwm(supervisor, XwaylandFailureStage::Reactor, error);
                    }
                    return Ok(false);
                }
                return Ok(continuation);
            }
            XwaylandReactorPurpose::SelectionSink(transfer_id) => {
                let Some(generation) = generation else {
                    self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                    return Ok(false);
                };
                if Some(generation) != self.generation() {
                    self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                    return Ok(false);
                }
                let now = now_ns()?;
                let outcome = match &mut self.state {
                    ServiceState::Running(resources) => {
                        super::xwm::selection_payload::handle_sink_ready(
                            &mut resources.xwm,
                            transfer_id,
                            super::xwm::data_bridge::BridgeGeneration::from(generation),
                            reactor_token,
                            flags,
                            now,
                        )
                    }
                    _ => return Ok(false),
                };
                match outcome {
                    Ok(changed) => {
                        if changed {
                            self.bump_reactor_registration_generation();
                        }
                        return Ok(false);
                    }
                    Err(error) => {
                        self.fail_managed_xwm(
                            supervisor,
                            XwaylandFailureStage::Reactor,
                            io::Error::other(error),
                        );
                        return Ok(false);
                    }
                }
            }
            XwaylandReactorPurpose::SelectionSource(transfer_id) => {
                let Some(generation) = generation else {
                    self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                    return Ok(false);
                };
                if Some(generation) != self.generation() {
                    self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                    return Ok(false);
                }
                let now = now_ns()?;
                let outcome = match &mut self.state {
                    ServiceState::Running(resources) => {
                        super::xwm::selection_outgoing::handle_source_ready(
                            &mut resources.xwm,
                            transfer_id,
                            super::xwm::data_bridge::BridgeGeneration::from(generation),
                            reactor_token,
                            flags,
                            now,
                        )
                    }
                    _ => return Ok(false),
                };
                match outcome {
                    Ok(changed) => {
                        if changed {
                            self.bump_reactor_registration_generation();
                        }
                        return Ok(false);
                    }
                    Err(error) => {
                        self.fail_managed_xwm(
                            supervisor,
                            XwaylandFailureStage::Reactor,
                            io::Error::other(error),
                        );
                        return Ok(false);
                    }
                }
            }
            XwaylandReactorPurpose::DndSource(transfer_id) => {
                let Some(generation) = generation else {
                    self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                    return Ok(false);
                };
                if Some(generation) != self.generation() {
                    self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                    return Ok(false);
                }
                let now = now_ns()?;
                let outcome = match &mut self.state {
                    ServiceState::Running(resources) => resources.xwm.handle_dnd_source_ready(
                        transfer_id,
                        generation,
                        reactor_token,
                        now,
                    ),
                    _ => return Ok(false),
                };
                match outcome {
                    Ok(changed) => {
                        if changed {
                            self.bump_reactor_registration_generation();
                        }
                        return Ok(false);
                    }
                    Err(error) => {
                        self.fail_managed_xwm(
                            supervisor,
                            XwaylandFailureStage::Reactor,
                            io::Error::other(error),
                        );
                        return Ok(false);
                    }
                }
            }
            XwaylandReactorPurpose::DndSink(transfer_id) => {
                let Some(generation) = generation else {
                    self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                    return Ok(false);
                };
                if Some(generation) != self.generation() {
                    self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                    return Ok(false);
                }
                let now = now_ns()?;
                let outcome = match &mut self.state {
                    ServiceState::Running(resources) => {
                        super::xwm::data_bridge::dnd_incoming::handle_sink_ready(
                            &mut resources.xwm,
                            transfer_id,
                            generation,
                            reactor_token,
                            flags,
                            now,
                        )
                    }
                    _ => return Ok(false),
                };
                match outcome {
                    Ok(changed) => {
                        if changed {
                            self.bump_reactor_registration_generation();
                        }
                        return Ok(false);
                    }
                    Err(error) => {
                        self.fail_managed_xwm(
                            supervisor,
                            XwaylandFailureStage::Reactor,
                            io::Error::other(error),
                        );
                        return Ok(false);
                    }
                }
            }
            XwaylandReactorPurpose::Stderr => {
                let Some(generation) = generation else {
                    self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                    return Ok(false);
                };
                if Some(generation) != self.generation() {
                    self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                    return Ok(false);
                }
                self.handle_stderr_ready(generation)?;
            }
        }
        Ok(false)
    }

    fn start_satellite(&mut self, supervisor: &mut ChildSupervisor) -> io::Result<()> {
        let wayland_display = self.satellite_wayland_display.clone().ok_or_else(|| {
            io::Error::other(
                "XWayland satellite start requested without a compositor WAYLAND_DISPLAY",
            )
        })?;
        let generation = self.allocate_generation()?;
        let started_ns = now_ns()?;
        let lease = self.lease.as_ref().ok_or_else(|| {
            io::Error::other("XWayland satellite start requested without a display lease")
        })?;
        let mut launch = SpawnCommand::new(build_satellite_command(
            &self.config.satellite_binary,
            lease,
            &wayland_display,
        ));
        if let Some(cursor) = &self.cursor_configuration {
            crate::launch_env::configure_cursor_environment(&mut launch.command, cursor);
        }
        let (filesystem_listener, abstract_listener) = lease.listener_fds();
        launch.map_fd(
            duplicate_fd(filesystem_listener)?,
            ChildFdTarget::FilesystemListen.raw_fd(),
        )?;
        launch.map_fd(
            duplicate_fd(abstract_listener)?,
            ChildFdTarget::AbstractListen.raw_fd(),
        )?;
        let options = ProcessOptions::new(ProcessKind::Xwayland)
            .session_owned(true)
            .with_process_group_policy(ProcessGroupPolicy::Dedicated);
        let process = launch.spawn(supervisor, options)?;
        eprintln!(
            "oblivion-one xwayland: event=satellite_started generation={generation:?} display={} process_id={} pid={}",
            lease.display(),
            process.id.get(),
            process.pid,
        );
        // Listener registrations belong to the Armed state; the satellite now
        // owns accept, so the reactor must drop them.
        self.bump_reactor_registration_generation();
        self.state = ServiceState::Satellite(SatelliteResources {
            generation,
            process,
            started_ns,
        });
        self.metrics.state_transitions = self.metrics.state_transitions.saturating_add(1);
        self.log_state_transition();
        Ok(())
    }

    fn start_generation(&mut self, supervisor: &mut ChildSupervisor) -> io::Result<()> {
        let generation = self.allocate_generation()?;
        let started_ns = now_ns()?;
        let deadline_ns = started_ns.saturating_add(STARTUP_TIMEOUT_NS);
        let lease = self
            .lease
            .as_ref()
            .ok_or_else(|| io::Error::other("XWayland start requested without a display lease"))?;
        let (private_wayland, private_wayland_child) = UnixStream::pair()?;
        let (wm, wm_child) = UnixStream::pair()?;
        let (displayfd, displayfd_child) = displayfd::create_pipe()?;
        let displayfd_parent_fd = displayfd.as_raw_fd();
        let displayfd_child_source_fd = displayfd_child.as_raw_fd();
        self.log_displayfd_event(
            "displayfd_created",
            None,
            Some(generation),
            None,
            Some(displayfd_parent_fd),
            Some(displayfd_child_source_fd),
            None,
            None,
            Some(0),
        );
        let mut launch = SpawnCommand::new(build_command(&self.config.binary, lease));
        if let Some(cursor) = &self.cursor_configuration {
            crate::launch_env::configure_cursor_environment(&mut launch.command, cursor);
        }
        launch.map_fd(
            owned_fd_from_stream(private_wayland_child),
            ChildFdTarget::WaylandSocket.raw_fd(),
        )?;
        launch.map_fd(owned_fd_from_stream(wm_child), ChildFdTarget::Wm.raw_fd())?;
        launch.map_fd(displayfd_child, ChildFdTarget::DisplayFd.raw_fd())?;
        let (filesystem_listener, abstract_listener) = lease.listener_fds();
        launch.map_fd(
            duplicate_fd(filesystem_listener)?,
            ChildFdTarget::FilesystemListen.raw_fd(),
        )?;
        launch.map_fd(
            duplicate_fd(abstract_listener)?,
            ChildFdTarget::AbstractListen.raw_fd(),
        )?;
        let options = ProcessOptions::new(ProcessKind::Xwayland)
            .session_owned(true)
            .with_process_group_policy(ProcessGroupPolicy::Dedicated);
        let spawned = launch.spawn_with_stderr(supervisor, options)?;
        let process = spawned.process;
        let stderr = Some(StderrPipe::new(spawned.stderr, self.config.log_stderr));
        self.log_displayfd_event(
            "displayfd_child_mapped",
            None,
            Some(generation),
            Some(process.id),
            Some(displayfd_parent_fd),
            Some(displayfd_child_source_fd),
            None,
            None,
            None,
        );
        self.state = ServiceState::Starting(StartingResources {
            generation,
            process,
            displayfd,
            displayfd_child_source_fd,
            displayfd_reactor_token: None,
            private_wayland: Some(private_wayland),
            wm: Some(wm),
            xwm_startup: None,
            xwm_reactor_token: None,
            display_ready: false,
            displayfd_registered: false,
            displayfd_readable: false,
            private_wayland_endpoint_transferred: false,
            private_client_attached: false,
            private_client_authorized: false,
            shell_ready: false,
            xwm_connected: false,
            xwm_capabilities_validated: false,
            root_initialized: false,
            displayfd_bytes: Vec::new(),
            stderr,
            started_ns,
            deadline_ns,
        });
        // Armed listeners are replaced by the generation's displayfd and stderr.
        self.bump_reactor_registration_generation();
        self.metrics.state_transitions = self.metrics.state_transitions.saturating_add(1);
        self.log_state_transition();
        Ok(())
    }

    pub fn handle_stderr_ready(&mut self, generation: XwaylandGeneration) -> io::Result<()> {
        self.handle_stderr_ready_impl(generation)
    }

    #[cfg(test)]
    pub(crate) fn handle_shell_bind(&mut self, generation: XwaylandGeneration) -> io::Result<()> {
        self.mark_shell_ready(generation)
    }

    #[cfg(test)]
    pub(crate) fn mark_display_ready_for_tests(&mut self, generation: XwaylandGeneration) {
        if let ServiceState::Starting(resources) = &mut self.state
            && resources.generation == generation
        {
            resources.display_ready = true;
            resources.displayfd_registered = false;
        }
    }

    #[cfg(test)]
    pub(crate) fn install_xwm_startup_for_tests(&mut self, generation: XwaylandGeneration) {
        let ServiceState::Starting(resources) = &mut self.state else {
            return;
        };
        if resources.generation != generation {
            return;
        }
        let Ok((startup_stream, _peer)) = UnixStream::pair() else {
            return;
        };
        resources.wm = None;
        resources.xwm_startup =
            Some(XwmStartup::new(generation, startup_stream).expect("test XWM startup transport"));
    }

    #[cfg(test)]
    pub(crate) fn install_running_xwm_focus_fixture_for_tests(
        &mut self,
        generation: XwaylandGeneration,
        xid: u32,
        issued_at_ns: u64,
    ) -> Option<UnixStream> {
        let state = std::mem::replace(&mut self.state, ServiceState::Disabled);
        let ServiceState::Starting(resources) = state else {
            self.state = state;
            return None;
        };
        if resources.generation != generation {
            self.state = ServiceState::Starting(resources);
            return None;
        }
        let (mut xwm, peer) = crate::xwayland::xwm::test_fixture_for_tests(generation);
        xwm.install_focus_fixture_for_tests(xid, issued_at_ns);
        let mut readiness = self.snapshot_for_starting(&resources);
        readiness.xwm_connected = true;
        readiness.xwm_capabilities_validated = true;
        readiness.root_initialized = true;
        readiness.readiness_complete = true;
        self.last_readiness = Some(readiness);
        self.state = ServiceState::Running(Box::new(RunningResources {
            generation: resources.generation,
            process: resources.process,
            private_wayland: resources.private_wayland,
            xwm,
            xwm_reactor_token: None,
            drain_pending: false,
            stderr: resources.stderr,
        }));
        self.metrics.state_transitions = self.metrics.state_transitions.saturating_add(1);
        Some(peer)
    }

    #[cfg(test)]
    pub(crate) fn confirm_focus_for_tests(
        &mut self,
        generation: XwaylandGeneration,
        xid: u32,
        sequence: u16,
    ) {
        if let ServiceState::Running(resources) = &mut self.state
            && resources.generation == generation
        {
            resources.xwm.confirm_focus_for_tests(xid, sequence);
        }
    }

    #[cfg(test)]
    pub(crate) fn destroy_focus_target_for_tests(
        &mut self,
        generation: XwaylandGeneration,
        xid: u32,
    ) {
        if let ServiceState::Running(resources) = &mut self.state
            && resources.generation == generation
        {
            resources.xwm.destroy_focus_target_for_tests(xid);
        }
    }

    pub fn authorize_private_client(
        &mut self,
        generation: XwaylandGeneration,
        client_id: ClientId,
    ) {
        self.private_client = Some((generation, client_id));
        if let ServiceState::Starting(resources) = &mut self.state
            && resources.generation == generation
        {
            resources.private_client_attached = true;
            resources.private_client_authorized = true;
        }
        self.log_readiness_progress("private_client_authorized");
    }

    pub fn handle_shell_bind_for_client(
        &mut self,
        generation: XwaylandGeneration,
        client_id: &ClientId,
    ) -> io::Result<()> {
        if self
            .private_client
            .as_ref()
            .is_none_or(|(expected_generation, expected_client)| {
                *expected_generation != generation || expected_client != client_id
            })
        {
            self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
            self.metrics.unauthorized_bind_attempts =
                self.metrics.unauthorized_bind_attempts.saturating_add(1);
            eprintln!(
                "oblivion-one xwayland: event=unauthorized_shell_bind generation={generation:?}"
            );
            return Ok(());
        }
        self.mark_shell_ready(generation)
    }

    pub fn record_stale_reactor_event(&mut self) {
        self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
        eprintln!("oblivion-one xwayland: event=stale_reactor_event");
    }

    fn mark_shell_ready(&mut self, generation: XwaylandGeneration) -> io::Result<()> {
        let ServiceState::Starting(resources) = &mut self.state else {
            return Ok(());
        };
        if resources.generation != generation {
            self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
            return Ok(());
        }
        resources.shell_ready = true;
        self.maybe_mark_running();
        self.log_readiness_progress("xwayland_shell_bound");
        Ok(())
    }

    fn maybe_mark_running(&mut self) {
        let ready = matches!(
            &self.state,
            ServiceState::Starting(resources) if resources.display_ready && resources.shell_ready
        );
        if !ready || self.config.profile == super::config::XwaylandProfile::Managed {
            return;
        }
        let ServiceState::Starting(resources) =
            std::mem::replace(&mut self.state, ServiceState::Disabled)
        else {
            unreachable!("readiness state changed while promoting XWayland")
        };
        let mut readiness = self.snapshot_for_starting(&resources);
        readiness.readiness_complete = true;
        self.last_readiness = Some(readiness);
        self.state = ServiceState::RunningBase(RunningBaseResources {
            generation: resources.generation,
            process: resources.process,
            private_wayland: resources.private_wayland,
            _wm: resources.wm,
            stderr: resources.stderr,
        });
        self.metrics.startup_duration_ns = now_ns()
            .ok()
            .map(|now| now.saturating_sub(resources.started_ns));
        self.metrics.state_transitions = self.metrics.state_transitions.saturating_add(1);
        eprintln!(
            "oblivion-one xwayland: event=readiness_complete generation={:?} display={:?} startup_ns={:?}",
            resources.generation,
            self.display_number(),
            self.metrics.startup_duration_ns
        );
        self.log_state_transition();
    }

    pub fn handle_process_exit(&mut self, exit: &ChildExit) -> io::Result<bool> {
        let compositor_requested = self
            .pending_termination
            .is_some_and(|pending| pending.process_id == exit.id);
        if compositor_requested {
            self.pending_termination = None;
        }
        // A satellite is a running process: a clean exit re-arms it so the next
        // X11 connection relaunches it, and a crash enters failure backoff.
        let ready = matches!(
            self.state,
            ServiceState::RunningBase(_) | ServiceState::Running(_) | ServiceState::Satellite(_)
        );
        let process = match &self.state {
            ServiceState::Starting(resources) => resources.process,
            ServiceState::RunningBase(resources) => resources.process,
            ServiceState::Running(resources) => resources.process,
            ServiceState::Satellite(resources) => resources.process,
            _ => return Ok(false),
        };
        let exit_class = classify_exit(ready, compositor_requested, exit.status.success());
        eprintln!(
            "oblivion-one xwayland: event=exit_class generation={:?} class={exit_class:?}",
            self.generation()
        );
        if process.id != exit.id {
            self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
            return Ok(false);
        }
        if let ServiceState::Satellite(resources) = &self.state {
            eprintln!(
                "oblivion-one xwayland: event=satellite_exit generation={:?} process_id={} uptime_ns={} success={}",
                resources.generation,
                exit.id.get(),
                now_ns()?.saturating_sub(resources.started_ns),
                exit.status.success(),
            );
        }
        if let Some(mut readiness) = self.readiness_snapshot() {
            readiness.process_alive = false;
            readiness.readiness_complete = false;
            eprintln!(
                "oblivion-one xwayland: event=process_exit generation={:?} display={} process_id={} success={} missing={:?}",
                readiness.generation,
                readiness.display,
                readiness.process_id.get(),
                exit.status.success(),
                readiness.missing_conditions(),
            );
            self.last_readiness = Some(readiness);
        }
        match exit_class {
            super::diagnostics::XwaylandExitClass::ExpectedIdleExitAfterRunning => {
                self.rearm(true);
            }
            super::diagnostics::XwaylandExitClass::ExpectedShutdownAfterRunning
            | super::diagnostics::XwaylandExitClass::CompositorRequestedTermination => {
                self.disable_after_process_exit();
            }
            super::diagnostics::XwaylandExitClass::StartupExitBeforeReadiness
            | super::diagnostics::XwaylandExitClass::CrashOrSignal => {
                self.mark_stderr_failure();
                self.enter_failure_backoff(now_ns()?);
            }
        }
        Ok(true)
    }

    pub fn record_association_events(&mut self, events: &[XwaylandAssociationEvent]) {
        if !events.is_empty() {
            self.bump_reactor_registration_generation();
        }
        let mut stale_or_rejected = 0u64;
        if let ServiceState::Running(resources) = &mut self.state {
            for event in events.iter().copied() {
                if resources.xwm.ingest_wayland_association(event).is_err() {
                    stale_or_rejected = stale_or_rejected.saturating_add(1);
                }
            }
        }
        for event in events {
            match event {
                XwaylandAssociationEvent::Committed {
                    generation,
                    serial,
                    surface_id,
                } => {
                    self.metrics.association_commits =
                        self.metrics.association_commits.saturating_add(1);
                    trace::emit("association_wayland_event", || {
                        TraceFields::new()
                            .field("source", "wayland")
                            .field("association_action", "committed")
                            .field("generation", generation.get())
                            .field("association_serial", serial.get())
                            .field("surface_id", surface_id)
                    });
                    eprintln!("oblivion-one xwayland: event=association_commit detail={event:?}");
                }
                XwaylandAssociationEvent::Removed {
                    generation,
                    serial,
                    surface_id,
                } => {
                    self.metrics.association_removals =
                        self.metrics.association_removals.saturating_add(1);
                    trace::emit("association_wayland_event", || {
                        TraceFields::new()
                            .field("source", "wayland")
                            .field("association_action", "removed")
                            .field("generation", generation.get())
                            .field("association_serial", serial.get())
                            .field("surface_id", surface_id)
                    });
                    eprintln!("oblivion-one xwayland: event=association_remove detail={event:?}");
                }
            }
        }
        self.metrics.stale_events = self.metrics.stale_events.saturating_add(stale_or_rejected);
    }

    pub fn take_managed_association_events(&mut self) -> Vec<super::xwm::XwmAssociationEvent> {
        match &mut self.state {
            ServiceState::Running(resources) => resources.xwm.take_association_events(),
            _ => Vec::new(),
        }
    }

    pub fn mark_managed_surface_buffer_ready(
        &mut self,
        supervisor: &mut ChildSupervisor,
        generation: XwaylandGeneration,
        surface_id: u32,
    ) -> io::Result<()> {
        trace::emit("buffer_ready_forwarded", || {
            TraceFields::new()
                .field("source", "native_runtime")
                .field("generation", generation.get())
                .field("surface_id", surface_id)
        });
        let result = match &mut self.state {
            ServiceState::Running(resources) if resources.generation == generation => resources
                .xwm
                .mark_surface_buffer_ready(generation, surface_id)
                .map_err(io::Error::other),
            ServiceState::Running(_) => {
                self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(error) = result {
            self.fail_managed_xwm(supervisor, XwaylandFailureStage::BufferReady, error);
        }
        Ok(())
    }

    pub fn mark_managed_surface_commit_observed(
        &mut self,
        supervisor: &mut ChildSupervisor,
        event: XwaylandSurfaceCommitObserved,
    ) -> io::Result<()> {
        trace::emit("commit_observed_forwarded", || {
            TraceFields::new()
                .field("source", "native_runtime")
                .field("generation", event.generation.get())
                .field("surface_id", event.surface_id)
                .field("association_serial", event.association_serial.get())
                .field("commit_sequence", event.commit_sequence.get())
                .optional("buffer_id", event.buffer_id.map(|buffer| buffer.get()))
                .optional("buffer_width", event.buffer_size.map(|size| size.width))
                .optional("buffer_height", event.buffer_size.map(|size| size.height))
        });
        let result = match &mut self.state {
            ServiceState::Running(resources) if resources.generation == event.generation => {
                resources
                    .xwm
                    .mark_surface_commit_observed(event)
                    .map_err(io::Error::other)
            }
            ServiceState::Running(_) => {
                self.metrics.stale_events = self.metrics.stale_events.saturating_add(1);
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(error) = result {
            self.fail_managed_xwm(supervisor, XwaylandFailureStage::BufferReady, error);
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn mark_managed_surface_commit_for_test(
        &mut self,
        supervisor: &mut ChildSupervisor,
        generation: XwaylandGeneration,
        surface_id: u32,
        commit_sequence: u64,
    ) -> io::Result<()> {
        let association_serial = match &self.state {
            ServiceState::Running(resources) if resources.generation == generation => resources
                .xwm
                .association
                .completed
                .values()
                .find(|association| association.surface_id == surface_id)
                .map(|association| association.serial),
            _ => None,
        };
        let Some(association_serial) = association_serial else {
            return Ok(());
        };
        self.mark_managed_surface_commit_observed(
            supervisor,
            XwaylandSurfaceCommitObserved {
                generation,
                surface_id,
                association_serial,
                commit_sequence: SurfaceCommitSequence(commit_sequence),
                buffer_id: None,
                buffer_size: None,
            },
        )
    }

    pub fn take_managed_xwm_events(&mut self) -> Vec<super::xwm::XwmEvent> {
        let events = match &mut self.state {
            ServiceState::Running(resources) => resources
                .xwm
                .take_events()
                .inspect(|event| match event {
                    super::xwm::XwmEvent::ResizeSyncAckObserved { .. } => {
                        self.metrics.resize_sync_acks =
                            self.metrics.resize_sync_acks.saturating_add(1);
                    }
                    super::xwm::XwmEvent::ResizeSyncPresented { .. } => {
                        self.metrics.resize_sync_presented =
                            self.metrics.resize_sync_presented.saturating_add(1);
                    }
                    super::xwm::XwmEvent::ResizeSyncPresentedIntermediate { .. } => {
                        self.metrics.resize_sync_presented =
                            self.metrics.resize_sync_presented.saturating_add(1);
                    }
                    super::xwm::XwmEvent::ResizeSyncTimedOut { .. } => {
                        self.metrics.resize_sync_timeouts =
                            self.metrics.resize_sync_timeouts.saturating_add(1);
                    }
                    _ => {}
                })
                .collect(),
            _ => Vec::new(),
        };
        for event in &events {
            trace::emit("xwm_event_emitted", || {
                TraceFields::new()
                    .field("source", "xwm")
                    .field("event", format!("{event:?}"))
            });
        }
        events
    }

    pub fn take_managed_selection_events(&mut self) -> Vec<super::XwaylandSelectionEvent> {
        self.harvest_running_selection_metadata();
        self.selection_metadata_mailbox.take()
    }

    pub fn take_managed_dnd_feedback(&mut self) -> Vec<XwaylandDndFeedback> {
        match &mut self.state {
            ServiceState::Running(resources) => resources.xwm.take_dnd_feedback(),
            _ => Vec::new(),
        }
    }

    pub fn take_managed_incoming_dnd_events(&mut self) -> Vec<super::XwaylandDndIncomingEvent> {
        match &mut self.state {
            ServiceState::Running(resources) => resources.xwm.take_incoming_dnd_events(),
            _ => Vec::new(),
        }
    }

    /// Submit Wayland-provided sinks to the exact current incoming
    /// XdndSelection offer. Each request is independently bounded and stale
    /// requests drop their owned fd without contacting the X source.
    pub fn submit_managed_incoming_dnd_data_requests(
        &mut self,
        requests: Vec<XwaylandDndDataRequest>,
        supervisor: &mut ChildSupervisor,
    ) -> io::Result<()> {
        if requests.is_empty() {
            return Ok(());
        }
        let now = now_ns()?;
        let mut started = false;
        let mut failure = None;
        if let ServiceState::Running(resources) = &mut self.state {
            for request in requests {
                match super::xwm::data_bridge::dnd_incoming::start_data_request(
                    &mut resources.xwm,
                    request,
                    now,
                ) {
                    Ok(Some(_)) => started = true,
                    Ok(None) => {}
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
        }
        if started {
            self.bump_reactor_registration_generation();
        }
        if let Some(error) = failure {
            self.fail_managed_xwm(
                supervisor,
                XwaylandFailureStage::CommandFlush,
                io::Error::other(error),
            );
        }
        Ok(())
    }

    pub fn submit_managed_dnd_transitions(
        &mut self,
        generation: XwaylandGeneration,
        transitions: impl IntoIterator<Item = XwaylandDndTransition>,
        supervisor: &mut ChildSupervisor,
    ) -> io::Result<bool> {
        let now = now_ns()?;
        let result = match &mut self.state {
            ServiceState::Running(resources) if resources.generation == generation => resources
                .xwm
                .submit_dnd_transitions(transitions, now)
                .and_then(|()| resources.xwm.flush())
                .map(|()| true),
            _ => return Ok(false),
        };
        match result {
            Ok(submitted) => Ok(submitted),
            Err(error) => {
                self.fail_managed_xwm(
                    supervisor,
                    XwaylandFailureStage::CommandFlush,
                    io::Error::other(error),
                );
                Ok(false)
            }
        }
    }

    pub fn take_managed_dnd_source_data_requests(&mut self) -> Vec<XwaylandDndSourceDataRequest> {
        match &mut self.state {
            ServiceState::Running(resources) => resources.xwm.take_dnd_source_data_requests(),
            _ => Vec::new(),
        }
    }

    pub fn resolve_managed_dnd_source_data_requests(
        &mut self,
        results: impl IntoIterator<Item = (XwaylandDndSourceTransferId, bool)>,
        supervisor: &mut ChildSupervisor,
    ) -> io::Result<()> {
        let now = now_ns()?;
        let result = match &mut self.state {
            ServiceState::Running(resources) => resources
                .xwm
                .resolve_dnd_source_data_requests(results, now)
                .and_then(|changed| {
                    if changed {
                        resources.xwm.flush()?;
                    }
                    Ok(changed)
                }),
            _ => return Ok(()),
        };
        match result {
            Ok(changed) => {
                if changed {
                    self.bump_reactor_registration_generation();
                }
            }
            Err(error) => self.fail_managed_xwm(
                supervisor,
                XwaylandFailureStage::CommandFlush,
                io::Error::other(error),
            ),
        }
        Ok(())
    }

    pub fn managed_dnd_source_is_current(&self, source: super::XwaylandDndSourceProxyId) -> bool {
        matches!(&self.state, ServiceState::Running(resources)
            if resources.generation == source.adapter_id.generation()
                && resources.xwm.data_bridge.dnd.active_session().is_some_and(|session|
                    session.id == source.adapter_id
                        && session.source_proxy == Some(source.xid)
                        && session.ownership_confirmed))
    }

    /// Start queued Wayland reads against their exact generation-bound X11
    /// offers. Rejected requests simply drop their owned sink descriptors.
    pub fn submit_managed_selection_data_requests(
        &mut self,
        requests: Vec<XwaylandSelectionDataRequest>,
        supervisor: &mut ChildSupervisor,
    ) -> io::Result<()> {
        let Some(generation) = self.generation() else {
            drop(requests);
            return Ok(());
        };
        if !matches!(self.state, ServiceState::Running(_)) {
            drop(requests);
            return Ok(());
        }
        let now = now_ns()?;
        let mut started = false;
        let mut failure = None;
        if let ServiceState::Running(resources) = &mut self.state {
            for request in requests {
                if request.offer_id.generation != generation {
                    continue;
                }
                match super::xwm::selection_payload::start_request(&mut resources.xwm, request, now)
                {
                    Ok(Some(_)) => started = true,
                    Ok(None) => {}
                    Err(error) => {
                        failure = Some(io::Error::other(error));
                        break;
                    }
                }
            }
            if failure.is_none()
                && started
                && let Err(error) = resources.xwm.flush()
            {
                failure = Some(io::Error::other(error));
            }
        }
        if let Some(error) = failure {
            self.fail_managed_xwm(
                supervisor,
                XwaylandFailureStage::CommandFlush,
                io::Error::new(error.kind(), error.to_string()),
            );
            return Ok(());
        }
        if started {
            self.bump_reactor_registration_generation();
        }
        Ok(())
    }

    /// Submit the latest compositor-owned selection metadata to the exact
    /// Running XWayland generation. Non-Running and retired generations drop
    /// the batch so NativeRuntime can resample current canonical state later.
    pub fn submit_managed_proxy_selection_snapshots(
        &mut self,
        generation: XwaylandGeneration,
        snapshots: impl IntoIterator<Item = super::XwaylandProxySelectionSnapshot>,
        supervisor: &mut ChildSupervisor,
    ) -> io::Result<bool> {
        let result = match &mut self.state {
            ServiceState::Running(resources) if resources.generation == generation => {
                resources.xwm.submit_proxy_selection_snapshots(snapshots)
            }
            _ => return Ok(false),
        };
        match result {
            Ok(()) => Ok(true),
            Err(error) => {
                self.fail_managed_xwm(
                    supervisor,
                    XwaylandFailureStage::CommandFlush,
                    io::Error::other(error),
                );
                Ok(false)
            }
        }
    }

    /// Move the accepted service mailbox from the outgoing manager to the
    /// runtime. No second queue is kept by the XWayland service.
    pub fn take_managed_proxy_selection_data_requests(
        &mut self,
    ) -> Vec<XwaylandProxySelectionDataRequest> {
        match &mut self.state {
            ServiceState::Running(resources) => {
                super::xwm::selection_proxy::take_managed_data_requests(&mut resources.xwm)
            }
            _ => Vec::new(),
        }
    }

    /// Return explicit compositor acceptance to the exact running transfer.
    pub fn resolve_managed_proxy_selection_data_requests(
        &mut self,
        results: impl IntoIterator<Item = (XwaylandProxySelectionTransferId, bool)>,
        supervisor: &mut ChildSupervisor,
    ) -> io::Result<()> {
        let now = now_ns()?;
        let result = match &mut self.state {
            ServiceState::Running(resources) => {
                super::xwm::selection_proxy::resolve_managed_data_requests(
                    &mut resources.xwm,
                    results,
                    now,
                )
            }
            _ => return Ok(()),
        };
        match result {
            Ok(changed) => {
                if changed {
                    self.bump_reactor_registration_generation();
                }
            }
            Err(error) => {
                self.fail_managed_xwm(
                    supervisor,
                    XwaylandFailureStage::CommandFlush,
                    io::Error::other(error),
                );
            }
        }
        Ok(())
    }

    fn harvest_running_selection_metadata(&mut self) {
        let events = match &mut self.state {
            ServiceState::Running(resources) => resources.xwm.take_selection_events(),
            _ => return,
        };
        for event in events {
            self.selection_metadata_mailbox.push(event);
        }
    }

    #[cfg(test)]
    pub(crate) fn seed_running_selection_offer_for_tests(
        &mut self,
        kind: super::XwaylandSelectionKind,
        revision: u64,
    ) -> Option<super::XwaylandSelectionOffer> {
        match &mut self.state {
            ServiceState::Running(resources) => Some(
                resources
                    .xwm
                    .seed_external_selection_offer_for_tests(kind, revision),
            ),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn clear_running_selection_offer_for_tests(
        &mut self,
        kind: super::XwaylandSelectionKind,
    ) -> bool {
        let ServiceState::Running(resources) = &mut self.state else {
            return false;
        };
        resources.xwm.clear_external_selection_offer_for_tests(kind);
        true
    }

    #[cfg(test)]
    pub(crate) fn harvest_selection_metadata_for_tests(&mut self) {
        self.harvest_running_selection_metadata();
    }

    #[cfg(test)]
    pub(crate) fn pending_selection_metadata_count_for_tests(&self) -> usize {
        self.selection_metadata_mailbox.len()
    }

    #[allow(dead_code)]
    pub fn resize_sync_snapshot(&self, handle: super::X11WindowHandle) -> Option<(u64, bool)> {
        match &self.state {
            ServiceState::Running(resources) => resources
                .xwm
                .resize_sync
                .transaction(handle)
                .map(|(id, _, final_pending)| (id, final_pending)),
            _ => None,
        }
    }

    #[doc(hidden)]
    pub fn acknowledge_resize_sync_for_test(&mut self, handle: super::X11WindowHandle, value: u64) {
        if let ServiceState::Running(resources) = &mut self.state {
            resources.xwm.note_resize_sync_ack_for_test(handle, value);
        }
    }

    pub fn flush_managed_commands(&mut self, supervisor: &mut ChildSupervisor) -> io::Result<()> {
        let ServiceState::Running(resources) = &self.state else {
            return Ok(());
        };
        let result = resources.xwm.flush();
        // Flushing the managed XWM can change its writable reactor interest.
        self.bump_reactor_registration_generation();
        if let Err(error) = result {
            self.fail_managed_xwm(
                supervisor,
                XwaylandFailureStage::CommandFlush,
                io::Error::other(error),
            );
        }
        Ok(())
    }

    pub fn note_runtime_xwayland_timing(
        &mut self,
        events: usize,
        commands: usize,
        translation_us: u64,
        execution_us: u64,
    ) {
        self.metrics.xwm_translation_max_us =
            self.metrics.xwm_translation_max_us.max(translation_us);
        self.metrics.xwm_command_execution_max_us =
            self.metrics.xwm_command_execution_max_us.max(execution_us);
        self.metrics.xwm_events_per_cycle_max =
            self.metrics.xwm_events_per_cycle_max.max(events as u64);
        self.metrics.xwm_commands_per_cycle_max =
            self.metrics.xwm_commands_per_cycle_max.max(commands as u64);
    }

    pub fn note_runtime_xwayland_same_batch_pruning(
        &mut self,
        terminal_handles: usize,
        sample_xid: Option<u32>,
        generation: Option<u64>,
        pruned_commands: usize,
        pruned_handles: usize,
    ) {
        self.metrics.xwm_same_batch_pruning_cycles =
            self.metrics.xwm_same_batch_pruning_cycles.saturating_add(1);
        self.metrics.xwm_same_batch_commands_pruned = self
            .metrics
            .xwm_same_batch_commands_pruned
            .saturating_add(pruned_commands as u64);
        self.metrics.xwm_same_batch_handles_pruned = self
            .metrics
            .xwm_same_batch_handles_pruned
            .saturating_add(pruned_handles as u64);
        trace::emit("xwm_same_batch_pruning", || {
            TraceFields::new()
                .field("command_kind", "same_batch_normalization")
                .field("primary_xid", sample_xid.unwrap_or(0))
                .field("generation", generation.unwrap_or(0))
                .field("outcome", "dropped_target_gone_same_batch")
                .field("terminal_handle_count", terminal_handles)
                .field("pruned_command_count", pruned_commands)
                .field("pruned_handle_count", pruned_handles)
                .field("same_batch_terminal", true)
        });
    }

    pub fn xwayland_timing_snapshot(&self) -> (u64, u64, u64, u64, u64, u64) {
        (
            self.metrics.xwm_drain_max_us,
            self.metrics.xwm_translation_max_us,
            self.metrics.xwm_command_execution_max_us,
            self.metrics.adoption_deadline_max_us,
            self.metrics.xwm_events_per_cycle_max,
            self.metrics.xwm_commands_per_cycle_max,
        )
    }

    pub fn begin_shutdown(&mut self, supervisor: &mut ChildSupervisor) -> io::Result<()> {
        self.stop_current(supervisor)?;
        self.private_client = None;
        self.app_environment = None;
        if self.retired_lease.is_none() {
            self.retired_lease = self.lease.take();
        } else {
            drop(self.lease.take());
        }
        self.replace_state(ServiceState::Disabled);
        self.log_state_transition();
        Ok(())
    }

    pub fn emergency_cleanup(&mut self, supervisor: &mut ChildSupervisor) -> io::Result<()> {
        self.begin_shutdown(supervisor)
    }

    fn stop_current(&mut self, supervisor: &mut ChildSupervisor) -> io::Result<()> {
        let process_id = match &self.state {
            ServiceState::Starting(resources) => Some(resources.process.id),
            ServiceState::RunningBase(resources) => Some(resources.process.id),
            ServiceState::Running(resources) => Some(resources.process.id),
            ServiceState::Satellite(resources) => Some(resources.process.id),
            ServiceState::Disabled
            | ServiceState::Armed
            | ServiceState::Backoff { .. }
            | ServiceState::Failed => None,
        };
        if let Some(process_id) = process_id {
            self.request_process_termination(supervisor, process_id)?;
        }
        Ok(())
    }

    fn kill_process_now(
        &mut self,
        supervisor: &mut ChildSupervisor,
        process_id: crate::process::ManagedProcessId,
    ) -> io::Result<()> {
        self.metrics.cleanup_attempts = self.metrics.cleanup_attempts.saturating_add(1);
        match supervisor.kill_managed_now(process_id) {
            Ok(_) => {
                eprintln!(
                    "oblivion-one xwayland: event=cleanup_result process_id={} result=ok",
                    process_id.get()
                );
                Ok(())
            }
            Err(error) => {
                self.metrics.cleanup_failures = self.metrics.cleanup_failures.saturating_add(1);
                eprintln!(
                    "oblivion-one xwayland: event=cleanup_result process_id={} result=error error={error}",
                    process_id.get()
                );
                Err(error)
            }
        }
    }

    fn request_process_termination(
        &mut self,
        supervisor: &mut ChildSupervisor,
        process_id: ManagedProcessId,
    ) -> io::Result<()> {
        if !supervisor.terminate_managed(process_id)? {
            return Ok(());
        }
        self.pending_termination = Some(PendingTermination {
            process_id,
            deadline_ns: now_ns()?.saturating_add(750_000_000),
            escalated: false,
        });
        Ok(())
    }

    fn rearm(&mut self, reset_failure_budget: bool) {
        self.private_client = None;
        if self.mode.is_enabled() && self.lease.is_some() {
            self.replace_state(ServiceState::Armed);
        } else {
            self.replace_state(ServiceState::Disabled);
        }
        if reset_failure_budget {
            self.crash_times_ns.clear();
            self.backoff_level = 0;
            self.metrics.backoff_level = 0;
        }
        self.metrics.state_transitions = self.metrics.state_transitions.saturating_add(1);
        self.log_state_transition();
    }

    fn disable_after_process_exit(&mut self) {
        self.private_client = None;
        self.replace_state(ServiceState::Disabled);
        self.metrics.state_transitions = self.metrics.state_transitions.saturating_add(1);
        self.log_state_transition();
    }

    fn enter_backoff(&mut self, now_ns: u64) {
        self.private_client = None;
        let level = self.backoff_level.min(BACKOFF_NS.len().saturating_sub(1));
        let deadline_ns = now_ns.saturating_add(BACKOFF_NS[level]);
        self.backoff_level = self.backoff_level.saturating_add(1);
        self.metrics.backoff_level = self.backoff_level;
        self.replace_state(ServiceState::Backoff { deadline_ns });
        self.metrics.state_transitions = self.metrics.state_transitions.saturating_add(1);
        eprintln!(
            "oblivion-one xwayland: event=backoff level={} deadline_ns={deadline_ns}",
            self.backoff_level
        );
        self.log_state_transition();
    }

    fn enter_failure_backoff(&mut self, now_ns: u64) {
        while self
            .crash_times_ns
            .front()
            .is_some_and(|started| now_ns.saturating_sub(*started) > CRASH_WINDOW_NS)
        {
            self.crash_times_ns.pop_front();
        }
        self.crash_times_ns.push_back(now_ns);
        self.metrics.crashes = self.metrics.crashes.saturating_add(1);
        if self.crash_times_ns.len() >= 3 {
            self.private_client = None;
            self.replace_state(ServiceState::Failed);
            self.metrics.state_transitions = self.metrics.state_transitions.saturating_add(1);
            eprintln!(
                "oblivion-one xwayland: event=failure_budget_exhausted failures={} ",
                self.crash_times_ns.len()
            );
            self.log_state_transition();
        } else {
            self.enter_backoff(now_ns);
        }
    }

    fn fail_generation(
        &mut self,
        supervisor: &mut ChildSupervisor,
        error: io::Error,
    ) -> io::Result<()> {
        self.fail_generation_with_stage(supervisor, XwaylandFailureStage::Startup, error)
    }

    fn fail_generation_with_stage(
        &mut self,
        supervisor: &mut ChildSupervisor,
        stage: XwaylandFailureStage,
        error: io::Error,
    ) -> io::Result<()> {
        let generation = self.generation();
        self.record_failure(generation, stage, &error);
        let process_id = match &self.state {
            ServiceState::Starting(resources) => Some(resources.process.id),
            _ => None,
        };
        if let Some(process_id) = process_id
            && let Err(cleanup_error) = self.request_process_termination(supervisor, process_id)
        {
            eprintln!(
                "oblivion-one xwayland: event=startup_cleanup_failure generation={generation:?} reason={cleanup_error}"
            );
        }
        self.private_client = None;
        self.mark_stderr_failure();
        self.metrics.readiness_failures = self.metrics.readiness_failures.saturating_add(1);
        eprintln!(
            "oblivion-one xwayland: event=readiness_failure generation={generation:?} stage={stage:?} reason={error}"
        );
        self.enter_failure_backoff(now_ns().unwrap_or_default());
        Err(error)
    }

    fn record_failure(
        &mut self,
        generation: Option<XwaylandGeneration>,
        stage: XwaylandFailureStage,
        error: &io::Error,
    ) {
        self.latest_failure = Some(XwaylandFailure {
            generation,
            stage,
            reason: error.to_string(),
        });
    }

    #[cfg(test)]
    pub(crate) fn inject_xwm_failure_for_tests(
        &mut self,
        supervisor: &mut ChildSupervisor,
        stage: XwaylandFailureStage,
        reason: &str,
    ) {
        let error = io::Error::other(reason);
        if matches!(self.state, ServiceState::Running(_)) {
            self.fail_managed_xwm(supervisor, stage, error);
        } else {
            let _ = self.fail_generation_with_stage(supervisor, stage, error);
        }
    }

    #[cfg(test)]
    pub(crate) fn latest_failure_stage_for_tests(&self) -> Option<XwaylandFailureStage> {
        self.latest_failure.as_ref().map(|failure| failure.stage)
    }

    fn replace_state(&mut self, next: ServiceState) {
        self.bump_reactor_registration_generation();
        let mut previous = std::mem::replace(&mut self.state, next);
        if let ServiceState::Running(resources) = &mut previous {
            for event in resources.xwm.take_selection_events_for_retirement() {
                self.selection_metadata_mailbox.push(event);
            }
        }
        match previous {
            ServiceState::Starting(resources) => {
                self.retired_resources
                    .push(RetiredResources::Starting(resources));
            }
            ServiceState::RunningBase(resources) => {
                self.retired_resources
                    .push(RetiredResources::RunningBase(resources));
            }
            ServiceState::Running(resources) => {
                self.retired_resources
                    .push(RetiredResources::Running(resources));
            }
            ServiceState::Disabled
            | ServiceState::Armed
            | ServiceState::Satellite(_)
            | ServiceState::Backoff { .. }
            | ServiceState::Failed => {}
        }
    }

    fn bump_reactor_registration_generation(&mut self) {
        self.reactor_registration_generation =
            self.reactor_registration_generation.saturating_add(1);
    }
}
