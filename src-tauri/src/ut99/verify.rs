//! UT99 tab: Verify & Repair of the installed game.
//!
//! Verify ([`ut99_verify`]) reads every file of the install the launcher put
//! there and names what is missing or different, in three classes:
//!
//! - The game's own files: against the sizes and digests the tree's build
//!   record took from its final bytes ([`ncp_host::ut99::tree`]), and
//!   against PG's published file list when the signed manifest offers one
//!   for the installed build. A tree built before the record held them says
//!   so and points to Clean reinstall.
//! - PG's maps and files: the survey of [`super::content`] against the
//!   verified content index.
//! - The Visual C++ runtime files next to the 64-bit game, where they
//!   belong there.
//!
//! Files that are only the player's are not read. Verify changes nothing.
//!
//! Repair ([`ut99_repair`]) runs only on a click after a Verify that found
//! something, while the game is closed, under the install slot, and fixes
//! only what that Verify found, if the install is still the one it read:
//! the game's files by making the same build again and switching it in as
//! an update is (settings and the player's own files are carried, the old
//! tree stays as the previous build); PG's files by moving the player's
//! differing copy into the `kept` folder and placing PG's; the runtime
//! files as Update puts them back.

use std::future::Future;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use ncp_host::ut99::content::Totals;
use ncp_host::ut99::record::BuildRecord;
use ncp_host::ut99::switch::{game_dir, PreviousBuild};
use ncp_host::ut99::tree::{self, GameCheck, ListedBuild, TreeList};
use ncp_host::ut99::vcruntime::{self, Remedy, RuntimeState};
use ncp_manifest::ut99::{Arch, Ut99Manifest};
use serde::Serialize;
use tauri::AppHandle;

use super::content::{self, TreeKey, REPAIR_WHILE_OPEN};
use super::install::{
    cancel_requested, current_status, emit, fetch_tree_list, installed_root, place_runtime_files,
    repair_game, repair_runtime, runtime_remedy, system_runtime, GameRepair, InstallSlot,
    Installing, KeptBefore, Ut99Status,
};
use super::process::game_running_in;
use super::state;

/// What Verify found that Repair may fix, for the tree it read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    /// The tree Verify read; Repair refuses another.
    tree: TreeKey,
    /// The game's own files are not all as built.
    game: bool,
    /// PG's paths the game holds with other bytes.
    pg_differ: Vec<String>,
    /// PG's files the game lacks.
    pg_absent: usize,
    /// The runtime files next to the game are missing or bad.
    runtime: bool,
}

impl Found {
    fn anything(&self) -> bool {
        self.game || !self.pg_differ.is_empty() || self.pg_absent > 0 || self.runtime
    }
}

/// The last Verify's findings, taken by the next Repair.
static FOUND: Mutex<Option<Found>> = Mutex::new(None);

/// What Verify found about the game's own files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ut99GameFiles {
    /// Files compared (the recorded files the game rewrites are not).
    pub checked: usize,
    /// They were also compared with PG's published file list.
    pub against_list: bool,
    /// Missing files, as Windows spells their paths.
    pub missing: Vec<String>,
    /// Files with other bytes, as Windows spells their paths.
    pub changed: Vec<String>,
    /// One sentence about what could not be checked, or `None`.
    pub note: Option<String>,
}

/// What Verify found about PG's maps and files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ut99PgFiles {
    /// PG's files the game lacks.
    pub missing: Vec<String>,
    /// Files under a PG name with other bytes.
    pub differ: Vec<String>,
    /// PG's names that are a link or junction in the game: not checked,
    /// nothing read through them, and Repair leaves them as they are.
    pub linked: Vec<String>,
    /// One sentence when they could not be checked, or `None`.
    pub note: Option<String>,
}

/// What Verify found about the Visual C++ runtime files next to the game.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ut99RuntimeFiles {
    /// The runtime files that belong next to the game and are missing or
    /// not usable there.
    pub missing: Vec<String>,
    /// The 64-bit game needs Microsoft's Visual C++ runtime installed in
    /// Windows: its installer does that, not Repair.
    pub installer_needed: bool,
}

