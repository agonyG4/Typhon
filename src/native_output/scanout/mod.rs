use super::*;
use oblivion_one::native::kms::KmsBackendKind;

#[allow(dead_code)] // Direct-path state is consumed by runtime integration and diagnostics.
mod atomic_direct;
#[allow(dead_code)] // Runtime attachment is completed after frame-owned rendering is available.
mod atomic_egl_gbm;
mod atomic_render_domain;
mod backend;
mod direct;
mod direct_lease;
pub(crate) use oblivion_one::native::kms_buffer_ownership::{KmsBufferOwners, KmsBufferUse};
mod overlay_client_probe;
mod overlay_learning;
pub(crate) use overlay_learning::{OverlayLearning, OverlayLearningKey, OverlayRejectionHint};
// Consumed by the overlay presentation path (multiplane phase 2b).
mod direct_policy;
mod direct_transition;
mod direct_validation;
mod dumb;
mod handoff_black;
pub(crate) use handoff_black::HandoffBlackBuffer;
mod egl_gbm;
mod feedback;
mod feedback_policy;
#[allow(dead_code)] // Negotiation is wired into explicit slot allocation in Task 4.
mod format_negotiation;
mod gbm_cpu;
mod kms_preferred;
#[allow(dead_code)] // Concrete slots are attached to runtime ownership after initial modeset.
mod output_slot;
#[allow(dead_code)] // Ownership primitives are wired into the explicit backend in Tasks 4 and 8.
mod output_swapchain;
#[allow(dead_code)]
mod overlay_ownership;
mod render_worker;
mod render_worker_panic;
mod scaled_probe;
mod screencopy_destinations;
mod worker;

pub(crate) use atomic_direct::*;
#[allow(unused_imports)]
pub(crate) use atomic_egl_gbm::*;
pub(crate) use atomic_render_domain::{AtomicRenderDomainInfo, VirtualOutputRenderer};
pub(crate) use backend::*;
pub(crate) use direct::*;
pub(crate) use direct_lease::*;
pub(crate) use direct_policy::*;
pub(crate) use direct_validation::*;
pub(crate) use dumb::*;
pub(crate) use egl_gbm::*;
pub(crate) use feedback::*;
pub(crate) use feedback_policy::*;
#[allow(unused_imports)]
pub(crate) use format_negotiation::*;
pub(crate) use gbm_cpu::*;
pub(crate) use kms_preferred::*;
#[allow(unused_imports)]
pub(crate) use output_slot::*;
#[allow(unused_imports)]
pub(crate) use output_swapchain::*;
pub(crate) use overlay_client_probe::*;
#[allow(unused_imports)]
pub(crate) use overlay_ownership::*;
pub(crate) use render_worker::{
    AtomicRenderCandidateIdentity, AtomicRenderWorkerCompletion, AtomicRenderWorkerEvent,
    AtomicRenderWorkerIdentity, PreparedWorkerEffectReload, RenderWorkerJobId,
    CursorGpuJobIdentity, CursorGpuWorkerCommand, CursorGpuWorkerOutcome,
    completion_matches_job,
};
pub(crate) use scaled_probe::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeScanoutPreference {
    Auto,
    AtomicEglGbmExplicit,
    NativeEglGbmOpaqueCompatibility,
    GbmCpuWritePageFlip,
    DumbFramebuffer,
}

impl NativeScanoutPreference {
    pub(crate) fn from_env() -> Self {
        match std::env::var("OBLIVION_ONE_SCANOUT_BACKEND") {
            Ok(value) if Self::is_known_value(&value) => Self::parse(&value),
            Ok(value) => {
                eprintln!(
                    "native scanout: unknown OBLIVION_ONE_SCANOUT_BACKEND={value:?}; using auto"
                );
                Self::Auto
            }
            Err(_) => Self::Auto,
        }
    }

    pub(crate) fn parse(value: &str) -> Self {
        match value {
            "auto" => Self::Auto,
            "native-egl-gbm-opaque" => Self::NativeEglGbmOpaqueCompatibility,
            "gpu" | "native" | "native-gpu" | "native-egl-gbm" | "egl-gbm" | "gles-gbm"
            | "egl-gles-gbm" => Self::AtomicEglGbmExplicit,
            "gbm-cpu-write"
            | "gbm-cpu-write-pageflip"
            | "cpu-gbm-write"
            | "cpu-gbm-pageflip"
            | "cpu"
            | "cpu-gbm"
            | "gbm"
            | "egl"
            | "pageflip"
            | "gbm-egl"
            | "gbm-egl-pageflip" => Self::GbmCpuWritePageFlip,
            "dumb" | "framebuffer" | "legacy" => Self::DumbFramebuffer,
            _ => Self::Auto,
        }
    }

