//! What the import would change: the other folder's values joined with this
//! install's files and the settings index of its build.
//!
//! A setting of [`policy::list`] is offered when all of these hold:
//!
//! - the installed build reads it: a key of [`policy::INPUT_KEYS`] or an
//!   alias in `[Engine.Input]`, otherwise a key the settings index knows;
//! - the other folder has it and its value passes the checks of
//!   [`validate`];
//! - the game reads it as another value than this install's ([`same`]);
//! - every package it names is in this install, or a crosshair or hit sound
//!   pack the import can copy ([`Pack`]).
//!
//! A unit is offered whole or not at all. What is not offered although it
//! differs is named in the "Kept as it is" list, without its value.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::package::{self, Wanted};
use super::policy::{self, Group, Item, Key, Kind, Never};
use super::read::{self, find_in, OldFolder};
use crate::ut99::check::{same, Index};
use crate::ut99::ini::IniDoc;
use crate::ut99::preset::{is_device_name, SettingsFile};

/// The longest value brought over.
pub const MAX_VALUE_CHARS: usize = 1024;

/// The packs PG's preset ships or names (`launcher/ut99/preset/packages.txt`
/// of FragMath: its packs and the package its servers send). Their names
/// are never taken by a copied pack.
pub const PRESET_PACKAGES: [&str; 7] = [
    "ZaxXHair",
    "CrossDot",
    "CustomXHair",
    "1337patsui",
    "finalzjehitsounds",
    "xgamesoundz",
    "InstaGibPlusAssets_v2",
];

/// The folders the game finds packages in, and the extensions it finds there.
const PACKAGE_FOLDERS: [&str; 5] = ["System", "Textures", "Sounds", "Music", "Maps"];
const PACKAGE_EXTENSIONS: [&str; 5] = ["u", "utx", "uax", "umx", "unr"];

/// Package names a copied pack may never take: every file of the current
/// verified content index and every pack of the preset, compared without
/// regard to ASCII case, whatever folder they are in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reserved {
    names: HashSet<String>,
}

impl Reserved {
    /// The names of the content index's files (`Folder/Name.ext` paths) and
    /// of [`PRESET_PACKAGES`].
    pub fn new<'a>(content_paths: impl IntoIterator<Item = &'a str>) -> Self {
        let names = content_paths
            .into_iter()
            .map(|p| p.rsplit('/').next().unwrap_or(p))
            .map(|n| n.split('.').next().unwrap_or(n).to_ascii_lowercase())
            .chain(PRESET_PACKAGES.iter().map(|p| p.to_ascii_lowercase()))
            .collect();
        Self { names }
    }

    /// Whether `package` is reserved.
    #[must_use]
    pub fn has(&self, package: &str) -> bool {
        self.names.contains(&package.to_ascii_lowercase())
    }
}

/// One of this install's settings files as read for the import.
#[derive(Debug, Clone)]
pub struct TargetFile {
    /// Which file.
    pub file: SettingsFile,
    /// Where it is, as spelled on disk; `None` when the install has none.
    pub path: Option<PathBuf>,
    /// Its bytes as read; `None` when the install has none.
    pub bytes: Option<Vec<u8>>,
    /// The file parsed (empty when there is none).
    pub doc: IniDoc,
}

/// This install's game folder and its settings files.
#[derive(Debug, Clone)]
pub struct Target {
    /// The game folder (`<root>/game`).
    pub game: PathBuf,
    /// The three files, in [`SettingsFile::ALL`] order.
    pub files: Vec<TargetFile>,
    /// Lower-case base names of the packages in each of the game's package
    /// folders, by lower-case folder name.
    packages: HashMap<String, HashSet<String>>,
}

