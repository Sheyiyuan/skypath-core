//! Bounded drop-oldest frame subscription queue for continuous video streaming.
//! Pure Rust with zero PipeWire dependencies.
use crate::{ScreenRect, image::Frame};
use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

const MIN_FPS: u32 = 1;
const MAX_FPS: u32 = 240;
const MIN_QUEUE_CAPACITY: usize = 1;
const MAX_QUEUE_CAPACITY: usize = 64;
const DEFAULT_QUEUE_CAPACITY: usize = 4;

type DropCallback = Box<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameStreamOptions {
    pub max_fps: Option<u32>,
    pub queue_capacity: usize,
}

impl Default for FrameStreamOptions {
    fn default() -> Self {
        Self {
            max_fps: None,
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
        }
    }
}

impl FrameStreamOptions {
    fn normalized_capacity(self) -> usize {
        self.queue_capacity
            .clamp(MIN_QUEUE_CAPACITY, MAX_QUEUE_CAPACITY)
    }

    fn min_interval(self) -> Option<Duration> {
        self.max_fps.map(|fps| {
            let clamped = fps.clamp(MIN_FPS, MAX_FPS);
            Duration::from_nanos(1_000_000_000 / u64::from(clamped))
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamStats {
    pub received: u64,
    pub dropped: u64,
}

#[derive(Debug, Clone)]
pub struct StreamFrame {
    pub display: u32,
    pub screen: ScreenRect,
    pub frame: Arc<Frame>,
    pub seq: u64,
    pub dropped_before: u64,
    pub arrived_at: Instant,
    pub captured_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamRecvError {
    Timeout,
    Closed,
}

impl fmt::Display for StreamRecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("frame stream receive timed out"),
            Self::Closed => f.write_str("frame stream closed"),
        }
    }
}

impl std::error::Error for StreamRecvError {}

struct QueueState {
    queue: VecDeque<StreamFrame>,
    capacity: usize,
    closed: bool,
    stats: StreamStats,
    next_seq: u64,
    pending_dropped: u64,
    last_sent: Option<Instant>,
}

impl QueueState {
    fn new(capacity: usize) -> Self {
        Self {
            queue: VecDeque::with_capacity(capacity),
            capacity,
            closed: false,
            stats: StreamStats::default(),
            next_seq: 0,
            pending_dropped: 0,
            last_sent: None,
        }
    }

    fn pop_frame(&mut self) -> Option<StreamFrame> {
        let frame = self.queue.pop_front()?;
        self.stats.received += 1;
        Some(frame)
    }
}

struct SubscriptionInner {
    state: Mutex<QueueState>,
    condvar: Condvar,
    display: u32,
    screen: ScreenRect,
    min_interval: Option<Duration>,
}

/// Consumer handle for a continuous frame stream.
/// Dropping the subscription automatically marks it closed and wakes the producer.
pub struct FrameSubscription {
    inner: Arc<SubscriptionInner>,
    on_drop: Option<DropCallback>,
}

impl fmt::Debug for FrameSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameSubscription")
            .field("display", &self.inner.display)
            .field("screen", &self.inner.screen)
            .field("min_interval", &self.inner.min_interval)
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl FrameSubscription {
    pub fn recv(&self) -> Option<StreamFrame> {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(frame) = state.pop_frame() {
                return Some(frame);
            }
            if state.closed {
                return None;
            }
            state = self
                .inner
                .condvar
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> std::result::Result<StreamFrame, StreamRecvError> {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(frame) = state.pop_frame() {
            return Ok(frame);
        }
        if state.closed {
            return Err(StreamRecvError::Closed);
        }
        if timeout.is_zero() {
            return Err(StreamRecvError::Timeout);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(StreamRecvError::Timeout);
            }
            let (guard, wait_res) = self
                .inner
                .condvar
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
            if let Some(frame) = state.pop_frame() {
                return Ok(frame);
            }
            if state.closed {
                return Err(StreamRecvError::Closed);
            }
            if wait_res.timed_out() {
                return Err(StreamRecvError::Timeout);
            }
        }
    }

    pub fn try_recv(&self) -> Option<StreamFrame> {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.pop_frame()
    }

    pub fn stats(&self) -> StreamStats {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stats
    }

    pub fn is_closed(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
    }
}

impl Drop for FrameSubscription {
    fn drop(&mut self) {
        {
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            // Release pinned frames immediately so the producer pool can recycle them.
            state.queue.clear();
            self.inner.condvar.notify_all();
        }
        if let Some(cb) = self.on_drop.take() {
            cb();
        }
    }
}

struct StreamSender {
    inner: Arc<SubscriptionInner>,
}

impl StreamSender {
    fn is_closed(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
    }

    fn min_interval(&self) -> Option<Duration> {
        self.inner.min_interval
    }

    fn push(&self, frame: Arc<Frame>, arrived_at: Instant, captured_at_ms: u64) -> bool {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return false;
        }
        if let Some(min_interval) = self.inner.min_interval
            && let Some(last) = state.last_sent
            && arrived_at.saturating_duration_since(last) < min_interval
        {
            // Rate-limited skip is intentional throttling, not backpressure loss.
            return true;
        }
        state.last_sent = Some(arrived_at);
        if state.queue.len() >= state.capacity
            && let Some(evicted) = state.queue.pop_front()
        {
            state.stats.dropped += 1;
            let carry = 1 + evicted.dropped_before;
            if let Some(front) = state.queue.front_mut() {
                front.dropped_before += carry;
            } else {
                state.pending_dropped += carry;
            }
        }
        state.next_seq += 1;
        let seq = state.next_seq;
        let dropped_before = std::mem::take(&mut state.pending_dropped);
        state.queue.push_back(StreamFrame {
            display: self.inner.display,
            screen: self.inner.screen,
            frame,
            seq,
            dropped_before,
            arrived_at,
            captured_at_ms,
        });
        drop(state);
        self.inner.condvar.notify_one();
        true
    }

    fn record_pool_drop(&self) -> bool {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return false;
        }
        state.stats.dropped += 1;
        state.pending_dropped += 1;
        true
    }

