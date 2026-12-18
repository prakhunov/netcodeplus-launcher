//! The UT99 tab's "Settings check" and the settings PG's servers require.
//!
//! - The check ([`ncp_host::ut99::check`]): which of the settings PG checks
//!   (vertical sync, how the mouse is read) differ in the installed game's
//!   ini files from PG's preset. The settings index the signed manifest names
//!   for the installed build is downloaded once per digest in a session (size
//!   cap and SHA-256 checked first); the player's ini files are read again on
//!   every call. Nothing changes unless the player asks: "Use PG's value" on
//!   one setting, or on all of them ([`ut99_settings_use_pg`],
//!   [`ut99_settings_use_pg_all`]), written like a renderer change: install
//!   slot held, game closed.
//! - The required settings ([`ncp_host::ut99::force`]): kept by the launcher
//!   itself, with the game closed, right before Play starts the game
//!   ([`enforce_installed`], called by Play) and whenever the tab checks the
//!   settings. Built into the launcher; no network and no index needed. What
//!   it changed is logged and shown once in the tab.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use ncp_host::ut99::check::{self, Client, Flag, Index, IndexError, PlayerFiles};
use ncp_host::ut99::force::{self, Fix};
use ncp_host::ut99::preset::SettingsFile;
use ncp_host::ut99::switch::game_dir;
use ncp_host::ut99::tune::{Edit, When};
use ncp_manifest::Sha256Digest;
use serde::Serialize;
use tauri::AppHandle;

use super::fetch_verify;
use super::install::{game_running, read_state, write_installed, InstallSlot};
use crate::commands::state_path;

/// What the tab's "Settings check" shows.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99SettingsCheck {
    /// What differs from PG's settings; empty when everything checked
    /// matches.
    pub flags: Vec<Flag>,
    /// Why nothing was checked, for the player; `None` when the check ran.
    pub unavailable: Option<String>,
    /// What the launcher set since the tab last asked, to keep the settings
    /// PG's servers require; `None` when it set nothing.
    pub enforced: Option<Ut99Enforced>,
}

/// What the launcher set to keep the settings PG's servers require.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99Enforced {
    /// How many settings it set.
    pub count: usize,
    /// One sentence per rule it kept, for the player.
    pub reasons: Vec<String>,
}

impl Ut99SettingsCheck {
    fn unavailable(why: impl Into<String>) -> Self {
        Self {
            flags: Vec::new(),
            unavailable: Some(why.into()),
            enforced: None,
        }
    }
}

/// The last index read this session: its digest, its build tag and what the
/// launcher reads from it.
#[derive(Default)]
struct IndexCache(Option<(Sha256Digest, String, Arc<Index>)>);

impl IndexCache {
    /// The index with `digest`, if that is the one kept.
    fn get(&self, digest: &Sha256Digest) -> Option<Arc<Index>> {
        self.0
            .as_ref()
            .filter(|(kept, _, _)| kept == digest)
            .map(|(_, _, index)| Arc::clone(index))
    }

    /// The index kept for the build `tag`, whatever its digest.
    fn for_tag(&self, tag: &str) -> Option<Arc<Index>> {
        self.0
            .as_ref()
            .filter(|(_, kept, _)| kept == tag)
            .map(|(_, _, index)| Arc::clone(index))
    }

    /// Keep `index`, read from the index with `digest` for the build `tag`,
    /// in place of any other.
    fn put(&mut self, digest: Sha256Digest, tag: &str, index: Index) -> Arc<Index> {
        let index = Arc::new(index);
        self.0 = Some((digest, tag.to_string(), Arc::clone(&index)));
        index
    }
}

static INDEX: Mutex<IndexCache> = Mutex::new(IndexCache(None));

/// What the launcher set to keep the required settings and the tab has not
/// shown yet.
static NOTICE: Mutex<Option<Ut99Enforced>> = Mutex::new(None);

/// Add `fixes` to the notice the tab shows next.
fn note(fixes: &[Fix]) {
    let mut notice = NOTICE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut merged = notice.take().unwrap_or(Ut99Enforced {
        count: 0,
        reasons: Vec::new(),
    });
    merged.count += fixes.len();
    for fix in fixes {
        if !merged.reasons.iter().any(|r| r == fix.rule.sentence) {
            merged.reasons.push(fix.rule.sentence.to_string());
        }
    }
    *notice = Some(merged);
}

