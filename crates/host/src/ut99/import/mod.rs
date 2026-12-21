//! Bringing a player's settings over from another UT99 folder into the
//! launcher's own install.
//!
//! - [`read`]: the other folder's `User.ini`, `UnrealTournament.ini` and
//!   `InstaGibPlus.ini`, read as the game reads them. That folder is only
//!   ever read.
//! - [`policy`]: what may come over, compiled in.
//! - [`plan`]: the list the player sees: this install's value next to the
//!   old one, grouped, with what stays as it is and why.
//! - [`look`]: the picture look of the old renderer, carried into every
//!   renderer here.
//! - [`package`]: the check a crosshair or hit sound pack passes before it
//!   is copied.
//! - [`apply`]: writing exactly the rows the player saw, after keeping a
//!   copy of every file it touches.
//! - [`undo`]: putting those copies back.
//! - [`export`]: this install's settings files (saved passwords left out)
//!   and the packs they name, saved into one `.zip` file.
//! - [`unpack`]: such a file checked and unpacked into a folder of the
//!   launcher's own, which the import then reads like a picked folder.
//!
//! Every write happens in the launcher's own install only
//! ([`crate::ut99::owner::installed`] first), with the game closed and the
//! install slot held by the caller.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tempfile::{NamedTempFile, TempPath};
use thiserror::Error;

use crate::fs_util::annotate;
use crate::ut99::boundary::Closed;

pub mod apply;
mod dest;
pub mod export;
pub mod igplus;
pub mod latest;
pub mod look;
pub mod package;
pub mod plan;
pub mod policy;
pub mod read;
#[cfg(test)]
mod shim;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_apply;
#[cfg(test)]
mod tests_export;
#[cfg(test)]
mod tests_plan;
#[cfg(test)]
mod tests_wire;
pub mod undo;
pub mod unpack;

/// The folder of the game folder that holds the copies made before each
/// import. The game reads its settings only from `System`, so it never
/// reads these.
pub const SNAPSHOTS: &str = "LauncherImport";

/// The record of an import, in its snapshot folder.
pub const RECORD_FILE: &str = "import.json";

/// The schema of [`Record`] this launcher writes and reads.
const RECORD_SCHEMA: u32 = 1;

/// Why an import or an undo did nothing. Each message is the sentence the
/// tab shows.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ImportError {
    /// The install is not one the launcher can prove it made.
    #[error("{0}")]
    NotOurs(String),
    /// The other folder can't be used.
    #[error("{}", .0.sentence())]
    Folder(read::FolderError),
    /// Something changed since the list was shown.
    #[error("Your settings changed since this list was made. Look at the list again.")]
    Changed,
    /// Nothing ticked, or nothing to import.
    #[error("Your settings there already match this install. Nothing to import.")]
    Nothing,
    /// The only rows sent have a question with no answer.
    #[error("Answer the question under InstaGibPlus crosshair, then click Import again.")]
    Unanswered,
    /// The only rows sent were a declined question whose crosshairs stay as
    /// they are; the sentence says why.
    #[error("{0}")]
    Kept(String),
    /// The game is running.
    #[error("Close Unreal Tournament first. It saves its settings when it closes and would undo the import.")]
    GameRunning,
    /// This install's files can't be read.
    #[error("{0}")]
    Target(String),
    /// No import to undo.
    #[error("There's no import to undo.")]
    NoImport,
    /// The import was made on another build of the game.
    #[error(
        "The import was made before your game was updated or switched, so it can't be undone."
    )]
    OtherBuild,
    /// A read or write failed; the message names the file.
    #[error("{0}")]
    Io(String),
}

impl ImportError {
    fn io(e: &io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// Size and SHA-256 of a file's bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    /// SHA-256, lower-case hex.
    pub sha256: String,
    /// Size in bytes.
    pub size: u64,
}

impl Fingerprint {
    /// The fingerprint of `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            sha256: read::hex(&Sha256::digest(bytes)),
            size: bytes.len() as u64,
        }
    }
}

