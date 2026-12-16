//! Video memory set aside for a game.
//!
//! NVIDIA's driver never takes video memory from one application to give it to
//! another (`dmem.low` has no effect there), but it does honour a limit. While
//! a game is played, the other applications may therefore only grow a little
//! beyond what they hold; OpenGL ones go on in system memory past that.
//!
//! A limit on the game itself would be far worse than none, so nothing is
//! limited unless the scope of every game is known.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::bus::registered_pids;

/// What an application may still take: enough to start a recording.
const MARGIN: u64 = 512 * 1024 * 1024;
const RECORD: &str = "astrea-video-memory-limits";

/// A fullscreen window of a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameWindow {
    pub app_id: String,
    /// That of a proxy for X11 windows.
    pub pid: Option<u32>,
}

/// The limits on other applications, until it is dropped.
pub struct Reservation {
    record: PathBuf,
}

impl Reservation {
    /// Nothing if there is nobody to limit or it is unclear who is playing.
    pub fn start(windows: &[GameWindow]) -> Option<Self> {
        let slice = application_slice()?;
        let scopes = Scope::all(&slice);
        let games = scopes_of_games(&scopes, windows, &registered_pids()?)?;
        let record = record_path()?;
        let limits: Vec<_> = scopes
            .iter()
            .filter(|scope| !games.contains(&scope.path) && !scope.runs_a_game())
            .filter_map(Scope::limits)
            .collect();
        if limits.is_empty() {
            return None;
        }
        // Written first, so that a crash leaves nothing limited for good.
        let mut paths = String::new();
        for (scope, _) in &limits {
            paths.push_str(scope.to_str()?);
            paths.push('\n');
        }
        fs::write(&record, paths).ok()?;
        for (scope, regions) in &limits {
            for (region, limit) in regions {
                // It may have ended in the meantime.
                let _ = fs::write(scope.join("dmem.max"), format!("{region} {limit}"));
            }
        }
        eprintln!(
            "astrea-powerd: video memory of {} applications limited",
            limits.len()
        );
        Some(Self { record })
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        release(&self.record);
    }
}

/// Lifts what a daemon that crashed left behind.
pub fn release_leftovers() {
    if let Some(record) = record_path() {
        release(&record);
    }
}

fn release(record: &Path) {
    let Ok(paths) = fs::read_to_string(record) else {
        return;
    };
    for scope in paths.lines().map(Path::new) {
        for (region, _) in regions(&scope.join("dmem.max")) {
            let _ = fs::write(scope.join("dmem.max"), format!("{region} max"));
        }
    }
    let _ = fs::remove_file(record);
}

fn record_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|runtime| PathBuf::from(runtime).join(RECORD))
}

/// Where systemd keeps the applications of this user.
fn application_slice() -> Option<PathBuf> {
    // Tried out on a slice of its own, away from the user's applications.
    if let Some(slice) = std::env::var_os("ASTREA_POWERD_APP_SLICE") {
        return Some(PathBuf::from(slice));
    }
    // SAFETY: always succeeds.
    let uid = unsafe { libc::getuid() };
    let slice = PathBuf::from(format!(
        "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/app.slice"
    ));
    slice.is_dir().then_some(slice)
}

/// The processes of one application.
struct Scope {
    path: PathBuf,
    processes: Vec<Process>,
}

struct Process {
    pid: u32,
    arguments: Vec<String>,
}

impl Scope {
    /// Services, Astrea's own among them, are left alone.
    fn all(slice: &Path) -> Vec<Self> {
        let Ok(entries) = fs::read_dir(slice) else {
            return Vec::new();
        };
        entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|kind| kind == "scope"))
            .map(|path| Self {
                processes: fs::read_to_string(path.join("cgroup.procs"))
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|pid| pid.parse().ok())
                    .map(Process::read)
                    .collect(),
                path,
            })
            .collect()
    }

    /// Its limit for each GPU it holds memory on.
    fn limits(&self) -> Option<(PathBuf, Vec<(String, u64)>)> {
        let unlimited = regions(&self.path.join("dmem.max"));
        let limits: Vec<_> = regions(&self.path.join("dmem.current"))
            .into_iter()
            .filter(|(region, used)| *used > 0 && unlimited.contains(&(region.clone(), u64::MAX)))
            .map(|(region, used)| (region, used.saturating_add(MARGIN)))
            .collect();
        (!limits.is_empty()).then(|| (self.path.clone(), limits))
    }

    fn runs_a_game(&self) -> bool {
        self.processes
            .iter()
            .any(|process| process.is_windows_program() || process.steam_game().is_some())
    }

    fn runs(&self, window: &GameWindow) -> bool {
        self.processes.iter().any(|process| {
            Some(process.pid) == window.pid
                || process
                    .steam_game()
                    .is_some_and(|game| window.app_id.strip_prefix("steam_app_") == Some(game))
                || (process.is_windows_program()
                    && process.name().eq_ignore_ascii_case(&window.app_id))
        })
    }
}

impl Process {
    fn read(pid: u32) -> Self {
        let arguments = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        Self {
            pid,
            arguments: arguments
                .split(|byte| *byte == 0)
                .map(|argument| String::from_utf8_lossy(argument).into_owned())
                .collect(),
        }
    }

