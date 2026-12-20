//! Turning an export file ([`super::export`]) back into a folder, which the
//! import then reads exactly as a folder the player picked.
//!
//! The zip is checked whole before anything is written:
//!
//! - it has [`MARKER`] at its top with a known [`FORMAT`] (the marker tags
//!   the layout; anyone can write one, so it proves nothing about where the
//!   zip came from), and at least one settings file;
//! - at most [`MAX_ENTRIES`] entries and [`MAX_TOTAL_BYTES`] unpacked; each
//!   settings file at most [`MAX_FILE_BYTES`], each pack at most
//!   [`MAX_PACK_BYTES`], the marker at most [`MAX_MARKER_BYTES`];
//! - every entry is a regular file (no folder, no link, no other kind),
//!   stored or deflated, at a relative path with `/` only, no `..`, no drive
//!   and no name twice in any ASCII case;
//! - every entry is one of what an export writes: the marker,
//!   `System/<settings file>`, `Textures/<name>.utx`, `Sounds/<name>.uax`
//!   with a plain name. Anything else refuses the whole zip.
//!
//! What a pack holds is judged by the import exactly as for a folder
//! ([`super::package`]); nothing here loads or runs it.
//!
//! It is unpacked into a fresh folder `<base>/<nonce>/<zip name>`: `base`
//! is the launcher's own folder for this, never the game folder; each folder
//! is made new (a name already there, a link included, refuses), each file
//! created new. `<nonce>` carries [`MARK`] holding its own name; only a
//! folder so marked is ever removed ([`discard`], [`sweep`]).

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;
use zip::CompressionMethod;

use super::export::{FORMAT, MARKER};
use super::package::MAX_PACK_BYTES;
use super::plan::plain_package_name;
use super::read::MAX_FILE_BYTES;
use crate::ut99::links::{self, Kind};
use crate::ut99::preset::SettingsFile;
use crate::zip_safety::is_safe_entry;

/// The most entries an export may have: the marker, three settings files
/// and one pack for each of the 20 crosshairs, 32 crosshair layers and 16
/// hit sounds, with room to spare.
pub const MAX_ENTRIES: usize = 100;

/// The most bytes all entries of an export may unpack to.
pub const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;

/// The largest marker.
pub const MAX_MARKER_BYTES: u64 = 64 * 1024;

/// The file in each unpack folder that says the launcher made it: its own
/// folder's name.
pub const MARK: &str = ".made-by-the-launcher";

/// Why an export file was not unpacked. Nothing was written. Each message
/// is the sentence the tab shows.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UnpackError {
    /// Not a zip, no marker, a marker that doesn't read, or no settings
    /// file.
    #[error("That file isn't a settings export. Choose a .zip file made with Export settings.")]
    NotExport,
    /// A marker of a layout this launcher doesn't know.
    #[error("That export was made by a newer launcher. Update the launcher, then try again.")]
    NewerFormat,
    /// An entry an export never has, or one that breaks a rule.
    #[error("That file can't be imported: it holds something other than the settings, crosshair and hit sound files an export has.")]
    Refused,
    /// Too many entries, or too large.
    #[error("That file can't be imported: it is larger than a settings export can be.")]
    TooLarge,
    /// A read or write failed.
    #[error("Couldn't read that file: {0}.")]
    Io(String),
}

