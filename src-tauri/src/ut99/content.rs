//! UT99 tab: PG's maps and server packages in the game's normal folders.
//!
//! The signed manifest names a content index ([`ncp_host::ut99::content`]).
//! While the launcher is open, a round downloads the files the game lacks in
//! the background into `<root>/downloads/content/` (the game may run
//! meanwhile), then places them when the game is closed. Rounds start when the
//! tab shows an installed game (so after an install too, and whenever the
//! manifest names a new index); placing also happens right before Play starts
//! the game. Play never waits on a download. Closing the launcher cancels a
//! round; partial downloads are kept and resumed next time.
//!
//! Placing holds the install slot ([`InstallSlot`]) and is skipped while the
//! game runs ([`game_running`]), as the settings changes are.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use ncp_host::ut99::content::{
    self, ContentError, ContentIndex, FetchError, Layout, Progress, Totals,
};
use ncp_host::ut99::record::BuildRecord;
use ncp_host::ut99::switch::{game_dir, old_dir};
use ncp_manifest::Sha256Digest;
use serde::Serialize;
use tauri::{AppHandle, Emitter};

use super::fetch_verify;
use super::install::{game_running, read_state, InstallSlot};
use crate::commands::state_path;

/// Set when the launcher closes; polled by the downloads and between files.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// One round at a time.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// The last verified index with its digest, so Play can place without the
/// network.
static INDEX: Mutex<Option<(Sha256Digest, ContentIndex)>> = Mutex::new(None);

/// What the tab shows.
static VIEW: Mutex<Ut99ContentView> = Mutex::new(Ut99ContentView {
    line: String::new(),
    note: String::new(),
    busy: false,
    problem: false,
});

/// Folder of the download cache, under the install root's `downloads`.
const CACHE: &str = "downloads/content";

/// The status line of the tab. Empty strings show nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ut99ContentView {
    /// One line: where PG's maps stand.
    pub line: String,
    /// Files the game already had with other contents, when any.
    pub note: String,
    /// A round is running.
    pub busy: bool,
    /// `line` reports a problem.
    pub problem: bool,
}

/// Stop a running round: called when the launcher closes.
pub fn cancel() {
    CANCEL.store(true, Ordering::Relaxed);
}

