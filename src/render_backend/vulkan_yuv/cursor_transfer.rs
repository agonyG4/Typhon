//! Render-thread-confined RGB DMA-BUF transfer for the cursor plane.
//! No context is created by the default compositor path. The caller owns
//! Wayland/KMS leases separately, and must hold both allocations until reap.
use super::{Context, DMA, FOREIGN, Result, SYNC, fd_identity, subresource};
use crate::render_backend::buffer::{
    BufferSize, DmabufBufferHandle, DmabufPlaneDescriptor, DrmFormat, DrmModifier,
};
use ash::vk;
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
    rc::Rc,
};

const FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;
const MAX_EXTENT: u32 = 512;
const MAX_ALLOCATION: u64 = 16 * 1024 * 1024;

fn reject(message: &str) -> Box<dyn std::error::Error> {
    io::Error::other(message).into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImportKey {
    object: (libc::dev_t, libc::ino_t),
    size: BufferSize,
    layout: DmabufPlaneDescriptor,
}
impl ImportKey {
    fn qualify(handle: &DmabufBufferHandle, require_linear: bool) -> Result<Self> {
        let size = handle.size();
        let [plane] = handle.planes() else {
            return Err(reject("cursor transfer requires one plane"));
        };
        let layout = plane.descriptor();
        if handle.format() != DrmFormat::Argb8888
            || size.width == 0
            || size.height == 0
            || size.width > MAX_EXTENT
            || size.height > MAX_EXTENT
            || layout.plane_index != 0
            || layout.modifier == DrmModifier::INVALID
            || (require_linear && layout.modifier != DrmModifier::LINEAR)
            || layout.offset % 4 != 0
            || layout.stride % 4 != 0
            || layout.stride < size.width * 4
        {
            return Err(reject("unqualified ARGB cursor transfer layout"));
        }
        Ok(Self {
            object: fd_identity(plane.fd())?,
            size,
            layout,
        })
    }
}

struct ImportedImage {
    ctx: Rc<Context>,
    key: ImportKey,
    _handle: DmabufBufferHandle,
    image: vk::Image,
    memory: vk::DeviceMemory,
}
impl ImportedImage {
    fn new(
        ctx: Rc<Context>,
        key: ImportKey,
        handle: &DmabufBufferHandle,
        usage: vk::ImageUsageFlags,
    ) -> Result<Self> {
        if !ctx.supported(
            FORMAT,
            key.layout.modifier.0,
            1,
            usage,
            vk::ImageCreateFlags::empty(),
        ) {
            return Err(reject("Vulkan cursor modifier/usage unavailable"));
        }
        let fd = handle.planes()[0].fd().try_clone_to_owned()?;
        let bytes = unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END) };
        let reset = unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_SET) };
        if reset < 0 || bytes <= 0 || bytes as u64 > MAX_ALLOCATION {
            return Err(reject(
                "cursor DMA-BUF allocation length unavailable or exceeds budget",
            ));
        }
        let layouts = [vk::SubresourceLayout::default()
            .offset(key.layout.offset.into())
            .row_pitch(key.layout.stride.into())];
        let mut explicit = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(key.layout.modifier.0)
            .plane_layouts(&layouts);
        let mods = [key.layout.modifier.0];
        let mut native =
            vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&mods);
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(FORMAT)
            .extent(vk::Extent3D {
                width: key.size.width,
                height: key.size.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut external);
        // NVIDIA tiled layout can be underreported by explicit import.
        // Request the exact modifier's native layout and compare it below.
        let info = if key.layout.modifier.0 >> 56 == 3 {
            info.push_next(&mut native)
        } else {
            info.push_next(&mut explicit)
        };
        let mut result = Self {
            ctx,
            key,
            _handle: handle.clone(),
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
        };
        unsafe {
            let d = &result.ctx.device;
            result.image = d.create_image(&info, None)?;
            let req = d.get_image_memory_requirements(result.image);
            let actual = d.get_image_subresource_layout(
                result.image,
                vk::ImageSubresource::default()
                    .aspect_mask(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
            );
            if actual.offset != u64::from(key.layout.offset)
                || actual.row_pitch != u64::from(key.layout.stride)
                || actual.size == 0
                || actual
                    .offset
                    .checked_add(actual.size)
                    .is_none_or(|end| end > bytes as u64)
                || req.size > bytes as u64
            {
                return Err(reject("Vulkan cursor import layout differs from producer"));
            }
            let mut props = vk::MemoryFdPropertiesKHR::default();
            result
                .ctx
                .memory_fd
                .get_memory_fd_properties(DMA, fd.as_raw_fd(), &mut props)?;
            let bits = props.memory_type_bits & req.memory_type_bits;
            let memory_type = (0..result.ctx.memory.memory_type_count)
                .find(|i| bits & (1 << i) != 0)
                .ok_or_else(|| reject("no compatible cursor external memory type"))?;
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(result.image);
            let mut import = vk::ImportMemoryFdInfoKHR::default()
                .handle_type(DMA)
                .fd(fd.as_raw_fd());
            result.memory = d.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(bytes as u64)
                    .memory_type_index(memory_type)
                    .push_next(&mut dedicated)
                    .push_next(&mut import),
                None,
            )?;
            let _ = fd.into_raw_fd();
            d.bind_image_memory(result.image, result.memory, 0)?;
        }
        Ok(result)
    }
}
impl Drop for ImportedImage {
    fn drop(&mut self) {
        unsafe {
            if self.image != vk::Image::null() {
                self.ctx.device.destroy_image(self.image, None);
            }
            if self.memory != vk::DeviceMemory::null() {
                self.ctx.device.free_memory(self.memory, None);
            }
        }
    }
}

