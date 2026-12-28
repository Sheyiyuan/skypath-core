//! AT-SPI2 over the accessibility bus. All round trips share one deadline.
//! Unknown roles are never queried for text.
//!
//! Async functions in this module use Tokio timers and must be polled inside a Tokio runtime.
use crate::{FocusedField, ForegroundTree, ScreenRect, UiElement, Window};
use atspi_common::{Role, State, StateSet};
use futures_util::{StreamExt, stream};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::Duration,
};
use tokio::time::timeout;
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath, OwnedValue, Type},
};

const ACCESS: &str = "org.a11y.atspi.Accessible";
const TEXT: &str = "org.a11y.atspi.Text";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
type Node = (String, OwnedObjectPath);

async fn connect() -> Option<Connection> {
    let session = Connection::session().await.ok()?;
    let address: String = session
        .call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.a11y.Bus"),
            "GetAddress",
            &(),
        )
        .await
        .ok()?
        .body()
        .deserialize()
        .ok()?;
    zbus::connection::Builder::address(address.as_str())
        .ok()?
        .build()
        .await
        .ok()
}

struct Accessible<'a> {
    bus: &'a Connection,
    node: &'a Node,
}
impl Accessible<'_> {
    async fn call<T: DeserializeOwned + Type>(
        &self,
        iface: &str,
        method: &str,
        args: &(impl Serialize + Type),
    ) -> Option<T> {
        self.bus
            .call_method(
                Some(self.node.0.as_str()),
                self.node.1.as_str(),
                Some(iface),
                method,
                args,
            )
            .await
            .ok()?
            .body()
            .deserialize()
            .ok()
    }
    async fn children(&self) -> Vec<Node> {
        self.call(ACCESS, "GetChildren", &())
            .await
            .unwrap_or_default()
    }
    async fn name(&self) -> String {
        self.call::<OwnedValue>("org.freedesktop.DBus.Properties", "Get", &(ACCESS, "Name"))
            .await
            .and_then(|v| String::try_from(v).ok())
            .unwrap_or_default()
    }
    async fn states(&self) -> StateSet {
        self.call(ACCESS, "GetState", &())
            .await
            .unwrap_or_else(StateSet::empty)
    }
    async fn rect(&self) -> Option<ScreenRect> {
        let (x, y, w, h): (i32, i32, i32, i32) = self
            .call("org.a11y.atspi.Component", "GetExtents", &(0u32,))
            .await?;
        (w > 0 && h > 0 && x != i32::MIN && y != i32::MIN).then_some(ScreenRect {
            x,
            y,
            width: w as u32,
            height: h as u32,
        })
    }
    async fn element(&self, states: StateSet) -> Option<UiElement> {
        let (role, name, rect, interfaces) = tokio::join!(
            self.call::<u32>(ACCESS, "GetRole", &()),
            self.name(),
            self.rect(),
            self.call::<Vec<String>>(ACCESS, "GetInterfaces", &())
        );
        let role = Role::try_from(role?).ok()?;
        let interfaces = interfaces.unwrap_or_default();
        let supports = |interface: &str| interfaces.iter().any(|v| v == interface);
        let has = |s| states.contains(s);
        let mut el = UiElement {
            rect: rect.unwrap_or_default(),
            name,
            role: role.name().to_string(),
            enabled: has(State::Enabled),
            invoke: supports("org.a11y.atspi.Action"),
            focused: has(State::Focused),
            selected: has(State::Selectable).then(|| has(State::Selected)),
            expanded: has(State::Expandable).then(|| has(State::Expanded)),
            toggle: (has(State::Checkable)
                || matches!(
                    role,
                    Role::CheckBox | Role::ToggleButton | Role::CheckMenuItem
                ))
            .then(|| {
                if has(State::Indeterminate) {
                    "mixed"
                } else if has(State::Checked) {
                    "on"
                } else {
                    "off"
                }
            }),
            password: role == Role::PasswordText,
            ..Default::default()
        };
        if el.password || !supports(TEXT) {
            return Some(el);
        }
        if has(State::Editable) || el.focused || matches!(role, Role::Entry | Role::Text) {
            let attrs = self
                .call::<HashMap<String, String>>(ACCESS, "GetAttributes", &())
                .await
                .unwrap_or_default();
            el.password = attrs.iter().any(|(k, v)| {
                matches!(k.as_str(), "text-input-type" | "type" | "input-type")
                    && v.eq_ignore_ascii_case("password")
            });
            if el.password {
                return Some(el);
            }
            el.value = self.call(TEXT, "GetText", &(0i32, 4096i32)).await;
            if el.focused
                && let Some(n) = self.call::<i32>(TEXT, "GetNSelections", &()).await
                && n > 0
                && let Some((a, b)) = self
                    .call::<(i32, i32)>(TEXT, "GetSelection", &(0i32,))
                    .await
                && b > a
                && a >= 0
            {
                el.selection_count = Some(b - a);
                el.selection_truncated = Some(n > 1 || b - a > 1024);
                el.selected_text = self
                    .call(TEXT, "GetText", &(a, b.min(a.saturating_add(1024))))
                    .await;
            }
        }
        Some(el)
    }
}

