//! UT99 tab: PG's maps and server packages in the game's normal folders.
//!
//! The signed manifest names a content index ([`ncp_host::ut99::content`]).
//! While the launcher is open, rounds download the files the game lacks in
//! the background into `<root>/downloads/content/` (the game may run
//! meanwhile) and place them when the game is closed.
//!
//! When rounds run ([`start`], a thread of its own for as long as the
//! launcher is open):
//!
//! - one when the launcher starts, when a UT99 install exists;
//! - every [`CALM`] after that, which only checks whether the manifest names
//!   another index (one small manifest fetch, none when the tab checked it
//!   within [`RECENT`]); a full round runs only when it does;
//! - every [`SOON`] after a round that ended on a network error, too little
//!   free space, or files that failed;
//! - while downloaded files wait for the game to close: a look every
//!   [`SOON`] whether it is still running (no network, no disk), and a round
//!   that places them once it is not;
//! - when the tab shows an installed game, under the same rules but without
//!   waiting for the next tick.
//!
//! Placing also happens right before Play starts the game. Play never waits
//! on a download. Never two rounds at once. Closing the launcher stops the
//! thread and cancels a round, and a round stops as soon as its installed
//! tree is replaced; partial downloads are kept and resumed.
//!
//! Placing holds the install slot ([`InstallSlot`]) and is skipped while the
//! game runs ([`game_running_in`], our copy only), as the settings changes are; the game is
//! looked for again right before each file or mod set goes in.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::task::{Poll, Waker};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use ncp_host::ut99::content::{
    self, ContentError, ContentIndex, FetchError, Layout, Progress, Totals,
};
use ncp_host::ut99::owner;
use ncp_host::ut99::record::{BuildRecord, RECORD_FILE};
use ncp_host::ut99::switch::{game_dir, journal_path, old_dir};
use ncp_manifest::ut99::Artifact;
use ncp_manifest::Sha256Digest;
use serde::Serialize;
use tauri::{AppHandle, Emitter};

use super::install::InstallSlot;
use super::process::game_running_in;
use super::{fetch_verify, metadata_client, state, METADATA_TIMEOUT};

/// How long a round waits after one that settled.
const CALM: Duration = Duration::from_secs(10 * 60);

/// How long a round waits after one that should be tried again soon, and how
/// often the game is looked for while files wait for it to close.
const SOON: Duration = Duration::from_secs(60);

/// A manifest check younger than this is reused instead of fetched again.
const RECENT: Duration = Duration::from_secs(5 * 60);

/// How often the scheduler thread wakes to see whether a round is due or
/// the launcher is closing.
const WAKE: Duration = Duration::from_secs(1);

/// Set when the launcher closes; stops the scheduler and a running round.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// The scheduler thread was started.
static STARTED: AtomicBool = AtomicBool::new(false);

/// One round at a time.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// The last verified index with its digest, so Play can place without the
/// network.
///
/// Kept with the tree it was checked against (its stock names are that
/// build's) and its digest; used only while that tree is installed and the
/// newest verified manifest, unexpired, still names that digest
/// ([`authorized`]).
static INDEX: Mutex<Option<(TreeKey, Sha256Digest, ContentIndex)>> = Mutex::new(None);

/// The content entry of the newest verified manifest.
static MANIFEST: Mutex<Option<Authority>> = Mutex::new(None);

/// The content entry of a verified manifest, with what bounds its use.
#[derive(Debug, Clone)]
struct Authority {
    /// When it was verified.
    at: Instant,
    /// The manifest's sequence: an older manifest never replaces a newer.
    sequence: u64,
    /// When the manifest expires; past it nothing is placed on its word.
    expires_at: DateTime<Utc>,
    /// The entry; `None` when the manifest names no index.
    entry: Option<Artifact>,
}

/// The download bytes of a fresh install's content ([`fresh_install_bytes`])
/// for the index with this digest. Not tied to a tree: the sizes are the
/// index's own.
static FRESH: Mutex<Option<(Sha256Digest, u64)>> = Mutex::new(None);

/// How long the tab's manifest check waits for the index when it sizes a
/// fresh install; past it the size is unknown, never an error.
const FRESH_TIMEOUT: Duration = Duration::from_secs(2);

/// How the last round ended, when, and for which tree.
static LAST: Mutex<Option<Last>> = Mutex::new(None);

/// What the tab shows, and for which tree.
static VIEW: Mutex<Option<(Tree, Ut99ContentView)>> = Mutex::new(None);

/// Bumped by the tab whenever it changed the installed tree (install,
/// update or switch, Reinstall, going back): nothing worked out before
/// counts for the tree after.
static GENERATION: AtomicU64 = AtomicU64::new(0);

// ---- which tree ----------------------------------------------------------------

/// The tree a cached answer belongs to: the install root, the build record
/// of its game folder as it is on disk (every tree the launcher builds or
/// switches in has its own), and the tab's generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TreeKey {
    root: PathBuf,
    record: Option<RecordStamp>,
    generation: u64,
}

/// The build record file of a game folder: size, time of change and, where
/// the system has one, file number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RecordStamp {
    len: u64,
    modified: Option<SystemTime>,
    id: u64,
}

/// `None` while there is no install.
type Tree = Option<TreeKey>;

#[cfg(unix)]
fn file_id(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

#[cfg(not(unix))]
fn file_id(_meta: &std::fs::Metadata) -> u64 {
    0
}

/// The key of the tree at `root` now.
fn tree_key(root: &Path, generation: u64) -> TreeKey {
    let record = std::fs::metadata(game_dir(root).join(RECORD_FILE))
        .ok()
        .map(|m| RecordStamp {
            len: m.len(),
            modified: m.modified().ok(),
            id: file_id(&m),
        });
    TreeKey {
        root: root.to_path_buf(),
        record,
        generation,
    }
}

/// The key of the tree whose game folder is `game`, now.
pub(super) fn tree_of_game(game: &Path) -> TreeKey {
    tree_key(
        game.parent().unwrap_or(game),
        GENERATION.load(Ordering::Acquire),
    )
}

/// The installed tree now (reads the state file and one file's metadata).
fn current_tree(app: &AppHandle) -> Tree {
    let path = state::path(app).ok()?;
    let root = state::read(&path).ok()?.install_path?;
    Some(tree_key(&root, GENERATION.load(Ordering::Acquire)))
}

/// The installed tree changed (an install, update or switch, a Reinstall,
/// going back, a recovered switch): forget everything worked out for the
/// one before (how its last round ended, its line, the index checked
/// against its build), so the next tick is a full round at once. Returns
/// the new generation; views of older ones are stale.
pub(super) fn tree_changed() -> u64 {
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    ROUND_STOP.store(true, Ordering::SeqCst);
    *LAST.lock().unwrap_or_else(PoisonError::into_inner) = None;
    *VIEW.lock().unwrap_or_else(PoisonError::into_inner) = None;
    *INDEX.lock().unwrap_or_else(PoisonError::into_inner) = None;
    wake_waits();
    generation
}

/// Set when the installed tree changes ([`tree_changed`]) or the launcher
/// closes ([`cancel`]): the running round stops at once, in the middle of a
/// download too (the partial download is kept). Cleared when a round
/// begins ([`begin_round`]).
static ROUND_STOP: AtomicBool = AtomicBool::new(false);

/// Begin a round on a tree of `generation`: `false` (and the round stops)
/// when the tree changed since or the launcher closes.
fn begin_round(generation: u64) -> bool {
    ROUND_STOP.store(false, Ordering::SeqCst);
    if CANCEL.load(Ordering::SeqCst) || GENERATION.load(Ordering::SeqCst) != generation {
        ROUND_STOP.store(true, Ordering::SeqCst);
        return false;
    }
    true
}

/// Why a round stopped on [`ROUND_STOP`]: the launcher closes, or its tree
/// is no longer the installed one.
fn round_stopped() -> ContentError {
    if CANCEL.load(Ordering::SeqCst) {
        ContentError::Cancelled
    } else {
        ContentError::TreeChanged
    }
}

/// The tab changed the installed tree: [`tree_changed`]. The backend calls
/// it itself after every switch; the tab's call also drops reports of a
/// round that was still running for the old tree.
#[tauri::command]
pub fn ut99_content_reset() -> u64 {
    tree_changed()
}

// ---- waits that end on a stop -------------------------------------------------

/// The wakers of the waits in progress ([`until_stopped`]), each under the id
/// of its wait. [`tree_changed`] and [`cancel`] wake them all.
static WAITS: Mutex<Vec<(u64, Waker)>> = Mutex::new(Vec::new());

/// The id of the next wait.
static WAIT_IDS: AtomicU64 = AtomicU64::new(0);

/// Wake every wait in progress so it looks at its stop again. Called after
/// the flags it looks at are set.
fn wake_waits() {
    let waiting = std::mem::take(&mut *WAITS.lock().unwrap_or_else(PoisonError::into_inner));
    waiting.into_iter().for_each(|(_, waker)| waker.wake());
}

/// Takes a wait's waker out of [`WAITS`] when the wait ends, however it ends.
struct WaitSlot(u64);

impl Drop for WaitSlot {
    fn drop(&mut self) {
        WAITS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(id, _)| *id != self.0);
    }
}

