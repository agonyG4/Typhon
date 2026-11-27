//! Persisted Adaptive Sync (VRR) policy for `display.vrr.*`.
//!
//! At startup `OBLIVION_ONE_VRR` wins when it is set; otherwise the policy
//! last chosen through `display.vrr.set` is restored, and Auto is the default.
//! A missing or unreadable file never fails startup: it falls back to Auto.

use crate::compositor::VrrPolicy;
use crate::control_snapshots::DisplayVrrSnapshot;
use crate::private_config::{PrivateConfigError, PrivateConfigFile};
use serde::{Deserialize, Serialize};

pub const VRR_ENVIRONMENT_VARIABLE: &str = "OBLIVION_ONE_VRR";
const CONFIG_FILE: &str = "display-vrr.json";
const MAX_CONFIG_BYTES: usize = 256;

/// Where the active policy came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VrrPolicySource {
    /// `OBLIVION_ONE_VRR` was set when the compositor started.
    Environment,
    /// Restored from the saved file, or set at runtime (and saved).
    Saved,
    /// Nothing chose a policy; Auto.
    Default,
}

impl VrrPolicySource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Environment => "environment",
            Self::Saved => "saved",
            Self::Default => "default",
        }
    }
}

/// Strict control-protocol spelling: exactly `off`, `auto` or `on`. The
/// environment aliases (`0`, `true`, ...) are not accepted on the wire.
pub fn parse_vrr_policy(value: &str) -> Option<VrrPolicy> {
    match value {
        "off" => Some(VrrPolicy::Off),
        "auto" => Some(VrrPolicy::Auto),
        "on" => Some(VrrPolicy::On),
        _ => None,
    }
}

