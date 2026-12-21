//! Putting the settings files back as they were before an import.
//!
//! For each file the import's record names:
//!
//! - its current bytes equal the copy: nothing to do;
//! - otherwise the current file is read once, right before it is changed,
//!   and those bytes are written beside it as `<name>.backup-<stamp>.ini`
//!   (`-2` and up when taken, never over a file), the name a settings reset
//!   uses; then the copy replaces it in one step, only while it still
//!   holds exactly those bytes, compared again right before every try
//!   ([`commit::replace_if`]);
//! - a file the import created is backed up the same way and then deleted,
//!   only while it still holds the bytes backed up ([`commit::remove_if`]);
//! - a file the install had that is missing now is put back only where
//!   nothing is.
//!
//! A file that changed, showed up or went while Undo ran stops it there,
//! written over by nothing. Nothing is deleted without a copy.
//!
//! Copied packs stay: once their settings are gone they are unused, and the
//! player may use them by now. Undo needs no network. It is offered for the
//! latest import ([`super::latest`]) that is `writing` or `done`, while the
//! install is still on the build it was written into.
//!
//! The question the player answers names what Undo will do to the files as
//! they were then; [`Last::basis`] is that state, and [`undo_latest`] does
//! nothing when the files or the latest import differ from it by the time
//! it runs. `System`, `LauncherImport` and the snapshot folder must be
//! plain folders ([`super::dest`]), looked at before anything is read and
//! again right before each file is changed. Undo stopped part-way names
//! the files it already put back and those it left as they were.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use super::read::{self, find_in};
use super::{dest, latest};
use super::{staged_in, write_file, Fingerprint, ImportError, Record, State};
use crate::ut99::boundary::Door;
use crate::ut99::commit;
use crate::ut99::ini::read_game_file;
use crate::ut99::preset::{write_backup_of, SettingsFile};
use crate::ut99::switch::game_dir;
use crate::ut99::{links, owner};

/// The refusal when the files or the latest import changed after the
/// player was asked.
pub const MOVED: &str = "Your settings files changed after you clicked Undo the import, so nothing was undone. Click Undo the import again.";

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
    /// Its snapshot folder's name in `LauncherImport`.
    pub folder: String,
    /// Its record.
    pub record: Record,
    /// Undo can run: `writing` or `done`, and the install's build is the one
    /// it was written into.
    pub can_undo: bool,
    /// A file it wrote changed since (the game saves its settings when it
    /// closes): Undo then also takes those changes away.
    pub changed_since: bool,
    /// The files and the import as they are now, for [`undo_latest`].
    pub basis: String,
}

/// The current bytes of `name` in `system`, when there is such a file. A
/// link or junction under that name is refused before anything reads what
/// it points to.
fn current(system: &Path, name: &str) -> Result<Option<(PathBuf, Vec<u8>)>, ImportError> {
    let Some(path) = find_in(system, name).map_err(|e| ImportError::io(&e))? else {
        return Ok(None);
    };
    not_linked(&path, name)?;
    let bytes = read_game_file(&path).map_err(|e| ImportError::io(&e))?;
    Ok(Some((path, bytes)))
}

/// Refuse the settings file `name` at `path` when it is a link or junction,
/// looked at without following it.
fn not_linked(path: &Path, name: &str) -> Result<(), ImportError> {
    if links::kind(path).map_err(|e| ImportError::io(&e))? == links::Kind::Link {
        return Err(ImportError::Io(format!(
            "{name} in the game's System folder is a link to a file somewhere else, so nothing was undone. Put the file itself there in place of the link, then click Undo the import again."
        )));
    }
    Ok(())
}

/// What an answer to "Undo?" rests on: the import's folder and state, and
/// each of its files as it is now (`None`: missing or unreadable).
fn basis_of(folder: &str, record: &Record, now: &[Option<Fingerprint>]) -> String {
    let files: String = record
        .files
        .iter()
        .zip(now)
        .map(|(file, fp)| match fp {
            Some(fp) => format!("{} {} {}\n", file.name, fp.size, fp.sha256),
            None => format!("{} absent\n", file.name),
        })
        .collect();
    let text = format!("{folder}\n{:?}\n{files}", record.state);
    read::hex(&Sha256::digest(text.as_bytes()))
}

