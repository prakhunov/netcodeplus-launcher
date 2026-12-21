//! Settings backups: complete, immutable restore points of the game's three
//! settings files, taken before a step that changes them (an import,
//! Restore PG settings, a restore) when the player wants one, and when the
//! player clicks Back up now.
//!
//! A backup is a folder `<root>/backups/<stamp>[-n]` beside the game, not
//! inside it: a clean reinstall or a deleted previous build takes a game
//! folder away, never the backups. It holds `System/<file>` with the exact
//! bytes of each settings file that was there, and `backup.json` ([`Meta`]),
//! written last. Only a folder that holds exactly that, every copy matching
//! `backup.json`, with no link in it, is a backup ([`list`]); anything else
//! under `backups` is never listed, counted, restored or deleted.
//!
//! Only the [`KEEP`] newest backups are kept: once a new one is complete,
//! older ones are deleted, oldest first, never the one just made nor one a
//! restore reads from. A deletion that fails is a note, not an error.
//!
//! The folders are made fresh with plain names, nothing followed through a
//! link (the folder `backups` itself included), the files placed with moves
//! that never replace. Before a backup is started, the free space is
//! compared with what it needs: too little refuses the step before anything
//! is written. A backup that fails part-way takes away only the folder it
//! made. The game's files are read and written only inside the boundary.
//!
//! [`restore`] takes a new backup of the files as they are first (when the
//! player wants one), then puts each file back only while it still holds
//! exactly the bytes backed up, or read right before its change without a
//! backup, compared again right before every try ([`commit::replace_if`],
//! [`commit::remove_if`]); a file that changed meanwhile stops it there,
//! written over by nothing. Every state it can stop in is a valid one, so
//! no journal is needed: Restore runs again.
//!
//! Folders `game/LauncherImport` and files `*.backup-*.ini` that earlier
//! launchers made are never read or touched.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use ncp_manifest::ut99::Arch;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use thiserror::Error;

use super::boundary::Closed;
use super::commit;
use super::import::read::find_in;
use super::links;
use super::preset::SettingsFile;
use super::record::BuildRecord;
use super::verified::read_here;

/// The folder of the backups in the install root.
pub const BACKUPS: &str = "backups";

/// A backup's description, written last.
pub const META_FILE: &str = "backup.json";

/// The folder of a backup that holds the copies.
const COPIES: &str = "System";

/// The schema of [`Meta`] this launcher writes and reads.
const SCHEMA: u32 = 1;

/// How many backups are kept.
pub const KEEP: usize = 5;

/// What a backup needs on top of its copies: its `backup.json` and room to
/// spare on the drive.
const MARGIN: u64 = 1024 * 1024;

/// The settings files of a backup, in the order they are listed and put
/// back.
pub const ORDER: [SettingsFile; 3] = [
    SettingsFile::UnrealTournament,
    SettingsFile::User,
    SettingsFile::InstaGibPlus,
];

/// The folder of the backups of the install at `root`.
#[must_use]
pub fn backups_dir(root: &Path) -> PathBuf {
    root.join(BACKUPS)
}

/// What made a backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reason {
    /// An import, from this folder or file.
    Import {
        /// The folder or file the settings came from.
        source: String,
    },
    /// Restore PG settings of this file.
    RestorePg {
        /// The settings file put back to PG's.
        file: String,
    },
    /// A restore of the backup made at this time.
    Restore {
        /// When the backup restored was made.
        from: DateTime<Utc>,
    },
    /// The player clicked Back up now.
    Manual,
}

/// The build a backup was made on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    /// Its patch tag.
    pub tag: String,
    /// Its architecture.
    pub arch: Arch,
}

impl Build {
    fn of(record: &BuildRecord) -> Self {
        Self {
            tag: record.tag.clone(),
            arch: record.arch,
        }
    }

    /// "64-bit" or "32-bit".
    #[must_use]
    pub fn bits(&self) -> &'static str {
        match self.arch {
            Arch::WindowsAmd64 => "64-bit",
            Arch::WindowsX86 => "32-bit",
        }
    }
}

