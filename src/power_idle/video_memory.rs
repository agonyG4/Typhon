//! Video memory set aside for a game.
//!
//! NVIDIA's driver never takes video memory from one application to give it to
//! another (`dmem.low` has no effect there), but it does honour a limit. While
//! a game is played, the other applications may therefore only grow a little
//! beyond what they hold; OpenGL ones go on in system memory past that.
//!
//! Once the card is nearly full they also give back what they hold. With a
//! limit below its use, the driver moves the textures of an OpenGL application
//! to system memory the next time it draws, so hidden windows are roused.
//!
//! A limit on the game itself would be far worse than none, so nothing is
//! limited unless the scope of every game is known.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::bus::registered_pids;
use crate::astreactl::{client, discovery};

/// What an application may still take: enough to start a recording.
const MARGIN: u64 = 512 * 1024 * 1024;
/// The card is nearly full when less than this is left. About half of it is
/// held by the driver itself and not accounted to anybody.
const SCARCE: u64 = 1280 * 1024 * 1024;
/// Applications that hold less are not worth disturbing.
const WORTHWHILE: u64 = 256 * 1024 * 1024;
const CHECK: Duration = Duration::from_secs(1);
/// How long an application has to give memory back.
const SQUEEZE: Duration = Duration::from_secs(3);
/// One that was squeezed is left alone for this long.
const REST: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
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
    /// Those that may be made to give memory back.
    lenders: Vec<PathBuf>,
    squeezed: Vec<Squeezed>,
    next_check: Instant,
}

struct Squeezed {
    scope: PathBuf,
    region: String,
    held: u64,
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
                set_limit(scope, region, *limit);
            }
        }
        eprintln!(
            "astrea-powerd: video memory of {} applications limited",
            limits.len()
        );
        Some(Self {
            record,
            lenders: limits.into_iter().map(|(scope, _)| scope).collect(),
            squeezed: Vec::new(),
            next_check: Instant::now(),
        })
    }

    pub fn next_check(&self) -> Option<Instant> {
        (!self.lenders.is_empty()).then_some(self.next_check)
    }

    /// Makes applications give memory back if the card is nearly full.
    pub fn check(&mut self, now: Instant) {
        if self.lenders.is_empty() || now < self.next_check {
            return;
        }
        self.next_check = now + CHECK;
        if !self.squeezed.is_empty() {
            self.relax();
            self.next_check = now + REST;
            return;
        }
        for region in scarce_regions(Path::new(CGROUPS)) {
            self.squeeze(&region);
        }
        if !self.squeezed.is_empty() {
            rouse(&self.squeezed);
            self.next_check = now + SQUEEZE;
        }
    }

    fn squeeze(&mut self, region: &str) {
        for path in &self.lenders {
            let Some(held) = value(&path.join("dmem.current"), region) else {
                continue;
            };
            // Vulkan and CUDA fail at the limit, for instance a recording.
            if held < WORTHWHILE || !Scope::read(path.clone()).can_spill() {
                continue;
            }
            if set_limit(path, region, held / 2) {
                self.squeezed.push(Squeezed {
                    scope: path.clone(),
                    region: region.to_owned(),
                    held,
                });
            }
        }
    }

    /// Back to a limit with a margin. Those that gave nothing are not asked
    /// again.
    fn relax(&mut self) {
        let mut freed = 0;
        for Squeezed {
            scope,
            region,
            held,
        } in self.squeezed.drain(..)
        {
            let holds = value(&scope.join("dmem.current"), &region).unwrap_or(0);
            set_limit(&scope, &region, holds.saturating_add(MARGIN));
            let given = held.saturating_sub(holds);
            freed += given;
            if given < held / 10 {
                self.lenders.retain(|lender| *lender != scope);
            }
        }
        eprintln!(
            "astrea-powerd: {} MiB of video memory given back for the game",
            freed / (1024 * 1024)
        );
    }
}

const CGROUPS: &str = "/sys/fs/cgroup";

/// The GPUs on which the sessions have left little.
fn scarce_regions(cgroups: &Path) -> Vec<String> {
    let used = regions(&cgroups.join("user.slice/dmem.current"));
    regions(&cgroups.join("dmem.capacity"))
        .into_iter()
        .filter(|(region, capacity)| {
            used.iter()
                .any(|(name, used)| name == region && capacity.saturating_sub(*used) < SCARCE)
        })
        .map(|(region, _)| region)
        .collect()
}

/// Lets the windows of these applications paint, hidden or not.
fn rouse(squeezed: &[Squeezed]) {
    let mut pids = BTreeSet::new();
    for Squeezed { scope, .. } in squeezed {
        for process in Scope::read(scope.clone()).processes {
            // The process that draws may have a scope of its own, apart from
            // the one that owns the windows.
            let mut pid = process.pid;
            while pid > 1 && pids.insert(pid) {
                let Some(parent) = parent(pid) else { break };
                pid = parent;
            }
        }
    }
    let Ok(socket) = discovery::discover_socket(None, None) else {
        return;
    };
    if let Err(error) = client::request_value(
        &socket,
        "windows.rouse",
        serde_json::json!({ "pids": pids }),
        REQUEST_TIMEOUT,
    ) {
        eprintln!("astrea-powerd: hidden windows are not roused: {error}");
    }
}

fn parent(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name before it may hold anything, parentheses included.
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(1)?.parse().ok()
}

fn set_limit(scope: &Path, region: &str, limit: u64) -> bool {
    fs::write(scope.join("dmem.max"), format!("{region} {limit}")).is_ok()
}

fn value(file: &Path, region: &str) -> Option<u64> {
    regions(file)
        .into_iter()
        .find_map(|(name, value)| (name == region).then_some(value))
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
            .map(Self::read)
            .collect()
    }

    fn read(path: PathBuf) -> Self {
        Self {
            processes: fs::read_to_string(path.join("cgroup.procs"))
                .unwrap_or_default()
                .lines()
                .filter_map(|pid| pid.parse().ok())
                .map(Process::read)
                .collect(),
            path,
        }
    }

    /// Whether it draws with OpenGL and neither computes nor records.
    fn can_spill(&self) -> bool {
        let mut draws = false;
        for process in &self.processes {
            let maps = fs::read_to_string(format!("/proc/{}/maps", process.pid));
            let maps = maps.unwrap_or_default();
            if maps.contains("/libcuda.so") || maps.contains("/libnvidia-encode.so") {
                return false;
            }
            draws |= maps.contains("/libEGL_nvidia.so") || maps.contains("/libnvidia-eglcore.so");
        }
        draws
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
    fn a_card_is_scarce_when_little_is_left() {
        let root = std::env::temp_dir().join(format!("astrea-scarce-{}", std::process::id()));
        fs::create_dir_all(root.join("user.slice")).unwrap();
        let used = |gpu0: u64, gpu1: u64| {
            fs::write(
                root.join("user.slice/dmem.current"),
                format!("gpu0 {gpu0}\ngpu1 {gpu1}\n"),
            )
            .unwrap();
            scarce_regions(&root)
        };
        let capacity = 4 * SCARCE;
        fs::write(
            root.join("dmem.capacity"),
            format!("gpu0 {capacity}\ngpu1 {capacity}\n"),
        )
        .unwrap();
        assert!(used(0, 3 * SCARCE).is_empty());
        assert_eq!(used(0, 3 * SCARCE + 1), ["gpu1"]);
        assert_eq!(used(capacity, 0), ["gpu0"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_parent_of_a_process_is_found() {
        assert_eq!(
            parent(std::process::id()),
            Some(std::os::unix::process::parent_id())
        );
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
