//! Writing exactly the rows the player saw.
//!
//! [`apply`] works the list out again from the files as they are now and
//! compares: the digest of the other folder's settings files and of its
//! active renderer's file, and every ticked row's settings with
//! both values the player was shown. Any difference refuses, before anything
//! is written. Then, with the game checked closed once more:
//!
//! 1. a snapshot folder `game/LauncherImport/<stamp>` gets a byte-for-byte
//!    copy of every settings file the import writes (only those), and the
//!    record ([`super::Record`]) with `state: writing`;
//! 2. every pack the ticked rows need is copied, each with a move that never
//!    replaces a file. A file of that name that is already there counts
//!    only when it holds the same bytes; otherwise the import stops, as the
//!    list no longer matches. Any other failure stops it too, naming the
//!    pack. Either way no settings file has been touched yet, and packs
//!    already copied stay (they are the player's own and replace nothing);
//! 3. only then each settings file is read once (the bytes just copied)
//!    and written once, every value through [`IniDoc::set`]
//!    ([`tune::edit_doc`]); a section the file lacks is added at its end;
//! 4. the record gets the files' new digests and `state: done`.
//!
//! A failure while writing the settings files leaves `state: writing`, and
//! Undo puts the copies back.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::package;
use super::plan::{self, Context, Entry, Target};
use super::policy::Group;
use super::read::{self, find_in};
use super::{
    write_file, FileRecord, Fingerprint, ImportError, Record, State, RECORD_SCHEMA, SNAPSHOTS,
};
use crate::ut99::ini::IniDoc;
use crate::ut99::owner;
use crate::ut99::preset::SettingsFile;
use crate::ut99::switch::game_dir;
use crate::ut99::tune::{self, Edit, When};

/// One ticked row as the tab showed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pick {
    /// The row's id.
    pub id: String,
    /// Its settings with both values as shown.
    pub entries: Vec<Entry>,
}

/// What [`apply`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// The snapshot folder's name in `game/LauncherImport`.
    pub folder: String,
    /// The record as saved.
    pub record: Record,
    /// How many rows and settings came over, per group, in list order.
    pub groups: Vec<(Group, usize, usize)>,
}

/// The snapshot folder for `stamp` in `game`: `<stamp>`, or `<stamp>-2` and
/// up when that is taken. Created here.
fn new_snapshot(game: &Path, stamp: &str) -> Result<(String, PathBuf), ImportError> {
    let parent = game.join(SNAPSHOTS);
    fs::create_dir_all(&parent).map_err(|e| ImportError::io(&e))?;
    for n in 1u32..10_000 {
        let name = if n == 1 {
            stamp.to_string()
        } else {
            format!("{stamp}-{n}")
        };
        let dir = parent.join(&name);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((name, dir)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(ImportError::io(&e)),
        }
    }
    Err(ImportError::Io("too many imports in one second".into()))
}

/// The folder `name` of `game`, as spelled on disk; created when missing.
fn game_folder(game: &Path, name: &str) -> io::Result<PathBuf> {
    if let Some(dir) = find_in(game, name)? {
        return Ok(dir);
    }
    let dir = game.join(name);
    fs::create_dir(&dir)?;
    Ok(dir)
}

/// What the tab sends with Import.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// The other folder, as picked.
    pub picked: &'a Path,
    /// The digest of its files the list was made from.
    pub digest: &'a str,
    /// The ticked rows as shown.
    pub picks: &'a [Pick],
}

/// Write the rows of `request` the player saw into the install at `root`,
/// as the module docs say. `game_closed` is asked right before the first
/// write. `stamp` names the snapshot folder (local time as
/// `YYYYMMDD-HHMMSS`).
///
/// # Errors
///
/// [`ImportError::NotOurs`] for an install the launcher can't prove it
/// made, [`ImportError::Folder`] for the other folder, [`ImportError::Changed`]
/// when anything differs from what the player saw, [`ImportError::Nothing`]
/// with no row, [`ImportError::GameRunning`]; nothing is written for any of
/// them. [`ImportError::Io`] while writing.
pub fn apply(
    root: &Path,
    request: Request<'_>,
    ctx: &Context<'_>,
    stamp: &str,
    now: DateTime<Utc>,
    game_closed: &dyn Fn() -> bool,
) -> Result<Applied, ImportError> {
    apply_with(
        root,
        request,
        ctx,
        (stamp, now),
        game_closed,
        &mut Steps {
            place_pack: &mut |dir, target, bytes| write_file(dir, target, bytes, false),
            write_ini: &mut |path, doc| doc.save(path),
        },
    )
}

/// Place a pack's bytes at a target path, in the folder given, never over a
/// file (an error of kind [`io::ErrorKind::AlreadyExists`]).
pub(crate) type PlacePack<'a> = dyn FnMut(&Path, &Path, &[u8]) -> io::Result<()> + 'a;

/// The two kinds of write [`apply_with`] makes, given so a test can watch
/// or fail them.
pub(crate) struct Steps<'a> {
    /// Place a pack ([`PlacePack`]).
    pub place_pack: &'a mut PlacePack<'a>,
    /// Write a settings file.
    pub write_ini: &'a mut dyn FnMut(&Path, &IniDoc) -> io::Result<()>,
}

