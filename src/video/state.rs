//! Per-output timing and pixel storage. No PipeWire or portal handles.
use crate::{Result, image::Frame};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq)]
pub(super) enum Action {
    Pause,
    Resume,
    Copy,
    Reuse,
    Wait,
}

pub(super) struct Schedule {
    idle: Duration,
    last_read: Instant,
    copied: Option<Instant>,
    initialized: bool,
    pub active: bool,
}

impl Schedule {
    pub fn new(now: Instant, idle: Duration) -> Self {
        Self {
            idle,
            last_read: now,
            copied: None,
            initialized: false,
            active: true,
        }
    }

    pub fn invalidate(&mut self) {
        self.copied = None;
    }

    pub fn published(&mut self, now: Instant) {
        if !self.initialized {
            self.initialized = true;
            self.last_read = now;
        }
        self.copied = Some(now);
    }

    pub fn next_copy_wait(&self, now: Instant, interval: Duration) -> Option<Duration> {
        if !self.active {
            return None;
        }
        let due = self.copied? + interval;
        Some(due.saturating_duration_since(now))
    }

    #[cfg(any(not(feature = "stream"), test))]
    pub fn tick(
        &mut self,
        now: Instant,
        requested: bool,
        pending: bool,
        interval: Duration,
    ) -> Action {
        self.tick_with_stream(now, requested, pending, interval, false, Duration::ZERO)
    }

    pub fn tick_with_stream(
        &mut self,
        now: Instant,
        requested: bool,
        pending: bool,
        interval: Duration,
        streaming: bool,
        stream_interval: Duration,
    ) -> Action {
        if requested || streaming {
            self.last_read = now;
        }
        if !self.active {
            if requested || streaming {
                self.active = true;
                self.invalidate();
                return Action::Resume;
            }
            return Action::Wait;
        }
        if !requested
            && !streaming
            && self.initialized
            && !self.idle.is_zero()
            && now.duration_since(self.last_read) >= self.idle
        {
            self.active = false;
            return Action::Pause;
        }
        let copy_interval = if streaming {
            interval.min(stream_interval)
        } else {
            interval
        };
        if pending
            && (requested
                || self
                    .copied
                    .is_none_or(|at| now.duration_since(at) >= copy_interval))
        {
            return Action::Copy;
        }
        if requested && self.copied.is_some() {
            return Action::Reuse;
        }
        Action::Wait
    }
}

const DEFAULT_POOL_CAPACITY: usize = 5;

// One writer, the last readable frame and snapshots pinned by FrameCache or stream consumers.
// No recycling while an encoder, diff, thumbnail or stream reader holds an Arc.
pub(super) struct Pool {
    frames: Vec<Arc<Frame>>,
    latest: Option<usize>,
    max_frames: usize,
}

impl Default for Pool {
    fn default() -> Self {
        Self::new(DEFAULT_POOL_CAPACITY)
    }
}

impl Pool {
    pub fn new(max_frames: usize) -> Self {
        Self {
            frames: Vec::new(),
            latest: None,
            max_frames: max_frames.max(1),
        }
    }

    pub fn latest(&self) -> Option<Arc<Frame>> {
        self.latest.map(|i| self.frames[i].clone())
    }

    /// Try to write a new frame into an unpinned slot.
    /// Returns `Ok(false)` when every slot up to `max_frames` is still pinned by external readers.
    pub fn try_publish(&mut self, fill: impl FnOnce(&mut Frame) -> Result<()>) -> Result<bool> {
        let index = if let Some(i) = self
            .frames
            .iter()
            .enumerate()
            .position(|(i, f)| Some(i) != self.latest && Arc::strong_count(f) == 1)
        {
            i
        } else if self.frames.len() < self.max_frames {
            self.frames.push(Arc::new(Frame::empty()));
            self.frames.len() - 1
        } else if let Some(latest) = self.latest
            && Arc::strong_count(&self.frames[latest]) == 1
        {
            latest
        } else {
            return Ok(false);
        };
        let Some(frame) = Arc::get_mut(&mut self.frames[index]) else {
            return Ok(false);
        };
        fill(frame)?;
        self.latest = Some(index);
        Ok(true)
    }