/// The import in the snapshot folder `folder` of the install at `root`, as
/// the tab shows it; `None` when there is none. Reads only.
#[must_use]
pub fn last(root: &Path, folder: &str) -> Option<Last> {
    let build = owner::installed(root).ok()?.tag;
    let dir = super::snapshot_dir(&game_dir(root), folder)?;
    let record = Record::load(&dir).ok()?;
    // A `System` that is a link or junction is not read through: its files
    // count as not there, and Undo itself refuses it.
    let system = dest::checked(&game_dir(root), "System").ok();
    let now: Vec<Option<Fingerprint>> = record
        .files
        .iter()
        .map(|f| {
            system
                .as_deref()
                .and_then(|system| current(system, &f.name).ok().flatten())
                .map(|(_, b)| Fingerprint::of(&b))
        })
        .collect();
    let changed_since = record.files.iter().zip(&now).any(|(f, n)| *n != f.after);
    let can_undo = record.state != State::Undone && record.build == build;
    Some(Last {
        basis: basis_of(folder, &record, &now),
        folder: folder.to_string(),
        record,
        can_undo,
        changed_since,
    })
}

/// The latest import into the install at `root` ([`super::latest`]), as
/// the tab shows it; `None` when there is none. Reads only.
#[must_use]
pub fn latest(root: &Path) -> Option<Last> {
    last(root, &latest::folder(&game_dir(root))?)
}

/// Undo the import in the snapshot folder `folder` of the install behind
/// `door` (see the module docs). Every copy is read and checked first; the
/// writes run inside the boundary ([`Door::enter`]); `stamp` dates the
/// backups.
///
/// # Errors
///
/// [`ImportError::NotOurs`], [`ImportError::NoImport`] (also for one already
/// undone), [`ImportError::OtherBuild`], [`ImportError::GameRunning`], and
/// [`ImportError::Io`] for a copy that is missing or not the bytes the
/// record names, or a folder that is a link; nothing is written for any of
/// them. [`ImportError::Io`] while writing, or for a folder swapped for a
/// link after an earlier file, naming the files already put back.
pub fn undo(door: &Door<'_>, folder: &str, stamp: &str) -> Result<Undone, ImportError> {
    real_tries(|tries| undo_with(door, (folder, None), stamp, &mut |_| {}, tries))
}

/// The changes Undo makes to a settings file, one try each, given so a
/// test can fail a try: a rename over the file, and a deletion.
pub(crate) struct Tries<'a> {
    /// One try of moving the staged copy over the file.
    pub rename: &'a mut dyn FnMut(&Path, &Path) -> io::Result<()>,
    /// One try of deleting a file the import created.
    pub remove: &'a mut dyn FnMut(&Path) -> io::Result<()>,
}

