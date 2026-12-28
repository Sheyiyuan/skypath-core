#[cfg(feature = "input")]
mod input;

#[cfg(feature = "input")]
use crate::eis::Eis;
#[cfg(feature = "windows")]
use crate::windows;
use crate::{
    Capabilities, CaptureOutput, CaptureRequest, CursorMode, DisplayInfo, Error, Input,
    RawCaptureOutput, RawCaptureRequest, Result, ScreenRect, SessionConfig,
    backend::{DesktopBackend, TokenCallback},
    image::{Frame, FrameCache},
    video::{Video, VideoConfig},
};
#[cfg(feature = "stream")]
use crate::{FrameStreamRequest, FrameSubscription};
#[cfg(feature = "input")]
use ashpd::desktop::remote_desktop::{DeviceType, RemoteDesktop, SelectDevicesOptions};
use ashpd::desktop::{
    PersistMode, Session,
    screencast::{
        CursorMode as PortalCursorMode, Screencast, SelectSourcesOptions, SourceType, Stream,
    },
};
use futures_util::{StreamExt, future::LocalBoxFuture};
use std::{
    sync::{Arc, mpsc::sync_channel},
    thread,
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc,
    task::{JoinHandle, LocalSet},
    time::timeout,
};

type Job = Box<dyn for<'a> FnOnce(&'a mut Service) -> LocalBoxFuture<'a, ()> + Send>;
pub struct Portal {
    jobs: Option<mpsc::UnboundedSender<Job>>,
    thread: Option<thread::JoinHandle<()>>,
}

#[derive(Default)]
struct Service {
    config: SessionConfig,
    #[cfg(feature = "input")]
    dbus_only: bool,
    token: Option<String>,
    callback: Option<TokenCallback>,
    live: Option<Live>,
    cache: FrameCache,
}

enum Grant {
    #[cfg(feature = "input")]
    Control(RemoteDesktop, Arc<Session<RemoteDesktop>>),
    View(Arc<Session<Screencast>>),
}
impl Grant {
    async fn close(&self) -> ashpd::Result<()> {
        match self {
            #[cfg(feature = "input")]
            Self::Control(_, session) => session.close().await,
            Self::View(session) => session.close().await,
        }
    }
}

struct Live {
    grant: Grant,
    streams: Vec<Stream>,
    video: Video,
    #[cfg(feature = "input")]
    eis: Option<Eis>,
    closed: JoinHandle<()>,
    #[cfg(feature = "input")]
    pointer: (i32, i32),
    #[cfg(feature = "input")]
    held: Vec<Input>,
    #[cfg(feature = "input")]
    keyboard: bool,
    #[cfg(feature = "input")]
    mouse: bool,
}

fn portal_cursor_mode(mode: CursorMode) -> PortalCursorMode {
    match mode {
        CursorMode::Hidden => PortalCursorMode::Hidden,
        CursorMode::Embedded => PortalCursorMode::Embedded,
        CursorMode::Metadata => PortalCursorMode::Metadata,
    }
}

impl Portal {
    pub fn new(config: SessionConfig) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (tx, mut rx) = mpsc::unbounded_channel::<Job>();
        let worker = thread::Builder::new()
            .name("skypath-portal".into())
            .spawn(move || {
                let mut service = Service {
                    config,
                    ..Default::default()
                };
                LocalSet::new().block_on(&runtime, service.run(&mut rx));
            })?;
        Ok(Self {
            jobs: Some(tx),
            thread: Some(worker),
        })
    }

    fn call<T: Send + 'static>(
        &self,
        f: impl for<'a> FnOnce(&'a mut Service) -> LocalBoxFuture<'a, Result<T>> + Send + 'static,
    ) -> Result<T> {
        let stopped = || Error::Unavailable("portal worker stopped".into());
        let (tx, rx) = sync_channel(1);
        self.jobs
            .as_ref()
            .ok_or_else(stopped)?
            .send(Box::new(move |state| {
                Box::pin(async move {
                    let _ = tx.send(f(state).await);
                })
            }))
            .map_err(|_| stopped())?;
        rx.recv().map_err(|_| stopped())?
    }
}
impl Drop for Portal {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(worker) = self.thread.take()
            && worker.thread().id() != thread::current().id()
        {
            let _ = worker.join();
        }
    }
}

