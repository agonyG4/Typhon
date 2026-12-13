//! Reactor-side scheduling for optional GPU-normalized client cursors.
//! The render worker owns GPU completion; this state owns only a duplicated
//! readiness descriptor and the exact output/attachment identity.
use super::*;
use crate::native_output::{
    output::cursor_gpu_pool::CursorGpuSource,
    scanout::{CursorGpuJobIdentity, CursorGpuWorkerCommand, CursorGpuWorkerOutcome},
};
use std::os::fd::{AsRawFd, OwnedFd};

#[derive(Default)]
pub(super) struct CursorGpuSchedule {
    attempted: Option<(OutputEpochId, NativeCursorImageKey)>,
    pending: Option<CursorGpuPending>,
}

struct CursorGpuPending {
    identity: CursorGpuJobIdentity,
    phase: CursorGpuPhase,
}
enum CursorGpuPhase {
    Source {
        source: CursorGpuSource,
        token: Option<ReactorToken>,
    },
    Command,
    Fence {
        fd: OwnedFd,
        token: ReactorToken,
    },
    PollReady {
        drain: bool,
    },
}

impl CursorGpuSchedule {
    fn clear_fence(
        pending: &mut CursorGpuPending,
        event_loop: &mut NativeEventLoop,
        drain: bool,
    ) -> io::Result<()> {
        if let CursorGpuPhase::Fence { token, .. } = &pending.phase {
            event_loop.unregister(*token)?;
        }
        pending.phase = CursorGpuPhase::PollReady { drain };
        Ok(())
    }
}

fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_CURSOR_GPU_NORMALIZATION").is_none_or(|v| v == "1")
    })
}

fn fence_ready(fd: &OwnedFd) -> io::Result<bool> {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let ready = unsafe { libc::poll(&mut poll, 1, 0) };
    if ready < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(error);
    }
    Ok(ready > 0 && poll.revents != 0)
}

impl NativeRuntime {
    fn cursor_gpu_policy_allowed(&self) -> bool {
        enabled()
            && super::presentation_cursor::cursor_dmabuf_enabled()
            && self.session.permits_output()
            && self.shutdown.is_running()
            && !self.display_power.off()
            && self.parked_head_count() == 0
            && !self.head.render_worker_admission_stopped
            && self.head.modern_color.is_none()
            && self.head.kms_commit_worker.is_some()
            && self.head.kms_commit_worker_transport
                == crate::native_output::kms_worker::KmsCommitWorkerTransport::Worker
            && self.head.scanout.render_worker_active()
            && self.cursor_preference != NativeCursorPreference::Software
            && self.cursor_scheduling_policy != NativeCursorSchedulingPolicy::Software
            && self.head.confirmed_kms_presentation.mode == OutputPresentationMode::Vsync
            && self
                .head
                .atomic_cursor
                .as_ref()
                .is_some_and(|cursor| cursor.dmabuf_import_allowed())
    }

    fn cursor_gpu_live_key(&self) -> Option<NativeCursorImageKey> {
        if !self.cursor_gpu_policy_allowed() {
            return None;
        }
        let cursor = self.head.atomic_cursor.as_ref()?;
        let (client, _, visible) = super::presentation_cursor::resolve_native_cursor_visibility(
            &self.server,
            &self.input_state,
        );
        let client = client?;
        if !visible || client.surface.dmabuf_handle().is_none() {
            return None;
        }
        Some(
            NativeCursorImageKey::for_surface_at_output_scale_for_output(
                cursor.output_id,
                client.surface,
                client.hotspot_x,
                client.hotspot_y,
                cursor.output_scale_milli(),
            ),
        )
    }

    fn cursor_gpu_identity_current(&self, identity: CursorGpuJobIdentity) -> bool {
        identity.output_epoch == self.head.output_epoch
            && self.cursor_gpu_live_key() == Some(identity.key)
    }

