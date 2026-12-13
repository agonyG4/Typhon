use std::{
    collections::HashMap,
    io,
    os::fd::{AsRawFd, BorrowedFd, RawFd},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use oblivion_one::{
    native::{drm, kms::FramebufferId},
    render_backend::buffer::{
        BufferIdentity, DmabufBufferHandle, DmabufImageKey, DrmModifier, WeakBufferIdentity,
        dmabuf_logical_payload_bytes,
    },
};

#[cfg(test)]
use oblivion_one::render_backend::buffer::DrmFormat;

use super::{ExplicitFramebufferDescriptor, ExplicitFramebufferPlane, add_explicit_framebuffer};
use crate::native_output::output::DrmSessionGeneration;

pub(crate) trait DirectFramebufferIo: Send + Sync {
    fn prime_fd_to_handle(&self, dma_buf: BorrowedFd<'_>) -> io::Result<u32>;
    fn add_framebuffer(
        &self,
        descriptor: &ExplicitFramebufferDescriptor,
    ) -> io::Result<FramebufferId>;
    fn remove_framebuffer(&self, framebuffer: FramebufferId) -> io::Result<()>;
    fn gem_close(&self, handle: u32) -> io::Result<()>;
}

#[derive(Debug)]
struct RealDirectFramebufferIo {
    drm_fd: RawFd,
}

impl DirectFramebufferIo for RealDirectFramebufferIo {
    fn prime_fd_to_handle(&self, dma_buf: BorrowedFd<'_>) -> io::Result<u32> {
        let drm = unsafe { BorrowedFd::borrow_raw(self.drm_fd) };
        drm::prime_fd_to_handle(drm, dma_buf)
    }

    fn add_framebuffer(
        &self,
        descriptor: &ExplicitFramebufferDescriptor,
    ) -> io::Result<FramebufferId> {
        let drm = unsafe { BorrowedFd::borrow_raw(self.drm_fd) };
        add_explicit_framebuffer(drm, descriptor)
    }

    fn remove_framebuffer(&self, framebuffer: FramebufferId) -> io::Result<()> {
        let drm = unsafe { BorrowedFd::borrow_raw(self.drm_fd) };
        drm_ffi::mode::rm_fb(drm, framebuffer.get()).map(|_| ())
    }

    fn gem_close(&self, handle: u32) -> io::Result<()> {
        let drm = unsafe { BorrowedFd::borrow_raw(self.drm_fd) };
        drm::gem_close(drm, handle)
    }
}

pub(crate) struct ImportedDirectFramebuffer {
    pub(crate) key: DmabufImageKey,
    pub(crate) framebuffer: FramebufferId,
    pub(crate) format: u32,
    pub(crate) modifier: u64,
    logical_bytes: Option<u64>,
    gem_handles: smallvec::SmallVec<[u32; 4]>,
    drm_cleanup_armed: AtomicBool,
    io: Arc<dyn DirectFramebufferIo>,
    cleanup_failures: Arc<AtomicU64>,
}

impl std::fmt::Debug for ImportedDirectFramebuffer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ImportedDirectFramebuffer")
            .field("key", &self.key)
            .field("framebuffer", &self.framebuffer)
            .field("format", &self.format)
            .field("modifier", &self.modifier)
            .field("logical_bytes", &self.logical_bytes)
            .field("gem_handles", &self.gem_handles)
            .finish()
    }
}

impl ImportedDirectFramebuffer {
    fn import(
        io: Arc<dyn DirectFramebufferIo>,
        cleanup_failures: Arc<AtomicU64>,
        identity: &BufferIdentity,
        buffer: &DmabufBufferHandle,
    ) -> io::Result<Self> {
        Self::import_as(io, cleanup_failures, identity, buffer, None)
    }

    /// Import `buffer`, registering the framebuffer as `fourcc` when given.
    /// Only a format with the same layout is meaningful (ARGB8888 as XRGB8888:
    /// identical bytes, alpha ignored).
    fn import_as(
        io: Arc<dyn DirectFramebufferIo>,
        cleanup_failures: Arc<AtomicU64>,
        identity: &BufferIdentity,
        buffer: &DmabufBufferHandle,
        fourcc: Option<u32>,
    ) -> io::Result<Self> {
        validate_direct_dma_buf(buffer)?;
        Self::import_validated(io, cleanup_failures, identity, buffer, fourcc)
    }

