//! A synchronous, thread-safe boundary for embedders. Async callers should use
//! spawn_blocking for this API. The portal owns a continuously driven runtime.
#[cfg(not(feature = "input"))]
use crate::Error;
use crate::{
    Capabilities, CaptureOutput, CaptureRequest, DisplayInfo, Input, RawCaptureOutput,
    RawCaptureRequest, Result, ScreenRect, SessionConfig, portal::Portal,
};
#[cfg(feature = "stream")]
use crate::{FrameStreamRequest, FrameSubscription};
use std::sync::Arc;

pub type TokenCallback = Box<dyn Fn(String) + Send + 'static>;

pub trait DesktopBackend: Send + Sync {
    fn capabilities(&self) -> Capabilities;
    fn set_restore_token(&self, token: String) -> Result<()>;
    fn on_restore_token(&self, callback: TokenCallback) -> Result<()>;
    fn input_desktop_is_ours(&self) -> bool;
    fn list_displays(&self) -> Result<Vec<DisplayInfo>>;
    fn capture(&self, request: CaptureRequest) -> Result<CaptureOutput>;
    fn capture_raw(&self, request: RawCaptureRequest) -> Result<RawCaptureOutput>;
    #[cfg(feature = "stream")]
    fn subscribe_frames(&self, request: FrameStreamRequest) -> Result<FrameSubscription>;
    fn thumbnail(&self, display: u32, width: u32, height: u32) -> Result<Vec<u8>>;
    fn rect_diff(&self, frame: u32, rect: ScreenRect) -> f64;
    fn region_diff(&self, frame: u32, x: i32, y: i32, radius: u32, content: bool) -> f64;
    fn inject(&self, input: Input) -> Result<()>;
    fn text(&self, text: String) -> Result<()>;
    fn pointer_position(&self) -> (i32, i32);
    fn keys_held(&self, keys: Vec<u16>) -> bool;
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
