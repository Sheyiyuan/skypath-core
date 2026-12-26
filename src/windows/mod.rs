//! Session-specific top-level windows. Only public ids cross the host boundary.
mod commands;
mod kwin;
mod x11;

use crate::{Error, Result, ScreenRect, Window};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    env,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    #[serde(default)]
    pub id: u64,
    pub app_id: String,
    pub wm_class: String,
    pub title: String,
    pub pid: Option<u32>,
    /// Global logical coordinates, absent when unknown or on a different desktop.
    pub bounds: Option<ScreenRect>,
    pub focused: bool,
    pub minimized: bool,
}

pub trait WindowManager: Send + Sync {
    /// Topmost first, or most recently focused first where stacking is unavailable.
    fn list(&self) -> Result<Vec<WindowInfo>>;
    fn activate(&self, id: u64) -> Result<()>;
    fn name(&self) -> &'static str;
}

fn unavailable(e: impl std::fmt::Display) -> Error {
    Error::Unavailable(e.to_string())
}

// Keep the original id for dispatch, even when the host only sees a 32-bit hash.
#[derive(Deserialize)]
struct Row {
    native: String,
    #[serde(flatten)]
    info: WindowInfo,
}

fn public_id(key: &str) -> u64 {
    let hash = || {
        key.bytes().fold(2166136261u32, |v, b| {
            (v ^ u32::from(b)).wrapping_mul(16777619)
        })
    };
    key.parse::<u32>()
        .ok()
        .filter(|&id| id != 0)
        .unwrap_or_else(hash)
        .max(1)
        .into()
}

#[derive(Clone, Copy)]
enum Backend {
    Kwin,
    Niri,
    Hyprland,
    Sway,
    X11,
}
impl Backend {
    fn detect() -> Option<Self> {
        let present = |name| env::var_os(name).is_some_and(|s| !s.is_empty());
        if env::var("XDG_SESSION_TYPE").as_deref() == Ok("x11") {
            return Some(Self::X11);
        }
        if present("NIRI_SOCKET") {
            return Some(Self::Niri);
        }
        if present("HYPRLAND_INSTANCE_SIGNATURE") {
            return Some(Self::Hyprland);
        }
        if present("SWAYSOCK") {
            return Some(Self::Sway);
        }
        let kde = ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP"]
            .iter()
            .any(|k| {
                env::var(k).is_ok_and(|v| {
                    v.split(':')
                        .any(|s| s.eq_ignore_ascii_case("KDE") || s.eq_ignore_ascii_case("plasma"))
                })
            });
        kde.then_some(Self::Kwin)
    }

    fn snapshot(self) -> Result<Snapshot> {
        let mut rows = match self {
            Self::Kwin => kwin::list()?,
            Self::X11 => x11::list()?,
            other => commands::list(other)?,
        };
        let mut ids = HashSet::new();
        for row in &mut rows {
            row.info.id = public_id(&row.native);
            if row.native.is_empty() || !ids.insert(row.info.id) {
                return Err(unavailable("ambiguous window identity"));
            }
        }
        Ok(Snapshot {
            rows,
            at: Instant::now(),
        })
    }
}

struct Snapshot {
    rows: Vec<Row>,
    at: Instant,
}

struct Manager {
    backend: Backend,
    cache: Mutex<Option<Snapshot>>,
}

impl Snapshot {
    fn fresh(&self) -> bool {
        self.at.elapsed() < Duration::from_millis(125)
    }

    fn native(&self, id: u64) -> Option<&str> {
        self.rows
            .iter()
            .find(|row| row.info.id == id)
            .map(|row| row.native.as_str())
    }
}

// A separate CLI process may have seen a window opened during our cache lifetime.
fn resolve(
    cache: &mut Option<Snapshot>,
    id: u64,
    refresh: impl FnOnce() -> Result<Snapshot>,
) -> Result<String> {
    if let Some(snapshot) = cache.as_ref()
        && snapshot.fresh()
        && let Some(native) = snapshot.native(id)
    {
        return Ok(native.to_owned());
    }
    cache
        .insert(refresh()?)
        .native(id)
        .map(str::to_owned)
        .ok_or_else(|| Error::Invalid("unknown window id".into()))
}

impl Manager {
    fn read<'a>(&self, cache: &'a mut Option<Snapshot>) -> Result<&'a [Row]> {
        if cache.as_ref().is_none_or(|s| !s.fresh()) {
            *cache = Some(self.backend.snapshot()?);
        }
        Ok(&cache.as_ref().unwrap().rows)
    }
}

