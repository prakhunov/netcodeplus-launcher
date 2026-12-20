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
use self::tone::D3d9Gamma;
use self::write::Out;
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

/// One file of the active renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Candidate {
    /// A build of the table.
    Known(Build),
    /// Read, but no build the table knows.
    Unknown,
    /// There, but not a regular file of at most [`MAX_BINARY_BYTES`] inside
    /// the folder it may come from, or not readable.
    Unusable,
}

/// `path` resolved, or as given.
fn resolved(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The bytes of the file at `path` when it is a regular file of at most
/// [`MAX_BINARY_BYTES`] whose real path is inside `inside`. Anything else is
/// refused before it is opened (a pipe would block the open) and again
/// through the handle.
fn read_binary(path: &Path, inside: &Path) -> Option<Vec<u8>> {
    let real = fs::canonicalize(path).ok()?;
    if !real.starts_with(inside) || !fs::metadata(&real).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let file = fs::File::open(&real).ok()?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BINARY_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_BINARY_BYTES).then_some(bytes)
}

/// The files `<package>.dll` and `<package>.so` in `dir`, each hashed and
/// looked up in `table`, or [`Candidate::Unusable`] (see [`read_binary`]);
/// `token` gets a line for each.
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
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(bytes) = read_binary(&path, inside) else {
            token.push_str(&format!("{}|{file_name}|unusable\n", dir.display()));
            found.push(Candidate::Unusable);
            continue;
        };
        let md5 = md5::hex(&bytes);
        let size = bytes.len() as u64;
        token.push_str(&format!("{}|{file_name}|{size}|{md5}\n", dir.display()));
        let build = table.iter().find(|b| {
            b.renderer == renderer
                && b.size == size
                && b.md5 == md5
                && b.file.eq_ignore_ascii_case(&file_name)
        });
        found.push(build.map_or(Candidate::Unknown, |b| Candidate::Known(*b)));
    }
    found
}

/// The one build of `found` to read with: [`Skip::Unknown`] when any file
/// is unusable or none is known, [`Skip::Ambiguous`] when the known ones
/// use different formulas. With `strict`, a file the table doesn't know
/// beside a known one is [`Skip::Ambiguous`] too: the settings may belong
/// to the unknown build, whose formulas can't be told.
fn one_profile(found: &[Candidate], strict: bool) -> Result<Build, Skip> {
    if found.contains(&Candidate::Unusable) {
        return Err(Skip::Unknown);
    }
    let known: Vec<Build> = found
        .iter()
        .filter_map(|c| match c {
            Candidate::Known(b) => Some(*b),
            Candidate::Unknown | Candidate::Unusable => None,
        })
        .collect();
    let first = *known.first().ok_or(Skip::Unknown)?;
    if strict && found.contains(&Candidate::Unknown) {
        return Err(Skip::Ambiguous);
    }
    if known.iter().all(|b| b.profile == first.profile) {
        Ok(first)
    } else {
        Err(Skip::Ambiguous)
    }
}

/// Identify the build of `renderer` for the settings of `old`.
///
/// - The files next to the settings files decide; one that is there but
///   can't be read or isn't known refuses the look.
/// - Only when there is none there, the `System` and `System64` folders of
///   the UT99 folder: all their known files must use the same formulas
///   (files there the table doesn't know are passed over).
///
/// Nothing outside the folder the player picked is read: a link that leads
/// out of it counts as a file that can't be read.
fn identify(
    old: &OldFolder,
    renderer: Renderer,
    table: &[Build],
    token: &mut String,
) -> Result<Build, Skip> {
    let beside = candidates(&old.system, renderer, &old.boundary, table, token);
    if !beside.is_empty() {
        return one_profile(&beside, true);
    }
    let system = resolved(&old.system);
    let mut others = Vec::new();
    for name in ["System", "System64"] {
        let Ok(Some(dir)) = find_in(&old.root, name) else {
            continue;
        };
        let real = resolved(&dir);
        if !real.is_dir() || !real.starts_with(&old.boundary) || real == system {
            continue;
        }
        others.extend(candidates(&dir, renderer, &old.boundary, table, token));
    }
    if others.is_empty() {
        return Err(Skip::NoBinary);
    }
    one_profile(&others, false)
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
/// out. `d3d9` is how Direct3D 9 draws its gamma in this install.
#[must_use]
pub fn units(look: &Look, d3d9: D3d9Gamma) -> Vec<(&'static str, &'static str, Unit<Out>)> {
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
            map(&look.tone, |t| write::tone(&t, d3d9)),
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

/// How Direct3D 9 draws its gamma in this install, from its section as it
/// is now. The shader counts whenever it can be used: `UseFragmentProgram`
/// on and `UseShaderGamma` not `Never`. `Non-fullscreen` counts too,
/// because the game switches between fullscreen and a window while it
/// runs. A value the game would not take counts as the shader, so the
/// darkest shades are never folded. The player's own choice is only read,
/// never changed.
fn d3d9_gamma(target: &Target) -> D3d9Gamma {
    let get = |key: &str| {
        target
            .get(&Key {
                file: SettingsFile::UnrealTournament,
                section: Renderer::D3d9.section(),
                key: key.to_string(),
            })
            .map(|v| v.trim().to_ascii_lowercase())
    };
    let fragment = get("UseFragmentProgram")
        .is_some_and(|v| !matches!(v.as_str(), "false" | "no" | "off" | "0"));
    let never = get("UseShaderGamma").is_none_or(|v| matches!(v.as_str(), "never" | "0"));
    if fragment && !never {
        D3d9Gamma::Shader
    } else {
        D3d9Gamma::Ramp
    }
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
pub fn list(prepared: &Prepared, old: &OldFolder, target: &Target, index: &Index) -> Listed {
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
            || !write::allowed(section, key)
    };
    for (id, label, unit) in units(look, d3d9_gamma(target)) {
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
                    old: own_value(old, look, s.section, s.key),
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
            lines: out.line().into_iter().collect(),
            question: None,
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

/// The old folder's own value for a picture setting: only the old active
/// renderer's section, and the client `Brightness` the look was read from.
fn own_value(old: &OldFolder, look: &Look, section: &str, key: &str) -> Option<String> {
    let file = old.file(SettingsFile::UnrealTournament)?;
    if write::CLIENTS
        .iter()
        .any(|c| c.eq_ignore_ascii_case(section))
    {
        return file.get(&look.client, "Brightness");
    }
    if look.renderer.section().eq_ignore_ascii_case(section) {
        return file.get(section, key);
    }
    None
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