/// `work`'s output, or `None` as soon as `stopped` holds: looked at before
/// `work` is polled and again whenever [`tree_changed`] or [`cancel`] wakes
/// the wait, so a request that receives nothing more still ends at once.
/// `work` is dropped then, which ends its request.
async fn until_stopped<T>(work: impl Future<Output = T>, stopped: impl Fn() -> bool) -> Option<T> {
    let slot = WaitSlot(WAIT_IDS.fetch_add(1, Ordering::Relaxed));
    let mut work = std::pin::pin!(work);
    std::future::poll_fn(|cx| {
        if stopped() {
            return Poll::Ready(None);
        }
        if let Poll::Ready(done) = work.as_mut().poll(cx) {
            return Poll::Ready(Some(done));
        }
        {
            let mut waits = WAITS.lock().unwrap_or_else(PoisonError::into_inner);
            match waits.iter_mut().find(|(id, _)| *id == slot.0) {
                Some((_, waker)) => waker.clone_from(cx.waker()),
                None => waits.push((slot.0, cx.waker().clone())),
            }
        }
        // Looked at again once the waker is in place: a stop set before it
        // was would find nothing to wake.
        if stopped() {
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    })
    .await
}

/// `work` of a round on a tree of `generation`: it ends at once, as the
/// round's stop ([`round_stopped`]), when the launcher closes or the
/// installed tree changes, even while a request receives nothing.
async fn in_round<T>(
    work: impl Future<Output = Result<T, Stop>>,
    generation: u64,
) -> Result<T, Stop> {
    let stopped =
        || CANCEL.load(Ordering::SeqCst) || GENERATION.load(Ordering::SeqCst) != generation;
    until_stopped(work, stopped)
        .await
        .unwrap_or_else(|| Err(Stop::from_error(&round_stopped())))
}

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
    /// Download bytes done this round, for the bar (with `total`).
    pub done: u64,
    /// Download bytes of the whole list; 0 shows no bar.
    pub total: u64,
    /// Worked out for the installed tree; `false` shows "Checking PG maps…".
    pub known: bool,
    /// The generation of the tree it is about (see `ut99_content_reset`).
    pub generation: u64,
}

// ---- scheduling ----------------------------------------------------------------

/// How a round ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    /// No UT99 install (or no complete game folder).
    NoInstall,
    /// The manifest names no index.
    NoContent,
    /// Every file of the index with this digest is in the game (or left
    /// alone because the player has another file there).
    UpToDate(Sha256Digest),
    /// Files are downloaded and wait for the game to close.
    Waiting,
    /// Files are still missing after the round: their downloads failed.
    Missing,
    /// The round stopped on an error; `soon` for a network error or too
    /// little free space.
    Failed {
        /// Try again after [`SOON`] rather than [`CALM`].
        soon: bool,
    },
    /// The launcher is closing.
    Cancelled,
}

/// The last round's outcome, when it ended, and for which tree.
#[derive(Debug, Clone)]
struct Last {
    outcome: Outcome,
    at: Instant,
    tree: Tree,
}

/// What to do when a round is due.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Tick {
    /// Nothing this time.
    Skip,
    /// A full round.
    Round,
    /// Check the manifest; a full round only when its index is not this one
    /// (`None`: it named none).
    RoundIfNew(Option<Sha256Digest>),
}

/// How long after `outcome` the next round is due.
fn next_delay(outcome: &Outcome) -> Duration {
    match outcome {
        Outcome::Waiting | Outcome::Missing | Outcome::Failed { soon: true } => SOON,
        Outcome::NoInstall
        | Outcome::NoContent
        | Outcome::UpToDate(_)
        | Outcome::Failed { soon: false }
        | Outcome::Cancelled => CALM,
    }
}

/// Whether a round is due at `now`. Before any round, it is.
fn due(last: Option<&Last>, now: Instant) -> bool {
    last.is_none_or(|l| now.duration_since(l.at) >= next_delay(&l.outcome))
}

/// What a due round does after `last`. `game_running` is only asked while
/// files wait for the game.
fn tick_action(last: Option<&Outcome>, game_running: impl FnOnce() -> bool) -> Tick {
    match last {
        Some(Outcome::Waiting) if game_running() => Tick::Skip,
        Some(Outcome::UpToDate(digest)) => Tick::RoundIfNew(Some(*digest)),
        Some(Outcome::NoContent) => Tick::RoundIfNew(None),
        Some(Outcome::Cancelled) => Tick::Skip,
        None
        | Some(Outcome::NoInstall)
        | Some(Outcome::Waiting)
        | Some(Outcome::Missing)
        | Some(Outcome::Failed { .. }) => Tick::Round,
    }
}

/// How a round ends, from where the content stands afterwards.
fn outcome_of(digest: Sha256Digest, t: &Totals) -> Outcome {
    if t.files_missing > 0 {
        Outcome::Missing
    } else if t.files_ready > 0 {
        Outcome::Waiting
    } else {
        Outcome::UpToDate(digest)
    }
}

/// Whether an error is worth trying again after [`SOON`]: too little space
/// (the player may free some) or a file that couldn't be read or written.
fn soon_after(e: &ContentError) -> bool {
    match e {
        ContentError::NoSpace { .. }
        | ContentError::Io { .. }
        | ContentError::TreeChanged
        | ContentError::ListChanged
        | ContentError::SwitchPending => true,
        ContentError::IndexTooLarge { .. }
        | ContentError::IndexSizeMismatch { .. }
        | ContentError::IndexDigestMismatch
        | ContentError::IndexUnreadable(_)
        | ContentError::Refused { .. }
        | ContentError::NotOurs
        | ContentError::Cancelled => false,
    }
}

/// `stored`, when it is about `tree`.
fn last_for<'a>(stored: Option<&'a Last>, tree: &Tree) -> Option<&'a Last> {
    stored.filter(|l| l.tree == *tree)
}

/// How the last round for `tree` ended; `None` when none ran for it.
fn last(tree: &Tree) -> Option<Last> {
    last_for(
        LAST.lock().unwrap_or_else(PoisonError::into_inner).as_ref(),
        tree,
    )
    .cloned()
}

fn set_last(tree: &Tree, outcome: Outcome) {
    *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(Last {
        outcome,
        at: Instant::now(),
        tree: tree.clone(),
    });
}

/// Remember the content entry of a manifest just verified (`sequence`,
/// `expires_at`), so a round soon after needs no fetch of its own. Called by
/// [`super::fetch_verify`]. An older manifest than the one kept changes
/// nothing. An index the manifest no longer names is dropped: nothing is
/// placed from it again, before Play included.
pub(super) fn note_manifest(content: Option<&Artifact>, sequence: u64, expires_at: DateTime<Utc>) {
    {
        let mut kept = MANIFEST.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.as_ref().is_some_and(|k| k.sequence > sequence) {
            return;
        }
        *kept = Some(Authority {
            at: Instant::now(),
            sequence,
            expires_at,
            entry: content.cloned(),
        });
    }
    let mut index = INDEX.lock().unwrap_or_else(PoisonError::into_inner);
    if index
        .as_ref()
        .is_some_and(|(_, digest, _)| content.map(|c| c.sha256) != Some(*digest))
    {
        *index = None;
    }
}

/// Whether the newest verified manifest, not expired, names the index with
/// `digest`.
fn authorized(digest: &Sha256Digest) -> bool {
    MANIFEST
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_some_and(|a| {
            a.expires_at > Utc::now() && a.entry.as_ref().is_some_and(|e| e.sha256 == *digest)
        })
}

/// The manifest's content entry: the one verified within [`RECENT`] (and
/// not expired), else fetched and verified now.
async fn content_entry(app: &AppHandle) -> Result<Option<Artifact>, String> {
    let recent = MANIFEST
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|a| a.at.elapsed() < RECENT && a.expires_at > Utc::now())
        .map(|a| a.entry.clone());
    if let Some(entry) = recent {
        return Ok(entry);
    }
    let (manifest, _) = fetch_verify(app).await?;
    Ok(manifest.content)
}

