//! The UT99 tab's "Settings backups" box ([`ncp_host::ut99::backup`]).
//!
//! - [`ut99_backups_list`]: every backup of the install, newest first, and
//!   the one the latest settings step took ([`Ut99Backups::step`]). Reads
//!   only, no network, works while the game runs.
//! - [`ut99_backup_now`]: take one, with the install slot held and the game
//!   closed.
//! - [`ut99_backup_restore`]: put one back, under the same rules, after a
//!   new backup when the tab asks for one. One made on another build gets
//!   PG's value for each setting the installed build's settings list has
//!   and its files lack, from the list this session already verified.
//! - [`ut99_backup_dismiss_step`]: forget the latest step the tab showed, so
//!   it offers no Undo until the next one; a newer step stays.
//!
//! The log gets one line per backup and restore: ids and file names, never
//! a value.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{Local, SecondsFormat, Utc};
use ncp_host::ut99::backup::{
    self, Backup, BackupError, Build, Keys, NewSettings, Plan, Reason, Restored,
};
use ncp_host::ut99::boundary::{Door, Ownership, Refused};
use ncp_host::ut99::check::Index;
use ncp_host::ut99::owner;
use ncp_host::ut99::preset::SettingsFile;
use ncp_host::ut99::record::BuildRecord;
use ncp_host::ut99::state::PendingStep;
use ncp_host::ut99::switch::{Operation, Recovery};
use ncp_manifest::Sha256Digest;
#[cfg(test)]
use serde::Deserialize;
use serde::Serialize;
use tauri::AppHandle;

use super::check::session_index;
use super::install::{game_running_at, installed_root, InstallSlot, NOT_INSTALLED};
use super::process::game_running_in;
use super::state;

/// What Back up now says while the game runs.
pub(super) const NOW_GAME_RUNNING: &str = "Close Unreal Tournament first. It saves its settings when it closes, so the backup would miss your latest changes.";

/// What Restore says while the game runs.
pub(super) const RESTORE_GAME_RUNNING: &str =
    "Close Unreal Tournament first. It saves its settings when it closes and would undo the restore.";

/// One backup as the tab lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Ut99Backup {
    /// Its folder's name, sent back with Restore.
    pub id: String,
    /// When it was made, RFC 3339 in UTC.
    pub at: String,
    /// When it was last put back, RFC 3339 in UTC; `None` when never.
    pub restored_at: Option<String>,
    /// What made it.
    pub reason: Reason,
    /// The build it was made on.
    pub build: Build,
    /// It was made on the installed build. One made on another build is put
    /// back too, the tab shows its build.
    pub same_build: bool,
    /// It recorded which settings PG's list had for its build, so a restore
    /// on another build can tell which settings are new there.
    pub keys_recorded: bool,
    /// The settings files it holds.
    pub files: Vec<String>,
}

/// The backups of the install, and the one the latest settings step took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Ut99Backups {
    /// Every complete backup, the most recently made or put back first.
    pub backups: Vec<Ut99Backup>,
    /// The backup the latest import, Restore PG settings or restore took,
    /// while it is listed; `None` otherwise ([`step_of`]).
    pub step: Option<String>,
}

/// What Back up now did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Ut99BackedUp {
    /// The new backup.
    pub id: String,
    /// Older backups deleted to keep the limit.
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
    /// The list afterwards.
    pub list: Ut99Backups,
}

/// What Restore did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Ut99Restored {
    /// The backup taken first; `None` when the tab asked for none.
    pub backup: Option<String>,
    /// The files put back.
    pub restored: Vec<String>,
    /// The files removed: the backup didn't have them.
    pub removed: Vec<String>,
    /// Older backups deleted to keep the limit.
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
    /// The settings already were as the backup holds them: nothing was
    /// taken or written (the tab says "Your settings already are as they
    /// were on {date}.").
    pub already: bool,
    /// The keys of the settings new in the installed build that a backup
    /// of another build lacked and that got PG's value, one per setting.
    pub pg_added: Vec<String>,
    /// Why a backup of another build was put back exactly, with no PG
    /// value for settings new in the installed build; `None` when that
    /// didn't happen.
    pub pg_not_added: Option<NotAdded>,
    /// The list afterwards.
    pub list: Ut99Backups,
}