/// [`apply`] with its writes given.
pub(crate) fn apply_with(
    root: &Path,
    request: Request<'_>,
    ctx: &Context<'_>,
    (stamp, now): (&str, DateTime<Utc>),
    game_closed: &dyn Fn() -> bool,
    steps: &mut Steps<'_>,
) -> Result<Applied, ImportError> {
    let Request {
        picked,
        digest,
        picks,
    } = request;
    let build = owner::installed(root)
        .map_err(|e| ImportError::NotOurs(e.to_string()))?
        .tag;
    let game = game_dir(root);
    let old = read::read_folder(picked, root).map_err(ImportError::Folder)?;
    let target = Target::load(&game).map_err(ImportError::Target)?;
    // The list is made again, so its digest also covers the old renderer
    // and its file.
    let plan = plan::build(&old, &target, ctx);
    if plan.preview.digest != digest {
        return Err(ImportError::Changed);
    }
    if picks.is_empty() {
        return Err(ImportError::Nothing);
    }
    let mut seen = HashSet::new();
    let mut groups: Vec<(Group, usize, usize)> = Vec::new();
    for pick in picks {
        if !seen.insert(pick.id.as_str()) {
            return Err(ImportError::Changed);
        }
        let row = plan
            .preview
            .rows()
            .find(|r| r.id == pick.id)
            .ok_or(ImportError::Changed)?;
        if row.entries != pick.entries {
            return Err(ImportError::Changed);
        }
        match groups.iter_mut().find(|(g, _, _)| *g == row.group) {
            Some(g) => {
                g.1 += 1;
                g.2 += row.entries.len();
            }
            None => groups.push((row.group, 1, row.entries.len())),
        }
    }
    groups.sort_by_key(|(g, _, _)| Group::ALL.iter().position(|x| x == g));

    // The packs of the ticked rows, once each, read and checked again now.
    let mut packs: Vec<(plan::PackCopy, Vec<u8>, [u8; 32])> = Vec::new();
    for source in plan.packs.iter().filter(|p| seen.contains(p.row.as_str())) {
        if packs.iter().any(|(p, _, _)| {
            p.folder == source.pack.folder && p.name.eq_ignore_ascii_case(&source.pack.name)
        }) {
            continue;
        }
        let bytes = fs::read(&source.path).map_err(|_| ImportError::Changed)?;
        let sha: [u8; 32] = Sha256::digest(&bytes).into();
        if sha != source.sha256 || package::check(&bytes).is_err() {
            return Err(ImportError::Changed);
        }
        packs.push((source.pack.clone(), bytes, sha));
    }

    let edits: Vec<(SettingsFile, Edit<'_>)> = picks
        .iter()
        .flat_map(|p| p.entries.iter())
        .filter_map(|e| {
            let file = SettingsFile::from_name(&e.file)?;
            Some((
                file,
                Edit {
                    file,
                    section: &e.section,
                    when: When::AddSection,
                    key: &e.key,
                    value: e.yours.clone(),
                },
            ))
        })
        .collect();
    let touched: Vec<SettingsFile> = SettingsFile::ALL
        .into_iter()
        .filter(|f| edits.iter().any(|(e, _)| e == f))
        .collect();
    // Every file's new text is worked out before anything is written.
    let mut docs = Vec::new();
    for file in &touched {
        let current = target.file(*file);
        let mut doc = current.doc.clone();
        tune::edit_doc(
            &mut doc,
            edits.iter().filter(|(f, _)| f == file).map(|(_, e)| e),
        )
        .map_err(|e| ImportError::Io(e.to_string()))?;
        docs.push((current, doc));
    }

    if !game_closed() {
        return Err(ImportError::GameRunning);
    }
    let system = game_folder(&game, "System").map_err(|e| ImportError::io(&e))?;
    let (folder, dir) = new_snapshot(&game, stamp)?;
    let mut record = Record {
        schema: RECORD_SCHEMA,
        source: old.picked.display().to_string(),
        at: now,
        build,
        state: State::Writing,
        files: Vec::new(),
        packs: Vec::new(),
        settings: groups.iter().map(|(_, _, n)| n).sum(),
    };
    for (current, _) in &docs {
        let name = current.file.name();
        let before = match &current.bytes {
            Some(bytes) => {
                write_file(&dir, &dir.join(name), bytes, false).map_err(|e| ImportError::io(&e))?;
                Some(Fingerprint::of(bytes))
            }
            None => None,
        };
        record.files.push(FileRecord {
            name: name.to_string(),
            before,
            after: None,
        });
    }
    record.save(&dir)?;

    // Every pack first: no settings file may name a pack that isn't there.
    for (pack, bytes, sha) in &packs {
        let placed = game_folder(&game, &pack.folder).and_then(|folder_path| {
            let target_path = folder_path.join(&pack.name);
            match (steps.place_pack)(&folder_path, &target_path, bytes) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let there = find_in(&folder_path, &pack.name)?
                        .map(fs::read)
                        .transpose()?
                        .map(|b| <[u8; 32]>::from(Sha256::digest(&b)));
                    if there == Some(*sha) {
                        Ok(false)
                    } else {
                        Err(io::Error::new(io::ErrorKind::AlreadyExists, "another file"))
                    }
                }
                Err(e) => Err(e),
            }
        });
        match placed {
            Ok(true) => record.packs.push(format!("{}/{}", pack.folder, pack.name)),
            Ok(false) => {}
            Err(e) => {
                record.save(&dir)?;
                return Err(if e.kind() == io::ErrorKind::AlreadyExists {
                    ImportError::Changed
                } else {
                    ImportError::Io(format!(
                        "Couldn't copy {} into this install ({e}). Your settings files weren't changed.",
                        pack.name
                    ))
                });
            }
        }
    }
    for (current, doc) in &docs {
        let path = current
            .path
            .clone()
            .unwrap_or_else(|| system.join(current.file.name()));
        (steps.write_ini)(&path, doc).map_err(|e| ImportError::io(&e))?;
    }
    for (file, (_, doc)) in record.files.iter_mut().zip(&docs) {
        file.after = Some(Fingerprint::of(&doc.to_bytes()));
    }
    record.state = State::Done;
    record.save(&dir)?;
    Ok(Applied {
        folder,
        record,
        groups,
    })
}
