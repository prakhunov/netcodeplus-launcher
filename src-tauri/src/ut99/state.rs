//! Where the UT99 tab keeps what it remembers ([`ncp_host::ut99::state`]),
//! and the one lock every UT99 read and write of it takes.
//!
//! The file is the tab's own, next to the launcher's `state.json`, which the
//! UT4 code owns: the UT4 code never reads or writes the tab's file, and the
//! tab never writes `state.json`. It reads `state.json` only while its own
//! file does not exist yet, to take over the `ut99` object earlier builds
//! kept there.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use ncp_host::ut99::state::STATE_FILE;
use ncp_host::Ut99State;
use tauri::AppHandle;

use crate::commands::state_path;

/// Serialises every UT99 read-modify-write of the tab's state file: take the
/// lock, read the file, change it, write it, with no await in between. The
/// lock guards no data, so a panic while it was held left nothing
/// half-updated; the file itself is replaced atomically.
static STATE_LOCK: Mutex<()> = Mutex::new(());

/// Name of the launcher's own state file ([`state_path`]), read only while
/// the tab's file does not exist yet.
const LAUNCHER_STATE_FILE: &str = "state.json";

/// Path of the tab's state file, next to the launcher's.
pub(crate) fn path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(state_path(app)?.with_file_name(STATE_FILE))
}

/// Read the state from the tab's file at `path` (see the module docs).
fn load(path: &Path) -> Result<Ut99State, String> {
    ncp_host::ut99::state::read(path, &path.with_file_name(LAUNCHER_STATE_FILE))
        .map_err(|e| e.to_string())
}

/// The tab's state, read from its file at `path` under [`STATE_LOCK`].
pub(crate) fn read(path: &Path) -> Result<Ut99State, String> {
    let _guard = STATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    load(path)
}

/// Change the tab's state at `path`: lock, read, apply `change`, write, with
/// no await in between. Writes only when `change` succeeds and changed
/// something. Returns what `change` returned and the state after it.
pub(crate) fn try_update<T>(
    path: &Path,
    change: impl FnOnce(&mut Ut99State) -> Result<T, String>,
) -> Result<(T, Ut99State), String> {
    let _guard = STATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut state = load(path)?;
    let before = state.clone();
    let out = change(&mut state)?;
    if state != before {
        ncp_host::ut99::state::write(path, &state).map_err(|e| e.to_string())?;
    }
    Ok((out, state))
}

/// [`try_update`] with a change that can't fail.
pub(crate) fn update(
    path: &Path,
    change: impl FnOnce(&mut Ut99State),
) -> Result<Ut99State, String> {
    try_update(path, |s| {
        change(s);
        Ok(())
    })
    .map(|((), state)| state)
}