fn watch<S: ashpd::desktop::SessionPortal + 'static>(session: Arc<Session<S>>) -> JoinHandle<()> {
    tokio::task::spawn_local(async move {
        if let Ok(events) = session.receive_closed().await {
            tokio::pin!(events);
            let _ = events.next().await;
        }
    })
}

impl Service {
    async fn run(&mut self, rx: &mut mpsc::UnboundedReceiver<Job>) {
        loop {
            tokio::select! {
                job = rx.recv() => match job {
                    Some(call) => call(self).await,
                    None => break,
                },
                _ = tokio::time::sleep(Duration::from_millis(500)), if self.live.is_some() => {
                    if !self.healthy() {
                        let _ = self.close().await;
                    }
                }
            }
        }
        let _ = self.close().await;
    }

    fn healthy(&self) -> bool {
        self.live.as_ref().is_some_and(|l| {
            let ok = !l.closed.is_finished() && l.video.live();
            #[cfg(feature = "input")]
            let ok = ok && l.eis.as_ref().is_none_or(Eis::connected);
            ok
        })
    }

    async fn close(&mut self) -> Result<()> {
        #[cfg_attr(not(feature = "input"), allow(unused_mut))]
        let Some(mut live) = self.live.take() else {
            return Ok(());
        };
        self.cache.clear();
        #[cfg(feature = "input")]
        let released = {
            let released = timeout(Duration::from_secs(2), live.release()).await;
            if live.eis.as_ref().is_some_and(|e| !e.connected()) {
                self.dbus_only = true;
            }
            live.eis.take();
            released
        };
        live.closed.abort();
        let _ = timeout(Duration::from_secs(1), live.grant.close()).await;
        #[cfg(feature = "input")]
        {
            released.map_err(|_| Error::Timeout("release held inputs"))?
        }
        #[cfg(not(feature = "input"))]
        Ok(())
    }

    async fn ensure(&mut self) -> Result<&mut Live> {
        if !self.healthy() {
            let _ = self.close().await;
            let live = timeout(Duration::from_secs(120), self.open())
                .await
                .map_err(|_| Error::Timeout("portal authorization"))??;
            self.live = Some(live);
        }
        self.live
            .as_mut()
            .ok_or_else(|| Error::Unavailable("portal session".into()))
    }

    async fn open_view(
        &mut self,
        cast: &Screencast,
        mut sources: SelectSourcesOptions,
    ) -> Result<(Grant, Vec<Stream>)> {
        let session = Arc::new(
            cast.create_session(Default::default())
                .await
                .map_err(Error::from_ashpd)?,
        );
        if cast.version() >= 4 {
            sources = sources
                .set_persist_mode(PersistMode::ExplicitlyRevoked)
                .set_restore_token(self.token.as_deref());
        }
        cast.select_sources(&session, sources)
            .await
            .map_err(Error::from_ashpd)?
            .response()
            .map_err(Error::from_ashpd)?;
        let selected = cast
            .start(&session, None, Default::default())
            .await
            .map_err(Error::from_ashpd)?
            .response()
            .map_err(Error::from_ashpd)?;
        self.rotate(selected.restore_token());
        Ok((Grant::View(session), selected.streams().to_vec()))
    }

