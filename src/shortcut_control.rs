//! The keyboard shortcuts a person can change: their names, their factory
//! keys, and the choices saved in `shortcuts.json`. Only choices that differ
//! from the factory keys are stored, and the person's own shortcuts, which
//! run a command.

use crate::private_config::PrivateConfigFile;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const CONFIGURATION_FILE: &str = "shortcuts.json";
const VERSION: u32 = 1;
const MAX_DOCUMENT_BYTES: usize = 256 * 1024;
pub const MAX_CHORDS: usize = 4;
pub const MAX_CUSTOM: usize = 64;
const MAX_NAME_BYTES: usize = 200;
const MAX_COMMAND_BYTES: usize = 2048;
const CUSTOM_PREFIX: &str = "custom-";

const KEY_1: u16 = 2;
const KEY_ENTER: u16 = 28;
const KEY_ESC: u16 = 1;
const KEY_SYSRQ: u16 = 99;
/// Super pressed and released alone.
const KEY_SUPER: u16 = 125;
const MODIFIER_KEYS: [u16; 9] = [29, 42, 54, 56, 58, 97, 100, KEY_SUPER, 126];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Modifier {
    Super,
    Ctrl,
    Alt,
    Shift,
}

/// Held modifiers and one physical key (evdev code).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chord {
    pub modifiers: Vec<Modifier>,
    pub key: u16,
}

impl Chord {
    fn new(modifiers: &[Modifier], key: u16) -> Self {
        Self {
            modifiers: modifiers.to_vec(),
            key,
        }
    }

    fn has(&self, modifier: Modifier) -> bool {
        self.modifiers.contains(&modifier)
    }

    /// Only the Start menu uses this one.
    pub fn is_super_tap(&self) -> bool {
        self.modifiers.is_empty() && self.key == KEY_SUPER
    }

    /// One order and no repeats, so equal chords compare equal.
    fn canonical(mut self) -> Self {
        self.modifiers.sort();
        self.modifiers.dedup();
        self
    }

    /// Combinations the system keeps: agent access, the session commands and
    /// the console switch.
    fn reserved(&self) -> bool {
        use Modifier::{Alt, Ctrl, Shift, Super};
        let agent = self.modifiers == [Super, Shift] && [KEY_ENTER, KEY_ESC].contains(&self.key);
        let session =
            self.modifiers == [Ctrl, Alt, Shift] && (KEY_1..=KEY_1 + 2).contains(&self.key);
        let console = self.has(Ctrl) && self.has(Alt) && is_function_key(self.key);
        agent || session || console
    }

    /// A typing key needs a modifier other than Shift, or it could no longer
    /// be typed.
    fn usable(&self) -> bool {
        let known = self.key != 0 && self.key < 0x300 && !MODIFIER_KEYS.contains(&self.key);
        let held = self.modifiers.iter().any(|held| *held != Modifier::Shift);
        known && (held || stands_alone(self.key))
    }
}

/// F1 to F12.
fn is_function_key(key: u16) -> bool {
    matches!(key, 59..=68 | 87 | 88)
}

/// Keys that type nothing: F1 to F24, Print Screen, Scroll Lock, Pause.
fn stands_alone(key: u16) -> bool {
    is_function_key(key) || matches!(key, KEY_SYSRQ | 70 | 119 | 183..=194)
}

/// How one chord becomes the keys that run a shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    /// The chord itself.
    Single,
    /// The chord's modifiers with each number key; `key` is always 1.
    Numbers,
    /// The chord goes forward and, with Shift added, backward.
    Switcher,
}

#[derive(Debug, Clone, Copy)]
pub struct Shortcut {
    pub id: &'static str,
    pub shape: Shape,
    /// The numbers a `Numbers` shortcut covers; 10 is the 0 key.
    pub numbers: (u16, u16),
    defaults: &'static [(&'static [Modifier], u16)],
}

impl Shortcut {
    pub fn defaults(&self) -> Vec<Chord> {
        self.defaults
            .iter()
            .map(|(modifiers, key)| Chord::new(modifiers, *key))
            .collect()
    }

