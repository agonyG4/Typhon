//! Experimental, render-thread-confined Vulkan conversion backend.
//! No Vulkan device is created until LazyYuvBackend::get_or_init is called.
//! Callers must provide producer sync-files and retain the returned output
//! until GLES has queued its release fence. Wayland admission is opt-in.
use super::{
    buffer::{
        BufferId, BufferIdentity, BufferSize, DmabufBufferHandle, DmabufImageKey, DrmModifier,
        WeakBufferIdentity,
    },
    yuv::{Yuv420Conversion, Yuv420Format},
};
use ash::{Device, Entry, Instance, vk};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::CStr,
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd},
    rc::Rc,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_IMPORTS: usize = 32;
// Bound resident output storage by bytes as well as a generous slot cap.
// Several concurrently visible videos must not exhaust a three-slot pool.
const MAX_OUTPUTS: usize = 16;
const MAX_OUTPUT_BYTES: u64 = 128 * 1024 * 1024;
const MAX_IN_FLIGHT: usize = 16;
const DMA: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
const SYNC: vk::ExternalSemaphoreHandleTypeFlags = vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD;
const FOREIGN: u32 = vk::QUEUE_FAMILY_FOREIGN_EXT;

fn error(s: &str) -> Box<dyn std::error::Error> {
    io::Error::other(s).into()
}

/// GPU completion could not be established after an exceptional submit.
#[derive(Debug)]
pub struct YuvCompletionFailure(Box<dyn std::error::Error>);
impl std::fmt::Display for YuvCompletionFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "YUV completion could not be established: {}", self.0)
    }
}
impl std::error::Error for YuvCompletionFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

struct InstanceOwner {
    _entry: Entry,
    instance: Instance,
}
impl Drop for InstanceOwner {
    fn drop(&mut self) {
        unsafe { self.instance.destroy_instance(None) }
    }
}

