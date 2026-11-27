//! The names the user gave desktops in Mission Control, kept across restarts.

use crate::private_config::PrivateConfigFile;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const CONFIGURATION_FILE: &str = "workspaces.json";
const MAX_DOCUMENT_BYTES: usize = 16 * 1024;
/// Longest desktop name kept, in characters; matches the overview's limit.
const MAX_NAME_CHARS: usize = 64;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceNamesDocument {
    pub version: u32,
    /// Workspace number to name.
    pub names: BTreeMap<u32, String>,
}

impl WorkspaceNamesDocument {
    /// The saved names, or none when the file is missing or invalid.
    pub fn load() -> BTreeMap<u32, String> {
        let Ok(file) = PrivateConfigFile::from_environment(CONFIGURATION_FILE) else {
            return BTreeMap::new();
        };
        let Ok(bytes) = file.read_bytes(MAX_DOCUMENT_BYTES) else {
            return BTreeMap::new();
        };
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> BTreeMap<u32, String> {
        match serde_json::from_slice::<Self>(bytes) {
            Ok(document) if document.version == 1 => document
                .names
                .into_iter()
                .filter(|(number, name)| {
                    *number > 0
                        && !name.trim().is_empty()
                        && name.chars().count() <= MAX_NAME_CHARS
                        && !name.chars().any(char::is_control)
                })
                .collect(),
            _ => BTreeMap::new(),
        }
    }

    pub fn save(names: BTreeMap<u32, String>) -> Result<(), String> {
        let file = PrivateConfigFile::from_environment(CONFIGURATION_FILE)
            .map_err(|error| format!("workspace names unavailable: {error:?}"))?;
        let document = Self { version: 1, names };
        let bytes = serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?;
        file.write_bytes(&bytes, MAX_DOCUMENT_BYTES)
            .map_err(|error| format!("workspace names not saved: {error:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_round_trips_and_drops_bad_names() {
        let json = br#"{"version":1,"names":{"1":"Work","2":"  ","0":"Zero","3":"a\nb"}}"#;
        let names = WorkspaceNamesDocument::parse(json);
        assert_eq!(names, BTreeMap::from([(1, "Work".to_owned())]));
        assert!(WorkspaceNamesDocument::parse(br#"{"version":2,"names":{"1":"x"}}"#).is_empty());
        assert!(WorkspaceNamesDocument::parse(br#"{"version":1,"names":{},"x":1}"#).is_empty());
    }
}
