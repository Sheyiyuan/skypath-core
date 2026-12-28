//! Standalone Linux desktop primitives without any host runtime or application policy.
//!
//! `skypath-core` provides feature-gated building blocks for Wayland/X11 desktop tools:
//! - `capture`: XDG Desktop Portal ScreenCast + PipeWire video loop, lossless [`RawFrame`]
//!   captures, grayscale thumbnails, and cached pixel diffing.
//! - `stream`: Bounded drop-oldest multi-subscriber frame streaming ([`FrameSubscription`]).
//! - `jpeg`: Resampled JPEG screenshot encoding.
//! - `input`: RemoteDesktop portal + EIS / D-Bus pointer and keyboard injection.
//! - `windows`: Top-level window enumeration and activation (KWin 6, niri, Hyprland, Sway, X11).
//! - `atspi`: AT-SPI2 accessibility tree and focused field queries (requires a Tokio runtime).
//! - Always enabled: XDG `.desktop` app discovery (`apps`), shared wire types (`types`), and
//!   [`Error`].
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
