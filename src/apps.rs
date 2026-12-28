//! Freedesktop application ids, in XDG precedence order.
#[cfg(feature = "windows")]
use crate::windows::{self, WindowInfo};
use crate::{Error, InstalledApp, Result};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::PathBuf,
    process::{Command, Stdio},
};

#[derive(Debug)]
struct Entry {
    app: InstalledApp,
    path: PathBuf,
    exec: Option<String>,
    #[cfg(feature = "windows")]
    startup_class: Option<String>,
    icon: Option<String>,
    cwd: Option<PathBuf>,
}

fn roots() -> Vec<PathBuf> {
    let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let local = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    let mut paths = vec![local.clone(), local.join("flatpak/exports/share")];
    let dirs = env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    paths.extend(env::split_paths(&dirs));
    paths.push("/var/lib/flatpak/exports/share".into());
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|p| p.is_absolute() && seen.insert(p.clone()))
        .map(|p| p.join("applications"))
        .collect()
}

fn parse(data: &str, path: PathBuf, id: String, locale: &str) -> Option<Entry> {
    let mut props = HashMap::new();
    let mut active = false;
    for line in data.lines().map(str::trim) {
        if line.starts_with('[') {
            if active {
                break;
            }
            active = line == "[Desktop Entry]";
        } else if active
            && !line.starts_with('#')
            && let Some((key, value)) = line.split_once('=')
        {
            props.insert(key.trim(), value.trim());
        }
    }
    let get = |key: &str| props.get(key).copied().filter(|v| !v.is_empty());
    if get("Type") != Some("Application")
        || ["Hidden", "NoDisplay"]
            .iter()
            .any(|k| get(k) == Some("true"))
    {
        return None;
    }
    let exec = get("Exec").map(str::to_owned);
    if exec.is_none() && get("DBusActivatable") != Some("true") {
        return None;
    }
    let lang = locale.split(['.', '@']).next().unwrap_or_default();
    let short = lang.split('_').next().unwrap_or_default();
    let name = get(&format!("Name[{lang}]"))
        .or_else(|| get(&format!("Name[{short}]")))
        .or_else(|| get("Name"))
        .or_else(|| get("Name[en]"))
        .or_else(|| get("Name[zh_CN]"))
        .or_else(|| get("Name[zh]"))?
        .replace("\\s", " ");
    Some(Entry {
        app: InstalledApp { name, id },
        path,
        exec,
        #[cfg(feature = "windows")]
        startup_class: get("StartupWMClass").map(str::to_owned),
        icon: get("Icon").map(str::to_owned),
        cwd: get("Path").map(PathBuf::from),
    })
}

fn scan(paths: Vec<PathBuf>, locale: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for root in paths {
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            let Ok(files) = fs::read_dir(dir) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                if file.file_type().is_ok_and(|t| t.is_dir()) {
                    dirs.push(path);
                    continue;
                }
                if path.extension().is_none_or(|s| s != "desktop") || !path.is_file() {
                    continue;
                }
                let Ok(rel) = path.strip_prefix(&root) else {
                    continue;
                };
                let id = rel.to_string_lossy().replace('/', "-");
                // A hidden user entry masks a system entry of the same id.
                if seen.insert(id.clone())
                    && let Ok(data) = fs::read_to_string(&path)
                    && let Some(entry) = parse(&data, path, id, locale)
                {
                    entries.push(entry)
                }
            }
        }
    }
    entries.sort_by(|a, b| (&a.app.name, &a.app.id).cmp(&(&b.app.name, &b.app.id)));
    entries
}

fn installed() -> Vec<Entry> {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| env::var(k).ok())
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    scan(roots(), &locale)
}

pub fn list() -> Vec<InstalledApp> {
    installed().into_iter().map(|e| e.app).collect()
}

