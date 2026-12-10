//! Bounded reusable linear ARGB storage for GPU-normalized cursor images.
//! The pool owns allocations, while a move-only render reservation or a
//! physical cursor lease pins each busy slot independently of the pool.
use super::{
    NativeCursorImageKey, cursor_dmabuf::CursorDmabufCandidate,
    cursor_dmabuf_lease::PreparedCursorDmabuf,
};
use crate::{
    egl_renderer::cursor_gpu::CursorGpuPlan,
    native_output::{
        output::DrmSessionGeneration,
        scanout::{DirectFramebufferCache, ImportedDirectFramebuffer, KmsBufferUse},
    },
};
use oblivion_one::{
    compositor::{OwnCompositorServer, RenderableSurface, SurfaceCommitSequence},
    native::sync_file::query_sync_file_info,
    render_backend::buffer::{
        BufferIdentity, BufferSize, DmabufBufferHandle, DmabufPlane, DmabufPlaneDescriptor,
        DrmFormat, DrmModifier,
    },
};
use std::{
    io,
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
};

const CAPACITY: usize = 3;
const MAX_EXTENT: u32 = 512;
const REJECTION_CAPACITY: usize = 8;

fn isolated_cursor_allocation_device(
    device: &gbm::Device<OwnedFd>,
) -> io::Result<gbm::Device<OwnedFd>> {
    use std::os::fd::AsRawFd;
    let card = std::fs::read_link(format!("/proc/self/fd/{}", device.as_fd().as_raw_fd()))?;
    let render = super::matching_render_node_for_card(
        &card,
        std::path::Path::new("/sys/class/drm"),
        std::path::Path::new("/dev/dri"),
    )
    .ok_or_else(|| io::Error::other("no matching render node for isolated cursor allocation"))?;
    let fd: OwnedFd = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(render)?
        .into();
    gbm::Device::new(fd)
}

fn permanent_allocation_rejection(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EINVAL) | Some(libc::EOPNOTSUPP)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CursorGpuBackingKind {
    Gles,
    #[cfg(feature = "vulkan-cursor")]
    Vulkan,
}

#[derive(Debug)]
pub(crate) struct CursorGpuBacking {
    kind: CursorGpuBackingKind,
    pub(super) framebuffer: Arc<ImportedDirectFramebuffer>,
    pub(super) buffer: DmabufBufferHandle,
    // A globally allocated identity prevents collisions in the shared FB cache.
    _identity: BufferIdentity,
}

#[derive(Debug)]
pub(crate) struct CursorGpuPool {
    generation: DrmSessionGeneration,
    slots: Vec<Arc<CursorGpuBacking>>,
    rejected_extents: Vec<BufferSize>,
}

#[derive(Debug)]
pub(crate) struct CursorGpuReservation {
    backing: Arc<CursorGpuBacking>,
}

impl CursorGpuPool {
    pub(crate) fn new(generation: DrmSessionGeneration) -> Self {
        Self {
            generation,
            slots: Vec::with_capacity(CAPACITY),
            rejected_extents: Vec::new(),
        }
    }

    pub(crate) fn reserve_gbm(
        &mut self,
        generation: DrmSessionGeneration,
        size: BufferSize,
        device: &gbm::Device<OwnedFd>,
        server: &mut OwnCompositorServer,
        cache: &mut DirectFramebufferCache,
    ) -> io::Result<CursorGpuReservation> {
        if cache.drm_session_generation() != generation {
            return Err(io::Error::other(
                "cursor pool framebuffer cache belongs to another DRM session",
            ));
        }
        if generation != self.generation {
            return Err(io::Error::other("stale cursor pool generation"));
        }
        let direct = self.reserve_gbm_kind(
            generation,
            size,
            device,
            server,
            cache,
            CursorGpuBackingKind::Gles,
        );
        #[cfg(feature = "vulkan-cursor")]
        if std::env::var_os("TYPHON_CURSOR_VULKAN_TRANSFER").is_none_or(|v| v == "1")
            && self.rejected_extents.contains(&size)
            && direct
                .as_ref()
                .err()
                .is_some_and(permanent_allocation_rejection)
        {
            return self.reserve_gbm_kind(
                generation,
                size,
                device,
                server,
                cache,
                CursorGpuBackingKind::Vulkan,
            );
        }
        direct
    }

