//! The UT99 tab's "Settings from another UT99" card
//! ([`ncp_host::ut99::import`]).
//!
//! - [`ut99_import_scan`]: read another UT99 folder the player picked and
//!   show what would come over. Reads only, so it needs no install slot;
//!   the install must be the launcher's, the game closed, and the settings
//!   index of the installed build known (downloaded once per session).
//! - [`ut99_import_apply`]: write exactly the rows the player saw, with the
//!   install slot held, the game checked closed before the checks, right
//!   before the first write and right before the first settings file. The
//!   import Undo is for is named in the game folder itself
//!   ([`ncp_host::ut99::import::latest`]) before the first settings file is
//!   written, so the status finds it after a failure, a crash or a lost
//!   state file, and it goes with its game folder through a switch.
//! - [`ut99_import_undo`]: put the files back from that snapshot, under the
//!   same rules, only when the latest import and its files are still what
//!   the player was asked about. Needs no network.
//!
//! The log gets one line per list, import and undo: counts, file names and
//! folders, never a value (binds hold chat lines).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{Local, Utc};
use ncp_host::ut99::boundary::{Door, GameProbe, Ownership, SlotHeld};
use ncp_host::ut99::check::{Client, Index};
use ncp_host::ut99::import::apply::{self, Applied, ChoiceView, Pick, Request};
use ncp_host::ut99::import::plan::{self, Context, Plan, Preview, Reserved, Target};
use ncp_host::ut99::import::undo::{self, Undone};
use ncp_host::ut99::import::{export, latest, read, unpack, ImportError, State, SNAPSHOTS};
use ncp_host::ut99::owner;
use ncp_host::ut99::switch::game_dir;
use ncp_manifest::Sha256Digest;
use serde::Serialize;
use tauri::AppHandle;

use super::install::{
    current_status, game_running_at, installed_root, InstallSlot, Ut99Status, NOT_INSTALLED,
};
use super::process::game_running_in;
use super::{check, content, state};

/// What the tab says when the settings index can't be had.
const OFFLINE: &str = "Bringing settings over needs PG's settings list for your game version. Connect to the internet and try again.";

/// What the tab says when the manifest names no settings index.
const NOT_PUBLISHED: &str =
    "PG's settings list for your game version isn't out yet, so settings can't be brought over.";

/// Added to the error of an import that stopped once it may have changed a
/// settings file. The host's error names the files already written.
const PART_WAY: &str = "To put your settings files back as they were, click Undo the import.";

/// What kind of refusal Import's error is, for the tab to act on without
/// reading the sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ut99ImportRefusalKind {
    /// The list changed since it was shown: it has to be read again.
    Changed,
    /// The only rows sent have a question with no answer.
    Unanswered,
    /// Anything else; the sentence says what.
    Other,
}

/// Why Import did nothing or stopped: the sentence the tab shows and its
/// kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ut99ImportRefusal {
    /// What kind of refusal.
    pub kind: Ut99ImportRefusalKind,
    /// The sentence for the tab.
    pub message: String,
}

impl From<String> for Ut99ImportRefusal {
    fn from(message: String) -> Self {
        Self {
            kind: Ut99ImportRefusalKind::Other,
            message,
        }
    }
}

impl From<ImportError> for Ut99ImportRefusal {
    fn from(e: ImportError) -> Self {
        let kind = match e {
            ImportError::Changed => Ut99ImportRefusalKind::Changed,
            ImportError::Unanswered => Ut99ImportRefusalKind::Unanswered,
            _ => Ut99ImportRefusalKind::Other,
        };
        Self {
            kind,
            message: e.to_string(),
        }
    }
}

/// A list the card showed: what Import, Open the folder and closing it act
/// on, by its id.
#[derive(Debug, Clone)]
struct Shown {
    /// Its id, sent back by the card.
    id: u64,
    /// The folder it was read from.
    picked: PathBuf,
    /// The export file unpacked for it, by its id; `None` for a folder.
    unpacked: Option<u64>,
    /// The settings list of the build it was made with.
    index: Sha256Digest,
    /// The list, with the packs it copies.
    plan: Plan,
}

/// The lists the card asked for: the one it shows, and the export files
/// unpacked for one. Ids count up; a list read later replaces an earlier
/// one, never the other way round.
#[derive(Debug, Default)]
struct Lists {
    /// The last id given out.
    last: u64,
    /// Export files unpacked and not removed yet, by id.
    unpacked: Vec<(u64, PathBuf)>,
    /// The list the card shows.
    shown: Option<Shown>,
}

impl Lists {
    const fn new() -> Self {
        Self {
            last: 0,
            unpacked: Vec::new(),
            shown: None,
        }
    }

    /// A new id, for a list being read or a file unpacked.
    fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// Note the export file unpacked into `folder`; returns its id.
    fn add_unpacked(&mut self, folder: PathBuf) -> u64 {
        let id = self.next();
        self.unpacked.push((id, folder));
        id
    }

    /// The folder of the unpacked export file `id`, while it is there.
    fn unpacked_folder(&self, id: u64) -> Option<PathBuf> {
        self.unpacked
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, f)| f.clone())
    }

    /// Take the unpacked export file `id` out, unless the list shown was
    /// read from it; returns its folder, to remove.
    fn retire(&mut self, id: u64) -> Option<PathBuf> {
        if self.shown.as_ref().and_then(|s| s.unpacked) == Some(id) {
            return None;
        }
        let at = self.unpacked.iter().position(|(i, _)| *i == id)?;
        Some(self.unpacked.remove(at).1)
    }

    /// The list `shown` was read: it is shown when no later list is and the
    /// export file it was read from is still there. Returns whether it is,
    /// and the folders to remove: the export file of the list it replaces,
    /// or its own when it isn't shown.
    fn accept(&mut self, shown: Shown) -> (bool, Vec<PathBuf>) {
        let later = self.shown.as_ref().is_some_and(|s| s.id > shown.id);
        let gone = shown
            .unpacked
            .is_some_and(|u| self.unpacked_folder(u).is_none());
        if later || gone {
            return (
                false,
                shown
                    .unpacked
                    .and_then(|u| self.retire(u))
                    .into_iter()
                    .collect(),
            );
        }
        let before = self.shown.replace(shown).and_then(|s| s.unpacked);
        (
            true,
            before.and_then(|u| self.retire(u)).into_iter().collect(),
        )
    }

    /// The list or the unpacked export file `id` was closed: the list is no
    /// longer shown, and its export file, or that file, is removed. Returns
    /// the folders to remove.
    fn close(&mut self, id: u64) -> Vec<PathBuf> {
        if self.shown.as_ref().is_some_and(|s| s.id == id) {
            let unpacked = self.shown.take().and_then(|s| s.unpacked);
            return unpacked.and_then(|u| self.retire(u)).into_iter().collect();
        }
        self.retire(id).into_iter().collect()
    }

    /// The list `id`, while the card shows it.
    fn shown(&self, id: u64) -> Option<Shown> {
        self.shown.as_ref().filter(|s| s.id == id).cloned()
    }
}

/// The card's lists ([`Lists`]).
static LISTS: Mutex<Lists> = Mutex::new(Lists::new());

fn lists() -> std::sync::MutexGuard<'static, Lists> {
    LISTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the card says when it acts on a list it no longer shows.
const NOT_SHOWN: &str = "That list was closed. Choose the folder or file again.";