/// Stop the scheduler and a running round: called when the launcher closes.
pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
    ROUND_STOP.store(true, Ordering::SeqCst);
    wake_waits();
}

/// Run what a due tick asks for, unless a round already runs.
fn run_tick(app: &AppHandle) {
    let tree = current_tree(app);
    let running = || tree.as_ref().is_some_and(|t| game_running_in(&t.root));
    let action = tick_action(last(&tree).as_ref().map(|l| &l.outcome), running);
    match action {
        Tick::Skip => {
            // Looked again after SOON: keep the outcome, move its time.
            if let Some(l) = last(&tree) {
                set_last(&tree, l.outcome);
            }
        }
        Tick::Round => {
            if claim_round() {
                tauri::async_runtime::block_on(run_round(app.clone(), tree));
            }
        }
        Tick::RoundIfNew(known) => {
            match tauri::async_runtime::block_on(content_entry(app)) {
                Ok(entry) if entry.as_ref().map(|e| e.sha256) == known => {
                    if let Some(l) = last(&tree) {
                        set_last(&tree, l.outcome);
                    }
                }
                Ok(_) => {
                    if claim_round() {
                        tauri::async_runtime::block_on(run_round(app.clone(), tree));
                    }
                }
                // Offline or the manifest can't be read: look again soon.
                Err(_) => set_last(&tree, Outcome::Failed { soon: true }),
            }
        }
    }
}

/// Start the scheduler thread, once. Called when the UT99 tab is wired at
/// startup; a launcher built without UT99 never calls it.
#[tauri::command]
pub fn ut99_content_start(app: AppHandle) {
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("ut99-content".into())
        .spawn(move || {
            while !CANCEL.load(Ordering::Relaxed) {
                // A tree with no round of its own yet (a new install,
                // a Reinstall, a switch, going back) is due at once.
                let tree = current_tree(&app);
                if due(last(&tree).as_ref(), Instant::now()) && !RUNNING.load(Ordering::Acquire) {
                    run_tick(&app);
                }
                std::thread::sleep(WAKE);
            }
        });
    if spawned.is_err() {
        STARTED.store(false, Ordering::Release);
    }
}

// ---- texts ---------------------------------------------------------------------

