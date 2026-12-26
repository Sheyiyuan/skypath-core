//! Plain-text clipboard helpers. Only fixed arguments reach the command line.
use std::{
    env,
    io::{self, Read, Write},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_millis(300);
const UTF8: &str = "text/plain;charset=utf-8";

#[derive(Clone, Copy)]
struct Tool {
    paste: &'static [&'static [&'static str]],
    copy: &'static [&'static str],
}

const WAYLAND: Tool = Tool {
    paste: &[
        &["wl-paste", "--no-newline", "--type", UTF8],
        &["wl-paste", "--no-newline", "--type", "text/plain"],
    ],
    copy: &["wl-copy", "--type", UTF8],
};
const XCLIP: Tool = Tool {
    paste: &[&["xclip", "-selection", "clipboard", "-out"]],
    copy: &["xclip", "-selection", "clipboard", "-in"],
};
const XSEL: Tool = Tool {
    paste: &[&["xsel", "--clipboard", "--output"]],
    copy: &["xsel", "--clipboard", "--input"],
};

fn run(argv: &[&str], input: Option<&str>) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + TIMEOUT;
    let mut command = Command::new(argv[0]);
    command.args(&argv[1..]).stderr(Stdio::null());
    if input.is_some() {
        // The clipboard owner forks and can outlive the parent indefinitely.
        command.stdin(Stdio::piped()).stdout(Stdio::null());
    } else {
        command.stdin(Stdio::null()).stdout(Stdio::piped());
    }
    let mut child = command.spawn()?;
    // A full pipe can block either direction. Keep the deadline on the waiting
    // thread, even if a descendant inherited a pipe after the parent exited.
    let pipe = if let Some(text) = input {
        let mut stdin = child.stdin.take().unwrap();
        let bytes = text.as_bytes().to_owned();
        thread::spawn(move || stdin.write_all(&bytes).map(|()| Vec::new()))
    } else {
        let stdout = child.stdout.take().unwrap();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            stdout.take((16 << 20) + 1).read_to_end(&mut bytes)?;
            if bytes.len() > 16 << 20 {
                return Err(io::Error::other("clipboard too large"));
            }
            Ok(bytes)
        })
    };
    let error = loop {
        match child.try_wait() {
            Ok(Some(status)) if !status.success() => {
                return Err(io::Error::other(format!("{}: {status}", argv[0])));
            }
            Ok(Some(_)) if pipe.is_finished() => {
                return pipe
                    .join()
                    .map_err(|_| io::Error::other("clipboard pipe"))?;
            }
            Ok(_) => (),
            Err(e) => break e,
        }
        if Instant::now() >= deadline {
            break io::ErrorKind::TimedOut.into();
        }
        thread::sleep(Duration::from_millis(2));
    };
    let _ = child.kill();
    let _ = child.wait();
    Err(error)
}

impl Tool {
    fn read(self) -> Option<String> {
        // Empty selections, non-text MIME types and missing readers are normal.
        self.paste.iter().find_map(|argv| {
            String::from_utf8(run(argv, None).ok()?)
                .ok()
                .filter(|text| !text.is_empty())
        })
    }

    fn write(self, text: &str) -> io::Result<()> {
        run(self.copy, Some(text)).map(drop)
    }
}

pub(crate) struct Backup {
    tool: Tool,
    original: Option<String>,
}

impl Backup {
    pub(crate) fn restore(self, expected: &str) {
        // Don't overwrite a newer copy made by the user during the paste.
        if let Some(original) = self.original
            && self.tool.read().as_deref() == Some(expected)
        {
            let _ = self.tool.write(&original);
        }
    }
}

/// None means no clipboard writer for the active session was installed.
/// Never falls back to XWayland X11 tools on Wayland where bridging may be off.
pub(crate) fn replace(text: &str) -> io::Result<Option<Backup>> {
    let wayland = env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland");
    let tools: &[Tool] = if wayland {
        &[WAYLAND]
    } else if env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()) {
        &[XCLIP, XSEL]
    } else {
        &[]
    };
    let mut failure = None;
    for &tool in tools {
        let original = tool.read();
        match tool.write(text) {
            Ok(()) => return Ok(Some(Backup { tool, original })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => failure = Some(e),
        }
    }
    failure.map_or(Ok(None), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_preserve_trailing_newlines_and_ignore_non_text() {
        const CASES: &[(&[&[&str]], Option<&str>)] = &[
            (&[&["printf", "abc\\n\\n"]], Some("abc\n\n")),
            (&[&["false"], &["printf", "fallback"]], Some("fallback")),
            (&[&["printf", ""]], None),
            (&[&["printf", "\\377"]], None),
            (&[&["false"]], None),
        ];
        for &(paste, expected) in CASES {
            let tool = Tool { paste, ..WAYLAND };
            assert_eq!(tool.read().as_deref(), expected);
        }
    }

    #[test]
    fn writes_feed_stdin_and_close_it() {
        let text = "-n '$HOME' $(false) 中文\n".repeat(8192);
        run(&["grep", "-x", "-e", "-n .*中文"], Some(&text)).unwrap();
        assert!(run(&["false"], Some("never paste on failure")).is_err());
    }

    #[test]
    fn deadline_covers_both_stalled_read_and_full_stdin() {
        let large = "x".repeat(2 << 20);
        for input in [None, Some(large.as_str())] {
            let err = run(&["sleep", "2"], input).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        }
    }
}
