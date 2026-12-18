//! Persisted state of the UT99 tab.
//!
//! Lives in the launcher's state file as [`crate::LauncherState::ut99`] and is
//! read and written through [`crate::state`], so it gets the same atomic write
//! and the same "every field defaults" tolerance for files written by older
//! builds.

use std::path::PathBuf;

use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;
use serde::{Deserialize, Serialize};

/// The OldUnreal patch build an install was last built from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledBuild {
    /// OldUnreal's release tag (e.g. `"v469f-rc7"`).
    pub tag: String,
    /// Which architecture's archive was installed.
    pub arch: Arch,
    /// SHA-256 of that archive. An update is due when the build the manifest
    /// selects for this player has a different digest, which also covers a
    /// switch of channel or architecture.
    pub sha256: Sha256Digest,
}

/// The two boxes as they stood when a build was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildOptions {
    /// [`Ut99State::testing_channel`] at that time.
    pub testing_channel: bool,
    /// [`Ut99State::prefer_32bit`] at that time.
    pub prefer_32bit: bool,
}

/// What the UT99 tab remembers between runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ut99State {
    /// Root of the install the launcher created. `None` until the player
    /// installs the game from the tab; the launcher only ever manages an
    /// install it made itself.
    #[serde(default)]
    pub install_path: Option<PathBuf>,

    /// The testing box: follow the build being tried before it is approved
    /// for everyone, when there is one. Off by default.
    #[serde(default)]
    pub testing_channel: bool,

    /// Use the 32-bit build even on a machine that can run the 64-bit one, for
    /// the rare setup where the 64-bit build will not start. Off by default.
    #[serde(default)]
    pub prefer_32bit: bool,

    /// The patch build the install is on. `None` before the first install.
    #[serde(default)]
    pub installed_build: Option<InstalledBuild>,

    /// SHA-256 of the settings preset written into this install when it was
    /// first built. `None` when no preset was written (no install yet, or the
    /// manifest named none then). Kept through updates, which carry the
    /// preset's files over as the player's.
    #[serde(default)]
    pub preset_applied: Option<Sha256Digest>,

    /// Replay floor of the UT99 manifest: the highest sequence accepted from
    /// it. Kept apart from [`crate::LauncherState::highest_manifest_sequence`]
    /// because the two manifests are published independently, each with its
    /// own counter.
    #[serde(default)]
    pub highest_manifest_sequence: u64,

    /// The mouse DPI the player last used in the tab's mouse row. `None`
    /// until they set one; a state file from before the row loads as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mouse_dpi: Option<u32>,
}

impl Ut99State {
    /// Advance the UT99 manifest replay floor to `sequence` when it exceeds
    /// the highest previously accepted, returning `true` if the floor moved.
    /// Same contract as [`crate::LauncherState::record_manifest_sequence`].
    pub fn record_manifest_sequence(&mut self, sequence: u64) -> bool {
        if sequence > self.highest_manifest_sequence {
            self.highest_manifest_sequence = sequence;
            true
        } else {
            false
        }
    }

    /// Whether nothing has been recorded yet. Lets the state file omit the
    /// `ut99` object for a player who has never used the tab.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[cfg(test)]
mod tests {
    use crate::LauncherState;

    #[test]
    fn replay_floor_is_separate_from_the_ut4_manifest() {
        let mut state = LauncherState::default();
        assert!(state.record_manifest_sequence(40));
        // A UT99 manifest with a lower counter than the UT4 one is still new.
        assert!(state.ut99.record_manifest_sequence(2));
        assert!(!state.ut99.record_manifest_sequence(2));
        assert!(!state.ut99.record_manifest_sequence(1));
        assert_eq!(state.highest_manifest_sequence, 40);
        assert_eq!(state.ut99.highest_manifest_sequence, 2);
    }

    #[test]
    fn state_file_without_ut99_loads_and_stays_unchanged() {
        // A file written before the tab existed loads with pristine UT99 state,
        // and writing it back adds no `ut99` key.
        let state: LauncherState = serde_json::from_str(r#"{"channel":"stable"}"#).unwrap();
        assert!(state.ut99.is_default());
        let json = serde_json::to_value(&state).unwrap();
        assert!(json.get("ut99").is_none());
    }

    #[test]
    fn ut99_object_appears_once_the_tab_is_used() {
        let mut state = LauncherState::default();
        state.ut99.testing_channel = true;
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["ut99"]["testing_channel"], true);
    }

    #[test]
    fn unknown_ut99_fields_from_a_newer_launcher_are_ignored() {
        let state: LauncherState =
            serde_json::from_str(r#"{"ut99":{"install_path":"D:/Games/PG-UT99","added_later":1}}"#)
                .unwrap();
        assert_eq!(state.ut99.install_path, Some("D:/Games/PG-UT99".into()));
    }

    #[test]
    fn mouse_dpi_is_optional_both_ways() {
        // A file from before the mouse row loads without a DPI and is
        // written back without the key.
        let state: LauncherState =
            serde_json::from_str(r#"{"ut99":{"testing_channel":true}}"#).unwrap();
        assert_eq!(state.ut99.mouse_dpi, None);
        let json = serde_json::to_value(&state).unwrap();
        assert!(json["ut99"].get("mouse_dpi").is_none());

        let mut state = state;
        state.ut99.mouse_dpi = Some(1600);
        let json = serde_json::to_string(&state).unwrap();
        let back: LauncherState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.ut99.mouse_dpi, Some(1600));
    }
}