/// Whole MB (2^20) of `bytes`, rounded up.
fn mb(bytes: u64) -> u64 {
    bytes.div_ceil(1024 * 1024)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// When the next try is, as a sentence.
fn retry_words(soon: bool) -> &'static str {
    if soon {
        "Trying again in a minute."
    } else {
        "Trying again in 10 minutes."
    }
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

/// The line after a round, from where the content stands.
fn settled_line(t: &Totals) -> (String, bool) {
    if t.files_missing > 0 {
        let what = if t.maps_missing == t.files_missing {
            plural(t.files_missing, "map", "maps")
        } else {
            plural(t.files_missing, "file", "files")
        };
        return (
            format!("{what} could not be downloaded. {}", retry_words(true)),
            true,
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
        ContentError::NoSpace { .. } | ContentError::SwitchPending => {
            format!("{e} {}", retry_words(true))
        }
        other => format!(
            "Couldn't get PG maps: {other}. {}",
            retry_words(soon_after(other))
        ),
    }
}

/// Show `view` as the line of `tree`.
fn set_view(app: &AppHandle, tree: &Tree, mut view: Ut99ContentView) {
    view.known = true;
    view.generation = tree.as_ref().map_or(0, |t| t.generation);
    *VIEW.lock().unwrap_or_else(PoisonError::into_inner) = Some((tree.clone(), view.clone()));
    let _ = app.emit("ut99-content", view);
}

/// The view stored for `tree`, or "not known yet" when what is stored is
/// about another tree (or nothing is).
fn view_for(stored: Option<&(Tree, Ut99ContentView)>, tree: &Tree) -> Ut99ContentView {
    match stored {
        Some((t, view)) if t == tree => view.clone(),
        _ => Ut99ContentView {
            generation: tree.as_ref().map_or(0, |t| t.generation),
            ..Ut99ContentView::default()
        },
    }
}

fn current_view(tree: &Tree) -> Ut99ContentView {
    view_for(
        VIEW.lock().unwrap_or_else(PoisonError::into_inner).as_ref(),
        tree,
    )
}

fn settled_view(totals: &Totals) -> Ut99ContentView {
    let (line, problem) = settled_line(totals);
    Ut99ContentView {
        line,
        note: other_note(totals),
        problem,
        ..Ut99ContentView::default()
    }
}

fn error_view(e: &ContentError) -> Ut99ContentView {
    Ut99ContentView {
        line: error_line(e),
        problem: true,
        ..Ut99ContentView::default()
    }
}

// ---- rounds --------------------------------------------------------------------

/// The download cache folder of `root`.
fn cache_dir(root: &Path) -> PathBuf {
    CACHE.split('/').fold(root.to_path_buf(), |p, c| p.join(c))
}

fn free_space(dir: &Path) -> Option<u64> {
    ncp_host::disk::available_space(dir)
}

/// Whether a switch or going back at `root` was interrupted and is not
/// finished yet: its journal is there, or can't be looked at. Until recovery
/// finishes it, no content goes into `game` and none is taken from
/// `game.old`: recovery expects every file it carries in exactly one of the
/// two trees, and gives up when it finds one in both.
fn switch_pending(root: &Path) -> bool {
    !matches!(
        std::fs::symlink_metadata(journal_path(root)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

/// The previous build files may be taken from: `game.old` when it is there
/// and no switch is pending ([`switch_pending`]).
fn previous_tree(root: &Path) -> Option<PathBuf> {
    let old = old_dir(root);
    (old.is_dir() && !switch_pending(root)).then_some(old)
}

/// Run `work` with the layout of `root` for the index with `digest`. Every
/// commit asks whether the newest verified manifest, unexpired, still names
/// that digest ([`authorized`]): a caller's own copy of the index, Play's
/// included, places nothing more once it is withdrawn or expired.
fn with_layout<T>(root: &Path, digest: Sha256Digest, work: impl FnOnce(Layout<'_>) -> T) -> T {
    let game = game_dir(root);
    let old = previous_tree(root);
    let cache = cache_dir(root);
    let list_current = move || authorized(&digest);
    let game_running = || game_running_in(root);
    work(Layout {
        game: &game,
        previous: old.as_deref(),
        cache: &cache,
        free_space: &free_space,
        shared_drive: content::same_volume(&game, &cache),
        game_running: &game_running,
        list_current: &list_current,
    })
}

/// Downloads through the app's resumable downloader, from a blocking thread.
/// Stops on [`ROUND_STOP`].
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
        let run = super::log::scope(ncp_net::download_resumable(
            &self.client,
            url,
            size,
            part,
            &ROUND_STOP,
            |d, _| (on_bytes.borrow_mut())(d),
        ));
        match tauri::async_runtime::block_on(run) {
            Ok(()) => Ok(()),
            Err(ncp_net::NetError::Cancelled) => Err(FetchError::Cancelled),
            Err(e) => Err(FetchError::Failed(e.to_string())),
        }
    }
}

/// A fetch that starts only while the round's tree is still the installed
/// one (`current`), whatever the placing gate says; otherwise it stops the
/// round ([`ROUND_STOP`]).
struct WhileCurrent<F, C> {
    inner: F,
    current: C,
}

impl<F: content::Fetch, C: FnMut() -> bool> content::Fetch for WhileCurrent<F, C> {
    fn fetch(
        &mut self,
        url: &str,
        size: u64,
        part: &Path,
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<(), FetchError> {
        if ROUND_STOP.load(Ordering::SeqCst) || !(self.current)() {
            ROUND_STOP.store(true, Ordering::SeqCst);
            return Err(FetchError::Cancelled);
        }
        self.inner.fetch(url, size, part, on_bytes)
    }
}

/// Whether a round started on `started` may place now, with `current`
/// installed: refused for good when the tree is another one or not one the
/// launcher built ([`owner::installed`]), refused while an interrupted
/// switch of its root is not finished ([`switch_pending`]), not now while the
/// game runs.
fn may_place(started: &Tree, current: &Tree, running: bool) -> Result<bool, ContentError> {
    if started != current {
        return Err(ContentError::TreeChanged);
    }
    if let Some(tree) = started {
        if switch_pending(&tree.root) {
            return Err(ContentError::SwitchPending);
        }
        if owner::installed(&tree.root).is_err() {
            return Err(ContentError::NotOurs);
        }
    }
    Ok(!running)
}

/// The gate of a round started on `started` for the index with `digest`:
/// the install slot while the game is closed, the same tree is installed,
/// no switch is pending and the newest manifest still names the index
/// ([`authorized`]), taken per file so Play never waits on a download. The
/// tree and the journal are looked at under the slot, which every switch,
/// Reinstall, going back and recovery also holds.
fn place_gate(
    app: AppHandle,
    started: Tree,
    digest: Sha256Digest,
) -> impl FnMut() -> Result<Option<content::PlaceGuard>, ContentError> {
    move || {
        if !authorized(&digest) {
            return Err(ContentError::ListChanged);
        }
        let Ok(slot) = InstallSlot::claim() else {
            return Ok(None);
        };
        let running = started.as_ref().is_some_and(|t| game_running_in(&t.root));
        if may_place(&started, &current_tree(&app), running)? {
            Ok(Some(Box::new(slot)))
        } else {
            Ok(None)
        }
    }
}

/// Why a round ended early, and when to try again.
struct Stop {
    view: Ut99ContentView,
    outcome: Outcome,
}

impl Stop {
    fn from_error(e: &ContentError) -> Self {
        let outcome = match e {
            ContentError::Cancelled => Outcome::Cancelled,
            other => Outcome::Failed {
                soon: soon_after(other),
            },
        };
        Self {
            view: error_view(e),
            outcome,
        }
    }

    /// The manifest or the index couldn't be fetched (offline, host down):
    /// tried again soon.
    fn offline(why: String) -> Self {
        Self {
            view: Ut99ContentView {
                line: format!("Couldn't get PG maps: {why}. {}", retry_words(true)),
                problem: true,
                ..Ut99ContentView::default()
            },
            outcome: Outcome::Failed { soon: true },
        }
    }
}

/// The index cached for `tree` with `digest`, if any.
fn cached_index(tree: &TreeKey, digest: &Sha256Digest) -> Option<ContentIndex> {
    INDEX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|(t, d, _)| t == tree && d == digest && authorized(d))
        .map(|(_, _, i)| i.clone())
}

/// The verified index of `entry` for `tree`, downloaded (through `fetch`)
/// only when it is not cached for this tree and digest. It is checked
/// against `tree`'s build and kept only when `tree` is still the one
/// installed once it arrived (`current`); a result that comes back after a
/// switch is dropped and the round stops.
async fn load_index<F, Fut>(
    tree: &TreeKey,
    entry: &Artifact,
    fetch: F,
    current: impl Fn() -> Tree,
) -> Result<ContentIndex, Stop>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ncp_net::NetError>>,
{
    if let Some(index) = cached_index(tree, &entry.sha256) {
        return Ok(index);
    }
    let (entry, limit) = match content::index_download_limit(Some(entry)) {
        Ok(Some(found)) => found,
        Ok(None) => unreachable!("an entry was passed"),
        Err(e) => return Err(Stop::from_error(&e)),
    };
    let record = BuildRecord::load(&game_dir(&tree.root)).map_err(|_| Stop {
        view: Ut99ContentView::default(),
        outcome: Outcome::NoInstall,
    })?;
    let bytes = match fetch(entry.url.clone(), limit).await {
        Ok(bytes) => bytes,
        Err(ncp_net::NetError::ResponseTooLarge { .. }) => {
            return Err(Stop::from_error(&ContentError::IndexTooLarge {
                max: limit,
            }))
        }
        Err(e) => return Err(Stop::offline(e.to_string())),
    };
    let index =
        content::verify_index(entry, &bytes, &record.files).map_err(|e| Stop::from_error(&e))?;
    let mut cached = INDEX.lock().unwrap_or_else(PoisonError::into_inner);
    // Kept only for the tree still installed and while the newest manifest
    // still names this index: a slow fetch must not bring back one a newer
    // manifest withdrew.
    if !authorized(&entry.sha256) {
        return Err(Stop::from_error(&ContentError::ListChanged));
    }
    if current().as_ref() != Some(tree) {
        return Err(Stop::from_error(&ContentError::TreeChanged));
    }
    *cached = Some((tree.clone(), entry.sha256, index.clone()));
    Ok(index)
}

/// Fetch the index over the network, the request ending after
/// [`METADATA_TIMEOUT`].
async fn fetch_index(url: String, limit: u64) -> Result<Vec<u8>, ncp_net::NetError> {
    fetch_index_within(url, limit, METADATA_TIMEOUT).await
}

/// [`fetch_index`], the request ending after `timeout`.
async fn fetch_index_within(
    url: String,
    limit: u64,
    timeout: Duration,
) -> Result<Vec<u8>, ncp_net::NetError> {
    let client = metadata_client(timeout)?;
    super::log::scope(ncp_net::fetch_bytes(&client, &url, limit)).await
}

/// What a fresh install downloads of PG's content: the zip of every file the
/// index names (each [`content::ContentFile::download`]), all of which a new
/// tree lacks. Neither the plain file sizes nor the index itself.
fn zip_bytes(index: &ContentIndex) -> u64 {
    index.files.iter().fold(0, |total: u64, file| {
        total.saturating_add(file.download.size_bytes)
    })
}

/// The bytes of [`zip_bytes`] already known for the index with `digest`,
/// from an earlier sizing or the index a round verified (for any tree).
fn known_fresh_bytes(digest: &Sha256Digest) -> Option<u64> {
    let sized = *FRESH.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, bytes)) = sized.filter(|(d, _)| d == digest) {
        return Some(bytes);
    }
    let bytes = INDEX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|(_, d, _)| d == digest)
        .map(|(_, _, index)| zip_bytes(index))?;
    *FRESH.lock().unwrap_or_else(PoisonError::into_inner) = Some((*digest, bytes));
    Some(bytes)
}

/// Download bytes of PG's content for a fresh install from the manifest's
/// content `entry`: `Some(0)` when the manifest names no index, `None` when
/// the size is not known. Answered from what is cached for the index's
/// digest; otherwise, only when `may_fetch`, the index is downloaded
/// (bounded by [`FRESH_TIMEOUT`]) and checked against the signed digest.
/// Every failure is `None`; nothing is retried here, the next check tries
/// again.
///
/// No installed tree is needed, so the index is checked without the stock
/// names of a build (see [`content::verify_index`]): the rounds check those
/// once a tree exists.
pub(super) async fn fresh_install_bytes(entry: Option<&Artifact>, may_fetch: bool) -> Option<u64> {
    fresh_install_bytes_with(entry, may_fetch, fetch_index_quick).await
}

/// [`fresh_install_bytes`] with the index downloaded through `fetch`.
async fn fresh_install_bytes_with<F, Fut>(
    entry: Option<&Artifact>,
    may_fetch: bool,
    fetch: F,
) -> Option<u64>
where
    F: FnOnce(String, u64) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ncp_net::NetError>>,
{
    let Some(entry) = entry else {
        return Some(0);
    };
    if let Some(bytes) = known_fresh_bytes(&entry.sha256) {
        return Some(bytes);
    }
    if !may_fetch {
        return None;
    }
    let (entry, limit) = match content::index_download_limit(Some(entry)) {
        Ok(found) => found?,
        Err(e) => {
            tracing::warn!(error = %e, "PG content index not sized");
            return None;
        }
    };
    let index = match fetch(entry.url.clone(), limit).await {
        Ok(bytes) => content::verify_index(entry, &bytes, &BTreeSet::new()),
        Err(e) => {
            tracing::warn!(error = %e, "PG content index not sized");
            return None;
        }
    };
    let index = index
        .inspect_err(|e| tracing::warn!(error = %e, "PG content index not sized"))
        .ok()?;
    let bytes = zip_bytes(&index);
    *FRESH.lock().unwrap_or_else(PoisonError::into_inner) = Some((entry.sha256, bytes));
    Some(bytes)
}

/// Fetch the index over the network with [`FRESH_TIMEOUT`] for the whole
/// request, so a slow host cannot hold the tab's manifest check.
async fn fetch_index_quick(url: String, limit: u64) -> Result<Vec<u8>, ncp_net::NetError> {
    let client = ncp_net::Client::with_config(ncp_net::ClientConfig {
        request_timeout: FRESH_TIMEOUT,
        connect_timeout: FRESH_TIMEOUT,
        ..ncp_net::ClientConfig::default()
    })?;
    super::log::scope(ncp_net::fetch_bytes(&client, &url, limit)).await
}

/// One round: index, downloads, then placing if the game is closed.
async fn round(app: &AppHandle, tree: &Tree) -> Result<(Outcome, Ut99ContentView), Stop> {
    let none = || Stop {
        view: Ut99ContentView::default(),
        outcome: Outcome::NoInstall,
    };
    let key = tree.as_ref().ok_or_else(none)?;
    if !begin_round(key.generation) {
        return Err(Stop::from_error(&round_stopped()));
    }
    let root = key.root.clone();
    owner::installed(&root).map_err(|_| none())?;
    // Checked again under the install slot before anything is placed.
    if switch_pending(&root) {
        return Err(Stop::from_error(&ContentError::SwitchPending));
    }
    // Both waits end at once when the launcher closes or the tree changes.
    let entry = in_round(
        async { content_entry(app).await.map_err(Stop::offline) },
        key.generation,
    )
    .await?;
    let Some(entry) = entry else {
        return Ok((Outcome::NoContent, Ut99ContentView::default()));
    };
    let index = in_round(
        load_index(key, &entry, fetch_index, || current_tree(app)),
        key.generation,
    )
    .await?;
    let digest = entry.sha256;
    let client = ncp_net::Client::new().map_err(|e| Stop::offline(e.to_string()))?;
    let app_p = app.clone();
    let tree_p = tree.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app_t = app_p.clone();
        let tree_t = tree_p.clone();
        let mut fetch = WhileCurrent {
            inner: NetFetch { client },
            current: move || current_tree(&app_t) == tree_t,
        };
        let mut on_progress = |p: &Progress| {
            if p.files_done < p.files_total {
                set_view(
                    &app_p,
                    &tree_p,
                    Ut99ContentView {
                        line: progress_line(p),
                        busy: true,
                        done: p.bytes_done,
                        total: p.bytes_total,
                        ..Ut99ContentView::default()
                    },
                );
            }
        };
        let mut gate = place_gate(app_p.clone(), tree_p.clone(), digest);
        with_layout(&root, digest, |layout| {
            content::download(
                &index,
                layout,
                &mut fetch,
                &ROUND_STOP,
                &mut on_progress,
                &mut gate,
            )
            .inspect(super::log::content_downloaded)
            .and_then(|_| content::totals(&index, layout))
        })
        .map(|t| (outcome_of(digest, &t), settled_view(&t)))
        .map_err(|e| match e {
            // The round's own stop: the launcher closes or the tree changed.
            ContentError::Cancelled => Stop::from_error(&round_stopped()),
            other => Stop::from_error(&other),
        })
    })
    .await
    .map_err(|e| Stop::offline(e.to_string()))?
}

