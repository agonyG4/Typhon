use crate::compositor::VrrPolicy;
use std::{
    borrow::Cow,
    collections::HashMap,
    io,
    os::fd::{AsFd, BorrowedFd},
    sync::{Arc, Mutex},
    time::Instant,
};

#[cfg(test)]
use super::astrea_shell_capability::test_capability_path;
use super::astrea_shell_capability::{AstreaShellCapability, AstreaShellCapabilityVerifier};
use super::gpu_protocol_capabilities::GpuProtocolCapabilities;
use super::protocols::versions;
use crate::astrea_shell_control::server::astrea_shell_control_manager_v1;
use crate::astrea_shortcuts::server::astrea_shortcuts_manager_v1;
use crate::astrea_toplevel_management::server::astrea_toplevel_manager_v1;
use crate::compositor::frame_batch::FrameCallbackAdmission;
use crate::compositor::state::ShutdownDmabufReleaseSet;
use crate::compositor::{
    AnimationTime, DirectScanoutSceneAnalysis, DmabufFeedbackDoctorState, DmabufKmsPreferredState,
    EffectFrameDemandSnapshot, FullscreenCompositionPlan, NativeFramePresentationTargets,
    OutputRefreshRate, PresentationAnimationMetrics, PresentationCoverageContent,
    PresentationCoverageContentKind, PresentationFrameSnapshot, PresentationGroupTransform,
    PresentationRect, PresentationSceneSample, PresentedWindowGeometry, RenderableSurface,
    ResolvedEffectScene, SceneNodeId, ShmBufferLifetimeMetrics, SurfaceCommitSequence,
    SurfaceLocalityMetrics, SurfacePresentationCommitKey, SurfaceResourceSyncState,
    compositor_surface_id,
};
#[cfg(test)]
use crate::render_backend::buffer::BufferId;
use crate::render_backend::egl_gles::EglGlesDmabufFeedback;
use crate::syncobj::DrmSyncobjDevice;
use crate::xwayland::trace::{self, TraceFields};
use wayland_protocols::ext::data_control::v1::server::ext_data_control_manager_v1;
use wayland_protocols::wp::{
    fractional_scale::v1::server::wp_fractional_scale_manager_v1,
    idle_inhibit::zv1::server::zwp_idle_inhibit_manager_v1,
    pointer_constraints::zv1::server::zwp_pointer_constraints_v1,
    pointer_warp::v1::server::wp_pointer_warp_v1, presentation_time::server::wp_presentation,
    primary_selection::zv1::server::zwp_primary_selection_device_manager_v1,
    relative_pointer::zv1::server::zwp_relative_pointer_manager_v1,
    viewporter::server::wp_viewporter,
};
use wayland_protocols::xdg::{
    activation::v1::server::xdg_activation_v1, decoration::zv1::server::zxdg_decoration_manager_v1,
    shell::server::xdg_wm_base,
};
use wayland_protocols::xwayland::shell::v1::server::xwayland_shell_v1;
use wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1;
use wayland_server::{
    Display, DisplayHandle, ListeningSocket,
    backend::{ClientData, ClientId, DisconnectReason},
    protocol::{
        wl_compositor, wl_data_device_manager, wl_output, wl_seat, wl_shm, wl_subcompositor,
    },
};
#[path = "server_control.rs"]
mod control_api;
pub use control_api::{MaterialProgramSetError, MaterialSetError};
#[path = "server_xwayland.rs"]
mod xwayland_api;
use crate::wm::{
    SpecialWorkspaceId, SpecialWorkspaceToggleOutcome, WorkspaceId, WorkspaceSwitchOutcome,
};
use crate::xwayland::xwm::{ConfigureSource, XwmCommand, XwmEvent};
use crate::xwayland::{X11WindowHandle, XwaylandAssociationEvent, XwaylandGeneration};
#[path = "server_globals.rs"]
mod server_globals;
#[path = "server_gpu_globals.rs"]
mod server_gpu_globals;
#[path = "server_shortcut_inhibition.rs"]
mod server_shortcut_inhibition;
use super::{
    AcquireCommitId, AcquireWatchChange, AstreaShortcutPhase, BufferReleaseMetrics,
    ClientCursorRenderState, CompositorError, CompositorFrameBatchId, CompositorState,
    CoreComplianceMetrics, CursorRevealAuthority, DecorationRenderInstance,
    DirectScanoutFeedbackCapabilities, DirectScanoutSceneBlockers, DirectScanoutSceneCandidate,
    DirectScanoutSceneRejection, ExplicitSyncPoint, FrameBatchDiscardReason, FrameCallbackMetrics,
    FrameCallbackTime, FrameCallbackTimingEvidence, FramePacingProtocolCapabilities,
    FramePresentation, FullscreenRenderPlanMetrics, InputProtocolCapabilities,
    InteractionUpdateOutcome, OutputId, OutputPosition, OutputRect, PendingProcessLaunch,
    PointerAxisFrame, PointerConstraintTransitionSnapshot, PresentationClock,
    PresentationProtocolCapabilities, PresentedFramePublication, ProtocolOnlyCompletion,
    RenderGenerationCause, RendererProtocolCapabilities, ResizeFlowMetrics, ResolvedEffectInstance,
    SelectionProtocolCapabilities, SubsurfaceTransactionMetrics, SurfaceDamagePresentation,
    SurfacePacingMetrics, SurfacePipelineEvent, SurfacePresentationKey,
    SurfacePresentationMetadata, WindowActivationOutcome, WindowFocusOutcome, WindowFocusReason,
    WindowId, WindowInteractionDebugSnapshot, WindowInteractionEndReason, XwaylandSceneBatchError,
    XwaylandSceneBatchToken, XwaylandSceneMetricsSnapshot, color,
    input::{
        PointerConstraintBackendId, PointerConstraintBackendRequest,
        ResolvedPointerConstraintBackendRequest,
    },
};

const MAX_WAYLAND_ACCEPTS_PER_DISPATCH: usize = 16;
// Grow lazily when a client temporarily stops reading (for example while
// loading a game scene), instead of disconnecting at libwayland's 4 KiB default.
const MAX_WAYLAND_CLIENT_BUFFER_BYTES: usize = 1024 * 1024;

/// Read-side work, not socket-readiness notifications. Reactor-local counters
/// avoid atomics, allocations, logging, or extra polling per client.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WaylandDispatchWorkSnapshot {
    pub passes: u64,
    pub empty_passes: u64,
    pub requests: u64,
    pub client_attempts: u64,
    pub productive_clients: u64,
    pub backend_dispatch_calls: u64,
    /// Explicit server-wide wire flush attempts, not internal libwayland sends.
    pub backend_flush_calls: u64,
    pub input_flush_coalesced: u64,
}

impl WaylandDispatchWorkSnapshot {
    fn record_backend_dispatch(&mut self) {
        self.passes = self.passes.saturating_add(1);
        self.backend_dispatch_calls = self.backend_dispatch_calls.saturating_add(1);
        // The C backend returns an event-loop status, not requests or
        // productive clients. Do not manufacture empty-pass observations.
    }
}

#[cfg(test)]
mod wayland_dispatch_work_tests {
    use super::WaylandDispatchWorkSnapshot;

    #[test]
    fn system_backend_dispatches_multiple_ready_clients_in_one_pass() {
        use super::OwnCompositorServer;
        use std::{
            io::{Read, Write},
            os::unix::net::UnixStream,
            sync::Arc,
            time::Duration,
        };
        let mut server =
            OwnCompositorServer::bind(format!("typhon-reactor-dispatch-{}", std::process::id()))
                .unwrap();
        let mut peers = Vec::new();
        for _ in 0..8 {
            let (stream, mut peer) = UnixStream::pair().unwrap();
            server
                .display
                .handle()
                .insert_client(stream, Arc::new(()))
                .unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            // wl_display.sync(new_id=2); native endian Wayland wire header.
            for word in [1u32, 12 << 16, 2] {
                peer.write_all(&word.to_ne_bytes()).unwrap();
            }
            peers.push(peer);
        }
        server.dispatch_wayland_with_outcome().unwrap();
        assert_eq!(
            server
                .wayland_dispatch_work_snapshot()
                .backend_dispatch_calls,
            1
        );
        for mut peer in peers {
            let mut reply = [0u8; 12];
            peer.read_exact(&mut reply).unwrap();
            assert_eq!(u32::from_ne_bytes(reply[..4].try_into().unwrap()), 2);
            assert_eq!(
                u32::from_ne_bytes(reply[4..8].try_into().unwrap()),
                12 << 16
            );
        }
    }

    #[test]
    fn input_wire_flushes_coalesce_without_crossing_batch_boundary() {
        use super::OwnCompositorServer;
        let mut server =
            OwnCompositorServer::bind(format!("typhon-input-flush-batch-{}", std::process::id()))
                .unwrap();
        let before = server.wayland_dispatch_work_snapshot();
        server.begin_native_input_batch();
        server.flush_input_wire_clients().unwrap();
        server.flush_wayland_clients().unwrap();
        server.flush_input_wire_clients().unwrap();
        assert_eq!(
            server.wayland_dispatch_work_snapshot().backend_flush_calls,
            before.backend_flush_calls
        );
        assert!(server.end_native_input_batch().unwrap());
        let after = server.wayland_dispatch_work_snapshot();
        assert_eq!(after.backend_flush_calls, before.backend_flush_calls + 1);
        assert_eq!(
            after.input_flush_coalesced,
            before.input_flush_coalesced + 2
        );
        server.begin_native_input_batch();
        assert!(!server.end_native_input_batch().unwrap());
        server.flush_input_wire_clients().unwrap();
        assert_eq!(
            server.wayland_dispatch_work_snapshot().backend_flush_calls,
            after.backend_flush_calls + 1
        );
    }

    #[test]
    fn input_batch_error_flushes_and_restores_read_side() {
        use super::OwnCompositorServer;
        let mut server =
            OwnCompositorServer::bind(format!("typhon-input-flush-error-{}", std::process::id()))
                .unwrap();
        let before = server.wayland_dispatch_work_snapshot().backend_flush_calls;
        let result =
            server.with_native_input_batch(|server| -> Result<(), Box<dyn std::error::Error>> {
                server.flush_wayland_clients()?;
                Err(std::io::Error::other("injected input failure").into())
            });
        assert_eq!(result.unwrap_err().to_string(), "injected input failure");
        assert!(!server.native_input_batch_active);
        assert!(!server.native_input_batch_flush_pending);
        assert_eq!(
            server.wayland_dispatch_work_snapshot().backend_flush_calls,
            before + 1
        );
        server.dispatch_wayland_with_outcome().unwrap();
        assert_eq!(
            server.wayland_dispatch_work_snapshot().backend_flush_calls,
            before + 2
        );
    }

    #[test]
    fn output_mode_updates_share_one_flush() {
        use super::{OutputRefreshRate, OwnCompositorServer};
        let mut server =
            OwnCompositorServer::bind(format!("typhon-output-mode-flush-{}", std::process::id()))
                .unwrap();
        let before = server.wayland_dispatch_work_snapshot().backend_flush_calls;
        assert!(server.set_output_mode(1280, 720, OutputRefreshRate::from_hz(144)));
        assert_eq!(server.output_dimensions(), (1280, 720));
        assert_eq!(
            server.wayland_dispatch_work_snapshot().backend_flush_calls,
            before + 1
        );
    }

    #[test]
    fn system_backend_counts_dispatches_not_request_counts() {
        let mut work = WaylandDispatchWorkSnapshot::default();
        work.record_backend_dispatch();
        work.record_backend_dispatch();
        assert_eq!(work.passes, 2);
        assert_eq!(work.backend_dispatch_calls, 2);
        assert_eq!(work.empty_passes, 0);
        assert_eq!(work.requests, 0);
        assert_eq!(work.client_attempts, 0);
        assert_eq!(work.productive_clients, 0);
    }
}

#[derive(Debug)]
pub struct OwnCompositorServer {
    pub(super) display: Display<CompositorState>,
    pub(super) socket: Option<ListeningSocket>,
    pub(super) socket_name: String,
    pub(super) state: CompositorState,
    #[allow(dead_code)]
    astrea_shell_capability: Option<AstreaShellCapability>,
    disconnected_clients: Arc<Mutex<Vec<DisconnectedClient>>>,
    client_pids: Arc<Mutex<HashMap<ClientId, i32>>>,
    wayland_dispatch_work: WaylandDispatchWorkSnapshot,
    xwayland_global_data: XwaylandShellGlobalData,
    xwayland_disconnects: Vec<XwaylandClientIdentity>,
    gpu_buffer_protocols_enabled: bool,
    greeter_mode: bool,
    greeter_acceleration: bool,
    greeter_pid: Option<u32>,
    greeter_attached: bool,
    greeter_client: Option<ClientId>,
    greeter_failed: bool,
    greeter_completed: bool,
    shutdown_releases_armed: bool,
    pub(super) native_input_batch_active: bool,
    pub(super) native_input_batch_flush_pending: bool,
    #[cfg(test)]
    pub(super) wayland_flush_count: u64,
}

/// Bounded counters used by the opt-in native cursor responsiveness trace.
#[doc(hidden)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PointerInputMetricsSnapshot {
    pub calls: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub full_scene_scans: u64,
    pub owner_locality_fast_hits: u64,
    pub certificate_hits: u64,
    pub certificate_misses: u64,
    pub certificate_builds: u64,
    pub certificate_rejections: u64,
    pub groups_inspected: u64,
    pub surfaces_inspected: u64,
    pub cpu_ns: u64,
    pub pointer_hit_generation_invalidations: u64,
    pub interaction_topology_invalidations: u64,
    pub visual_stack_groups_cache_rebuilds: u64,
    pub pointer_focus_transitions: u64,
    pub pointer_enter_reconciliations: u64,
    pub pointer_enter_same_surface_skips: u64,
    pub pointer_enter_resource_iterations: u64,
    pub pointer_enter_temporary_vectors: u64,
    pub desktop_focus_pipeline_invocations: u64,
    pub desktop_focus_same_window_noops: u64,
    pub desktop_focus_fast_noops: u64,
    pub pointer_constraint_reconciliations: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XwaylandClientIdentity {
    pub client_id: ClientId,
    pub generation: XwaylandGeneration,
}
#[derive(Debug, Clone)]
pub(in crate::compositor) struct XwaylandShellGlobalData {
    pub(in crate::compositor) active: Arc<Mutex<Option<XwaylandClientIdentity>>>,
    pub(in crate::compositor) bind_events: Arc<Mutex<Vec<XwaylandClientIdentity>>>,
}
#[derive(Debug)]
pub(in crate::compositor) struct TyphonClientData {
    disconnected_clients: Arc<Mutex<Vec<DisconnectedClient>>>,
    pub(in crate::compositor) client_pids: Arc<Mutex<HashMap<ClientId, i32>>>,
    /// Sandbox metadata of a client that connected through a security
    /// context listener.
    pub(in crate::compositor) security_context:
        Option<Arc<super::security_context::SecurityContextMetadata>>,
}
#[derive(Debug, Clone)]
struct DisconnectedClient {
    client_id: ClientId,
    pid: Option<i32>,
    /// Killed by a protocol error during this dispatch cycle: tear down on the next
    /// one so requests the client queued earlier in its batch still reach the backend.
    hold_one_cycle: bool,
}
impl TyphonClientData {
    /// Queue the teardown of a client killed by a protocol error. libwayland's
    /// backend marks the client dead in `post_error` and then skips
    /// `ClientData::disconnected` when it destroys it, so without this the
    /// client's windows outlive it.
    pub(in crate::compositor) fn note_killed_by_protocol_error(&self, client_id: ClientId) {
        self.queue_disconnect(client_id, true);
    }

    fn queue_disconnect(&self, client_id: ClientId, hold_one_cycle: bool) {
        let pid = self
            .client_pids
            .lock()
            .ok()
            .and_then(|mut pids| pids.remove(&client_id));
        if let Ok(mut clients) = self.disconnected_clients.lock() {
            clients.push(DisconnectedClient {
                client_id,
                pid,
                hold_one_cycle,
            });
        }
    }
}
impl ClientData for TyphonClientData {
    fn disconnected(&self, client_id: ClientId, _reason: DisconnectReason) {
        self.queue_disconnect(client_id, false);
    }
}
impl Drop for OwnCompositorServer {
    fn drop(&mut self) {
        if self.shutdown_releases_armed {
            self.finish_commit_debug_for_shutdown();
        }
    }
}
impl OwnCompositorServer {
    /// Return cumulative hit-test counters for opt-in native diagnostics.
    #[doc(hidden)]
    pub fn pointer_input_metrics_snapshot(&self) -> PointerInputMetricsSnapshot {
        let metrics = self.state.pointer_input_metrics_snapshot();
        PointerInputMetricsSnapshot {
            calls: metrics.pointer_scene_hit_calls,
            cache_hits: metrics.pointer_scene_hit_cache_hits,
            cache_misses: metrics.pointer_scene_hit_cache_misses,
            full_scene_scans: metrics.full_scene_hit_scans,
            owner_locality_fast_hits: metrics.owner_locality_fast_hits,
            certificate_hits: metrics.pointer_hit_certificate_hits,
            certificate_misses: metrics.pointer_hit_certificate_misses,
            certificate_builds: metrics.pointer_hit_certificate_builds,
            certificate_rejections: metrics.pointer_hit_certificate_rejections,
            groups_inspected: metrics.pointer_scene_hit_groups_inspected,
            surfaces_inspected: metrics.pointer_scene_hit_surfaces_inspected,
            cpu_ns: metrics.pointer_scene_hit_cpu_nanos,
            pointer_hit_generation_invalidations: metrics.pointer_hit_generation_invalidations,
            interaction_topology_invalidations: metrics.interaction_topology_invalidations,
            visual_stack_groups_cache_rebuilds: metrics.visual_stack_groups_cache_rebuilds,
            pointer_focus_transitions: metrics.pointer_focus_transitions,
            pointer_enter_reconciliations: metrics.pointer_enter_reconciliations,
            pointer_enter_same_surface_skips: metrics.pointer_enter_same_surface_skips,
            pointer_enter_resource_iterations: metrics.pointer_enter_resource_iterations,
            pointer_enter_temporary_vectors: metrics.pointer_enter_temporary_vectors,
            desktop_focus_pipeline_invocations: metrics.desktop_focus_pipeline_invocations,
            desktop_focus_same_window_noops: metrics.desktop_focus_same_window_noops,
            desktop_focus_fast_noops: metrics.desktop_focus_fast_noops,
            pointer_constraint_reconciliations: metrics.pointer_constraint_reconciliations,
        }
    }