/// The import Undo can take back now, as the card shows it. Only what is
/// true while it can be undone: nothing that reports a past click (how many
/// settings it wrote, that it was undone) comes back from its record.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99LastImport {
    /// Its snapshot folder, sent back with Undo.
    pub folder: String,
    /// The files and the import as they were when this was made, sent back
    /// with Undo: it refuses when they differ by then.
    pub basis: String,
    /// The folder the settings came from.
    pub source: String,
    /// When, as RFC 3339 in UTC.
    pub at: String,
    /// It stopped part-way; Undo puts the files back.
    pub unfinished: bool,
    /// A file it wrote changed since (the game saves its settings when it
    /// closes).
    pub changed_since: bool,
}

/// What Import did.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99ImportDone {
    /// The tab's status afterwards.
    pub status: Ut99Status,
    /// How many settings it wrote.
    pub settings: usize,
    /// Sentences about what an answer did and what was left out.
    pub lines: Vec<String>,
}

/// What Undo did.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99ImportUndone {
    /// The tab's status afterwards.
    pub status: Ut99Status,
    /// The dated copies of the files it replaced.
    pub backups: Vec<String>,
}

/// The latest import into the install at `root`, read from its game folder,
/// when Undo can take it back now; `None` when there is none, it was undone,
/// or the build in use is another one.
pub(super) fn last_import(root: &Path) -> Option<Ut99LastImport> {
    let shown = undo::latest(root).filter(|shown| shown.can_undo)?;
    Some(Ut99LastImport {
        source: shown.record.source.clone(),
        at: shown.record.at.to_rfc3339(),
        unfinished: shown.record.state == State::Writing,
        changed_since: shown.changed_since,
        folder: shown.folder,
        basis: shown.basis,
    })
}

/// The installed root and build tag, proved the launcher's. Reads only.
fn installed_tree(state_file: &Path) -> Result<(PathBuf, String), String> {
    let ut99 = state::read(state_file)?;
    let root = ut99.install_path.ok_or(NOT_INSTALLED)?;
    let tag = ut99.installed_build.ok_or(NOT_INSTALLED)?.tag;
    owner::installed(&root).map_err(|e| e.to_string())?;
    Ok((root, tag))
}

/// The names a copied pack may not take, from the content index verified
/// for the game in `game`; `None` before one is.
fn reserved_for(game: &Path) -> Option<Reserved> {
    content::with_index(game, |index| {
        index.map(|i| Reserved::new(i.files.iter().map(|f| f.path.as_str())))
    })
}

/// The index of `found` with its digest, or the sentence for the tab.
fn index_or_refusal(
    found: Result<Option<(Sha256Digest, Arc<Index>)>, String>,
) -> Result<(Sha256Digest, Arc<Index>), String> {
    match found {
        Ok(Some(found)) => Ok(found),
        Ok(None) => Err(NOT_PUBLISHED.into()),
        // The list changed under the download: say so, the connection is fine.
        Err(e) if e == super::check::OVERTAKEN => Err(e),
        Err(e) => {
            tracing::warn!(error = %e, "settings import: no settings index");
            Err(OFFLINE.into())
        }
    }
}

/// Claim the install slot, then make sure the game is closed.
fn claim(game_running: impl FnOnce() -> bool) -> Result<InstallSlot, String> {
    let slot = InstallSlot::claim()?;
    if game_running() {
        return Err(ImportError::GameRunning.to_string());
    }
    Ok(slot)
}

/// The list for the other folder `picked` and the install at `root`.
fn scan_held(
    root: &Path,
    picked: &Path,
    index: &Index,
    reserved: Option<&Reserved>,
    game_running: impl FnOnce() -> bool,
) -> Result<Plan, String> {
    if game_running() {
        return Err(ImportError::GameRunning.to_string());
    }
    owner::installed(root).map_err(|e| e.to_string())?;
    let old = read::read_folder(picked, root).map_err(|e| ImportError::Folder(e).to_string())?;
    let target = Target::load(&game_dir(root))?;
    let plan = plan::build(&old, &target, &Context { index, reserved });
    let p = &plan.preview;
    tracing::info!(
        source = %picked.display(),
        files = p.found.len(),
        unread = p.unread.len(),
        groups = %group_counts(p.groups.iter().map(|g| (g.label, g.rows.len()))),
        kept = p.kept.len(),
        packs = plan.packs.len(),
        "settings import: list made"
    );
    Ok(plan)
}

