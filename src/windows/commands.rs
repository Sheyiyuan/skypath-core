//! Compositor IPC via fixed argv. Never forward arbitrary criteria or shell text.
use super::{Backend, Row, WindowInfo, unavailable};
use crate::{Error, Result, ScreenRect};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    collections::HashMap,
    io::Read,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn run(program: &'static str, args: &[&str]) -> Result<Vec<u8>> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    // Drain large trees concurrently with the deadline check.
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(16 << 20).read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(unavailable(format!("{program}: {status}")));
            }
            return reader
                .join()
                .map_err(|_| unavailable(program))?
                .map_err(Into::into);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Timeout(program));
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn parse<T: DeserializeOwned>(data: &[u8]) -> Result<T> {
    serde_json::from_slice(data).map_err(unavailable)
}

pub(super) fn list(backend: Backend) -> Result<Vec<Row>> {
    match backend {
        Backend::Niri => {
            let data = run("niri", &["msg", "--json", "windows"])?;
            let focus = run("niri", &["msg", "--json", "focused-window"])?;
            // A tile's origin is workspace-relative. Older niri versions omit it.
            let workspaces = run("niri", &["msg", "--json", "workspaces"]).unwrap_or_default();
            let outputs = run("niri", &["msg", "--json", "outputs"]).unwrap_or_default();
            niri(&data, &focus, &workspaces, &outputs)
        }
        Backend::Hyprland => hypr(
            &run("hyprctl", &["-j", "clients"])?,
            &run("hyprctl", &["-j", "monitors"])?,
            &run("hyprctl", &["-j", "activewindow"])?,
        ),
        Backend::Sway => sway(&run("swaymsg", &["-t", "get_tree", "-r"])?),
        _ => unreachable!(),
    }
}

