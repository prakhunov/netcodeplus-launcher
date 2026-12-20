//! Writing exactly the rows the player saw.
//!
//! [`apply`] works the list out again from the files as they are now and
//! compares: the digest of the other folder's settings files and of its
//! active renderer's file, and every ticked row's settings with
//! both values the player was shown. A row with a question
//! ([`plan::Question`]) is compared with the question as shown and with what
//! the answer writes: Yes the row's settings, No the question's own (then
//! the crosshair list and pick row isn't written: No selects PG's
//! crosshair). Without an answer the row writes nothing; where the list
//! offers no No, that keeps the crosshair list and pick too. Any difference
//! refuses, before anything is written. So does a folder it would write
//! into that is a link or a file ([`super::dest`]). Then, with the game
//! checked closed once more:
//!
//! 1. a snapshot folder `game/LauncherImport/<stamp>` gets a byte-for-byte
//!    copy of every settings file the import writes (only those), and the
//!    record ([`super::Record`]) with `state: writing`;
//! 2. the game is looked for again (the copies take a moment); then every
//!    pack the ticked rows need is copied, each with a move that never
//!    replaces a file. A file of that name that is already there counts
//!    only when it holds the same bytes; otherwise the import stops, as the
//!    list no longer matches. Any other failure stops it too, naming the
//!    pack. Either way no settings file has been touched yet, and packs
//!    already copied stay (they are the player's own and replace nothing);
//! 3. right before the first settings file is written, everything the
//!    writes rest on is looked at again: the game is closed, the folders
//!    are plain, and every settings file still holds the bytes copied in 1
//!    (or is still missing). Packs can take a while, and an editor save or
//!    the game in that time would otherwise be written over and be in
//!    neither the copy nor the result. Any difference stops the import with
//!    no settings file touched;
//! 4. the import is named the latest ([`super::latest`]), so Undo finds it
//!    from here on, whatever happens next;
//! 5. each settings file is written once, every value through
//!    [`IniDoc::set`] ([`tune::edit_doc`]); a section the file lacks is
//!    added at its end. A file the install didn't have is first made empty,
//!    never over a file that showed up meanwhile. `System` is looked at
//!    again right before each file;
//! 6. the record gets the files' new digests and `state: done`.
//!
//! A failure in 5 or 6 leaves `state: writing`, names the file it stopped
//! at and the files already written, and Undo puts the copies back.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::plan::{self, Context, Entry, Target};
use super::policy::{self, Group};
use super::read::{self, find_in};
use super::{dest, latest, package};
use super::{
    write_file, FileRecord, Fingerprint, ImportError, Record, State, RECORD_SCHEMA, SNAPSHOTS,
};
use crate::ut99::boundary::{Closed, Door, Refused};
use crate::ut99::commit;
use crate::ut99::ini::{read_game_file, IniDoc};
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
    /// The row's question as shown, with the answer; `None` for a row the
    /// tab showed without a question.
    #[serde(default)]
    pub answer: Option<Answer>,
}

/// The answer to a row's question ([`plan::Question`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// The question as the tab showed it.
    pub question: String,
    /// Yes or No; `None` when the player didn't answer.
    pub yes: Option<bool>,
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
    /// Sentences for the result: what an answer did, what was left out.
    pub lines: Vec<String>,
}