/// One settings file in [`Meta`]: whether it was there, and its size and
/// digest when it was (`present: false` means the game had no such file).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// The file's name in `System`.
    pub name: String,
    /// The game had it.
    pub present: bool,
    /// Its size in bytes (0 when absent).
    pub size_bytes: u64,
    /// SHA-256 of its bytes, lower-case hex; `None` when absent.
    pub sha256: Option<String>,
}

/// `backup.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    /// [`SCHEMA`].
    pub schema: u32,
    /// When it was made.
    pub at: DateTime<Utc>,
    /// The build it was made on.
    pub build: Build,
    /// What made it.
    pub reason: Reason,
    /// All three settings files, in [`ORDER`].
    pub files: Vec<FileEntry>,
}

/// A complete backup, its copies checked against its [`Meta`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    /// Its folder's name.
    pub id: String,
    /// Its description.
    pub meta: Meta,
    /// Each file's bytes, `None` for a file the game didn't have, in
    /// [`ORDER`].
    copies: Vec<(SettingsFile, Option<Vec<u8>>)>,
}

impl Backup {
    /// The names of the files it holds, in [`ORDER`].
    #[must_use]
    pub fn files(&self) -> Vec<&'static str> {
        self.copies
            .iter()
            .filter(|(_, bytes)| bytes.is_some())
            .map(|(file, _)| file.name())
            .collect()
    }

    /// Whether it was made on the build `installed` is, and so can be put
    /// back on it.
    #[must_use]
    pub fn restorable(&self, installed: &BuildRecord) -> bool {
        self.meta.build == Build::of(installed)
    }
}

/// The settings files of the game in use as read: each one's path (as
/// spelled there, or where it would be) and its bytes, `None` when it isn't
/// there, in [`ORDER`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// (file, path in the game, bytes).
    pub files: Vec<(SettingsFile, PathBuf, Option<Vec<u8>>)>,
}

impl Held {
    /// The bytes of `file`; `None` when the game had no such file.
    #[must_use]
    pub fn bytes(&self, file: SettingsFile) -> Option<&[u8]> {
        self.files
            .iter()
            .find(|(f, _, _)| *f == file)
            .and_then(|(_, _, b)| b.as_deref())
    }

    /// The path of `file` in the game.
    #[must_use]
    pub fn path(&self, file: SettingsFile) -> Option<&Path> {
        self.files
            .iter()
            .find(|(f, _, _)| *f == file)
            .map(|(_, p, _)| p.as_path())
    }
}

/// A backup just taken: its folder's name, what it holds, and the older
/// backups deleted after it (or not, with why).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    /// Its folder's name.
    pub id: String,
    /// The files as backed up.
    pub held: Held,
    /// Older backups deleted to keep [`KEEP`].
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
}

/// When and how a backup is taken: its time, its folder's name (`stamp`,
/// local time as `YYYYMMDD-HHMMSS`, `stamp-2` and up when that is taken),
/// and how the free space of a folder is read.
pub struct Plan<'a> {
    /// When.
    pub now: DateTime<Utc>,
    /// The folder's name.
    pub stamp: &'a str,
    /// The free space of the drive a folder is on; `None` when unknown.
    pub free: &'a dyn Fn(&Path) -> Option<u64>,
}

impl<'a> Plan<'a> {
    /// A plan that reads the drive's free space ([`crate::disk`]).
    #[must_use]
    pub fn new(now: DateTime<Utc>, stamp: &'a str) -> Self {
        Self {
            now,
            stamp,
            free: &crate::disk::available_space,
        }
    }
}

/// What [`restore`] put back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    /// The backup taken first, of the files as they were; `None` without.
    pub backup: Option<String>,
    /// The files put back (replaced, or placed where the game had none).
    pub restored: Vec<String>,
    /// The files removed: the backup didn't have them.
    pub removed: Vec<String>,
    /// Older backups deleted to keep [`KEEP`].
    pub pruned: Vec<String>,
    /// Sentences about older backups that couldn't be deleted.
    pub notes: Vec<String>,
}