    pub(crate) fn is_known_value(value: &str) -> bool {
        matches!(
            value,
            "auto"
                | "gpu"
                | "native"
                | "native-gpu"
                | "native-egl-gbm"
                | "egl-gbm"
                | "gles-gbm"
                | "egl-gles-gbm"
                | "native-egl-gbm-opaque"
                | "gbm-cpu-write"
                | "gbm-cpu-write-pageflip"
                | "cpu-gbm-write"
                | "cpu-gbm-pageflip"
                | "cpu"
                | "cpu-gbm"
                | "gbm"
                | "egl"
                | "pageflip"
                | "gbm-egl"
                | "gbm-egl-pageflip"
                | "dumb"
                | "framebuffer"
                | "legacy"
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeScanoutChoice {
    pub(crate) preference: NativeScanoutPreference,
    pub(crate) gbm_available: bool,
    pub(crate) egl_available: bool,
    pub(crate) page_flip_available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeScanoutPlan {
    pub(crate) primary: NativeScanoutKind,
    pub(crate) fallbacks: Vec<NativeScanoutKind>,
}

impl NativeScanoutPlan {
    pub(crate) fn choose(choice: NativeScanoutChoice) -> Self {
        match choice.preference {
            NativeScanoutPreference::AtomicEglGbmExplicit
                if choice.gbm_available && choice.egl_available && choice.page_flip_available =>
            {
                Self {
                    primary: NativeScanoutKind::AtomicEglGbmExplicit,
                    fallbacks: Vec::new(),
                }
            }
            NativeScanoutPreference::AtomicEglGbmExplicit => Self::unavailable(),
            NativeScanoutPreference::NativeEglGbmOpaqueCompatibility
                if choice.gbm_available && choice.egl_available && choice.page_flip_available =>
            {
                Self {
                    primary: NativeScanoutKind::NativeEglGbmOpaqueCompatibility,
                    fallbacks: Vec::new(),
                }
            }
            NativeScanoutPreference::NativeEglGbmOpaqueCompatibility => Self::unavailable(),
            NativeScanoutPreference::GbmCpuWritePageFlip
                if choice.gbm_available && choice.page_flip_available =>
            {
                Self {
                    primary: NativeScanoutKind::GbmCpuWritePageFlip,
                    fallbacks: Vec::new(),
                }
            }
            NativeScanoutPreference::GbmCpuWritePageFlip => Self::unavailable(),
            NativeScanoutPreference::DumbFramebuffer => Self {
                primary: NativeScanoutKind::DumbFramebuffer,
                fallbacks: Vec::new(),
            },
            NativeScanoutPreference::Auto
                if choice.gbm_available && choice.egl_available && choice.page_flip_available =>
            {
                Self {
                    primary: NativeScanoutKind::AtomicEglGbmExplicit,
                    fallbacks: vec![
                        NativeScanoutKind::GbmCpuWritePageFlip,
                        NativeScanoutKind::DumbFramebuffer,
                    ],
                }
            }
            NativeScanoutPreference::Auto if choice.gbm_available && choice.page_flip_available => {
                Self {
                    primary: NativeScanoutKind::GbmCpuWritePageFlip,
                    fallbacks: vec![NativeScanoutKind::DumbFramebuffer],
                }
            }
            NativeScanoutPreference::Auto => Self {
                primary: NativeScanoutKind::DumbFramebuffer,
                fallbacks: Vec::new(),
            },
        }
    }

    pub(crate) fn unavailable() -> Self {
        Self {
            primary: NativeScanoutKind::Unavailable,
            fallbacks: Vec::new(),
        }
    }

    pub(crate) fn candidates(&self) -> impl Iterator<Item = NativeScanoutKind> + '_ {
        std::iter::once(self.primary).chain(self.fallbacks.iter().copied())
    }

    pub(crate) fn after_failed(&self, failed: NativeScanoutKind) -> Self {
        let mut remaining = self
            .candidates()
            .skip_while(|candidate| *candidate != failed)
            .skip(1)
            .collect::<Vec<_>>();
        if remaining.is_empty() {
            return Self::unavailable();
        }
        let primary = remaining.remove(0);
        Self {
            primary,
            fallbacks: remaining,
        }
    }
}

pub(crate) enum NativeScanoutBackend {
    AtomicEglGbm(Box<AtomicEglGbmScanout>),
    NativeEglGbm(Box<NativeEglGbmScanout>),
    Gbm(NativeGbmScanout),
    Dumb(DumbFramebuffer),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeScanoutRecovery {
    AtomicEglGbm(AtomicExplicitRecovery),
    NativeEglGbm(NativePageFlipRecovery),
    Gbm(NativeIndexedScanoutRecovery),
    Dumb(FramebufferId),
}

impl NativeScanoutRecovery {
    pub(crate) fn framebuffer_id(self) -> FramebufferId {
        match self {
            Self::AtomicEglGbm(recovery) => recovery.framebuffer,
            Self::NativeEglGbm(recovery) => {
                // A recovery token cannot be created with a zero framebuffer ID.
                FramebufferId::new(recovery.framebuffer_id).expect("validated recovery framebuffer")
            }
            Self::Gbm(recovery) => {
                FramebufferId::new(recovery.framebuffer_id).expect("validated recovery framebuffer")
            }
            Self::Dumb(framebuffer) => framebuffer,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AtomicExplicitRecovery {
    framebuffer: FramebufferId,
    current: OutputSlotId,
    pool_generation: u64,
}

impl NativeScanoutBackend {
    pub(crate) fn render_worker_event_fd(&self) -> Option<i32> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.render_worker_event_fd(),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => None,
        }
    }

    pub(crate) fn render_worker_busy(&self) -> bool {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.render_worker_busy(),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => false,
        }
    }

    pub(crate) fn try_take_render_worker_event(
        &mut self,
    ) -> std::io::Result<Option<AtomicRenderWorkerEvent>> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.try_take_render_worker_event(),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Ok(None),
        }
    }

    pub(crate) fn render_worker_active(&self) -> bool {
        matches!(self, Self::AtomicEglGbm(scanout) if scanout.render_worker_active())
    }

    /// Stage a DMA-BUF screencopy on the next composited frame. Only the
    /// explicit Atomic EGL/GBM renderer can blit; others hand the target
    /// back, and dropping it fails the request.
    pub(crate) fn stage_gpu_screencopy(
        &mut self,
        target: crate::native_output::gpu_screencopy::GpuScreencopyTarget,
    ) -> Result<(), crate::native_output::gpu_screencopy::GpuScreencopyTarget> {
        match self {
            Self::AtomicEglGbm(scanout) => {
                scanout.stage_gpu_screencopy(target);
                Ok(())
            }
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Err(target),
        }
    }

    pub(crate) fn has_staged_gpu_screencopy(&self) -> bool {
        matches!(self, Self::AtomicEglGbm(scanout) if scanout.has_staged_gpu_screencopy())
    }

    pub(crate) fn clear_staged_gpu_screencopy(&mut self) {
        if let Self::AtomicEglGbm(scanout) = self {
            scanout.clear_staged_gpu_screencopy();
        }
    }

    pub(crate) fn try_promote_worker_output_candidate(
        &mut self,
        identity: AtomicRenderCandidateIdentity,
    ) -> io::Result<bool> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.try_promote_worker_output_candidate(identity),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Err(io::Error::other(
                "worker output candidate promotion requires explicit Atomic scanout",
            )),
        }
    }

