//! A captured id refers to the original display pixels, never to a decoded JPEG.
mod cache;
#[cfg(feature = "jpeg")]
mod jpeg;

pub use cache::FrameCache;

use crate::{Error, Result, ScreenRect};
use std::{
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

/// 32-bit packed pixel format of a captured frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Bgra,
    Bgrx,
    Rgba,
    Rgbx,
}

/// Alias for [`Format`].
pub type PixelFormat = Format;

/// Owned tightly packed 32-bit pixel buffer captured from a PipeWire video stream.
#[derive(Debug)]
pub struct Frame {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    format: Format,
    timestamp: u64,
    arrived_at: Instant,
}

#[derive(Debug)]
enum RawPixels {
    Shared(Arc<Frame>),
    Owned(Vec<u8>),
}

/// Lossless pixel frame returned by [`crate::DesktopBackend::capture_raw`].
///
/// Fullscreen captures borrow the underlying [`Frame`] via `Arc` without copying pixels;
/// cropped captures own a tightly packed sub-rectangle buffer.
#[derive(Debug)]
pub struct RawFrame {
    rect: ScreenRect,
    width: u32,
    height: u32,
    format: Format,
    timestamp: u64,
    arrived_at: Instant,
    pixels: RawPixels,
}

pub(crate) fn check_size(w: u32, h: u32) -> Result<()> {
    if w == 0 || h == 0 || w > 16384 || h > 16384 || w as u64 * h as u64 > 64 * 1024 * 1024 {
        return Err(Error::Invalid("invalid image dimensions".into()));
    }
    Ok(())
}

// The final row need not have trailing padding. A zero stride denotes tightly
// packed pixels, and a negative stride describes a bottom-up image.
pub(crate) fn frame_layout(
    width: u32,
    height: u32,
    stride: i32,
    len: usize,
) -> Result<(usize, usize)> {
    check_size(width, height)?;
    let row = width as usize * 4;
    let pitch = if stride == 0 {
        row
    } else {
        stride.unsigned_abs() as usize
    };
    let required = (height as usize - 1)
        .checked_mul(pitch)
        .and_then(|last| last.checked_add(row));
    if pitch < row || required.is_none_or(|n| n > len) {
        return Err(Error::Invalid("truncated frame or short stride".into()));
    }
    Ok((row, pitch))
}

impl Frame {
    /// Copy just the pixels while the PipeWire buffer is dequeued.
    pub fn copy(width: u32, height: u32, format: Format, stride: i32, data: &[u8]) -> Result<Self> {
        let mut frame = Self::empty();
        frame.overwrite(width, height, format, stride, data, SystemTime::now())?;
        Ok(frame)
    }

    pub(crate) fn empty() -> Self {
        Self {
            width: 0,
            height: 0,
            pixels: Vec::new(),
            format: Format::Bgra,
            timestamp: 0,
            arrived_at: Instant::now(),
        }
    }

