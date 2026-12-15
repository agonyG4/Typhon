//! Game mode: what changes on the computer while a game is played.
//!
//! The power profile and the silenced notifications belong to the bus
//! connections that asked for them and the marker is a file lock, so all of it
//! is undone by itself if the daemon goes away.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_lite::StreamExt;
use futures_lite::future::block_on;
use zbus::fdo::DBusProxy;
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use super::bus::{GAME_MODE, drain, event_fd, games_registered, notify, within};

const MAX_DESKTOP_ENTRY: u64 = 64 * 1024;

/// Tells games registered with GameMode, as they come and go.
pub struct GameWatch {
    connection: Connection,
    wake: Arc<OwnedFd>,
}

impl GameWatch {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let wake = Arc::new(event_fd()?);
        let connection = within(async {
            let connection = Connection::session().await?;
            let registrations = MessageStream::for_match_rule(
                MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .interface(GAME_MODE)?
                    .path("/com/feralinteractive/GameMode")?
                    .build(),
                &connection,
                None,
            )
            .await?;
            // GameMode quitting takes its games along.
            let owners = DBusProxy::new(&connection)
                .await?
                .receive_name_owner_changed_with_args(&[(0, GAME_MODE)])
                .await?;
            let signal = wake.clone();
            connection
                .executor()
                .spawn(
                    async move {
                        let mut changes =
                            futures_lite::stream::or(registrations.map(|_| ()), owners.map(|_| ()));
                        while changes.next().await.is_some() {
                            notify(&signal);
                        }
                    },
                    "game watch",
                )
                .detach();
            zbus::Result::Ok(connection)
        })
        .ok_or("the session bus does not answer")??;
        // Games that were there before.
        notify(&wake);
        Ok(Self { connection, wake })
    }

    pub fn wake_fd(&self) -> RawFd {
        self.wake.as_raw_fd()
    }

    /// Whether a game is registered, after a change was announced; nothing if
    /// GameMode does not say.
    pub fn playing(&self) -> Option<bool> {
        drain(&self.wake);
        within(games_registered(&self.connection)).and_then(Result::ok)
    }
}

impl Drop for GameWatch {
    fn drop(&mut self) {
        // Ends the task that listens for the signals as well.
        let _ = block_on(self.connection.clone().close());
    }
}

/// The computer set up for a game, until it is dropped.
pub struct GameSession {
    profile: Option<Connection>,
    silence: Option<(Connection, u32)>,
    _marker: Option<File>,
}

impl GameSession {
    pub fn start() -> Self {
        let report = |what: &str, error: String| {
            eprintln!("astrea-powerd: {what} during the game: {error}");
        };
        Self {
            profile: answer(hold_performance())
                .inspect_err(|error| report("no performance profile", error.clone()))
                .ok(),
            silence: answer(silence_notifications())
                .inspect_err(|error| report("notifications stay on", error.clone()))
                .ok(),
            _marker: mark()
                .inspect_err(|error| report("background work goes on", error.to_string()))
                .ok(),
        }
    }
}

impl Drop for GameSession {
    fn drop(&mut self) {
        if let Some((connection, cookie)) = self.silence.take() {
            let _ = answer(async {
                notifications(&connection)
                    .await?
                    .call_method("UnInhibit", &(cookie,))
                    .await
            });
            let _ = block_on(connection.close());
        }
        // Closing the connection is what releases the profile.
        if let Some(connection) = self.profile.take() {
            let _ = block_on(connection.close());
        }
    }
}

fn answer<T>(question: impl Future<Output = zbus::Result<T>>) -> Result<T, String> {
    within(question)
        .ok_or_else(|| String::from("no answer"))?
        .map_err(|error| error.to_string())
}

async fn hold_performance() -> zbus::Result<Connection> {
    let connection = Connection::system().await?;
    Proxy::new(
        &connection,
        "org.freedesktop.UPower.PowerProfiles",
        "/org/freedesktop/UPower/PowerProfiles",
        "org.freedesktop.UPower.PowerProfiles",
    )
    .await?
    .call_method("HoldProfile", &("performance", "Playing a game", "astrea"))
    .await?;
    Ok(connection)
}

async fn notifications(connection: &Connection) -> zbus::Result<Proxy<'static>> {
    Proxy::new(
        connection,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )
    .await
}

