//! The entire PipeWire object graph stays on one OS thread.
mod buffer;
mod state;
#[cfg(feature = "stream")]
pub mod stream;

#[cfg(feature = "stream")]
pub use stream::{
    FrameStreamOptions, FrameSubscription, StreamFrame, StreamRecvError, StreamStats,
};

#[cfg(feature = "stream")]
use crate::ScreenRect;
use crate::{Error, Result, image::Frame};
use buffer::{Buffers, CopyOutcome};
use pipewire::{
    self as pw,
    properties::properties,
    spa,
    stream::{Stream, StreamBox, StreamFlags, StreamState},
};
use spa::{
    param::{
        ParamType,
        format::{FormatProperties, MediaSubtype, MediaType},
        video::VideoFormat,
    },
    pod::{Pod, Value, serialize::PodSerializer},
    utils::{Direction, Fraction, SpaTypes},
};
use state::{Action, Pool, Schedule};
use std::{
    cell::RefCell,
    io::Cursor,
    os::fd::OwnedFd,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

const MIN_FPS: u32 = 1;
const MAX_FPS: u32 = 240;
const DEFAULT_FPS: u32 = 15;
const MAX_IDLE_SECS: u32 = 3600;
const DEFAULT_IDLE_SECS: u32 = 5;

#[cfg(feature = "stream")]
const POOL_CAPACITY: usize = 12;
#[cfg(not(feature = "stream"))]
const POOL_CAPACITY: usize = 5;

#[derive(Debug, Clone, Copy, Default)]
pub struct VideoConfig {
    pub max_fps: Option<u32>,
    pub idle_timeout: Option<Duration>,
    pub debug_stats: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolvedConfig {
    fps: u32,
    idle: Duration,
    debug: bool,
}

impl VideoConfig {
    fn resolve(self) -> ResolvedConfig {
        self.resolve_with(|name| std::env::var(name).ok())
    }

    fn resolve_with(self, env: impl Fn(&str) -> Option<String>) -> ResolvedConfig {
        let fps = match self.max_fps {
            Some(v) => v.clamp(MIN_FPS, MAX_FPS),
            None => setting_from(&env, "SKYPATH_MAX_FPS", DEFAULT_FPS, MIN_FPS, MAX_FPS),
        };
        let idle = match self.idle_timeout {
            Some(d) => d.clamp(
                Duration::ZERO,
                Duration::from_secs(u64::from(MAX_IDLE_SECS)),
            ),
            None => Duration::from_secs(u64::from(setting_from(
                &env,
                "SKYPATH_IDLE_SECS",
                DEFAULT_IDLE_SECS,
                0,
                MAX_IDLE_SECS,
            ))),
        };
        let debug = self
            .debug_stats
            .unwrap_or_else(|| env("SKYPATH_VIDEO_STATS").as_deref() == Some("1"));
        ResolvedConfig { fps, idle, debug }
    }
}

#[derive(Default)]
struct Shared {
    negotiated_size: Option<(u32, u32)>,
    frame_ready: bool,
    error: Option<String>,
    // Service serializes portal jobs, so only one read can be outstanding.
    request: Option<oneshot::Sender<Arc<Frame>>>,
    #[cfg(feature = "stream")]
    subscribers: stream::SubscriberRegistry,
}
impl Shared {
    fn negotiated(&mut self, size: spa::utils::Rectangle) {
        self.negotiated_size = Some((size.width, size.height));
        self.frame_ready = false;
    }

    fn publish(&mut self, frame: Arc<Frame>, requested: bool) {
        if self.negotiated_size != Some((frame.width(), frame.height())) {
            return;
        }
        self.frame_ready = true;
        // Reads arriving during a throttled copy have a separate wakeup.
        if requested && let Some(tx) = self.request.take() {
            let _ = tx.send(frame);
        }
    }

    #[cfg(feature = "stream")]
    fn publish_stream(
        &mut self,
        frame: Arc<Frame>,
        requested: bool,
        arrived_at: Instant,
        captured_at_ms: u64,
    ) {
        if self.negotiated_size != Some((frame.width(), frame.height())) {
            return;
        }
        self.frame_ready = true;
        if requested && let Some(tx) = self.request.take() {
            let _ = tx.send(Arc::clone(&frame));
        }
        self.subscribers
            .push_frame(frame, arrived_at, captured_at_ms);
    }
}
type Slot = Arc<Mutex<Shared>>;

pub struct Video {
    slots: Vec<Slot>,
    wake: pw::channel::Sender<()>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Video {
    pub fn start_with_config(fd: OwnedFd, nodes: Vec<u32>, config: VideoConfig) -> Result<Self> {
        let resolved = config.resolve();
        let slots: Vec<Slot> = nodes.iter().map(|_| Slot::default()).collect();
        let stop = Arc::new(AtomicBool::new(false));
        let (wake, rx) = pw::channel::channel();
        let (frames, flag) = (slots.clone(), stop.clone());
        let thread = thread::Builder::new()
            .name("skypath-pipewire".into())
            .spawn(move || {
                if let Err(e) = run(fd, nodes, &frames, &flag, rx, resolved) {
                    for slot in &frames {
                        fail(slot, e.to_string());
                    }
                } else {
                    close_slots(&frames);
                }
            })?;
        Ok(Self {
            slots,
            wake,
            stop,
            thread: Some(thread),
        })
    }

    pub fn live(&self) -> bool {
        self.thread.as_ref().is_some_and(|h| !h.is_finished())
            && self
                .slots
                .iter()
                .all(|s| s.lock().is_ok_and(|v| v.error.is_none()))
    }

    fn slot(&self, i: usize) -> Result<std::sync::MutexGuard<'_, Shared>> {
        let state = self
            .slots
            .get(i)
            .ok_or_else(|| Error::Invalid("display index".into()))?
            .lock()
            .map_err(|_| Error::Unavailable("frame lock".into()))?;
        if let Some(e) = &state.error {
            return Err(Error::Unavailable(e.clone()));
        }
        Ok(state)
    }

    /// Geometry and input routing must never wake a paused stream.
    pub fn size(&self, i: usize) -> Result<(u32, u32)> {
        self.slot(i)?
            .negotiated_size
            .ok_or_else(|| Error::Unavailable("missing PipeWire frame".into()))
    }

    pub async fn frame(&self, i: usize) -> Result<Arc<Frame>> {
        let (tx, rx) = oneshot::channel();
        self.slot(i)?.request = Some(tx);
        let stopped = || Error::Unavailable("PipeWire stopped".into());
        self.wake.send(()).map_err(|_| stopped())?;
        tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .map_err(|_| Error::Timeout("fresh PipeWire frame"))?
            .map_err(|_| stopped())
    }

    #[cfg(feature = "stream")]
    pub fn subscribe(
        &self,
        display: usize,
        screen: ScreenRect,
        opts: FrameStreamOptions,
    ) -> Result<FrameSubscription> {
        let display_u32 =
            u32::try_from(display).map_err(|_| Error::Invalid("display index".into()))?;
        if !self.live() {
            return Err(Error::Unavailable("PipeWire stopped".into()));
        }
        let wake_on_drop = Mutex::new(self.wake.clone());
        let on_drop: Box<dyn Fn() + Send + Sync> = Box::new(move || {
            if let Ok(sender) = wake_on_drop.lock() {
                let _ = sender.send(());
            }
        });
        let sub = {
            let mut state = self.slot(display)?;
            state
                .subscribers
                .subscribe(display_u32, screen, opts, Some(on_drop))
        };
        let stopped = || Error::Unavailable("PipeWire stopped".into());
        self.wake.send(()).map_err(|_| stopped())?;
        Ok(sub)
    }

    pub async fn ready(&self) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let mut ready = true;
                for i in 0..self.slots.len() {
                    ready &= self.slot(i)?.frame_ready;
                }
                if ready {
                    return Ok(());
                }
                if !self.live() {
                    return Err(Error::Unavailable("PipeWire stopped".into()));
                }
                tokio::time::sleep(Duration::from_millis(12)).await;
            }
        })
        .await
        .map_err(|_| Error::Timeout("first PipeWire frame"))?
    }
}
impl Drop for Video {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.wake.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        close_slots(&self.slots);
    }
}