/// The snapshot folder for `stamp` in `game`: `<stamp>`, or `<stamp>-2` and
/// up when that is taken. Created here, with `LauncherImport` when missing,
/// both plain folders.
fn new_snapshot(
    inside: &Closed<'_>,
    game: &Path,
    stamp: &str,
) -> Result<(String, PathBuf), ImportError> {
    let parent = dest::made(inside, game, SNAPSHOTS)?;
    for n in 1u32..10_000 {
        let name = if n == 1 {
            stamp.to_string()
        } else {
            format!("{stamp}-{n}")
        };
        let dir = parent.join(&name);
        let dest = inside.folder_at(&dir).map_err(|e| ImportError::io(&e))?;
        match fs::create_dir(dest.path()) {
            Ok(()) => return Ok((name, dir)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(ImportError::io(&e)),
        }
    }
    Err(ImportError::Io("too many imports in one second".into()))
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

/// Write the rows of `request` the player saw into the install behind
/// `door`, as the module docs say. Everything is read and checked first;
/// the writes run inside the boundary ([`Door::enter`]: the root proved the
/// launcher's and the game closed right then), which is asked again right
/// before the first settings file is written. `stamp` names the snapshot
/// folder (local time as `YYYYMMDD-HHMMSS`).
///
/// # Errors
///
/// [`ImportError::NotOurs`] for an install the launcher can't prove it
/// made, [`ImportError::Folder`] for the other folder, [`ImportError::Changed`]
/// when anything differs from what the player saw, [`ImportError::Nothing`]
/// with no row or nothing to write, [`ImportError::Unanswered`] when the
/// only rows sent have an unanswered question, [`ImportError::GameRunning`],
/// [`ImportError::Io`] for a
/// folder that is a link; nothing is written for any of them before the
/// snapshot, and no settings file after it. [`ImportError::Io`] while
/// writing.
pub fn apply(
    door: &Door<'_>,
    request: Request<'_>,
    ctx: &Context<'_>,
    stamp: &str,
    now: DateTime<Utc>,
) -> Result<Applied, ImportError> {
    apply_with(
        door,
        request,
        ctx,
        (stamp, now),
        &mut Steps {
            place_pack: &mut |inside, dir, target, bytes| {
                write_file(inside, dir, target, bytes, false)
            },
            write_ini: &mut |inside, path, doc| {
                let dest = inside.file_at(path)?;
                let tmp = doc.staged_beside(path)?;
                commit::replace_atomic(inside, tmp, &dest)
            },
        },
    )
}

/// Place a pack's bytes at a target path, in the folder given, never over a
/// file (an error of kind [`io::ErrorKind::AlreadyExists`]).
pub type PlacePack<'a> = dyn FnMut(&Closed<'_>, &Path, &Path, &[u8]) -> io::Result<()> + 'a;

/// The two kinds of write [`apply_with`] makes, given so a caller can watch
/// or fail them. Both run inside the boundary.
pub struct Steps<'a> {
    /// Place a pack ([`PlacePack`]).
    pub place_pack: &'a mut PlacePack<'a>,
    /// Write a settings file over the one at the path, in one step.
    pub write_ini: &'a mut dyn FnMut(&Closed<'_>, &Path, &IniDoc) -> io::Result<()>,
}