type FormatSupportKey = (
    vk::Format,
    u64,
    usize,
    vk::ImageUsageFlags,
    vk::ImageCreateFlags,
);
struct Context {
    instance: InstanceOwner,
    physical: vk::PhysicalDevice,
    device: Device,
    queue: vk::Queue,
    family: u32,
    memory: vk::PhysicalDeviceMemoryProperties,
    render_node: (i64, i64),
    memory_fd: ash::khr::external_memory_fd::Device,
    semaphore_fd: ash::khr::external_semaphore_fd::Device,
    support_cache: RefCell<HashMap<FormatSupportKey, bool>>,
    modifier_cache: RefCell<HashMap<(vk::Format, u64), vk::FormatFeatureFlags>>,
}
impl Drop for Context {
    fn drop(&mut self) {
        unsafe { self.device.destroy_device(None) }
    }
}
impl Context {
    fn new(render_major: i64, render_minor: i64) -> Result<Rc<Self>> {
        unsafe {
            let entry = Entry::load()?;
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_2);
            let instance = entry.create_instance(
                &vk::InstanceCreateInfo::default().application_info(&app),
                None,
            )?;
            let owner = InstanceOwner {
                _entry: entry,
                instance,
            };
            let instance = &owner.instance;
            let required = [
                ash::ext::physical_device_drm::NAME,
                ash::ext::image_drm_format_modifier::NAME,
                ash::ext::external_memory_dma_buf::NAME,
                ash::khr::external_memory_fd::NAME,
                ash::khr::external_semaphore_fd::NAME,
                ash::ext::queue_family_foreign::NAME,
            ];
            let mut selected = None;
            for physical in instance.enumerate_physical_devices()? {
                let extensions = instance.enumerate_device_extension_properties(physical)?;
                if !required.iter().all(|name| {
                    extensions
                        .iter()
                        .any(|ext| CStr::from_ptr(ext.extension_name.as_ptr()) == *name)
                }) {
                    continue;
                }
                let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
                let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
                instance.get_physical_device_properties2(physical, &mut properties);
                if properties.properties.api_version < vk::API_VERSION_1_2
                    || drm.has_render == 0
                    || drm.render_major != render_major
                    || drm.render_minor != render_minor
                {
                    continue;
                }
                let sem_info = vk::PhysicalDeviceExternalSemaphoreInfo::default().handle_type(SYNC);
                let mut sem_props = vk::ExternalSemaphoreProperties::default();
                instance.get_physical_device_external_semaphore_properties(
                    physical,
                    &sem_info,
                    &mut sem_props,
                );
                if !sem_props.external_semaphore_features.contains(
                    vk::ExternalSemaphoreFeatureFlags::IMPORTABLE
                        | vk::ExternalSemaphoreFeatureFlags::EXPORTABLE,
                ) {
                    continue;
                }
                if let Some(family) = instance
                    .get_physical_device_queue_family_properties(physical)
                    .iter()
                    .position(|q| {
                        q.queue_count > 0 && q.queue_flags.contains(vk::QueueFlags::COMPUTE)
                    })
                {
                    selected = Some((physical, family as u32));
                    break;
                }
            }
            let (physical, family) = selected.ok_or_else(|| {
                error("no matching Vulkan render node with DMA-BUF and sync-file interop")
            })?;
            let priority = [1.0];
            let queues = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(family)
                .queue_priorities(&priority)];
            let extensions = required.map(|n| n.as_ptr());
            let device = instance.create_device(
                physical,
                &vk::DeviceCreateInfo::default()
                    .queue_create_infos(&queues)
                    .enabled_extension_names(&extensions),
                None,
            )?;
            let queue = device.get_device_queue(family, 0);
            let memory = instance.get_physical_device_memory_properties(physical);
            let memory_fd = ash::khr::external_memory_fd::Device::new(instance, &device);
            let semaphore_fd = ash::khr::external_semaphore_fd::Device::new(instance, &device);
            Ok(Rc::new(Self {
                instance: owner,
                physical,
                device,
                queue,
                family,
                memory,
                render_node: (render_major, render_minor),
                memory_fd,
                semaphore_fd,
                support_cache: RefCell::new(HashMap::new()),
                modifier_cache: RefCell::new(HashMap::new()),
            }))
        }
    }

    fn modifier_features(&self, format: vk::Format, modifier: u64) -> vk::FormatFeatureFlags {
        let key = (format, modifier);
        if let Some(value) = self.modifier_cache.borrow().get(&key).copied() {
            return value;
        }
        let value = self.query_modifier_features(format, modifier);
        let mut cache = self.modifier_cache.borrow_mut();
        if cache.len() < 128 {
            cache.insert(key, value);
        }
        value
    }
    fn query_modifier_features(&self, format: vk::Format, modifier: u64) -> vk::FormatFeatureFlags {
        unsafe {
            let instance = &self.instance.instance;
            let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
            instance.get_physical_device_format_properties2(
                self.physical,
                format,
                &mut vk::FormatProperties2::default().push_next(&mut list),
            );
            if list.drm_format_modifier_count == 0 || list.drm_format_modifier_count > 4096 {
                return vk::FormatFeatureFlags::empty();
            }
            let mut mods = vec![
                vk::DrmFormatModifierPropertiesEXT::default();
                list.drm_format_modifier_count as usize
            ];
            let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
                .drm_format_modifier_properties(&mut mods);
            instance.get_physical_device_format_properties2(
                self.physical,
                format,
                &mut vk::FormatProperties2::default().push_next(&mut list),
            );
            mods.into_iter()
                .find(|m| m.drm_format_modifier == modifier)
                .map(|m| m.drm_format_modifier_tiling_features)
                .unwrap_or_default()
        }
    }

    fn supported(
        &self,
        format: vk::Format,
        modifier: u64,
        planes: usize,
        usage: vk::ImageUsageFlags,
        flags: vk::ImageCreateFlags,
    ) -> bool {
        let key = (format, modifier, planes, usage, flags);
        if let Some(value) = self.support_cache.borrow().get(&key).copied() {
            return value;
        }
        let value = self.query_supported(format, modifier, planes, usage, flags);
        let mut cache = self.support_cache.borrow_mut();
        if cache.len() < 128 {
            cache.insert(key, value);
        }
        value
    }
    fn query_supported(
        &self,
        format: vk::Format,
        modifier: u64,
        planes: usize,
        usage: vk::ImageUsageFlags,
        flags: vk::ImageCreateFlags,
    ) -> bool {
        unsafe {
            let instance = &self.instance.instance;
            let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
            instance.get_physical_device_format_properties2(
                self.physical,
                format,
                &mut vk::FormatProperties2::default().push_next(&mut list),
            );
            if list.drm_format_modifier_count == 0 || list.drm_format_modifier_count > 4096 {
                return false;
            }
            let mut mods = vec![
                vk::DrmFormatModifierPropertiesEXT::default();
                list.drm_format_modifier_count as usize
            ];
            let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
                .drm_format_modifier_properties(&mut mods);
            instance.get_physical_device_format_properties2(
                self.physical,
                format,
                &mut vk::FormatProperties2::default().push_next(&mut list),
            );
            let features = if usage.contains(vk::ImageUsageFlags::STORAGE) {
                vk::FormatFeatureFlags::STORAGE_IMAGE
            } else {
                vk::FormatFeatureFlags::SAMPLED_IMAGE
            };
            let features = if flags.contains(vk::ImageCreateFlags::DISJOINT) {
                features | vk::FormatFeatureFlags::DISJOINT
            } else {
                features
            };
            if !mods.iter().any(|m| {
                m.drm_format_modifier == modifier
                    && m.drm_format_modifier_plane_count as usize == planes
                    && m.drm_format_modifier_tiling_features.contains(features)
            }) {
                return false;
            }
            let mut modifier_info = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
                .drm_format_modifier(modifier)
                .sharing_mode(vk::SharingMode::EXCLUSIVE);
            let mut external =
                vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(DMA);
            let info = vk::PhysicalDeviceImageFormatInfo2::default()
                .format(format)
                .ty(vk::ImageType::TYPE_2D)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(usage)
                .flags(flags)
                .push_next(&mut modifier_info)
                .push_next(&mut external);
            let mut external_props = vk::ExternalImageFormatProperties::default();
            if instance
                .get_physical_device_image_format_properties2(
                    self.physical,
                    &info,
                    &mut vk::ImageFormatProperties2::default().push_next(&mut external_props),
                )
                .is_err()
            {
                return false;
            }
            let features = external_props
                .external_memory_properties
                .external_memory_features;
            features.contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
                && !(flags.contains(vk::ImageCreateFlags::DISJOINT)
                    && features.contains(vk::ExternalMemoryFeatureFlags::DEDICATED_ONLY))
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageKind {
    Source(Yuv420Format),
    Output,
}
impl ImageKind {
    fn format(self) -> vk::Format {
        match self {
            Self::Source(Yuv420Format::Nv12) => vk::Format::G8_B8R8_2PLANE_420_UNORM,
            Self::Source(Yuv420Format::P010) => {
                vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
            }
            Self::Output => vk::Format::R8G8B8A8_UNORM,
        }
    }
    fn usage(self) -> vk::ImageUsageFlags {
        match self {
            Self::Source(_) => vk::ImageUsageFlags::SAMPLED,
            Self::Output => vk::ImageUsageFlags::STORAGE,
        }
    }
    fn flags(self) -> vk::ImageCreateFlags {
        match self {
            Self::Source(_) => vk::ImageCreateFlags::MUTABLE_FORMAT,
            Self::Output => vk::ImageCreateFlags::empty(),
        }
    }
    fn views(self) -> Vec<(vk::Format, vk::ImageAspectFlags)> {
        use vk::{Format as F, ImageAspectFlags as A};
        match self {
            Self::Source(Yuv420Format::Nv12) => {
                vec![(F::R8_UNORM, A::PLANE_0), (F::R8G8_UNORM, A::PLANE_1)]
            }
            Self::Source(Yuv420Format::P010) => vec![
                (F::R10X6_UNORM_PACK16, A::PLANE_0),
                (F::R10X6G10X6_UNORM_2PACK16, A::PLANE_1),
            ],
            Self::Output => vec![(F::R8G8B8A8_UNORM, A::COLOR)],
        }
    }
}
fn fd_identity(fd: BorrowedFd<'_>) -> io::Result<(libc::dev_t, libc::ino_t)> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let stat = unsafe { stat.assume_init() };
    Ok((stat.st_dev, stat.st_ino))
}

struct Image {
    ctx: Rc<Context>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    extra_memory: vk::DeviceMemory,
    extra_image: vk::Image,
    views: Vec<vk::ImageView>,
    kind: ImageKind,
    size: BufferSize,
    linear_chroma: bool,
}
impl Drop for Image {
    fn drop(&mut self) {
        unsafe {
            let d = &self.ctx.device;
            for view in self.views.drain(..) {
                d.destroy_image_view(view, None);
            }
            if self.image != vk::Image::null() {
                d.destroy_image(self.image, None);
            }
            if self.extra_image != vk::Image::null() {
                d.destroy_image(self.extra_image, None);
            }
            if self.extra_memory != vk::DeviceMemory::null() {
                d.free_memory(self.extra_memory, None);
            }
            if self.memory != vk::DeviceMemory::null() {
                d.free_memory(self.memory, None);
            }
        }
    }
}
impl Image {
    fn import(ctx: Rc<Context>, handle: &DmabufBufferHandle, kind: ImageKind) -> Result<Self> {
        Self::import_with_usage(ctx, handle, kind, kind.usage())
    }
    /// Some drivers support raw-plane DMA-BUF import but not external
    /// DISJOINT multi-planar images. Import each allocation as its own
    /// single-plane image, preserving the producer's actual pitch and offset.
    fn import_independent_planes(
        ctx: Rc<Context>,
        handle: &DmabufBufferHandle,
        kind: ImageKind,
        usage: vk::ImageUsageFlags,
    ) -> Result<Self> {
        let ImageKind::Source(_) = kind else {
            return Err(error("independent output planes not supported"));
        };
        let size = handle.size();
        let mut result = Self {
            ctx,
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            extra_memory: vk::DeviceMemory::null(),
            extra_image: vk::Image::null(),
            views: vec![],
            kind,
            size,
            linear_chroma: false,
        };
        let views = kind.views();
        for (index, plane) in handle.planes().iter().enumerate() {
            let desc = plane.descriptor();
            let format = views[index].0;
            if !result.ctx.supported(
                format,
                desc.modifier.0,
                1,
                usage,
                vk::ImageCreateFlags::empty(),
            ) {
                return Err(error(
                    "independent raw-plane DMA-BUF format/modifier unsupported",
                ));
            }
            let extent = vk::Extent3D {
                width: if index == 0 {
                    size.width
                } else {
                    size.width.div_ceil(2)
                },
                height: if index == 0 {
                    size.height
                } else {
                    size.height.div_ceil(2)
                },
                depth: 1,
            };
            let layouts = [vk::SubresourceLayout::default()
                .offset(desc.offset.into())
                .row_pitch(desc.stride.into())];
            let mut drm = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                .drm_format_modifier(desc.modifier.0)
                .plane_layouts(&layouts);
            let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA);
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(extent)
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .push_next(&mut drm)
                .push_next(&mut external);
            unsafe {
                let d = &result.ctx.device;
                let image = d.create_image(&info, None)?;
                if index == 0 {
                    result.image = image;
                } else {
                    result.extra_image = image;
                }
                let req = d.get_image_memory_requirements(image);
                let layout = d.get_image_subresource_layout(
                    image,
                    vk::ImageSubresource::default()
                        .aspect_mask(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
                );
                if layout.offset != u64::from(desc.offset)
                    || layout.row_pitch != u64::from(desc.stride)
                    || layout.size == 0
                    || layout
                        .offset
                        .checked_add(layout.size)
                        .is_none_or(|end| end > req.size)
                {
                    return Err(error(&format!(
                        "independent plane {index} layout mismatch: {layout:?} req={req:?} producer={desc:?}"
                    )));
                }
                let fd = plane.fd().try_clone_to_owned()?;
                let mut props = vk::MemoryFdPropertiesKHR::default();
                result
                    .ctx
                    .memory_fd
                    .get_memory_fd_properties(DMA, fd.as_raw_fd(), &mut props)?;
                let bits = props.memory_type_bits & req.memory_type_bits;
                let memory_type = (0..result.ctx.memory.memory_type_count)
                    .find(|i| bits & (1 << i) != 0)
                    .ok_or_else(|| error("no compatible independent plane memory type"))?;
                let bytes = libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END);
                let _ = libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_SET);
                if bytes <= 0 || (bytes as u64) < req.size {
                    return Err(error(&format!(
                        "independent plane {index} too small: {bytes} < {}",
                        req.size
                    )));
                }
                let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
                let mut import = vk::ImportMemoryFdInfoKHR::default()
                    .handle_type(DMA)
                    .fd(fd.as_raw_fd());
                let mem = d.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(bytes as u64)
                        .memory_type_index(memory_type)
                        .push_next(&mut dedicated)
                        .push_next(&mut import),
                    None,
                )?;
                let _ = fd.into_raw_fd();
                if index == 0 {
                    result.memory = mem;
                } else {
                    result.extra_memory = mem;
                }
                d.bind_image_memory(image, mem, 0)?;
                result.views.push(
                    d.create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(image)
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(format)
                            .subresource_range(subresource(vk::ImageAspectFlags::COLOR)),
                        None,
                    )?,
                );
            }
        }
        result.linear_chroma = result
            .ctx
            .modifier_features(views[1].0, handle.planes()[1].descriptor().modifier.0)
            .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR);
        Ok(result)
    }
    fn import_with_usage(
        ctx: Rc<Context>,
        handle: &DmabufBufferHandle,
        kind: ImageKind,
        usage: vk::ImageUsageFlags,
    ) -> Result<Self> {
        let size = handle.size();
        let planes = handle.planes();
        let count = if kind == ImageKind::Output { 1 } else { 2 };
        if planes.len() != count
            || size.width == 0
            || size.height == 0
            || (kind == ImageKind::Output
                && handle.format().as_fourcc() != u32::from_le_bytes(*b"AB24"))
        {
            return Err(error("invalid conversion DMA-BUF format or plane count"));
        }
        let modifier = planes[0].descriptor().modifier;
        let identity = fd_identity(planes[0].fd())?;
        let mut disjoint = false;
        for (index, plane) in planes.iter().enumerate() {
            let desc = plane.descriptor();
            if desc.plane_index as usize != index
                || desc.modifier != modifier
                || desc.stride == 0
                || modifier == DrmModifier::INVALID
            {
                return Err(error(
                    "only explicit-modifier DMA-BUFs with matching plane modifiers are qualified",
                ));
            }
            disjoint |= fd_identity(plane.fd())? != identity;
        }
        let flags = kind.flags()
            | if disjoint {
                vk::ImageCreateFlags::DISJOINT
            } else {
                vk::ImageCreateFlags::empty()
            };
        if disjoint && !ctx.supported(kind.format(), modifier.0, count, usage, flags) {
            return Self::import_independent_planes(ctx, handle, kind, usage);
        }
        if !ctx.supported(kind.format(), modifier.0, count, usage, flags) {
            return Err(error("unsupported Vulkan DMA-BUF format/modifier"));
        }
        let layouts: Vec<_> = planes
            .iter()
            .map(|p| {
                let desc = p.descriptor();
                vk::SubresourceLayout::default()
                    .offset(desc.offset.into())
                    .row_pitch(desc.stride.into())
            })
            .collect();
        let mut drm = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(modifier.0)
            .plane_layouts(&layouts);
        // NVIDIA's explicit multi-plane tiled import can underreport memory
        // requirements while returning success. Request its native layout
        // instead, but never reinterpret a mismatching producer layout.
        let use_native_layout = kind != ImageKind::Output && modifier.0 >> 56 == 0x03;
        let mods = [modifier.0];
        let mut native_layout =
            vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&mods);
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA);
        let info = vk::ImageCreateInfo::default()
            .flags(flags)
            .image_type(vk::ImageType::TYPE_2D)
            .format(kind.format())
            .extent(vk::Extent3D {
                width: size.width,
                height: size.height,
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
        let info = if use_native_layout {
            info.push_next(&mut native_layout)
        } else {
            info.push_next(&mut drm)
        };
        let mut result = Self {
            ctx,
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            extra_memory: vk::DeviceMemory::null(),
            extra_image: vk::Image::null(),
            views: vec![],
            kind,
            size,
            linear_chroma: false,
        };
        unsafe {
            let d = &result.ctx.device;
            result.image = d.create_image(&info, None)?;
            let memory_aspects = [
                vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
                vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
            ];
            let mut requirements = [vk::MemoryRequirements::default(); 2];
            if disjoint {
                for (index, aspect) in memory_aspects.into_iter().enumerate() {
                    let mut plane =
                        vk::ImagePlaneMemoryRequirementsInfo::default().plane_aspect(aspect);
                    let info = vk::ImageMemoryRequirementsInfo2::default()
                        .image(result.image)
                        .push_next(&mut plane);
                    let mut dedicated = vk::MemoryDedicatedRequirements::default();
                    let mut req = vk::MemoryRequirements2::default().push_next(&mut dedicated);
                    d.get_image_memory_requirements2(&info, &mut req);
                    requirements[index] = req.memory_requirements;
                    if dedicated.requires_dedicated_allocation != 0 {
                        return Err(error(
                            "disjoint plane requires unsupported dedicated allocation",
                        ));
                    }
                }
            } else {
                requirements[0] = d.get_image_memory_requirements(result.image);
            }
            // Validate the actual memory layout per object; never use logical
            // width or an inferred offset in place of the producer metadata.
            for (index, plane) in planes.iter().enumerate() {
                let layout = d.get_image_subresource_layout(
                    result.image,
                    vk::ImageSubresource::default().aspect_mask(memory_aspects[index]),
                );
                let desc = plane.descriptor();
                let req = requirements[if disjoint { index } else { 0 }];
                if layout.offset != u64::from(desc.offset)
                    || layout.row_pitch != u64::from(desc.stride)
                    || layout.size == 0
                    || layout
                        .offset
                        .checked_add(layout.size)
                        .is_none_or(|end| end > req.size)
                {
                    return Err(error(&format!(
                        "Vulkan DMA-BUF plane {index} layout mismatch: driver offset={} pitch={} size={} req={}, producer offset={} pitch={}",
                        layout.offset,
                        layout.row_pitch,
                        layout.size,
                        req.size,
                        desc.offset,
                        desc.stride
                    )));
                }
            }
            for index in 0..if disjoint { 2 } else { 1 } {
                let req = requirements[index];
                let fd = planes[index].fd().try_clone_to_owned()?;
                let mut props = vk::MemoryFdPropertiesKHR::default();
                result
                    .ctx
                    .memory_fd
                    .get_memory_fd_properties(DMA, fd.as_raw_fd(), &mut props)?;
                let bits = props.memory_type_bits & req.memory_type_bits;
                let memory_type = (0..result.ctx.memory.memory_type_count)
                    .find(|i| bits & (1 << i) != 0)
                    .ok_or_else(|| error("no compatible DMA-BUF memory type"))?;
                let bytes = libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END);
                let _ = libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_SET);
                if bytes <= 0 || (bytes as u64) < req.size {
                    return Err(error("DMA-BUF smaller than image requirements"));
                }
                let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(result.image);
                let mut import = vk::ImportMemoryFdInfoKHR::default()
                    .handle_type(DMA)
                    .fd(fd.as_raw_fd());
                let info = vk::MemoryAllocateInfo::default()
                    .allocation_size(bytes as u64)
                    .memory_type_index(memory_type)
                    .push_next(&mut import);
                // Vulkan forbids dedicated allocations for DISJOINT images.
                let info = if disjoint {
                    info
                } else {
                    info.push_next(&mut dedicated)
                };
                let mem = d.allocate_memory(&info, None)?;
                let _ = fd.into_raw_fd();
                if index == 0 {
                    result.memory = mem;
                } else {
                    result.extra_memory = mem;
                }
            }
            if disjoint {
                let mut p0 =
                    vk::BindImagePlaneMemoryInfo::default().plane_aspect(memory_aspects[0]);
                let mut p1 =
                    vk::BindImagePlaneMemoryInfo::default().plane_aspect(memory_aspects[1]);
                let binds = [
                    vk::BindImageMemoryInfo::default()
                        .image(result.image)
                        .memory(result.memory)
                        .push_next(&mut p0),
                    vk::BindImageMemoryInfo::default()
                        .image(result.image)
                        .memory(result.extra_memory)
                        .push_next(&mut p1),
                ];
                d.bind_image_memory2(&binds)?;
            } else {
                d.bind_image_memory(result.image, result.memory, 0)?;
            }
            for (format, aspect) in kind.views() {
                result.views.push(
                    d.create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(result.image)
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(format)
                            .subresource_range(subresource(aspect)),
                        None,
                    )?,
                );
            }
        }
        if let ImageKind::Source(_) = kind {
            let chroma_format = kind.views()[1].0;
            result.linear_chroma = result
                .ctx
                .modifier_features(chroma_format, modifier.0)
                .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR);
        }
        Ok(result)
    }
}
fn subresource(aspect: vk::ImageAspectFlags) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default()
        .aspect_mask(aspect)
        .level_count(1)
        .layer_count(1)
}

