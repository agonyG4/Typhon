//! CPU composition of the current scene into a PNG file.

use std::{fs::File, io::BufWriter, path::Path};

use oblivion_one::compositor::{DesktopSceneRenderer, DesktopVisualState, OwnCompositorServer};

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
        let pixel_count = width as usize * height as usize;
        self.frame.resize(pixel_count, 0);
        let surfaces = server.renderable_surfaces();
        let decorations = server.native_decoration_render_instances(surfaces);
        self.renderer.set_decoration_instances(&decorations);
        self.renderer.compose(
            &mut self.frame,
            width,
            height,
            surfaces,
            DesktopVisualState::wallpaper_only(),
        );
        let rgba = argb_to_rgba(&self.frame);
        write_png(path, width, height, &rgba)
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