/// The answer of Verify.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ut99Verify {
    /// The game's own files.
    pub game: Ut99GameFiles,
    /// PG's maps and files.
    pub pg: Ut99PgFiles,
    /// The runtime files.
    pub runtime: Ut99RuntimeFiles,
    /// The one sentence saying what Repair will do; `None` when there is
    /// nothing it can repair.
    pub repair: Option<String>,
}

/// What Verify says about a tree whose record has no digests of its files.
pub(super) const NOT_RECORDED: &str = "This install was made by an older launcher, which didn't keep the checksums of the game's files. To get an install that can be checked, click Clean reinstall.";

/// What Repair says without a Verify that found something.
const VERIFY_FIRST: &str = "Click Verify first. Repair fixes what Verify found.";

/// What Repair says when the install is not the one Verify read.
const CHANGED_SINCE_VERIFY: &str = "Your install changed since Verify. Click Verify again.";

/// `n` and the noun, singular or plural.
fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The one sentence saying what Repair will do for `found`, or `None` when
/// it found nothing.
fn repair_sentence(found: &Found) -> Option<String> {
    let mut parts = Vec::new();
    if found.game {
        parts.push("makes the game's files again from OldUnreal's patch, keeping your settings and your own files (this can download about 760 MB)".to_string());
    }
    if !found.pg_differ.is_empty() {
        let n = found.pg_differ.len();
        parts.push(format!(
            "moves {} with PG's names into the kept folder and puts PG's {} in {}",
            count(n, "file of yours", "files of yours"),
            if n == 1 { "copy" } else { "copies" },
            if n == 1 { "its place" } else { "their place" },
        ));
    }
    if found.pg_absent > 0 {
        parts.push(format!(
            "downloads {}",
            count(found.pg_absent, "missing PG file", "missing PG files")
        ));
    }
    if found.runtime {
        parts.push("puts the Visual C++ runtime files back".to_string());
    }
    let last = parts.pop()?;
    Some(if parts.is_empty() {
        format!("Repair {last}.")
    } else {
        format!("Repair {}, and {last}.", parts.join(", "))
    })
}

/// The runtime files that belong next to the game at `game`, a build of
/// `arch`, and are not usable there (`system` from [`system_runtime`]):
/// none unless the runtime has to come from the game's folder. The game's
/// `System` folder and the runtime files in it are first looked at without
/// following a link ([`tree::plain_file`]); a link stops Verify with the
/// tab's sentence, nothing read through it.
fn runtime_missing(
    game: &Path,
    arch: Arch,
    system: Option<RuntimeState>,
) -> Result<Vec<String>, String> {
    if arch != Arch::WindowsAmd64 {
        return Ok(Vec::new());
    }
    for dll in vcruntime::DLLS {
        tree::plain_file(game, &format!("System/{dll}")).map_err(|e| e.to_string())?;
    }
    if runtime_remedy(game, arch, system) != Remedy::GameFiles {
        return Ok(Vec::new());
    }
    let found = vcruntime::check(&game.join("System"));
    Ok(vcruntime::DLLS
        .iter()
        .zip(found.0)
        .filter(|(_, state)| *state != RuntimeState::Ok)
        .map(|(dll, _)| format!("System\\{dll}"))
        .collect())
}

/// The runtime part of the answer for the game at `game`, a build of
/// `arch` (`system` from [`system_runtime`]): the local files Repair puts
/// back, and apart from them whether Windows needs Microsoft's installer.
fn runtime_files(
    game: &Path,
    arch: Arch,
    system: Option<RuntimeState>,
) -> Result<Ut99RuntimeFiles, String> {
    Ok(Ut99RuntimeFiles {
        missing: runtime_missing(game, arch, system)?,
        installer_needed: runtime_remedy(game, arch, system) == Remedy::Installer,
    })
}

