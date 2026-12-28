#[cfg(feature = "capture")]
use crate::image::RawFrame;
#[cfg(feature = "stream")]
use crate::video::FrameStreamOptions;
use serde::{Deserialize, Serialize};
#[cfg(feature = "capture")]
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub window_focus_tracking: bool,
    pub global_pointer_position: bool,
    pub global_user_input_watch: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}
impl ScreenRect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x
            && y >= self.y
            && x.abs_diff(self.x) < self.width
            && y.abs_diff(self.y) < self.height
    }
    pub fn intersection(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = |r: Self| r.x as i64 + r.width as i64;
        let bottom = |r: Self| r.y as i64 + r.height as i64;
        let width = right(self).min(right(other)) - x as i64;
        let height = bottom(self).min(bottom(other)) - y as i64;
        (width > 0 && height > 0).then_some(Self {
            x,
            y,
            width: width as u32,
            height: height as u32,
        })
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayInfo {
    pub index: u32,
    pub primary: bool,
    #[serde(flatten)]
    pub rect: ScreenRect,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub scale: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct CaptureRequest {
    pub display: u32,
    pub image_width: u32,
    pub image_height: u32,
    pub quality: u8,
    pub crop: Option<ScreenRect>,
    pub keep_frame: Option<u32>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureOutput {
    #[serde(flatten)]
    pub rect: ScreenRect,
    #[serde(skip)]
    pub jpeg: Vec<u8>,
    pub frame_id: u32,
    pub image_width: u32,
    pub image_height: u32,
    pub captured_at_ms: u64,
    pub capture_ms: f64,
    pub encode_ms: f64,
}

#[cfg(feature = "capture")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorMode {
    #[default]
    Hidden,
    Embedded,
    Metadata,
}

#[cfg(feature = "capture")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionConfig {
    pub read_only: bool,
    pub max_fps: Option<u32>,
    pub idle_timeout: Option<Duration>,
    pub cursor_mode: CursorMode,
    pub debug_stats: Option<bool>,
}

#[cfg(feature = "capture")]
impl SessionConfig {
    pub fn desktop() -> Self {
        Self::default()
    }

    pub fn screencast() -> Self {
        Self {
            read_only: true,
            ..Self::default()
        }
    }

    pub fn with_max_fps(mut self, max_fps: u32) -> Self {
        self.max_fps = Some(max_fps);
        self
    }

    pub fn with_idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = Some(idle_timeout);
        self
    }

    pub fn with_cursor_mode(mut self, cursor_mode: CursorMode) -> Self {
        self.cursor_mode = cursor_mode;
        self
    }

    pub fn with_debug_stats(mut self, debug_stats: bool) -> Self {
        self.debug_stats = Some(debug_stats);
        self
    }
}

#[cfg(feature = "capture")]
#[derive(Debug, Clone, Copy, Default)]
pub struct RawCaptureRequest {
    pub display: u32,
    pub crop: Option<ScreenRect>,
    pub keep_frame: Option<u32>,
}

#[cfg(feature = "capture")]
#[derive(Debug)]
pub struct RawCaptureOutput {
    pub rect: ScreenRect,
    pub frame: RawFrame,
    pub frame_id: u32,
    pub captured_at_ms: u64,
    pub capture_ms: f64,
}

#[cfg(feature = "stream")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameStreamRequest {
    pub display: u32,
    pub options: FrameStreamOptions,
}

#[cfg(feature = "stream")]
impl FrameStreamRequest {
    pub fn new(display: u32) -> Self {
        Self {
            display,
            options: FrameStreamOptions::default(),
        }
    }

    pub fn with_max_fps(mut self, max_fps: u32) -> Self {
        self.options.max_fps = Some(max_fps);
        self
    }

    pub fn with_queue_capacity(mut self, queue_capacity: usize) -> Self {
        self.options.queue_capacity = queue_capacity;
        self
    }
}

#[derive(Default, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiElement {
    #[serde(flatten)]
    pub rect: ScreenRect,
    #[serde(rename = "type")]
    pub role: String,
    pub name: String,
    pub enabled: bool,
    pub invoke: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub password: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toggle: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    pub focused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_count: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
}
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForegroundTree {
    pub has_window: bool,
    pub timed_out: bool,
    pub truncated: bool,
    pub title: String,
    #[serde(skip)]
    pub class: String,
    pub elements: Vec<UiElement>,
}
#[derive(Debug, Default, Serialize)]
pub struct Window {
    pub title: String,
    pub class: String,
    pub bounds: Option<ScreenRect>,
    pub id: u32,
}
#[derive(Debug, Serialize)]
pub struct FocusedField {
    pub name: String,
    pub value: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct InstalledApp {
    pub name: String,
    pub id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u16)]
pub enum MouseButton {
    Left = 0x110,
    Right = 0x111,
    Middle = 0x112,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Move(i32, i32),
    Button(MouseButton, bool),
    Wheel(i32, i32),
    Key(u16, bool),
    Keysym(u32, bool),
}