    /// Immediate wire boundary. Keep this separate from activation sync and
    /// input deferral: presentation/release callers retain their semantics.
    pub(super) fn flush_wire_clients(&mut self) -> Result<(), CompositorError> {
        self.wayland_dispatch_work.backend_flush_calls = self
            .wayland_dispatch_work
            .backend_flush_calls
            .saturating_add(1);
        #[cfg(test)]
        {
            self.wayland_flush_count = self.wayland_flush_count.saturating_add(1);
        }
        self.display.flush_clients()?;
        Ok(())
    }

    /// Return true when the already bounded input epoch owns this flush.
    pub(super) fn defer_input_wire_flush(&mut self) -> bool {
        if !self.native_input_batch_active {
            return false;
        }
        if std::mem::replace(&mut self.native_input_batch_flush_pending, true) {
            self.wayland_dispatch_work.input_flush_coalesced = self
                .wayland_dispatch_work
                .input_flush_coalesced
                .saturating_add(1);
        }
        true
    }

    fn flush_input_wire_clients(&mut self) -> Result<(), CompositorError> {
        if !self.defer_input_wire_flush() {
            self.flush_wire_clients()?;
        }
        Ok(())
    }

    /// Records meaningful user input through the compositor's shared idle authority.
    pub fn notify_user_activity(&mut self) {
        if self.state.notify_user_activity_at(Instant::now()) {
            let _ = self.flush_input_wire_clients();
        }
    }

    pub fn last_user_activity(&self) -> Instant {
        self.state.idle_manager.last_activity()
    }

    /// A lock is taking over the screen but has not been shown yet.
    pub fn lock_awaits_presentation(&self) -> bool {
        self.state.session_lock.hides_content() && !self.state.session_lock.confirmed()
    }

    pub fn lock_confirmed_for_dpms(&self)->bool{self.state.session_lock.confirmed()}
    pub fn locked_dpms_deadline(&mut self)->Option<Instant>{
        if !self.lock_confirmed_for_dpms(){return None;}
        self.state.reconcile_idle_inhibition();
        self.state.idle_manager.dpms_deadline()
    }

    pub fn native_output_id(&self) -> Option<OutputId> {
        self.state.native_output_id()
    }

    #[doc(hidden)]
    pub fn surface_presentation_key_for_surface(
        &self,
        surface_id: u32,
    ) -> Option<SurfacePresentationKey> {
        self.state.surface_presentation_key_for_surface(surface_id)
    }

    pub fn output_dimensions(&self) -> (u32, u32) {
        self.state.output_dimensions()
    }

    pub fn trusted_effect_registry(&self) -> &crate::effects::TrustedEffectRegistry {
        self.state.trusted_effect_registry()
    }

    pub fn reconcile_trusted_effect_bindings(&mut self) {
        self.state.reconcile_trusted_effect_bindings();
    }

    pub(crate) fn focused_x11_window_xid(&self) -> Option<u32> {
        let window_id = self.state.focused_window_id?;
        match self.state.window(window_id)?.backend {
            super::WindowBackend::X11(handle) => Some(handle.xid()),
            _ => None,
        }
    }