/// PG's file list for the installed build `record`, when the manifest
/// offers one made from its exact patch archive, fetched through `fetch`.
/// `Ok(None)` when it offers none for this build; `Err` with the sentence
/// for the tab when one is offered but can't be had.
async fn installed_list<F, Fut>(
    manifest: &Ut99Manifest,
    record: &BuildRecord,
    fetch: F,
) -> Result<Option<TreeList>, String>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ncp_net::NetError>>,
{
    let Some(entry) = manifest
        .build_by_tag(&record.tag)
        .and_then(|b| b.tree(record.arch))
    else {
        return Ok(None);
    };
    let unchecked = |why: String| {
        format!("PG's file list of the game couldn't be read ({why}), so the game's files were checked against this install's own record only.")
    };
    let limit = tree::download_limit(entry).map_err(|e| unchecked(e.to_string()))?;
    let bytes = fetch(entry.url.clone(), limit)
        .await
        .map_err(|e| unchecked(super::metadata_error(e)))?;
    let build = ListedBuild {
        tag: &record.tag,
        arch: record.arch,
        patch_sha256: record.sha256,
    };
    match tree::verify_list(entry, &bytes, &build) {
        Ok(list) => Ok(Some(list)),
        // Published for another patch archive of the same release: not a
        // list of this install's files.
        Err(tree::TreeListError::OtherBuild(_)) => Ok(None),
        Err(e) => Err(unchecked(e.to_string())),
    }
}

/// The game's part of the answer from `check`.
fn game_files(check: &GameCheck, against_list: bool, note: Option<String>) -> Ut99GameFiles {
    let note = if check.recorded {
        note
    } else {
        Some(NOT_RECORDED.to_string())
    };
    Ut99GameFiles {
        checked: check.checked,
        against_list,
        missing: check
            .missing
            .iter()
            .map(|p| tree::windows_path(p))
            .collect(),
        changed: check
            .changed
            .iter()
            .map(|p| tree::windows_path(p))
            .collect(),
        note,
    }
}

/// PG's part of the answer from where their files stand.
fn pg_files(totals: &Totals) -> Ut99PgFiles {
    Ut99PgFiles {
        missing: totals
            .absent
            .iter()
            .map(|p| tree::windows_path(p))
            .collect(),
        differ: totals.other.iter().map(|p| tree::windows_path(p)).collect(),
        linked: totals
            .linked
            .iter()
            .map(|p| tree::windows_path(p))
            .collect(),
        note: None,
    }
}

/// What Verify says about PG's files when they were not checked because
/// the signed manifest names no list of them.
const PG_UNLISTED: &str = "Not checked: PG doesn't publish a list of its maps and files right now, so there was nothing to check them against.";

/// PG's part of the answer from the survey of the installed tree
/// (`Ok(None)`: no list to survey against, or no tree of the launcher's).
/// Not checked is its own answer, never "all in place".
fn pg_answer(surveyed: Result<Option<Totals>, String>) -> (Ut99PgFiles, Option<Totals>) {
    match surveyed {
        Ok(Some(t)) => (pg_files(&t), Some(t)),
        Ok(None) => (
            Ut99PgFiles {
                note: Some(PG_UNLISTED.into()),
                ..Ut99PgFiles::default()
            },
            None,
        ),
        Err(e) => (
            Ut99PgFiles {
                note: Some(e),
                ..Ut99PgFiles::default()
            },
            None,
        ),
    }
}

