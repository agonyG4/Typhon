//! What the computer does when nobody is using it, and while a game is played:
//! policy shared by `astrea-powerd` and the launch decision in the compositor.
//!
//! Eclipse Settings writes `AstreaOS/typhon/power.json`; a time of zero means
//! never. Without the file there are no times and game mode is on.

mod bus;
pub mod controllers;
pub mod games;
pub mod inhibit;
pub mod video_memory;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const CONFIG_FILE: &str = "power.json";
const MAX_CONFIG_BYTES: u64 = 4096;
/// Longest time a setting may hold: one day.
pub const MAX_MINUTES: u32 = 24 * 60;
/// How long the user is warned before the computer is shut down.
pub const SHUTDOWN_NOTICE: Duration = Duration::from_secs(60);
/// Pause before looking again at something that keeps the computer awake.
pub const HOLD_RECHECK: Duration = Duration::from_secs(60);
/// Pause before repeating an action that failed or had no effect.
const RETRY: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub display_off_minutes: u32,
    pub suspend_minutes: u32,
    pub shutdown_minutes: u32,
    /// Set the computer up for games while one is played.
    pub game_mode: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            display_off_minutes: 0,
            suspend_minutes: 0,
            shutdown_minutes: 0,
            game_mode: true,
        }
    }
}

impl Config {
    /// Whether the daemon has anything to do.
    pub const fn enabled(&self) -> bool {
        self.game_mode || self.has_idle_times()
    }

    pub const fn has_idle_times(&self) -> bool {
        self.display_off_minutes != 0 || self.suspend_minutes != 0 || self.shutdown_minutes != 0
    }

    pub const fn minutes(&self, stage: Stage) -> u32 {
        match stage {
            Stage::DisplayOff => self.display_off_minutes,
            Stage::Suspend => self.suspend_minutes,
            Stage::Shutdown => self.shutdown_minutes,
        }
    }

    fn parse(text: &str) -> Result<Self, String> {
        let config: Self = serde_json::from_str(text).map_err(|error| error.to_string())?;
        if Stage::ALL
            .iter()
            .any(|stage| config.minutes(*stage) > MAX_MINUTES)
        {
            return Err(format!("times go up to {MAX_MINUTES} minutes"));
        }
        Ok(config)
    }
}

pub fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("AstreaOS/typhon").join(CONFIG_FILE))
}

/// The stored policy, or the default one when there is none.
pub fn load(path: &Path) -> Result<Config, String> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Config::default());
        }
        Err(error) => return Err(error.to_string()),
    };
    let mut text = String::new();
    file.take(MAX_CONFIG_BYTES)
        .read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    Config::parse(&text)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    DisplayOff,
    Suspend,
    Shutdown,
}

impl Stage {
    pub const ALL: [Self; 3] = [Self::DisplayOff, Self::Suspend, Self::Shutdown];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    DisplayOff,
    Suspend,
    /// Tell the user the computer is about to shut down.
    WarnShutdown,
    Shutdown,
    /// The user came back during the notice.
    WithdrawWarning,
}

/// Follows the idle stages and says what to do and when to look again.
#[derive(Debug, Default)]
pub struct Planner {
    display_off: Option<Instant>,
    suspend: Option<Instant>,
    shutdown: Option<Instant>,
    warned: bool,
}

impl Planner {
    pub fn idled(&mut self, stage: Stage, now: Instant) {
        *self.due_mut(stage) = Some(now);
    }

    /// Activity, or something that asks for the computer to stay awake.
    pub fn resumed(&mut self, stage: Stage) -> Option<Action> {
        *self.due_mut(stage) = None;
        (stage == Stage::Shutdown && std::mem::take(&mut self.warned))
            .then_some(Action::WithdrawWarning)
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        [self.display_off, self.suspend, self.shutdown]
            .into_iter()
            .flatten()
            .min()
    }

    /// The action due now. `held` tells whether something keeps the computer
    /// from carrying it out; it is asked only for an action that is due.
    pub fn next_action(
        &mut self,
        now: Instant,
        mut held: impl FnMut(Stage) -> bool,
    ) -> Option<Action> {
        for stage in Stage::ALL {
            if self.due_mut(stage).is_none_or(|due| due > now) {
                continue;
            }
            if held(stage) {
                *self.due_mut(stage) = Some(now + HOLD_RECHECK);
                if stage == Stage::Shutdown && std::mem::take(&mut self.warned) {
                    return Some(Action::WithdrawWarning);
                }
                continue;
            }
            return Some(match stage {
                Stage::DisplayOff => {
                    self.display_off = None;
                    Action::DisplayOff
                }
                Stage::Suspend => {
                    self.suspend = Some(now + RETRY);
                    Action::Suspend
                }
                Stage::Shutdown if self.warned => {
                    self.warned = false;
                    self.shutdown = Some(now + RETRY);
                    Action::Shutdown
                }
                Stage::Shutdown => {
                    self.warned = true;
                    self.shutdown = Some(now + SHUTDOWN_NOTICE);
                    Action::WarnShutdown
                }
            });
        }
        None
    }

    /// The compositor did not take the request; try again while still idle.
    pub fn display_off_failed(&mut self, now: Instant) {
        self.display_off = Some(now + RETRY);
    }

