//! Linux evdev key codes (from linux/input-event-codes.h) and the US-layout
//! mapping used by the headless control protocol.

pub const KEY_ESC: u32 = 1;
pub const KEY_LEFTSHIFT: u32 = 42;
pub const KEY_LEFTCTRL: u32 = 29;
pub const KEY_LEFTALT: u32 = 56;
pub const KEY_LEFTMETA: u32 = 125;

/// A parsed key combination: modifiers pressed first, then the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyCombo {
    pub modifiers: Vec<u32>,
    pub key: u32,
}

fn modifier_code(name: &str) -> Option<u32> {
    match name {
        "ctrl" | "control" => Some(KEY_LEFTCTRL),
        "shift" => Some(KEY_LEFTSHIFT),
        "alt" => Some(KEY_LEFTALT),
        "super" | "meta" | "win" | "cmd" => Some(KEY_LEFTMETA),
        _ => None,
    }
}

fn named_key_code(name: &str) -> Option<u32> {
    let code = match name {
        "a" => 30,
        "b" => 48,
        "c" => 46,
        "d" => 32,
        "e" => 18,
        "f" => 33,
        "g" => 34,
        "h" => 35,
        "i" => 23,
        "j" => 36,
        "k" => 37,
        "l" => 38,
        "m" => 50,
        "n" => 49,
        "o" => 24,
        "p" => 25,
        "q" => 16,
        "r" => 19,
        "s" => 31,
        "t" => 20,
        "u" => 22,
        "v" => 47,
        "w" => 17,
        "x" => 45,
        "y" => 21,
        "z" => 44,
        "1" => 2,
        "2" => 3,
        "3" => 4,
        "4" => 5,
        "5" => 6,
        "6" => 7,
        "7" => 8,
        "8" => 9,
        "9" => 10,
        "0" => 11,
        "enter" | "return" => 28,
        "tab" => 15,
        "esc" | "escape" => KEY_ESC,
        "backspace" => 14,
        "delete" => 111,
        "space" => 57,
        "up" => 103,
        "down" => 108,
        "left" => 105,
        "right" => 106,
        "home" => 102,
        "end" => 107,
        "pageup" => 104,
        "pagedown" => 109,
        "f1" => 59,
        "f2" => 60,
        "f3" => 61,
        "f4" => 62,
        "f5" => 63,
        "f6" => 64,
        "f7" => 65,
        "f8" => 66,
        "f9" => 67,
        "f10" => 68,
        "f11" => 87,
        "f12" => 88,
        "minus" => 12,
        "equal" => 13,
        "comma" => 51,
        "period" => 52,
        "slash" => 53,
        "semicolon" => 39,
        "apostrophe" => 40,
        "bracketleft" => 26,
        "bracketright" => 27,
        "backslash" => 43,
        "grave" => 41,
        _ => return None,
    };
    Some(code)
}

/// Parses a combo such as `ctrl+shift+t`, `enter` or `super+f1`.
/// Exactly one non-modifier key must be named, last.
pub fn parse_key_combo(text: &str) -> Result<KeyCombo, String> {
    let normalized = text.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err("empty key combination".to_string());
    }
    let parts: Vec<&str> = normalized.split('+').map(str::trim).collect();
    let (key_name, modifier_names) = parts
        .split_last()
        .ok_or_else(|| "empty key combination".to_string())?;
    let mut modifiers = Vec::with_capacity(modifier_names.len());
    for name in modifier_names {
        let code = modifier_code(name)
            .ok_or_else(|| format!("`{name}` is not a modifier (ctrl, shift, alt, super)"))?;
        modifiers.push(code);
    }
    let key = named_key_code(key_name).ok_or_else(|| format!("unknown key `{key_name}`"))?;
    Ok(KeyCombo { modifiers, key })
}

/// Maps one ASCII character to `(evdev code, needs_shift)` on a US layout.
/// Returns `None` for anything that has no key on that layout.
pub fn ascii_key(ch: char) -> Option<(u32, bool)> {
    let (code, shift) = match ch {
        'a'..='z' => (named_key_code(&ch.to_string())?, false),
        'A'..='Z' => (named_key_code(&ch.to_ascii_lowercase().to_string())?, true),
        '1'..='9' | '0' => (named_key_code(&ch.to_string())?, false),
        '!' => (2, true),
        '@' => (3, true),
        '#' => (4, true),
        '$' => (5, true),
        '%' => (6, true),
        '^' => (7, true),
        '&' => (8, true),
        '*' => (9, true),
        '(' => (10, true),
        ')' => (11, true),
        ' ' => (57, false),
        '\n' => (28, false),
        '\t' => (15, false),
        '-' => (12, false),
        '_' => (12, true),
        '=' => (13, false),
        '+' => (13, true),
        '[' => (26, false),
        '{' => (26, true),
        ']' => (27, false),
        '}' => (27, true),
        '\\' => (43, false),
        '|' => (43, true),
        ';' => (39, false),
        ':' => (39, true),
        '\'' => (40, false),
        '"' => (40, true),
        '`' => (41, false),
        '~' => (41, true),
        ',' => (51, false),
        '<' => (51, true),
        '.' => (52, false),
        '>' => (52, true),
        '/' => (53, false),
        '?' => (53, true),
        _ => return None,
    };
    Some((code, shift))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_key_combo_parses_modifiers_and_key() {
        let combo = parse_key_combo("ctrl+shift+t").expect("combo");
        assert_eq!(combo.modifiers, vec![KEY_LEFTCTRL, KEY_LEFTSHIFT]);
        assert_eq!(combo.key, 20);
    }

    #[test]
    fn headless_key_combo_accepts_bare_key_and_aliases() {
        assert_eq!(
            parse_key_combo("Enter").expect("enter"),
            KeyCombo {
                modifiers: vec![],
                key: 28
            }
        );
        let combo = parse_key_combo("super+F1").expect("super f1");
        assert_eq!(combo.modifiers, vec![KEY_LEFTMETA]);
        assert_eq!(combo.key, 59);
        assert_eq!(parse_key_combo("control+a").unwrap().modifiers, vec![29]);
    }

    #[test]
    fn headless_key_combo_rejects_bad_input() {
        assert!(parse_key_combo("").is_err());
        assert!(parse_key_combo("ctrl+").is_err());
        assert!(parse_key_combo("foo").is_err());
        assert!(parse_key_combo("a+b").is_err());
        assert!(parse_key_combo("hyper+a").is_err());
    }

    #[test]
    fn headless_ascii_keys_map_to_us_layout() {
        assert_eq!(ascii_key('A'), Some((30, true)));
        assert_eq!(ascii_key('a'), Some((30, false)));
        assert_eq!(ascii_key('!'), Some((2, true)));
        assert_eq!(ascii_key(' '), Some((57, false)));
        assert_eq!(ascii_key('\n'), Some((28, false)));
        assert_eq!(ascii_key('0'), Some((11, false)));
        assert_eq!(ascii_key('é'), None);
        assert_eq!(ascii_key('\u{7}'), None);
    }
}