    /// Called at the final reactor idle boundary, or on worker/fence wakes.
    /// Never schedule ahead of an already admitted scene render.
    pub(super) fn service_cursor_gpu_schedule(&mut self, allow_new: bool) -> NativeResult<()> {
        if !enabled() && self.head.cursor_gpu_schedule.pending.is_none() {
            return Ok(());
        }
        let allow_new = allow_new && self.render_auxiliary_window(
            super::scene_liveness::RenderAuxiliaryClass::CursorNormalization,
            monotonic_now_ns()?, false,
        );
        let current = self
            .head
            .cursor_gpu_schedule
            .pending
            .as_ref()
            .map(|p| self.cursor_gpu_identity_current(p.identity))
            .unwrap_or(false);
        // A pending producer fence owns only a read reservation, not GPU
        // execution. Cancel it immediately when its semantic identity changes.
        if self
            .head
            .cursor_gpu_schedule
            .pending
            .as_ref()
            .is_some_and(|p| matches!(p.phase, CursorGpuPhase::Source { .. }))
        {
            let mut pending = self.head.cursor_gpu_schedule.pending.take().unwrap();
            let CursorGpuPhase::Source { source, token } = &mut pending.phase else {
                unreachable!()
            };
            if !current {
                if let Some(token) = token.take() {
                    self.event_loop.unregister(token)?;
                }
                self.head.cursor_gpu_schedule.attempted = None;
                return Ok(());
            }
            if let Some(registered) = *token {
                match fence_ready(&source.acquire) {
                    Ok(false) => {
                        self.head.cursor_gpu_schedule.pending = Some(pending);
                        return Ok(());
                    }
                    Ok(true) => {
                        self.event_loop.unregister(registered)?;
                        *token = None;
                    }
                    Err(_) => {
                        self.event_loop.unregister(registered)?;
                        return Ok(());
                    }
                }
            }
            if !allow_new
                || self.head.scanout.render_worker_busy()
                || self.queued_redraw_requested
                || self.head.frame_scheduler.visual_work_queued()
            {
                self.head.cursor_gpu_schedule.pending = Some(pending);
                return Ok(());
            }
            let CursorGpuPhase::Source { source, .. } = pending.phase else {
                unreachable!()
            };
            return self.submit_cursor_gpu_source(pending.identity, source);
        }
        if let Some(pending) = self.head.cursor_gpu_schedule.pending.as_mut() {
            if let CursorGpuPhase::Fence { fd, .. } = &pending.phase {
                match fence_ready(fd) {
                    Ok(true) => {
                        CursorGpuSchedule::clear_fence(pending, &mut self.event_loop, false)?
                    }
                    Ok(false) => {}
                    Err(_) => CursorGpuSchedule::clear_fence(pending, &mut self.event_loop, true)?,
                }
            }
            let CursorGpuPhase::PollReady { drain } = pending.phase else {
                return Ok(());
            };
            if self.head.scanout.render_worker_busy() {
                return Ok(());
            }
            let command = if drain {
                CursorGpuWorkerCommand::Drain {
                    identity: pending.identity,
                }
            } else {
                CursorGpuWorkerCommand::Poll {
                    identity: pending.identity,
                    cancel: !current,
                }
            };
            if let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut *self.head.scanout
                && explicit.try_dispatch_cursor_gpu(command).is_ok()
            {
                pending.phase = CursorGpuPhase::Command;
            }
            return Ok(());
        }
        if !allow_new
            || self.head.scanout.render_worker_busy()
            || self.queued_redraw_requested
            || self.head.pending_render_worker_completion.is_some()
            || self.head.frame_scheduler.visual_work_queued()
        {
            return Ok(());
        }
        let Some(key) = self.cursor_gpu_live_key() else {
            return Ok(());
        };
        let epoch = self.head.output_epoch;
        if self.head.cursor_gpu_schedule.attempted == Some((epoch, key)) {
            return Ok(());
        }
        let cursor = self.head.atomic_cursor.as_ref().unwrap();
        if cursor.client_image_matches(key) {
            return Ok(());
        }
        let (client, _, _) = super::presentation_cursor::resolve_native_cursor_visibility(
            &self.server,
            &self.input_state,
        );
        let Some(client) = client else {
            return Ok(());
        };
        // Direct DMA-BUF import takes priority. Normalize only layouts that
        // the direct path cannot represent, after software fallback was selected.
        if !cursor.client_image_failure_matches(key)
            || cursor
                .qualify_client_dmabuf(client.surface, (client.hotspot_x, client.hotspot_y))
                .is_ok()
        {
            return Ok(());
        }
        let source = CursorGpuSource::prepare(
            &self.server,
            client.surface,
            key,
            cursor.output_transform(),
            cursor.buffer_extent(),
        );
        let source = match source {
            Ok(source) => source,
            Err(error) => {
                self.head.cursor_gpu_schedule.attempted = Some((epoch, key));
                self.perf.log("native.cursor_gpu_worker", || {
                    vec![
                        NativePerfField::str("result", "source_rejected"),
                        NativePerfField::str("error", error.to_string()),
                    ]
                });
                return Ok(());
            }
        };
        let identity = CursorGpuJobIdentity {
            job_id: super::render_worker::next_render_worker_job_id()?,
            output_epoch: epoch,
            key,
        };
        // Readiness is event-driven for both source and completion fences.
        match fence_ready(&source.acquire) {
            Ok(true) => self.submit_cursor_gpu_source(identity, source),
            Ok(false) => {
                self.head.cursor_gpu_schedule.attempted = Some((epoch, key));
                match self
                    .event_loop
                    .register(source.acquire.as_raw_fd(), NativeEventSource::RenderWorker)
                {
                    Ok(token) => {
                        self.head.cursor_gpu_schedule.pending = Some(CursorGpuPending {
                            identity,
                            phase: CursorGpuPhase::Source {
                                source,
                                token: Some(token),
                            },
                        })
                    }
                    Err(error) => self.perf.log("native.cursor_gpu_worker", || {
                        vec![
                            NativePerfField::str("result", "source_fence_registration_failed"),
                            NativePerfField::str("error", error.to_string()),
                        ]
                    }),
                };
                Ok(())
            }
            Err(_) => {
                self.head.cursor_gpu_schedule.attempted = Some((epoch, key));
                Ok(())
            }
        }
    }

