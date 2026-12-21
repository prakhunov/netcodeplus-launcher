//! The import's entry points as the tests call them: the root and whether
//! the game is closed, turned into the boundary's door.

use std::path::Path;

use chrono::{DateTime, Utc};

use super::apply::{Applied, Request, Steps};
use super::plan::Context;
use super::undo::Undone;
use super::ImportError;
use crate::ut99::boundary::testing::Slot;
use crate::ut99::boundary::{Door, Ownership};

/// `f` with the door of `root`, the game closed while `game_closed` says so.
fn with_door<T>(root: &Path, game_closed: &dyn Fn() -> bool, f: impl FnOnce(&Door<'_>) -> T) -> T {
    let probe = |_: &Path| !game_closed();
    f(&Door::new(root, &Slot, &probe, Ownership::Installed))
}

pub(crate) fn apply(
    root: &Path,
    request: Request<'_>,
    ctx: &Context<'_>,
    stamp: &str,
    now: DateTime<Utc>,
    game_closed: &dyn Fn() -> bool,
) -> Result<Applied, ImportError> {
    with_door(root, game_closed, |d| {
        super::apply::apply(d, request, ctx, stamp, now)
    })
}

pub(crate) fn apply_with(
    root: &Path,
    request: Request<'_>,
    ctx: &Context<'_>,
    when: (&str, DateTime<Utc>),
    game_closed: &dyn Fn() -> bool,
    steps: &mut Steps<'_>,
) -> Result<Applied, ImportError> {
    with_door(root, game_closed, |d| {
        super::apply::apply_with(d, request, ctx, when, steps)
    })
}

pub(crate) fn undo(
    root: &Path,
    folder: &str,
    stamp: &str,
    game_closed: &dyn Fn() -> bool,
) -> Result<Undone, ImportError> {
    with_door(root, game_closed, |d| super::undo::undo(d, folder, stamp))
}

pub(crate) fn undo_latest(
    root: &Path,
    folder: &str,
    basis: &str,
    stamp: &str,
    game_closed: &dyn Fn() -> bool,
) -> Result<Undone, ImportError> {
    with_door(root, game_closed, |d| {
        super::undo::undo_latest(d, folder, basis, stamp)
    })
}

/// Only the link tests (Unix symlinks) stop an Undo part-way.
#[cfg(unix)]
pub(crate) fn undo_with(
    root: &Path,
    which: (&str, Option<&str>),
    stamp: &str,
    game_closed: &dyn Fn() -> bool,
    before_file: &mut dyn FnMut(&str),
) -> Result<Undone, ImportError> {
    with_door(root, game_closed, |d| {
        super::undo::real_tries(|tries| super::undo::undo_with(d, which, stamp, before_file, tries))
    })
}

/// Undo of the import in `folder` with each try of a change made by
/// `tries`, and `before_file` called right before each file is changed.
pub(crate) fn undo_trying(
    root: &Path,
    folder: &str,
    stamp: &str,
    before_file: &mut dyn FnMut(&str),
    tries: &mut super::undo::Tries<'_>,
) -> Result<Undone, ImportError> {
    with_door(root, &|| true, |d| {
        super::undo::undo_with(d, (folder, None), stamp, before_file, tries)
    })
}
