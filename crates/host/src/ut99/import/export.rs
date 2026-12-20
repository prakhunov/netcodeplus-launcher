//! Saving the settings of the launcher's own install into one `.zip` file,
//! which [`super::unpack`] turns back into a folder the import reads.
//!
//! The zip holds, at the paths a UT99 folder has:
//!
//! - `System/User.ini`, `System/UnrealTournament.ini` and
//!   `System/InstaGibPlus.ini`, whichever the install has: each a copy with
//!   every line [`policy::is_left_out_of_export`] names taken out (saved
//!   passwords, the server admin name and e-mail, and any value that may
//!   carry a password, such as a key bind that logs in as admin), every
//!   other byte as it is (encoding and line ends included);
//! - the crosshair and hit sound packs those settings name, found the way
//!   the import finds them ([`plan::pack_files`]): `Textures/<name>.utx`,
//!   `Sounds/<name>.uax`. Packs the install has but no setting names stay
//!   out, as do code packages (`.u`), maps and every other file. A pack of
//!   PG's that a setting names goes in too: the import compares a pack the
//!   other side has with this install's own of that name. A pack larger
//!   than the import copies is left out and named in [`Exported::left_out`];
//! - [`MARKER`] at the top: the format version, the launcher's version, the
//!   build, the time, and for each renderer the known build its files in
//!   the install are ([`look::install_builds`]), so the import can read the
//!   picture settings without the renderer's binary. It tags the layout
//!   only; it proves nothing about where a zip came from.
//!
//! What an export may hold ([`LIMITS`]) is checked while it is collected,
//! before anything is written, with the same rules [`super::unpack`]
//! checks: an export the launcher writes is one it can import.
//!
//! The game folder is only read: each name is looked at without following
//! it, and a link is refused with the sentence every reader gives
//! ([`read_game_file`]). Nothing is written into the install's folder: a
//! name inside it is refused. The zip is written to a temporary file beside
//! the chosen name and moved over it only once it is complete; a file of
//! that name is replaced, which the save dialog asked the player about.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use ncp_manifest::ut99::Arch;
use serde::Serialize;
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

use super::look;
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

/// How much an export may hold. The export checks it while collecting, the
/// unpack before it writes anything ([`Tally`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Entries, the marker included.
    pub entries: usize,
    /// Bytes of all entries together, unpacked.
    pub total: u64,
    /// Bytes of one settings file (what the import reads).
    pub settings: u64,
    /// Bytes of one pack (what the import copies).
    pub pack: u64,
    /// Bytes of the marker.
    pub marker: u64,
}

/// The limits of an export: the marker, three settings files and one pack
/// for each of the 20 crosshairs, 32 crosshair layers and 16 hit sounds fit
/// with room to spare.
pub const LIMITS: Limits = Limits {
    entries: 100,
    total: 128 * 1024 * 1024,
    settings: MAX_FILE_BYTES,
    pack: MAX_PACK_BYTES,
    marker: 64 * 1024,
};

/// What an entry of an export is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryKind {
    /// [`MARKER`].
    Marker,
    /// One of the three settings files.
    Settings,
    /// A crosshair or hit sound pack.
    Pack,
}

impl EntryKind {
    /// The most bytes an entry of this kind may have.
    pub(crate) const fn max(self, limits: &Limits) -> u64 {
        match self {
            Self::Marker => limits.marker,
            Self::Settings => limits.settings,
            Self::Pack => limits.pack,
        }
    }
}

/// Which limit an export broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Over {
    /// One entry is larger than its kind may be.
    Entry,
    /// More entries than [`Limits::entries`].
    Count,
    /// More bytes in all than [`Limits::total`].
    Total,
}

/// The entries of an export counted against [`Limits`], one by one.
#[derive(Debug, Clone)]
pub(crate) struct Tally {
    limits: Limits,
    entries: usize,
    total: u64,
}

impl Tally {
    pub(crate) const fn new(limits: Limits) -> Self {
        Self {
            limits,
            entries: 0,
            total: 0,
        }
    }

    /// Count one more entry of `kind` and `size` bytes.
    pub(crate) fn add(&mut self, kind: EntryKind, size: u64) -> Result<(), Over> {
        if size > kind.max(&self.limits) {
            return Err(Over::Entry);
        }
        self.entries += 1;
        if self.entries > self.limits.entries {
            return Err(Over::Count);
        }
        self.total = self.total.saturating_add(size);
        if self.total > self.limits.total {
            return Err(Over::Total);
        }
        Ok(())
    }
}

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
    /// For each renderer whose files in the install are a known build, ACE's
    /// name of that build, by renderer package (`D3D11Drv`).
    pub renderers: BTreeMap<String, String>,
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
    /// More crosshair and hit sound files than an export can hold.
    #[error("Your settings use more crosshair and hit sound files than one export can hold (100 files in all), so nothing was saved.")]
    TooMany,
    /// The crosshair and hit sound files are larger than an export can hold.
    #[error("Your crosshair and hit sound files are larger than one export can hold (128 MB in all), so nothing was saved.")]
    TooLarge,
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
    /// How many lines were left out of the settings files (saved passwords,
    /// the server admin name and e-mail, values that may carry a password).
    pub secrets: usize,
    /// How many of them are key binds or aliases (`[Engine.Input]`) left out
    /// for what their value holds.
    pub binds: usize,
    /// Packs the settings name that were left out because they are larger
    /// than the import copies, by their paths in the game folder.
    pub left_out: Vec<String>,
}