    fn submit_cursor_gpu_source(
        &mut self,
        identity: CursorGpuJobIdentity,
        source: CursorGpuSource,
    ) -> NativeResult<()> {
        let size = source.plan.geometry.physical_size;
        let size = oblivion_one::render_backend::buffer::BufferSize::new(size.width, size.height)
            .ok_or_else(|| io::Error::other("empty GPU cursor destination"))?;
        let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut *self.head.scanout else {
            return Ok(());
        };
        let reservation = match explicit.reserve_cursor_gpu_backing(&mut self.server, size) {
            Ok(reservation) => reservation,
            Err(error) => {
                self.head.cursor_gpu_schedule.attempted =
                    Some((identity.output_epoch, identity.key));
                self.perf.log("native.cursor_gpu_worker", || {
                    vec![
                        NativePerfField::str("result", "allocation_failed"),
                        NativePerfField::str("error", error.to_string()),
                    ]
                });
                return Ok(());
            }
        };
        if explicit
            .try_dispatch_cursor_gpu(CursorGpuWorkerCommand::Submit {
                identity,
                reservation,
                source,
            })
            .is_ok()
        {
            self.head.cursor_gpu_schedule.attempted = Some((identity.output_epoch, identity.key));
            self.head.cursor_gpu_schedule.pending = Some(CursorGpuPending {
                identity,
                phase: CursorGpuPhase::Command,
            });
        } else {
            // A full command lane did not acquire the source. Retry later
            // on an ordinary worker wake; never spin on the idle boundary.
            self.head.cursor_gpu_schedule.attempted = None;
        }
        Ok(())
    }