    /// Every key combination `chord` takes, with the number it stands for:
    /// the workspace for `Numbers`, 1 forward and 2 backward for `Switcher`.
    pub fn combinations(&self, chord: &Chord) -> Vec<(u16, Chord)> {
        match self.shape {
            Shape::Single => vec![(1, chord.clone())],
            Shape::Numbers => (self.numbers.0..=self.numbers.1)
                .map(|number| (number, Chord::new(&chord.modifiers, KEY_1 + number - 1)))
                .collect(),
            Shape::Switcher => {
                let mut back = chord.clone();
                back.modifiers.push(Modifier::Shift);
                vec![(1, chord.clone()), (2, back.canonical())]
            }
        }
    }

    fn accepts(&self, chord: &Chord) -> Result<(), ShortcutError> {
        if chord.is_super_tap() && self.id == "start_menu" {
            return Ok(());
        }
        let fits = match self.shape {
            Shape::Single => true,
            Shape::Numbers => chord.key == KEY_1 && !chord.modifiers.is_empty(),
            // Releasing the held modifier picks the window.
            Shape::Switcher => !chord.modifiers.is_empty() && !chord.has(Modifier::Shift),
        };
        if !fits || !chord.usable() {
            return Err(ShortcutError::Unusable);
        }
        if self.combinations(chord).iter().any(|(_, keys)| keys.reserved()) {
            return Err(ShortcutError::Reserved);
        }
        Ok(())
    }
}

const fn single(id: &'static str, defaults: &'static [(&'static [Modifier], u16)]) -> Shortcut {
    Shortcut {
        id,
        shape: Shape::Single,
        numbers: (1, 1),
        defaults,
    }
}

const fn numbers(
    id: &'static str,
    range: (u16, u16),
    defaults: &'static [(&'static [Modifier], u16)],
) -> Shortcut {
    Shortcut {
        id,
        shape: Shape::Numbers,
        numbers: range,
        defaults,
    }
}

use Modifier::{Alt, Ctrl, Shift, Super};

/// In the order the snapshot lists them.
pub const SHORTCUTS: &[Shortcut] = &[
    single("start_menu", &[(&[], KEY_SUPER)]),
    single("spotlight", &[(&[Super], 57)]),
    single("terminal", &[(&[Super], 16)]),
    single("files", &[(&[Super], 18)]),
    single("quick_note", &[(&[Super], 49)]),
    single("close_window", &[(&[Super], 46)]),
    single("fullscreen", &[(&[Super], 33)]),
    single("window_layout", &[(&[Super], 47)]),
    Shortcut {
        id: "switch_windows",
        shape: Shape::Switcher,
        numbers: (1, 1),
        defaults: &[(&[Alt], 15)],
    },
    single("show_desktop", &[(&[Super], 32)]),
    single("overview", &[(&[Ctrl], 103)]),
    single("app_overview", &[(&[Ctrl], 108)]),
    numbers("workspace", (1, 10), &[(&[Super], KEY_1)]),
    numbers("workspace_move", (1, 10), &[(&[Super, Shift], KEY_1)]),
    single("special", &[(&[Super], 31)]),
    single("special_move", &[(&[Super, Shift], 31)]),
    numbers("special_number", (2, 4), &[(&[Super, Alt], KEY_1)]),
    numbers("special_number_move", (2, 4), &[(&[Super, Alt, Shift], KEY_1)]),
    single("screenshot", &[(&[], KEY_SYSRQ)]),
    single(
        "screenshot_region",
        &[(&[Shift], KEY_SYSRQ), (&[Super], KEY_SYSRQ)],
    ),
    single("screenshot_live", &[(&[Super, Shift], KEY_SYSRQ)]),
    single("lock", &[(&[Super], 38)]),
    single("exit", &[(&[Alt], 25)]),
];

/// The keys one of the person's own shortcuts can have.
const CUSTOM: Shortcut = single("custom", &[]);

pub fn shortcut(id: &str) -> Option<&'static Shortcut> {
    SHORTCUTS.iter().find(|shortcut| shortcut.id == id)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutError {
    Unknown,
    /// It would swallow typing, or the shortcut cannot work with it.
    Unusable,
    /// The system keeps this combination.
    Reserved,
    /// Another shortcut has it.
    Taken(String),
    TooMany,
    /// A shortcut of one's own needs a name and a command.
    Invalid,
    Unsaved,
}

