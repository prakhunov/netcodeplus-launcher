//! Putting the settings files back as they were before an import.
//!
//! For each file the import's record names:
//!
//! - its current bytes equal the copy: nothing to do;
//! - otherwise the current file is copied beside itself as
//!   `<name>.backup-<stamp>.ini` (`-2` and up when taken, never over a
//!   file), the name a settings reset uses, then the copy replaces it in one
//!   step;
//! - a file the import created is kept under that backup name and taken out
//!   of the way. Nothing is deleted without a copy.
//!
//! Copied packs stay: once their settings are gone they are unused, and the
//! player may use them by now. Undo needs no network. It is offered for the
//! latest import that is `writing` or `done`, while the install is still on
//! the build it was written into.

use std::fs;
use std::path::{Path, PathBuf};

use super::read::find_in;
use super::{snapshot_dir, write_file, Fingerprint, ImportError, Record, State};
use crate::ut99::owner;
use crate::ut99::preset::{write_backup, SettingsFile};
use crate::ut99::switch::game_dir;

/// What [`undo`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undone {
    /// The dated copies of the files it replaced, by file name.
    pub backups: Vec<String>,
    /// The files it put back.
    pub restored: Vec<String>,
}

/// The latest import as the tab shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Last {
    /// Its record.
    pub record: Record,
    /// Undo can run: `writing` or `done`, and the install's build is the one
    /// it was written into.
    pub can_undo: bool,
    /// A file it wrote changed since (the game saves its settings when it
    /// closes): Undo then also takes those changes away.
    pub changed_since: bool,
}

fn system_of(root: &Path) -> PathBuf {
    let game = game_dir(root);
    find_in(&game, "System")
        .ok()
        .flatten()
        .unwrap_or_else(|| game.join("System"))
}

/// The current bytes of `name` in `system`, when there is such a file.
fn current(system: &Path, name: &str) -> Result<Option<(PathBuf, Vec<u8>)>, ImportError> {
    let Some(path) = find_in(system, name).map_err(|e| ImportError::io(&e))? else {
        return Ok(None);
    };
    let bytes = fs::read(&path).map_err(|e| ImportError::io(&e))?;
    Ok(Some((path, bytes)))
}

/// The import in the snapshot folder `folder` of the install at `root`, as
/// the tab shows it; `None` when there is none. Reads only.
#[must_use]
pub fn last(root: &Path, folder: &str) -> Option<Last> {
    let build = owner::installed(root).ok()?.tag;
    let dir = snapshot_dir(&game_dir(root), folder)?;
    let record = Record::load(&dir).ok()?;
    let system = system_of(root);
    let changed_since = record.files.iter().any(|f| {
        let now = current(&system, &f.name)
            .ok()
            .flatten()
            .map(|(_, b)| Fingerprint::of(&b));
        now != f.after
    });
    let can_undo = record.state != State::Undone && record.build == build;
    Some(Last {
        record,
        can_undo,
        changed_since,
    })
}

/// Undo the import in the snapshot folder `folder` of the install at
/// `root` (see the module docs). `game_closed` is asked right before the
/// first write; `stamp` dates the backups.
///
/// # Errors
///
/// [`ImportError::NotOurs`], [`ImportError::NoImport`] (also for one already
/// undone), [`ImportError::OtherBuild`], [`ImportError::GameRunning`], and
/// [`ImportError::Io`] for a copy that is missing or not the bytes the
/// record names; nothing is written for any of them. [`ImportError::Io`]
/// while writing.
pub fn undo(
    root: &Path,
    folder: &str,
    stamp: &str,
    game_closed: &dyn Fn() -> bool,
) -> Result<Undone, ImportError> {
    let build = owner::installed(root)
        .map_err(|e| ImportError::NotOurs(e.to_string()))?
        .tag;
    let dir = snapshot_dir(&game_dir(root), folder).ok_or(ImportError::NoImport)?;
    let mut record = Record::load(&dir)?;
    if record.state == State::Undone {
        return Err(ImportError::NoImport);
    }
    if record.build != build {
        return Err(ImportError::OtherBuild);
    }
    let system = system_of(root);
    // Every copy is read and checked before anything is written.
    let mut work = Vec::new();
    for file in &record.files {
        let kind = SettingsFile::from_name(&file.name)
            .ok_or_else(|| ImportError::Io(format!("{} isn't a settings file", file.name)))?;
        let copy = match &file.before {
            Some(before) => {
                let bytes = fs::read(dir.join(&file.name)).map_err(|e| ImportError::io(&e))?;
                if Fingerprint::of(&bytes) != *before {
                    return Err(ImportError::Io(format!(
                        "the copy of {} from before the import isn't the one it made",
                        file.name
                    )));
                }
                Some(bytes)
            }
            None => None,
        };
        work.push((kind, copy, current(&system, &file.name)?));
    }
    if !game_closed() {
        return Err(ImportError::GameRunning);
    }
    let mut done = Undone {
        backups: Vec::new(),
        restored: Vec::new(),
    };
    for (kind, copy, now) in work {
        let same = matches!((&copy, &now), (Some(c), Some((_, n))) if c == n);
        if same || (copy.is_none() && now.is_none()) {
            continue;
        }
        if let Some((path, _)) = &now {
            let backup = write_backup(path, &system, kind, stamp)
                .map_err(|e| ImportError::Io(e.to_string()))?;
            done.backups.push(
                backup
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
        }
        match (copy, now) {
            (Some(bytes), Some((path, _))) => {
                write_file(&system, &path, &bytes, true).map_err(|e| ImportError::io(&e))?;
            }
            (Some(bytes), None) => {
                let path = system.join(kind.name());
                write_file(&system, &path, &bytes, false).map_err(|e| ImportError::io(&e))?;
            }
            // Created by the import: its bytes are in the backup just made.
            (None, Some((path, _))) => fs::remove_file(&path).map_err(|e| ImportError::io(&e))?,
            (None, None) => {}
        }
        done.restored.push(kind.name().to_string());
    }
    record.state = State::Undone;
    record.save(&dir)?;
    Ok(done)
}
