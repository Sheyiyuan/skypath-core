use super::{Grant, Live, Service};
#[cfg(feature = "atspi")]
use crate::atspi;
#[cfg(feature = "windows")]
use crate::windows;
use crate::{
    Error, Input, Result, ScreenRect, Window, clipboard,
    keymap::{
        self,
        evdev::{KEY_ENTER, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_TAB, KEY_V},
    },
};
use ashpd::desktop::{
    remote_desktop::{Axis, KeyState},
    screencast::Stream,
};
use std::{thread, time::Duration};
use tokio::{sync::Mutex, time::timeout};

#[derive(Debug, PartialEq, Eq)]
enum TextStrategy {
    Keycodes,
    Paste,
    Keysyms,
}

fn text_strategy(text: &str, clipboard: bool) -> TextStrategy {
    // The length in bytes is exact for the printable ASCII fast path.
    if clipboard && (text.len() > 24 || !text.chars().all(|c| keymap::ascii_key(c).is_some())) {
        TextStrategy::Paste
    } else if text.is_ascii() {
        TextStrategy::Keycodes
    } else {
        TextStrategy::Keysyms
    }
}

fn text_key(c: char) -> Option<(u16, bool)> {
    match c {
        '\r' | '\n' => Some((KEY_ENTER, false)),
        '\t' => Some((KEY_TAB, false)),
        _ => keymap::ascii_key(c),
    }
}

fn is_terminal(class: &str) -> bool {
    let class = class.trim().to_ascii_lowercase();
    let name = class.strip_suffix(".desktop").unwrap_or(&class);
    matches!(
        name.rsplit('.').next(),
        Some(
            "kitty"
                | "alacritty"
                | "konsole"
                | "wezterm"
                | "wezterm-gui"
                | "foot"
                | "footclient"
                | "ghostty"
                | "gnome-terminal"
                | "gnome-terminal-server"
                | "xterm"
                | "tilix"
                | "terminator"
                | "st"
                | "st-256color"
                | "urxvt"
        )
    ) || name == "org.gnome.terminal"
}

async fn focused_window() -> Option<Window> {
    #[cfg(feature = "windows")]
    if windows::manager().is_some() {
        return tokio::task::spawn_blocking(windows::foreground_fresh)
            .await
            .ok()
            .flatten();
    }
    #[cfg(feature = "atspi")]
    {
        Some(atspi::foreground(150).await)
    }
    #[cfg(not(feature = "atspi"))]
    None
}

fn paste_keys(terminal: bool) -> &'static [u16] {
    if terminal {
        &[KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_V]
    } else {
        &[KEY_LEFTCTRL, KEY_V]
    }
}

fn chord_events(keys: &[u16]) -> impl Iterator<Item = Input> {
    keys.iter()
        .map(|&code| Input::Key(code, true))
        .chain(keys.iter().rev().map(|&code| Input::Key(code, false)))
}

fn is_keyboard(event: &Input) -> bool {
    matches!(event, Input::Key(..) | Input::Keysym(..))
}

async fn release_text_keys(held: Vec<Input>, mut inject: impl AsyncFnMut(Input) -> Result<()>) {
    // A stalled V-up must not prevent Shift-up and Ctrl-up. Leave buttons alone.
    for up in held.into_iter().rev().filter(is_keyboard) {
        let _ = timeout(Duration::from_millis(300), inject(up)).await;
    }
}

impl Service {
    pub(super) async fn release_held(&mut self) -> Result<()> {
        let Some(live) = self.live.as_mut() else {
            return Ok(());
        };
        timeout(Duration::from_secs(2), live.release())
            .await
            .map_err(|_| Error::Timeout("release held inputs"))?
    }

    async fn control(&mut self) -> Result<&mut Live> {
        if self.config.read_only {
            return Err(Error::Blocked("screen sharing only".into()));
        }
        self.ensure().await
    }