/// Why settings new in the installed build got no PG value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
#[serde(rename_all = "snake_case")]
pub enum NotAdded {
    /// The session holds no PG settings list for the installed build (Check
    /// for updates reads it, then Restore adds them).
    NoList,
    /// The backup recorded no PG settings for its own build, so which
    /// settings are new can't be told: they keep the game's own defaults.
    NoRecord,
}

/// Why Restore did nothing or stopped part-way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize), serde(deny_unknown_fields))]
pub struct Ut99RestoreRefusal {
    /// The sentence for the tab.
    pub message: String,
    /// The backup taken first, when one was.
    pub backup: Option<String>,
    /// The files already put back.
    pub restored: Vec<String>,
    /// The files not put back.
    pub left: Vec<String>,
}

impl From<String> for Ut99RestoreRefusal {
    fn from(message: String) -> Self {
        Self {
            message,
            backup: None,
            restored: Vec::new(),
            left: Vec::new(),
        }
    }
}

impl From<BackupError> for Ut99RestoreRefusal {
    fn from(e: BackupError) -> Self {
        let message = e.to_string();
        match e {
            BackupError::PartWay(stop) => Self {
                message,
                backup: stop.backup,
                restored: stop.restored,
                left: stop.left,
            },
            BackupError::Io(_) | BackupError::Space { .. } | BackupError::NotABackup => {
                Self::from(message)
            }
        }
    }
}

/// `backup` as the tab lists it, with whether it was made on the installed
/// build.
fn listed(backup: &Backup, installed: &BuildRecord) -> Ut99Backup {
    Ut99Backup {
        id: backup.id.clone(),
        at: backup.meta.at.to_rfc3339_opts(SecondsFormat::Secs, true),
        restored_at: backup
            .meta
            .restored_at
            .map(|r| r.to_rfc3339_opts(SecondsFormat::Secs, true)),
        reason: backup.meta.reason.clone(),
        build: backup.meta.build.clone(),
        same_build: backup.same_build(installed),
        keys_recorded: backup.meta.pg_keys.is_some(),
        files: backup.files().into_iter().map(str::to_string).collect(),
    }
}

/// The latest step's backup `noted` (the UT99 state's, for this install),
/// only while it is in `backups`; never another one.
fn step_of(noted: Option<&str>, backups: &[Ut99Backup]) -> Option<String> {
    let noted = noted?;
    backups.iter().find(|b| b.id == noted).map(|b| b.id.clone())
}

/// The list for the install at `root` with the state file `state_file`.
fn list_at(state_file: &Path, root: &Path) -> Result<Ut99Backups, String> {
    let installed = owner::installed(root).map_err(|e| e.to_string())?;
    let backups: Vec<Ut99Backup> = backup::list(root)
        .map_err(|e| e.to_string())?
        .iter()
        .map(|b| listed(b, &installed))
        .collect();
    let state = state::read(state_file)?;
    let step = step_of(state.settings_step(root), &backups);
    Ok(Ut99Backups { backups, step })
}

/// Tests: for each step recorded as under way, whether the install slot
/// was held then.
#[cfg(test)]
pub(super) static NOTED_WHILE_HELD: std::sync::Mutex<Vec<(std::path::PathBuf, bool)>> =
    std::sync::Mutex::new(Vec::new());

/// A settings step recorded as under way ([`begin_step`]): until it is
/// settled, the tab offers its backup as the one to undo it with, or none
/// when it took none, never an older one.
#[must_use = "a step under way is settled once it is known whether it changed a file"]
#[derive(Debug)]
pub(super) struct StepUnderWay {
    state_file: PathBuf,
    pending: PendingStep,
}

/// Record that a settings step is about to change the settings files
/// `files` (by name) of the install at `root`, with the backup `backup` it
/// took first (`None`: none). Called with the install slot held, right
/// before the first change, after the install was put in order
/// ([`installed_root`]).
///
/// # Errors
///
/// The record couldn't be written: the step must stop with nothing changed.
pub(super) fn begin_step(
    state_file: &Path,
    root: &Path,
    backup: Option<&str>,
    files: &[&str],
) -> Result<StepUnderWay, String> {
    begin(state_file, root, backup, files, false)
}