/// Check every file of the installed game, as described in the [module
/// documentation](self). Reports `ut99-progress` events (`verify_game` in
/// bytes, then `verify_files`). Changes nothing; a Repair may follow.
#[tauri::command]
pub async fn ut99_verify(app: AppHandle) -> Result<Ut99Verify, String> {
    let _slot = InstallSlot::claim()?;
    let state_file = state::path(&app)?;
    let (root, record) = installed_root(&state_file)?;
    let game = game_dir(&root);
    *FOUND.lock().unwrap_or_else(PoisonError::into_inner) = None;
    tracing::info!(tag = %record.tag, arch = ?record.arch, "UT99 verify starts");

    // The manifest only adds PG's lists: without it the game's files are
    // still checked against the tree's own record.
    let manifest = super::fetch_verify(&app).await.map(|(m, _)| m);
    let (list, list_note) = match &manifest {
        Ok(m) => match installed_list(m, &record, fetch_tree_list).await {
            Ok(list) => (list, None),
            Err(note) => (None, Some(note)),
        },
        Err(_) => (None, None),
    };

    emit(&app, "verify_game", 0, 0);
    let app_bg = app.clone();
    let game_bg = game.clone();
    let record_bg = record.clone();
    let list_bg = list.clone();
    let check = tauri::async_runtime::spawn_blocking(move || {
        tree::check_installed(&game_bg, &record_bg, list_bg.as_ref(), |done, total| {
            emit(&app_bg, "verify_game", done, total);
        })
    })
    .await
    .map_err(|e| format!("the check of the game's files failed to run: {e}"))?
    .map_err(|e| e.to_string())?;

    emit(&app, "verify_files", 0, 0);
    let (pg, totals) = match &manifest {
        Ok(m) => match m.content.as_ref() {
            None => pg_answer(Ok(None)),
            Some(entry) => pg_answer(content::survey_files(&state_file, Some(entry)).await),
        },
        Err(e) => (
            Ut99PgFiles {
                note: Some(format!("Couldn't check PG's files: {e}")),
                ..Ut99PgFiles::default()
            },
            None,
        ),
    };
    let runtime = runtime_files(&game, record.arch, system_runtime())?;
    let found = Found {
        tree: content::tree_of_game(&game),
        game: !check.intact(),
        pg_differ: totals.as_ref().map(|t| t.other.clone()).unwrap_or_default(),
        pg_absent: totals.as_ref().map_or(0, |t| t.absent.len()),
        runtime: !runtime.missing.is_empty(),
    };
    tracing::info!(
        checked = check.checked,
        missing = check.missing.len(),
        changed = check.changed.len(),
        against_list = list.is_some(),
        pg_differ = found.pg_differ.len(),
        pg_absent = found.pg_absent,
        runtime = found.runtime,
        "UT99 verify done"
    );
    let answer = Ut99Verify {
        game: game_files(&check, list.is_some(), list_note),
        pg,
        runtime,
        repair: repair_sentence(&found),
    };
    if found.anything() {
        *FOUND.lock().unwrap_or_else(PoisonError::into_inner) = Some(found);
    }
    Ok(answer)
}

/// Take the findings of the last Verify for a Repair of the tree `now`:
/// refused without one, and when the install is not the one it read.
fn take_found(now: &TreeKey) -> Result<Found, String> {
    let found = FOUND
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .ok_or(VERIFY_FIRST)?;
    if found.tree != *now {
        return Err(CHANGED_SINCE_VERIFY.into());
    }
    Ok(found)
}

/// The answer of Repair: the tab's status, with what was and was not
/// repaired in its notes.
#[derive(Debug, Clone, Serialize)]
pub struct Ut99Repair {
    /// The tab's status after the Repair.
    #[serde(flatten)]
    pub status: Ut99Status,
    /// Everything Verify found was repaired. When `false`, the notes say
    /// what was and was not.
    pub finished: bool,
}

/// What Repair says when it stopped after something in the game folder
/// changed, with the tab's text `error` of the step that stopped.
fn stopped_after_changes(error: &str) -> String {
    if error == "cancelled" {
        "Repair was cancelled after it had changed files in the game folder. Click Verify to see what is still missing or different.".into()
    } else {
        format!("{error} Repair stopped after it had changed files in the game folder. Click Verify to see what is still missing or different.")
    }
}