/// Why a backup was not taken, listed or put back. Each message is the
/// sentence the tab shows.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BackupError {
    /// A read or write failed, or a folder is a link; the sentence says
    /// which.
    #[error("{0}")]
    Io(String),
    /// Too little free space for a backup: nothing was written.
    #[error("There isn't enough free disk space for a settings backup ({} needed, {} free), so nothing was changed.", size_text(*need), size_text(*free))]
    Space {
        /// Bytes needed.
        need: u64,
        /// Bytes free.
        free: u64,
    },
    /// No complete backup of that name.
    #[error("This backup isn't complete any more, so it can't be put back.")]
    NotABackup,
    /// It was made on another build.
    #[error("This backup was made on {tag} ({bits}). It can't be put back on this build.")]
    OtherBuild {
        /// The build's tag.
        tag: String,
        /// "64-bit" or "32-bit".
        bits: &'static str,
    },
    /// A file changed while it was put back: it and the files after it are
    /// as they were.
    #[error("{}", part_way(file, restored))]
    PartWay {
        /// The file that changed.
        file: String,
        /// The backup taken first; `None` without.
        backup: Option<String>,
        /// The files already put back.
        restored: Vec<String>,
        /// The files not put back: the one that changed, and those after it
        /// that needed a change.
        left: Vec<String>,
        /// Older backups deleted to keep [`KEEP`].
        pruned: Vec<String>,
        /// Sentences about older backups that couldn't be deleted.
        notes: Vec<String>,
    },
}

impl From<io::Error> for BackupError {
    fn from(e: io::Error) -> Self {
        io_error(&e)
    }
}

/// Bytes for a sentence: whole KB below 1 MB, else MB with one decimal.
fn size_text(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    if bytes < MB {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    }
}

/// The sentence of [`BackupError::PartWay`].
fn part_way(file: &str, restored: &[String]) -> String {
    let first = format!(
        "{file} changed while the launcher was putting your settings back, so it was left as it is."
    );
    match restored {
        [] => format!("{first} Click Restore again."),
        [one] => format!("{first} {one} is back as it was. Click Restore again."),
        _ => format!(
            "{first} {} are back as they were. Click Restore again.",
            names(restored)
        ),
    }
}

/// "A", "A and B", "A, B and C".
fn names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn io_error(e: &io::Error) -> BackupError {
    BackupError::Io(e.to_string())
}

/// A name a backup folder may have: letters, digits, `-` and `_` only.
fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A step of [`capture_with`] or [`restore_with`] about to be made, named
/// for a test that stops there.
pub(crate) type Step<'a> = dyn FnMut(&str) -> io::Result<()> + 'a;

/// The settings files of the game in use, read now through the no-follow
/// reader: a link refuses.
///
/// # Errors
///
/// [`BackupError::Io`] for a link or a read that failed.
pub fn read_now(inside: &Closed<'_>) -> Result<Held, BackupError> {
    let system = inside.folder("System").map_err(|e| io_error(&e))?.into_path();
    let mut files = Vec::with_capacity(ORDER.len());
    for file in ORDER {
        files.push(read_one(&system, file)?);
    }
    Ok(Held { files })
}

/// One settings file of `system`, as [`read_now`] reads it.
fn read_one(
    system: &Path,
    file: SettingsFile,
) -> Result<(SettingsFile, PathBuf, Option<Vec<u8>>), BackupError> {
    let found = find_in(system, file.name()).map_err(|e| io_error(&e))?;
    let path = found.unwrap_or_else(|| system.join(file.name()));
    let bytes = read_here(&path).map_err(|e| io_error(&e))?;
    Ok((file, path, bytes))
}

/// Take a backup of the settings files of the game in use (see the module
/// docs), for `reason`, as `plan` says; older backups beyond [`KEEP`] are
/// deleted after it, never one named in `keep`.
///
/// # Errors
///
/// [`BackupError::Space`] with too little free space, before anything is
/// written; [`BackupError::Io`]: a settings file or a folder on the way is
/// a link, or a read or write failed (the folder it made is taken away).
pub fn capture(
    inside: &Closed<'_>,
    reason: Reason,
    plan: &Plan<'_>,
    keep: &[&str],
) -> Result<Taken, BackupError> {
    capture_with(inside, reason, plan, keep, &mut |_| Ok(()))
}