    // Only callers that have checked their plane-specific layout may enter.
    fn import_validated(
        io: Arc<dyn DirectFramebufferIo>,
        cleanup_failures: Arc<AtomicU64>,
        identity: &BufferIdentity,
        buffer: &DmabufBufferHandle,
        fourcc: Option<u32>,
    ) -> io::Result<Self> {
        let framebuffer_fourcc = fourcc.unwrap_or_else(|| buffer.format().as_fourcc());
        let key =
            DmabufImageKey::from_handle(identity.id(), buffer).with_format(framebuffer_fourcc);
        // Structural validation bounds both lists to the four DRM planes.
        let mut planes = smallvec::SmallVec::<[ExplicitFramebufferPlane; 4]>::new();
        let mut gem_handles = smallvec::SmallVec::<[u32; 4]>::new();

        for plane in buffer.planes() {
            let descriptor = plane.descriptor();
            let handle = match io.prime_fd_to_handle(plane.fd()) {
                Ok(handle) => handle,
                Err(error) => {
                    close_gem_handles(&io, &gem_handles);
                    return Err(io::Error::new(
                        error.kind(),
                        format!(
                            "DRM_IOCTL_PRIME_FD_TO_HANDLE failed for dma-buf plane {}: {error}",
                            descriptor.plane_index
                        ),
                    ));
                }
            };
            if !gem_handles.contains(&handle) {
                gem_handles.push(handle);
                crate::gpu_residency::record_gpu_resource_allocation(
                    crate::gpu_residency::GpuResourceClass::GemHandle,
                    None,
                );
            }
            planes.push(ExplicitFramebufferPlane {
                handle,
                pitch: descriptor.stride,
                offset: descriptor.offset,
                modifier: descriptor.modifier.0,
            });
        }

        let descriptor = match ExplicitFramebufferDescriptor::new(
            buffer.size().width,
            buffer.size().height,
            framebuffer_fourcc,
            &planes,
        ) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                close_gem_handles(&io, &gem_handles);
                return Err(error);
            }
        };
        let framebuffer = match io.add_framebuffer(&descriptor) {
            Ok(framebuffer) => framebuffer,
            Err(error) => {
                close_gem_handles(&io, &gem_handles);
                let fourcc = buffer.format().as_fourcc().to_le_bytes();
                let layout = buffer
                    .planes()
                    .iter()
                    .map(|plane| {
                        let plane = plane.descriptor();
                        format!(
                            "plane{}:offset={},stride={},modifier={:#x}",
                            plane.plane_index, plane.offset, plane.stride, plane.modifier.0
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                return Err(io::Error::new(
                    error.kind(),
                    format!(
                        "drmModeAddFB2 failed for {} {}x{} [{layout}]: {error}",
                        String::from_utf8_lossy(&fourcc),
                        buffer.size().width,
                        buffer.size().height,
                    ),
                ));
            }
        };
        if framebuffer.get() == 0 {
            close_gem_handles(&io, &gem_handles);
            return Err(io::Error::other("AddFB2 returned framebuffer ID zero"));
        }
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::DrmFramebuffer,
            None,
        );
        let logical_bytes = dmabuf_logical_payload_bytes(
            buffer.format(),
            buffer.size().width,
            buffer.size().height,
        );
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::DirectScanoutDmabufExternalBacking,
            logical_bytes,
        );

        Ok(Self {
            key,
            framebuffer,
            format: framebuffer_fourcc,
            modifier: buffer.planes()[0].descriptor().modifier.0,
            logical_bytes,
            gem_handles,
            drm_cleanup_armed: AtomicBool::new(true),
            io,
            cleanup_failures,
        })
    }

    pub(crate) fn disarm_drm_cleanup(&self) {
        self.drm_cleanup_armed.store(false, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn gem_handles(&self) -> &[u32] {
        &self.gem_handles
    }
}

impl Drop for ImportedDirectFramebuffer {
    fn drop(&mut self) {
        // KMS must stop referring to the framebuffer before its imported GEM
        // handles are closed. Keep this order even when one cleanup operation
        // fails so the remaining resources are still attempted.
        if self.drm_cleanup_armed.load(Ordering::Acquire) {
            if let Err(error) = self.io.remove_framebuffer(self.framebuffer) {
                self.cleanup_failures.fetch_add(1, Ordering::Relaxed);
                eprintln!("direct scanout: failed to remove framebuffer: {error}");
            }
        }
        for handle in &self.gem_handles {
            if self.drm_cleanup_armed.load(Ordering::Acquire) {
                if let Err(error) = self.io.gem_close(*handle) {
                    self.cleanup_failures.fetch_add(1, Ordering::Relaxed);
                    eprintln!("direct scanout: failed to close GEM handle {handle}: {error}");
                }
            }
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::GemHandle,
                None,
            );
        }
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::DrmFramebuffer,
            None,
        );
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::DirectScanoutDmabufExternalBacking,
            self.logical_bytes,
        );
    }
}

fn close_gem_handles(io: &Arc<dyn DirectFramebufferIo>, handles: &[u32]) {
    for handle in handles {
        let _ = io.gem_close(*handle);
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::GemHandle,
            None,
        );
    }
}

#[cfg(test)]
pub(crate) fn test_direct_primary_framebuffer(
    framebuffer_id: u32,
) -> (
    Arc<ImportedDirectFramebuffer>,
    DmabufBufferHandle,
    Arc<AtomicU64>,
) {
    #[derive(Debug)]
    struct TestIo {
        framebuffer_id: FramebufferId,
        cleanup_count: Arc<AtomicU64>,
    }

    impl DirectFramebufferIo for TestIo {
        fn prime_fd_to_handle(&self, _dma_buf: BorrowedFd<'_>) -> io::Result<u32> {
            Ok(1)
        }

        fn add_framebuffer(
            &self,
            _descriptor: &ExplicitFramebufferDescriptor,
        ) -> io::Result<FramebufferId> {
            Ok(self.framebuffer_id)
        }

        fn remove_framebuffer(&self, _framebuffer: FramebufferId) -> io::Result<()> {
            self.cleanup_count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn gem_close(&self, _handle: u32) -> io::Result<()> {
            Ok(())
        }
    }

    let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
    let identity = ids.allocate().expect("test buffer identity");
    let buffer = DmabufBufferHandle::new(
        oblivion_one::render_backend::buffer::BufferSize::new(4, 4).expect("test buffer size"),
        DrmFormat::Xrgb8888,
        vec![oblivion_one::render_backend::buffer::DmabufPlane::new(
            std::os::fd::OwnedFd::from(std::fs::File::open("/dev/null").expect("test dma-buf fd")),
            oblivion_one::render_backend::buffer::DmabufPlaneDescriptor {
                plane_index: 0,
                offset: 0,
                stride: 16,
                modifier: DrmModifier::LINEAR,
            },
        )],
    )
    .expect("test dma-buf");
    let cleanup_count = Arc::new(AtomicU64::new(0));
    let io = Arc::new(TestIo {
        framebuffer_id: FramebufferId::new(framebuffer_id).expect("test framebuffer id"),
        cleanup_count: Arc::clone(&cleanup_count),
    });
    let imported =
        ImportedDirectFramebuffer::import(io, Arc::new(AtomicU64::new(0)), &identity, &buffer)
            .expect("test imported framebuffer");
    (Arc::new(imported), buffer, cleanup_count)
}

pub(crate) fn validate_direct_dma_buf(buffer: &DmabufBufferHandle) -> io::Result<()> {
    let planes = buffer.planes();
    if !(1..=4).contains(&planes.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "direct scanout requires one to four dma-buf planes",
        ));
    }
    let first_modifier = planes[0].descriptor().modifier;
    if first_modifier == DrmModifier::INVALID {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "direct scanout rejects DRM_FORMAT_MOD_INVALID",
        ));
    }
    for (index, plane) in planes.iter().enumerate() {
        let descriptor = plane.descriptor();
        if descriptor.plane_index != u32::try_from(index).unwrap_or(u32::MAX) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "direct scanout dma-buf plane indices must be contiguous",
            ));
        }
        if descriptor.stride == 0
            || descriptor.modifier == DrmModifier::INVALID
            || descriptor.offset % 4 != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "direct scanout dma-buf plane has invalid stride or modifier",
            ));
        }
        if descriptor.modifier != first_modifier {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "direct scanout dma-buf modifiers must agree",
            ));
        }
    }
    if !buffer.format().is_opaque_packed_rgb_scanout() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "direct scanout importer only accepts explicitly supported opaque packed RGB formats",
        ));
    }
    if planes.len() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "opaque packed RGB direct scanout must have one plane",
        ));
    }
    let descriptor = planes[0].descriptor();
    let minimum_stride = buffer.size().width.checked_mul(4).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "opaque packed RGB stride overflow",
        )
    })?;
    if descriptor.offset != 0 || descriptor.stride < minimum_stride {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "impossible opaque packed RGB dma-buf layout",
        ));
    }
    Ok(())
}

