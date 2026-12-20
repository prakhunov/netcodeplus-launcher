//! Saving the settings of the launcher's own install into one `.zip` file,
//! which [`super::unpack`] turns back into a folder the import reads.
//!
//! The zip holds, at the paths a UT99 folder has:
//!
//! - `System/User.ini`, `System/UnrealTournament.ini` and
//!   `System/InstaGibPlus.ini`, whichever the install has: each a copy with
//!   every line [`policy::is_secret_entry`] names taken out, every other byte
//!   as it is (encoding and line ends included);
//! - the crosshair and hit sound packs those settings name, found the way
//!   the import finds them ([`plan::pack_files`]): `Textures/<name>.utx`,
//!   `Sounds/<name>.uax`. Packs the install has but no setting names stay
//!   out, as do code packages (`.u`), maps and every other file. A pack of
//!   PG's that a setting names goes in too: the import compares a pack the
//!   other side has with this install's own of that name;
//! - [`MARKER`] at the top: the format version, the launcher's version, the
//!   build and the time. It tags the layout only; it proves nothing about
//!   where a zip came from.
//!
//! The game folder is only read: each name is looked at without following
//! it, and a link is refused with the sentence every reader gives
//! ([`read_game_file`]). Nothing is written into the install's folder: a
//! name inside it is refused. The zip is written to a temporary file beside
//! the chosen name and moved over it only once it is complete; a file of
//! that name is replaced, which the save dialog asked the player about.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use ncp_manifest::ut99::Arch;
use serde::Serialize;
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

use super::package::MAX_PACK_BYTES;
use super::plan;
use super::policy;
use super::read::{self, find_in, MAX_FILE_BYTES};
use crate::ut99::ini::{read_game_file, IniDoc};
use crate::ut99::links;
use crate::ut99::owner;
use crate::ut99::preset::SettingsFile;
use crate::ut99::switch::game_dir;

/// The file at the top of an export that says what it is.
pub const MARKER: &str = "pg-ut99-settings.json";

/// The layout of an export this launcher writes and reads.
pub const FORMAT: u32 = 1;

/// What [`MARKER`] holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Marker {
    /// [`FORMAT`].
    pub format: u32,
    /// The launcher's version.
    pub launcher: String,
    /// OldUnreal's release tag of the install's build.
    pub build: String,
    /// Its architecture.
    pub arch: Arch,
    /// When the export was made.
    pub exported_at: DateTime<Utc>,
}

/// Why nothing was exported. Each message is the sentence the tab shows.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExportError {
    /// The install is not one the launcher can prove it made.
    #[error("{0}")]
    NotOurs(String),
    /// The chosen name is inside the install's folder.
    #[error("Save the file outside the folder UT99 is installed in.")]
    InInstall,
    /// The chosen name is a folder.
    #[error("There's a folder with that name. Choose another name.")]
    IsFolder,
    /// The install has none of the three settings files.
    #[error("This install has no settings files to export.")]
    Nothing,
    /// A file of the install can't be read or is refused; the sentence
    /// names it.
    #[error("{0}")]
    Read(String),
    /// The zip could not be written.
    #[error("Couldn't save the file: {0}.")]
    Write(String),
}

/// What an export wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    /// The zip's files, by their paths in it, in order.
    pub files: Vec<String>,
    /// How many saved password lines were left out.
    pub secrets: usize,
}

/// One file of the zip: its path in it and its bytes.
type ZipEntry = (String, Vec<u8>);

/// Export the settings of the install at `root` to the file `dest` (see the
/// module docs). `launcher` is the launcher's version, `now` the time.
///
/// # Errors
///
/// [`ExportError`]; nothing is written at `dest` for any of them.
pub fn export(
    root: &Path,
    dest: &Path,
    launcher: &str,
    now: DateTime<Utc>,
) -> Result<Exported, ExportError> {
    let record = owner::installed(root).map_err(|e| ExportError::NotOurs(e.to_string()))?;
    check_dest(root, dest)?;
    let (mut entries, secrets) = collect(&game_dir(root))?;
    let marker = Marker {
        format: FORMAT,
        launcher: launcher.to_string(),
        build: record.tag,
        arch: record.arch,
        exported_at: now,
    };
    let json = serde_json::to_vec_pretty(&marker).map_err(|e| ExportError::Write(e.to_string()))?;
    entries.insert(0, (MARKER.to_string(), json));
    place(dest, |file| write_zip(file, &entries)).map_err(|e| ExportError::Write(e.to_string()))?;
    Ok(Exported {
        files: entries.into_iter().map(|(name, _)| name).collect(),
        secrets,
    })
}

