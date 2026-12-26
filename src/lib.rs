//! Linux desktop primitives. No host runtime or application policy is required.
pub mod apps;
#[cfg(feature = "atspi")]
pub mod atspi;
#[cfg(feature = "capture")]
pub mod backend;
#[cfg(feature = "input")]
mod clipboard;
#[cfg(feature = "input")]
mod eis;
pub mod error;
#[cfg(feature = "capture")]
pub mod image;
#[cfg(feature = "input")]
pub mod keymap;
#[cfg(feature = "capture")]
mod portal;
pub mod types;
#[cfg(feature = "capture")]
mod video;
#[cfg(feature = "windows")]
pub mod windows;

#[cfg(feature = "input")]
pub use backend::desktop;
#[cfg(feature = "capture")]
pub use backend::{DesktopBackend, open, screencast, screencast_only};
pub use error::{Error, Result};
#[cfg(feature = "capture")]
pub use image::{Format, Frame, PixelFormat, RawFrame};
pub use types::*;
#[cfg(feature = "stream")]
pub use video::{FrameStreamOptions, FrameSubscription, StreamFrame, StreamRecvError, StreamStats};