impl ShortcutError {
    /// Stable text for clients.
    pub fn detail(&self) -> String {
        match self {
            Self::Unknown => "unknown".into(),
            Self::Unusable => "unusable".into(),
            Self::Reserved => "reserved".into(),
            Self::Taken(id) => format!("taken:{id}"),
            Self::TooMany => "too_many".into(),
            Self::Invalid => "invalid".into(),
            Self::Unsaved => "unsaved".into(),
        }
    }
}

/// A shortcut the person made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomShortcut {
    /// `custom-<number>`.
    pub id: String,
    pub name: String,
    pub command: String,
    pub chords: Vec<Chord>,
}

impl CustomShortcut {
    /// Plain words run as they are, so the app starts like any other; the
    /// rest needs a shell.
    pub fn argv(&self) -> Vec<String> {
        let plain = |character: char| {
            character.is_alphanumeric() || character == ' ' || "-_./:,@+%".contains(character)
        };
        if self.command.chars().all(plain) {
            return self.command.split_whitespace().map(str::to_owned).collect();
        }
        vec!["sh".into(), "-c".into(), self.command.clone()]
    }
}

fn custom_number(id: &str) -> Option<u32> {
    id.strip_prefix(CUSTOM_PREFIX)?.parse().ok()
}

/// A trimmed line of text, within the limit.
fn line(text: &str, limit: usize) -> Result<String, ShortcutError> {
    let text = text.trim();
    if text.is_empty() || text.len() > limit || text.chars().any(char::is_control) {
        return Err(ShortcutError::Invalid);
    }
    Ok(text.to_owned())
}

/// The chords of every shortcut that differs from the factory (empty is off),
/// and the person's own shortcuts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShortcutConfiguration {
    changed: BTreeMap<&'static str, Vec<Chord>>,
    custom: Vec<CustomShortcut>,
}

impl ShortcutConfiguration {
    pub fn chords(&self, shortcut: &Shortcut) -> Vec<Chord> {
        self.changed
            .get(shortcut.id)
            .cloned()
            .unwrap_or_else(|| shortcut.defaults())
    }

    pub fn custom(&self) -> &[CustomShortcut] {
        &self.custom
    }

    fn own(&self, id: &str) -> Option<&CustomShortcut> {
        self.custom.iter().find(|own| own.id == id)
    }

    /// Every shortcut's id, how its chords work, and the chords.
    fn all(&self) -> impl Iterator<Item = (&str, &'static Shortcut, Vec<Chord>)> {
        SHORTCUTS
            .iter()
            .map(|shortcut| (shortcut.id, shortcut, self.chords(shortcut)))
            .chain(
                self.custom
                    .iter()
                    .map(|own| (own.id.as_str(), &CUSTOM, own.chords.clone())),
            )
    }

    /// The chords of other shortcuts that use a combination `chord` would take.
    fn holders(&self, id: &str, target: &Shortcut, chord: &Chord) -> Vec<(String, Chord)> {
        let wanted = target.combinations(chord);
        self.all()
            .filter(|(other, ..)| *other != id)
            .flat_map(|(other, shape, chords)| {
                chords.into_iter().map(move |held| (other, shape, held))
            })
            .filter(|(_, shape, held)| {
                shape
                    .combinations(held)
                    .iter()
                    .any(|(_, held)| wanted.iter().any(|(_, keys)| keys == held))
            })
            .map(|(other, _, held)| (other.to_owned(), held))
            .collect()
    }

    fn store(&mut self, id: &str, chords: Vec<Chord>) {
        if let Some(shortcut) = shortcut(id) {
            if chords == shortcut.defaults() {
                self.changed.remove(shortcut.id);
            } else {
                self.changed.insert(shortcut.id, chords);
            }
        } else if let Some(own) = self.custom.iter_mut().find(|own| own.id == id) {
            own.chords = chords;
        }
    }