    pub(super) async fn input_live(&mut self, event: Input) -> Result<&mut Live> {
        let live = self.control().await?;
        live.permitted(event)?;
        let target = live.target(event)?;
        if let Some(eis) = &live.eis
            && !eis.supports(event, target.map(|(r, s)| (r, s.mapping_id())))
        {
            if !live.held.is_empty() {
                return Err(Error::Blocked(
                    "cannot switch transport during a held input".into(),
                ));
            }
            // No event was sent. Never retry an ambiguous write or carry held keys
            // across sessions. Some compositors lack ei_text or mapping ids.
            let previous = target.map(|(r, _)| r);
            self.dbus_only = true;
            self.close().await?;
            let next = self.ensure().await?;
            if previous != next.target(event)?.map(|(r, _)| r) {
                return Err(Error::Blocked(
                    "display changed during portal restore".into(),
                ));
            }
        }
        self.live
            .as_mut()
            .ok_or_else(|| Error::Unavailable("portal session".into()))
    }

    pub(super) async fn text(&mut self, text: &str) -> Result<()> {
        let live = self.control().await?;
        let keyboard = Input::Key(KEY_V, true);
        live.permitted(keyboard)?;
        if live.held.iter().any(is_keyboard) {
            return Err(Error::Blocked("cannot type while a key is held".into()));
        }
        // Keycodes and paste need only ei_keyboard. Never negotiate ei_text for these.
        let mut clipboard = true;
        let result = loop {
            match text_strategy(text, clipboard) {
                TextStrategy::Keycodes => {
                    let live = self.input_live(keyboard).await?;
                    break live.type_keys(text).await;
                }
                TextStrategy::Keysyms => break self.type_keysyms(text).await,
                TextStrategy::Paste => {
                    let live = self.input_live(keyboard).await?;
                    match live.try_paste(text).await {
                        Ok(false) => clipboard = false,
                        result => break result.map(drop),
                    }
                }
            }
        };
        if result.is_err()
            && let Some(live) = &mut self.live
            && live.held.iter().any(is_keyboard)
        {
            // inject records even ambiguous presses. No key predated this call.
            release_text_keys(live.held.clone(), async |up| live.inject(up).await).await;
            if live.held.iter().any(is_keyboard) {
                // A broken transport cannot safely be reused with keys down.
                let _ = self.close().await;
            }
        }
        result
    }

    async fn type_keysyms(&mut self, text: &str) -> Result<()> {
        // Only Unicode without a clipboard writer may require a new session.
        let symbols: Vec<_> = text.chars().map(keymap::text_keysym).collect();
        if symbols.contains(&0) {
            return Err(Error::Invalid("unsupported character".into()));
        }
        let live = self.input_live(Input::Keysym(symbols[0], true)).await?;
        for sym in symbols {
            live.inject(Input::Keysym(sym, true)).await?;
            live.inject(Input::Keysym(sym, false)).await?;
            tokio::task::yield_now().await;
        }
        Ok(())
    }
}

impl Live {
    fn target(&self, input: Input) -> Result<Option<(ScreenRect, &Stream)>> {
        let Input::Move(x, y) = input else {
            return Ok(None);
        };
        let screen = self
            .displays()?
            .into_iter()
            .find(|d| d.rect.contains(x, y))
            .ok_or_else(|| Error::Invalid("point outside shared displays".into()))?;
        Ok(Some((screen.rect, &self.streams[screen.index as usize])))
    }

    fn permitted(&self, input: Input) -> Result<()> {
        let keyboard = is_keyboard(&input);
        if (keyboard && !self.keyboard) || (!keyboard && !self.mouse) || self.closed.is_finished() {
            return Err(Error::Blocked(
                "input device not granted or session closed".into(),
            ));
        }
        Ok(())
    }

