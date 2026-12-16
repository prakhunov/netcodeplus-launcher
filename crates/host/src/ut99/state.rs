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

/// The two boxes as they stood when a build was installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

    /// The boxes as they stood when [`Self::installed_build`] was installed.
    /// `None` for an install made before this was recorded.
    #[serde(default)]
    pub installed_options: Option<BuildOptions>,

    /// The same for the build kept from before the last change. Going back to
    /// that build puts the boxes back with it; otherwise they would still
    /// select the build just left, and the tab would offer it again.
    #[serde(default)]
    pub previous_options: Option<BuildOptions>,

    /// Replay floor of the UT99 manifest: the highest sequence accepted from
    /// it. Kept apart from [`crate::LauncherState::highest_manifest_sequence`]
    /// because the two manifests are published independently, each with its
    /// own counter.
    #[serde(default)]
    pub highest_manifest_sequence: u64,
}

impl Ut99State {
    /// Record that `build` was just switched in under the current boxes. The
    /// build it replaced becomes the previous one.
    pub fn record_install(&mut self, build: InstalledBuild) {
        self.previous_options = self.installed_options.take();
        self.installed_options = Some(BuildOptions {
            testing_channel: self.testing_channel,
            prefer_32bit: self.prefer_32bit,
        });
        self.installed_build = Some(build);
    }

    /// Record that the player went back to `build`, the previous one. The
    /// boxes go back to what they were for it, when that is known.
    pub fn record_revert(&mut self, build: InstalledBuild) {
        let left = self.installed_options.take();
        if let Some(options) = self.previous_options.take() {
            self.testing_channel = options.testing_channel;
            self.prefer_32bit = options.prefer_32bit;
            self.installed_options = Some(options);
        }
        self.previous_options = left;
        self.installed_build = Some(build);
    }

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
    use super::{InstalledBuild, Ut99State};
    use crate::LauncherState;
    use ncp_manifest::ut99::Arch;
    use ncp_manifest::Sha256Digest;

    fn build(arch: Arch) -> InstalledBuild {
        InstalledBuild {
            tag: "v469f-rc7".to_owned(),
            arch,
            sha256: Sha256Digest::from_bytes([arch as u8; 32]),
        }
    }

    /// Banko 2026-12-16: ticked the 32-bit box, switched, went back. The box
    /// stayed ticked and the tab offered the 32-bit build again.
    #[test]
    fn going_back_puts_the_boxes_back_too() {
        let mut s = Ut99State::default();
        s.record_install(build(Arch::WindowsAmd64));
        s.prefer_32bit = true;
        s.record_install(build(Arch::WindowsX86));

        s.record_revert(build(Arch::WindowsAmd64));
        assert!(!s.prefer_32bit);
        assert_eq!(s.installed_build, Some(build(Arch::WindowsAmd64)));
        // The build just left is now the previous one, with its boxes.
        assert!(s.previous_options.is_some_and(|o| o.prefer_32bit));
    }

    #[test]
    fn going_back_leaves_the_boxes_alone_when_the_old_ones_are_unknown() {
        // An install made before the boxes were recorded per build.
        let mut s = Ut99State {
            installed_build: Some(build(Arch::WindowsAmd64)),
            ..Ut99State::default()
        };
        s.testing_channel = true;
        s.record_install(build(Arch::WindowsX86));
        s.record_revert(build(Arch::WindowsAmd64));
        assert!(s.testing_channel);
    }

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
}
