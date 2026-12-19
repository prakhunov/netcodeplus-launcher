//! Persisted state of the UT99 tab.
//!
//! Kept in a file of its own, [`STATE_FILE`], next to the launcher's
//! `state.json`, so the UT4 code never reads or writes it and a UT4 save can
//! never undo a UT99 one. Written whole and atomically, like `state.json`,
//! and every field defaults, so a file written by an older build loads.
//!
//! Builds before this file kept the same object as the `ut99` key of
//! `state.json`. [`read`] takes that object over while [`STATE_FILE`] does
//! not exist yet; the first write then creates [`STATE_FILE`] from it, and
//! the key in `state.json` is never looked at again. The launcher's state
//! type carries that key through its own reads and writes unchanged
//! ([`crate::LauncherState::legacy_ut99`]), in builds with and without the
//! tab, so a UT4 save in between does not lose it.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::error::{Result, StateError};

/// File name of the UT99 state, next to the launcher's `state.json`.
pub const STATE_FILE: &str = "ut99-state.json";

/// The key of `state.json` that held this state before [`STATE_FILE`].
const LEGACY_KEY: &str = "ut99";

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
    /// it. Kept apart from the UT4 manifest's floor because the two manifests
    /// are published independently, each with its own counter.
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
    pub fn record_manifest_sequence(&mut self, sequence: u64) -> bool {
        if sequence > self.highest_manifest_sequence {
            self.highest_manifest_sequence = sequence;
            true
        } else {
            false
        }
    }
}

/// Read the UT99 state from `path` ([`STATE_FILE`]). While that file does not
/// exist yet, the `ut99` object of the launcher's state file at `legacy` is
/// read instead; with neither, or with an object that is not a UT99 state,
/// the state is the default one.
///
/// # Errors
///
/// [`StateError::Io`] when either file can't be read for another reason than
/// not being there, [`StateError::Json`] when [`STATE_FILE`] is not a UT99
/// state. A `state.json` that is not JSON at all gives the default state.
pub fn read(path: &Path, legacy: &Path) -> Result<Ut99State> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == ErrorKind::NotFound => read_legacy(legacy),
        Err(e) => Err(StateError::Io(e)),
    }
}

/// The `ut99` object of the launcher's state file at `path`, see [`read`].
fn read_legacy(path: &Path) -> Result<Ut99State> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Ut99State::default()),
        Err(e) => return Err(StateError::Io(e)),
    };
    let object = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|mut file| file.get_mut(LEGACY_KEY).map(serde_json::Value::take));
    Ok(match object {
        Some(object) => serde_json::from_value(object).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "the old UT99 state in state.json can't be read; starting fresh");
            Ut99State::default()
        }),
        None => Ut99State::default(),
    })
}