    pub(crate) fn overwrite(
        &mut self,
        width: u32,
        height: u32,
        format: Format,
        stride: i32,
        data: &[u8],
        arrived: SystemTime,
    ) -> Result<()> {
        let (row, pitch) = frame_layout(width, height, stride, data.len())?;
        let h = height as usize;
        let pixels = &mut self.pixels;
        pixels.clear();
        pixels.reserve(row * h);
        if pitch == row && stride >= 0 {
            pixels.extend_from_slice(&data[..row * h]);
        } else {
            for y in 0..h {
                let pos = if stride < 0 { h - 1 - y } else { y } * pitch;
                pixels.extend_from_slice(&data[pos..pos + row]);
            }
        }
        self.width = width;
        self.height = height;
        self.format = format;
        self.timestamp = arrived
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        self.arrived_at = Instant::now();
        Ok(())
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn format(&self) -> Format {
        self.format
    }

    pub fn stride(&self) -> usize {
        self.width as usize * 4
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn timestamp_ms(&self) -> u64 {
        self.timestamp
    }

    pub fn arrived_at(&self) -> Instant {
        self.arrived_at
    }

    pub fn to_raw(
        self: &Arc<Self>,
        screen: ScreenRect,
        crop: Option<ScreenRect>,
    ) -> Result<RawFrame> {
        check_size(self.width, self.height)?;
        if screen.width == 0 || screen.height == 0 {
            return Err(Error::Invalid("invalid screen dimensions".into()));
        }
        let Some(crop) = crop.filter(|&c| c != screen) else {
            return Ok(RawFrame {
                rect: screen,
                width: self.width,
                height: self.height,
                format: self.format,
                timestamp: self.timestamp,
                arrived_at: self.arrived_at,
                pixels: RawPixels::Shared(Arc::clone(self)),
            });
        };
        if screen.intersection(crop) != Some(crop) {
            return Err(Error::Invalid("crop outside display".into()));
        }
        let map_axis =
            |offset: u32, span: u32, logical: u32, physical: u32| -> Result<(u32, u32)> {
                let max_idx = physical.saturating_sub(1) as u64;
                let start =
                    ((offset as u64 * physical as u64) / logical as u64).min(max_idx) as u32;
                let end = ((offset as u64 + span as u64) * physical as u64)
                    .div_ceil(logical as u64)
                    .clamp(start as u64 + 1, physical as u64) as u32;
                if start >= end || end > physical {
                    return Err(Error::Invalid("empty crop region".into()));
                }
                Ok((start, end))
            };
        let (x0, x1) = map_axis(
            crop.x.abs_diff(screen.x),
            crop.width,
            screen.width,
            self.width,
        )?;
        let (y0, y1) = map_axis(
            crop.y.abs_diff(screen.y),
            crop.height,
            screen.height,
            self.height,
        )?;
        let cw = x1 - x0;
        let ch = y1 - y0;
        let src_stride = self.stride();
        let dst_stride = cw as usize * 4;
        let x_byte = x0 as usize * 4;
        let mut out = Vec::with_capacity(dst_stride * ch as usize);
        for y in y0 as usize..y1 as usize {
            let row_start = y * src_stride + x_byte;
            out.extend_from_slice(&self.pixels[row_start..row_start + dst_stride]);
        }
        Ok(RawFrame {
            rect: crop,
            width: cw,
            height: ch,
            format: self.format,
            timestamp: self.timestamp,
            arrived_at: self.arrived_at,
            pixels: RawPixels::Owned(out),
        })
    }

    pub(crate) fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * self.width + x) * 4) as usize;
        let p = &self.pixels[i..i + 3];
        match self.format {
            Format::Bgra | Format::Bgrx => [p[2], p[1], p[0]],
            Format::Rgba | Format::Rgbx => [p[0], p[1], p[2]],
        }
    }

    pub(crate) fn resample(
        &self,
        screen: ScreenRect,
        crop: ScreenRect,
        w: u32,
        h: u32,
        gray: bool,
    ) -> Result<Vec<u8>> {
        check_size(w, h)?;
        if screen.intersection(crop) != Some(crop) {
            return Err(Error::Invalid("crop outside display".into()));
        }
        // Map output pixel centers through the logical desktop into the stream.
        let axis = |offset: u32, span: u32, logical: u32, physical: u32, n: u32| {
            let scale = physical as f64 / logical as f64;
            (0..n)
                .map(|i| {
                    let p = ((offset as f64 + (i as f64 + 0.5) * span as f64 / n as f64) * scale
                        - 0.5)
                        .clamp(0., (physical - 1) as f64);
                    (
                        p as u32,
                        (p as u32 + 1).min(physical - 1),
                        (p.fract() * 256.) as u32,
                    )
                })
                .collect::<Vec<_>>()
        };
        let xs = axis(
            crop.x.abs_diff(screen.x),
            crop.width,
            screen.width,
            self.width,
            w,
        );
        let ys = axis(
            crop.y.abs_diff(screen.y),
            crop.height,
            screen.height,
            self.height,
            h,
        );
        let mut out = Vec::with_capacity((w * h) as usize * if gray { 1 } else { 3 });
        for (y, y1, v) in ys {
            for &(x, x1, u) in &xs {
                let (a, b, c, d) = (
                    self.rgb(x, y),
                    self.rgb(x1, y),
                    self.rgb(x, y1),
                    self.rgb(x1, y1),
                );
                let channel = |k: usize| {
                    let top = a[k] as u32 * (256 - u) + b[k] as u32 * u;
                    let bottom = c[k] as u32 * (256 - u) + d[k] as u32 * u;
                    ((top * (256 - v) + bottom * v + 32768) >> 16) as u8
                };
                let rgb = [channel(0), channel(1), channel(2)];
                if gray {
                    out.push(
                        ((77 * rgb[0] as u32 + 150 * rgb[1] as u32 + 29 * rgb[2] as u32) >> 8)
                            as u8,
                    )
                } else {
                    out.extend_from_slice(&rgb)
                }
            }
        }
        Ok(out)
    }

    pub fn thumbnail(&self, w: u32, h: u32) -> Result<Vec<u8>> {
        let rect = ScreenRect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        };
        self.resample(rect, rect, w, h, true)
    }
}

