use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const PRECOMPUTED_WINDOW_BLUR_ENV: &str = "TYPHON_EFFECT_PRECOMPUTED_WINDOW_BLUR";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PrecomputedWindowBlurPolicy {
    Off,
    #[default]
    On,
}

impl PrecomputedWindowBlurPolicy {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
        }
    }

    pub(crate) fn from_environment() -> Self {
        let (policy, unknown) = match std::env::var_os(PRECOMPUTED_WINDOW_BLUR_ENV) {
            None => parse_precomputed_window_blur_policy(None),
            Some(value) => match value.to_str() {
                Some(value) => parse_precomputed_window_blur_policy(Some(value)),
                None => (Self::Off, true),
            },
        };
        if unknown {
            warn_unknown_policy_once();
        }
        policy
    }
}

pub(crate) fn parse_precomputed_window_blur_policy(
    value: Option<&str>,
) -> (PrecomputedWindowBlurPolicy, bool) {
    match value.map(str::trim) {
        None => (PrecomputedWindowBlurPolicy::default(), false),
        Some(value) if value.eq_ignore_ascii_case("off") => {
            (PrecomputedWindowBlurPolicy::Off, false)
        }
        Some(value) if value.eq_ignore_ascii_case("on") => (PrecomputedWindowBlurPolicy::On, false),
        Some(_) => (PrecomputedWindowBlurPolicy::Off, true),
    }
}

static SHARED_BACKDROPS_DISABLED: AtomicBool = AtomicBool::new(false);

/// Runtime switch for every shared backdrop, window and shell
/// (`astreactl effects retained shared=on|off`). Off forces the exact
/// per-instance backdrop graph without a restart, for A/B of artifacts.
pub(crate) fn set_shared_backdrops_enabled(enabled: bool) {
    SHARED_BACKDROPS_DISABLED.store(!enabled, Ordering::Relaxed);
}

pub(crate) fn shared_backdrops_enabled() -> bool {
    !SHARED_BACKDROPS_DISABLED.load(Ordering::Relaxed)
}

/// Runtime bisection switches for on-screen-only blur artifacts
/// (`astreactl effects retained checkpoint=|fusion=|coverage=on|off`).
static CHECKPOINT_CACHE_DISABLED: AtomicBool = AtomicBool::new(false);
static TERMINAL_FUSION_DISABLED: AtomicBool = AtomicBool::new(false);
static COVERAGE_DISABLED: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_checkpoint_cache_enabled(enabled: bool) {
    CHECKPOINT_CACHE_DISABLED.store(!enabled, Ordering::Relaxed);
}

pub(crate) fn checkpoint_cache_enabled() -> bool {
    !CHECKPOINT_CACHE_DISABLED.load(Ordering::Relaxed)
}

pub(crate) fn set_terminal_fusion_allowed(enabled: bool) {
    TERMINAL_FUSION_DISABLED.store(!enabled, Ordering::Relaxed);
}

pub(crate) fn terminal_fusion_allowed() -> bool {
    !TERMINAL_FUSION_DISABLED.load(Ordering::Relaxed)
}

pub(crate) fn set_effect_coverage_enabled(enabled: bool) {
    COVERAGE_DISABLED.store(!enabled, Ordering::Relaxed);
}

pub(crate) fn effect_coverage_enabled() -> bool {
    !COVERAGE_DISABLED.load(Ordering::Relaxed)
}

fn warn_unknown_policy_once() {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!("warning: unknown {PRECOMPUTED_WINDOW_BLUR_ENV}; expected off or on, using off");
    }
}

#[cfg(test)]
mod tests {
    use super::super::precomputed_window_blur::{
        PrecomputedWindowBlurPolicy, parse_precomputed_window_blur_policy,
    };

    #[test]
    fn policy_defaults_on_and_accepts_an_explicit_opt_out() {
        assert_eq!(
            parse_precomputed_window_blur_policy(None),
            (PrecomputedWindowBlurPolicy::On, false)
        );
        assert_eq!(
            parse_precomputed_window_blur_policy(Some("off")),
            (PrecomputedWindowBlurPolicy::Off, false)
        );
        assert_eq!(
            parse_precomputed_window_blur_policy(Some("OFF")),
            (PrecomputedWindowBlurPolicy::Off, false)
        );
        assert_eq!(
            parse_precomputed_window_blur_policy(Some(" on ")),
            (PrecomputedWindowBlurPolicy::On, false)
        );
        assert_eq!(
            parse_precomputed_window_blur_policy(Some("aggressive")),
            (PrecomputedWindowBlurPolicy::Off, true)
        );
    }

    #[test]
    fn policy_environment_wrapper_reads_the_process_setting() {
        use std::ffi::OsString;

        let _environment_lock = crate::native_output::ASTREA_ENV_LOCK.lock().unwrap();
        let previous = std::env::var_os(super::PRECOMPUTED_WINDOW_BLUR_ENV);
        struct RestoreEnvironment(Option<OsString>);
        impl Drop for RestoreEnvironment {
            fn drop(&mut self) {
                // SAFETY: the test owns ASTREA_ENV_LOCK until this guard drops.
                unsafe {
                    if let Some(value) = self.0.take() {
                        std::env::set_var(super::PRECOMPUTED_WINDOW_BLUR_ENV, value);
                    } else {
                        std::env::remove_var(super::PRECOMPUTED_WINDOW_BLUR_ENV);
                    }
                }
            }
        }
        let _restore = RestoreEnvironment(previous);
        // SAFETY: ASTREA_ENV_LOCK serializes this environment mutation.
        unsafe { std::env::set_var(super::PRECOMPUTED_WINDOW_BLUR_ENV, " OFF ") };

        assert_eq!(
            PrecomputedWindowBlurPolicy::from_environment(),
            PrecomputedWindowBlurPolicy::Off
        );
    }
}