    async fn send(&mut self, input: Input) -> Result<()> {
        self.permitted(input)?;
        let target = self.target(input)?;
        if let Some(eis) = &self.eis {
            return if eis.send(input, target.map(|(r, s)| (r, s.mapping_id()))) {
                Ok(())
            } else {
                Err(Error::Unavailable(
                    "EIS disconnected or device paused".into(),
                ))
            };
        }
        let Grant::Control(remote, session) = &self.grant else {
            return Err(Error::Blocked("screen sharing only".into()));
        };
        let state = |down| {
            if down {
                KeyState::Pressed
            } else {
                KeyState::Released
            }
        };
        match input {
            Input::Move(x, y) => {
                let (r, s) = target.ok_or_else(|| Error::Invalid("missing target".into()))?;
                remote
                    .notify_pointer_motion_absolute(
                        session,
                        s.pipe_wire_node_id(),
                        x.abs_diff(r.x) as f64,
                        y.abs_diff(r.y) as f64,
                        Default::default(),
                    )
                    .await
                    .map_err(Error::from_ashpd)?;
            }
            Input::Button(b, down) => remote
                .notify_pointer_button(session, b as i32, state(down), Default::default())
                .await
                .map_err(Error::from_ashpd)?,
            Input::Wheel(down, right) => {
                for (axis, steps) in [(Axis::Vertical, down), (Axis::Horizontal, right)] {
                    if steps != 0 {
                        remote
                            .notify_pointer_axis_discrete(session, axis, steps, Default::default())
                            .await
                            .map_err(Error::from_ashpd)?
                    }
                }
            }
            Input::Key(k, down) => remote
                .notify_keyboard_keycode(session, k.into(), state(down), Default::default())
                .await
                .map_err(Error::from_ashpd)?,
            Input::Keysym(k, down) => remote
                .notify_keyboard_keysym(session, k as i32, state(down), Default::default())
                .await
                .map_err(Error::from_ashpd)?,
        }
        Ok(())
    }

    pub(super) async fn inject(&mut self, event: Input) -> Result<()> {
        let change = match event {
            Input::Key(code, d) => Some((Input::Key(code, false), d)),
            Input::Keysym(sym, d) => Some((Input::Keysym(sym, false), d)),
            Input::Button(b, d) => Some((Input::Button(b, false), d)),
            _ => None,
        };
        // A timed-out press may already have reached the compositor.
        if let Some((up, true)) = change
            && !self.held.contains(&up)
        {
            self.held.push(up)
        }
        timeout(Duration::from_secs(3), self.send(event))
            .await
            .map_err(|_| Error::Timeout("input"))??;
        if let Some((up, false)) = change {
            self.held.retain(|e| *e != up)
        }
        if let Input::Move(x, y) = event {
            self.pointer = (x, y)
        }
        Ok(())
    }

    async fn chord(&mut self, keys: &[u16]) -> Result<()> {
        for event in chord_events(keys) {
            self.inject(event).await?;
        }
        Ok(())
    }