fn close_slots(slots: &[Slot]) {
    #[cfg(feature = "stream")]
    for slot in slots {
        if let Ok(mut state) = slot.lock() {
            state.subscribers.close_all();
        }
    }
    #[cfg(not(feature = "stream"))]
    let _ = slots;
}

fn fail(slot: &Slot, reason: String) {
    if let Ok(mut state) = slot.lock() {
        state.error = Some(reason);
        state.request = None;
        #[cfg(feature = "stream")]
        state.subscribers.close_all();
    }
}

fn setting_from(
    env: &impl Fn(&str) -> Option<String>,
    name: &str,
    default: u32,
    min: u32,
    max: u32,
) -> u32 {
    env(name)
        .and_then(|s| s.parse().ok())
        .filter(|n| (min..=max).contains(n))
        .unwrap_or(default)
}

fn formats(fps: u32, variable: bool) -> std::result::Result<Vec<u8>, Box<dyn std::error::Error>> {
    let rate = |num| Fraction { num, denom: 1 };
    // Prefer damage-driven screen sources. A second, capped fixed-rate
    // alternative supports providers such as GStreamer's pipewiresink.
    let framerate = if variable {
        spa::pod::property!(FormatProperties::VideoFramerate, Fraction, rate(0))
    } else {
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            rate(fps),
            rate(1),
            rate(fps)
        )
    };
    let object = spa::pod::object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBA,
            VideoFormat::RGBx
        ),
        framerate,
        spa::pod::property!(
            FormatProperties::VideoMaxFramerate,
            Choice,
            Range,
            Fraction,
            rate(fps),
            rate(1),
            rate(fps)
        ),
    );
    Ok(
        PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object))
            .map_err(|e| format!("SPA format: {e:?}"))?
            .0
            .into_inner(),
    )
}