/// `f` with the file system's own rename and deletion.
pub(crate) fn real_tries<T>(f: impl FnOnce(&mut Tries<'_>) -> T) -> T {
    let mut rename = |from: &Path, to: &Path| fs::rename(from, to);
    let mut remove = |path: &Path| fs::remove_file(path);
    f(&mut Tries {
        rename: &mut rename,
        remove: &mut remove,
    })
}

/// [`undo`] for the latest import, only when it is still the snapshot
/// folder `folder` and its files are as [`Last::basis`] `basis` describes:
/// what the player was asked about.
///
/// # Errors
///
/// As [`undo`]; [`ImportError::Io`] with [`MOVED`] when the latest import
/// or its files changed since, with nothing written.
pub fn undo_latest(
    door: &Door<'_>,
    folder: &str,
    basis: &str,
    stamp: &str,
) -> Result<Undone, ImportError> {
    // A snapshot folder that is a link is refused for what it is first:
    // the latest import's pointer is not read through it.
    dest::snapshot(&game_dir(door.root()), folder)?;
    if latest::folder(&game_dir(door.root())).as_deref() != Some(folder) {
        return Err(ImportError::Io(MOVED.into()));
    }
    real_tries(|tries| undo_with(door, (folder, Some(basis)), stamp, &mut |_| {}, tries))
}

/// The refusal for Undo stopped by `error` after the files `restored` were
/// put back, with `left` still as they were.
fn part_way(error: &str, restored: &[&str], left: &[&str]) -> ImportError {
    let error = error.trim_end_matches('.');
    if restored.is_empty() {
        return ImportError::Io(format!("{error}. Your settings files weren't changed."));
    }
    let back = if restored.len() == 1 {
        "is back as it was"
    } else {
        "are back as they were"
    };
    let kept = if left.len() == 1 { "wasn't" } else { "weren't" };
    ImportError::Io(format!(
        "{error}. Undo stopped part-way: {} {back} before the import, {} {kept} changed.",
        dest::names(restored),
        dest::names(left)
    ))
}

/// [`undo`] for the snapshot folder and basis `(folder, basis)` ([`None`]:
/// any), with `before_file` called with each file's name right before that
/// file is changed, so a test can change the folders in between, and each
/// try of a change made by `tries`.
pub(crate) fn undo_with(
    door: &Door<'_>,
    (folder, basis): (&str, Option<&str>),
    stamp: &str,
    before_file: &mut dyn FnMut(&str),
    tries: &mut Tries<'_>,
) -> Result<Undone, ImportError> {
    let root = door.root();
    let build = owner::installed(root)
        .map_err(|e| ImportError::NotOurs(e.to_string()))?
        .tag;
    let game = game_dir(root);
    let dir = dest::snapshot(&game, folder)?;
    let system = dest::checked(&game, "System")?;
    let mut record = Record::load(&dir)?;
    if record.state == State::Undone {
        return Err(ImportError::NoImport);
    }
    if record.build != build {
        return Err(ImportError::OtherBuild);
    }
    // Every copy is read and checked before anything is written.
    let mut work = Vec::new();
    for file in &record.files {
        let kind = SettingsFile::from_name(&file.name)
            .ok_or_else(|| ImportError::Io(format!("{} isn't a settings file", file.name)))?;
        let copy = match &file.before {
            Some(before) => {
                let bytes =
                    read_game_file(&dir.join(&file.name)).map_err(|e| ImportError::io(&e))?;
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
    if let Some(basis) = basis {
        let now: Vec<Option<Fingerprint>> = work
            .iter()
            .map(|(_, _, now)| now.as_ref().map(|(_, b)| Fingerprint::of(b)))
            .collect();
        if basis_of(folder, &record, &now) != basis {
            return Err(ImportError::Io(MOVED.into()));
        }
    }
    // Only the files that differ from the copies are changed.
    let todo: Vec<_> = work
        .into_iter()
        .filter(|(_, copy, now)| {
            let same = matches!((copy, now), (Some(c), Some((_, n))) if c == n);
            !(same || (copy.is_none() && now.is_none()))
        })
        .collect();
    let names: Vec<&str> = todo.iter().map(|(kind, _, _)| kind.name()).collect();
    door.enter(|inside| {
        let mut done = Undone {
            backups: Vec::new(),
            restored: Vec::new(),
        };
        for (i, (kind, copy, now)) in todo.into_iter().enumerate() {
            let stop = |e: String| part_way(&e, &names[..i], &names[i..]);
            // System and the snapshot folder are looked at again right
            // before each change: one swapped for a link after an earlier
            // file stops Undo there.
            let plain = || {
                dest::still(&game, &[system.as_path(), dir.as_path()])
                    .map_err(|e| stop(e.to_string()))
            };
            before_file(kind.name());
            plain()?;
            let changed = || {
                stop(format!(
                    "{} changed while Undo ran, so Undo left it as it is",
                    kind.name()
                ))
            };
            // The file is read once, right before its change: the dated
            // backup holds exactly these bytes, and the change below is made
            // only while the file still holds them.
            let held = match &now {
                Some((path, was)) => {
                    // A link is refused, nothing read through it.
                    not_linked(path, kind.name()).map_err(|e| stop(e.to_string()))?;
                    let held = match fs::symlink_metadata(path) {
                        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(changed()),
                        _ => read_game_file(path).map_err(|e| stop(e.to_string()))?,
                    };
                    if held != *was {
                        return Err(changed());
                    }
                    let backup = write_backup_of(inside, &held, &system, kind, stamp)
                        .map_err(|e| stop(e.to_string()))?;
                    done.backups.push(
                        backup
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    );
                    Some((path.clone(), held))
                }
                None => None,
            };
            plain()?;
            // A file that changed, showed up or went meanwhile is left as
            // it is.
            let failed = |e: io::Error| {
                if commit::is_changed(&e) || e.kind() == io::ErrorKind::AlreadyExists {
                    changed()
                } else {
                    stop(e.to_string())
                }
            };
            match (copy, held) {
                (Some(bytes), Some((path, held))) => {
                    let dest = inside.file_at(&path).map_err(|e| stop(e.to_string()))?;
                    let tmp = staged_in(&system, &bytes).map_err(|e| stop(e.to_string()))?;
                    commit::replace_if_with(inside, tmp, &dest, Some(held.as_slice()), &mut *tries.rename)
                        .map_err(failed)?;
                }
                (Some(bytes), None) => {
                    let path = system.join(kind.name());
                    write_file(inside, &system, &path, &bytes, false).map_err(failed)?;
                }
                // Created by the import: its bytes are in the backup just made.
                (None, Some((path, held))) => {
                    let made = inside.file_at(&path).map_err(|e| stop(e.to_string()))?;
                    commit::remove_if_with(inside, &made, &held, &mut *tries.remove)
                        .map_err(failed)?;
                }
                (None, None) => {}
            }
            done.restored.push(kind.name().to_string());
        }
        dest::still(&game, &[dir.as_path()]).map_err(|e| {
            ImportError::Io(format!(
                "{e}. Your settings files are back as they were before the import, but Undo couldn't note that it finished."
            ))
        })?;
        record.state = State::Undone;
        record.save(inside, &dir)?;
        Ok(done)
    })
    .map_err(super::apply::refused)?
}