/// One file of the zip: its path in it and its bytes.
type ZipEntry = (String, Vec<u8>);

/// What [`collect`] found.
struct Collected {
    entries: Vec<ZipEntry>,
    secrets: usize,
    binds: usize,
    left_out: Vec<String>,
}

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
    export_with(root, dest, launcher, now, LIMITS)
}

/// [`export`] within `limits`.
pub(crate) fn export_with(
    root: &Path,
    dest: &Path,
    launcher: &str,
    now: DateTime<Utc>,
    limits: Limits,
) -> Result<Exported, ExportError> {
    let record = owner::installed(root).map_err(|e| ExportError::NotOurs(e.to_string()))?;
    check_dest(root, dest)?;
    let game = game_dir(root);
    let marker = Marker {
        format: FORMAT,
        launcher: launcher.to_string(),
        build: record.tag,
        arch: record.arch,
        exported_at: now,
        renderers: look::install_builds(&game).into_iter().collect(),
    };
    let json = serde_json::to_vec_pretty(&marker).map_err(|e| ExportError::Write(e.to_string()))?;
    let mut tally = Tally::new(limits);
    tally
        .add(EntryKind::Marker, json.len() as u64)
        .map_err(too_big)?;
    let mut collected = collect(&game, &mut tally)?;
    collected.entries.insert(0, (MARKER.to_string(), json));
    let entries = collected.entries;
    place(dest, |file| write_zip(file, &entries)).map_err(|e| ExportError::Write(e.to_string()))?;
    Ok(Exported {
        files: entries.into_iter().map(|(name, _)| name).collect(),
        secrets: collected.secrets,
        binds: collected.binds,
        left_out: collected.left_out,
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

/// The refusal for an export over its limits.
const fn too_big(over: Over) -> ExportError {
    match over {
        Over::Count => ExportError::TooMany,
        Over::Entry | Over::Total => ExportError::TooLarge,
    }
}

/// The settings files (saved passwords and personal data out) and the packs
/// they name, from the game folder `game`, each counted in `tally`.
fn collect(game: &Path, tally: &mut Tally) -> Result<Collected, ExportError> {
    let read_error = |e: io::Error| ExportError::Read(e.to_string());
    let system = find_in(game, "System")
        .map_err(read_error)?
        .unwrap_or_else(|| game.join("System"));
    links::plain_below(game, &system).map_err(read_error)?;
    let mut entries = Vec::new();
    let mut docs: Vec<(SettingsFile, IniDoc)> = Vec::new();
    let mut secrets = 0;
    let mut binds = 0;
    for file in SettingsFile::ALL {
        let name = file.name();
        let Some(path) = find_in(&system, name).map_err(read_error)? else {
            continue;
        };
        let bytes = read_game_file(&path).map_err(read_error)?;
        let too_large = || {
            ExportError::Read(format!(
                "This install's {name} is larger than 1 MB, so it can't be exported."
            ))
        };
        let mut doc = IniDoc::parse(&bytes);
        if doc.is_undecodable() {
            return Err(ExportError::Read(format!(
                "This install's {name} is damaged. Restore PG's settings for it first."
            )));
        }
        let removed = doc.remove_where(|section, key, value| {
            let out = policy::is_left_out_of_export(section, key, value);
            if out
                && section.trim_ascii().eq_ignore_ascii_case(policy::INPUT)
                && !policy::is_left_out_of_export(section, key, "")
            {
                binds += 1;
            }
            out
        });
        secrets += removed;
        let out = if removed == 0 { bytes } else { doc.to_bytes() };
        tally
            .add(EntryKind::Settings, out.len() as u64)
            .map_err(|over| match over {
                Over::Entry => too_large(),
                other => too_big(other),
            })?;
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
    let mut left_out = Vec::new();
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
        let relative = format!("{folder}/{name}");
        // The import never copies a larger pack: it stays out, named.
        let max = EntryKind::Pack.max(&tally.limits);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.len() > max) {
            left_out.push(relative);
            continue;
        }
        let bytes = read_game_file(&path).map_err(read_error)?;
        match tally.add(EntryKind::Pack, bytes.len() as u64) {
            Ok(()) => entries.push((relative, bytes)),
            Err(Over::Entry) => left_out.push(relative),
            Err(over) => return Err(too_big(over)),
        }
    }
    Ok(Collected {
        entries,
        secrets,
        binds,
        left_out,
    })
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