    fn reserve_gbm_kind(
        &mut self,
        generation: DrmSessionGeneration,
        size: BufferSize,
        device: &gbm::Device<OwnedFd>,
        server: &mut OwnCompositorServer,
        cache: &mut DirectFramebufferCache,
        kind: CursorGpuBackingKind,
    ) -> io::Result<CursorGpuReservation> {
        if kind == CursorGpuBackingKind::Gles && self.rejected_extents.contains(&size) {
            return Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP));
        }
        let mut rejected = false;
        let result = self.reserve_with_kind(generation, size, kind, || {
            let flags = match kind {
                CursorGpuBackingKind::Gles => {
                    gbm::BufferObjectFlags::SCANOUT | gbm::BufferObjectFlags::RENDERING
                }
                #[cfg(feature = "vulkan-cursor")]
                CursorGpuBackingKind::Vulkan => gbm::BufferObjectFlags::SCANOUT,
            };
            // A dup of the KMS file shares the GEM handle namespace.
            // Allocating on a separately opened render node avoids closing
            // the same GEM handle that the framebuffer cache just imported.
            let allocation_device = isolated_cursor_allocation_device(device)?;
            let bo = allocation_device
                .create_buffer_object_with_modifiers2::<()>(
                    size.width,
                    size.height,
                    gbm::Format::Argb8888,
                    std::iter::once(gbm::Modifier::from(DrmModifier::LINEAR.0)),
                    flags,
                )
                .inspect_err(|error| rejected = permanent_allocation_rejection(error))?;
            let identity = server
                .allocate_internal_buffer_identity()
                .ok_or_else(|| io::Error::other("cursor buffer identity exhausted"))?;
            if bo.plane_count() != 1
                || bo.width() != size.width
                || bo.height() != size.height
                || bo.format() != gbm::Format::Argb8888
                || u64::from(bo.modifier()) != DrmModifier::LINEAR.0
            {
                return Err(io::Error::other(
                    "GBM did not allocate the requested linear ARGB cursor",
                ));
            }
            let fd = bo
                .fd_for_plane(0)
                .map_err(|_| io::Error::other("cursor GBM export failed"))?;
            let buffer = DmabufBufferHandle::new(
                size,
                DrmFormat::Argb8888,
                vec![DmabufPlane::new(
                    fd,
                    DmabufPlaneDescriptor {
                        plane_index: 0,
                        offset: bo.offset(0),
                        stride: bo.stride_for_plane(0),
                        modifier: DrmModifier::LINEAR,
                    },
                )],
            )
            .map_err(|error| io::Error::other(format!("invalid GBM cursor backing: {error:?}")))?;
            let (framebuffer, _) = cache.get_or_import_cursor(&identity, &buffer)?;
            // The exported DMA-BUF and GEM import retain the kernel storage;
            // GBM's local handle need not cross the render-thread boundary.
            Ok(CursorGpuBacking {
                kind,
                framebuffer,
                buffer,
                _identity: identity,
            })
        });
        if rejected && kind == CursorGpuBackingKind::Gles {
            self.remember_rejected_extent(size);
        }
        result
    }

    fn remember_rejected_extent(&mut self, size: BufferSize) {
        if self.rejected_extents.contains(&size) {
            return;
        }
        if self.rejected_extents.len() == REJECTION_CAPACITY {
            self.rejected_extents.remove(0);
        }
        self.rejected_extents.push(size);
    }

    #[cfg(test)]
    fn reserve_with(
        &mut self,
        generation: DrmSessionGeneration,
        size: BufferSize,
        allocate: impl FnOnce() -> io::Result<CursorGpuBacking>,
    ) -> io::Result<CursorGpuReservation> {
        self.reserve_with_kind(generation, size, CursorGpuBackingKind::Gles, allocate)
    }

    fn reserve_with_kind(
        &mut self,
        generation: DrmSessionGeneration,
        size: BufferSize,
        kind: CursorGpuBackingKind,
        allocate: impl FnOnce() -> io::Result<CursorGpuBacking>,
    ) -> io::Result<CursorGpuReservation> {
        if generation != self.generation
            || size.width == 0
            || size.height == 0
            || size.width > MAX_EXTENT
            || size.height > MAX_EXTENT
        {
            return Err(io::Error::other("invalid cursor pool generation or extent"));
        }
        if let Some(slot) = self.slots.iter().find(|slot| {
            Arc::strong_count(slot) == 1 && slot.buffer.size() == size && slot.kind == kind
        }) {
            return Ok(CursorGpuReservation {
                backing: slot.clone(),
            });
        }
        let replacement = self
            .slots
            .iter()
            .position(|slot| Arc::strong_count(slot) == 1);
        if replacement.is_none() && self.slots.len() == CAPACITY {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        // Allocate before replacing idle storage. Allocation failure leaves
        // the existing pool intact and cannot evict a pinned image.
        let backing = Arc::new(allocate()?);
        if backing.buffer.size() != size || backing.kind != kind {
            return Err(io::Error::other("cursor allocation size mismatch"));
        }
        if let Some(index) = replacement {
            self.slots[index] = backing.clone();
        } else {
            self.slots.push(backing.clone());
        }
        Ok(CursorGpuReservation { backing })
    }

    pub(crate) fn disarm_drm_cleanup(&self) {
        for slot in &self.slots {
            slot.framebuffer.disarm_drm_cleanup();
        }
    }
}