#[cfg(all(test, feature = "capture"))]
mod tests {
    use super::*;

    #[test]
    fn session_config_builders_and_defaults() {
        let def = SessionConfig::default();
        assert!(!def.read_only);
        assert_eq!(def.max_fps, None);
        assert_eq!(def.idle_timeout, None);
        assert_eq!(def.cursor_mode, CursorMode::Hidden);
        assert_eq!(def.debug_stats, None);
        assert_eq!(SessionConfig::desktop(), def);

        let sc = SessionConfig::screencast()
            .with_max_fps(60)
            .with_idle_timeout(Duration::from_secs(10))
            .with_cursor_mode(CursorMode::Embedded)
            .with_debug_stats(true);
        assert!(sc.read_only);
        assert_eq!(sc.max_fps, Some(60));
        assert_eq!(sc.idle_timeout, Some(Duration::from_secs(10)));
        assert_eq!(sc.cursor_mode, CursorMode::Embedded);
        assert_eq!(sc.debug_stats, Some(true));
    }

    #[cfg(feature = "stream")]
    #[test]
    fn frame_stream_request_builders() {
        let req = FrameStreamRequest::new(1)
            .with_max_fps(30)
            .with_queue_capacity(8);
        assert_eq!(req.display, 1);
        assert_eq!(req.options.max_fps, Some(30));
        assert_eq!(req.options.queue_capacity, 8);
    }
}

#[cfg(all(test, feature = "windows"))]
mod wire_schema_tests {
    use super::*;
    use crate::apps::LaunchOutcome;
    use crate::windows::WindowInfo;
    use serde_json::{Value, json};

    #[test]
    fn public_wire_schema_snapshot() {
        let caps = serde_json::to_value(Capabilities {
            window_focus_tracking: true,
            global_pointer_position: false,
            global_user_input_watch: false,
        })
        .unwrap();
        assert_eq!(
            caps,
            json!({
                "windowFocusTracking": true,
                "globalPointerPosition": false,
                "globalUserInputWatch": false,
            })
        );

        let rect = ScreenRect {
            x: -10,
            y: 20,
            width: 1920,
            height: 1080,
        };
        let display = serde_json::to_value(DisplayInfo {
            index: 0,
            primary: true,
            rect,
            pixel_width: 3840,
            pixel_height: 2160,
            scale: 2.0,
        })
        .unwrap();
        assert_eq!(
            display,
            json!({
                "index": 0,
                "primary": true,
                "x": -10,
                "y": 20,
                "width": 1920,
                "height": 1080,
                "pixelWidth": 3840,
                "pixelHeight": 2160,
                "scale": 2.0,
            })
        );

        let shot = serde_json::to_value(CaptureOutput {
            rect,
            jpeg: vec![0xff, 0xd8],
            frame_id: 7,
            image_width: 960,
            image_height: 540,
            captured_at_ms: 1234,
            capture_ms: 1.5,
            encode_ms: 2.5,
        })
        .unwrap();
        assert!(shot.get("jpeg").is_none());
        assert_eq!(shot["frameId"], 7);
        assert_eq!(shot["imageWidth"], 960);
        assert_eq!(shot["imageHeight"], 540);
        assert_eq!(shot["x"], -10);
        assert_eq!(shot["width"], 1920);

        let element = serde_json::to_value(UiElement {
            rect,
            role: "push button".into(),
            name: "Save".into(),
            enabled: true,
            invoke: true,
            value: None,
            password: false,
            toggle: Some("on"),
            selected: None,
            focused: true,
            selected_text: None,
            selection_count: None,
            selection_truncated: None,
            expanded: None,
        })
        .unwrap();
        assert_eq!(element["type"], "push button");
        assert_eq!(element["toggle"], "on");
        assert!(element.get("value").is_none());
        assert!(element.get("selected").is_none());

        let tree = serde_json::to_value(ForegroundTree {
            has_window: true,
            timed_out: false,
            truncated: false,
            title: "Demo".into(),
            class: "demo.app".into(),
            elements: Vec::new(),
        })
        .unwrap();
        assert!(tree.get("class").is_none());
        assert_eq!(tree["hasWindow"], true);

        let info = serde_json::to_value(WindowInfo {
            id: 42,
            app_id: "org.example.App".into(),
            wm_class: "App".into(),
            title: "Main".into(),
            pid: Some(123),
            bounds: Some(rect),
            focused: true,
            minimized: false,
        })
        .unwrap();
        assert_eq!(info["appId"], "org.example.App");
        assert_eq!(info["wmClass"], "App");

        assert_eq!(
            serde_json::to_value(MouseButton::Left).unwrap(),
            Value::String("left".into())
        );
        assert_eq!(
            serde_json::from_str::<MouseButton>("\"right\"").unwrap(),
            MouseButton::Right
        );
        assert_eq!(
            serde_json::to_value(LaunchOutcome::Activated).unwrap(),
            Value::String("activated".into())
        );
    }
}