/// `label=count` pairs for the log.
fn group_counts<'a>(groups: impl Iterator<Item = (&'a str, usize)>) -> String {
    groups
        .map(|(label, n)| format!("{label}={n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A list as the card gets it: its id, sent back by every action on it.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99ImportList {
    /// The list's id.
    pub id: u64,
    /// What it shows.
    pub preview: Preview,
}

/// Remove the unpacked export files `folders`.
fn remove_unpacked(base: &Path, folders: Vec<PathBuf>) {
    for folder in folders {
        if let Err(e) = unpack::discard(base, &folder) {
            tracing::warn!(error = %e, folder = %folder.display(), "settings import: unpacked export not removed");
        }
    }
}

/// Read the other UT99 folder at `path`, or the export file the card
/// unpacked as `unpacked`, and show what would come over. Writes nothing.
/// The list replaces the one shown unless a list asked for later is shown
/// already; the export file of the list it replaces is removed, and so is
/// its own when it isn't shown or can't be read.
#[tauri::command]
pub async fn ut99_import_scan(
    app: AppHandle,
    path: String,
    unpacked: Option<u64>,
) -> Result<Ut99ImportList, String> {
    let base = unpack_base(&app)?;
    let id = lists().next();
    let made = scan_list(&app, id, path, unpacked).await;
    let (shown, gone) = match made {
        Ok(shown) => {
            let preview = shown.plan.preview.clone();
            let (_, gone) = lists().accept(shown);
            (Ok(Ut99ImportList { id, preview }), gone)
        }
        Err(e) => (
            Err(e),
            unpacked
                .and_then(|u| lists().retire(u))
                .into_iter()
                .collect(),
        ),
    };
    remove_unpacked(&base, gone);
    shown
}

/// The list `id` for `path` or the unpacked export file `unpacked`.
async fn scan_list(
    app: &AppHandle,
    id: u64,
    path: String,
    unpacked: Option<u64>,
) -> Result<Shown, String> {
    let picked = match unpacked {
        Some(u) => lists().unpacked_folder(u).ok_or(NOT_SHOWN)?,
        None => PathBuf::from(path),
    };
    let state_file = state::path(app)?;
    let (root, tag) = installed_tree(&state_file)?;
    if game_running_in(&root) {
        return Err(ImportError::GameRunning.to_string());
    }
    let found = match check::session_index(&tag) {
        Some(found) => Ok(Some(found)),
        None => check::index_for_build(app, &tag).await,
    };
    let (digest, index) = index_or_refusal(found)?;
    let reserved = reserved_for(&game_dir(&root));
    let from = picked.clone();
    let plan = tauri::async_runtime::spawn_blocking(move || {
        let open = || game_running_in(&root);
        scan_held(&root, &from, &index, reserved.as_ref(), open)
    })
    .await
    .map_err(|e| format!("the settings list failed to run: {e}"))??;
    Ok(Shown {
        id,
        picked,
        unpacked,
        index: digest,
        plan,
    })
}

/// Import the list `shown` with the slot held: prove and put the install in
/// order, take this session's index for its build, which must still be the
/// one the list was made with (asked again inside the import, before
/// anything is written, before the packs and before the settings files), and
/// write through `write` (the host's import, given so a test can fail one
/// of its writes). `digest` and `picks` are what the card sent.
fn apply_held(
    state_file: &Path,
    shown: &Shown,
    (digest, picks): (&str, &[Pick]),
    index_for: impl Fn(&str) -> Option<(Sha256Digest, Arc<Index>)>,
    reserved_for: impl FnOnce(&Path) -> Option<Reserved>,
    write: impl FnOnce(&Path, Request<'_>, &Context<'_>) -> Result<Applied, ImportError>,
) -> Result<Applied, Ut99ImportRefusal> {
    let (root, record) = installed_root(state_file)?;
    let (now, index) = index_for(&record.tag).ok_or(ImportError::Changed)?;
    if now != shown.index {
        return Err(ImportError::Changed.into());
    }
    let accepted = || index_for(&record.tag).is_some_and(|(d, _)| d == shown.index);
    let game = game_dir(&root);
    let reserved = reserved_for(&game);
    let before = latest::folder(&game);
    let applied = write(
        &root,
        Request {
            picked: &shown.picked,
            digest,
            picks,
            packs: &shown.plan.packs,
            accepted: &accepted,
        },
        &Context {
            index: &index,
            reserved: reserved.as_ref(),
        },
    )
    .map_err(|e| {
        // The import is named the latest right before its first settings
        // file is written: a new name means files may have changed.
        match latest::folder(&game).filter(|now| Some(now) != before.as_ref()) {
            Some(folder) => {
                tracing::warn!(
                    error = %e,
                    snapshot = %game.join(SNAPSHOTS).join(&folder).display(),
                    "settings import: stopped while writing the settings files, Undo is offered"
                );
                Ut99ImportRefusal::from(format!(
                    "{}. {PART_WAY}",
                    e.to_string().trim_end_matches('.')
                ))
            }
            None => {
                tracing::warn!(error = %e, "settings import: no settings file changed");
                Ut99ImportRefusal::from(e)
            }
        }
    })?;
    tracing::info!(
        source = %applied.record.source,
        settings = applied.record.settings,
        groups = %group_counts(applied.groups.iter().map(|(g, rows, _)| (g.label(), *rows))),
        files = ?applied.record.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
        packs = ?applied.record.packs,
        snapshot = %game.join(SNAPSHOTS).join(&applied.folder).display(),
        "settings import: done"
    );
    Ok(applied)
}

/// Write the rows `rows` the player saw in the list `list`, whose files had
/// the digest `digest`. Refused when the card doesn't show that list any
/// more or anything changed since.
#[tauri::command]
pub async fn ut99_import_apply(
    app: AppHandle,
    list: u64,
    digest: String,
    rows: Vec<Pick>,
) -> Result<Ut99ImportDone, Ut99ImportRefusal> {
    let shown = lists().shown(list).ok_or(ImportError::Changed)?;
    let state_file = state::path(&app)?;
    let slot = claim(|| game_running_at(&state_file))?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let file = state_file.clone();
    let held = slot.share();
    let applied = tauri::async_runtime::spawn_blocking(move || {
        apply_held(
            &file,
            &shown,
            (&digest, &rows),
            check::session_index,
            reserved_for,
            |root, request, ctx| {
                let door = Door::new(root, &held, &game_running_in, Ownership::Installed);
                apply::apply(&door, request, ctx, &stamp, Utc::now())
            },
        )
    })
    .await
    .map_err(|e| Ut99ImportRefusal::from(format!("the import failed to run: {e}")))?;
    // Released first: the status reports a held slot as "busy".
    drop(slot);
    let applied = applied?;
    Ok(Ut99ImportDone {
        status: current_status(&state_file, None)?,
        settings: applied.record.settings,
        lines: applied.lines,
    })
}

/// What the ticked rows `rows` with their answers would write in the list
/// `list` ([`apply::choose`], the rule Import follows): the rows, what each
/// writes, the packs copied with it, and how many settings in all. Reads
/// nothing; refused when the card doesn't show that list any more or a row
/// differs from it.
#[tauri::command]
pub fn ut99_import_choose(list: u64, rows: Vec<Pick>) -> Result<ChoiceView, Ut99ImportRefusal> {
    let shown = lists().shown(list).ok_or(ImportError::Changed)?;
    Ok(apply::choose(&shown.plan.preview, &rows)?.view())
}

/// Undo with the slot held: the latest import, when it is still `folder`
/// and its files are as `basis` says.
fn undo_held(
    state_file: &Path,
    folder: &str,
    basis: &str,
    (slot, probe): (&dyn SlotHeld, &dyn GameProbe),
    stamp: &str,
) -> Result<Undone, String> {
    let (root, _) = installed_root(state_file)?;
    let door = Door::new(&root, slot, probe, Ownership::Installed);
    let undone = undo::undo_latest(&door, folder, basis, stamp).map_err(|e| {
        tracing::warn!(error = %e, "settings import undo: refused or stopped");
        e.to_string()
    })?;
    tracing::info!(
        restored = ?undone.restored,
        backups = ?undone.backups,
        snapshot = %game_dir(&root).join(SNAPSHOTS).join(folder).display(),
        "settings import undone"
    );
    Ok(undone)
}

/// Put the settings files back as they were before the latest import,
/// keeping the files it replaces as dated copies. `folder` and `basis` are
/// those of the status the player was asked from; anything changed since
/// refuses.
#[tauri::command]
pub async fn ut99_import_undo(
    app: AppHandle,
    folder: String,
    basis: String,
) -> Result<Ut99ImportUndone, String> {
    let state_file = state::path(&app)?;
    let slot = claim(|| game_running_at(&state_file))?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let file = state_file.clone();
    let held = slot.share();
    let undone = tauri::async_runtime::spawn_blocking(move || {
        undo_held(&file, &folder, &basis, (&held, &game_running_in), &stamp)
    })
    .await
    .map_err(|e| format!("the undo failed to run: {e}"))?;
    drop(slot);
    let undone = undone?;
    Ok(Ut99ImportUndone {
        status: current_status(&state_file, None)?,
        backups: undone.backups,
    })
}

/// Open the folder the list `list` was read from in the file manager (where
/// the player's demos and screenshots stay), while the card shows that
/// list.
#[tauri::command]
pub fn ut99_import_open_source(app: AppHandle, list: u64) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let path = lists()
        .shown(list)
        .map(|s| s.picked)
        .filter(|p| p.is_dir())
        .ok_or("That folder isn't there to open.")?;
    app.opener()
        .open_path(path.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| e.to_string())
}

/// What the tab says when Export settings is clicked while the game runs:
/// the game keeps its settings in memory and saves them when it closes.
const EXPORT_GAME_RUNNING: &str = "Close Unreal Tournament first. It saves your settings when it closes, so the file would miss your latest changes.";

/// What the tab says when the export can't check the settings: the
/// settings list of the installed build isn't in this session and can't be
/// downloaded.
const EXPORT_NO_LIST: &str = "Export settings checks your settings against PG's settings list first. Connect to the internet, click Check for updates, then click Export settings again.";

/// What the tab says when the manifest names no settings list for the
/// installed build.
const EXPORT_NOT_PUBLISHED: &str = "PG's settings list for your game version isn't out yet, so your settings can't be checked or exported.";

/// The launcher's own folder for unpacked export files, in its cache
/// folder: never the game folder, never beside the file.
fn unpack_base(app: &AppHandle) -> Result<PathBuf, String> {
    use tauri::Manager;
    app.path()
        .app_cache_dir()
        .map(|dir| dir.join("ut99-import-unpacked"))
        .map_err(|e| e.to_string())
}

/// Remove the unpacked export files a run before this one left behind.
/// Only folders carrying the launcher's mark are removed.
pub(crate) fn sweep_unpacked(app: &AppHandle) {
    match unpack_base(app).and_then(|base| unpack::sweep(&base).map_err(|e| e.to_string())) {
        Ok(0) => {}
        Ok(n) => tracing::info!(
            folders = n,
            "settings import: leftover unpacked exports removed"
        ),
        Err(e) => {
            tracing::warn!(error = %e, "settings import: leftover unpacked exports not removed")
        }
    }
}

/// What Export settings wrote.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99Exported {
    /// The file's name.
    pub name: String,
    /// How many crosshair and hit sound packs went in.
    pub packs: usize,
    /// Packs the settings name that were left out because they are larger
    /// than the import copies, by their paths in the game folder.
    pub left_out: Vec<String>,
    /// How many key binds or aliases were left out because their value may
    /// carry a password.
    pub binds: usize,
}