    pub fn core_compliance_metrics(&self) -> CoreComplianceMetrics {
        self.state.compliance_metrics
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn trace_surface_pipeline_event(
        &mut self,
        kind: SurfacePipelineEvent,
        surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
        buffer_id: Option<u64>,
        frame_batch_id: Option<u64>,
        surface_tree_transaction_id: Option<u64>,
        output_transaction_id: Option<u64>,
        output_frame_id: Option<u64>,
        pageflip_token: Option<u64>,
    ) {
        self.state.trace_surface_pipeline_event(
            kind,
            surface_id,
            commit_sequence,
            buffer_id,
            frame_batch_id,
            surface_tree_transaction_id,
            output_transaction_id,
            output_frame_id,
            pageflip_token,
        );
    }

    pub fn trace_surface_pipeline_surfaces(
        &mut self,
        kind: SurfacePipelineEvent,
        surfaces: impl IntoIterator<Item = (u32, SurfaceCommitSequence, Option<u64>)>,
        frame_batch_id: Option<u64>,
        output_transaction_id: Option<u64>,
        output_frame_id: Option<u64>,
    ) {
        if !self.state.surface_pipeline_trace_enabled() {
            return;
        }
        for (surface_id, commit_sequence, buffer_id) in surfaces {
            self.trace_surface_pipeline_event(
                kind,
                surface_id,
                commit_sequence,
                buffer_id,
                frame_batch_id,
                None,
                output_transaction_id,
                output_frame_id,
                None,
            );
        }
    }

    pub fn trace_surface_pipeline_active_surfaces(
        &mut self,
        kind: SurfacePipelineEvent,
        frame_batch_id: Option<u64>,
        output_transaction_id: Option<u64>,
        output_frame_id: Option<u64>,
        pageflip_token: Option<u64>,
    ) {
        if !self.state.surface_pipeline_trace_enabled() {
            return;
        }
        for index in 0..self.state.active_scene_surfaces().len() {
            let (surface_id, commit_sequence, buffer_id) = {
                let surface = &self.state.active_scene_surfaces()[index];
                (
                    surface.surface_id,
                    surface.commit_sequence,
                    Some(surface.buffer_id().get()),
                )
            };
            self.trace_surface_pipeline_event(
                kind,
                surface_id,
                commit_sequence,
                buffer_id,
                frame_batch_id,
                None,
                output_transaction_id,
                output_frame_id,
                pageflip_token,
            );
        }
    }

    #[doc(hidden)]
    pub fn surface_locality_metrics(&self) -> SurfaceLocalityMetrics {
        self.state.locality_metrics.get()
    }

    pub fn finish_commit_debug_for_shutdown(&mut self) {
        if !self.shutdown_releases_armed {
            return;
        }
        let mut dmabuf_releases = ShutdownDmabufReleaseSet::default();
        self.state
            .release_cached_resources_for_shutdown(&mut dmabuf_releases);
        self.state.discard_all_pending_presentation_feedbacks();
        self.state
            .release_client_buffers_for_shutdown_with(&mut dmabuf_releases);
        dmabuf_releases.complete(&mut self.state);
        println!(
            "oblivion-one compliance: {:?}",
            self.state.compliance_metrics
        );
        if let Some(summary) = self.state.take_commit_debug_summary_line() {
            println!("{summary}");
        }
        if self.state.compliance_metrics.protocol_errors_total > 0 {
            self.state.protocol_error_trace.dump();
        }
        if self
            .state
            .compliance_metrics
            .lifecycle_compatibility_recoveries_total
            > 0
        {
            self.state.lifecycle_compatibility_trace.dump();
        }
        self.state.surface_pipeline_trace.dump();
    }

    /// Write surface pipeline records to `path` until stopped, without the
    /// TYPHON_SURFACE_PIPELINE_TRACE restart.
    pub fn start_surface_pipeline_capture(
        &mut self,
        path: &std::path::Path,
    ) -> std::io::Result<()> {
        self.state.surface_pipeline_trace.start_capture(path)
    }

    pub fn stop_surface_pipeline_capture(&mut self) {
        self.state.surface_pipeline_trace.stop_capture();
    }

    pub fn disarm_shutdown_releases(&mut self) {
        self.shutdown_releases_armed = false;
    }

    #[cfg(test)]
    pub(super) const fn shutdown_releases_armed_for_test(&self) -> bool {
        self.shutdown_releases_armed
    }

    pub fn bind(socket_name: impl Into<String>) -> Result<Self, CompositorError> {
        Self::bind_with_gpu_buffers(socket_name, true)
    }

    pub fn bind_cpu_composition(socket_name: impl Into<String>) -> Result<Self, CompositorError> {
        Self::bind_with_gpu_buffers(socket_name, false)
    }

    pub fn bind_native_greeter(socket_name: impl Into<String>) -> Result<Self, CompositorError> {
        Self::bind_with_profile(
            socket_name, false, InputProtocolCapabilities::native_libinput(),
            SelectionProtocolCapabilities::safe_baseline(),
            RendererProtocolCapabilities { color_management: false, background_effect: false },
            FramePacingProtocolCapabilities::safe_baseline(),
            PresentationProtocolCapabilities::qualified_native(), true,
        )
    }

    pub fn greeter_mode(&self) -> bool { self.greeter_mode }
    pub fn request_greeter_acceleration(&mut self) {
        if self.greeter_mode && !self.greeter_attached && !self.gpu_buffer_protocols_enabled {
            self.greeter_acceleration=true;
        }
    }
    /// Install exactly one private client, whose other socket endpoint was
    /// passed directly to the supervised frontend. No filesystem listener.
    pub fn attach_greeter_client(&mut self, stream: std::os::unix::net::UnixStream, pid: u32) -> Result<(), CompositorError> {
        if !self.greeter_mode || self.greeter_attached || pid == 0 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied,"invalid greeter client").into());
        }
        let mut handle=self.display.handle();
        let client=handle.insert_client(stream,Arc::new(TyphonClientData{
            disconnected_clients:self.disconnected_clients.clone(),
            client_pids:self.client_pids.clone(),security_context:None,
        }))?;
        if let Ok(mut pids)=self.client_pids.lock(){
            pids.insert(client.id(),pid as i32);
        }
        self.greeter_pid=Some(pid);
        self.greeter_attached=true;
        self.greeter_client=Some(client.id());
        self.state.accepted_clients+=1;
        Ok(())
    }
    pub fn revoke_greeter_client(&mut self) {
        self.greeter_pid=None;
        if let Some(client)=self.greeter_client.take(){
            self.display.handle().backend_handle().kill_client(client,DisconnectReason::ConnectionClosed);
        }
    }
    pub fn greeter_pid(&self) -> Option<u32> { self.greeter_pid }
    pub fn record_greeter_failure(&mut self) { self.greeter_failed = true; }
    pub fn greeter_failed(&self) -> bool { self.greeter_failed }
    pub fn record_greeter_completed(&mut self){if self.greeter_mode{self.greeter_completed=true;}}
    pub fn greeter_completed(&self)->bool{self.greeter_completed && !self.greeter_failed}

    pub fn bind_native_base(socket_name: impl Into<String>) -> Result<Self, CompositorError> {
        Self::bind_with_gpu_buffers_and_capabilities(
            socket_name,
            false,
            InputProtocolCapabilities::native_libinput(),
            SelectionProtocolCapabilities::core_clipboard(),
            RendererProtocolCapabilities::qualified_native(),
            FramePacingProtocolCapabilities::qualified_native(),
            PresentationProtocolCapabilities::qualified_native(),
        )
    }

    pub fn bind_with_capabilities(
        socket_name: impl Into<String>,
        gpu_buffers_enabled: bool,
        input_capabilities: InputProtocolCapabilities,
        selection_capabilities: SelectionProtocolCapabilities,
        renderer_capabilities: RendererProtocolCapabilities,
    ) -> Result<Self, CompositorError> {
        Self::bind_with_gpu_buffers_and_capabilities(
            socket_name,
            gpu_buffers_enabled,
            input_capabilities,
            selection_capabilities,
            renderer_capabilities,
            FramePacingProtocolCapabilities::safe_baseline(),
            PresentationProtocolCapabilities::safe_baseline(),
        )
    }

    pub fn bind_with_capabilities_and_frame_pacing(
        socket_name: impl Into<String>,
        gpu_buffers_enabled: bool,
        input_capabilities: InputProtocolCapabilities,
        selection_capabilities: SelectionProtocolCapabilities,
        renderer_capabilities: RendererProtocolCapabilities,
        frame_pacing_capabilities: FramePacingProtocolCapabilities,
    ) -> Result<Self, CompositorError> {
        Self::bind_with_gpu_buffers_and_capabilities(
            socket_name,
            gpu_buffers_enabled,
            input_capabilities,
            selection_capabilities,
            renderer_capabilities,
            frame_pacing_capabilities,
            PresentationProtocolCapabilities::safe_baseline(),
        )
    }

    #[cfg(test)]
    pub(super) fn bind_with_input_capabilities(
        socket_name: impl Into<String>,
        input_capabilities: InputProtocolCapabilities,
    ) -> Result<Self, CompositorError> {
        Self::bind_with_gpu_buffers_and_capabilities(
            socket_name,
            false,
            input_capabilities,
            SelectionProtocolCapabilities::core_clipboard(),
            RendererProtocolCapabilities::unsupported(),
            FramePacingProtocolCapabilities::safe_baseline(),
            PresentationProtocolCapabilities::safe_baseline(),
        )
    }

    #[cfg(test)]
    pub(super) fn bind_with_selection_capabilities(
        socket_name: impl Into<String>,
        selection_capabilities: SelectionProtocolCapabilities,
    ) -> Result<Self, CompositorError> {
        Self::bind_with_gpu_buffers_and_capabilities(
            socket_name,
            false,
            InputProtocolCapabilities::desktop_baseline(),
            selection_capabilities,
            RendererProtocolCapabilities::unsupported(),
            FramePacingProtocolCapabilities::safe_baseline(),
            PresentationProtocolCapabilities::safe_baseline(),
        )
    }

    #[cfg(test)]
    pub(super) fn bind_with_clipboard_bridge(
        socket_name: impl Into<String>,
        clipboard_bridge: Box<dyn super::ClipboardBridge>,
    ) -> Result<Self, CompositorError> {
        let mut server = Self::bind_with_gpu_buffers_and_capabilities(
            socket_name,
            false,
            InputProtocolCapabilities::desktop_baseline(),
            SelectionProtocolCapabilities::core_clipboard(),
            RendererProtocolCapabilities::unsupported(),
            FramePacingProtocolCapabilities::safe_baseline(),
            PresentationProtocolCapabilities::safe_baseline(),
        )?;
        server.state.clipboard_bridge = Some(clipboard_bridge);
        Ok(server)
    }

    fn bind_with_gpu_buffers(
        socket_name: impl Into<String>,
        gpu_buffers_enabled: bool,
    ) -> Result<Self, CompositorError> {
        Self::bind_with_gpu_buffers_and_capabilities(
            socket_name,
            gpu_buffers_enabled,
            InputProtocolCapabilities::desktop_baseline(),
            SelectionProtocolCapabilities::core_clipboard(),
            RendererProtocolCapabilities::unsupported(),
            FramePacingProtocolCapabilities::safe_baseline(),
            PresentationProtocolCapabilities::safe_baseline(),
        )
    }

    fn bind_with_gpu_buffers_and_capabilities(
        socket_name: impl Into<String>,
        gpu_buffers_enabled: bool,
        input_capabilities: InputProtocolCapabilities,
        selection_capabilities: SelectionProtocolCapabilities,
        renderer_capabilities: RendererProtocolCapabilities,
        frame_pacing_capabilities: FramePacingProtocolCapabilities,
        presentation_capabilities: PresentationProtocolCapabilities,
    ) -> Result<Self, CompositorError> {
        Self::bind_with_profile(socket_name, gpu_buffers_enabled, input_capabilities,
            selection_capabilities, renderer_capabilities, frame_pacing_capabilities,
            presentation_capabilities, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_with_profile(
        socket_name: impl Into<String>, gpu_buffers_enabled: bool,
        input_capabilities: InputProtocolCapabilities,
        selection_capabilities: SelectionProtocolCapabilities,
        renderer_capabilities: RendererProtocolCapabilities,
        frame_pacing_capabilities: FramePacingProtocolCapabilities,
        presentation_capabilities: PresentationProtocolCapabilities,
        greeter_mode: bool,
    ) -> Result<Self, CompositorError> {
        let socket_name = socket_name.into();
        let astrea_shell_capability = if greeter_mode {None} else {Some({
            #[cfg(test)]
            {
                AstreaShellCapability::create_for_path(test_capability_path(&socket_name))?
            }
            #[cfg(not(test))]
            {
                AstreaShellCapability::create_from_environment()?
            }
        })};
        let display =
            Display::new().map_err(|error| CompositorError::DisplayInit(error.to_string()))?;
        display
            .handle()
            .set_default_max_buffer_size(MAX_WAYLAND_CLIENT_BUFFER_BYTES);
        #[cfg(test)]
        let syncobj_device = if gpu_buffers_enabled {
            DrmSyncobjDevice::open_available()
        } else {
            None
        };
        #[cfg(not(test))]
        let syncobj_device = None;
        let gpu_capabilities = {
            #[cfg(test)]
            {
                if gpu_buffers_enabled {
                    GpuProtocolCapabilities::test_contract(syncobj_device.is_some())
                } else {
                    GpuProtocolCapabilities::default()
                }
            }
            #[cfg(not(test))]
            {
                GpuProtocolCapabilities::default()
            }
        };
        let xwayland_global_data = XwaylandShellGlobalData {
            active: Arc::new(Mutex::new(None)),
            bind_events: Arc::new(Mutex::new(Vec::new())),
        };
        if greeter_mode { server_globals::register_greeter_globals(&display.handle()); } else {
        server_globals::register_minimum_globals(
            &display.handle(),
            &gpu_capabilities,
            gpu_buffers_enabled,
            input_capabilities,
            selection_capabilities,
            renderer_capabilities,
            frame_pacing_capabilities,
            presentation_capabilities,
            xwayland_global_data.clone(),
        );
        }
        let socket = if greeter_mode {None} else {Some(ListeningSocket::bind(&socket_name)
            .map_err(|error| CompositorError::Bind(error.to_string()))?)};

        let mut state = CompositorState::new(syncobj_device);
        #[cfg(not(test))]
        {
            state.partial_present_hold_enabled =
                std::env::var_os("TYPHON_PARTIAL_PRESENT_HOLD").is_some_and(|value| value == "1");
        }
        if let Some(output_id) = state.native_output_id() {
            state.publish_output_global(&display.handle(), output_id);
        }
        state.set_background_effect_enabled(renderer_capabilities.background_effect);
        if !greeter_mode {
        if let Err(error) = state.reload_blur_policy_from_disk() {
            eprintln!(
                "oblivion-one compositor: blur policy load failed; using built-in defaults: {error}"
            );
        }
        state.window_corner_radius = crate::window_corners::WindowCornerConfig::load().radius;
        state.load_persisted_workspace_names();
        state.load_persisted_decoration_theme();
        }
        state.set_gpu_protocol_capabilities(gpu_capabilities.clone());
        if let Some(capability) = &astrea_shell_capability {
            let verifier: AstreaShellCapabilityVerifier = capability.verifier();
            state.set_astrea_shell_capability_verifier(verifier);
        }
        state.set_typhon_socket_name(socket_name.clone());
        let disconnected_clients = Arc::new(Mutex::new(Vec::new()));
        let client_pids = Arc::new(Mutex::new(HashMap::new()));
        Ok(Self {
            display,
            socket,
            socket_name,
            state,
            astrea_shell_capability,
            disconnected_clients,
            client_pids,
            wayland_dispatch_work: WaylandDispatchWorkSnapshot::default(),
            xwayland_global_data,
            xwayland_disconnects: Vec::new(),
            gpu_buffer_protocols_enabled: gpu_buffers_enabled
                && gpu_capabilities.any_global_enabled(),
            greeter_mode,
            greeter_acceleration: false,
            greeter_pid: None,
            greeter_attached: false,
            greeter_client: None,
            greeter_failed: false,
            greeter_completed: false,
            shutdown_releases_armed: true,
            native_input_batch_active: false,
            native_input_batch_flush_pending: false,
            #[cfg(test)]
            wayland_flush_count: 0,
        })
    }

    pub fn enable_gpu_buffer_protocols_with_capabilities(
        &mut self,
        capabilities: GpuProtocolCapabilities,
    ) {
        if self.gpu_buffer_protocols_enabled {return;}
        let capabilities=if self.greeter_mode {
            if !self.greeter_acceleration {return;}
            let restricted=capabilities.restricted_greeter();
            if !restricted.global_enabled(super::gpu_protocol_capabilities::GpuGlobal::LinuxDmabuf) {return;}
            restricted
        }else{capabilities};
        self.state
            .set_gpu_protocol_capabilities(capabilities.clone());
        server_gpu_globals::register_gpu_buffer_globals(&self.display.handle(), &capabilities);
        self.gpu_buffer_protocols_enabled = capabilities.any_global_enabled();
    }

    pub fn set_window_capture_dmabuf_formats(
        &mut self,
        formats: Vec<super::gpu_protocol_capabilities::GpuFormat>,
    ) {
        if !self.greeter_mode {self.state.window_capture_dmabuf_formats = formats;}
    }

    pub fn capture_ticket(&self)->Option<super::CaptureTicket> {
        self.window_capture_is_allowed().then(||self.state.session_lock.capture_ticket())
    }
    pub fn window_capture_is_allowed(&self) -> bool {
        !self.greeter_mode && !self.state.session_lock.hides_content()
    }

    #[cfg(test)]
    pub fn enable_gpu_buffer_protocols(&mut self) {
        let capabilities =
            GpuProtocolCapabilities::test_contract(self.state.syncobj_device.is_some());
        self.enable_gpu_buffer_protocols_with_capabilities(capabilities);
    }

    #[doc(hidden)]
    pub fn set_native_syncobj_device(&mut self, device: Option<DrmSyncobjDevice>) {
        assert!(
            !self.gpu_buffer_protocols_enabled,
            "native syncobj device must be selected before GPU globals are enabled"
        );
        self.state.syncobj_device = device;
    }

    #[doc(hidden)]
    pub fn enable_external_acquire_readiness(&mut self) {
        self.state.enable_external_acquire_readiness();
    }

    #[doc(hidden)]
    pub fn take_acquire_watch_changes(&mut self) -> Vec<AcquireWatchChange> {
        self.state.take_acquire_watch_changes()
    }

    #[doc(hidden)]
    pub fn mark_acquire_commit_eventfd_backed(&mut self, commit_id: AcquireCommitId) -> bool {
        self.state.mark_acquire_commit_eventfd_backed(commit_id)
    }

    #[doc(hidden)]
    pub fn mark_acquire_commit_fallback_backed(&mut self, commit_id: AcquireCommitId) -> bool {
        self.state.mark_acquire_commit_fallback_backed(commit_id)
    }

    #[doc(hidden)]
    pub fn mark_acquire_commit_ready(
        &mut self,
        commit_id: AcquireCommitId,
        surface_id: u32,
        acquire: &ExplicitSyncPoint,
    ) -> bool {
        self.state
            .mark_acquire_commit_ready(commit_id, surface_id, acquire)
    }

    #[doc(hidden)]
    pub fn set_commit_debug_pageflip_pending(&mut self, pending: bool) {
        self.state.set_commit_debug_pageflip_pending(pending);
    }

    pub const fn gpu_buffer_protocols_enabled(&self) -> bool {
        self.gpu_buffer_protocols_enabled
    }

    pub fn socket_name(&self) -> &str {
        &self.socket_name
    }

    pub fn listener_fd(&self) -> Option<BorrowedFd<'_>> {
        self.socket.as_ref().map(AsFd::as_fd)
    }

    /// Readable when sandboxed (security context) clients are waiting to be
    /// inserted; poll it like the listener.
    pub fn security_context_wake_fd(&mut self) -> Option<BorrowedFd<'_>> {
        self.state
            .security_contexts
            .runtime()
            .map(super::security_context::SecurityContextRuntime::wake_fd)
    }

    fn accept_security_context_clients(&mut self) -> Result<usize, CompositorError> {
        let Some(accepted) = self
            .state
            .security_contexts
            .existing_runtime()
            .map(super::security_context::SecurityContextRuntime::take_accepted)
        else {
            return Ok(0);
        };
        let count = accepted.len();
        for (stream, metadata) in accepted {
            let mut handle = self.display.handle();
            let client = handle.insert_client(
                stream,
                Arc::new(TyphonClientData {
                    disconnected_clients: self.disconnected_clients.clone(),
                    client_pids: self.client_pids.clone(),
                    security_context: Some(metadata),
                }),
            )?;
            let client_id = client.id();
            if let Ok(credentials) = client.get_credentials(&handle)
                && let Ok(mut client_pids) = self.client_pids.lock()
            {
                client_pids.insert(client_id, credentials.pid);
            }
        }
        Ok(count)
    }

    pub fn wayland_dispatch_work_snapshot(&self) -> WaylandDispatchWorkSnapshot {
        self.wayland_dispatch_work
    }

    pub fn client_dispatch_fd(&self) -> BorrowedFd<'_> {
        self.display.as_fd()
    }

    pub fn begin_xwayland_scene_batch(
        &mut self,
    ) -> Result<XwaylandSceneBatchToken, XwaylandSceneBatchError> {
        self.state.begin_xwayland_scene_batch()
    }

    pub fn commit_xwayland_scene_batch(
        &mut self,
        token: XwaylandSceneBatchToken,
    ) -> Result<Vec<XwmCommand>, XwaylandSceneBatchError> {
        let dirty = self.state.commit_xwayland_scene_batch(token)?;
        if dirty.render_stack_dirty && self.state.normalize_window_stacking() {
            self.state.mark_xwayland_scene_repaint();
        }
        let mut commands = Vec::new();
        if dirty.client_lists_dirty {
            commands.push(self.sync_xwayland_client_lists());
        }
        if dirty.pointer_focus_dirty {
            self.state.commit_pointer_crossing_at_last_position();
            self.state.note_committed_pointer_refresh();
        }
        self.publish_astrea_toplevel_updates();
        Ok(commands)
    }

    pub fn abort_xwayland_scene_batch(
        &mut self,
        token: XwaylandSceneBatchToken,
    ) -> Result<(), XwaylandSceneBatchError> {
        self.state.abort_xwayland_scene_batch(token)
    }

    pub fn take_xwayland_scene_repaint_request(&mut self) -> bool {
        self.state.take_xwayland_scene_repaint_request()
    }

    pub fn xwayland_scene_metrics(&self) -> XwaylandSceneMetricsSnapshot {
        self.state.xwayland_scene_metrics()
    }

    #[cfg(test)]
    pub(crate) fn xwayland_scene_batch_dirty_for_test(&self) -> bool {
        self.state.xwayland_scene_batch_dirty_for_test()
    }

    pub fn apply_xwayland_window_event(&mut self, event: XwmEvent) -> Vec<XwmCommand> {
        let scene_generation_before = self.state.scene_render_generation;
        let commands = self.apply_xwayland_window_event_inner(event);
        if self.state.xwayland_scene_batch_active()
            && self.state.scene_render_generation != scene_generation_before
        {
            self.state.mark_xwayland_scene_repaint();
        }
        if !self.state.xwayland_scene_batch_active() {
            self.publish_astrea_toplevel_updates();
        }
        commands
    }

    fn apply_xwayland_window_event_inner(&mut self, event: XwmEvent) -> Vec<XwmCommand> {
        self.state.note_xwayland_scene_mutation();
        match event {
            XwmEvent::WindowMapRequested(handle) => vec![XwmCommand::Map(handle)],
            XwmEvent::WindowReady(snapshot) => self.apply_xwayland_window_ready(snapshot),
            XwmEvent::WindowAdmissionCancelled { window, reason } => {
                self.state.note_pre_admission_popup_cancellation();
                trace::emit("xwayland_popup_admission_cancelled", || {
                    TraceFields::new()
                        .field("source", "compositor")
                        .field("xid", window.xid())
                        .field("generation", window.generation().get())
                        .field("reason", format!("{reason:?}"))
                });
                Vec::new()
            }
            XwmEvent::WindowDestroyed(handle) => self.apply_xwayland_window_teardown(handle, true),
            XwmEvent::WindowWithdrawn(handle) => self.apply_xwayland_window_teardown(handle, false),
            XwmEvent::MetadataChanged { window, delta } => {
                let prior_id = self.state.window_id_for_x11_handle(window);
                let delta_debug = format!("{delta:?}");
                let focus_before = self.focused_x11_window_xid();
                let prior_focused =
                    prior_id.is_some_and(|id| self.state.focused_window_id == Some(id));
                let publish_lists = matches!(
                    &delta,
                    crate::xwayland::xwm::X11MetadataDelta::TransientFor(_)
                        | crate::xwayland::xwm::X11MetadataDelta::WindowTypes(_)
                        | crate::xwayland::xwm::X11MetadataDelta::Kind(_)
                );
                let old_policy = self.state.x11_placement_policy(window);
                let old_decoration_mode = self.state.x11_effective_decoration_mode(window);
                let old_frame_extents = self.state.x11_decoration_frame_extents(window);
                self.state.apply_x11_metadata_delta(window, delta);
                let new_policy = self.state.x11_placement_policy(window);
                let new_decoration_mode = self.state.x11_effective_decoration_mode(window);
                let new_frame_extents = self.state.x11_decoration_frame_extents(window);
                let decoration_changed = old_decoration_mode != new_decoration_mode
                    || old_frame_extents != new_frame_extents;
                let mut commands = Vec::new();
                let mut configure_frame_emitted = false;
                if (old_policy != new_policy || decoration_changed)
                    && let Some(geometry) = self.state.x11_authoritative_geometry(window)
                {
                    commands.push(XwmCommand::ConfigureFrame {
                        window,
                        geometry,
                        frame_extents: new_frame_extents,
                    });
                    configure_frame_emitted = true;
                }
                if decoration_changed {
                    self.state.reconcile_x11_decoration_transition(
                        window,
                        old_decoration_mode,
                        new_decoration_mode,
                    );
                    self.state
                        .advance_render_generation(RenderGenerationCause::WindowDecoration);
                }
                if prior_focused
                    && prior_id.is_some_and(|id| {
                        self.state
                            .window(id)
                            .is_some_and(|window| !window.is_normal_x11_role())
                    })
                {
                    self.state.focused_window_id = None;
                    self.state.focused_surface = None;
                    self.state.clear_keyboard_focus();
                    let _ = self.state.focus_topmost_renderable_toplevel();
                }
                self.state.refresh_pointer_focus_at_last_position();
                trace::emit("metadata_changed", || {
                    TraceFields::new()
                        .field("source", "compositor")
                        .field("xid", window.xid())
                        .field("metadata_delta", delta_debug)
                        .field(
                            "old_effective_decoration_mode",
                            format!("{old_decoration_mode:?}"),
                        )
                        .field(
                            "new_effective_decoration_mode",
                            format!("{new_decoration_mode:?}"),
                        )
                        .field("old_server_frame_extents", format!("{old_frame_extents:?}"))
                        .field("new_server_frame_extents", format!("{new_frame_extents:?}"))
                        .field("configure_frame_emitted", configure_frame_emitted)
                        .optional("focus_before", focus_before)
                        .optional("focus_after", self.focused_x11_window_xid())
                        .field("focus_repaired", prior_focused)
                });
                if !publish_lists {
                    return commands;
                }
                if !self.state.defer_client_list_sync() {
                    commands.push(self.sync_xwayland_client_lists());
                }
                commands
            }
            XwmEvent::ConfigureRequested { window, request } => {
                if self.state.x11_resize_active(window) {
                    // Replies during resize use canonical applied geometry. The newer pointer
                    // target stays visual-only until the XWM reports resize progress.
                    let mut commands = Vec::with_capacity(2);
                    if let Some(mode) = request.stack_mode
                        && self
                            .state
                            .apply_x11_stack_request(window, request.sibling, mode)
                    {
                        commands.push(self.restack_xwayland_windows());
                    }
                    if (request.fields.x
                        || request.fields.y
                        || request.fields.width
                        || request.fields.height
                        || request.fields.border_width)
                        && let Some(geometry) = self.state.x11_authoritative_geometry(window)
                    {
                        commands.push(XwmCommand::ConfigureNotify { window, geometry });
                    }
                    self.state.refresh_pointer_focus_at_last_position();
                    return commands;
                }
                let constraints = self
                    .state
                    .window_id_for_x11_handle(window)
                    .and_then(|id| self.state.window(id))
                    .map(|window| window.constraints)
                    .unwrap_or_default();
                let current_authoritative = self.state.x11_authoritative_geometry(window);
                let tiled_authority = self
                    .state
                    .window_id_for_x11_handle(window)
                    .and_then(|window_id| self.state.window(window_id))
                    .is_some_and(|window| {
                        window.state.mode() == super::ToplevelMode::Normal
                            && window.management.is_some_and(|management| {
                                management.layout() == crate::wm::LayoutMembership::Tiled
                            })
                    });
                let normalization =
                    self.x11_configure_request_geometry(window, request, constraints);
                let geometry = if tiled_authority {
                    current_authoritative.unwrap_or(request.requested)
                } else {
                    normalization.accepted_geometry
                };
                self.trace_x11_configure_request_normalized(
                    window,
                    request,
                    current_authoritative,
                    &normalization,
                );
                let border_width = self
                    .state
                    .effective_managed_x11_border_width(window, request.border_width);
                if !tiled_authority
                    && (request.fields.x
                        || request.fields.y
                        || request.fields.width
                        || request.fields.height)
                {
                    let window_id = self.state.window_id_for_x11_handle(window);
                    let old_frame = window_id
                        .and_then(|id| self.state.window(id))
                        .and_then(|window| window.x11_geometry.map(|geometry| geometry.frame));
                    let old_materialized = window_id
                        .and_then(|id| self.state.window(id))
                        .and_then(|window| window.x11_materialized_client_rect);
                    let changed = self.state.set_x11_geometry_from_source(
                        window,
                        geometry,
                        crate::compositor::X11GeometryAuthoritySource::ClientConfigureRequest,
                    );
                    if changed
                        && (current_authoritative != Some(geometry)
                            || window_id
                                .and_then(|id| self.state.window(id))
                                .and_then(|window| window.x11_materialized_client_rect)
                                != old_materialized)
                    {
                        self.trace_x11_client_configure_authority_change(
                            window,
                            request,
                            &normalization,
                            current_authoritative,
                            old_frame,
                            old_materialized,
                        );
                    }
                }
                let mut commands = vec![XwmCommand::Configure {
                    window,
                    geometry,
                    fields: request.fields,
                    source: ConfigureSource::ClientRequest,
                    border_width,
                    resize_epoch: None,
                }];
                if let Some(mode) = request.stack_mode
                    && self
                        .state
                        .apply_x11_stack_request(window, request.sibling, mode)
                {
                    commands.push(self.restack_xwayland_windows());
                }
                self.state.refresh_pointer_focus_at_last_position();
                commands
            }
            XwmEvent::MoveResizeRequested { window, request } => {
                self.handle_x11_move_resize_request(window, request);
                Vec::new()
            }
            XwmEvent::ConfigureNotify {
                window,
                geometry,
                above_sibling,
            } => {
                let placement_policy = self.state.x11_placement_policy(window);
                if placement_policy
                    != Some(
                        crate::compositor::desktop_window::X11PlacementPolicy::CompositorManaged,
                    )
                {
                    let _ = self.state.reconcile_x11_configure_notify(window, geometry);
                } else {
                    trace::emit("x11_managed_configure_notify_preserved", || {
                        TraceFields::new()
                            .field("source", "compositor")
                            .field("xid", window.xid())
                            .field("geometry", format!("{geometry:?}"))
                            .field("reason", "managed_geometry_authority")
                    });
                }
                let is_override_redirect = self
                    .state
                    .window_id_for_x11_handle(window)
                    .and_then(|id| self.state.window(id))
                    .is_some_and(|window| {
                        window.x11_role
                            == Some(
                                crate::compositor::desktop_window::X11DesktopRole::OverrideRedirect,
                            )
                    });
                if is_override_redirect && above_sibling.is_some() {
                    self.state
                        .note_override_redirect_restack_writeback_prevented();
                }
                self.state.refresh_pointer_focus_at_last_position();
                Vec::new()
            }
            XwmEvent::OverrideRedirectStackSnapshot {
                generation,
                epoch,
                bottom_to_top,
            } => {
                let outcome = if self.state.xwayland_scene_batch_active() {
                    self.state.stage_override_redirect_stack_snapshot(
                        generation,
                        epoch,
                        bottom_to_top,
                    );
                    crate::compositor::OverrideRedirectStackSnapshotResult::Rejected
                } else {
                    self.state.apply_override_redirect_stack_snapshot(
                        generation,
                        epoch,
                        &bottom_to_top,
                    )
                };
                if matches!(
                    outcome,
                    crate::compositor::OverrideRedirectStackSnapshotResult::Applied {
                        logical_stack_changed: true,
                    }
                ) {
                    self.state.refresh_pointer_focus_at_last_position();
                }
                Vec::new()
            }
            XwmEvent::StateRequested { window, request } => {
                let _ = self.state.apply_x11_state_request(window, request);
                Vec::new()
            }
            XwmEvent::FocusRequested {
                window,
                source,
                timestamp,
                current_time,
                user_time,
            } => {
                let relationship_allowed = self.state.x11_focus_request_allowed(window);
                if crate::xwayland::xwm::focus::activation_allowed(
                    source == 2,
                    timestamp,
                    current_time,
                    user_time,
                    relationship_allowed,
                    relationship_allowed,
                    false,
                ) && self
                    .state
                    .window_id_for_x11_handle(window)
                    .is_some_and(|window_id| {
                        !matches!(
                            self.state.activate_desktop_window(
                                window_id,
                                WindowFocusReason::ShellActivation
                            ),
                            WindowActivationOutcome::Unavailable
                        )
                    })
                {
                    if let Some(window_id) = self.state.window_id_for_x11_handle(window) {
                        let _ = self.state.raise_window_id(window_id);
                    }
                    vec![XwmCommand::Focus {
                        window: Some(window),
                        timestamp,
                    }]
                } else {
                    Vec::new()
                }
            }
            XwmEvent::CurrentDesktopRequested(workspace) => {
                let _ = self.state.activate_workspace(workspace);
                Vec::new()
            }
            XwmEvent::WindowWorkspaceRequested { window, workspace } => {
                let Some(window_id) = self.state.window_id_for_x11_handle(window) else {
                    return Vec::new();
                };
                self.state
                    .move_window_family_to_workspace(window_id, workspace);
                Vec::new()
            }
            XwmEvent::ResizeSyncAckObserved {
                window,
                counter_value,
            } => {
                let Some((association_serial, commit_floor)) =
                    self.xwayland_resize_commit_floor(window)
                else {
                    return Vec::new();
                };
                vec![XwmCommand::ReleaseResizeCommits {
                    window,
                    counter_value,
                    association_serial,
                    commit_floor,
                }]
            }
            XwmEvent::ResizeSyncPresented {
                window,
                transaction_id,
                resize_epoch,
                geometry,
            } => {
                let accepted =
                    self.state
                        .finalize_x11_resize_for_epoch(window, geometry, resize_epoch);
                trace::emit("xwayland_resize_presentation", || {
                    TraceFields::new()
                        .field("source", "compositor")
                        .field("xid", window.xid())
                        .field("transaction_id", transaction_id)
                        .field("geometry", format!("{geometry:?}"))
                        .field("accepted", accepted)
                        .field(
                            "reason",
                            if accepted {
                                "current_content_epoch"
                            } else {
                                "stale_or_unowned_content_epoch"
                            },
                        )
                });
                vec![XwmCommand::CompleteResizeSync(window)]
            }
            XwmEvent::ResizeSyncPresentedIntermediate {
                window,
                transaction_id,
                resize_epoch,
                geometry,
            } => {
                let accepted = resize_epoch.is_some_and(|resize_epoch| {
                    self.state
                        .promote_x11_resize_geometry(window, geometry, resize_epoch)
                });
                trace::emit("xwayland_resize_intermediate_promoted", || {
                    TraceFields::new()
                        .field("source", "compositor")
                        .field("xid", window.xid())
                        .field("transaction_id", transaction_id)
                        .optional("resize_epoch", resize_epoch)
                        .field("geometry", format!("{geometry:?}"))
                        .field("canonical_promoted", accepted)
                        .field("preview_kept", true)
                });
                vec![XwmCommand::CompleteResizeSync(window)]
            }
            XwmEvent::ResizeSyncImmediate {
                window,
                resize_epoch,
                geometry,
                final_pending,
            } => {
                let accepted = if final_pending {
                    self.state
                        .finalize_x11_resize_for_epoch(window, geometry, resize_epoch)
                } else {
                    resize_epoch.is_some_and(|resize_epoch| {
                        self.state
                            .promote_x11_resize_geometry(window, geometry, resize_epoch)
                    })
                };
                trace::emit("xwayland_resize_presentation", || {
                    TraceFields::new()
                        .field("source", "compositor")
                        .field("xid", window.xid())
                        .field("transaction_id", 0)
                        .optional("resize_epoch", resize_epoch)
                        .field("final_pending", final_pending)
                        .field("geometry", format!("{geometry:?}"))
                        .field("canonical_promoted", accepted)
                        .field(
                            "reason",
                            if accepted && final_pending {
                                "immediate_final_content_epoch"
                            } else if accepted {
                                "immediate_content_epoch"
                            } else {
                                "older_content_epoch"
                            },
                        )
                });
                Vec::new()
            }
            XwmEvent::ResizeSyncTimedOut {
                window,
                fallback_geometry,
                resize_epoch,
                has_followup,
            } => {
                let local_resize_followup_pending = resize_epoch.is_some_and(|resize_epoch| {
                    self.state
                        .has_pending_x11_resize_backend_command(window, resize_epoch)
                });
                let accepted = self.state.finalize_x11_resize_timeout_for_epoch(
                    window,
                    fallback_geometry,
                    resize_epoch,
                    local_resize_followup_pending,
                );
                trace::emit("xwayland_resize_timeout_fallback", || {
                    TraceFields::new()
                        .field("source", "compositor")
                        .field("xid", window.xid())
                        .optional("resize_epoch", resize_epoch)
                        .optional(
                            "fallback_geometry",
                            fallback_geometry.map(|geometry| format!("{geometry:?}")),
                        )
                        .field("has_followup", has_followup)
                        .field(
                            "local_resize_followup_pending",
                            local_resize_followup_pending,
                        )
                        .field("canonical_promoted_or_retired", accepted)
                });
                Vec::new()
            }
            XwmEvent::CloseRequestedByClient(window) => {
                if let Some(window_id) = self.state.window_id_for_x11_handle(window) {
                    self.state.backend_commands.push(
                        crate::compositor::window_backend::WindowBackendCommand::Close {
                            window: window_id,
                        },
                    );
                }
                Vec::new()
            }
        }
    }
    pub fn accepted_clients(&self) -> usize {
        self.state.accepted_clients
    }

    /// Puts the shell capability file back if something removed or replaced
    /// it, so a respawned shell can authenticate again. Called when clients
    /// connect, which a shell retrying authentication does every few seconds.
    pub fn restore_astrea_shell_capability(&self) {
        if let Some(capability) = &self.astrea_shell_capability {
            match capability.restore() {
                Ok(true) => eprintln!("astrea shell capability file was missing; restored"),
                Ok(false) => {}
                Err(error) => eprintln!("astrea shell capability restore failed: {error}"),
            }
        }
    }

    pub fn xdg_toplevels(&self) -> usize {
        self.state.xdg_toplevels
    }

    pub fn last_app_id(&self) -> Option<&str> {
        self.state.last_app_id.as_deref()
    }

    pub fn xdg_popups(&self) -> usize {
        self.state.xdg_popups
    }

    #[doc(hidden)]
    pub fn set_resize_visual_client_led_for_test(&mut self, client_led: bool) {
        self.state.resize_visual_override = Some(client_led);
    }

    pub fn renderable_surfaces(&self) -> &[RenderableSurface] {
        &self.state.renderable_surfaces
    }

    pub fn native_frame_renderable_surfaces(&self) -> Cow<'_, [RenderableSurface]> {
        self.state.native_frame_renderable_surfaces()
    }

    pub fn surface_resource_sync_states(
        &self,
        surface_ids: impl IntoIterator<Item = u32>,
    ) -> Vec<SurfaceResourceSyncState> {
        self.state.surface_resource_sync_states(surface_ids)
    }

    #[doc(hidden)]
    pub fn record_surface_damage_for_render_snapshot_test(
        &mut self,
        surface_id: u32,
        damage: crate::compositor::RenderableSurfaceDamage,
        width: u32,
        height: u32,
    ) -> u64 {
        self.state
            .record_surface_damage_for_render_snapshot_test(surface_id, damage, width, height)
            .0
    }

    pub fn native_frame_renderable_surfaces_with_metrics(
        &self,
    ) -> (Cow<'_, [RenderableSurface]>, FullscreenRenderPlanMetrics) {
        self.state.native_frame_renderable_surfaces_with_metrics()
    }

    pub fn native_frame_renderable_surfaces_with_composition_plan(
        &self,
    ) -> (
        Cow<'_, [RenderableSurface]>,
        FullscreenCompositionPlan,
        FullscreenRenderPlanMetrics,
    ) {
        self.state
            .native_frame_renderable_surfaces_with_composition_plan()
    }

    pub fn native_frame_renderable_surfaces_with_scene_nodes_and_composition_plan(
        &self,
    ) -> (
        Cow<'_, [RenderableSurface]>,
        Cow<'_, [SceneNodeId]>,
        FullscreenCompositionPlan,
        FullscreenRenderPlanMetrics,
    ) {
        self.state
            .native_frame_renderable_surfaces_with_scene_nodes_and_composition_plan()
    }

    pub fn active_scene_surface_scene_nodes_in_order(&self) -> &[SceneNodeId] {
        self.state.active_scene_surface_scene_nodes_in_order()
    }

    pub fn native_frame_presentation_targets(
        &self,
        surfaces: &[RenderableSurface],
    ) -> NativeFramePresentationTargets {
        self.state.native_frame_presentation_targets(surfaces)
    }

    #[doc(hidden)]
    pub fn active_window_exit_render_groups(
        &self,
    ) -> Vec<crate::compositor::WindowExitRenderGroup> {
        self.state.active_window_exit_render_groups()
    }

    #[doc(hidden)]
    pub fn pending_window_close_contents(
        &self,
    ) -> Vec<std::sync::Arc<crate::compositor::WindowExitFrozenContent>> {
        self.state.pending_window_close_contents()
    }

    #[doc(hidden)]
    pub fn merge_window_exit_surfaces<'a>(
        &self,
        canonical_surfaces: Cow<'a, [RenderableSurface]>,
        canonical_scene_node_ids: Cow<'a, [SceneNodeId]>,
        canonical_owner_roots: Cow<'a, [u32]>,
        exits: &[crate::compositor::WindowExitRenderGroup],
    ) -> crate::compositor::WindowExitSurfaceMerge<'a> {
        self.state.merge_window_exit_surfaces(
            canonical_surfaces,
            canonical_scene_node_ids,
            canonical_owner_roots,
            exits,
        )
    }

    #[doc(hidden)]
    pub fn window_exit_effects_for_presentation(
        &self,
        presentation: &PresentationSceneSample,
        exits: &[crate::compositor::WindowExitRenderGroup],
    ) -> Vec<ResolvedEffectInstance> {
        self.state
            .window_exit_effects_for_presentation(presentation, exits)
    }

    pub fn presentation_owner_root_for_surface(&self, surface_id: u32) -> u32 {
        self.state.presentation_owner_root_for_surface(surface_id)
    }

    pub fn lifecycle_scene_sample_at(
        &self,
        at: AnimationTime,
    ) -> crate::window_lifecycle_animation::LifecycleSceneSample {
        self.state.lifecycle_scene_sample_at(at)
    }

    #[doc(hidden)]
    pub fn begin_lifecycle_lamp_for_test(
        &mut self,
        window_id: WindowId,
        root_surface_id: u32,
        visual_group: crate::window_lifecycle_animation::LifecycleVisualGroup,
    ) -> bool {
        self.state
            .begin_lifecycle_lamp_for_test(window_id, root_surface_id, visual_group)
    }

    #[doc(hidden)]
    pub fn retire_xwayland_attachment_for_test(&mut self, surface_id: u32) {
        self.state.retire_xwayland_attachment(surface_id);
    }

    #[doc(hidden)]
    pub fn lifecycle_root_surface_for_surface(&self, surface_id: u32) -> u32 {
        self.state.root_surface_id_for_surface(surface_id)
    }

    pub fn lifecycle_renderable_surfaces(
        &self,
        sample: &crate::window_lifecycle_animation::LifecycleSceneSample,
    ) -> Vec<RenderableSurface> {
        self.state.lifecycle_renderable_surfaces(sample)
    }

    #[doc(hidden)]
    pub fn lifecycle_precapture_dmabuf_release_count(&self) -> usize {
        self.state.lifecycle_precapture_dmabuf_release_count()
    }

    #[doc(hidden)]
    pub fn settle_lifecycle_precapture_for_rendered_frame(
        &mut self,
        frame_batch_id: CompositorFrameBatchId,
        snapshot: &crate::window_lifecycle_animation::LifecycleFrameSnapshot,
    ) -> usize {
        self.state
            .settle_lifecycle_precapture_for_rendered_frame(frame_batch_id, snapshot)
    }

    #[doc(hidden)]
    pub fn cancel_lifecycle_precapture_after_render_failure(&mut self) {
        self.state
            .cancel_lifecycle_precapture_after_render_failure();
    }

    #[cfg(test)]
    pub fn publish_presented_lifecycle(
        &mut self,
        frame_id: u64,
        snapshot: &crate::window_lifecycle_animation::LifecycleFrameSnapshot,
    ) {
        self.state.publish_presented_lifecycle(frame_id, snapshot);
    }

    pub fn publish_presented_frame(&mut self, publication: PresentedFramePublication<'_>) {
        self.state.publish_presented_frame(publication);
    }

    /// Publish the compositor state associated with a completed direct-scanout pageflip.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_direct_scanout_frame(
        &mut self,
        frame_id: u64,
        presented_at_ns: u64,
        output_id: OutputId,
        render_generation: u64,
        effect_identity_signature: u64,
        surface_id: u32,
        surface_presentation_generation: u64,
        commit_sequence: crate::compositor::surface::SurfaceCommitSequence,
        buffer_id: crate::render_backend::buffer::BufferId,
        surface_scene_node_id: crate::core::SceneNodeId,
        window_scene_node_id: crate::core::SceneNodeId,
        root_surface_id: u32,
        presented_window_rect: crate::presentation_animation::PresentationRect,
    ) {
        self.state.publish_direct_scanout_frame(
            frame_id,
            presented_at_ns,
            output_id,
            render_generation,
            effect_identity_signature,
            surface_id,
            surface_presentation_generation,
            commit_sequence,
            buffer_id,
            surface_scene_node_id,
            window_scene_node_id,
            root_surface_id,
            presented_window_rect,
        );
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn publish_presented_lifecycle_for_scene(
        &mut self,
        frame_id: u64,
        snapshot: &crate::window_lifecycle_animation::LifecycleFrameSnapshot,
        canonical_root_surface_ids: &[u32],
    ) {
        self.state.publish_presented_lifecycle_with_replacements(
            frame_id,
            snapshot,
            canonical_root_surface_ids,
            true,
        );
    }

    #[doc(hidden)]
    pub fn presented_lifecycle_frame_id(&self) -> u64 {
        self.state.presented_lifecycle_frame_id()
    }

    #[doc(hidden)]
    pub fn presented_lifecycle_snapshot_for_test(
        &self,
    ) -> &crate::window_lifecycle_animation::LifecycleFrameSnapshot {
        self.state.presented_lifecycle_physical.snapshot()
    }

    pub fn set_lifecycle_animation_renderer_available(&mut self, available: bool) {
        self.state
            .set_lifecycle_animation_renderer_available(available);
    }

    pub fn set_lifecycle_animation_renderer_capabilities(
        &mut self,
        lamp_available: bool,
        squash_available: bool,
    ) {
        self.state
            .set_lifecycle_animation_renderer_capabilities(lamp_available, squash_available);
    }

    pub fn apply_lifecycle_render_fallback(
        &mut self,
        fallback: crate::window_lifecycle_animation::LifecycleRenderFallbackEntry,
    ) -> bool {
        self.state.apply_lifecycle_render_fallback(fallback)
    }

    #[doc(hidden)]
    pub fn install_native_frame_test_scene(
        &mut self,
        surfaces: Vec<RenderableSurface>,
        windows: &[(u32, WindowId)],
        fullscreen_owner: Option<u32>,
    ) {
        self.state
            .install_native_frame_test_scene(surfaces, windows, fullscreen_owner);
    }

    #[doc(hidden)]
    pub fn install_native_frame_test_scene_with_server_decorations(
        &mut self,
        surfaces: Vec<RenderableSurface>,
        windows: &[(u32, WindowId)],
        fullscreen_owner: Option<u32>,
    ) {
        self.state
            .install_native_frame_test_scene_with_server_decorations(
                surfaces,
                windows,
                fullscreen_owner,
            );
    }

    #[doc(hidden)]
    pub fn install_native_frame_test_effect(
        &mut self,
        surface_id: u32,
        anchor: crate::compositor::EffectAnchor,
        program: crate::effects::EffectProgramId,
        region: crate::effects::EffectRegion,
    ) -> bool {
        self.state
            .set_internal_surface_effect(surface_id, anchor, program, region)
    }

    #[doc(hidden)]
    pub fn start_test_presentation_transition(
        &mut self,
        root_surface_id: u32,
        start: PresentationRect,
        target: PresentationRect,
        at: AnimationTime,
    ) {
        self.state
            .start_test_presentation_transition(root_surface_id, start, target, at);
    }

    #[doc(hidden)]
    pub fn publish_test_presentation_at(&mut self, frame_id: u64, at: AnimationTime) {
        let (surfaces, _) = self.native_frame_renderable_surfaces_with_metrics();
        let targets = self.native_frame_presentation_targets(surfaces.as_ref());
        let presentation = self.presentation_scene_sample_for_targets_at(at, &targets);
        let snapshot = PresentationFrameSnapshot::from_sample_with_presented_windows(
            &presentation,
            self.presented_window_geometries_for_targets(&presentation, &targets),
        );
        let lifecycle_sample = self.lifecycle_scene_sample_at(at);
        let evidence = crate::window_lifecycle_animation::LifecycleRenderEvidence::from_consumed(
            lifecycle_sample.samples.iter().map(|lamp| {
                crate::window_lifecycle_animation::LifecycleRenderEvidenceEntry {
                    window_id: lamp.window_id,
                    root_surface_id: lamp.root_surface_id,
                    presentation_identity: lamp.presentation_identity,
                    payload_id: lamp.payload_id,
                }
            }),
        );
        let lifecycle =
            crate::window_lifecycle_animation::LifecycleFrameSnapshot::qualified_from_sample(
                &lifecycle_sample,
                &evidence,
            );
        self.publish_presented_frame(PresentedFramePublication {
            frame_id,
            presentation: &snapshot,
            lifecycle: &lifecycle,
            lifecycle_scene: super::PresentedLifecycleScene::Initial,
            canonical_scene: None,
            window_exits: &[],
        });
    }

    pub fn presentation_scene_sample_at(&self, at: AnimationTime) -> PresentationSceneSample {
        self.state.presentation_scene_sample_at(at)
    }

    pub fn presentation_scene_sample_for_targets_at(
        &self,
        at: AnimationTime,
        targets: &NativeFramePresentationTargets,
    ) -> PresentationSceneSample {
        self.state
            .presentation_scene_sample_for_targets_at(at, targets)
    }

    pub fn presentation_scene_sample_for_targets_at_with_source(
        &self,
        at: AnimationTime,
        source: crate::presentation_animation::PresentationSampleTimeSource,
        targets: &NativeFramePresentationTargets,
    ) -> PresentationSceneSample {
        self.state
            .presentation_scene_sample_for_targets_at_with_source(at, source, targets)
    }

    pub fn presentation_scene_node_id_for_root(&self, root_surface_id: u32) -> Option<SceneNodeId> {
        self.state
            .presentation_scene_node_id_for_root(root_surface_id)
    }

    pub fn resize_morph_samples(
        &self,
        sample: &PresentationSceneSample,
    ) -> Vec<super::ResizeMorphSample> {
        self.state.resize_morph_samples(sample)
    }

    pub fn apply_presentation_to_native_frame_surfaces<'a>(
        &self,
        surfaces: Cow<'a, [RenderableSurface]>,
        presentation_owner_root_surface_ids: &[u32],
        sample: &PresentationSceneSample,
    ) -> Cow<'a, [RenderableSurface]> {
        self.state.apply_presentation_to_native_frame_surfaces(
            surfaces,
            presentation_owner_root_surface_ids,
            sample,
        )
    }

    #[doc(hidden)]
    pub fn native_scene_root_stack_key(
        &self,
        root_surface_id: u32,
        original_position: usize,
    ) -> (u8, u8, u64, usize) {
        self.state
            .renderable_root_stack_key(root_surface_id, original_position)
    }

    pub fn presentation_animation_has_unsettled_visible_at(&self, at: AnimationTime) -> bool {
        self.state
            .presentation_animation_has_unsettled_visible_at(at)
    }

    pub fn presentation_animation_has_pending_visible(&self) -> bool {
        self.state.presentation_animation_has_pending_visible()
    }

    pub fn presentation_animation_metrics(&self) -> PresentationAnimationMetrics {
        self.state.presentation_animation_metrics()
    }

    pub fn presentation_geometry_signature(&self, sample: &PresentationSceneSample) -> u64 {
        self.state.presentation_geometry_signature(sample)
    }

    pub fn presentation_visual_signature(&self, sample: &PresentationSceneSample) -> u64 {
        sample.presentation_visual_signature()
    }

    #[doc(hidden)]
    pub fn set_window_canonical_opacity(
        &mut self,
        window_id: WindowId,
        opacity: crate::presentation_animation::PresentationOpacity,
        curve: Option<crate::presentation_animation::AnimationCurve>,
    ) -> Result<(), crate::presentation_animation::PresentationTransactionError> {
        self.state
            .set_window_canonical_opacity(window_id, opacity, curve)
    }

    pub fn presented_presentation_opacity(
        &self,
        root_surface_id: u32,
    ) -> crate::presentation_animation::PresentationOpacity {
        self.state.presented_presentation_opacity(root_surface_id)
    }

    pub fn presented_presentation_transform(
        &self,
        root_surface_id: u32,
    ) -> Option<PresentationGroupTransform> {
        self.state.presented_presentation_transform(root_surface_id)
    }

    pub fn presented_window_geometry(
        &self,
        root_surface_id: u32,
    ) -> Option<PresentedWindowGeometry> {
        self.state.presented_window_geometry(root_surface_id)
    }

    pub fn current_presentation_rect_for_root(
        &self,
        root_surface_id: u32,
    ) -> Option<PresentationRect> {
        self.state
            .current_presentation_rect_for_root(root_surface_id)
    }

    pub fn presented_window_geometries_for_targets(
        &self,
        presentation: &PresentationSceneSample,
        targets: &NativeFramePresentationTargets,
    ) -> Vec<PresentedWindowGeometry> {
        self.state
            .presented_window_geometries_for_targets(presentation, targets)
    }

    pub fn presented_presentation_frame_id(&self) -> u64 {
        self.state.presented_presentation_frame_id()
    }

    #[doc(hidden)]
    pub fn presented_presentation_snapshot_for_test(&self) -> Option<&PresentationFrameSnapshot> {
        self.state.presented_presentation.as_ref()
    }

    #[cfg(test)]
    pub fn publish_presented_presentation(
        &mut self,
        frame_id: u64,
        presentation: &PresentationFrameSnapshot,
    ) {
        self.state
            .publish_presented_presentation(frame_id, presentation);
    }

    pub fn publish_presented_window_geometry(
        &mut self,
        frame_id: u64,
        geometry: PresentedWindowGeometry,
    ) {
        self.state
            .publish_presented_window_geometry(frame_id, geometry);
    }

    pub fn cancel_presentation_for_root(&mut self, root_surface_id: u32) {
        self.state.cancel_presentation_for_root(root_surface_id);
    }

    /// Rounded-corner masks for the current scene's toplevel windows.
    pub fn window_corner_masks(
        &self,
        surfaces: &[RenderableSurface],
    ) -> Vec<crate::window_corners::WindowCornerMask> {
        self.state.window_corner_masks(surfaces)
    }

    pub fn window_corner_radius(&self) -> f32 {
        self.state.window_corner_radius
    }

    /// Apply a new radius; returns the sanitized value actually in effect.
    pub fn set_window_corner_radius(&mut self, radius: f32) -> f32 {
        self.state.set_window_corner_radius(radius)
    }

    pub fn native_decoration_render_instances(
        &self,
        surfaces: &[RenderableSurface],
    ) -> Vec<DecorationRenderInstance> {
        self.state.native_decoration_render_instances(surfaces)
    }

    pub fn native_decoration_render_instances_for_scale(
        &self,
        surfaces: &[RenderableSurface],
        output_scale: f64,
    ) -> Vec<DecorationRenderInstance> {
        self.state
            .native_decoration_render_instances_for_scale(surfaces, output_scale)
    }

    pub fn lifecycle_decoration_render_instances(
        &self,
        sample: &crate::window_lifecycle_animation::LifecycleSceneSample,
        surfaces: &[RenderableSurface],
    ) -> Vec<DecorationRenderInstance> {
        self.state
            .lifecycle_decoration_render_instances(sample, surfaces)
    }

    pub fn external_overlay_surface_ids(
        &self,
        lifecycle: &crate::window_lifecycle_animation::LifecycleSceneSample,
    ) -> Vec<u32> {
        self.state.external_overlay_surface_ids(lifecycle)
    }

    pub fn debug_surface_identity(&self, root_surface_id: u32) -> String {
        self.state.debug_surface_identity(root_surface_id)
    }

    fn staged_login_zoom_requested(&self)->bool {
        !self.greeter_mode && self.state.animation_control.enabled()
            && std::env::var_os("ASTREA_SESSION_HANDOFF").as_deref()==Some(std::ffi::OsStr::new("1"))
            && std::env::var_os("ASTREA_STAGED_HANDOFF").as_deref()==Some(std::ffi::OsStr::new("1"))
    }
    pub fn prepare_login_zoom(&mut self) {
        if self.staged_login_zoom_requested() {
            self.state.login_reveal.prepare_zoom();
            self.state.advance_render_generation(RenderGenerationCause::EffectBinding);
        }
    }
    pub fn arm_login_reveal(&mut self){
        if self.staged_login_zoom_requested() {
            self.state.login_reveal.arm_zoom(Instant::now());
            self.state.advance_render_generation(RenderGenerationCause::EffectBinding);
        } else if !self.greeter_mode
            && std::env::var_os("ASTREA_SESSION_HANDOFF").as_deref()==Some(std::ffi::OsStr::new("1"))
            && std::env::var_os("ASTREA_STAGED_HANDOFF").as_deref()!=Some(std::ffi::OsStr::new("1")) {
            self.state.login_reveal.arm(Instant::now());
            self.state.advance_render_generation(RenderGenerationCause::EffectBinding);
        }
    }
    pub fn login_wallpaper_zoom(&self)->f32 {
        if self.state.session_lock.hides_content() || self.state.session_lock.scenery.active() {
            self.state.session_lock.scenery.zoom()
        } else { self.state.login_reveal.zoom() }
    }
    pub fn login_reveal_active(&self)->bool{
        self.state.login_reveal.active()&&!self.state.session_lock.hides_content()
    }
    pub fn lock_scenery_active(&self) -> bool { self.state.session_lock.scenery.active() }
    /// Never mix the old desktop into a locked frame. Only the current,
    /// already-authorized scene can participate in the transition.
    pub fn lock_scenery_group_opacity(&self, root: u32) -> Option<f64> {
        if !self.lock_scenery_active() { return None; }
        if self.state.session_lock.hides_content() {
            if !self.state.is_session_lock_surface(root) { return None; }
        } else if self.state.layer_surfaces.get(&root).is_some_and(|role|
            role.committed.layer == super::layer_shell::Layer::Background) {
            return None;
        }
        Some(self.state.session_lock.scenery.opacity())
    }
    pub fn login_reveal_deadline(&self)->Option<Instant>{
        self.state.login_reveal.deadline().into_iter()
            .chain(self.state.session_lock.scenery.deadline()).min()
    }
    pub fn service_login_reveal(&mut self,now:Instant)->bool{
        let blocked=self.state.session_lock.hides_content()
            ||self.state.workspace_overview_on_presenting_output()
            ||self.state.special_workspace_dim_active();
        let lock_changed = self.state.session_lock.scenery.service_presented(now,
            self.state.animation_control.enabled(),self.state.next_frame_batch_id);
        if self.state.login_reveal.service(now,blocked) || lock_changed {
            self.state.advance_render_generation(RenderGenerationCause::EffectBinding);
            true
        }else{false}
    }
    pub fn special_workspace_dim(
        &self,
        at: AnimationTime,
        surfaces: &[RenderableSurface],
        owner_roots: &[u32],
    ) -> crate::compositor::SpecialWorkspaceDim {
        // Reuse the native premultiplied-black full-output pass, not a
        // separate client surface. The reveal never replaces an active
        // special workspace dim or any security surface.
        let workspace=self.state.special_workspace_dim(at,surfaces,owner_roots);
        if self.login_reveal_active()&&self.state.login_reveal.alpha()>0.0&&!workspace.is_active(){
            super::SpecialWorkspaceDim::new(self.state.login_reveal.alpha(),None)
        }else{workspace}
    }

    pub fn active_workspace(&self) -> WorkspaceId {
        self.state.active_workspace()
    }

    /// The regular workspace an output currently shows.
    pub fn output_workspace(&self, output_id: OutputId) -> Option<WorkspaceId> {
        self.state.workspace_manager.output_workspace(output_id)
    }

    pub fn focused_output(&self) -> Option<OutputId> {
        self.state.workspace_manager.focused_output()
    }

    pub fn workspace_presentation_active(&self) -> bool {
        self.state.workspace_presentation.transition().is_some()
            || self.state.special_workspace_presentation_active()
    }

    pub fn sliding_wallpaper_roots(&self) -> Vec<u32> {
        self.state.sliding_wallpaper_roots()
    }

    pub fn special_workspace_slide_translation(&self, presence: f64) -> (f64, f64) {
        self.state.special_workspace_slide_translation(presence)
    }

    pub fn special_workspace_slide_is_opaque(&self) -> bool {
        self.state.special_workspace_slide_is_opaque()
    }

    pub fn retire_special_workspace_presentation_if_rendered(
        &mut self,
        sample: &crate::compositor::SpecialWorkspacePresentationSample,
    ) -> bool {
        self.state
            .retire_special_workspace_presentation_if_rendered(sample)
    }

    pub fn retire_workspace_presentation_if_rendered(
        &mut self,
        sample: &crate::compositor::WorkspacePresentationSample,
    ) -> bool {
        let retired = self.state.retire_workspace_presentation_if_rendered(sample);
        if retired && crate::pointer_debug::cursor_responsiveness_trace_enabled() {
            let participants = sample
                .participants
                .iter()
                .map(|participant| participant.workspace)
                .collect::<Vec<_>>();
            eprintln!(
                "workspace_slide_retired transition_id={} position={:.6} velocity={:.6} target_position={:.6} target_workspace={:?} participants={participants:?}",
                sample.transition_id.get(),
                sample.position,
                sample.velocity,
                sample.target_position,
                sample.target_workspace,
            );
        }
        retired
    }

    pub fn workspace_frame_presentation_scene_at(
        &self,
        sampled_at: AnimationTime,
    ) -> Option<crate::compositor::WorkspaceFramePresentationScene> {
        self.state.workspace_frame_presentation_scene_at(sampled_at)
    }

    pub fn activate_workspace(&mut self, workspace: WorkspaceId) -> WorkspaceSwitchOutcome {
        self.state.activate_workspace(workspace)
    }

    pub fn switch_workspace_leaving_special(&mut self, workspace: WorkspaceId) -> bool {
        self.state.switch_workspace_leaving_special(workspace)
    }

    pub fn set_test_window_workspace(
        &mut self,
        window_id: crate::compositor::WindowId,
        workspace: WorkspaceId,
    ) -> bool {
        if !self.state.workspace_manager.contains(workspace) {
            return false;
        }
        let Some(window) = self.state.window_mut(window_id) else {
            return false;
        };
        window.management = Some(crate::wm::WindowManagementState::new(
            crate::wm::WorkspaceLocation::Regular(workspace),
        ));
        self.state.rebuild_active_scene_view();
        true
    }

    pub fn move_focused_window_to_workspace(&mut self, workspace: WorkspaceId) -> bool {
        self.state.move_focused_window_to_workspace(workspace)
    }

    pub fn toggle_special_workspace(
        &mut self,
        id: SpecialWorkspaceId,
    ) -> SpecialWorkspaceToggleOutcome {
        self.state.toggle_special_workspace(id)
    }

    pub fn visible_special_workspace(&self) -> Option<SpecialWorkspaceId> {
        self.state.workspace_manager.visible_special_workspace()
    }

    pub fn multiple_special_workspaces(&self) -> bool {
        self.state
            .animation_control
            .configuration()
            .multiple_special_workspaces
    }

    /// The special the toggle shortcut acts on.
    pub fn special_workspace_toggle_target(&self) -> SpecialWorkspaceId {
        match self.visible_special_workspace() {
            Some(visible) => visible,
            None if self.multiple_special_workspaces() => {
                self.state.workspace_manager.last_special_workspace()
            }
            None => SpecialWorkspaceId::DEFAULT,
        }
    }

    pub fn move_focused_window_to_special_workspace(&mut self, id: SpecialWorkspaceId) -> bool {
        self.state.move_focused_window_to_special_workspace(id)
    }

    pub fn move_focused_window_to_or_from_special_workspace(
        &mut self,
        id: SpecialWorkspaceId,
    ) -> bool {
        self.state
            .move_focused_window_to_or_from_special_workspace(id)
    }

    /// Toggles the focused monitor's workspace overview or App Exposé.
    pub fn toggle_workspace_overview(&mut self, application: bool) -> bool {
        let changed = self.state.toggle_workspace_overview(application);
        let _ = self.flush_wayland_clients();
        changed
    }

    pub fn hot_corner_actions_allowed(&self) -> bool {
        self.state.pointer_allows_desktop_action() && !self.workspace_overview_active()
    }

    pub fn workspace_overview_active(&self) -> bool {
        self.state.workspace_overview_active()
    }

    pub fn workspace_overview_owns_input(&self) -> bool {
        self.state.workspace_overview_owns_input()
    }

    pub fn workspace_overview_on_presenting_output(&self) -> bool {
        self.state.workspace_overview_on_presenting_output()
    }

    pub fn project_workspace_overview(
        &self,
        presentation: &mut PresentationSceneSample,
        targets: &NativeFramePresentationTargets,
        at: AnimationTime,
    ) {
        self.state
            .project_workspace_overview(presentation, targets, at);
    }

    /// Advances the overview animation; true while it needs repaints.
    pub fn tick_workspace_overview(&mut self) -> bool {
        if self.state.workspace_overview.is_none() {
            return false;
        }
        let animating = self.state.tick_workspace_overview();
        let _ = self.flush_wayland_clients();
        animating
    }

    /// Show Desktop: slides the active workspace's windows to the screen
    /// edges, or back when they are already there.
    pub fn toggle_desktop_reveal(&mut self) -> bool {
        let changed = self.state.toggle_desktop_reveal();
        if changed {
            self.publish_astrea_toplevel_updates();
            let _ = self.flush_wayland_clients();
        }
        changed
    }

    pub fn toggle_focused_window_layout(&mut self) -> bool {
        let changed = self.state.toggle_focused_window_layout();
        if changed {
            self.publish_astrea_toplevel_updates();
            let _ = self.flush_wayland_clients();
        }
        changed
    }

    pub fn mark_render_damage_presented(&mut self) {
        self.state.mark_render_damage_presented();
    }

    #[doc(hidden)]
    pub fn capture_surface_damage_presentation(&self) -> SurfaceDamagePresentation {
        self.state.capture_surface_damage_presentation()
    }

    #[doc(hidden)]
    pub fn capture_surface_damage_presentation_for_surface(
        &self,
        surface_id: u32,
    ) -> SurfaceDamagePresentation {
        self.state
            .capture_surface_damage_presentation_for_surface(surface_id)
    }

    #[doc(hidden)]
    pub fn capture_surface_damage_presentation_for_surface_ids(
        &self,
        surface_ids: impl IntoIterator<Item = u32>,
    ) -> SurfaceDamagePresentation {
        self.state
            .capture_surface_damage_presentation_for_surface_ids(surface_ids)
    }

    #[doc(hidden)]
    pub fn capture_surface_damage_presentation_for_surface_ids_and_commit(
        &self,
        surface_ids: impl IntoIterator<Item = u32>,
        exact_surface_commit: Option<(u32, SurfaceCommitSequence)>,
    ) -> SurfaceDamagePresentation {
        self.state
            .capture_surface_damage_presentation_for_surface_ids_and_commit(
                surface_ids,
                exact_surface_commit,
            )
    }

    #[doc(hidden)]
    pub fn capture_surface_damage_presentation_for_surface_commit(
        &self,
        surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
    ) -> SurfaceDamagePresentation {
        self.state
            .capture_surface_damage_presentation_for_surface_commit(surface_id, commit_sequence)
    }

    #[doc(hidden)]
    pub fn set_frame_batch_surface_damage(
        &mut self,
        batch_id: CompositorFrameBatchId,
        surface_damage: SurfaceDamagePresentation,
    ) {
        self.state
            .set_frame_batch_surface_damage(batch_id, surface_damage);
    }

    #[doc(hidden)]
    pub fn set_prepared_frame_surface_damage(&mut self, surface_damage: SurfaceDamagePresentation) {
        let batch_id = self
            .state
            .legacy_prepared_frame_batch
            .expect("no prepared compositor frame batch for surface damage ownership");
        self.state
            .set_frame_batch_surface_damage(batch_id, surface_damage);
    }

    #[doc(hidden)]
    pub fn commit_surface_damage_presented(&mut self, token: SurfaceDamagePresentation) {
        self.state.commit_surface_damage_presented(token);
    }

    #[doc(hidden)]
    pub fn commit_surface_damage_no_visual_change(&mut self, token: SurfaceDamagePresentation) {
        self.state.commit_surface_damage_no_visual_change(token);
    }

    pub fn note_client_cursor_surface_sample(&self, hardware: bool) {
        self.state.note_client_cursor_surface_sample(hardware);
    }

    pub fn client_cursor_render_state(&self) -> Option<ClientCursorRenderState<'_>> {
        self.state.client_cursor_render_state()
    }

    pub fn presentation_commit_key_for_surface_commit(
        &self,
        surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
    ) -> Option<SurfacePresentationCommitKey> {
        self.state
            .presentation_commit_key_for_surface_commit(surface_id, commit_sequence)
    }

    pub fn presentation_commit_key_for_surface_commit_with_generation(
        &self,
        surface_id: u32,
        presentation_generation: u64,
        commit_sequence: SurfaceCommitSequence,
    ) -> Option<SurfacePresentationCommitKey> {
        self.state
            .presentation_commit_key_for_surface_commit_with_generation(
                surface_id,
                presentation_generation,
                commit_sequence,
            )
    }

    pub fn presentation_commit_key_for_renderable_surface(
        &self,
        surface: &RenderableSurface,
    ) -> Option<SurfacePresentationCommitKey> {
        self.state
            .presentation_commit_key_for_renderable_surface(surface)
    }

    pub fn cursor_presentation(&self) -> super::CursorPresentation<'_> {
        self.state.cursor_presentation()
    }

    pub fn client_cursor_surface_active(&self) -> bool {
        self.state.client_cursor_surface_active()
    }

    pub fn client_cursor_suppresses_shake(&self) -> bool {
        self.state.client_cursor_suppresses_shake()
    }

    pub fn cursor_magnifier_active(&self) -> bool {
        self.state.cursor_magnifier_active()
    }

    /// Hands cursor presentation to the shake magnifier (or back).
    pub fn set_cursor_magnifier_active(&mut self, active: bool) {
        self.state.set_cursor_magnifier_active(active);
    }

    pub fn interaction_cursor_override_active(&self) -> bool {
        self.state.interaction_cursor_override_active()
    }

    /// Whether a live Wayland pointer-driven drag owns cursor presentation.
    pub fn wayland_pointer_dnd_cursor_active(&self) -> bool {
        self.state.wayland_pointer_dnd_session_active()
    }

    /// `wp_cursor_shape` value for the live Wayland drag (its action).
    pub fn wayland_pointer_dnd_cursor_shape(&self) -> u32 {
        self.state.wayland_pointer_dnd_cursor_shape()
    }

    pub fn compositor_cursor_shape(&self) -> crate::cursor_theme::CompositorCursorShape {
        self.state.compositor_cursor_shape()
    }

    pub fn client_cursor_request_active(&self) -> bool {
        self.state
            .focused_client_cursor
            .as_ref()
            .is_some_and(|choice| !choice.is_hidden())
    }

    pub fn client_cursor_explicitly_hidden(&self) -> bool {
        self.state.client_cursor_explicitly_hidden()
    }

    pub fn client_cursor_shape(&self) -> Option<u32> {
        self.state.client_cursor_shape()
    }

    pub fn cursor_visibility_requested(&self) -> bool {
        self.state.cursor_visibility.visible
    }

    pub fn cursor_reveal_authority(&self) -> Option<CursorRevealAuthority> {
        crate::pointer_debug::cursor_presentation_trace_enabled()
            .then_some(self.state.pointer_constraint_reveal_authority())
            .flatten()
    }

    pub fn complete_cursor_reveal_trace_if(&mut self, completed: CursorRevealAuthority) {
        if !crate::pointer_debug::cursor_presentation_trace_enabled() {
            return;
        }
        self.state
            .complete_pointer_constraint_reveal_trace_if(completed);
    }

    /// Geometry proof only: callers must separately authorize motion and
    /// invalidate that authorization before any semantic state mutation.
    pub fn semantic_motion_region(&self) -> Option<super::SemanticMotionRegion> {
        self.state.semantic_motion_region()
    }

    pub fn last_pointer_position(&self) -> (f64, f64) {
        (self.state.last_pointer_x, self.state.last_pointer_y)
    }

    pub fn pointer_focus_surface_id(&self) -> Option<u32> {
        self.state
            .pointer_surface
            .as_ref()
            .map(compositor_surface_id)
    }

    pub fn pointer_constraint_transition_snapshot(
        &self,
        constraint_id: u64,
    ) -> Option<PointerConstraintTransitionSnapshot> {
        self.state
            .pointer_constraint_transition_snapshot(constraint_id)
    }

    pub fn render_generation(&self) -> u64 {
        self.state.render_generation
    }

    pub fn cursor_generation(&self) -> u64 {
        self.state.cursor_generation
    }

    pub fn scene_render_generation(&self) -> u64 {
        self.state.scene_render_generation
    }

    #[doc(hidden)]
    pub fn frame_visibility_epoch(&self) -> u64 {
        self.state.frame_visibility_epoch
    }

    pub fn resolved_effect_scene(&self) -> ResolvedEffectScene {
        self.state.resolved_effect_scene()
    }

    pub fn blur_policy_snapshot(&self) -> crate::blur_policy::BlurPolicySnapshot {
        self.state.blur_policy_snapshot()
    }

    pub fn reload_blur_policy(&mut self) -> Result<crate::blur_policy::BlurPolicySnapshot, String> {
        self.state.reload_blur_policy_from_disk()
    }

    pub fn resolved_effect_scene_for_presentation(
        &self,
        presentation: &PresentationSceneSample,
        fullscreen_plan: &FullscreenCompositionPlan,
    ) -> ResolvedEffectScene {
        self.state
            .resolved_effect_scene_with_presentation(presentation, fullscreen_plan)
    }

    #[doc(hidden)]
    pub fn resolved_effect_scene_for_presentation_with_lifecycle(
        &self,
        presentation: &PresentationSceneSample,
        fullscreen_plan: &FullscreenCompositionPlan,
        lifecycle: &crate::window_lifecycle_animation::LifecycleSceneSample,
    ) -> ResolvedEffectScene {
        self.state
            .resolved_effect_scene_with_presentation_and_lifecycle(
                presentation,
                fullscreen_plan,
                lifecycle,
            )
    }

    #[doc(hidden)]
    pub fn resolved_effect_scene_for_workspace_frame_with_lifecycle(
        &self,
        frame_source: &crate::compositor::FrameEffectSceneInput<'_>,
        presentation: &PresentationSceneSample,
        fullscreen_plan: &FullscreenCompositionPlan,
        lifecycle: &crate::window_lifecycle_animation::LifecycleSceneSample,
    ) -> ResolvedEffectScene {
        self.state.resolved_effect_scene_with_frame_presentation(
            frame_source,
            presentation,
            fullscreen_plan,
            lifecycle,
        )
    }

    pub fn effect_frame_demand_snapshot(&self) -> EffectFrameDemandSnapshot {
        self.state.effect_frame_demand_snapshot()
    }

    pub fn render_generation_cause(&self) -> RenderGenerationCause {
        self.state.render_generation_cause()
    }

    pub fn usable_output_geometry(&self) -> OutputRect {
        self.state.usable_output_geometry()
    }

    pub const fn resize_flow_metrics(&self) -> ResizeFlowMetrics {
        self.state.resize_flow_metrics
    }

    pub const fn subsurface_transaction_metrics(&self) -> SubsurfaceTransactionMetrics {
        self.state.surface_transactions.metrics()
    }

    pub const fn surface_pacing_metrics(&self) -> SurfacePacingMetrics {
        self.state.surface_pacing_metrics
    }

    /// The Paper root for the current output; retain its geometry and its
    /// committed buffer as the fallback for the optional animated backend.
    pub fn paper_wallpaper_surface_id(&self) -> Option<u32> {
        let output = self.presenting_output_id();
        if let Some((cached_output, surface)) = self.state.paper_wallpaper_cache.get()
            && cached_output == output
        {
            return surface;
        }
        let surface = self
            .state
            .layer_surfaces
            .iter()
            .filter(|(_, role)| {
                role.mapped
                    && role.namespace == "astrea-paper-wallpaper"
                    && role.committed.layer == super::layer_shell::Layer::Background
                    && (role.output.is_none() || role.output == output)
            })
            .map(|(id, _)| *id)
            .min();
        self.state
            .paper_wallpaper_cache
            .set(Some((output, surface)));
        surface
    }

    /// Desktop-only pointer interaction target. Never forwards clicks made
    /// on application windows, panels, or compositor overlays.
    pub fn wallpaper_pointer_target(&self) -> Option<OutputId> {
        if self.state.session_lock.hides_content() || self.workspace_overview_owns_input() {
            return None;
        }
        let surface = self.pointer_focus_surface_id()?;
        let role = self.state.layer_surfaces.get(&surface)?;
        if !role.mapped
            || role.namespace != "astrea-paper-wallpaper"
            || role.committed.layer != super::layer_shell::Layer::Background
        {
            return None;
        }
        role.output.or_else(|| self.native_output_id())
    }

    /// The lock fallback is compositor-owned static art, never desktop surfaces.
    /// Called only by the native local shortcut path after persisting intent.
    pub fn lock_agent_authority(&self) -> crate::lock_intent::LockAgentAuthority {
        self.state.session_lock.agent_authority.clone()
    }

    pub fn begin_local_session_lock(&mut self) -> bool {
        !self.greeter_mode && self.state.begin_local_session_lock()
    }

    pub fn session_content_hidden(&self) -> bool {
        self.state.session_lock.hides_content()
    }

    #[cfg(feature = "wallpaper-runtime")]
    pub fn lock_surface_shows_backdrop(&self, output: OutputId) -> bool {
        self.state.session_lock.confirmed()
            && self.state.layer_surfaces.iter().any(|(&id, role)| {
                role.resource.is_session_lock()
                    && role.output == Some(output)
                    && role.mapped
                    && self.state.renderable_surface(id).is_some_and(|surface| {
                        surface.effective_alpha_capability()
                            != crate::blur_policy::SurfaceAlphaCapability::Opaque
                            && !matches!(
                                surface.opaque_region_ref(),
                                crate::compositor::SurfaceOpaqueRegion::Full
                            )
                    })
            })
    }

    pub fn fullscreen_unlock_uses_lock_backdrop(&self) -> bool {
        self.state.fullscreen_unlock_uses_lock_backdrop()
    }

    pub fn wallpaper_fullscreen_dominant(&self) -> bool {
        self.state.session_lock.hides_content() || self.state.wallpaper_fullscreen_dominant()
    }

    pub fn fullscreen_render_plan_metrics(&self) -> FullscreenRenderPlanMetrics {
        self.state.fullscreen_render_plan_metrics()
    }

    pub fn fullscreen_scheduler_observation(
        &self,
    ) -> (FullscreenRenderPlanMetrics, Option<(u32, u64)>) {
        self.state.fullscreen_scheduler_observation()
    }

    pub fn vrr_owner_generation(&self, output: OutputId) -> (u64,u64) {
        (output.get(),self.vrr_owner_epoch(output).load(std::sync::atomic::Ordering::Acquire))
    }

    pub fn vrr_owner_epoch(&self, output: OutputId) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        self.state.vrr_owner_epoch_for_output(output)
    }

    pub fn app_vrr_rules(&self) -> &crate::display_vrr::AppVrrRules {
        &self.state.app_vrr_rules
    }

    pub fn set_app_vrr_rules(&mut self, rules: crate::display_vrr::AppVrrRules) {
        if self.state.app_vrr_rules != rules {
            self.state.app_vrr_rules = rules;
            self.note_output_presentation_policy_change();
        }
    }

    pub fn vrr_scene_policy(
        &self, policy: VrrPolicy, metrics: FullscreenRenderPlanMetrics,
    ) -> (VrrPolicy, Option<u32>) {
        if policy == VrrPolicy::Off {
            return (policy, None);
        }
        let (root, blocked) = self.state.vrr_scene_root(metrics);
        (if blocked { VrrPolicy::Off } else { policy }, root)
    }

    pub fn vrr_scheduler_observation(
        &self, policy: VrrPolicy,
    ) -> (FullscreenRenderPlanMetrics, VrrPolicy, Option<u32>, Option<(u32, u64)>) {
        let metrics = self.state.fullscreen_render_plan_metrics();
        let (policy, root) = self.vrr_scene_policy(policy, metrics);
        (metrics, policy, root, root.and_then(|root| self.state.vrr_owner_content(root)))
    }

    pub fn fullscreen_cadence_owner_content(&self) -> Option<(u32, u64)> {
        self.state.fullscreen_cadence_owner_content()
    }

    pub fn fullscreen_plan_diagnostic(&self) -> String {
        self.state.fullscreen_plan_diagnostic()
    }

    pub fn direct_scanout_solitary_fullscreen(&self, root_surface_id: u32) -> bool {
        let metrics = self.state.fullscreen_render_plan_metrics();
        metrics.fullscreen_composition_active
            && metrics.owner_root_surface_id == Some(root_surface_id)
            && metrics.solitary_tree_active
    }

    /// Validate a positive same-cycle decision before reusing it. Callers
    /// must exclude intervening scene-mutating service or reanalyze instead.
    pub fn direct_scanout_candidate_still_current(
        &self,
        candidate: &DirectScanoutSceneCandidate,
        observed_render_generation: u64,
    ) -> bool {
        self.state
            .direct_scanout_candidate_still_current(candidate, observed_render_generation)
    }

    /// Metadata-only preparation for a solitary fullscreen candidate.
    /// The existing scene decision and normal publication remain authoritative.
    pub fn pending_direct_preparation(
        &self,
        root: u32,
        now: std::time::Instant,
    ) -> Option<crate::compositor::PendingDirectPreparation<'_>> {
        if !self.direct_scanout_solitary_fullscreen(root) {
            return None;
        }
        self.state.pending_direct_preparation(root, now)
    }

    pub fn direct_scanout_scene_candidate(
        &self,
    ) -> Result<DirectScanoutSceneCandidate, DirectScanoutSceneRejection> {
        self.state.direct_scanout_scene_candidate()
    }

    pub fn activate_surface_scanout_hint(&mut self, surface_id: u32) {
        if self.state.activate_surface_scanout_hint(surface_id) {
            let _ = self.flush_wire_clients();
        }
    }

    pub fn surface_buffer_allocated_for_scanout(&self, surface_id: u32, buffer_id: u64) -> bool {
        self.state
            .surface_buffer_allocated_for_scanout(surface_id, buffer_id)
    }

    pub fn clear_surface_scanout_hint(&mut self, surface_id: u32) {
        if self.state.clear_surface_scanout_hint(surface_id) {
            let _ = self.flush_wire_clients();
        }
    }

    pub fn reconcile_surface_scanout_candidate(&mut self, surface_id: Option<u32>) {
        if self.state.reconcile_surface_scanout_candidate(surface_id) {
            let _ = self.flush_wire_clients();
        }
    }

    pub fn reconcile_surface_scanout_candidate_with_retention(
        &mut self,
        surface_id: Option<u32>,
        retention_surface_id: Option<u32>,
    ) {
        if self
            .state
            .reconcile_surface_scanout_candidate_with_retention(surface_id, retention_surface_id)
        {
            let _ = self.flush_wire_clients();
        }
    }

    pub fn dmabuf_feedback_doctor_state(
        &self,
        source_surface_id: Option<u32>,
        source_fourcc: Option<u32>,
    ) -> DmabufFeedbackDoctorState {
        self.state
            .dmabuf_feedback_doctor_state(source_surface_id, source_fourcc)
    }

    pub fn direct_scanout_scene_blockers(&self) -> DirectScanoutSceneBlockers {
        self.state.direct_scanout_scene_blockers()
    }

    pub fn direct_scanout_scene_analysis(&self) -> DirectScanoutSceneAnalysis {
        self.state.direct_scanout_scene_analysis()
    }

    pub fn direct_scanout_probe_scene_analysis(&self) -> DirectScanoutSceneAnalysis {
        self.state.direct_scanout_probe_scene_analysis()
    }

    /// Scene analysis for the per-cycle presentation decision; see
    /// `CompositorState::direct_scanout_scene_decision`.
    pub fn direct_scanout_scene_decision(
        &self,
        include_scaled_probe_candidate: bool,
    ) -> DirectScanoutSceneAnalysis {
        self.state
            .direct_scanout_scene_decision(include_scaled_probe_candidate)
    }

    /// The window, if any, whose client buffer can be scanned out on a hardware
    /// overlay plane for the current scene, or the first reason it cannot.
    pub fn overlay_promotion_scene_decision(
        &self,
    ) -> Result<
        crate::compositor::OverlayPromotionCandidate,
        crate::compositor::OverlayPromotionRejection,
    > {
        self.state.overlay_promotion_scene_decision()
    }

    pub fn overlay_promotion_scene_candidates(
        &self,
        limit: usize,
    ) -> Result<Vec<crate::compositor::OverlayPromotionCandidate>, crate::compositor::OverlayPromotionRejection> {
        self.state.overlay_promotion_scene_candidates(limit)
    }

    pub fn direct_scanout_layer_shell_doctor_details(
        &self,
        visible_content: &[PresentationCoverageContent],
    ) -> (Vec<String>, bool) {
        const MAX_VISIBLE_CONTENT: usize = 32;
        let details = visible_content
            .iter()
            .take(MAX_VISIBLE_CONTENT)
            .map(|content| match content.kind {
                PresentationCoverageContentKind::LayerShell => self
                    .state
                    .direct_scanout_layer_shell_doctor_detail(content.root_surface_id)
                    .unwrap_or_else(|| {
                        format!(
                            "{{root:{} kind:layer_shell state:unavailable}}",
                            content.root_surface_id
                        )
                    }),
                PresentationCoverageContentKind::Application => {
                    format!("{{root:{} kind:application}}", content.root_surface_id)
                }
                PresentationCoverageContentKind::Popup => {
                    format!("{{root:{} kind:popup}}", content.root_surface_id)
                }
                PresentationCoverageContentKind::ServerSideDecoration => {
                    format!(
                        "{{root:{} kind:server_side_decoration}}",
                        content.root_surface_id
                    )
                }
            })
            .collect();
        (details, visible_content.len() > MAX_VISIBLE_CONTENT)
    }

    pub fn direct_scanout_effect_doctor_details(
        &self,
        analysis: &DirectScanoutSceneAnalysis,
    ) -> crate::compositor::DirectScanoutEffectDoctorDetails {
        self.state.direct_scanout_effect_doctor_details(analysis)
    }

    pub fn fullscreen_tree_presentation_metadata(&self) -> Option<SurfacePresentationMetadata> {
        self.state.fullscreen_tree_presentation_metadata()
    }

    /// Returns the immutable publication epoch for the currently published
    /// buffer. Bufferless and metadata-only commits do not advance it.
    pub fn surface_content_epoch(&self, surface_id: u32) -> Option<u64> {
        self.state
            .surface_content_epoch(surface_id)
            .map(|sequence| sequence.get())
    }

    pub fn has_pending_frame_callbacks(&self) -> bool {
        self.state.has_pending_frame_callbacks()
    }

    pub fn frame_callback_time_for_output(&mut self) -> FrameCallbackTime {
        FrameCallbackTime::new(self.state.frame_callback_time_ms())
    }

    pub fn complete_protocol_only_frame_tick(
        &mut self,
        output_time: FrameCallbackTime,
    ) -> ProtocolOnlyCompletion {
        let completion = self.state.complete_protocol_only_frame_tick(output_time);
        let _ = self.flush_wire_clients();
        completion
    }

    pub fn has_only_pending_surface_frame_callbacks(&self) -> bool {
        self.state.has_only_pending_surface_frame_callbacks()
    }

    pub fn has_pending_frame_prepare_work(&self) -> bool {
        self.state.has_pending_frame_prepare_work()
    }

    pub fn has_pending_xwayland_backend_commands(&self) -> bool {
        self.state.has_pending_xwayland_backend_commands()
    }

    pub fn has_pending_interactive_visual_work(&self) -> bool {
        self.state.has_pending_interactive_visual_work()
    }

    pub fn record_interactive_scheduler_decision(&mut self) {
        self.state.record_interactive_scheduler_decision();
    }

    pub fn has_pending_acquire_watch_changes(&self) -> bool {
        self.state.has_pending_acquire_watch_changes()
    }

    pub fn has_unowned_frame_work(&mut self) -> bool {
        self.state.has_unowned_frame_work()
    }

    pub fn set_dmabuf_feedback(
        &mut self,
        feedback: EglGlesDmabufFeedback,
        main_device: Option<u64>,
        main_device_path: Option<String>,
    ) -> bool {
        let changed = self
            .state
            .set_dmabuf_feedback(feedback, main_device, main_device_path);
        let _ = self.flush_wire_clients();
        changed
    }

    pub fn set_dmabuf_feedback_with_scanout_capabilities(
        &mut self,
        feedback: EglGlesDmabufFeedback,
        main_device: Option<u64>,
        main_device_path: Option<String>,
        scanout_capabilities: Option<DirectScanoutFeedbackCapabilities>,
    ) -> bool {
        let changed = self.state.set_dmabuf_feedback_with_scanout_capabilities(
            feedback,
            main_device,
            main_device_path,
            scanout_capabilities,
        );
        let _ = self.flush_wire_clients();
        changed
    }

    pub fn set_dmabuf_feedback_with_scanout_capabilities_and_target(
        &mut self,
        feedback: EglGlesDmabufFeedback,
        main_device: Option<u64>,
        main_device_path: Option<String>,
        scanout_capabilities: Option<DirectScanoutFeedbackCapabilities>,
        scanout_target_device_override: Option<u64>,
    ) -> bool {
        let changed = self
            .state
            .set_dmabuf_feedback_with_scanout_capabilities_and_target(
                feedback,
                main_device,
                main_device_path,
                scanout_capabilities,
                scanout_target_device_override,
            );
        let _ = self.flush_wire_clients();
        changed
    }

    pub fn set_dmabuf_feedback_with_scanout_capabilities_and_target_and_kms_preferred(
        &mut self,
        feedback: EglGlesDmabufFeedback,
        main_device: Option<u64>,
        main_device_path: Option<String>,
        scanout_capabilities: Option<DirectScanoutFeedbackCapabilities>,
        scanout_target_device_override: Option<u64>,
        dmabuf_kms_preferred_state: DmabufKmsPreferredState,
    ) -> bool {
        let changed = self
            .state
            .set_dmabuf_feedback_with_scanout_capabilities_and_target_and_kms_preferred(
                feedback,
                main_device,
                main_device_path,
                scanout_capabilities,
                scanout_target_device_override,
                dmabuf_kms_preferred_state,
            );
        let _ = self.flush_wire_clients();
        changed
    }

    /// Publish the connector's physical dimensions, independent of its pixel mode.
    pub fn set_output_physical_size_mm(&mut self, size_mm: Option<(u32, u32)>) -> bool {
        let changed = self.state.set_output_physical_size_mm(size_mm);
        let _ = self.flush_wire_clients();
        changed
    }

    pub fn set_output_size(&mut self, width: u32, height: u32) -> bool {
        let changed = self.state.set_output_size(width, height);
        let _ = self.flush_wire_clients();
        changed
    }

    pub fn set_output_scale_factor(&mut self, scale_factor: f64) -> bool {
        let changed = self.state.set_output_scale_factor(scale_factor);
        let _ = self.flush_wire_clients();
        changed
    }

    pub fn set_output_preferred_transform(&mut self, transform: wl_output::Transform) -> bool {
        let changed = self.state.set_output_preferred_transform(transform);
        let _ = self.flush_wire_clients();
        changed
    }

    /// Adds a logical output beside the native one at a logical layout position.
    /// Its size is the mode in physical pixels; the logical extent follows the scale.
    pub fn add_logical_output(
        &mut self,
        name: impl Into<String>,
        position: (i32, i32),
        size: (u32, u32),
        scale_factor: f64,
        refresh_hz: u32,
    ) -> Option<OutputId> {
        let name = name.into();
        let output = super::output::LogicalOutput {
            description: format!("Typhon output {name}"),
            name,
            position,
            size: super::output::OutputSize::new(size.0, size.1),
            scale: super::output::OutputScale::from_factor(scale_factor),
            refresh: OutputRefreshRate::from_hz(refresh_hz),
            physical_size_mm: (0, 0),
        };
        let output_id = self
            .state
            .add_logical_output(&self.display.handle(), output);
        let _ = self.flush_wire_clients();
        output_id
    }

    /// Withdraws a logical output: surfaces leave it and its global is removed.
    pub fn withdraw_logical_output(&mut self, output_id: OutputId) {
        self.state
            .withdraw_output(&self.display.handle(), output_id);
        let _ = self.flush_wire_clients();
    }

    pub fn set_logical_output_position(
        &mut self,
        output_id: OutputId,
        position: (i32, i32),
    ) -> bool {
        let changed = self.state.set_logical_output_position(output_id, position);
        let _ = self.flush_wire_clients();
        changed
    }

    /// Logical layout rectangle `(x, y, width, height)` of a live output.
    pub fn logical_output_rect(&self, output_id: OutputId) -> Option<(i32, i32, i32, i32)> {
        let output = self.state.logical_output(output_id)?;
        let (width, height) = output.logical_size();
        Some((output.position.0, output.position.1, width, height))
    }

    pub fn logical_output_refresh_millihz(&self, output_id: OutputId) -> Option<u32> {
        Some(
            self.state
                .logical_output(output_id)?
                .refresh
                .refresh_millihz(),
        )
    }

    /// Publish a physical mode update as one synchronous write-side boundary.
    /// Retain both state updates and their original protocol event ordering.
    pub fn set_output_mode(&mut self, width: u32, height: u32, refresh: OutputRefreshRate) -> bool {
        let size_changed = self.state.set_output_size(width, height);
        let refresh_changed = self.state.set_output_refresh_rate(refresh);
        let _ = self.flush_wire_clients();
        size_changed || refresh_changed
    }

    pub fn set_output_refresh_hz(&mut self, refresh_hz: u32) -> bool {
        self.set_output_refresh_rate(OutputRefreshRate::from_hz(refresh_hz))
    }

    pub fn set_output_refresh_rate(&mut self, output_refresh: OutputRefreshRate) -> bool {
        let changed = self.state.set_output_refresh_rate(output_refresh);
        let _ = self.flush_wire_clients();
        changed
    }

    pub fn set_presentation_clock(&mut self, clock: PresentationClock) {
        if self.state.presentation_clock != clock {
            self.state.presentation_clock = clock;
            self.state.invalidate_pending_commit_timing_targets();
        }
    }

    pub fn presentation_clock(&self) -> PresentationClock {
        self.state.presentation_clock
    }

    pub fn send_pointer_axis(&mut self, horizontal: f64, vertical: f64) {
        self.state.send_pointer_axis(horizontal, vertical);
        let _ = self.flush_wayland_clients();
    }

    pub fn send_pointer_gesture(&mut self, event: super::PointerGestureEvent) {
        self.state.send_pointer_gesture(event);
        let _ = self.flush_wayland_clients();
    }

    pub fn send_pointer_axis_frame(&mut self, frame: PointerAxisFrame) {
        self.state.send_pointer_axis_frame(frame);
        let _ = self.flush_wayland_clients();
    }

    pub fn take_pointer_constraint_backend_requests(
        &mut self,
    ) -> Vec<PointerConstraintBackendRequest> {
        self.state.take_pointer_constraint_backend_requests()
    }

    #[allow(dead_code)] // Used by the native-output binary; the library target omits that runtime.
    pub fn pointer_constraint_backend_request_count(&self) -> usize {
        self.state.pointer_constraint_backend_request_count()
    }

    #[doc(hidden)]
    pub fn take_pending_process_launches(
        &mut self,
        limit: usize,
    ) -> (Vec<PendingProcessLaunch>, bool) {
        self.state.take_pending_process_launches(limit)
    }

    /// Tells the shell whether it can leave the static wallpaper to Typhon.
    pub fn set_native_wallpaper_active(&mut self, active: bool) {
        if self.state.set_native_wallpaper_active(active) {
            // Nothing else in the cycle that noticed needs to reach a client.
            let _ = self.flush_wire_clients();
        }
    }

    pub fn has_pending_process_launches(&self) -> bool {
        self.state.has_pending_process_launches()
    }

    pub fn pointer_constraint_backend_activated(&mut self, id: PointerConstraintBackendId) {
        let anchor = OutputPosition {
            x: self.state.last_pointer_x,
            y: self.state.last_pointer_y,
        };
        self.pointer_constraint_backend_activated_state_at(id, anchor);
        let _ = self.flush_wayland_clients();
    }

    #[doc(hidden)]
    pub fn pointer_constraint_backend_activated_state_at(
        &mut self,
        id: PointerConstraintBackendId,
        anchor: OutputPosition,
    ) {
        self.state.pointer_constraint_backend_activated(id, anchor);
    }

    pub fn pointer_constraint_backend_activated_at(
        &mut self,
        id: PointerConstraintBackendId,
        anchor: OutputPosition,
    ) {
        self.pointer_constraint_backend_activated_state_at(id, anchor);
        let _ = self.flush_wayland_clients();
    }

    pub fn pointer_constraint_backend_activation_current(
        &self,
        id: PointerConstraintBackendId,
    ) -> bool {
        self.state.pointer_constraint_backend_activation_current(id)
    }

    pub fn resolve_pointer_constraint_backend_request(
        &mut self,
        request: PointerConstraintBackendRequest,
        current_position: OutputPosition,
    ) -> Option<ResolvedPointerConstraintBackendRequest> {
        self.state
            .resolve_pointer_constraint_backend_request(request, current_position)
    }

    pub fn pointer_constraint_backend_deactivated(&mut self, id: PointerConstraintBackendId) {
        self.state.pointer_constraint_backend_deactivated(id);
        let _ = self.flush_wayland_clients();
    }

    pub fn pointer_constraint_backend_failed(
        &mut self,
        id: PointerConstraintBackendId,
        reason: impl AsRef<str>,
    ) {
        self.state
            .pointer_constraint_backend_failed(id, reason.as_ref());
        let _ = self.flush_wayland_clients();
    }

    pub fn begin_window_move_at(&mut self, x: f64, y: f64) -> bool {
        let started = self.state.begin_window_move_at(x, y);
        let _ = self.flush_wayland_clients();
        started
    }

    pub fn begin_window_move_at_with_trigger(
        &mut self,
        x: f64,
        y: f64,
        trigger_button: u32,
    ) -> bool {
        let started = self
            .state
            .begin_window_move_at_with_trigger(x, y, trigger_button);
        let _ = self.flush_wayland_clients();
        started
    }

    pub fn begin_window_resize_at(&mut self, x: f64, y: f64) -> bool {
        let started = self.state.begin_window_resize_at(x, y);
        let _ = self.flush_wayland_clients();
        started
    }

    pub fn begin_window_resize_at_with_trigger(
        &mut self,
        x: f64,
        y: f64,
        trigger_button: u32,
    ) -> bool {
        let started = self
            .state
            .begin_window_resize_at_with_trigger(x, y, trigger_button);
        let _ = self.flush_wayland_clients();
        started
    }

    #[doc(hidden)]
    pub fn x11_resize_active(&self, handle: X11WindowHandle) -> bool {
        self.state.x11_resize_active(handle)
    }

    #[doc(hidden)]
    pub fn begin_x11_resize_for_test(
        &mut self,
        handle: X11WindowHandle,
        geometry: crate::xwayland::xwm::X11Geometry,
    ) -> bool {
        self.state.begin_x11_resize_for_test(handle, geometry)
    }

    #[doc(hidden)]
    pub fn finalize_x11_resize_for_test(
        &mut self,
        handle: X11WindowHandle,
        geometry: crate::xwayland::xwm::X11Geometry,
    ) -> bool {
        self.state.finalize_x11_resize_for_test(handle, geometry)
    }

    pub fn begin_window_frame_action_at(&mut self, x: f64, y: f64) -> bool {
        let started = self.state.begin_window_frame_action_at(x, y);
        let _ = self.flush_wayland_clients();
        started
    }

    pub fn update_window_interaction(&mut self, x: f64, y: f64) -> bool {
        let updated = self.state.update_window_interaction(x, y);
        let _ = self.flush_wayland_clients();
        updated
    }

    pub fn update_window_interaction_for_input(
        &mut self,
        x: f64,
        y: f64,
    ) -> InteractionUpdateOutcome {
        let outcome = self.state.update_window_interaction_for_input(x, y);
        let _ = self.flush_wayland_clients();
        outcome
    }

    pub fn update_window_interaction_for_input_without_flush(
        &mut self,
        x: f64,
        y: f64,
    ) -> InteractionUpdateOutcome {
        self.state.update_window_interaction_for_input(x, y)
    }

    /// End only the native binding that owns the still-held physical button.
    /// Client-initiated move/resize and other button sequences are untouched.
    pub fn end_modifier_owned_window_interaction(&mut self, trigger_button: u32) -> bool {
        let owned = self.state.window_interaction_debug_snapshot().is_some_and(|snapshot| {
            snapshot.source == super::WindowInteractionSource::NativeBinding
                && snapshot.trigger_button == Some(trigger_button)
        });
        if owned {
            self.end_window_interaction();
        }
        owned
    }

    pub fn end_window_interaction(&mut self) {
        self.state.end_window_interaction();
        let _ = self.flush_wayland_clients();
    }

    pub fn cancel_window_interaction_for_session_suspend(&mut self) -> bool {
        let cancelled = self
            .state
            .cancel_window_interaction(WindowInteractionEndReason::SessionSuspended);
        let overview_closed = self.state.close_workspace_overview();
        self.state.workspace_overview_keys.clear();
        self.state.workspace_overview_buttons.clear();
        let _ = self.flush_wayland_clients();
        cancelled || overview_closed
    }

    pub fn window_interaction_active(&self) -> bool {
        self.state.window_interaction_active()
    }
    pub fn active_window_interaction_trigger_button(&self) -> Option<u32> {
        self.state.active_window_interaction_trigger_button()
    }
    pub fn reconcile_window_interaction_trigger(&mut self, trigger_pressed: bool) -> bool {
        let reconciled = self
            .state
            .reconcile_window_interaction_trigger(trigger_pressed);
        let _ = self.flush_wayland_clients();
        reconciled
    }

    pub fn window_interaction_debug_snapshot(&self) -> Option<WindowInteractionDebugSnapshot> {
        self.state.window_interaction_debug_snapshot()
    }

    pub fn emit_astrea_shortcut(
        &mut self,
        namespace: &str,
        name: &str,
        phase: AstreaShortcutPhase,
        timestamp: u32,
    ) -> usize {
        let dispatched = self
            .state
            .emit_astrea_shortcut(namespace, name, phase, timestamp);
        let _ = self.flush_wayland_clients();
        dispatched
    }

    pub fn authorize_astrea_shell_pid(&mut self, pid: u32) {
        self.state.authorize_astrea_shell_pid(pid);
    }
    #[cfg(test)]
    pub(crate) fn clear_astrea_shell_authorization(&mut self) {
        self.state.clear_astrea_shell_authorization();
    }

    pub fn resize_focused_window_to(&mut self, width: u32, height: u32) -> bool {
        let resized = self.state.resize_focused_window_to(width, height);
        let _ = self.flush_input_wire_clients();
        resized
    }

    pub fn prepare_frame(&mut self) {
        self.state.commit_ready_surface_tree_transactions();
        color::flush_pending_color_info(&mut self.state);
        self.state.flush_pending_resize_configure();
        let _ = self.flush_wire_clients();
    }

    /// See `CompositorState::client_led_resize_active`.
    pub fn client_led_resize_active(&self) -> bool {
        self.state.client_led_resize_active()
    }

    /// See `CompositorState::note_resize_composite_lead`.
    pub fn note_resize_composite_lead(&mut self, lead_ns: u64) {
        self.state.note_resize_composite_lead(lead_ns);
    }

    /// Sends due ext-idle-notify `idled` events and returns the next timer
    /// deadline.
    pub fn service_idle_notifications(&mut self, now: Instant) -> Option<Instant> {
        let (sent, next) = self.state.service_idle_notifications(now);
        if sent {
            let _ = self.flush_wire_clients();
        }
        next
    }

    pub fn has_pending_resize_configure_lead(&self) -> bool {
        self.state.has_pending_resize_configure_lead()
    }

    /// See `CompositorState::service_resize_stall`.
    pub fn service_resize_stall(&mut self, now: Instant) -> Option<Instant> {
        self.state.service_resize_stall(now)
    }

    /// See `CompositorState::service_resize_configure_lead`.
    pub fn service_resize_configure_lead(
        &mut self,
        now_ns: u64,
        next_refresh_ns: u64,
        refresh_ns: u64,
    ) -> Option<u64> {
        let sent_before = self.state.resize_flow_metrics.configures_sent;
        let again_at_ns =
            self.state
                .service_resize_configure_lead(now_ns, next_refresh_ns, refresh_ns);
        if self.state.resize_flow_metrics.configures_sent != sent_before {
            let _ = self.flush_wire_clients();
        }
        again_at_ns
    }

    pub fn flush_pending_interactive_visual_state_for_render_admission(
        &mut self,
        render_ahead: bool,
    ) -> bool {
        let pending = self.state.has_pending_interactive_visual_work();
        let tiled = self.state.flush_pending_tiled_resize();
        let floating = self.state.flush_pending_floating_interaction_geometry();
        let applied = tiled || floating;
        if pending && applied {
            self.state.record_interactive_render_admission(render_ahead);
        }
        self.state.flush_pending_resize_configure();
        let _ = self.flush_wire_clients();
        applied
    }

    #[doc(hidden)]
    pub fn restore_frame_batch_after_render_failure(&mut self, batch_id: CompositorFrameBatchId) {
        self.state
            .restore_frame_batch_after_render_failure(batch_id);
    }

    #[doc(hidden)]
    pub fn discard_frame_batch(
        &mut self,
        batch_id: CompositorFrameBatchId,
        reason: FrameBatchDiscardReason,
    ) {
        self.state.discard_frame_batch(batch_id, reason);
    }

    #[doc(hidden)]
    pub fn complete_frame_batch_after_safe_abandonment(
        &mut self,
        batch_id: CompositorFrameBatchId,
        reason: FrameBatchDiscardReason,
    ) {
        self.state
            .complete_frame_batch_after_safe_abandonment(batch_id, reason);
        let _ = self.flush_wire_clients();
    }

    #[doc(hidden)]
    pub fn complete_presented_frame_batch(
        &mut self,
        frame_id: u64,
        batch_id: CompositorFrameBatchId,
        presentation: FramePresentation,
    ) {
        self.state
            .complete_presented_frame_batch(frame_id, batch_id, presentation);
        self.trace_surface_pipeline_active_surfaces(
            SurfacePipelineEvent::PresentationFeedbackCompleted,
            Some(batch_id.get()),
            None,
            Some(frame_id),
            None,
        );
        let _ = self.flush_wire_clients();
    }

    #[doc(hidden)]
    pub fn complete_direct_presented_frame_batch(
        &mut self,
        frame_id: u64,
        batch_id: CompositorFrameBatchId,
        direct_surface_id: u32,
        presentation: FramePresentation,
    ) {
        self.state.complete_direct_presented_frame_batch(
            frame_id,
            batch_id,
            direct_surface_id,
            presentation,
        );
        self.trace_surface_pipeline_active_surfaces(
            SurfacePipelineEvent::PresentationFeedbackCompleted,
            Some(batch_id.get()),
            None,
            None,
            Some(frame_id),
        );
        let _ = self.flush_wire_clients();
    }

    #[cfg(test)]
    pub(super) fn test_frame_batch_presentation_surface_ids(
        &self,
        batch_id: CompositorFrameBatchId,
    ) -> Vec<u32> {
        self.state
            .test_frame_batch_presentation_surface_ids(batch_id)
    }

    pub(super) fn test_take_native_frame_batch_for_render(
        &mut self,
        frame_id: u64,
    ) -> CompositorFrameBatchId {
        let (surfaces, _, _, _) = self
            .state
            .native_frame_renderable_surfaces_with_scene_nodes_and_composition_plan();
        let mut presentation_samples = surfaces
            .iter()
            .filter_map(|surface| {
                self.state
                    .presentation_commit_key_for_renderable_surface(surface)
            })
            .collect::<Vec<_>>();
        if let Some(cursor) = self.state.client_cursor_render_state()
            && let Some(key) = self
                .state
                .presentation_commit_key_for_renderable_surface(cursor.surface)
        {
            presentation_samples.push(key);
        }
        self.state
            .take_frame_batch_for_render_with_presentation_samples(frame_id, presentation_samples)
    }

    #[doc(hidden)]
    pub fn take_frame_batch_for_render_for_test(
        &mut self,
        frame_id: u64,
    ) -> CompositorFrameBatchId {
        self.test_take_native_frame_batch_for_render(frame_id)
    }

    pub fn mark_prepared_frame_submitted(&mut self) {
        self.state.mark_prepared_frame_submitted();
    }

    pub fn finish_frame(&mut self) {
        self.state.capture_frame_callbacks_for_render();
        let Ok(presentation) = FramePresentation::software_now(self.state.presentation_clock)
        else {
            self.state.discard_all_pending_presentation_feedbacks();
            let batch_id = self
                .state
                .legacy_prepared_frame_batch
                .expect("software frame capture did not create a frame batch");
            self.state.complete_frame_batch_after_safe_abandonment(
                batch_id,
                FrameBatchDiscardReason::OutputDestroyed,
            );
            let _ = self.flush_wire_clients();
            return;
        };
        if let Some(batch_id) = self.state.legacy_prepared_frame_batch {
            self.state.mark_frame_callbacks_rendered(batch_id);
            self.state.complete_frame_callbacks_after_admission(
                batch_id,
                FrameCallbackAdmission::Immediate,
            );
        }
        self.finish_frame_with_presentation(presentation);
    }

    pub fn finish_frame_with_presentation(&mut self, presentation: FramePresentation) {
        if !self.state.has_submitted_frame_batch() {
            self.state.capture_frame_callbacks_for_render();
        }
        self.state
            .complete_pending_presentation_feedbacks(presentation);
        let _ = self.flush_wire_clients();
    }

    #[doc(hidden)]
    pub fn buffer_release_metrics(&self) -> BufferReleaseMetrics {
        self.state.buffer_release_metrics()
    }

    #[doc(hidden)]
    pub fn shm_buffer_lifetime_metrics(&self) -> ShmBufferLifetimeMetrics {
        self.state.shm_buffer_lifetime_metrics()
    }

    #[doc(hidden)]
    pub fn frame_callback_metrics(&self) -> FrameCallbackMetrics {
        self.state.frame_callback_metrics()
    }

    pub fn frame_callback_timing_for_batch(
        &self,
        batch_id: CompositorFrameBatchId,
    ) -> Option<FrameCallbackTimingEvidence> {
        self.state.frame_callback_timing_for_batch(batch_id)
    }

    pub fn verbose_trace_dropped_entries(&self) -> u64 {
        super::pacing::client_pacing_trace_dropped_entries()
            .saturating_add(super::pacing::commit_debug_trace_dropped_entries())
    }

    pub fn present_frame(&mut self) {
        self.prepare_frame();
        let _ = self.flush_pending_interactive_visual_state_for_render_admission(false);
        self.finish_frame();
    }

    pub fn tick(&mut self) -> Result<usize, CompositorError> {
        self.tick_with_outcome().map(|(accepted, _)| accepted)
    }

    /// Dispatch readable Wayland work and flush the resulting protocol output.
    ///
    /// This deliberately excludes surface-pacing progression. Native input
    /// and Wayland-readiness service this boundary independently; the boolean
    /// reports a pacing-readiness generation transition created while
    /// dispatching readable clients so the native runtime can service it
    /// explicitly in its pacing domain.
    #[doc(hidden)]
    pub fn dispatch_wayland_with_outcome(&mut self) -> Result<(usize, bool), CompositorError> {
        if self.native_input_batch_active {
            return Ok((0, false));
        }
        let pacing_generation_before = self.state.surface_pacing_readiness_generation();
        let mut accepted = 0;
        for _ in 0..MAX_WAYLAND_ACCEPTS_PER_DISPATCH {
            let Some(listener)=self.socket.as_ref() else {break;};
            let Some(stream) = listener.accept()? else { break; };
            let mut handle = self.display.handle();
            let client = handle.insert_client(
                stream,
                Arc::new(TyphonClientData {
                    disconnected_clients: self.disconnected_clients.clone(),
                    client_pids: self.client_pids.clone(),
                    security_context: None,
                }),
            )?;
            let client_id = client.id();
            if let Ok(credentials) = client.get_credentials(&handle)
                && let Ok(mut client_pids) = self.client_pids.lock()
            {
                client_pids.insert(client_id, credentials.pid);
            }
            accepted += 1;
        }
        if !self.greeter_mode { accepted += self.accept_security_context_clients()?; }

        self.state.accepted_clients += accepted;
        self.state.poll_clipboard_bridge();
        self.state.begin_client_dispatch_cycle();
        // libwayland_1_23 selects wayland-backend's system server.
        // dispatch_single_client() delegates to this very same global
        // dispatch on that backend, ignoring the client ID. Run it once,
        // including when no tracked client exists (pending destructors).
        let dispatch_result = self.display.dispatch_clients(&mut self.state);
        self.wayland_dispatch_work.record_backend_dispatch();
        self.state.finish_client_dispatch_cycle();
        self.state.refresh_dnd_cursor_shape();
        self.kill_pending_resource_exhaustion_clients();
        self.teardown_disconnected_clients();
        self.publish_astrea_toplevel_updates();
        self.state.clear_dead_active_clipboard_source();
        self.state.poll_clipboard_bridge();
        let pacing_readiness_changed =
            pacing_generation_before != self.state.surface_pacing_readiness_generation();
        self.flush_wayland_clients()?;
        dispatch_result?;
        Ok((accepted, pacing_readiness_changed))
    }

    pub fn tick_with_outcome(&mut self) -> Result<(usize, bool), CompositorError> {
        let (accepted, _) = self.dispatch_wayland_with_outcome()?;
        let _ = self.service_idle_notifications(Instant::now());
        let pacing_visual_work =
            self.progress_surface_pacing(super::pacing::client_pacing_now_ns())?;
        Ok((accepted, pacing_visual_work))
    }

    fn teardown_disconnected_clients(&mut self) {
        let disconnected = self
            .disconnected_clients
            .lock()
            .map(|mut clients| std::mem::take(&mut *clients))
            .unwrap_or_default();
        let mut held = Vec::new();
        let disconnected = disconnected
            .into_iter()
            .filter_map(|mut disconnected| {
                if std::mem::take(&mut disconnected.hold_one_cycle) {
                    held.push(disconnected);
                    None
                } else {
                    Some(disconnected)
                }
            })
            .collect::<Vec<_>>();
        if !held.is_empty()
            && let Ok(mut clients) = self.disconnected_clients.lock()
        {
            clients.extend(held);
        }
        for disconnected in disconnected {
            let summary = self
                .state
                .teardown_client_resources(&disconnected.client_id);
            let xwayland_identity =
                self.xwayland_global_data
                    .active
                    .lock()
                    .ok()
                    .and_then(|active| {
                        active
                            .as_ref()
                            .filter(|identity| identity.client_id == disconnected.client_id)
                            .cloned()
                    });
            if let Some(identity) = xwayland_identity {
                self.revoke_xwayland_generation(identity.generation);
                self.xwayland_disconnects.push(identity);
            }
            eprintln!(
                "oblivion-one compositor: client_disconnect client={:?} pid={} surfaces_removed={} visible_removed={} repaint_scheduled={}",
                disconnected.client_id,
                disconnected
                    .pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "unknown".to_string()),
                summary.surfaces_removed,
                summary.renderables_removed,
                summary.repaint_scheduled
            );
        }
    }
}