struct Output {
    node: u32,
    slot: Slot,
    buffers: Rc<RefCell<Buffers>>,
    schedule: Schedule,
    pool: Pool,
    copy_interval: Duration,
    stats: Option<Stats>,
}

struct Stats {
    since: Instant,
    previous: u64,
    copies: u64,
}

impl Output {
    fn poll_timeout(&self, now: Instant) -> Duration {
        if !self.schedule.active {
            // Requests, subscriptions and shutdown wake the loop via the channel.
            return Duration::from_secs(30);
        }
        let max_active = Duration::from_millis(100);
        if self.buffers.borrow().pending()
            && let Some(wait) = self.schedule.next_copy_wait(now, self.copy_interval)
        {
            return wait.min(max_active);
        }
        max_active
    }

    fn report(&mut self, event: &str) {
        let Some(stats) = &mut self.stats else { return };
        let elapsed = stats.since.elapsed();
        if event == "running" && elapsed < Duration::from_secs(2) {
            return;
        }
        let received = self.buffers.borrow().received;
        let count = received - stats.previous;
        eprintln!(
            "skypath video node={} {} elapsed_ms={} buffers={} fps={:.1} copies={}",
            self.node,
            event,
            elapsed.as_millis(),
            count,
            count as f64 / elapsed.as_secs_f64(),
            stats.copies
        );
        stats.since = Instant::now();
        stats.previous = received;
        stats.copies = 0;
    }