/// [`capture`] with `step` asked right before each write.
pub(crate) fn capture_with(
    inside: &Closed<'_>,
    reason: Reason,
    plan: &Plan<'_>,
    keep: &[&str],
    step: &mut Step<'_>,
) -> Result<Taken, BackupError> {
    let record = match inside.record() {
        Some(record) => record.clone(),
        None => BuildRecord::load(&inside.game()).map_err(|e| io_error(&e))?,
    };
    let held = read_now(inside)?;
    let base = backups_dir(inside.root());
    let here = links::plain_folder(&base).map_err(|_| refused_base(&base))?;
    let copies: u64 = held
        .files
        .iter()
        .filter_map(|(_, _, b)| b.as_ref().map(|b| b.len() as u64))
        .sum();
    let need = copies + MARGIN;
    if let Some(free) = (plan.free)(inside.root()) {
        if free < need {
            return Err(BackupError::Space { need, free });
        }
    }
    let meta = Meta {
        schema: SCHEMA,
        at: plan.now,
        build: Build::of(&record),
        reason,
        files: held
            .files
            .iter()
            .map(|(file, _, bytes)| FileEntry {
                name: file.name().to_string(),
                present: bytes.is_some(),
                size_bytes: bytes.as_ref().map_or(0, |b| b.len() as u64),
                sha256: bytes.as_deref().map(hex_digest),
            })
            .collect(),
    };
    let json = serde_json::to_vec_pretty(&meta).map_err(|e| BackupError::Io(e.to_string()))?;

    if !here {
        step("folder")?;
        fs::create_dir(&base).map_err(|e| io_error(&e))?;
    }
    let mut id = None;
    for n in 1u32..10_000 {
        let name = if n == 1 {
            plan.stamp.to_string()
        } else {
            format!("{}-{n}", plan.stamp)
        };
        let dir = inside
            .in_root(&format!("{BACKUPS}/{name}"))
            .map_err(|e| io_error(&e))?
            .into_path();
        step("folder")?;
        match fs::create_dir(&dir) {
            Ok(()) => {
                id = Some(name);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_error(&e)),
        }
    }
    let id = id.ok_or_else(|| BackupError::Io("too many backups in one second".into()))?;
    // Everything this backup writes, for taking it away again on a failure.
    let mut made: Vec<PathBuf> = Vec::new();
    let written = fill(inside, &id, &held, &json, &mut made, step);
    if let Err(e) = written {
        take_away(&base.join(&id), &made);
        return Err(e);
    }
    let (pruned, notes) = prune(inside.root(), &[&[id.as_str()], keep].concat());
    Ok(Taken {
        id,
        held,
        pruned,
        notes,
    })
}

/// The copies and then `backup.json` of the backup `id`, each written whole
/// and moved into place with a move that never replaces; every path made is
/// added to `made`.
fn fill(
    inside: &Closed<'_>,
    id: &str,
    held: &Held,
    json: &[u8],
    made: &mut Vec<PathBuf>,
    step: &mut Step<'_>,
) -> Result<(), BackupError> {
    let copies = inside
        .in_root(&format!("{BACKUPS}/{id}/{COPIES}"))
        .map_err(|e| io_error(&e))?
        .into_path();
    step("folder")?;
    fs::create_dir(&copies).map_err(|e| io_error(&e))?;
    made.push(copies);
    for (file, _, bytes) in &held.files {
        if let Some(bytes) = bytes {
            step(&format!("copy {}", file.name()))?;
            let at = place_in_root(inside, &format!("{BACKUPS}/{id}/{COPIES}/{}", file.name()), bytes)?;
            made.push(at);
        }
    }
    step("record")?;
    place_in_root(inside, &format!("{BACKUPS}/{id}/{META_FILE}"), json)?;
    Ok(())
}