/// The notice the tab has not shown yet; it is then shown.
fn take_notice() -> Option<Ut99Enforced> {
    NOTICE.lock().unwrap_or_else(PoisonError::into_inner).take()
}

/// `result` with the notice the tab has not shown yet.
fn with_notice(result: Result<Ut99SettingsCheck, String>) -> Result<Ut99SettingsCheck, String> {
    result.map(|check| Ut99SettingsCheck {
        enforced: take_notice(),
        ..check
    })
}

/// Keep the settings PG's servers require in the installed game in `game`
/// ([`force::enforce`]). The caller holds the install slot, so no install,
/// update, reset or other write runs meanwhile. Never fails: with the game running nothing is
/// written, and an error is only logged, so Play always goes on. `when` names
/// the moment for the log.
pub(super) fn enforce_installed(
    game: &Path,
    when: &'static str,
    game_running: impl FnOnce() -> bool,
) {
    if game_running() {
        tracing::info!(when, "required settings not checked: the game is running");
        return;
    }
    match force::enforce(&game.join("System")) {
        Ok(fixes) if fixes.is_empty() => {
            tracing::info!(when, "required settings: nothing to change");
        }
        Ok(fixes) => {
            for fix in &fixes {
                tracing::info!(
                    when,
                    file = fix.rule.file.name(),
                    section = %fix.section,
                    key = fix.rule.key,
                    old = ?fix.old,
                    new = fix.rule.value,
                    "required setting set"
                );
            }
            note(&fixes);
        }
        Err(e) => tracing::warn!(when, error = %e, "couldn't set the required settings"),
    }
}

/// The installed game's root and build tag, when a build is installed.
fn installed(state_file: &Path) -> Result<Option<(PathBuf, String)>, String> {
    let ut99 = read_state(state_file)?.ut99;
    Ok(ut99
        .install_path
        .filter(|root| root.is_dir())
        .zip(ut99.installed_build.map(|b| b.tag)))
}

/// The check of the game in `root` against `index`, files read now.
fn check_now(root: &Path, index: &Index) -> Result<Ut99SettingsCheck, String> {
    // An index published before settings were marked for checking names
    // none: saying "your settings match" would be wrong.
    if index.checked.is_empty() {
        return Ok(Ut99SettingsCheck::unavailable(
            "PG's settings list doesn't name any settings to check yet, so your settings weren't checked.",
        ));
    }
    let files = PlayerFiles::load(&game_dir(root).join("System"))
        .map_err(|e| format!("couldn't read your settings files ({e})"))?;
    let flags = check::check(&index.checked, &files, Client::this_system());
    tracing::info!(
        checked = index.checked.len(),
        flags = flags.len(),
        "settings check"
    );
    Ok(Ut99SettingsCheck {
        flags,
        unavailable: None,
        enforced: None,
    })
}

/// Keep the required settings (when no install, update or Play is running
/// and the game is closed), then compare the installed game's ini files with
/// the settings PG checks.
///
/// Fetches and verifies the manifest like every other UT99 command, takes
/// the settings index of the installed build's tag, then reads the three ini
/// files from the game's `System` folder.
#[tauri::command]
pub async fn ut99_settings_check(app: AppHandle) -> Result<Ut99SettingsCheck, String> {
    with_notice(settings_check(&app).await)
}

async fn settings_check(app: &AppHandle) -> Result<Ut99SettingsCheck, String> {
    let state_file = state_path(app)?;
    let Some((root, tag)) = installed(&state_file)? else {
        return Ok(Ut99SettingsCheck::unavailable("UT99 isn't installed."));
    };
    match InstallSlot::claim() {
        Ok(_slot) => enforce_installed(&game_dir(&root), "settings check", game_running),
        Err(_) => {
            tracing::info!("required settings not checked: an install, update or Play is running")
        }
    }
    let (manifest, _) = fetch_verify(app).await?;
    let build = manifest.build_by_tag(&tag);
    let (entry, limit) = match check::download_limit(build.and_then(|b| b.preset_settings.as_ref()))
    {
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
    let index = match cached {
        Some(index) => index,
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
            let index = check::parse_index(&bytes, &tag, preset).map_err(|e| e.to_string())?;
            INDEX
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .put(entry.sha256, &tag, index)
        }
    };
    check_now(&root, &index)
}