/// One settings file an import wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    /// Its name in `System`.
    pub name: String,
    /// Its bytes before the import; `None` when the import created it.
    pub before: Option<Fingerprint>,
    /// Its bytes after the import; `None` until the write finished.
    pub after: Option<Fingerprint>,
}

/// Where an import stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The copies are made and the files are being written.
    Writing,
    /// Written.
    Done,
    /// Undone.
    Undone,
}

/// What an import did, saved as [`RECORD_FILE`] in its snapshot folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// [`RECORD_SCHEMA`].
    pub schema: u32,
    /// The folder the settings came from.
    pub source: String,
    /// When the import started.
    pub at: DateTime<Utc>,
    /// The build tag of the install it was written into.
    pub build: String,
    /// Where it stands.
    pub state: State,
    /// The settings files written, each copied into the folder first.
    pub files: Vec<FileRecord>,
    /// Packs copied, as `Folder/Name` relative to the game folder.
    pub packs: Vec<String>,
    /// How many settings were written.
    pub settings: usize,
}

impl Record {
    /// Read the record in the snapshot folder `dir`.
    ///
    /// # Errors
    ///
    /// [`ImportError::NoImport`] when there is none or it can't be read.
    pub fn load(dir: &Path) -> Result<Self, ImportError> {
        let bytes = crate::ut99::ini::read_game_file(&dir.join(RECORD_FILE))
            .map_err(|_| ImportError::NoImport)?;
        let record: Self = serde_json::from_slice(&bytes).map_err(|_| ImportError::NoImport)?;
        if record.schema != RECORD_SCHEMA {
            return Err(ImportError::NoImport);
        }
        Ok(record)
    }

    /// Write the record into the snapshot folder `dir`, replacing the one
    /// there in one step.
    ///
    /// # Errors
    ///
    /// [`ImportError::Io`] when it can't be written.
    pub fn save(&self, inside: &Closed<'_>, dir: &Path) -> Result<(), ImportError> {
        let json = serde_json::to_vec_pretty(self).map_err(|e| ImportError::Io(e.to_string()))?;
        write_file(inside, dir, &dir.join(RECORD_FILE), &json, true)
            .map_err(|e| ImportError::io(&e))
    }
}

/// The snapshot folder named `name` of the game folder `game`. `None` for a
/// name that is not a plain folder name.
#[must_use]
pub fn snapshot_dir(game: &Path, name: &str) -> Option<PathBuf> {
    let plain = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then(|| game.join(SNAPSHOTS).join(name))
}

/// Write `bytes` to `target` through a temporary file in `dir`, flushed
/// and moved into place: over a file there when `replace`, otherwise never
/// (an error of kind [`io::ErrorKind::AlreadyExists`] then).
pub(crate) fn write_file(
    inside: &Closed<'_>,
    dir: &Path,
    target: &Path,
    bytes: &[u8],
    replace: bool,
) -> io::Result<()> {
    let dest = inside
        .file_at(target)
        .map_err(|e| annotate(e, "place file", target))?;
    let tmp = staged_in(dir, bytes)?;
    let placed = if replace {
        crate::ut99::commit::replace_atomic(inside, tmp, &dest)
    } else {
        crate::ut99::commit::place_new(inside, tmp, &dest)
    };
    placed.map_err(|e| annotate(e, "place file", target))
}

/// `bytes` in a temporary file in `dir`, flushed to disk and closed, ready
/// to be moved into place; deleted when dropped.
pub(crate) fn staged_in(dir: &Path, bytes: &[u8]) -> io::Result<TempPath> {
    let mut tmp =
        NamedTempFile::new_in(dir).map_err(|e| annotate(e, "create temporary file", dir))?;
    tmp.write_all(bytes)
        .map_err(|e| annotate(e, "write temporary file", tmp.path()))?;
    let path = tmp.path().to_path_buf();
    crate::ut99::commit::finish(tmp).map_err(|e| annotate(e, "sync temporary file", &path))
}
