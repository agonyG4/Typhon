//! Conversion constants for semiplanar 4:2:0 video. These describe electrical
//! RGB values, not transfer functions, gamut conversion or HDR tone mapping.
use super::{
    buffer::BufferSize,
    egl_gles::{EglYuvMatrix, EglYuvRange},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Yuv420Format {
    Nv12,
    P010,
}

impl Yuv420Format {
    pub const fn from_fourcc(fourcc: u32) -> Option<Self> {
        match fourcc {
            0x3231_564e => Some(Self::Nv12), // NV12
            0x3031_3050 => Some(Self::P010), // P010
            _ => None,
        }
    }

    pub const fn chroma_size(size: BufferSize) -> BufferSize {
        BufferSize {
            width: size.width.div_ceil(2),
            height: size.height.div_ceil(2),
        }
    }
}

/// H.273 Chroma420SampleLocType. All six positions are expressible
/// independently of EGL import hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Chroma420Location {
    Type0,
    Type1,
    Type2,
    Type3,
    Type4,
    Type5,
}

impl Chroma420Location {
    pub const fn offset(self) -> [f32; 2] {
        match self {
            Self::Type0 => [0.0, 0.5],
            Self::Type1 => [0.5, 0.5],
            Self::Type2 => [0.0, 0.0],
            Self::Type3 => [0.5, 0.0],
            Self::Type4 => [0.0, 1.0],
            Self::Type5 => [0.5, 1.0],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Yuv420Conversion {
    pub format: Yuv420Format,
    pub matrix: EglYuvMatrix,
    pub range: EglYuvRange,
    pub chroma_location: Chroma420Location,
}

/// Uniforms for normalized R/RG samples. P010 stores its ten significant
/// bits in the high bits of each 16-bit component.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Yuv420Uniforms {
    pub sample_to_code: f32,
    pub y_offset: f32,
    pub y_scale: f32,
    pub chroma_offset: f32,
    pub chroma_scale: f32,
    pub kr_kb: [f32; 2],
    pub chroma_position: [f32; 2],
}

impl Yuv420Conversion {
    /// Default interpretation when no explicit YCbCr metadata is present.
    /// This is policy, not a claim about the producer colorimetry.
    pub const fn default_for(format: Yuv420Format) -> Self {
        Self {
            format,
            matrix: EglYuvMatrix::Bt709,
            range: EglYuvRange::Limited,
            chroma_location: Chroma420Location::Type0,
        }
    }

    pub const fn signature(self) -> u64 {
        1 | ((self.format as u64) << 8)
            | ((self.matrix as u64) << 16)
            | ((self.range as u64) << 24)
            | ((self.chroma_location as u64) << 32)
    }

    pub fn uniforms(self) -> Yuv420Uniforms {
        let (max, scale, sample_to_code) = match self.format {
            Yuv420Format::Nv12 => (255.0, 1.0, 255.0),
            Yuv420Format::P010 => (1023.0, 4.0, 65535.0 / 64.0),
        };
        let (y_offset, y_scale, chroma_scale) = match self.range {
            EglYuvRange::Full => (0.0, 1.0 / max, 1.0 / max),
            EglYuvRange::Limited => (16.0 * scale, 1.0 / (219.0 * scale), 1.0 / (224.0 * scale)),
        };
        let kr_kb = match self.matrix {
            EglYuvMatrix::Bt601 => [0.299, 0.114],
            EglYuvMatrix::Bt709 => [0.2126, 0.0722],
            EglYuvMatrix::Bt2020 => [0.2627, 0.0593],
        };
        Yuv420Uniforms {
            sample_to_code,
            y_offset,
            y_scale,
            chroma_offset: 128.0 * scale,
            chroma_scale,
            kr_kb,
            chroma_position: self.chroma_location.offset(),
        }
    }
}

/// Deliberately non-neutral, spatially varying reference pixels, including
/// below-black/above-white values and P010 low bits.
pub fn qualification_luma(format: Yuv420Format, x: u32, y: u32) -> u16 {
    let v = ((x * 11 + y * 17) % 256) as u16;
    if format == Yuv420Format::P010 {
        v * 4 + ((x + y) % 4) as u16
    } else {
        v
    }
}
pub fn qualification_chroma(format: Yuv420Format, x: u32, y: u32) -> [u16; 2] {
    let cb = 64 + ((x * 19 + y * 7) % 129) as u16;
    let cr = 64 + ((x * 11 + y * 23) % 129) as u16;
    if format == Yuv420Format::P010 {
        [cb * 4 + (x % 4) as u16, cr * 4 + (y % 4) as u16]
    } else {
        [cb, cr]
    }
}
pub fn qualification_pixel(c: Yuv420Conversion, size: BufferSize, x: u32, y: u32) -> [u8; 4] {
    let u = c.uniforms();
    let qx = (x as f32 - u.chroma_position[0]) * 0.5;
    let qy = (y as f32 - u.chroma_position[1]) * 0.5;
    let bx = qx.floor();
    let by = qy.floor();
    let sample = |dx: i32, dy: i32, i: usize| {
        let px = (bx as i32 + dx).clamp(0, size.width.div_ceil(2) as i32 - 1) as u32;
        let py = (by as i32 + dy).clamp(0, size.height.div_ceil(2) as i32 - 1) as u32;
        qualification_chroma(c.format, px, py)[i] as f32
    };
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let ch = |i| {
        (mix(
            mix(sample(0, 0, i), sample(1, 0, i), qx - bx),
            mix(sample(0, 1, i), sample(1, 1, i), qx - bx),
            qy - by,
        ) - u.chroma_offset)
            * u.chroma_scale
    };
    let l = (qualification_luma(c.format, x, y) as f32 - u.y_offset) * u.y_scale;
    let cb = ch(0);
    let cr = ch(1);
    let [kr, kb] = u.kr_kb;
    let r = l + 2.0 * (1.0 - kr) * cr;
    let b = l + 2.0 * (1.0 - kb) * cb;
    let g = (l - kr * r - kb * b) / (1.0 - kr - kb);
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [byte(r), byte(g), byte(b), 255]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yuv420_conversion_constants_cover_full_limited_and_p010() {
        for format in [Yuv420Format::Nv12, Yuv420Format::P010] {
            for range in [EglYuvRange::Full, EglYuvRange::Limited] {
                let u = Yuv420Conversion {
                    format,
                    matrix: EglYuvMatrix::Bt709,
                    range,
                    chroma_location: Chroma420Location::Type5,
                }
                .uniforms();
                let scale = if format == Yuv420Format::Nv12 {
                    1.0
                } else {
                    4.0
                };
                let (black, white) = if range == EglYuvRange::Full {
                    (0.0, if scale == 1.0 { 255.0 } else { 1023.0 })
                } else {
                    (16.0 * scale, 235.0 * scale)
                };
                assert_eq!((black - u.y_offset) * u.y_scale, 0.0);
                assert!(((white - u.y_offset) * u.y_scale - 1.0).abs() < 1e-6);
                assert_eq!(u.chroma_offset, 128.0 * scale);
                assert_eq!(u.chroma_position, [0.5, 1.0]);
            }
        }
        assert_eq!(
            Yuv420Format::chroma_size(BufferSize::new(5, 3).unwrap()),
            BufferSize::new(3, 2).unwrap()
        );
    }
}
