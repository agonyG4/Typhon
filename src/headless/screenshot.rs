//! CPU composition of the current scene into a PNG file.

use std::{fs::File, io::BufWriter, path::Path};

use oblivion_one::compositor::{
    AgentWindowImage, DesktopSceneRenderer, DesktopVisualState, OwnCompositorServer,
};

/// Keeps one renderer and frame buffer alive across screenshots.
#[derive(Debug, Default)]
pub struct Screenshotter {
    renderer: DesktopSceneRenderer,
    frame: Vec<u32>,
}

impl Screenshotter {
    /// Renders the server's current scene at `width` x `height` and writes it
    /// to `path` as an RGBA PNG.
    pub fn capture(
        &mut self,
        server: &OwnCompositorServer,
        width: u32,
        height: u32,
        path: &Path,
    ) -> Result<(), String> {
        self.compose(server, width, height);
        let rgba = argb_to_rgba(&self.frame);
        write_png(path, width, height, &rgba)
    }

    /// Composes the current scene and returns its `0xAARRGGBB` pixels.
    pub fn compose(&mut self, server: &OwnCompositorServer, width: u32, height: u32) -> &[u32] {
        let pixel_count = width as usize * height as usize;
        self.frame.resize(pixel_count, 0);
        let mut surfaces = std::borrow::Cow::Borrowed(server.renderable_surfaces());
        if let Some((pointer, _)) = server.agent_pointer_overlay() {
            surfaces.to_mut().push(pointer);
        }
        let surfaces = surfaces.as_ref();
        let decorations = server.native_decoration_render_instances(surfaces);
        self.renderer.set_decoration_instances(&decorations);
        self.renderer.compose(
            &mut self.frame,
            width,
            height,
            surfaces,
            DesktopVisualState::wallpaper_only(),
        );
        &self.frame
    }
}

/// Composes one window's flattened surfaces alone and writes them as PNG.
pub fn write_window_png(image: &AgentWindowImage, path: &Path) -> Result<(), String> {
    let mut frame = vec![0; image.width as usize * image.height as usize];
    DesktopSceneRenderer::default().compose(
        &mut frame,
        image.width,
        image.height,
        &image.surfaces,
        DesktopVisualState::wallpaper_only(),
    );
    write_png(path, image.width, image.height, &argb_to_rgba(&frame))
}

/// Largest size with the source aspect ratio inside `max` (never upscaled).
pub fn fit_size(source: (u32, u32), max: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (source.0.max(1) as u64, source.1.max(1) as u64);
    let (mw, mh) = (max.0.max(1) as u64, max.1.max(1) as u64);
    let (w, h) = if mw * sh <= mh * sw {
        (mw, (mw * sh / sw).max(1))
    } else {
        ((mh * sw / sh).max(1), mh)
    };
    (w.min(sw) as u32, h.min(sh) as u32)
}

/// Area-averaged downscale of `0xAARRGGBB` pixels into XRGB8888 bytes
/// (little-endian, the layout of `wl_shm` `xrgb8888`).
pub fn scale_to_xrgb(source: &[u32], source_size: (u32, u32), size: (u32, u32)) -> Vec<u8> {
    let (sw, sh) = (source_size.0 as usize, source_size.1 as usize);
    let (dw, dh) = (size.0 as usize, size.1 as usize);
    let mut bytes = Vec::with_capacity(dw * dh * 4);
    for dy in 0..dh {
        let y0 = dy * sh / dh;
        let y1 = ((dy + 1) * sh / dh).max(y0 + 1).min(sh);
        for dx in 0..dw {
            let x0 = dx * sw / dw;
            let x1 = ((dx + 1) * sw / dw).max(x0 + 1).min(sw);
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            for y in y0..y1 {
                for &pixel in &source[y * sw + x0..y * sw + x1] {
                    r += (pixel >> 16) & 0xff;
                    g += (pixel >> 8) & 0xff;
                    b += pixel & 0xff;
                }
            }
            let count = ((y1 - y0) * (x1 - x0)) as u32;
            bytes.extend_from_slice(&[
                (b / count) as u8,
                (g / count) as u8,
                (r / count) as u8,
                0xff,
            ]);
        }
    }
    bytes
}

