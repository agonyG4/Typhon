//! The user's own terminal and file manager, for the shortcuts that open them.
//!
//! The choices live in the freedesktop files every app reads
//! (`xdg-terminals.list`, `mimeapps.list`), and are looked up at each launch.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

/// Its installed launcher differs from its desktop entry, so the shortcut's
/// factory command stays in charge of it.
const FACTORY_FILES: &str = "astrea-explorer.desktop";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultApp {
    Terminal,
    Files,
}

impl DefaultApp {
    /// The command of the chosen app. `None` when nothing usable was chosen.
    pub fn command(self) -> Option<Vec<String>> {
        Places::from_environment().command(self)
    }
}

struct Places {
    config: Vec<PathBuf>,
    applications: Vec<PathBuf>,
    desktops: Vec<String>,
}

impl Places {
    fn from_environment() -> Self {
        let read = |key: &str| env::var(key).ok().filter(|value| !value.is_empty());
        let home = PathBuf::from(read("HOME").unwrap_or_default());
        let list = |key: &str, fallback: &str| {
            read(key)
                .unwrap_or_else(|| fallback.to_string())
                .split(':')
                .filter(|directory| !directory.is_empty())
                .map(PathBuf::from)
                .collect::<Vec<_>>()
        };
        let config_home = read("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), Into::into);
        let data_home = read("XDG_DATA_HOME").map_or_else(|| home.join(".local/share"), Into::into);
        let mut data = vec![data_home, home.join(".local/share/flatpak/exports/share")];
        data.extend(list("XDG_DATA_DIRS", "/usr/local/share:/usr/share"));
        data.push(PathBuf::from("/var/lib/flatpak/exports/share"));
        let mut config = vec![config_home];
        config.extend(list("XDG_CONFIG_DIRS", "/etc/xdg"));
        Self {
            config,
            applications: data
                .iter()
                .map(|directory| directory.join("applications"))
                .collect(),
            desktops: read("XDG_CURRENT_DESKTOP")
                .unwrap_or_else(|| "Astrea".to_string())
                .split(':')
                .map(str::to_lowercase)
                .collect(),
        }
    }

    fn command(&self, app: DefaultApp) -> Option<Vec<String>> {
        match app {
            DefaultApp::Terminal => self.terminal().map(|(command, _)| command),
            DefaultApp::Files => {
                let texts = self.texts("mimeapps.list", &[&self.config, &self.applications]);
                let chosen = texts
                    .iter()
                    .flat_map(|text| defaults(text, "inode/directory"))
                    .find_map(|id| self.entry(id).map(|entry| (id, entry)))
                    .filter(|(id, _)| *id != FACTORY_FILES)?
                    .1;
                if !chosen.terminal {
                    return Some(chosen.command);
                }
                let (mut command, separator) = self.terminal()?;
                command.push(separator);
                command.extend(chosen.command);
                Some(command)
            }
        }
    }

    /// The terminal, and the argument that comes before a command to run in it.
    fn terminal(&self) -> Option<(Vec<String>, String)> {
        let texts = self.texts("xdg-terminals.list", &[&self.config]);
        texts
            .iter()
            .flat_map(|text| text.lines())
            .filter_map(|line| line.trim().split(':').next())
            .map(|id| id.trim_start_matches('+'))
            .filter(|id| !id.starts_with(['#', '-', '/']))
            .find_map(|id| self.entry(id))
            .map(|entry| (entry.command, entry.separator))
    }

    /// Every readable `name`, the strongest first.
    fn texts(&self, name: &str, groups: &[&[PathBuf]]) -> Vec<String> {
        groups
            .iter()
            .flat_map(|group| group.iter())
            .flat_map(|directory| {
                self.desktops
                    .iter()
                    .map(|desktop| directory.join(format!("{desktop}-{name}")))
                    .chain([directory.join(name)])
            })
            .filter_map(|path| fs::read_to_string(path).ok())
            .collect()
    }

    fn entry(&self, id: &str) -> Option<Entry> {
        if !id.ends_with(".desktop") || id.contains('/') {
            return None;
        }
        let path = self
            .applications
            .iter()
            .find_map(|directory| entry_path(directory, id))?;
        Entry::parse(&fs::read_to_string(path).ok()?)
    }
}

/// `kde-foo.desktop` is also the id of `kde/foo.desktop`.
fn entry_path(directory: &Path, id: &str) -> Option<PathBuf> {
    let direct = directory.join(id);
    if direct.is_file() {
        return Some(direct);
    }
    id.match_indices('-').find_map(|(dash, _)| {
        let inner = directory.join(&id[..dash]);
        inner
            .is_dir()
            .then(|| entry_path(&inner, &id[dash + 1..]))
            .flatten()
    })
}

/// The apps `text` names for `mime`, best first.
fn defaults<'a>(text: &'a str, mime: &str) -> Vec<&'a str> {
    group(text, "[Default Applications]")
        .find(|(key, _)| *key == mime)
        .map(|(_, value)| value.split(';').map(str::trim).collect())
        .unwrap_or_default()
}