struct Pipeline {
    ctx: Rc<Context>,
    layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    linear_pipeline: vk::Pipeline,
    nv12_pipeline: vk::Pipeline,
    sampler: vk::Sampler,
    linear_sampler: vk::Sampler,
}
impl Drop for Pipeline {
    fn drop(&mut self) {
        unsafe {
            let d = &self.ctx.device;
            d.destroy_pipeline(self.pipeline, None);
            d.destroy_pipeline(self.linear_pipeline, None);
            d.destroy_pipeline(self.nv12_pipeline, None);
            d.destroy_pipeline_layout(self.pipeline_layout, None);
            d.destroy_descriptor_set_layout(self.layout, None);
            d.destroy_sampler(self.sampler, None);
            d.destroy_sampler(self.linear_sampler, None);
        }
    }
}
impl Pipeline {
    fn new(ctx: Rc<Context>) -> Result<Self> {
        let mut p = Self {
            ctx,
            layout: vk::DescriptorSetLayout::null(),
            pipeline_layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            linear_pipeline: vk::Pipeline::null(),
            nv12_pipeline: vk::Pipeline::null(),
            sampler: vk::Sampler::null(),
            linear_sampler: vk::Sampler::null(),
        };
        unsafe {
            let d = &p.ctx.device;
            let bindings = [
                vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                vk::DescriptorType::STORAGE_IMAGE,
            ]
            .into_iter()
            .enumerate()
            .map(|(i, ty)| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i as u32)
                    .descriptor_type(ty)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            })
            .collect::<Vec<_>>();
            p.layout = d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            let layouts = [p.layout];
            let ranges = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
                .size(11 * std::mem::size_of::<f32>() as u32)];
            p.pipeline_layout = d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&layouts)
                    .push_constant_ranges(&ranges),
                None,
            )?;
            p.sampler = d.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::NEAREST)
                    .min_filter(vk::Filter::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )?;
            p.linear_sampler = d.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )?;
            let code = ash::util::read_spv(&mut io::Cursor::new(include_bytes!(
                "../../resources/shaders/yuv420.comp.spv"
            )))?;
            let shader =
                d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)?;
            let info = vk::ComputePipelineCreateInfo::default()
                .stage(
                    vk::PipelineShaderStageCreateInfo::default()
                        .stage(vk::ShaderStageFlags::COMPUTE)
                        .module(shader)
                        .name(c"main"),
                )
                .layout(p.pipeline_layout);
            let map = [vk::SpecializationMapEntry::default()
                .constant_id(0)
                .offset(0)
                .size(4)];
            let enabled = 1u32.to_ne_bytes();
            let spec = vk::SpecializationInfo::default()
                .map_entries(&map)
                .data(&enabled);
            let linear = vk::ComputePipelineCreateInfo::default()
                .stage(
                    vk::PipelineShaderStageCreateInfo::default()
                        .stage(vk::ShaderStageFlags::COMPUTE)
                        .module(shader)
                        .name(c"main")
                        .specialization_info(&spec),
                )
                .layout(p.pipeline_layout);
            let res = d.create_compute_pipelines(vk::PipelineCache::null(), &[info, linear], None);
            d.destroy_shader_module(shader, None);
            match res {
                Ok(v) => {
                    p.pipeline = v[0];
                    p.linear_pipeline = v[1];
                }
                Err((v, e)) => {
                    for pipeline in v {
                        d.destroy_pipeline(pipeline, None);
                    }
                    return Err(e.into());
                }
            }
            // The wider NV12 kernel is optional. P010 retains its qualified
            // 2x2 kernel: the wider variant regressed sustained frame pacing.
            let code = ash::util::read_spv(&mut io::Cursor::new(include_bytes!(
                "../../resources/shaders/yuv420-nv12.comp.spv"
            )))?;
            if let Ok(shader) =
                d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)
            {
                let info = vk::ComputePipelineCreateInfo::default()
                    .stage(
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::COMPUTE)
                            .module(shader)
                            .name(c"main")
                            .specialization_info(&spec),
                    )
                    .layout(p.pipeline_layout);
                match d.create_compute_pipelines(vk::PipelineCache::null(), &[info], None) {
                    Ok(pipelines) => p.nv12_pipeline = pipelines[0],
                    Err((pipelines, _)) => {
                        for pipeline in pipelines {
                            d.destroy_pipeline(pipeline, None);
                        }
                    }
                }
                d.destroy_shader_module(shader, None);
            }
        }
        Ok(p)
    }
}

/// Explicit experimental Wayland contract. Keep the stable RGB path
/// unchanged; require both the converter and the admission opt-ins.
pub fn experimental_wayland_yuv_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        [
            "TYPHON_EXPERIMENTAL_VULKAN_YUV",
            "TYPHON_EXPERIMENTAL_WAYLAND_YUV",
        ]
        .iter()
        .all(|name| std::env::var_os(name).is_some_and(|v| v == "1"))
    })
}
pub const EXPERIMENTAL_YUV_MODIFIERS: [u64; 2] = [0, 0x0300000000606014];

pub fn experimental_yuv_pair(fourcc: u32, modifier: u64) -> bool {
    Yuv420Format::from_fourcc(fourcc).is_some() && EXPERIMENTAL_YUV_MODIFIERS.contains(&modifier)
}

/// Probe on the actual renderer DRM device. A successful format query is
/// necessary, but not sufficient: every client allocation is separately
/// imported and checked before a wl_buffer is created.
pub fn experimental_yuv_pairs(
    major: i64,
    minor: i64,
    output_modifiers: &[u64],
) -> Result<Vec<(u32, u64)>> {
    let backend = VulkanYuvBackend::new(major, minor)?;
    if !output_modifiers
        .iter()
        .any(|m| backend.output_modifier_supported(*m))
    {
        return Err(error("no common EGL/Vulkan RGB output format"));
    }
    let mut pairs = Vec::new();
    for fourcc in [u32::from_le_bytes(*b"NV12"), u32::from_le_bytes(*b"P010")] {
        let kind = ImageKind::Source(Yuv420Format::from_fourcc(fourcc).unwrap());
        for modifier in EXPERIMENTAL_YUV_MODIFIERS {
            let supported =
                backend
                    .ctx
                    .supported(kind.format(), modifier, 2, kind.usage(), kind.flags());
            let raw = kind.views().iter().all(|(f, _)| {
                backend
                    .ctx
                    .supported(*f, modifier, 1, kind.usage(), vk::ImageCreateFlags::empty())
            });
            if supported && raw {
                pairs.push((fourcc, modifier));
            }
        }
    }
    Ok(pairs)
}

pub fn validate_experimental_yuv_handle(handle: &DmabufBufferHandle) -> Result<()> {
    let size = handle.size();
    let planes = handle.planes();
    if size.width > 3840
        || size.height > 2160
        || size.width % 2 != 0
        || size.height % 2 != 0
        || planes.len() != 2
    {
        return Err(error(
            "experimental YUV requires even dimensions up to 3840x2160 and two planes",
        ));
    }
    let modifier = planes[0].descriptor().modifier.0;
    if !experimental_yuv_pair(handle.format().as_fourcc(), modifier)
        || planes.iter().any(|p| p.descriptor().modifier.0 != modifier)
    {
        return Err(error("YUV format/modifier not in experimental contract"));
    }
    let bytes =
        if Yuv420Format::from_fourcc(handle.format().as_fourcc()) == Some(Yuv420Format::P010) {
            2
        } else {
            1
        };
    if planes
        .iter()
        .any(|p| p.descriptor().stride < size.width * bytes)
    {
        return Err(error("YUV stride smaller than plane width"));
    }
    Ok(())
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct AdmissionKey {
    width: u32,
    height: u32,
    fourcc: u32,
    planes: [(
        (libc::dev_t, libc::ino_t),
        super::buffer::DmabufPlaneDescriptor,
    ); 2],
}
struct AdmissionContext {
    node: (i64, i64),
    ctx: Rc<Context>,
    evidence: HashMap<AdmissionKey, [std::sync::Weak<OwnedFd>; 2]>,
}
thread_local! {
    // Device-local import evidence. Weak references do not pin producer
    // storage, and a hit must prove that both original FDs are still alive,
    // preventing an inode recycled after destruction from bypassing import.
    static ADMISSION_CONTEXT:RefCell<Option<AdmissionContext>>=const{RefCell::new(None)};
}
pub fn preflight_experimental_yuv(
    major: i64,
    minor: i64,
    handle: &DmabufBufferHandle,
) -> Result<()> {
    validate_experimental_yuv_handle(handle)?;
    let format = Yuv420Format::from_fourcc(handle.format().as_fourcc())
        .ok_or_else(|| error("invalid YUV format"))?;
    let planes = handle.planes();
    let size = handle.size();
    let key = AdmissionKey {
        width: size.width,
        height: size.height,
        fourcc: handle.format().as_fourcc(),
        planes: [
            (fd_identity(planes[0].fd())?, planes[0].descriptor()),
            (fd_identity(planes[1].fd())?, planes[1].descriptor()),
        ],
    };
    ADMISSION_CONTEXT.with(|cell| {
        let mut entry = cell.borrow_mut();
        if entry.as_ref().is_none_or(|e| e.node != (major, minor)) {
            *entry = Some(AdmissionContext {
                node: (major, minor),
                ctx: Context::new(major, minor)?,
                evidence: HashMap::new(),
            });
        }
        let entry = entry.as_mut().unwrap();
        // Hold the original FDs across the cache check; new handle identity
        // matches an object that cannot have been destroyed/recreated.
        let live = entry
            .evidence
            .get(&key)
            .and_then(|fds| Some([fds[0].upgrade()?, fds[1].upgrade()?]));
        if live.is_none() {
            let _image = Image::import(entry.ctx.clone(), handle, ImageKind::Source(format))?;
        }
        // Always establish that the current FDs support reservation fences.
        let _fence = export_dmabuf_read_acquire(handle)?;
        if entry.evidence.len() >= MAX_IMPORTS {
            entry
                .evidence
                .retain(|_, fds| fds.iter().all(|fd| fd.strong_count() != 0));
            if entry.evidence.len() >= MAX_IMPORTS {
                if let Some(victim) = entry.evidence.keys().next().cloned() {
                    entry.evidence.remove(&victim);
                }
            }
        }
        entry
            .evidence
            .insert(key, [planes[0].weak_fd(), planes[1].weak_fd()]);
        Ok(())
    })
}

struct CacheEntry {
    lifetime: WeakBufferIdentity,
    image: Rc<Image>,
}
/// One bounded, reusable submission arena. Its temporary imported semaphore
/// payloads are consumed by the queue wait, and the SYNC_FD signal payload is
/// consumed by export. Recycle only after both export and fence completion.
struct SubmissionSlot {
    ctx: Rc<Context>,
    command_pool: vk::CommandPool,
    command: vk::CommandBuffer,
    descriptors: vk::DescriptorPool,
    set: vk::DescriptorSet,
    waits: [vk::Semaphore; 2],
    signal: vk::Semaphore,
    fence: vk::Fence,
}
impl SubmissionSlot {
    fn new(ctx: Rc<Context>, layout: vk::DescriptorSetLayout) -> Result<Self> {
        let mut slot = Self {
            ctx,
            command_pool: vk::CommandPool::null(),
            command: vk::CommandBuffer::null(),
            descriptors: vk::DescriptorPool::null(),
            set: vk::DescriptorSet::null(),
            waits: [vk::Semaphore::null(); 2],
            signal: vk::Semaphore::null(),
            fence: vk::Fence::null(),
        };
        unsafe {
            let d = &slot.ctx.device;
            let sizes = [
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(2),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(1),
            ];
            slot.descriptors = d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&sizes),
                None,
            )?;
            slot.set = d.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(slot.descriptors)
                    .set_layouts(&[layout]),
            )?[0];
            slot.command_pool = d.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(slot.ctx.family)
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                None,
            )?;
            slot.command = d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(slot.command_pool)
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
                .reset_command_pool(self.command_pool, vk::CommandPoolResetFlags::empty())?;
            self.ctx.device.reset_fences(&[self.fence])?;
        }
        Ok(())
    }
}
impl Drop for SubmissionSlot {
    fn drop(&mut self) {
        unsafe {
            let d = &self.ctx.device;
            d.destroy_fence(self.fence, None);
            d.destroy_semaphore(self.signal, None);
            for sem in self.waits {
                d.destroy_semaphore(sem, None);
            }
            d.destroy_command_pool(self.command_pool, None);
            d.destroy_descriptor_pool(self.descriptors, None);
        }
    }
}
struct Job {
    source: Rc<Image>,
    output: Rc<Image>,
    slot: Option<SubmissionSlot>,
    submitted: bool,
    exported: bool,
    output_id: BufferId,
    source_id: BufferId,
    source_objects: [Option<(libc::dev_t, libc::ino_t)>; 2],
}
impl Drop for Job {
    fn drop(&mut self) {
        if self.submitted {
            if let Some(slot) = self.slot.as_ref() {
                unsafe {
                    let _ = slot
                        .ctx
                        .device
                        .wait_for_fences(&[slot.fence], true, u64::MAX);
                }
            }
        }
    }
}