/// [`begin_step`] for a step that swaps the game folder: the recovery of an
/// interrupted switch settles it ([`settle_left_step`]).
pub(super) fn begin_switch_step(
    state_file: &Path,
    root: &Path,
    backup: Option<&str>,
) -> Result<StepUnderWay, String> {
    let all: Vec<&str> = SettingsFile::ALL.iter().map(|f| f.name()).collect();
    begin(state_file, root, backup, &all, true)
}

fn begin(
    state_file: &Path,
    root: &Path,
    backup: Option<&str>,
    files: &[&str],
    switch: bool,
) -> Result<StepUnderWay, String> {
    #[cfg(test)]
    NOTED_WHILE_HELD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((state_file.to_path_buf(), super::install::slot_held()));
    let files = files.iter().map(|f| (*f).to_string()).collect();
    let (pending, _) = state::try_update(state_file, |s| {
        Ok(s.begin_step(root, backup.map(str::to_string), files, switch))
    })?;
    tracing::info!(backup = ?pending.backup, files = ?pending.files, "settings step under way");
    Ok(StepUnderWay {
        state_file: state_file.to_path_buf(),
        pending,
    })
}

impl StepUnderWay {
    /// Settle the step: `changed` names the settings files it changed
    /// (none: it changed nothing, and the step before it is the latest
    /// again). With any changed it is the latest step.
    ///
    /// # Errors
    ///
    /// The record couldn't be written: the sentence to add to what the
    /// step did ([`unrecorded`]). The step stays recorded as under way, so
    /// no older step is offered.
    pub(super) fn settle(self, changed: &[&str]) -> Result<(), String> {
        if !changed.is_empty() && !self.pending.switch {
            retire_owed(&self.state_file, &self.pending.root, changed);
        }
        self.settle_as(!changed.is_empty())
    }

    /// Settle a step that swaps the game folder: `switched` when the tree
    /// it built is in use.
    ///
    /// # Errors
    ///
    /// As [`StepUnderWay::settle`].
    pub(super) fn settle_switch(self, switched: bool) -> Result<(), String> {
        self.settle_as(switched)
    }

    fn settle_as(self, changed: bool) -> Result<(), String> {
        let backup = self.pending.backup.clone();
        state::update(&self.state_file, |s| {
            s.settle_step(&self.pending, changed);
        })
        .map(drop)
        .map_err(|e| {
            tracing::warn!(error = %e, backup = ?backup, changed, "the settings step couldn't be recorded");
            unrecorded(&e, changed.then_some(backup.as_deref()).flatten())
        })
    }
}

/// The sentence for a settings step whose files changed (with the backup
/// `backup` taken first) but whose record couldn't be saved (`e`).
pub(super) fn unrecorded(e: &str, backup: Option<&str>) -> String {
    let e = e.trim_end_matches('.');
    match backup {
        Some(_) => format!(
            "The launcher couldn't note this change ({e}). The backup taken before it is still in Show backups."
        ),
        None => format!("The launcher couldn't note this change ({e})."),
    }
}

/// Note in the UT99 state that a settings step that is already over ran
/// on the install at `root`, with the backup `backup` it took (`None`:
/// none). Only for a step not yet recorded before its first change
/// ([`begin_step`]).
pub(super) fn note_step(
    state_file: &Path,
    root: &Path,
    backup: Option<String>,
) -> Result<(), String> {
    #[cfg(test)]
    NOTED_WHILE_HELD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((state_file.to_path_buf(), super::install::slot_held()));
    state::update(state_file, |s| s.set_settings_step(root, backup)).map(drop)
}

/// Tests: each call of [`retire_owed`], by state file, with its files.
#[cfg(test)]
pub(super) static RETIRED: std::sync::Mutex<Vec<(PathBuf, Vec<String>)>> =
    std::sync::Mutex::new(Vec::new());

/// PG's values still owed to the settings files `files` of the install at
/// `root` are dropped: a step put them as it wanted them.
fn retire_owed(state_file: &Path, root: &Path, files: &[&str]) {
    #[cfg(test)]
    RETIRED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((
            state_file.to_path_buf(),
            files.iter().map(|f| (*f).to_string()).collect(),
        ));
    tracing::debug!(state = %state_file.display(), root = %root.display(), files = ?files, "owed settings retired");
}

