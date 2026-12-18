//! RT's aim trainer: whether its files are in the game, as PG's content
//! index names them, and how it is started.
//!
//! The files come with PG's maps (the index's group [`GROUP`]); placing never
//! overwrites a file of the same name with other bytes, so an older or mixed
//! set can have every name in place. The trainer counts as there only when
//! every file of the group is in the game with the bytes the index names.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ncp_manifest::Sha256Digest;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::content::{find_file, ContentError, ContentFile, ContentIndex};

/// The index group of the trainer's files.
pub const GROUP: &str = "aimtrainer";

/// The files the trainer needs at the least; the group may hold more (what
/// its map imports, e.g. `Textures/Atropos.utx`), and those count too.
pub const FILES: [&str; 4] = [
    "System/AimTrainer.u",
    "System/AimTrainer.int",
    "System/AimTrainerMoves.ini",
    "Maps/DM-AimRange.unr",
];

/// What the game is started with: the trainer's map and game type.
pub const START: &str = "DM-AimRange?game=AimTrainer.ATGame";

/// Where the trainer stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Trainer {
    /// Every file of the group is in the game with PG's bytes.
    Ready,
    /// The index has no trainer, or a file is not in the game (yet).
    Absent,
    /// A file is in the game with other bytes; PG's copy is never placed
    /// over it.
    Differs,
}

/// Digests of files already read, so a redraw does not read them again: a
/// file is read again only when its size or time of change is new.
#[derive(Debug, Default)]
pub struct DigestCache {
    seen: HashMap<PathBuf, (u64, Option<SystemTime>, Sha256Digest)>,
}

impl DigestCache {
    /// The digest of `path`, whose metadata is `meta`.
    fn digest(&mut self, path: &Path, meta: &fs::Metadata) -> io::Result<Sha256Digest> {
        let modified = meta.modified().ok();
        if let Some(&(len, when, digest)) = self.seen.get(path) {
            if len == meta.len() && when == modified && modified.is_some() {
                return Ok(digest);
            }
        }
        let mut hasher = Sha256::new();
        io::copy(&mut File::open(path)?, &mut hasher)?;
        let digest = Sha256Digest::from_bytes(hasher.finalize().into());
        self.seen
            .insert(path.to_path_buf(), (meta.len(), modified, digest));
        Ok(digest)
    }
}

/// The entries of the trainer's group in `index`.
#[must_use]
pub fn group_files(index: &ContentIndex) -> Vec<ContentFile> {
    index
        .files
        .iter()
        .filter(|f| f.groups.iter().any(|g| g == GROUP))
        .cloned()
        .collect()
}

/// Where the trainer stands in the game folder `game`, for the group's
/// entries `files` ([`group_files`]). Size first; a file of the right size is
/// hashed once and then only when it changes ([`DigestCache`]).
///
/// # Errors
///
/// [`ContentError::Io`] when a folder or file can't be read.
pub fn state(
    files: &[ContentFile],
    game: &Path,
    cache: &mut DigestCache,
) -> Result<Trainer, ContentError> {
    let listed = |want: &str| files.iter().any(|f| f.path.eq_ignore_ascii_case(want));
    if !FILES.iter().all(|f| listed(f)) {
        return Ok(Trainer::Absent);
    }
    let mut missing = false;
    for file in files {
        let Some(path) = find_file(game, &file.path)? else {
            missing = true;
            continue;
        };
        let read = |e| ContentError::Io {
            action: "read",
            path: path.clone(),
            source: e,
        };
        let meta = fs::metadata(&path).map_err(read)?;
        if meta.len() != file.size_bytes || cache.digest(&path, &meta).map_err(read)? != file.sha256
        {
            return Ok(Trainer::Differs);
        }
    }
    Ok(if missing {
        Trainer::Absent
    } else {
        Trainer::Ready
    })
}

#[cfg(test)]
mod tests {
    use ncp_manifest::ut99::Artifact;
    use tempfile::TempDir;

    use super::*;

    fn entry(path: &str, body: &[u8]) -> ContentFile {
        ContentFile {
            path: path.into(),
            guid: None,
            sha256: Sha256Digest::from_bytes(Sha256::digest(body).into()),
            size_bytes: body.len() as u64,
            download: Artifact {
                url: "https://launcher.test/x.zip".into(),
                sha256: Sha256Digest::from_bytes([0; 32]),
                size_bytes: 1,
            },
            groups: vec![GROUP.into()],
            needed_by: vec!["mod:aimtrainer".into()],
        }
    }