/// Take the one-round latch.
fn claim_round() -> bool {
    RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

/// Run a round (the latch is held), record how it ended, show it, and
/// release the latch.
async fn run_round(app: AppHandle, tree: Tree) {
    let mut busy = current_view(&tree);
    busy.busy = true;
    set_view(&app, &tree, busy);
    let (outcome, view) = match round(&app, &tree).await {
        Ok(done) => done,
        Err(stop) => (stop.outcome, stop.view),
    };
    tracing::info!(outcome = ?outcome, line = %view.line, note = %view.note, "PG content round ended");
    // A round whose tree was replaced meanwhile says nothing: its line would
    // be about the old tree. The new tree has no round yet, so the next
    // tick starts one at once.
    if outcome != Outcome::Cancelled && current_tree(&app) == tree {
        set_view(&app, &tree, view);
    }
    set_last(&tree, outcome);
    RUNNING.store(false, Ordering::Release);
}

/// Place what is downloaded right before Play starts the game. The caller
/// holds the install slot. Never fails the start: a problem only shows in
/// the status line.
pub(super) fn place_before_play(app: &AppHandle, root: &Path, slot: &InstallSlot) {
    let tree = Some(tree_key(root, GENERATION.load(Ordering::Acquire)));
    // Only an index checked against the tree installed now (compared under
    // the slot the caller holds).
    let Some((_, digest, index)) = INDEX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .filter(|(t, d, _)| Some(t) == tree.as_ref() && authorized(d))
    else {
        return;
    };
    if RUNNING.load(Ordering::Acquire) {
        // A round is running and places what it downloads itself.
        return;
    }
    let _held = slot;
    if game_running_in(root) || switch_pending(root) {
        return;
    }
    match with_layout(root, digest, |layout| {
        content::place(&index, layout, &CANCEL).inspect(super::log::content_placed)
    }) {
        Ok(placed) => {
            set_last(&tree, outcome_of(digest, &placed.totals));
            set_view(app, &tree, settled_view(&placed.totals));
        }
        Err(e) => {
            set_last(&tree, Stop::from_error(&e).outcome);
            set_view(app, &tree, error_view(&e));
        }
    }
}

/// `read` with the last verified index of the tree whose game folder is
/// `game` (`None` before one is loaded for it).
pub(super) fn with_index<T>(game: &Path, read: impl FnOnce(Option<&ContentIndex>) -> T) -> T {
    let tree = tree_of_game(game);
    read(
        INDEX
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|(t, d, _)| *t == tree && authorized(d))
            .map(|(_, _, i)| i),
    )
}

/// Where PG's maps stand, as last worked out for the installed tree; "not
/// known yet" (`known: false`) when nothing was worked out for it. No
/// network; reads the state file and the build record's metadata.
#[tauri::command]
pub fn ut99_content_status(app: AppHandle) -> Ut99ContentView {
    current_view(&current_tree(&app))
}