/// Make sure this session holds the settings list of the build installed
/// at `state_file` (downloaded when it doesn't), or the sentence why the
/// export can't check the settings.
async fn export_list(app: &AppHandle, state_file: &Path) -> Result<(), String> {
    let (_, tag) = installed_tree(state_file)?;
    if check::session_index(&tag).is_some() {
        return Ok(());
    }
    match check::index_for_build(app, &tag).await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(EXPORT_NOT_PUBLISHED.into()),
        Err(e) if e == super::check::OVERTAKEN => Err(e),
        Err(e) => {
            tracing::warn!(error = %e, "settings export: no settings list");
            Err(EXPORT_NO_LIST.into())
        }
    }
}

/// The installed root, proved the launcher's and with the game closed, and
/// the session's settings list for its build (`index_for`), or why the
/// export can't go on.
fn export_ready_at(
    state_file: &Path,
    index_for: impl FnOnce(&str) -> Option<(Sha256Digest, Arc<Index>)>,
    game_running: impl FnOnce(&Path) -> bool,
) -> Result<(PathBuf, Arc<Index>), String> {
    let (root, tag) = installed_tree(state_file)?;
    if game_running(&root) {
        return Err(EXPORT_GAME_RUNNING.into());
    }
    let (_, index) = index_for(&tag).ok_or(EXPORT_NO_LIST)?;
    Ok((root, index))
}

/// Export with the slot held: the install proved the launcher's and the
/// game closed, then the host's export, which checks the settings it reads
/// against the session's settings list for the build (`index_for`) before
/// it writes anything.
fn export_held(
    state_file: &Path,
    dest: &Path,
    index_for: impl FnOnce(&str) -> Option<(Sha256Digest, Arc<Index>)>,
    game_running: impl FnOnce(&Path) -> bool,
) -> Result<export::Exported, String> {
    let (root, index) = export_ready_at(state_file, index_for, game_running)?;
    let gate = export::Gate {
        checked: &index.checked,
        client: Client::this_system(),
    };
    export::export(&root, dest, env!("CARGO_PKG_VERSION"), Utc::now(), gate)
        .map_err(|e| e.to_string())
}

/// Whether Export settings can go on: the settings as they are now pass PG's
/// settings check. Asked when the button is clicked, before the save
/// dialog; reads only. The export checks again on the files it writes.
#[tauri::command]
pub async fn ut99_settings_export_ready(app: AppHandle) -> Result<(), String> {
    let state_file = state::path(&app)?;
    export_list(&app, &state_file).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let (root, index) = export_ready_at(&state_file, check::session_index, game_running_in)?;
        export::ready(
            &root,
            export::Gate {
                checked: &index.checked,
                client: Client::this_system(),
            },
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("the check failed to run: {e}"))?
}

/// Save this install's settings files (saved passwords left out) and the
/// crosshair and hit sound packs they name into the .zip file `path`, which
/// the save dialog chose (it asked before replacing a file there). Reads
/// the game folder only.
#[tauri::command]
pub async fn ut99_settings_export(app: AppHandle, path: String) -> Result<Ut99Exported, String> {
    let state_file = state::path(&app)?;
    export_list(&app, &state_file).await?;
    let slot = InstallSlot::claim()?;
    if game_running_at(&state_file) {
        return Err(EXPORT_GAME_RUNNING.into());
    }
    let dest = PathBuf::from(path);
    let file = state_file.clone();
    let to = dest.clone();
    let done = tauri::async_runtime::spawn_blocking(move || {
        export_held(&file, &to, check::session_index, game_running_in)
    })
    .await
    .map_err(|e| format!("the export failed to run: {e}"))?;
    drop(slot);
    let done =
        done.inspect_err(|e| tracing::warn!(error = %e, "settings export: refused or failed"))?;
    let packs = done
        .files
        .iter()
        .filter(|f| f.starts_with("Textures/") || f.starts_with("Sounds/"))
        .count();
    tracing::info!(
        file = %dest.display(),
        files = ?done.files,
        secrets_left_out = done.secrets,
        "settings export: done"
    );
    Ok(Ut99Exported {
        name: dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        packs,
        left_out: done.left_out,
        binds: done.binds,
    })
}

/// An export file unpacked for the import list.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99Unpacked {
    /// Its id: sent with the scan of it, and with Close for it.
    pub id: u64,
    /// The export file's name, as the list shows it.
    pub name: String,
}

/// Check the export file `path` and unpack it into a fresh folder of the
/// launcher's own. The tab then reads that folder with [`ut99_import_scan`]
/// (by the id returned) and imports from it as from a picked folder; the
/// folder goes when its list is closed or replaced, or when the tab drops
/// it unread. Nothing from the file is run or loaded by the launcher.
#[tauri::command]
pub async fn ut99_import_unpack(app: AppHandle, path: String) -> Result<Ut99Unpacked, String> {
    let base = unpack_base(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(parent) = base.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let zip = PathBuf::from(&path);
        let folder = unpack::unpack(&zip, &base).map_err(|e| {
            tracing::warn!(error = %e, file = %zip.display(), "settings import: export file refused");
            e.to_string()
        })?;
        tracing::info!(file = %zip.display(), folder = %folder.display(), "settings import: export file unpacked");
        let name = folder
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Ut99Unpacked {
            id: lists().add_unpacked(folder),
            name,
        })
    })
    .await
    .map_err(|e| format!("reading the file failed to run: {e}"))?
}