    pub(super) fn complete_cursor_gpu_job(
        &mut self,
        identity: CursorGpuJobIdentity,
        result: io::Result<CursorGpuWorkerOutcome>,
    ) -> NativeResult<()> {
        let Some(mut pending) = self.head.cursor_gpu_schedule.pending.take() else {
            return Err(io::Error::other("unexpected GPU cursor completion").into());
        };
        if pending.identity != identity || !matches!(pending.phase, CursorGpuPhase::Command) {
            self.head.cursor_gpu_schedule.pending = Some(pending);
            return Err(io::Error::other("GPU cursor completion identity mismatch").into());
        }
        match result {
            Ok(CursorGpuWorkerOutcome::Pending { fence }) => {
                if self.head.render_worker_admission_stopped {
                    pending.phase = CursorGpuPhase::PollReady { drain: true };
                } else {
                    pending.phase = match self
                        .event_loop
                        .register(fence.as_raw_fd(), NativeEventSource::RenderWorker)
                    {
                        Ok(token) => CursorGpuPhase::Fence { fd: fence, token },
                        Err(error) => {
                            self.perf.log("native.cursor_gpu_worker", || {
                                vec![
                                    NativePerfField::str("result", "fence_registration_failed"),
                                    NativePerfField::str("error", error.to_string()),
                                ]
                            });
                            CursorGpuPhase::PollReady { drain: true }
                        }
                    };
                }
                self.head.cursor_gpu_schedule.pending = Some(pending);
            }
            Ok(CursorGpuWorkerOutcome::Ready(prepared)) => {
                if self.cursor_gpu_identity_current(identity)
                    && prepared.lease.key == identity.key
                    && let Some(cursor) = self.head.atomic_cursor.as_mut()
                    && !cursor.client_image_matches(identity.key)
                    && cursor.install_imported_cursor(prepared).is_ok()
                {
                    // Ordinary cursor policy owns visibility and the software
                    // damage erase/hardware reveal transition.
                    self.queued_redraw_requested = true;
                    self.perf.log("native.cursor_gpu_worker", || {
                        vec![
                            NativePerfField::str("result", "installed"),
                            NativePerfField::u64("job_id", identity.job_id.get()),
                        ]
                    });
                }
            }
            Ok(CursorGpuWorkerOutcome::Cancelled) => {
                // Cancellation is not a capability rejection. The same
                // attachment can become visible again later in this epoch.
                self.head.cursor_gpu_schedule.attempted = None;
            }
            Err(error) => {
                self.perf.log("native.cursor_gpu_worker", || {
                    vec![
                        NativePerfField::str("result", "failed"),
                        NativePerfField::str("error", error.to_string()),
                    ]
                });
            }
        }
        Ok(())
    }

    /// Existing bounded session quiescence waits for this drain ACK, before
    /// the renderer or DRM generation can be replaced.
    pub(super) fn drain_cursor_gpu_for_quiescence(&mut self) -> NativeResult<bool> {
        let Some(pending) = self.head.cursor_gpu_schedule.pending.as_mut() else {
            return Ok(false);
        };
        if let CursorGpuPhase::Source { token, .. } = &mut pending.phase {
            if let Some(token) = token.take() {
                self.event_loop.unregister(token)?;
            }
            self.head.cursor_gpu_schedule.pending.take();
            self.head.cursor_gpu_schedule.attempted = None;
            return Ok(false);
        }
        if matches!(pending.phase, CursorGpuPhase::Command) {
            return Err(
                io::Error::other("cursor GPU command outstanding on quiesced worker").into(),
            );
        }
        CursorGpuSchedule::clear_fence(pending, &mut self.event_loop, true)?;
        let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut *self.head.scanout else {
            return Err(io::Error::other("GPU cursor worker disappeared").into());
        };
        explicit
            .try_dispatch_cursor_gpu(CursorGpuWorkerCommand::Drain {
                identity: pending.identity,
            })
            .map_err(|_| io::Error::other("cursor GPU drain admission failed"))?;
        pending.phase = CursorGpuPhase::Command;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;
    #[test]
    fn cursor_gpu_schedule_fence_probe_does_not_wait() {
        let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        assert!(raw >= 0);
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        assert!(!fence_ready(&fd).unwrap());
        let value = 1u64.to_ne_bytes();
        assert_eq!(unsafe { libc::write(raw, value.as_ptr().cast(), 8) }, 8);
        assert!(fence_ready(&fd).unwrap());
    }
}