struct TransferSlot {
    ctx: Rc<Context>,
    pool: vk::CommandPool,
    command: vk::CommandBuffer,
    waits: [vk::Semaphore; 2],
    signal: vk::Semaphore,
    fence: vk::Fence,
}
impl TransferSlot {
    fn new(ctx: Rc<Context>) -> Result<Self> {
        let mut slot = Self {
            ctx,
            pool: vk::CommandPool::null(),
            command: vk::CommandBuffer::null(),
            waits: [vk::Semaphore::null(); 2],
            signal: vk::Semaphore::null(),
            fence: vk::Fence::null(),
        };
        unsafe {
            let d = &slot.ctx.device;
            slot.pool = d.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(slot.ctx.family)
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                None,
            )?;
            slot.command = d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(slot.pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )?[0];
            for sem in &mut slot.waits {
                *sem = d.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?;
            }
            let mut export = vk::ExportSemaphoreCreateInfo::default().handle_types(SYNC);
            slot.signal = d.create_semaphore(
                &vk::SemaphoreCreateInfo::default().push_next(&mut export),
                None,
            )?;
            slot.fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
        }
        Ok(slot)
    }
    fn reset(&self) -> Result<()> {
        unsafe {
            self.ctx
                .device
                .reset_command_pool(self.pool, vk::CommandPoolResetFlags::empty())?;
            self.ctx.device.reset_fences(&[self.fence])?;
        }
        Ok(())
    }
}
impl Drop for TransferSlot {
    fn drop(&mut self) {
        unsafe {
            let d = &self.ctx.device;
            d.destroy_fence(self.fence, None);
            d.destroy_semaphore(self.signal, None);
            for sem in self.waits {
                d.destroy_semaphore(sem, None);
            }
            d.destroy_command_pool(self.pool, None);
        }
    }
}

fn ownership_barrier(
    image: &ImportedImage,
    acquire: bool,
    source: bool,
) -> vk::ImageMemoryBarrier<'static> {
    let access = if source {
        vk::AccessFlags::TRANSFER_READ
    } else {
        vk::AccessFlags::TRANSFER_WRITE
    };
    let layout = if source {
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL
    } else {
        vk::ImageLayout::TRANSFER_DST_OPTIMAL
    };
    let (src, dst, old, new, read, write) = if acquire {
        (
            FOREIGN,
            image.ctx.family,
            vk::ImageLayout::GENERAL,
            layout,
            vk::AccessFlags::empty(),
            access,
        )
    } else {
        (
            image.ctx.family,
            FOREIGN,
            layout,
            vk::ImageLayout::GENERAL,
            access,
            vk::AccessFlags::empty(),
        )
    };
    vk::ImageMemoryBarrier::default()
        .image(image.image)
        .src_queue_family_index(src)
        .dst_queue_family_index(dst)
        .old_layout(old)
        .new_layout(new)
        .src_access_mask(read)
        .dst_access_mask(write)
        .subresource_range(subresource(vk::ImageAspectFlags::COLOR))
}