    async fn type_keys(&mut self, text: &str) -> Result<()> {
        let keys = text
            .chars()
            .map(text_key)
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| Error::Invalid("unsupported ASCII control character".into()))?;
        for (code, shift) in keys {
            if shift {
                self.chord(&[KEY_LEFTSHIFT, code]).await?;
            } else {
                self.chord(&[code]).await?;
            }
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    async fn try_paste(&mut self, text: &str) -> Result<bool> {
        // Resolve focus before mutating the clipboard so the paste chord fires immediately.
        let terminal = focused_window()
            .await
            .is_some_and(|w| is_terminal(&w.class));
        // Serialize through restoration, including across Portal instances.
        static CLIPBOARD: Mutex<()> = Mutex::const_new(());
        let guard = CLIPBOARD.lock().await;
        let text = text.to_owned();
        let (text, backup) = tokio::task::spawn_blocking(move || {
            let backup = clipboard::replace(&text);
            (text, backup)
        })
        .await
        .map_err(|e| Error::Unavailable(e.to_string()))?;
        let backup = match backup {
            Ok(Some(backup)) => backup,
            Ok(None) => return Ok(false),
            Err(_) if text.is_ascii() => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let result = self.chord(paste_keys(terminal)).await;
        tokio::task::spawn_blocking(move || {
            thread::sleep(Duration::from_millis(120));
            backup.restore(&text);
            drop(guard);
        });
        result.map(|()| true)
    }

    pub(super) async fn release(&mut self) -> Result<()> {
        let mut result = Ok(());
        while let Some(up) = self.held.pop() {
            if let Err(e) = self.send(up).await {
                result = Err(e)
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MouseButton;

    #[test]
    fn terminal_classes() {
        for class in [
            "kitty",
            "Alacritty",
            "konsole",
            "org.kde.konsole",
            "org.kde.konsole.desktop",
            "wezterm",
            "org.wezfurlong.wezterm",
            "wezterm-gui",
            "foot",
            "footclient",
            "ghostty",
            "com.mitchellh.ghostty",
            "Gnome-terminal",
            "gnome-terminal-server",
            "org.gnome.Terminal",
            "XTerm",
            "com.gexperts.Tilix",
            "Terminator",
            "st",
            "st-256color",
            "URxvt",
        ] {
            assert!(is_terminal(class), "{class}");
        }
        for class in [
            "",
            "firefox",
            "org.kde.kate",
            "Code",
            "Steam",
            "Studio",
            "assistant",
            "org.kde.konsolepart",
            "notkitty",
            "org.example.Terminal",
        ] {
            assert!(!is_terminal(class), "{class}");
        }
    }

    #[test]
    fn text_routing_with_and_without_a_clipboard() {
        use TextStrategy::*;
        for (text, with, without) in [
            ("aA 1!_+~", Keycodes, Keycodes),
            ("123456789012345678901234", Keycodes, Keycodes),
            ("1234567890123456789012345", Paste, Keycodes),
            ("中文", Paste, Keysyms),
            ("a🙂", Paste, Keysyms),
            ("café", Paste, Keysyms),
            ("a\nb", Paste, Keycodes),
            ("a\r\nb", Paste, Keycodes),
            ("a\tb", Paste, Keycodes),
        ] {
            assert_eq!(text_strategy(text, true), with, "{text:?}");
            assert_eq!(text_strategy(text, false), without, "{text:?}");
        }
        assert_eq!(text_key('\n'), Some((28, false)));
        assert_eq!(text_key('\t'), Some((15, false)));
        assert_eq!(text_key('\x1b'), None);
    }

    #[test]
    fn text_chords_use_keycodes_and_release_in_reverse() {
        use Input::Key;
        assert_eq!(
            chord_events(paste_keys(false)).collect::<Vec<_>>(),
            [Key(29, true), Key(47, true), Key(47, false), Key(29, false)]
        );
        assert_eq!(
            chord_events(paste_keys(true)).collect::<Vec<_>>(),
            [
                Key(29, true),
                Key(42, true),
                Key(47, true),
                Key(47, false),
                Key(42, false),
                Key(29, false)
            ]
        );
        assert_eq!(
            chord_events(&[KEY_LEFTSHIFT, 30]).collect::<Vec<_>>(),
            [Key(42, true), Key(30, true), Key(30, false), Key(42, false)]
        );
    }

    #[tokio::test]
    async fn cleanup_attempts_every_modifier_after_timeout_and_error() {
        use Input::Key;
        let held = vec![
            Input::Button(MouseButton::Left, false),
            Key(29, false),
            Key(42, false),
            Key(47, false),
        ];
        let mut sent = Vec::new();
        release_text_keys(held, async |up| {
            sent.push(up);
            match up {
                Key(47, _) => std::future::pending().await,
                Key(42, _) => Err(Error::Timeout("input")),
                _ => Ok(()),
            }
        })
        .await;
        assert_eq!(sent, [Key(47, false), Key(42, false), Key(29, false)]);
    }
}