struct DirectFramebufferCacheEntry {
    framebuffer: Arc<ImportedDirectFramebuffer>,
    identity: WeakBufferIdentity,
    last_used: u64,
}

pub(crate) struct DirectFramebufferCache {
    entries: HashMap<DmabufImageKey, DirectFramebufferCacheEntry>,
    // At most one unconsumed speculative import per output cache.
    // A key, not a framebuffer owner; ordinary admission remains authoritative.
    speculative_key: Option<DmabufImageKey>,
    capacity: usize,
    drm_session_generation: DrmSessionGeneration,
    io: Arc<dyn DirectFramebufferIo>,
    use_counter: u64,
    cleanup_failures: Arc<AtomicU64>,
    hits_total: u64,
    imports_total: u64,
    dead_identity_evictions_total: u64,
    capacity_evictions_total: u64,
    session_rebind_retirements_total: u64,
}

impl DirectFramebufferCache {
    pub(crate) fn new(drm: BorrowedFd<'_>, drm_session_generation: DrmSessionGeneration) -> Self {
        Self::with_io(
            Arc::new(RealDirectFramebufferIo {
                drm_fd: drm.as_raw_fd(),
            }),
            drm_session_generation,
        )
    }

    pub(crate) fn with_io(
        io: Arc<dyn DirectFramebufferIo>,
        drm_session_generation: DrmSessionGeneration,
    ) -> Self {
        Self {
            entries: HashMap::new(),
            speculative_key: None,
            capacity: 64,
            drm_session_generation,
            io,
            use_counter: 0,
            cleanup_failures: Arc::new(AtomicU64::new(0)),
            hits_total: 0,
            imports_total: 0,
            dead_identity_evictions_total: 0,
            capacity_evictions_total: 0,
            session_rebind_retirements_total: 0,
        }
    }

    pub(crate) fn get_or_import(
        &mut self,
        identity: &BufferIdentity,
        buffer: &DmabufBufferHandle,
    ) -> io::Result<(Arc<ImportedDirectFramebuffer>, bool)> {
        self.get_or_import_as(identity, buffer, None)
    }

    /// Speculative registration must not evict live or reusable production
    /// entries, touch their recency, or consume the last free cache slot.
    /// Return a weak reference only for a newly imported allocation.
    pub(crate) fn prepare_if_spare(
        &mut self,
        identity: &BufferIdentity,
        buffer: &DmabufBufferHandle,
    ) -> io::Result<Option<std::sync::Weak<ImportedDirectFramebuffer>>> {
        let key = DmabufImageKey::from_handle(identity.id(), buffer);
        if self.entries.contains_key(&key) {
            return Ok(None);
        }
        if let Some(previous) = self.speculative_key.as_ref() {
            if let Some(entry) = self.entries.get(previous) {
                // Never displace a live allocation merely because a new
                // prediction arrived. A dead, unpinned cold entry is safe
                // to retire using the same lifetime rule as normal cleanup.
                if entry.identity.is_alive() || Arc::strong_count(&entry.framebuffer) != 1 {
                    return Ok(None);
                }
                self.entries.remove(previous);
                self.dead_identity_evictions_total =
                    self.dead_identity_evictions_total.saturating_add(1);
            }
            self.speculative_key = None;
        }
        if self.entries.len().saturating_add(1) >= self.capacity {
            return Ok(None);
        }
        let framebuffer = Arc::new(ImportedDirectFramebuffer::import(
            Arc::clone(&self.io),
            Arc::clone(&self.cleanup_failures),
            identity,
            buffer,
        )?);
        let prepared = Arc::downgrade(&framebuffer);
        self.imports_total = self.imports_total.saturating_add(1);
        // A speculative entry is colder than every normally used entry.
        // The ordinary cache lookup promotes it only when actually needed.
        self.speculative_key = Some(key.clone());
        self.entries.insert(
            key,
            DirectFramebufferCacheEntry {
                framebuffer,
                identity: identity.downgrade(),
                last_used: 0,
            },
        );
        Ok(Some(prepared))
    }