    /// The file name of the program, with either kind of path.
    fn name(&self) -> &str {
        self.arguments
            .first()
            .and_then(|program| program.rsplit(['/', '\\']).next())
            .unwrap_or_default()
    }

    fn is_windows_program(&self) -> bool {
        self.name().to_ascii_lowercase().ends_with(".exe")
    }

    /// Steam runs games as `reaper SteamLaunch AppId=1091500 -- …`.
    fn steam_game(&self) -> Option<&str> {
        let launch = self
            .arguments
            .iter()
            .position(|word| word == "SteamLaunch")?;
        self.arguments.get(launch + 1)?.strip_prefix("AppId=")
    }
}

/// Nothing unless each game was found.
fn scopes_of_games(
    scopes: &[Scope],
    windows: &[GameWindow],
    registered: &[u32],
) -> Option<BTreeSet<PathBuf>> {
    if windows.is_empty() && registered.is_empty() {
        return None;
    }
    let by_window = windows
        .iter()
        .map(|window| scopes.iter().find(|scope| scope.runs(window)));
    let by_registration = registered.iter().map(|pid| {
        scopes
            .iter()
            .find(|scope| scope.processes.iter().any(|process| process.pid == *pid))
    });
    by_window
        .chain(by_registration)
        .map(|scope| scope.map(|scope| scope.path.clone()))
        .collect()
}

/// `region value` lines; `max` is the largest value.
fn regions(file: &Path) -> Vec<(String, u64)> {
    fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (region, value) = line.rsplit_once(' ')?;
            let value = if value == "max" {
                u64::MAX
            } else {
                value.parse().ok()?
            };
            Some((region.to_owned(), value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(name: &str, processes: &[(u32, &[&str])]) -> Scope {
        Scope {
            path: PathBuf::from(name),
            processes: processes
                .iter()
                .map(|(pid, arguments)| Process {
                    pid: *pid,
                    arguments: arguments.iter().map(|word| (*word).to_owned()).collect(),
                })
                .collect(),
        }
    }

    fn window(app_id: &str, pid: Option<u32>) -> GameWindow {
        GameWindow {
            app_id: app_id.to_owned(),
            pid,
        }
    }

    #[test]
    fn games_are_found_by_process_steam_number_or_program() {
        let scopes = [
            scope("browser", &[(10, &["/usr/bin/brave"])]),
            scope(
                "steam",
                &[
                    (20, &["/usr/bin/steam"]),
                    (21, &["reaper", "SteamLaunch", "AppId=1091500", "--", "x"]),
                ],
            ),
            scope("lutris", &[(30, &["Z:\\Games\\Grounded2.exe"])]),
            scope("native", &[(40, &["supertuxkart"])]),
        ];
        let found = |windows: &[GameWindow], registered: &[u32]| {
            scopes_of_games(&scopes, windows, registered)
                .map(|paths| paths.into_iter().collect::<Vec<_>>())
        };
        let path = |name: &str| Some(vec![PathBuf::from(name)]);
        // X11 windows carry the process of their proxy, here 99.
        assert_eq!(
            found(&[window("steam_app_1091500", Some(99))], &[]),
            path("steam")
        );
        assert_eq!(found(&[window("grounded2.exe", None)], &[]), path("lutris"));
        assert_eq!(
            found(&[window("supertuxkart", Some(40))], &[]),
            path("native")
        );
        assert_eq!(found(&[], &[40]), path("native"));
        // One that is not found leaves everybody alone.
        assert_eq!(found(&[window("supertuxkart", Some(99))], &[]), None);
        assert_eq!(found(&[window("supertuxkart", Some(40))], &[99]), None);
        assert_eq!(found(&[window("steam_app_10", Some(99))], &[]), None);
        assert_eq!(found(&[], &[]), None);
        assert!(scopes[1].runs_a_game() && scopes[2].runs_a_game());
        assert!(!scopes[0].runs_a_game());
    }

    #[test]
    fn limits_leave_a_margin_and_are_lifted_again() {
        let directory =
            std::env::temp_dir().join(format!("astrea-video-memory-{}", std::process::id()));
        let app = directory.join("app.scope");
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join("dmem.current"), "gpu0 1000\ngpu1 0\n").unwrap();
        fs::write(app.join("dmem.max"), "gpu0 max\ngpu1 max\n").unwrap();
        let mut scopes = Scope::all(&directory);
        assert_eq!(scopes.len(), 1);
        let limits = scopes.remove(0).limits();
        assert_eq!(
            limits,
            Some((app.clone(), vec![("gpu0".to_owned(), 1000 + MARGIN)]))
        );
        // Somebody else's limit is not touched.
        fs::write(app.join("dmem.max"), "gpu0 4096\ngpu1 max\n").unwrap();
        assert_eq!(Scope::all(&directory).remove(0).limits(), None);

        fs::write(app.join("dmem.max"), "gpu0 4096\n").unwrap();
        let record = directory.join("record");
        fs::write(&record, format!("{}\n/gone.scope\n", app.display())).unwrap();
        release(&record);
        assert_eq!(
            fs::read_to_string(app.join("dmem.max")).unwrap(),
            "gpu0 max"
        );
        assert!(!record.exists());
        fs::remove_dir_all(directory).unwrap();
    }
}