impl UnpackError {
    fn io(e: &io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// What an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Marker,
    Settings,
    Pack,
}

impl EntryKind {
    const fn max(self) -> u64 {
        match self {
            Self::Marker => MAX_MARKER_BYTES,
            Self::Settings => MAX_FILE_BYTES,
            Self::Pack => MAX_PACK_BYTES,
        }
    }
}

/// The kind of the entry `name` and where it goes (folder, file), or
/// `None` for anything an export never has.
fn classify(name: &str) -> Option<(EntryKind, Option<&'static str>, &str)> {
    if name.contains('\\') || !is_safe_entry(name) {
        return None;
    }
    let parts: Vec<&str> = name.split('/').collect();
    match parts.as_slice() {
        [file] if *file == MARKER => Some((EntryKind::Marker, None, file)),
        [folder, file] if folder.eq_ignore_ascii_case("System") => SettingsFile::ALL
            .iter()
            .any(|f| f.name().eq_ignore_ascii_case(file))
            .then_some((EntryKind::Settings, Some("System"), *file)),
        [folder, file] => {
            let (stem, ext) = file.rsplit_once('.')?;
            let to = if folder.eq_ignore_ascii_case("Textures") && ext.eq_ignore_ascii_case("utx") {
                "Textures"
            } else if folder.eq_ignore_ascii_case("Sounds") && ext.eq_ignore_ascii_case("uax") {
                "Sounds"
            } else {
                return None;
            };
            plain_package_name(stem).then_some((EntryKind::Pack, Some(to), *file))
        }
        _ => None,
    }
}

/// One checked entry.
struct Planned {
    index: usize,
    kind: EntryKind,
    folder: Option<&'static str>,
    file: String,
    size: u64,
}

/// What the marker must say.
#[derive(Deserialize)]
struct Format {
    format: u32,
}

/// Check every entry of `zip` (see the module docs). Reads only.
fn check<R: Read + io::Seek>(zip: &mut zip::ZipArchive<R>) -> Result<Vec<Planned>, UnpackError> {
    if zip.len() > MAX_ENTRIES {
        return Err(UnpackError::TooLarge);
    }
    let mut planned = Vec::with_capacity(zip.len());
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index).map_err(|_| UnpackError::Refused)?;
        let name = entry.name().map_err(|_| UnpackError::Refused)?.to_string();
        let regular = entry.unix_mode().is_none_or(|m| {
            let kind = m & 0o170_000;
            kind == 0 || kind == 0o100_000
        });
        if entry.is_dir() || entry.is_symlink() || !entry.is_file() || !regular {
            return Err(UnpackError::Refused);
        }
        if entry.encrypted()
            || !matches!(
                entry.compression(),
                CompressionMethod::Deflated | CompressionMethod::Stored
            )
        {
            return Err(UnpackError::Refused);
        }
        let (kind, folder, file) = classify(&name).ok_or(UnpackError::Refused)?;
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(UnpackError::Refused);
        }
        if entry.size() > kind.max() {
            return Err(UnpackError::TooLarge);
        }
        total = total.saturating_add(entry.size());
        if total > MAX_TOTAL_BYTES {
            return Err(UnpackError::TooLarge);
        }
        planned.push(Planned {
            index,
            kind,
            folder,
            file: file.to_string(),
            size: entry.size(),
        });
    }
    let marker = planned
        .iter()
        .find(|p| p.kind == EntryKind::Marker)
        .ok_or(UnpackError::NotExport)?;
    if !planned.iter().any(|p| p.kind == EntryKind::Settings) {
        return Err(UnpackError::NotExport);
    }
    let bytes = read_entry(zip, marker)?;
    let format: Format = serde_json::from_slice(&bytes).map_err(|_| UnpackError::NotExport)?;
    match format.format {
        FORMAT => Ok(planned),
        n if n > FORMAT => Err(UnpackError::NewerFormat),
        _ => Err(UnpackError::NotExport),
    }
}

/// The bytes of the checked entry `p`, which must be exactly its declared
/// size.
fn read_entry<R: Read + io::Seek>(
    zip: &mut zip::ZipArchive<R>,
    p: &Planned,
) -> Result<Vec<u8>, UnpackError> {
    let entry = zip.by_index(p.index).map_err(|_| UnpackError::Refused)?;
    let mut bytes = Vec::new();
    entry
        .take(p.size.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| UnpackError::io(&e))?;
    if bytes.len() as u64 != p.size {
        return Err(UnpackError::Refused);
    }
    Ok(bytes)
}

/// The folder's name for the zip `name`: the zip's file name, unless it
/// can't be one.
fn folder_name(name: &str) -> &str {
    if name.is_empty() || name == "." || name == ".." || name.eq_ignore_ascii_case(MARK) {
        "export.zip"
    } else {
        name
    }
}

/// Make `dir` new: a name already there, a link included, refuses.
fn make_new(dir: &Path) -> Result<(), UnpackError> {
    fs::create_dir(dir).map_err(|e| UnpackError::io(&e))
}

