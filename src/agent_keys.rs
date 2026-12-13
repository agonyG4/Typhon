//! Key names and text for synthetic input: Linux evdev codes (from
//! linux/input-event-codes.h), the US mapping, and the keymaps that make agent
//! typing independent of the user's layout.

use xkbcommon::xkb;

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

/// XKB real-modifier bit of a modifier key code.
pub fn modifier_mask(code: u32) -> u32 {
    match code {
        KEY_LEFTSHIFT => 1,
        KEY_LEFTCTRL => 4,
        KEY_LEFTALT => 8,
        KEY_LEFTMETA => 64,
        _ => 0,
    }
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

/// The main typing block as `(evdev code, XKB key name)`. Characters without a
/// US key go on its AltGr levels, which applications treat as ordinary text.
const TYPING_BLOCK: [(u32, &str); 47] = [
    (2, "AE01"),
    (3, "AE02"),
    (4, "AE03"),
    (5, "AE04"),
    (6, "AE05"),
    (7, "AE06"),
    (8, "AE07"),
    (9, "AE08"),
    (10, "AE09"),
    (11, "AE10"),
    (12, "AE11"),
    (13, "AE12"),
    (16, "AD01"),
    (17, "AD02"),
    (18, "AD03"),
    (19, "AD04"),
    (20, "AD05"),
    (21, "AD06"),
    (22, "AD07"),
    (23, "AD08"),
    (24, "AD09"),
    (25, "AD10"),
    (26, "AD11"),
    (27, "AD12"),
    (30, "AC01"),
    (31, "AC02"),
    (32, "AC03"),
    (33, "AC04"),
    (34, "AC05"),
    (35, "AC06"),
    (36, "AC07"),
    (37, "AC08"),
    (38, "AC09"),
    (39, "AC10"),
    (40, "AC11"),
    (41, "TLDE"),
    (43, "BKSL"),
    (44, "AB01"),
    (45, "AB02"),
    (46, "AB03"),
    (47, "AB04"),
    (48, "AB05"),
    (49, "AB06"),
    (50, "AB07"),
    (51, "AB08"),
    (52, "AB09"),
    (53, "AB10"),
];

/// Distinct non-US characters one keymap holds: levels three and four.
pub const MAX_EXTRA_CHARS: usize = TYPING_BLOCK.len() * 2;

const SHIFT: u32 = 1;
/// `Mod5`, where the `pc` symbols put `ISO_Level3_Shift` (AltGr).
const LEVEL3: u32 = 128;

/// XKB keycodes are evdev codes shifted by eight.
#[cfg(test)]
const XKB_OFFSET: u32 = 8;

/// Key presses and the one keymap that gives them their meaning. One keymap per
/// sequence: X11 clients read queued keys through the newest one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeySequence {
    /// XKB text-v1 keymap, without the trailing NUL.
    pub keymap: String,
    /// `(evdev code, real-modifier mask)` per press.
    pub keys: Vec<(u32, u32)>,
}

/// The US keymap, matching `ascii_key` and `parse_key_combo`, with `extra`
/// characters on the AltGr levels of the typing block.
fn keymap_with(extra: &[char]) -> Result<String, String> {
    let mut overrides = String::new();
    for (&(_, name), pair) in TYPING_BLOCK.iter().zip(extra.chunks(2)) {
        let symbol = |index: usize| {
            pair.get(index).map_or_else(
                || "NoSymbol".to_string(),
                |&ch| format!("U{:04X}", u32::from(ch)),
            )
        };
        // `NoSymbol` keeps what the included layout has on that level.
        overrides.push_str(&format!(
            "override key <{name}> {{ type[Group1] = \"FOUR_LEVEL\", \
             symbols[Group1] = [ NoSymbol, NoSymbol, {}, {} ] }};\n",
            symbol(0),
            symbol(1)
        ));
    }
    let source = format!(
        "xkb_keymap {{\n\
         xkb_keycodes {{ include \"evdev+aliases(qwerty)\" }};\n\
         xkb_types {{ include \"complete\" }};\n\
         xkb_compat {{ include \"complete\" }};\n\
         xkb_symbols {{ include \"pc+us+inet(evdev)\"\n{overrides}}};\n}};\n"
    );
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    xkb::Keymap::new_from_string(
        &context,
        source,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .map(|keymap| keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1))
    .ok_or_else(|| "cannot compile the agent keymap".to_string())
}

/// One key combo on the US layout.
pub fn combo_sequence(combo: &KeyCombo) -> Result<KeySequence, String> {
    let modifiers = combo
        .modifiers
        .iter()
        .fold(0, |mask, &code| mask | modifier_mask(code));
    Ok(KeySequence {
        keymap: keymap_with(&[])?,
        keys: vec![(combo.key, modifiers)],
    })
}

/// The presses that type `text`. Validates all of it before anything is typed.
pub fn text_sequence(text: &str) -> Result<KeySequence, String> {
    let mut extra = Vec::new();
    let mut keys = Vec::new();
    for ch in text.chars() {
        if let Some((code, shift)) = ascii_key(ch) {
            keys.push((code, if shift { SHIFT } else { 0 }));
            continue;
        }
        if ch.is_control() {
            return Err(format!("cannot type control character {ch:?}"));
        }
        let index = match extra.iter().position(|&known| known == ch) {
            Some(index) => index,
            None if extra.len() < MAX_EXTRA_CHARS => {
                extra.push(ch);
                extra.len() - 1
            }
            None => {
                return Err(format!(
                    "more than {MAX_EXTRA_CHARS} different non-US characters; type it in parts"
                ));
            }
        };
        let shift = if index % 2 == 1 { SHIFT } else { 0 };
        keys.push((TYPING_BLOCK[index / 2].0, LEVEL3 | shift));
    }
    Ok(KeySequence {
        keymap: keymap_with(&extra)?,
        keys,
    })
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

    /// What a client decodes from a sequence: the text its keymap produces.
    fn decode(sequence: &KeySequence) -> String {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_string(
            &context,
            sequence.keymap.clone(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("keymap");
        let mut state = xkb::State::new(&keymap);
        sequence
            .keys
            .iter()
            .map(|&(code, mods)| {
                state.update_mask(mods, 0, 0, 0, 0, 0);
                state.key_get_utf8(xkb::Keycode::new(code + XKB_OFFSET))
            })
            .collect()
    }

    #[test]
    fn one_keymap_types_us_and_other_characters() {
        // `\n` decodes as a carriage return.
        let text = "Ação: é ç ü € — 日本 😀 ~/x_1 {A} fim!";
        let sequence = text_sequence(text).expect("sequence");
        assert_eq!(decode(&sequence), text);
    }

    #[test]
    fn a_full_keymap_holds_every_extra_character() {
        let text: String = (0x4e00..0x4e00 + MAX_EXTRA_CHARS as u32)
            .filter_map(char::from_u32)
            .chain("abc ABC".chars())
            .collect();
        assert_eq!(decode(&text_sequence(&text).expect("sequence")), text);
        assert!(text_sequence(&format!("{text}é")).is_err());
    }

    #[test]
    fn control_characters_are_refused() {
        assert!(text_sequence("a\u{1b}b").is_err());
        assert!(text_sequence("a\r").is_err());
    }
}