/// A failed fence export is not a failed copy. Poll the private submission
/// fence in that case; never infer that storage can be reused.
#[derive(Debug)]
pub enum CursorTransferCompletion {
    SyncFile(OwnedFd),
    AlreadySignaled,
    PollRequired,
}
#[derive(Debug)]
pub enum CursorTransferError {
    Rejected(String),
    CompletionUncertain(String),
}
impl std::fmt::Display for CursorTransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(s) => write!(f, "cursor transfer rejected: {s}"),
            Self::CompletionUncertain(s) => write!(f, "cursor transfer completion uncertain: {s}"),
        }
    }
}
impl std::error::Error for CursorTransferError {}
fn rejected(e: impl std::fmt::Display) -> CursorTransferError {
    CursorTransferError::Rejected(e.to_string())
}
fn uncertain(e: impl std::fmt::Display) -> CursorTransferError {
    CursorTransferError::CompletionUncertain(e.to_string())
}

/// One reusable command slot and one imported source/destination pair.
/// Use only for compositor-owned intermediates and LINEAR cursor backing.
/// The caller must retain protocol and physical-use guards independently of
/// the imported handles, and supply all producer dependencies.
pub struct VulkanCursorTransfer {
    ctx: Rc<Context>,
    slot: Option<TransferSlot>,
    source: Option<ImportedImage>,
    destination: Option<ImportedImage>,
    pending: bool,
    poisoned: bool,
    discard_slot: bool,
    submissions: u64,
    slot_creations: u64,
    image_imports: u64,
}
impl VulkanCursorTransfer {
    pub fn new(render_major: i64, render_minor: i64) -> Result<Self> {
        Ok(Self {
            ctx: Context::new(render_major, render_minor)?,
            slot: None,
            source: None,
            destination: None,
            pending: false,
            poisoned: false,
            discard_slot: false,
            submissions: 0,
            slot_creations: 0,
            image_imports: 0,
        })
    }
    /// Intersect these exact modifiers with the owning EGL renderable
    /// formats before GBM allocation. An implicit GBM choice is not proof.
    pub fn source_modifier_supported(&self, modifier: DrmModifier) -> bool {
        modifier != DrmModifier::INVALID
            && self.ctx.supported(
                FORMAT,
                modifier.0,
                1,
                vk::ImageUsageFlags::TRANSFER_SRC,
                vk::ImageCreateFlags::empty(),
            )
    }

    #[cfg(feature = "vulkan-cursor-qualification")]
    pub fn roundtrip_modifier_supported(&self, modifier: DrmModifier) -> bool {
        self.source_modifier_supported(modifier)
            && self.ctx.supported(
                FORMAT,
                modifier.0,
                1,
                vk::ImageUsageFlags::TRANSFER_DST,
                vk::ImageCreateFlags::empty(),
            )
    }

    pub fn stats(&self) -> (u64, u64, u64) {
        (self.submissions, self.slot_creations, self.image_imports)
    }

    /// A successful reap (true) is the private Vulkan execution proof. A
    /// sync-file is an additional transferable dependency, not a reuse token.
    pub fn reap(&mut self) -> std::result::Result<bool, CursorTransferError> {
        if self.poisoned {
            return Err(uncertain("backend quarantined"));
        }
        if !self.pending {
            return Ok(true);
        }
        let result = unsafe {
            self.ctx
                .device
                .get_fence_status(self.slot.as_ref().unwrap().fence)
        };
        match result {
            Ok(false) => Ok(false),
            Ok(true) => {
                self.pending = false;
                if self.discard_slot {
                    self.slot.take();
                    self.discard_slot = false;
                }
                Ok(true)
            }
            Err(e) => {
                self.poisoned = true;
                Err(uncertain(e))
            }
        }
    }

