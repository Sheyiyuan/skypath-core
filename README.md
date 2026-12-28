# skypath-core

`skypath-core` is a standalone, Apache-2.0 licensed Rust crate providing Linux desktop primitives — Wayland/XDG Desktop Portal screen capture, lossless raw frames, continuous frame streaming, remote input injection (EIS / Portal D-Bus), window inspection (KWin / X11), AT-SPI accessibility tree queries, and desktop app discovery — without requiring any host runtime or application policy.

## Module Layout

- `backend`: Synchronous, thread-safe `DesktopBackend` trait and session factories (`open`, `screencast`, `desktop`, `screencast_only`).
- `portal/{mod, input}`: Portal worker thread, `SessionConfig` wiring, ScreenCast / RemoteDesktop negotiation, multi-display geometry, and keyboard/pointer/clipboard input handling.
- `video/{mod, buffer, state, stream}`: Single-threaded PipeWire video loop, damage-driven buffer management, frame pool & idle pause scheduling, and bounded drop-oldest frame subscription engine (`stream`).
- `image/{mod, cache, jpeg}`: Pixel `Frame`, lossless zero-copy/cropped `RawFrame`, frame diff cache (`FrameCache`), and optional JPEG encoding (`jpeg`).
- `windows/{mod, kwin, x11, commands}`: Foreground/window listing and activation for KWin and X11.
- `atspi`: AT-SPI accessibility tree and focused field inspection.
- `apps`, `keymap`, `eis`, `clipboard`, `types`, `error`: Installed desktop apps, Linux evdev/keysym helpers, EIS transport, clipboard helpers, shared types, and error definitions.

## System Requirements & Dependencies

- **MSRV**: Rust `1.88` (edition `2024`).
- **Native build dependencies** (when the `capture` feature is enabled): `pkg-config`, `libclang`, and PipeWire development headers (`libpipewire-0.3-dev` >= `0.3.65`, `libspa-0.2-dev` on Debian/Ubuntu; `pipewire` + `clang` on Arch Linux).
- **Optional runtime CLI tools**:
  - `gio` for launching `.desktop` applications (`apps::launch`, falls back to direct `Exec` spawn).
  - `wl-copy` / `wl-paste` (Wayland) or `xclip` / `xsel` (X11) for clipboard-assisted text paste (`input`).
  - `niri`, `hyprctl`, or `swaymsg` when running on those compositors (`windows`).
- **Async runtime note**: `DesktopBackend` is synchronous and thread-safe (async callers should use `spawn_blocking`), whereas `atspi::*` async functions use Tokio timers and require a Tokio runtime.

## Feature Matrix

Default features: `capture`, `windows`, `input`, `atspi`, `jpeg` (100% backward compatible with existing `skypath-core` consumers).

| Feature | Dependencies / Enables | Purpose |
| --- | --- | --- |
| `capture` | `tokio`, `ashpd`, `pipewire`, `futures-util`, `zbus` | ScreenCast portal, PipeWire video loop, `RawFrame` capture, thumbnails, pixel diff |
| `stream` | `capture` | Continuous multi-subscriber frame streaming (`subscribe_frames`, `FrameSubscription`) |
| `jpeg` | `capture`, `jpeg-encoder` | Resampled JPEG capture (`DesktopBackend::capture`) |
| `input` | `capture`, `reis`, `xkeysym`, `libc`, `ashpd/remote_desktop` | RemoteDesktop + EIS/D-Bus pointer & keyboard injection, clipboard paste |
| `windows` | `tokio`, `zbus`, `x11rb`, `serde_json` | KWin / X11 window enumeration, foreground tracking, activation |
| `atspi` | `tokio`, `zbus`, `atspi-common`, `futures-util` | AT-SPI accessibility tree and focused field inspection |

### Recommended Combinations

- **Full desktop control (default)**: `skypath-core = "0.1"`
- **Full desktop + live streaming**: `features = ["capture", "stream", "windows", "input", "atspi", "jpeg"]` (or `--all-features`)
- **Read-only screen capture + live streaming (no input/JPEG/AT-SPI)**: `default-features = false, features = ["stream", "windows"]`
- **Minimal lossless screenshot only**: `default-features = false, features = ["capture"]`
- **Pure types / app discovery only**: `default-features = false`

## Usage

### Lossless Raw Capture (`capture`)

```rust
use skypath_core::{CursorMode, RawCaptureRequest, SessionConfig, screencast};

let config = SessionConfig::screencast()
    .with_cursor_mode(CursorMode::Embedded);
let backend = screencast(config)?;

let shot = backend.capture_raw(RawCaptureRequest {
    display: 0,
    crop: None, // Fullscreen is zero-copy (`shot.frame.is_zero_copy() == true`)
    keep_frame: None,
})?;
println!(
    "{}x{} {:?} (zero_copy={})",
    shot.frame.width(),
    shot.frame.height(),
    shot.frame.format(),
    shot.frame.is_zero_copy(),
);
```

### Continuous Frame Streaming (`stream`)

```rust
use skypath_core::{FrameStreamRequest, SessionConfig, StreamRecvError, screencast};
use std::time::Duration;

let backend = screencast(SessionConfig::screencast().with_max_fps(60))?;
let sub = backend.subscribe_frames(
    FrameStreamRequest::new(0)
        .with_max_fps(60)
        .with_queue_capacity(4),
)?;

match sub.recv_timeout(Duration::from_secs(1)) {
    Ok(frame) => {
        println!(
            "seq={} {}x{} dropped_before={}",
            frame.seq,
            frame.frame.width(),
            frame.frame.height(),
            frame.dropped_before,
        );
    }
    Err(StreamRecvError::Timeout) => {}
    Err(StreamRecvError::Closed) => {}
}
```

## Runnable Examples

```bash
# Lossless raw screenshot (optionally dump binary PPM P6 and reuse portal restore token)
cargo run --example raw_shot -- --display 0 --cursor --token-file /tmp/skypath.token --out /tmp/shot.ppm

# Continuous frame stream benchmark (requires the `stream` feature)
cargo run --features stream --example stream_bench -- --display 0 --fps 60 --secs 5 --queue 4 --token-file /tmp/skypath.token
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE-APACHE).