/// Take away the incomplete backup folder `dir` this launcher made: the
/// files in `made` (last first), then the folders, never recursively, so
/// nothing else is deleted.
fn take_away(dir: &Path, made: &[PathBuf]) {
    for path in made.iter().rev() {
        let gone = if path.is_dir() {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        };
        if let Err(e) = gone {
            tracing::warn!(path = %path.display(), error = %e, "an incomplete backup couldn't be taken away");
        }
    }
    if let Err(e) = fs::remove_dir(dir) {
        tracing::warn!(path = %dir.display(), error = %e, "an incomplete backup folder couldn't be taken away");
    }
}

/// The refusal for a `backups` that is a link or not a folder.
fn refused_base(base: &Path) -> BackupError {
    BackupError::Io(format!(
        "{} is not a plain folder, so the launcher doesn't use it for your backups. Put a plain folder there.",
        base.display()
    ))
}

/// Put `bytes` at `relative` in the install root: written whole to a
/// temporary file beside it, flushed, and moved there with a move that never
/// replaces. Returns where.
fn place_in_root(
    inside: &Closed<'_>,
    relative: &str,
    bytes: &[u8],
) -> Result<PathBuf, BackupError> {
    let dest = inside.in_root(relative).map_err(|e| io_error(&e))?;
    let dir = dest.path().parent().unwrap_or(inside.root());
    let mut tmp = NamedTempFile::new_in(dir).map_err(|e| io_error(&e))?;
    tmp.write_all(bytes).map_err(|e| io_error(&e))?;
    let tmp = commit::finish(tmp).map_err(|e| io_error(&e))?;
    commit::persist_new(tmp, dest.path()).map_err(|e| io_error(&e))?;
    Ok(dest.into_path())
}

fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Delete the backups of `root` beyond the [`KEEP`] newest, oldest first,
/// never one of `keep`. Returns the ones deleted and a sentence for each one
/// that couldn't be.
fn prune(root: &Path, keep: &[&str]) -> (Vec<String>, Vec<String>) {
    let all = match list(root) {
        Ok(all) => all,
        Err(e) => {
            tracing::warn!(error = %e, "old backups not looked at");
            return (Vec::new(), Vec::new());
        }
    };
    let mut pruned = Vec::new();
    let mut notes = Vec::new();
    for old in all.iter().skip(KEEP).rev() {
        if keep.contains(&old.id.as_str()) {
            continue;
        }
        match delete(root, &old.id) {
            Ok(()) => pruned.push(old.id.clone()),
            Err(e) => {
                tracing::warn!(backup = %old.id, error = %e, "an old backup couldn't be deleted");
                notes.push(format!(
                    "An old backup ({}) couldn't be deleted: {e}. The launcher tries again after the next backup.",
                    old.id
                ));
            }
        }
    }
    (pruned, notes)
}

/// Delete the backup `id` of `root`, looked at again right before: only a
/// complete backup ([`load`]) is deleted. `backup.json` goes first, so a
/// deletion that stops part-way leaves a folder that is not a backup.
fn delete(root: &Path, id: &str) -> io::Result<()> {
    let backup = load(root, id).ok_or_else(|| io::Error::other("it changed"))?;
    let dir = backups_dir(root).join(id);
    fs::remove_file(dir.join(META_FILE))?;
    for name in backup.files() {
        fs::remove_file(dir.join(COPIES).join(name))?;
    }
    fs::remove_dir(dir.join(COPIES))?;
    fs::remove_dir(&dir)
}