    pub fn submit(
        &mut self,
        source: &DmabufBufferHandle,
        destination: &DmabufBufferHandle,
        source_acquire: Option<OwnedFd>,
        destination_acquire: Option<OwnedFd>,
    ) -> std::result::Result<CursorTransferCompletion, CursorTransferError> {
        self.submit_inner(
            source,
            destination,
            source_acquire,
            destination_acquire,
            true,
        )
    }

    #[cfg(feature = "vulkan-cursor-qualification")]
    #[doc(hidden)]
    pub fn copy_back_for_qualification(
        &mut self,
        source: &DmabufBufferHandle,
        destination: &DmabufBufferHandle,
        source_acquire: Option<OwnedFd>,
    ) -> std::result::Result<CursorTransferCompletion, CursorTransferError> {
        self.submit_inner(source, destination, source_acquire, None, false)
    }

    fn submit_inner(
        &mut self,
        source: &DmabufBufferHandle,
        destination: &DmabufBufferHandle,
        source_acquire: Option<OwnedFd>,
        destination_acquire: Option<OwnedFd>,
        linear: bool,
    ) -> std::result::Result<CursorTransferCompletion, CursorTransferError> {
        if !self.reap()? {
            return Err(rejected("transfer slot busy"));
        }
        let src = ImportKey::qualify(source, false).map_err(rejected)?;
        let dst = ImportKey::qualify(destination, linear).map_err(rejected)?;
        if src.object == dst.object || src.size != dst.size {
            return Err(rejected("aliased or unequal cursor transfer images"));
        }
        if self.source.as_ref().is_none_or(|image| image.key != src) {
            self.source = Some(
                ImportedImage::new(
                    self.ctx.clone(),
                    src,
                    source,
                    vk::ImageUsageFlags::TRANSFER_SRC,
                )
                .map_err(rejected)?,
            );
            self.image_imports += 1;
        }
        if self
            .destination
            .as_ref()
            .is_none_or(|image| image.key != dst)
        {
            self.destination = Some(
                ImportedImage::new(
                    self.ctx.clone(),
                    dst,
                    destination,
                    vk::ImageUsageFlags::TRANSFER_DST,
                )
                .map_err(rejected)?,
            );
            self.image_imports += 1;
        }
        if self.slot.is_none() {
            self.slot = Some(TransferSlot::new(self.ctx.clone()).map_err(rejected)?);
            self.slot_creations += 1;
        }
        // On any pre-submit failure discard the slot: imported temporary
        // semaphore payloads may not have been consumed.
        let count = match self.record(source_acquire, destination_acquire) {
            Ok(count) => count,
            Err(e) => {
                self.slot.take();
                return Err(rejected(e));
            }
        };
        let slot = self.slot.as_ref().unwrap();
        let masks = [vk::PipelineStageFlags::TRANSFER; 2];
        let cmds = [slot.command];
        let signals = [slot.signal];
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(&slot.waits[..count])
            .wait_dst_stage_mask(&masks[..count])
            .command_buffers(&cmds)
            .signal_semaphores(&signals);
        // Conservative: even an exceptional queue-submit error must not
        // release external resources until completion is established.
        self.pending = true;
        if let Err(e) = unsafe {
            self.ctx
                .device
                .queue_submit(self.ctx.queue, &[submit], slot.fence)
        } {
            self.poisoned = true;
            return Err(uncertain(e));
        }
        self.submissions += 1;
        match unsafe {
            self.ctx.semaphore_fd.get_semaphore_fd(
                &vk::SemaphoreGetFdInfoKHR::default()
                    .semaphore(slot.signal)
                    .handle_type(SYNC),
            )
        } {
            Ok(raw) if raw >= 0 => Ok(CursorTransferCompletion::SyncFile(unsafe {
                OwnedFd::from_raw_fd(raw)
            })),
            Ok(-1) => Ok(CursorTransferCompletion::AlreadySignaled),
            _ => {
                self.discard_slot = true;
                Ok(CursorTransferCompletion::PollRequired)
            }
        }
    }