/// Agent pointer arrow: `#` outline, `o` fill. Tip at (0, 0).
const CURSOR: [&str; 19] = [
    "#",
    "##",
    "#o#",
    "#oo#",
    "#ooo#",
    "#oooo#",
    "#ooooo#",
    "#oooooo#",
    "#ooooooo#",
    "#oooooooo#",
    "#ooooo#####",
    "#oo#oo#",
    "#o# #oo#",
    "##  #oo#",
    "#    #oo#",
    "     #oo#",
    "      #oo#",
    "      #oo#",
    "       ##",
];
/// Fill colour of the agent's pointer, distinct from the user's own cursor.
pub const AGENT_CURSOR_FILL: u32 = 0x00d9_7757;
const AGENT_CURSOR_OUTLINE: u32 = 0x00ff_ffff;

/// Draws the agent pointer with its tip at (`x`, `y`) into XRGB bytes.
pub fn draw_cursor(bytes: &mut [u8], size: (u32, u32), x: i64, y: i64) {
    let (width, height) = (size.0 as i64, size.1 as i64);
    for (row, line) in CURSOR.iter().enumerate() {
        for (column, cell) in line.bytes().enumerate() {
            let colour = match cell {
                b'#' => AGENT_CURSOR_OUTLINE,
                b'o' => AGENT_CURSOR_FILL,
                _ => continue,
            };
            let (px, py) = (x + column as i64, y + row as i64);
            if px < 0 || py < 0 || px >= width || py >= height {
                continue;
            }
            let offset = ((py * width + px) * 4) as usize;
            bytes[offset..offset + 4].copy_from_slice(&(colour | 0xff00_0000).to_le_bytes());
        }
    }
}

/// Converts `0xAARRGGBB` pixels into RGBA bytes.
pub fn argb_to_rgba(pixels: &[u32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(pixels.len() * 4);
    for &pixel in pixels {
        bytes.push((pixel >> 16) as u8);
        bytes.push((pixel >> 8) as u8);
        bytes.push(pixel as u8);
        bytes.push((pixel >> 24) as u8);
    }
    bytes
}

pub fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    let file =
        File::create(path).map_err(|error| format!("cannot create {}: {error}", path.display()))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|error| format!("PNG header: {error}"))?;
    writer
        .write_image_data(rgba)
        .map_err(|error| format!("PNG data: {error}"))?;
    writer
        .finish()
        .map_err(|error| format!("PNG finish: {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    #[test]
    fn headless_fit_size_keeps_aspect_and_never_upscales() {
        assert_eq!(fit_size((1920, 1080), (960, 960)), (960, 540));
        assert_eq!(fit_size((1920, 1080), (800, 300)), (533, 300));
        assert_eq!(fit_size((1280, 720), (4000, 4000)), (1280, 720));
    }

    #[test]
    fn headless_scale_averages_source_blocks() {
        let source = [0xff00_0000, 0xff00_00ff, 0xff00_0000, 0xff00_00ff];
        assert_eq!(
            scale_to_xrgb(&source, (2, 2), (1, 1)),
            vec![0x7f, 0, 0, 0xff]
        );
    }

    #[test]
    fn headless_cursor_is_clipped_at_the_frame_edge() {
        let mut bytes = vec![0u8; 4 * 4 * 4];
        draw_cursor(&mut bytes, (4, 4), 2, 2);
        assert_eq!(
            &bytes[(2 * 4 + 2) * 4..(2 * 4 + 2) * 4 + 4],
            &[0xff, 0xff, 0xff, 0xff]
        );
        draw_cursor(&mut bytes, (4, 4), -50, -50);
    }

    #[test]
    fn headless_argb_pixels_convert_to_rgba_bytes() {
        assert_eq!(argb_to_rgba(&[0x8011_2233]), vec![0x11, 0x22, 0x33, 0x80]);
        assert_eq!(
            argb_to_rgba(&[0xFF00_0000, 0xFFFF_FFFF]),
            vec![0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]
        );
    }

    #[test]
    fn headless_png_round_trips_dimensions_and_pixels() {
        let dir = std::env::temp_dir().join(format!("headless-png-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("pixel.png");
        let rgba = vec![10, 20, 30, 255, 40, 50, 60, 255];
        write_png(&path, 2, 1, &rgba).expect("write png");
        let file = BufReader::new(File::open(&path).expect("open png"));
        let decoder = png::Decoder::new(file);
        let mut reader = decoder.read_info().expect("read info");
        let mut buffer = vec![0; reader.output_buffer_size().expect("buffer size")];
        let info = reader.next_frame(&mut buffer).expect("frame");
        assert_eq!((info.width, info.height), (2, 1));
        assert_eq!(&buffer[..8], rgba.as_slice());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
