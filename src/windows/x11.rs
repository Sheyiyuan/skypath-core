//! EWMH for native X11 sessions only. Never infer Wayland focus from XWayland.
use super::{Row, WindowInfo, unavailable};
use crate::{Result, ScreenRect};
use x11rb::{connection::Connection, protocol::xproto::*, rust_connection::RustConnection};

x11rb::atom_manager! {
    Atoms: AtomCookies {
        _NET_CLIENT_LIST_STACKING, _NET_ACTIVE_WINDOW, _NET_WM_NAME, _NET_WM_PID,
        _NET_WM_STATE, _NET_WM_STATE_HIDDEN, _NET_WM_DESKTOP, _NET_CURRENT_DESKTOP,
        _NET_FRAME_EXTENTS, _NET_WM_WINDOW_TYPE, _NET_WM_WINDOW_TYPE_DESKTOP, _NET_WM_WINDOW_TYPE_DOCK,
    }
}

struct Session {
    conn: RustConnection,
    atoms: Atoms,
    root: Window,
}

impl Session {
    fn open() -> Result<Self> {
        let (conn, screen) = x11rb::connect(None).map_err(unavailable)?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn)
            .map_err(unavailable)?
            .reply()
            .map_err(unavailable)?;
        Ok(Self { conn, atoms, root })
    }

    fn property(&self, window: Window, atom: Atom) -> Result<GetPropertyReply> {
        self.conn
            .get_property(false, window, atom, AtomEnum::ANY, 0, 65536)
            .map_err(unavailable)?
            .reply()
            .map_err(unavailable)
    }

    fn values(&self, window: Window, atom: Atom) -> Vec<u32> {
        self.property(window, atom)
            .ok()
            .and_then(|r| Some(r.value32()?.collect()))
            .unwrap_or_default()
    }

    fn string(&self, window: Window, atom: Atom) -> String {
        self.property(window, atom)
            .map(|r| {
                String::from_utf8_lossy(&r.value)
                    .trim_end_matches('\0')
                    .to_owned()
            })
            .unwrap_or_default()
    }

    fn window(&self, id: Window, active: Option<u32>, desktop: Option<u32>) -> Option<Row> {
        let a = &self.atoms;
        let kind = self.values(id, a._NET_WM_WINDOW_TYPE);
        if kind.contains(&a._NET_WM_WINDOW_TYPE_DESKTOP)
            || kind.contains(&a._NET_WM_WINDOW_TYPE_DOCK)
        {
            return None;
        }
        let g = self.conn.get_geometry(id).ok()?.reply().ok()?;
        let pos = self
            .conn
            .translate_coordinates(id, self.root, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        let extents = self.values(id, a._NET_FRAME_EXTENTS);
        let [left, right, top, bottom] = <[u32; 4]>::try_from(extents).unwrap_or_default();
        let visible = self
            .values(id, a._NET_WM_DESKTOP)
            .first()
            .is_none_or(|&d| d == u32::MAX || desktop.is_none_or(|current| current == d));
        let class = self.string(id, AtomEnum::WM_CLASS.into());
        let (instance, class) = class.split_once('\0').unwrap_or(("", &class));
        let mut title = self.string(id, a._NET_WM_NAME);
        if title.is_empty() {
            title = self.string(id, AtomEnum::WM_NAME.into());
        }
        Some(Row {
            native: id.to_string(),
            info: WindowInfo {
                title,
                app_id: instance.into(),
                wm_class: class.into(),
                pid: self.values(id, a._NET_WM_PID).first().copied(),
                focused: active == Some(id),
                minimized: self
                    .values(id, a._NET_WM_STATE)
                    .contains(&a._NET_WM_STATE_HIDDEN),
                bounds: visible.then_some(ScreenRect {
                    x: i32::from(pos.dst_x).saturating_sub_unsigned(left),
                    y: i32::from(pos.dst_y).saturating_sub_unsigned(top),
                    width: u32::from(g.width)
                        .saturating_add(left)
                        .saturating_add(right),
                    height: u32::from(g.height)
                        .saturating_add(top)
                        .saturating_add(bottom),
                }),
                ..Default::default()
            },
        })
    }
}

pub(super) fn list() -> Result<Vec<Row>> {
    let s = Session::open()?;
    let stack = s.property(s.root, s.atoms._NET_CLIENT_LIST_STACKING)?;
    let ids = stack
        .value32()
        .ok_or_else(|| unavailable("X11 WM lacks EWMH stacking list"))?;
    let active = s
        .values(s.root, s.atoms._NET_ACTIVE_WINDOW)
        .first()
        .copied();
    let desktop = s
        .values(s.root, s.atoms._NET_CURRENT_DESKTOP)
        .first()
        .copied();
    let mut rows: Vec<_> = ids.filter_map(|id| s.window(id, active, desktop)).collect();
    rows.reverse();
    Ok(rows)
}

pub(super) fn activate(id: u32) -> Result<()> {
    let s = Session::open()?;
    let event = ClientMessageEvent::new(
        32,
        id,
        s.atoms._NET_ACTIVE_WINDOW,
        [2, x11rb::CURRENT_TIME, 0, 0, 0],
    );
    s.conn
        .send_event(
            false,
            s.root,
            EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT,
            event,
        )
        .map_err(unavailable)?
        .check()
        .map_err(unavailable)
}