    fn tick(&mut self, stream: &Stream) -> Result<()> {
        #[cfg(feature = "stream")]
        let (requested, streaming, stream_interval) = {
            let mut state = self
                .slot
                .lock()
                .map_err(|_| Error::Unavailable("frame lock".into()))?;
            if state
                .request
                .as_ref()
                .is_some_and(oneshot::Sender::is_closed)
            {
                state.request = None;
            }
            state.subscribers.prune();
            let streaming = state.subscribers.is_active();
            let stream_interval = state.subscribers.min_interval().unwrap_or(Duration::ZERO);
            (state.request.is_some(), streaming, stream_interval)
        };
        #[cfg(not(feature = "stream"))]
        let requested = {
            let mut state = self
                .slot
                .lock()
                .map_err(|_| Error::Unavailable("frame lock".into()))?;
            if state
                .request
                .as_ref()
                .is_some_and(oneshot::Sender::is_closed)
            {
                state.request = None;
            }
            state.request.is_some()
        };
        let now = Instant::now();
        let action = {
            let mut buffers = self.buffers.borrow_mut();
            if std::mem::take(&mut buffers.changed) {
                self.schedule.invalidate();
            }
            let interval = buffers.interval();
            #[cfg(feature = "stream")]
            {
                self.copy_interval = if streaming {
                    interval.min(stream_interval)
                } else {
                    interval
                };
                self.schedule.tick_with_stream(
                    now,
                    requested,
                    buffers.pending(),
                    interval,
                    streaming,
                    stream_interval,
                )
            }
            #[cfg(not(feature = "stream"))]
            {
                self.copy_interval = interval;
                self.schedule
                    .tick(now, requested, buffers.pending(), interval)
            }
        };
        match action {
            Action::Pause | Action::Resume => {
                // Drop queued data from the previous generation before reactivating.
                {
                    let mut buffers = self.buffers.borrow_mut();
                    buffers.drain(stream);
                    buffers.discard(stream);
                }
                stream
                    .set_active(self.schedule.active)
                    .map_err(|e| Error::Unavailable(e.to_string()))?;
                self.report(if self.schedule.active {
                    "resume"
                } else {
                    "pause"
                });
                return Ok(());
            }
            Action::Wait => {
                if !self.schedule.active {
                    self.buffers.borrow_mut().discard(stream);
                } else {
                    self.report("running");
                }
                return Ok(());
            }
            Action::Copy => {
                let outcome = self.buffers.borrow_mut().copy(stream, &mut self.pool)?;
                match outcome {
                    CopyOutcome::Copied {
                        #[cfg(feature = "stream")]
                        captured_at_ms,
                    } => {
                        self.schedule.published(now);
                        if let Some(stats) = &mut self.stats {
                            stats.copies += 1;
                        }
                        if let Some(frame) = self.pool.latest()
                            && let Ok(mut state) = self.slot.lock()
                        {
                            #[cfg(feature = "stream")]
                            state.publish_stream(frame, requested, now, captured_at_ms);
                            #[cfg(not(feature = "stream"))]
                            state.publish(frame, requested);
                        }
                    }
                    CopyOutcome::PoolFull => {
                        #[cfg(feature = "stream")]
                        if let Ok(mut state) = self.slot.lock() {
                            state.subscribers.record_pool_drop();
                        }
                        self.report("running");
                        return Ok(());
                    }
                    CopyOutcome::Skipped => {
                        return Ok(());
                    }
                }
            }
            Action::Reuse => {
                if let Some(frame) = self.pool.latest()
                    && let Ok(mut state) = self.slot.lock()
                {
                    state.publish(frame, requested);
                }
            }
        }
        self.report("running");
        Ok(())
    }
}