    /// `chords` of `None` brings the factory keys back. With `replace`, any
    /// shortcut holding one of the combinations gives it up.
    pub fn with(
        &self,
        id: &str,
        chords: Option<Vec<Chord>>,
        replace: bool,
    ) -> Result<Self, ShortcutError> {
        let target = shortcut(id)
            .or_else(|| self.own(id).map(|_| &CUSTOM))
            .ok_or(ShortcutError::Unknown)?;
        let mut wanted: Vec<Chord> = Vec::new();
        for chord in chords.unwrap_or_else(|| target.defaults()) {
            let chord = chord.canonical();
            target.accepts(&chord)?;
            if !wanted.contains(&chord) {
                wanted.push(chord);
            }
        }
        if wanted.len() > MAX_CHORDS {
            return Err(ShortcutError::TooMany);
        }
        let mut next = self.clone();
        for chord in &wanted {
            for (holder, held) in self.holders(id, target, chord) {
                if !replace {
                    return Err(ShortcutError::Taken(holder));
                }
                let kept = next
                    .all()
                    .find(|(other, ..)| *other == holder)
                    .map(|(.., chords)| chords)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|kept| *kept != held)
                    .collect();
                next.store(&holder, kept);
            }
        }
        next.store(id, wanted);
        Ok(next)
    }

    /// Renames one's own shortcut or changes its command. Without an id, a new
    /// one, last and still without keys.
    pub fn with_custom(
        &self,
        id: Option<&str>,
        name: &str,
        command: &str,
    ) -> Result<Self, ShortcutError> {
        let name = line(name, MAX_NAME_BYTES)?;
        let command = line(command, MAX_COMMAND_BYTES)?;
        let mut next = self.clone();
        if let Some(id) = id {
            let own = next
                .custom
                .iter_mut()
                .find(|own| own.id == id)
                .ok_or(ShortcutError::Unknown)?;
            own.name = name;
            own.command = command;
            return Ok(next);
        }
        if next.custom.len() >= MAX_CUSTOM {
            return Err(ShortcutError::TooMany);
        }
        let last = next.custom.iter().filter_map(|own| custom_number(&own.id));
        let number = last.max().unwrap_or(0).saturating_add(1);
        next.custom.push(CustomShortcut {
            id: format!("{CUSTOM_PREFIX}{number}"),
            name,
            command,
            chords: Vec::new(),
        });
        Ok(next)
    }

    pub fn without_custom(&self, id: &str) -> Result<Self, ShortcutError> {
        self.own(id).ok_or(ShortcutError::Unknown)?;
        let mut next = self.clone();
        next.custom.retain(|own| own.id != id);
        Ok(next)
    }

    /// The factory keys. One's own shortcuts stay, less the keys that go back
    /// to a factory shortcut.
    pub fn restored(&self) -> Self {
        let mut next = Self {
            custom: self.custom.clone(),
            ..Self::default()
        };
        for own in &self.custom {
            let mut kept = own.chords.clone();
            kept.retain(|chord| next.holders(&own.id, &CUSTOM, chord).is_empty());
            next.store(&own.id, kept);
        }
        next
    }

    fn document(&self) -> Document {
        Document {
            version: VERSION,
            shortcuts: self
                .changed
                .iter()
                .map(|(id, chords)| ((*id).to_owned(), chords.clone()))
                .collect(),
            custom: self.custom.clone(),
        }
    }

    /// Entries this version does not know or cannot use are left out. A saved
    /// choice wins over a factory key it meets.
    fn from_document(document: Document) -> Self {
        let mut configuration = Self::default();
        let mut chords: Vec<(String, Vec<Chord>)> = document.shortcuts.into_iter().collect();
        for own in document.custom.into_iter().take(MAX_CUSTOM) {
            let (Ok(name), Ok(command)) = (
                line(&own.name, MAX_NAME_BYTES),
                line(&own.command, MAX_COMMAND_BYTES),
            ) else {
                continue;
            };
            if custom_number(&own.id).is_none() || configuration.own(&own.id).is_some() {
                continue;
            }
            chords.push((own.id.clone(), own.chords));
            configuration.custom.push(CustomShortcut {
                id: own.id,
                name,
                command,
                chords: Vec::new(),
            });
        }
        chords
            .into_iter()
            .fold(configuration, |configuration, (id, chords)| {
                configuration
                    .with(&id, Some(chords), true)
                    .unwrap_or(configuration)
            })
    }

    pub fn snapshot(&self) -> ShortcutSnapshot {
        ShortcutSnapshot {
            shortcuts: SHORTCUTS
                .iter()
                .map(|shortcut| ShortcutEntry {
                    id: shortcut.id.to_owned(),
                    shape: shortcut.shape,
                    numbers: [shortcut.numbers.0, shortcut.numbers.1],
                    chords: self.chords(shortcut),
                    defaults: shortcut.defaults(),
                    name: None,
                    command: None,
                })
                .chain(self.custom.iter().map(|own| ShortcutEntry {
                    id: own.id.clone(),
                    shape: CUSTOM.shape,
                    numbers: [CUSTOM.numbers.0, CUSTOM.numbers.1],
                    chords: own.chords.clone(),
                    defaults: Vec::new(),
                    name: Some(own.name.clone()),
                    command: Some(own.command.clone()),
                }))
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ShortcutSnapshot {
    pub shortcuts: Vec<ShortcutEntry>,
}

#[derive(Debug, Serialize)]
pub struct ShortcutEntry {
    pub id: String,
    pub shape: Shape,
    pub numbers: [u16; 2],
    pub chords: Vec<Chord>,
    pub defaults: Vec<Chord>,
    /// Only one's own shortcuts carry these.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// `shortcuts.set`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShortcutChange {
    pub id: String,
    /// Absent or null: the factory keys.
    #[serde(default)]
    pub chords: Option<Vec<Chord>>,
    #[serde(default)]
    pub replace: bool,
}

/// `shortcuts.custom.set`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomChange {
    /// Absent or null: a new shortcut.
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub command: String,
}

/// `shortcuts.custom.remove`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomRemoval {
    pub id: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    shortcuts: BTreeMap<String, Vec<Chord>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    custom: Vec<CustomShortcut>,
}