pub(super) fn activate(backend: Backend, key: &str) -> Result<()> {
    match backend {
        Backend::Niri => {
            let id: u64 = key.parse().map_err(unavailable)?;
            run(
                "niri",
                &["msg", "action", "focus-window", "--id", &id.to_string()],
            )?;
        }
        Backend::Hyprland => {
            let addr = address(key)?;
            let reply = run(
                "hyprctl",
                &["dispatch", "focuswindow", &format!("address:{addr:#x}")],
            )?;
            if reply.trim_ascii() != b"ok" {
                return Err(unavailable("hyprctl refused focus"));
            }
        }
        Backend::Sway => {
            let id: u64 = key.parse().map_err(unavailable)?;
            run("swaymsg", &[&format!("[con_id={id}] focus")])?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

#[derive(Deserialize)]
struct Niri {
    id: u64,
    app_id: Option<String>,
    title: Option<String>,
    pid: Option<u32>,
    workspace_id: Option<u64>,
    layout: Option<Layout>,
    focus_timestamp: Option<Timestamp>,
}
#[derive(Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Timestamp {
    secs: u64,
    nanos: u32,
}
#[derive(Deserialize)]
struct Layout {
    tile_pos_in_workspace_view: Option<[f64; 2]>,
    tile_size: [f64; 2],
}
#[derive(Deserialize)]
struct Workspace {
    id: u64,
    is_active: bool,
    output: Option<String>,
}
#[derive(Deserialize)]
struct Output {
    logical: Option<ScreenRect>,
}

fn niri(data: &[u8], focus: &[u8], workspaces: &[u8], outputs: &[u8]) -> Result<Vec<Row>> {
    let focused = parse::<Option<Niri>>(focus)?.map(|w| w.id);
    let outputs = parse::<HashMap<String, Output>>(outputs).unwrap_or_default();
    let workspaces = parse::<Vec<Workspace>>(workspaces).unwrap_or_default();
    let bounds = |w: &Niri| {
        let id = w.workspace_id?;
        let ws = workspaces.iter().find(|ws| ws.id == id && ws.is_active)?;
        let output = outputs.get(ws.output.as_ref()?)?.logical?;
        let layout = w.layout.as_ref()?;
        let [x, y] = layout.tile_pos_in_workspace_view?;
        ScreenRect {
            x: output.x.saturating_add(x.round() as i32),
            y: output.y.saturating_add(y.round() as i32),
            width: layout.tile_size[0].round() as u32,
            height: layout.tile_size[1].round() as u32,
        }
        .intersection(output)
    };
    let mut windows = parse::<Vec<Niri>>(data)?;
    windows.sort_by(|a, b| {
        (Some(b.id) == focused, &b.focus_timestamp)
            .cmp(&(Some(a.id) == focused, &a.focus_timestamp))
    });
    Ok(windows
        .into_iter()
        .map(|w| Row {
            native: w.id.to_string(),
            info: WindowInfo {
                bounds: bounds(&w),
                focused: Some(w.id) == focused,
                title: w.title.unwrap_or_default(),
                app_id: w.app_id.unwrap_or_default(),
                pid: w.pid,
                ..Default::default()
            },
        })
        .collect())
}

fn address(value: &str) -> Result<u64> {
    value
        .strip_prefix("0x")
        .and_then(|s| u64::from_str_radix(s, 16).ok())
        .filter(|&a| a != 0)
        .ok_or_else(|| unavailable("invalid Hyprland address"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Client {
    address: String,
    title: String,
    class: String,
    initial_class: Option<String>,
    pid: Option<i32>,
    at: [i32; 2],
    size: [u32; 2],
    hidden: bool,
    mapped: bool,
    workspace: WorkspaceId,
    pinned: Option<bool>,
    #[serde(rename = "focusHistoryID")]
    history: i32,
}
#[derive(Deserialize)]
struct WorkspaceId {
    id: i64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Monitor {
    active_workspace: WorkspaceId,
    special_workspace: Option<WorkspaceId>,
}

#[derive(Deserialize)]
struct ActiveWindow {
    address: Option<String>,
}

fn hypr(data: &[u8], monitors: &[u8], active: &[u8]) -> Result<Vec<Row>> {
    // Hyprland reports an empty object when no client owns keyboard focus.
    let active = parse::<Option<ActiveWindow>>(active)?
        .and_then(|w| w.address)
        .filter(|s| !s.is_empty() && s != "0x0")
        .map(|s| address(&s))
        .transpose()?;
    let mut clients = parse::<Vec<Client>>(data)?;
    let monitors = parse::<Vec<Monitor>>(monitors)?;
    clients.sort_by_key(|c| c.history as u32); // -1 means never focused
    clients
        .into_iter()
        .filter(|c| c.mapped)
        .map(|c| {
            let visible = c.pinned == Some(true)
                || monitors.iter().any(|m| {
                    m.active_workspace.id == c.workspace.id
                        || m.special_workspace
                            .as_ref()
                            .is_some_and(|s| s.id != 0 && s.id == c.workspace.id)
                });
            let addr = address(&c.address)?;
            Ok(Row {
                native: format!("{addr:#x}"),
                info: WindowInfo {
                    focused: active == Some(addr),
                    minimized: c.hidden,
                    pid: c.pid.filter(|p| *p > 0).map(|p| p as u32),
                    title: c.title,
                    app_id: c.initial_class.unwrap_or_default(),
                    wm_class: c.class,
                    bounds: visible.then_some(ScreenRect {
                        x: c.at[0],
                        y: c.at[1],
                        width: c.size[0],
                        height: c.size[1],
                    }),
                    ..Default::default()
                },
            })
        })
        .collect()
}

#[derive(Deserialize)]
struct Node {
    id: u64,
    name: Option<String>,
    app_id: Option<String>,
    pid: Option<i32>,
    window_properties: Option<Properties>,
    focused: Option<bool>,
    visible: Option<bool>,
    rect: Option<ScreenRect>,
    scratchpad_state: Option<String>,
    #[serde(default)]
    focus: Vec<u64>,
    #[serde(default)]
    nodes: Vec<Node>,
    #[serde(default)]
    floating_nodes: Vec<Node>,
}
#[derive(Deserialize)]
struct Properties {
    class: Option<String>,
    instance: Option<String>,
}

fn sway(data: &[u8]) -> Result<Vec<Row>> {
    fn visit(mut node: Node, rows: &mut Vec<Row>) {
        if node.app_id.is_some()
            || node.window_properties.is_some()
            || node.pid.is_some_and(|p| p > 0)
        {
            let props = node.window_properties;
            rows.push(Row {
                native: node.id.to_string(),
                info: WindowInfo {
                    app_id: node
                        .app_id
                        .or_else(|| props.as_ref()?.instance.clone())
                        .unwrap_or_default(),
                    wm_class: props.and_then(|p| p.class).unwrap_or_default(),
                    title: node.name.unwrap_or_default(),
                    pid: node.pid.filter(|p| *p > 0).map(|p| p as u32),
                    focused: node.focused == Some(true),
                    bounds: node.rect.filter(|_| node.visible != Some(false)),
                    minimized: node.visible == Some(false)
                        && node.scratchpad_state.is_some_and(|s| s != "none"),
                    ..Default::default()
                },
            });
        }
        for group in [&mut node.floating_nodes, &mut node.nodes] {
            group.sort_by_key(|w| {
                node.focus
                    .iter()
                    .position(|&id| id == w.id)
                    .unwrap_or(usize::MAX)
            });
            for child in group.drain(..) {
                visit(child, rows);
            }
        }
    }
    let mut rows = Vec::new();
    visit(parse(data)?, &mut rows);
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn niri_focus_and_output_relative_layout() {
        let data=br#"[{"id":3},{"id":4,"app_id":"kitty","workspace_id":1,"layout":{"tile_pos_in_workspace_view":[8.5,4],"tile_size":[300,200]}},{"id":6,"focus_timestamp":{"secs":2,"nanos":1}}]"#;
        let rows = niri(
            data,
            br#"{"id":4}"#,
            br#"[{"id":1,"output":"DP-1","is_active":true}]"#,
            br#"{"DP-1":{"logical":{"x":-1080,"y":0,"width":1080,"height":900}}}"#,
        )
        .unwrap();
        assert!(rows[0].info.focused);
        assert_eq!(rows[0].info.bounds.unwrap().x, -1071);
        assert_eq!(rows[1].native, "6");
        assert!(rows[1].info.bounds.is_none());
    }
    #[test]
    fn hypr_addresses_and_focus_history() {
        let clients = br#"[
            {"address":"0xabc","class":"A","title":"a","mapped":true,"hidden":false,"at":[0,0],"size":[100,200],"workspace":{"id":1},"focusHistoryID":1},
            {"address":"0x123456789","class":"B","title":"b","mapped":true,"hidden":false,"at":[-900,0],"size":[100,200],"workspace":{"id":1},"focusHistoryID":0},
            {"address":"0xdef","class":"C","title":"c","mapped":true,"hidden":true,"at":[0,0],"size":[100,200],"workspace":{"id":5},"focusHistoryID":-1}
        ]"#;
        let monitors = br#"[{"activeWorkspace":{"id":1}}]"#;
        let rows = hypr(clients, monitors, br#"{"address":"0xABC"}"#).unwrap();
        assert_eq!(rows[0].native, "0x123456789");
        assert!(!rows[0].info.focused && rows[1].info.focused);
        assert!(rows[2].info.bounds.is_none());
        for empty in ["{}", "null", r#"{"address":"0x0"}"#] {
            assert!(
                hypr(clients, monitors, empty.as_bytes())
                    .unwrap()
                    .iter()
                    .all(|w| !w.info.focused)
            );
        }
        assert!(address("0xabc;dispatch").is_err());
    }
    #[test]
    fn sway_nested_floating_and_xwayland() {
        let rows=sway(br#"{"id":1,"nodes":[{"id":2,"focus":[5,3],"nodes":[{"id":3,"app_id":"a","visible":false},{"id":5,"app_id":"b"}],
        "floating_nodes":[{"id":4,"focused":true,"window_properties":{"class":"Code"},"rect":{"x":-1,"y":2,"width":30,"height":40}}]}]}"#).unwrap();
        assert_eq!(rows[0].info.wm_class, "Code");
        assert!(rows[0].info.focused);
        assert_eq!(rows[1].native, "5");
        assert!(rows[2].info.bounds.is_none());
    }
}
