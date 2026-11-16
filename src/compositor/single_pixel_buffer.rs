//! `wp_single_pixel_buffer_manager_v1`: 1×1 solid-colour buffers (GTK4,
//! Firefox and mpv use them for backgrounds and letterboxing, scaled with
//! `wp_viewport`).
//!
//! A single-pixel buffer is served as a read-only 1×1 `wl_shm` buffer, so it
//! goes through the regular SHM path (texture upload, viewport scaling,
//! opaque regions, release). Opaque colours use XRGB8888. Backing files are
//! shared per colour.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::sync::Arc;

use wayland_protocols::wp::single_pixel_buffer::v1::server::wp_single_pixel_buffer_manager_v1;

use super::runtime_files::unique_runtime_file_path;
use super::shm::{ShmBufferData, ShmPoolData};
use super::*;

/// Distinct colours kept before the cache starts over.
const CACHED_COLOURS: usize = 64;

#[derive(Debug, Default)]
pub(super) struct SinglePixelBufferFiles {
    by_pixel: HashMap<u32, Arc<File>>,
}

impl SinglePixelBufferFiles {
    fn file(&mut self, pixel: u32) -> io::Result<Arc<File>> {
        if let Some(file) = self.by_pixel.get(&pixel) {
            return Ok(file.clone());
        }
        let path = unique_runtime_file_path("typhon-single-pixel");
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        let _ = fs::remove_file(&path);
        file.write_all(&pixel.to_le_bytes())?;
        file.flush()?;
        if self.by_pixel.len() >= CACHED_COLOURS {
            self.by_pixel.clear();
        }
        let file = Arc::new(file);
        self.by_pixel.insert(pixel, file.clone());
        Ok(file)
    }
}

/// Scale a 32-bit channel (0..=u32::MAX is 0..=100%) to 8 bits, rounding.
pub(super) const fn channel_to_u8(value: u32) -> u8 {
    ((value as u64 * 255 + (u32::MAX as u64 / 2)) / u32::MAX as u64) as u8
}

/// Premultiplied RGBA as a native-endian ARGB8888 pixel, plus whether it is
/// opaque.
pub(super) const fn single_pixel(r: u32, g: u32, b: u32, a: u32) -> (u32, bool) {
    let (r, g, b, a) = (
        channel_to_u8(r),
        channel_to_u8(g),
        channel_to_u8(b),
        channel_to_u8(a),
    );
    let pixel = (a as u32) << 24 | (r as u32) << 16 | (g as u32) << 8 | b as u32;
    (pixel, a == u8::MAX)
}

pub(super) fn register_single_pixel_buffer_global(display: &DisplayHandle) {
    display.create_global::<
        CompositorState,
        wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1,
        _,
    >(protocols::versions::WP_SINGLE_PIXEL_BUFFER_MANAGER_V1, ());
}

impl GlobalDispatch<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1, ()>
    for CompositorState
{
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1, ()>
    for CompositorState
{
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1,
        request: wp_single_pixel_buffer_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let wp_single_pixel_buffer_manager_v1::Request::CreateU32RgbaBuffer { id, r, g, b, a } =
            request
        else {
            return;
        };
        let (pixel, opaque) = single_pixel(r, g, b, a);
        let file = match state.single_pixel_buffer_files.file(pixel) {
            Ok(file) => file,
            Err(error) => {
                eprintln!("oblivion-one compositor: single-pixel buffer backing failed: {error}");
                return;
            }
        };
        let Some(identity) = state.allocate_buffer_identity() else {
            return;
        };
        let format = if opaque {
            wl_shm::Format::Xrgb8888
        } else {
            wl_shm::Format::Argb8888
        };
        data_init.init(
            id,
            ShmBufferData {
                identity,
                pool: Arc::new(ShmPoolData::new(file, 4)),
                offset: 0,
                width: 1,
                height: 1,
                stride: 4,
                format: WEnum::Value(format),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_scale_from_32_to_8_bits_with_rounding() {
        assert_eq!(channel_to_u8(0), 0);
        assert_eq!(channel_to_u8(u32::MAX), 255);
        assert_eq!(channel_to_u8(u32::MAX / 2), 127);
        assert_eq!(channel_to_u8(0x8000_0000), 128);
        assert_eq!(channel_to_u8(u32::MAX / 255), 1);
    }

    #[test]
    fn premultiplied_rgba_becomes_an_argb8888_pixel() {
        let (pixel, opaque) = single_pixel(u32::MAX, 0, 0x8000_0000, u32::MAX);
        assert_eq!(pixel, 0xffff_0080);
        assert!(opaque);
        let (pixel, opaque) = single_pixel(0, 0, 0, 0x8000_0000);
        assert_eq!(pixel, 0x8000_0000);
        assert!(!opaque);
    }

    #[test]
    fn backing_file_holds_the_pixel_and_is_shared_per_colour() {
        let mut files = SinglePixelBufferFiles::default();
        let first = files.file(0xff20_4060).unwrap();
        let again = files.file(0xff20_4060).unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        let data = ShmBufferData {
            identity: crate::render_backend::buffer::BufferIdAllocator::default()
                .allocate()
                .unwrap(),
            pool: Arc::new(ShmPoolData::new(first, 4)),
            offset: 0,
            width: 1,
            height: 1,
            stride: 4,
            format: WEnum::Value(wl_shm::Format::Xrgb8888),
        };
        assert!(data.fits_in_pool());
        let mut pixels = Vec::new();
        data.read_pixels_into(&mut pixels).unwrap();
        assert_eq!(pixels, vec![0xff20_4060]);
    }
}
