//! Prepared cursor imports share the primary/overlay framebuffer cache and
//! the compositor's physical-use registry. This is not a presented plane:
//! a future submission must retain the lease through physical retirement.
use super::{NativeCursorImageKey, cursor_dmabuf::CursorDmabufCandidate};
use crate::native_output::scanout::{
    DirectFramebufferCache, ImportedDirectFramebuffer, KmsBufferUse,
};
use oblivion_one::compositor::{OwnCompositorServer, RenderableSurface, SurfaceCommitSequence};
use oblivion_one::native::kms::FramebufferId;
use oblivion_one::render_backend::buffer::{BufferIdentity, DmabufBufferHandle, DmabufImageKey};
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    sync::Arc,
};

#[derive(Debug)]
pub(crate) struct CursorDmabufLease {
    pub(crate) key: NativeCursorImageKey,
    pub(crate) candidate: CursorDmabufCandidate,
    // Drop the imported framebuffer before the protocol physical-use guard.
    framebuffer: Arc<ImportedDirectFramebuffer>,
    _buffer: DmabufBufferHandle,
    _buffer_use: Option<KmsBufferUse>,
    _gpu_backing: Option<Arc<super::cursor_gpu_pool::CursorGpuBacking>>,
    acquire: Arc<OwnedFd>,
}

impl CursorDmabufLease {
    pub(crate) fn acquire_fence(&self) -> BorrowedFd<'_> {
        std::os::fd::AsFd::as_fd(self.acquire.as_ref())
    }

    pub(crate) fn framebuffer_id(&self) -> FramebufferId {
        self.framebuffer.framebuffer
    }

    pub(crate) fn disarm_drm_cleanup(&self) {
        self.framebuffer.disarm_drm_cleanup();
    }
}

#[derive(Debug)]
pub(crate) struct PreparedCursorDmabuf {
    pub(crate) lease: Arc<CursorDmabufLease>,
    // A fresh read dependency per commit, even on a framebuffer cache hit.
    pub(crate) acquire: Arc<OwnedFd>,
}

impl PreparedCursorDmabuf {
    /// Construct only from a completed GPU normalization ticket. The
    /// compositor-owned backing, not the source client, is now the KMS owner.
    pub(super) fn from_gpu_completed(
        key: NativeCursorImageKey,
        candidate: CursorDmabufCandidate,
        backing: Arc<super::cursor_gpu_pool::CursorGpuBacking>,
        acquire: Arc<OwnedFd>,
    ) -> Self {
        Self {
            lease: Arc::new(CursorDmabufLease {
                key,
                candidate,
                framebuffer: backing.framebuffer.clone(),
                _buffer: backing.buffer.clone(),
                _buffer_use: None,
                _gpu_backing: Some(backing),
                acquire: acquire.clone(),
            }),
            acquire,
        }
    }

    pub(crate) fn prepare(
        server: &OwnCompositorServer,
        cache: &mut DirectFramebufferCache,
        surface: &RenderableSurface,
        key: NativeCursorImageKey,
        candidate: CursorDmabufCandidate,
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
            return Err(io::Error::other("stale cursor commit"));
        }
        let buffer = surface
            .dmabuf_handle()
            .ok_or_else(|| io::Error::other("cursor is not DMA-BUF"))?;
        let buffer_use = server
            .acquire_cursor_kms_buffer_use(
                key.surface_id,
                key.buffer_id,
                SurfaceCommitSequence(key.commit_sequence),
            )
            .ok_or_else(|| io::Error::other("cursor release ownership unavailable"))?;
        Self::prepare_owned(
            cache,
            surface.buffer_identity(),
            buffer,
            key,
            candidate,
            buffer_use,
            export_read_sync_file,
        )
    }

    fn prepare_owned(
        cache: &mut DirectFramebufferCache,
        identity: &BufferIdentity,
        buffer: &DmabufBufferHandle,
        key: NativeCursorImageKey,
        candidate: CursorDmabufCandidate,
        buffer_use: KmsBufferUse,
        export: impl FnOnce(BorrowedFd<'_>) -> io::Result<OwnedFd>,
    ) -> io::Result<Self> {
        let [plane] = buffer.planes() else {
            return Err(io::Error::other("cursor requires one DMA-BUF plane"));
        };
        if identity.id().get() != key.buffer_id
            || plane.descriptor() != candidate.plane
            || candidate.geometry.physical_size.width != buffer.size().width
            || candidate.geometry.physical_size.height != buffer.size().height
            || buffer.format() != oblivion_one::render_backend::buffer::DrmFormat::Argb8888
            || plane.descriptor().modifier
                != oblivion_one::render_backend::buffer::DrmModifier::LINEAR
        {
            return Err(io::Error::other(
                "cursor candidate no longer matches buffer",
            ));
        }
        // Capture the producer fence before registering the framebuffer. A
        // failed export leaves the cache untouched and drops the use guard.
        let acquire = Arc::new(export(plane.fd())?);
        let (framebuffer, _) = cache.get_or_import_cursor(identity, buffer)?;
        if framebuffer.key != DmabufImageKey::from_handle(identity.id(), buffer) {
            return Err(io::Error::other(
                "cursor imported framebuffer identity mismatch",
            ));
        }
        Ok(Self {
            lease: Arc::new(CursorDmabufLease {
                key,
                candidate,
                framebuffer,
                _buffer: buffer.clone(),
                _buffer_use: Some(buffer_use),
                _gpu_backing: None,
                acquire: acquire.clone(),
            }),
            acquire,
        })
    }
}