    async fn open(&mut self) -> Result<Live> {
        // A dedicated connection also tears down any partial session on errors.
        let bus = zbus::Connection::session()
            .await
            .map_err(|e| Error::Unavailable(e.to_string()))?;
        #[cfg(feature = "input")]
        let cast = Screencast::with_connection(bus.clone())
            .await
            .map_err(Error::from_ashpd)?;
        #[cfg(not(feature = "input"))]
        let cast = Screencast::with_connection(bus)
            .await
            .map_err(Error::from_ashpd)?;
        let mut sources = SelectSourcesOptions::default()
            .set_sources(Some(SourceType::Monitor.into()))
            .set_multiple(true);
        if cast.version() >= 2 {
            sources = sources.set_cursor_mode(portal_cursor_mode(self.config.cursor_mode));
        }
        #[cfg(feature = "input")]
        let (grant, streams, keyboard, mouse) = if self.config.read_only {
            let (grant, streams) = self.open_view(&cast, sources).await?;
            (grant, streams, false, false)
        } else {
            let remote = RemoteDesktop::with_connection(bus)
                .await
                .map_err(Error::from_ashpd)?;
            let session = Arc::new(
                remote
                    .create_session(Default::default())
                    .await
                    .map_err(Error::from_ashpd)?,
            );
            let mut options = SelectDevicesOptions::default()
                .set_devices(DeviceType::Keyboard | DeviceType::Pointer);
            if remote.version() >= 2 {
                options = options
                    .set_persist_mode(PersistMode::ExplicitlyRevoked)
                    .set_restore_token(self.token.as_deref());
            }
            remote
                .select_devices(&session, options)
                .await
                .map_err(Error::from_ashpd)?
                .response()
                .map_err(Error::from_ashpd)?;
            cast.select_sources(&session, sources)
                .await
                .map_err(Error::from_ashpd)?
                .response()
                .map_err(Error::from_ashpd)?;
            let selected = remote
                .start(&session, None, Default::default())
                .await
                .map_err(Error::from_ashpd)?
                .response()
                .map_err(Error::from_ashpd)?;
            self.rotate(selected.restore_token());
            (
                Grant::Control(remote, session),
                selected.streams().to_vec(),
                selected.devices().contains(DeviceType::Keyboard),
                selected.devices().contains(DeviceType::Pointer),
            )
        };
        #[cfg(not(feature = "input"))]
        let (grant, streams) = self.open_view(&cast, sources).await?;
        if streams.is_empty() {
            return Err(Error::PortalDenied("no screen selected".into()));
        }
        let fd = match &grant {
            Grant::View(s) => cast
                .open_pipe_wire_remote(s, Default::default())
                .await
                .map_err(Error::from_ashpd)?,
            #[cfg(feature = "input")]
            Grant::Control(_, s) => cast
                .open_pipe_wire_remote(s, Default::default())
                .await
                .map_err(Error::from_ashpd)?,
        };
        let video_config = VideoConfig {
            max_fps: self.config.max_fps,
            idle_timeout: self.config.idle_timeout,
            debug_stats: self.config.debug_stats,
        };
        let video = Video::start_with_config(
            fd,
            streams.iter().map(Stream::pipe_wire_node_id).collect(),
            video_config,
        )?;
        let closed = match &grant {
            Grant::View(s) => watch(s.clone()),
            #[cfg(feature = "input")]
            Grant::Control(_, s) => watch(s.clone()),
        };
        #[cfg_attr(not(feature = "input"), allow(unused_mut))]
        let mut live = Live {
            grant,
            video,
            streams,
            #[cfg(feature = "input")]
            eis: None,
            closed,
            #[cfg(feature = "input")]
            pointer: (0, 0),
            #[cfg(feature = "input")]
            held: Vec::new(),
            #[cfg(feature = "input")]
            keyboard,
            #[cfg(feature = "input")]
            mouse,
        };
        live.video.ready().await?;
        if live.closed.is_finished() {
            return Err(Error::Blocked("portal closed".into()));
        }
        #[cfg(feature = "input")]
        if !self.dbus_only
            && let Grant::Control(remote, session) = &live.grant
        {
            // The Portal forbids Notify* on a session that handed out an EIS fd.
            // A failed handshake must be recovered on a fresh session.
            match timeout(
                Duration::from_secs(2),
                remote.connect_to_eis(session, Default::default()),
            )
            .await
            {
                Ok(Err(_)) => return Ok(live),
                Ok(Ok(fd)) => {
                    live.eis = timeout(Duration::from_secs(2), Eis::connect(fd))
                        .await
                        .ok()
                        .flatten()
                }
                Err(_) => (),
            }
            if live.eis.is_none() {
                self.dbus_only = true;
                let _ = timeout(Duration::from_secs(1), live.grant.close()).await;
                drop(live);
                return Box::pin(self.open()).await;
            }
        }
        Ok(live)
    }

    fn rotate(&mut self, token: Option<&str>) {
        self.token = token.filter(|s| !s.is_empty()).map(str::to_owned);
        if let (Some(token), Some(cb)) = (&self.token, &self.callback) {
            cb(token.clone());
        }
    }