/// The list or the unpacked export file `id` was closed: the list is no
/// longer shown and its unpacked export file is removed, or that file is.
/// Any other list or file stays.
#[tauri::command]
pub async fn ut99_import_discard(app: AppHandle, id: u64) -> Result<(), String> {
    let base = unpack_base(&app)?;
    let gone = lists().close(id);
    tauri::async_runtime::spawn_blocking(move || remove_unpacked(&base, gone))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ncp_host::ut99::check::Known;
    use ncp_host::ut99::import::undo::MOVED;
    use ncp_host::ut99::preset::SettingsFile;
    use ncp_host::ut99::record::{BuildRecord, RECORD_FILE};
    use ncp_host::ut99::state::STATE_FILE;
    use ncp_manifest::ut99::Arch;

    use super::*;
    use crate::ut99::boundary_tests::Slot;
    use ncp_host::ut99::boundary::Closed;

    const TAG: &str = "v469f-rc7";
    const STAMP: &str = "20261218-140200";
    const USER: &str = "[Engine.HUD]\r\nHudMode=0\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=16\r\n";
    const GAME: &str = "[URL]\r\nName=Player\r\n\r\n[ALAudio.ALAudioSubsystem]\r\nSoundVolume=128\r\nMusicVolume=0\r\n";

    struct Fx {
        dir: tempfile::TempDir,
        state: PathBuf,
        root: PathBuf,
        old: PathBuf,
    }

    /// A game folder the launcher made at `game`, with `User.ini`.
    fn tree(game: &Path) {
        let system = game.join("System");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("User.ini"), USER).unwrap();
        BuildRecord {
            tag: TAG.into(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([1; 32]),
            files: BTreeSet::from(["System/UnrealTournament.exe".to_string()]),
            hashes: Default::default(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
        .save(game)
        .unwrap();
    }

    /// The launcher's state for the install at `root`, written anew: it
    /// names no import.
    fn new_state(state: &Path, root: &Path) {
        let _ = fs::remove_file(state);
        state::update(state, |s| {
            s.install_path = Some(root.to_path_buf());
            s.installed_build = Some(ncp_host::InstalledBuild {
                tag: TAG.into(),
                arch: Arch::WindowsAmd64,
                sha256: Sha256Digest::from_bytes([1; 32]),
            });
        })
        .unwrap();
    }

    fn fixture() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        tree(&game_dir(&root));
        let state = dir.path().join(STATE_FILE);
        new_state(&state, &root);
        let old = dir.path().join("old");
        fs::create_dir_all(old.join("System")).unwrap();
        fs::write(
            old.join("System/User.ini"),
            "[Engine.HUD]\r\nHudMode=2\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=10\r\n",
        )
        .unwrap();
        Fx {
            dir,
            state,
            root,
            old,
        }
    }

    /// [`fixture`] where the import writes all three settings files; this
    /// install has no `InstaGibPlus.ini`.
    fn fixture3() -> Fx {
        let fx = fixture();
        fs::write(game_dir(&fx.root).join("System/UnrealTournament.ini"), GAME).unwrap();
        fs::write(
            fx.old.join("System/UnrealTournament.ini"),
            "[ALAudio.ALAudioSubsystem]\r\nSoundVolume=200\r\nMusicVolume=10\r\n",
        )
        .unwrap();
        fs::write(
            fx.old.join("System/InstaGibPlus.ini"),
            "[ClientSettings]\r\nbShowFPS=True\r\n",
        )
        .unwrap();
        fx
    }

    fn index() -> Index {
        let known = |file, section: &str, key: &str, value: &str| Known {
            file,
            section: section.into(),
            key: key.into(),
            value: value.into(),
        };
        Index {
            known: vec![
                known(SettingsFile::User, "Engine.HUD", "HudMode", "0"),
                known(SettingsFile::User, "Botpack.ChallengeHUD", "Opacity", "16"),
                known(
                    SettingsFile::UnrealTournament,
                    "ALAudio.ALAudioSubsystem",
                    "SoundVolume",
                    "128",
                ),
                known(
                    SettingsFile::UnrealTournament,
                    "ALAudio.ALAudioSubsystem",
                    "MusicVolume",
                    "0",
                ),
                known(
                    SettingsFile::InstaGibPlus,
                    "ClientSettings",
                    "bShowFPS",
                    "False",
                ),
            ],
            ..Index::default()
        }
    }

    fn session(tag: &str) -> Option<(Sha256Digest, Arc<Index>)> {
        (tag == TAG).then(|| (Sha256Digest::from_bytes([7; 32]), Arc::new(index())))
    }

    fn list(fx: &Fx) -> Preview {
        scan_held(
            &fx.root,
            &fx.old,
            &index(),
            Some(&Reserved::new([])),
            || false,
        )
        .unwrap()
        .preview
    }

    /// `preview` of the other folder of `fx` as the card shows it, made
    /// with the settings list [`session`] has.
    fn shown_of(fx: &Fx, preview: &Preview) -> Shown {
        Shown {
            id: 1,
            picked: fx.old.clone(),
            unpacked: None,
            index: Sha256Digest::from_bytes([7; 32]),
            plan: Plan {
                preview: preview.clone(),
                packs: Vec::new(),
            },
        }
    }

    /// The host's import as the app runs it, with the snapshot named
    /// `stamp`.
    fn plain<'a>(
        stamp: &'a str,
        game_running: &'a dyn Fn() -> bool,
    ) -> impl FnOnce(&Path, Request<'_>, &Context<'_>) -> Result<Applied, ImportError> + 'a {
        move |root, request, ctx| {
            let probe = |_: &Path| game_running();
            let door = Door::new(root, &Slot, &probe, Ownership::Installed);
            apply::apply(&door, request, ctx, stamp, Utc::now())
        }
    }

    /// The host's import with the settings file write number `fail_at`
    /// failing, and `after_writes` run after the last one succeeded.
    fn failing<'a>(
        fail_at: usize,
        after_writes: &'a dyn Fn(),
    ) -> impl FnOnce(&Path, Request<'_>, &Context<'_>) -> Result<Applied, ImportError> + 'a {
        move |root, request, ctx| {
            let mut n = 0;
            let mut place =
                |_: &Closed<'_>, _: &Path, target: &Path, bytes: &[u8]| fs::write(target, bytes);
            let mut write = |g: &Closed<'_>, tmp, path: &Path, new: Option<&[u8]>| {
                n += 1;
                if n == fail_at {
                    return Err(io::Error::other("disk full"));
                }
                apply::commit_ini(g, tmp, path, new)?;
                if n == 3 {
                    after_writes();
                }
                Ok(())
            };
            let closed = |_: &Path| false;
            apply::apply_with(
                &Door::new(root, &Slot, &closed, Ownership::Installed),
                request,
                ctx,
                (STAMP, Utc::now()),
                &mut apply::Steps {
                    place_pack: &mut place,
                    write_ini: &mut write,
                },
            )
        }
    }

    fn picks(preview: &Preview) -> Vec<Pick> {
        preview
            .rows()
            .map(|r| Pick {
                id: r.id.clone(),
                entries: r.entries.clone(),
                answer: None,
            })
            .collect()
    }

    fn import_with(
        fx: &Fx,
        preview: &Preview,
        write: impl FnOnce(&Path, Request<'_>, &Context<'_>) -> Result<Applied, ImportError>,
    ) -> Result<Applied, String> {
        let picks = picks(preview);
        apply_held(
            &fx.state,
            &shown_of(fx, preview),
            (&preview.digest, &picks),
            session,
            |_| Some(Reserved::new([])),
            write,
        )
        .map_err(|e| e.message)
    }

    fn import(
        fx: &Fx,
        preview: &Preview,
        game_running: &dyn Fn() -> bool,
    ) -> Result<Applied, String> {
        import_with(fx, preview, plain(STAMP, game_running))
    }

    /// The import the status shows, read from the game folder.
    fn status(fx: &Fx) -> Option<Ut99LastImport> {
        last_import(&fx.root)
    }

    /// Undo what `shown` shows, as the tab sends it.
    fn undo_shown(fx: &Fx, shown: &Ut99LastImport, stamp: &str) -> Result<Undone, String> {
        undo_held(
            &fx.state,
            &shown.folder,
            &shown.basis,
            (&Slot, &|_: &Path| false),
            stamp,
        )
    }

    fn system(fx: &Fx) -> PathBuf {
        game_dir(&fx.root).join("System")
    }

    fn user(fx: &Fx) -> String {
        fs::read_to_string(system(fx).join("User.ini")).unwrap()
    }

    /// The three settings files as they are: `None` for a missing one.
    fn settings(fx: &Fx) -> Vec<Option<Vec<u8>>> {
        ["InstaGibPlus.ini", "UnrealTournament.ini", "User.ini"]
            .iter()
            .map(|n| fs::read(system(fx).join(n)).ok())
            .collect()
    }

    #[test]
    fn the_list_is_refused_while_the_game_runs() {
        let fx = fixture();
        let err = scan_held(&fx.root, &fx.old, &index(), None, || true).unwrap_err();
        assert!(err.starts_with("Close Unreal Tournament"), "{err}");
        assert_eq!(list(&fx).rows().count(), 2);
    }

    #[test]
    fn the_game_running_refuses_before_and_after_the_checks() {
        let _turn = crate::ut99::install::slot_turn();
        let fx = fixture();
        // Before: while the slot is claimed.
        let err = claim(|| true).err().unwrap();
        assert!(err.starts_with("Close Unreal Tournament"), "{err}");
        // After the checks, right before the first write.
        let preview = list(&fx);
        let err = import(&fx, &preview, &|| true).unwrap_err();
        assert!(err.starts_with("Close Unreal Tournament"), "{err}");
        assert_eq!(user(&fx), USER);
        assert!(!game_dir(&fx.root).join("LauncherImport").exists());
        // The game is looked for after the list was compared, right before
        // the snapshot, again right before the packs and again right before
        // the first settings file.
        let asked = AtomicUsize::new(0);
        import(&fx, &preview, &|| {
            asked.fetch_add(1, Ordering::SeqCst);
            false
        })
        .unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        assert!(user(&fx).contains("HudMode=2"));
    }

    #[test]
    fn a_busy_slot_refuses_and_the_game_is_not_looked_for() {
        let _turn = crate::ut99::install::slot_turn();
        let held = InstallSlot::claim().unwrap();
        let err = claim(|| panic!("looked for the game")).err().unwrap();
        assert!(err.contains("busy with UT99"), "{err}");
        drop(held);
    }

    /// Some rows of a group ticked and some not: only the ticked rows'
    /// settings are written, the others keep this install's values.
    #[test]
    fn only_the_ticked_rows_of_a_group_are_written() {
        let fx = fixture3();
        let preview = list(&fx);
        let group = preview.groups.iter().find(|g| g.rows.len() >= 2).unwrap();
        let left_out = &group.rows[1];
        let mut picked = picks(&preview);
        picked.retain(|p| p.id != left_out.id);
        apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picked),
            session,
            |_| Some(Reserved::new([])),
            plain(STAMP, &|| false),
        )
        .unwrap();
        let has = |e: &plan::Entry, value: &str| {
            fs::read_to_string(system(&fx).join(&e.file))
                .unwrap_or_default()
                .contains(&format!("{}={value}", e.key))
        };
        for row in preview.rows() {
            let ticked = row.id != left_out.id;
            for e in &row.entries {
                assert_eq!(has(e, &e.yours), ticked, "{} {}", row.id, e.key);
                if !ticked {
                    assert!(e.now.as_ref().is_none_or(|now| has(e, now)), "{}", e.key);
                }
            }
        }
    }

    #[test]
    fn an_install_without_its_record_is_refused() {
        let fx = fixture();
        let preview = list(&fx);
        fs::remove_file(game_dir(&fx.root).join(RECORD_FILE)).unwrap();
        assert!(import(&fx, &preview, &|| false).is_err());
        assert!(scan_held(&fx.root, &fx.old, &index(), None, || false).is_err());
        assert!(installed_tree(&fx.state).is_err());
        assert_eq!(user(&fx), USER);
    }

    #[test]
    fn without_the_settings_index_the_tab_says_why() {
        assert_eq!(
            index_or_refusal(Err("connection refused".into())).unwrap_err(),
            OFFLINE
        );
        assert_eq!(index_or_refusal(Ok(None)).unwrap_err(), NOT_PUBLISHED);
        let fx = fixture();
        let preview = list(&fx);
        let picks: Vec<Pick> = Vec::new();
        // An import with no index of this session for the build: the list
        // is out of date.
        let err = apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picks),
            |_| None,
            |_| None,
            plain(STAMP, &|| false),
        )
        .unwrap_err();
        assert_eq!(err.kind, Ut99ImportRefusalKind::Changed);
        assert_eq!(err.message, ImportError::Changed.to_string());
    }

    #[test]
    fn each_refusal_of_import_carries_its_kind() {
        let fx = fixture();
        let preview = list(&fx);
        let picks = picks(&preview);
        let refused = |e: ImportError| {
            apply_held(
                &fx.state,
                &shown_of(&fx, &preview),
                (&preview.digest, &picks),
                session,
                |_| Some(Reserved::new([])),
                move |_: &Path, _: Request<'_>, _: &Context<'_>| Err(e),
            )
            .unwrap_err()
        };
        let changed = refused(ImportError::Changed);
        assert_eq!(changed.kind, Ut99ImportRefusalKind::Changed);
        let unanswered = refused(ImportError::Unanswered);
        assert_eq!(unanswered.kind, Ut99ImportRefusalKind::Unanswered);
        assert_eq!(
            refused(ImportError::GameRunning).kind,
            Ut99ImportRefusalKind::Other
        );
        // The tab reads the kind as a plain name beside the sentence.
        assert_eq!(
            serde_json::to_value(&unanswered).unwrap(),
            serde_json::json!({
                "kind": "unanswered",
                "message": ImportError::Unanswered.to_string(),
            })
        );
        assert_eq!(
            serde_json::to_value(&changed).unwrap()["kind"],
            serde_json::json!("changed")
        );
        // Stopped after a settings file may have changed: not a list to read
        // again, Undo is offered.
        let err = apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picks),
            session,
            |_| Some(Reserved::new([])),
            failing(1, &|| {}),
        )
        .unwrap_err();
        assert_eq!(err.kind, Ut99ImportRefusalKind::Other);
        assert!(err.message.ends_with(PART_WAY), "{err:?}");
    }

    #[test]
    fn the_status_shows_the_import_and_hides_undo_after_a_build_change() {
        let fx = fixture();
        assert_eq!(status(&fx), None);
        import(&fx, &list(&fx), &|| false).unwrap();
        let shown = status(&fx).unwrap();
        assert!(!shown.unfinished && !shown.changed_since);
        assert_eq!(shown.source, fx.old.display().to_string());
        // Another root: not this install's import.
        assert_eq!(last_import(&fx.old), None);
        // After an update the files belong to another build.
        let game = game_dir(&fx.root);
        let mut record = BuildRecord::load(&game).unwrap();
        record.tag = "v469f-rc8".into();
        record.save(&game).unwrap();
        assert_eq!(status(&fx), None);
    }

    #[test]
    fn undo_puts_the_file_back_and_is_refused_while_the_game_runs() {
        let fx = fixture();
        import(&fx, &list(&fx), &|| false).unwrap();
        let imported = user(&fx);
        let shown = status(&fx).unwrap();
        let err = undo_held(
            &fx.state,
            &shown.folder,
            &shown.basis,
            (&Slot, &|_: &Path| true),
            "20261218-150000",
        )
        .unwrap_err();
        assert!(err.starts_with("Close Unreal Tournament"), "{err}");
        assert_eq!(user(&fx), imported);
        let undone = undo_shown(&fx, &shown, "20261218-150000").unwrap();
        assert_eq!(undone.restored, ["User.ini"]);
        // The file as imported is kept as a dated copy too.
        assert_eq!(undone.backups, ["User.backup-20261218-150000.ini"]);
        assert_eq!(user(&fx), USER);
        // The tab offers no Undo now; one sent anyway for the record as it
        // is now is refused.
        assert_eq!(status(&fx), None);
        let now = undo::latest(&fx.root).unwrap();
        let err = undo_held(
            &fx.state,
            &now.folder,
            &now.basis,
            (&Slot, &|_: &Path| false),
            "20261218-150001",
        )
        .unwrap_err();
        assert_eq!(err, ImportError::NoImport.to_string());
    }

    #[test]
    fn an_import_that_stops_on_the_second_file_is_found_and_undone_through_the_status() {
        let fx = fixture3();
        let before = settings(&fx);
        assert_eq!(before[0], None, "this install has no InstaGibPlus.ini");
        let preview = list(&fx);
        let err = import_with(&fx, &preview, failing(2, &|| {})).unwrap_err();
        assert!(err.ends_with(PART_WAY), "{err}");
        assert!(
            err.contains(
                "The import stopped at UnrealTournament.ini; InstaGibPlus.ini was already written."
            ),
            "{err}"
        );
        // InstaGibPlus.ini comes first and was made; the second file failed.
        let now = settings(&fx);
        assert!(now[0].is_some());
        assert_eq!(now[1..], before[1..]);
        // The launcher's state is made anew: the import is found from the
        // game folder alone.
        new_state(&fx.state, &fx.root);
        let shown = status(&fx).unwrap();
        assert!(shown.unfinished, "{shown:?}");
        assert_eq!(shown.folder, STAMP);
        undo_shown(&fx, &shown, "20261218-150000").unwrap();
        // The original bytes, and the file that wasn't there is gone again
        // (kept as a dated copy).
        assert_eq!(settings(&fx), before);
        assert!(system(&fx)
            .join("InstaGibPlus.backup-20261218-150000.ini")
            .is_file());
        // Undone: nothing is offered, and nothing reports the Undo.
        assert_eq!(status(&fx), None);
    }

    #[test]
    fn an_import_that_stops_after_a_finished_one_is_the_one_undone() {
        let fx = fixture3();
        // A: the User.ini rows only, finished.
        let preview = list(&fx);
        let user_rows: Vec<Pick> = picks(&preview)
            .into_iter()
            .filter(|p| p.id.starts_with("User.ini"))
            .collect();
        apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &user_rows),
            session,
            |_| Some(Reserved::new([])),
            plain("20261218-130000", &|| false),
        )
        .unwrap();
        let after_a = settings(&fx);
        assert_eq!(status(&fx).unwrap().folder, "20261218-130000");
        // B: everything, stopping on the second file.
        let preview = list(&fx);
        let err = import_with(&fx, &preview, failing(2, &|| {})).unwrap_err();
        assert!(err.ends_with(PART_WAY), "{err}");
        new_state(&fx.state, &fx.root);
        let shown = status(&fx).unwrap();
        assert_eq!(shown.folder, STAMP, "B, not A");
        assert!(shown.unfinished);
        undo_shown(&fx, &shown, "20261218-150000").unwrap();
        // Back to the files as A left them, not as they were before A.
        assert_eq!(settings(&fx), after_a);
        // A is not offered again after B was undone, and B is not either.
        assert_eq!(status(&fx), None);
    }

    #[test]
    fn an_import_that_stops_in_its_packs_or_checks_keeps_undo_on_the_one_before() {
        let fx = fixture3();
        import(&fx, &list(&fx), &|| false).unwrap();
        let shown = status(&fx).unwrap();
        // The next import is refused after its snapshot, before its packs
        // and settings files (the game started): no settings file changed,
        // and Undo stays with the finished one.
        fs::write(
            fx.old.join("System/User.ini"),
            "[Engine.HUD]\r\nHudMode=3\r\n",
        )
        .unwrap();
        let asked = AtomicUsize::new(0);
        let running = || asked.fetch_add(1, Ordering::SeqCst) > 0;
        let before = settings(&fx);
        let err = import_with(&fx, &list(&fx), plain("20261218-150000", &running)).unwrap_err();
        assert_eq!(err, ImportError::GameRunning.to_string());
        assert_eq!(settings(&fx), before);
        assert_eq!(status(&fx), Some(shown));
    }

    #[cfg(unix)]
    #[test]
    fn an_import_whose_record_cant_be_saved_at_the_end_is_still_undone() {
        use std::os::unix::fs::PermissionsExt;
        let fx = fixture3();
        let before = settings(&fx);
        let snapshot = game_dir(&fx.root).join(SNAPSHOTS).join(STAMP);
        let lock = |mode| fs::set_permissions(&snapshot, fs::Permissions::from_mode(mode)).unwrap();
        // All three files are written, then the snapshot folder refuses the
        // record's last save.
        let err = import_with(&fx, &list(&fx), failing(0, &|| lock(0o555))).unwrap_err();
        lock(0o755);
        assert!(err.ends_with(PART_WAY), "{err}");
        assert_ne!(settings(&fx), before);
        new_state(&fx.state, &fx.root);
        let shown = status(&fx).unwrap();
        assert!(shown.unfinished, "{shown:?}");
        undo_shown(&fx, &shown, "20261218-150000").unwrap();
        assert_eq!(settings(&fx), before);
    }

    #[test]
    fn each_game_folder_keeps_its_own_import_through_a_reinstall_and_going_back() {
        let fx = fixture();
        let game = game_dir(&fx.root);
        let original = user(&fx);
        // Import A into the first game folder.
        import_with(&fx, &list(&fx), plain("20261218-130000", &|| false)).unwrap();
        let after_a = user(&fx);
        // A clean Reinstall: a new game folder without A's snapshots.
        let parked_a = fx.dir.path().join("parked-a");
        fs::rename(&game, &parked_a).unwrap();
        tree(&game);
        assert_eq!(status(&fx), None);
        // Import B there.
        import_with(&fx, &list(&fx), plain("20261218-140000", &|| false)).unwrap();
        assert_eq!(status(&fx).unwrap().folder, "20261218-140000");
        // Going back brings the first folder, and A with it.
        fs::rename(&game, fx.dir.path().join("parked-b")).unwrap();
        fs::rename(&parked_a, &game).unwrap();
        assert_eq!(user(&fx), after_a);
        let shown = status(&fx).unwrap();
        assert_eq!(shown.folder, "20261218-130000");
        assert_eq!(shown.source, fx.old.display().to_string());
        undo_shown(&fx, &shown, "20261218-150000").unwrap();
        assert_eq!(user(&fx), original);
    }

    #[test]
    fn undo_refuses_when_the_files_changed_after_the_question() {
        let fx = fixture();
        import(&fx, &list(&fx), &|| false).unwrap();
        let asked = status(&fx).unwrap();
        assert!(!asked.changed_since);
        // The player changes the mouse in the same view, after being asked.
        let edited = format!(
            "{}\r\n[Engine.PlayerPawn]\r\nMouseSensitivity=2.5\r\n",
            user(&fx)
        );
        fs::write(system(&fx).join("User.ini"), &edited).unwrap();
        let err = undo_shown(&fx, &asked, "20261218-150000").unwrap_err();
        assert_eq!(err, MOVED);
        assert_eq!(user(&fx), edited);
        // Asked again: the question now says the change goes too.
        let again = status(&fx).unwrap();
        assert!(again.changed_since);
        assert_ne!(again.basis, asked.basis);
        let undone = undo_shown(&fx, &again, "20261218-150000").unwrap();
        assert_eq!(user(&fx), USER);
        assert_eq!(undone.backups, ["User.backup-20261218-150000.ini"]);
        assert_eq!(
            fs::read_to_string(system(&fx).join("User.backup-20261218-150000.ini")).unwrap(),
            edited
        );
    }

    #[test]
    fn undo_refuses_when_another_import_came_after_the_question() {
        let fx = fixture();
        import_with(&fx, &list(&fx), plain("20261218-130000", &|| false)).unwrap();
        let asked = status(&fx).unwrap();
        // Still a UT99 folder: its User.ini keeps a Botpack section.
        fs::write(
            fx.old.join("System/User.ini"),
            "[Engine.HUD]\r\nHudMode=3\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=10\r\n",
        )
        .unwrap();
        import_with(&fx, &list(&fx), plain("20261218-140000", &|| false)).unwrap();
        let after = user(&fx);
        assert_eq!(
            undo_shown(&fx, &asked, "20261218-150000").unwrap_err(),
            MOVED
        );
        assert_eq!(user(&fx), after);
    }

    #[test]
    fn export_waits_for_the_game_to_close_and_writes_outside_the_install() {
        let fx = fixture();
        // A game set as PG checks it: one offered renderer, vertical sync off.
        let game = "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\
            WindowedRenderDevice=D3D11Drv.D3D11RenderDevice\r\nRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\r\n\
            [D3D11Drv.D3D11RenderDevice]\r\nUseVSync=False\r\nLODBias=0.000000\r\nMaxLogTextureSize=8\r\n";
        fs::write(game_dir(&fx.root).join("System/UnrealTournament.ini"), game).unwrap();
        let index = Arc::new(Index {
            checked: vec![ncp_host::ut99::check::Checked {
                file: SettingsFile::UnrealTournament,
                section: "D3D11Drv.D3D11RenderDevice".into(),
                key: "UseVSync".into(),
                value: "False".into(),
                comment: vec!["Vertical sync off.".into()],
                game_default: None,
            }],
            ..Index::default()
        });
        let list = |_: &str| Some((Sha256Digest::from_bytes([3; 32]), index.clone()));
        let dest = fx.dir.path().join("settings.zip");
        let err = export_held(&fx.state, &dest, list, |_| true).unwrap_err();
        assert_eq!(err, EXPORT_GAME_RUNNING);
        assert!(!dest.exists());
        // No settings list in this session: refused, nothing written.
        let err = export_held(&fx.state, &dest, |_| None, |_| false).unwrap_err();
        assert_eq!(err, EXPORT_NO_LIST);
        assert!(!dest.exists());
        // A list that names nothing to check: refused too.
        let empty = Arc::new(Index::default());
        let err = export_held(
            &fx.state,
            &dest,
            |_| Some((Sha256Digest::from_bytes([3; 32]), empty)),
            |_| false,
        )
        .unwrap_err();
        assert_eq!(err, export::ExportError::NoCheck.to_string());
        assert!(!dest.exists());

        let done = export_held(&fx.state, &dest, list, |_| false).unwrap();
        assert_eq!(
            done.files,
            [
                export::MARKER,
                "System/UnrealTournament.ini",
                "System/User.ini"
            ]
        );
        assert!(dest.is_file());
    }

    fn shown_list(id: u64, unpacked: Option<u64>) -> Shown {
        Shown {
            id,
            picked: PathBuf::from(format!("/list-{id}")),
            unpacked,
            index: Sha256Digest::from_bytes([7; 32]),
            plan: Plan {
                preview: Preview {
                    source: String::new(),
                    found: Vec::new(),
                    unread: Vec::new(),
                    digest: String::new(),
                    groups: Vec::new(),
                    kept: Vec::new(),
                    demos: false,
                },
                packs: Vec::new(),
            },
        }
    }

    #[test]
    fn closing_or_replacing_one_list_removes_only_its_own_unpacked_file() {
        // A finishes before B: B replaces it, A's file goes.
        let mut l = Lists::new();
        let a = l.add_unpacked("/a".into());
        let b = l.add_unpacked("/b".into());
        let (la, lb) = (l.next(), l.next());
        assert_eq!(l.accept(shown_list(la, Some(a))), (true, vec![]));
        assert_eq!(l.accept(shown_list(lb, Some(b))), (true, vec!["/a".into()]));
        // A's close arriving late touches nothing of B.
        assert_eq!(l.close(la), Vec::<PathBuf>::new());
        assert_eq!(l.close(a), Vec::<PathBuf>::new());
        assert_eq!(l.unpacked_folder(b), Some("/b".into()));
        // Open the folder and Import act only on the list shown.
        assert!(l.shown(la).is_none() && l.shown(lb).is_some());
        // Closing B normally removes its file.
        assert_eq!(l.close(lb), vec![PathBuf::from("/b")]);
        assert!(l.shown(lb).is_none());

        // A finishes after B: A isn't shown, its file goes, B's stays.
        let mut l = Lists::new();
        let a = l.add_unpacked("/a".into());
        let b = l.add_unpacked("/b".into());
        let (la, lb) = (l.next(), l.next());
        assert_eq!(l.accept(shown_list(lb, Some(b))), (true, vec![]));
        assert_eq!(
            l.accept(shown_list(la, Some(a))),
            (false, vec!["/a".into()])
        );
        assert!(l.shown(lb).is_some());
        // A stale scan error of another file removes that file only; one of
        // the list shown (read again) is kept.
        let c = l.add_unpacked("/c".into());
        assert_eq!(l.retire(c), Some("/c".into()));
        assert_eq!(l.retire(b), None);

        // Escape while A is read: its file goes, and the read that comes
        // back later is not shown.
        let mut l = Lists::new();
        let a = l.add_unpacked("/a".into());
        let la = l.next();
        assert_eq!(l.close(a), vec![PathBuf::from("/a")]);
        assert_eq!(l.accept(shown_list(la, Some(a))), (false, vec![]));
        assert!(l.shown(la).is_none());
    }

    #[test]
    fn an_import_needs_the_settings_list_its_list_was_made_with() {
        let fx = fixture();
        let preview = list(&fx);
        let picks = picks(&preview);
        let with = |d: [u8; 32]| {
            move |tag: &str| (tag == TAG).then(|| (Sha256Digest::from_bytes(d), Arc::new(index())))
        };
        // Replaced by another list: refused, nothing written.
        let err = apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picks),
            with([8; 32]),
            |_| Some(Reserved::new([])),
            plain(STAMP, &|| false),
        )
        .unwrap_err();
        assert_eq!(err.kind, Ut99ImportRefusalKind::Changed);
        assert_eq!(user(&fx), USER);
        // Withdrawn: the same.
        let err = apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picks),
            |_: &str| None,
            |_| Some(Reserved::new([])),
            plain(STAMP, &|| false),
        )
        .unwrap_err();
        assert_eq!(err.kind, Ut99ImportRefusalKind::Changed);
        assert_eq!(user(&fx), USER);
        // A newer manifest with the same list, or no network at all with
        // the list still held: imported.
        apply_held(
            &fx.state,
            &shown_of(&fx, &preview),
            (&preview.digest, &picks),
            with([7; 32]),
            |_| Some(Reserved::new([])),
            plain(STAMP, &|| false),
        )
        .unwrap();
        assert!(user(&fx).contains("HudMode=2"));
    }
}