fn barrier(
    image: &Image,
    acquire: bool,
    access: vk::AccessFlags,
    layout: vk::ImageLayout,
) -> vk::ImageMemoryBarrier<'static> {
    let (src, dst, old, new, src_access, dst_access) = if acquire {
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
        .src_access_mask(src_access)
        .dst_access_mask(dst_access)
        .subresource_range(subresource(vk::ImageAspectFlags::COLOR))
}

/// A sync-file is returned for the GLES native-fence wait. None means the
/// exported sync-file was already signaled (Vulkan returns fd=-1).
pub struct ConversionSubmission {
    pub ready: Option<OwnedFd>,
    pub output_id: BufferId,
}

/// The owner of the compute queue and bounded imported-image registry.
/// All operations are on one render thread. No RGB-path initialization.
pub struct VulkanYuvBackend {
    ctx: Rc<Context>,
    pipeline: Pipeline,
    cache: HashMap<DmabufImageKey, CacheEntry>,
    jobs: Vec<Job>,
    free_slots: Vec<SubmissionSlot>,
    slots_created: u64,
    slots_reused: u64,
}
impl VulkanYuvBackend {
    pub fn new(render_major: i64, render_minor: i64) -> Result<Self> {
        let ctx = Context::new(render_major, render_minor)?;
        let pipeline = Pipeline::new(ctx.clone())?;
        Ok(Self {
            ctx,
            pipeline,
            cache: HashMap::new(),
            jobs: Vec::with_capacity(MAX_IN_FLIGHT),
            free_slots: Vec::with_capacity(MAX_IN_FLIGHT),
            slots_created: 0,
            slots_reused: 0,
        })
    }
    pub fn output_modifier_supported(&self, modifier: u64) -> bool {
        self.ctx.supported(
            ImageKind::Output.format(),
            modifier,
            1,
            ImageKind::Output.usage(),
            ImageKind::Output.flags(),
        )
    }
    pub fn reap(&mut self) -> Result<usize> {
        let mut done = 0;
        let mut i = 0;
        while i < self.jobs.len() {
            if unsafe {
                self.ctx.device.get_fence_status(
                    self.jobs[i]
                        .slot
                        .as_ref()
                        .expect("in-flight submission slot")
                        .fence,
                )
            }? {
                let mut job = self.jobs.swap_remove(i);
                job.submitted = false;
                if job.exported {
                    let slot = job.slot.take().expect("completed submission slot");
                    self.free_slots.push(slot);
                }
                drop(job);
                done += 1;
            } else {
                i += 1;
            }
        }
        self.cache
            .retain(|_, entry| entry.lifetime.is_alive() || Rc::strong_count(&entry.image) > 1);
        Ok(done)
    }
    fn cached(
        &mut self,
        id: &BufferIdentity,
        handle: &DmabufBufferHandle,
        kind: ImageKind,
    ) -> Result<Rc<Image>> {
        let key = DmabufImageKey::from_handle(id.id(), handle);
        if let Some(entry) = self.cache.get(&key) {
            if entry.image.kind != kind {
                return Err(error("DMA-BUF used in incompatible role"));
            }
            return Ok(entry.image.clone());
        }
        if self.cache.len() >= MAX_IMPORTS {
            if let Some(key) = self
                .cache
                .iter()
                .find(|(_, e)| Rc::strong_count(&e.image) == 1)
                .map(|(k, _)| k.clone())
            {
                self.cache.remove(&key);
            } else {
                return Err(error("Vulkan YUV import cache busy"));
            }
        }
        let image = Rc::new(Image::import(self.ctx.clone(), handle, kind)?);
        self.cache.insert(
            key,
            CacheEntry {
                lifetime: id.downgrade(),
                image: image.clone(),
            },
        );
        Ok(image)
    }
    /// Source/output must be externally owned in GENERAL layout; caller
    /// must supply acquire fences (or have already established readiness).
    /// Output is a distinct ABGR8888 GBM allocation. Keep the output identity
    /// leased until GLES finishes; pass its release sync-file on next reuse.
    /// A submission never waits for GPU completion on the calling thread.
    pub fn submit(
        &mut self,
        source_id: &BufferIdentity,
        source: &DmabufBufferHandle,
        output_id: &BufferIdentity,
        output: &DmabufBufferHandle,
        conversion: Yuv420Conversion,
        source_acquire: Option<OwnedFd>,
        output_acquire: Option<OwnedFd>,
    ) -> Result<ConversionSubmission> {
        self.reap()?;
        if self.jobs.len() >= MAX_IN_FLIGHT
            || self
                .jobs
                .iter()
                .any(|j| j.output_id == output_id.id() || j.source_id == source_id.id())
        {
            return Err(error("Vulkan YUV queue or output busy"));
        }
        if source.planes().is_empty()
            || output.planes().is_empty()
            || source.size() != output.size()
            || Yuv420Format::from_fourcc(source.format().as_fourcc()) != Some(conversion.format)
        {
            return Err(error("invalid or aliased Vulkan YUV conversion input"));
        }
        if source.planes().len() != 2 || output.planes().len() != 1 {
            return Err(error("invalid YUV conversion plane count"));
        }
        let output_identity = fd_identity(output.planes()[0].fd())?;
        let source_objects = [
            Some(fd_identity(source.planes()[0].fd())?),
            Some(fd_identity(source.planes()[1].fd())?),
        ];
        if source_objects.contains(&Some(output_identity)) {
            return Err(error("aliased Vulkan YUV plane and output"));
        }
        if self.jobs.iter().any(|job| {
            source_objects
                .iter()
                .any(|id| job.source_objects.contains(id))
        }) {
            return Err(error("Vulkan YUV source allocation already in flight"));
        }
        let src = self.cached(source_id, source, ImageKind::Source(conversion.format))?;
        let dst = self.cached(output_id, output, ImageKind::Output)?;
        let slot = if let Some(slot) = self.free_slots.pop() {
            slot.reset()?;
            self.slots_reused += 1;
            slot
        } else {
            let slot = SubmissionSlot::new(self.ctx.clone(), self.pipeline.layout)?;
            self.slots_created += 1;
            slot
        };
        // Failed recording/import/submission destroys this slot rather than
        // recycling possibly unconsumed temporary semaphore payloads.
        let mut job = Job {
            source: src,
            output: dst,
            slot: Some(slot),
            submitted: false,
            exported: false,
            output_id: output_id.id(),
            source_id: source_id.id(),
            source_objects,
        };
        let slot = job.slot.as_ref().unwrap();
        let d = &self.ctx.device;
        unsafe {
            let set = slot.set;
            let inputs = [vk::DescriptorImageInfo::default()
                .sampler(self.pipeline.sampler)
                .image_view(job.source.views[0])
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let linear_chroma = job.source.linear_chroma;
            let wide_nv12 = linear_chroma
                && conversion.format == Yuv420Format::Nv12
                && self.pipeline.nv12_pipeline != vk::Pipeline::null();
            let chroma = [vk::DescriptorImageInfo::default()
                .sampler(if linear_chroma {
                    self.pipeline.linear_sampler
                } else {
                    self.pipeline.sampler
                })
                .image_view(job.source.views[1])
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let target = [vk::DescriptorImageInfo::default()
                .image_view(job.output.views[0])
                .image_layout(vk::ImageLayout::GENERAL)];
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&inputs),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&chroma),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(2)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&target),
            ];
            d.update_descriptor_sets(&writes, &[]);
            let cmd = slot.command;
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            let source_layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            let output_layout = vk::ImageLayout::GENERAL;
            let read = vk::AccessFlags::SHADER_READ;
            let write = vk::AccessFlags::SHADER_WRITE;
            let stages = vk::PipelineStageFlags::COMPUTE_SHADER;
            let source_barrier = barrier(&job.source, true, read, source_layout);
            let output_barrier = barrier(&job.output, true, write, output_layout);
            let mut barriers = [source_barrier, output_barrier, output_barrier];
            let barrier_count = if job.source.extra_image != vk::Image::null() {
                barriers[1] = source_barrier.image(job.source.extra_image);
                3
            } else {
                2
            };
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                stages,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barriers[..barrier_count],
            );
            d.cmd_bind_pipeline(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                if wide_nv12 {
                    self.pipeline.nv12_pipeline
                } else if linear_chroma {
                    self.pipeline.linear_pipeline
                } else {
                    self.pipeline.pipeline
                },
            );
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipeline.pipeline_layout,
                0,
                &[set],
                &[],
            );
            let u = conversion.uniforms();
            // Vulkan packed R10X6 views normalize 10 bits, unlike GLES R16.
            let sample = if conversion.format == Yuv420Format::P010 {
                1023.0
            } else {
                u.sample_to_code
            };
            let (tile_x, tile_y) = if wide_nv12 {
                // Fold normalized scaling and matrix coefficients once per submission.
                let [kr, kb] = u.kr_kb;
                let kg = 1.0 - kr - kb;
                let chroma_gain = sample * u.chroma_scale;
                let r_cr = 2.0 * (1.0 - kr) * chroma_gain;
                let b_cb = 2.0 * (1.0 - kb) * chroma_gain;
                let values = [
                    sample * u.y_scale,
                    -u.y_offset * u.y_scale,
                    r_cr,
                    b_cb,
                    -kb * b_cb / kg,
                    -kr * r_cr / kg,
                    u.chroma_offset / sample,
                    u.chroma_position[0],
                    u.chroma_position[1],
                    1.0 / job.source.size.width.div_ceil(2) as f32,
                    1.0 / job.source.size.height.div_ceil(2) as f32,
                ];
                d.cmd_push_constants(
                    cmd,
                    self.pipeline.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    bytemuck::cast_slice(&values),
                );
                (32, 8)
            } else {
                let values = [
                    sample,
                    u.y_offset,
                    u.y_scale,
                    u.chroma_offset,
                    u.chroma_scale,
                    u.kr_kb[0],
                    u.kr_kb[1],
                    u.chroma_position[0],
                    u.chroma_position[1],
                ];
                d.cmd_push_constants(
                    cmd,
                    self.pipeline.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    bytemuck::cast_slice(&values),
                );
                if linear_chroma { (16, 16) } else { (8, 8) }
            };
            d.cmd_dispatch(
                cmd,
                job.output.size.width.div_ceil(tile_x),
                job.output.size.height.div_ceil(tile_y),
                1,
            );
            let source_barrier = barrier(&job.source, false, read, source_layout);
            let output_barrier = barrier(&job.output, false, write, output_layout);
            let mut barriers = [source_barrier, output_barrier, output_barrier];
            let barrier_count = if job.source.extra_image != vk::Image::null() {
                barriers[1] = source_barrier.image(job.source.extra_image);
                3
            } else {
                2
            };
            d.cmd_pipeline_barrier(
                cmd,
                stages,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barriers[..barrier_count],
            );
            d.end_command_buffer(cmd)?;
            let mut wait_count = 0;
            for fd in [source_acquire, output_acquire].into_iter().flatten() {
                self.ctx.semaphore_fd.import_semaphore_fd(
                    &vk::ImportSemaphoreFdInfoKHR::default()
                        .semaphore(slot.waits[wait_count])
                        .flags(vk::SemaphoreImportFlags::TEMPORARY)
                        .handle_type(SYNC)
                        .fd(fd.as_raw_fd()),
                )?;
                let _ = fd.into_raw_fd();
                wait_count += 1;
            }
            let masks = [stages; 2];
            let cmds = [cmd];
            let signals = [slot.signal];
            let submit = vk::SubmitInfo::default()
                .wait_semaphores(&slot.waits[..wait_count])
                .wait_dst_stage_mask(&masks[..wait_count])
                .command_buffers(&cmds)
                .signal_semaphores(&signals);
            d.queue_submit(self.ctx.queue, &[submit], slot.fence)?;
            job.submitted = true;
            let fd = self.ctx.semaphore_fd.get_semaphore_fd(
                &vk::SemaphoreGetFdInfoKHR::default()
                    .semaphore(slot.signal)
                    .handle_type(SYNC),
            );
            job.exported = fd.is_ok();
            self.jobs.push(job);
            let raw = match fd {
                Ok(raw) => raw,
                Err(error) => {
                    // The caller has no completion sync-file on this path.
                    // Only an exceptional failure may block the render thread.
                    self.finish_pending_on_failure()?;
                    return Err(error.into());
                }
            };
            Ok(ConversionSubmission {
                ready: if raw < 0 {
                    None
                } else {
                    Some(OwnedFd::from_raw_fd(raw))
                },
                output_id: output_id.id(),
            })
        }
    }
    /// Exceptional recovery only: no completion fence escaped to the caller.
    /// Never use this method on successful frame submission.
    pub fn finish_pending_on_failure(&mut self) -> Result<()> {
        unsafe {
            self.ctx
                .device
                .queue_wait_idle(self.ctx.queue)
                .map_err(|e| YuvCompletionFailure(e.into()))?;
        }
        self.reap().map_err(YuvCompletionFailure)?;
        Ok(())
    }

    #[cfg(feature = "vulkan-yuv-qualification")]
    pub fn hardware_chroma_imports(&self) -> usize {
        self.cache
            .values()
            .filter(|entry| entry.image.linear_chroma)
            .count()
    }

    /// Cumulative allocation/reuse counters for qualification.
    pub fn submission_slot_stats(&self) -> (u64, u64, usize) {
        (self.slots_created, self.slots_reused, self.free_slots.len())
    }

    pub fn cached_images(&self) -> usize {
        self.cache.len()
    }
    pub fn in_flight(&self) -> usize {
        self.jobs.len()
    }
}
impl Drop for VulkanYuvBackend {
    fn drop(&mut self) {
        self.jobs.clear();
        self.free_slots.clear();
        self.cache.clear();
    }
}