// No paths from callers, no shell, and no file/URL arguments.
fn argv(entry: &Entry) -> Option<Vec<String>> {
    let words = shlex::split(entry.exec.as_ref()?)?;
    let mut out = Vec::new();
    for word in words {
        match word.as_str() {
            "%i" => {
                if let Some(icon) = &entry.icon {
                    out.extend(["--icon".into(), icon.clone()]);
                }
            }
            "%f" | "%F" | "%u" | "%U" | "%d" | "%D" | "%n" | "%N" | "%m" | "@@u" | "@@" => (),
            _ => {
                let mut value = String::new();
                let mut chars = word.chars();
                while let Some(c) = chars.next() {
                    if c != '%' {
                        value.push(c);
                        continue;
                    }
                    match chars.next()? {
                        '%' => value.push('%'),
                        'c' => value.push_str(&entry.app.name),
                        'k' => value.push_str(entry.path.to_str()?),
                        'u' | 'U' | 'f' | 'F' => (),
                        _ => return None,
                    }
                }
                out.push(value);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LaunchOutcome {
    Activated,
    Launched,
}

#[cfg(feature = "windows")]
fn executable(entry: &Entry) -> Option<String> {
    // A launcher can have many desktop entries. Prefer the entry's explicit
    // identity, even if the generic host already has a focused window.
    if entry.startup_class.is_some() {
        return None;
    }
    let words = shlex::split(entry.exec.as_ref()?)?;
    let mut args = words.iter();
    let mut name = args.next()?.rsplit('/').next()?;
    if name == "env" {
        name = args
            .find(|s| !s.contains('=') && !s.starts_with('-'))?
            .rsplit('/')
            .next()?;
    }
    if args.any(|arg| {
        matches!(
            arg.split('=').next(),
            Some("--app" | "--app-id" | "--class" | "--wm-class" | "--webapp")
        )
    }) {
        return None;
    }
    // A shared launcher/interpreter is not an application identity.
    (!matches!(
        name,
        "flatpak" | "snap" | "sh" | "bash" | "python" | "python3" | "java" | "electron" | "wine"
    ))
    .then(|| name.to_lowercase())
}

#[cfg(feature = "windows")]
fn matching(entry: &Entry, windows: &[WindowInfo], preferred_pid: Option<u32>) -> Option<u64> {
    let normalize = |s: &str| {
        let lower = s.to_lowercase();
        lower.strip_suffix(".desktop").unwrap_or(&lower).to_owned()
    };
    let id = normalize(&entry.app.id);
    let short = id.rsplit('.').next()?;
    let class = entry.startup_class.as_deref().map(normalize);
    let exec = executable(entry);
    windows
        .iter()
        .filter_map(|w| {
            let exact = [&w.app_id, &w.wm_class]
                .into_iter()
                .map(|s| normalize(s))
                .filter(|s| !s.is_empty())
                .filter_map(|s| {
                    if s == id || Some(&s) == class.as_ref() || Some(&s) == exec.as_ref() {
                        Some(true)
                    } else if s == short || s.rsplit('.').next() == Some(id.as_str()) {
                        Some(false)
                    } else {
                        None
                    }
                })
                .max()?;
            let preferred = preferred_pid.is_some_and(|pid| pid != 0 && w.pid == Some(pid));
            Some(((!preferred, !exact, !w.focused), w.id))
        })
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, id)| id)
}

pub fn launch(id: &str, new_instance: bool) -> Result<LaunchOutcome> {
    launch_preferred(id, new_instance, None)
}

#[cfg(feature = "windows")]
fn reuse_window(
    manager: &dyn windows::WindowManager,
    entry: &Entry,
    preferred_pid: Option<u32>,
) -> Result<bool> {
    let Ok(rows) = manager.list() else {
        return Ok(false);
    };
    let Some(id) = matching(entry, &rows, preferred_pid) else {
        return Ok(false);
    };
    manager
        .activate(id)
        .map_err(|e| Error::ActivationFailed(Box::new(e)))?;
    Ok(true)
}

pub fn launch_preferred(
    id: &str,
    new_instance: bool,
    #[cfg_attr(not(feature = "windows"), allow(unused_variables))] preferred_pid: Option<u32>,
) -> Result<LaunchOutcome> {
    let entry = installed()
        .into_iter()
        .find(|e| e.app.id == id)
        .ok_or_else(|| Error::Invalid("unknown desktop id".into()))?;
    #[cfg(feature = "windows")]
    if !new_instance
        && let Some(manager) = windows::manager()
        && reuse_window(manager, &entry, preferred_pid)?
    {
        return Ok(LaunchOutcome::Activated);
    }
    let args = argv(&entry);
    if !new_instance || args.is_none() {
        match Command::new("gio")
            .arg("launch")
            .arg(&entry.path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(status) if status.success() => return Ok(LaunchOutcome::Launched),
            Ok(_) | Err(_) => {}
        }
    }
    let args = args.ok_or_else(|| Error::Unavailable("gio failed and no usable Exec".into()))?;
    let mut cmd = Command::new(&args[0]);
    if let Some(path) = entry.cwd {
        cmd.current_dir(path);
    }
    let mut child = cmd
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::Builder::new()
        .name("app-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(LaunchOutcome::Launched)
}

#[cfg(test)]
mod tests {
    use super::*;
    const APP: &str = "[Desktop Entry]\nType=Application\nName=Text Editor\nName[zh_CN]=编辑器\nExec=\"/opt/text editor\" --name %c %F %% %i\nIcon=edit\n[Desktop Action New]\nName=Other";
    #[test]
    fn localization_and_field_codes() {
        let e = parse(APP, "/a.desktop".into(), "a.desktop".into(), "zh_CN.UTF-8").unwrap();
        assert_eq!(e.app.name, "编辑器");
        assert_eq!(
            argv(&e).unwrap(),
            [
                "/opt/text editor",
                "--name",
                "编辑器",
                "%",
                "--icon",
                "edit"
            ]
        );
        assert_eq!(
            parse(APP, "a".into(), "a".into(), "en").unwrap().app.name,
            "Text Editor"
        );
        for flag in ["Hidden=true", "NoDisplay=true"] {
            assert!(
                parse(
                    &APP.replace("Type=", &format!("{flag}\nType=")),
                    "a".into(),
                    "a".into(),
                    "en"
                )
                .is_none()
            );
        }
    }
    #[test]
    fn xdg_shadowing_and_nested_ids() {
        let root = std::env::temp_dir().join(format!("skypath-core-test-xdg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (local, system) = (root.join("user"), root.join("system"));
        fs::create_dir_all(&local).unwrap();
        fs::create_dir_all(system.join("kde")).unwrap();
        fs::write(system.join("kde/a.desktop"), APP).unwrap();
        fs::write(system.join("b.desktop"), APP).unwrap();
        fs::write(local.join("b.desktop"), "[Desktop Entry]\nHidden=true").unwrap();
        let entries = scan(vec![local, system], "en");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].app.id, "kde-a.desktop");
        fs::remove_dir_all(root).unwrap();
    }
    #[cfg(feature = "windows")]
    #[test]
    fn window_matching() {
        let entry = parse("[Desktop Entry]\nType=Application\nName=Example\nStartupWMClass=MyClass\nExec=env FOO=1 /opt/bin/editor %U",
            "x".into(),"org.example.Text.desktop".into(),"en").unwrap();
        let w = |id, app: &str, class: &str, focused| WindowInfo {
            id,
            app_id: app.into(),
            wm_class: class.into(),
            pid: Some(id as u32),
            focused,
            ..Default::default()
        };
        let exact = w(1, "org.example.TEXT.desktop", "", false);
        let short = w(2, "", "Text", true);
        let class = w(3, "", "myclass", false);
        let exec = w(4, "Editor", "", false);
        let other = w(5, "TextEdit", "editor-beta", true);
        let focused = w(6, "org.example.text", "", true);
        for (rows, pid, expected) in [
            (vec![&exact], None, Some(1)),
            (vec![&short], None, Some(2)),
            (vec![&class], None, Some(3)),
            (vec![&exec], None, None),
            (vec![&other], Some(5), None),
            (vec![&short, &exact], None, Some(1)),
            (vec![&exact, &short], Some(2), Some(2)),
            (vec![&exact, &focused], None, Some(6)),
            (vec![&exact, &focused], Some(1), Some(1)),
            (vec![&class, &exact, &exec], None, Some(3)),
            (vec![&exact, &class, &exec], Some(4), Some(1)),
            (vec![&exact, &class, &exec], Some(99), Some(1)),
        ] {
            assert_eq!(
                matching(&entry, &rows.into_iter().cloned().collect::<Vec<_>>(), pid),
                expected
            );
        }
    }

    #[cfg(feature = "windows")]
    #[test]
    fn shared_host_is_not_a_window_identity() {
        for (exec, class, host, expected) in [
            ("env FOO=1 /opt/bin/editor %U", "", "Editor", Some(1)),
            ("chromium %U", "crx_mail", "Chromium", None),
            ("chromium --app-id=mail", "", "Chromium", None),
            (
                "env FOO=1 /usr/bin/chromium --app-id mail",
                "",
                "Chromium",
                None,
            ),
            ("chromium --app=https://mail.example", "", "Chromium", None),
            ("chromium --app-id=mail", "crx_mail", "Chromium", None),
            ("flatpak run org.example.Mail", "", "flatpak", None),
        ] {
            let desktop = format!(
                "[Desktop Entry]\nType=Application\nName=Mail\nStartupWMClass={class}\nExec={exec}"
            );
            let entry = parse(
                &desktop,
                "x".into(),
                "org.example.Mail.desktop".into(),
                "en",
            )
            .unwrap();
            let generic = WindowInfo {
                id: 1,
                app_id: host.into(),
                wm_class: host.into(),
                pid: Some(77),
                focused: true,
                ..Default::default()
            };
            assert_eq!(
                matching(&entry, std::slice::from_ref(&generic), Some(77)),
                expected,
                "{exec} {class}"
            );
            if expected.is_none() {
                let app = WindowInfo {
                    id: 2,
                    wm_class: if class.is_empty() { "Mail" } else { class }.into(),
                    ..Default::default()
                };
                assert_eq!(
                    matching(&entry, &[generic, app], Some(77)),
                    Some(2),
                    "{exec} {class}"
                );
            }
        }
    }

    #[cfg(feature = "windows")]
    #[test]
    fn listing_failure_allows_launch_but_activation_failure_does_not() {
        struct Fake(bool);
        impl windows::WindowManager for Fake {
            fn name(&self) -> &'static str {
                "test"
            }
            fn list(&self) -> Result<Vec<WindowInfo>> {
                if !self.0 {
                    return Err(Error::Timeout("list"));
                }
                Ok(vec![WindowInfo {
                    id: 7,
                    app_id: "editor".into(),
                    ..Default::default()
                }])
            }
            fn activate(&self, id: u64) -> Result<()> {
                assert_eq!(id, 7);
                Err(Error::Timeout("activate"))
            }
        }
        let entry = parse(APP, "x".into(), "editor.desktop".into(), "en").unwrap();
        assert!(!reuse_window(&Fake(false), &entry, None).unwrap());
        assert!(matches!(
            reuse_window(&Fake(true), &entry, None),
            Err(Error::ActivationFailed(_))
        ));
    }
}