/// Repair what the last Verify found, as described in the [module
/// documentation](self), then the tab's status with what could not be
/// repaired in its notes. Reports `ut99-progress` events; the game's part
/// can be cancelled ([`super::install::ut99_cancel`]) until its switch.
/// An error means nothing in the game folder changed; once something did,
/// a stop comes back as a note with `finished` false.
/// `consent` is the previous build the player agreed to replace; when the
/// game's part would replace another, nothing is done, the Verify still
/// stands and the status names that build ([`Ut99Status::confirm_previous`]).
#[tauri::command]
pub async fn ut99_repair(
    app: AppHandle,
    consent: Option<PreviousBuild>,
) -> Result<Ut99Repair, String> {
    let slot = InstallSlot::claim()?;
    let installing = Installing::start();
    let state_file = state::path(&app)?;
    let kept = KeptBefore::count(&state_file);
    let (root, record) = installed_root(&state_file)?;
    let game = game_dir(&root);
    let found = take_found(&content::tree_of_game(&game))?;
    if game_running_in(&root) {
        return Err(REPAIR_WHILE_OPEN.into());
    }
    let (manifest, _) = super::fetch_verify(&app).await?;
    tracing::info!(
        game = found.game,
        pg_differ = found.pg_differ.len(),
        pg_absent = found.pg_absent,
        runtime = found.runtime,
        "UT99 repair starts"
    );

    let build_note = if found.game {
        match repair_game(&app, &state_file, &manifest, &slot, consent.as_ref()).await? {
            GameRepair::Done(note) => note,
            GameRepair::Confirm(previous) => {
                *FOUND.lock().unwrap_or_else(PoisonError::into_inner) = Some(found);
                drop(installing);
                drop(slot);
                let mut status = current_status(&state_file, None)?;
                status.confirm_previous = Some(*previous);
                return Ok(Ut99Repair {
                    status,
                    finished: false,
                });
            }
        }
    } else {
        None
    };
    // The game's files were made again and switched in: a later stop is a
    // note, not "nothing changed".
    let mut changed = found.game;
    let mut finished = true;
    let mut files_note = None;
    if !found.pg_differ.is_empty() || found.pg_absent > 0 {
        let done = if game_running_in(&root) {
            Err(REPAIR_WHILE_OPEN.to_string())
        } else {
            emit(&app, "content", 0, 0);
            let app_p = app.clone();
            content::repair_files(
                &state_file,
                &root,
                &slot,
                manifest.content.as_ref(),
                &found.pg_differ,
                move |p: &ncp_host::ut99::content::Progress| {
                    emit(&app_p, "content", p.bytes_done, p.bytes_total);
                },
                cancel_requested,
            )
            .await
        };
        match done {
            Ok(done) => {
                changed = true;
                finished = done.finished;
                files_note = done.note;
            }
            Err(e) if changed => {
                finished = false;
                files_note = Some(stopped_after_changes(&e));
            }
            Err(e) => return Err(e),
        }
    }
    let runtime_note = if !found.runtime {
        None
    } else if !finished && cancel_requested() {
        Some("The Visual C++ runtime files weren't put back.".to_string())
    } else {
        let downloads = root.join(ncp_host::ut99::owner::DOWNLOADS);
        let placed = repair_runtime(&game, record.arch, system_runtime(), || async {
            super::install::make_downloads(&downloads)
                .map_err(|e| format!("couldn't create the UT99 folder {}: {e}", root.display()))?;
            let client =
                super::net_client(ncp_net::ClientConfig::default()).map_err(|e| e.to_string())?;
            place_runtime_files(&app, &manifest, &downloads, &client, &root, &slot).await
        })
        .await;
        match placed {
            Ok(note) => note,
            Err(e) if changed => Some(stopped_after_changes(&e)),
            Err(e) => return Err(e),
        }
    };
    finished &= runtime_note.is_none();
    // Released first: the status reports a running install as "busy".
    drop(installing);
    drop(slot);
    let mut status = current_status(&state_file, None)?;
    status.runtime_note = runtime_note;
    status.files_note = files_note;
    status.build_note = build_note;
    status.kept_moved = kept.moved(&state_file);
    Ok(Ut99Repair { status, finished })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;

    use ncp_host::ut99::record::FileHash;
    use ncp_manifest::ut99::Artifact;
    use ncp_manifest::Sha256Digest;

    use super::*;

    fn found(game: bool, differ: usize, absent: usize, runtime: bool) -> Found {
        Found {
            tree: content::tree_of_game(Path::new("/nowhere/game")),
            game,
            pg_differ: (0..differ).map(|i| format!("Maps/{i}.unr")).collect(),
            pg_absent: absent,
            runtime,
        }
    }

    #[test]
    fn repair_says_in_one_sentence_what_it_will_do() {
        assert_eq!(repair_sentence(&found(false, 0, 0, false)), None);
        assert_eq!(
            repair_sentence(&found(false, 0, 0, true)).unwrap(),
            "Repair puts the Visual C++ runtime files back."
        );
        assert_eq!(
            repair_sentence(&found(true, 1, 2, true)).unwrap(),
            "Repair makes the game's files again from OldUnreal's patch, keeping your settings and your own files (this can download about 760 MB), moves 1 file of yours with PG's names into the kept folder and puts PG's copy in its place, downloads 2 missing PG files, and puts the Visual C++ runtime files back."
        );
        assert!(repair_sentence(&found(false, 2, 0, false))
            .unwrap()
            .contains("2 files of yours with PG's names into the kept folder and puts PG's copies in their place"));
    }

    #[test]
    fn repair_needs_a_verify_of_the_same_install() {
        let now = content::tree_of_game(Path::new("/nowhere/game"));
        *FOUND.lock().unwrap() = None;
        assert_eq!(take_found(&now).unwrap_err(), VERIFY_FIRST);
        *FOUND.lock().unwrap() = Some(found(true, 0, 0, false));
        let other = content::tree_of_game(Path::new("/elsewhere/game"));
        assert_eq!(take_found(&other).unwrap_err(), CHANGED_SINCE_VERIFY);
        // Taken by that refusal too: one Verify, one Repair.
        assert_eq!(take_found(&now).unwrap_err(), VERIFY_FIRST);
        *FOUND.lock().unwrap() = Some(found(true, 0, 0, false));
        assert!(take_found(&now).unwrap().game);
    }

    fn hashed(dir: &Path, files: &[(&str, &[u8])]) -> BuildRecord {
        for (path, bytes) in files {
            let p = dir.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, bytes).unwrap();
        }
        let names: BTreeSet<String> = files.iter().map(|(p, _)| (*p).to_string()).collect();
        let hashes = tree::hash_files(dir, &names, |_, _| {}).unwrap();
        BuildRecord {
            tag: "v469f-rc7".into(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([1; 32]),
            files: names,
            hashes,
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
            placed: Default::default(),
        }
    }

    #[test]
    fn verify_names_the_games_files_by_class_and_ignores_the_players() {
        let dir = tempfile::tempdir().unwrap();
        let game = game_dir(dir.path());
        let record = hashed(
            &game,
            &[
                ("System/Core.dll", b"core"),
                ("System/Engine.dll", b"engine"),
                ("Maps/CTF-Face.unr", b"face"),
            ],
        );
        fs::write(game.join("System/User.ini"), b"mine").unwrap();
        fs::remove_file(game.join("System/Engine.dll")).unwrap();
        fs::write(game.join("Maps/CTF-Face.unr"), b"FACE").unwrap();
        let check = tree::check_installed(&game, &record, None, |_, _| {}).unwrap();
        let answer = game_files(&check, false, None);
        assert_eq!(answer.missing, ["System\\Engine.dll"]);
        assert_eq!(answer.changed, ["Maps\\CTF-Face.unr"]);
        assert_eq!(answer.note, None);

        // A record without digests: said so, Reinstall named.
        let old = BuildRecord {
            hashes: Default::default(),
            ..record
        };
        let check = tree::check_installed(&game, &old, None, |_, _| {}).unwrap();
        let answer = game_files(&check, false, None);
        assert_eq!(answer.checked, 0);
        assert!(answer.note.unwrap().contains("click Clean reinstall"));
    }

    #[test]
    fn verify_names_pg_files_missing_and_differing() {
        let totals = Totals {
            other: vec!["Maps/CTF-Mine.unr".into()],
            absent: vec!["System/PGPack.u".into()],
            linked: vec!["Maps/CTF-Linked.unr".into()],
            ..Totals::default()
        };
        assert_eq!(
            pg_files(&totals),
            Ut99PgFiles {
                missing: vec!["System\\PGPack.u".into()],
                differ: vec!["Maps\\CTF-Mine.unr".into()],
                linked: vec!["Maps\\CTF-Linked.unr".into()],
                note: None,
            }
        );
    }

    /// Without PG's list, Verify says PG's files were not checked; with a
    /// list and nothing missing, they are all in place (no note).
    #[test]
    fn pg_files_without_a_list_are_not_checked_rather_than_in_place() {
        let (unlisted, totals) = pg_answer(Ok(None));
        assert_eq!(unlisted.note.as_deref(), Some(PG_UNLISTED));
        assert!(totals.is_none());
        let (listed, totals) = pg_answer(Ok(Some(Totals::default())));
        assert_eq!(listed, Ut99PgFiles::default());
        assert!(totals.is_some());
    }

    /// A missing system runtime is its own finding: not one of the local
    /// files Repair puts back, and not "nothing missing".
    #[test]
    fn a_needed_system_runtime_is_named_apart_from_the_local_files() {
        let dir = tempfile::tempdir().unwrap();
        let game = game_dir(dir.path());
        fs::create_dir_all(game.join("System")).unwrap();
        let system = Some(RuntimeState::Missing);
        let answer = runtime_files(&game, Arch::WindowsAmd64, system).unwrap();
        assert!(answer.missing.is_empty(), "{answer:?}");
        assert!(answer.installer_needed);
        assert!(
            !runtime_files(&game, Arch::WindowsAmd64, Some(RuntimeState::Ok))
                .unwrap()
                .installer_needed
        );
        let found = Found {
            tree: content::tree_of_game(&game),
            game: false,
            pg_differ: vec![],
            pg_absent: 0,
            runtime: false,
        };
        assert_eq!(repair_sentence(&found), None, "Repair does not claim it");
    }

    #[test]
    fn verify_names_the_runtime_files_that_belong_next_to_the_game() {
        let dir = tempfile::tempdir().unwrap();
        let game = game_dir(dir.path());
        fs::create_dir_all(game.join("System")).unwrap();
        // Wine's stand-ins in the system folder: the files belong next to
        // the game, and none is there.
        let missing =
            runtime_missing(&game, Arch::WindowsAmd64, Some(RuntimeState::WineBuiltin)).unwrap();
        assert_eq!(
            missing,
            vcruntime::DLLS.map(|d| format!("System\\{d}")).to_vec()
        );
        // The 32-bit build needs none; a good system runtime is enough.
        assert!(
            runtime_missing(&game, Arch::WindowsX86, Some(RuntimeState::WineBuiltin))
                .unwrap()
                .is_empty()
        );
        assert!(
            runtime_missing(&game, Arch::WindowsAmd64, Some(RuntimeState::Ok))
                .unwrap()
                .is_empty()
        );
    }

    /// The game's `System` folder is a link to another place: Verify stops
    /// with the tab's sentence and reads nothing through it.
    #[cfg(unix)]
    #[test]
    fn verify_stops_at_a_system_folder_linked_out_of_the_install() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let game = game_dir(dir.path());
        let outside = dir.path().join("outside");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("Core.dll"), b"core").unwrap();
        symlink(&outside, game.join("System")).unwrap();

        let err = runtime_missing(&game, Arch::WindowsAmd64, Some(RuntimeState::WineBuiltin))
            .unwrap_err();
        assert!(err.contains("does not read through"), "{err}");
        let record = BuildRecord {
            hashes: [(
                "System/Core.dll".to_string(),
                FileHash {
                    size_bytes: 4,
                    sha256: Sha256Digest::from_bytes([1; 32]),
                },
            )]
            .into(),
            ..hashed(&dir.path().join("other"), &[("x", b"x")])
        };
        let err = tree::check_installed(&game, &record, None, |_, _| {}).unwrap_err();
        assert!(
            err.to_string()
                .starts_with(&game.join("System").display().to_string()),
            "{err}"
        );
    }

    fn manifest_with_tree(tree: Option<&Artifact>) -> Ut99Manifest {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-17T00:00:00Z",
            "expires_at": "2027-03-17T00:00:00Z",
            "sequence": 1,
            "min_launcher_version": "1.0.0",
            "base_game": { "urls": ["https://example.test/iso"], "sha256": Sha256Digest::from_bytes([9; 32]).to_string(), "size_bytes": 1 },
            "stable": {
                "tag": "v469f-rc7",
                "windows_amd64": { "url": "https://example.test/p", "sha256": Sha256Digest::from_bytes([1; 32]).to_string(), "size_bytes": 1 },
                "windows_amd64_tree": tree,
            },
        }))
        .unwrap()
    }

    #[test]
    fn verify_reads_the_published_list_of_the_installed_build_only() {
        let dir = tempfile::tempdir().unwrap();
        let record = hashed(dir.path(), &[("System/UnrealTournament.exe", b"MZ")]);
        let never = |_: String, _: u64| -> std::future::Ready<Result<Vec<u8>, ncp_net::NetError>> {
            panic!("no list to fetch")
        };
        let none = tauri::async_runtime::block_on(installed_list(
            &manifest_with_tree(None),
            &record,
            never,
        ));
        assert_eq!(none, Ok(None));

        let doc = |patch: Sha256Digest| {
            serde_json::to_vec(&serde_json::json!({
                "schema": 1,
                "tag": "v469f-rc7",
                "arch": "windows_amd64",
                "patch_sha256": patch.to_string(),
                "image_sha256": ncp_host::ut99::stage::APPROVED_IMAGE,
                "files": [{ "path": "System/UnrealTournament.exe", "size_bytes": 2, "sha256": record.hashes["System/UnrealTournament.exe"].sha256.to_string() }],
            }))
            .unwrap()
        };
        let entry = |bytes: &[u8]| {
            let file = dir.path().join("tree.json");
            fs::write(&file, bytes).unwrap();
            let names = BTreeSet::from(["tree.json".to_string()]);
            let hash = tree::hash_files(dir.path(), &names, |_, _| {}).unwrap()["tree.json"];
            Artifact {
                url: "https://example.test/tree.json".into(),
                sha256: hash.sha256,
                size_bytes: hash.size_bytes,
            }
        };
        let mine = doc(record.sha256);
        let got = tauri::async_runtime::block_on(installed_list(
            &manifest_with_tree(Some(&entry(&mine))),
            &record,
            |_, _| async { Ok(mine.clone()) },
        ))
        .unwrap()
        .unwrap();
        assert_eq!(
            got.files["System/UnrealTournament.exe"],
            FileHash {
                size_bytes: 2,
                sha256: record.hashes["System/UnrealTournament.exe"].sha256
            }
        );
        // A list for another patch archive of the release is not this
        // install's: checked against its record only, without a note.
        let other = doc(Sha256Digest::from_bytes([5; 32]));
        let got = tauri::async_runtime::block_on(installed_list(
            &manifest_with_tree(Some(&entry(&other))),
            &record,
            |_, _| async { Ok(other.clone()) },
        ));
        assert_eq!(got, Ok(None));
    }
}
