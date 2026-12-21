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
//! - [`apply`]: writing exactly the rows the player saw, after a settings
//!   backup ([`crate::ut99::backup`]) when the player wants one.
//! - [`export`]: this install's settings files (saved passwords left out)
//!   and the packs they name, saved into one `.zip` file.
//! - [`unpack`]: such a file checked and unpacked into a folder of the
//!   launcher's own, which the import then reads like a picked folder.
//!
//! Every write happens in the launcher's own install only
//! ([`crate::ut99::owner::installed`] first), with the game closed and the
//! install slot held by the caller.

use std::io::{self, Write};
use std::path::Path;

use tempfile::{NamedTempFile, TempPath};
use thiserror::Error;

use crate::fs_util::annotate;
use crate::ut99::boundary::Closed;

pub mod apply;
mod dest;
pub mod export;
pub mod igplus;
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
pub mod unpack;

/// Why an import did nothing or stopped. Each message is the sentence the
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
    /// A read or write failed; the message names the file.
    #[error("{0}")]
    Io(String),
}

impl ImportError {
    fn io(e: &io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// Write `bytes` to `target` through a temporary file in `dir`, flushed
/// and moved into place only where nothing is (an error of kind
/// [`io::ErrorKind::AlreadyExists`] when something is).
pub(crate) fn write_file(
    inside: &Closed<'_>,
    dir: &Path,
    target: &Path,
    bytes: &[u8],
) -> io::Result<()> {
    let dest = inside
        .file_at(target)
        .map_err(|e| annotate(e, "place file", target))?;
    let tmp = staged_in(dir, bytes)?;
    crate::ut99::commit::place_new(inside, tmp, &dest)
        .map_err(|e| annotate(e, "place file", target))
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