/// What a due tick would do, now, in the background; returns at once. The
/// tab calls it whenever it shows an installed game, after its own manifest
/// check (which the round then reuses).
#[tauri::command]
pub fn ut99_content_sync(app: AppHandle) -> Ut99ContentView {
    if !RUNNING.load(Ordering::Acquire) {
        let app_t = app.clone();
        tauri::async_runtime::spawn_blocking(move || run_tick(&app_t));
    }
    current_view(&current_tree(&app))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ut99::stalled;

    fn totals() -> Totals {
        Totals {
            files: 103,
            maps: 61,
            files_in_game: 103,
            maps_in_game: 61,
            ..Totals::default()
        }
    }

    fn digest(b: u8) -> Sha256Digest {
        Sha256Digest::from_bytes([b; 32])
    }

    // ---- scheduling ----

    #[test]
    fn the_first_round_is_due_at_once_and_a_full_one() {
        assert!(due(None, Instant::now()));
        assert_eq!(
            tick_action(None, || panic!("looked for the game")),
            Tick::Round
        );
    }

    #[test]
    fn a_settled_round_waits_calm_and_then_only_checks_the_manifest() {
        let at = Instant::now();
        let l = Last {
            outcome: Outcome::UpToDate(digest(1)),
            at,
            tree: None,
        };
        assert!(!due(Some(&l), at + CALM - Duration::from_secs(1)));
        assert!(due(Some(&l), at + CALM));
        assert_eq!(
            tick_action(Some(&l.outcome), || panic!("looked for the game")),
            Tick::RoundIfNew(Some(digest(1)))
        );
        assert_eq!(
            tick_action(Some(&Outcome::NoContent), || panic!()),
            Tick::RoundIfNew(None)
        );
    }

    #[test]
    fn network_errors_short_space_and_failed_files_retry_soon() {
        let at = Instant::now();
        for outcome in [Outcome::Failed { soon: true }, Outcome::Missing] {
            let l = Last {
                outcome: outcome.clone(),
                at,
                tree: None,
            };
            assert!(!due(Some(&l), at + SOON - Duration::from_secs(1)));
            assert!(due(Some(&l), at + SOON));
            assert_eq!(tick_action(Some(&outcome), || panic!()), Tick::Round);
        }
        assert!(soon_after(&ContentError::NoSpace { needed: 2, free: 1 }));
        assert!(!soon_after(&ContentError::IndexDigestMismatch));
        assert_eq!(next_delay(&Outcome::Failed { soon: false }), CALM);
        assert_eq!(
            Stop::offline("timed out".into()).outcome,
            Outcome::Failed { soon: true }
        );
        assert_eq!(
            Stop::from_error(&ContentError::NoSpace { needed: 2, free: 1 }).outcome,
            Outcome::Failed { soon: true }
        );
    }

    #[test]
    fn waiting_files_are_placed_soon_after_the_game_closes() {
        assert_eq!(next_delay(&Outcome::Waiting), SOON);
        assert_eq!(tick_action(Some(&Outcome::Waiting), || true), Tick::Skip);
        assert_eq!(tick_action(Some(&Outcome::Waiting), || false), Tick::Round);
    }

    #[test]
    fn no_install_is_looked_at_calmly_and_cancel_stops() {
        assert_eq!(next_delay(&Outcome::NoInstall), CALM);
        assert_eq!(
            tick_action(Some(&Outcome::NoInstall), || panic!()),
            Tick::Round
        );
        assert_eq!(
            tick_action(Some(&Outcome::Cancelled), || panic!()),
            Tick::Skip
        );
    }

    #[test]
    fn the_outcome_follows_where_the_files_stand() {
        let t = totals();
        assert_eq!(outcome_of(digest(2), &t), Outcome::UpToDate(digest(2)));
        let mut waiting = t.clone();
        waiting.files_ready = 2;
        assert_eq!(outcome_of(digest(2), &waiting), Outcome::Waiting);
        let mut missing = t;
        missing.files_missing = 1;
        assert_eq!(outcome_of(digest(2), &missing), Outcome::Missing);
        // A missing file is never left to sit: it is tried again soon.
        assert_eq!(next_delay(&Outcome::Missing), SOON);
    }

    // ---- which tree ----

    fn tree_at(dir: &Path) -> PathBuf {
        let root = dir.to_path_buf();
        std::fs::create_dir_all(game_dir(&root)).unwrap();
        BuildRecord {
            tag: "v469f-rc7".to_string(),
            arch: ncp_manifest::ut99::Arch::WindowsAmd64,
            sha256: digest(1),
            files: BTreeSet::new(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
        }
        .save(&game_dir(&root))
        .unwrap();
        root
    }

    fn stamp(root: &Path, secs: u64) {
        let f = std::fs::File::options()
            .write(true)
            .open(game_dir(root).join(RECORD_FILE))
            .unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn the_tree_key_changes_with_the_tree_and_the_generation() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = tree_at(dir.path());
        stamp(&root, 1_000);
        let before = tree_key(&root, 3);
        assert_eq!(
            tree_key(&root, 3),
            before,
            "an untouched tree keeps its key"
        );
        // A Reinstall or an update writes a new record.
        stamp(&root, 2_000);
        assert_ne!(tree_key(&root, 3), before);
        // Going back swaps in another folder with its own record.
        let other = tree_at(&dir.path().join("elsewhere"));
        stamp(&other, 1_000);
        assert_ne!(tree_key(&other, 3), tree_key(&root, 3));
        // The tab said the tree changed.
        assert_ne!(tree_key(&root, 4), tree_key(&root, 3));
    }

    #[test]
    fn the_status_of_another_tree_is_not_known_yet() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = tree_at(dir.path());
        stamp(&root, 1_000);
        let old = Some(tree_key(&root, 0));
        let up_to_date = Ut99ContentView {
            line: "PG maps: up to date (61 maps)".into(),
            known: true,
            ..Ut99ContentView::default()
        };
        let stored = (old.clone(), up_to_date.clone());
        assert_eq!(view_for(Some(&stored), &old), up_to_date);

        stamp(&root, 2_000);
        let new = Some(tree_key(&root, 0));
        let shown = view_for(Some(&stored), &new);
        assert!(!shown.known);
        assert!(shown.line.is_empty());
        let bumped = Some(tree_key(&root, 1));
        assert_eq!(view_for(Some(&stored), &bumped).generation, 1);
        assert!(!view_for(Some(&stored), &bumped).known);
        assert!(!view_for(None, &new).known);
        assert!(!view_for(Some(&stored), &None).known);
    }

    #[test]
    fn a_new_tree_gets_a_full_round_at_once() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = tree_at(dir.path());
        stamp(&root, 1_000);
        let old = Some(tree_key(&root, 0));
        let settled = Last {
            outcome: Outcome::UpToDate(digest(1)),
            at: Instant::now(),
            tree: old.clone(),
        };
        assert!(last_for(Some(&settled), &old).is_some());
        stamp(&root, 2_000);
        let new = Some(tree_key(&root, 0));
        let last = last_for(Some(&settled), &new);
        assert!(last.is_none());
        assert!(due(last, Instant::now()));
        assert_eq!(
            tick_action(last.map(|l| &l.outcome), || panic!("looked for the game")),
            Tick::Round
        );
    }

    #[test]
    fn a_tree_change_makes_the_next_tick_a_full_round_with_the_same_index() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let root = tree_at(dir.path());
        stamp(&root, 1_000);
        let tree = Some(tree_key(&root, GENERATION.load(Ordering::Acquire)));
        set_last(&tree, Outcome::UpToDate(digest(1)));
        assert_eq!(
            tick_action(last(&tree).as_ref().map(|l| &l.outcome), || false),
            Tick::RoundIfNew(Some(digest(1)))
        );
        // A Reinstall whose record looks the same on disk: the switch's own
        // call still makes the next tick a full round, at once.
        tree_changed();
        let now = Some(tree_key(&root, GENERATION.load(Ordering::Acquire)));
        let last = last(&now);
        assert!(last.is_none());
        assert!(due(last.as_ref(), Instant::now()));
        assert_eq!(
            tick_action(last.as_ref().map(|l| &l.outcome), || false),
            Tick::Round
        );
        assert!(!current_view(&now).known);
    }

    #[test]
    fn a_tree_change_stops_the_running_round_and_an_old_tree_never_begins_one() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let generation = GENERATION.load(Ordering::SeqCst);
        assert!(begin_round(generation));
        assert!(!ROUND_STOP.load(Ordering::SeqCst));
        let now = tree_changed();
        // The running round's download and its next file both stop.
        assert!(ROUND_STOP.load(Ordering::SeqCst));
        assert!(matches!(round_stopped(), ContentError::TreeChanged));
        // A round taken for the tree before never starts; one for the new
        // tree does.
        assert!(!begin_round(generation));
        assert!(ROUND_STOP.load(Ordering::SeqCst));
        assert!(begin_round(now));
        assert!(!ROUND_STOP.load(Ordering::SeqCst));
    }

    /// Counts the files it is asked for.
    struct Counting(usize);

    impl content::Fetch for Counting {
        fn fetch(
            &mut self,
            _url: &str,
            _size: u64,
            _part: &Path,
            _on_bytes: &mut dyn FnMut(u64),
        ) -> Result<(), FetchError> {
            self.0 += 1;
            Ok(())
        }
    }

    #[test]
    fn no_file_is_fetched_once_the_rounds_tree_is_not_installed() {
        use content::Fetch as _;
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(begin_round(GENERATION.load(Ordering::SeqCst)));
        let installed = std::cell::Cell::new(true);
        let mut fetch = WhileCurrent {
            inner: Counting(0),
            current: || installed.get(),
        };
        let part = Path::new("unused.part");
        assert!(fetch
            .fetch("https://x.test/a", 1, part, &mut |_| {})
            .is_ok());
        // Replaced while the placing gate is not even asked (the game runs).
        installed.set(false);
        assert!(matches!(
            fetch.fetch("https://x.test/b", 1, part, &mut |_| {}),
            Err(FetchError::Cancelled)
        ));
        assert!(ROUND_STOP.load(Ordering::SeqCst));
        // It stays stopped for the rest of the round.
        installed.set(true);
        assert!(matches!(
            fetch.fetch("https://x.test/c", 1, part, &mut |_| {}),
            Err(FetchError::Cancelled)
        ));
        assert_eq!(fetch.inner.0, 1);
    }

    /// Serialises the tests that use the module's statics.
    static GLOBALS: Mutex<()> = Mutex::new(());

    /// SHA-256 of `bytes`, through the downloader's own hasher.
    fn digest_of(dir: &Path, bytes: &[u8]) -> Sha256Digest {
        let path = dir.join("index.json");
        std::fs::write(&path, bytes).unwrap();
        tauri::async_runtime::block_on(ncp_net::hash_file(&path, |_, _| {})).unwrap()
    }

    /// A tree with a real build record, and an index for it with its entry.
    fn tree_with_index(dir: &Path) -> (TreeKey, Artifact, Vec<u8>) {
        let root = dir.to_path_buf();
        std::fs::create_dir_all(game_dir(&root)).unwrap();
        BuildRecord {
            tag: "v469f-rc7".into(),
            arch: ncp_manifest::ut99::Arch::WindowsAmd64,
            sha256: digest(9),
            files: ["System/Botpack.u".to_string()].into_iter().collect(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
        }
        .save(&game_dir(&root))
        .unwrap();
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-18T09:00:00Z",
            "groups": [],
            "files": []
        }))
        .unwrap();
        let entry = Artifact {
            url: "https://launcher.test/ut99/content/index/0.json".into(),
            sha256: digest_of(dir, &bytes),
            size_bytes: bytes.len() as u64,
        };
        (tree_key(&root, 0), entry, bytes)
    }

    #[test]
    fn an_index_that_arrives_after_a_tree_change_is_dropped() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let (tree, entry, bytes) = tree_with_index(dir.path());
        *INDEX.lock().unwrap() = None;

        // The fetch is slow; the tree is replaced while it runs.
        let changed = AtomicBool::new(false);
        let replaced = tree_key(&tree.root, 1);
        let current = || {
            Some(if changed.load(Ordering::Acquire) {
                replaced.clone()
            } else {
                tree.clone()
            })
        };
        let slow = |_url: String, _limit: u64| {
            let body = bytes.clone();
            let changed = &changed;
            async move {
                changed.store(true, Ordering::Release);
                Ok(body)
            }
        };
        let late = tauri::async_runtime::block_on(load_index(&tree, &entry, slow, current));
        let Err(stop) = late else {
            panic!("the late index is not used");
        };
        assert_eq!(stop.outcome, Outcome::Failed { soon: true });
        assert!(
            INDEX.lock().unwrap().is_none(),
            "the late index is not kept"
        );
        assert!(cached_index(&tree, &entry.sha256).is_none());
        assert!(cached_index(&replaced, &entry.sha256).is_none());

        // The same fetch without a change is kept, for that tree only, while
        // the newest manifest names it.
        let future = Utc::now() + chrono::Duration::days(30);
        *MANIFEST.lock().unwrap() = None;
        note_manifest(Some(&entry), 5, future);
        let quick = |_url: String, _limit: u64| {
            let body = bytes.clone();
            async move { Ok(body) }
        };
        let kept =
            tauri::async_runtime::block_on(load_index(&tree, &entry, quick, || Some(tree.clone())));
        assert!(kept.is_ok());
        assert!(cached_index(&tree, &entry.sha256).is_some());
        assert!(cached_index(&replaced, &entry.sha256).is_none());

        // An older manifest changes nothing; a newer one without the index
        // drops it.
        note_manifest(None, 4, future);
        assert!(cached_index(&tree, &entry.sha256).is_some());
        note_manifest(None, 6, future);
        assert!(INDEX.lock().unwrap().is_none());
        assert!(!authorized(&entry.sha256));

        // An expired manifest authorises nothing.
        note_manifest(Some(&entry), 7, Utc::now() - chrono::Duration::seconds(1));
        assert!(!authorized(&entry.sha256));
        *MANIFEST.lock().unwrap() = None;
        *INDEX.lock().unwrap() = None;
    }

    /// Waits, at most a few seconds, until a wait is pending on a stop, or a
    /// tree change from another test (the install tests make some) already
    /// ended the round of `generation`.
    fn until_waiting(generation: u64) {
        let start = Instant::now();
        while WAITS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
            && GENERATION.load(Ordering::SeqCst) == generation
        {
            assert!(start.elapsed() < Duration::from_secs(10), "nothing waits");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn an_index_request_that_stops_sending_gives_up_at_the_deadline() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let (tree, entry, _) = tree_with_index(dir.path());
        *INDEX.lock().unwrap() = None;
        let (base, served) = stalled::server();
        let deadline = Duration::from_millis(300);
        let (result, took) = stalled::within(Duration::from_secs(10), move || {
            let fetch = |_url: String, limit: u64| {
                fetch_index_within(format!("{base}/index.json"), limit, deadline)
            };
            tauri::async_runtime::block_on(load_index(&tree, &entry, fetch, || Some(tree.clone())))
        });
        let Err(stop) = result else {
            panic!("a stalled index is not used");
        };
        println!("after {took:?}: {}", stop.view.line);
        assert!(took >= deadline, "gave up after {took:?}");
        assert_eq!(served.load(Ordering::SeqCst), 1);
        // The plain network failure: tried again soon.
        assert_eq!(stop.outcome, Outcome::Failed { soon: true });
        assert!(stop.view.line.starts_with("Couldn't get PG maps: "));
        assert!(stop.view.line.ends_with(retry_words(true)));
        assert!(INDEX.lock().unwrap().is_none());
    }

    #[test]
    fn a_tree_change_ends_a_stalled_index_request_at_once() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let (tree, entry, _) = tree_with_index(dir.path());
        *INDEX.lock().unwrap() = None;
        let (base, served) = stalled::server();
        let generation = GENERATION.load(Ordering::SeqCst);
        let waiting = stalled::started(move || {
            // A deadline far past the test's limits: only the tree change can
            // end this wait.
            let fetch = |_url: String, limit: u64| {
                fetch_index_within(
                    format!("{base}/index.json"),
                    limit,
                    Duration::from_secs(600),
                )
            };
            let load = load_index(&tree, &entry, fetch, || Some(tree.clone()));
            tauri::async_runtime::block_on(in_round(load, generation))
        });
        stalled::until_served(&served, 1, Duration::from_secs(10));
        until_waiting(generation);
        tree_changed();
        let (result, took) = waiting
            .recv_timeout(Duration::from_secs(5))
            .expect("the wait did not end on the tree change");
        let Err(stop) = result else {
            panic!("an index for the old tree is not used");
        };
        println!("ended after {took:?}: {}", stop.view.line);
        assert_eq!(stop.outcome, Outcome::Failed { soon: true });
        assert_eq!(stop.view.line, error_line(&ContentError::TreeChanged));
        // Nothing of the old tree's wait is left.
        assert!(WAITS.lock().unwrap().is_empty());
    }

    #[test]
    fn a_closing_launcher_ends_a_wait_that_receives_nothing() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let generation = GENERATION.load(Ordering::SeqCst);
        let waiting = stalled::started(move || {
            let nothing = std::future::pending::<Result<(), Stop>>();
            tauri::async_runtime::block_on(in_round(nothing, generation))
        });
        until_waiting(generation);
        cancel();
        let ended = waiting.recv_timeout(Duration::from_secs(5));
        // The flags are the whole test binary's: cleared for the other tests.
        CANCEL.store(false, Ordering::SeqCst);
        ROUND_STOP.store(false, Ordering::SeqCst);
        let (result, _) = ended.expect("the wait did not end on closing");
        let Err(stop) = result else {
            panic!("the wait ended without a stop");
        };
        // A tree change from another test may have ended it first.
        assert!(
            stop.outcome == Outcome::Cancelled || GENERATION.load(Ordering::SeqCst) != generation
        );
        assert!(WAITS.lock().unwrap().is_empty());
    }

    #[test]
    fn every_commit_asks_whether_the_list_is_still_approved_now() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::TempDir::new().unwrap();
        let (tree, entry, _) = tree_with_index(dir.path());
        let ask = || with_layout(&tree.root, entry.sha256, |l| (l.list_current)());
        let future = Utc::now() + chrono::Duration::days(30);
        *MANIFEST.lock().unwrap() = None;
        assert!(!ask(), "no verified manifest names it");
        note_manifest(Some(&entry), 5, future);
        assert!(ask());
        // Withdrawn by a newer manifest.
        note_manifest(None, 6, future);
        assert!(!ask());
        // Named again, but expired.
        note_manifest(Some(&entry), 7, Utc::now() - chrono::Duration::seconds(1));
        assert!(!ask());
        // A batch that holds its own copy of the list, as Play does: the
        // answer is the one of the moment each commit asks, not of the
        // moment the batch began.
        note_manifest(Some(&entry), 8, future);
        let answers = with_layout(&tree.root, entry.sha256, |l| {
            let first = (l.list_current)();
            note_manifest(None, 9, future);
            (first, (l.list_current)())
        });
        assert_eq!(answers, (true, false));
        // Expired between two commits: the clock passes the manifest's
        // expiry, stood for by moving the expiry behind the clock.
        note_manifest(Some(&entry), 10, future);
        let answers = with_layout(&tree.root, entry.sha256, |l| {
            let first = (l.list_current)();
            if let Some(kept) = MANIFEST.lock().unwrap().as_mut() {
                kept.expires_at = Utc::now() - chrono::Duration::seconds(1);
            }
            (first, (l.list_current)())
        });
        assert_eq!(answers, (true, false));
        *MANIFEST.lock().unwrap() = None;
        *INDEX.lock().unwrap() = None;
    }

    #[test]
    fn placing_stops_for_good_once_the_tree_is_another_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = tree_at(dir.path());
        stamp(&root, 1_000);
        let started = Some(tree_key(&root, 0));
        assert!(may_place(&started, &started, false).unwrap());
        assert!(!may_place(&started, &started, true).unwrap());
        // A Reinstall wrote a new record; or the tab said the tree changed.
        stamp(&root, 2_000);
        let now = Some(tree_key(&root, 0));
        for current in [
            now,
            Some(tree_key(&root, 0)).map(|t| TreeKey { generation: 5, ..t }),
            None,
        ] {
            assert!(matches!(
                may_place(&started, &current, false),
                Err(ContentError::TreeChanged)
            ));
        }
        assert_eq!(
            Stop::from_error(&ContentError::TreeChanged).outcome,
            Outcome::Failed { soon: true }
        );
    }

    #[test]
    fn nothing_is_placed_or_taken_from_the_old_build_while_a_switch_is_pending() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = tree_at(dir.path());
        std::fs::create_dir_all(old_dir(&root)).unwrap();
        stamp(&root, 1_000);
        let started = Some(tree_key(&root, 0));
        let listed = digest(0);
        let previous =
            |root: &Path| with_layout(root, listed, |l| l.previous.map(Path::to_path_buf));
        assert!(!switch_pending(&root));
        assert_eq!(previous(&root), Some(old_dir(&root)));
        assert!(may_place(&started, &started, false).unwrap());
        // A switch stopped after the new build became `game` and before the
        // player's files were carried over from `game.old`: its journal is
        // still there. Placing a file from `game.old` now would leave it in
        // both trees, which recovery refuses to sort out.
        std::fs::write(journal_path(&root), b"{}").unwrap();
        assert!(switch_pending(&root));
        assert_eq!(previous(&root), None, "game.old is not a source");
        for running in [false, true] {
            assert!(matches!(
                may_place(&started, &started, running),
                Err(ContentError::SwitchPending)
            ));
        }
        assert_eq!(
            Stop::from_error(&ContentError::SwitchPending).outcome,
            Outcome::Failed { soon: true }
        );
        assert_eq!(
            error_line(&ContentError::SwitchPending),
            "PG maps wait until the interrupted game update is finished. Trying again in a minute."
        );
        // Recovery finished and removed the journal: placing goes on.
        std::fs::remove_file(journal_path(&root)).unwrap();
        assert!(may_place(&started, &started, false).unwrap());
        assert_eq!(previous(&root), Some(old_dir(&root)));
    }

    #[test]
    fn nothing_is_placed_into_a_game_the_launcher_did_not_build() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = tree_at(dir.path());
        let started = Some(tree_key(&root, 0));
        assert!(may_place(&started, &started, false).unwrap());
        // Someone else's tree in its place: no record of the launcher's.
        std::fs::write(game_dir(&root).join(RECORD_FILE), b"{}").unwrap();
        let started = Some(tree_key(&root, 0));
        for running in [false, true] {
            assert!(matches!(
                may_place(&started, &started, running),
                Err(ContentError::NotOurs)
            ));
        }
        std::fs::remove_file(game_dir(&root).join(RECORD_FILE)).unwrap();
        let started = Some(tree_key(&root, 0));
        assert!(matches!(
            may_place(&started, &started, false),
            Err(ContentError::NotOurs)
        ));
        assert_eq!(
            Stop::from_error(&ContentError::NotOurs).outcome,
            Outcome::Failed { soon: false }
        );
    }

    // ---- texts ----

    #[test]
    fn up_to_date_counts_maps() {
        assert_eq!(
            settled_line(&totals()),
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
    fn waiting_and_failed_rounds_say_when_they_try_again() {
        let mut t = totals();
        t.files_in_game = 100;
        t.files_ready = 3;
        assert_eq!(
            settled_line(&t).0,
            "PG maps: 3 files ready. They go into your game when it is closed."
        );
        t.files_ready = 0;
        t.files_missing = 1;
        t.maps_missing = 1;
        assert_eq!(
            settled_line(&t),
            (
                "1 map could not be downloaded. Trying again in a minute.".to_string(),
                true
            )
        );
        t.files_missing = 3;
        assert_eq!(
            settled_line(&t).0,
            "3 files could not be downloaded. Trying again in a minute."
        );
        assert_eq!(
            error_line(&ContentError::IndexDigestMismatch),
            "Couldn't get PG maps: the PG maps list does not match the signed manifest. Trying again in 10 minutes."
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
            "Not enough free disk space for PG maps: about 600 MB needed, 100 MB free. Trying again in a minute."
        );
    }

    // ---- sizing a fresh install ----

    /// An index of one map and one add-on, its entry, and its bytes. Plain
    /// sizes, zip sizes and the index's own size all differ.
    fn sized_index(dir: &Path) -> (Artifact, Vec<u8>) {
        let file = |path: &str, plain: u64, zip: u64, n: u8| {
            serde_json::json!({
                "path": path,
                "guid": "0123456789abcdef0123456789abcdef",
                "sha256": digest(n).to_string(),
                "size_bytes": plain,
                "download": {
                    "url": format!("https://launcher.test/ut99/content/{n}.zip"),
                    "sha256": digest(n + 100).to_string(),
                    "size_bytes": zip
                },
                "groups": ["ctf"]
            })
        };
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-18T09:00:00Z",
            "groups": [{ "id": "ctf", "label": "CTF" }],
            "files": [
                file("Maps/CTF-Test.unr", 9_000_000, 3_000_000, 1),
                // A package named like a stock file of some build: sizing
                // has no tree to check it against, so it still counts.
                file("System/Botpack.u", 2_000_000, 700_000, 2)
            ]
        }))
        .unwrap();
        let entry = Artifact {
            url: "https://launcher.test/ut99/content/index/1.json".into(),
            sha256: digest_of(dir, &bytes),
            size_bytes: bytes.len() as u64,
        };
        (entry, bytes)
    }

    fn clear_sizes() {
        *FRESH.lock().unwrap() = None;
        *INDEX.lock().unwrap() = None;
    }

    fn never(_url: String, _limit: u64) -> std::future::Ready<Result<Vec<u8>, ncp_net::NetError>> {
        panic!("no fetch expected")
    }

    #[test]
    fn fresh_content_is_the_zips_of_every_file_fetched_once() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        clear_sizes();
        let dir = tempfile::TempDir::new().unwrap();
        let (entry, bytes) = sized_index(dir.path());
        let limit_seen = Mutex::new(0);
        let fetch = |_url: String, limit: u64| {
            *limit_seen.lock().unwrap() = limit;
            let body = bytes.clone();
            async move { Ok(body) }
        };
        let sized =
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&entry), true, fetch));
        assert_eq!(
            sized,
            Some(3_700_000),
            "zip sizes, not plain or index sizes"
        );
        assert_eq!(*limit_seen.lock().unwrap(), entry.size_bytes);
        // Known now: no second fetch, even where fetching is not allowed.
        for may_fetch in [true, false] {
            assert_eq!(
                tauri::async_runtime::block_on(fresh_install_bytes_with(
                    Some(&entry),
                    may_fetch,
                    never
                )),
                Some(3_700_000)
            );
        }
        // Another index is not answered from it.
        let other = Artifact {
            sha256: digest(7),
            ..entry
        };
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&other), false, never)),
            None
        );
        clear_sizes();
    }

    #[test]
    fn fresh_content_without_an_index_is_zero_and_unknown_without_a_fetch() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        clear_sizes();
        let dir = tempfile::TempDir::new().unwrap();
        let (entry, _) = sized_index(dir.path());
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(None, true, never)),
            Some(0)
        );
        // An installed tab's refresh: nothing cached, nothing fetched.
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&entry), false, never)),
            None
        );
    }

    #[test]
    fn fresh_content_is_unknown_when_the_index_fails_and_is_tried_again() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        clear_sizes();
        let dir = tempfile::TempDir::new().unwrap();
        let (entry, bytes) = sized_index(dir.path());
        let offline = |_url: String, _limit: u64| async { Err(ncp_net::NetError::Cancelled) };
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&entry), true, offline)),
            None
        );
        // Bytes that are not the signed index.
        let mut tampered = bytes.clone();
        let last = tampered.len() - 2;
        tampered[last] = b' ';
        let wrong = |_url: String, _limit: u64| async move { Ok(tampered) };
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&entry), true, wrong)),
            None
        );
        // An entry over the index cap is never fetched.
        let huge = Artifact {
            size_bytes: content::MAX_INDEX_BYTES + 1,
            ..entry.clone()
        };
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&huge), true, never)),
            None
        );
        // No failure is remembered: the next check fetches again.
        assert!(FRESH.lock().unwrap().is_none());
        let good = |_url: String, _limit: u64| async move { Ok(bytes) };
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&entry), true, good)),
            Some(3_700_000)
        );
        clear_sizes();
    }

    #[test]
    fn fresh_content_reuses_the_index_a_round_verified() {
        let _serial = GLOBALS.lock().unwrap_or_else(PoisonError::into_inner);
        clear_sizes();
        let dir = tempfile::TempDir::new().unwrap();
        let (entry, bytes) = sized_index(dir.path());
        let index = content::verify_index(&entry, &bytes, &BTreeSet::new()).unwrap();
        *INDEX.lock().unwrap() = Some((tree_key(dir.path(), 3), entry.sha256, index));
        assert_eq!(
            tauri::async_runtime::block_on(fresh_install_bytes_with(Some(&entry), false, never)),
            Some(3_700_000)
        );
        clear_sizes();
    }
}