    /// Like `get_or_import`, registering the framebuffer as `fourcc` when
    /// given. The alias is cached under its own key, so the same buffer can be
    /// a primary ARGB framebuffer and an overlay XRGB one at once.
    pub(crate) fn get_or_import_as(
        &mut self,
        identity: &BufferIdentity,
        buffer: &DmabufBufferHandle,
        fourcc: Option<u32>,
    ) -> io::Result<(Arc<ImportedDirectFramebuffer>, bool)> {
        // Validate before cache lookup too: a cursor import must never
        // allow an otherwise ineligible primary buffer through a cache hit.
        validate_direct_dma_buf(buffer)?;
        self.get_or_import_validated(identity, buffer, fourcc)
    }

    pub(crate) fn drm_session_generation(&self) -> DrmSessionGeneration {
        self.drm_session_generation
    }

    pub(crate) fn get_or_import_cursor(
        &mut self,
        identity: &BufferIdentity,
        buffer: &DmabufBufferHandle,
    ) -> io::Result<(Arc<ImportedDirectFramebuffer>, bool)> {
        use oblivion_one::render_backend::buffer::DrmFormat;
        let [plane] = buffer.planes() else {
            return Err(io::Error::other("cursor requires one plane"));
        };
        let descriptor = plane.descriptor();
        let size = buffer.size();
        if buffer.format() != DrmFormat::Argb8888
            || descriptor.modifier != DrmModifier::LINEAR
            || descriptor.plane_index != 0
            || descriptor.offset % 4 != 0
            || descriptor.stride % 4 != 0
            || size.width == 0
            || size.height == 0
            || size
                .width
                .checked_mul(4)
                .is_none_or(|minimum| descriptor.stride < minimum)
        {
            return Err(io::Error::other("invalid linear ARGB cursor layout"));
        }
        self.get_or_import_validated(identity, buffer, None)
    }

    fn get_or_import_validated(
        &mut self,
        identity: &BufferIdentity,
        buffer: &DmabufBufferHandle,
        fourcc: Option<u32>,
    ) -> io::Result<(Arc<ImportedDirectFramebuffer>, bool)> {
        let mut key = DmabufImageKey::from_handle(identity.id(), buffer);
        if let Some(fourcc) = fourcc {
            key = key.with_format(fourcc);
        }
        self.use_counter = self.use_counter.wrapping_add(1);
        if let Some(entry) = self.entries.get_mut(&key) {
            if self.speculative_key.as_ref() == Some(&key) {
                self.speculative_key = None;
            }
            entry.last_used = self.use_counter;
            self.hits_total = self.hits_total.saturating_add(1);
            return Ok((Arc::clone(&entry.framebuffer), true));
        }
        if !self.evict_if_needed() {
            return Err(io::Error::other(
                "direct scanout framebuffer cache is full of live frames",
            ));
        }
        let framebuffer = Arc::new(ImportedDirectFramebuffer::import_validated(
            Arc::clone(&self.io),
            Arc::clone(&self.cleanup_failures),
            identity,
            buffer,
            fourcc,
        )?);
        self.imports_total = self.imports_total.saturating_add(1);
        self.entries.insert(
            key,
            DirectFramebufferCacheEntry {
                framebuffer: Arc::clone(&framebuffer),
                identity: identity.downgrade(),
                last_used: self.use_counter,
            },
        );
        Ok((framebuffer, false))
    }

    /// Imports a temporary framebuffer for the opt-in diagnostic TEST_ONLY
    /// path without reading or mutating the production direct-import cache.
    pub(crate) fn import_for_probe(
        &self,
        identity: &BufferIdentity,
        buffer: &DmabufBufferHandle,
    ) -> io::Result<Arc<ImportedDirectFramebuffer>> {
        ImportedDirectFramebuffer::import(
            Arc::clone(&self.io),
            Arc::new(AtomicU64::new(0)),
            identity,
            buffer,
        )
        .map(Arc::new)
    }

    fn evict_if_needed(&mut self) -> bool {
        let dead_identity_evictions_total = &mut self.dead_identity_evictions_total;
        self.entries.retain(|_, entry| {
            let keep = Arc::strong_count(&entry.framebuffer) != 1 || entry.identity.is_alive();
            if !keep {
                *dead_identity_evictions_total = dead_identity_evictions_total.saturating_add(1);
            }
            keep
        });
        // Normal reclaim can retire the cold entry without consuming it.
        if self
            .speculative_key
            .as_ref()
            .is_some_and(|key| !self.entries.contains_key(key))
        {
            self.speculative_key = None;
        }
        while self.entries.len() >= self.capacity {
            let Some(key) = self
                .entries
                .iter()
                .filter(|(_, entry)| Arc::strong_count(&entry.framebuffer) == 1)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            else {
                return false;
            };
            self.entries.remove(&key);
            if self.speculative_key.as_ref() == Some(&key) {
                self.speculative_key = None;
            }
            self.capacity_evictions_total = self.capacity_evictions_total.saturating_add(1);
        }
        true
    }

    pub(crate) fn rebind_session_generation(
        &mut self,
        drm_session_generation: DrmSessionGeneration,
    ) {
        if self.drm_session_generation == drm_session_generation {
            return;
        }
        self.speculative_key = None;
        let mut entries = self
            .entries
            .drain()
            .map(|(_, entry)| entry)
            .collect::<Vec<_>>();
        self.session_rebind_retirements_total = self
            .session_rebind_retirements_total
            .saturating_add(entries.len() as u64);
        entries.sort_by_key(|entry| entry.last_used);
        for entry in entries {
            drop(entry);
        }
        self.drm_session_generation = drm_session_generation;
    }