/// [`apply`] with its writes given.
///
/// # Errors
///
/// As [`apply`].
pub fn apply_with(
    door: &Door<'_>,
    request: Request<'_>,
    ctx: &Context<'_>,
    (stamp, now): (&str, DateTime<Utc>),
    steps: &mut Steps<'_>,
) -> Result<Applied, ImportError> {
    let root = door.root();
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
    let crosshairs = format!("unit:{}", policy::CROSSHAIR_UNIT);
    let igplus_crosshair = format!("unit:{}", policy::IGPLUS_CROSSHAIR_UNIT);
    let mut seen = HashSet::new();
    // Each row written with what it writes, and whether No was the answer.
    let mut chosen: Vec<(&plan::Row, &[Entry], bool)> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut unanswered = false;
    let mut pg_crosshair = false;
    // Without a No, an answer other than Yes keeps both crosshairs: why.
    let mut declined: Option<String> = None;
    for pick in picks {
        if !seen.insert(pick.id.as_str()) {
            return Err(ImportError::Changed);
        }
        let row = plan
            .preview
            .rows()
            .find(|r| r.id == pick.id)
            .ok_or(ImportError::Changed)?;
        // An answer counts only for the question the list asks now.
        let asked = pick.answer.as_ref().map(|a| a.question.as_str());
        if asked != row.question.as_ref().map(|q| q.text.as_str()) {
            return Err(ImportError::Changed);
        }
        let (entries, no): (&[Entry], bool) = match (
            &row.question,
            pick.answer.as_ref().and_then(|a| a.yes),
        ) {
            (Some(q), None) if q.no_label.is_none() => {
                declined = Some(q.no_line.clone());
                continue;
            }
            (Some(_), None) => {
                unanswered = true;
                lines.push(format!(
                        "{} wasn't imported, because its question wasn't answered. To import it, choose the folder again and answer the question.",
                        row.label
                    ));
                continue;
            }
            (Some(q), Some(false)) => {
                // No is answered only where the list offers it.
                if q.no_label.is_none() {
                    return Err(ImportError::Changed);
                }
                lines.push(q.no_line.clone());
                pg_crosshair = true;
                (&q.no, true)
            }
            (None | Some(_), _) => (&row.entries, false),
        };
        if pick.entries != entries {
            return Err(ImportError::Changed);
        }
        if !no && row.id == igplus_crosshair {
            lines.extend(row.left_out.iter().cloned());
        }
        chosen.push((row, entries, no));
    }
    // No selects PG's crosshair, which takes the place of the crosshair
    // list and pick from the other folder.
    if pg_crosshair {
        if let Some(at) = chosen.iter().position(|(r, _, _)| r.id == crosshairs) {
            let (row, _, _) = chosen.remove(at);
            lines.push(format!(
                "{} wasn't imported, because you chose PG's crosshair.",
                row.label
            ));
        }
    }
    // Declined: the crosshair list and pick stay this install's too.
    if let Some(line) = &declined {
        chosen.retain(|(r, _, _)| r.id != crosshairs);
        lines.push(line.clone());
    }
    let mut groups: Vec<(Group, usize, usize)> = Vec::new();
    for (row, entries, _) in &chosen {
        match groups.iter_mut().find(|(g, _, _)| *g == row.group) {
            Some(g) => {
                g.1 += 1;
                g.2 += entries.len();
            }
            None => groups.push((row.group, 1, entries.len())),
        }
    }
    groups.sort_by_key(|(g, _, _)| Group::ALL.iter().position(|x| x == g));

    // The packs of the rows written, once each, read and checked again
    // now. No writes none of its row's packs.
    let pack_rows: HashSet<&str> = chosen
        .iter()
        .filter(|(_, _, no)| !no)
        .map(|(r, _, _)| r.id.as_str())
        .collect();
    let mut packs: Vec<(plan::PackCopy, Vec<u8>, [u8; 32])> = Vec::new();
    for source in plan
        .packs
        .iter()
        .filter(|p| pack_rows.contains(p.row.as_str()))
    {
        if packs.iter().any(|(p, _, _)| {
            p.folder == source.pack.folder && p.name.eq_ignore_ascii_case(&source.pack.name)
        }) {
            continue;
        }
        // Its real path when planned: a link put there since is not followed.
        let bytes = read_game_file(&source.path).map_err(|_| ImportError::Changed)?;
        let sha: [u8; 32] = Sha256::digest(&bytes).into();
        if sha != source.sha256 || package::check(&bytes).is_err() {
            return Err(ImportError::Changed);
        }
        packs.push((source.pack.clone(), bytes, sha));
    }

    let edits: Vec<(SettingsFile, Edit<'_>)> = chosen
        .iter()
        .flat_map(|(_, entries, _)| entries.iter())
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
    if edits.is_empty() && packs.is_empty() {
        return Err(match (unanswered, declined) {
            (true, _) => ImportError::Unanswered,
            (false, Some(line)) => ImportError::Kept(line),
            (false, None) => ImportError::Nothing,
        });
    }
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

    // Every folder the import writes into, before anything is written.
    dest::checked(&game, "System")?;
    dest::checked(&game, SNAPSHOTS)?;
    for (pack, _, _) in &packs {
        dest::checked(&game, &pack.folder)?;
    }
    let source = old.picked.display().to_string();
    door.enter(|inside| {
        let (folder, dir) = new_snapshot(inside, &game, stamp)?;
        let mut record = Record {
            schema: RECORD_SCHEMA,
            source,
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
                    write_file(inside, &dir, &dir.join(name), bytes, false)
                        .map_err(|e| ImportError::io(&e))?;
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
        record.save(inside, &dir)?;

        // The boundary's checks again right before the first pack: the
        // copies above take a moment, and a game started meanwhile gets no
        // pack and no settings file.
        if let Err(e) = inside.recheck() {
            record.save(inside, &dir)?;
            return Err(refused(e));
        }
        // Every pack first: no settings file may name a pack that isn't there.
        for (pack, bytes, sha) in &packs {
            let placed = match dest::made(inside, &game, &pack.folder) {
                Ok(folder_path) => place(inside, steps, &folder_path, &pack.name, bytes, sha)
                    .map_err(|e| {
                        if e.kind() == io::ErrorKind::AlreadyExists {
                            ImportError::Changed
                        } else {
                            ImportError::Io(format!(
                                "Couldn't copy {} into this install ({e}). Your settings files weren't changed.",
                                pack.name
                            ))
                        }
                    }),
                Err(e) => Err(e),
            };
            match placed {
                Ok(true) => record.packs.push(format!("{}/{}", pack.folder, pack.name)),
                Ok(false) => {}
                Err(e) => {
                    record.save(inside, &dir)?;
                    return Err(e);
                }
            }
        }

        let (system, writes) = match commit_point(inside, &game, &folder, &docs) {
            Ok(writes) => writes,
            Err(e) => {
                record.save(inside, &dir)?;
                return Err(e);
            }
        };
        record.save(inside, &dir)?;
        let snapshots = dest::checked(&game, SNAPSHOTS)?;
        latest::point(inside, &snapshots, &folder)?;

        let names: Vec<&str> = docs
            .iter()
            .map(|(current, _)| current.file.name())
            .collect();
        for (i, ((current, doc), path)) in docs.iter().zip(&writes).enumerate() {
            let stop = |e: String| stopped(&e, names[i], &names[..i]);
            // System is looked at again right before each change: one
            // swapped for a link after an earlier file stops the import there.
            let plain =
                || dest::still(&game, &[system.as_path()]).map_err(|e| stop(e.to_string()));
            if current.bytes.is_none() {
                // Made empty first, never over a file that showed up since
                // the check just made, then written like the others.
                plain()?;
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .map_err(|e| {
                        stop(if e.kind() == io::ErrorKind::AlreadyExists {
                            format!(
                                "{} showed up while the import ran, so the import left it as it is",
                                names[i]
                            )
                        } else {
                            e.to_string()
                        })
                    })?;
            }
            plain()?;
            (steps.write_ini)(inside, path, doc).map_err(|e| stop(e.to_string()))?;
        }
        for (file, (_, doc)) in record.files.iter_mut().zip(&docs) {
            file.after = Some(Fingerprint::of(&doc.to_bytes()));
        }
        record.state = State::Done;
        dest::still(&game, &[dir.as_path()]).map_err(|e| {
            ImportError::Io(format!(
                "{e}. Your settings files were written, but the import couldn't note that it finished."
            ))
        })?;
        record.save(inside, &dir)?;
        Ok(Applied {
            folder,
            record,
            groups,
            lines,
        })
    })
    .map_err(refused)?
}

/// What the import says when the boundary was not entered.
pub(crate) fn refused(e: Refused) -> ImportError {
    match e {
        Refused::GameRunning => ImportError::GameRunning,
        Refused::NotOurs(e) => ImportError::NotOurs(e.to_string()),
    }
}

/// The error of an import stopped by `error` at the settings file `at`,
/// after the files `written` were written.
fn stopped(error: &str, at: &str, written: &[&str]) -> ImportError {
    let error = error.trim_end_matches('.');
    ImportError::Io(match written {
        [] => format!("{error}. The import stopped at {at}."),
        [_] => format!(
            "{error}. The import stopped at {at}; {} was already written.",
            dest::names(written)
        ),
        _ => format!(
            "{error}. The import stopped at {at}; {} were already written.",
            dest::names(written)
        ),
    })
}

/// Place one pack named `name` into `folder` through `steps`: `Ok(true)`
/// when copied, `Ok(false)` when a file of that name with the same bytes is
/// there already, an error of kind [`io::ErrorKind::AlreadyExists`] for
/// another file there.
fn place(
    inside: &Closed<'_>,
    steps: &mut Steps<'_>,
    folder: &Path,
    name: &str,
    bytes: &[u8],
    sha: &[u8; 32],
) -> io::Result<bool> {
    let target = folder.join(name);
    match (steps.place_pack)(inside, folder, &target, bytes) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let there = find_in(folder, name)?
                .map(|p| read_game_file(&p))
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
}

/// Everything the settings writes rest on, looked at again right before the
/// first one (module docs, step 3): the boundary's checks (the game closed,
/// the root the launcher's) are asked again ([`Closed::recheck`]), `System`
/// and the snapshot folder `folder` are plain folders, and every file of
/// `docs` holds the bytes it had when the copies were made, or is still
/// missing. Returns `System` and the path each file is written at, in the
/// order of `docs`.
fn commit_point(
    inside: &Closed<'_>,
    game: &Path,
    folder: &str,
    docs: &[(&plan::TargetFile, IniDoc)],
) -> Result<(PathBuf, Vec<PathBuf>), ImportError> {
    inside.recheck().map_err(refused)?;
    let system = dest::made(inside, game, "System")?;
    dest::snapshot(game, folder)?;
    let mut paths = Vec::with_capacity(docs.len());
    for (current, _) in docs {
        let name = current.file.name();
        let found = find_in(&system, name).map_err(|e| ImportError::io(&e))?;
        let now = found
            .as_deref()
            .map(read_game_file)
            .transpose()
            .map_err(|e| ImportError::io(&e))?;
        if now != current.bytes {
            return Err(ImportError::Changed);
        }
        paths.push(found.unwrap_or_else(|| system.join(name)));
    }
    Ok((system, paths))
}