impl RawFrame {
    pub fn rect(&self) -> ScreenRect {
        self.rect
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn stride(&self) -> usize {
        self.width as usize * 4
    }

    pub fn format(&self) -> Format {
        self.format
    }

    pub fn pixels(&self) -> &[u8] {
        match &self.pixels {
            RawPixels::Shared(frame) => frame.pixels(),
            RawPixels::Owned(bytes) => bytes,
        }
    }

    pub fn timestamp_ms(&self) -> u64 {
        self.timestamp
    }

    pub fn arrived_at(&self) -> Instant {
        self.arrived_at
    }

    pub fn is_zero_copy(&self) -> bool {
        matches!(self.pixels, RawPixels::Shared(_))
    }

    pub fn to_rgba(&self) -> Vec<u8> {
        let src = self.pixels();
        match self.format {
            Format::Rgba => src.to_vec(),
            Format::Rgbx => {
                let mut out = Vec::with_capacity(src.len());
                for &[r, g, b, _] in src.as_chunks::<4>().0 {
                    out.extend_from_slice(&[r, g, b, 255]);
                }
                out
            }
            Format::Bgra => {
                let mut out = Vec::with_capacity(src.len());
                for &[b, g, r, a] in src.as_chunks::<4>().0 {
                    out.extend_from_slice(&[r, g, b, a]);
                }
                out
            }
            Format::Bgrx => {
                let mut out = Vec::with_capacity(src.len());
                for &[b, g, r, _] in src.as_chunks::<4>().0 {
                    out.extend_from_slice(&[r, g, b, 255]);
                }
                out
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const RECT: ScreenRect = ScreenRect {
        x: -1,
        y: 5,
        width: 2,
        height: 1,
    };

    fn sample() -> Frame {
        Frame::copy(2, 1, Format::Bgra, 8, &[0, 0, 255, 255, 255, 0, 0, 0]).unwrap()
    }

    fn grid_frame(w: u32, h: u32, format: Format) -> Arc<Frame> {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&[x as u8, y as u8, (x + y) as u8, 200]);
            }
        }
        let mut frame = Frame::empty();
        frame
            .overwrite(
                w,
                h,
                format,
                (w * 4) as i32,
                &data,
                UNIX_EPOCH + Duration::from_millis(1_700_000_000_123),
            )
            .unwrap();
        Arc::new(frame)
    }

    #[test]
    fn stride_rgb_gray_crop_and_scale() {
        let f = sample();
        assert_eq!(f.width(), 2);
        assert_eq!(f.height(), 1);
        assert_eq!(f.format(), Format::Bgra);
        assert_eq!(f.stride(), 8);
        assert_eq!(f.pixels(), &[0, 0, 255, 255, 255, 0, 0, 0]);
        assert!(f.timestamp_ms() > 0);
        let _ = f.arrived_at();

        assert_eq!(f.resample(RECT, RECT, 1, 1, false).unwrap(), [128, 0, 128]);
        assert_eq!(
            f.resample(RECT, ScreenRect { width: 1, ..RECT }, 1, 1, false)
                .unwrap(),
            [255, 0, 0]
        );
        assert_eq!(f.thumbnail(96, 54).unwrap().len(), 5184);
        let p = [1, 2, 3, 4, 0, 0, 0, 0, 5, 6, 7, 8];
        for (fmt, stride, expect) in [(Format::Bgrx, 8, [7, 6, 5]), (Format::Rgba, -8, [1, 2, 3])] {
            let f = Frame::copy(1, 2, fmt, stride, &p).unwrap();
            assert_eq!(f.rgb(0, 1), expect);
        }
        assert!(Frame::copy(1, 2, Format::Bgra, 8, &p[..11]).is_err());
        assert!(f.thumbnail(0, 2).is_err());
    }

    #[test]
    fn to_raw_fullscreen_zero_copy() {
        let frame = grid_frame(4, 2, Format::Bgra);
        let screen = ScreenRect {
            x: -100,
            y: 50,
            width: 2,
            height: 1,
        };
        for crop in [None, Some(screen)] {
            let raw = frame.to_raw(screen, crop).unwrap();
            assert!(raw.is_zero_copy());
            assert_eq!(raw.rect(), screen);
            assert_eq!(raw.width(), 4);
            assert_eq!(raw.height(), 2);
            assert_eq!(raw.stride(), 16);
            assert_eq!(raw.format(), Format::Bgra);
            assert_eq!(raw.timestamp_ms(), 1_700_000_000_123);
            assert_eq!(raw.arrived_at(), frame.arrived_at());
            assert_eq!(raw.pixels().as_ptr(), frame.pixels().as_ptr());
            assert_eq!(raw.pixels(), frame.pixels());
        }
    }

    #[test]
    fn to_raw_crop_integer_and_negative_origin() {
        // 2x scaling on a display with negative origin: logical 4x3 -> physical 8x6.
        let frame = grid_frame(8, 6, Format::Rgba);
        let screen = ScreenRect {
            x: -1920,
            y: -1080,
            width: 4,
            height: 3,
        };
        let crop = ScreenRect {
            x: -1919,
            y: -1079,
            width: 2,
            height: 1,
        };
        let raw = frame.to_raw(screen, Some(crop)).unwrap();
        assert!(!raw.is_zero_copy());
        assert_eq!(raw.rect(), crop);
        assert_eq!(raw.width(), 4);
        assert_eq!(raw.height(), 2);
        assert_eq!(raw.stride(), 16);
        assert_eq!(raw.format(), Format::Rgba);
        assert_eq!(raw.timestamp_ms(), 1_700_000_000_123);
        assert_eq!(raw.arrived_at(), frame.arrived_at());

        // Expect physical x in [2, 6), y in [2, 4).
        let mut expected = Vec::new();
        for y in 2..4u8 {
            for x in 2..6u8 {
                expected.extend_from_slice(&[x, y, x + y, 200]);
            }
        }
        assert_eq!(raw.pixels(), expected.as_slice());
    }

    #[test]
    fn to_raw_crop_fractional_scale() {
        // 1.5x fractional scaling: logical 4x2 -> physical 6x3.
        let frame = grid_frame(6, 3, Format::Bgrx);
        let screen = ScreenRect {
            x: 10,
            y: 20,
            width: 4,
            height: 2,
        };
        // offset_x = 1, span_x = 1 -> floor(1.5)=1 .. ceil(3.0)=3 (2 px)
        // offset_y = 0, span_y = 1 -> floor(0.0)=0 .. ceil(1.5)=2 (2 px)
        let crop = ScreenRect {
            x: 11,
            y: 20,
            width: 1,
            height: 1,
        };
        let raw = frame.to_raw(screen, Some(crop)).unwrap();
        assert!(!raw.is_zero_copy());
        assert_eq!(raw.rect(), crop);
        assert_eq!(raw.width(), 2);
        assert_eq!(raw.height(), 2);
        assert_eq!(raw.stride(), 8);

        let mut expected = Vec::new();
        for y in 0..2u8 {
            for x in 1..3u8 {
                expected.extend_from_slice(&[x, y, x + y, 200]);
            }
        }
        assert_eq!(raw.pixels(), expected.as_slice());
    }

    #[test]
    fn to_raw_rejects_out_of_bounds_and_empty_crop() {
        let frame = grid_frame(4, 4, Format::Bgra);
        let screen = ScreenRect {
            x: -10,
            y: 20,
            width: 4,
            height: 4,
        };
        let outside_left = ScreenRect {
            x: -11,
            y: 20,
            width: 2,
            height: 2,
        };
        let outside_right = ScreenRect {
            x: -8,
            y: 20,
            width: 3,
            height: 2,
        };
        let zero_size = ScreenRect {
            x: -10,
            y: 20,
            width: 0,
            height: 2,
        };
        for bad in [outside_left, outside_right, zero_size] {
            assert!(frame.to_raw(screen, Some(bad)).is_err());
        }
        let empty = Arc::new(Frame::empty());
        assert!(empty.to_raw(screen, None).is_err());
    }

    #[test]
    fn raw_frame_to_rgba_all_formats() {
        let screen = ScreenRect {
            x: 0,
            y: 0,
            width: 2,
            height: 1,
        };
        let input = [10, 20, 30, 40, 50, 60, 70, 0];
        let cases: [(PixelFormat, [u8; 8]); 4] = [
            (Format::Bgra, [30, 20, 10, 40, 70, 60, 50, 0]),
            (Format::Bgrx, [30, 20, 10, 255, 70, 60, 50, 255]),
            (Format::Rgba, [10, 20, 30, 40, 50, 60, 70, 0]),
            (Format::Rgbx, [10, 20, 30, 255, 50, 60, 70, 255]),
        ];
        for (fmt, expect) in cases {
            let frame = Arc::new(Frame::copy(2, 1, fmt, 8, &input).unwrap());
            let raw = frame.to_raw(screen, None).unwrap();
            assert_eq!(raw.to_rgba(), expect);
        }
    }
}