async fn silence_notifications() -> zbus::Result<(Connection, u32)> {
    let connection = Connection::session().await?;
    let hints: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
    let cookie = notifications(&connection)
        .await?
        .call_method("Inhibit", &("astrea", "Playing a game", hints))
        .await?
        .body()
        .deserialize()?;
    Ok((connection, cookie))
}

/// Locks `$XDG_RUNTIME_DIR/astrea-game-mode`. The file indexer and the wallpaper
/// rotation look for the lock (`F_OFD_GETLK`) before they start something.
fn mark() -> std::io::Result<File> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .ok_or_else(|| std::io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(PathBuf::from(runtime).join("astrea-game-mode"))?;
    // SAFETY: all zeroes is a valid flock: the whole file, from its start.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as libc::c_short;
    lock.l_whence = libc::SEEK_SET as libc::c_short;
    // SAFETY: `file` owns the descriptor and `lock` outlives the call.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &lock) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(file)
}

/// Whether a game session is on, in whichever process holds it.
pub fn session_marked() -> bool {
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return false;
    };
    let Ok(file) = File::open(PathBuf::from(runtime).join("astrea-game-mode")) else {
        return false;
    };
    // SAFETY: all zeroes is a valid flock: the whole file, from its start.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as libc::c_short;
    lock.l_whence = libc::SEEK_SET as libc::c_short;
    // SAFETY: `file` owns the descriptor and `lock` outlives the call. The lock
    // is only looked at, never taken.
    let asked = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_GETLK, &mut lock) };
    asked == 0 && lock.l_type != libc::F_UNLCK as libc::c_short
}

/// Whether windows of this application are games. Only worth asking for a
/// fullscreen one: launchers carry the Game category as well.
pub fn is_game(app_id: &str) -> bool {
    !app_id.is_empty()
        && (known_game(app_id)
            || application_directories()
                .iter()
                .any(|directory| listed_as_game(directory, app_id)))
}

fn known_game(app_id: &str) -> bool {
    let app_id = app_id.to_ascii_lowercase();
    app_id.starts_with("steam_app_") || app_id == "gamescope" || app_id.ends_with(".exe")
}

fn application_directories() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    let system = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| String::from("/usr/local/share:/usr/share"));
    home.into_iter()
        .chain(system.split(':').map(PathBuf::from))
        .map(|directory| directory.join("applications"))
        .collect()
}

fn listed_as_game(directory: &Path, app_id: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return false;
    };
    entries.flatten().map(|entry| entry.path()).any(|path| {
        path.extension().is_some_and(|kind| kind == "desktop")
            && read_entry(&path).is_some_and(|text| {
                let same_name = path
                    .file_stem()
                    .is_some_and(|name| name.eq_ignore_ascii_case(app_id));
                entry_is_game(&text, app_id, same_name)
            })
    })
}

fn read_entry(path: &Path) -> Option<String> {
    let mut text = String::new();
    File::open(path)
        .ok()?
        .take(MAX_DESKTOP_ENTRY)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

fn entry_is_game(text: &str, app_id: &str, same_name: bool) -> bool {
    let value = |key: &str| {
        text.lines()
            .skip_while(|line| line.trim() != "[Desktop Entry]")
            .skip(1)
            .take_while(|line| !line.starts_with('['))
            .filter_map(|line| line.split_once('='))
            .find(|(name, _)| name.trim() == key)
            .map(|(_, value)| value.trim())
    };
    (same_name || value("StartupWMClass").is_some_and(|class| class.eq_ignore_ascii_case(app_id)))
        && value("Categories")
            .is_some_and(|categories| categories.split(';').any(|one| one == "Game"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_are_told_from_other_fullscreen_windows() {
        assert!(known_game("steam_app_1091500"));
        assert!(known_game("Cyberpunk2077.exe"));
        assert!(known_game("gamescope"));
        assert!(!known_game("firefox"));
        assert!(!known_game("steam"));
    }

    #[test]
    fn desktop_entries_name_games_by_file_or_window_class() {
        let game = "[Desktop Entry]\nName=SuperTuxKart\nStartupWMClass=supertuxkart\n\
                    Categories=Game;ArcadeGame;\n";
        assert!(entry_is_game(game, "SuperTuxKart", false));
        assert!(entry_is_game(game, "net.supertuxkart.SuperTuxKart", true));
        assert!(!entry_is_game(game, "mpv", false));
        let player = "[Desktop Entry]\nCategories=AudioVideo;Player;\n\
                      [Desktop Action game]\nCategories=Game;\n";
        assert!(!entry_is_game(player, "mpv", true));
    }
}
