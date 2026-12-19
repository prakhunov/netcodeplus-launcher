//! The picture look of the old install: brightness and colours, lighting
//! style, anti-aliasing, texture filtering and bloom, read from the
//! renderer the old install was set to use and written into all six
//! renderer sections here, so the game looks nearly the same whichever
//! renderer the player picks. The renderer the player uses here does not
//! change.
//!
//! The old renderer's settings are read with the formulas of its build,
//! which is known from its binary: the MD5 and size of
//! `<package>.dll`/`.so` next to the settings files, looked up in
//! [`builds::BUILDS`] (made from ACE's file list). The binary is only
//! hashed; nothing of it is run or copied. Each unit is one row of the
//! import list, written with the rest of the import and undone with it.

pub mod builds;
mod md5;
pub mod model;
mod source;
pub mod tone;
pub mod write;

#[cfg(test)]
mod tests;

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use self::builds::Build;
use self::model::{Look, Platform, Profile, Renderer, Unit};
use self::write::{never, Out};
use super::plan::{Entry, Row, Target};
use super::policy::{Group, Key};
use super::read::{find_in, hex, OldFolder};
use crate::ut99::check::{same, Index};
use crate::ut99::preset::SettingsFile;

/// The largest renderer binary hashed (the biggest known is about 5 MB).
const MAX_BINARY_BYTES: u64 = 32 * 1024 * 1024;

/// Why the look is not brought over. Each sentence is what the tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    /// The old install used a renderer this launcher doesn't offer.
    OldRenderer,
    /// The renderer's file is not in the folder.
    NoBinary,
    /// Its file is not a build the launcher knows.
    Unknown,
    /// Files of different builds, and the settings' folder doesn't say
    /// which one they belong to.
    Ambiguous,
}

impl Skip {
    /// What the tab says.
    #[must_use]
    pub const fn sentence(&self) -> &'static str {
        match self {
            Self::OldRenderer => "We can't bring the picture settings over from this install: it uses an older renderer this launcher doesn't offer.",
            Self::NoBinary => "We can't bring the picture settings over from this install: the folder you picked has its settings but not its renderer.",
            Self::Unknown => "We can't bring the picture settings over from this install: its renderer isn't one we know.",
            Self::Ambiguous => "We can't tell which game build these settings belong to, so the picture settings stay as they are.",
        }
    }
}

/// The old install's renderer as identified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The renderer.
    pub renderer: Renderer,
    /// Its formulas.
    pub profile: Profile,
    /// The system it is built for.
    pub platform: Platform,
    /// ACE's name of the build (the first match).
    pub ident: &'static str,
}

/// What [`prepare`] made of the old folder.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    /// The look, or why there is none; `None` when the old folder has no
    /// `UnrealTournament.ini`, or one that names no renderer.
    pub outcome: Option<Result<Look, Skip>>,
    /// The build, when known.
    pub found: Option<Found>,
    /// What the list depends on beyond the settings files: the active
    /// renderer and the size and MD5 of every file of it looked at.
    pub token: String,
}

/// One file of the active renderer: its build, when known.
type Candidate = Option<Build>;

