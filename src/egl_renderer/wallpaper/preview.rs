//! Demand-driven, bounded readback of the already-rendered wallpaper.
//! One PBO, one outstanding GPU fence and one bounded writer queue.
use glow::HasContext;
use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};
static ENABLED: AtomicBool = AtomicBool::new(false);
static REQUEST: Mutex<Option<Lease>> = Mutex::new(None);
struct Lease {
    path: PathBuf,
    until: Instant,
    owner: Option<u64>,
    next: Instant,
}
const PERIOD: Duration = Duration::from_millis(84);
const LEASE: Duration = Duration::from_secs(4);

pub(crate) fn request(path: PathBuf, stop: bool) -> bool {
    let mut slot = REQUEST.lock().unwrap_or_else(|e| e.into_inner());
    if stop {
        if slot.as_ref().is_some_and(|l| l.path == path) {
            *slot = None;
            ENABLED.store(false, Ordering::Release);
        }
        return false;
    }
    if !super::has_native_sessions() {
        return false;
    }
    let now = Instant::now();
    if let Some(l) = slot.as_mut().filter(|l| l.path == path) {
        l.until = now + LEASE;
    } else {
        *slot = Some(Lease {
            path,
            until: now + LEASE,
            owner: None,
            next: now,
        });
    }
    ENABLED.store(true, Ordering::Release);
    true
}
fn lease(output: u64) -> Option<PathBuf> {
    if !ENABLED.load(Ordering::Acquire) {
        return None;
    }
    let mut slot = REQUEST.lock().unwrap_or_else(|e| e.into_inner());
    let l = slot.as_mut()?;
    if l.until <= Instant::now() {
        *slot = None;
        ENABLED.store(false, Ordering::Release);
        return None;
    }
    if *l.owner.get_or_insert(output) != output {
        return None;
    }
    Some(l.path.clone())
}
fn admit(path: &Path, output: u64) -> bool {
    let mut slot = REQUEST.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if let Some(l) = slot
        .as_mut()
        .filter(|l| l.path == path && l.owner == Some(output) && l.until > now && l.next <= now)
    {
        l.next = now + PERIOD;
        true
    } else {
        false
    }
}
pub(crate) fn valid_path(path: &Path) -> bool {
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
        return false;
    };
    path.parent() == Some(runtime.as_path())
        && path.extension().is_some_and(|x| x == "bmp")
        && path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| {
            s.starts_with("astrea-wallpaper-preview-")
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
struct Frame {
    path: PathBuf,
    size: (u32, u32),
    pixels: Vec<u8>,
}
fn write_frame(mut frame: Frame) -> std::io::Result<()> {
    use std::io::Write;
    let (w, h) = frame.size;
    // Top-down 32-bit BMP, identical row order to the existing PNG export.
    // No compression or per-frame encoding thread.
    for px in frame.pixels.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    let mut header = [0u8; 54];
    header[..2].copy_from_slice(b"BM");
    header[2..6].copy_from_slice(&(54 + frame.pixels.len() as u32).to_le_bytes());
    header[10..14].copy_from_slice(&54u32.to_le_bytes());
    header[14..18].copy_from_slice(&40u32.to_le_bytes());
    header[18..22].copy_from_slice(&w.to_le_bytes());
    header[22..26].copy_from_slice(&(-(h as i32)).to_le_bytes());
    header[26..28].copy_from_slice(&1u16.to_le_bytes());
    header[28..30].copy_from_slice(&32u16.to_le_bytes());
    let tmp = frame.path.with_extension("bmp.partial");
    let result = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&header)?;
        file.write_all(&frame.pixels)?;
        std::fs::rename(&tmp, &frame.path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}
#[derive(Default)]
pub(super) struct Readback {
    path: Option<PathBuf>,
    buffer: Option<glow::Buffer>,
    fence: Option<glow::Fence>,
    size: (u32, u32),
    writer: Option<SyncSender<Frame>>,
    seq: Option<u64>,
}
impl Readback {
    pub(super) fn destroy(&mut self, gl: &glow::Context) {
        unsafe {
            if let Some(f) = self.fence.take() {
                gl.delete_sync(f);
            }
            if let Some(b) = self.buffer.take() {
                gl.delete_buffer(b);
            }
        }
        self.path = None;
        self.writer = None;
        self.seq = None;
        self.size = (0, 0);
    }
    pub(super) fn pump(
        &mut self,
        gl: &glow::Context,
        output: Option<u64>,
        texture: glow::Texture,
        size: (u32, u32),
        seq: u64,
    ) {
        if self.path.is_none() && !ENABLED.load(Ordering::Relaxed) {
            return;
        }
        let Some(output) = output else { return };
        let Some(path) = lease(output) else {
            self.destroy(gl);
            return;
        };
        let (w, h) = size;
        if w == 0 || h == 0 || w > 3840 || h > 2160 {
            return;
        }
        let len = (w as usize) * (h as usize) * 4;
        if self.path.as_ref() != Some(&path) || self.size != size {
            self.destroy(gl);
            let Ok(buffer) = (unsafe { gl.create_buffer() }) else {
                return;
            };
            let (tx, rx) = sync_channel::<Frame>(1);
            if std::thread::Builder::new()
                .name("wallpaper-preview-writer".into())
                .spawn(move || {
                    while let Ok(frame) = rx.recv() {
                        let _ = write_frame(frame);
                    }
                })
                .is_err()
            {
                unsafe { gl.delete_buffer(buffer) };
                return;
            }
            unsafe {
                let previous = gl.get_parameter_buffer(glow::PIXEL_PACK_BUFFER_BINDING);
                gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(buffer));
                gl.buffer_data_size(glow::PIXEL_PACK_BUFFER, len as i32, glow::STREAM_READ);
                gl.bind_buffer(glow::PIXEL_PACK_BUFFER, previous);
            }
            self.buffer = Some(buffer);
            self.writer = Some(tx);
            self.size = size;
            self.path = Some(path.clone());
        }
        let Some(buffer) = self.buffer else { return };
        unsafe {
            if let Some(fence) = self.fence {
                match gl.client_wait_sync(fence, 0, 0) {
                    glow::ALREADY_SIGNALED | glow::CONDITION_SATISFIED => {
                        gl.delete_sync(fence);
                        self.fence = None;
                        let previous = gl.get_parameter_buffer(glow::PIXEL_PACK_BUFFER_BINDING);
                        gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(buffer));
                        let ptr = gl.map_buffer_range(
                            glow::PIXEL_PACK_BUFFER,
                            0,
                            len as i32,
                            glow::MAP_READ_BIT,
                        );
                        if !ptr.is_null() {
                            let pixels = std::slice::from_raw_parts(ptr, len).to_vec();
                            gl.unmap_buffer(glow::PIXEL_PACK_BUFFER);
                            if let Some(writer) = &self.writer {
                                let _ = writer.try_send(Frame {
                                    path: path.clone(),
                                    size,
                                    pixels,
                                });
                            }
                        }
                        gl.bind_buffer(glow::PIXEL_PACK_BUFFER, previous);
                    }
                    glow::TIMEOUT_EXPIRED => return,
                    _ => {
                        self.destroy(gl);
                        return;
                    }
                }
            }
            if self.seq == Some(seq) || !admit(&path, output) {
                return;
            }
            let Ok(fbo) = gl.create_framebuffer() else {
                return;
            };
            let previous = gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
            let pack = gl.get_parameter_buffer(glow::PIXEL_PACK_BUFFER_BINDING);
            let alignment = gl.get_parameter_i32(glow::PACK_ALIGNMENT);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::READ_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            if gl.check_framebuffer_status(glow::READ_FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE {
                gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(buffer));
                gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
                gl.read_pixels(
                    0,
                    0,
                    w as i32,
                    h as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::BufferOffset(0),
                );
                self.fence = gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0).ok();
                self.seq = Some(seq);
                gl.flush();
            }
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, pack);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, alignment);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, previous);
            gl.delete_framebuffer(fbo);
            if self.fence.is_none() {
                self.destroy(gl);
            }
        }
    }
}