    pub(crate) fn try_discard_worker_output_candidate(
        &mut self,
        identity: AtomicRenderCandidateIdentity,
    ) -> io::Result<bool> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.try_discard_worker_output_candidate(identity),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Err(io::Error::other(
                "worker output candidate discard requires explicit Atomic scanout",
            )),
        }
    }

    pub(crate) fn dispatch_deferred_release_fence(
        &mut self,
        job_id: RenderWorkerJobId,
    ) -> io::Result<Option<u64>> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.dispatch_deferred_release_fence(job_id),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Err(io::Error::other(
                "deferred GPU release proof requires explicit Atomic scanout",
            )),
        }
    }

    pub(crate) fn dispatch_render_worker_capture(
        &mut self,
        job_id: RenderWorkerJobId,
        frozen_frame: crate::native_output::runtime::FrozenNativeRenderFrame,
        dmabuf: Option<crate::native_output::screen_capture::WindowCaptureDmabuf>,
        ticket: oblivion_one::compositor::CaptureTicket,
    ) -> std::io::Result<u64> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.dispatch_capture(job_id, frozen_frame, dmabuf, ticket),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Err(std::io::Error::other(
                "render-worker capture requires explicit Atomic scanout",
            )),
        }
    }

    pub(crate) fn dispatch_render_worker_effect_reload(
        &mut self,
        job_id: RenderWorkerJobId,
        previous_generation: std::sync::Arc<oblivion_one::effects::EffectRegistryGeneration>,
    ) -> std::io::Result<Option<u64>> {
        match self {
            Self::AtomicEglGbm(scanout) => {
                scanout.dispatch_effect_reload(job_id, previous_generation)
            }
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Err(std::io::Error::other(
                "render-worker effect reload requires explicit Atomic scanout",
            )),
        }
    }

    pub(crate) fn settle_render_worker_completion(
        &mut self,
        context: AtomicRenderSettlementContext,
        frozen_frame: crate::native_output::runtime::FrozenNativeRenderFrame,
        result: std::io::Result<AtomicSlotRenderOutcome>,
        gpu_sampling_started: bool,
        release_fence: Option<crate::egl_renderer::native_fence::NativeRenderFence>,
        server: &mut OwnCompositorServer,
        output_transactions: &mut OutputTransactionLedger,
    ) -> std::io::Result<AtomicFrameRenderOutcome> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.settle_render_completion(
                context,
                frozen_frame,
                result,
                gpu_sampling_started,
                release_fence,
                server,
                output_transactions,
            ),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Err(std::io::Error::other(
                "render-worker completion cannot settle on a compatibility scanout",
            )),
        }
    }

    pub(crate) fn import_scaled_probe_framebuffer(
        &self,
        candidate: &oblivion_one::compositor::DirectScanoutProbeCandidate,
    ) -> std::io::Result<Option<std::sync::Arc<ImportedDirectFramebuffer>>> {
        match self {
            Self::AtomicEglGbm(scanout) => {
                scanout.import_scaled_probe_framebuffer(candidate).map(Some)
            }
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Ok(None),
        }
    }

    pub(crate) fn material_runtime_capabilities(
        &self,
    ) -> oblivion_one::material::MaterialCapabilities {
        material_capabilities_for_scanout_kind(self.kind())
    }

    pub(crate) fn material_program_rendering_available(&self) -> bool {
        material_program_rendering_available_for_scanout_kind(self.kind())
    }

    pub(crate) fn reload_trusted_effect_registry(
        &mut self,
        registry: &oblivion_one::effects::TrustedEffectRegistry,
        manifest: oblivion_one::effects::EffectManifest,
    ) -> io::Result<std::sync::Arc<oblivion_one::effects::EffectRegistryGeneration>> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout
                .reload_trusted_effect_registry(registry, manifest)
                .map_err(io::Error::other),
            Self::NativeEglGbm(scanout) => scanout
                .reload_trusted_effect_registry(registry, manifest)
                .map_err(io::Error::other),
            Self::Gbm(_) | Self::Dumb(_) => Err(io::Error::other(
                "trusted effect reload requires an EGL scene renderer",
            )),
        }
    }

    pub(crate) fn publish_material_effect_generation(
        &mut self,
        generation: &oblivion_one::effects::EffectRegistryGeneration,
    ) {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.publish_material_effect_generation(generation),
            Self::NativeEglGbm(scanout) => scanout.publish_material_effect_generation(generation),
            // These scanout backends do not execute compositor effects. The
            // authoritative generation remains in compositor state and will
            // be applied if an EGL scene renderer becomes active.
            Self::Gbm(_) | Self::Dumb(_) => {}
        }
    }

    pub(crate) fn publish_effect_registry_generation(
        &mut self,
        generation: oblivion_one::effects::EffectRegistryGeneration,
    ) -> Result<(), oblivion_one::effects::RegistryReloadError> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.publish_effect_registry_generation(generation),
            Self::NativeEglGbm(scanout) => scanout.publish_effect_registry_generation(generation),
            Self::Gbm(_) | Self::Dumb(_) => Ok(()),
        }
    }

    pub(crate) fn set_cursor_image(
        &mut self,
        image: std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    ) {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.set_cursor_image(image),
            Self::NativeEglGbm(scanout) => scanout.set_cursor_image(image),
            Self::Gbm(_) | Self::Dumb(_) => {}
        }
    }

    pub(crate) fn lifecycle_animation_available(&self) -> bool {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.lifecycle_animation_available(),
            Self::NativeEglGbm(scanout) => scanout.lifecycle_animation_available(),
            Self::Gbm(_) | Self::Dumb(_) => false,
        }
    }

    pub(crate) fn squash_animation_available(&self) -> bool {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.squash_animation_available(),
            Self::NativeEglGbm(scanout) => scanout.squash_animation_available(),
            Self::Gbm(_) | Self::Dumb(_) => false,
        }
    }

    pub(crate) fn finish_render_work(&self) {
        if let Self::NativeEglGbm(scanout) = self {
            scanout.finish_render_work();
        }
    }

    pub(crate) fn explicit_output_counters(&self) -> Option<ExplicitOutputCounters> {
        match self {
            Self::AtomicEglGbm(scanout) => Some(scanout.counters()),
            _ => None,
        }
    }

    pub(crate) fn note_composited_presentation_validation(
        &mut self,
        key: crate::native_output::presentation::async_validation::CompositedPresentationValidationKey,
        accepted: bool,
    ) {
        if let Self::AtomicEglGbm(scanout) = self {
            scanout.note_composited_presentation_validation(key, accepted);
        }
    }
    pub(crate) fn from_atomic_explicit(scanout: AtomicEglGbmScanout) -> Self {
        Self::AtomicEglGbm(Box::new(scanout))
    }

    pub(crate) fn open(
        plan: NativeScanoutPlan,
        kms: &fs::File,
        width: u32,
        height: u32,
        backend_generation: u64,
    ) -> io::Result<Self> {
        let mut last_error = None;
        for candidate in plan.candidates() {
            match Self::open_kind(candidate, kms, width, height, backend_generation) {
                Ok(backend) => return Ok(backend),
                Err(error) => {
                    eprintln!(
                        "native scanout: {} backend failed: {error}",
                        candidate.as_str()
                    );
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| io::Error::other("native scanout backend unavailable")))
    }

    pub(crate) fn open_kind(
        kind: NativeScanoutKind,
        kms: &fs::File,
        width: u32,
        height: u32,
        backend_generation: u64,
    ) -> io::Result<Self> {
        match kind {
            NativeScanoutKind::AtomicEglGbmExplicit => Err(io::Error::other(
                "explicit Atomic EGL/GBM requires pre-discovered Atomic plane capabilities",
            )),
            NativeScanoutKind::NativeEglGbmOpaqueCompatibility => {
                if native_test_fail_native_egl_gbm_enabled() {
                    return Err(io::Error::other(
                        "native EGL/GBM failure injected by OBLIVION_ONE_TEST_FAIL_NATIVE_EGL_GBM",
                    ));
                }
                Ok(Self::NativeEglGbm(Box::new(NativeEglGbmScanout::create(
                    kms,
                    width,
                    height,
                    backend_generation,
                )?)))
            }
            NativeScanoutKind::GbmCpuWritePageFlip => Ok(Self::Gbm(NativeGbmScanout::create(
                kms,
                width,
                height,
                backend_generation,
            )?)),
            NativeScanoutKind::DumbFramebuffer => {
                Ok(Self::Dumb(DumbFramebuffer::create(kms, width, height)?))
            }
            NativeScanoutKind::Unavailable => {
                Err(io::Error::other("native scanout backend unavailable"))
            }
        }
    }

    pub(crate) const fn kind(&self) -> NativeScanoutKind {
        match self {
            Self::AtomicEglGbm(_) => NativeScanoutKind::AtomicEglGbmExplicit,
            Self::NativeEglGbm(_) => NativeScanoutKind::NativeEglGbmOpaqueCompatibility,
            Self::Gbm(_) => NativeScanoutKind::GbmCpuWritePageFlip,
            Self::Dumb(_) => NativeScanoutKind::DumbFramebuffer,
        }
    }

    pub(crate) const fn supports_gpu_buffer_protocols(&self) -> bool {
        matches!(self, Self::AtomicEglGbm(_) | Self::NativeEglGbm(_))
    }

    pub(crate) const fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.dimensions(),
            Self::NativeEglGbm(scanout) => (scanout.width, scanout.height),
            Self::Gbm(scanout) => (scanout.width, scanout.height),
            Self::Dumb(framebuffer) => (framebuffer.width, framebuffer.height),
        }
    }

    pub(crate) fn paint_server_frame(
        &mut self,
        renderer: &mut NativeFrameRenderer,
        resolved_scene: &ResolvedNativeFrameScene<'_>,
        server: &OwnCompositorServer,
        input_state: &NativeInputState,
        cursor_mode: NativeCursorRenderMode,
        damage: &NativeOutputDamage,
    ) -> io::Result<NativePaintOutcome> {
        match self {
            Self::AtomicEglGbm(_) => Err(io::Error::other(
                "explicit Atomic output requires a frame-owned render transaction",
            )),
            Self::NativeEglGbm(scanout) => scanout.paint_server_frame(
                renderer,
                resolved_scene,
                server,
                input_state,
                cursor_mode,
                damage,
            ),
            Self::Gbm(scanout) => scanout
                .paint_server_frame(
                    renderer,
                    resolved_scene,
                    server,
                    input_state,
                    cursor_mode,
                    damage,
                )
                .map(|stats| NativePaintOutcome::Rendered {
                    stats,
                    lifecycle:
                        oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot::default(),
                }),
            Self::Dumb(framebuffer) => framebuffer
                .paint_server_frame(
                    renderer,
                    resolved_scene,
                    server,
                    input_state,
                    cursor_mode,
                    damage,
                )
                .map(|stats| NativePaintOutcome::Rendered {
                    stats,
                    lifecycle:
                        oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot::default(),
                }),
        }
    }

    pub(crate) fn capture_scene(
        &mut self,
        resolved_scene: ResolvedNativeFrameScene<'static>,
        server: &OwnCompositorServer,
        input_state: &NativeInputState,
        cursor_mode: NativeCursorRenderMode,
        include_cursor: bool,
    ) -> io::Result<Vec<u8>> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.capture_scene(
                resolved_scene,
                server,
                input_state,
                cursor_mode,
                include_cursor,
            ),
            Self::NativeEglGbm(scanout) => scanout.capture_scene(
                resolved_scene,
                server,
                input_state,
                cursor_mode,
                include_cursor,
            ),
            Self::Gbm(_) | Self::Dumb(_) => Err(io::Error::other(
                "screen capture requires a GLES native scanout backend",
            )),
        }
    }

    pub(crate) fn fb_id(&self) -> u32 {
        match self {
            Self::AtomicEglGbm(scanout) => scanout
                .swapchain()
                .and_then(|swapchain| scanout.framebuffer(swapchain.current()))
                .map(FramebufferId::get)
                .unwrap_or(0),
            Self::NativeEglGbm(scanout) => scanout.fb_id(),
            Self::Gbm(scanout) => scanout.fb_id(),
            Self::Dumb(framebuffer) => framebuffer.fb_id,
        }
    }

    pub(crate) fn prepare_session_recovery(&self) -> io::Result<NativeScanoutRecovery> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout
                .prepare_session_recovery()
                .map(NativeScanoutRecovery::AtomicEglGbm),
            Self::NativeEglGbm(scanout) => scanout
                .prepare_session_recovery()
                .map(NativeScanoutRecovery::NativeEglGbm),
            Self::Gbm(scanout) => scanout
                .prepare_session_recovery()
                .map(NativeScanoutRecovery::Gbm),
            Self::Dumb(framebuffer) => FramebufferId::new(framebuffer.fb_id)
                .map(NativeScanoutRecovery::Dumb)
                .ok_or_else(|| io::Error::other("dumb recovery framebuffer ID is zero")),
        }
    }

    pub(crate) fn complete_session_recovery(
        &mut self,
        recovery: NativeScanoutRecovery,
    ) -> io::Result<NativeSessionRecoveryProgress> {
        match (self, recovery) {
            (Self::AtomicEglGbm(scanout), NativeScanoutRecovery::AtomicEglGbm(recovery)) => {
                scanout.complete_session_recovery(recovery)
            }
            (Self::NativeEglGbm(scanout), NativeScanoutRecovery::NativeEglGbm(recovery)) => {
                scanout.complete_session_recovery(recovery)
            }
            (Self::Gbm(scanout), NativeScanoutRecovery::Gbm(recovery)) => {
                scanout.complete_session_recovery(recovery)
            }
            (Self::Dumb(framebuffer), NativeScanoutRecovery::Dumb(recovery))
                if framebuffer.fb_id == recovery.get() =>
            {
                Ok(NativeSessionRecoveryProgress::Complete)
            }
            _ => Err(io::Error::other(
                "scanout recovery token does not match the active backend",
            )),
        }
    }

    pub(crate) fn release_direct_for_target_destroyed(&mut self) -> io::Result<()> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.release_direct_for_target_destroyed(),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Ok(()),
        }
    }

    #[allow(dead_code, reason = "Reserved for alternate runtime paths")]
    pub(crate) fn release_direct_after_synchronous_modeset(&mut self) -> io::Result<()> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.release_direct_after_synchronous_modeset(),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Ok(()),
        }
    }

    pub(crate) fn can_retire_direct_after_synchronous_modeset(&self) -> bool {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.can_retire_direct_after_synchronous_modeset(),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => true,
        }
    }

    pub(crate) fn retire_direct_after_synchronous_modeset(&mut self) {
        if let Self::AtomicEglGbm(scanout) = self {
            scanout.retire_direct_after_synchronous_modeset();
        }
    }

    pub(crate) fn abandon_unsubmitted_compatibility_ready(&mut self) -> io::Result<bool> {
        match self {
            Self::NativeEglGbm(scanout) => {
                if scanout.page_flip.pending_token().is_some() || scanout.worker_queued.is_some() {
                    return Err(io::Error::other(
                        "cannot abandon EGL/GBM READY buffer while KMS ownership is pending",
                    ));
                }
                Ok(scanout.buffers.take_ready().is_some())
            }
            Self::Gbm(scanout) => {
                if scanout.page_flip.pending_token().is_some()
                    || scanout.worker_queued_index.is_some()
                    || scanout.pending_index.is_some()
                {
                    return Err(io::Error::other(
                        "cannot abandon GBM READY buffer while KMS ownership is pending",
                    ));
                }
                Ok(scanout.ready_index.take().is_some())
            }
            Self::Dumb(_) => Ok(false),
            Self::AtomicEglGbm(_) => Err(io::Error::other(
                "explicit Atomic READY buffers require transaction-aware retirement",
            )),
        }
    }

    pub(crate) fn retain_direct_for_unproven_teardown(&mut self) {
        if let Self::AtomicEglGbm(scanout) = self {
            scanout.retain_direct_for_unproven_teardown();
        }
    }

    pub(crate) fn handoff_format_modifier(&self)->Option<oblivion_one::native::kms::DrmFormatModifierPair>{
        if let Self::AtomicEglGbm(scanout)=self{Some(scanout.format_modifier)}else{None}
    }
    pub(crate) fn scanout_format(&self) -> u32 {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.format_modifier.fourcc,
            Self::NativeEglGbm(scanout) => scanout.format as u32,
            Self::Gbm(_) | Self::Dumb(_) => u32::from_le_bytes(*b"XR24"),
        }
    }

    pub(crate) fn output_color_depth(&self) -> crate::native_output::output::OutputColorDepth {
        output_format_color_depth(self.scanout_format())
    }

    /// Color depths this backend can switch to. Only the explicit Atomic
    /// swapchain negotiates its format; the others are fixed at 8 bits.
    pub(crate) fn supported_color_depths(
        &self,
    ) -> Vec<crate::native_output::output::OutputColorDepth> {
        use crate::native_output::output::OutputColorDepth;
        match self {
            Self::AtomicEglGbm(scanout) if scanout.ten_bit_output_capable() => {
                vec![OutputColorDepth::Bits8, OutputColorDepth::Bits10]
            }
            _ => vec![OutputColorDepth::Bits8],
        }
    }

    pub(crate) fn finish_initial_scanout(&mut self) {
        match self {
            Self::AtomicEglGbm(_) => {}
            Self::NativeEglGbm(scanout) => scanout.finish_initial_scanout(),
            Self::Gbm(scanout) => scanout.finish_initial_scanout(),
            Self::Dumb(_) => {}
        }
    }

    pub(crate) fn present(
        &mut self,
        kms: &KmsBackendSelection,
        cursor: Option<&AtomicCursorVisualState>,
        presentation_mode: oblivion_one::compositor::OutputPresentationMode,
        content_type: oblivion_one::compositor::DrmContentType,
    ) -> io::Result<NativePresentResult> {
        let submitted_token = match self {
            Self::AtomicEglGbm(_) => {
                return Err(io::Error::other(
                    "explicit Atomic output requires IN_FENCE_FD submission",
                ));
            }
            Self::NativeEglGbm(scanout) => {
                scanout.present(kms, cursor, presentation_mode, content_type)?
            }
            Self::Gbm(scanout) => scanout.present(kms, cursor, presentation_mode, content_type)?,
            Self::Dumb(_) => return Ok(NativePresentResult::Immediate),
        };
        match submitted_token {
            Some((token, framebuffer_id)) => Ok(NativePresentResult::AsyncSubmitted {
                token,
                framebuffer_id,
                transaction_id: None,
            }),
            None => Ok(NativePresentResult::Noop),
        }
    }

    pub(crate) fn drain_page_flip_events(
        &mut self,
        fd: RawFd,
        backend_kind: KmsBackendKind,
    ) -> io::Result<NativePageFlipDrain> {
        match self {
            Self::AtomicEglGbm(_) => {
                let events = drain_drm_page_flip_events(fd)?;
                Ok(NativePageFlipDrain {
                    completion: events.into_iter().next(),
                    ..NativePageFlipDrain::default()
                })
            }
            Self::NativeEglGbm(scanout) => scanout.drain_page_flip_events(fd, backend_kind),
            Self::Gbm(scanout) => scanout.drain_page_flip_events(fd, backend_kind),
            Self::Dumb(_) => Ok(NativePageFlipDrain::default()),
        }
    }

    pub(crate) fn promote_page_flip(&mut self, token: PageFlipToken) -> io::Result<()> {
        match self {
            Self::NativeEglGbm(scanout) => scanout.promote_page_flip(token),
            Self::Gbm(scanout) => scanout.promote_page_flip(token),
            Self::AtomicEglGbm(_) | Self::Dumb(_) => Ok(()),
        }
    }

    pub(crate) fn suspend_page_flip(&mut self) -> io::Result<()> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.suspend_for_session()?,
            Self::NativeEglGbm(scanout) => scanout.suspend_page_flip(),
            Self::Gbm(scanout) => scanout.suspend_page_flip(),
            Self::Dumb(_) => {}
        }
        Ok(())
    }

    /// Live connector/CRTC VRR capability, re-read after a DRM uevent.
    pub(crate) fn refresh_vrr_capability(
        &mut self,
        vrr_connector_capable: bool,
        vrr_crtc_property_available: bool,
    ) {
        if let Self::AtomicEglGbm(scanout) = self {
            scanout.refresh_vrr_capability(vrr_connector_capable, vrr_crtc_property_available);
        }
    }

    pub(crate) fn rebind_output_epoch(
        &mut self,
        output_epoch: oblivion_one::native::OutputEpochId,
        drm_session_generation: crate::native_output::output::DrmSessionGeneration,
        vrr_connector_capable: bool,
        vrr_crtc_property_available: bool,
    ) -> io::Result<()> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.rebind_output_epoch(
                output_epoch,
                drm_session_generation,
                vrr_connector_capable,
                vrr_crtc_property_available,
            )?,
            Self::NativeEglGbm(scanout) => scanout.rebind_output_epoch(output_epoch.get()),
            Self::Gbm(scanout) => scanout.rebind_output_epoch(output_epoch.get()),
            Self::Dumb(_) => {}
        }
        self.invalidate_direct_validation_cache();
        Ok(())
    }

    pub(crate) fn bind_output_epoch(&mut self, output_epoch: oblivion_one::native::OutputEpochId) {
        if let Self::AtomicEglGbm(scanout) = self {
            scanout.bind_output_epoch(output_epoch);
        }
        self.invalidate_direct_validation_cache();
    }

    pub(crate) fn explicit_output_pool_generation(&self) -> Option<u64> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.physical_pool_generation(),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => None,
        }
    }

    pub(crate) fn gpu_residency_domain_snapshot(
        &self,
    ) -> crate::gpu_residency::GpuResidencyDomainSnapshot {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.gpu_residency_domain_snapshot(),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => {
                crate::gpu_residency::GpuResidencyDomainSnapshot::new(
                    crate::gpu_residency::GpuResidencyOwner::NativeOutput,
                    crate::gpu_residency::ResourceDomain::OutputScanout,
                    crate::gpu_residency::ResourceOwnership::CompositorOwned,
                    crate::gpu_residency::ResourceCoverage::Uninstrumented,
                )
            }
        }
    }

    pub(crate) fn direct_import_cache_diagnostics(
        &self,
    ) -> crate::gpu_residency::DirectImportCacheDiagnostics {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.direct_import_cache_diagnostics(),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Default::default(),
        }
    }

    #[cfg(feature="wallpaper-runtime")]
    pub(crate) fn service_wallpaper_selection(&mut self,output:u64,background:Option<(u32,u32,u32)>)->bool{
        match self{
            Self::AtomicEglGbm(s)=>s.service_wallpaper_selection(output,background),
            Self::NativeEglGbm(s)=>s.service_wallpaper_selection(output,background),
            _=>{if let Some(b)=crate::egl_renderer::wallpaper::managed::binding(output){b.acknowledge();}false}
        }
    }
    #[cfg(feature = "wallpaper-runtime")]
    pub(crate) fn service_wallpaper_pointer(
        &mut self,
        output: u64,
        sample: crate::egl_renderer::wallpaper::PointerSample,
        dispatch: crate::egl_renderer::wallpaper::PointerDispatch,
    ) -> bool {
        match self {
            Self::AtomicEglGbm(scanout) => {
                scanout.service_wallpaper_pointer(output, sample, dispatch)
            }
            Self::NativeEglGbm(scanout) => {
                scanout.service_wallpaper_pointer(output, sample, dispatch)
            }
            _ => false,
        }
    }

    pub(crate) fn set_gpu_memory_pressure(
        &mut self,
        level: crate::gpu_residency::GpuMemoryPressure,
        now: std::time::Instant,
    ) -> bool {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.set_gpu_memory_pressure(level, now),
            Self::NativeEglGbm(scanout) => {
                scanout.set_gpu_memory_pressure(level, now);
                true
            }
            Self::Gbm(_) | Self::Dumb(_) => true,
        }
    }

    pub(crate) fn next_effect_scratch_maintenance_deadline(&self) -> Option<std::time::Instant> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.next_effect_scratch_maintenance_deadline(),
            Self::NativeEglGbm(scanout) => scanout.next_effect_scratch_maintenance_deadline(),
            Self::Gbm(_) | Self::Dumb(_) => None,
        }
    }

    pub(crate) fn maintain_effect_scratch(&mut self, now: std::time::Instant) -> io::Result<()> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.maintain_effect_scratch(now),
            Self::NativeEglGbm(scanout) => scanout.maintain_effect_scratch(now),
            Self::Gbm(_) | Self::Dumb(_) => Ok(()),
        }
    }

    pub(crate) fn effect_scratch_residency_snapshot(
        &self,
    ) -> Option<crate::gpu_residency::EffectScratchResidencyLiveSnapshot> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.effect_scratch_residency_snapshot(),
            Self::NativeEglGbm(scanout) => Some(scanout.effect_scratch_residency_snapshot()),
            Self::Gbm(_) | Self::Dumb(_) => None,
        }
    }

    pub(crate) fn invalidate_direct_validation_cache(&mut self) {
        if let Self::AtomicEglGbm(scanout) = self {
            scanout.invalidate_direct_validation_cache();
        }
    }

    pub(crate) fn disarm_drm_cleanup(&mut self) {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.disarm_drm_cleanup(),
            Self::NativeEglGbm(scanout) => scanout.disarm_drm_cleanup(),
            Self::Gbm(scanout) => scanout.disarm_drm_cleanup(),
            Self::Dumb(framebuffer) => framebuffer.drm_cleanup_armed = false,
        }
    }

    pub(crate) fn ready_frame_queued(&self) -> bool {
        match self {
            Self::AtomicEglGbm(scanout) => scanout
                .swapchain()
                .is_ok_and(|swapchain| swapchain.ready_slot().is_some()),
            Self::NativeEglGbm(scanout) => scanout.ready_frame_queued(),
            Self::Gbm(scanout) => scanout.ready_frame_queued(),
            Self::Dumb(_) => false,
        }
    }

    pub(crate) fn explicit_output_swapchain(&self) -> Option<&AtomicOutputSwapchain> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.swapchain().ok(),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => None,
        }
    }

    pub(crate) fn explicit_presented_direct_ownership(&self) -> Option<&DirectPrimaryOwnership> {
        match self {
            Self::AtomicEglGbm(scanout) => Some(scanout.presented_direct_ownership()),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => None,
        }
    }

    pub(crate) fn compatibility_framebuffer_id(&self) -> Option<u32> {
        match self {
            Self::NativeEglGbm(scanout) if scanout.ready_frame_queued() => Some(scanout.fb_id()),
            Self::Gbm(scanout) if scanout.ready_frame_queued() => Some(scanout.fb_id()),
            Self::AtomicEglGbm(_) | Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => None,
        }
    }

    pub(crate) fn output_render_in_progress(&self) -> bool {
        match self {
            Self::AtomicEglGbm(scanout) => scanout
                .swapchain()
                .is_ok_and(|swapchain| swapchain.rendering_slot().is_some()),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => false,
        }
    }

    pub(crate) fn render_target_available(&self) -> bool {
        self.render_target_available_for(NativeOutputPacingMode::PredictiveTriple)
    }

    pub(crate) fn render_target_available_for(&self, pacing_mode: NativeOutputPacingMode) -> bool {
        self.render_target_available_for_limit(
            u8::from(pacing_mode == NativeOutputPacingMode::PredictiveTriple) + 1,
        )
    }

    pub(crate) fn render_target_available_for_limit(&self, future_primary_limit: u8) -> bool {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.swapchain().is_ok_and(|swapchain| {
                swapchain.render_target_available_for_limit(future_primary_limit)
            }),
            Self::NativeEglGbm(scanout) => scanout.render_target_available(),
            Self::Gbm(scanout) => scanout.render_target_available(),
            Self::Dumb(_) => true,
        }
    }

    pub(crate) fn buffer_snapshot(&self) -> NativeScanoutBufferSnapshot {
        match self {
            Self::AtomicEglGbm(scanout) => {
                let swapchain = scanout.swapchain().ok();
                NativeScanoutBufferSnapshot {
                    backend: NativeScanoutKind::AtomicEglGbmExplicit,
                    capacity: Some(EXPLICIT_OUTPUT_SLOT_CAPACITY),
                    current: swapchain.map(|state| usize::from(state.current().get())),
                    pending: swapchain
                        .and_then(AtomicOutputSwapchain::pending_slot)
                        .map(|slot| usize::from(slot.get())),
                    ready: swapchain
                        .and_then(AtomicOutputSwapchain::ready_slot)
                        .map(|slot| usize::from(slot.get())),
                    free_count: swapchain.map(AtomicOutputSwapchain::free_slot_count),
                    gbm_surface_has_free_buffers: None,
                }
            }
            Self::NativeEglGbm(scanout) => NativeScanoutBufferSnapshot {
                backend: NativeScanoutKind::NativeEglGbmOpaqueCompatibility,
                capacity: None,
                current: None,
                pending: None,
                ready: None,
                free_count: None,
                gbm_surface_has_free_buffers: Some(scanout.surface.has_free_buffers()),
            },
            Self::Gbm(scanout) => {
                let occupied = [
                    Some(scanout.current_index),
                    scanout.worker_queued_index.map(|(_, index)| index),
                    scanout.pending_index,
                    scanout.ready_index,
                ]
                .into_iter()
                .flatten()
                .collect::<std::collections::BTreeSet<_>>()
                .len();
                NativeScanoutBufferSnapshot {
                    backend: NativeScanoutKind::GbmCpuWritePageFlip,
                    capacity: Some(scanout.buffers.len()),
                    current: Some(scanout.current_index),
                    pending: scanout.pending_index,
                    ready: scanout.ready_index,
                    free_count: Some(scanout.buffers.len().saturating_sub(occupied)),
                    gbm_surface_has_free_buffers: None,
                }
            }
            Self::Dumb(_) => NativeScanoutBufferSnapshot {
                backend: NativeScanoutKind::DumbFramebuffer,
                capacity: Some(1),
                current: Some(0),
                pending: None,
                ready: None,
                free_count: Some(0),
                gbm_surface_has_free_buffers: None,
            },
        }
    }

    pub(crate) fn pending_page_flip_token(&self) -> Option<u64> {
        match self {
            Self::AtomicEglGbm(scanout) => {
                let composited = scanout.swapchain().ok().and_then(|swapchain| {
                    AtomicOutputSwapchain::pending_token(swapchain)
                        .or_else(|| AtomicOutputSwapchain::worker_queued_token(swapchain))
                });
                let direct = scanout.direct_scanout_pending_token();
                debug_assert!(!(composited.is_some() && direct.is_some()));
                composited.or(direct).map(PageFlipToken::get)
            }
            Self::NativeEglGbm(scanout) => scanout
                .page_flip
                .pending_token()
                .or_else(|| scanout.worker_queued.as_ref().map(|(token, _)| *token))
                .map(PageFlipToken::get),
            Self::Gbm(scanout) => scanout
                .page_flip
                .pending_token()
                .or_else(|| scanout.worker_queued_index.map(|(token, _)| token))
                .map(PageFlipToken::get),
            Self::Dumb(_) => None,
        }
    }

    pub(crate) fn dmabuf_feedback(&self) -> EglGlesDmabufFeedback {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.dmabuf_feedback(),
            Self::NativeEglGbm(scanout) => scanout.dmabuf_feedback.clone(),
            Self::Gbm(_) | Self::Dumb(_) => EglGlesDmabufFeedback::new(Vec::new()),
        }
    }

    pub(crate) fn dmabuf_main_device(&self) -> Option<u64> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.dmabuf_main_device(),
            Self::NativeEglGbm(scanout) => scanout.dmabuf_main_device,
            Self::Gbm(_) | Self::Dumb(_) => None,
        }
    }

    pub(crate) fn dmabuf_main_device_path(&self) -> Option<String> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.dmabuf_main_device_path(),
            Self::NativeEglGbm(scanout) => scanout.dmabuf_main_device_path.clone(),
            Self::Gbm(_) | Self::Dumb(_) => None,
        }
    }

    pub(crate) fn dmabuf_egl_vendor(&self) -> Option<&str> {
        match self {
            Self::AtomicEglGbm(scanout) => Some(scanout.dmabuf_egl_vendor()),
            Self::NativeEglGbm(scanout) => Some(&scanout.dmabuf_egl_vendor),
            Self::Gbm(_) | Self::Dumb(_) => None,
        }
    }

    pub(crate) fn dmabuf_scanout_target_device(&self) -> Option<u64> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout
                .dmabuf_scanout_capabilities()
                .map(|capabilities| capabilities.drm_device),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => None,
        }
    }

    pub(crate) fn dmabuf_scanout_capabilities(&self) -> Option<DirectScanoutFeedbackCapabilities> {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.dmabuf_scanout_capabilities(),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => None,
        }
    }

    pub(crate) fn dmabuf_kms_preferred_state(
        &self,
    ) -> oblivion_one::compositor::DmabufKmsPreferredState {
        match self {
            Self::AtomicEglGbm(scanout) => scanout.dmabuf_kms_preferred_state(),
            Self::NativeEglGbm(_) | Self::Gbm(_) | Self::Dumb(_) => Default::default(),
        }
    }
}

