//! Replacing the installed game tree with a newly built one.
//!
//! The launcher keeps up to three trees side by side under an install root it
//! owns, and a folder of the player's files it could not carry:
//!
//! - `<root>/game` ([`game_dir`]): the tree the game runs from.
//! - `<root>/game.new` ([`staging_dir`]): a freshly built, complete tree
//!   waiting to replace it.
//! - `<root>/game.old` ([`old_dir`]): the tree that was in use before the last
//!   [`switch`], kept so the player can go back ([`revert`]) while the new
//!   build is unproven, and deleted ([`discard_old`]) once it has run.
//! - `<root>/kept` ([`kept_dir`]): the player's files that could not be
//!   carried to their own path because the build moved into place has a file
//!   there (or a file where they need a folder, or the reverse). Nothing in
//!   this module ever deletes it; the player decides what to do with them.
//!
//! A switch moves the tree in use aside, moves the new one into place, then
//! carries the player's files (everything the old tree's [`BuildRecord`] does
//! not own) across by renaming them, so a multi-gigabyte `Cache` folder costs
//! nothing to keep. A file that can't go to its own path is moved into
//! `kept` instead, so after a switch the tree moved aside holds only its
//! build's files and the anti-cheat's (see [`is_anti_cheat`]), and deleting
//! it loses nothing of the player's. It is all or nothing: when a step fails,
//! every move made so far is undone and the trees are back where they were.
//! Only when undoing fails too is the game left without a tree at
//! `<root>/game`, and the error then says where everything is.
//!
//! Before the first tree moves, the whole plan (which way, and every file to
//! carry) is written to a journal in the install root ([`journal_path`]), and
//! it is removed only once the trees are whole again, done or undone. When the
//! launcher is killed or the machine loses power in between, the journal is
//! still there at the next start and [`recover`] finishes or undoes the job
//! from it. Until it has, [`switch`], [`revert`] and [`discard_old`] refuse to
//! run, so a tree that still holds some of the player's files is never
//! deleted.
//!
//! A reinstall switches in a clean tree (its record says
//! [`BuildRecord::clean_install`]): nothing is carried into it, so the tree
//! moved aside keeps every file of the player's, and going back from the
//! clean tree carries nothing out of it either. The plan is then empty, with
//! the same journal and recovery.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use thiserror::Error;

use crate::fs_util::{annotate, rename_with_retry};
use crate::ut99::record::{BuildRecord, RECORD_FILE};

/// Folder names of the three trees under the install root.
const GAME: &str = "game";
const STAGING: &str = "game.new";
const OLD: &str = "game.old";
/// Folder name of the player's files kept aside, under the install root.
const KEPT: &str = "kept";

/// File name of the journal in the install root.
const JOURNAL_FILE: &str = "switch-journal.json";

/// The tree the game runs from: `<root>/game`.
#[must_use]
pub fn game_dir(root: &Path) -> PathBuf {
    root.join(GAME)
}

/// Where a freshly built tree waits for [`switch`]: `<root>/game.new`.
#[must_use]
pub fn staging_dir(root: &Path) -> PathBuf {
    root.join(STAGING)
}

/// Where the previous tree is kept after [`switch`]: `<root>/game.old`.
#[must_use]
pub fn old_dir(root: &Path) -> PathBuf {
    root.join(OLD)
}

/// Where the player's files that could not be carried to their own path are
/// kept: `<root>/kept`. Each [`switch`] or [`revert`] that has such files
/// puts them in a folder of its own inside, `<tag>-<n>/<original path>`,
/// where `<tag>` is the patch tag of the tree it moves aside (any character
/// other than an ASCII letter, digit, `.`, `-` or `_` replaced by `_`) and
/// `<n>` the lowest number from 1 up whose folder is not there yet, so a
/// file kept earlier is never overwritten. Nothing in this module deletes
/// anything in it.
#[must_use]
pub fn kept_dir(root: &Path) -> PathBuf {
    root.join(KEPT)
}

/// Where a [`switch`] or [`revert`] keeps its plan while it runs:
/// `<root>/switch-journal.json`. While the file is there, an operation was
/// interrupted and [`recover`] has to finish or undo it before the trees may
/// change again.
#[must_use]
pub fn journal_path(root: &Path) -> PathBuf {
    root.join(JOURNAL_FILE)
}

/// Which way a [`switch`] or [`revert`] moves the trees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    /// [`switch`]: `game.new` moves into place and `game` is kept as
    /// `game.old`.
    Switch,
    /// [`revert`]: `game.old` moves back into place and `game` is kept as
    /// `game.new`.
    Revert,
}

impl Operation {
    /// The folder names of the tree it moves into place and of where it keeps
    /// the tree in use.
    fn roles(self) -> (&'static str, &'static str) {
        match self {
            Self::Switch => (STAGING, OLD),
            Self::Revert => (OLD, STAGING),
        }
    }
}

/// What a [`switch`] or [`revert`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchSummary {
    /// The player's files moved from the old tree into the new one.
    pub carried: usize,
    /// How many of the player's files could not be carried to their own path
    /// because the new build has a file there (or a file where they need a
    /// folder, or the reverse); each is listed in [`Self::kept`].
    pub left_behind: usize,
    /// Where each of the player's files that could not be carried was kept,
    /// in [`kept_dir`].
    pub kept: Vec<KeptFile>,
    /// Anti-cheat files left in the old tree; the server sends them again for
    /// the new build.
    pub anti_cheat_dropped: usize,
    /// The patch tag of the tree that was in use, or `None` on a first
    /// install.
    pub old_tag: Option<String>,
    /// The patch tag of the tree now in use.
    pub new_tag: String,
}

/// One of the player's files that a [`switch`] or [`revert`] moved into
/// [`kept_dir`] instead of carrying it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptFile {
    /// Its path in the game, relative to the game folder.
    pub original: PathBuf,
    /// Where it is now.
    pub kept_at: PathBuf,
}

/// Why an operation of this module failed. [`Self::NotRestored`] and
/// [`Self::NotRecovered`] can leave the trees part-way (each of the player's
/// files still in one place); every other variant leaves the game in use and
/// the player's files where they were before the call.
#[derive(Debug, Error)]
pub enum SwitchError {
    /// The tree to move into place has no valid build record, so it is not a
    /// complete build. Nothing was changed.
    #[error("no complete game build at {}: {source}", .path.display())]
    Incoming {
        /// The tree that was to be moved into place.
        path: PathBuf,
        /// Why its record could not be read.
        source: io::Error,
    },
    /// The tree in use has no valid build record, so the launcher cannot tell
    /// its files from the player's. Nothing was changed.
    #[error(
        "the game at {} was not built by the launcher, so your files can't be told from the \
         game's (nothing was changed): {source}",
        .path.display()
    )]
    Current {
        /// The tree in use.
        path: PathBuf,
        /// Why its record could not be read.
        source: io::Error,
    },
    /// A step before any tree was moved failed. The game in use was not
    /// changed (a leftover `game.old` or `game.new` may have been partly
    /// deleted).
    #[error("couldn't switch the game's files (the game in use was not changed): {0}")]
    NotStarted(io::Error),
    /// A step failed after the trees started moving, and every move was
    /// undone.
    #[error("couldn't switch the game's files (everything was put back as it was): {0}")]
    RolledBack(io::Error),
    /// A step failed and undoing the moves failed too. The journal is kept,
    /// so [`recover`] can put things in order later.
    #[error(
        "couldn't switch the game's files ({error}), and putting them back failed too \
         ({rollback}): the game that was in use is at {}, the other build is at {}, and {} of \
         your files are not back in the game that was in use yet",
        .previous.display(),
        .incoming.display(),
        .stranded.len()
    )]
    NotRestored {
        /// The error that failed the switch.
        error: io::Error,
        /// The error that stopped putting things back.
        rollback: io::Error,
        /// Where the tree that was in use before the call is now.
        previous: PathBuf,
        /// Where the tree that was to be moved into place is now.
        incoming: PathBuf,
        /// The player's files that are not back in the tree at `previous`
        /// yet, by their current path: inside the tree at `incoming`, or in
        /// [`kept_dir`].
        stranded: Vec<PathBuf>,
    },
    /// An earlier [`switch`] or [`revert`] was interrupted and its journal is
    /// still there; [`recover`] has to finish or undo it first. Nothing was
    /// changed.
    #[error(
        "an earlier change of the game's files was interrupted and has to be put in order \
         first (nothing was changed; its plan is in {})",
        .journal.display()
    )]
    Interrupted {
        /// The journal it left.
        journal: PathBuf,
    },
    /// Deleting the tree at [`old_dir`] failed; it may be partly deleted. The
    /// game in use was not changed.
    #[error("couldn't delete the previous game build (the game in use was not changed): {0}")]
    Discard(io::Error),
    /// The journal of an interrupted operation can't be read or is not a
    /// valid plan. Nothing was changed and the journal was kept.
    #[error(
        "can't read the plan of an interrupted change of the game's files at {} (nothing was \
         changed): {source}",
        .path.display()
    )]
    BadJournal {
        /// The journal.
        path: PathBuf,
        /// What is wrong with it.
        source: io::Error,
    },
    /// The trees, or one of the player's files, are not where any step of the
    /// interrupted operation leaves them, so neither finishing nor undoing it
    /// is safe. Nothing was changed and the journal was kept.
    #[error(
        "can't safely finish or undo an interrupted change of the game's files: {reason} \
         (nothing was changed; its plan is in {})",
        .journal.display()
    )]
    Unresolved {
        /// The journal.
        journal: PathBuf,
        /// What was found.
        reason: String,
    },
    /// Finishing or undoing an interrupted operation failed part-way. Each of
    /// the player's files is still in exactly one place, and the journal was
    /// kept, so [`recover`] can be run again.
    #[error(
        "couldn't finish putting the game's files in order after an interrupted change (it \
         can be tried again; its plan is in {}): {source}",
        .journal.display()
    )]
    NotRecovered {
        /// The journal.
        journal: PathBuf,
        /// The step that failed.
        source: io::Error,
    },
}

