use super::Frame;
use crate::{CaptureOutput, CaptureRequest, Error, Result, ScreenRect};
use jpeg_encoder::{ColorType, Encoder};
use std::time::Instant;

impl Frame {
    pub fn encode(
        &self,
        screen: ScreenRect,
        request: CaptureRequest,
        started: Instant,
    ) -> Result<CaptureOutput> {
        if !(1..=100).contains(&request.quality) {
            return Err(Error::Invalid("quality must be in 1..=100".into()));
        }
        let rect = request.crop.unwrap_or(screen);
        let (w, h) = (request.image_width, request.image_height);
        let pixels = self.resample(screen, rect, w, h, false)?;
        let capture_ms = started.elapsed().as_secs_f64() * 1000.;
        let encode = Instant::now();
        let mut jpeg = Vec::new();
        Encoder::new(&mut jpeg, request.quality)
            .encode(&pixels, w as u16, h as u16, ColorType::Rgb)
            .map_err(|e| Error::Unavailable(e.to_string()))?;
        Ok(CaptureOutput {
            rect,
            jpeg,
            frame_id: 0,
            image_width: w,
            image_height: h,
            captured_at_ms: self.timestamp_ms(),
            capture_ms,
            encode_ms: encode.elapsed().as_secs_f64() * 1000.,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Format;

    const RECT: ScreenRect = ScreenRect {
        x: -1,
        y: 5,
        width: 2,
        height: 1,
    };

    fn sample() -> Frame {
        Frame::copy(2, 1, Format::Bgra, 8, &[0, 0, 255, 255, 255, 0, 0, 0]).unwrap()
    }

    #[test]
    fn jpeg() {
        let r = CaptureRequest {
            display: 0,
            image_width: 3,
            image_height: 2,
            quality: 85,
            crop: None,
            keep_frame: None,
        };
        let shot = sample().encode(RECT, r, Instant::now()).unwrap();
        assert!(shot.jpeg.starts_with(&[255, 216]) && shot.jpeg.ends_with(&[255, 217]));
        assert_eq!(shot.rect, RECT);
        assert!(shot.captured_at_ms > 0);
    }

    #[test]
    fn jpeg_rejects_invalid_quality() {
        for q in [0, 101] {
            let r = CaptureRequest {
                display: 0,
                image_width: 2,
                image_height: 1,
                quality: q,
                crop: None,
                keep_frame: None,
            };
            assert!(sample().encode(RECT, r, Instant::now()).is_err());
        }
    }
}