impl Target {
    /// Read this install's settings files and package names.
    ///
    /// # Errors
    ///
    /// A sentence for the tab when a file can't be read, or is damaged.
    pub fn load(game: &Path) -> Result<Self, String> {
        let system = find_in(game, "System")
            .map_err(|e| format!("Couldn't read this install's System folder: {e}."))?
            .unwrap_or_else(|| game.join("System"));
        let mut files = Vec::new();
        for file in SettingsFile::ALL {
            let path = find_in(&system, file.name())
                .map_err(|e| format!("Couldn't read this install's {}: {e}.", file.name()))?;
            let bytes =
                match &path {
                    Some(p) => Some(fs::read(p).map_err(|e| {
                        format!("Couldn't read this install's {}: {e}.", file.name())
                    })?),
                    None => None,
                };
            let doc = IniDoc::parse(bytes.as_deref().unwrap_or_default());
            if doc.is_undecodable() {
                return Err(format!(
                    "This install's {} is damaged. Restore PG's settings for it first.",
                    file.name()
                ));
            }
            files.push(TargetFile {
                file,
                path,
                bytes,
                doc,
            });
        }
        let mut packages = HashMap::new();
        for folder in PACKAGE_FOLDERS {
            let mut names = HashSet::new();
            if let Ok(Some(dir)) = find_in(game, folder) {
                if let Ok(entries) = fs::read_dir(&dir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                        if let Some((stem, ext)) = name.rsplit_once('.') {
                            if PACKAGE_EXTENSIONS.contains(&ext) {
                                names.insert(format!("{stem}.{ext}"));
                            }
                        }
                    }
                }
            }
            packages.insert(folder.to_ascii_lowercase(), names);
        }
        Ok(Self {
            game: game.to_path_buf(),
            files,
            packages,
        })
    }

    /// The file `file`.
    #[must_use]
    pub fn file(&self, file: SettingsFile) -> &TargetFile {
        self.files
            .iter()
            .find(|f| f.file == file)
            .unwrap_or(&self.files[0])
    }

    /// The value the game reads for `key`.
    #[must_use]
    pub fn get(&self, key: &Key) -> Option<String> {
        read::get(&self.file(key.file).doc, key.section, &key.key)
    }

    /// Whether the game finds the package `name` in this install where a
    /// setting of `kind` looks for it.
    fn has_package(&self, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        [
            ("system", "u"),
            ("textures", "utx"),
            ("sounds", "uax"),
            ("music", "umx"),
        ]
        .iter()
        .any(|(folder, ext)| {
            self.packages
                .get(*folder)
                .is_some_and(|n| n.contains(&format!("{lower}.{ext}")))
        })
    }

    /// Whether any package file of the base name `name` is in a folder the
    /// game searches.
    fn name_taken(&self, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        self.packages.values().any(|names| {
            PACKAGE_EXTENSIONS
                .iter()
                .any(|ext| names.contains(&format!("{lower}.{ext}")))
        })
    }
}

/// One setting a row writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The file's name.
    pub file: String,
    /// The section.
    pub section: String,
    /// The key.
    pub key: String,
    /// This install's value as the game reads it; `None` when not set.
    pub now: Option<String>,
    /// The other folder's value, written as it is.
    pub yours: String,
}

/// A pack the import copies from the other folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackCopy {
    /// The folder of the game it goes into (`Textures`, `Sounds`).
    pub folder: String,
    /// Its file name.
    pub name: String,
    /// Its size in bytes.
    pub bytes: u64,
}

/// One box of the list: a setting, or a unit of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    /// Stable name of the row, sent back by Import.
    pub id: String,
    /// The group it is in.
    pub group: Group,
    /// What the tab calls it.
    pub label: String,
    /// A unit of several settings.
    pub unit: bool,
    /// What it writes: the settings whose value changes.
    pub entries: Vec<Entry>,
    /// Ticked to start with.
    pub ticked: bool,
    /// One sentence about it, when there is something to say.
    pub note: Option<String>,
    /// Packs copied with it.
    pub packs: Vec<PackCopy>,
}

/// A group of the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GroupView {
    /// Which group.
    pub group: Group,
    /// What the tab calls it.
    pub label: &'static str,
    /// Its rows; never empty.
    pub rows: Vec<Row>,
    /// Lines under the group.
    pub notes: Vec<String>,
}

/// What the tab shows before anything is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Preview {
    /// The folder the player picked.
    pub source: String,
    /// The settings files found and read.
    pub found: Vec<String>,
    /// One sentence per file there that was not read.
    pub unread: Vec<String>,
    /// Digest of what was read; sent back by Import.
    pub digest: String,
    /// The groups with something to import.
    pub groups: Vec<GroupView>,
    /// "Kept as it is": one sentence each.
    pub kept: Vec<String>,
    /// The other folder has demos or screenshots, which stay there.
    pub demos: bool,
}

/// Where a pack to copy comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackSource {
    /// The row it belongs to.
    pub row: String,
    /// The pack as the tab shows it.
    pub pack: PackCopy,
    /// The file in the other folder.
    pub path: PathBuf,
    /// SHA-256 of the bytes that passed the check.
    pub sha256: [u8; 32],
}