#[derive(Debug)]
pub struct ShortcutControlState {
    file: Option<PrivateConfigFile>,
    configuration: ShortcutConfiguration,
}

impl ShortcutControlState {
    pub fn from_environment() -> Self {
        Self::from_file(PrivateConfigFile::from_environment(CONFIGURATION_FILE).ok())
    }

    fn from_file(file: Option<PrivateConfigFile>) -> Self {
        // A missing, unreadable or invalid file means the factory keys.
        let configuration = file
            .as_ref()
            .and_then(|file| file.read_bytes(MAX_DOCUMENT_BYTES).ok())
            .and_then(|bytes| serde_json::from_slice::<Document>(&bytes).ok())
            .filter(|document| document.version == VERSION)
            .map(ShortcutConfiguration::from_document)
            .unwrap_or_default();
        Self {
            file,
            configuration,
        }
    }

    pub fn configuration(&self) -> &ShortcutConfiguration {
        &self.configuration
    }

    /// Persists first; the running shortcuts change only once saved.
    pub fn save(&mut self, configuration: ShortcutConfiguration) -> Result<(), ShortcutError> {
        let file = self.file.as_ref().ok_or(ShortcutError::Unsaved)?;
        let bytes = serde_json::to_vec_pretty(&configuration.document())
            .map_err(|_| ShortcutError::Unsaved)?;
        file.write_bytes(&bytes, MAX_DOCUMENT_BYTES)
            .map_err(|_| ShortcutError::Unsaved)?;
        self.configuration = configuration;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chords(configuration: &ShortcutConfiguration, id: &str) -> Vec<Chord> {
        configuration.chords(shortcut(id).unwrap())
    }

    #[test]
    fn factory_keys_are_valid_and_never_collide() {
        let factory = ShortcutConfiguration::default();
        for shortcut in SHORTCUTS {
            assert_eq!(
                factory.with(shortcut.id, Some(shortcut.defaults()), false),
                Ok(factory.clone()),
                "{}",
                shortcut.id
            );
        }
    }

    #[test]
    fn a_taken_combination_is_named_then_moved_on_request() {
        let factory = ShortcutConfiguration::default();
        let super_e = vec![Chord::new(&[Super], 18)];
        assert_eq!(
            factory.with("terminal", Some(super_e.clone()), false),
            Err(ShortcutError::Taken("files".into()))
        );
        let moved = factory
            .with("terminal", Some(super_e.clone()), true)
            .unwrap();
        assert_eq!(chords(&moved, "terminal"), super_e);
        assert!(chords(&moved, "files").is_empty());
        // Bringing the other one back is a collision too.
        assert_eq!(
            moved.with("files", None, false),
            Err(ShortcutError::Taken("terminal".into()))
        );
    }

    #[test]
    fn numbers_and_the_switcher_collide_with_every_key_they_take() {
        let factory = ShortcutConfiguration::default();
        for key in [KEY_1, 6, 11] {
            assert_eq!(
                factory.with("files", Some(vec![Chord::new(&[Super], key)]), false),
                Err(ShortcutError::Taken("workspace".into()))
            );
        }
        // Special workspaces only take 2 to 4.
        assert!(factory
            .with("files", Some(vec![Chord::new(&[Super, Alt], KEY_1)]), false)
            .is_ok());
        assert_eq!(
            factory.with("files", Some(vec![Chord::new(&[Shift, Alt], 15)]), false),
            Err(ShortcutError::Taken("switch_windows".into()))
        );
    }

    #[test]
    fn typing_and_system_combinations_are_refused() {
        let factory = ShortcutConfiguration::default();
        let set = |id: &str, modifiers: &[Modifier], key| {
            factory.with(id, Some(vec![Chord::new(modifiers, key)]), true)
        };
        for (id, modifiers, key) in [
            ("files", &[][..], 18),
            ("files", &[Shift][..], 18),
            ("files", &[Super][..], 42),
            ("files", &[Super][..], 0),
            // Alone, Super only opens the Start menu.
            ("files", &[][..], KEY_SUPER),
            ("switch_windows", &[][..], 59),
            ("switch_windows", &[Alt, Shift][..], 15),
            ("workspace", &[Super][..], 5),
        ] {
            assert_eq!(set(id, modifiers, key), Err(ShortcutError::Unusable));
        }
        for (modifiers, key) in [
            (&[Shift, Super][..], KEY_ENTER),
            (&[Super, Shift][..], KEY_ESC),
            (&[Ctrl, Alt][..], 59),
            (&[Shift, Alt, Ctrl][..], KEY_1),
        ] {
            assert_eq!(set("files", modifiers, key), Err(ShortcutError::Reserved));
        }
        assert_eq!(
            set("workspace", &[Ctrl, Alt, Shift], KEY_1),
            Err(ShortcutError::Reserved)
        );
        assert!(set("files", &[], 60).is_ok());
    }

    #[test]
    fn only_changes_are_saved_and_damaged_entries_are_skipped() {
        let mut state = ShortcutControlState::from_environment();
        assert_eq!(state.configuration(), &ShortcutConfiguration::default());
        let off = state.configuration().with("exit", Some(vec![]), false).unwrap();
        state.save(off.clone()).unwrap();
        assert_eq!(off.document().shortcuts.len(), 1);
        let reread = ShortcutControlState::from_file(state.file.clone());
        assert_eq!(reread.configuration(), &off);
        assert_eq!(off.with("exit", None, false), Ok(ShortcutConfiguration::default()));

        let document: Document = serde_json::from_str(
            r#"{"version":1,"shortcuts":{
                "gone":[{"modifiers":["super"],"key":20}],
                "files":[{"modifiers":[],"key":30}],
                "terminal":[{"modifiers":["super"],"key":46}]}}"#,
        )
        .unwrap();
        let loaded = ShortcutConfiguration::from_document(document);
        assert_eq!(chords(&loaded, "files"), shortcut("files").unwrap().defaults());
        assert_eq!(chords(&loaded, "terminal"), [Chord::new(&[Super], 46)]);
        assert!(chords(&loaded, "close_window").is_empty());
    }

    #[test]
    fn ones_own_shortcuts_are_made_changed_and_removed() {
        let factory = ShortcutConfiguration::default();
        let made = factory.with_custom(None, " Notes ", "kitty -e nvim").unwrap();
        let own = &made.custom()[0];
        assert_eq!((&*own.id, &*own.name), ("custom-1", "Notes"));
        let super_m = Chord::new(&[Super], 50);
        let made = made
            .with("custom-1", Some(vec![super_m.clone()]), false)
            .unwrap();
        // Its keys belong to it, both ways.
        assert_eq!(
            made.with("files", Some(vec![super_m.clone()]), false),
            Err(ShortcutError::Taken("custom-1".into()))
        );
        assert_eq!(
            made.with("custom-1", Some(vec![Chord::new(&[Super], 18)]), false),
            Err(ShortcutError::Taken("files".into()))
        );
        let edited = made.with_custom(Some("custom-1"), "Notes", "true").unwrap();
        assert_eq!(edited.custom()[0].chords, [super_m]);
        // An id is never handed to another while the last one is there.
        let two = edited.with_custom(None, "Two", "true").unwrap();
        let two = two.without_custom("custom-1").unwrap();
        assert_eq!(two.custom()[0].id, "custom-2");
        assert_eq!(
            two.with_custom(None, "Three", "true").unwrap().custom()[1].id,
            "custom-3"
        );
        for (name, command) in [("", "true"), ("x", " "), ("x", "a\nb"), ("x", "a\0b")] {
            let refused = factory.with_custom(None, name, command);
            assert_eq!(refused, Err(ShortcutError::Invalid));
        }
        assert_eq!(
            factory.with_custom(Some("files"), "x", "true"),
            Err(ShortcutError::Unknown)
        );
        assert_eq!(factory.without_custom("files"), Err(ShortcutError::Unknown));
    }

    #[test]
    fn restoring_keeps_ones_own_and_returns_borrowed_keys() {
        let own = ShortcutConfiguration::default()
            .with_custom(None, "Mine", "true")
            .unwrap();
        let super_e = Chord::new(&[Super], 18);
        let super_m = Chord::new(&[Super], 50);
        let both = Some(vec![super_e.clone(), super_m.clone()]);
        let own = own.with("custom-1", both, true).unwrap();
        assert!(chords(&own, "files").is_empty());
        let restored = own.restored();
        assert_eq!(chords(&restored, "files"), [super_e]);
        assert_eq!(restored.custom()[0].chords, [super_m]);
    }

    #[test]
    fn ones_own_shortcuts_survive_saving_and_damage() {
        let own = ShortcutConfiguration::default()
            .with_custom(None, "Mine", "echo 'a b' | wc")
            .and_then(|own| own.with("custom-1", Some(vec![Chord::new(&[Super], 18)]), true))
            .unwrap();
        let json = serde_json::to_string(&own.document()).unwrap();
        let read = |json: &str| {
            ShortcutConfiguration::from_document(serde_json::from_str(json).unwrap())
        };
        assert_eq!(read(&json), own);
        // Files from before they existed, and the factory keys, stay as short.
        let before = read(r#"{"version":1,"shortcuts":{}}"#);
        assert_eq!(before, ShortcutConfiguration::default());
        assert!(!serde_json::to_string(&before.document()).unwrap().contains("custom"));
        let damaged = read(
            r#"{"version":1,"shortcuts":{},"custom":[
                {"id":"files","name":"a","command":"b","chords":[]},
                {"id":"custom-4","name":"","command":"b","chords":[]},
                {"id":"custom-5","name":"a","command":"b","chords":[{"modifiers":[],"key":30}]},
                {"id":"custom-5","name":"c","command":"d","chords":[]}]}"#,
        );
        assert_eq!(damaged.custom().len(), 1);
        assert_eq!((&*damaged.custom()[0].name, damaged.custom()[0].chords.len()), ("a", 0));
    }

    #[test]
    fn only_commands_that_need_a_shell_get_one() {
        let argv = |command: &str| {
            let own = ShortcutConfiguration::default().with_custom(None, "x", command);
            own.unwrap().custom()[0].argv()
        };
        assert_eq!(argv("brave  --new-window"), ["brave", "--new-window"]);
        assert_eq!(argv("notify-send 'a b'"), ["sh", "-c", "notify-send 'a b'"]);
        assert_eq!(argv("~/bin/x")[0], "sh");
        assert_eq!(argv("A=1 x")[0], "sh");
    }
}