/// Move the freshly built tree at [`staging_dir`] into place at
/// [`game_dir`], keeping the tree it replaces at [`old_dir`].
///
/// On a first install (no `game` yet) the staged tree is just renamed into
/// place. Otherwise a leftover `game.old` from an earlier switch is deleted,
/// `game` becomes `game.old`, `game.new` becomes `game`, and the player's
/// files are carried from `game.old` into `game`.
///
/// The player's files are every file in the old tree that its build record
/// does not own, except the record itself and the anti-cheat's files (see
/// [`is_anti_cheat`]), which the server sends again for the new build. A
/// player's file never replaces a file of the new build: when the new tree
/// already has the path (compared without regard to ASCII case), or has a
/// file where the path needs a folder or a folder where it needs a file, the
/// player's file is moved into [`kept_dir`] instead (see there for the
/// layout) and listed in [`SwitchSummary::kept`]. Folders are created as
/// needed, spelled like the new tree's folders where it has them; empty
/// folders are not carried.
///
/// A staged tree whose record says [`BuildRecord::clean_install`] (a
/// reinstall) gets none of them: the old tree is moved aside whole, with
/// every file of the player's still in it, and the journal plans no move.
///
/// # Errors
///
/// [`SwitchError::Interrupted`] when an earlier switch or revert was
/// interrupted and [`recover`] has not put it in order yet,
/// [`SwitchError::Incoming`] when `game.new` has no valid record and
/// [`SwitchError::Current`] when `game` has none, all before anything is
/// touched; [`SwitchError::NotStarted`] when a step fails before `game` is
/// moved; [`SwitchError::RolledBack`] when a later step fails and every move
/// was undone; [`SwitchError::NotRestored`] when undoing failed too, in which
/// case the journal is kept for [`recover`].
pub fn switch(root: &Path) -> Result<SwitchSummary, SwitchError> {
    replace(root, Operation::Switch, rename_with_retry)
}

/// Go back to the tree at [`old_dir`] when the new build will not start.
///
/// The exact inverse of [`switch`], with the roles of `game.old` and
/// `game.new` swapped: a leftover `game.new` (a build staged since) is
/// deleted, `game` becomes `game.new`, `game.old` becomes `game`, and the
/// player's files are carried from `game.new` into `game` by the same rule,
/// using the record of the tree being left. Settings changed and files
/// downloaded while on the new build therefore come back, while the new
/// build's own files and the anti-cheat files it was sent stay in `game.new`;
/// a file of the player's that the old build has a file for is kept in
/// [`kept_dir`], as by a switch. The summary describes it like a switch's.
/// Going back from a tree whose record says [`BuildRecord::clean_install`]
/// carries nothing, the inverse of the switch that brought it in: the tree
/// gone back to is exactly as it was before the reinstall, and the clean tree
/// is kept at `game.new` as it is.
/// The new build is kept at `game.new`, so a later [`switch`] can try it again
/// without rebuilding it. With no `game` at all, `game.old` is renamed into
/// place.
///
/// # Errors
///
/// As [`switch`]; [`SwitchError::Incoming`] names `game.old` (also when there
/// is none to go back to).
pub fn revert(root: &Path) -> Result<SwitchSummary, SwitchError> {
    replace(root, Operation::Revert, rename_with_retry)
}

/// Delete the tree at [`old_dir`] once the new build has run. A missing
/// `game.old` is not an error.
///
/// # Errors
///
/// [`SwitchError::Interrupted`] while a journal is pending (the tree may
/// still hold some of the player's files), before anything is touched;
/// [`SwitchError::Discard`] for any I/O error deleting the tree, annotated
/// with its path.
pub fn discard_old(root: &Path) -> Result<(), SwitchError> {
    let journal = journal_path(root);
    if exists(&journal).map_err(SwitchError::Discard)? {
        return Err(SwitchError::Interrupted { journal });
    }
    remove_tree(&old_dir(root)).map_err(SwitchError::Discard)
}

/// What [`recover`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// There was no journal, so nothing had been interrupted; nothing was
    /// touched.
    Nothing,
    /// The interrupted operation was finished: the tree it was moving into
    /// place is in use and holds all of the player's files.
    Finished(Operation),
    /// The interrupted operation was undone: the tree that was in use before
    /// it is in use again and holds all of the player's files.
    RolledBack(Operation),
}

/// Finish or undo a [`switch`] or [`revert`] that was interrupted (the
/// launcher killed, the machine losing power) and left its journal behind,
/// then remove the journal. Safe to call at every start and before every
/// switch, revert and [`discard_old`]: without a journal it returns
/// [`Recovery::Nothing`] and touches nothing, so a second call after a
/// successful one does nothing.
///
/// Which way it goes depends only on which trees are there. Call the tree
/// the operation moves into place `incoming` (`game.new` for a switch,
/// `game.old` for a revert) and the folder it keeps the tree in use in
/// `outgoing` (the other one):
///
/// - `game` and `incoming`, no `outgoing`: stopped after the journal was
///   written but before the game in use was moved aside, or after a roll
///   back had put everything back. Undone; nothing needs to move.
/// - `outgoing` and `incoming`, no `game`: stopped between moving the game in
///   use aside and moving the other tree in (or, in a roll back, between
///   moving it back out and moving the game back). Undone: `outgoing` goes
///   back to `game`.
/// - `game` and `outgoing`, no `incoming`: the other tree is in place and
///   any number of the player's files are carried. Finished: the rest are
///   carried.
/// - All three: a build was staged at `game.new` since. It is left alone and
///   the other two read as above (for a switch the third case, for a revert
///   the first).
///
/// So it rolls forward exactly when the incoming tree already sits at
/// `game`, and back otherwise: before that point a single rename puts things
/// back, after it only carrying the player's files (or moving them into
/// [`kept_dir`]) remains, and the journal lists every one of them. Any other
/// layout is not one an interrupted operation leaves, and nothing is changed.
///
/// Before anything moves, the tree that is to be in use must have a valid
/// record, and each file in the journal must be in exactly one of its two
/// places: still in the tree that was in use, or already carried (or kept).
/// Finishing moves the ones not moved yet, undoing puts the moved ones back,
/// so a recovery that is itself interrupted resumes the same way.
///
/// # Errors
///
/// [`SwitchError::BadJournal`] when the journal can't be read or is not a
/// valid plan, and [`SwitchError::Unresolved`] when the trees or a file are
/// not where any step leaves them (a file in neither place, or in both),
/// both before anything is touched; [`SwitchError::NotRecovered`] when a step
/// fails part-way. The journal is kept in every case, so a later call can try
/// again.
pub fn recover(root: &Path) -> Result<Recovery, SwitchError> {
    recover_with(root, rename_with_retry)
}

/// Whether the file at `relative` (a `/`-separated path from the tree's root)
/// belongs to the anti-cheat, which the server sends again for every build.
///
/// Only files directly in `System/` count. Their names, without extension and
/// compared without regard to ASCII case, are either `NPLoader` followed by
/// anything (`NPLoader_v27.u`, `NPLoaderLL_v27.dll`, `NPLoaderLLU_v27.u`,
/// `NPLoader.ini`), or `ACE` / `IACE` followed by nothing or by `v` and a
/// digit (`ACE.ini`, `ACEv14g_C.u`, `ACEv14g_C.dll`, `ACEv14g_Cdll.u`,
/// `IACEv14.u`). A plain `ACE` prefix would also drop a mod that merely starts
/// with those letters (`Acetone.u`); ACE's packages always carry their version
/// right after the name, so requiring it keeps such mods without missing a
/// future ACE release.
fn is_anti_cheat(relative: &str) -> bool {
    let Some(name) = relative
        .get(..7)
        .filter(|dir| dir.eq_ignore_ascii_case("System/"))
        .map(|_| &relative[7..])
    else {
        return false;
    };
    if name.contains('/') {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    if stem.starts_with("nploader") {
        return true;
    }
    match stem
        .strip_prefix("iace")
        .or_else(|| stem.strip_prefix("ace"))
    {
        Some("") => true,
        Some(rest) => {
            let mut chars = rest.chars();
            chars.next() == Some('v') && chars.next().is_some_and(|c| c.is_ascii_digit())
        }
        None => false,
    }
}

/// Move the tree `operation` brings in into place at `<root>/game`, keeping
/// the tree in use where `operation` keeps it and carrying the player's files
/// across. `rename` does every move, including the ones that undo a failed
/// switch, so tests can make any of them fail.
fn replace<F>(
    root: &Path,
    operation: Operation,
    mut rename: F,
) -> Result<SwitchSummary, SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    let journal_file = journal_path(root);
    if exists(&journal_file).map_err(SwitchError::NotStarted)? {
        return Err(SwitchError::Interrupted {
            journal: journal_file,
        });
    }
    let (incoming_name, outgoing_name) = operation.roles();
    let incoming: &Path = &root.join(incoming_name);
    let outgoing: &Path = &root.join(outgoing_name);
    let game = game_dir(root);
    let new_record = BuildRecord::load(incoming).map_err(|source| SwitchError::Incoming {
        path: incoming.to_path_buf(),
        source,
    })?;
    match fs::symlink_metadata(&game) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            rename(incoming, &game).map_err(|e| {
                SwitchError::NotStarted(annotate(e, "move the new build into place", incoming))
            })?;
            return Ok(SwitchSummary {
                carried: 0,
                left_behind: 0,
                kept: Vec::new(),
                anti_cheat_dropped: 0,
                old_tag: None,
                new_tag: new_record.tag,
            });
        }
        Err(e) => {
            return Err(SwitchError::NotStarted(annotate(
                e,
                "inspect the game folder",
                &game,
            )))
        }
    }
    let old_record = BuildRecord::load(&game).map_err(|source| SwitchError::Current {
        path: game.clone(),
        source,
    })?;
    // A clean tree is never mixed with the player's files, on its way in or
    // out; the empty plan goes into the journal like any other.
    let clean = match operation {
        Operation::Switch => new_record.clean_install,
        Operation::Revert => old_record.clean_install,
    };
    let plan = if clean {
        Plan::default()
    } else {
        plan(root, &game, &old_record, incoming).map_err(SwitchError::NotStarted)?
    };
    let journal = Journal::new(operation, &plan.moves).map_err(SwitchError::NotStarted)?;
    remove_tree(outgoing).map_err(SwitchError::NotStarted)?;
    // From here until the trees are whole again, done or undone, the journal
    // lets the next start put them in order.
    if let Err(e) = journal.save(root) {
        drop_journal(root);
        return Err(SwitchError::NotStarted(e));
    }
    if let Err(e) = rename(&game, outgoing) {
        drop_journal(root);
        return Err(SwitchError::NotStarted(annotate(
            e,
            "move the game in use aside",
            &game,
        )));
    }

    let mut done = Done::default();
    let result = rename(incoming, &game)
        .map_err(|e| annotate(e, "move the new build into place", incoming))
        .and_then(|()| {
            done.moved_in = true;
            carry(outgoing, &game, root, &plan.moves, &mut done, &mut rename)
        });
    match result {
        Ok(()) => {
            drop_journal(root);
            let kept_root = kept_dir(root);
            let kept: Vec<KeptFile> = plan
                .moves
                .into_iter()
                .filter(|planned| planned.kept)
                .map(|planned| KeptFile {
                    original: planned.from,
                    kept_at: kept_root.join(planned.to),
                })
                .collect();
            Ok(SwitchSummary {
                carried: plan.carried,
                left_behind: kept.len(),
                kept,
                anti_cheat_dropped: plan.anti_cheat_dropped,
                old_tag: Some(old_record.tag),
                new_tag: new_record.tag,
            })
        }
        Err(error) => {
            let error = roll_back(error, &game, incoming, outgoing, done, &mut rename);
            // Undone, the journal has nothing left to say; not undone, it lets
            // `recover` finish the job.
            if matches!(error, SwitchError::RolledBack(_)) {
                drop_journal(root);
            }
            Err(error)
        }
    }
}