/// A preview and what Import needs besides it.
#[derive(Debug, Clone)]
pub struct Plan {
    /// What the tab shows.
    pub preview: Preview,
    /// The packs to copy.
    pub packs: Vec<PackSource>,
}

/// Why a value is not brought over.
fn validate(
    key: &Key,
    value: &str,
    pg: Option<&str>,
    single_byte: bool,
) -> Result<(), &'static str> {
    const UNSAFE: &str = "it has characters the launcher can't read safely.";
    if value.chars().count() > MAX_VALUE_CHARS {
        return Err("it is too long.");
    }
    if single_byte && !value.is_ascii() {
        return Err(UNSAFE);
    }
    if value.chars().any(|c| c.is_control() && c != '\t') {
        return Err(UNSAFE);
    }
    if value.starts_with([' ', '\t'])
        || (value.len() >= 2 && value.starts_with('"') && value.ends_with('"'))
    {
        return Err("it can't be written so the game reads it the same.");
    }
    let invalid = "it isn't a value this setting takes.";
    if let Some(members) = (key.file == SettingsFile::InstaGibPlus)
        .then(|| policy::enum_members(&key.key))
        .flatten()
    {
        return if members.contains(&value) {
            Ok(())
        } else {
            Err("this version of InstaGibPlus doesn't use that value.")
        };
    }
    let name = key.key.to_ascii_lowercase();
    if key.section == policy::DEFAULT_PLAYER && name == "name" && value.trim().is_empty() {
        return Err(invalid);
    }
    let Some(pg) = pg.map(str::trim) else {
        return Ok(());
    };
    if pg.eq_ignore_ascii_case("true") || pg.eq_ignore_ascii_case("false") {
        return if value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("false") {
            Ok(())
        } else {
            Err(invalid)
        };
    }
    // A colour: every field one of R, G, B, A with a byte value, and every
    // field PG's value has. The game writes A too where PG's file leaves it
    // out.
    if let Some(fields) = colour(pg) {
        let ok = colour(value).is_some_and(|v| {
            v.iter().all(|(_, x)| (0..=255).contains(x))
                && fields
                    .iter()
                    .all(|(m, _)| v.iter().any(|(n, _)| m.eq_ignore_ascii_case(n)))
        });
        return if ok { Ok(()) } else { Err(invalid) };
    }
    if crate::ut99::check::as_number(pg).is_some() {
        let Some(n) = crate::ut99::check::as_number(value) else {
            return Err(invalid);
        };
        let range: Option<(f64, f64)> = match name.as_str() {
            "desiredfov" | "defaultfov" | "desirednarrowfov" => Some((1.0, 179.0)),
            "mousesensitivity" => Some((f64::MIN_POSITIVE, 1000.0)),
            "opacity" => Some((1.0, 16.0)),
            "crosshaircount" => Some((0.0, 20.0)),
            "crosshair" => Some((0.0, 19.0)),
            "soundvolume" | "musicvolume" => Some((0.0, 255.0)),
            _ => None,
        };
        return match range {
            Some((lo, hi)) if !(lo..=hi).contains(&n) => Err(invalid),
            _ => Ok(()),
        };
    }
    Ok(())
}

/// The fields of a value of the shape `(R=1,G=2,B=3)` with whole numbers;
/// `None` for any other value.
fn colour(value: &str) -> Option<Vec<(String, i64)>> {
    let inner = value.strip_prefix('(')?.strip_suffix(')')?;
    inner
        .split(',')
        .map(|part| {
            let (name, number) = part.split_once('=')?;
            let name = name.trim();
            let ok = name.len() == 1 && "RGBA".contains(name.to_ascii_uppercase().as_str());
            ok.then(|| number.trim().parse().ok().map(|n| (name.to_string(), n)))
                .flatten()
        })
        .collect()
}