    fn due_mut(&mut self, stage: Stage) -> &mut Option<Instant> {
        match stage {
            Stage::DisplayOff => &mut self.display_off,
            Stage::Suspend => &mut self.suspend,
            Stage::Shutdown => &mut self.shutdown,
        }
    }
}

/// Whether logind's `BlockInhibited` list stops this stage.
pub fn blocked_by_logind(stage: Stage, inhibited: &str) -> bool {
    let what: &[&str] = match stage {
        Stage::DisplayOff => &["idle"],
        Stage::Suspend => &["idle", "sleep"],
        Stage::Shutdown => &["idle", "shutdown"],
    };
    inhibited.split(':').any(|lock| what.contains(&lock))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    #[test]
    fn config_defaults_to_game_mode_only_and_rejects_bad_values() {
        let default = Config::parse("{}").unwrap();
        assert!(default.game_mode && !default.has_idle_times());
        assert!(!Config::parse(r#"{"game_mode":false}"#).unwrap().enabled());
        let config = Config::parse(r#"{"display_off_minutes":10}"#).unwrap();
        assert!(config.enabled());
        assert_eq!(config.minutes(Stage::DisplayOff), 10);
        assert_eq!(config.minutes(Stage::Suspend), 0);
        assert!(Config::parse(r#"{"suspend_minutes":-1}"#).is_err());
        assert!(Config::parse(r#"{"suspend_minutes":1441}"#).is_err());
        assert!(Config::parse(r#"{"hibernate_minutes":5}"#).is_err());
        assert_eq!(
            load(Path::new("/nonexistent/power.json")),
            Ok(Config::default())
        );
    }

    #[test]
    fn display_and_suspend_run_when_idle() {
        let start = Instant::now();
        let mut planner = Planner::default();
        assert_eq!(planner.next_deadline(), None);
        planner.idled(Stage::DisplayOff, start);
        assert_eq!(
            planner.next_action(start, |_| false),
            Some(Action::DisplayOff)
        );
        assert_eq!(planner.next_action(start, |_| false), None);
        assert_eq!(planner.next_deadline(), None);
        planner.idled(Stage::Suspend, start);
        assert_eq!(planner.next_action(start, |_| false), Some(Action::Suspend));
        // Still idle later on: the suspend did not happen, ask again.
        assert_eq!(planner.next_action(start + seconds(1), |_| false), None);
        assert_eq!(
            planner.next_action(start + RETRY, |_| false),
            Some(Action::Suspend)
        );
        planner.resumed(Stage::Suspend);
        assert_eq!(planner.next_deadline(), None);
    }

    #[test]
    fn a_hold_postpones_only_its_stage() {
        let start = Instant::now();
        let mut planner = Planner::default();
        planner.idled(Stage::DisplayOff, start);
        planner.idled(Stage::Suspend, start);
        let playing = |stage| stage == Stage::Suspend;
        assert_eq!(
            planner.next_action(start, playing),
            Some(Action::DisplayOff)
        );
        assert_eq!(planner.next_action(start, playing), None);
        assert_eq!(planner.next_deadline(), Some(start + HOLD_RECHECK));
        assert_eq!(
            planner.next_action(start + HOLD_RECHECK, |_| false),
            Some(Action::Suspend)
        );
    }

    #[test]
    fn shutting_down_always_comes_after_a_full_notice() {
        let start = Instant::now();
        let mut planner = Planner::default();
        planner.idled(Stage::Shutdown, start);
        assert_eq!(
            planner.next_action(start, |_| false),
            Some(Action::WarnShutdown)
        );
        assert_eq!(planner.next_action(start + seconds(59), |_| false), None);
        // Something started during the notice: it is taken back, and a new
        // one is given once the computer is free again.
        let later = start + SHUTDOWN_NOTICE;
        assert_eq!(
            planner.next_action(later, |_| true),
            Some(Action::WithdrawWarning)
        );
        let later = later + HOLD_RECHECK;
        assert_eq!(
            planner.next_action(later, |_| false),
            Some(Action::WarnShutdown)
        );
        assert_eq!(
            planner.next_action(later + SHUTDOWN_NOTICE, |_| false),
            Some(Action::Shutdown)
        );
    }

    #[test]
    fn coming_back_cancels_the_shutdown() {
        let start = Instant::now();
        let mut planner = Planner::default();
        planner.idled(Stage::Shutdown, start);
        planner.next_action(start, |_| false);
        assert_eq!(
            planner.resumed(Stage::Shutdown),
            Some(Action::WithdrawWarning)
        );
        assert_eq!(planner.resumed(Stage::Shutdown), None);
        assert_eq!(planner.next_action(start + seconds(600), |_| false), None);
    }

    #[test]
    fn logind_locks_apply_to_the_matching_stage() {
        assert!(blocked_by_logind(Stage::DisplayOff, "shutdown:idle"));
        assert!(blocked_by_logind(Stage::Suspend, "sleep"));
        assert!(!blocked_by_logind(
            Stage::Shutdown,
            "sleep:handle-power-key"
        ));
        assert!(!blocked_by_logind(Stage::Suspend, ""));
    }
}