pub fn display_vrr_snapshot(policy: VrrPolicy, source: VrrPolicySource) -> DisplayVrrSnapshot {
    DisplayVrrSnapshot {
        policy: policy.as_str().to_string(),
        source: source.as_str().to_string(),
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DisplayVrrDocument {
    policy: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayVrrStore {
    file: Result<PrivateConfigFile, PrivateConfigError>,
}

impl DisplayVrrStore {
    pub fn from_environment() -> Self {
        Self {
            file: PrivateConfigFile::from_environment(CONFIG_FILE),
        }
    }

    #[cfg(test)]
    fn in_config_home(config_home: std::path::PathBuf) -> Self {
        Self {
            file: PrivateConfigFile::new(config_home, CONFIG_FILE),
        }
    }

    /// The saved policy, or `None` when the file is missing, insecure or not
    /// a valid document.
    pub fn load(&self) -> Option<VrrPolicy> {
        let bytes = self.file.as_ref().ok()?.read_bytes(MAX_CONFIG_BYTES).ok()?;
        let document: DisplayVrrDocument = serde_json::from_slice(&bytes).ok()?;
        parse_vrr_policy(&document.policy)
    }

    pub fn save(&self, policy: VrrPolicy) -> Result<(), PrivateConfigError> {
        let bytes = serde_json::to_vec(&DisplayVrrDocument {
            policy: policy.as_str().to_string(),
        })
        .map_err(|_| PrivateConfigError::WriteFailed)?;
        self.file
            .as_ref()
            .map_err(|error| *error)?
            .write_bytes(&bytes, MAX_CONFIG_BYTES)
    }
}

/// Startup precedence: environment > saved > default (Auto).
/// `environment` is the already-parsed `OBLIVION_ONE_VRR` value, if set.
pub fn select_startup_vrr_policy(
    environment: Option<VrrPolicy>,
    store: &DisplayVrrStore,
) -> (VrrPolicy, VrrPolicySource) {
    if let Some(policy) = environment {
        return (policy, VrrPolicySource::Environment);
    }
    match store.load() {
        Some(policy) => (policy, VrrPolicySource::Saved),
        None => (VrrPolicy::Auto, VrrPolicySource::Default),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_directory() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "typhon-display-vrr-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[test]
    fn wire_policy_accepts_exactly_off_auto_on() {
        assert_eq!(parse_vrr_policy("off"), Some(VrrPolicy::Off));
        assert_eq!(parse_vrr_policy("auto"), Some(VrrPolicy::Auto));
        assert_eq!(parse_vrr_policy("on"), Some(VrrPolicy::On));
        for rejected in ["", "On", " on", "1", "true", "disabled", "adaptive"] {
            assert_eq!(parse_vrr_policy(rejected), None, "value {rejected:?}");
        }
    }

    #[test]
    fn snapshot_uses_the_camel_case_wire_shape() {
        assert_eq!(
            serde_json::to_value(display_vrr_snapshot(VrrPolicy::On, VrrPolicySource::Saved))
                .unwrap(),
            serde_json::json!({"policy": "on", "source": "saved"})
        );
        assert_eq!(
            serde_json::to_value(display_vrr_snapshot(
                VrrPolicy::Auto,
                VrrPolicySource::Environment
            ))
            .unwrap(),
            serde_json::json!({"policy": "auto", "source": "environment"})
        );
    }

    #[test]
    fn saved_policy_round_trips_with_a_private_file() {
        let directory = temp_directory();
        let store = DisplayVrrStore::in_config_home(directory.clone());
        assert_eq!(store.load(), None);
        for policy in [VrrPolicy::Off, VrrPolicy::On, VrrPolicy::Auto] {
            store.save(policy).unwrap();
            assert_eq!(store.load(), Some(policy));
            // A restart builds a fresh store over the same file.
            assert_eq!(
                DisplayVrrStore::in_config_home(directory.clone()).load(),
                Some(policy)
            );
        }
        let file = directory.join("AstreaOS/typhon/display-vrr.json");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"policy":"auto"}"#);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn startup_precedence_is_environment_then_saved_then_default() {
        let directory = temp_directory();
        let store = DisplayVrrStore::in_config_home(directory.clone());
        assert_eq!(
            select_startup_vrr_policy(None, &store),
            (VrrPolicy::Auto, VrrPolicySource::Default)
        );
        store.save(VrrPolicy::Off).unwrap();
        assert_eq!(
            select_startup_vrr_policy(None, &store),
            (VrrPolicy::Off, VrrPolicySource::Saved)
        );
        assert_eq!(
            select_startup_vrr_policy(Some(VrrPolicy::On), &store),
            (VrrPolicy::On, VrrPolicySource::Environment)
        );
        // The environment wins even when it names the default.
        assert_eq!(
            select_startup_vrr_policy(Some(VrrPolicy::Auto), &store),
            (VrrPolicy::Auto, VrrPolicySource::Environment)
        );
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn invalid_or_unavailable_files_fall_back_to_default() {
        let directory = temp_directory();
        let store = DisplayVrrStore::in_config_home(directory.clone());
        store.save(VrrPolicy::On).unwrap();
        let file = directory.join("AstreaOS/typhon/display-vrr.json");
        for garbage in [
            r#"{"policy":"turbo"}"#,
            r#"{"policy":"on","extra":1}"#,
            "not json",
            "",
        ] {
            fs::write(&file, garbage).unwrap();
            assert_eq!(
                select_startup_vrr_policy(None, &store),
                (VrrPolicy::Auto, VrrPolicySource::Default),
                "contents {garbage:?}"
            );
        }
        let unavailable = DisplayVrrStore {
            file: Err(PrivateConfigError::Insecure),
        };
        assert_eq!(
            select_startup_vrr_policy(None, &unavailable),
            (VrrPolicy::Auto, VrrPolicySource::Default)
        );
        assert_eq!(
            unavailable.save(VrrPolicy::On),
            Err(PrivateConfigError::Insecure)
        );
        let _ = fs::remove_dir_all(directory);
    }
}