/// Every complete backup of the install at `root`, newest first. Reads
/// only; a folder that is not a complete backup is passed over.
///
/// # Errors
///
/// [`BackupError::Io`] when `backups` is a link, a file, or can't be read.
pub fn list(root: &Path) -> Result<Vec<Backup>, BackupError> {
    let base = backups_dir(root);
    let here = links::plain_folder(&base).map_err(|_| refused_base(&base))?;
    if !here {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(&base).map_err(|e| io_error(&e))? {
        let entry = entry.map_err(|e| io_error(&e))?;
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if let Some(backup) = load(root, &id) {
            found.push(backup);
        }
    }
    found.sort_by(|a, b| b.meta.at.cmp(&a.meta.at).then_with(|| b.id.cmp(&a.id)));
    Ok(found)
}

/// The names in the folder `dir`, or `None` when it can't be read.
fn entries(dir: &Path) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).ok()? {
        names.push(entry.ok()?.file_name().to_str()?.to_string());
    }
    names.sort();
    Some(names)
}

/// The complete backup `id` of the install at `root`: a plain folder that
/// holds exactly `backup.json` (readable, of [`SCHEMA`], naming the three
/// files) and `System` with exactly the files it names, each matching it,
/// no link anywhere; `None` for anything else.
fn load(root: &Path, id: &str) -> Option<Backup> {
    if !plain_id(id) {
        return None;
    }
    let base = backups_dir(root);
    let dir = base.join(id);
    let copies = dir.join(COPIES);
    if !links::plain_folder(&base).ok()?
        || !links::plain_folder(&dir).ok()?
        || !links::plain_folder(&copies).ok()?
    {
        return None;
    }
    let mut expected_top = vec![COPIES.to_string(), META_FILE.to_string()];
    expected_top.sort();
    if entries(&dir)? != expected_top {
        return None;
    }
    let meta: Meta = serde_json::from_slice(&read_here(&dir.join(META_FILE)).ok()??).ok()?;
    if meta.schema != SCHEMA || meta.files.len() != ORDER.len() {
        return None;
    }
    let mut named = Vec::new();
    let mut copies_read = Vec::with_capacity(ORDER.len());
    for (file, entry) in ORDER.into_iter().zip(&meta.files) {
        if entry.name != file.name() {
            return None;
        }
        let bytes = read_here(&copies.join(file.name())).ok()?;
        let matches = match &bytes {
            Some(b) => {
                entry.present
                    && entry.size_bytes == b.len() as u64
                    && entry.sha256.as_deref() == Some(hex_digest(b).as_str())
            }
            None => !entry.present,
        };
        if !matches {
            return None;
        }
        if bytes.is_some() {
            named.push(file.name().to_string());
        }
        copies_read.push((file, bytes));
    }
    named.sort();
    if entries(&copies)? != named {
        return None;
    }
    Some(Backup {
        id: id.to_string(),
        meta,
        copies: copies_read,
    })
}

/// Put the settings files of the game in use back as the backup `id` holds
/// them (see the module docs): with `plan`, a new backup of them as they
/// are is taken first (reason [`Reason::Restore`]); without, each file is
/// read right before its change.
///
/// # Errors
///
/// [`BackupError::NotABackup`], [`BackupError::OtherBuild`] and
/// [`BackupError::Space`] before anything is written; [`BackupError::Io`];
/// [`BackupError::PartWay`] when a file changed meanwhile.
pub fn restore(
    inside: &Closed<'_>,
    id: &str,
    plan: Option<&Plan<'_>>,
) -> Result<Restored, BackupError> {
    restore_with(inside, id, plan, &mut |_| Ok(()))
}