/// Exact client attachment and implicit read dependency. The same physical
/// ownership registry used by direct scanout blocks premature wl_buffer release.
#[derive(Debug)]
pub(crate) struct CursorGpuSource {
    pub(crate) key: NativeCursorImageKey,
    pub(crate) plan: CursorGpuPlan,
    pub(crate) buffer: DmabufBufferHandle,
    pub(crate) acquire: OwnedFd,
    _use_guard: KmsBufferUse,
}

impl CursorGpuSource {
    pub(crate) fn prepare(
        server: &OwnCompositorServer,
        surface: &RenderableSurface,
        key: NativeCursorImageKey,
        output_transform: u32,
        extent: (u32, u32),
    ) -> io::Result<Self> {
        if key
            != NativeCursorImageKey::for_surface_at_output_scale_for_output(
                key.output_id,
                surface,
                key.hotspot_x,
                key.hotspot_y,
                key.output_scale_milli,
            )
        {
            return Err(io::Error::other("stale GPU cursor attachment"));
        }
        let plan = CursorGpuPlan::for_surface(
            surface,
            (key.hotspot_x, key.hotspot_y),
            f64::from(key.output_scale_milli) / 1000.0,
            output_transform,
            extent,
        )?;
        let buffer = surface
            .dmabuf_handle()
            .ok_or_else(|| io::Error::other("missing cursor DMA-BUF"))?;
        let [plane] = buffer.planes() else {
            return Err(io::Error::other("cursor requires one source plane"));
        };
        let use_guard = server
            .acquire_cursor_kms_buffer_use(
                key.surface_id,
                key.buffer_id,
                SurfaceCommitSequence(key.commit_sequence),
            )
            .ok_or_else(|| io::Error::other("cursor source release ownership unavailable"))?;
        let acquire = super::cursor_dmabuf_lease::export_read_sync_file(plane.fd())?;
        Ok(Self {
            key,
            plan,
            buffer: buffer.clone(),
            acquire,
            _use_guard: use_guard,
        })
    }
}

impl CursorGpuReservation {
    #[cfg(feature = "vulkan-cursor")]
    pub(crate) fn kind(&self) -> CursorGpuBackingKind {
        self.backing.kind
    }