    pub(crate) fn disarm_drm_cleanup(&mut self) {
        for entry in self.entries.values() {
            entry.framebuffer.disarm_drm_cleanup();
        }
    }

    pub(crate) fn clear_disarmed(&mut self) {
        self.disarm_drm_cleanup();
        self.speculative_key = None;
        self.entries.clear();
    }

    pub(crate) fn cleanup_failures(&self) -> u64 {
        self.cleanup_failures.load(Ordering::Relaxed)
    }

    pub(crate) fn diagnostics(&self) -> crate::gpu_residency::DirectImportCacheDiagnostics {
        let mut diagnostics = crate::gpu_residency::DirectImportCacheDiagnostics {
            current_entries: self.entries.len() as u64,
            capacity: self.capacity as u64,
            hits_total: self.hits_total,
            imports_total: self.imports_total,
            dead_identity_evictions_total: self.dead_identity_evictions_total,
            capacity_evictions_total: self.capacity_evictions_total,
            session_rebind_retirements_total: self.session_rebind_retirements_total,
            cleanup_failures: self.cleanup_failures(),
            ..Default::default()
        };
        for entry in self.entries.values() {
            if Arc::strong_count(&entry.framebuffer) == 1 {
                diagnostics.reclaimable_entries = diagnostics.reclaimable_entries.saturating_add(1);
            } else {
                diagnostics.externally_pinned_entries =
                    diagnostics.externally_pinned_entries.saturating_add(1);
            }
            if let Some(bytes) = entry.framebuffer.logical_bytes {
                diagnostics.known_logical_mapping_bytes = diagnostics
                    .known_logical_mapping_bytes
                    .saturating_add(bytes);
            } else {
                diagnostics.unknown_logical_mapping_count =
                    diagnostics.unknown_logical_mapping_count.saturating_add(1);
            }
        }
        diagnostics
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::fd::OwnedFd, sync::Mutex};

    use oblivion_one::render_backend::buffer::{
        BufferSize, DmabufPlane, DmabufPlaneDescriptor, DrmFormat,
    };

    #[derive(Default)]
    struct FakeIo {
        next_handle: Mutex<u32>,
        next_fb: Mutex<u32>,
        events: Mutex<Vec<String>>,
        formats: Mutex<Vec<u32>>,
        fail_prime: Mutex<bool>,
        fail_add: Mutex<bool>,
        fail_remove: Mutex<bool>,
    }

    impl DirectFramebufferIo for FakeIo {
        fn prime_fd_to_handle(&self, _dma_buf: BorrowedFd<'_>) -> io::Result<u32> {
            if *self.fail_prime.lock().unwrap() {
                return Err(io::Error::from_raw_os_error(libc::EINVAL));
            }
            let mut next = self.next_handle.lock().unwrap();
            *next = next.saturating_add(1).max(1);
            Ok(*next)
        }

        fn add_framebuffer(
            &self,
            descriptor: &ExplicitFramebufferDescriptor,
        ) -> io::Result<FramebufferId> {
            if *self.fail_add.lock().unwrap() {
                return Err(io::Error::from_raw_os_error(libc::EINVAL));
            }
            let mut next = self.next_fb.lock().unwrap();
            *next = next.saturating_add(1).max(1);
            self.formats.lock().unwrap().push(descriptor.format());
            self.events.lock().unwrap().push("add_fb".into());
            Ok(FramebufferId::new(*next).unwrap())
        }

        fn remove_framebuffer(&self, _framebuffer: FramebufferId) -> io::Result<()> {
            self.events.lock().unwrap().push("rm_fb".into());
            if *self.fail_remove.lock().unwrap() {
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            Ok(())
        }

        fn gem_close(&self, _handle: u32) -> io::Result<()> {
            self.events.lock().unwrap().push("gem_close".into());
            Ok(())
        }
    }

    fn test_buffer(_identity: &BufferIdentity) -> DmabufBufferHandle {
        let size = oblivion_one::render_backend::buffer::BufferSize::new(4, 4).unwrap();
        DmabufBufferHandle::new(
            size,
            DrmFormat::Xrgb8888,
            vec![oblivion_one::render_backend::buffer::DmabufPlane::new(
                OwnedFd::from(std::fs::File::open("/dev/null").unwrap()),
                oblivion_one::render_backend::buffer::DmabufPlaneDescriptor {
                    plane_index: 0,
                    offset: 0,
                    stride: 16,
                    modifier: DrmModifier::LINEAR,
                },
            )],
        )
        .unwrap()
    }

    fn validation_buffer(
        format: DrmFormat,
        descriptors: &[DmabufPlaneDescriptor],
    ) -> DmabufBufferHandle {
        DmabufBufferHandle::new(
            BufferSize::new(4, 4).unwrap(),
            format,
            descriptors
                .iter()
                .map(|descriptor| {
                    DmabufPlane::new(
                        OwnedFd::from(std::fs::File::open("/dev/null").unwrap()),
                        *descriptor,
                    )
                })
                .collect(),
        )
        .unwrap()
    }

    fn valid_descriptor(plane_index: u32) -> DmabufPlaneDescriptor {
        DmabufPlaneDescriptor {
            plane_index,
            offset: 0,
            stride: 16,
            modifier: DrmModifier::LINEAR,
        }
    }

    #[test]
    fn valid_xbgr8888_direct_import_passes_structural_validation() {
        let buffer = validation_buffer(DrmFormat::Xbgr8888, &[valid_descriptor(0)]);

        validate_direct_dma_buf(&buffer).expect("valid XBGR8888 direct buffer");
    }