/// The render domain supplies the intersection of EGL non-external ABGR8888
/// modifiers and its selected render node. A separate GBM handle is created
/// lazily by the caller when YUV conversion is enabled.
pub struct RgbOutputPool {
    slots: Vec<OutputSlot>,
    gbm: gbm::Device<OwnedFd>,
    modifiers: Vec<u64>,
    next_serial: u64,
    bytes: u64,
    render_node: (i64, i64),
}
struct OutputSlot {
    _bo: gbm::BufferObject<()>,
    handle: DmabufBufferHandle,
    identity: BufferIdentity,
    bytes: u64,
    leased: Option<u64>,
    // None denotes a new buffer or an explicitly completed consumer.
    acquire: Option<OwnedFd>,
}

/// One output slot lease. Consumers must retain the lease through submission
/// and return it exactly once with their GLES release sync-file. Its handle
/// is shared, not copied; returning the lease ends the consumer's ownership.
pub struct RgbOutputLease {
    pub handle: DmabufBufferHandle,
    pub ready: Option<OwnedFd>,
    slot_id: BufferId,
    serial: u64,
}
impl RgbOutputLease {
    pub fn buffer_id(&self) -> BufferId {
        self.slot_id
    }
}

/// A missing fence is explicit rather than implicitly treated as complete.
pub enum ConsumerRelease {
    Fence(OwnedFd),
    AlreadyComplete,
}

impl RgbOutputPool {
    pub fn new(render_fd: OwnedFd, egl_modifiers: Vec<u64>) -> Result<Self> {
        if egl_modifiers.is_empty() {
            return Err(error("no EGL-compatible RGB output modifiers"));
        }
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe { libc::fstat(render_fd.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        let stat = unsafe { stat.assume_init() };
        let render_node = (
            i64::from(libc::major(stat.st_rdev)),
            i64::from(libc::minor(stat.st_rdev)),
        );
        Ok(Self {
            slots: Vec::new(),
            gbm: gbm::Device::new(render_fd)?,
            modifiers: egl_modifiers,
            next_serial: 1,
            bytes: 0,
            render_node,
        })
    }
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }
    pub fn allocation_bytes(&self) -> u64 {
        self.bytes
    }
    pub fn contains_buffer(&self, id: BufferId) -> bool {
        self.slots.iter().any(|s| s.identity.id() == id)
    }

    /// No allocation when a matching retired slot is available. The caller
    /// supplies an output-pool identity allocator. Input and output imports
    /// have disjoint pixel formats and actual aliasing is checked by FD identity.
    pub fn convert(
        &mut self,
        backend: &mut VulkanYuvBackend,
        ids: &mut super::buffer::BufferIdAllocator,
        source_id: &BufferIdentity,
        source: &DmabufBufferHandle,
        conversion: Yuv420Conversion,
        source_acquire: Option<OwnedFd>,
    ) -> Result<RgbOutputLease> {
        use super::buffer::{DmabufPlane, DmabufPlaneDescriptor, DrmFormat};
        if backend.ctx.render_node != self.render_node {
            return Err(error("GBM and Vulkan render nodes differ"));
        }
        backend.reap()?;
        let size = source.size();
        let serial = self.next_serial;
        self.next_serial = serial
            .checked_add(1)
            .ok_or_else(|| error("output lease serial exhausted"))?;
        let is_idle = |slot: &OutputSlot| {
            slot.leased.is_none()
                && !backend
                    .jobs
                    .iter()
                    .any(|j| j.output_id == slot.identity.id())
        };
        let index = if let Some(i) = self
            .slots
            .iter()
            .position(|s| is_idle(s) && s.handle.size() == size)
        {
            i
        } else {
            let logical = u64::from(size.width)
                .checked_mul(u64::from(size.height))
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(|| error("RGB output size overflow"))?;
            // Evict idle mismatched slots under pressure. A consumer with
            // an outstanding fence still owns its storage.
            while self.slots.len() >= MAX_OUTPUTS
                || logical > MAX_OUTPUT_BYTES.saturating_sub(self.bytes)
            {
                let victim = self.slots.iter().position(|slot| {
                    is_idle(slot)
                        && slot
                            .acquire
                            .as_ref()
                            .is_none_or(|fd| fence_ready(fd.as_fd()))
                });
                let Some(victim) = victim else {
                    return Err(error("RGB output pool busy or byte budget exhausted"));
                };
                let removed = self.slots.swap_remove(victim);
                self.bytes -= removed.bytes;
            }
            let candidates = self
                .modifiers
                .iter()
                .copied()
                .filter(|m| backend.output_modifier_supported(*m))
                .map(gbm::Modifier::from)
                .collect::<Vec<_>>();
            if candidates.is_empty() {
                return Err(error("no common Vulkan storage/EGL RGB modifier"));
            }
            let bo = self.gbm.create_buffer_object_with_modifiers2::<()>(
                size.width,
                size.height,
                gbm::Format::Abgr8888,
                candidates.into_iter(),
                gbm::BufferObjectFlags::empty(),
            )?;
            if bo.plane_count() != 1 {
                return Err(error("RGB output modifier needs multiple memory planes"));
            }
            let fd = bo
                .fd_for_plane(0)
                .map_err(|_| error("GBM RGB output export failed"))?;
            let length = unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END) };
            unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_SET) };
            if length <= 0 || length as u64 > MAX_OUTPUT_BYTES {
                return Err(error("RGB output allocation exceeds byte budget"));
            }
            while length as u64 > MAX_OUTPUT_BYTES.saturating_sub(self.bytes) {
                let victim = self.slots.iter().position(|slot| {
                    is_idle(slot)
                        && slot
                            .acquire
                            .as_ref()
                            .is_none_or(|fd| fence_ready(fd.as_fd()))
                });
                let Some(victim) = victim else {
                    return Err(error("RGB output allocation exceeds available byte budget"));
                };
                let removed = self.slots.swap_remove(victim);
                self.bytes -= removed.bytes;
            }
            let handle = DmabufBufferHandle::new(
                size,
                DrmFormat::from_fourcc(u32::from_le_bytes(*b"AB24")),
                vec![DmabufPlane::new(
                    fd,
                    DmabufPlaneDescriptor {
                        plane_index: 0,
                        offset: bo.offset(0),
                        stride: bo.stride_for_plane(0),
                        modifier: DrmModifier(u64::from(bo.modifier())),
                    },
                )],
            )
            .map_err(|e| io::Error::other(format!("invalid RGB DMA-BUF: {e:?}")))?;
            let identity = ids
                .allocate()
                .ok_or_else(|| error("buffer identity exhausted"))?;
            self.bytes += length as u64;
            self.slots.push(OutputSlot {
                _bo: bo,
                handle,
                identity,
                bytes: length as u64,
                leased: None,
                acquire: None,
            });
            self.slots.len() - 1
        };
        let slot = &mut self.slots[index];
        slot.leased = Some(serial);
        match backend.submit(
            source_id,
            source,
            &slot.identity,
            &slot.handle,
            conversion,
            source_acquire,
            slot.acquire.take(),
        ) {
            Ok(result) => Ok(RgbOutputLease {
                handle: slot.handle.clone(),
                ready: result.ready,
                slot_id: slot.identity.id(),
                serial,
            }),
            Err(e) => {
                // The fence might have been consumed even on failure. Drop
                // this slot permanently rather than guess that it is idle.
                // Submitted jobs retain the imported image until completion.
                let removed = self.slots.swap_remove(index);
                self.bytes -= removed.bytes;
                Err(e)
            }
        }
    }

    pub fn release(&mut self, lease: RgbOutputLease, release: ConsumerRelease) -> Result<()> {
        let slot = self
            .slots
            .iter_mut()
            .find(|s| s.identity.id() == lease.slot_id && s.leased == Some(lease.serial))
            .ok_or_else(|| error("stale or foreign Vulkan RGB lease"))?;
        slot.acquire = match release {
            ConsumerRelease::Fence(fd) => Some(fd),
            ConsumerRelease::AlreadyComplete => None,
        };
        slot.leased = None;
        Ok(())
    }
}
#[repr(C)]
struct DmabufSyncFile {
    flags: u32,
    fd: i32,
}
const DMA_BUF_READ: u32 = 1;
// Linux asm-generic ioctl encoding (Typhon targets Linux).
const EXPORT_READ_FENCE: libc::c_ulong = (3 << 30) | (8 << 16) | (98 << 8) | 2;
const IMPORT_READ_FENCE: libc::c_ulong = (1 << 30) | (8 << 16) | (98 << 8) | 3;

