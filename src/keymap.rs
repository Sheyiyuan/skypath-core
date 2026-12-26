//! Linux input-event-codes.h and unshifted US XKB symbols.
//! Physical key presses use evdev directly. A KeySym is not a keycode.
use xkeysym::{Keysym, key};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub name: &'static str,
    pub linux_name: &'static str,
    pub evdev: u16,
    pub keysym: u32,
}

macro_rules! keys {
    ($(($name:literal, $linux:ident, $code:literal, $sym:ident)),* $(,)?) => {
        pub(crate) mod evdev {
            $(pub const $linux: u16 = $code;)*
        }
        pub static KEYS: &[Key] = &[$(Key {
            name: $name,
            linux_name: stringify!($linux),
            evdev: evdev::$linux,
            keysym: key::$sym,
        }),*];
    }
}

keys! {
    ("ctrl", KEY_LEFTCTRL, 29, Control_L),
    ("alt", KEY_LEFTALT, 56, Alt_L),
    ("shift", KEY_LEFTSHIFT, 42, Shift_L),
    ("meta", KEY_LEFTMETA, 125, Super_L),
    ("enter", KEY_ENTER, 28, Return),
    ("tab", KEY_TAB, 15, Tab),
    ("esc", KEY_ESC, 1, Escape),
    ("space", KEY_SPACE, 57, space),
    ("backspace", KEY_BACKSPACE, 14, BackSpace),
    ("delete", KEY_DELETE, 111, Delete),
    ("insert", KEY_INSERT, 110, Insert),
    ("home", KEY_HOME, 102, Home),
    ("end", KEY_END, 107, End),
    ("pageup", KEY_PAGEUP, 104, Page_Up),
    ("pagedown", KEY_PAGEDOWN, 109, Page_Down),
    ("up", KEY_UP, 103, Up),
    ("down", KEY_DOWN, 108, Down),
    ("left", KEY_LEFT, 105, Left),
    ("right", KEY_RIGHT, 106, Right),
    ("printscreen", KEY_SYSRQ, 99, Print),
    ("capslock", KEY_CAPSLOCK, 58, Caps_Lock),
    ("menu", KEY_COMPOSE, 127, Menu),
    ("-", KEY_MINUS, 12, minus),
    ("=", KEY_EQUAL, 13, equal),
    ("[", KEY_LEFTBRACE, 26, bracketleft),
    ("]", KEY_RIGHTBRACE, 27, bracketright),
    (";", KEY_SEMICOLON, 39, semicolon),
    ("'", KEY_APOSTROPHE, 40, apostrophe),
    (",", KEY_COMMA, 51, comma),
    (".", KEY_DOT, 52, period),
    ("/", KEY_SLASH, 53, slash),
    ("\\", KEY_BACKSLASH, 43, backslash),
    ("`", KEY_GRAVE, 41, grave),
    ("numpad*", KEY_KPASTERISK, 55, KP_Multiply),
    ("numpadadd", KEY_KPPLUS, 78, KP_Add),
    ("numpad-", KEY_KPMINUS, 74, KP_Subtract),
    ("numpad.", KEY_KPDOT, 83, KP_Decimal),
    ("numpad/", KEY_KPSLASH, 98, KP_Divide),
    ("a", KEY_A, 30, a),
    ("b", KEY_B, 48, b),
    ("c", KEY_C, 46, c),
    ("d", KEY_D, 32, d),
    ("e", KEY_E, 18, e),
    ("f", KEY_F, 33, f),
    ("g", KEY_G, 34, g),
    ("h", KEY_H, 35, h),
    ("i", KEY_I, 23, i),
    ("j", KEY_J, 36, j),
    ("k", KEY_K, 37, k),
    ("l", KEY_L, 38, l),
    ("m", KEY_M, 50, m),
    ("n", KEY_N, 49, n),
    ("o", KEY_O, 24, o),
    ("p", KEY_P, 25, p),
    ("q", KEY_Q, 16, q),
    ("r", KEY_R, 19, r),
    ("s", KEY_S, 31, s),
    ("t", KEY_T, 20, t),
    ("u", KEY_U, 22, u),
    ("v", KEY_V, 47, v),
    ("w", KEY_W, 17, w),
    ("x", KEY_X, 45, x),
    ("y", KEY_Y, 21, y),
    ("z", KEY_Z, 44, z),
    ("0", KEY_0, 11, _0),
    ("1", KEY_1, 2, _1),
    ("2", KEY_2, 3, _2),
    ("3", KEY_3, 4, _3),
    ("4", KEY_4, 5, _4),
    ("5", KEY_5, 6, _5),
    ("6", KEY_6, 7, _6),
    ("7", KEY_7, 8, _7),
    ("8", KEY_8, 9, _8),
    ("9", KEY_9, 10, _9),
    ("numpad0", KEY_KP0, 82, KP_0),
    ("numpad1", KEY_KP1, 79, KP_1),
    ("numpad2", KEY_KP2, 80, KP_2),
    ("numpad3", KEY_KP3, 81, KP_3),
    ("numpad4", KEY_KP4, 75, KP_4),
    ("numpad5", KEY_KP5, 76, KP_5),
    ("numpad6", KEY_KP6, 77, KP_6),
    ("numpad7", KEY_KP7, 71, KP_7),
    ("numpad8", KEY_KP8, 72, KP_8),
    ("numpad9", KEY_KP9, 73, KP_9),
    ("f1", KEY_F1, 59, F1),
    ("f2", KEY_F2, 60, F2),
    ("f3", KEY_F3, 61, F3),
    ("f4", KEY_F4, 62, F4),
    ("f5", KEY_F5, 63, F5),
    ("f6", KEY_F6, 64, F6),
    ("f7", KEY_F7, 65, F7),
    ("f8", KEY_F8, 66, F8),
    ("f9", KEY_F9, 67, F9),
    ("f10", KEY_F10, 68, F10),
    ("f11", KEY_F11, 87, F11),
    ("f12", KEY_F12, 88, F12),
    ("f13", KEY_F13, 183, F13),
    ("f14", KEY_F14, 184, F14),
    ("f15", KEY_F15, 185, F15),
    ("f16", KEY_F16, 186, F16),
    ("f17", KEY_F17, 187, F17),
    ("f18", KEY_F18, 188, F18),
    ("f19", KEY_F19, 189, F19),
    ("f20", KEY_F20, 190, F20),
    ("f21", KEY_F21, 191, F21),
    ("f22", KEY_F22, 192, F22),
    ("f23", KEY_F23, 193, F23),
    ("f24", KEY_F24, 194, F24),
}