fn window_id(bus: &str, path: &str) -> u32 {
    bus.bytes()
        .chain([0])
        .chain(path.bytes())
        .fold(2166136261u32, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(16777619)
        })
        .max(1)
}

async fn active(bus: &Connection) -> Option<(Node, Window)> {
    let registry = (
        "org.a11y.atspi.Registry".to_string(),
        OwnedObjectPath::try_from(ROOT).ok()?,
    );
    let apps = Accessible {
        bus,
        node: &registry,
    }
    .children()
    .await;
    let search = stream::iter(apps)
        .map(|app| async move {
            let root = Accessible { bus, node: &app };
            let windows = root.children().await;
            for node in windows {
                let w = Accessible { bus, node: &node };
                let states = w.states().await;
                if states.contains(State::Active) && !states.contains(State::Iconified) {
                    let (title, class, bounds) = tokio::join!(w.name(), root.name(), w.rect());
                    let id = window_id(&node.0, node.1.as_str());
                    return Some((
                        node,
                        Window {
                            title,
                            class,
                            bounds,
                            id,
                        },
                    ));
                }
            }
            None
        })
        .buffer_unordered(16);
    tokio::pin!(search);
    while let Some(result) = search.next().await {
        if result.is_some() {
            return result;
        }
    }
    None
}

pub async fn foreground(timeout_ms: u32) -> Window {
    timeout(Duration::from_millis(timeout_ms.into()), async {
        let bus = connect().await?;
        Some(active(&bus).await?.1)
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_default()
}

async fn walk(tree: &mut ForegroundTree, limit: usize, focus_only: bool) -> Option<FocusedField> {
    let bus = connect().await?;
    let (node, window) = active(&bus).await?;
    tree.has_window = true;
    tree.title = window.title;
    tree.class = window.class;
    let mut queue = VecDeque::from([node]);
    let mut seen = HashSet::new();
    while !queue.is_empty() {
        let count = queue.len().min(16);
        let batch = queue
            .drain(..count)
            .filter(|n| seen.insert(n.clone()))
            .collect::<Vec<_>>();
        if seen.len() > 10000 {
            tree.truncated = true;
            break;
        }
        let reads = batch.iter().map(|node| async {
            let obj = Accessible { bus: &bus, node };
            let states = obj.states().await;
            if states.contains(State::Defunct) {
                return (vec![], None);
            }
            let read = async {
                if states.contains(State::Focused)
                    || (!focus_only && states.contains(State::Showing))
                {
                    obj.element(states).await
                } else {
                    None
                }
            };
            tokio::join!(obj.children(), read)
        });
        for (children, el) in futures_util::future::join_all(reads).await {
            // A composite password widget may expose ordinary text descendants.
            if !el.as_ref().is_some_and(|e| e.password) {
                let remaining = 10000usize.saturating_sub(queue.len() + seen.len());
                tree.truncated |= children.len() > remaining;
                queue.extend(children.into_iter().take(remaining));
            }
            let Some(el) = el else { continue };
            if focus_only {
                return field(el);
            }
            if el.rect.width == 0 || el.rect.height == 0 {
                continue;
            }
            if tree.elements.len() >= limit {
                tree.truncated = true;
                return None;
            }
            tree.elements.push(el);
        }
    }
    None
}

fn field(el: UiElement) -> Option<FocusedField> {
    if el.password || !el.focused {
        return None;
    }
    Some(FocusedField {
        name: el.name,
        value: el.value?,
    })
}

pub async fn read_foreground_tree(max_elements: u32, timeout_ms: u32) -> ForegroundTree {
    let mut tree = ForegroundTree::default();
    tree.timed_out = timeout(
        Duration::from_millis(timeout_ms.into()),
        walk(&mut tree, max_elements as usize, false),
    )
    .await
    .is_err();
    tree
}
pub async fn focused_field(timeout_ms: u32) -> Option<FocusedField> {
    timeout(
        Duration::from_millis(timeout_ms.into()),
        walk(&mut ForegroundTree::default(), 0, true),
    )
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity_and_sensitive_fields() {
        assert_ne!(window_id(":1.2", "/a"), window_id(":1.2", "/b"));
        assert_ne!(window_id(":1.2", "/a"), 0);
        assert!(
            field(UiElement {
                password: true,
                focused: true,
                value: Some("hidden".into()),
                ..Default::default()
            })
            .is_none()
        );
    }
}