/// The `key=value` lines of a group.
fn group<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
    text.lines()
        .map(str::trim)
        .skip_while(move |line| *line != name)
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()))
}

struct Entry {
    command: Vec<String>,
    /// It has no window of its own.
    terminal: bool,
    separator: String,
}

impl Entry {
    fn parse(text: &str) -> Option<Self> {
        let value = |name: &str| {
            group(text, "[Desktop Entry]")
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value)
        };
        if value("Hidden") == Some("true") {
            return None;
        }
        Some(Self {
            command: words(value("Exec")?)?,
            terminal: value("Terminal") == Some("true"),
            separator: value("X-TerminalArgExec").unwrap_or("-e").to_string(),
        })
    }
}

/// The arguments of an `Exec` line, without its field codes: nothing is being
/// opened. `None` when it is malformed or runs nothing.
fn words(exec: &str) -> Option<Vec<String>> {
    // The value is escaped once as a string, and again inside quotes.
    let exec = exec.replace("\\\\", "\\");
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut characters = exec.chars();
    while let Some(character) = characters.next() {
        match character {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' => {
                word.push(characters.next()?);
                started = true;
            }
            '%' => {
                if characters.next()? == '%' {
                    word.push('%');
                    started = true;
                }
            }
            ' ' | '\t' if !quoted => {
                if std::mem::take(&mut started) {
                    words.push(std::mem::take(&mut word));
                }
            }
            _ => {
                word.push(character);
                started = true;
            }
        }
    }
    if quoted {
        return None;
    }
    if started {
        words.push(word);
    }
    (!words.is_empty()).then_some(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        root: PathBuf,
        places: Places,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = env::temp_dir().join(format!("typhon-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let [config, applications] = ["config", "applications"].map(|name| root.join(name));
            fs::create_dir_all(&config).unwrap();
            fs::create_dir_all(applications.join("kde")).unwrap();
            Self {
                places: Places {
                    config: vec![config],
                    applications: vec![applications],
                    desktops: vec!["astrea".to_string()],
                },
                root,
            }
        }

        fn config(&self, name: &str, text: &str) {
            fs::write(self.root.join("config").join(name), text).unwrap();
        }

        fn app(&self, name: &str, lines: &str) {
            let path = self.root.join("applications").join(name);
            fs::write(path, format!("[Desktop Entry]\n{lines}\n")).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn nothing_chosen_leaves_the_factory_commands() {
        let fixture = Fixture::new("default-app-none");
        assert_eq!(fixture.places.command(DefaultApp::Terminal), None);
        assert_eq!(fixture.places.command(DefaultApp::Files), None);
        fixture.app(FACTORY_FILES, "Exec=explorer");
        fixture.config(
            "mimeapps.list",
            "[Default Applications]\ninode/directory=astrea-explorer.desktop\n",
        );
        assert_eq!(fixture.places.command(DefaultApp::Files), None);
    }

    #[test]
    fn the_first_installed_choice_opens() {
        let fixture = Fixture::new("default-app-chosen");
        fixture.app(
            "foot.desktop",
            "Exec=foot --title \"my foot\"\nX-TerminalArgExec=--",
        );
        fixture.app("kde/dolphin.desktop", "Exec=dolphin %u");
        fixture.app("yazi.desktop", "Exec=yazi %f\nTerminal=true");
        fixture.config(
            "xdg-terminals.list",
            "# mine\n-kitty.desktop\ngone.desktop\nfoot.desktop:new\n",
        );
        let folders = |app| format!("[Default Applications]\ninode/directory={app}\n");
        fixture.config(
            "mimeapps.list",
            &folders("gone.desktop;kde-dolphin.desktop"),
        );
        assert_eq!(
            fixture.places.command(DefaultApp::Terminal).unwrap(),
            ["foot", "--title", "my foot"]
        );
        assert_eq!(
            fixture.places.command(DefaultApp::Files).unwrap(),
            ["dolphin"]
        );
        fixture.config("astrea-mimeapps.list", &folders("yazi.desktop"));
        assert_eq!(
            fixture.places.command(DefaultApp::Files).unwrap(),
            ["foot", "--title", "my foot", "--", "yazi"]
        );
    }

    #[test]
    fn exec_lines_become_arguments() {
        assert_eq!(
            words(r#"env A=1 "/opt/a b/x" "" 50%% --icon=%i %U"#).unwrap(),
            ["env", "A=1", "/opt/a b/x", "", "50%", "--icon="]
        );
        assert_eq!(words(r#"sh -c "echo \\$HOME""#).unwrap()[2], "echo $HOME");
        assert_eq!(words("\"open"), None);
        assert_eq!(words(" %U "), None);
    }
}