fn run(
    fd: OwnedFd,
    nodes: Vec<u32>,
    slots: &[Slot],
    stop: &AtomicBool,
    rx: pw::channel::Receiver<()>,
    config: ResolvedConfig,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    pw::init();
    let main = pw::main_loop::MainLoopRc::new(None)?;
    let _wake = rx.attach(main.loop_(), |_| {});
    let context = pw::context::ContextRc::new(&main, None)?;
    let core = context.connect_fd_rc(fd, None)?;
    let ResolvedConfig { fps, idle, debug } = config;
    let (variable, fixed) = (formats(fps, true)?, formats(fps, false)?);
    let pod = Pod::from_bytes(&variable).ok_or("invalid VFR pod")?;
    let fallback = Pod::from_bytes(&fixed).ok_or("invalid fixed fps pod")?;
    let mut streams = Vec::new();
    for (node, slot) in nodes.into_iter().zip(slots) {
        let stream = StreamBox::new(
            &core,
            "skypath",
            properties! {
                *pw::keys::MEDIA_TYPE=>"Video", *pw::keys::MEDIA_CATEGORY=>"Capture", *pw::keys::MEDIA_ROLE=>"Screen",
            },
        )?;
        let buffers = Rc::new(RefCell::new(Buffers::default()));
        let listener = stream
            .add_local_listener_with_user_data((buffers.clone(), slot.clone()))
            .state_changed(|_, (_, slot), old, new| match new {
                StreamState::Error(e) => fail(slot, e),
                StreamState::Unconnected if !matches!(old, StreamState::Unconnected) => {
                    fail(slot, "PipeWire disconnected".into())
                }
                _ => (),
            })
            .param_changed(move |stream, (buffers, slot), id, param| {
                if id != ParamType::Format.as_raw() {
                    return;
                }
                let mut buffers = buffers.borrow_mut();
                buffers.discard(stream);
                buffers.changed = true;
                buffers.info = Default::default();
                let Some(p) = param else { return };
                if buffers.info.parse(p).is_err() {
                    fail(slot, "unsupported PipeWire format".into());
                    return;
                }
                // Geometry is available before the next buffer, even while idle.
                if let Ok(mut state) = slot.lock() {
                    state.negotiated(buffers.info.size());
                }
                if debug {
                    let rate = buffers.info.framerate();
                    let max = buffers.info.max_framerate();
                    eprintln!(
                        "skypath video node={node} negotiated rate={}/{} max={}/{} requested={fps}",
                        rate.num, rate.denom, max.num, max.denom
                    );
                }
            })
            .add_buffer(|_, (buffers, _), _| buffers.borrow_mut().add())
            .remove_buffer(|_, (buffers, _), ptr| buffers.borrow_mut().remove(ptr))
            .process(|stream, (buffers, slot)| {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    buffers.borrow_mut().drain(stream)
                }));
                if result.is_err() {
                    fail(slot, "PipeWire buffer error".into());
                }
            })
            .register()?;
        stream.connect(
            Direction::Input,
            Some(node),
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
            &mut [pod, fallback],
        )?;
        let output = Output {
            node,
            slot: slot.clone(),
            buffers,
            schedule: Schedule::new(Instant::now(), idle),
            pool: Pool::new(POOL_CAPACITY),
            copy_interval: Duration::from_secs(1),
            stats: debug.then(|| Stats {
                since: Instant::now(),
                previous: 0,
                copies: 0,
            }),
        };
        streams.push((listener, stream, output));
    }
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        let timeout = streams
            .iter()
            .map(|(_, _, output)| output.poll_timeout(now))
            .min()
            .unwrap_or(Duration::from_secs(30));
        if main.loop_().iterate(timeout) < 0 {
            return Err("PipeWire loop stopped".into());
        }
        for (_, stream, output) in &mut streams {
            output.tick(stream)?;
        }
    }
    for (_, stream, output) in &mut streams {
        output.buffers.borrow_mut().discard(stream);
        output.report("stop");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_config_prefers_explicit_values_and_clamps() {
        let env = |name: &str| match name {
            "SKYPATH_MAX_FPS" => Some("30".into()),
            "SKYPATH_IDLE_SECS" => Some("10".into()),
            "SKYPATH_VIDEO_STATS" => Some("1".into()),
            _ => None,
        };

        // None fields fall back to env vars.
        assert_eq!(
            VideoConfig::default().resolve_with(env),
            ResolvedConfig {
                fps: 30,
                idle: Duration::from_secs(10),
                debug: true,
            }
        );

        // Explicit values override env vars and clamp to valid bounds.
        let explicit = VideoConfig {
            max_fps: Some(0),
            idle_timeout: Some(Duration::from_secs(9999)),
            debug_stats: Some(false),
        };
        assert_eq!(
            explicit.resolve_with(env),
            ResolvedConfig {
                fps: 1,
                idle: Duration::from_secs(3600),
                debug: false,
            }
        );

        let high_fps = VideoConfig {
            max_fps: Some(500),
            idle_timeout: Some(Duration::ZERO),
            debug_stats: Some(true),
        };
        assert_eq!(
            high_fps.resolve_with(|_| None),
            ResolvedConfig {
                fps: 240,
                idle: Duration::ZERO,
                debug: true,
            }
        );

        // Empty env falls back to defaults.
        assert_eq!(
            VideoConfig::default().resolve_with(|_| None),
            ResolvedConfig {
                fps: 15,
                idle: Duration::from_secs(5),
                debug: false,
            }
        );
    }

    #[test]
    fn renegotiation_updates_geometry_before_the_first_new_frame() {
        use crate::image::Format;
        let mut state = Shared::default();
        let frame = |width| Arc::new(Frame::copy(width, 1, Format::Bgra, 0, &[0; 8]).unwrap());
        state.negotiated(spa::utils::Rectangle {
            width: 1,
            height: 1,
        });
        assert!(!state.frame_ready);
        state.publish(frame(1), false);
        assert!(state.frame_ready);
        state.negotiated(spa::utils::Rectangle {
            width: 2,
            height: 1,
        });
        assert_eq!(state.negotiated_size, Some((2, 1)));
        assert!(!state.frame_ready);
        let (tx, mut rx) = oneshot::channel();
        state.request = Some(tx);
        state.publish(frame(1), true);
        assert!(!state.frame_ready);
        assert_eq!(state.negotiated_size, Some((2, 1)));
        state.publish(frame(2), true);
        assert!(state.frame_ready);
        assert_eq!(rx.try_recv().unwrap().width(), 2);
    }

    #[test]
    fn negotiated_format_is_spa_pod() {
        for vfr in [true, false] {
            let bytes = formats(15, vfr).unwrap();
            assert!(Pod::from_bytes(&bytes).is_some());
        }
    }

    #[cfg(feature = "stream")]
    #[test]
    fn publish_stream_respects_renegotiation_and_fail_closes_subscribers() {
        use crate::image::Format;
        let slot = Slot::default();
        let screen = ScreenRect {
            x: 0,
            y: 0,
            width: 100,
            height: 100,
        };
        let sub = slot.lock().unwrap().subscribers.subscribe(
            0,
            screen,
            FrameStreamOptions::default(),
            None,
        );
        let frame = |width| Arc::new(Frame::copy(width, 1, Format::Bgra, 0, &[0; 8]).unwrap());
        {
            let mut state = slot.lock().unwrap();
            state.negotiated(spa::utils::Rectangle {
                width: 2,
                height: 1,
            });
            // Stale frame width=1 must be ignored for both request and subscribers.
            state.publish_stream(frame(1), false, Instant::now(), 10);
            assert!(sub.try_recv().is_none());
            // Matching frame width=2 is delivered to both request and subscribers.
            let (tx, mut rx) = oneshot::channel();
            state.request = Some(tx);
            state.publish_stream(frame(2), true, Instant::now(), 20);
            assert_eq!(rx.try_recv().unwrap().width(), 2);
        }
        let delivered = sub.try_recv().unwrap();
        assert_eq!(delivered.frame.width(), 2);
        assert_eq!(delivered.captured_at_ms, 20);
        assert!(!sub.is_closed());

        fail(&slot, "disconnected".into());
        assert!(sub.is_closed());
        assert!(sub.recv().is_none());
    }
}

