//! A synchronous, thread-safe boundary for embedders. Async callers should use
//! `spawn_blocking` for this API. The portal owns a continuously driven runtime.
use crate::{
    Capabilities, CaptureOutput, CaptureRequest, DisplayInfo, Error, Input, RawCaptureOutput,
    RawCaptureRequest, Result, ScreenRect, SessionConfig, portal::Portal,
};
#[cfg(feature = "stream")]
use crate::{FrameStreamRequest, FrameSubscription};
use std::sync::Arc;

/// Callback invoked whenever the XDG Desktop Portal issues or rotates a restore token.
pub type TokenCallback = Box<dyn Fn(String) + Send + 'static>;

/// Synchronous, thread-safe desktop capture and input backend.
///
/// Methods may block while negotiating XDG Desktop Portal permissions or waiting for the next
/// PipeWire frame; callers inside an async runtime should offload calls with `spawn_blocking`.
pub trait DesktopBackend: Send + Sync {
    /// Returns the static capability flags supported by this backend.
    fn capabilities(&self) -> Capabilities;
    /// Sets a previously persisted portal restore token before opening the session.
    fn set_restore_token(&self, token: String) -> Result<()>;
    /// Registers a callback that receives new or rotated portal restore tokens.
    fn on_restore_token(&self, callback: TokenCallback) -> Result<()>;
    /// Returns `true` when this session holds active keyboard and pointer grants.
    fn input_desktop_is_ours(&self) -> bool;
    /// Lists all shared displays and their logical/physical geometry.
    fn list_displays(&self) -> Result<Vec<DisplayInfo>>;
    /// Captures a resampled JPEG screenshot (requires the `jpeg` feature).
    fn capture(&self, request: CaptureRequest) -> Result<CaptureOutput>;
    /// Captures a lossless raw frame from the specified display.
    ///
    /// Fullscreen captures share the underlying pixel buffer without copying when possible.
    fn capture_raw(&self, request: RawCaptureRequest) -> Result<RawCaptureOutput> {
        let _ = request;
        Err(Error::Unavailable("capture_raw not implemented".into()))
    }
    /// Subscribes to a bounded drop-oldest stream of raw display frames.
    #[cfg(feature = "stream")]
    fn subscribe_frames(&self, request: FrameStreamRequest) -> Result<FrameSubscription> {
        let _ = request;
        Err(Error::Unavailable(
            "frame streaming not implemented".into(),
        ))
    }
    /// Captures a downsampled grayscale thumbnail of `display`.
    fn thumbnail(&self, display: u32, width: u32, height: u32) -> Result<Vec<u8>>;
    /// Computes the fraction of changed pixels inside `rect` relative to a cached frame id.
    ///
    /// Returns a negative value when `frame` is no longer cached or geometry does not match.
    fn rect_diff(&self, frame: u32, rect: ScreenRect) -> f64;
    /// Computes the fraction of changed pixels around `(x, y)` within `radius`.
    ///
    /// Returns a negative value when `frame` is no longer cached or geometry does not match.
    fn region_diff(&self, frame: u32, x: i32, y: i32, radius: u32, content: bool) -> f64;
    /// Injects a single pointer or keyboard input event (requires the `input` feature).
    fn inject(&self, input: Input) -> Result<()>;
    /// Types UTF-8 text into the focused window (requires the `input` feature).
    fn text(&self, text: String) -> Result<()>;
    /// Returns the last pointer coordinates injected through this session.
    fn pointer_position(&self) -> (i32, i32);
    /// Returns `true` if all given evdev keycodes are currently held by this session.
    fn keys_held(&self, keys: Vec<u16>) -> bool;
    /// Releases all keys and buttons currently held by this session.
    fn release_all(&self) -> Result<()>;
}

/// Configurable session factory. A native X11 implementation can be selected here later.
pub fn open(config: SessionConfig) -> Result<Arc<dyn DesktopBackend>> {
    #[cfg(not(feature = "input"))]
    if !config.read_only {
        return Err(Error::Blocked("input feature disabled".into()));
    }
    Ok(Arc::new(Portal::new(config)?))
}

/// Configurable ScreenCast-only session. Never requests input devices or connects to EIS.
pub fn screencast(mut config: SessionConfig) -> Result<Arc<dyn DesktopBackend>> {
    config.read_only = true;
    open(config)
}

/// Session factory. A native X11 implementation can be selected here later.
#[cfg(feature = "input")]
pub fn desktop() -> Result<Arc<dyn DesktopBackend>> {
    open(SessionConfig::desktop())
}

/// ScreenCast-only session. Never requests input devices or connects to EIS.
pub fn screencast_only() -> Result<Arc<dyn DesktopBackend>> {
    screencast(SessionConfig::screencast())
}

#[cfg(all(test, not(feature = "input")))]
mod tests {
    use super::*;

    #[test]
    fn open_rejects_control_session_without_input_feature() {
        let err = match open(SessionConfig::desktop()) {
            Ok(_) => panic!("expected Blocked error"),
            Err(err) => err,
        };
        assert!(matches!(err, Error::Blocked(_)));
    }
}