/// Export the reservation-object writer fence before reading a DMA-BUF.
/// The explicit Wayland acquire point must already have been admitted by
/// the compositor's transaction scheduler.
#[repr(C)]
struct SyncMergeData {
    name: [u8; 32],
    fd2: i32,
    fence: i32,
    flags: u32,
    pad: u32,
}
const SYNC_IOC_MERGE: libc::c_ulong = (3 << 30) | (48 << 16) | (b'>' as libc::c_ulong) << 8 | 3;
fn unique_dmabuf_fds(handle: &DmabufBufferHandle) -> io::Result<[Option<BorrowedFd<'_>>; 4]> {
    if handle.planes().is_empty() || handle.planes().len() > 4 {
        return Err(io::Error::other("invalid DMA-BUF plane count"));
    }
    let mut objects = [None; 4];
    let mut identities = [None; 4];
    let mut count = 0;
    for plane in handle.planes() {
        let identity = Some(fd_identity(plane.fd())?);
        if !identities[..count].contains(&identity) {
            identities[count] = identity;
            objects[count] = Some(plane.fd());
            count += 1;
        }
    }
    Ok(objects)
}
pub fn export_dmabuf_read_acquire(handle: &DmabufBufferHandle) -> io::Result<OwnedFd> {
    let mut merged: Option<OwnedFd> = None;
    for object in unique_dmabuf_fds(handle)?.into_iter().flatten() {
        let mut arg = DmabufSyncFile {
            flags: DMA_BUF_READ,
            fd: -1,
        };
        if unsafe { libc::ioctl(object.as_raw_fd(), EXPORT_READ_FENCE, &mut arg) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if arg.fd < 0 {
            return Err(io::Error::other("invalid exported DMA-BUF fence"));
        }
        let fd = unsafe { OwnedFd::from_raw_fd(arg.fd) };
        merged = Some(if let Some(first) = merged {
            let mut data = SyncMergeData {
                name: [0; 32],
                fd2: fd.as_raw_fd(),
                fence: -1,
                flags: 0,
                pad: 0,
            };
            data.name[..10].copy_from_slice(b"typhon-yuv");
            if unsafe { libc::ioctl(first.as_raw_fd(), SYNC_IOC_MERGE, &mut data) } < 0 {
                return Err(io::Error::last_os_error());
            }
            if data.fence < 0 {
                return Err(io::Error::other("invalid merged DMA-BUF fence"));
            }
            unsafe { OwnedFd::from_raw_fd(data.fence) }
        } else {
            fd
        });
    }
    merged.ok_or_else(|| io::Error::other("missing DMA-BUF fence"))
}

/// Protect every independently allocated plane before the producer recycles
/// its buffer. Attempt all objects even if one import fails; callers must
/// synchronously complete GPU reads on any error before releasing the source.
pub fn import_dmabuf_read_completion(
    handle: &DmabufBufferHandle,
    completion: BorrowedFd<'_>,
) -> io::Result<()> {
    let mut failure = None;
    for object in unique_dmabuf_fds(handle)?.into_iter().flatten() {
        let mut arg = DmabufSyncFile {
            flags: DMA_BUF_READ,
            fd: completion.as_raw_fd(),
        };
        if unsafe { libc::ioctl(object.as_raw_fd(), IMPORT_READ_FENCE, &mut arg) } < 0 {
            failure = Some(io::Error::last_os_error());
        }
    }
    failure.map_or(Ok(()), Err)
}

fn fence_ready(fd: BorrowedFd<'_>) -> bool {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe {
        libc::poll(&mut poll, 1, 0) == 1
            && poll.revents & libc::POLLIN != 0
            && poll.revents & (libc::POLLERR | libc::POLLNVAL) == 0
    }
}

#[derive(Default)]
pub struct LazyYuvBackend {
    backend: Option<VulkanYuvBackend>,
    device: Option<(i64, i64)>,
}
impl LazyYuvBackend {
    pub fn get_or_init(
        &mut self,
        render_major: i64,
        render_minor: i64,
    ) -> Result<&mut VulkanYuvBackend> {
        if self.backend.is_none() {
            self.backend = Some(VulkanYuvBackend::new(render_major, render_minor)?);
            self.device = Some((render_major, render_minor));
        } else if self.device != Some((render_major, render_minor)) {
            return Err(error(
                "Vulkan YUV device changed; retire the old backend before reuse",
            ));
        }
        Ok(self.backend.as_mut().unwrap())
    }
    pub fn is_initialized(&self) -> bool {
        self.backend.is_some()
    }
}

/// Synthetic producer for lazy EGL capability qualification. Uses its own
/// Vulkan device and bounded staging allocation; never touches client data.
pub struct YuvQualificationProducer {
    ctx: Rc<Context>,
}
struct ProbeStaging {
    ctx: Rc<Context>,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    pool: vk::CommandPool,
    submitted: bool,
}
impl Drop for ProbeStaging {
    fn drop(&mut self) {
        unsafe {
            let d = &self.ctx.device;
            if self.submitted {
                let _ = d.queue_wait_idle(self.ctx.queue);
            }
            d.destroy_command_pool(self.pool, None);
            d.destroy_buffer(self.buffer, None);
            d.free_memory(self.memory, None);
        }
    }
}
impl YuvQualificationProducer {
    pub fn new(major: i64, minor: i64) -> Result<Self> {
        Ok(Self {
            ctx: Context::new(major, minor)?,
        })
    }
    pub fn pattern(
        &self,
        format: Yuv420Format,
        modifier: u64,
        size: BufferSize,
    ) -> Result<DmabufBufferHandle> {
        use super::buffer::{DmabufPlane, DmabufPlaneDescriptor, DrmFormat};
        if size.width % 2 != 0 || size.height % 2 != 0 || size.width > 256 || size.height > 256 {
            return Err(error("invalid bounded qualification extent"));
        }
        let ctx = self.ctx.clone();
        let kind = ImageKind::Source(format);
        let mods = [modifier];
        let mut drm =
            vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&mods);
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA);
        let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
        if !ctx.supported(kind.format(), modifier, 2, usage, kind.flags()) {
            return Err(error("qualification modifier not supported"));
        }
        let info = vk::ImageCreateInfo::default()
            .flags(kind.flags())
            .image_type(vk::ImageType::TYPE_2D)
            .format(kind.format())
            .extent(vk::Extent3D {
                width: size.width,
                height: size.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut drm)
            .push_next(&mut external);
        let mut image = Image {
            ctx: ctx.clone(),
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            extra_memory: vk::DeviceMemory::null(),
            extra_image: vk::Image::null(),
            views: vec![],
            kind,
            size,
            linear_chroma: false,
        };
        let mut staging = ProbeStaging {
            ctx: ctx.clone(),
            buffer: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            pool: vk::CommandPool::null(),
            submitted: false,
        };
        let component = if format == Yuv420Format::Nv12 { 1 } else { 2 };
        let luma = u64::from(size.width) * u64::from(size.height) * component;
        let bytes = luma + luma / 2;
        unsafe {
            let d = &ctx.device;
            image.image = d.create_image(&info, None)?;
            let req = d.get_image_memory_requirements(image.image);
            let memory_type = (0..ctx.memory.memory_type_count)
                .find(|i| req.memory_type_bits & (1 << i) != 0)
                .ok_or_else(|| error("no qualification export memory type"))?;
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image.image);
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(DMA);
            image.memory = d.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(memory_type)
                    .push_next(&mut dedicated)
                    .push_next(&mut export),
                None,
            )?;
            d.bind_image_memory(image.image, image.memory, 0)?;
            staging.buffer = d.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(bytes)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?;
            let req = d.get_buffer_memory_requirements(staging.buffer);
            let index = (0..ctx.memory.memory_type_count)
                .find(|i| {
                    req.memory_type_bits & (1 << i) != 0
                        && ctx.memory.memory_types[*i as usize]
                            .property_flags
                            .contains(
                                vk::MemoryPropertyFlags::HOST_VISIBLE
                                    | vk::MemoryPropertyFlags::HOST_COHERENT,
                            )
                })
                .ok_or_else(|| error("no coherent qualification staging memory"))?;
            staging.memory = d.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(index),
                None,
            )?;
            d.bind_buffer_memory(staging.buffer, staging.memory, 0)?;
            let mapped = d
                .map_memory(staging.memory, 0, bytes, vk::MemoryMapFlags::empty())?
                .cast::<u8>();
            let out = std::slice::from_raw_parts_mut(mapped, bytes as usize);
            let mut write = |i: usize, v: u16| {
                if component == 1 {
                    out[i] = v as u8;
                } else {
                    out[i * 2..i * 2 + 2].copy_from_slice(&(v << 6).to_le_bytes());
                }
            };
            let count = (size.width * size.height) as usize;
            for y in 0..size.height {
                for x in 0..size.width {
                    write(
                        (y * size.width + x) as usize,
                        super::yuv::qualification_luma(format, x, y),
                    );
                }
            }
            for y in 0..size.height / 2 {
                for x in 0..size.width / 2 {
                    let [cb, cr] = super::yuv::qualification_chroma(format, x, y);
                    let i = count + (y * size.width + 2 * x) as usize;
                    write(i, cb);
                    write(i + 1, cr);
                }
            }
            d.unmap_memory(staging.memory);
            staging.pool = d.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(ctx.family),
                None,
            )?;
            let cmd = d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(staging.pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )?[0];
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            let b = vk::ImageMemoryBarrier::default()
                .image(image.image)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .subresource_range(subresource(vk::ImageAspectFlags::COLOR));
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[b],
            );
            let copies = [
                vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::PLANE_0)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: size.width,
                        height: size.height,
                        depth: 1,
                    }),
                vk::BufferImageCopy::default()
                    .buffer_offset(luma)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::PLANE_1)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: size.width / 2,
                        height: size.height / 2,
                        depth: 1,
                    }),
            ];
            d.cmd_copy_buffer_to_image(
                cmd,
                staging.buffer,
                image.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &copies,
            );
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier(
                    &image,
                    false,
                    vk::AccessFlags::TRANSFER_WRITE,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                )],
            );
            d.end_command_buffer(cmd)?;
            d.queue_submit(
                ctx.queue,
                &[vk::SubmitInfo::default().command_buffers(&[cmd])],
                vk::Fence::null(),
            )?;
            staging.submitted = true;
            // Only the isolated synthetic qualification producer waits.
            d.queue_wait_idle(ctx.queue)?;
            staging.submitted = false;
            let raw = ctx.memory_fd.get_memory_fd(
                &vk::MemoryGetFdInfoKHR::default()
                    .memory(image.memory)
                    .handle_type(DMA),
            )?;
            let fd = OwnedFd::from_raw_fd(raw);
            let mut planes = Vec::with_capacity(2);
            for (i, aspect) in [
                vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
                vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
            ]
            .into_iter()
            .enumerate()
            {
                let layout = d.get_image_subresource_layout(
                    image.image,
                    vk::ImageSubresource::default().aspect_mask(aspect),
                );
                planes.push(DmabufPlane::new(
                    fd.try_clone()?,
                    DmabufPlaneDescriptor {
                        plane_index: i as u32,
                        offset: layout.offset.try_into()?,
                        stride: layout.row_pitch.try_into()?,
                        modifier: DrmModifier(modifier),
                    },
                ));
            }
            let fourcc = if format == Yuv420Format::Nv12 {
                *b"NV12"
            } else {
                *b"P010"
            };
            DmabufBufferHandle::new(
                size,
                DrmFormat::from_fourcc(u32::from_le_bytes(fourcc)),
                planes,
            )
            .map_err(|e| error(&format!("invalid qualification layout: {e:?}")))
        }
    }
}