/// Per-output registry of imported uses. A framebuffer cache hit does not
/// identify a surface commit: retain the exact image generation and fence.
#[derive(Debug, Default)]
pub(super) struct CursorDmabufRegistry {
    entries: Vec<(u64, Arc<CursorDmabufLease>)>,
}

impl CursorDmabufRegistry {
    pub(super) fn key_for(
        &self,
        state: &oblivion_one::native::kms::AtomicCursorVisualState,
    ) -> Option<NativeCursorImageKey> {
        self.entries
            .iter()
            .find(|(generation, lease)| {
                *generation == state.image_generation
                    && state.framebuffer_id == Some(lease.framebuffer_id().get())
            })
            .map(|(_, lease)| lease.key)
    }

    pub(super) fn next_generation(&self, current: u64) -> Option<u64> {
        self.entries
            .iter()
            .map(|(generation, _)| *generation)
            .fold(current, u64::max)
            .checked_add(1)
    }

    pub(super) fn register(
        &mut self,
        image_generation: u64,
        lease: Arc<CursorDmabufLease>,
    ) -> io::Result<()> {
        // Bound unpresented imports even when a stalled output cannot retire
        // its old leases yet. Software composition remains available.
        if self.entries.len() >= 8
            || self
                .entries
                .iter()
                .any(|(generation, _)| *generation == image_generation)
        {
            return Err(io::Error::other(
                "duplicate imported cursor image generation",
            ));
        }
        self.entries.push((image_generation, lease));
        Ok(())
    }

    pub(super) fn pin(
        &self,
        state: &oblivion_one::native::kms::AtomicCursorVisualState,
    ) -> Option<super::CursorFramebufferPin> {
        self.entries
            .iter()
            .find(|(generation, lease)| {
                *generation == state.image_generation
                    && Some(lease.framebuffer_id().get()) == state.framebuffer_id
            })
            .map(|(generation, lease)| {
                super::CursorFramebufferPin::for_dmabuf(*generation, lease.clone())
            })
    }

    /// Before registering another image, discard superseded imports which
    /// were never submitted or are already retired. Frozen jobs, sidecars
    /// and physical owners retain independent Arc pins; queued visual
    /// state is also retained even if its transport pin has moved.
    pub(super) fn prune_unreferenced(
        &mut self,
        states: [&oblivion_one::native::kms::AtomicCursorVisualState; 3],
        queued: Option<&oblivion_one::native::kms::AtomicCursorVisualState>,
    ) {
        self.entries.retain(|(generation, lease)| {
            Arc::strong_count(lease) > 1
                || states.into_iter().chain(queued).any(|state| {
                    state.image_generation == *generation
                        && state.framebuffer_id == Some(lease.framebuffer_id().get())
                })
        });
    }

    /// Physical retirement can drop the registry's reference; queued
    /// states remain discoverable and independent job pins retain ownership.
    /// Do not leave an extra registry pin waiting for a future cursor update
    /// after a client is already entitled to wl_buffer.release.
    pub(super) fn retire_confirmed(
        &mut self,
        states: [&oblivion_one::native::kms::AtomicCursorVisualState; 3],
        queued: Option<&oblivion_one::native::kms::AtomicCursorVisualState>,
    ) {
        self.entries.retain(|(generation, lease)| {
            states.into_iter().chain(queued).any(|state| {
                state.image_generation == *generation
                    && state.framebuffer_id == Some(lease.framebuffer_id().get())
            })
        });
    }