/// Settle a settings step left under way on the install at `root` by a
/// launcher that stopped, once the install was put in order (`recovery`,
/// with the slot held): one that swaps the game folder by which tree is in
/// use now, when that is known; any other as having changed every file it
/// may have changed. Never fails: what stops it is only logged, and the
/// step then stays under way.
pub(super) fn settle_left_step(state_file: &Path, root: &Path, recovery: Recovery) {
    let Some(pending) = state::read(state_file)
        .ok()
        .and_then(|s| s.step_under_way(root).cloned())
    else {
        return;
    };
    let changed = match (pending.switch, recovery) {
        (true, Recovery::Finished(Operation::Switch)) => true,
        (true, Recovery::RolledBack(Operation::Switch)) => false,
        (true, _) => return,
        (false, _) => {
            let files: Vec<&str> = pending.files.iter().map(String::as_str).collect();
            retire_owed(state_file, root, &files);
            true
        }
    };
    tracing::info!(backup = ?pending.backup, changed, "a settings step left under way is settled");
    if let Err(e) = state::update(state_file, |s| {
        s.settle_step(&pending, changed);
    }) {
        tracing::warn!(error = %e, "a settings step left under way couldn't be settled");
    }
}

/// The install root the state file names, for the commands that only read.
fn recorded_root(state_file: &Path) -> Result<std::path::PathBuf, String> {
    Ok(state::read(state_file)?.install_path.ok_or(NOT_INSTALLED)?)
}

/// The setting names of PG's list recorded for the build the state file
/// names as installed, for a backup to record ([`Plan::keys`]); `None` when
/// none was recorded. No network.
pub(super) fn session_keys(state_file: &Path) -> Option<Keys> {
    let tag = state::read(state_file).ok()?.installed_build?.tag;
    state::recorded_keys(state_file, &tag)
}

/// Every backup of the install, newest first, and the latest step's.
#[tauri::command]
pub fn ut99_backups_list(app: AppHandle) -> Result<Ut99Backups, String> {
    let state_file = state::path(&app)?;
    list_at(&state_file, &recorded_root(&state_file)?)
}

/// Forget the latest settings step the tab showed, the one that took the
/// backup `id`: nothing is offered to undo until the next one. When the
/// record names another step by now, nothing changes and the list shows
/// that one. Every backup stays.
#[tauri::command]
pub fn ut99_backup_dismiss_step(app: AppHandle, id: String) -> Result<Ut99Backups, String> {
    let state_file = state::path(&app)?;
    let root = recorded_root(&state_file)?;
    dismiss_at(&state_file, &root, &id)
}

/// [`ut99_backup_dismiss_step`] for the install at `root`.
fn dismiss_at(state_file: &Path, root: &Path, id: &str) -> Result<Ut99Backups, String> {
    state::update(state_file, |s| {
        s.forget_step(root, id);
    })?;
    list_at(state_file, root)
}

/// Claim the install slot, then make sure the game is closed.
fn claim(game_running: impl FnOnce() -> bool, running: &str) -> Result<InstallSlot, String> {
    let slot = InstallSlot::claim()?;
    if game_running() {
        return Err(running.into());
    }
    Ok(slot)
}

/// The sentence for a boundary that refused.
fn refused(e: &Refused, running: &str) -> String {
    match e {
        Refused::GameRunning => running.to_string(),
        Refused::NotOurs(e) => e.to_string(),
    }
}

/// Take a backup of the settings files now.
#[tauri::command]
pub async fn ut99_backup_now(app: AppHandle) -> Result<Ut99BackedUp, String> {
    let state_file = state::path(&app)?;
    let slot = claim(|| game_running_at(&state_file), NOW_GAME_RUNNING)?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let file = state_file.clone();
    let held = slot.share();
    let taken = tauri::async_runtime::spawn_blocking(move || {
        let (root, record) = installed_root(&file)?;
        let keys = state::recorded_keys(&file, &record.tag);
        let door = Door::new(&root, &held, &game_running_in, Ownership::Installed);
        let limit = || state::backups_limit(&file);
        let plan = Plan::new(Utc::now(), &stamp, &limit, keys.as_ref());
        let taken = door
            .enter(|inside| backup::capture(inside, Reason::Manual, &plan, &[]))
            .map_err(|e| refused(&e, NOW_GAME_RUNNING))?
            .map_err(|e| e.to_string())?;
        tracing::info!(backup = %taken.id, pruned = ?taken.pruned, "settings backed up");
        Ok::<_, String>((root, taken))
    })
    .await
    .map_err(|e| format!("the backup failed to run: {e}"))?;
    drop(slot);
    let (root, taken) = taken?;
    Ok(Ut99BackedUp {
        id: taken.id,
        pruned: taken.pruned,
        notes: taken.notes,
        list: list_at(&state_file, &root)?,
    })
}

