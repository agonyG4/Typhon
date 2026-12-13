use std::{
    num::NonZeroU64,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    sync::{Arc, Weak},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BufferId(NonZeroU64);

impl BufferId {
    pub const fn get(self) -> u64 {
        self.0.get()
    }

    #[cfg(test)]
    pub(crate) const fn for_tests(value: u64) -> Self {
        Self(NonZeroU64::new(value).expect("test buffer ID must be nonzero"))
    }
}

#[derive(Debug, Clone)]
pub struct BufferIdentity {
    id: BufferId,
    lifetime: Arc<()>,
}

impl BufferIdentity {
    pub const fn id(&self) -> BufferId {
        self.id
    }

    pub fn downgrade(&self) -> WeakBufferIdentity {
        WeakBufferIdentity {
            id: self.id,
            lifetime: Arc::downgrade(&self.lifetime),
        }
    }
}

#[derive(Debug, Clone)]
pub struct WeakBufferIdentity {
    id: BufferId,
    lifetime: Weak<()>,
}

impl WeakBufferIdentity {
    pub const fn id(&self) -> BufferId {
        self.id
    }

    pub fn is_alive(&self) -> bool {
        self.lifetime.strong_count() != 0
    }
}

#[derive(Debug)]
pub struct BufferIdAllocator {
    next: Option<NonZeroU64>,
}

impl Default for BufferIdAllocator {
    fn default() -> Self {
        Self {
            next: NonZeroU64::new(1),
        }
    }
}

impl BufferIdAllocator {
    /// The id the next allocation will receive; every later buffer id is at
    /// least this value.
    pub fn next_id(&self) -> u64 {
        self.next.map_or(u64::MAX, NonZeroU64::get)
    }

    pub fn allocate(&mut self) -> Option<BufferIdentity> {
        let next = self.next?;
        self.next = next.get().checked_add(1).and_then(NonZeroU64::new);
        Some(BufferIdentity {
            id: BufferId(next),
            lifetime: Arc::new(()),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferSize {
    pub width: u32,
    pub height: u32,
}

impl BufferSize {
    pub const fn new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            None
        } else {
            Some(Self { width, height })
        }
    }

    pub fn pixel_count(self) -> Option<usize> {
        let width = usize::try_from(self.width).ok()?;
        let height = usize::try_from(self.height).ok()?;
        width.checked_mul(height)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrmFormat {
    Argb8888,
    Xrgb8888,
    Xbgr8888,
    Other(u32),
}

impl DrmFormat {
    pub const ARGB8888_FOURCC: u32 = fourcc(b'A', b'R', b'2', b'4');
    pub const XRGB8888_FOURCC: u32 = fourcc(b'X', b'R', b'2', b'4');
    pub const XBGR8888_FOURCC: u32 = fourcc(b'X', b'B', b'2', b'4');

    pub const fn from_fourcc(format: u32) -> Self {
        match format {
            Self::ARGB8888_FOURCC => Self::Argb8888,
            Self::XRGB8888_FOURCC => Self::Xrgb8888,
            Self::XBGR8888_FOURCC => Self::Xbgr8888,
            other => Self::Other(other),
        }
    }

    pub const fn as_fourcc(self) -> u32 {
        match self {
            Self::Argb8888 => Self::ARGB8888_FOURCC,
            Self::Xrgb8888 => Self::XRGB8888_FOURCC,
            Self::Xbgr8888 => Self::XBGR8888_FOURCC,
            Self::Other(format) => format,
        }
    }

    /// The internal SHM prepass supports the Wayland premultiplied
    /// ARGB representation in addition to opaque packed RGB.
    pub const fn supports_shm_rgb_transfer(self) -> bool {
        matches!(self, Self::Argb8888 | Self::Xrgb8888 | Self::Xbgr8888)
    }

    pub const fn is_opaque_rgb8888(self) -> bool {
        matches!(self, Self::Xrgb8888 | Self::Xbgr8888)
    }

    /// Opaque, packed four-byte RGB layouts eligible for primary scanout.
    /// This is a format predicate, not proof of modifier, allocation or KMS support.
    /// Keep the RGB8888-only CPU/SHM transfer contract separate.
    pub const fn is_opaque_rgb2101010(self) -> bool {
        matches!(self, Self::Other(v) if v == fourcc(b'X', b'R', b'3', b'0')
            || v == fourcc(b'X', b'B', b'3', b'0'))
    }

    pub const fn is_opaque_packed_rgb_scanout(self) -> bool {
        self.is_opaque_rgb8888() || self.is_opaque_rgb2101010()
    }
}

const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    a as u32 | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DrmModifier(pub u64);

impl DrmModifier {
    pub const LINEAR: Self = Self(0);
    pub const INVALID: Self = Self(0x00ff_ffff_ffff_ffff);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DmabufPlaneDescriptor {
    pub plane_index: u32,
    pub offset: u32,
    pub stride: u32,
    pub modifier: DrmModifier,
}

#[derive(Debug, Clone)]
pub struct DmabufPlane {
    fd: Arc<OwnedFd>,
    descriptor: DmabufPlaneDescriptor,
}

impl DmabufPlane {
    pub fn new(fd: OwnedFd, descriptor: DmabufPlaneDescriptor) -> Self {
        Self {
            fd: Arc::new(fd),
            descriptor,
        }
    }

    pub const fn descriptor(&self) -> DmabufPlaneDescriptor {
        self.descriptor
    }

    #[cfg(feature = "vulkan-yuv")]
    pub(crate) fn weak_fd(&self) -> Weak<OwnedFd> {
        Arc::downgrade(&self.fd)
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

#[derive(Debug, Clone)]
pub struct DmabufBufferHandle {
    size: BufferSize,
    format: DrmFormat,
    // Immutable shared storage: cloning a published handle neither allocates
    // a plane vector nor increments a separate FD reference for each plane.
    planes: Arc<[DmabufPlane]>,
}

impl DmabufBufferHandle {
    pub fn new(
        size: BufferSize,
        format: DrmFormat,
        planes: Vec<DmabufPlane>,
    ) -> Result<Self, BufferValidationError> {
        validate_dmabuf_planes(&planes)?;
        Ok(Self {
            size,
            format,
            planes: planes.into(),
        })
    }

    pub const fn size(&self) -> BufferSize {
        self.size
    }

    pub const fn format(&self) -> DrmFormat {
        self.format
    }

    /// Narrow internal RGB conversion contract. Explicit LINEAR only;
    /// no auxiliary planes, implicit modifiers, YUV or alpha.
    pub fn supports_opaque_rgb_transfer(&self) -> bool {
        self.opaque_rgb_transfer_candidate()
            && self.planes[0].descriptor.modifier == DrmModifier::LINEAR
    }

    /// Structural eligibility is not proof of import or pixel correctness.
    /// Tiled layouts require separate renderer-domain admission.
    pub fn opaque_rgb_transfer_candidate(&self) -> bool {
        self.format.is_opaque_rgb8888() && self.rgb_transfer_candidate()
    }

    /// Internal qualification candidates may include premultiplied ARGB.
    /// The public/ordinary DMA-BUF admission remains opaque LINEAR only.
    pub fn rgb_transfer_candidate(&self) -> bool {
        if !self.format.supports_shm_rgb_transfer() {
            return false;
        }
        let [plane] = self.planes() else {
            return false;
        };
        let d = plane.descriptor();
        d.plane_index == 0
            && d.modifier != DrmModifier::INVALID
            && self
                .size
                .width
                .checked_mul(4)
                .is_some_and(|row| d.stride >= row)
            && d.offset % 4 == 0
            && d.stride % 4 == 0
    }

    /// Exact immutable plane ownership, not a reused numeric FD or an
    /// equal format/stride tuple. Independently imported aliases do not
    /// inherit qualification.
    pub fn same_owned_layout(&self, other: &Self) -> bool {
        self.size == other.size
            && self.format == other.format
            && Arc::ptr_eq(&self.planes, &other.planes)
    }

    pub fn planes(&self) -> &[DmabufPlane] {
        &self.planes
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DmabufImageKey {
    buffer_id: BufferId,
    width: u32,
    height: u32,
    format: u32,
    // Single-plane RGB buffers need no heap allocation for cache lookup.
    planes: smallvec::SmallVec<[DmabufPlaneLayout; 1]>,
}

impl DmabufImageKey {
    /// The same buffer described with another pixel format, for scanning a
    /// buffer out as a format with identical layout (ARGB as XRGB).
    pub fn with_format(mut self, format: u32) -> Self {
        self.format = format;
        self
    }

    pub fn from_handle(buffer_id: BufferId, handle: &DmabufBufferHandle) -> Self {
        let size = handle.size();
        let planes = handle
            .planes()
            .iter()
            .map(|plane| {
                let descriptor = plane.descriptor();
                DmabufPlaneLayout {
                    plane_index: descriptor.plane_index,
                    offset: descriptor.offset,
                    stride: descriptor.stride,
                    modifier: descriptor.modifier.0,
                }
            })
            .collect();
        Self {
            buffer_id,
            width: size.width,
            height: size.height,
            format: handle.format().as_fourcc(),
            planes,
        }
    }

    /// Return a packed logical payload estimate only for formats whose
    /// compositor representation is known to be 32 bits per pixel.
    pub fn logical_payload_bytes(&self) -> Option<u64> {
        dmabuf_logical_payload_bytes(DrmFormat::from_fourcc(self.format), self.width, self.height)
    }

    pub const fn buffer_id(&self) -> BufferId {
        self.buffer_id
    }
}

/// Packed logical payload for known 32-bit formats. This does not describe
/// exporter allocation size, modifier tiling, or physical backing identity.
pub fn dmabuf_logical_payload_bytes(format: DrmFormat, width: u32, height: u32) -> Option<u64> {
    match format {
        DrmFormat::Argb8888 | DrmFormat::Xrgb8888 | DrmFormat::Xbgr8888 => {
            u64::from(width).checked_mul(u64::from(height))?.checked_mul(4)
        }
        format if format.is_opaque_rgb2101010() => {
            u64::from(width).checked_mul(u64::from(height))?.checked_mul(4)
        }
        DrmFormat::Other(_) => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct DmabufPlaneLayout {
    plane_index: u32,
    offset: u32,
    stride: u32,
    modifier: u64,
}

fn validate_dmabuf_planes(planes: &[DmabufPlane]) -> Result<(), BufferValidationError> {
    let Some(first) = planes.first().map(DmabufPlane::descriptor) else {
        return Err(BufferValidationError::MissingPlane);
    };
    if first.plane_index != 0 {
        return Err(BufferValidationError::NonContiguousPlaneIndex);
    }
    if first.stride == 0 || first.offset % 4 != 0 {
        return Err(BufferValidationError::PlaneTooSmall);
    }
    if planes.windows(2).any(|pair| {
        pair[1].descriptor().plane_index != pair[0].descriptor().plane_index.saturating_add(1)
    }) {
        return Err(BufferValidationError::NonContiguousPlaneIndex);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShmBufferSnapshot {
    size: BufferSize,
    pixels: Arc<ShmPixelStore>,
}

/// Pixel storage of one wl_shm snapshot. A pooled store hands its vector
/// back to the surface's [`ShmPixelPool`] when the last snapshot holding it
/// is dropped, so the next commit can refresh it with damage-sized reads
/// instead of cloning the whole buffer.
#[derive(Debug)]
struct ShmPixelStore {
    pixels: Vec<u32>,
    home: Option<(Arc<std::sync::Mutex<ShmPixelPool>>, u64)>,
}

impl Clone for ShmPixelStore {
    fn clone(&self) -> Self {
        Self {
            pixels: self.pixels.clone(),
            home: None,
        }
    }
}

impl PartialEq for ShmPixelStore {
    fn eq(&self, other: &Self) -> bool {
        self.pixels == other.pixels
    }
}

impl Eq for ShmPixelStore {}

impl Drop for ShmPixelStore {
    fn drop(&mut self) {
        if let Some((pool, sequence)) = self.home.take()
            && let Ok(mut pool) = pool.lock()
        {
            pool.give_back(sequence, std::mem::take(&mut self.pixels));
        }
    }
}

/// Damage written by one pooled snapshot relative to the snapshot before it;
/// `None` means the whole buffer.
pub type ShmPoolDamage = Option<Vec<crate::compositor::SurfaceDamageRect>>;

const SHM_POOL_JOURNAL_LIMIT: usize = 8;

/// Per-surface recycler for wl_shm snapshot vectors (buffer-age style).
#[derive(Debug, Default)]
pub struct ShmPixelPool {
    next_sequence: u64,
    spare: Option<(u64, Vec<u32>)>,
    journal: std::collections::VecDeque<(u64, ShmPoolDamage)>,
}

/// A recycled vector and the damage it is missing relative to the newest
/// snapshot; `stale: None` means it must be refreshed in full.
pub struct ShmPoolReuse {
    pub pixels: Vec<u32>,
    pub stale: ShmPoolDamage,
}

impl ShmPixelPool {
    pub fn shared() -> Arc<std::sync::Mutex<Self>> {
        Arc::new(std::sync::Mutex::new(Self::default()))
    }

    /// Takes the spare vector when it has `len` pixels, together with the
    /// union of the damage committed since it was written.
    pub fn take_spare(&mut self, len: usize) -> Option<ShmPoolReuse> {
        let (sequence, pixels) = self.spare.take()?;
        if pixels.len() != len {
            return None;
        }
        let covered = self
            .journal
            .front()
            .is_some_and(|(oldest, _)| *oldest <= sequence.saturating_add(1));
        let mut stale = covered.then(Vec::new);
        for (entry_sequence, damage) in &self.journal {
            if *entry_sequence <= sequence {
                continue;
            }
            match (stale.as_mut(), damage) {
                (Some(rects), Some(damage)) => rects.extend_from_slice(damage),
                _ => stale = None,
            }
        }
        Some(ShmPoolReuse { pixels, stale })
    }

    /// Records the damage of a new snapshot and returns its sequence.
    pub fn record(&mut self, damage: ShmPoolDamage) -> u64 {
        self.next_sequence = self.next_sequence.wrapping_add(1);
        let sequence = self.next_sequence;
        if self.journal.len() == SHM_POOL_JOURNAL_LIMIT {
            self.journal.pop_front();
        }
        self.journal.push_back((sequence, damage));
        sequence
    }

    fn give_back(&mut self, sequence: u64, pixels: Vec<u32>) {
        if self
            .spare
            .as_ref()
            .is_none_or(|(spare_sequence, _)| *spare_sequence < sequence)
        {
            self.spare = Some((sequence, pixels));
        }
    }
}

impl ShmBufferSnapshot {
    pub fn new(size: BufferSize, pixels: Vec<u32>) -> Result<Self, BufferValidationError> {
        if size.pixel_count() != Some(pixels.len()) {
            return Err(BufferValidationError::PixelCountMismatch);
        }
        Ok(Self {
            size,
            pixels: Arc::new(ShmPixelStore { pixels, home: None }),
        })
    }

    /// Snapshot whose vector returns to `pool` once no snapshot holds it.
    pub fn pooled(
        size: BufferSize,
        pixels: Vec<u32>,
        pool: &Arc<std::sync::Mutex<ShmPixelPool>>,
        sequence: u64,
    ) -> Result<Self, BufferValidationError> {
        if size.pixel_count() != Some(pixels.len()) {
            return Err(BufferValidationError::PixelCountMismatch);
        }
        Ok(Self {
            size,
            pixels: Arc::new(ShmPixelStore {
                pixels,
                home: Some((Arc::clone(pool), sequence)),
            }),
        })
    }

    pub fn pool(&self) -> Option<Arc<std::sync::Mutex<ShmPixelPool>>> {
        self.pixels.home.as_ref().map(|(pool, _)| Arc::clone(pool))
    }

    pub const fn size(&self) -> BufferSize {
        self.size
    }

    pub fn pixels(&self) -> &[u32] {
        &self.pixels.pixels
    }

    /// Mutable pixels; the store leaves its pool, since in-place edits would
    /// no longer match the damage journal entry of its sequence.
    pub fn pixels_mut(&mut self) -> &mut Vec<u32> {
        let store = Arc::make_mut(&mut self.pixels);
        store.home = None;
        &mut store.pixels
    }
}

/// Explicit normalized SDR transfer for an opaque RGB surface. The
/// default preserves the existing encoded sRGB composition contract.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SurfaceRgbTransfer {
    #[default]
    Srgb,
    Linear,
    Gamma22,
}
impl SurfaceRgbTransfer {
    pub const fn is_identity(self) -> bool {
        matches!(self, Self::Srgb)
    }
}

#[derive(Debug, Clone)]
pub enum CommittedSurfaceBuffer {
    ShmSnapshot {
        identity: BufferIdentity,
        rgb_transfer: SurfaceRgbTransfer,
        snapshot: ShmBufferSnapshot,
        format: DrmFormat,
    },
    DmabufHandle {
        identity: BufferIdentity,
        rgb_transfer: SurfaceRgbTransfer,
        handle: DmabufBufferHandle,
        yuv_conversion: Option<super::yuv::Yuv420Conversion>,
    },
}

impl CommittedSurfaceBuffer {
    pub fn shm_snapshot(identity: BufferIdentity, size: BufferSize, pixels: Vec<u32>) -> Self {
        Self::shm_snapshot_with_format(identity, size, pixels, DrmFormat::Argb8888)
    }

    pub fn shm_snapshot_with_format(
        identity: BufferIdentity,
        size: BufferSize,
        pixels: Vec<u32>,
        format: DrmFormat,
    ) -> Self {
        Self::ShmSnapshot {
            identity,
            rgb_transfer: SurfaceRgbTransfer::Srgb,
            snapshot: ShmBufferSnapshot::new(size, pixels)
                .expect("wl_shm snapshots must match their committed buffer size"),
            format,
        }
    }

    pub fn pooled_shm_snapshot(
        identity: BufferIdentity,
        snapshot: ShmBufferSnapshot,
        format: DrmFormat,
    ) -> Self {
        Self::ShmSnapshot {
            identity,
            rgb_transfer: SurfaceRgbTransfer::Srgb,
            snapshot,
            format,
        }
    }

    pub fn shm_snapshot_ref(&self) -> Option<&ShmBufferSnapshot> {
        match self {
            Self::ShmSnapshot { snapshot, .. } => Some(snapshot),
            Self::DmabufHandle { .. } => None,
        }
    }

    pub const fn shm_format(&self) -> Option<DrmFormat> {
        match self {
            Self::ShmSnapshot { format, .. } => Some(*format),
            Self::DmabufHandle { .. } => None,
        }
    }

    pub const fn dmabuf_handle(identity: BufferIdentity, handle: DmabufBufferHandle) -> Self {
        Self::DmabufHandle {
            identity,
            rgb_transfer: SurfaceRgbTransfer::Srgb,
            handle,
            yuv_conversion: None,
        }
    }

    pub const fn rgb_transfer(&self) -> SurfaceRgbTransfer {
        match self {
            Self::ShmSnapshot { rgb_transfer, .. } | Self::DmabufHandle { rgb_transfer, .. } => {
                *rgb_transfer
            }
        }
    }

    pub fn supports_rgb_transfer(&self, transfer: SurfaceRgbTransfer) -> bool {
        transfer.is_identity()
            || match self {
                Self::ShmSnapshot { format, .. } => format.supports_shm_rgb_transfer(),
                Self::DmabufHandle { handle, .. } => handle.supports_opaque_rgb_transfer(),
            }
    }

    /// Internal admission only. Changing a committed tag requires full
    /// visual damage. Protocol advertisement remains separately gated.
    pub fn set_rgb_transfer(&mut self, transfer: SurfaceRgbTransfer) -> bool {
        if !self.supports_rgb_transfer(transfer) {
            return false;
        }
        match self {
            Self::ShmSnapshot { rgb_transfer, .. } | Self::DmabufHandle { rgb_transfer, .. } => {
                *rgb_transfer = transfer
            }
        }
        true
    }

    /// Internal qualification candidate only. Does not grant publication
    /// or rendering authority. The renderer must hold a matching scoped
    /// qualification for nonidentity DMA-BUF; ordinary surface publication
    /// continues to use set_rgb_transfer and the narrower contract.
    pub fn set_rgb_transfer_candidate(&mut self, transfer: SurfaceRgbTransfer) -> bool {
        if let Self::DmabufHandle {
            handle,
            rgb_transfer,
            ..
        } = self
            && !transfer.is_identity()
        {
            if !handle.rgb_transfer_candidate() {
                return false;
            }
            *rgb_transfer = transfer;
            return true;
        }
        self.set_rgb_transfer(transfer)
    }

    pub const fn yuv_conversion(&self) -> Option<super::yuv::Yuv420Conversion> {
        match self {
            Self::DmabufHandle { yuv_conversion, .. } => *yuv_conversion,
            _ => None,
        }
    }

    pub fn set_yuv_conversion(&mut self, conversion: Option<super::yuv::Yuv420Conversion>) {
        if let Self::DmabufHandle {
            handle,
            yuv_conversion,
            ..
        } = self
        {
            *yuv_conversion = conversion.filter(|c| {
                super::yuv::Yuv420Format::from_fourcc(handle.format().as_fourcc()) == Some(c.format)
            });
        }
    }

    pub const fn buffer_id(&self) -> BufferId {
        match self {
            Self::ShmSnapshot { identity, .. } | Self::DmabufHandle { identity, .. } => {
                identity.id()
            }
        }
    }

    pub fn buffer_identity(&self) -> &BufferIdentity {
        match self {
            Self::ShmSnapshot { identity, .. } | Self::DmabufHandle { identity, .. } => identity,
        }
    }

    pub const fn source(&self) -> SurfaceBufferSource {
        match self {
            Self::ShmSnapshot { .. } => SurfaceBufferSource::Shm,
            Self::DmabufHandle { .. } => SurfaceBufferSource::Dmabuf,
        }
    }

    pub const fn alpha_capability(&self) -> crate::blur_policy::SurfaceAlphaCapability {
        let format = match self {
            Self::ShmSnapshot { format, .. } => *format,
            Self::DmabufHandle { handle, .. } => handle.format(),
        };
        if matches!(format, DrmFormat::Argb8888) {
            crate::blur_policy::SurfaceAlphaCapability::AlphaCapable
        } else if format.is_opaque_rgb8888() {
            crate::blur_policy::SurfaceAlphaCapability::Opaque
        } else {
            crate::blur_policy::SurfaceAlphaCapability::Unknown
        }
    }

    pub const fn size(&self) -> BufferSize {
        match self {
            Self::ShmSnapshot { snapshot, .. } => snapshot.size(),
            Self::DmabufHandle { handle, .. } => handle.size(),
        }
    }

    pub fn cpu_pixels(&self) -> Option<&[u32]> {
        match self {
            Self::ShmSnapshot { snapshot, .. } => Some(snapshot.pixels()),
            Self::DmabufHandle { .. } => None,
        }
    }

    pub fn dmabuf_handle_ref(&self) -> Option<&DmabufBufferHandle> {
        match self {
            Self::ShmSnapshot { .. } => None,
            Self::DmabufHandle { handle, .. } => Some(handle),
        }
    }

    pub fn shm_pixels_mut(&mut self) -> Option<&mut Vec<u32>> {
        match self {
            Self::ShmSnapshot { snapshot, .. } => Some(snapshot.pixels_mut()),
            Self::DmabufHandle { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceBufferSource {
    Shm,
    Dmabuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferValidationError {
    PixelCountMismatch,
    MissingPlane,
    NonContiguousPlaneIndex,
    PlaneTooSmall,
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn buffer_ids_are_nonzero_monotonic_and_not_reused() {
        let mut allocator = BufferIdAllocator::default();

        let first = allocator.allocate().expect("first buffer identity");
        let second = allocator.allocate().expect("second buffer identity");

        assert_ne!(first.id(), second.id());
        assert!(first.id().get() > 0);
        assert!(second.id().get() > first.id().get());
    }

    #[test]
    fn cloned_buffer_identity_keeps_the_same_lifecycle() {
        let mut allocator = BufferIdAllocator::default();
        let identity = allocator.allocate().expect("buffer identity");
        let clone = identity.clone();
        let weak = identity.downgrade();

        drop(identity);
        assert!(weak.is_alive());
        assert_eq!(clone.id(), weak.id());

        drop(clone);
        assert!(!weak.is_alive());
    }

    #[test]
    fn cloned_shm_snapshots_share_immutable_pixels_until_write() {
        let mut allocator = BufferIdAllocator::default();
        let identity = allocator.allocate().expect("buffer identity");
        let size = BufferSize::new(2, 1).expect("buffer size");
        let original = CommittedSurfaceBuffer::shm_snapshot(identity, size, vec![1, 2]);
        let mut clone = original.clone();

        assert_eq!(
            original.cpu_pixels().expect("original pixels").as_ptr(),
            clone.cpu_pixels().expect("clone pixels").as_ptr()
        );
        clone.shm_pixels_mut().expect("mutable snapshot")[0] = 9;
        assert_eq!(original.cpu_pixels(), Some(&[1, 2][..]));
        assert_eq!(clone.cpu_pixels(), Some(&[9, 2][..]));
    }

    #[test]
    fn alpha_capability_comes_from_the_declared_buffer_format() {
        let mut allocator = BufferIdAllocator::default();
        let size = BufferSize::new(1, 1).expect("buffer size");
        let argb = CommittedSurfaceBuffer::shm_snapshot_with_format(
            allocator.allocate().expect("argb identity"),
            size,
            vec![0],
            DrmFormat::Argb8888,
        );
        let xrgb = CommittedSurfaceBuffer::shm_snapshot_with_format(
            allocator.allocate().expect("xrgb identity"),
            size,
            vec![0],
            DrmFormat::Xrgb8888,
        );
        let xbgr = CommittedSurfaceBuffer::shm_snapshot_with_format(
            allocator.allocate().expect("xbgr identity"),
            size,
            vec![0],
            DrmFormat::Xbgr8888,
        );
        let other = CommittedSurfaceBuffer::shm_snapshot_with_format(
            allocator.allocate().expect("other identity"),
            size,
            vec![0],
            DrmFormat::Other(7),
        );
        assert_eq!(
            argb.alpha_capability(),
            crate::blur_policy::SurfaceAlphaCapability::AlphaCapable
        );
        assert_eq!(
            xrgb.alpha_capability(),
            crate::blur_policy::SurfaceAlphaCapability::Opaque
        );
        assert_eq!(
            xbgr.alpha_capability(),
            crate::blur_policy::SurfaceAlphaCapability::Opaque
        );
        assert_eq!(
            other.alpha_capability(),
            crate::blur_policy::SurfaceAlphaCapability::Unknown
        );
    }

    #[test]
    fn opaque_rgb_dmabuf_admission_requires_explicit_single_linear_plane() {
        let size = BufferSize::new(8, 4).unwrap();
        let make = |format, modifier, stride, offset| {
            DmabufBufferHandle::new(
                size,
                format,
                vec![DmabufPlane::new(
                    std::fs::File::open("/dev/null").unwrap().into(),
                    DmabufPlaneDescriptor {
                        plane_index: 0,
                        modifier,
                        stride,
                        offset,
                    },
                )],
            )
            .unwrap()
        };
        for format in [DrmFormat::Xrgb8888, DrmFormat::Xbgr8888] {
            let handle = make(format, DrmModifier::LINEAR, 32, 4);
            assert!(handle.supports_opaque_rgb_transfer());
            let mut buffer = CommittedSurfaceBuffer::dmabuf_handle(
                BufferIdAllocator::default().allocate().unwrap(),
                handle,
            );
            assert!(buffer.set_rgb_transfer(SurfaceRgbTransfer::Linear));
            assert!(buffer.set_rgb_transfer(SurfaceRgbTransfer::Srgb));
        }
        for (format, modifier, stride, offset) in [
            (DrmFormat::Argb8888, DrmModifier::LINEAR, 32, 0),
            (DrmFormat::Xrgb8888, DrmModifier::INVALID, 32, 0),
            (DrmFormat::Xrgb8888, DrmModifier(123), 32, 0),
            (DrmFormat::Xrgb8888, DrmModifier::LINEAR, 16, 0),
            (DrmFormat::Xrgb8888, DrmModifier::LINEAR, 33, 0),
        ] {
            let handle = make(format, modifier, stride, offset);
            assert!(!handle.supports_opaque_rgb_transfer());
            let mut buffer = CommittedSurfaceBuffer::dmabuf_handle(
                BufferIdAllocator::default().allocate().unwrap(),
                handle,
            );
            assert!(!buffer.set_rgb_transfer(SurfaceRgbTransfer::Gamma22));
            assert_eq!(buffer.rgb_transfer(), SurfaceRgbTransfer::Srgb);
        }
        let handle = DmabufBufferHandle::new(
            size,
            DrmFormat::Xrgb8888,
            (0..2)
                .map(|plane_index| {
                    DmabufPlane::new(
                        std::fs::File::open("/dev/null").unwrap().into(),
                        DmabufPlaneDescriptor {
                            plane_index,
                            modifier: DrmModifier::LINEAR,
                            stride: 32,
                            offset: 0,
                        },
                    )
                })
                .collect(),
        )
        .unwrap();
        assert!(!handle.supports_opaque_rgb_transfer());
    }

    #[test]
    fn rgb_candidate_requires_exact_owned_layout_for_qualification() {
        let size = BufferSize::new(64, 64).unwrap();
        let descriptor = DmabufPlaneDescriptor {
            plane_index: 0,
            offset: 0,
            stride: 256,
            modifier: DrmModifier(0x0300000000606010),
        };
        let make = || {
            DmabufBufferHandle::new(
                size,
                DrmFormat::Xrgb8888,
                vec![DmabufPlane::new(
                    std::fs::File::open("/dev/null").unwrap().into(),
                    descriptor,
                )],
            )
            .unwrap()
        };
        let source = make();
        assert!(source.opaque_rgb_transfer_candidate());
        assert!(!source.supports_opaque_rgb_transfer());
        assert!(source.same_owned_layout(&source.clone()));
        assert!(!source.same_owned_layout(&make()));
        let mut buffer = CommittedSurfaceBuffer::dmabuf_handle(
            BufferIdAllocator::default().allocate().unwrap(),
            source,
        );
        assert!(!buffer.set_rgb_transfer(SurfaceRgbTransfer::Linear));
        assert!(buffer.set_rgb_transfer_candidate(SurfaceRgbTransfer::Linear));
        assert!(!buffer.supports_rgb_transfer(SurfaceRgbTransfer::Linear));
    }

    #[test]
    fn drm_format_roundtrips_explicit_opaque_rgb8888_formats() {
        let xrgb = u32::from_le_bytes(*b"XR24");
        let xbgr = u32::from_le_bytes(*b"XB24");

        assert_eq!(DrmFormat::from_fourcc(xrgb), DrmFormat::Xrgb8888);
        assert_eq!(DrmFormat::from_fourcc(xbgr), DrmFormat::Xbgr8888);
        assert_ne!(DrmFormat::from_fourcc(xrgb), DrmFormat::from_fourcc(xbgr));
        assert_eq!(DrmFormat::Xrgb8888.as_fourcc(), xrgb);
        assert_eq!(DrmFormat::Xbgr8888.as_fourcc(), xbgr);
        assert!(DrmFormat::Xrgb8888.is_opaque_rgb8888());
        assert!(DrmFormat::Xbgr8888.is_opaque_rgb8888());
        assert!(!DrmFormat::Argb8888.is_opaque_rgb8888());
        assert!(!DrmFormat::Other(xbgr).is_opaque_rgb8888());
    }

    #[test]
    fn packed_rgb_scanout_accepts_only_explicit_opaque_formats() {
        for fourcc in [*b"XR24", *b"XB24", *b"XR30", *b"XB30"] {
            assert!(DrmFormat::from_fourcc(u32::from_le_bytes(fourcc))
                .is_opaque_packed_rgb_scanout());
        }
        for fourcc in [*b"AR24", *b"AB24", *b"AR30", *b"AB30", *b"NV12", *b"XR48"] {
            assert!(!DrmFormat::from_fourcc(u32::from_le_bytes(fourcc))
                .is_opaque_packed_rgb_scanout());
        }
        let xb30 = DrmFormat::from_fourcc(u32::from_le_bytes(*b"XB30"));
        assert!(!xb30.is_opaque_rgb8888());
        assert!(!xb30.supports_shm_rgb_transfer());
    }

    #[test]
    fn cloned_dmabuf_handles_share_planes_and_preserve_fd_lifetime() {
        use std::os::fd::AsRawFd;
        for plane_count in 1..=4 {
            let planes = (0..plane_count)
                .map(|plane_index| {
                    DmabufPlane::new(
                        std::fs::File::open("/dev/null").unwrap().into(),
                        DmabufPlaneDescriptor {
                            plane_index,
                            offset: 0,
                            stride: 16,
                            modifier: DrmModifier::LINEAR,
                        },
                    )
                })
                .collect();
            let original = DmabufBufferHandle::new(
                BufferSize::new(4, 4).unwrap(),
                DrmFormat::Xrgb8888,
                planes,
            )
            .unwrap();
            let clone = original.clone();
            assert!(Arc::ptr_eq(&original.planes, &clone.planes));
            assert_eq!(Arc::strong_count(&original.planes), 2);
            for plane in original.planes() {
                assert_eq!(Arc::strong_count(&plane.fd), 1);
            }
            let raw = original.planes()[0].fd().as_raw_fd();
            drop(original);
            assert_eq!(clone.planes()[0].fd().as_raw_fd(), raw);
            assert_eq!(Arc::strong_count(&clone.planes), 1);
            assert_eq!(clone.planes().len(), plane_count as usize);
        }
    }

    #[test]
    fn dmabuf_image_key_inlines_single_plane_and_preserves_multiplane_layout() {
        let make_key = |strides: &[u32]| {
            let buffer = DmabufBufferHandle::new(
                BufferSize::new(4, 4).unwrap(),
                DrmFormat::Xrgb8888,
                strides
                    .iter()
                    .enumerate()
                    .map(|(index, &stride)| {
                        DmabufPlane::new(
                            std::fs::File::open("/dev/null").unwrap().into(),
                            DmabufPlaneDescriptor {
                                plane_index: index as u32,
                                offset: 0,
                                stride,
                                modifier: DrmModifier::LINEAR,
                            },
                        )
                    })
                    .collect(),
            )
            .unwrap();
            DmabufImageKey::from_handle(BufferId::for_tests(1), &buffer)
        };
        let single = make_key(&[16]);
        assert!(!single.planes.spilled());
        assert_eq!(single, make_key(&[16]));
        assert_ne!(single, make_key(&[32]));
        let multi = make_key(&[16, 32]);
        assert_eq!(multi.planes.len(), 2);
        assert_ne!(multi, single);
        assert_ne!(multi, make_key(&[16, 64]));
        assert_eq!(multi, make_key(&[16, 32]));
    }

    #[test]
    fn dmabuf_logical_payload_bytes_only_counts_known_32_bit_formats() {
        let key = |format| DmabufImageKey {
            buffer_id: BufferId::for_tests(1),
            width: 12,
            height: 8,
            format,
            planes: smallvec::SmallVec::new(),
        };

        assert_eq!(
            key(DrmFormat::Argb8888.as_fourcc()).logical_payload_bytes(),
            Some(12 * 8 * 4)
        );
        assert_eq!(
            key(DrmFormat::Xrgb8888.as_fourcc()).logical_payload_bytes(),
            Some(12 * 8 * 4)
        );
        assert_eq!(
            key(DrmFormat::Xbgr8888.as_fourcc()).logical_payload_bytes(),
            Some(12 * 8 * 4)
        );
        assert_eq!(
            key(u32::from_le_bytes(*b"NV12")).logical_payload_bytes(),
            None
        );
        assert_eq!(
            dmabuf_logical_payload_bytes(DrmFormat::Xrgb8888, u32::MAX, u32::MAX),
            None
        );
    }
}

#[cfg(test)]
mod shm_pool_tests {
    use super::*;
    use crate::compositor::SurfaceDamageRect;

    fn rect(x: u32, y: u32, width: u32, height: u32) -> SurfaceDamageRect {
        SurfaceDamageRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn retired_snapshot_vector_returns_with_the_damage_committed_since() {
        let size = BufferSize::new(4, 4).unwrap();
        let pool = ShmPixelPool::shared();
        let first_sequence = pool.lock().unwrap().record(None);
        let first = ShmBufferSnapshot::pooled(size, vec![1; 16], &pool, first_sequence).unwrap();
        let second_sequence = pool.lock().unwrap().record(Some(vec![rect(0, 0, 1, 1)]));
        let second = ShmBufferSnapshot::pooled(size, vec![2; 16], &pool, second_sequence).unwrap();

        assert!(pool.lock().unwrap().take_spare(16).is_none());
        let held = first.clone();
        drop(first);
        assert!(
            pool.lock().unwrap().take_spare(16).is_none(),
            "a clone still holds the vector"
        );
        drop(held);

        pool.lock().unwrap().record(Some(vec![rect(2, 2, 1, 1)]));
        let reuse = pool.lock().unwrap().take_spare(16).expect("spare vector");
        assert_eq!(reuse.pixels, vec![1; 16]);
        assert_eq!(reuse.stale, Some(vec![rect(0, 0, 1, 1), rect(2, 2, 1, 1)]));
        drop(second);
    }

    #[test]
    fn spare_older_than_the_journal_or_after_full_damage_needs_a_full_refresh() {
        let size = BufferSize::new(2, 2).unwrap();
        let pool = ShmPixelPool::shared();
        let sequence = pool.lock().unwrap().record(None);
        drop(ShmBufferSnapshot::pooled(size, vec![0; 4], &pool, sequence).unwrap());
        pool.lock().unwrap().record(None);
        assert_eq!(pool.lock().unwrap().take_spare(4).unwrap().stale, None);

        let sequence = pool.lock().unwrap().record(Some(Vec::new()));
        drop(ShmBufferSnapshot::pooled(size, vec![0; 4], &pool, sequence).unwrap());
        for _ in 0..=SHM_POOL_JOURNAL_LIMIT {
            pool.lock().unwrap().record(Some(vec![rect(0, 0, 1, 1)]));
        }
        assert_eq!(pool.lock().unwrap().take_spare(4).unwrap().stale, None);
    }

    #[test]
    fn snapshots_keep_their_pool_alive() {
        let size = BufferSize::new(1, 1).unwrap();
        let pool = ShmPixelPool::shared();
        let sequence = pool.lock().unwrap().record(None);
        let first = ShmBufferSnapshot::pooled(size, vec![3], &pool, sequence).unwrap();
        drop(pool);
        let pool = first.pool().expect("snapshot keeps its pool");
        let sequence = pool.lock().unwrap().record(Some(Vec::new()));
        let second = ShmBufferSnapshot::pooled(size, vec![4], &pool, sequence).unwrap();
        drop(pool);
        drop(first);
        let pool = second.pool().expect("snapshot keeps its pool");
        assert_eq!(pool.lock().unwrap().take_spare(1).unwrap().pixels, vec![3]);
    }

    #[test]
    fn mutated_snapshot_leaves_the_pool() {
        let size = BufferSize::new(1, 1).unwrap();
        let pool = ShmPixelPool::shared();
        let sequence = pool.lock().unwrap().record(None);
        let mut snapshot = ShmBufferSnapshot::pooled(size, vec![0], &pool, sequence).unwrap();
        snapshot.pixels_mut()[0] = 7;
        assert!(snapshot.pool().is_none());
        drop(snapshot);
        assert!(pool.lock().unwrap().take_spare(1).is_none());
    }
}