    pub(super) fn disarm_drm_cleanup(&self) {
        for (_, lease) in &self.entries {
            lease.disarm_drm_cleanup();
        }
    }
}

#[repr(C)]
struct DmaBufExportSyncFile {
    flags: u32,
    fd: i32,
}

/// Linux DMA_BUF_IOCTL_EXPORT_SYNC_FILE, READ: wait for all prior writers.
/// Returns a new owned sync_file without waiting. Explicit acquire readiness
/// is independently enforced by Wayland surface publication.
pub(super) fn export_read_sync_file(fd: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    const DMA_BUF_SYNC_READ: u32 = 1;
    // _IOWR('b', 2, struct dma_buf_export_sync_file), same Linux generic
    // ioctl layout as the native DRM/sync-file helpers.
    const REQUEST: libc::c_ulong = ((3u64 << 30)
        | ((std::mem::size_of::<DmaBufExportSyncFile>() as u64) << 16)
        | (b'b' as u64) << 8
        | 2) as libc::c_ulong;
    let mut data = DmaBufExportSyncFile {
        flags: DMA_BUF_SYNC_READ,
        fd: -1,
    };
    if unsafe { libc::ioctl(fd.as_raw_fd(), REQUEST, &mut data) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if data.fd < 0 {
        return Err(io::Error::other(
            "DMA-BUF export returned invalid sync-file",
        ));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(data.fd) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_output::{
        OutputId,
        output::DrmSessionGeneration,
        scanout::{DirectFramebufferIo, ExplicitFramebufferDescriptor, KmsBufferOwners},
    };
    use oblivion_one::{
        cursor_geometry::{CursorGeometry, CursorHotspot, CursorSize},
        render_backend::buffer::{
            BufferIdAllocator, BufferSize, DmabufPlane, DmabufPlaneDescriptor, DrmFormat,
            DrmModifier,
        },
    };
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Default)]
    struct FakeIo {
        imports: AtomicU64,
        removes: AtomicU64,
    }
    impl DirectFramebufferIo for FakeIo {
        fn prime_fd_to_handle(&self, _: BorrowedFd<'_>) -> io::Result<u32> {
            Ok(1)
        }
        fn add_framebuffer(&self, _: &ExplicitFramebufferDescriptor) -> io::Result<FramebufferId> {
            self.imports.fetch_add(1, Ordering::Relaxed);
            Ok(FramebufferId::new(42).unwrap())
        }
        fn remove_framebuffer(&self, _: FramebufferId) -> io::Result<()> {
            self.removes.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn gem_close(&self, _: u32) -> io::Result<()> {
            Ok(())
        }
    }

    fn fixture() -> (
        BufferIdentity,
        DmabufBufferHandle,
        NativeCursorImageKey,
        CursorDmabufCandidate,
    ) {
        let identity = BufferIdAllocator::default().allocate().unwrap();
        let plane = DmabufPlaneDescriptor {
            plane_index: 0,
            offset: 0,
            stride: 128,
            modifier: DrmModifier::LINEAR,
        };
        let buffer = DmabufBufferHandle::new(
            BufferSize::new(32, 32).unwrap(),
            DrmFormat::Argb8888,
            vec![DmabufPlane::new(
                std::fs::File::open("/dev/null").unwrap().into(),
                plane,
            )],
        )
        .unwrap();
        let size = CursorSize::new(32, 32);
        let hotspot = CursorHotspot::new(1, 1);
        let candidate = CursorDmabufCandidate {
            plane,
            geometry: CursorGeometry {
                transformed_buffer_size: size,
                logical_size: size,
                logical_hotspot: hotspot,
                physical_size: size,
                physical_hotspot: hotspot,
            },
        };
        let key = NativeCursorImageKey {
            output_id: OutputId::from_raw(1).unwrap(),
            surface_id: 1,
            buffer_id: identity.id().get(),
            commit_sequence: 1,
            hotspot_x: 1,
            hotspot_y: 1,
            width: 32,
            height: 32,
            buffer_scale: 1,
            buffer_transform: 0,
            output_scale_milli: 1000,
        };
        (identity, buffer, key, candidate)
    }
    fn fake_export(_: BorrowedFd<'_>) -> io::Result<OwnedFd> {
        Ok(std::fs::File::open("/dev/null")?.into())
    }

    #[test]
    fn cursor_dmabuf_registry_prunes_superseded_unsubmitted_images() {
        use oblivion_one::native::kms::AtomicCursorVisualState;
        let owners = KmsBufferOwners::default();
        let mut cache = DirectFramebufferCache::with_io(
            Arc::new(FakeIo::default()),
            DrmSessionGeneration::new(1).unwrap(),
        );
        let (identity, buffer, key, candidate) = fixture();
        let mut registry = CursorDmabufRegistry::default();
        let hidden = AtomicCursorVisualState::hidden(32, 32);
        let mut desired = hidden;
        for generation in 1..=32 {
            registry.prune_unreferenced([&desired, &hidden, &hidden], None);
            let prepared = PreparedCursorDmabuf::prepare_owned(
                &mut cache,
                &identity,
                &buffer,
                NativeCursorImageKey {
                    commit_sequence: generation,
                    ..key
                },
                candidate,
                owners.acquire(key.buffer_id),
                fake_export,
            )
            .unwrap();
            desired = AtomicCursorVisualState {
                visible: true,
                framebuffer_id: Some(prepared.lease.framebuffer_id().get()),
                image_generation: generation,
                ..hidden
            };
            registry.register(generation, prepared.lease).unwrap();
            assert!(registry.entries.len() <= 2);
        }
        let queued = desired;
        registry.prune_unreferenced([&hidden, &hidden, &hidden], Some(&queued));
        assert!(registry.pin(&queued).is_some());
        registry.prune_unreferenced([&hidden, &hidden, &hidden], None);
        assert!(registry.entries.is_empty());
        assert!(!owners.holds(key.buffer_id));
    }

    #[test]
    fn cursor_dmabuf_lease_shares_cache_but_retains_each_physical_use() {
        let owners = KmsBufferOwners::default();
        let io = Arc::new(FakeIo::default());
        let mut cache =
            DirectFramebufferCache::with_io(io.clone(), DrmSessionGeneration::new(1).unwrap());
        let (identity, buffer, key, candidate) = fixture();
        let a = PreparedCursorDmabuf::prepare_owned(
            &mut cache,
            &identity,
            &buffer,
            key,
            candidate,
            owners.acquire(key.buffer_id),
            fake_export,
        )
        .unwrap();
        let b = PreparedCursorDmabuf::prepare_owned(
            &mut cache,
            &identity,
            &buffer,
            NativeCursorImageKey {
                commit_sequence: 2,
                ..key
            },
            candidate,
            owners.acquire(key.buffer_id),
            fake_export,
        )
        .unwrap();
        assert_eq!(io.imports.load(Ordering::Relaxed), 1);
        assert!(cache.get_or_import(&identity, &buffer).is_err());
        assert_eq!(a.lease.framebuffer_id(), b.lease.framebuffer_id());
        assert_ne!(a.acquire.as_raw_fd(), b.acquire.as_raw_fd());
        let queued = super::super::CursorFramebufferPin::for_dmabuf(1, a.lease.clone());
        let worker_pin = queued.clone();
        drop(queued);
        drop(a);
        drop(b);
        drop(cache);
        assert!(owners.holds(key.buffer_id));
        assert_eq!(io.removes.load(Ordering::Relaxed), 0);
        drop(worker_pin);
        assert!(!owners.holds(key.buffer_id));
        assert_eq!(io.removes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn cursor_dmabuf_install_and_reject_keeps_presented_lease_until_detach() {
        use oblivion_one::native::kms::{PageFlipToken, PlanePropertyId, PropertyId};
        let owners = KmsBufferOwners::default();
        let mut cache = DirectFramebufferCache::with_io(
            Arc::new(FakeIo::default()),
            DrmSessionGeneration::new(1).unwrap(),
        );
        let (identity, buffer, key, candidate) = fixture();
        let prepared = PreparedCursorDmabuf::prepare_owned(
            &mut cache,
            &identity,
            &buffer,
            key,
            candidate,
            owners.acquire(key.buffer_id),
            fake_export,
        )
        .unwrap();
        let mut cursor = super::super::test_cursor_for_worker();
        cursor.plane.property_ids.in_fence_fd = Some(PlanePropertyId(PropertyId::new(99).unwrap()));
        cursor.install_imported_cursor(prepared).unwrap();
        cursor.set_visible(true);
        assert_eq!(cursor.client_source_key(), Some(key));
        let imported = *cursor.desired();
        assert_eq!(imported.framebuffer_id, Some(42));
        assert!(
            cursor
                .pin_framebuffer_for(&imported)
                .unwrap()
                .acquire_fence()
                .is_some()
        );
        let token = PageFlipToken::new(91).unwrap();
        cursor.begin_primary_submission(token, imported);
        cursor
            .complete_submission(token, cursor.generation)
            .unwrap();
        assert!(!cursor.current_for_unfenced_modeset().visible);
        assert!(owners.holds(key.buffer_id));
        cursor.note_dmabuf_rejection();
        cursor.detach_imported_desired();
        assert!(!cursor.dmabuf_import_allowed());
        assert!(cursor.using_theme_image());
        assert!(!cursor.desired().visible);
        assert!(owners.holds(key.buffer_id));
        let token = PageFlipToken::new(92).unwrap();
        let hidden = oblivion_one::native::kms::AtomicCursorVisualState::hidden(32, 32);
        cursor.begin_primary_submission(token, hidden);
        cursor
            .complete_submission(token, cursor.generation)
            .unwrap();
        assert!(!owners.holds(key.buffer_id));
    }

    #[test]
    fn cursor_dmabuf_registry_retires_exact_commit_after_pageflip() {
        use oblivion_one::native::kms::AtomicCursorVisualState;
        let owners = KmsBufferOwners::default();
        let io = Arc::new(FakeIo::default());
        let mut cache = DirectFramebufferCache::with_io(io, DrmSessionGeneration::new(1).unwrap());
        let (identity, buffer, key, candidate) = fixture();
        let a = PreparedCursorDmabuf::prepare_owned(
            &mut cache,
            &identity,
            &buffer,
            key,
            candidate,
            owners.acquire(key.buffer_id),
            fake_export,
        )
        .unwrap();
        let b = PreparedCursorDmabuf::prepare_owned(
            &mut cache,
            &identity,
            &buffer,
            NativeCursorImageKey {
                commit_sequence: 2,
                ..key
            },
            candidate,
            owners.acquire(key.buffer_id),
            fake_export,
        )
        .unwrap();
        let old = AtomicCursorVisualState {
            visible: true,
            framebuffer_id: Some(a.lease.framebuffer_id().get()),
            image_generation: 1,
            ..AtomicCursorVisualState::hidden(32, 32)
        };
        let next = AtomicCursorVisualState {
            image_generation: 2,
            ..old
        };
        let mut registry = CursorDmabufRegistry::default();
        registry.register(1, a.lease.clone()).unwrap();
        registry.register(2, b.lease.clone()).unwrap();
        assert!(registry.register(2, b.lease.clone()).is_err());
        let old_pin = registry.pin(&old).unwrap();
        let new_pin = registry.pin(&next).unwrap();
        assert_ne!(
            old_pin.acquire_fence().unwrap().as_raw_fd(),
            new_pin.acquire_fence().unwrap().as_raw_fd()
        );
        drop(a);
        drop(b);
        // Superseded but independently pinned images cannot be pruned.
        registry.prune_unreferenced([&next, &next, &next], None);
        assert!(registry.pin(&old).is_some());
        registry.retire_confirmed([&next, &next, &old], None);
        assert!(registry.pin(&old).is_some());
        registry.retire_confirmed([&next, &next, &next], None);
        assert!(registry.pin(&old).is_none());
        let hidden = AtomicCursorVisualState::hidden(32, 32);
        registry.retire_confirmed([&hidden, &hidden, &hidden], Some(&next));
        assert!(registry.pin(&next).is_some());
        registry.retire_confirmed([&hidden, &hidden, &hidden], None);
        assert!(registry.pin(&next).is_none());
        drop(new_pin);
        assert!(owners.holds(key.buffer_id));
        assert!(
            unsafe { libc::fcntl(old_pin.acquire_fence().unwrap().as_raw_fd(), libc::F_GETFD) }
                >= 0
        );
        drop(old_pin);
        assert!(!owners.holds(key.buffer_id));
    }

    #[test]
    fn cursor_dmabuf_lease_export_failure_leaves_no_owner_or_import() {
        let owners = KmsBufferOwners::default();
        let io = Arc::new(FakeIo::default());
        let mut cache =
            DirectFramebufferCache::with_io(io.clone(), DrmSessionGeneration::new(1).unwrap());
        let (identity, buffer, key, candidate) = fixture();
        let result = PreparedCursorDmabuf::prepare_owned(
            &mut cache,
            &identity,
            &buffer,
            key,
            candidate,
            owners.acquire(key.buffer_id),
            export_read_sync_file,
        );
        assert!(result.is_err()); // /dev/null is not a DMA-BUF.
        assert!(!owners.holds(key.buffer_id));
        assert_eq!(io.imports.load(Ordering::Relaxed), 0);
    }
}