#[cfg(test)]
mod negotiation {
    use super::*;
    use spa::{param::video::VideoInfoRaw, pod::builder::Builder, sys};

    // Exercise SPA's actual intersection and fixation logic using the shared-memory
    // EnumFormat offered by KWin 6.8.4 ScreenCastStream::buildFormat at 100 Hz.
    #[test]
    fn kwin_variable_rate_intersection() {
        let vfr = Fraction { num: 0, denom: 1 };
        let refresh = Fraction {
            num: 100000,
            denom: 1000,
        };
        let source = spa::pod::object!(
            SpaTypes::ObjectParamFormat,
            ParamType::EnumFormat,
            spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
            spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
            spa::pod::property!(FormatProperties::VideoFormat, Id, VideoFormat::BGRA),
            spa::pod::property!(
                FormatProperties::VideoSize,
                Rectangle,
                spa::utils::Rectangle {
                    width: 2560,
                    height: 1440
                }
            ),
            spa::pod::property!(FormatProperties::VideoFramerate, Fraction, vfr),
            spa::pod::property!(
                FormatProperties::VideoMaxFramerate,
                Choice,
                Range,
                Fraction,
                refresh,
                vfr,
                refresh
            ),
        );
        let bytes = PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(source))
            .unwrap()
            .0
            .into_inner();
        let source = Pod::from_bytes(&bytes).unwrap();
        for cap in [15, 8, 30] {
            let params = formats(cap, true).unwrap();
            let client = Pod::from_bytes(&params).unwrap();
            for (a, b) in [(source, client), (client, source)] {
                let mut bytes = vec![0; 2048];
                let builder = Builder::new(&mut bytes);
                let mut result = std::ptr::null_mut();
                let mut info = VideoInfoRaw::default();
                // SAFETY: both input pods and the builder remain alive for the
                // call. The fixed result is owned exclusively by the builder.
                unsafe {
                    assert_eq!(
                        sys::spa_pod_filter(
                            builder.as_raw_ptr(),
                            &mut result,
                            a.as_raw_ptr(),
                            b.as_raw_ptr()
                        ),
                        0
                    );
                    assert!(!result.is_null());
                    assert_eq!(sys::spa_pod_fixate(result), 0);
                    info.parse(Pod::from_raw(result)).unwrap();
                }
                assert_eq!(info.framerate(), vfr);
                let max = info.max_framerate();
                assert_eq!((max.num, max.denom), (cap, 1));
                eprintln!(
                    "100 Hz offer, cap {cap}, negotiated max {}/{}",
                    max.num, max.denom
                );
            }
        }
    }
}
