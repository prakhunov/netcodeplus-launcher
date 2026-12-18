//! The UT99 tab's "Settings check": which of the settings PG checks (vertical
//! sync, how the mouse is read) differ in the installed game's ini files from
//! PG's preset ([`ncp_host::ut99::check`]).
//!
//! Read only: nothing here writes a file. The settings index the signed
//! manifest names for the installed build is downloaded once per digest in a
//! session (size cap and SHA-256 checked first); the player's three ini files
//! are read again on every call, since players change them in the game and by
//! hand.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use ncp_host::ut99::check::{self, Checked, Client, Flag, IndexError, PlayerFiles};
use ncp_host::ut99::switch::game_dir;
use ncp_manifest::Sha256Digest;
use serde::Serialize;
use tauri::AppHandle;

use super::fetch_verify;
use super::install::read_state;
use crate::commands::state_path;

/// What the tab's "Settings check" shows.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99SettingsCheck {
    /// What differs from PG's settings; empty when everything checked
    /// matches.
    pub flags: Vec<Flag>,
    /// Why nothing was checked, for the player; `None` when the check ran.
    pub unavailable: Option<String>,
}

impl Ut99SettingsCheck {
    fn unavailable(why: impl Into<String>) -> Self {
        Self {
            flags: Vec::new(),
            unavailable: Some(why.into()),
        }
    }
}

/// The checked settings of the last index read this session, by its digest.
#[derive(Default)]
struct IndexCache(Option<(Sha256Digest, Arc<Vec<Checked>>)>);

impl IndexCache {
    /// The list read from the index with `digest`, if that is the one kept.
    fn get(&self, digest: &Sha256Digest) -> Option<Arc<Vec<Checked>>> {
        self.0
            .as_ref()
            .filter(|(kept, _)| kept == digest)
            .map(|(_, list)| Arc::clone(list))
    }

    /// Keep `list`, read from the index with `digest`, in place of any other.
    fn put(&mut self, digest: Sha256Digest, list: Vec<Checked>) -> Arc<Vec<Checked>> {
        let list = Arc::new(list);
        self.0 = Some((digest, Arc::clone(&list)));
        list
    }
}

static INDEX: Mutex<IndexCache> = Mutex::new(IndexCache(None));

/// The installed game's root and build tag, when a build is installed.
fn installed(state_file: &std::path::Path) -> Result<Option<(PathBuf, String)>, String> {
    let ut99 = read_state(state_file)?.ut99;
    Ok(ut99
        .install_path
        .filter(|root| root.is_dir())
        .zip(ut99.installed_build.map(|b| b.tag)))
}

/// Compare the installed game's ini files with the settings PG checks.
///
/// Fetches and verifies the manifest like every other UT99 command, takes
/// the settings index of the installed build's tag, then reads the three ini
/// files from the game's `System` folder.
#[tauri::command]
pub async fn ut99_settings_check(app: AppHandle) -> Result<Ut99SettingsCheck, String> {
    let state_file = state_path(&app)?;
    let Some((root, tag)) = installed(&state_file)? else {
        return Ok(Ut99SettingsCheck::unavailable("UT99 isn't installed."));
    };
    let (manifest, _) = fetch_verify(&app).await?;
    let build = manifest.build_by_tag(&tag);
    let (entry, limit) = match check::download_limit(build.and_then(|b| b.preset_settings.as_ref())) {
        Ok(found) => found,
        Err(IndexError::NotPublished) => {
            return Ok(Ut99SettingsCheck::unavailable(
                "PG's settings list for your game version isn't out yet, so your settings weren't checked.",
            ))
        }
        Err(e) => return Err(e.to_string()),
    };
    let cached = INDEX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&entry.sha256);
    let list = match cached {
        Some(list) => list,
        None => {
            let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
            let bytes =
                match super::log::scope(ncp_net::fetch_bytes(&client, &entry.url, limit)).await {
                    Ok(bytes) => bytes,
                    Err(ncp_net::NetError::ResponseTooLarge { .. }) => {
                        return Err(IndexError::TooLarge { max: limit }.to_string())
                    }
                    Err(e) => return Err(e.to_string()),
                };
            check::verify(entry, &bytes).map_err(|e| e.to_string())?;
            let preset = build.and_then(|b| b.preset.as_ref()).map(|p| &p.sha256);
            let list = check::parse_index(&bytes, &tag, preset).map_err(|e| e.to_string())?;
            INDEX
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .put(entry.sha256, list)
        }
    };
    // An index published before settings were marked for checking names
    // none: saying "your settings match" would be wrong.
    if list.is_empty() {
        return Ok(Ut99SettingsCheck::unavailable(
            "PG's settings list doesn't name any settings to check yet, so your settings weren't checked.",
        ));
    }
    let files = PlayerFiles::load(&game_dir(&root).join("System"))
        .map_err(|e| format!("couldn't read your settings files ({e})"))?;
    let flags = check::check(&list, &files, Client::this_system());
    tracing::info!(
        build = %tag,
        checked = list.len(),
        flags = flags.len(),
        "settings check"
    );
    Ok(Ut99SettingsCheck {
        flags,
        unavailable: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ncp_host::ut99::preset::SettingsFile;

    fn list(key: &str) -> Vec<Checked> {
        vec![Checked {
            file: SettingsFile::User,
            section: "Engine.PlayerPawn".into(),
            key: key.into(),
            value: "True".into(),
            comment: vec![],
            game_default: None,
        }]
    }

    #[test]
    fn the_cache_answers_only_for_the_digest_it_was_read_from() {
        let (a, b) = (
            Sha256Digest::from_bytes([1; 32]),
            Sha256Digest::from_bytes([2; 32]),
        );
        let mut cache = IndexCache::default();
        assert!(cache.get(&a).is_none());
        cache.put(a, list("bNoMouseSmoothing"));
        assert_eq!(cache.get(&a).unwrap()[0].key, "bNoMouseSmoothing");
        assert!(cache.get(&b).is_none());
        // A new index replaces the old one.
        cache.put(b, list("bAlwaysMouseLook"));
        assert!(cache.get(&a).is_none());
        assert_eq!(cache.get(&b).unwrap()[0].key, "bAlwaysMouseLook");
    }

    #[test]
    fn only_an_installed_build_in_an_existing_folder_is_checked() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join("state.json");
        let write = |path: Option<PathBuf>, tag: Option<&str>| {
            let mut state = ncp_host::LauncherState::default();
            state.ut99.install_path = path;
            state.ut99.installed_build = tag.map(|tag| ncp_host::InstalledBuild {
                tag: tag.to_string(),
                arch: ncp_manifest::ut99::Arch::WindowsAmd64,
                sha256: Sha256Digest::from_bytes([3; 32]),
            });
            ncp_host::state::write(&state_file, &state).unwrap();
        };
        let root = dir.path().to_path_buf();
        write(Some(root.clone()), None);
        assert_eq!(installed(&state_file).unwrap(), None);
        write(Some(root.join("gone")), Some("v469f-rc7"));
        assert_eq!(installed(&state_file).unwrap(), None);
        write(Some(root.clone()), Some("v469f-rc7"));
        assert_eq!(
            installed(&state_file).unwrap(),
            Some((root, "v469f-rc7".to_string()))
        );
    }
}