/// The package a setting's value names, the object in it, what kind of
/// object, and whether the import may copy the pack. `None` when the value
/// names no package.
fn names_package(key: &Key, value: &str) -> Option<(String, Vec<String>, Wanted, bool)> {
    let lower = key.key.to_ascii_lowercase();
    let (reference, wanted, copy) = if lower.starts_with("crosshairs[") {
        (value.to_string(), Wanted::Texture, true)
    } else if lower.starts_with("crosshairlayers[") {
        (layer_texture(value)?, Wanted::Texture, true)
    } else if lower.starts_with("shitsound[") {
        (value.to_string(), Wanted::Sound, true)
    } else if key.section == policy::DEFAULT_PLAYER
        && matches!(
            lower.as_str(),
            "class" | "skin" | "face" | "voice" | "overrideclass"
        )
    {
        (value.to_string(), Wanted::Texture, false)
    } else {
        return None;
    };
    let reference = reference.trim();
    if reference.is_empty() || reference.eq_ignore_ascii_case("None") {
        return None;
    }
    let mut parts = reference.split('.');
    let package = parts.next()?.to_string();
    let object: Vec<String> = parts.map(str::to_string).collect();
    Some((package, object, wanted, copy))
}

/// The `Texture=` field of an InstaGibPlus crosshair layer.
fn layer_texture(value: &str) -> Option<String> {
    let at = value.to_ascii_lowercase().find("texture=")?;
    let rest = &value[at + "texture=".len()..];
    let text = match rest.strip_prefix('"') {
        Some(quoted) => &quoted[..quoted.find('"')?],
        None => &rest[..rest.find([',', ')']).unwrap_or(rest.len())],
    };
    Some(text.to_string())
}

/// Whether `name` can be a file name the launcher writes.
fn plain_package_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 60
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !is_device_name(name)
}

/// What [`build`] needs besides the two folders.
pub struct Context<'a> {
    /// The settings index of the installed build.
    pub index: &'a Index,
    /// Names a copied pack may not take; `None` without a verified content
    /// index, when no pack is copied.
    pub reserved: Option<&'a Reserved>,
}

struct Builder<'a> {
    old: &'a OldFolder,
    target: &'a Target,
    ctx: &'a Context<'a>,
    kept: Vec<String>,
    packs: Vec<PackSource>,
}