    async fn diff(&self, id: u32, compare: impl FnOnce(&FrameCache, &Frame) -> f64) -> f64 {
        if !self.healthy() {
            return -1.;
        }
        let Some(live) = &self.live else { return -1. };
        let Some(index) = self.cache.display(id) else {
            return -1.;
        };
        let Ok(current) = live.video.frame(index as usize).await else {
            return -1.;
        };
        compare(&self.cache, &current)
    }
}

impl Live {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        let mut out = Vec::new();
        let mut next = 0;
        for (i, stream) in self.streams.iter().enumerate() {
            let (width, height) = self.video.size(i)?;
            let (x, y) = stream.position().unwrap_or((next, 0));
            let (w, h) = stream
                .size()
                .filter(|&(w, h)| w > 0 && h > 0)
                .unwrap_or((width as i32, height as i32));
            next = next.max(x.saturating_add(w));
            out.push(DisplayInfo {
                index: i as u32,
                primary: false,
                rect: ScreenRect {
                    x,
                    y,
                    width: w as u32,
                    height: h as u32,
                },
                pixel_width: width,
                pixel_height: height,
                scale: width as f64 / w as f64,
            });
        }
        let primary = out.iter().position(|d| d.rect.contains(0, 0)).unwrap_or(0);
        if let Some(d) = out.get_mut(primary) {
            d.primary = true
        }
        Ok(out)
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.closed.abort();
    }
}

impl DesktopBackend for Portal {
    fn capabilities(&self) -> Capabilities {
        #[cfg(feature = "windows")]
        let window_focus_tracking = windows::manager().is_some();
        #[cfg(not(feature = "windows"))]
        let window_focus_tracking = false;
        Capabilities {
            window_focus_tracking,
            ..Capabilities::default()
        }
    }

    fn set_restore_token(&self, token: String) -> Result<()> {
        self.call(move |s| {
            Box::pin(async move {
                s.token = (!token.is_empty()).then_some(token);
                Ok(())
            })
        })
    }

    fn on_restore_token(&self, callback: TokenCallback) -> Result<()> {
        self.call(move |s| {
            Box::pin(async move {
                s.callback = Some(callback);
                Ok(())
            })
        })
    }

    fn input_desktop_is_ours(&self) -> bool {
        #[cfg(feature = "input")]
        {
            self.call(|s| {
                Box::pin(async move {
                    Ok(s.healthy() && s.live.as_ref().is_some_and(|l| l.keyboard && l.mouse))
                })
            })
            .unwrap_or(false)
        }
        #[cfg(not(feature = "input"))]
        false
    }

    fn list_displays(&self) -> Result<Vec<DisplayInfo>> {
        self.call(|s| Box::pin(async move { s.ensure().await?.displays() }))
    }

    fn capture(&self, req: CaptureRequest) -> Result<CaptureOutput> {
        #[cfg(feature = "jpeg")]
        {
            let started = Instant::now();
            self.call(move |s| {
                Box::pin(async move {
                    let live = s.ensure().await?;
                    let frame = live.video.frame(req.display as usize).await?;
                    let screen = live
                        .displays()?
                        .get(req.display as usize)
                        .ok_or_else(|| Error::Invalid("display".into()))?
                        .rect;
                    let source = frame.clone();
                    let mut result =
                        tokio::task::spawn_blocking(move || source.encode(screen, req, started))
                            .await
                            .map_err(|e| Error::Unavailable(e.to_string()))??;
                    result.frame_id = s.cache.remember(req.display, screen, frame, req.keep_frame);
                    Ok(result)
                })
            })
        }
        #[cfg(not(feature = "jpeg"))]
        {
            let _ = req;
            Err(Error::Unavailable("jpeg feature disabled".into()))
        }
    }

    fn capture_raw(&self, req: RawCaptureRequest) -> Result<RawCaptureOutput> {
        let started = Instant::now();
        self.call(move |s| {
            Box::pin(async move {
                let live = s.ensure().await?;
                let frame = live.video.frame(req.display as usize).await?;
                let screen = live
                    .displays()?
                    .get(req.display as usize)
                    .ok_or_else(|| Error::Invalid("display".into()))?
                    .rect;
                let raw = frame.to_raw(screen, req.crop)?;
                let capture_ms = started.elapsed().as_secs_f64() * 1000.;
                let captured_at_ms = raw.timestamp_ms();
                let rect = raw.rect();
                let frame_id = s.cache.remember(req.display, screen, frame, req.keep_frame);
                Ok(RawCaptureOutput {
                    rect,
                    frame: raw,
                    frame_id,
                    captured_at_ms,
                    capture_ms,
                })
            })
        })
    }

