//! The UT99 tab's "Settings from another UT99" card
//! ([`ncp_host::ut99::import`]).
//!
//! - [`ut99_import_scan`]: read another UT99 folder the player picked and
//!   show what would come over. Reads only, so it needs no install slot;
//!   the install must be the launcher's, the game closed, and the settings
//!   index of the installed build known (downloaded once per session).
//! - [`ut99_import_apply`]: write exactly the rows the player saw, with the
//!   install slot held, the game checked closed before the checks and again
//!   right before the first write. The snapshot folder is remembered in the
//!   tab's state for Undo.
//! - [`ut99_import_undo`]: put the files back from that snapshot, under the
//!   same rules. Needs no network.
//!
//! The log gets one line per list, import and undo: counts, file names and
//! folders, never a value (binds hold chat lines).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{Local, Utc};
use ncp_host::ut99::check::Index;
use ncp_host::ut99::import::apply::{self, Applied, Pick, Request};
use ncp_host::ut99::import::plan::{self, Context, Preview, Reserved, Target};
use ncp_host::ut99::import::undo::{self, Undone};
use ncp_host::ut99::import::{read, ImportError};
use ncp_host::ut99::owner;
use ncp_host::ut99::state::LastImport;
use ncp_host::ut99::switch::game_dir;
use ncp_host::Ut99State;
use ncp_manifest::Sha256Digest;
use serde::Serialize;
use tauri::AppHandle;

use super::install::{
    current_status, game_running, installed_root, InstallSlot, Ut99Status, NOT_INSTALLED,
};
use super::{check, content, state};

/// What the tab says when the settings index can't be had.
const OFFLINE: &str = "Bringing settings over needs PG's settings list for your game version. Connect to the internet and try again.";

/// What the tab says when the manifest names no settings index.
const NOT_PUBLISHED: &str =
    "PG's settings list for your game version isn't out yet, so settings can't be brought over.";

/// The folder of the last list, for "Open that folder".
static SCANNED: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The latest import, as the card shows it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99LastImport {
    /// The folder the settings came from.
    pub source: String,
    /// When, as RFC 3339 in UTC.
    pub at: String,
    /// How many settings it wrote.
    pub settings: usize,
    /// Undo can run.
    pub can_undo: bool,
    /// It stopped part-way; Undo puts the files back.
    pub unfinished: bool,
    /// A file it wrote changed since (the game saves its settings when it
    /// closes).
    pub changed_since: bool,
    /// It was undone: the settings are as they were before it.
    pub undone: bool,
}

/// What Import did.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99ImportDone {
    /// The tab's status afterwards.
    pub status: Ut99Status,
    /// How many settings it wrote.
    pub settings: usize,
}

/// What Undo did.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99ImportUndone {
    /// The tab's status afterwards.
    pub status: Ut99Status,
    /// The dated copies of the files it replaced.
    pub backups: Vec<String>,
}