/// Whole MB (2^20) of `bytes`, rounded up.
fn mb(bytes: u64) -> u64 {
    bytes.div_ceil(1024 * 1024)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The note about files left alone.
fn other_note(t: &Totals) -> String {
    match t.other.len() {
        0 => String::new(),
        1 => "1 file was already in your game with other contents. Your file was left as it is."
            .into(),
        n => format!(
            "{n} files were already in your game with other contents. Your files were left as they are."
        ),
    }
}

/// The line while downloading.
fn progress_line(p: &Progress) -> String {
    format!(
        "Getting PG maps: {} of {} files, {} of {} MB",
        p.files_done,
        p.files_total,
        mb(p.bytes_done),
        mb(p.bytes_total)
    )
}

/// The line after a round, from where the content stands and how many
/// files failed this round.
fn settled_line(t: &Totals, failed: usize) -> (String, bool) {
    if t.files_missing > 0 && failed > 0 {
        return (
            format!(
                "PG maps: {} couldn't be downloaded. The launcher tries again later.",
                plural(failed, "file", "files")
            ),
            true,
        );
    }
    if t.files_missing > 0 {
        return (
            format!(
                "PG maps: {} still to download.",
                plural(t.files_missing, "file", "files")
            ),
            false,
        );
    }
    if t.files_ready > 0 {
        return (
            format!(
                "PG maps: {} ready. They go into your game when it is closed.",
                plural(t.files_ready, "file", "files")
            ),
            false,
        );
    }
    (
        format!(
            "PG maps: up to date ({})",
            plural(t.maps_in_game, "map", "maps")
        ),
        false,
    )
}

fn error_line(e: &ContentError) -> String {
    match e {
        ContentError::NoSpace { .. } => e.to_string(),
        other => format!("Couldn't get PG maps: {other}. The launcher tries again later."),
    }
}

fn set_view(app: &AppHandle, view: Ut99ContentView) {
    *VIEW.lock().unwrap_or_else(PoisonError::into_inner) = view.clone();
    let _ = app.emit("ut99-content", view);
}

fn current_view() -> Ut99ContentView {
    VIEW.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The download cache folder of `root`.
fn cache_dir(root: &Path) -> PathBuf {
    CACHE.split('/').fold(root.to_path_buf(), |p, c| p.join(c))
}

fn free_space(dir: &Path) -> Option<u64> {
    ncp_host::disk::available_space(dir)
}

/// Run `work` with the layout of `root`.
fn with_layout<T>(root: &Path, work: impl FnOnce(Layout<'_>) -> T) -> T {
    let game = game_dir(root);
    let old = old_dir(root);
    let cache = cache_dir(root);
    work(Layout {
        game: &game,
        previous: old.is_dir().then_some(old.as_path()),
        cache: &cache,
        free_space: &free_space,
    })
}

/// Downloads through the app's resumable downloader, from a blocking thread.
struct NetFetch {
    client: ncp_net::Client,
}

impl content::Fetch for NetFetch {
    fn fetch(
        &mut self,
        url: &str,
        size: u64,
        part: &Path,
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<(), FetchError> {
        let on_bytes = RefCell::new(on_bytes);
        let run = ncp_net::download_resumable(&self.client, url, size, part, &CANCEL, |d, _| {
            (on_bytes.borrow_mut())(d);
        });
        match tauri::async_runtime::block_on(run) {
            Ok(()) => Ok(()),
            Err(ncp_net::NetError::Cancelled) => Err(FetchError::Cancelled),
            Err(e) => Err(FetchError::Failed(e.to_string())),
        }
    }
}

/// Place what is here, when the install slot is free and the game closed.
/// Returns where the content stands, or `None` when it was not the moment.
fn place_if_closed(
    root: &Path,
    index: &ContentIndex,
    slot: Option<&InstallSlot>,
) -> Option<Result<content::Placed, ContentError>> {
    let _claimed = match slot {
        Some(_) => None,
        None => Some(InstallSlot::claim().ok()?),
    };
    if game_running() {
        return None;
    }
    Some(with_layout(root, |layout| {
        content::place(index, layout, &CANCEL)
    }))
}

/// The view after a round or a place.
fn settled_view(totals: &Totals, failed: usize) -> Ut99ContentView {
    let (line, problem) = settled_line(totals, failed);
    Ut99ContentView {
        line,
        note: other_note(totals),
        busy: false,
        problem,
    }
}

fn error_view(e: &ContentError) -> Ut99ContentView {
    Ut99ContentView {
        line: error_line(e),
        problem: true,
        ..Ut99ContentView::default()
    }
}

/// The verified index the manifest names, downloaded only when its digest is
/// new. `None` when none is published.
async fn load_index(app: &AppHandle, root: &Path) -> Result<Option<ContentIndex>, String> {
    let (manifest, _) = fetch_verify(app).await?;
    let Some((entry, limit)) =
        content::index_download_limit(manifest.content.as_ref()).map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    if let Some((digest, index)) = INDEX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        if *digest == entry.sha256 {
            return Ok(Some(index.clone()));
        }
    }
    let record = BuildRecord::load(&game_dir(root))
        .map_err(|_| "the UT99 game folder is missing or incomplete".to_string())?;
    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    let bytes = match ncp_net::fetch_bytes(&client, &entry.url, limit).await {
        Ok(bytes) => bytes,
        Err(ncp_net::NetError::ResponseTooLarge { .. }) => {
            return Err(ContentError::IndexTooLarge { max: limit }.to_string())
        }
        Err(e) => return Err(e.to_string()),
    };
    let index = content::verify_index(entry, &bytes, &record.files).map_err(|e| e.to_string())?;
    *INDEX.lock().unwrap_or_else(PoisonError::into_inner) = Some((entry.sha256, index.clone()));
    Ok(Some(index))
}

/// One round: index, downloads, then placing if the game is closed.
async fn round(app: &AppHandle) -> Result<Option<Ut99ContentView>, String> {
    let path = state_path(app)?;
    let Some(root) = read_state(&path)?.ut99.install_path else {
        return Ok(None);
    };
    if BuildRecord::load(&game_dir(&root)).is_err() {
        return Ok(None);
    }
    let Some(index) = load_index(app, &root).await? else {
        return Ok(Some(Ut99ContentView::default()));
    };
    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    let app_p = app.clone();
    let view = tauri::async_runtime::spawn_blocking(move || {
        let mut fetch = NetFetch { client };
        let mut on_progress = |p: &Progress| {
            if p.files_done < p.files_total {
                set_view(
                    &app_p,
                    Ut99ContentView {
                        line: progress_line(p),
                        busy: true,
                        ..Ut99ContentView::default()
                    },
                );
            }
        };
        let downloaded = with_layout(&root, |layout| {
            content::download(&index, layout, &mut fetch, &CANCEL, &mut on_progress)
        });
        let failed = match downloaded {
            Ok(d) => d.failed.len(),
            Err(e) => return error_view(&e),
        };
        match place_if_closed(&root, &index, None) {
            Some(Ok(placed)) => settled_view(&placed.totals, failed + placed.failed.len()),
            Some(Err(e)) => error_view(&e),
            None => match with_layout(&root, |layout| content::totals(&index, layout)) {
                Ok(t) => settled_view(&t, failed),
                Err(e) => error_view(&e),
            },
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(Some(view))
}

/// Place what is downloaded right before Play starts the game. The caller
/// holds the install slot. Never fails the start: a problem only shows in
/// the status line.
pub(super) fn place_before_play(app: &AppHandle, root: &Path, slot: &InstallSlot) {
    let Some((_, index)) = INDEX.lock().unwrap_or_else(PoisonError::into_inner).clone() else {
        return;
    };
    match place_if_closed(root, &index, Some(slot)) {
        Some(Ok(placed)) => set_view(app, settled_view(&placed.totals, placed.failed.len())),
        Some(Err(e)) => set_view(app, error_view(&e)),
        None => {}
    }
}

/// Where PG's maps stand, as last worked out. No network, no disk.
#[tauri::command]
pub fn ut99_content_status() -> Ut99ContentView {
    current_view()
}

/// Start a round in the background unless one runs; returns at once. The
/// tab calls it whenever it shows an installed game.
#[tauri::command]
pub fn ut99_content_sync(app: AppHandle) -> Ut99ContentView {
    if RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return current_view();
    }
    let mut view = current_view();
    view.busy = true;
    set_view(&app, view.clone());
    tauri::async_runtime::spawn(async move {
        let result = round(&app).await;
        RUNNING.store(false, Ordering::Release);
        match result {
            Ok(Some(view)) => set_view(&app, view),
            Ok(None) => set_view(&app, Ut99ContentView::default()),
            Err(_) if CANCEL.load(Ordering::Relaxed) => {}
            Err(e) => set_view(
                &app,
                Ut99ContentView {
                    line: format!("Couldn't get PG maps: {e}. The launcher tries again later."),
                    problem: true,
                    ..Ut99ContentView::default()
                },
            ),
        }
    });
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    fn totals() -> Totals {
        Totals {
            files: 103,
            maps: 61,
            files_in_game: 103,
            maps_in_game: 61,
            ..Totals::default()
        }
    }

    #[test]
    fn up_to_date_counts_maps() {
        assert_eq!(
            settled_line(&totals(), 0),
            ("PG maps: up to date (61 maps)".to_string(), false)
        );
    }

    #[test]
    fn progress_is_files_and_mb() {
        let p = Progress {
            files_done: 40,
            files_total: 103,
            bytes_done: 120 * 1024 * 1024,
            bytes_total: 351 * 1024 * 1024,
        };
        assert_eq!(
            progress_line(&p),
            "Getting PG maps: 40 of 103 files, 120 of 351 MB"
        );
    }

    #[test]
    fn other_contents_note_counts_files() {
        let mut t = totals();
        assert_eq!(other_note(&t), "");
        t.other = vec!["a".into(), "b".into(), "c".into()];
        assert_eq!(
            other_note(&t),
            "3 files were already in your game with other contents. Your files were left as they are."
        );
        t.other.truncate(1);
        assert!(other_note(&t).starts_with("1 file was"));
    }

    #[test]
    fn waiting_and_failed_rounds_say_so() {
        let mut t = totals();
        t.files_in_game = 100;
        t.files_ready = 3;
        assert_eq!(
            settled_line(&t, 0).0,
            "PG maps: 3 files ready. They go into your game when it is closed."
        );
        t.files_ready = 0;
        t.files_missing = 3;
        assert_eq!(
            settled_line(&t, 3),
            (
                "PG maps: 3 files couldn't be downloaded. The launcher tries again later."
                    .to_string(),
                true
            )
        );
    }

    #[test]
    fn low_space_is_one_plain_line() {
        let e = ContentError::NoSpace {
            needed: 600 * 1024 * 1024,
            free: 100 * 1024 * 1024,
        };
        assert_eq!(
            error_line(&e),
            "Not enough free disk space for PG maps: about 600 MB needed, 100 MB free."
        );
    }
}