fn material_capabilities_for_scanout_kind(
    kind: NativeScanoutKind,
) -> oblivion_one::material::MaterialCapabilities {
    match kind {
        NativeScanoutKind::AtomicEglGbmExplicit
        | NativeScanoutKind::NativeEglGbmOpaqueCompatibility => {
            oblivion_one::material::MaterialCapabilities::full()
        }
        NativeScanoutKind::GbmCpuWritePageFlip
        | NativeScanoutKind::DumbFramebuffer
        | NativeScanoutKind::Unavailable => {
            oblivion_one::material::MaterialCapabilities::unavailable()
        }
    }
}

fn material_program_rendering_available_for_scanout_kind(kind: NativeScanoutKind) -> bool {
    matches!(
        kind,
        NativeScanoutKind::AtomicEglGbmExplicit
            | NativeScanoutKind::NativeEglGbmOpaqueCompatibility
    )
}

#[cfg(test)]
mod material_capability_tests {
    use super::{
        NativeScanoutKind, material_capabilities_for_scanout_kind,
        material_program_rendering_available_for_scanout_kind,
    };
    use oblivion_one::material::MaterialCapabilities;

    #[test]
    fn material_capabilities_match_native_scanout_kind() {
        assert_eq!(
            material_capabilities_for_scanout_kind(NativeScanoutKind::AtomicEglGbmExplicit),
            MaterialCapabilities::full()
        );
        assert_eq!(
            material_capabilities_for_scanout_kind(
                NativeScanoutKind::NativeEglGbmOpaqueCompatibility
            ),
            MaterialCapabilities::full()
        );
        assert_eq!(
            material_capabilities_for_scanout_kind(NativeScanoutKind::GbmCpuWritePageFlip),
            MaterialCapabilities::unavailable()
        );
        assert_eq!(
            material_capabilities_for_scanout_kind(NativeScanoutKind::DumbFramebuffer),
            MaterialCapabilities::unavailable()
        );
        assert_eq!(
            material_capabilities_for_scanout_kind(NativeScanoutKind::Unavailable),
            MaterialCapabilities::unavailable()
        );
    }

    #[test]
    fn material_program_rendering_availability_matches_native_scanout_kind() {
        assert!(material_program_rendering_available_for_scanout_kind(
            NativeScanoutKind::AtomicEglGbmExplicit
        ));
        assert!(material_program_rendering_available_for_scanout_kind(
            NativeScanoutKind::NativeEglGbmOpaqueCompatibility
        ));
        assert!(!material_program_rendering_available_for_scanout_kind(
            NativeScanoutKind::GbmCpuWritePageFlip
        ));
        assert!(!material_program_rendering_available_for_scanout_kind(
            NativeScanoutKind::DumbFramebuffer
        ));
        assert!(!material_program_rendering_available_for_scanout_kind(
            NativeScanoutKind::Unavailable
        ));
    }
}