/// Refuse a `dest` inside the install's folder `root`, or one that is a
/// folder.
fn check_dest(root: &Path, dest: &Path) -> Result<(), ExportError> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| ExportError::Write("choose a folder to save it in".into()))?;
    let parent = fs::canonicalize(parent).map_err(|e| ExportError::Write(e.to_string()))?;
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if parent.starts_with(&root) {
        return Err(ExportError::InInstall);
    }
    match links::kind(dest) {
        Ok(links::Kind::Folder) => Err(ExportError::IsFolder),
        Ok(_) => Ok(()),
        Err(e) => Err(ExportError::Write(e.to_string())),
    }
}

/// The settings files (secrets out) and the packs they name, from the game
/// folder `game`, with how many secret lines went.
fn collect(game: &Path) -> Result<(Vec<ZipEntry>, usize), ExportError> {
    let read_error = |e: io::Error| ExportError::Read(e.to_string());
    let system = find_in(game, "System")
        .map_err(read_error)?
        .unwrap_or_else(|| game.join("System"));
    links::plain_below(game, &system).map_err(read_error)?;
    let mut entries = Vec::new();
    let mut docs: Vec<(SettingsFile, IniDoc)> = Vec::new();
    let mut secrets = 0;
    for file in SettingsFile::ALL {
        let name = file.name();
        let Some(path) = find_in(&system, name).map_err(read_error)? else {
            continue;
        };
        let bytes = read_game_file(&path).map_err(read_error)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(ExportError::Read(format!(
                "This install's {name} is larger than 1 MB, so it can't be exported."
            )));
        }
        let mut doc = IniDoc::parse(&bytes);
        if doc.is_undecodable() {
            return Err(ExportError::Read(format!(
                "This install's {name} is damaged. Restore PG's settings for it first."
            )));
        }
        let removed = doc.remove_where(policy::is_secret_entry);
        secrets += removed;
        let out = if removed == 0 { bytes } else { doc.to_bytes() };
        entries.push((format!("System/{name}"), out));
        docs.push((file, doc));
    }
    if docs.is_empty() {
        return Err(ExportError::Nothing);
    }
    let value_of = |key: &policy::Key| {
        docs.iter()
            .find(|(f, _)| *f == key.file)
            .and_then(|(_, doc)| read::get(doc, key.section, &key.key))
    };
    for path in plan::pack_files(game, value_of) {
        let (Some(dir), Some(name)) = (
            path.parent(),
            path.file_name().map(|n| n.to_string_lossy().into_owned()),
        ) else {
            continue;
        };
        let folder = if dir
            .file_name()
            .is_some_and(|f| f.eq_ignore_ascii_case("Textures"))
        {
            "Textures"
        } else {
            "Sounds"
        };
        links::plain_below(game, dir).map_err(read_error)?;
        // The import never copies a larger pack.
        if fs::symlink_metadata(&path).is_ok_and(|m| m.len() > MAX_PACK_BYTES) {
            continue;
        }
        let bytes = read_game_file(&path).map_err(read_error)?;
        if bytes.len() as u64 > MAX_PACK_BYTES {
            continue;
        }
        entries.push((format!("{folder}/{name}"), bytes));
    }
    Ok((entries, secrets))
}

/// Write `entries` as a zip into `file`.
fn write_zip(file: &mut fs::File, entries: &[ZipEntry]) -> io::Result<()> {
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o644);
    let mut zip = zip::ZipWriter::new(file);
    for (name, bytes) in entries {
        zip.start_file(name.as_str(), options)
            .map_err(io::Error::other)?;
        zip.write_all(bytes)?;
    }
    zip.finish().map_err(io::Error::other)?;
    Ok(())
}

/// Write a file at `dest` through `write`: into a temporary file in the same
/// folder, flushed, then moved over `dest`. When `write` or the move fails,
/// the temporary file is removed and `dest` is as it was.
pub(crate) fn place(
    dest: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let dir: PathBuf = dest
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let mut tmp = tempfile::Builder::new()
        .prefix(".pg-export-")
        .suffix(".part")
        .tempfile_in(&dir)?;
    write(tmp.as_file_mut())?;
    tmp.as_file().sync_all()?;
    tmp.persist(dest).map_err(|e| e.error)?;
    Ok(())
}