/// One of the player's files to move, by relative paths.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Move {
    /// Where it is in the tree that was in use.
    from: PathBuf,
    /// Where it goes: in the tree moved into place, or, when `kept`, in
    /// [`kept_dir`].
    to: PathBuf,
    /// Whether it is kept aside because it can't go to its own path.
    kept: bool,
}

impl Move {
    /// Where it goes, as the folder to create its parents from and the path
    /// from there, when the tree moved into place is at `tree`.
    fn target<'a>(&'a self, tree: &'a Path, root: &'a Path) -> (&'a Path, PathBuf) {
        if self.kept {
            (root, Path::new(KEPT).join(&self.to))
        } else {
            (tree, self.to.clone())
        }
    }

    /// Where it goes, when the tree moved into place is at `tree`.
    fn destination(&self, tree: &Path, root: &Path) -> PathBuf {
        let (base, relative) = self.target(tree, root);
        base.join(relative)
    }
}

/// The player's files to move and what was dropped.
#[derive(Debug, Default)]
struct Plan {
    /// Every file to carry or keep, in the order they move.
    moves: Vec<Move>,
    /// How many of `moves` are carried rather than kept.
    carried: usize,
    anti_cheat_dropped: usize,
}

/// Work out which files of the tree at `current` (owned per `record`) go into
/// the tree at `incoming`, and where; the ones that can't go to their own
/// path are kept in [`kept_dir`] under `root`.
fn plan(root: &Path, current: &Path, record: &BuildRecord, incoming: &Path) -> io::Result<Plan> {
    let new = walk(incoming)?;
    let mut new_files: HashSet<String> = new
        .files
        .iter()
        .map(|f| f.key.to_ascii_lowercase())
        .collect();
    let mut new_dirs: HashMap<String, PathBuf> = new
        .dirs
        .into_iter()
        .map(|d| (d.key.to_ascii_lowercase(), d.path))
        .collect();
    let mut kept = KeptFolders::new(kept_dir(root), &record.tag);
    let mut plan = Plan::default();
    for file in walk(current)?.files {
        if file.key.eq_ignore_ascii_case(RECORD_FILE) || record.owns(&file.key) {
            continue;
        }
        if is_anti_cheat(&file.key) {
            plan.anti_cheat_dropped += 1;
            continue;
        }
        let planned = match destination(&file.path, &mut new_files, &mut new_dirs) {
            Some(to) => {
                plan.carried += 1;
                Move {
                    from: file.path,
                    to,
                    kept: false,
                }
            }
            None => Move {
                to: kept.place(&file.path, &file.key)?,
                from: file.path,
                kept: true,
            },
        };
        plan.moves.push(planned);
    }
    Ok(plan)
}

/// The folders in [`kept_dir`] one operation keeps the player's files in, as
/// described there. Usually one; a file whose path (compared without regard
/// to ASCII case) is already taken in every folder so far opens the next, so
/// two of the player's files that differ only in case never share a path.
struct KeptFolders {
    /// [`kept_dir`].
    kept: PathBuf,
    /// The folder names' part before the number.
    stem: String,
    /// Each folder handed out, with the lowercased paths placed in it.
    folders: Vec<(String, HashSet<String>)>,
    /// The number to try next.
    next: u64,
}

impl KeptFolders {
    /// The folders for keeping files of the tree whose patch tag is `tag`.
    fn new(kept: PathBuf, tag: &str) -> Self {
        let mut stem: String = tag
            .chars()
            .take(64)
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if stem.is_empty() {
            stem.push_str("build");
        }
        Self {
            kept,
            stem,
            folders: Vec::new(),
            next: 1,
        }
    }

    /// Where the file at `relative` (`key` as a `/`-separated string) goes,
    /// relative to [`kept_dir`]: `<folder>/<relative>`.
    fn place(&mut self, relative: &Path, key: &str) -> io::Result<PathBuf> {
        let lower = key.to_ascii_lowercase();
        for (name, taken) in &mut self.folders {
            if !taken.contains(&lower) {
                taken.insert(lower);
                return Ok(Path::new(name).join(relative));
            }
        }
        let name = loop {
            let name = format!("{}-{}", self.stem, self.next);
            self.next += 1;
            if !exists(&self.kept.join(&name))? {
                break name;
            }
        };
        let to = Path::new(&name).join(relative);
        self.folders.push((name, HashSet::from([lower])));
        Ok(to)
    }
}

/// Where the file at `relative` goes in the new tree, reusing the spelling of
/// folders it already has (and of folders earlier files will create), or
/// `None` when the new tree has something at that path or a file where one
/// of its folders would be. `files` holds the new tree's files and gains each
/// destination handed out, so two files that differ only in case (possible on
/// a case-sensitive file system) are never both sent to the same path.
fn destination(
    relative: &Path,
    files: &mut HashSet<String>,
    dirs: &mut HashMap<String, PathBuf>,
) -> Option<PathBuf> {
    let mut components: Vec<String> = relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    let name = components.pop()?;
    let mut key = String::new();
    let mut to = PathBuf::new();
    for (lower, component) in components.iter().zip(relative.components()) {
        if !key.is_empty() {
            key.push('/');
        }
        key.push_str(lower);
        if files.contains(&key) {
            return None;
        }
        to = dirs
            .entry(key.clone())
            .or_insert_with(|| to.join(component))
            .clone();
    }
    if !key.is_empty() {
        key.push('/');
    }
    key.push_str(&name);
    if files.contains(&key) || dirs.contains_key(&key) {
        return None;
    }
    let to = to.join(relative.file_name()?);
    files.insert(key);
    Some(to)
}

/// What a switch has moved so far, for undoing it.
#[derive(Debug, Default)]
struct Done {
    /// The incoming tree has been renamed to `<root>/game`.
    moved_in: bool,
    /// `(where it was, where it is)` of every carried or kept file, in
    /// order.
    carried: Vec<(PathBuf, PathBuf)>,
    /// Folders created in the incoming tree or in [`kept_dir`], in order.
    created: Vec<PathBuf>,
}

/// Carry the planned files from the tree at `from_tree` into `to_tree`, or
/// keep them in [`kept_dir`] under `root`.
fn carry<F>(
    from_tree: &Path,
    to_tree: &Path,
    root: &Path,
    moves: &[Move],
    done: &mut Done,
    rename: &mut F,
) -> io::Result<()>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    for planned in moves {
        let (base, to_rel) = planned.target(to_tree, root);
        if let Some(parent) = to_rel.parent() {
            let mut dir = base.to_path_buf();
            for component in parent.components() {
                dir.push(component);
                match fs::symlink_metadata(&dir) {
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        fs::create_dir(&dir).map_err(|e| annotate(e, "create folder", &dir))?;
                        done.created.push(dir.clone());
                    }
                    Err(e) => return Err(annotate(e, "inspect folder", &dir)),
                }
            }
        }
        let from = from_tree.join(&planned.from);
        let to = base.join(to_rel);
        let step = if planned.kept {
            "keep your file aside"
        } else {
            "carry over your file"
        };
        rename(&from, &to).map_err(|e| annotate(e, step, &from))?;
        done.carried.push((from, to));
    }
    Ok(())
}

/// Undo a switch that failed with `error` after `game` was moved to
/// `outgoing`, and say how that went.
fn roll_back<F>(
    error: io::Error,
    game: &Path,
    incoming: &Path,
    outgoing: &Path,
    done: Done,
    rename: &mut F,
) -> SwitchError
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    for (i, (from, to)) in done.carried.iter().enumerate().rev() {
        if let Err(e) = rename(to, from) {
            return SwitchError::NotRestored {
                error,
                rollback: annotate(e, "put your file back", to),
                previous: outgoing.to_path_buf(),
                incoming: game.to_path_buf(),
                stranded: done.carried[..=i]
                    .iter()
                    .map(|(_, to)| to.clone())
                    .collect(),
            };
        }
    }
    // Empty now; one that will not go only leaves an empty folder in a tree
    // that is not in use.
    for dir in done.created.iter().rev() {
        let _ = fs::remove_dir(dir);
    }
    if done.moved_in {
        if let Err(e) = rename(game, incoming) {
            return SwitchError::NotRestored {
                error,
                rollback: annotate(e, "move the new build back", game),
                previous: outgoing.to_path_buf(),
                incoming: game.to_path_buf(),
                stranded: Vec::new(),
            };
        }
    }
    if let Err(e) = rename(outgoing, game) {
        return SwitchError::NotRestored {
            error,
            rollback: annotate(e, "move the game back into place", outgoing),
            previous: outgoing.to_path_buf(),
            incoming: incoming.to_path_buf(),
            stranded: Vec::new(),
        };
    }
    SwitchError::RolledBack(error)
}