/// Create the file `path` new and write `bytes` into it.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    out.write_all(bytes)?;
    out.sync_all()
}

/// Check the export file `zip_path` and unpack it into a fresh folder under
/// `base` (see the module docs). Returns the folder to read, named after
/// the zip.
///
/// # Errors
///
/// [`UnpackError`]. For any refusal of the zip nothing was written; a
/// failure while writing removes the folder made for it.
pub fn unpack(zip_path: &Path, base: &Path) -> Result<PathBuf, UnpackError> {
    let file = fs::File::open(zip_path).map_err(|e| UnpackError::io(&e))?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(UnpackError::NotExport);
    }
    let mut zip = zip::ZipArchive::new(file).map_err(|_| UnpackError::NotExport)?;
    let planned = check(&mut zip)?;
    let label = zip_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    if !links::plain_folder(base).map_err(|e| UnpackError::io(&e))? {
        make_new(base)?;
    }
    let nonce = crate::ut99::switch::nonce();
    let holder = base.join(&nonce);
    make_new(&holder)?;
    let written = write_into(&mut zip, &planned, &holder, &nonce, folder_name(&label));
    if written.is_err() {
        let _ = discard_holder(base, &holder);
    }
    written
}

/// Write the mark into `holder`, then the checked entries `planned` of `zip`
/// into the new folder `holder/<name>`, which is returned.
fn write_into<R: Read + io::Seek>(
    zip: &mut zip::ZipArchive<R>,
    planned: &[Planned],
    holder: &Path,
    nonce: &str,
    name: &str,
) -> Result<PathBuf, UnpackError> {
    write_new(&holder.join(MARK), nonce.as_bytes()).map_err(|e| UnpackError::io(&e))?;
    let folder = holder.join(name);
    make_new(&folder)?;
    let mut made: HashSet<&'static str> = HashSet::new();
    for p in planned {
        let dir = match p.folder {
            Some(name) => {
                let dir = folder.join(name);
                if made.insert(name) {
                    make_new(&dir)?;
                }
                dir
            }
            None => folder.clone(),
        };
        let bytes = read_entry(zip, p)?;
        write_new(&dir.join(&p.file), &bytes).map_err(|e| UnpackError::io(&e))?;
    }
    Ok(folder)
}

/// Whether `holder`, directly in `base`, is a folder this module made: a
/// plain folder whose [`MARK`] is a file holding its name.
fn is_ours(base: &Path, holder: &Path) -> bool {
    let Some(name) = holder.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return false;
    };
    if holder.parent() != Some(base) || !matches!(links::kind(holder), Ok(Kind::Folder)) {
        return false;
    }
    let mark = holder.join(MARK);
    if !matches!(links::kind(&mark), Ok(Kind::File)) {
        return false;
    }
    let mut text = String::new();
    fs::File::open(&mark)
        .and_then(|f| f.take(256).read_to_string(&mut text))
        .is_ok()
        && text == name
}

/// Remove `holder` when it is ours ([`is_ours`]).
fn discard_holder(base: &Path, holder: &Path) -> io::Result<bool> {
    if !is_ours(base, holder) {
        return Ok(false);
    }
    fs::remove_dir_all(holder)?;
    Ok(true)
}

/// Remove the folder [`unpack`] returned (`folder`) with what holds it,
/// when the launcher made it under `base`. Anything else is left alone.
///
/// # Errors
///
/// When the removal fails.
pub fn discard(base: &Path, folder: &Path) -> io::Result<bool> {
    match folder.parent() {
        Some(holder) => discard_holder(base, holder),
        None => Ok(false),
    }
}

/// Remove every folder under `base` that the launcher made ([`is_ours`]),
/// left over from an earlier run. Others are left alone. Returns how many
/// went.
///
/// # Errors
///
/// When `base` can't be listed or a removal fails.
pub fn sweep(base: &Path) -> io::Result<usize> {
    if !links::plain_folder(base)? {
        return Ok(0);
    }
    let mut removed = 0;
    for entry in fs::read_dir(base)? {
        if discard_holder(base, &entry?.path())? {
            removed += 1;
        }
    }
    Ok(removed)
}