impl Builder<'_> {
    /// Whether the installed build reads `key`.
    fn reads(&self, key: &Key) -> bool {
        if key.file == SettingsFile::User && key.section == policy::INPUT {
            let name = key.key.as_str();
            return policy::INPUT_KEYS
                .iter()
                .any(|k| k.eq_ignore_ascii_case(name))
                || name
                    .strip_prefix("Aliases[")
                    .and_then(|r| r.strip_suffix(']'))
                    .and_then(|n| n.parse::<usize>().ok())
                    .is_some_and(|n| n < policy::ALIASES);
        }
        let marked = |file: SettingsFile, section: &str, k: &str| {
            file == key.file
                && section.eq_ignore_ascii_case(key.section)
                && k.eq_ignore_ascii_case(&key.key)
        };
        self.ctx
            .index
            .known(key.file, key.section, &key.key)
            .is_some()
            && !self
                .ctx
                .index
                .checked
                .iter()
                .any(|c| marked(c.file, &c.section, &c.key))
            && !self
                .ctx
                .index
                .forced
                .iter()
                .any(|c| marked(c.file, &c.section, &c.key))
    }

    fn old_value(&self, key: &Key) -> Option<(String, bool)> {
        let file = self.old.file(key.file)?;
        file.get(key.section, &key.key)
            .map(|v| (v, file.single_byte))
    }

    fn pg_value(&self, key: &Key) -> Option<String> {
        self.ctx
            .index
            .known(key.file, key.section, &key.key)
            .map(|k| k.value.clone())
            .or_else(|| self.target.get(key))
    }

    /// Whether this install's file names `package` in `section`.
    fn target_names(&self, file: SettingsFile, section: &str, package: &str) -> bool {
        let prefix = format!("{}.", package.to_ascii_lowercase());
        self.target.file(file).doc.entries(section).any(|(_, v)| {
            let v = v.to_ascii_lowercase();
            v.starts_with(&prefix)
                || v.contains(&format!("\"{prefix}"))
                || v.contains(&format!("={prefix}"))
        })
    }

    /// The pack the entries of a row need copied, or why the row can't
    /// come over.
    fn packages(
        &self,
        row: &str,
        label: &str,
        entries: &[(Key, String)],
    ) -> Result<Vec<PackSource>, String> {
        let mut out: Vec<PackSource> = Vec::new();
        for (key, value) in entries {
            let Some((package, object, wanted, copy)) = names_package(key, value) else {
                continue;
            };
            if self.target.has_package(&package)
                || self.target_names(key.file, key.section, &package)
                || out
                    .iter()
                    .any(|p| p.pack.name.split('.').next() == Some(package.as_str()))
            {
                continue;
            }
            let (folder, ext) = match wanted {
                Wanted::Texture => ("Textures", "utx"),
                Wanted::Sound => ("Sounds", "uax"),
            };
            let file_name = format!("{package}.{ext}");
            let missing = format!("{label}: needs {file_name}, which this install doesn't have.");
            if !copy || !plain_package_name(&package) {
                return Err(missing);
            }
            let Some(reserved) = self.ctx.reserved else {
                return Err(format!(
                    "{label}: needs {file_name}. Try again when PG's files are up to date."
                ));
            };
            if reserved.has(&package) {
                return Err(format!(
                    "{label}: needs {file_name}, but a PG file has that name, so yours isn't copied."
                ));
            }
            if self.target.name_taken(&package) {
                return Err(format!(
                    "{label}: needs {file_name}, but this install has another file of that name."
                ));
            }
            let source = find_in(&self.old.root, folder)
                .ok()
                .flatten()
                .and_then(|dir| find_in(&dir, &file_name).ok().flatten());
            let Some(source) = source else {
                return Err(missing);
            };
            let size = fs::metadata(&source).map(|m| m.len()).unwrap_or(u64::MAX);
            if !fs::metadata(&source).is_ok_and(|m| m.is_file()) {
                return Err(missing);
            }
            if size > package::MAX_PACK_BYTES {
                return Err(format!(
                    "{label}: {file_name} wasn't copied: {}.",
                    package::PackRefused::TooLarge
                ));
            }
            let bytes = fs::read(&source).map_err(|_| missing.clone())?;
            let object: Vec<&str> = object.iter().map(String::as_str).collect();
            package::check(&bytes, &object, wanted)
                .map_err(|why| format!("{label}: {file_name} wasn't copied: {why}."))?;
            out.push(PackSource {
                row: row.to_string(),
                pack: PackCopy {
                    folder: folder.to_string(),
                    name: file_name,
                    bytes: bytes.len() as u64,
                },
                path: source,
                sha256: Sha256::digest(&bytes).into(),
            });
        }
        Ok(out)
    }

    fn entry(&self, key: &Key, yours: String) -> Entry {
        Entry {
            file: key.file.name().to_string(),
            section: key.section.to_string(),
            key: key.key.clone(),
            now: self.target.get(key),
            yours,
        }
    }

    fn single(&mut self, group: Group, key: &Key) -> Option<Row> {
        let (value, single_byte) = self.old_value(key)?;
        let now = self.target.get(key);
        let bind = key.section == policy::INPUT;
        if now.as_deref().is_some_and(|n| same(n, &value))
            || (bind && now.is_none() && value.trim().is_empty())
        {
            return None;
        }
        if !self.reads(key) {
            self.kept.push(format!(
                "{}: this version of the game doesn't use it.",
                key.key
            ));
            return None;
        }
        if let Err(why) = validate(key, &value, self.pg_value(key).as_deref(), single_byte) {
            self.kept.push(format!("{}: {why}", key.key));
            return None;
        }
        let id = format!("{}|{}|{}", key.file.name(), key.section, key.key);
        let entries = [(key.clone(), value.clone())];
        let packs = match self.packages(&id, &key.key, &entries) {
            Ok(packs) => packs,
            Err(why) => {
                self.kept.push(why);
                return None;
            }
        };
        let fixed = bind && policy::bind_names_fixed(&value);
        let row = Row {
            id,
            group,
            label: key.key.clone(),
            unit: false,
            entries: vec![self.entry(key, value)],
            ticked: !fixed,
            note: fixed.then(|| "This key changes a setting PG keeps fixed.".to_string()),
            packs: packs.iter().map(|p| p.pack.clone()).collect(),
        };
        self.packs.extend(packs);
        Some(row)
    }

    fn unit(
        &mut self,
        group: Group,
        id: &str,
        label: &str,
        keys: &[Key],
        notes: &mut Vec<String>,
    ) -> Option<Row> {
        let mut values: Vec<(Key, String, bool)> = keys
            .iter()
            .filter_map(|k| self.old_value(k).map(|(v, s)| (k.clone(), v, s)))
            .collect();
        if values.is_empty() {
            return None;
        }
        let mut fov_note = None;
        if id == policy::MOUSE_UNIT {
            let pawn = |k: &str| Key {
                file: SettingsFile::User,
                section: policy::PLAYER_PAWN,
                key: k.to_string(),
            };
            let has_mode = self.old_value(&pawn("FOVFix")).is_some();
            let fov = self
                .old_value(&pawn("DefaultFOV"))
                .or_else(|| self.old_value(&pawn("DesiredFOV")));
            if let (false, Some((fov, single_byte))) = (has_mode, fov) {
                values.retain(|(k, _, _)| {
                    !["DesiredFOV", "DefaultFOV", "DesiredNarrowFOV", "FOVFix"]
                        .iter()
                        .any(|n| k.key.eq_ignore_ascii_case(n))
                });
                for name in ["DesiredFOV", "DefaultFOV", "DesiredNarrowFOV"] {
                    values.push((pawn(name), fov.clone(), single_byte));
                }
                values.push((pawn("FOVFix"), "0".to_string(), false));
                fov_note = Some(format!(
                    "Your old game had no field of view mode. The import keeps the view you had ({}).",
                    fov.trim()
                ));
            }
        }
        // Only what the build reads comes over; what it doesn't is named.
        let mut unread = Vec::new();
        values.retain(|(k, v, _)| {
            let reads = self.reads(k);
            if !reads && !self.target.get(k).is_some_and(|n| same(&n, v)) {
                unread.push(k.key.clone());
            }
            reads
        });
        let changed: Vec<&(Key, String, bool)> = values
            .iter()
            .filter(|(k, v, _)| !self.target.get(k).is_some_and(|n| same(&n, v)))
            .collect();
        if changed.is_empty() {
            return None;
        }
        for key in unread {
            self.kept
                .push(format!("{key}: this version of the game doesn't use it."));
        }
        for (k, v, single_byte) in &values {
            if let Err(why) = validate(k, v, self.pg_value(k).as_deref(), *single_byte) {
                self.kept.push(format!("{label}: {} {why}", k.key));
                return None;
            }
        }
        if id == policy::CROSSHAIR_UNIT {
            let value = |name: &str| {
                values
                    .iter()
                    .find(|(k, _, _)| k.key.eq_ignore_ascii_case(name))
                    .map(|(_, v, _)| v.clone())
                    .or_else(|| {
                        let key = keys.iter().find(|k| k.key.eq_ignore_ascii_case(name))?;
                        self.target.get(key)
                    })
                    .and_then(|v| crate::ut99::check::as_number(v.trim()))
            };
            if let (Some(pick), Some(count)) = (value("Crosshair"), value("CrosshairCount")) {
                if pick >= count && count > 0.0 {
                    self.kept.push(format!(
                        "{label}: the crosshair it picks isn't in the list."
                    ));
                    return None;
                }
            }
        }
        let row_id = format!("unit:{id}");
        let pairs: Vec<(Key, String)> = values
            .iter()
            .map(|(k, v, _)| (k.clone(), v.clone()))
            .collect();
        let packs = match self.packages(&row_id, label, &pairs) {
            Ok(packs) => packs,
            Err(why) => {
                self.kept.push(why);
                return None;
            }
        };
        if let Some(note) = fov_note {
            notes.push(note);
        }
        let entries = changed
            .into_iter()
            .map(|(k, v, _)| self.entry(k, v.clone()))
            .collect();
        let row = Row {
            id: row_id,
            group,
            label: label.to_string(),
            unit: true,
            entries,
            ticked: true,
            note: None,
            packs: packs.iter().map(|p| p.pack.clone()).collect(),
        };
        self.packs.extend(packs);
        Some(row)
    }

    /// The "Kept as it is" lines for everything of the other folder that is
    /// not on the list.
    fn kept_off_list(&mut self, listed: &[Item]) {
        let on_list = |file: SettingsFile, section: &str, key: &str| {
            listed.iter().any(|item| {
                let keys: Vec<&Key> = match &item.kind {
                    Kind::Single(k) => vec![k],
                    Kind::Unit { keys, .. } => keys.iter().collect(),
                };
                keys.iter().any(|k| {
                    k.file == file
                        && k.section.eq_ignore_ascii_case(section)
                        && k.key.eq_ignore_ascii_case(key)
                })
            })
        };
        let mut secrets = false;
        let mut devices = false;
        let mut mods = false;
        let mut lines = Vec::new();
        for old in &self.old.files {
            let target = &self.target.file(old.file).doc;
            let mut sections: Vec<&str> = Vec::new();
            for name in old.doc.section_names() {
                if !sections.iter().any(|s| s.eq_ignore_ascii_case(name)) {
                    sections.push(name);
                }
            }
            for section in sections {
                let in_target = target
                    .section_names()
                    .any(|s| s.eq_ignore_ascii_case(section));
                let mut keys: Vec<&str> = Vec::new();
                for (k, _) in old.doc.entries(section) {
                    if !keys.iter().any(|x| x.eq_ignore_ascii_case(k)) {
                        keys.push(k);
                    }
                }
                for key in keys {
                    if on_list(old.file, section, key) {
                        continue;
                    }
                    let value = old.get(section, key).unwrap_or_default();
                    let never = policy::never(old.file, section, key);
                    if never == Some(Never::Secret) {
                        secrets |= !value.trim().is_empty();
                        continue;
                    }
                    if !in_target {
                        mods = true;
                        continue;
                    }
                    let now = read::get(target, section, key);
                    let differs = !now.is_some_and(|n| same(&n, &value));
                    match never {
                        Some(Never::Device) => devices |= differs,
                        Some(
                            why @ (Never::Forced(_)
                            | Never::Mouse
                            | Never::Network
                            | Never::PgValue
                            | Never::Speech),
                        ) if differs => {
                            let line = match why {
                                Never::Forced(sentence) => sentence.to_string(),
                                other => format!("{key}: {}", other.reason()),
                            };
                            if !lines.contains(&line) {
                                lines.push(line);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        self.kept.extend(lines);
        if devices {
            self.kept.push(
                "Brightness, renderer, display and sound device settings: set them in this tab or in the game."
                    .into(),
            );
        }
        if secrets {
            self.kept.push(Never::Secret.reason().into());
        }
        if mods {
            self.kept.push(
                "Settings of server mods (ACE, map vote, NewNet, …): the servers send them again."
                    .into(),
            );
        }
    }
}

/// Whether the other folder has demos or screenshots.
fn has_demos(old: &OldFolder) -> bool {
    let non_empty = |dir: Option<PathBuf>| {
        dir.and_then(|d| fs::read_dir(d).ok())
            .is_some_and(|mut e| e.next().is_some())
    };
    non_empty(find_in(&old.root, "Demos").ok().flatten())
        || non_empty(find_in(&old.system, "Screenshots").ok().flatten())
}

/// The plan for importing `old` into `target` (see the module docs).
#[must_use]
pub fn build(old: &OldFolder, target: &Target, ctx: &Context<'_>) -> Plan {
    let listed = policy::list();
    let mut b = Builder {
        old,
        target,
        ctx,
        kept: Vec::new(),
        packs: Vec::new(),
    };
    let mut groups: Vec<GroupView> = Vec::new();
    for group in Group::ALL {
        let mut rows = Vec::new();
        let mut notes = Vec::new();
        for item in listed.iter().filter(|i| i.group == group) {
            let row = match &item.kind {
                Kind::Single(key) => b.single(group, key),
                Kind::Unit { id, label, keys } => b.unit(group, id, label, keys, &mut notes),
            };
            rows.extend(row);
        }
        if rows.is_empty() {
            continue;
        }
        if group == Group::Mouse {
            let raw = old
                .file(SettingsFile::UnrealTournament)
                .and_then(|f| f.get("WinDrv.WindowsClient", "UseRawHIDInput"))
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
            if !raw {
                notes.push(
                    "Your old game read the mouse through Windows' pointer speed. This install reads it directly, so the same sensitivity can feel different."
                        .into(),
                );
            }
        }
        groups.push(GroupView {
            group,
            label: group.label(),
            rows,
            notes,
        });
    }
    b.kept_off_list(&listed);
    let kept = b.kept;
    let packs = b.packs;
    Plan {
        preview: Preview {
            source: old.picked.display().to_string(),
            found: old
                .files
                .iter()
                .map(|f| f.file.name().to_string())
                .collect(),
            unread: old.unread.iter().map(|(f, why)| why.sentence(*f)).collect(),
            digest: old.digest.clone(),
            groups,
            kept,
            demos: has_demos(old),
        },
        packs,
    }
}

impl Preview {
    /// Every row, in list order.
    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.groups.iter().flat_map(|g| g.rows.iter())
    }
}