pub fn by_name(name: &str) -> Option<&'static Key> {
    let name = name.trim().to_ascii_lowercase();
    let name = match name.as_str() {
        "control" => "ctrl",
        "super" | "win" | "cmd" => "meta",
        "return" => "enter",
        "escape" => "esc",
        "spacebar" => "space",
        "bs" => "backspace",
        "del" => "delete",
        "pgup" => "pageup",
        "pgdn" => "pagedown",
        "minus" | "dash" | "hyphen" => "-",
        "equal" | "equals" | "plus" => "=",
        "bracketleft" | "leftbracket" => "[",
        "bracketright" | "rightbracket" => "]",
        "semicolon" => ";",
        "apostrophe" | "quote" => "'",
        "comma" => ",",
        "period" | "dot" => ".",
        "slash" => "/",
        "backslash" => "\\",
        "grave" | "backtick" => "`",
        "numpad+" => "numpadadd",
        other => other,
    };
    KEYS.iter()
        .find(|k| k.name == name || k.linux_name.eq_ignore_ascii_case(name))
}

pub fn by_evdev(code: u16) -> Option<&'static Key> {
    KEYS.iter().find(|k| k.evdev == code)
}

/// Printable US-QWERTY keys, grouped by consecutive Linux keycodes.
pub fn ascii_key(c: char) -> Option<(u16, bool)> {
    use evdev::*;
    const ROWS: &[(u16, &[u8], &[u8])] = &[
        (KEY_1, b"1234567890-=", b"!@#$%^&*()_+"),
        (KEY_Q, b"qwertyuiop[]", b"QWERTYUIOP{}"),
        (KEY_A, b"asdfghjkl;'`", b"ASDFGHJKL:\"~"),
        (KEY_BACKSLASH, b"\\zxcvbnm,./", b"|ZXCVBNM<>?"),
        (KEY_SPACE, b" ", b""),
    ];
    if !c.is_ascii() {
        return None;
    }
    for &(first, plain, shifted) in ROWS {
        for (row, shift) in [(plain, false), (shifted, true)] {
            if let Some(i) = row.iter().position(|&b| b == c as u8) {
                return Some((first + i as u16, shift));
            }
        }
    }
    None
}