/// [`recover`], with `rename` doing every move so tests can make any of them
/// fail.
fn recover_with<F>(root: &Path, mut rename: F) -> Result<Recovery, SwitchError>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    let journal_file = journal_path(root);
    let bad = |source| SwitchError::BadJournal {
        path: journal_file.clone(),
        source,
    };
    let Some(journal) = Journal::load(&journal_file).map_err(bad)? else {
        return Ok(Recovery::Nothing);
    };
    let moves = journal.checked_moves().map_err(bad)?;
    let unresolved = |reason: String| SwitchError::Unresolved {
        journal: journal_file.clone(),
        reason,
    };
    let failed = |source| SwitchError::NotRecovered {
        journal: journal_file.clone(),
        source,
    };

    let operation = journal.operation;
    let (incoming_name, outgoing_name) = operation.roles();
    let game = game_dir(root);
    let incoming = root.join(incoming_name);
    let outgoing = root.join(outgoing_name);
    let layout = (
        exists(&game).map_err(failed)?,
        exists(&incoming).map_err(failed)?,
        exists(&outgoing).map_err(failed)?,
    );
    // Where the tree that was in use is now, and where the tree that was
    // moving in is now. A tree at `game.new` the layout does not call for is
    // a build staged since, and is left alone.
    let (previous, next) = match (layout, operation) {
        ((true, true, false), _) | ((true, true, true), Operation::Revert) => (&game, &incoming),
        ((false, true, true), _) => (&outgoing, &incoming),
        ((true, false, true), _) | ((true, true, true), Operation::Switch) => (&outgoing, &game),
        _ => {
            let found: Vec<&str> = [
                (GAME, layout.0),
                (incoming_name, layout.1),
                (outgoing_name, layout.2),
            ]
            .into_iter()
            .filter_map(|(name, there)| there.then_some(name))
            .collect();
            return Err(unresolved(format!(
                "of {GAME}, {incoming_name} and {outgoing_name} the install folder has {}, \
                 where an interrupted change leaves two",
                if found.is_empty() {
                    "none".to_string()
                } else {
                    format!("only {}", found.join(" and "))
                }
            )));
        }
    };
    let forward = *next == game;
    BuildRecord::load(if forward { next } else { previous }).map_err(|e| {
        unresolved(format!(
            "the game that would be in use has no valid build record: {e}"
        ))
    })?;

    // Where each planned file is, before anything moves: still in the tree
    // that was in use, or already carried (or kept); never both, never
    // neither.
    let mut already_carried = Vec::with_capacity(moves.len());
    for planned in &moves {
        let source = previous.join(&planned.from);
        let dest = planned.destination(next, root);
        match (
            exists(&source).map_err(failed)?,
            exists(&dest).map_err(failed)?,
        ) {
            (true, false) => already_carried.push(false),
            (false, true) => already_carried.push(true),
            (true, true) => {
                return Err(unresolved(format!(
                    "your file is both at {} and at {}",
                    source.display(),
                    dest.display()
                )))
            }
            (false, false) => {
                return Err(unresolved(format!(
                    "your file is neither at {} nor at {}",
                    source.display(),
                    dest.display()
                )))
            }
        }
    }

    if forward {
        let pending: Vec<Move> = moves
            .into_iter()
            .zip(already_carried)
            .filter(|(_, carried)| !carried)
            .map(|(planned, _)| planned)
            .collect();
        carry(
            previous,
            next,
            root,
            &pending,
            &mut Done::default(),
            &mut rename,
        )
        .map_err(failed)?;
    } else {
        for (planned, _) in moves
            .iter()
            .zip(&already_carried)
            .rev()
            .filter(|(_, carried)| **carried)
        {
            let dest = planned.destination(next, root);
            rename(&dest, &previous.join(&planned.from))
                .map_err(|e| failed(annotate(e, "put your file back", &dest)))?;
        }
        if *previous != game {
            rename(previous, &game)
                .map_err(|e| failed(annotate(e, "move the game back into place", previous)))?;
        }
    }
    remove_journal(root).map_err(failed)?;
    Ok(if forward {
        Recovery::Finished(operation)
    } else {
        Recovery::RolledBack(operation)
    })
}

/// A path inside a tree: relative, and as a `/`-separated string.
#[derive(Debug)]
struct Entry {
    path: PathBuf,
    key: String,
}

/// Every file and folder of a tree, files sorted by key.
#[derive(Debug, Default)]
struct Listing {
    files: Vec<Entry>,
    dirs: Vec<Entry>,
}

/// List the tree at `tree`. Symbolic links are listed as files, not followed.
fn walk(tree: &Path) -> io::Result<Listing> {
    let mut listing = Listing::default();
    let mut pending = vec![(PathBuf::new(), String::new())];
    while let Some((rel, key)) = pending.pop() {
        let dir = tree.join(&rel);
        let entries = fs::read_dir(&dir).map_err(|e| annotate(e, "list folder", &dir))?;
        for entry in entries {
            let entry = entry.map_err(|e| annotate(e, "list folder", &dir))?;
            let file_type = entry
                .file_type()
                .map_err(|e| annotate(e, "inspect", &entry.path()))?;
            let name = entry.file_name();
            let child = Entry {
                path: rel.join(&name),
                key: if key.is_empty() {
                    name.to_string_lossy().into_owned()
                } else {
                    format!("{key}/{}", name.to_string_lossy())
                },
            };
            if file_type.is_dir() {
                pending.push((child.path.clone(), child.key.clone()));
                listing.dirs.push(child);
            } else {
                listing.files.push(child);
            }
        }
    }
    listing.files.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(listing)
}

/// Delete the tree at `path`; a missing one is fine.
fn remove_tree(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(annotate(e, "delete old game folder", path))
        }
        _ => Ok(()),
    }
}

/// Whether anything is at `path`; a symbolic link counts and is not followed.
fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(annotate(e, "inspect", path)),
    }
}

/// The plan of a [`switch`] or [`revert`] in progress, kept at
/// [`journal_path`] from before the first tree moves until the trees are
/// whole again.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    /// Which way the trees move.
    operation: Operation,
    /// Folder name of the tree moved into place (`game.new` or `game.old`).
    incoming: String,
    /// Folder name the tree in use is kept in.
    outgoing: String,
    /// The player's files to carry or keep, in the order they move.
    moves: Vec<PlannedMove>,
}

/// One of the player's files to carry or keep, by `/`-separated relative
/// paths.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlannedMove {
    /// Where it is in the tree that was in use.
    from: String,
    /// Where it goes: in the tree moved into place, or, when `kept`, in
    /// [`kept_dir`] (`<folder>/<path>`).
    to: String,
    /// Whether it is kept aside rather than carried.
    kept: bool,
}

impl Journal {
    /// The journal of `operation` making `moves`.
    fn new(operation: Operation, moves: &[Move]) -> io::Result<Self> {
        let (incoming, outgoing) = operation.roles();
        let moves = moves
            .iter()
            .map(|planned| {
                Ok(PlannedMove {
                    from: slash_path(&planned.from)?,
                    to: slash_path(&planned.to)?,
                    kept: planned.kept,
                })
            })
            .collect::<io::Result<_>>()?;
        Ok(Self {
            operation,
            incoming: incoming.to_string(),
            outgoing: outgoing.to_string(),
            moves,
        })
    }

    /// Write the journal into the install root at `root`, whole or not at
    /// all, and on disk before anything moves: a temp file in the same
    /// folder, flushed, renamed into place, and on Unix the folder flushed
    /// too.
    fn save(&self, root: &Path) -> io::Result<()> {
        let path = journal_path(root);
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        let mut tmp = NamedTempFile::new_in(root)
            .map_err(|e| annotate(e, "create temp switch journal", root))?;
        tmp.write_all(&json)
            .map_err(|e| annotate(e, "write switch journal", tmp.path()))?;
        tmp.as_file()
            .sync_all()
            .map_err(|e| annotate(e, "sync switch journal", tmp.path()))?;
        tmp.persist(&path)
            .map_err(|e| annotate(e.error, "put switch journal in place", &path))?;
        sync_dir(root)
    }

    /// Read the journal at `path`, or `None` when there is none.
    fn load(path: &Path) -> io::Result<Option<Self>> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(annotate(e, "read switch journal", path)),
        };
        serde_json::from_slice(&bytes).map(Some).map_err(|e| {
            annotate(
                io::Error::new(io::ErrorKind::InvalidData, e),
                "parse switch journal",
                path,
            )
        })
    }

    /// The planned moves, once the journal is known to name the folders of
    /// its operation, every path to stay inside its tree (a kept file's
    /// inside a folder of [`kept_dir`]), and no file to be planned twice.
    fn checked_moves(&self) -> io::Result<Vec<Move>> {
        let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidData, message);
        if (self.incoming.as_str(), self.outgoing.as_str()) != self.operation.roles() {
            return Err(invalid(format!(
                "{} moving in and {} kept are not the folders of a {:?}",
                self.incoming, self.outgoing, self.operation
            )));
        }
        let mut sources = HashSet::new();
        let mut destinations = HashSet::new();
        self.moves
            .iter()
            .map(|planned| {
                let to = inside_tree(&planned.to)
                    .filter(|to| !planned.kept || to.components().nth(1).is_some());
                let (Some(from), Some(to)) = (inside_tree(&planned.from), to) else {
                    return Err(invalid(format!(
                        "{:?} to {:?} is not a move inside the game folders and {KEPT}",
                        planned.from, planned.to
                    )));
                };
                if !sources.insert(planned.from.as_str())
                    || !destinations.insert((planned.kept, planned.to.to_ascii_lowercase()))
                {
                    return Err(invalid(format!(
                        "{:?} to {:?} is planned twice",
                        planned.from, planned.to
                    )));
                }
                Ok(Move {
                    from,
                    to,
                    kept: planned.kept,
                })
            })
            .collect()
    }
}

/// `relative` as a `/`-separated string, for the journal.
fn slash_path(relative: &Path) -> io::Result<String> {
    let mut out = String::new();
    for component in relative.components() {
        let name = component.as_os_str().to_str().ok_or_else(|| {
            annotate(
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the name is not valid Unicode; rename the file",
                ),
                "plan carrying your file",
                relative,
            )
        })?;
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(name);
    }
    Ok(out)
}

/// `relative` from the journal as a path, when it is made of plain names
/// only, so joining it to a tree can't lead out of the tree.
fn inside_tree(relative: &str) -> Option<PathBuf> {
    let path = Path::new(relative);
    let plain = path.components().all(|c| matches!(c, Component::Normal(_)));
    (plain && path.components().next().is_some()).then(|| path.to_path_buf())
}

/// Remove the journal; a missing one is fine.
fn remove_journal(root: &Path) -> io::Result<()> {
    let path = journal_path(root);
    match fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(annotate(e, "remove switch journal", &path))
        }
        _ => Ok(()),
    }
}

/// Remove the journal of an operation that is over, done or undone. When
/// that fails, the journal only describes trees that are whole, which
/// [`recover`] removes without moving anything, so the failure is logged
/// rather than reported in place of the operation's own outcome.
fn drop_journal(root: &Path) {
    if let Err(e) = remove_journal(root) {
        tracing::warn!("{e}");
    }
}

/// Flush the folder at `dir`, so a file just renamed into it is still there
/// after a power loss.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)
        .and_then(|folder| folder.sync_all())
        .map_err(|e| annotate(e, "sync folder", dir))
}