    /// The four files plus the map's texture, each with its own bytes.
    fn files() -> Vec<(ContentFile, Vec<u8>)> {
        FILES
            .iter()
            .chain(&["Textures/Atropos.utx"])
            .map(|p| {
                let body = format!("bytes of {p}").into_bytes();
                (entry(p, &body), body)
            })
            .collect()
    }

    fn game_with(files: &[(ContentFile, Vec<u8>)]) -> TempDir {
        let dir = TempDir::new().unwrap();
        for (f, body) in files {
            let path = dir.path().join(&f.path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        dir
    }

    fn entries(files: &[(ContentFile, Vec<u8>)]) -> Vec<ContentFile> {
        files.iter().map(|(f, _)| f.clone()).collect()
    }

    #[test]
    fn every_file_with_pgs_bytes_is_ready() {
        let all = files();
        let game = game_with(&all);
        let mut cache = DigestCache::default();
        assert_eq!(
            state(&entries(&all), game.path(), &mut cache).unwrap(),
            Trainer::Ready
        );
        // Found under another spelling of the folder and the name too.
        let lower = TempDir::new().unwrap();
        fs::rename(game.path().join("System"), lower.path().join("system")).unwrap();
        fs::rename(game.path().join("Maps"), lower.path().join("MAPS")).unwrap();
        fs::rename(game.path().join("Textures"), lower.path().join("Textures")).unwrap();
        fs::rename(
            lower.path().join("system/AimTrainer.u"),
            lower.path().join("system/aimtrainer.U"),
        )
        .unwrap();
        assert_eq!(
            state(&entries(&all), lower.path(), &mut cache).unwrap(),
            Trainer::Ready
        );
    }

    #[test]
    fn one_file_missing_is_not_ready() {
        let all = files();
        for gone in &all {
            let game = game_with(&all);
            fs::remove_file(game.path().join(&gone.0.path)).unwrap();
            assert_eq!(
                state(&entries(&all), game.path(), &mut DigestCache::default()).unwrap(),
                Trainer::Absent,
                "{}",
                gone.0.path
            );
        }
    }

    #[test]
    fn an_index_without_the_trainer_is_not_ready() {
        let all = files();
        let game = game_with(&all);
        let without: Vec<ContentFile> = entries(&all)
            .into_iter()
            .filter(|f| f.path != "System/AimTrainerMoves.ini")
            .collect();
        assert_eq!(
            state(&without, game.path(), &mut DigestCache::default()).unwrap(),
            Trainer::Absent
        );
        assert_eq!(
            state(&[], game.path(), &mut DigestCache::default()).unwrap(),
            Trainer::Absent
        );
    }

    #[test]
    fn a_same_name_file_with_other_bytes_differs() {
        let all = files();
        // Same size, other bytes: only the digest tells.
        let game = game_with(&all);
        let moves = game.path().join("System/AimTrainerMoves.ini");
        let mut body = fs::read(&moves).unwrap();
        body[0] ^= 1;
        fs::write(&moves, &body).unwrap();
        assert_eq!(
            state(&entries(&all), game.path(), &mut DigestCache::default()).unwrap(),
            Trainer::Differs
        );
        // Other size, with another file missing: the difference is said.
        let game = game_with(&all);
        fs::write(game.path().join("System/AimTrainer.int"), b"older").unwrap();
        fs::remove_file(game.path().join("Maps/DM-AimRange.unr")).unwrap();
        assert_eq!(
            state(&entries(&all), game.path(), &mut DigestCache::default()).unwrap(),
            Trainer::Differs
        );
    }

    #[test]
    fn a_changed_file_is_read_again() {
        let all = files();
        let game = game_with(&all);
        let mut cache = DigestCache::default();
        assert_eq!(
            state(&entries(&all), game.path(), &mut cache).unwrap(),
            Trainer::Ready
        );
        let int = game.path().join("System/AimTrainer.int");
        let mut body = fs::read(&int).unwrap();
        body[0] ^= 1;
        fs::write(&int, &body).unwrap();
        // A new time of change makes it read again (set it, file systems
        // may keep coarse times).
        let later = SystemTime::now() + std::time::Duration::from_secs(10);
        File::options()
            .write(true)
            .open(&int)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert_eq!(
            state(&entries(&all), game.path(), &mut cache).unwrap(),
            Trainer::Differs
        );
    }
}