    /// A Vulkan submission owns the GLES intermediate too. An uncertain
    /// submission is never reported as an ordinary safely reusable failure.
    #[cfg(feature = "vulkan-cursor")]
    pub(crate) fn render_vulkan_with(
        self,
        source: CursorGpuSource,
        intermediate: DmabufBufferHandle,
        normalize: impl FnOnce(
            &CursorGpuSource,
            &DmabufBufferHandle,
            &DmabufBufferHandle,
        ) -> Result<
            OwnedFd,
            oblivion_one::render_backend::vulkan_yuv::cursor_transfer::CursorTransferError,
        >,
    ) -> io::Result<PendingCursorGpuImage> {
        use oblivion_one::render_backend::vulkan_yuv::cursor_transfer::CursorTransferError;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            normalize(&source, &intermediate, self.destination())
        }));
        let fence = match result {
            Ok(Ok(fence)) => fence,
            Ok(Err(CursorTransferError::Rejected(message))) => {
                return Err(io::Error::other(message));
            }
            Ok(Err(CursorTransferError::CompletionUncertain(message))) => {
                std::mem::forget((self, source, intermediate));
                return Err(io::Error::other(message));
            }
            Err(panic) => {
                std::mem::forget((self, source, intermediate));
                std::panic::resume_unwind(panic)
            }
        };
        Ok(PendingCursorGpuImage {
            resources: Some(PendingResources {
                source,
                backing: self.backing,
                fence: Arc::new(fence),
                _intermediate: Some(intermediate),
            }),
        })
    }
    pub(crate) fn destination(&self) -> &DmabufBufferHandle {
        &self.backing.buffer
    }

    /// Call only on the owning EGL thread. On success the source owner and
    /// reservation transfer together into the completion ticket.
    pub(crate) fn render(
        self,
        source: CursorGpuSource,
        egl: &crate::egl_renderer::EglInstance,
        display: khronos_egl::Display,
        gl: &glow::Context,
        image_target: crate::egl_renderer::GlEglImageTargetTexture2DOes,
        fences: crate::egl_renderer::native_fence::NativeFenceFunctions,
        shader: &mut Option<crate::egl_renderer::cursor_gpu::CursorGpuShader>,
    ) -> io::Result<PendingCursorGpuImage> {
        self.render_with(source, |source, destination| {
            crate::egl_renderer::cursor_gpu::normalize_cursor_dmabuf(
                egl,
                display,
                gl,
                image_target,
                fences,
                shader,
                source.plan,
                &source.buffer,
                destination,
                source.acquire.as_fd(),
            )
        })
    }

    fn render_with(
        self,
        source: CursorGpuSource,
        normalize: impl FnOnce(&CursorGpuSource, &DmabufBufferHandle) -> io::Result<OwnedFd>,
    ) -> io::Result<PendingCursorGpuImage> {
        // normalize_cursor_dmabuf drains issued GPU work on errors. Do not
        // pass callbacks which return errors with outstanding untracked work.
        let fence = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            normalize(&source, self.destination())
        })) {
            Ok(result) => result?,
            Err(panic) => {
                // A panic may interrupt fence export after GPU submission.
                // Do not return either backing or the client release guard.
                std::mem::forget((self, source));
                std::panic::resume_unwind(panic)
            }
        };
        Ok(PendingCursorGpuImage {
            resources: Some(PendingResources {
                source,
                backing: self.backing,
                fence: Arc::new(fence),
                #[cfg(feature = "vulkan-cursor")]
                _intermediate: None,
            }),
        })
    }
}

#[derive(Debug)]
struct PendingResources {
    source: CursorGpuSource,
    backing: Arc<CursorGpuBacking>,
    fence: Arc<OwnedFd>,
    #[cfg(feature = "vulkan-cursor")]
    _intermediate: Option<DmabufBufferHandle>,
}

/// A cancelled image still owns both buffers until its GPU completion.
/// Poll this ticket on the reactor; it never waits for the GPU.
#[derive(Debug)]
pub(crate) struct PendingCursorGpuImage {
    resources: Option<PendingResources>,
}

impl PendingCursorGpuImage {
    #[cfg(feature = "vulkan-cursor")]
    pub(crate) fn uses_vulkan(&self) -> bool {
        self.resources
            .as_ref()
            .is_some_and(|r| r._intermediate.is_some())
    }
    pub(crate) fn completion_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.resources
            .as_ref()
            .expect("live cursor completion")
            .fence
            .as_fd()
    }

    pub(crate) fn try_finish(&mut self) -> io::Result<Option<PreparedCursorDmabuf>> {
        self.finish_with(|fd| query_sync_file_info(fd).map(|_| ()))
    }

    fn finish_with(
        &mut self,
        proof: impl FnOnce(std::os::fd::BorrowedFd<'_>) -> io::Result<()>,
    ) -> io::Result<Option<PreparedCursorDmabuf>> {
        let Some(resources) = self.resources.as_ref() else {
            return Ok(None);
        };
        match proof(resources.fence.as_fd()) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error),
        }
        let PendingResources {
            source,
            backing,
            fence,
            ..
        } = self.resources.take().unwrap();
        let candidate = CursorDmabufCandidate {
            geometry: source.plan.geometry,
            plane: backing.buffer.planes()[0].descriptor(),
        };
        // GPU completion ends the client read. The destination stays pinned
        // separately until all queued/submitted/presented cursor uses retire.
        Ok(Some(PreparedCursorDmabuf::from_gpu_completed(
            source.key, candidate, backing, fence,
        )))
    }

    /// Used only after the owning renderer has explicitly drained its GPU
    /// work (including failed fences). Discard, never present, that image.
    pub(crate) fn discard_after_renderer_quiescence(mut self) {
        self.resources.take();
    }
}

