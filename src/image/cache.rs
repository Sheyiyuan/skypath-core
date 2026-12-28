use super::Frame;
use crate::ScreenRect;
use std::{collections::VecDeque, sync::Arc};

struct Saved {
    id: u32,
    display: u32,
    screen: ScreenRect,
    frame: Arc<Frame>,
}

#[derive(Default)]
pub struct FrameCache {
    recent: VecDeque<Saved>,
    kept: Option<Saved>,
    next: u32,
}

impl FrameCache {
    pub fn clear(&mut self) {
        self.recent.clear();
        self.kept = None;
    }

    pub fn remember(
        &mut self,
        display: u32,
        screen: ScreenRect,
        frame: Arc<Frame>,
        keep: Option<u32>,
    ) -> u32 {
        if self.kept.as_ref().map(|s| s.id) != keep {
            self.kept = None
        }
        self.next = self.next.wrapping_add(1).max(1);
        self.recent.push_back(Saved {
            id: self.next,
            display,
            screen,
            frame,
        });
        if self.recent.len() > 2
            && let Some(old) = self.recent.pop_front()
            && Some(old.id) == keep
        {
            self.kept = Some(old);
        }
        self.next
    }

    fn get(&self, id: u32) -> Option<&Saved> {
        self.recent
            .iter()
            .chain(self.kept.iter())
            .find(|s| s.id == id)
    }

    pub fn display(&self, id: u32) -> Option<u32> {
        self.get(id).map(|s| s.display)
    }

    pub fn region_diff(
        &self,
        id: u32,
        now: &Frame,
        x: i32,
        y: i32,
        radius: u32,
        content: bool,
    ) -> f64 {
        let r = radius.min(i32::MAX as u32) as i32;
        self.diff(
            id,
            now,
            ScreenRect {
                x: x.saturating_sub(r),
                y: y.saturating_sub(r),
                width: r as u32 * 2 + 1,
                height: r as u32 * 2 + 1,
            },
            content,
        )
    }

    pub fn rect_diff(&self, id: u32, now: &Frame, rect: ScreenRect) -> f64 {
        self.diff(id, now, rect, false)
    }

    fn diff(&self, id: u32, now: &Frame, rect: ScreenRect, content: bool) -> f64 {
        let Some(saved) = self.get(id) else {
            return -1.;
        };
        let old = &saved.frame;
        let s = saved.screen;
        if (old.width(), old.height()) != (now.width(), now.height()) {
            return -1.;
        }
        let Some(area) = s.intersection(rect) else {
            return -1.;
        };
        let range = |start: u32, length: u32, logical: u32, physical: u32| {
            let a = start as u64 * physical as u64 / logical as u64;
            let b = ((start + length) as u64 * physical as u64).div_ceil(logical as u64);
            a as u32..b as u32
        };
        let xs = range(area.x.abs_diff(s.x), area.width, s.width, old.width());
        let ys = range(area.y.abs_diff(s.y), area.height, s.height, old.height());
        let total = xs.len() * ys.len();
        let mut changed = 0;
        // Estimate the background by the dominant quantized color in the old crop.
        let mut counts = [0u32; 4096];
        let (mut peak, mut bg) = (0, [0; 3]);
        if content {
            for y in ys.clone() {
                for x in xs.clone() {
                    let p = old.rgb(x, y);
                    let bucket = p.into_iter().fold(0, |v, c| v * 16 + usize::from(c >> 4));
                    counts[bucket] += 1;
                    if counts[bucket] > peak {
                        peak = counts[bucket];
                        bg = p
                    }
                }
            }
        }
        let differs =
            |a: [u8; 3], b: [u8; 3]| a.into_iter().zip(b).any(|(x, y)| x.abs_diff(y) > 24);
        let (mut salient, mut gone) = (0, 0);
        for y in ys {
            for x in xs.clone() {
                let a = old.rgb(x, y);
                let b = now.rgb(x, y);
                if differs(a, b) {
                    changed += 1
                }
                if content && differs(a, bg) {
                    salient += 1;
                    if !differs(b, bg) {
                        gone += 1
                    }
                }
            }
        }
        (changed as f64 / total as f64).max(gone as f64 / salient.max(1) as f64)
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

    #[test]
    fn keep_frame_and_diff() {
        let mut cache = FrameCache::default();
        let mut data = [0; 16];
        data[12] = 255;
        let f = Arc::new(Frame::copy(4, 1, Format::Rgba, 16, &data).unwrap());
        let black = Frame::copy(4, 1, Format::Bgra, 16, &[0; 16]).unwrap();
        for _ in 0..4 {
            cache.remember(0, RECT, f.clone(), Some(1));
        }
        assert_eq!(cache.display(1), Some(0));
        assert_eq!(cache.display(2), None);
        assert_eq!(cache.rect_diff(1, &black, RECT), 0.25);
        assert_eq!(cache.rect_diff(2, &black, RECT), -1.);
        assert_eq!(cache.region_diff(3, &black, 0, 5, 0, false), 0.5);
        assert_eq!(cache.region_diff(4, &black, 0, 5, 1, true), 1.);
        assert_eq!(cache.region_diff(4, &f, 0, 5, 1, true), 0.);
        cache.remember(0, RECT, f, None);
        assert_eq!(cache.region_diff(1, &black, 0, 5, 1, true), -1.);
        cache.clear();
        assert_eq!(cache.display(4), None);
    }
}