/// One setting to set to PG's value.
struct UsePg<'a> {
    file: SettingsFile,
    section: &'a str,
    key: &'a str,
    value: &'a str,
}

/// The flags of `flags` a "Use PG's value" can fix (not the renderer lines).
fn fixable(flags: &[Flag]) -> Vec<UsePg<'_>> {
    flags
        .iter()
        .filter_map(|flag| match flag {
            Flag::Differs {
                file,
                section,
                key,
                pg,
                ..
            }
            | Flag::NotSet {
                file,
                section,
                key,
                pg,
                ..
            } => SettingsFile::from_name(file).map(|file| UsePg {
                file,
                section,
                key,
                value: pg,
            }),
            Flag::Renderer { .. } => None,
        })
        .collect()
}

/// Set `settings` in the installed game in `root` (state file `state_file`),
/// the game closed (the caller holds the install slot), logging each write; then
/// the check again, files read now. A setting the file lacks is added to its
/// section, and a section the file lacks is added too.
fn use_pg_held(
    state_file: &Path,
    root: &Path,
    index: &Index,
    settings: &[UsePg<'_>],
    game_running: impl FnOnce() -> bool,
) -> Result<Ut99SettingsCheck, String> {
    let system = game_dir(root).join("System");
    let edits: Vec<Edit<'_>> = settings
        .iter()
        .map(|s| Edit {
            file: s.file,
            section: s.section,
            when: When::AddSection,
            key: s.key,
            value: s.value.to_string(),
        })
        .collect();
    let before = PlayerFiles::load(&system)
        .map_err(|e| format!("couldn't read your settings files ({e})"))?;
    write_installed(state_file, &edits, game_running)?;
    for s in settings {
        let old = before
            .doc(s.file)
            .map(|doc| doc.get_all(s.section, s.key))
            .unwrap_or_default();
        tracing::info!(
            file = s.file.name(),
            section = s.section,
            key = s.key,
            old = ?old,
            new = s.value,
            "settings check: PG's value set"
        );
    }
    check_now(root, index)
}

/// The installed game and the index the tab's flags came from.
fn installed_with_index(app: &AppHandle) -> Result<(PathBuf, PathBuf, Arc<Index>), String> {
    let state_file = state_path(app)?;
    let (root, tag) = installed(&state_file)?.ok_or("UT99 isn't installed")?;
    let index = INDEX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .for_tag(&tag)
        .ok_or("Check your settings again first.")?;
    Ok((state_file, root, index))
}

/// Set one setting PG checks to PG's value: the one the index names in
/// `file`, `section` and `key` (the value comes from the index, never from
/// the tab). Refused while the game runs.
#[tauri::command]
pub fn ut99_settings_use_pg(
    app: AppHandle,
    file: String,
    section: String,
    key: String,
) -> Result<Ut99SettingsCheck, String> {
    let (state_file, root, index) = installed_with_index(&app)?;
    let checked = index
        .checked
        .iter()
        .find(|c| {
            c.file.name() == file
                && c.section.eq_ignore_ascii_case(&section)
                && c.key.eq_ignore_ascii_case(&key)
        })
        .ok_or("That setting isn't one PG checks.")?;
    let setting = UsePg {
        file: checked.file,
        section: &checked.section,
        key: &checked.key,
        value: &checked.value,
    };
    let _slot = InstallSlot::claim()?;
    with_notice(use_pg_held(
        &state_file,
        &root,
        &index,
        &[setting],
        game_running,
    ))
}

/// Set every setting the check lists now to PG's value (the renderer lines
/// are the renderer picker's). Refused while the game runs.
#[tauri::command]
pub fn ut99_settings_use_pg_all(app: AppHandle) -> Result<Ut99SettingsCheck, String> {
    let (state_file, root, index) = installed_with_index(&app)?;
    let now = check_now(&root, &index)?;
    let settings = fixable(&now.flags);
    if settings.is_empty() {
        return with_notice(Ok(now));
    }
    let _slot = InstallSlot::claim()?;
    with_notice(use_pg_held(
        &state_file,
        &root,
        &index,
        &settings,
        game_running,
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ncp_host::ut99::check::Checked;
    use ncp_host::ut99::record::BuildRecord;
    use ncp_manifest::ut99::Arch;

    use super::*;

    fn index(key: &str) -> Index {
        Index {
            checked: vec![Checked {
                file: SettingsFile::User,
                section: "Engine.PlayerPawn".into(),
                key: key.into(),
                value: "True".into(),
                comment: vec![],
                game_default: None,
            }],
            forced: vec![],
        }
    }

    #[test]
    fn the_cache_answers_for_its_digest_and_its_build() {
        let (a, b) = (
            Sha256Digest::from_bytes([1; 32]),
            Sha256Digest::from_bytes([2; 32]),
        );
        let mut cache = IndexCache::default();
        assert!(cache.get(&a).is_none() && cache.for_tag("v469f-rc7").is_none());
        cache.put(a, "v469f-rc7", index("bNoMouseSmoothing"));
        assert_eq!(cache.get(&a).unwrap().checked[0].key, "bNoMouseSmoothing");
        assert!(cache.get(&b).is_none());
        assert!(cache.for_tag("v469f-rc7").is_some());
        assert!(cache.for_tag("v469e").is_none());
        // A new index replaces the old one.
        cache.put(b, "v469f-rc7", index("bAlwaysMouseLook"));
        assert!(cache.get(&a).is_none());
        assert_eq!(cache.get(&b).unwrap().checked[0].key, "bAlwaysMouseLook");
    }

    /// An installed game at `<dir>/root/game` with `user_ini` as its
    /// `User.ini`, recorded in `<dir>/state.json`. Returns (dir, state
    /// file, root).
    fn installed_game(
        game_ini: &str,
        user_ini: &str,
        igplus: Option<&str>,
    ) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let system = game_dir(&root).join("System");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("UnrealTournament.ini"), game_ini).unwrap();
        fs::write(system.join("User.ini"), user_ini).unwrap();
        if let Some(text) = igplus {
            fs::write(system.join("InstaGibPlus.ini"), text).unwrap();
        }
        let record = BuildRecord {
            tag: "v469f-rc7".to_string(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([1; 32]),
            files: ["System/UnrealTournament.exe".to_string()]
                .into_iter()
                .collect(),
            options: None,
            preset: None,
            clean_install: false,
        };
        record.save(&game_dir(&root)).unwrap();
        let state_file = dir.path().join("state.json");
        let mut state = ncp_host::LauncherState::default();
        state.ut99.install_path = Some(root.clone());
        state.ut99.installed_build = Some(ncp_host::InstalledBuild {
            tag: "v469f-rc7".to_string(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([1; 32]),
        });
        ncp_host::state::write(&state_file, &state).unwrap();
        (dir, state_file, root)
    }

    const GAME: &str = "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\
        WindowedRenderDevice=D3D11Drv.D3D11RenderDevice\r\nRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\r\n\
        [D3D11Drv.D3D11RenderDevice]\r\nUseVSync=True\r\nLODBias=0.000000\r\n";

    const USER: &str =
        "[Engine.PlayerPawn]\r\nbNoMouseSmoothing=False\r\nbMaxMouseSmoothing=True\r\nBob=0\r\n";

    fn two_flags() -> Index {
        let mut index = index("bNoMouseSmoothing");
        index.checked.push(Checked {
            key: "bMaxMouseSmoothing".into(),
            value: "False".into(),
            ..index.checked[0].clone()
        });
        index
    }

    #[test]
    fn use_pg_changes_exactly_one_line() {
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        let index = two_flags();
        let before = check_now(&root, &index).unwrap();
        assert_eq!(before.flags.len(), 2);
        let settings = fixable(&before.flags);
        let after = use_pg_held(&state_file, &root, &index, &settings[..1], || false).unwrap();
        assert_eq!(after.flags.len(), 1);
        let user = fs::read_to_string(game_dir(&root).join("System/User.ini")).unwrap();
        assert_eq!(
            user,
            USER.replace("bNoMouseSmoothing=False", "bNoMouseSmoothing=True")
        );
    }

    #[test]
    fn use_pg_for_all_fixes_every_listed_setting_and_adds_a_missing_one() {
        let (_dir, state_file, root) = installed_game(
            GAME,
            "[Engine.PlayerPawn]\r\nbMaxMouseSmoothing=True\r\n",
            None,
        );
        let mut index = two_flags();
        index.checked[0].game_default = Some("False".into());
        // And a setting in a section the file lacks.
        index.checked.push(Checked {
            file: SettingsFile::UnrealTournament,
            section: "WinDrv.WindowsClient".into(),
            key: "UseRawHIDInput".into(),
            value: "True".into(),
            comment: vec![],
            game_default: Some("False".into()),
        });
        let before = check_now(&root, &index).unwrap();
        let mut settings = fixable(&before.flags);
        // The client section is checked only on Windows; added by hand here
        // so the test runs the same everywhere.
        if !cfg!(windows) {
            settings.push(UsePg {
                file: SettingsFile::UnrealTournament,
                section: "WinDrv.WindowsClient",
                key: "UseRawHIDInput",
                value: "True",
            });
        }
        let after = use_pg_held(&state_file, &root, &index, &settings, || false).unwrap();
        assert_eq!(after.flags, []);
        let system = game_dir(&root).join("System");
        assert_eq!(
            fs::read_to_string(system.join("User.ini")).unwrap(),
            "[Engine.PlayerPawn]\r\nbMaxMouseSmoothing=False\r\nbNoMouseSmoothing=True\r\n"
        );
        assert!(fs::read_to_string(system.join("UnrealTournament.ini"))
            .unwrap()
            .ends_with("[WinDrv.WindowsClient]\r\nUseRawHIDInput=True\r\n"));
    }

    #[test]
    fn use_pg_writes_nothing_while_the_game_runs() {
        let (_dir, state_file, root) = installed_game(GAME, USER, None);
        let index = two_flags();
        let flags = check_now(&root, &index).unwrap().flags;
        let err = use_pg_held(&state_file, &root, &index, &fixable(&flags), || true).unwrap_err();
        assert_eq!(err, super::super::install::GAME_RUNNING_CHANGE);
        assert_eq!(
            fs::read_to_string(game_dir(&root).join("System/User.ini")).unwrap(),
            USER
        );
    }

    #[test]
    fn the_renderer_lines_are_not_fixed_here() {
        let flags = [Flag::Renderer {
            game: None,
            windowed: None,
            render: None,
        }];
        assert!(fixable(&flags).is_empty());
    }

    /// Play with no network and no index: the required settings are kept
    /// from the built-in rules, and shown once in the tab.
    #[test]
    fn required_settings_are_kept_offline_and_shown_once() {
        let game = GAME.replace("LODBias=0.000000", "LODBias=2.0")
            + "\r\n[VulkanDrv.VulkanRenderDevice]\r\nLODBias=1\r\n";
        let (_dir, _state_file, root) = installed_game(
            &game,
            USER,
            Some("[ClientSettings]\r\nbUseOldMouseInput=True\r\n"),
        );
        take_notice();
        // With the game running: nothing.
        enforce_installed(&game_dir(&root), "test", || true);
        let system = game_dir(&root).join("System");
        assert_eq!(
            fs::read_to_string(system.join("UnrealTournament.ini")).unwrap(),
            game
        );
        enforce_installed(&game_dir(&root), "test", || false);
        let ut = fs::read_to_string(system.join("UnrealTournament.ini")).unwrap();
        assert_eq!(ut.matches("LODBias=0.000000").count(), 2);
        assert_eq!(
            fs::read_to_string(system.join("InstaGibPlus.ini")).unwrap(),
            "[ClientSettings]\r\nbUseOldMouseInput=False\r\n"
        );
        let shown = with_notice(check_now(&root, &index("bNoMouseSmoothing")))
            .unwrap()
            .enforced
            .unwrap();
        assert_eq!(shown.count, 3);
        assert_eq!(shown.reasons.len(), 2);
        assert_eq!(take_notice(), None);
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
                arch: Arch::WindowsAmd64,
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