    #[cfg(test)]
    pub fn publish(&mut self, fill: impl FnOnce(&mut Frame) -> Result<()>) -> Result<()> {
        if self.try_publish(fill)? {
            Ok(())
        } else if self.latest.is_none() {
            Err(crate::Error::Unavailable("no writable frame".into()))
        } else {
            Err(crate::Error::Unavailable("frame still in use".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ScreenRect,
        image::{Format, FrameCache},
    };
    use std::time::SystemTime;

    #[test]
    fn throttle_static_and_resume_barrier() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut schedule = Schedule::new(start, Duration::from_secs(5));
        let gap = Duration::from_secs(1);
        assert_eq!(schedule.tick(start, false, true, gap), Action::Copy);
        schedule.published(start);
        assert_eq!(schedule.tick(at(10), false, true, gap), Action::Wait);
        assert_eq!(schedule.tick(at(50), true, true, gap), Action::Copy);
        schedule.published(at(50));
        assert_eq!(schedule.tick(at(100), true, false, gap), Action::Reuse);
        assert_eq!(schedule.tick(at(1050), false, true, gap), Action::Copy);
        schedule.published(at(1050));
        assert_eq!(schedule.tick(at(5099), false, false, gap), Action::Wait);
        assert_eq!(schedule.tick(at(5100), false, true, gap), Action::Pause);
        assert_eq!(schedule.tick(at(9000), false, true, gap), Action::Wait);
        assert_eq!(schedule.tick(at(9100), true, false, gap), Action::Resume);
        assert_eq!(schedule.tick(at(9200), true, false, gap), Action::Wait);
        assert_eq!(schedule.tick(at(9210), true, true, gap), Action::Copy);
        // A timed-out reader must neither expose the stale image nor leave an
        // unresponsive source active forever.
        assert_eq!(schedule.tick(at(15_000), false, false, gap), Action::Pause);
        assert_eq!(schedule.tick(at(16_000), true, false, gap), Action::Resume);
        assert_eq!(schedule.tick(at(16_020), true, false, gap), Action::Wait);
    }

    #[test]
    fn zero_idle_disables_pause() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut schedule = Schedule::new(start, Duration::ZERO);
        let gap = Duration::from_secs(1);
        assert_eq!(schedule.tick(start, false, true, gap), Action::Copy);
        schedule.published(start);
        assert_eq!(schedule.tick(at(60_000), false, false, gap), Action::Wait);
        assert!(schedule.active);
        assert_eq!(schedule.tick(at(60_001), false, true, gap), Action::Copy);
        assert!(schedule.active);
    }

    #[test]
    fn streaming_resumes_blocks_pause_and_resumes_idle_after_unsubscribe() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut schedule = Schedule::new(start, Duration::from_secs(5));
        let gap = Duration::from_secs(1);
        let stream_gap = Duration::from_millis(50);

        // Initialize and let the stream pause due to idleness.
        assert_eq!(schedule.tick(start, false, true, gap), Action::Copy);
        schedule.published(start);
        assert_eq!(schedule.tick(at(5_000), false, false, gap), Action::Pause);
        assert!(!schedule.active);

        // Subscriber joins: immediately resumes and invalidates previous frame.
        assert_eq!(
            schedule.tick_with_stream(at(10_000), false, false, gap, true, stream_gap),
            Action::Resume
        );
        assert!(schedule.active);

        // While streaming, never pauses even well beyond idle timeout without frames.
        assert_eq!(
            schedule.tick_with_stream(at(25_000), false, false, gap, true, stream_gap),
            Action::Wait
        );
        assert!(schedule.active);

        // First pending frame after resume copies immediately.
        assert_eq!(
            schedule.tick_with_stream(at(25_010), false, true, gap, true, stream_gap),
            Action::Copy
        );
        schedule.published(at(25_010));

        // Respects stream_interval (50ms) rather than the 1s idle buffer gap.
        assert_eq!(
            schedule.tick_with_stream(at(25_040), false, true, gap, true, stream_gap),
            Action::Wait
        );
        assert_eq!(
            schedule.tick_with_stream(at(25_060), false, true, gap, true, stream_gap),
            Action::Copy
        );
        schedule.published(at(25_060));

        // Uncapped streaming (Duration::ZERO) copies every pending frame immediately.
        assert_eq!(
            schedule.tick_with_stream(at(25_061), false, true, gap, true, Duration::ZERO),
            Action::Copy
        );
        schedule.published(at(25_061));

        // Last subscriber drops: idle countdown resumes from last streaming time (25_061).
        assert_eq!(
            schedule.tick_with_stream(at(30_060), false, false, gap, false, Duration::ZERO),
            Action::Wait
        );
        assert_eq!(
            schedule.tick_with_stream(at(30_061), false, false, gap, false, Duration::ZERO),
            Action::Pause
        );
        assert!(!schedule.active);
    }

    #[test]
    fn double_buffer_and_pinned_history() {
        let mut pool = Pool::default();
        let publish = |p: &mut Pool, b| {
            p.publish(|f| f.overwrite(1, 1, Format::Bgra, 4, &[b; 4], SystemTime::now()))
                .unwrap()
        };
        for b in 0..40 {
            publish(&mut pool, b);
        }
        assert_eq!(pool.frames.len(), 2);
        let mut cache = FrameCache::default();
        let rect = ScreenRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        for i in 0..40 {
            publish(&mut pool, i * 4);
            cache.remember(0, rect, pool.latest().unwrap(), Some(1));
            publish(&mut pool, 255);
        }
        assert!(pool.frames.len() <= 5);
        let now = pool.latest().unwrap();
        assert_eq!(cache.rect_diff(1, &now, rect), 1.);
        assert_eq!(cache.rect_diff(38, &now, rect), -1.);
        assert_eq!(cache.region_diff(39, &now, 0, 0, 0, false), 1.);
        assert_eq!(cache.rect_diff(40, &now, rect), 1.);
    }

    #[test]
    fn try_publish_gracefully_skips_when_all_slots_pinned() {
        let mut pool = Pool::new(3);
        let mut pinned = Vec::new();
        for b in 0..3u8 {
            let published = pool
                .try_publish(|f| f.overwrite(1, 1, Format::Bgra, 4, &[b; 4], SystemTime::now()))
                .unwrap();
            assert!(published);
            pinned.push(pool.latest().unwrap());
        }
        assert_eq!(pool.frames.len(), 3);

        // All 3 slots are pinned externally: try_publish must return Ok(false) without error.
        let skipped = pool
            .try_publish(|f| f.overwrite(1, 1, Format::Bgra, 4, &[99; 4], SystemTime::now()))
            .unwrap();
        assert!(!skipped);
        assert_eq!(pool.frames.len(), 3);

        // Releasing one pinned frame immediately allows writing again.
        pinned.remove(0);
        let resumed = pool
            .try_publish(|f| f.overwrite(1, 1, Format::Bgra, 4, &[100; 4], SystemTime::now()))
            .unwrap();
        assert!(resumed);
        assert_eq!(pool.frames.len(), 3);
    }
}