/// `path` resolved, or as given.
fn resolved(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The files `<package>.dll` and `<package>.so` in `dir`, hashed and looked
/// up in `table`; `token` gets a line for each. A file that is not a
/// regular file of at most [`MAX_BINARY_BYTES`] inside `inside`, after
/// links, is passed over.
fn candidates(
    dir: &Path,
    renderer: Renderer,
    inside: &Path,
    table: &[Build],
    token: &mut String,
) -> Vec<Candidate> {
    let mut found = Vec::new();
    for ext in ["dll", "so"] {
        let name = format!("{}.{ext}", renderer.package());
        let Ok(Some(path)) = find_in(dir, &name) else {
            continue;
        };
        if !resolved(&path).starts_with(inside) {
            continue;
        }
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        let mut bytes = Vec::new();
        if file
            .take(MAX_BINARY_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_BINARY_BYTES
        {
            continue;
        }
        let md5 = md5::hex(&bytes);
        let size = bytes.len() as u64;
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        token.push_str(&format!("{}|{file_name}|{size}|{md5}\n", dir.display()));
        let build = table
            .iter()
            .find(|b| {
                b.renderer == renderer
                    && b.size == size
                    && b.md5 == md5
                    && b.file.eq_ignore_ascii_case(&file_name)
            })
            .copied();
        found.push(build);
    }
    found
}

/// The one profile of `builds`, or [`Skip::Ambiguous`] when they differ.
fn one_profile(builds: &[Build]) -> Result<Build, Skip> {
    let first = *builds.first().ok_or(Skip::Unknown)?;
    if builds.iter().all(|b| b.profile == first.profile) {
        Ok(first)
    } else {
        Err(Skip::Ambiguous)
    }
}

/// Identify the build of `renderer` for the settings of `old`: the file
/// next to the settings files decides; without one there, the files in
/// the game's `System` and `System64` folders, when all those the table
/// knows use the same formulas.
fn identify(
    old: &OldFolder,
    renderer: Renderer,
    table: &[Build],
    token: &mut String,
) -> Result<Build, Skip> {
    let inside = resolved(&old.root);
    let beside = candidates(&old.system, renderer, &inside, table, token);
    if !beside.is_empty() {
        let known: Vec<_> = beside.into_iter().flatten().collect();
        return one_profile(&known);
    }
    let system = resolved(&old.system);
    let mut others = Vec::new();
    for name in ["System", "System64"] {
        if let Ok(Some(dir)) = find_in(&old.root, name) {
            if dir.is_dir() && resolved(&dir) != system {
                others.extend(candidates(&dir, renderer, &inside, table, token));
            }
        }
    }
    if others.is_empty() {
        return Err(Skip::NoBinary);
    }
    let known: Vec<_> = others.into_iter().flatten().collect();
    one_profile(&known)
}

/// Read the look of `old` (see the module docs), with the builds of
/// `table`.
#[must_use]
pub fn prepare(old: &OldFolder, table: &[Build]) -> Prepared {
    let Some(file) = old.file(SettingsFile::UnrealTournament) else {
        return Prepared {
            outcome: None,
            found: None,
            token: String::new(),
        };
    };
    let mut token = String::new();
    let renderer = match source::active(file) {
        None => {
            return Prepared {
                outcome: None,
                found: None,
                token,
            }
        }
        Some(Err(device)) => {
            token.push_str(&device);
            Err(Skip::OldRenderer)
        }
        Some(Ok(r)) => Ok(r),
    };
    let found = renderer.and_then(|r| {
        token.push_str(r.section());
        token.push('\n');
        identify(old, r, table, &mut token).map(|b| Found {
            renderer: r,
            profile: b.profile,
            platform: b.platform,
            ident: b.ident,
        })
    });
    match found {
        Ok(found) => Prepared {
            outcome: Some(Ok(source::read(
                file,
                found.renderer,
                found.profile,
                found.platform,
            ))),
            found: Some(found),
            token,
        },
        Err(skip) => Prepared {
            outcome: Some(Err(skip)),
            found: None,
            token,
        },
    }
}

#[cfg(test)]
thread_local! {
    /// A table a test puts in place of [`builds::BUILDS`].
    pub(crate) static TEST_BUILDS: std::cell::RefCell<Option<Vec<Build>>> =
        const { std::cell::RefCell::new(None) };
}

/// [`prepare`] with the builds the import knows ([`builds::BUILDS`]).
#[must_use]
pub fn prepare_known(old: &OldFolder) -> Prepared {
    #[cfg(test)]
    if let Some(table) = TEST_BUILDS.with_borrow(Clone::clone) {
        return prepare(old, &table);
    }
    prepare(old, builds::BUILDS)
}

/// The ids of the look's rows.
pub const TONE: &str = "look:tone";
/// Lighting style.
pub const LIGHT: &str = "look:light";
/// Anti-aliasing.
pub const AA: &str = "look:aa";
/// Texture filtering.
pub const FILTER: &str = "look:filter";
/// Bloom.
pub const BLOOM: &str = "look:bloom";

/// The look's units with their ids and labels; `Absent` units are left
/// out.
#[must_use]
pub fn units(look: &Look) -> Vec<(&'static str, &'static str, Unit<Out>)> {
    fn map<T: Copy>(u: &Unit<T>, f: impl Fn(T) -> Out) -> Unit<Out> {
        match u {
            Unit::Read(v) => Unit::Read(f(*v)),
            Unit::Absent => Unit::Absent,
            Unit::Unreadable => Unit::Unreadable,
        }
    }
    vec![
        (
            TONE,
            "Brightness and colours",
            map(&look.tone, |t| write::tone(&t)),
        ),
        (LIGHT, "Lighting style", map(&look.light, write::light)),
        (AA, "Anti-aliasing", map(&look.aa, write::aa)),
        (
            FILTER,
            "Texture filtering",
            map(&look.filter, write::filter),
        ),
        (BLOOM, "Bloom", map(&look.bloom, write::bloom)),
    ]
}

/// The look's part of the list.
#[derive(Debug, Clone, Default)]
pub struct Listed {
    /// Its rows, for [`Group::Picture`].
    pub rows: Vec<Row>,
    /// The line under the group.
    pub note: Option<String>,
    /// "Kept as it is" lines.
    pub kept: Vec<String>,
}

/// The rows of `prepared` against this install's `target`. A unit is left
/// out whole when any value it writes is one PG checks or requires, one a
/// built-in rule holds, or one the look never writes.
#[must_use]
pub fn list(prepared: &Prepared, target: &Target, index: &Index) -> Listed {
    let mut listed = Listed::default();
    let look = match &prepared.outcome {
        None => return listed,
        Some(Err(skip)) => {
            listed.kept.push(skip.sentence().to_string());
            return listed;
        }
        Some(Ok(look)) => look,
    };
    let marked = |section: &str, key: &str| {
        let is = |f: SettingsFile, s: &str, k: &str| {
            f == SettingsFile::UnrealTournament
                && s.eq_ignore_ascii_case(section)
                && k.eq_ignore_ascii_case(key)
        };
        index.checked.iter().any(|c| is(c.file, &c.section, &c.key))
            || index.forced.iter().any(|c| is(c.file, &c.section, &c.key))
            || crate::ut99::force::governs(SettingsFile::UnrealTournament, section, key)
            || never(section, key)
    };
    for (id, label, unit) in units(look) {
        let out = match unit {
            Unit::Absent => continue,
            Unit::Unreadable => {
                listed.kept.push(format!(
                    "{label} stays as it is here: the launcher can't read it from the folder you picked."
                ));
                continue;
            }
            Unit::Read(out) => out,
        };
        if out.sets.iter().any(|s| marked(s.section, s.key)) {
            listed.kept.push(format!(
                "{label} stays as it is here: PG keeps one of its settings fixed."
            ));
            continue;
        }
        let entries: Vec<Entry> = out
            .sets
            .iter()
            .filter_map(|s| {
                let now = target.get(&Key {
                    file: SettingsFile::UnrealTournament,
                    section: s.section,
                    key: s.key.to_string(),
                });
                (!now.as_deref().is_some_and(|n| same(n, &s.value))).then(|| Entry {
                    file: SettingsFile::UnrealTournament.name().to_string(),
                    section: s.section.to_string(),
                    key: s.key.to_string(),
                    now,
                    yours: s.value.clone(),
                })
            })
            .collect();
        if entries.is_empty() {
            continue;
        }
        listed.rows.push(Row {
            id: id.to_string(),
            group: Group::Picture,
            label: label.to_string(),
            unit: true,
            entries,
            ticked: true,
            note: None,
            packs: Vec::new(),
            left_out: Vec::new(),
            lines: out.lines,
        });
    }
    if !listed.rows.is_empty() {
        listed.note = Some(format!(
            "These come from the {} settings in the folder you picked and are set for every renderer here. The renderer you play with stays the same.",
            look.renderer.name()
        ));
    }
    listed
}

/// The digest Import is sent back: the settings files' digest, joined with
/// the look's `token` when there is one.
#[must_use]
pub fn digest(files: &str, token: &str) -> String {
    if token.is_empty() {
        return files.to_string();
    }
    let mut h = Sha256::new();
    h.update(files.as_bytes());
    h.update(b"\0look\0");
    h.update(token.as_bytes());
    hex(&h.finalize())
}