    #[test]
    fn opaque_10bit_direct_import_preserves_exact_format_and_layout_checks() {
        for fourcc in [*b"XR30", *b"XB30"] {
            let format = DrmFormat::from_fourcc(u32::from_le_bytes(fourcc));
            let buffer = validation_buffer(format, &[valid_descriptor(0)]);
            assert!(validate_direct_dma_buf(&buffer).is_ok());
            let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
            let identity = ids.allocate().unwrap();
            let io = Arc::new(FakeIo::default());
            let imported = ImportedDirectFramebuffer::import(
                io.clone(), Arc::new(AtomicU64::new(0)), &identity, &buffer,
            ).unwrap();
            assert_eq!(imported.format, format.as_fourcc());
            assert_eq!(io.formats.lock().unwrap().as_slice(), &[format.as_fourcc()]);
            let mut bad = valid_descriptor(0);
            bad.stride = 15;
            assert!(validate_direct_dma_buf(&validation_buffer(format, &[bad])).is_err());
            bad = valid_descriptor(0);
            bad.offset = 4;
            assert!(validate_direct_dma_buf(&validation_buffer(format, &[bad])).is_err());
            assert!(validate_direct_dma_buf(&validation_buffer(
                format, &[valid_descriptor(0), valid_descriptor(1)],
            )).is_err());
        }
        for fourcc in [*b"AR30", *b"AB30"] {
            let format = DrmFormat::from_fourcc(u32::from_le_bytes(fourcc));
            assert!(validate_direct_dma_buf(&validation_buffer(format, &[valid_descriptor(0)])).is_err());
        }
    }

    #[test]
    fn xbgr8888_direct_import_rejects_invalid_layout_metadata() {
        let mut too_small_stride = valid_descriptor(0);
        too_small_stride.stride = 15;
        assert!(
            validate_direct_dma_buf(&validation_buffer(DrmFormat::Xbgr8888, &[too_small_stride],))
                .is_err()
        );

        let mut nonzero_offset = valid_descriptor(0);
        nonzero_offset.offset = 4;
        assert!(
            validate_direct_dma_buf(&validation_buffer(DrmFormat::Xbgr8888, &[nonzero_offset],))
                .is_err()
        );

        let mut invalid_modifier = valid_descriptor(0);
        invalid_modifier.modifier = DrmModifier::INVALID;
        assert!(
            validate_direct_dma_buf(&validation_buffer(DrmFormat::Xbgr8888, &[invalid_modifier],))
                .is_err()
        );

        assert!(
            validate_direct_dma_buf(&validation_buffer(
                DrmFormat::Xbgr8888,
                &[valid_descriptor(0), valid_descriptor(1)],
            ))
            .is_err()
        );
    }

    #[test]
    fn xbgr8888_framebuffer_import_preserves_exact_fourcc() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let identity = ids.allocate().unwrap();
        let buffer = validation_buffer(DrmFormat::Xbgr8888, &[valid_descriptor(0)]);
        let io = Arc::new(FakeIo::default());

        let imported = ImportedDirectFramebuffer::import(
            io.clone(),
            Arc::new(AtomicU64::new(0)),
            &identity,
            &buffer,
        )
        .unwrap();

        assert_eq!(imported.format, DrmFormat::XBGR8888_FOURCC);
        assert_eq!(
            io.formats.lock().unwrap().as_slice(),
            &[DrmFormat::XBGR8888_FOURCC]
        );
    }