impl WindowManager for Manager {
    fn name(&self) -> &'static str {
        match self.backend {
            Backend::Kwin => "kwin",
            Backend::Niri => "niri",
            Backend::Hyprland => "hyprland",
            Backend::Sway => "sway",
            Backend::X11 => "x11",
        }
    }
    fn list(&self) -> Result<Vec<WindowInfo>> {
        let mut cache = self.cache.lock().map_err(unavailable)?;
        Ok(self
            .read(&mut cache)?
            .iter()
            .map(|r| r.info.clone())
            .collect())
    }
    fn activate(&self, id: u64) -> Result<()> {
        let mut cache = self.cache.lock().map_err(unavailable)?;
        let native = resolve(&mut cache, id, || self.backend.snapshot())?;
        *cache = None;
        match self.backend {
            Backend::Kwin => kwin::activate(&native)?,
            Backend::X11 => x11::activate(native.parse().map_err(unavailable)?)?,
            other => commands::activate(other, &native)?,
        }
        // A successful request alone doesn't imply that the compositor allowed focus.
        let deadline = Instant::now() + Duration::from_millis(300);
        loop {
            let snapshot = self.backend.snapshot()?;
            if snapshot
                .rows
                .iter()
                .any(|r| r.native == native && r.info.focused)
            {
                *cache = Some(snapshot);
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(unavailable("window did not receive focus"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

static SESSION: OnceLock<Result<Manager>> = OnceLock::new();

fn session() -> Result<&'static Manager> {
    SESSION
        .get_or_init(|| {
            let backend =
                Backend::detect().ok_or_else(|| unavailable("unsupported window manager"))?;
            // Probe the actual interface, not just the session name.
            let cache = Mutex::new(Some(backend.snapshot()?));
            Ok(Manager { backend, cache })
        })
        .as_ref()
        .map_err(|e| match e {
            Error::Unavailable(reason) => Error::Unavailable(reason.clone()),
            Error::Timeout(op) => Error::Timeout(op),
            _ => unavailable(e),
        })
}

pub fn manager() -> Option<&'static dyn WindowManager> {
    session().ok().map(|m| m as _)
}
pub fn list() -> Result<Vec<WindowInfo>> {
    session()?.list()
}
pub fn activate(id: u64) -> Result<()> {
    session()?.activate(id)
}
fn focused_window(rows: &[Row]) -> Option<Window> {
    let w = &rows.iter().find(|r| r.info.focused)?.info;
    Some(Window {
        id: w.id as u32,
        title: w.title.clone(),
        class: if w.wm_class.is_empty() {
            w.app_id.clone()
        } else {
            w.wm_class.clone()
        },
        bounds: w.bounds,
    })
}
pub fn foreground() -> Option<Window> {
    let manager = session().ok()?;
    let mut cache = manager.cache.lock().ok()?;
    focused_window(manager.read(&mut cache).ok()?)
}
pub fn foreground_fresh() -> Option<Window> {
    let manager = session().ok()?;
    let mut cache = manager.cache.lock().ok()?;
    let snapshot = manager.backend.snapshot().ok()?;
    let win = focused_window(&snapshot.rows);
    *cache = Some(snapshot);
    win
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_refreshes_a_missing_id_once() {
        let snapshot = |id| Snapshot {
            at: Instant::now(),
            rows: vec![Row {
                native: format!("native-{id}"),
                info: WindowInfo {
                    id,
                    ..Default::default()
                },
            }],
        };
        let mut cache = Some(snapshot(1));
        assert_eq!(
            resolve(&mut cache, 2, || Ok(snapshot(2))).unwrap(),
            "native-2"
        );
        assert!(matches!(
            resolve(&mut cache, 3, || Ok(snapshot(2))),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            resolve(&mut cache, 3, || Err(Error::Timeout("list"))),
            Err(Error::Timeout(_))
        ));
    }

    #[test]
    fn ids_fit_the_host_and_never_use_the_no_focus_sentinel() {
        assert_eq!(public_id("42"), 42);
        assert_ne!(public_id("0"), public_id("1"));
        for key in [
            "0",
            "18446744073709551615",
            "0x123456abcdef",
            "{a3b71e0e-5386-4049-ae10-312e517cac7d}",
        ] {
            let id = public_id(key);
            assert!((1..=u64::from(u32::MAX)).contains(&id));
            assert_eq!(public_id(key), id);
        }
    }
}