    fn record(
        &self,
        source_acquire: Option<OwnedFd>,
        destination_acquire: Option<OwnedFd>,
    ) -> Result<usize> {
        let slot = self.slot.as_ref().unwrap();
        let source = self.source.as_ref().unwrap();
        let destination = self.destination.as_ref().unwrap();
        let d = &self.ctx.device;
        let cmd = slot.command;
        slot.reset()?;
        unsafe {
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            let barriers = [
                ownership_barrier(source, true, true),
                ownership_barrier(destination, true, false),
            ];
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barriers,
            );
            let sub = vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .layer_count(1);
            let copy = vk::ImageCopy::default()
                .src_subresource(sub)
                .dst_subresource(sub)
                .extent(vk::Extent3D {
                    width: source.key.size.width,
                    height: source.key.size.height,
                    depth: 1,
                });
            d.cmd_copy_image(
                cmd,
                source.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                destination.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[copy],
            );
            let barriers = [
                ownership_barrier(source, false, true),
                ownership_barrier(destination, false, false),
            ];
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barriers,
            );
            d.end_command_buffer(cmd)?;
            let mut count = 0;
            for fd in [source_acquire, destination_acquire].into_iter().flatten() {
                self.ctx.semaphore_fd.import_semaphore_fd(
                    &vk::ImportSemaphoreFdInfoKHR::default()
                        .semaphore(slot.waits[count])
                        .flags(vk::SemaphoreImportFlags::TEMPORARY)
                        .handle_type(SYNC)
                        .fd(fd.as_raw_fd()),
                )?;
                let _ = fd.into_raw_fd();
                count += 1;
            }
            Ok(count)
        }
    }

    /// Bounded wait only for explicit teardown/recovery, never normal input.
    pub fn drain(&mut self, timeout_ns: u64) -> std::result::Result<(), CursorTransferError> {
        if self.poisoned {
            return Err(uncertain("backend quarantined"));
        }
        if self.pending {
            if let Err(e) = unsafe {
                self.ctx.device.wait_for_fences(
                    &[self.slot.as_ref().unwrap().fence],
                    true,
                    timeout_ns,
                )
            } {
                return Err(uncertain(e));
            }
            self.reap()?;
        }
        Ok(())
    }
}
impl Drop for VulkanCursorTransfer {
    fn drop(&mut self) {
        if self.drain(5_000_000_000).is_err() {
            // Never destroy device memory or command resources still possibly
            // in use. The owning worker must quarantine its protocol leases.
            std::mem::forget((
                self.slot.take(),
                self.source.take(),
                self.destination.take(),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_backend::buffer::DmabufPlane;
    fn fixture(modifier: DrmModifier, format: DrmFormat) -> DmabufBufferHandle {
        DmabufBufferHandle::new(
            BufferSize::new(32, 32).unwrap(),
            format,
            vec![DmabufPlane::new(
                std::fs::File::open("/dev/null").unwrap().into(),
                DmabufPlaneDescriptor {
                    plane_index: 0,
                    offset: 0,
                    stride: 128,
                    modifier,
                },
            )],
        )
        .unwrap()
    }
    #[test]
    fn cursor_transfer_accepts_only_explicit_argb_and_linear_destination() {
        let linear = fixture(DrmModifier::LINEAR, DrmFormat::Argb8888);
        assert!(ImportKey::qualify(&linear, true).is_ok());
        let tiled = fixture(DrmModifier(0x0300000000606011), DrmFormat::Argb8888);
        assert!(ImportKey::qualify(&tiled, false).is_ok());
        assert!(ImportKey::qualify(&tiled, true).is_err());
        assert!(
            ImportKey::qualify(&fixture(DrmModifier::INVALID, DrmFormat::Argb8888), false).is_err()
        );
        assert!(
            ImportKey::qualify(&fixture(DrmModifier::LINEAR, DrmFormat::Xrgb8888), true).is_err()
        );
    }
}