/// [`restore`] with `step` asked right before each write.
pub(crate) fn restore_with(
    inside: &Closed<'_>,
    id: &str,
    plan: Option<&Plan<'_>>,
    step: &mut Step<'_>,
) -> Result<Restored, BackupError> {
    let source = load(inside.root(), id).ok_or(BackupError::NotABackup)?;
    let installed = match inside.record() {
        Some(record) => record.clone(),
        None => BuildRecord::load(&inside.game()).map_err(|e| io_error(&e))?,
    };
    if !source.restorable(&installed) {
        return Err(BackupError::OtherBuild {
            tag: source.meta.build.tag.clone(),
            bits: source.meta.build.bits(),
        });
    }
    let taken = match plan {
        Some(plan) => Some(capture_with(
            inside,
            Reason::Restore {
                from: source.meta.at,
            },
            plan,
            &[id],
            step,
        )?),
        None => None,
    };
    let result = put_back(inside, &source, taken.as_ref(), step);
    // Pruned once more once the restore is over, the source no longer
    // protected: no more than KEEP backups remain after any attempt.
    let Some(taken) = &taken else {
        return result;
    };
    let (pruned, notes) = prune(inside.root(), &[taken.id.as_str()]);
    match result {
        Ok(mut done) => {
            done.pruned.extend(pruned);
            done.notes.extend(notes);
            Ok(done)
        }
        Err(BackupError::PartWay {
            file,
            backup,
            restored,
            left,
            pruned: mut before,
            notes: mut said,
        }) => {
            before.extend(pruned);
            said.extend(notes);
            Err(BackupError::PartWay {
                file,
                backup,
                restored,
                left,
                pruned: before,
                notes: said,
            })
        }
        Err(e) => Err(e),
    }
}

/// The writes of [`restore_with`]: each file of `source` put back,
/// conditional on the bytes `taken` holds (without: read right before).
fn put_back(
    inside: &Closed<'_>,
    source: &Backup,
    taken: Option<&Taken>,
    step: &mut Step<'_>,
) -> Result<Restored, BackupError> {
    let taken = taken.cloned();
    inside.recheck().map_err(|e| BackupError::Io(e.to_string()))?;
    let system = inside.folder("System").map_err(|e| io_error(&e))?.into_path();
    let mut done = Restored {
        backup: taken.as_ref().map(|t| t.id.clone()),
        restored: Vec::new(),
        removed: Vec::new(),
        pruned: taken.as_ref().map(|t| t.pruned.clone()).unwrap_or_default(),
        notes: taken.as_ref().map(|t| t.notes.clone()).unwrap_or_default(),
    };
    let mut back: Vec<String> = Vec::new();
    for (i, (file, want)) in source.copies.iter().enumerate() {
        let name = file.name();
        // The bytes this change is conditional on: as backed up, or read
        // right now without a backup.
        let (path, have) = match &taken {
            Some(t) => (
                t.held.path(*file).map(Path::to_path_buf).unwrap_or_else(|| system.join(name)),
                t.held.bytes(*file).map(<[u8]>::to_vec),
            ),
            None => {
                let (_, path, bytes) = read_one(&system, *file)?;
                (path, bytes)
            }
        };
        if want.as_deref() == have.as_deref() {
            continue;
        }
        let stopped = |e: io::Error| {
            if commit::is_changed(&e) || e.kind() == io::ErrorKind::AlreadyExists {
                let mut left = vec![name.to_string()];
                left.extend(
                    source.copies[i + 1..]
                        .iter()
                        .filter(|(f, w)| match &taken {
                            Some(t) => w.as_deref() != t.held.bytes(*f),
                            None => true,
                        })
                        .map(|(f, _)| f.name().to_string()),
                );
                BackupError::PartWay {
                    file: name.to_string(),
                    backup: done.backup.clone(),
                    restored: back.clone(),
                    left,
                    pruned: done.pruned.clone(),
                    notes: done.notes.clone(),
                }
            } else {
                io_error(&e)
            }
        };
        let dest = inside.file_at(&path).map_err(|e| io_error(&e))?;
        match want {
            Some(bytes) => {
                step(&format!("put back {name}"))?;
                let mut tmp = NamedTempFile::new_in(&system).map_err(|e| io_error(&e))?;
                tmp.write_all(bytes).map_err(|e| io_error(&e))?;
                let tmp = commit::finish(tmp).map_err(|e| io_error(&e))?;
                commit::replace_if(inside, tmp, &dest, have.as_deref()).map_err(stopped)?;
                done.restored.push(name.to_string());
            }
            None => {
                let Some(have) = &have else { continue };
                step(&format!("remove {name}"))?;
                commit::remove_if(inside, &dest, have).map_err(stopped)?;
                done.removed.push(name.to_string());
            }
        }
        back.push(name.to_string());
    }
    Ok(done)
}

#[cfg(test)]
mod tests;