#[cfg(any(test, feature = "vulkan-yuv-qualification"))]
pub mod qualification {
    use super::*;
    pub fn seed(
        backend: &VulkanYuvBackend,
        source: &DmabufBufferHandle,
        format: Yuv420Format,
    ) -> Option<OwnedFd> {
        let ctx = backend.ctx.clone();
        let image = Image::import_with_usage(
            ctx.clone(),
            source,
            ImageKind::Source(format),
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
        )
        .unwrap();
        seed_image(&image, format, 16, 128, 128)
    }

    fn seed_image(image: &Image, format: Yuv420Format, y: u8, cb: u8, cr: u8) -> Option<OwnedFd> {
        let ctx = image.ctx.clone();
        let bytes = if format == Yuv420Format::Nv12 { 1 } else { 2 };
        let luma_samples = u64::from(image.size.width) * u64::from(image.size.height);
        let chroma_samples =
            u64::from(image.size.width.div_ceil(2)) * u64::from(image.size.height.div_ceil(2)) * 2;
        let luma_bytes = luma_samples * bytes;
        let total_bytes = (luma_samples + chroma_samples) * bytes;
        unsafe {
            let d = &ctx.device;
            let buffer = d
                .create_buffer(
                    &vk::BufferCreateInfo::default()
                        .size(total_bytes)
                        .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                        .sharing_mode(vk::SharingMode::EXCLUSIVE),
                    None,
                )
                .unwrap();
            let req = d.get_buffer_memory_requirements(buffer);
            let index = (0..ctx.memory.memory_type_count)
                .find(|i| {
                    req.memory_type_bits & (1 << i) != 0
                        && ctx.memory.memory_types[*i as usize]
                            .property_flags
                            .contains(
                                vk::MemoryPropertyFlags::HOST_VISIBLE
                                    | vk::MemoryPropertyFlags::HOST_COHERENT,
                            )
                })
                .unwrap();
            let memory = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(index),
                    None,
                )
                .unwrap();
            d.bind_buffer_memory(buffer, memory, 0).unwrap();
            let map = d
                .map_memory(memory, 0, total_bytes, vk::MemoryMapFlags::empty())
                .unwrap()
                .cast::<u8>();
            if format == Yuv420Format::Nv12 {
                std::ptr::write_bytes(map, y, luma_samples as usize);
                for pair in std::slice::from_raw_parts_mut(
                    map.add(luma_bytes as usize),
                    chroma_samples as usize,
                )
                .chunks_exact_mut(2)
                {
                    pair.copy_from_slice(&[cb, cr]);
                }
            } else {
                std::slice::from_raw_parts_mut(map.cast::<u16>(), luma_samples as usize)
                    .fill(u16::from(y) << 8);
                for pair in std::slice::from_raw_parts_mut(
                    map.add(luma_bytes as usize).cast::<u16>(),
                    chroma_samples as usize,
                )
                .chunks_exact_mut(2)
                {
                    pair.copy_from_slice(&[u16::from(cb) << 8, u16::from(cr) << 8]);
                }
            }
            d.unmap_memory(memory);
            let pool = d
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default().queue_family_index(ctx.family),
                    None,
                )
                .unwrap();
            let cmd = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(pool)
                        .command_buffer_count(1)
                        .level(vk::CommandBufferLevel::PRIMARY),
                )
                .unwrap()[0];
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .unwrap();
            let range = subresource(vk::ImageAspectFlags::COLOR);
            let b = vk::ImageMemoryBarrier::default()
                .image(image.image)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .subresource_range(range);
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[b],
            );
            let copies = [
                vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::PLANE_0)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: image.size.width,
                        height: image.size.height,
                        depth: 1,
                    }),
                vk::BufferImageCopy::default()
                    .buffer_offset(luma_bytes)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::PLANE_1)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: image.size.width.div_ceil(2),
                        height: image.size.height.div_ceil(2),
                        depth: 1,
                    }),
            ];
            d.cmd_copy_buffer_to_image(
                cmd,
                buffer,
                image.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &copies,
            );
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier(
                    &image,
                    false,
                    vk::AccessFlags::TRANSFER_WRITE,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                )],
            );
            d.end_command_buffer(cmd).unwrap();
            let mut export = vk::ExportSemaphoreCreateInfo::default().handle_types(SYNC);
            let signal = d
                .create_semaphore(
                    &vk::SemaphoreCreateInfo::default().push_next(&mut export),
                    None,
                )
                .unwrap();
            d.queue_submit(
                ctx.queue,
                &[vk::SubmitInfo::default()
                    .command_buffers(&[cmd])
                    .signal_semaphores(&[signal])],
                vk::Fence::null(),
            )
            .unwrap();
            let fd = ctx
                .semaphore_fd
                .get_semaphore_fd(
                    &vk::SemaphoreGetFdInfoKHR::default()
                        .semaphore(signal)
                        .handle_type(SYNC),
                )
                .unwrap();
            // Fixture setup only; the live conversion does not wait here.
            d.queue_wait_idle(ctx.queue).unwrap();
            d.destroy_semaphore(signal, None);
            d.destroy_command_pool(pool, None);
            d.destroy_buffer(buffer, None);
            d.free_memory(memory, None);
            if fd < 0 {
                None
            } else {
                Some(OwnedFd::from_raw_fd(fd))
            }
        }
    }

    /// Vulkan-exported fixture; no GBM P010 allocation is required.
    /// The returned DMA-BUF is independently imported by the render backend.
    pub fn exported_source(
        backend: &VulkanYuvBackend,
        format: Yuv420Format,
        modifier: u64,
    ) -> Result<DmabufBufferHandle> {
        exported_source_sized(
            backend,
            format,
            modifier,
            BufferSize::new(64, 64).unwrap(),
            [16, 128, 128],
        )
    }

    pub fn exported_source_sized(
        backend: &VulkanYuvBackend,
        format: Yuv420Format,
        modifier: u64,
        size: BufferSize,
        values: [u8; 3],
    ) -> Result<DmabufBufferHandle> {
        use super::super::buffer::{DmabufPlane, DmabufPlaneDescriptor, DrmFormat};
        let ctx = backend.ctx.clone();
        let kind = ImageKind::Source(format);
        let mods = [modifier];
        let mut drm =
            vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&mods);
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA);
        let info = vk::ImageCreateInfo::default()
            .flags(kind.flags())
            .image_type(vk::ImageType::TYPE_2D)
            .format(kind.format())
            .extent(vk::Extent3D {
                width: size.width,
                height: size.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut drm)
            .push_next(&mut external);
        let mut image = Image {
            ctx: ctx.clone(),
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            extra_memory: vk::DeviceMemory::null(),
            extra_image: vk::Image::null(),
            views: vec![],
            kind,
            size,
            linear_chroma: false,
        };
        unsafe {
            let d = &ctx.device;
            image.image = d.create_image(&info, None)?;
            let req = d.get_image_memory_requirements(image.image);
            let index = (0..ctx.memory.memory_type_count)
                .find(|i| req.memory_type_bits & (1 << i) != 0)
                .ok_or_else(|| error("no export memory type"))?;
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image.image);
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(DMA);
            image.memory = d.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(index)
                    .push_next(&mut dedicated)
                    .push_next(&mut export),
                None,
            )?;
            d.bind_image_memory(image.image, image.memory, 0)?;
            let _ready = seed_image(&image, format, values[0], values[1], values[2]);
            let raw = ctx.memory_fd.get_memory_fd(
                &vk::MemoryGetFdInfoKHR::default()
                    .memory(image.memory)
                    .handle_type(DMA),
            )?;
            let fd = OwnedFd::from_raw_fd(raw);
            let mut planes = Vec::new();
            for (i, aspect) in [
                vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
                vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
            ]
            .into_iter()
            .enumerate()
            {
                let layout = d.get_image_subresource_layout(
                    image.image,
                    vk::ImageSubresource::default().aspect_mask(aspect),
                );
                planes.push(DmabufPlane::new(
                    fd.try_clone()?,
                    DmabufPlaneDescriptor {
                        plane_index: i as u32,
                        offset: layout.offset.try_into()?,
                        stride: layout.row_pitch.try_into()?,
                        modifier: DrmModifier(modifier),
                    },
                ));
            }
            let fourcc = match format {
                Yuv420Format::Nv12 => *b"NV12",
                Yuv420Format::P010 => *b"P010",
            };
            DmabufBufferHandle::new(
                image.size,
                DrmFormat::from_fourcc(u32::from_le_bytes(fourcc)),
                planes,
            )
            .map_err(|e| error(&format!("invalid exported source layout: {e:?}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vulkan_yuv_lazy_backend_does_not_create_a_device() {
        assert!(!LazyYuvBackend::default().is_initialized());
    }
    #[test]
    #[ignore = "real GPU independently allocated raw planes"]
    fn vulkan_yuv_independent_plane_import_and_fences() {
        use super::super::buffer::{
            BufferIdAllocator, DmabufPlane, DmabufPlaneDescriptor, DrmFormat,
        };
        use std::fs::OpenOptions;
        let open = || -> OwnedFd {
            OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/dri/renderD128")
                .unwrap()
                .into()
        };
        let producer = Context::new(226, 128).unwrap();
        let mut backend = VulkanYuvBackend::new(226, 128).unwrap();
        let mut pool = RgbOutputPool::new(open(), vec![0x0300000000606011]).unwrap();
        let mut ids = BufferIdAllocator::default();
        let size = BufferSize::new(1920, 1080).unwrap();
        let modifier = 0x0300000000606014;
        for (format, raw_formats) in [
            (
                Yuv420Format::Nv12,
                [vk::Format::R8_UNORM, vk::Format::R8G8_UNORM],
            ),
            (
                Yuv420Format::P010,
                [vk::Format::R16_UNORM, vk::Format::R16G16_UNORM],
            ),
        ] {
            let mut planes = Vec::new();
            for (i, raw) in raw_formats.into_iter().enumerate() {
                let scale = if i == 0 { 1 } else { 2 };
                let ctx = producer.clone();
                let extent = BufferSize::new(size.width / scale, size.height / scale).unwrap();
                let mods = [modifier];
                let mut drm = vk::ImageDrmFormatModifierListCreateInfoEXT::default()
                    .drm_format_modifiers(&mods);
                let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA);
                let info = vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(raw)
                    .extent(vk::Extent3D {
                        width: extent.width,
                        height: extent.height,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                    .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .initial_layout(vk::ImageLayout::UNDEFINED)
                    .push_next(&mut drm)
                    .push_next(&mut external);
                let mut image = Image {
                    ctx: ctx.clone(),
                    image: vk::Image::null(),
                    memory: vk::DeviceMemory::null(),
                    extra_memory: vk::DeviceMemory::null(),
                    extra_image: vk::Image::null(),
                    views: vec![],
                    kind: ImageKind::Source(format),
                    size: extent,
                    linear_chroma: false,
                };
                unsafe {
                    let d = &ctx.device;
                    image.image = d.create_image(&info, None).unwrap();
                    let req = d.get_image_memory_requirements(image.image);
                    let memory_type = (0..ctx.memory.memory_type_count)
                        .find(|j| req.memory_type_bits & (1 << j) != 0)
                        .unwrap();
                    let mut dedicated =
                        vk::MemoryDedicatedAllocateInfo::default().image(image.image);
                    let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(DMA);
                    image.memory = d
                        .allocate_memory(
                            &vk::MemoryAllocateInfo::default()
                                .allocation_size(req.size)
                                .memory_type_index(memory_type)
                                .push_next(&mut dedicated)
                                .push_next(&mut export),
                            None,
                        )
                        .unwrap();
                    d.bind_image_memory(image.image, image.memory, 0).unwrap();
                    let mut staging = ProbeStaging {
                        ctx: ctx.clone(),
                        buffer: vk::Buffer::null(),
                        memory: vk::DeviceMemory::null(),
                        pool: vk::CommandPool::null(),
                        submitted: false,
                    };
                    staging.pool = d
                        .create_command_pool(
                            &vk::CommandPoolCreateInfo::default().queue_family_index(ctx.family),
                            None,
                        )
                        .unwrap();
                    let cmd = d
                        .allocate_command_buffers(
                            &vk::CommandBufferAllocateInfo::default()
                                .command_pool(staging.pool)
                                .level(vk::CommandBufferLevel::PRIMARY)
                                .command_buffer_count(1),
                        )
                        .unwrap()[0];
                    d.begin_command_buffer(
                        cmd,
                        &vk::CommandBufferBeginInfo::default()
                            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )
                    .unwrap();
                    let transition = vk::ImageMemoryBarrier::default()
                        .image(image.image)
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .subresource_range(subresource(vk::ImageAspectFlags::COLOR));
                    d.cmd_pipeline_barrier(
                        cmd,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[transition],
                    );
                    d.cmd_clear_color_image(
                        cmd,
                        image.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &vk::ClearColorValue {
                            float32: [0.5, 0.5, 0.0, 1.0],
                        },
                        &[subresource(vk::ImageAspectFlags::COLOR)],
                    );
                    d.cmd_pipeline_barrier(
                        cmd,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[barrier(
                            &image,
                            false,
                            vk::AccessFlags::TRANSFER_WRITE,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        )],
                    );
                    d.end_command_buffer(cmd).unwrap();
                    d.queue_submit(
                        ctx.queue,
                        &[vk::SubmitInfo::default().command_buffers(&[cmd])],
                        vk::Fence::null(),
                    )
                    .unwrap();
                    staging.submitted = true;
                    d.queue_wait_idle(ctx.queue).unwrap();
                    staging.submitted = false;
                    let fd = OwnedFd::from_raw_fd(
                        ctx.memory_fd
                            .get_memory_fd(
                                &vk::MemoryGetFdInfoKHR::default()
                                    .memory(image.memory)
                                    .handle_type(DMA),
                            )
                            .unwrap(),
                    );
                    let layout = d.get_image_subresource_layout(
                        image.image,
                        vk::ImageSubresource::default()
                            .aspect_mask(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
                    );
                    planes.push(DmabufPlane::new(
                        fd,
                        DmabufPlaneDescriptor {
                            plane_index: i as u32,
                            offset: layout.offset.try_into().unwrap(),
                            stride: layout.row_pitch.try_into().unwrap(),
                            modifier: DrmModifier(modifier),
                        },
                    ));
                }
            }
            let fourcc = if format == Yuv420Format::Nv12 {
                *b"NV12"
            } else {
                *b"P010"
            };
            let source = DmabufBufferHandle::new(
                size,
                DrmFormat::from_fourcc(u32::from_le_bytes(fourcc)),
                planes,
            )
            .unwrap();
            assert_ne!(
                fd_identity(source.planes()[0].fd()).unwrap(),
                fd_identity(source.planes()[1].fd()).unwrap()
            );
            validate_experimental_yuv_handle(&source).unwrap();
            preflight_experimental_yuv(226, 128, &source).unwrap();
            // Repeated admission of the same live storage must hit evidence
            // without holding an extra strong reference to either allocation.
            let old = source.planes()[0].weak_fd().strong_count();
            preflight_experimental_yuv(226, 128, &source).unwrap();
            assert_eq!(old, source.planes()[0].weak_fd().strong_count());

            let id = ids.allocate().unwrap();
            let lease = pool
                .convert(
                    &mut backend,
                    &mut ids,
                    &id,
                    &source,
                    Yuv420Conversion::default_for(format),
                    Some(export_dmabuf_read_acquire(&source).unwrap()),
                )
                .unwrap();
            if let Some(fd) = lease.ready.as_ref() {
                import_dmabuf_read_completion(&source, fd.as_fd()).unwrap();
                let mut poll = libc::pollfd {
                    fd: fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                assert_eq!(unsafe { libc::poll(&mut poll, 1, 3000) }, 1);
                assert!(fence_ready(fd.as_fd()));
            }
            pool.release(lease, ConsumerRelease::AlreadyComplete)
                .unwrap();
            backend.reap().unwrap();
        }
    }
    #[test]
    #[ignore = "real GPU multi-video output pool qualification"]
    fn vulkan_yuv_pool_supports_eight_concurrent_leases() {
        use super::super::buffer::BufferIdAllocator;
        use std::{
            fs::OpenOptions,
            os::unix::fs::MetadataExt,
            time::{Duration, Instant},
        };
        let path = "/dev/dri/renderD128";
        let node = std::fs::metadata(path).unwrap().rdev();
        let major = libc::major(node).into();
        let minor = libc::minor(node).into();
        let producer = YuvQualificationProducer::new(major, minor).unwrap();
        let mut backend = VulkanYuvBackend::new(major, minor).unwrap();
        let fd: OwnedFd = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap()
            .into();
        let mut pool = RgbOutputPool::new(fd, vec![0x0300000000606011]).unwrap();
        let mut ids = BufferIdAllocator::default();
        let size = BufferSize::new(128, 96).unwrap();
        let sources = (0..8)
            .map(|_| {
                (
                    ids.allocate().unwrap(),
                    producer.pattern(Yuv420Format::Nv12, 0, size).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let conversion = Yuv420Conversion::default_for(Yuv420Format::Nv12);
        let mut leases = vec![];
        for (id, handle) in &sources {
            leases.push(
                pool.convert(
                    &mut backend,
                    &mut ids,
                    id,
                    handle,
                    conversion,
                    Some(export_dmabuf_read_acquire(handle).unwrap()),
                )
                .unwrap(),
            );
        }
        assert_eq!(pool.slot_count(), 8);
        let first_ids = leases.iter().map(|l| l.buffer_id()).collect::<Vec<_>>();
        for lease in leases {
            if let Some(fd) = lease.ready.as_ref() {
                let mut p = libc::pollfd {
                    fd: fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                assert_eq!(unsafe { libc::poll(&mut p, 1, 2000) }, 1);
                assert!(fence_ready(fd.as_fd()));
            }
            pool.release(lease, ConsumerRelease::AlreadyComplete)
                .unwrap();
        }
        let limit = Instant::now() + Duration::from_secs(2);
        while backend.in_flight() > 0 {
            backend.reap().unwrap();
            assert!(Instant::now() < limit);
        }
        for (id, handle) in &sources {
            let lease = pool
                .convert(
                    &mut backend,
                    &mut ids,
                    id,
                    handle,
                    conversion,
                    Some(export_dmabuf_read_acquire(handle).unwrap()),
                )
                .unwrap();
            assert!(first_ids.contains(&lease.buffer_id()));
            if let Some(fd) = lease.ready.as_ref() {
                let mut p = libc::pollfd {
                    fd: fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                assert_eq!(unsafe { libc::poll(&mut p, 1, 2000) }, 1);
                assert!(fence_ready(fd.as_fd()));
            }
            pool.release(lease, ConsumerRelease::AlreadyComplete)
                .unwrap();
        }
        assert_eq!(pool.slot_count(), 8);
        assert!(pool.allocation_bytes() <= MAX_OUTPUT_BYTES);
    }
    #[test]
    #[ignore = "requires a real GBM NV12 buffer and Vulkan sync-file support"]
    fn vulkan_yuv_real_dma_buf_pool_and_fence_reuse() {
        use super::super::{
            buffer::{BufferIdAllocator, DmabufPlane, DmabufPlaneDescriptor, DrmFormat},
            egl_gles::{EglYuvMatrix, EglYuvRange},
            yuv::Chroma420Location,
        };
        use std::{
            fs::OpenOptions,
            os::unix::fs::MetadataExt,
            time::{Duration, Instant},
        };
        let open = || -> OwnedFd {
            OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/dri/renderD128")
                .unwrap()
                .into()
        };
        let node = std::fs::metadata("/dev/dri/renderD128").unwrap().rdev();
        let mut backend =
            VulkanYuvBackend::new(libc::major(node).into(), libc::minor(node).into()).unwrap();
        let gbm = gbm::Device::new(open()).unwrap();
        let bo = gbm
            .create_buffer_object_with_modifiers2::<()>(
                64,
                64,
                gbm::Format::Nv12,
                [gbm::Modifier::Linear].into_iter(),
                gbm::BufferObjectFlags::empty(),
            )
            .unwrap();
        let source = DmabufBufferHandle::new(
            BufferSize::new(64, 64).unwrap(),
            DrmFormat::from_fourcc(u32::from_le_bytes(*b"NV12")),
            (0..2)
                .map(|i| {
                    DmabufPlane::new(
                        bo.fd_for_plane(i).unwrap(),
                        DmabufPlaneDescriptor {
                            plane_index: i as u32,
                            offset: bo.offset(i),
                            stride: bo.stride_for_plane(i),
                            modifier: DrmModifier(u64::from(bo.modifier())),
                        },
                    )
                })
                .collect(),
        )
        .unwrap();
        let mut ids = BufferIdAllocator::default();
        let source_id = ids.allocate().unwrap();
        let mut pool = RgbOutputPool::new(open(), vec![0x0300000000606011]).unwrap();
        let producer = qualification::seed(&backend, &source, Yuv420Format::Nv12);
        if let Some(fd) = producer.as_ref() {
            import_dmabuf_read_completion(&source, fd.as_fd()).unwrap();
        }
        let _implicit = export_dmabuf_read_acquire(&source).unwrap();
        let conversion = Yuv420Conversion {
            format: Yuv420Format::Nv12,
            matrix: EglYuvMatrix::Bt709,
            range: EglYuvRange::Full,
            chroma_location: Chroma420Location::Type1,
        };
        let first = pool
            .convert(
                &mut backend,
                &mut ids,
                &source_id,
                &source,
                conversion,
                producer,
            )
            .unwrap();
        let first_id = first.buffer_id();
        let release = first
            .ready
            .as_ref()
            .map(|fd| ConsumerRelease::Fence(fd.try_clone().unwrap()))
            .unwrap_or(ConsumerRelease::AlreadyComplete);
        pool.release(first, release).unwrap();
        let limit = Instant::now() + Duration::from_secs(5);
        while backend.in_flight() > 0 {
            backend.reap().unwrap();
            assert!(Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(1));
        }
        let second = pool
            .convert(
                &mut backend,
                &mut ids,
                &source_id,
                &source,
                conversion,
                None,
            )
            .unwrap();
        assert_eq!(second.buffer_id(), first_id);
        assert_eq!(pool.slot_count(), 1);
        assert_eq!(backend.cached_images(), 2);
        assert_eq!(backend.submission_slot_stats(), (1, 1, 0));
        let release = second
            .ready
            .as_ref()
            .map(|fd| ConsumerRelease::Fence(fd.try_clone().unwrap()))
            .unwrap_or(ConsumerRelease::AlreadyComplete);
        pool.release(second, release).unwrap();
        while backend.in_flight() > 0 {
            backend.reap().unwrap();
            assert!(Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(backend.submission_slot_stats(), (1, 1, 1));
    }

    #[test]
    #[ignore = "requires real GPU and Vulkan sync-file support"]
    fn vulkan_yuv_backend_initializes_on_render_node() {
        use std::os::unix::fs::MetadataExt;
        let node = std::fs::metadata("/dev/dri/renderD128").unwrap().rdev();
        let mut backend = LazyYuvBackend::default();
        let backend = backend
            .get_or_init(libc::major(node).into(), libc::minor(node).into())
            .unwrap();
        assert_eq!(backend.cached_images(), 0);
        assert_eq!(backend.in_flight(), 0);
    }
}