    fn close(&self) {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        drop(state);
        self.inner.condvar.notify_all();
    }
}

#[derive(Default)]
pub(super) struct SubscriberRegistry {
    senders: Vec<StreamSender>,
}

impl SubscriberRegistry {
    pub(super) fn subscribe(
        &mut self,
        display: u32,
        screen: ScreenRect,
        opts: FrameStreamOptions,
        on_drop: Option<DropCallback>,
    ) -> FrameSubscription {
        self.prune();
        let inner = Arc::new(SubscriptionInner {
            state: Mutex::new(QueueState::new(opts.normalized_capacity())),
            condvar: Condvar::new(),
            display,
            screen,
            min_interval: opts.min_interval(),
        });
        self.senders.push(StreamSender {
            inner: Arc::clone(&inner),
        });
        FrameSubscription { inner, on_drop }
    }

    pub(super) fn prune(&mut self) {
        self.senders.retain(|s| !s.is_closed());
    }

    pub(super) fn push_frame(
        &mut self,
        frame: Arc<Frame>,
        arrived_at: Instant,
        captured_at_ms: u64,
    ) {
        self.senders
            .retain(|s| s.push(Arc::clone(&frame), arrived_at, captured_at_ms));
    }

    pub(super) fn record_pool_drop(&mut self) {
        self.senders.retain(StreamSender::record_pool_drop);
    }

    pub(super) fn close_all(&mut self) {
        for sender in self.senders.drain(..) {
            sender.close();
        }
    }

    pub(super) fn is_active(&self) -> bool {
        self.senders.iter().any(|s| !s.is_closed())
    }

    pub(super) fn min_interval(&self) -> Option<Duration> {
        let mut min: Option<Duration> = None;
        for sender in &self.senders {
            if sender.is_closed() {
                continue;
            }
            let Some(interval) = sender.min_interval() else {
                return Some(Duration::ZERO);
            };
            min = Some(match min {
                Some(current) => current.min(interval),
                None => interval,
            });
        }
        min
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Format;
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        thread,
    };

    fn test_frame(marker: u8) -> Arc<Frame> {
        Arc::new(Frame::copy(1, 1, Format::Bgra, 4, &[marker; 4]).unwrap())
    }