    #[cfg(feature = "stream")]
    fn subscribe_frames(&self, req: FrameStreamRequest) -> Result<FrameSubscription> {
        self.call(move |s| {
            Box::pin(async move {
                let live = s.ensure().await?;
                let screen = live
                    .displays()?
                    .get(req.display as usize)
                    .ok_or_else(|| Error::Invalid("display".into()))?
                    .rect;
                live.video
                    .subscribe(req.display as usize, screen, req.options)
            })
        })
    }

    fn thumbnail(&self, display: u32, width: u32, height: u32) -> Result<Vec<u8>> {
        self.call(move |s| {
            Box::pin(async move {
                s.ensure()
                    .await?
                    .video
                    .frame(display as usize)
                    .await?
                    .thumbnail(width, height)
            })
        })
    }

    fn rect_diff(&self, id: u32, rect: ScreenRect) -> f64 {
        self.call(move |s| {
            Box::pin(async move { Ok(s.diff(id, |cache, f| cache.rect_diff(id, f, rect)).await) })
        })
        .unwrap_or(-1.)
    }

    fn region_diff(&self, id: u32, x: i32, y: i32, r: u32, content: bool) -> f64 {
        self.call(move |s| {
            Box::pin(async move {
                Ok(
                    s.diff(id, |cache, f| cache.region_diff(id, f, x, y, r, content))
                        .await,
                )
            })
        })
        .unwrap_or(-1.)
    }

    fn pointer_position(&self) -> (i32, i32) {
        #[cfg(feature = "input")]
        {
            self.call(|s| {
                Box::pin(async move { Ok(s.live.as_ref().map(|l| l.pointer).unwrap_or_default()) })
            })
            .unwrap_or_default()
        }
        #[cfg(not(feature = "input"))]
        (0, 0)
    }

    fn keys_held(&self, keys: Vec<u16>) -> bool {
        #[cfg(feature = "input")]
        {
            self.call(move |s| {
                Box::pin(async move {
                    Ok(s.healthy()
                        && s.live.as_ref().is_some_and(|l| {
                            keys.into_iter()
                                .all(|k| l.held.contains(&Input::Key(k, false)))
                        }))
                })
            })
            .unwrap_or(false)
        }
        #[cfg(not(feature = "input"))]
        {
            let _ = keys;
            false
        }
    }

    fn inject(&self, event: Input) -> Result<()> {
        #[cfg(feature = "input")]
        {
            self.call(move |s| {
                Box::pin(async move { s.input_live(event).await?.inject(event).await })
            })
        }
        #[cfg(not(feature = "input"))]
        {
            let _ = event;
            Err(Error::Blocked("input feature disabled".into()))
        }
    }

    fn text(&self, text: String) -> Result<()> {
        #[cfg(feature = "input")]
        {
            if text.is_empty() {
                return Ok(());
            }
            if text.contains('\0') {
                return Err(Error::Invalid("unsupported character".into()));
            }
            let text = text.replace("\r\n", "\n");
            self.call(move |s| Box::pin(async move { s.text(&text).await }))
        }
        #[cfg(not(feature = "input"))]
        {
            let _ = text;
            Err(Error::Blocked("input feature disabled".into()))
        }
    }

    fn release_all(&self) -> Result<()> {
        #[cfg(feature = "input")]
        {
            self.call(|s| Box::pin(s.release_held()))
        }
        #[cfg(not(feature = "input"))]
        Err(Error::Blocked("input feature disabled".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_mode_maps_to_portal_variants() {
        assert_eq!(
            portal_cursor_mode(CursorMode::Hidden),
            PortalCursorMode::Hidden
        );
        assert_eq!(
            portal_cursor_mode(CursorMode::Embedded),
            PortalCursorMode::Embedded
        );
        assert_eq!(
            portal_cursor_mode(CursorMode::Metadata),
            PortalCursorMode::Metadata
        );
    }
}