    #[test]
    fn duplicate_gem_handles_are_closed_once_and_rm_fb_precedes_close() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let identity = ids.allocate().unwrap();
        let io = Arc::new(FakeIo::default());
        let buffer = test_buffer(&identity);
        let imported = ImportedDirectFramebuffer::import(
            io.clone(),
            Arc::new(AtomicU64::new(0)),
            &identity,
            &buffer,
        )
        .unwrap();
        assert_eq!(imported.gem_handles(), &[1]);
        assert!(!imported.gem_handles.spilled());
        drop(imported);
        let events = io.events.lock().unwrap().clone();
        assert_eq!(events, ["add_fb", "rm_fb", "gem_close"]);
    }

    #[test]
    fn an_aliased_format_is_cached_separately_from_the_native_one() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let identity = ids.allocate().unwrap();
        let io = Arc::new(FakeIo::default());
        let mut cache =
            DirectFramebufferCache::with_io(io.clone(), DrmSessionGeneration::new(1).unwrap());
        let buffer = test_buffer(&identity);

        let (native, native_hit) = cache.get_or_import(&identity, &buffer).unwrap();
        // Any fourcc other than the buffer's own stands in for ARGB -> XRGB.
        let alias_fourcc = if native.format == DrmFormat::XRGB8888_FOURCC {
            DrmFormat::XBGR8888_FOURCC
        } else {
            DrmFormat::XRGB8888_FOURCC
        };
        let (alias, alias_hit) = cache
            .get_or_import_as(&identity, &buffer, Some(alias_fourcc))
            .unwrap();
        assert!(!native_hit);
        assert!(!alias_hit, "the alias is its own cache entry");
        assert_eq!(alias.format, alias_fourcc);
        assert_ne!(native.format, alias.format);
        assert_eq!(cache.len(), 2);
        assert!(
            cache
                .get_or_import_as(&identity, &buffer, Some(alias_fourcc))
                .unwrap()
                .1
        );
    }

    #[test]
    fn cache_hits_and_generation_changes_clean_cache_in_order() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let identity = ids.allocate().unwrap();
        let io = Arc::new(FakeIo::default());
        let mut cache =
            DirectFramebufferCache::with_io(io.clone(), DrmSessionGeneration::new(1).unwrap());
        let buffer = test_buffer(&identity);
        assert!(!cache.get_or_import(&identity, &buffer).unwrap().1);
        assert!(cache.get_or_import(&identity, &buffer).unwrap().1);
        assert_eq!(cache.len(), 1);
        let diagnostics = cache.diagnostics();
        assert_eq!(diagnostics.current_entries, 1);
        assert_eq!(diagnostics.capacity, 64);
        assert_eq!(diagnostics.reclaimable_entries, 1);
        assert_eq!(diagnostics.externally_pinned_entries, 0);
        assert_eq!(diagnostics.known_logical_mapping_bytes, 64);
        assert_eq!(diagnostics.unknown_logical_mapping_count, 0);
        assert_eq!(diagnostics.hits_total, 1);
        assert_eq!(diagnostics.imports_total, 1);
        cache.rebind_session_generation(DrmSessionGeneration::new(2).unwrap());
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.diagnostics().session_rebind_retirements_total, 1);
        assert_eq!(*io.events.lock().unwrap(), ["add_fb", "rm_fb", "gem_close"]);
    }

    #[test]
    fn probe_framebuffer_import_does_not_populate_production_cache() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let identity = ids.allocate().unwrap();
        let io = Arc::new(FakeIo::default());
        let cache =
            DirectFramebufferCache::with_io(io.clone(), DrmSessionGeneration::new(1).unwrap());
        let buffer = test_buffer(&identity);

        let imported = cache.import_for_probe(&identity, &buffer).unwrap();
        assert_eq!(cache.len(), 0);
        assert_eq!(io.events.lock().unwrap().as_slice(), ["add_fb"]);
        drop(imported);
        assert_eq!(
            io.events.lock().unwrap().as_slice(),
            ["add_fb", "rm_fb", "gem_close"]
        );
    }

    #[test]
    fn partial_addfb2_failure_closes_imported_gem_handles() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let identity = ids.allocate().unwrap();
        let io = Arc::new(FakeIo {
            fail_add: Mutex::new(true),
            ..Default::default()
        });
        let buffer = test_buffer(&identity);
        let result = ImportedDirectFramebuffer::import(
            io.clone(),
            Arc::new(AtomicU64::new(0)),
            &identity,
            &buffer,
        );
        assert!(result.is_err());
        assert_eq!(*io.events.lock().unwrap(), ["gem_close"]);
    }

    #[test]
    fn import_error_identifies_prime_fd_to_handle_stage() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let identity = ids.allocate().unwrap();
        let io = Arc::new(FakeIo {
            fail_prime: Mutex::new(true),
            ..Default::default()
        });
        let buffer = test_buffer(&identity);

        let error =
            ImportedDirectFramebuffer::import(io, Arc::new(AtomicU64::new(0)), &identity, &buffer)
                .unwrap_err();

        assert!(error.to_string().contains("PRIME_FD_TO_HANDLE"));
    }

    #[test]
    fn import_error_identifies_addfb2_stage_and_layout() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let identity = ids.allocate().unwrap();
        let io = Arc::new(FakeIo {
            fail_add: Mutex::new(true),
            ..Default::default()
        });
        let buffer = test_buffer(&identity);

        let error =
            ImportedDirectFramebuffer::import(io, Arc::new(AtomicU64::new(0)), &identity, &buffer)
                .unwrap_err();
        let message = error.to_string();

        assert!(message.contains("AddFB2"));
        assert!(message.contains("XR24"));
        assert!(message.contains("4x4"));
        assert!(message.contains("modifier=0x0"));
        assert!(message.contains("stride=16"));
    }

    #[test]
    fn dead_identity_is_evicted_before_a_new_cache_entry() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let io = Arc::new(FakeIo::default());
        let mut cache = DirectFramebufferCache::with_io(io, DrmSessionGeneration::new(1).unwrap());
        {
            let identity = ids.allocate().unwrap();
            let buffer = test_buffer(&identity);
            let _ = cache.get_or_import(&identity, &buffer).unwrap();
        }
        let identity = ids.allocate().unwrap();
        let buffer = test_buffer(&identity);
        assert!(!cache.get_or_import(&identity, &buffer).unwrap().1);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.diagnostics().dead_identity_evictions_total, 1);
        assert_eq!(cache.diagnostics().imports_total, 2);
    }

    #[test]
    fn speculative_import_is_cold_deduplicated_and_cannot_displace_production() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let mut cache = DirectFramebufferCache::with_io(
            Arc::new(FakeIo::default()),
            DrmSessionGeneration::new(1).unwrap(),
        );
        cache.capacity = 3;
        let first = ids.allocate().unwrap();
        let pending = ids.allocate().unwrap();
        let next = ids.allocate().unwrap();
        let last = ids.allocate().unwrap();
        let first_buffer = test_buffer(&first);
        let pending_buffer = test_buffer(&pending);
        let next_buffer = test_buffer(&next);
        let last_buffer = test_buffer(&last);
        let (resident, _) = cache.get_or_import(&first, &first_buffer).unwrap();
        let weak = cache
            .prepare_if_spare(&pending, &pending_buffer)
            .unwrap()
            .unwrap();
        assert_eq!(weak.strong_count(), 1);
        assert!(
            cache
                .prepare_if_spare(&pending, &pending_buffer)
                .unwrap()
                .is_none()
        );
        assert!(
            cache
                .prepare_if_spare(&next, &next_buffer)
                .unwrap()
                .is_none()
        );
        assert_eq!(cache.diagnostics().capacity_evictions_total, 0);
        assert_eq!(cache.diagnostics().hits_total, 0);
        // A normal frame may use the spare slot. The next normal import
        // preferentially evicts the unconsumed speculative allocation.
        cache.get_or_import(&next, &next_buffer).unwrap();
        cache.get_or_import(&last, &last_buffer).unwrap();
        assert!(weak.upgrade().is_none());
        assert!(Arc::ptr_eq(
            &resident,
            &cache.get_or_import(&first, &first_buffer).unwrap().0
        ));
    }

    #[test]
    fn speculative_registration_promotes_the_exact_cached_framebuffer() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let mut cache = DirectFramebufferCache::with_io(
            Arc::new(FakeIo::default()),
            DrmSessionGeneration::new(1).unwrap(),
        );
        let identity = ids.allocate().unwrap();
        let buffer = test_buffer(&identity);
        let weak = cache.prepare_if_spare(&identity, &buffer).unwrap().unwrap();
        let (framebuffer, hit) = cache.get_or_import(&identity, &buffer).unwrap();
        assert!(hit);
        assert!(weak.ptr_eq(&Arc::downgrade(&framebuffer)));
        assert_eq!(cache.diagnostics().imports_total, 1);
        assert_eq!(cache.diagnostics().hits_total, 1);
    }

    #[test]
    fn predictive_preparation_is_bounded_until_consumed_or_retired() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let io = Arc::new(FakeIo::default());
        let mut cache =
            DirectFramebufferCache::with_io(io.clone(), DrmSessionGeneration::new(1).unwrap());
        let first = ids.allocate().unwrap();
        let first_buffer = test_buffer(&first);
        let weak = cache
            .prepare_if_spare(&first, &first_buffer)
            .unwrap()
            .unwrap();
        let candidates = (0..64).map(|_| ids.allocate().unwrap()).collect::<Vec<_>>();
        for identity in &candidates {
            assert!(
                cache
                    .prepare_if_spare(identity, &test_buffer(identity))
                    .unwrap()
                    .is_none()
            );
        }
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.diagnostics().imports_total, 1);
        assert_eq!(cache.diagnostics().capacity_evictions_total, 0);
        let (resident, hit) = cache.get_or_import(&first, &first_buffer).unwrap();
        assert!(hit);
        assert!(weak.ptr_eq(&Arc::downgrade(&resident)));
        let second = ids.allocate().unwrap();
        let second_buffer = test_buffer(&second);
        let cold = cache
            .prepare_if_spare(&second, &second_buffer)
            .unwrap()
            .unwrap();
        let pin = cold.upgrade().unwrap();
        drop(second);
        drop(second_buffer);
        let third = &candidates[0];
        assert!(
            cache
                .prepare_if_spare(third, &test_buffer(third))
                .unwrap()
                .is_none()
        );
        drop(pin);
        assert!(
            cache
                .prepare_if_spare(third, &test_buffer(third))
                .unwrap()
                .is_some()
        );
        assert!(cold.upgrade().is_none());
        assert_eq!(cache.diagnostics().dead_identity_evictions_total, 1);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.diagnostics().imports_total, 3);
        assert!(Arc::ptr_eq(
            &resident,
            &cache.get_or_import(&first, &first_buffer).unwrap().0
        ));
        cache.rebind_session_generation(DrmSessionGeneration::new(2).unwrap());
        assert!(cache.speculative_key.is_none());
        assert!(
            cache
                .prepare_if_spare(&candidates[1], &test_buffer(&candidates[1]))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn predictive_preparation_failed_import_does_not_consume_budget() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let io = Arc::new(FakeIo::default());
        let mut cache =
            DirectFramebufferCache::with_io(io.clone(), DrmSessionGeneration::new(1).unwrap());
        let first = ids.allocate().unwrap();
        let next = ids.allocate().unwrap();
        *io.fail_add.lock().unwrap() = true;
        assert!(
            cache
                .prepare_if_spare(&first, &test_buffer(&first))
                .is_err()
        );
        assert!(cache.speculative_key.is_none());
        assert_eq!(cache.len(), 0);
        *io.fail_add.lock().unwrap() = false;
        assert!(
            cache
                .prepare_if_spare(&next, &test_buffer(&next))
                .unwrap()
                .is_some()
        );
        cache.clear_disarmed();
        assert!(cache.speculative_key.is_none());
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn current_or_pending_arc_pins_cache_entry_from_eviction() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let io = Arc::new(FakeIo::default());
        let mut cache = DirectFramebufferCache::with_io(io, DrmSessionGeneration::new(1).unwrap());
        cache.capacity = 1;
        let first_identity = ids.allocate().unwrap();
        let first_buffer = test_buffer(&first_identity);
        let pinned = cache
            .get_or_import(&first_identity, &first_buffer)
            .unwrap()
            .0;
        let second_identity = ids.allocate().unwrap();
        let second_buffer = test_buffer(&second_identity);
        assert!(
            cache
                .get_or_import(&second_identity, &second_buffer)
                .is_err()
        );
        assert_eq!(cache.diagnostics().externally_pinned_entries, 1);
        assert_eq!(cache.diagnostics().capacity_evictions_total, 0);
        drop(pinned);
        assert!(
            cache
                .get_or_import(&second_identity, &second_buffer)
                .is_ok()
        );
        assert_eq!(cache.diagnostics().capacity_evictions_total, 1);
    }

    #[test]
    fn cleanup_failures_are_exposed_in_direct_cache_diagnostics() {
        let mut ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let io = Arc::new(FakeIo {
            fail_remove: Mutex::new(true),
            ..Default::default()
        });
        let mut cache = DirectFramebufferCache::with_io(io, DrmSessionGeneration::new(1).unwrap());
        cache.capacity = 1;

        let first_identity = ids.allocate().unwrap();
        let first_buffer = test_buffer(&first_identity);
        drop(cache.get_or_import(&first_identity, &first_buffer).unwrap());
        let second_identity = ids.allocate().unwrap();
        let second_buffer = test_buffer(&second_identity);
        let _ = cache
            .get_or_import(&second_identity, &second_buffer)
            .unwrap();

        assert_eq!(cache.diagnostics().cleanup_failures, 1);
        assert_eq!(cache.diagnostics().capacity_evictions_total, 1);
    }
}