/// The latest import into the install at `root`, when the state names one.
pub(super) fn last_import(state: &Ut99State, root: &Path) -> Option<Ut99LastImport> {
    let last = state.last_import.as_ref().filter(|l| l.root == root)?;
    let shown = undo::last(root, &last.folder)?;
    Some(Ut99LastImport {
        source: shown.record.source.clone(),
        at: shown.record.at.to_rfc3339(),
        settings: shown.record.settings,
        can_undo: shown.can_undo,
        unfinished: shown.record.state == ncp_host::ut99::import::State::Writing,
        changed_since: shown.changed_since,
        undone: shown.record.state == ncp_host::ut99::import::State::Undone,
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

/// The index of `found`, or the sentence for the tab.
fn index_or_refusal(
    found: Result<Option<(Sha256Digest, Arc<Index>)>, String>,
) -> Result<Arc<Index>, String> {
    match found {
        Ok(Some((_, index))) => Ok(index),
        Ok(None) => Err(NOT_PUBLISHED.into()),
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
) -> Result<Preview, String> {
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
    Ok(plan.preview)
}

/// `label=count` pairs for the log.
fn group_counts<'a>(groups: impl Iterator<Item = (&'a str, usize)>) -> String {
    groups
        .map(|(label, n)| format!("{label}={n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Read the other UT99 folder at `path` and show what would come over.
/// Writes nothing.
#[tauri::command]
pub async fn ut99_import_scan(app: AppHandle, path: String) -> Result<Preview, String> {
    let state_file = state::path(&app)?;
    let (root, tag) = installed_tree(&state_file)?;
    if game_running() {
        return Err(ImportError::GameRunning.to_string());
    }
    let found = match check::session_index(&tag) {
        Some(found) => Ok(Some(found)),
        None => check::index_for_build(&app, &tag).await,
    };
    let index = index_or_refusal(found)?;
    let reserved = reserved_for(&game_dir(&root));
    let picked = PathBuf::from(path);
    let kept_path = picked.clone();
    let preview = tauri::async_runtime::spawn_blocking(move || {
        scan_held(&root, &picked, &index, reserved.as_ref(), game_running)
    })
    .await
    .map_err(|e| format!("the settings list failed to run: {e}"))??;
    *SCANNED.lock().unwrap_or_else(PoisonError::into_inner) = Some(kept_path);
    Ok(preview)
}

/// Import with the slot held: prove and put the install in order, take this
/// session's index for its build, write, and remember the snapshot.
fn apply_held(
    state_file: &Path,
    request: Request<'_>,
    index_for: impl FnOnce(&str) -> Option<(Sha256Digest, Arc<Index>)>,
    reserved_for: impl FnOnce(&Path) -> Option<Reserved>,
    game_running: &dyn Fn() -> bool,
    stamp: &str,
) -> Result<Applied, String> {
    let (root, record) = installed_root(state_file)?;
    let (_, index) = index_for(&record.tag).ok_or_else(|| ImportError::Changed.to_string())?;
    let reserved = reserved_for(&game_dir(&root));
    let applied = apply::apply(
        &root,
        request,
        &Context {
            index: &index,
            reserved: reserved.as_ref(),
        },
        stamp,
        Utc::now(),
        &|| !game_running(),
    )
    .map_err(|e| {
        tracing::warn!(error = %e, "settings import: nothing written");
        e.to_string()
    })?;
    state::update(state_file, |s| {
        s.last_import = Some(LastImport {
            root: root.clone(),
            folder: applied.folder.clone(),
        });
    })?;
    tracing::info!(
        source = %applied.record.source,
        settings = applied.record.settings,
        groups = %group_counts(applied.groups.iter().map(|(g, rows, _)| (g.label(), *rows))),
        files = ?applied.record.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
        packs = ?applied.record.packs,
        snapshot = %game_dir(&root).join(ncp_host::ut99::import::SNAPSHOTS).join(&applied.folder).display(),
        "settings import: done"
    );
    Ok(applied)
}

/// Write the rows `rows` the player saw for the other folder `path`, whose
/// files had the digest `digest`. Refused when anything changed since.
#[tauri::command]
pub async fn ut99_import_apply(
    app: AppHandle,
    path: String,
    digest: String,
    rows: Vec<Pick>,
) -> Result<Ut99ImportDone, String> {
    let state_file = state::path(&app)?;
    let slot = claim(game_running)?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let file = state_file.clone();
    let applied = tauri::async_runtime::spawn_blocking(move || {
        apply_held(
            &file,
            Request {
                picked: Path::new(&path),
                digest: &digest,
                picks: &rows,
            },
            check::session_index,
            reserved_for,
            &game_running,
            &stamp,
        )
    })
    .await
    .map_err(|e| format!("the import failed to run: {e}"))?;
    // Released first: the status reports a held slot as "busy".
    drop(slot);
    let applied = applied?;
    Ok(Ut99ImportDone {
        status: current_status(&state_file, None)?,
        settings: applied.record.settings,
    })
}

/// Undo with the slot held.
fn undo_held(
    state_file: &Path,
    game_running: &dyn Fn() -> bool,
    stamp: &str,
) -> Result<Undone, String> {
    let (root, _) = installed_root(state_file)?;
    let last = state::read(state_file)?
        .last_import
        .filter(|l| l.root == root)
        .ok_or_else(|| ImportError::NoImport.to_string())?;
    let undone = undo::undo(&root, &last.folder, stamp, &|| !game_running()).map_err(|e| {
        tracing::warn!(error = %e, "settings import undo: nothing written");
        e.to_string()
    })?;
    tracing::info!(
        restored = ?undone.restored,
        backups = ?undone.backups,
        snapshot = %game_dir(&root).join(ncp_host::ut99::import::SNAPSHOTS).join(&last.folder).display(),
        "settings import undone"
    );
    Ok(undone)
}

/// Put the settings files back as they were before the latest import,
/// keeping the files it replaces as dated copies.
#[tauri::command]
pub async fn ut99_import_undo(app: AppHandle) -> Result<Ut99ImportUndone, String> {
    let state_file = state::path(&app)?;
    let slot = claim(game_running)?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let file = state_file.clone();
    let undone =
        tauri::async_runtime::spawn_blocking(move || undo_held(&file, &game_running, &stamp))
            .await
            .map_err(|e| format!("the undo failed to run: {e}"))?;
    drop(slot);
    let undone = undone?;
    Ok(Ut99ImportUndone {
        status: current_status(&state_file, None)?,
        backups: undone.backups,
    })
}

/// Open the folder of the last list in the file manager (where the player's
/// demos and screenshots stay).
#[tauri::command]
pub fn ut99_import_open_source(app: AppHandle) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let path = SCANNED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .filter(|p| p.is_dir())
        .ok_or("That folder isn't there to open.")?;
    app.opener()
        .open_path(path.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ncp_host::ut99::check::Known;
    use ncp_host::ut99::preset::SettingsFile;
    use ncp_host::ut99::record::{BuildRecord, RECORD_FILE};
    use ncp_host::ut99::state::STATE_FILE;
    use ncp_manifest::ut99::Arch;

    use super::*;

    const TAG: &str = "v469f-rc7";
    const STAMP: &str = "20261218-140200";
    const USER: &str = "[Engine.HUD]\r\nHudMode=0\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=16\r\n";

    struct Fx {
        _dir: tempfile::TempDir,
        state: PathBuf,
        root: PathBuf,
        old: PathBuf,
    }

    fn fixture() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let system = game_dir(&root).join("System");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("User.ini"), USER).unwrap();
        BuildRecord {
            tag: TAG.into(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([1; 32]),
            files: BTreeSet::from(["System/UnrealTournament.exe".to_string()]),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
        }
        .save(&game_dir(&root))
        .unwrap();
        let state = dir.path().join(STATE_FILE);
        state::update(&state, |s| {
            s.install_path = Some(root.clone());
            s.installed_build = Some(ncp_host::InstalledBuild {
                tag: TAG.into(),
                arch: Arch::WindowsAmd64,
                sha256: Sha256Digest::from_bytes([1; 32]),
            });
        })
        .unwrap();
        let old = dir.path().join("old");
        fs::create_dir_all(old.join("System")).unwrap();
        fs::write(
            old.join("System/User.ini"),
            "[Engine.HUD]\r\nHudMode=2\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=10\r\n",
        )
        .unwrap();
        Fx {
            _dir: dir,
            state,
            root,
            old,
        }
    }

    fn index() -> Index {
        let known = |section: &str, key: &str, value: &str| Known {
            file: SettingsFile::User,
            section: section.into(),
            key: key.into(),
            value: value.into(),
        };
        Index {
            known: vec![
                known("Engine.HUD", "HudMode", "0"),
                known("Botpack.ChallengeHUD", "Opacity", "16"),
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
    }

    fn import(
        fx: &Fx,
        preview: &Preview,
        game_running: &dyn Fn() -> bool,
    ) -> Result<Applied, String> {
        let picks: Vec<Pick> = preview
            .rows()
            .map(|r| Pick {
                id: r.id.clone(),
                entries: r.entries.clone(),
            })
            .collect();
        apply_held(
            &fx.state,
            Request {
                picked: &fx.old,
                digest: &preview.digest,
                picks: &picks,
            },
            session,
            |_| Some(Reserved::new([])),
            game_running,
            STAMP,
        )
    }

    fn user(fx: &Fx) -> String {
        fs::read_to_string(game_dir(&fx.root).join("System/User.ini")).unwrap()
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
        // The check really comes after the list was compared: the game is
        // looked for exactly once, then the write follows.
        let asked = AtomicUsize::new(0);
        import(&fx, &preview, &|| {
            asked.fetch_add(1, Ordering::SeqCst);
            false
        })
        .unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert!(user(&fx).contains("HudMode=2"));
    }

    #[test]
    fn a_busy_slot_refuses_and_the_game_is_not_looked_for() {
        let held = loop {
            if let Ok(slot) = InstallSlot::claim() {
                break slot;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let err = claim(|| panic!("looked for the game")).err().unwrap();
        assert!(err.contains("busy with UT99"), "{err}");
        drop(held);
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
            Request {
                picked: &fx.old,
                digest: &preview.digest,
                picks: &picks,
            },
            |_| None,
            |_| None,
            &|| false,
            STAMP,
        )
        .unwrap_err();
        assert_eq!(err, ImportError::Changed.to_string());
    }

    #[test]
    fn the_status_shows_the_import_and_hides_undo_after_a_build_change() {
        let fx = fixture();
        assert_eq!(
            last_import(&state::read(&fx.state).unwrap(), &fx.root),
            None
        );
        import(&fx, &list(&fx), &|| false).unwrap();
        let shown = last_import(&state::read(&fx.state).unwrap(), &fx.root).unwrap();
        assert!(shown.can_undo && !shown.unfinished && !shown.changed_since);
        assert_eq!(shown.settings, 2);
        assert_eq!(shown.source, fx.old.display().to_string());
        // Another root: not this install's import.
        assert_eq!(last_import(&state::read(&fx.state).unwrap(), &fx.old), None);
        // After an update the files belong to another build.
        let game = game_dir(&fx.root);
        let mut record = BuildRecord::load(&game).unwrap();
        record.tag = "v469f-rc8".into();
        record.save(&game).unwrap();
        let shown = last_import(&state::read(&fx.state).unwrap(), &fx.root).unwrap();
        assert!(!shown.can_undo);
    }

    #[test]
    fn undo_puts_the_file_back_and_is_refused_while_the_game_runs() {
        let fx = fixture();
        import(&fx, &list(&fx), &|| false).unwrap();
        let imported = user(&fx);
        let err = undo_held(&fx.state, &|| true, "20261218-150000").unwrap_err();
        assert!(err.starts_with("Close Unreal Tournament"), "{err}");
        assert_eq!(user(&fx), imported);
        let undone = undo_held(&fx.state, &|| false, "20261218-150000").unwrap();
        assert_eq!(undone.restored, ["User.ini"]);
        // The file as imported is kept as a dated copy too.
        assert_eq!(undone.backups, ["User.backup-20261218-150000.ini"]);
        assert_eq!(user(&fx), USER);
        let err = undo_held(&fx.state, &|| false, "20261218-150001").unwrap_err();
        assert_eq!(err, ImportError::NoImport.to_string());
    }
}
