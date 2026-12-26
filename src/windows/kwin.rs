//! Short-lived KWin 6 scripts and an owner-checked, one-shot session bus callback.
use super::{Row, unavailable};
use crate::{Error, Result};
use std::{
    fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf, time::Duration,
};
use tokio::{sync::oneshot, time::timeout};
use zbus::{Connection, fdo::DBusProxy, message::Header};

const KWIN: &str = "org.kde.KWin";
const SCRIPTING: &str = "org.kde.kwin.Scripting";

struct Callback {
    owner: String,
    tx: Option<oneshot::Sender<String>>,
}

#[zbus::interface(name = "org.skypath.Windows")]
impl Callback {
    fn result(&mut self, payload: String, #[zbus(header)] header: Header<'_>) {
        if header.sender().is_some_and(|s| s.as_str() == self.owner)
            && let Some(tx) = self.tx.take()
        {
            let _ = tx.send(payload);
        }
    }
}

struct Script(PathBuf);
impl Drop for Script {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// KWin must be able to open the path in its own PID namespace.
fn script(destination: &str, target: Option<&str>) -> Result<Script> {
    let root = std::env::var_os("TMPDIR")
        .or_else(|| std::env::var_os("XDG_RUNTIME_DIR"))
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .unwrap_or_else(std::env::temp_dir);
    let path = root.join(format!("skypath-{destination}.js"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    let script = Script(path);
    writeln!(
        file,
        "const destination = {}, target = {};",
        serde_json::json!(destination),
        serde_json::json!(target)
    )?;
    file.write_all(include_bytes!("kwin.js"))?;
    Ok(script)
}

async fn request(target: Option<&str>) -> Result<String> {
    // Pin load, run, callback and cleanup to one compositor instance. A probe
    // in an unsupported session must not auto-start a D-Bus service.
    let (bus, owner) = timeout(Duration::from_millis(150), async {
        let bus = Connection::session().await.map_err(unavailable)?;
        let owner = DBusProxy::new(&bus)
            .await
            .map_err(unavailable)?
            .get_name_owner(KWIN.try_into().map_err(unavailable)?)
            .await
            .map_err(unavailable)?
            .to_string();
        Ok::<_, Error>((bus, owner))
    })
    .await
    .map_err(|_| Error::Timeout("KWin connection"))??;
    let destination = bus
        .unique_name()
        .ok_or_else(|| unavailable("no bus name"))?
        .as_str();
    let plugin = format!("skypath-{destination}");
    let file = script(destination, target)?;
    let path = file
        .0
        .to_str()
        .ok_or_else(|| unavailable("invalid script path"))?;
    let (tx, rx) = oneshot::channel();
    let result = timeout(Duration::from_millis(500), async {
        bus.object_server()
            .at(
                "/SkyPath",
                Callback {
                    owner: owner.clone(),
                    tx: Some(tx),
                },
            )
            .await
            .map_err(unavailable)?;
        let id: i32 = bus
            .call_method(
                Some(owner.as_str()),
                "/Scripting",
                Some(SCRIPTING),
                "loadScript",
                &(&path, &plugin),
            )
            .await
            .map_err(unavailable)?
            .body()
            .deserialize()
            .map_err(unavailable)?;
        if id < 0 {
            return Err(unavailable("KWin rejected script"));
        }
        let object = format!("/Scripting/Script{id}");
        bus.call_method(
            Some(owner.as_str()),
            object.as_str(),
            Some("org.kde.kwin.Script"),
            "run",
            &(),
        )
        .await
        .map_err(unavailable)?;
        rx.await.map_err(unavailable)
    })
    .await;
    // The load reply itself can time out. Always unload by our unique plugin name.
    let cleanup = timeout(
        Duration::from_millis(100),
        bus.call_method(
            Some(owner.as_str()),
            "/Scripting",
            Some(SCRIPTING),
            "unloadScript",
            &plugin,
        ),
    )
    .await;
    let payload = result.map_err(|_| Error::Timeout("KWin script"))??;
    let unloaded: bool = cleanup
        .map_err(|_| Error::Timeout("KWin cleanup"))?
        .map_err(unavailable)?
        .body()
        .deserialize()
        .map_err(unavailable)?;
    if !unloaded {
        return Err(unavailable("KWin did not unload script"));
    }
    Ok(payload)
}

fn call(target: Option<&str>) -> Result<String> {
    // Synchronous callers can already be running inside a host Tokio runtime.
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(request(target))
            })
            .join()
            .map_err(|_| unavailable("KWin worker stopped"))?
    })
}

pub(super) fn list() -> Result<Vec<Row>> {
    let payload = call(None)?;
    serde_json::from_str(&payload).map_err(unavailable)
}
pub(super) fn activate(native: &str) -> Result<()> {
    if call(Some(native))? != "true" {
        return Err(unavailable("KWin window disappeared"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "needs a running Plasma 6 session with at least one application window"]
    fn kwin_list_read_only() {
        let first = super::list().unwrap();
        assert!(!first.is_empty());
        assert!(
            first
                .iter()
                .all(|r| !r.native.is_empty() && r.native != "undefined")
        );
        let next = super::list().unwrap();
        assert!(
            next.iter()
                .any(|r| first.iter().any(|s| r.native == s.native))
        );
    }
}