/// Put the backup `id` back, after a new backup when `backup`.
#[tauri::command]
pub async fn ut99_backup_restore(
    app: AppHandle,
    id: String,
    backup: bool,
) -> Result<Ut99Restored, Ut99RestoreRefusal> {
    let state_file = state::path(&app)?;
    restore_claimed(state_file, id, backup, session_index).await
}

/// PG's settings list this session holds for a build tag, with its digest.
type ListFor = fn(&str) -> Option<(Sha256Digest, Arc<Index>)>;

/// [`ut99_backup_restore`] with the state file `state_file` and the
/// session's settings list for a build from `index_for` (no download). The
/// install slot is held until the step is noted: no later settings step can
/// run before this one is recorded.
async fn restore_claimed(
    state_file: std::path::PathBuf,
    id: String,
    backup: bool,
    index_for: ListFor,
) -> Result<Ut99Restored, Ut99RestoreRefusal> {
    let slot = claim(|| game_running_at(&state_file), RESTORE_GAME_RUNNING)?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let file = state_file.clone();
    let held = slot.share();
    let done = tauri::async_runtime::spawn_blocking(move || {
        let (root, record) = installed_root(&file)?;
        let pg = index_for(&record.tag).map(|(_, index)| index);
        let door = Door::new(&root, &held, &game_running_in, Ownership::Installed);
        let limit = || state::backups_limit(&file);
        let keys = state::recorded_keys(&file, &record.tag);
        let plan = Plan::new(Utc::now(), &stamp, &limit, keys.as_ref());
        let done = door
            .enter(|inside| {
                backup::restore_onto(
                    inside,
                    &id,
                    plan.now,
                    &limit,
                    backup.then_some(&plan),
                    pg.as_deref(),
                )
            })
            .map_err(|e| Ut99RestoreRefusal::from(refused(&e, RESTORE_GAME_RUNNING)))?;
        Ok::<_, Ut99RestoreRefusal>((root, id, done))
    })
    .await
    .map_err(|e| Ut99RestoreRefusal::from(format!("the restore failed to run: {e}")))?;
    let (root, id, done) = done?;
    let answer = finish_restore(&state_file, &root, &id, done);
    drop(slot);
    answer
}

/// Note the step and answer the tab: a restore that put anything back, all
/// of it or part, is the latest step.
fn finish_restore(
    state_file: &Path,
    root: &Path,
    id: &str,
    done: Result<Restored, BackupError>,
) -> Result<Ut99Restored, Ut99RestoreRefusal> {
    match done {
        Ok(done) => {
            let (pg_added, pg_not_added) = match done.new_settings {
                NewSettings::SameBuild => (Vec::new(), None),
                NewSettings::Added(keys) => (keys, None),
                NewSettings::NoList => (Vec::new(), Some(NotAdded::NoList)),
                NewSettings::NoRecord => (Vec::new(), Some(NotAdded::NoRecord)),
            };
            tracing::info!(
                from = %id,
                backup = ?done.backup,
                restored = ?done.restored,
                removed = ?done.removed,
                pruned = ?done.pruned,
                already = done.already,
                pg_added = pg_added.len(),
                pg_not_added = ?pg_not_added,
                "settings backup restored"
            );
            // Already as in the backup: nothing changed, the step stays.
            if !done.already {
                note_step(state_file, root, done.backup.clone())?;
            }
            Ok(Ut99Restored {
                backup: done.backup,
                restored: done.restored,
                removed: done.removed,
                pruned: done.pruned,
                notes: done.notes,
                already: done.already,
                pg_added,
                pg_not_added,
                list: list_at(state_file, root)?,
            })
        }
        Err(e) => {
            tracing::warn!(from = %id, error = %e, "settings backup restore refused or stopped");
            if let BackupError::PartWay(stop) = &e {
                if !stop.restored.is_empty() {
                    note_step(state_file, root, stop.backup.clone())?;
                }
            }
            Err(e.into())
        }
    }
}

#[cfg(test)]
mod tests;