pub fn text_keysym(c: char) -> u32 {
    match c {
        '\r' | '\n' => key::Return,
        '\t' => key::Tab,
        _ => Keysym::from_char(c).raw(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn printable_ascii_matches_us_keys() {
        let mut seen = [false; 128];
        for k in KEYS.iter().filter(|k| (32..=126).contains(&k.keysym)) {
            let plain = k.keysym as u8 as char;
            assert_eq!(ascii_key(plain), Some((k.evdev, false)), "{plain}");
            seen[plain as usize] = true;
            if plain.is_ascii_alphabetic() {
                let upper = plain.to_ascii_uppercase();
                assert_eq!(ascii_key(upper), Some((k.evdev, true)), "{upper}");
                seen[upper as usize] = true;
            }
        }
        for (shifted, code) in [
            ('!', 2),
            ('"', 40),
            ('#', 4),
            ('$', 5),
            ('%', 6),
            ('&', 8),
            ('(', 10),
            (')', 11),
            ('*', 9),
            ('+', 13),
            (':', 39),
            ('<', 51),
            ('>', 52),
            ('?', 53),
            ('@', 3),
            ('^', 7),
            ('_', 12),
            ('{', 26),
            ('|', 43),
            ('}', 27),
            ('~', 41),
        ] {
            assert_eq!(ascii_key(shifted), Some((code, true)), "{shifted}");
            seen[shifted as usize] = true;
        }
        for c in 0..=127u8 {
            assert_eq!(seen[c as usize], (32..=126).contains(&c), "{c}");
            assert_eq!(ascii_key(c as char).is_some(), seen[c as usize], "{c}");
        }
        for c in ['中', 'é', '🙂'] {
            assert_eq!(ascii_key(c), None);
        }
    }

    #[test]
    fn names_and_codes_round_trip() {
        for k in KEYS {
            assert_eq!(by_name(k.name), Some(k));
            assert_eq!(by_name(k.linux_name), Some(k));
            assert_eq!(by_evdev(k.evdev), Some(k));
            assert_ne!(k.keysym, 0);
        }
        assert_eq!(by_name("WIN").unwrap().evdev, 125);
        assert_eq!(by_name("F24").unwrap().evdev, 194);
        assert!(by_name("F25").is_none());
        for (alias, canonical) in [
            ("minus", "-"),
            ("dash", "-"),
            ("hyphen", "-"),
            ("equal", "="),
            ("equals", "="),
            ("plus", "="),
            ("bracketleft", "["),
            ("bracketright", "]"),
            ("semicolon", ";"),
            ("apostrophe", "'"),
            ("quote", "'"),
            ("comma", ","),
            ("period", "."),
            ("dot", "."),
            ("slash", "/"),
            ("backslash", "\\"),
            ("grave", "`"),
            ("backtick", "`"),
            ("spacebar", "space"),
            ("bs", "backspace"),
        ] {
            assert_eq!(
                by_name(alias).map(|k| k.evdev),
                by_name(canonical).map(|k| k.evdev),
                "alias {alias} should match {canonical}"
            );
        }
    }
    #[test]
    fn unicode_and_controls() {
        assert_eq!(text_keysym('中'), 0x01004e2d);
        assert_eq!(text_keysym('a'), 97);
        assert_eq!(text_keysym('\n'), key::Return);
    }
}