/// Write `state` to `path` ([`STATE_FILE`]) atomically: a temp file in the same
/// folder, flushed, then renamed over the old file, so a crash leaves either
/// the old state or the new one.
///
/// # Errors
///
/// [`StateError::NoParentDir`] for a path without a folder, [`StateError::Io`]
/// for any I/O error.
pub fn write(path: &Path, state: &Ut99State) -> Result<()> {
    let json = serde_json::to_vec_pretty(state)?;
    let parent = path
        .parent()
        .ok_or_else(|| StateError::NoParentDir(path.to_path_buf()))?;
    fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(&json)?;
    tmp.as_file_mut().sync_all()?;
    tmp.persist(path).map_err(|e| StateError::Io(e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LauncherState;

    fn files() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let legacy = dir.path().join("state.json");
        (dir, path, legacy)
    }

    fn sample() -> Ut99State {
        Ut99State {
            install_path: Some("D:/Games/PG-UT99".into()),
            testing_channel: true,
            prefer_32bit: true,
            installed_build: Some(InstalledBuild {
                tag: "v469f-rc7".to_string(),
                arch: Arch::WindowsX86,
                sha256: Sha256Digest::from_bytes([7; 32]),
            }),
            preset_applied: Some(Sha256Digest::from_bytes([8; 32])),
            highest_manifest_sequence: 41,
            mouse_dpi: Some(1600),
        }
    }

    #[test]
    fn replay_floor_only_moves_up() {
        let mut state = Ut99State::default();
        assert!(state.record_manifest_sequence(2));
        assert!(!state.record_manifest_sequence(2));
        assert!(!state.record_manifest_sequence(1));
        assert_eq!(state.highest_manifest_sequence, 2);
    }

    #[test]
    fn written_state_reads_back_equal() {
        let (_dir, path, legacy) = files();
        write(&path, &sample()).unwrap();
        assert_eq!(read(&path, &legacy).unwrap(), sample());
    }

    #[test]
    fn nothing_anywhere_is_the_default_state() {
        let (_dir, path, legacy) = files();
        assert_eq!(read(&path, &legacy).unwrap(), Ut99State::default());
        fs::write(&legacy, r#"{"channel":"stable"}"#).unwrap();
        assert_eq!(read(&path, &legacy).unwrap(), Ut99State::default());
    }

    #[test]
    fn the_old_object_survives_a_save_without_the_tab_and_is_taken_over() {
        let (_dir, path, legacy) = files();
        // A state file of an earlier build, which kept the tab's state in it.
        let old = serde_json::json!({
            "channel": "stable",
            "highest_manifest_sequence": 12,
            "ut99": serde_json::to_value(sample()).unwrap(),
        });
        fs::write(&legacy, serde_json::to_vec(&old).unwrap()).unwrap();

        // A save of the launcher's own state in between: what a build without
        // the tab (or any UT4 change) does to the file.
        let mut launcher = crate::state::read(&legacy).unwrap().unwrap();
        launcher.channel = "beta".to_string();
        crate::state::write(&legacy, &launcher).unwrap();

        // The tab's state is still all there, and the first write moves it
        // into its own file.
        assert_eq!(read(&path, &legacy).unwrap(), sample());
        let mut state = read(&path, &legacy).unwrap();
        state.mouse_dpi = Some(800);
        write(&path, &state).unwrap();
        assert_eq!(
            read(&path, &legacy).unwrap(),
            Ut99State {
                mouse_dpi: Some(800),
                ..sample()
            }
        );
        // From then on the old object is not read.
        fs::remove_file(&legacy).unwrap();
        assert_eq!(read(&path, &legacy).unwrap().mouse_dpi, Some(800));
    }

    #[test]
    fn a_malformed_old_object_starts_fresh_and_breaks_nothing() {
        let (_dir, path, legacy) = files();
        fs::write(
            &legacy,
            r#"{"channel":"beta","ut99":{"install_path":5,"installed_build":"x"}}"#,
        )
        .unwrap();
        assert_eq!(read(&path, &legacy).unwrap(), Ut99State::default());
        let launcher: LauncherState = crate::state::read(&legacy).unwrap().unwrap();
        assert_eq!(launcher.channel, "beta");
    }

    #[test]
    fn unknown_fields_from_a_newer_launcher_are_ignored() {
        let (_dir, path, legacy) = files();
        fs::write(
            &path,
            r#"{"install_path":"D:/Games/PG-UT99","added_later":1}"#,
        )
        .unwrap();
        assert_eq!(
            read(&path, &legacy).unwrap().install_path,
            Some("D:/Games/PG-UT99".into())
        );
    }

    #[test]
    fn mouse_dpi_is_optional_both_ways() {
        let (_dir, path, legacy) = files();
        fs::write(&path, r#"{"testing_channel":true}"#).unwrap();
        let state = read(&path, &legacy).unwrap();
        assert_eq!(state.mouse_dpi, None);
        write(&path, &state).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(json.get("mouse_dpi").is_none());
    }

    #[test]
    fn a_damaged_own_file_is_an_error_not_a_fresh_start() {
        let (_dir, path, legacy) = files();
        fs::write(
            &legacy,
            serde_json::to_vec(&serde_json::json!({"ut99": sample()})).unwrap(),
        )
        .unwrap();
        fs::write(&path, b"{").unwrap();
        assert!(matches!(read(&path, &legacy), Err(StateError::Json(_))));
    }
}
