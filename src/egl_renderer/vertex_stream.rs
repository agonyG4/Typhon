//! Retained vertex geometry with non-blocking, fence-protected streaming.
use super::{GlBuffer, GlVertexArray, VERTEX_STRIDE};
use crate::gpu_residency::{self, GpuResourceClass};
use glow::HasContext;

const SLOTS: usize = 3;
const MAX_SLOT_BYTES: usize = 1024 * 1024;
const MAP_FLAGS: u32 = glow::MAP_WRITE_BIT | glow::MAP_PERSISTENT_BIT | glow::MAP_COHERENT_BIT;

pub(super) struct VertexStream {
    persistent: Option<Persistent>,
    attempted: bool,
    min_slot_bytes: usize,
    enabled: bool,
}

struct Persistent {
    buffer: GlBuffer,
    mapped: *mut u8,
    slot_bytes: usize,
    active: Option<usize>,
    fences: [Option<glow::Fence>; SLOTS],
    next: usize,
    disabled: bool,
}

impl VertexStream {
    pub(super) fn new(min_slot_bytes: usize) -> Self {
        Self {
            persistent: None,
            attempted: false,
            min_slot_bytes,
            enabled: std::env::var_os("TYPHON_PERSISTENT_VBO").as_deref()
                != Some(std::ffi::OsStr::new("0")),
        }
    }

    // All GL calls and mapped writes occur on the owning renderer context.
    pub(super) fn upload(
        &mut self,
        gl: &glow::Context,
        vao: GlVertexArray,
        fallback: GlBuffer,
        fallback_capacity: &mut usize,
        bytes: &[u8],
    ) {
        if !self.attempted && !bytes.is_empty() {
            self.attempted = true;
            if self.enabled
                && gl.supported_extensions().contains("GL_EXT_buffer_storage")
                && bytes.len() <= MAX_SLOT_BYTES
            {
                let slot_bytes = bytes.len().max(self.min_slot_bytes).next_power_of_two();
                self.persistent = Persistent::new(gl, slot_bytes);
                if self.persistent.is_some() {
                    eprintln!(
                        "vertex streaming: persistent VBO enabled ({} slots, {} bytes/slot)",
                        SLOTS, slot_bytes
                    );
                }
            }
        }
        if let Some(ring) = &mut self.persistent {
            // Fence the previous geometry only when replacing it: clean frames
            // can keep drawing the current slot indefinitely.
            ring.retire_active(gl);
            if !ring.disabled && !bytes.is_empty() && bytes.len() <= ring.slot_bytes {
                if let Some(slot) = ring.acquire(gl) {
                    let offset = slot * ring.slot_bytes;
                    // SAFETY: storage is coherent, mapped for its lifetime, and
                    // this range is not referenced by unfinished GPU commands.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            bytes.as_ptr(),
                            ring.mapped.add(offset),
                            bytes.len(),
                        );
                    }
                    bind_layout(gl, vao, ring.buffer, offset as i32);
                    ring.active = Some(slot);
                    return;
                }
            }
        }
        // No free slot, unsupported extension, or oversized upload: orphan the
        // mutable store instead of blocking for a GPU fence.
        let old_capacity = *fallback_capacity;
        super::geometry::ensure_vertex_buffer_capacity(
            gl,
            fallback,
            fallback_capacity,
            bytes.len(),
        );
        bind_layout(gl, vao, fallback, 0);
        unsafe {
            if self.enabled && old_capacity == *fallback_capacity {
                gl.buffer_data_size(
                    glow::ARRAY_BUFFER,
                    *fallback_capacity as i32,
                    glow::DYNAMIC_DRAW,
                );
            }
            if !bytes.is_empty() {
                gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, bytes);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn test_active_slot(&self) -> Option<usize> {
        self.persistent.as_ref().and_then(|ring| ring.active)
    }

    pub(super) fn destroy(&mut self, gl: &glow::Context) {
        if let Some(ring) = self.persistent.take() {
            unsafe {
                for fence in ring.fences.into_iter().flatten() {
                    gl.delete_sync(fence);
                }
                // Deletion implicitly unmaps; GL retains backing storage for
                // any commands still referencing the deleted buffer.
                gl.delete_buffer(ring.buffer);
            }
            gpu_residency::record_gpu_resource_retirement(
                GpuResourceClass::UploadBufferBacking,
                Some((ring.slot_bytes * SLOTS) as u64),
            );
            gpu_residency::record_gpu_resource_retirement(GpuResourceClass::GlBufferObject, None);
        }
    }
}

fn bind_layout(gl: &glow::Context, vao: GlVertexArray, buffer: GlBuffer, offset: i32) {
    unsafe {
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, VERTEX_STRIDE, offset);
        gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, VERTEX_STRIDE, offset + 8);
    }
}

impl Persistent {
    fn new(gl: &glow::Context, slot_bytes: usize) -> Option<Self> {
        let size = slot_bytes * SLOTS;
        let (buffer, mapped) = unsafe {
            let buffer = gl.create_buffer().ok()?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
            gl.buffer_storage(glow::ARRAY_BUFFER, size as i32, None, MAP_FLAGS);
            let mapped = gl.map_buffer_range(glow::ARRAY_BUFFER, 0, size as i32, MAP_FLAGS);
            if mapped.is_null() {
                gl.delete_buffer(buffer);
                // The failed optional allocation must not poison the mutable path.
                let _ = gl.get_error();
                let _ = gl.get_error();
                return None;
            }
            (buffer, mapped)
        };
        gpu_residency::record_gpu_resource_allocation(GpuResourceClass::GlBufferObject, None);
        gpu_residency::record_gpu_resource_allocation(
            GpuResourceClass::UploadBufferBacking,
            Some(size as u64),
        );
        Some(Self {
            buffer,
            mapped,
            slot_bytes,
            active: None,
            fences: [None; SLOTS],
            next: 0,
            disabled: false,
        })
    }

    fn retire_active(&mut self, gl: &glow::Context) {
        if let Some(slot) = self.active.take() {
            match unsafe { gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0) } {
                Ok(fence) if !fence.0.is_null() => self.fences[slot] = Some(fence),
                _ => self.disabled = true,
            }
        }
    }

    fn acquire(&mut self, gl: &glow::Context) -> Option<usize> {
        for i in 0..SLOTS {
            let slot = (self.next + i) % SLOTS;
            if let Some(fence) = self.fences[slot] {
                match unsafe { gl.client_wait_sync(fence, 0, 0) } {
                    glow::ALREADY_SIGNALED | glow::CONDITION_SATISFIED => {
                        unsafe { gl.delete_sync(fence) };
                        self.fences[slot] = None;
                    }
                    glow::TIMEOUT_EXPIRED => continue,
                    _ => {
                        self.disabled = true;
                        return None;
                    }
                }
            }
            self.next = (slot + 1) % SLOTS;
            return Some(slot);
        }
        None
    }
}