/// Elsewhere a folder can't be opened to flush it without platform calls;
/// the file itself is flushed.
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::panic::{self, AssertUnwindSafe};

    use ncp_manifest::ut99::Arch;
    use ncp_manifest::Sha256Digest;

    fn put(tree: &Path, relative: &str, content: &str) {
        let path = tree.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// Build a tree at `tree`: `owned` files go on the record, `others` do not.
    /// Every file's content is `<tag>:<path>`.
    fn build(tree: &Path, tag: &str, owned: &[&str], others: &[&str]) {
        for relative in owned.iter().chain(others) {
            put(tree, relative, &format!("{tag}:{relative}"));
        }
        BuildRecord {
            tag: tag.to_string(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([7; 32]),
            files: owned.iter().map(|f| (*f).to_string()).collect(),
            options: None,
            preset: None,
            clean_install: false,
        }
        .save(tree)
        .unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    /// Every path under `root`, with file contents (`None` for folders).
    fn snapshot(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
        let mut out = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let key = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                if path.is_dir() {
                    out.insert(key, None);
                    pending.push(path);
                } else {
                    out.insert(key, Some(fs::read(&path).unwrap()));
                }
            }
        }
        out
    }

    const OLD_OWNED: &[&str] = &[
        "System/Core.dll",
        "System/Engine.u",
        "SystemLocalized/Old.int",
    ];
    const NEW_OWNED: &[&str] = &[
        "System/Core.dll",
        "System/Engine.u",
        "Textures/New.utx",
        "Textures/Custom.utx",
    ];
    const PLAYER: &[&str] = &[
        "System/User.ini",
        "System/UnrealTournament.ini",
        "Cache/abc.uxx",
        "Maps/MyMap.unr",
        "System/Screenshots/shot.bmp",
    ];

    /// An installed old build with the player's files, and a staged new one.
    fn installed(root: &Path) {
        build(&game_dir(root), "v469e", OLD_OWNED, PLAYER);
        build(&staging_dir(root), "v469f", NEW_OWNED, &[]);
    }

    /// The player's files of [`installed_with_collisions`] that the new build
    /// has a file for: by the same name, and by a name that differs in case.
    const COLLIDING: &[&str] = &["Textures/Custom.utx", "textures/NEW.UTX"];

    /// [`installed`], with the player's [`COLLIDING`] files in the old tree
    /// too.
    fn installed_with_collisions(root: &Path) {
        let others: Vec<&str> = PLAYER.iter().chain(COLLIDING).copied().collect();
        build(&game_dir(root), "v469e", OLD_OWNED, &others);
        build(&staging_dir(root), "v469f", NEW_OWNED, &[]);
    }

    /// After `operation` succeeded, the tree it moved aside holds nothing
    /// but its record, the files the record owns and anti-cheat files, so
    /// deleting it loses nothing of the player's.
    fn assert_moved_aside_holds_only_its_build(root: &Path, operation: Operation) {
        let tree = root.join(operation.roles().1);
        let record = BuildRecord::load(&tree).unwrap();
        for file in walk(&tree).unwrap().files {
            assert!(
                file.key == RECORD_FILE || record.owns(&file.key) || is_anti_cheat(&file.key),
                "{} was left in {}",
                file.key,
                tree.display()
            );
        }
    }

    #[test]
    fn first_install_moves_the_staged_tree_into_place() {
        let root = tempfile::tempdir().unwrap();
        build(&staging_dir(root.path()), "v469f", NEW_OWNED, &[]);
        let summary = switch(root.path()).unwrap();
        assert_eq!(summary.old_tag, None);
        assert_eq!(summary.new_tag, "v469f");
        assert_eq!(summary.carried, 0);
        assert_eq!(
            BuildRecord::load(&game_dir(root.path())).unwrap().tag,
            "v469f"
        );
        assert!(!staging_dir(root.path()).exists());
        assert!(!old_dir(root.path()).exists());
    }

    #[test]
    fn update_carries_the_players_files_and_drops_the_old_builds() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        let summary = switch(root.path()).unwrap();
        assert_eq!(
            summary,
            SwitchSummary {
                carried: PLAYER.len(),
                left_behind: 0,
                kept: Vec::new(),
                anti_cheat_dropped: 0,
                old_tag: Some("v469e".to_string()),
                new_tag: "v469f".to_string(),
            }
        );
        let game = game_dir(root.path());
        for relative in PLAYER {
            assert_eq!(read(&game.join(relative)), format!("v469e:{relative}"));
        }
        assert_eq!(read(&game.join("System/Core.dll")), "v469f:System/Core.dll");
        assert!(game.join("Textures/New.utx").is_file());
        assert!(!game.join("SystemLocalized/Old.int").exists());
        assert_eq!(BuildRecord::load(&game).unwrap().tag, "v469f");
        let old = old_dir(root.path());
        assert_eq!(BuildRecord::load(&old).unwrap().tag, "v469e");
        assert!(old.join("SystemLocalized/Old.int").is_file());
        assert!(!old.join("System/User.ini").exists());
        assert!(!staging_dir(root.path()).exists());
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn leftover_old_tree_is_replaced() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        put(&old_dir(root.path()), "stale.txt", "stale");
        switch(root.path()).unwrap();
        let old = old_dir(root.path());
        assert!(!old.join("stale.txt").exists());
        assert_eq!(BuildRecord::load(&old).unwrap().tag, "v469e");
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn anti_cheat_files_in_system_are_dropped_and_lookalikes_carried() {
        let root = tempfile::tempdir().unwrap();
        let anti_cheat = [
            "System/ACEv14g_C.u",
            "System/ACEv14g_C.dll",
            "System/ACEv14g_Cdll.u",
            "System/IACEv14.u",
            "System/NPLoader_v27.u",
            "System/NPLoaderLL_v27.dll",
            "System/NPLoaderLLU_v27.u",
            "System/NPLoader.ini",
            "System/ACE.ini",
            "system/acev15_c.u",
        ];
        let kept = [
            "Maps/ACE-Arena.unr",
            "System/Acetone.u",
            "System/Mods/ACEv14g_C.u",
        ];
        let others: Vec<&str> = anti_cheat.iter().chain(&kept).copied().collect();
        build(&game_dir(root.path()), "v469e", OLD_OWNED, &others);
        build(&staging_dir(root.path()), "v469f", NEW_OWNED, &[]);
        let summary = switch(root.path()).unwrap();
        assert_eq!(summary.anti_cheat_dropped, anti_cheat.len());
        assert_eq!(summary.carried, kept.len());
        let game = game_dir(root.path());
        for relative in anti_cheat {
            assert!(!game.join(relative).exists(), "{relative} was carried");
            assert!(old_dir(root.path()).join(relative).is_file());
        }
        for relative in kept {
            assert!(game.join(relative).is_file(), "{relative} was dropped");
        }
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn anti_cheat_rule_matches_only_ace_and_nploader_names_in_system() {
        for name in [
            "System/ACEv14g_C.u",
            "SYSTEM/iacev14.u",
            "System/ACE.ini",
            "System/NPLoader.ini",
            "System/nploaderll_v27.dll",
        ] {
            assert!(is_anti_cheat(name), "{name}");
        }
        for name in [
            "System/Acetone.u",
            "System/ACEvil.u",
            "System/Aces.u",
            "System/IACEtone.u",
            "Maps/ACEv14.unr",
            "System/Sub/NPLoader.ini",
            "Sys",
        ] {
            assert!(!is_anti_cheat(name), "{name}");
        }
    }

    #[test]
    fn path_the_new_build_has_in_other_case_is_kept() {
        let root = tempfile::tempdir().unwrap();
        build(
            &game_dir(root.path()),
            "v469e",
            OLD_OWNED,
            &["Maps/CTF-Coret.unr", "textures/Mine.utx"],
        );
        build(
            &staging_dir(root.path()),
            "v469f",
            &["maps/ctf-coret.unr", "Textures/New.utx"],
            &[],
        );
        let summary = switch(root.path()).unwrap();
        assert_eq!((summary.carried, summary.left_behind), (1, 1));
        let kept_at = kept_dir(root.path()).join("v469e-1/Maps/CTF-Coret.unr");
        assert_eq!(
            summary.kept,
            [KeptFile {
                original: PathBuf::from("Maps/CTF-Coret.unr"),
                kept_at: kept_at.clone(),
            }]
        );
        assert_eq!(read(&kept_at), "v469e:Maps/CTF-Coret.unr");
        let game = game_dir(root.path());
        assert_eq!(
            read(&game.join("maps/ctf-coret.unr")),
            "v469f:maps/ctf-coret.unr"
        );
        assert!(!game.join("Maps").exists());
        // Carried into the new build's own spelling of the folder.
        assert!(game.join("Textures/Mine.utx").is_file());
        assert!(!game.join("textures").exists());
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn player_file_where_the_new_build_has_a_file_for_its_folder_or_the_reverse_is_kept() {
        let root = tempfile::tempdir().unwrap();
        build(
            &game_dir(root.path()),
            "v469e",
            OLD_OWNED,
            &["Help/ReadMe.txt", "Music"],
        );
        build(
            &staging_dir(root.path()),
            "v469f",
            &["help", "music/Track.umx"],
            &[],
        );
        let summary = switch(root.path()).unwrap();
        assert_eq!((summary.carried, summary.left_behind), (0, 2));
        let kept = kept_dir(root.path()).join("v469e-1");
        assert_eq!(read(&kept.join("Help/ReadMe.txt")), "v469e:Help/ReadMe.txt");
        assert_eq!(read(&kept.join("Music")), "v469e:Music");
        let game = game_dir(root.path());
        assert_eq!(read(&game.join("help")), "v469f:help");
        assert_eq!(read(&game.join("music/Track.umx")), "v469f:music/Track.umx");
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn ownership_ignores_case() {
        let root = tempfile::tempdir().unwrap();
        build(&game_dir(root.path()), "v469e", &["System/Core.dll"], &[]);
        fs::rename(
            game_dir(root.path()).join("System/Core.dll"),
            game_dir(root.path()).join("System/CORE.DLL"),
        )
        .unwrap();
        // The new build does not ship the file, so only ownership keeps it out.
        build(
            &staging_dir(root.path()),
            "v469f",
            &["Textures/New.utx"],
            &[],
        );
        let summary = switch(root.path()).unwrap();
        assert_eq!((summary.carried, summary.left_behind), (0, 0));
        assert!(!game_dir(root.path()).join("System").exists());
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn missing_staged_record_refuses_and_changes_nothing() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        fs::remove_file(staging_dir(root.path()).join(RECORD_FILE)).unwrap();
        let before = snapshot(root.path());
        let err = switch(root.path()).unwrap_err();
        assert!(matches!(err, SwitchError::Incoming { .. }), "{err}");
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn missing_record_in_use_refuses_and_changes_nothing() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        put(&old_dir(root.path()), "stale.txt", "stale");
        fs::remove_file(game_dir(root.path()).join(RECORD_FILE)).unwrap();
        let before = snapshot(root.path());
        let err = switch(root.path()).unwrap_err();
        assert!(matches!(err, SwitchError::Current { .. }), "{err}");
        assert_eq!(snapshot(root.path()), before);
    }

    /// `fs::rename`, failing on the given calls (1-based).
    fn failing_on(calls: &'static [usize]) -> impl FnMut(&Path, &Path) -> io::Result<()> {
        let mut count = 0;
        move |from, to| {
            count += 1;
            if calls.contains(&count) {
                Err(io::Error::other(format!("injected failure #{count}")))
            } else {
                fs::rename(from, to)
            }
        }
    }

    #[test]
    fn failure_in_the_middle_of_the_carry_puts_everything_back() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        let before = snapshot(root.path());
        // Calls 1 and 2 move the trees, 3.. carry files: fail the third carry.
        let err = replace(root.path(), Operation::Switch, failing_on(&[5])).unwrap_err();
        assert!(matches!(err, SwitchError::RolledBack(_)), "{err}");
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn failure_moving_the_new_build_in_puts_the_game_back() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        let before = snapshot(root.path());
        let err = replace(root.path(), Operation::Switch, failing_on(&[2])).unwrap_err();
        assert!(matches!(err, SwitchError::RolledBack(_)), "{err}");
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn failed_roll_back_says_where_everything_is() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        // The second carry fails (call 4), then putting back the first carried
        // file fails too (call 5).
        let err = replace(root.path(), Operation::Switch, failing_on(&[4, 5])).unwrap_err();
        let SwitchError::NotRestored {
            previous,
            incoming,
            stranded,
            ..
        } = err
        else {
            panic!("expected NotRestored, got {err}");
        };
        assert_eq!(previous, old_dir(root.path()));
        assert_eq!(incoming, game_dir(root.path()));
        assert_eq!(stranded.len(), 1);
        assert!(stranded[0].is_file());
        assert!(stranded[0].starts_with(game_dir(root.path())));
    }

    #[test]
    fn revert_brings_back_the_old_build_with_changes_made_on_the_new_one() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        switch(root.path()).unwrap();
        let game = game_dir(root.path());
        put(&game, "System/User.ini", "changed on v469f");
        put(&game, "Maps/Downloaded.unr", "downloaded on v469f");
        put(&game, "System/ACEv14h_C.u", "sent for v469f");

        revert(root.path()).unwrap();
        assert_eq!(BuildRecord::load(&game).unwrap().tag, "v469e");
        assert_eq!(read(&game.join("System/User.ini")), "changed on v469f");
        assert_eq!(
            read(&game.join("Maps/Downloaded.unr")),
            "downloaded on v469f"
        );
        assert_eq!(read(&game.join("Cache/abc.uxx")), "v469e:Cache/abc.uxx");
        assert!(game.join("SystemLocalized/Old.int").is_file());
        assert!(!game.join("Textures/New.utx").exists());
        assert!(!game.join("System/ACEv14h_C.u").exists());
        let staged = staging_dir(root.path());
        assert_eq!(BuildRecord::load(&staged).unwrap().tag, "v469f");
        assert!(staged.join("Textures/New.utx").is_file());
        assert!(!old_dir(root.path()).exists());
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Revert);
    }

    #[test]
    fn discard_old_deletes_the_previous_tree_and_tolerates_none() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        switch(root.path()).unwrap();
        discard_old(root.path()).unwrap();
        assert!(!old_dir(root.path()).exists());
        assert!(game_dir(root.path()).join("System/User.ini").is_file());
        discard_old(root.path()).unwrap();
    }

    type Snapshot = BTreeMap<String, Option<Vec<u8>>>;

    /// The whole install after `setup` on a fresh root.
    fn install_snapshot(setup: impl Fn(&Path)) -> Snapshot {
        let root = tempfile::tempdir().unwrap();
        setup(root.path());
        snapshot(root.path())
    }

    /// The new build in use after a switch, with a map downloaded on it: where
    /// a revert starts.
    fn switched(root: &Path) {
        installed(root);
        switch(root).unwrap();
        put(
            &game_dir(root),
            "Maps/Downloaded.unr",
            "downloaded on v469f",
        );
    }

    /// The player's files of [`installed`], with their contents.
    fn installed_players_files() -> Vec<(String, String)> {
        PLAYER
            .iter()
            .map(|relative| (relative.to_string(), format!("v469e:{relative}")))
            .collect()
    }

    /// The player's files of [`switched`], with their contents.
    fn switched_players_files() -> Vec<(String, String)> {
        let mut files = installed_players_files();
        files.push((
            "Maps/Downloaded.unr".to_string(),
            "downloaded on v469f".to_string(),
        ));
        files
    }

    /// Each of `files` is in the game in use with its content, and that
    /// content is nowhere else under `root`.
    fn assert_in_game_once(root: &Path, files: &[(String, String)], context: &str) {
        let everything = snapshot(root);
        for (relative, content) in files {
            assert_eq!(
                read(&game_dir(root).join(relative)),
                *content,
                "{context}: {relative}"
            );
            let copies = everything
                .values()
                .filter(|bytes| bytes.as_deref() == Some(content.as_bytes()))
                .count();
            assert_eq!(copies, 1, "{context}: {relative}");
        }
    }

    /// Run `operation` with `rename` doing every move, and stop it the way a
    /// killed launcher stops: rename call `crash_at` (1-based) panics, so
    /// neither it nor anything after it runs, the roll back included.
    fn crash_with<F>(root: &Path, operation: Operation, crash_at: usize, mut rename: F)
    where
        F: FnMut(&Path, &Path) -> io::Result<()>,
    {
        let mut count = 0;
        let crashing = |from: &Path, to: &Path| {
            count += 1;
            if count == crash_at {
                panic!("simulated crash before rename #{count}");
            }
            rename(from, to)
        };
        let outcome = panic::catch_unwind(AssertUnwindSafe(|| replace(root, operation, crashing)));
        assert!(
            outcome.is_err(),
            "the {operation:?} ended before rename #{crash_at}"
        );
    }

    fn crash(root: &Path, operation: Operation, crash_at: usize) {
        crash_with(root, operation, crash_at, |from, to| fs::rename(from, to));
    }

    /// Run `operation` to the end and put its journal back, as when the
    /// launcher is killed right before removing it.
    fn crash_before_removing_the_journal(root: &Path, operation: Operation) {
        let journal = journal_path(root);
        let mut saved = None;
        replace(root, operation, |from: &Path, to: &Path| {
            saved.get_or_insert_with(|| fs::read(&journal).unwrap());
            fs::rename(from, to)
        })
        .unwrap();
        fs::write(&journal, saved.unwrap()).unwrap();
    }

    /// Each of `kept` (original path and content) is exactly once under
    /// `root`: in [`kept_dir`] when `in_kept`, else in the game in use at its
    /// original path.
    fn assert_kept_once(root: &Path, kept: &[(String, String)], in_kept: bool, context: &str) {
        let everything = snapshot(root);
        for (relative, content) in kept {
            let places: Vec<&String> = everything
                .iter()
                .filter(|(_, bytes)| bytes.as_deref() == Some(content.as_bytes()))
                .map(|(path, _)| path)
                .collect();
            assert_eq!(places.len(), 1, "{context}: {relative} at {places:?}");
            let place = Path::new(places[0]);
            let wanted = if in_kept {
                place.starts_with(KEPT) && place.ends_with(relative)
            } else {
                place == Path::new(GAME).join(relative)
            };
            assert!(wanted, "{context}: {relative} is at {}", place.display());
        }
    }

    /// Recover `root` after a crash and check it went the `expected` way, left
    /// exactly `want` behind with every one of `files` in the game once and
    /// each of `kept` once (back in the game when rolled back, in
    /// [`kept_dir`] when finished), and that the trees can move again
    /// (re-staging the new build if needed).
    fn check_recovery(
        root: &Path,
        context: &str,
        expected: Recovery,
        want: &Snapshot,
        files: &[(String, String)],
        kept: &[(String, String)],
    ) {
        assert!(journal_path(root).is_file(), "{context}: no journal");
        assert_eq!(recover(root).unwrap(), expected, "{context}");
        assert!(!journal_path(root).exists(), "{context}");
        BuildRecord::load(&game_dir(root)).unwrap();
        assert_in_game_once(root, files, context);
        let finished = matches!(expected, Recovery::Finished(_));
        assert_kept_once(root, kept, finished, context);
        if let Recovery::Finished(operation) = expected {
            assert_moved_aside_holds_only_its_build(root, operation);
        }
        assert_eq!(&snapshot(root), want, "{context}");

        if !staging_dir(root).exists() {
            build(&staging_dir(root), "v469f", NEW_OWNED, &[]);
        }
        switch(root).unwrap();
        let context = format!("{context}, then switch");
        assert_in_game_once(root, files, &context);
        let everything = snapshot(root);
        for (relative, content) in kept {
            let copies = everything
                .values()
                .filter(|bytes| bytes.as_deref() == Some(content.as_bytes()))
                .count();
            assert_eq!(copies, 1, "{context}: {relative}");
        }
    }

    /// Kill `operation`, started from `setup`, at every point it can stop:
    /// before rename 1 (journal written, nothing moved), 2 (the game moved
    /// aside), 3 (the other tree moved in, nothing carried), every later one
    /// (after that many carried or kept files), and after the last of them,
    /// before the journal is removed; and check what [`recover`] makes of
    /// each. `files` are the player's files it carries, `kept` the ones it
    /// keeps.
    fn kill_at_every_step(
        setup: fn(&Path),
        operation: Operation,
        files: &[(String, String)],
        kept: &[(String, String)],
    ) {
        let before = install_snapshot(setup);
        let finished = install_snapshot(|root| {
            setup(root);
            replace(root, operation, rename_with_retry).unwrap();
        });
        let moves = files.len() + kept.len();
        for crash_at in 1..=moves + 2 {
            let root = tempfile::tempdir().unwrap();
            setup(root.path());
            crash(root.path(), operation, crash_at);
            if crash_at == 1 {
                let journal = Journal::load(&journal_path(root.path())).unwrap().unwrap();
                assert_eq!(journal.moves.len(), moves);
                let kept_moves = journal.moves.iter().filter(|m| m.kept).count();
                assert_eq!(kept_moves, kept.len());
            }
            let (expected, want) = if crash_at <= 2 {
                (Recovery::RolledBack(operation), &before)
            } else {
                (Recovery::Finished(operation), &finished)
            };
            let context = format!("{operation:?} killed before rename #{crash_at}");
            check_recovery(root.path(), &context, expected, want, files, kept);
        }
        let root = tempfile::tempdir().unwrap();
        setup(root.path());
        crash_before_removing_the_journal(root.path(), operation);
        let context = format!("{operation:?} killed after the last carry");
        let expected = Recovery::Finished(operation);
        check_recovery(root.path(), &context, expected, &finished, files, kept);
    }

    #[test]
    fn switch_killed_at_any_step_is_put_in_order() {
        kill_at_every_step(
            installed,
            Operation::Switch,
            &installed_players_files(),
            &[],
        );
    }

    #[test]
    fn revert_killed_at_any_step_is_put_in_order() {
        kill_at_every_step(switched, Operation::Revert, &switched_players_files(), &[]);
    }

    #[test]
    fn roll_back_killed_part_way_is_put_in_order() {
        let before = install_snapshot(installed);
        let finished = install_snapshot(|root| {
            installed(root);
            switch(root).unwrap();
        });
        // The third carry (call 5) fails; the roll back then puts the second
        // and the first carried file back (6, 7), moves the new build back
        // out (8) and the game back in (9).
        for (crash_at, expected, want) in [
            (6, Recovery::Finished(Operation::Switch), &finished),
            (7, Recovery::Finished(Operation::Switch), &finished),
            (8, Recovery::Finished(Operation::Switch), &finished),
            (9, Recovery::RolledBack(Operation::Switch), &before),
        ] {
            let root = tempfile::tempdir().unwrap();
            installed(root.path());
            crash_with(root.path(), Operation::Switch, crash_at, failing_on(&[5]));
            let context = format!("roll back killed before rename #{crash_at}");
            check_recovery(
                root.path(),
                &context,
                expected,
                want,
                &installed_players_files(),
                &[],
            );
        }
    }

    #[test]
    fn failed_roll_back_keeps_the_journal_for_recover() {
        let finished = install_snapshot(|root| {
            installed(root);
            switch(root).unwrap();
        });
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        let err = replace(root.path(), Operation::Switch, failing_on(&[4, 5])).unwrap_err();
        assert!(matches!(err, SwitchError::NotRestored { .. }), "{err}");
        assert!(journal_path(root.path()).is_file());
        assert_eq!(
            recover(root.path()).unwrap(),
            Recovery::Finished(Operation::Switch)
        );
        assert_eq!(snapshot(root.path()), finished);
    }

    #[test]
    fn recover_failing_part_way_keeps_the_journal_and_can_run_again() {
        let finished = install_snapshot(|root| {
            installed(root);
            switch(root).unwrap();
        });
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crash(root.path(), Operation::Switch, 3);
        // Carries the first two files, then fails.
        let err = recover_with(root.path(), failing_on(&[3])).unwrap_err();
        assert!(matches!(err, SwitchError::NotRecovered { .. }), "{err}");
        assert!(journal_path(root.path()).is_file());
        assert_eq!(
            recover(root.path()).unwrap(),
            Recovery::Finished(Operation::Switch)
        );
        assert_eq!(snapshot(root.path()), finished);
    }

    #[test]
    fn recover_without_a_journal_touches_nothing() {
        let root = tempfile::tempdir().unwrap();
        switched(root.path());
        let before = snapshot(root.path());
        assert_eq!(recover(root.path()).unwrap(), Recovery::Nothing);
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn recover_twice_does_nothing_the_second_time() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crash(root.path(), Operation::Switch, 4);
        assert_eq!(
            recover(root.path()).unwrap(),
            Recovery::Finished(Operation::Switch)
        );
        let after = snapshot(root.path());
        assert_eq!(recover(root.path()).unwrap(), Recovery::Nothing);
        assert_eq!(snapshot(root.path()), after);
    }

    #[test]
    fn unusable_journal_is_an_error_that_changes_nothing() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crash(root.path(), Operation::Switch, 4);
        let path = journal_path(root.path());
        let original = fs::read(&path).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&original).unwrap();
        let edited = |pointer: &str, new: serde_json::Value| {
            let mut value = value.clone();
            *value.pointer_mut(pointer).unwrap() = new;
            serde_json::to_vec(&value).unwrap()
        };
        let damaged = [
            original[..original.len() / 2].to_vec(),
            b"not json".to_vec(),
            edited("/operation", "sideways".into()),
            edited("/operation", "revert".into()),
            edited("/outgoing", "game".into()),
            edited("/moves/0/to", "../escaped.uxx".into()),
            edited("/moves/1/from", "/etc/passwd".into()),
            edited("/moves/1/to", value["moves"][0]["to"].clone()),
        ];
        for (i, bytes) in damaged.iter().enumerate() {
            fs::write(&path, bytes).unwrap();
            let before = snapshot(root.path());
            let err = recover(root.path()).unwrap_err();
            assert!(matches!(err, SwitchError::BadJournal { .. }), "#{i}: {err}");
            assert_eq!(snapshot(root.path()), before, "#{i}");
        }
        fs::write(&path, &original).unwrap();
        assert_eq!(
            recover(root.path()).unwrap(),
            Recovery::Finished(Operation::Switch)
        );
    }

    /// Kill a switch after its first carry (`Cache/abc.uxx` is in the new
    /// build, the other files still in the old one), `damage` the trees, and
    /// check that [`recover`] refuses and changes nothing.
    fn assert_recovery_refused(damage: impl FnOnce(&Path)) {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crash(root.path(), Operation::Switch, 4);
        damage(root.path());
        let before = snapshot(root.path());
        let err = recover(root.path()).unwrap_err();
        assert!(matches!(err, SwitchError::Unresolved { .. }), "{err}");
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn planned_file_in_neither_place_stops_recovery() {
        assert_recovery_refused(|root| {
            fs::remove_file(old_dir(root).join("System/User.ini")).unwrap();
        });
    }

    #[test]
    fn planned_file_in_both_places_stops_recovery() {
        assert_recovery_refused(|root| {
            fs::copy(
                game_dir(root).join("Cache/abc.uxx"),
                old_dir(root).join("Cache/abc.uxx"),
            )
            .unwrap();
        });
    }

    #[test]
    fn nothing_moves_or_is_deleted_while_a_journal_is_pending() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        crash(root.path(), Operation::Switch, 4);
        // A build staged since. Without the journal a switch would go ahead
        // and delete `game.old`, which still holds most of the player's files.
        build(&staging_dir(root.path()), "v469g", NEW_OWNED, &[]);
        let before = snapshot(root.path());
        let err = switch(root.path()).unwrap_err();
        assert!(matches!(err, SwitchError::Interrupted { .. }), "{err}");
        let err = revert(root.path()).unwrap_err();
        assert!(matches!(err, SwitchError::Interrupted { .. }), "{err}");
        let err = discard_old(root.path()).unwrap_err();
        assert!(matches!(err, SwitchError::Interrupted { .. }), "{err}");
        assert_eq!(snapshot(root.path()), before);

        // Recovery leaves the staged build alone, and it can go in next.
        assert_eq!(
            recover(root.path()).unwrap(),
            Recovery::Finished(Operation::Switch)
        );
        let files = installed_players_files();
        assert_in_game_once(root.path(), &files, "recovered");
        let staged = BuildRecord::load(&staging_dir(root.path())).unwrap();
        assert_eq!(staged.tag, "v469g");
        switch(root.path()).unwrap();
        let game = BuildRecord::load(&game_dir(root.path())).unwrap();
        assert_eq!(game.tag, "v469g");
        assert_in_game_once(root.path(), &files, "switched again");
    }

    // Two names that differ only in case need a case-sensitive file system.
    #[cfg(target_os = "linux")]
    #[test]
    fn files_bound_for_the_same_path_are_not_carried_over_each_other() {
        let root = tempfile::tempdir().unwrap();
        build(
            &game_dir(root.path()),
            "v469e",
            OLD_OWNED,
            &["Maps/X.unr", "maps/X.unr"],
        );
        build(&staging_dir(root.path()), "v469f", NEW_OWNED, &[]);
        let summary = switch(root.path()).unwrap();
        assert_eq!((summary.carried, summary.left_behind), (1, 1));
        assert_eq!(
            read(&game_dir(root.path()).join("Maps/X.unr")),
            "v469e:Maps/X.unr"
        );
        assert_eq!(
            read(&kept_dir(root.path()).join("v469e-1/maps/X.unr")),
            "v469e:maps/X.unr"
        );
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    /// The player's [`COLLIDING`] files of [`installed_with_collisions`],
    /// with their contents.
    fn colliding_players_files() -> Vec<(String, String)> {
        COLLIDING
            .iter()
            .map(|relative| (relative.to_string(), format!("v469e:{relative}")))
            .collect()
    }

    #[test]
    fn colliding_players_files_are_kept_and_outlive_the_old_tree() {
        let root = tempfile::tempdir().unwrap();
        installed_with_collisions(root.path());
        let summary = switch(root.path()).unwrap();
        let kept = kept_dir(root.path()).join("v469e-1");
        assert_eq!(
            (summary.carried, summary.left_behind),
            (PLAYER.len(), COLLIDING.len())
        );
        let listed: Vec<KeptFile> = COLLIDING
            .iter()
            .map(|relative| KeptFile {
                original: PathBuf::from(relative),
                kept_at: kept.join(relative),
            })
            .collect();
        assert_eq!(summary.kept, listed);
        let game = game_dir(root.path());
        assert_eq!(
            read(&game.join("Textures/Custom.utx")),
            "v469f:Textures/Custom.utx"
        );
        assert_eq!(
            read(&game.join("Textures/New.utx")),
            "v469f:Textures/New.utx"
        );
        assert!(!game.join("textures").exists());
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
        let files = colliding_players_files();
        assert_kept_once(root.path(), &files, true, "switched");

        discard_old(root.path()).unwrap();
        assert_kept_once(root.path(), &files, true, "old build discarded");

        build(&staging_dir(root.path()), "v469g", NEW_OWNED, &[]);
        let summary = switch(root.path()).unwrap();
        assert!(summary.kept.is_empty());
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
        discard_old(root.path()).unwrap();
        assert_kept_once(root.path(), &files, true, "switched to a third build");
        for relative in COLLIDING {
            assert_eq!(read(&kept.join(relative)), format!("v469e:{relative}"));
        }
    }

    #[test]
    fn a_later_collision_of_the_same_path_does_not_overwrite_the_first_kept_copy() {
        let root = tempfile::tempdir().unwrap();
        build(
            &game_dir(root.path()),
            "v469e",
            OLD_OWNED,
            &["Textures/Custom.utx"],
        );
        build(&staging_dir(root.path()), "v469f", NEW_OWNED, &[]);
        switch(root.path()).unwrap();
        revert(root.path()).unwrap();
        let game = game_dir(root.path());
        put(&game, "Textures/Custom.utx", "second copy");

        let summary = switch(root.path()).unwrap();
        let kept = kept_dir(root.path());
        assert_eq!(
            summary.kept,
            [KeptFile {
                original: PathBuf::from("Textures/Custom.utx"),
                kept_at: kept.join("v469e-2/Textures/Custom.utx"),
            }]
        );
        assert_eq!(
            read(&kept.join("v469e-1/Textures/Custom.utx")),
            "v469e:Textures/Custom.utx"
        );
        assert_eq!(
            read(&kept.join("v469e-2/Textures/Custom.utx")),
            "second copy"
        );
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Switch);
    }

    #[test]
    fn revert_keeps_a_players_file_the_old_build_has_a_file_for() {
        let root = tempfile::tempdir().unwrap();
        installed(root.path());
        switch(root.path()).unwrap();
        let game = game_dir(root.path());
        put(&game, "systemlocalized/OLD.INT", "made on v469f");

        let summary = revert(root.path()).unwrap();
        let kept_at = kept_dir(root.path()).join("v469f-1/systemlocalized/OLD.INT");
        assert_eq!(
            summary.kept,
            [KeptFile {
                original: PathBuf::from("systemlocalized/OLD.INT"),
                kept_at: kept_at.clone(),
            }]
        );
        assert_eq!(summary.carried, PLAYER.len());
        assert_eq!(
            read(&game.join("SystemLocalized/Old.int")),
            "v469e:SystemLocalized/Old.int"
        );
        assert!(!game.join("systemlocalized").exists());
        assert_eq!(read(&kept_at), "made on v469f");
        assert_moved_aside_holds_only_its_build(root.path(), Operation::Revert);

        // Switching to the new build again and discarding the old one leaves
        // it alone.
        switch(root.path()).unwrap();
        discard_old(root.path()).unwrap();
        assert_eq!(read(&kept_at), "made on v469f");
    }

    #[test]
    fn switch_with_kept_files_killed_at_any_step_is_put_in_order() {
        kill_at_every_step(
            installed_with_collisions,
            Operation::Switch,
            &installed_players_files(),
            &colliding_players_files(),
        );
    }

    /// [`switched`], with a file of the player's that the old build has a
    /// file for.
    fn switched_with_collision(root: &Path) {
        switched(root);
        put(&game_dir(root), "SystemLocalized/Old.int", "made on v469f");
    }

    #[test]
    fn revert_with_kept_files_killed_at_any_step_is_put_in_order() {
        kill_at_every_step(
            switched_with_collision,
            Operation::Revert,
            &switched_players_files(),
            &[(
                "SystemLocalized/Old.int".to_string(),
                "made on v469f".to_string(),
            )],
        );
    }

    #[test]
    fn failure_keeping_a_file_puts_everything_back() {
        let root = tempfile::tempdir().unwrap();
        installed_with_collisions(root.path());
        let before = snapshot(root.path());
        // Calls 1 and 2 move the trees, 3..=7 carry, 8 and 9 keep: fail the
        // second kept file.
        let err = replace(root.path(), Operation::Switch, failing_on(&[9])).unwrap_err();
        assert!(matches!(err, SwitchError::RolledBack(_)), "{err}");
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn kept_file_bound_outside_the_kept_folder_is_a_bad_journal() {
        let root = tempfile::tempdir().unwrap();
        installed_with_collisions(root.path());
        // Killed before the first kept file moves.
        crash(root.path(), Operation::Switch, 8);
        let path = journal_path(root.path());
        let original = fs::read(&path).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&original).unwrap();
        let first_kept = PLAYER.len();
        assert_eq!(value["moves"][first_kept]["kept"], true);
        let edited = |pointer: &str, new: Option<serde_json::Value>| {
            let mut value = value.clone();
            match new {
                Some(new) => *value.pointer_mut(pointer).unwrap() = new,
                None => {
                    let (parent, key) = pointer.rsplit_once('/').unwrap();
                    value
                        .pointer_mut(parent)
                        .unwrap()
                        .as_object_mut()
                        .unwrap()
                        .remove(key);
                }
            }
            serde_json::to_vec(&value).unwrap()
        };
        let to = format!("/moves/{first_kept}/to");
        let kept_flag = format!("/moves/{first_kept}/kept");
        let damaged = [
            edited(&to, Some("../game/System/Core.dll".into())),
            edited(&to, Some("v469e-1/../../switch-journal.json".into())),
            edited(&to, Some("/tmp/Custom.utx".into())),
            edited(&to, Some("Custom.utx".into())),
            edited(&to, Some("".into())),
            edited(&kept_flag, Some("yes".into())),
            edited(&kept_flag, None),
            edited(
                &format!("/moves/{}/to", first_kept + 1),
                Some(value["moves"][first_kept]["to"].clone()),
            ),
        ];
        for (i, bytes) in damaged.iter().enumerate() {
            fs::write(&path, bytes).unwrap();
            let before = snapshot(root.path());
            let err = recover(root.path()).unwrap_err();
            assert!(matches!(err, SwitchError::BadJournal { .. }), "#{i}: {err}");
            assert_eq!(snapshot(root.path()), before, "#{i}");
        }
        fs::write(&path, &original).unwrap();
        assert_eq!(
            recover(root.path()).unwrap(),
            Recovery::Finished(Operation::Switch)
        );
        assert_kept_once(root.path(), &colliding_players_files(), true, "recovered");
    }

    // ---- clean trees (reinstall) ----

    /// A player's file that sits in `System` among the build's own files.
    const PLAYER_MOD: &str = "System/MyMod.u";
    /// A file only the reinstalled tree has.
    const FRESH_ONLY: &str = "System/Fresh.ini";

    fn mark_clean(tree: &Path) {
        let mut record = BuildRecord::load(tree).unwrap();
        record.clean_install = true;
        record.save(tree).unwrap();
    }

    /// The installed old build with the player's files (settings, cache,
    /// maps, screenshots and a mod in `System`), and a clean tree staged by a
    /// reinstall, with its own fresh `User.ini` and a file only it has.
    fn reinstall_staged(root: &Path) {
        build(&game_dir(root), "v469e", OLD_OWNED, PLAYER);
        put(&game_dir(root), PLAYER_MOD, "the player's mod");
        build(
            &staging_dir(root),
            "v469f",
            NEW_OWNED,
            &["System/User.ini", FRESH_ONLY],
        );
        mark_clean(&staging_dir(root));
    }

    /// After the reinstall, played on: a map downloaded and `User.ini`
    /// changed in the clean tree. Where going back starts.
    fn reinstalled(root: &Path) {
        reinstall_staged(root);
        switch(root).unwrap();
        put(
            &game_dir(root),
            "Maps/NewOnly.unr",
            "downloaded after the reinstall",
        );
        put(
            &game_dir(root),
            "System/User.ini",
            "changed after the reinstall",
        );
    }

    #[test]
    fn reinstall_carries_nothing_and_going_back_restores_the_old_tree_intact() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstall_staged(root);
        let old_tree = snapshot(&game_dir(root));
        let clean_tree = snapshot(&staging_dir(root));

        let summary = switch(root).unwrap();
        assert_eq!(
            (
                summary.carried,
                summary.left_behind,
                summary.anti_cheat_dropped
            ),
            (0, 0, 0)
        );
        // Nothing of the old tree is in the new one; the old one is whole.
        assert_eq!(snapshot(&game_dir(root)), clean_tree);
        assert_eq!(snapshot(&old_dir(root)), old_tree);
        for marker in [PLAYER_MOD, "Cache/abc.uxx", "Maps/MyMap.unr"] {
            assert!(!game_dir(root).join(marker).exists(), "{marker}");
        }
        assert_eq!(
            read(&game_dir(root).join("System/User.ini")),
            "v469f:System/User.ini"
        );
        assert!(!kept_dir(root).exists());

        put(
            &game_dir(root),
            "Maps/NewOnly.unr",
            "downloaded after the reinstall",
        );
        put(
            &game_dir(root),
            "System/User.ini",
            "changed after the reinstall",
        );
        let played = snapshot(&game_dir(root));
        let summary = revert(root).unwrap();
        assert_eq!((summary.carried, summary.left_behind), (0, 0));
        // The old tree is back exactly as it was: its own User.ini, no file
        // of the clean tree's.
        assert_eq!(snapshot(&game_dir(root)), old_tree);
        assert_eq!(
            read(&game_dir(root).join("System/User.ini")),
            "v469e:System/User.ini"
        );
        assert!(!game_dir(root).join("Maps/NewOnly.unr").exists());
        assert!(!game_dir(root).join(FRESH_ONLY).exists());
        // The clean tree waits at game.new as it was left.
        assert_eq!(snapshot(&staging_dir(root)), played);
        assert!(!kept_dir(root).exists());
    }

    #[test]
    fn deleting_the_previous_build_after_a_reinstall_leaves_the_game_alone() {
        let root = tempfile::tempdir().unwrap();
        reinstalled(root.path());
        let game = snapshot(&game_dir(root.path()));
        discard_old(root.path()).unwrap();
        assert!(!old_dir(root.path()).exists());
        assert_eq!(snapshot(&game_dir(root.path())), game);
    }

    #[test]
    fn an_update_after_a_reinstall_carries_as_before() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        reinstalled(root);
        build(&staging_dir(root), "v469g", NEW_OWNED, &[]);
        let summary = switch(root).unwrap();
        // The files made on the clean tree are the player's now: carried.
        assert_eq!(summary.carried, 3);
        assert_eq!(
            read(&game_dir(root).join("System/User.ini")),
            "changed after the reinstall"
        );
        assert!(game_dir(root).join("Maps/NewOnly.unr").is_file());
        assert!(game_dir(root).join(FRESH_ONLY).is_file());
        // The clean tree is the previous build now; the tree from before the
        // reinstall is gone, as after any second update.
        assert_moved_aside_holds_only_its_build(root, Operation::Switch);
        assert!(BuildRecord::load(&old_dir(root)).unwrap().clean_install);
        assert!(!snapshot(root)
            .values()
            .any(|b| b.as_deref() == Some(b"the player's mod")));

        // Going back from the ordinary tree into the clean one carries.
        let summary = revert(root).unwrap();
        assert_eq!(summary.carried, 3);
        assert_eq!(
            read(&game_dir(root).join("System/User.ini")),
            "changed after the reinstall"
        );
        assert_eq!(BuildRecord::load(&game_dir(root)).unwrap().tag, "v469f");
    }

    /// Kill a clean `operation`, started from `setup`, before each of its two
    /// renames and before its journal is removed: [`recover`] gives back the
    /// whole layout from before or the whole one after, nothing deleted.
    fn kill_clean_at_every_step(setup: fn(&Path), operation: Operation) {
        let before = install_snapshot(setup);
        let finished = install_snapshot(|root| {
            setup(root);
            replace(root, operation, rename_with_retry).unwrap();
        });
        for crash_at in 1..=2 {
            let root = tempfile::tempdir().unwrap();
            setup(root.path());
            crash(root.path(), operation, crash_at);
            let context = format!("clean {operation:?} killed before rename #{crash_at}");
            let journal = Journal::load(&journal_path(root.path())).unwrap().unwrap();
            assert!(journal.moves.is_empty(), "{context}");
            assert_eq!(
                recover(root.path()).unwrap(),
                Recovery::RolledBack(operation),
                "{context}"
            );
            assert!(!journal_path(root.path()).exists(), "{context}");
            assert_eq!(snapshot(root.path()), before, "{context}");
        }
        let root = tempfile::tempdir().unwrap();
        setup(root.path());
        crash_before_removing_the_journal(root.path(), operation);
        assert_eq!(recover(root.path()).unwrap(), Recovery::Finished(operation));
        assert_eq!(snapshot(root.path()), finished);
    }

    #[test]
    fn reinstall_killed_at_any_step_is_put_in_order() {
        kill_clean_at_every_step(reinstall_staged, Operation::Switch);
    }

    #[test]
    fn going_back_from_a_reinstall_killed_at_any_step_is_put_in_order() {
        kill_clean_at_every_step(reinstalled, Operation::Revert);
    }

    #[test]
    fn clean_flag_survives_in_the_record_and_old_records_lack_it() {
        let dir = tempfile::tempdir().unwrap();
        build(dir.path(), "v469f", NEW_OWNED, &[]);
        let plain = fs::read_to_string(dir.path().join(RECORD_FILE)).unwrap();
        assert!(!plain.contains("clean_install"));
        assert!(!BuildRecord::load(dir.path()).unwrap().clean_install);
        mark_clean(dir.path());
        assert!(BuildRecord::load(dir.path()).unwrap().clean_install);
    }
}