impl Drop for PendingCursorGpuImage {
    fn drop(&mut self) {
        let Some(resources) = self.resources.take() else {
            return;
        };
        if query_sync_file_info(resources.fence.as_fd()).is_err() {
            // Fail closed, consistent with existing unproven KMS teardown.
            // Production wiring must drain/reap tickets before destroying
            // the pool. Never silently recycle unproven GPU storage.
            eprintln!(
                "cursor GPU completion lost without retirement proof; quarantining backing and client use"
            );
            std::mem::forget(resources);
        }
    }
}

#[cfg(all(test, feature = "vulkan-cursor-qualification"))]
pub(crate) use tests::qualification_cursor_transfer_fixture;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_output::scanout::{
        DirectFramebufferIo, ExplicitFramebufferDescriptor, KmsBufferOwners,
    };
    use oblivion_one::{
        cursor_geometry::{CursorHotspot, CursorSize},
        native::kms::FramebufferId,
        render_backend::buffer::BufferIdAllocator,
    };
    use std::{
        os::fd::BorrowedFd,
        sync::atomic::{AtomicU32, Ordering},
    };
    use wayland_server::protocol::wl_output::Transform;

    #[derive(Default)]
    struct FakeIo(AtomicU32);
    impl DirectFramebufferIo for FakeIo {
        fn prime_fd_to_handle(&self, _: BorrowedFd<'_>) -> io::Result<u32> {
            Ok(self.0.fetch_add(1, Ordering::Relaxed) + 1)
        }
        fn add_framebuffer(&self, _: &ExplicitFramebufferDescriptor) -> io::Result<FramebufferId> {
            Ok(FramebufferId::new(self.0.fetch_add(1, Ordering::Relaxed) + 1).unwrap())
        }
        fn remove_framebuffer(&self, _: FramebufferId) -> io::Result<()> {
            Ok(())
        }
        fn gem_close(&self, _: u32) -> io::Result<()> {
            Ok(())
        }
    }
    fn fake_backing(
        ids: &mut BufferIdAllocator,
        cache: &mut DirectFramebufferCache,
        size: BufferSize,
    ) -> io::Result<CursorGpuBacking> {
        let identity = ids.allocate().unwrap();
        let buffer = DmabufBufferHandle::new(
            size,
            DrmFormat::Argb8888,
            vec![DmabufPlane::new(
                std::fs::File::open("/dev/null")?.into(),
                DmabufPlaneDescriptor {
                    plane_index: 0,
                    offset: 0,
                    stride: size.width * 4,
                    modifier: DrmModifier::LINEAR,
                },
            )],
        )
        .unwrap();
        let (framebuffer, _) = cache.get_or_import_cursor(&identity, &buffer)?;
        Ok(CursorGpuBacking {
            kind: CursorGpuBackingKind::Gles,
            framebuffer,
            buffer,
            _identity: identity,
        })
    }

    #[cfg(feature = "vulkan-cursor-qualification")]
    pub(crate) fn qualification_cursor_transfer_fixture(
        source: DmabufBufferHandle,
        destination: DmabufBufferHandle,
        acquire: OwnedFd,
        plan: CursorGpuPlan,
    ) -> (
        CursorGpuReservation,
        CursorGpuSource,
        KmsBufferOwners,
        CursorGpuPool,
    ) {
        let generation = DrmSessionGeneration::new(1).unwrap();
        let mut pool = CursorGpuPool::new(generation);
        let mut cache = DirectFramebufferCache::with_io(Arc::new(FakeIo::default()), generation);
        let mut ids = BufferIdAllocator::default();
        let buffer_id = ids.allocate().unwrap().id().get();
        let owners = KmsBufferOwners::default();
        let size = source.size();
        let key = NativeCursorImageKey {
            output_id: crate::native_output::OutputId::from_raw(1).unwrap(),
            surface_id: 1,
            buffer_id,
            commit_sequence: 1,
            hotspot_x: 0,
            hotspot_y: 0,
            width: size.width,
            height: size.height,
            buffer_scale: 1,
            buffer_transform: 0,
            output_scale_milli: 1000,
        };
        let input = CursorGpuSource {
            key,
            plan,
            buffer: source,
            acquire,
            _use_guard: owners.acquire(buffer_id),
        };
        let reservation = pool
            .reserve_with_kind(
                generation,
                destination.size(),
                CursorGpuBackingKind::Vulkan,
                || {
                    let identity = ids.allocate().unwrap();
                    let (framebuffer, _) = cache.get_or_import_cursor(&identity, &destination)?;
                    Ok(CursorGpuBacking {
                        kind: CursorGpuBackingKind::Vulkan,
                        framebuffer,
                        buffer: destination,
                        _identity: identity,
                    })
                },
            )
            .unwrap();
        (reservation, input, owners, pool)
    }

    #[cfg(feature = "vulkan-cursor")]
    #[test]
    fn cursor_gpu_pool_never_reuses_gles_slot_as_vulkan_backing() {
        let generation = DrmSessionGeneration::new(1).unwrap();
        let mut pool = CursorGpuPool::new(generation);
        let mut cache = DirectFramebufferCache::with_io(Arc::new(FakeIo::default()), generation);
        let mut ids = BufferIdAllocator::default();
        let size = BufferSize::new(32, 32).unwrap();
        let first = pool
            .reserve_with(generation, size, || {
                fake_backing(&mut ids, &mut cache, size)
            })
            .unwrap();
        let first_fb = first.backing.framebuffer.framebuffer;
        drop(first);
        let fallback = pool
            .reserve_with_kind(generation, size, CursorGpuBackingKind::Vulkan, || {
                let mut backing = fake_backing(&mut ids, &mut cache, size)?;
                backing.kind = CursorGpuBackingKind::Vulkan;
                Ok(backing)
            })
            .unwrap();
        assert_ne!(fallback.backing.framebuffer.framebuffer, first_fb);
        assert_eq!(fallback.kind(), CursorGpuBackingKind::Vulkan);
        let fb = fallback.backing.framebuffer.framebuffer;
        drop(fallback);
        let reused = pool
            .reserve_with_kind(generation, size, CursorGpuBackingKind::Vulkan, || {
                panic!("unexpected allocation")
            })
            .unwrap();
        assert_eq!(reused.backing.framebuffer.framebuffer, fb);
    }

    #[test]
    fn cursor_gpu_pool_negative_capability_cache_is_bounded_and_extent_specific() {
        let generation = DrmSessionGeneration::new(1).unwrap();
        let mut pool = CursorGpuPool::new(generation);
        for width in 1..=10 {
            pool.remember_rejected_extent(BufferSize::new(width, 32).unwrap());
        }
        assert_eq!(pool.rejected_extents.len(), REJECTION_CAPACITY);
        assert!(
            !pool
                .rejected_extents
                .contains(&BufferSize::new(1, 32).unwrap())
        );
        assert!(
            pool.rejected_extents
                .contains(&BufferSize::new(10, 32).unwrap())
        );
        assert!(
            !pool
                .rejected_extents
                .contains(&BufferSize::new(10, 64).unwrap())
        );
        pool.remember_rejected_extent(BufferSize::new(10, 32).unwrap());
        assert_eq!(pool.rejected_extents.len(), REJECTION_CAPACITY);
        for errno in [libc::ENOMEM, libc::EBUSY, libc::EAGAIN] {
            assert!(!permanent_allocation_rejection(
                &io::Error::from_raw_os_error(errno)
            ));
        }
        for errno in [libc::EINVAL, libc::EOPNOTSUPP] {
            assert!(permanent_allocation_rejection(
                &io::Error::from_raw_os_error(errno)
            ));
        }
        assert!(
            CursorGpuPool::new(DrmSessionGeneration::new(2).unwrap())
                .rejected_extents
                .is_empty()
        );
    }

    #[test]
    fn cursor_gpu_pool_reuses_only_unpinned_exact_size_slots() {
        let generation = DrmSessionGeneration::new(1).unwrap();
        let mut pool = CursorGpuPool::new(generation);
        let mut cache = DirectFramebufferCache::with_io(Arc::new(FakeIo::default()), generation);
        let mut ids = BufferIdAllocator::default();
        let size = BufferSize::new(32, 32).unwrap();
        let a = pool
            .reserve_with(generation, size, || {
                fake_backing(&mut ids, &mut cache, size)
            })
            .unwrap();
        let first = a.backing.framebuffer.framebuffer;
        let b = pool
            .reserve_with(generation, size, || {
                fake_backing(&mut ids, &mut cache, size)
            })
            .unwrap();
        let c = pool
            .reserve_with(generation, size, || {
                fake_backing(&mut ids, &mut cache, size)
            })
            .unwrap();
        assert_eq!(
            pool.reserve_with(generation, size, || panic!("busy pool allocated"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        drop(a);
        let a = pool
            .reserve_with(generation, size, || panic!("exact hit allocated"))
            .unwrap();
        assert_eq!(a.backing.framebuffer.framebuffer, first);
        assert!(
            pool.reserve_with(DrmSessionGeneration::new(2).unwrap(), size, || panic!(
                "stale pool allocated"
            ))
            .is_err()
        );
        drop(b);
        let other = BufferSize::new(64, 32).unwrap();
        let d = pool
            .reserve_with(generation, other, || {
                fake_backing(&mut ids, &mut cache, other)
            })
            .unwrap();
        assert_eq!(d.destination().size(), other);
        assert_eq!(pool.slots.len(), 3);
        drop((a, c, d));
    }

    #[test]
    fn cursor_gpu_pool_keeps_source_until_gpu_done_and_destination_until_last_kms_pin() {
        let generation = DrmSessionGeneration::new(1).unwrap();
        let mut pool = CursorGpuPool::new(generation);
        let mut cache = DirectFramebufferCache::with_io(Arc::new(FakeIo::default()), generation);
        let mut ids = BufferIdAllocator::default();
        let size = BufferSize::new(32, 32).unwrap();
        let source_backing = fake_backing(&mut ids, &mut cache, size).unwrap();
        let owners = KmsBufferOwners::default();
        let buffer_id = source_backing._identity.id().get();
        let key = NativeCursorImageKey {
            output_id: crate::native_output::OutputId::from_raw(1).unwrap(),
            surface_id: 1,
            buffer_id,
            commit_sequence: 1,
            hotspot_x: 0,
            hotspot_y: 0,
            width: 32,
            height: 32,
            buffer_scale: 1,
            buffer_transform: 0,
            output_scale_milli: 1000,
        };
        let plan = CursorGpuPlan::new(
            CursorSize::new(32, 32),
            1,
            Transform::Normal,
            CursorHotspot::new(0, 0),
            1.0,
            (64, 64),
        )
        .unwrap();
        let source = CursorGpuSource {
            key,
            plan,
            buffer: source_backing.buffer.clone(),
            acquire: std::fs::File::open("/dev/null").unwrap().into(),
            _use_guard: owners.acquire(buffer_id),
        };
        let reservation = pool
            .reserve_with(generation, size, || {
                fake_backing(&mut ids, &mut cache, size)
            })
            .unwrap();
        let fb = reservation.backing.framebuffer.framebuffer;
        let mut pending = reservation
            .render_with(source, |_, _| Ok(std::fs::File::open("/dev/null")?.into()))
            .unwrap();
        assert!(
            pending
                .finish_with(|_| Err(io::Error::from(io::ErrorKind::WouldBlock)))
                .unwrap()
                .is_none()
        );
        assert!(owners.holds(buffer_id));
        assert_eq!(Arc::strong_count(&pool.slots[0]), 2);
        let prepared = pending.finish_with(|_| Ok(())).unwrap().unwrap();
        assert!(!owners.holds(buffer_id));
        assert_eq!(prepared.lease.framebuffer_id(), fb);
        let pin = super::super::CursorFramebufferPin::for_dmabuf(2, prepared.lease.clone());
        drop(prepared);
        assert_eq!(Arc::strong_count(&pool.slots[0]), 2);
        drop(pin);
        assert_eq!(Arc::strong_count(&pool.slots[0]), 1);
        let reused = pool
            .reserve_with(generation, size, || {
                panic!("retired cursor should reuse backing")
            })
            .unwrap();
        assert_eq!(reused.backing.framebuffer.framebuffer, fb);
    }
}
