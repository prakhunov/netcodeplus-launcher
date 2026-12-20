//! Which import Undo is for, kept beside the snapshots as
//! `LauncherImport/latest.json`: the snapshot folder of the latest import
//! that may have changed a settings file.
//!
//! [`super::apply`] points it at a new import after the copies are made and
//! right before the first settings file is written. An import that stops
//! after that (a failed write, a crash, the launcher closed, its record not
//! saved) is still the one Undo finds. One that stops before it changed no
//! settings file, and Undo stays with the import before it. Undo leaves it
//! where it is, so an undone import is never followed by an older one.
//!
//! It lives in the game folder, so it goes wherever that folder goes: an
//! update carries it along with the snapshots, a clean Reinstall starts
//! without it, and going back to an older game brings back that game's
//! own.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::read::find_in;
use super::{snapshot_dir, write_file, ImportError, SNAPSHOTS};
use crate::ut99::boundary::Closed;

/// The file in `LauncherImport` naming the latest import. Its dot keeps it
/// apart from the snapshot folders, whose names have none.
pub const LATEST_FILE: &str = "latest.json";

/// The schema of [`Latest`] this launcher writes and reads.
const LATEST_SCHEMA: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct Latest {
    schema: u32,
    /// The snapshot folder's name in `LauncherImport`.
    folder: String,
}

/// Name the snapshot folder `folder` of `snapshots` (the game folder's
/// `LauncherImport`, already checked a plain folder) as the latest import,
/// replacing the name there in one step.
///
/// # Errors
///
/// [`ImportError::Io`] when it can't be written.
pub(crate) fn point(
    inside: &Closed<'_>,
    snapshots: &Path,
    folder: &str,
) -> Result<(), ImportError> {
    let json = serde_json::to_vec_pretty(&Latest {
        schema: LATEST_SCHEMA,
        folder: folder.to_string(),
    })
    .map_err(|e| ImportError::Io(e.to_string()))?;
    write_file(inside, snapshots, &snapshots.join(LATEST_FILE), &json, true)
        .map_err(|e| ImportError::io(&e))
}

/// The snapshot folder of the latest import in the game folder `game`;
/// `None` when no import got as far as writing a settings file, or the
/// name there isn't one of a snapshot folder. Reads only.
#[must_use]
pub fn folder(game: &Path) -> Option<String> {
    let snapshots = find_in(game, SNAPSHOTS).ok().flatten()?;
    crate::ut99::links::plain_below(game, &snapshots).ok()?;
    let bytes = crate::ut99::ini::read_game_file(&snapshots.join(LATEST_FILE)).ok()?;
    let latest: Latest = serde_json::from_slice(&bytes).ok()?;
    (latest.schema == LATEST_SCHEMA && snapshot_dir(game, &latest.folder).is_some())
        .then_some(latest.folder)
}