    fn test_screen() -> ScreenRect {
        ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }
    }

    #[test]
    fn drop_oldest_evicts_head_and_tracks_dropped_before() {
        let mut reg = SubscriberRegistry::default();
        let sub = reg.subscribe(
            0,
            test_screen(),
            FrameStreamOptions {
                max_fps: None,
                queue_capacity: 2,
            },
            None,
        );
        let t0 = Instant::now();
        for i in 1..=5u64 {
            reg.push_frame(
                test_frame(i as u8),
                t0 + Duration::from_millis(i * 10),
                1000 + i,
            );
        }
        assert_eq!(
            sub.stats(),
            StreamStats {
                received: 0,
                dropped: 3,
            }
        );
        let f4 = sub.try_recv().unwrap();
        assert_eq!(f4.seq, 4);
        assert_eq!(f4.dropped_before, 3);
        assert_eq!(f4.captured_at_ms, 1004);
        assert_eq!(f4.arrived_at, t0 + Duration::from_millis(40));
        assert_eq!(f4.frame.width(), 1);
        assert_eq!(f4.display, 0);
        assert_eq!(f4.screen, test_screen());

        let f5 = sub.try_recv().unwrap();
        assert_eq!(f5.seq, 5);
        assert_eq!(f5.dropped_before, 0);
        assert_eq!(f5.captured_at_ms, 1005);
        assert!(sub.try_recv().is_none());
        assert_eq!(
            sub.stats(),
            StreamStats {
                received: 2,
                dropped: 3,
            }
        );
    }

    #[test]
    fn capacity_one_and_pool_drops_accumulate_accurately() {
        let mut reg = SubscriberRegistry::default();
        // queue_capacity 0 clamps to 1.
        let sub = reg.subscribe(
            1,
            test_screen(),
            FrameStreamOptions {
                max_fps: None,
                queue_capacity: 0,
            },
            None,
        );
        let t0 = Instant::now();
        reg.push_frame(test_frame(1), t0, 10);
        reg.record_pool_drop();
        reg.record_pool_drop();
        reg.push_frame(test_frame(2), t0 + Duration::from_millis(10), 20);
        reg.push_frame(test_frame(3), t0 + Duration::from_millis(20), 30);

        let latest = sub.try_recv().unwrap();
        assert_eq!(latest.seq, 3);
        // Frame 1 evicted + 2 pool drops + frame 2 evicted = 4 drops before frame 3.
        assert_eq!(latest.dropped_before, 4);
        assert_eq!(
            sub.stats(),
            StreamStats {
                received: 1,
                dropped: 4,
            }
        );
    }

    #[test]
    fn multi_subscriber_independent_max_fps_throttling() {
        let mut reg = SubscriberRegistry::default();
        let fast = reg.subscribe(
            0,
            test_screen(),
            FrameStreamOptions {
                max_fps: Some(20), // 50ms interval
                queue_capacity: 16,
            },
            None,
        );
        let slow = reg.subscribe(
            0,
            test_screen(),
            FrameStreamOptions {
                max_fps: Some(5), // 200ms interval
                queue_capacity: 16,
            },
            None,
        );
        assert_eq!(reg.min_interval(), Some(Duration::from_millis(50)));

        let t0 = Instant::now();
        // Push every 25ms from 0ms to 400ms (17 frames).
        for step in 0..=16u64 {
            reg.push_frame(
                test_frame(step as u8),
                t0 + Duration::from_millis(step * 25),
                step * 25,
            );
        }

        let mut fast_times = Vec::new();
        while let Some(f) = fast.try_recv() {
            fast_times.push(f.captured_at_ms);
            assert_eq!(f.dropped_before, 0);
        }
        let mut slow_times = Vec::new();
        while let Some(f) = slow.try_recv() {
            slow_times.push(f.captured_at_ms);
            assert_eq!(f.dropped_before, 0);
        }

        // Fast (50ms): 0, 50, 100, 150, 200, 250, 300, 350, 400 -> 9 frames.
        assert_eq!(fast_times, vec![0, 50, 100, 150, 200, 250, 300, 350, 400]);
        // Slow (200ms): 0, 200, 400 -> 3 frames.
        assert_eq!(slow_times, vec![0, 200, 400]);
        // Throttled frames are not counted as backpressure drops.
        assert_eq!(fast.stats().dropped, 0);
        assert_eq!(slow.stats().dropped, 0);

        // Adding an uncapped subscriber makes min_interval Duration::ZERO.
        let _uncapped = reg.subscribe(0, test_screen(), FrameStreamOptions::default(), None);
        assert_eq!(reg.min_interval(), Some(Duration::ZERO));
    }

    #[test]
    fn drop_auto_unsubscribes_invokes_callback_and_releases_frames() {
        let mut reg = SubscriberRegistry::default();
        let drops = Arc::new(AtomicUsize::new(0));
        let drops_cb = Arc::clone(&drops);
        let sub = reg.subscribe(
            0,
            test_screen(),
            FrameStreamOptions::default(),
            Some(Box::new(move || {
                drops_cb.fetch_add(1, Ordering::SeqCst);
            })),
        );
        let frame = test_frame(7);
        reg.push_frame(Arc::clone(&frame), Instant::now(), 42);
        assert!(reg.is_active());
        assert_eq!(Arc::strong_count(&frame), 2);

        drop(sub);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(Arc::strong_count(&frame), 1);
        assert!(!reg.is_active());
        assert_eq!(reg.min_interval(), None);

        // Next push prunes the closed sender.
        reg.push_frame(Arc::clone(&frame), Instant::now(), 43);
        assert!(reg.senders.is_empty());
    }

    #[test]
    fn close_all_wakes_blocked_recv_and_recv_timeout() {
        let reg = Arc::new(Mutex::new(SubscriberRegistry::default()));
        let (sub_a, sub_b) = {
            let mut guard = reg.lock().unwrap();
            let a = guard.subscribe(0, test_screen(), FrameStreamOptions::default(), None);
            let b = guard.subscribe(0, test_screen(), FrameStreamOptions::default(), None);
            (a, b)
        };

        assert_eq!(
            sub_b.recv_timeout(Duration::from_millis(5)).unwrap_err(),
            StreamRecvError::Timeout
        );

        let h1 = thread::spawn(move || sub_a.recv());
        let h2 = thread::spawn(move || sub_b.recv_timeout(Duration::from_secs(5)));

        thread::sleep(Duration::from_millis(20));
        reg.lock().unwrap().close_all();

        assert!(h1.join().unwrap().is_none());
        assert_eq!(h2.join().unwrap().unwrap_err(), StreamRecvError::Closed);
    }

    #[test]
    fn close_all_drains_buffered_frames_before_reporting_closed() {
        let mut reg = SubscriberRegistry::default();
        let sub = reg.subscribe(0, test_screen(), FrameStreamOptions::default(), None);
        let t0 = Instant::now();
        reg.push_frame(test_frame(1), t0, 100);
        reg.push_frame(test_frame(2), t0 + Duration::from_millis(10), 110);
        reg.close_all();

        assert!(sub.is_closed());
        assert_eq!(sub.recv().unwrap().seq, 1);
        assert_eq!(sub.recv_timeout(Duration::from_millis(10)).unwrap().seq, 2);
        assert!(sub.recv().is_none());
        assert_eq!(
            sub.recv_timeout(Duration::from_millis(10)).unwrap_err(),
            StreamRecvError::Closed
        );
    }

    #[test]
    fn recv_wakes_when_frame_arrives() {
        let reg = Arc::new(Mutex::new(SubscriberRegistry::default()));
        let sub =
            reg.lock()
                .unwrap()
                .subscribe(0, test_screen(), FrameStreamOptions::default(), None);
        let producer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(15));
            reg.lock()
                .unwrap()
                .push_frame(test_frame(9), Instant::now(), 777);
        });
        let received = sub.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(received.seq, 1);
        assert_eq!(received.captured_at_ms, 777);
        producer.join().unwrap();
    }

    #[test]
    fn options_clamp_extremes() {
        let zero = FrameStreamOptions {
            max_fps: Some(0),
            queue_capacity: 0,
        };
        assert_eq!(zero.normalized_capacity(), 1);
        assert_eq!(zero.min_interval(), Some(Duration::from_secs(1)));

        let huge = FrameStreamOptions {
            max_fps: Some(9999),
            queue_capacity: 500,
        };
        assert_eq!(huge.normalized_capacity(), 64);
        assert_eq!(
            huge.min_interval(),
            Some(Duration::from_nanos(1_000_000_000 / 240))
        );
    }
}
