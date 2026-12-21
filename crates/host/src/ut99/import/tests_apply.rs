//! Import and Undo against folders that change under them: a folder
//! swapped for a link, a settings file saved or made while packs are
//! copied, a pack that fails, and which import Undo is for afterwards.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::Utc;
use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;

use super::apply::{Answer, Applied, Pick, Request, Steps};
use super::package::tests::sound_pack;
use super::plan::{self, Context, Plan, Reserved, Target};
use super::read::read_folder;
#[cfg(unix)]
use super::shim::undo_with;
use super::shim::{apply_with, undo_latest};
use super::undo::latest;
use super::{ImportError, State};
#[cfg(unix)]
use super::{Record, SNAPSHOTS};
use crate::ut99::check::{Checked, Index, Known};
use crate::ut99::ini::IniDoc;
use crate::ut99::preset::SettingsFile;
use crate::ut99::record::BuildRecord;
use crate::ut99::switch::game_dir;

const TAG: &str = "v469f-rc7";
const STAMP: &str = "20261218-140200";

const TARGET_USER: &str = "[Engine.Input]\r\nLeftMouse=Fire\r\nRightMouse=AltFire\r\nF=Feign\r\n\
    Space=Jump\r\n\r\n[Engine.HUD]\r\nHudMode=0\r\nCrosshair=9\r\n\r\n\
    [Botpack.ChallengeHUD]\r\nOpacity=16\r\n";

const TARGET_GAME: &str = "[URL]\r\nName=Player\r\n\r\n[Engine.Engine]\r\n\
    GameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\r\n[D3D11Drv.D3D11RenderDevice]\r\nLODBias=0.000000\r\n\r\n\
    [ALAudio.ALAudioSubsystem]\r\nSoundVolume=128\r\nMusicVolume=0\r\n";

const TARGET_IGP: &str = "[ClientSettings]\r\nHitSoundSource=HSSRC_Server\r\nbShowFPS=False\r\n\
    sHitSound[0]=InstaGibPlusAssets_v2.HitSound\r\nsHitSound[1]=\r\nSelectedHitSound=0\r\n";

/// What the player has in a file the import doesn't know about.
const THEIRS: &[u8] = b"[ALAudio.ALAudioSubsystem]\r\nSoundVolume=50\r\n";

struct Fx {
    // Keeps the folder alive; only the link tests (Unix symlinks) read it.
    #[cfg_attr(not(unix), allow(dead_code))]
    dir: tempfile::TempDir,
    root: PathBuf,
    old: PathBuf,
    /// The settings index of this install's build, from its files as made.
    index: Index,
}

impl Fx {
    fn game(&self) -> PathBuf {
        game_dir(&self.root)
    }

    fn system(&self) -> PathBuf {
        self.game().join("System")
    }

    fn read(&self, name: &str) -> Option<Vec<u8>> {
        fs::read(self.system().join(name)).ok()
    }

    fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        fs::write(self.system().join(name), text).unwrap();
    }

    /// A folder outside the install.
    #[cfg(unix)]
    fn elsewhere(&self, name: &str) -> PathBuf {
        let dir = self.dir.path().join("elsewhere").join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn plan(&self) -> Plan {
        let old = read_folder(&self.old, &self.root).unwrap();
        let target = Target::load(&self.game()).unwrap();
        let reserved = Reserved::new([]);
        plan::build(
            &old,
            &target,
            &Context {
                index: &self.index,
                reserved: Some(&reserved),
            },
        )
    }

    /// Import every row of `plan` with these writes.
    fn import_with(
        &self,
        plan: &Plan,
        game_closed: &dyn Fn() -> bool,
        steps: &mut Steps<'_>,
    ) -> Result<Applied, ImportError> {
        self.import_accepting(plan, game_closed, &|| true, steps)
    }

    /// [`Self::import_with`] with the settings list accepted while
    /// `accepted` says so.
    fn import_accepting(
        &self,
        plan: &Plan,
        game_closed: &dyn Fn() -> bool,
        accepted: &dyn Fn() -> bool,
        steps: &mut Steps<'_>,
    ) -> Result<Applied, ImportError> {
        let picks: Vec<Pick> = plan
            .preview
            .rows()
            .map(|r| Pick {
                id: r.id.clone(),
                entries: r.entries.clone(),
                answer: None,
            })
            .collect();
        let reserved = Reserved::new([]);
        apply_with(
            &self.root,
            Request {
                picked: &self.old,
                digest: &plan.preview.digest,
                picks: &picks,
                packs: &plan.packs,
                accepted,
            },
            &Context {
                index: &self.index,
                reserved: Some(&reserved),
            },
            (STAMP, Utc::now()),
            game_closed,
            steps,
        )
    }

    /// Import every row of `plan`, with the writes the launcher makes.
    fn import(&self, plan: &Plan) -> Result<Applied, ImportError> {
        self.import_with(
            plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes| {
                    super::write_file(g, dir, target, bytes, false)
                },
                write_ini: &mut super::apply::commit_ini,
            },
        )
    }

    /// Undo the latest import as the tab does: asked from the status, then
    /// sent back.
    fn undo_latest(&self, stamp: &str) -> Result<super::undo::Undone, ImportError> {
        let shown = latest(&self.root).ok_or(ImportError::NoImport)?;
        undo_latest(&self.root, &shown.folder, &shown.basis, stamp, &|| true)
    }

    /// Every file in `System`, sorted, with its bytes.
    fn system_bytes(&self) -> Vec<(String, Vec<u8>)> {
        files_in(&self.system())
    }
}

fn files_in(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut all: Vec<(String, Vec<u8>)> = fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                fs::read(e.path()).unwrap_or_default(),
            )
        })
        .collect();
    all.sort();
    all
}

/// The settings index for the files in `system`: every key, with the
/// checked marks the preset has.
fn index_of(system: &Path) -> Index {
    let mut index = Index::default();
    for file in SettingsFile::ALL {
        let Ok(bytes) = fs::read(system.join(file.name())) else {
            continue;
        };
        let doc = IniDoc::parse(&bytes);
        let sections: Vec<String> = doc.section_names().map(str::to_string).collect();
        for section in sections {
            for (key, value) in doc.entries(&section) {
                index.known.push(Known {
                    file,
                    section: section.clone(),
                    key: key.to_string(),
                    value: value.to_string(),
                });
            }
        }
    }
    index.checked.push(Checked {
        file: SettingsFile::InstaGibPlus,
        section: "ClientSettings".into(),
        key: "bNoSmoothing".into(),
        value: String::new(),
        comment: vec![],
        game_default: None,
    });
    index
}

/// An install the launcher made with all three settings files, and an
/// other folder whose `User.ini`, `UnrealTournament.ini` and
/// `InstaGibPlus.ini` each differ from them.
fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("UnrealTournament99");
    let game = game_dir(&root);
    for folder in ["System", "Textures", "Sounds", "Maps"] {
        fs::create_dir_all(game.join(folder)).unwrap();
    }
    fs::write(game.join("System/Botpack.u"), b"pkg").unwrap();
    fs::write(game.join("System/User.ini"), TARGET_USER).unwrap();
    fs::write(game.join("System/UnrealTournament.ini"), TARGET_GAME).unwrap();
    fs::write(game.join("System/InstaGibPlus.ini"), TARGET_IGP).unwrap();
    BuildRecord {
        tag: TAG.into(),
        arch: Arch::WindowsAmd64,
        sha256: Sha256Digest::from_bytes([1; 32]),
        files: BTreeSet::from(["System/UnrealTournament.exe".to_string()]),
        hashes: Default::default(),
        options: None,
        preset: None,
        clean_install: false,
        settings_from: None,
        placed: Default::default(),
    }
    .save(&game)
    .unwrap();
    let old = dir.path().join("OldUT");
    for folder in ["System", "Textures", "Sounds"] {
        fs::create_dir_all(old.join(folder)).unwrap();
    }
    fs::write(
        old.join("System/User.ini"),
        "[Engine.HUD]\r\nHudMode=2\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=12\r\n",
    )
    .unwrap();
    fs::write(
        old.join("System/UnrealTournament.ini"),
        "[ALAudio.ALAudioSubsystem]\r\nSoundVolume=200\r\nMusicVolume=10\r\n",
    )
    .unwrap();
    fs::write(
        old.join("System/InstaGibPlus.ini"),
        "[ClientSettings]\r\nbShowFPS=True\r\n",
    )
    .unwrap();
    let index = index_of(&game.join("System"));
    Fx {
        dir,
        root,
        old,
        index,
    }
}

/// [`fixture`] with a hit sound pack in the other folder that the import
/// copies into `Sounds`.
fn with_pack() -> Fx {
    let fx = fixture();
    fs::write(fx.old.join("Sounds/MySounds.uax"), sound_pack()).unwrap();
    fs::write(
        fx.old.join("System/InstaGibPlus.ini"),
        "[ClientSettings]\r\nsHitSound[0]=MySounds.(All).Ding\r\nbShowFPS=True\r\n",
    )
    .unwrap();
    fx
}

#[cfg(unix)]
fn link(target: &Path, at: &Path) {
    std::os::unix::fs::symlink(target, at).unwrap();
}

#[cfg(unix)]
fn is_link_refusal(err: &ImportError) -> bool {
    matches!(err, ImportError::Io(m) | ImportError::Target(m) if m.contains("link"))
}

// ---- links ---------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_system_folder_that_is_a_link_is_refused_by_the_list_and_after_it() {
    let fx = fixture();
    let plan = fx.plan();
    // The install's System is swapped for a link to another install's after
    // the list was made.
    let other = fx.elsewhere("OtherUT");
    fs::rename(fx.system(), other.join("System")).unwrap();
    link(&other.join("System"), &fx.system());
    let before = files_in(&other.join("System"));
    let err = fx.import(&plan).unwrap_err();
    assert!(is_link_refusal(&err), "{err:?}");
    assert_eq!(files_in(&other.join("System")), before);
    assert!(!fx.game().join(SNAPSHOTS).exists());
    // The list itself refuses it too.
    let err = Target::load(&fx.game()).unwrap_err();
    assert!(err.contains("link"), "{err}");
}

#[cfg(unix)]
#[test]
fn a_pack_folder_that_is_a_link_is_refused_before_anything_is_written() {
    let fx = with_pack();
    let plan = fx.plan();
    assert_eq!(plan.packs.len(), 1, "the hit sound pack is copied");
    let before = fx.system_bytes();
    let other = fx.elsewhere("Sounds");
    fs::remove_dir(fx.game().join("Sounds")).unwrap();
    link(&other, &fx.game().join("Sounds"));
    let err = fx.import(&plan).unwrap_err();
    assert!(is_link_refusal(&err), "{err:?}");
    assert!(
        files_in(&other).is_empty(),
        "nothing copied through the link"
    );
    assert_eq!(fx.system_bytes(), before);
    assert!(!fx.game().join(SNAPSHOTS).exists());
    assert!(latest(&fx.root).is_none());
}

#[cfg(unix)]
#[test]
fn a_snapshot_folder_that_is_a_link_is_refused_before_anything_is_written() {
    let fx = fixture();
    let plan = fx.plan();
    let before = fx.system_bytes();
    let other = fx.elsewhere("LauncherImport");
    link(&other, &fx.game().join(SNAPSHOTS));
    let err = fx.import(&plan).unwrap_err();
    assert!(is_link_refusal(&err), "{err:?}");
    assert!(files_in(&other).is_empty(), "no copy made through the link");
    assert_eq!(fx.system_bytes(), before);
}

#[cfg(unix)]
#[test]
fn undo_refuses_a_link_put_in_after_the_import() {
    let fx = fixture();
    let before = fx.system_bytes();
    fx.import(&fx.plan()).unwrap();
    let imported = fx.system_bytes();

    // System swapped for a link to another folder.
    let other = fx.elsewhere("OtherUT");
    fs::rename(fx.system(), other.join("System")).unwrap();
    link(&other.join("System"), &fx.system());
    let err = fx.undo_latest("20261218-150000").unwrap_err();
    assert!(is_link_refusal(&err), "{err:?}");
    assert_eq!(files_in(&other.join("System")), imported);
    fs::remove_file(fx.system()).unwrap();
    fs::rename(other.join("System"), fx.system()).unwrap();

    // The snapshot folders moved out and linked back.
    let shown = latest(&fx.root).unwrap();
    let snapshots = fx.elsewhere("Snapshots");
    fs::remove_dir(&snapshots).unwrap();
    fs::rename(fx.game().join(SNAPSHOTS), &snapshots).unwrap();
    link(&snapshots, &fx.game().join(SNAPSHOTS));
    let err = undo_latest(
        &fx.root,
        &shown.folder,
        &shown.basis,
        "20261218-150000",
        &|| true,
    )
    .unwrap_err();
    assert!(is_link_refusal(&err), "{err:?}");
    assert_eq!(fx.system_bytes(), imported);
    assert_eq!(
        Record::load(&snapshots.join(&shown.folder)).unwrap().state,
        State::Done
    );
    fs::remove_file(fx.game().join(SNAPSHOTS)).unwrap();
    fs::rename(&snapshots, fx.game().join(SNAPSHOTS)).unwrap();

    // One snapshot folder linked to a copy elsewhere.
    let copy = fx.elsewhere("Copy");
    let snapshot = fx.game().join(SNAPSHOTS).join(&shown.folder);
    for (name, bytes) in files_in(&snapshot) {
        fs::write(copy.join(name), bytes).unwrap();
    }
    let real = fx.dir.path().join("real-snapshot");
    fs::rename(&snapshot, &real).unwrap();
    link(&copy, &snapshot);
    let err = fx.undo_latest("20261218-150000").unwrap_err();
    assert!(is_link_refusal(&err), "{err:?}");
    assert_eq!(fx.system_bytes(), imported);
    assert_eq!(
        Record::load(&copy).unwrap().state,
        State::Done,
        "the copy elsewhere is not marked undone"
    );
    fs::remove_file(&snapshot).unwrap();
    fs::rename(&real, &snapshot).unwrap();

    // Plain folders again: Undo works.
    fx.undo_latest("20261218-150000").unwrap();
    let after: Vec<(String, Vec<u8>)> = fx
        .system_bytes()
        .into_iter()
        .filter(|(n, _)| !n.contains(".backup-"))
        .collect();
    assert_eq!(after, before);
}

/// A settings file the import created is replaced by a link to a file
/// outside the install before Undo. That file can't be read (no
/// permission), so a read through the link would fail with another error:
/// Undo stops at the link before reading it, and the link, the outside file
/// and the settings files stay as they were, with no dated copy.
#[cfg(unix)]
#[test]
fn undo_stops_at_a_created_settings_file_replaced_by_a_link_before_reading_it() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture();
    fs::remove_file(fx.system().join("InstaGibPlus.ini")).unwrap();
    fx.import(&fx.plan()).unwrap();
    let created = fx.read("InstaGibPlus.ini").unwrap();
    let outside = fx.elsewhere("Private").join("InstaGibPlus.ini");
    fs::write(&outside, b"private settings").unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o000)).unwrap();
    fs::remove_file(fx.system().join("InstaGibPlus.ini")).unwrap();
    link(&outside, &fx.system().join("InstaGibPlus.ini"));
    let before = fx.system_bytes();

    let err = fx.undo_latest("20261218-150000").unwrap_err();
    let after = fx.system_bytes();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        err,
        ImportError::Io(
            "InstaGibPlus.ini in the game's System folder is a link to a file somewhere else, \
             so nothing was undone. Put the file itself there in place of the link, then click \
             Undo the import again."
                .into()
        )
    );
    let still = fs::symlink_metadata(fx.system().join("InstaGibPlus.ini")).unwrap();
    assert!(still.file_type().is_symlink(), "the link is still there");
    assert_eq!(
        fs::read_link(fx.system().join("InstaGibPlus.ini")).unwrap(),
        outside
    );
    assert_eq!(fs::read(&outside).unwrap(), b"private settings");
    assert_eq!(after, before, "nothing written, no dated copy");
    assert_ne!(created, b"private settings");
    let shown = latest(&fx.root).unwrap();
    assert_eq!(shown.record.state, State::Done);
}

#[cfg(unix)]
#[test]
fn a_read_only_other_folder_still_imports() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture();
    let set = |path: &Path, bits| fs::set_permissions(path, fs::Permissions::from_mode(bits));
    for file in ["User.ini", "UnrealTournament.ini", "InstaGibPlus.ini"] {
        set(&fx.old.join("System").join(file), 0o444).unwrap();
    }
    set(&fx.old.join("System"), 0o555).unwrap();
    set(&fx.old, 0o555).unwrap();
    let plan = fx.plan();
    let applied = fx.import(&plan);
    set(&fx.old, 0o755).unwrap();
    set(&fx.old.join("System"), 0o755).unwrap();
    assert_eq!(applied.unwrap().record.files.len(), 3);
}

// ---- files changed while packs are copied ---------------------------------------

/// The game starts after the other folder is read and the list made again,
/// and before the first pack is copied: the look right before the first
/// pack sees it. No pack is copied and no settings file is written.
#[test]
fn a_game_started_before_the_first_pack_gets_no_pack_and_no_settings_file() {
    let fx = with_pack();
    let plan = fx.plan();
    let before = fx.system_bytes();
    let looks = std::cell::Cell::new(0);
    // Closed at the entry, the first look; running from then on.
    let closed = || {
        looks.set(looks.get() + 1);
        looks.get() == 1
    };
    let mut placed = 0;
    let err = fx
        .import_with(
            &plan,
            &closed,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes| {
                    placed += 1;
                    super::write_file(g, dir, target, bytes, false)
                },
                write_ini: &mut super::apply::commit_ini,
            },
        )
        .unwrap_err();
    assert_eq!(err, ImportError::GameRunning);
    assert_eq!(placed, 0, "no pack copied");
    assert!(!fx.game().join("Sounds").join("MySounds.uax").exists());
    assert_eq!(fx.system_bytes(), before, "no settings file written");
}

#[test]
fn a_settings_file_saved_while_packs_are_copied_stops_the_import() {
    let fx = with_pack();
    let plan = fx.plan();
    // An editor saves an unrelated bind while the pack is copied.
    let edited = TARGET_USER.replace("F=Feign", "F=Fire");
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes| {
                    fx.write("User.ini", &edited);
                    super::write_file(g, dir, target, bytes, false)
                },
                write_ini: &mut super::apply::commit_ini,
            },
        )
        .unwrap_err();
    assert_eq!(err, ImportError::Changed);
    assert_eq!(fx.read("User.ini").unwrap(), edited.as_bytes());
    assert_eq!(
        fx.read("UnrealTournament.ini").unwrap(),
        TARGET_GAME.as_bytes()
    );
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    // No settings file changed: nothing for Undo.
    assert!(latest(&fx.root).is_none());
}

#[test]
fn a_settings_file_made_while_packs_are_copied_stops_the_import() {
    let fx = with_pack();
    fs::remove_file(fx.system().join("UnrealTournament.ini")).unwrap();
    let plan = fx.plan();
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes| {
                    fx.write("UnrealTournament.ini", THEIRS);
                    super::write_file(g, dir, target, bytes, false)
                },
                write_ini: &mut super::apply::commit_ini,
            },
        )
        .unwrap_err();
    assert_eq!(err, ImportError::Changed);
    assert_eq!(fx.read("UnrealTournament.ini").unwrap(), THEIRS);
    assert_eq!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
    assert!(latest(&fx.root).is_none());
}

#[test]
fn a_missing_settings_file_is_made_without_replacing_one_that_showed_up() {
    let fx = fixture();
    fs::remove_file(fx.system().join("UnrealTournament.ini")).unwrap();
    let plan = fx.plan();
    let system = fx.system();
    // The file shows up after the last check, while InstaGibPlus.ini (first
    // in file order) is written.
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes| {
                    super::write_file(g, dir, target, bytes, false)
                },
                write_ini: &mut |g, tmp, path, new| {
                    if path.ends_with("InstaGibPlus.ini") {
                        fs::write(system.join("UnrealTournament.ini"), THEIRS)?;
                    }
                    super::apply::commit_ini(g, tmp, path, new)
                },
            },
        )
        .unwrap_err();
    assert!(matches!(err, ImportError::Io(_)), "{err:?}");
    assert_eq!(fx.read("UnrealTournament.ini").unwrap(), THEIRS);
    assert_eq!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
    // InstaGibPlus.ini was written, so Undo is for this import, and it keeps
    // the file that showed up as a dated copy.
    let shown = latest(&fx.root).unwrap();
    assert_eq!(shown.record.state, State::Writing);
    let undone = fx.undo_latest("20261218-150000").unwrap();
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert!(fx.read("UnrealTournament.ini").is_none());
    assert!(undone
        .backups
        .contains(&"UnrealTournament.backup-20261218-150000.ini".to_string()));
    assert_eq!(
        fx.read("UnrealTournament.backup-20261218-150000.ini")
            .unwrap(),
        THEIRS
    );
}

#[test]
fn a_settings_file_edited_while_another_is_written_stops_the_import_there() {
    let fx = fixture();
    let plan = fx.plan();
    let system = fx.system();
    // UnrealTournament.ini is edited while InstaGibPlus.ini (first in file
    // order) is written.
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes| {
                    super::write_file(g, dir, target, bytes, false)
                },
                write_ini: &mut |g, tmp, path, new| {
                    if path.ends_with("InstaGibPlus.ini") {
                        fs::write(system.join("UnrealTournament.ini"), THEIRS)?;
                    }
                    super::apply::commit_ini(g, tmp, path, new)
                },
            },
        )
        .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "UnrealTournament.ini changed while the import ran, so the import left it as it is. The import stopped at UnrealTournament.ini; InstaGibPlus.ini was already written."
                .into()
        )
    );
    // The edit is there, the file after it untouched, the first written.
    assert_eq!(fx.read("UnrealTournament.ini").unwrap(), THEIRS);
    assert_eq!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
    assert_ne!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    // Undo puts the first back and keeps the edited one as a dated copy.
    let undone = fx.undo_latest("20261218-150000").unwrap();
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert!(undone
        .backups
        .contains(&"UnrealTournament.backup-20261218-150000.ini".to_string()));
}

#[test]
fn a_missing_settings_file_that_can_t_be_placed_is_not_left_empty() {
    let fx = fixture();
    fs::remove_file(fx.system().join("UnrealTournament.ini")).unwrap();
    let plan = fx.plan();
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes| {
                    super::write_file(g, dir, target, bytes, false)
                },
                write_ini: &mut |g, tmp, path, new| {
                    if new.is_none() {
                        return Err(io::Error::other("disk full"));
                    }
                    super::apply::commit_ini(g, tmp, path, new)
                },
            },
        )
        .unwrap_err();
    assert!(matches!(err, ImportError::Io(_)), "{err:?}");
    // No empty file stands in for it, and no staged file is left behind.
    assert!(fx.read("UnrealTournament.ini").is_none());
    let names: Vec<String> = fx.system_bytes().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["Botpack.u", "InstaGibPlus.ini", "User.ini"]);
    fx.undo_latest("20261218-150000").unwrap();
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert!(fx.read("UnrealTournament.ini").is_none());
}

// ---- which import Undo is for -----------------------------------------------------

#[test]
fn a_failure_on_the_second_file_is_what_undo_finds() {
    let fx = fixture();
    let before = fx.system_bytes();
    let plan = fx.plan();
    let mut writes = 0;
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes| {
                    super::write_file(g, dir, target, bytes, false)
                },
                write_ini: &mut |g, tmp, path, new| {
                    writes += 1;
                    if writes == 2 {
                        return Err(io::Error::other("disk full"));
                    }
                    super::apply::commit_ini(g, tmp, path, new)
                },
            },
        )
        .unwrap_err();
    assert!(matches!(err, ImportError::Io(_)));
    assert_ne!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    // Found from the game folder alone.
    let shown = latest(&fx.root).unwrap();
    assert_eq!(shown.folder, STAMP);
    assert!(shown.can_undo && shown.record.state == State::Writing);
    fx.undo_latest("20261218-150000").unwrap();
    let after: Vec<(String, Vec<u8>)> = fx
        .system_bytes()
        .into_iter()
        .filter(|(n, _)| !n.contains(".backup-"))
        .collect();
    assert_eq!(after, before);
}

#[test]
fn a_pack_that_fails_leaves_undo_with_the_import_before() {
    let fx = fixture();
    // A finished import of the three files.
    let first = fx.import(&fx.plan()).unwrap();
    let after_first = fx.system_bytes();
    // A second one with a pack whose copy fails.
    fs::write(fx.old.join("Sounds/MySounds.uax"), sound_pack()).unwrap();
    fs::write(
        fx.old.join("System/InstaGibPlus.ini"),
        "[ClientSettings]\r\nsHitSound[0]=MySounds.(All).Ding\r\nbShowFPS=True\r\n",
    )
    .unwrap();
    let plan = fx.plan();
    assert_eq!(plan.packs.len(), 1);
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |_, _, _, _| Err(io::Error::other("disk full")),
                write_ini: &mut super::apply::commit_ini,
            },
        )
        .unwrap_err();
    assert!(
        matches!(&err, ImportError::Io(m) if m.contains("weren't changed")),
        "{err:?}"
    );
    assert_eq!(fx.system_bytes(), after_first);
    let shown = latest(&fx.root).unwrap();
    assert_eq!(shown.folder, first.folder);
    assert!(shown.can_undo && shown.record.state == State::Done);
}

// ---- a retry and the settings list while the files are written ----------------

/// Import every row of `fx`'s list; the first try of writing
/// `UnrealTournament.ini` (the second file) finds it locked, and `meanwhile`
/// runs while it is (an editor saving it, or not).
fn import_with_locked_game_ini(fx: &Fx, meanwhile: &dyn Fn(&Path)) -> Result<Applied, ImportError> {
    let plan = fx.plan();
    let mut tries = 0;
    fx.import_with(
        &plan,
        &|| true,
        &mut Steps {
            place_pack: &mut |g, dir, target, bytes| {
                super::write_file(g, dir, target, bytes, false)
            },
            write_ini: &mut |g, tmp, path, expected| {
                if !path.ends_with("UnrealTournament.ini") {
                    return super::apply::commit_ini(g, tmp, path, expected);
                }
                let dest = g.file_at(path)?;
                crate::ut99::commit::replace_if_with(g, tmp, &dest, expected, &mut |from, to| {
                    tries += 1;
                    if tries == 1 {
                        meanwhile(to);
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                    fs::rename(from, to)
                })
            },
        },
    )
}

#[test]
fn an_edit_saved_while_a_locked_settings_file_waits_is_never_written_over() {
    let fx = fixture();
    let err =
        import_with_locked_game_ini(&fx, &|path| fs::write(path, THEIRS).unwrap()).unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "UnrealTournament.ini changed while the import ran, so the import left it as it is. The import stopped at UnrealTournament.ini; InstaGibPlus.ini was already written."
                .into()
        )
    );
    // The save is there, the file after it untouched, the first written,
    // and no staged file is left.
    assert_eq!(fx.read("UnrealTournament.ini").unwrap(), THEIRS);
    assert_eq!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
    assert_ne!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    let names: Vec<String> = fx.system_bytes().into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        names,
        [
            "Botpack.u",
            "InstaGibPlus.ini",
            "UnrealTournament.ini",
            "User.ini"
        ]
    );
    // Undo is for this import: it puts the first file back and keeps the
    // save as a dated copy.
    let shown = latest(&fx.root).unwrap();
    assert_eq!(shown.record.state, State::Writing);
    let undone = fx.undo_latest("20261218-150000").unwrap();
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert_eq!(
        fx.read("UnrealTournament.backup-20261218-150000.ini")
            .unwrap(),
        THEIRS
    );
    assert!(undone
        .backups
        .contains(&"UnrealTournament.backup-20261218-150000.ini".to_string()));
}

#[test]
fn a_locked_settings_file_that_did_not_change_is_written_on_a_retry() {
    let fx = fixture();
    let applied = import_with_locked_game_ini(&fx, &|_| {}).unwrap();
    assert_eq!(applied.record.state, State::Done);
    let game = String::from_utf8(fx.read("UnrealTournament.ini").unwrap()).unwrap();
    assert!(game.contains("SoundVolume=200"), "{game}");
}

/// [`fixture`] with one finished import, and the other folder changed
/// since so a second one has something to write.
fn imported_once() -> (Fx, Applied) {
    let fx = fixture();
    let first = fx.import(&fx.plan()).unwrap();
    fs::write(
        fx.old.join("System/User.ini"),
        "[Engine.HUD]\r\nHudMode=1\r\n\r\n[Botpack.ChallengeHUD]\r\nOpacity=10\r\n",
    )
    .unwrap();
    (fx, first)
}

#[test]
fn a_settings_list_withdrawn_once_the_files_are_staged_writes_nothing() {
    let (fx, first) = imported_once();
    let before = fx.system_bytes();
    let plan = fx.plan();
    // Accepted at the start, before the packs and at the last check of the
    // files; withdrawn from the next question on, once everything is staged.
    let asked = std::cell::Cell::new(0);
    let err = fx
        .import_accepting(
            &plan,
            &|| true,
            &|| {
                asked.set(asked.get() + 1);
                asked.get() <= 3
            },
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes| {
                    super::write_file(g, dir, target, bytes, false)
                },
                write_ini: &mut |_, _, path, _| panic!("{} written", path.display()),
            },
        )
        .unwrap_err();
    assert_eq!(err, ImportError::Changed);
    assert_eq!(asked.get(), 4);
    // Nothing written, no staged file left, and Undo is still for the
    // import before.
    assert_eq!(fx.system_bytes(), before);
    let shown = latest(&fx.root).unwrap();
    assert_eq!(shown.folder, first.folder);
    assert!(shown.can_undo && shown.record.state == State::Done);
}

#[test]
fn a_settings_list_withdrawn_after_the_first_file_stops_the_import_there() {
    let (fx, _) = imported_once();
    // Two files for the second import: the other folder's game file
    // changes too.
    fs::write(
        fx.old.join("System/UnrealTournament.ini"),
        "[ALAudio.ALAudioSubsystem]\r\nSoundVolume=100\r\nMusicVolume=10\r\n",
    )
    .unwrap();
    let plan = fx.plan();
    let before = fx.system_bytes();
    let written = std::cell::Cell::new(0);
    let err = fx
        .import_accepting(
            &plan,
            &|| true,
            &|| written.get() == 0,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes| {
                    super::write_file(g, dir, target, bytes, false)
                },
                write_ini: &mut |g, tmp, path, expected| {
                    super::apply::commit_ini(g, tmp, path, expected)?;
                    written.set(written.get() + 1);
                    Ok(())
                },
            },
        )
        .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "PG's settings list for this build changed while the import ran. The import stopped at User.ini; UnrealTournament.ini was already written."
                .into()
        )
    );
    assert_eq!(written.get(), 1);
    // The partial result is what Undo finds, and it puts it back.
    let shown = latest(&fx.root).unwrap();
    assert_eq!(shown.record.state, State::Writing);
    assert_ne!(fx.system_bytes(), before);
    fx.undo_latest("20261218-150000").unwrap();
    let after: Vec<(String, Vec<u8>)> = fx
        .system_bytes()
        .into_iter()
        .filter(|(n, _)| !n.contains(".backup-"))
        .collect();
    assert_eq!(after, before);
}

// ---- Undo over a file saved while it waits ------------------------------------------

/// What an editor saves meanwhile.
const SAVED: &[u8] = b"[ClientSettings]\r\nbShowFPS=False\r\nSavedMeanwhile=1\r\n";

/// Undo of `folder` in `fx` whose first try of changing `name` finds it
/// locked, `meanwhile` running then (an editor saving it, or not).
fn undo_with_locked(
    fx: &Fx,
    folder: &str,
    name: &str,
    meanwhile: &dyn Fn(&Path),
) -> Result<super::undo::Undone, ImportError> {
    let (mut renames, mut removes) = (0, 0);
    let mut rename = |from: &Path, to: &Path| {
        if to.ends_with(name) {
            renames += 1;
            if renames == 1 {
                meanwhile(to);
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        fs::rename(from, to)
    };
    let mut remove = |path: &Path| {
        if path.ends_with(name) {
            removes += 1;
            if removes == 1 {
                meanwhile(path);
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        fs::remove_file(path)
    };
    super::shim::undo_trying(
        &fx.root,
        folder,
        "20261218-150000",
        &mut |_| {},
        &mut super::undo::Tries {
            rename: &mut rename,
            remove: &mut remove,
        },
    )
}

#[test]
fn a_save_while_a_locked_undo_waits_is_never_written_over() {
    let fx = fixture();
    let imported = fx.import(&fx.plan()).unwrap();
    let written = fx.read("InstaGibPlus.ini").unwrap();
    let err = undo_with_locked(&fx, &imported.folder, "InstaGibPlus.ini", &|path| {
        fs::write(path, SAVED).unwrap();
    })
    .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "InstaGibPlus.ini changed while Undo ran, so Undo left it as it is. Your settings files weren't changed."
                .into()
        )
    );
    // The save is there; the dated copy holds what was there before it.
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), SAVED);
    assert_eq!(
        fx.read("InstaGibPlus.backup-20261218-150000.ini").unwrap(),
        written
    );
    // Undo can be clicked again: the save is then kept as a dated copy.
    let shown = latest(&fx.root).unwrap();
    assert!(shown.can_undo);
    let undone = fx.undo_latest("20261218-160000").unwrap();
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert_eq!(
        fx.read("InstaGibPlus.backup-20261218-160000.ini").unwrap(),
        SAVED
    );
    assert!(undone
        .backups
        .contains(&"InstaGibPlus.backup-20261218-160000.ini".to_string()));
}

#[test]
fn a_locked_undo_over_an_unchanged_file_goes_in_on_a_retry() {
    let fx = fixture();
    let imported = fx.import(&fx.plan()).unwrap();
    let undone = undo_with_locked(&fx, &imported.folder, "InstaGibPlus.ini", &|_| {}).unwrap();
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert_eq!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
    assert_eq!(undone.restored.len(), 3);
}

#[test]
fn a_file_the_import_made_and_saved_before_its_removal_stays() {
    let fx = fixture();
    fs::remove_file(fx.system().join("UnrealTournament.ini")).unwrap();
    let imported = fx.import(&fx.plan()).unwrap();
    let made = fx.read("UnrealTournament.ini").unwrap();
    let err = undo_with_locked(&fx, &imported.folder, "UnrealTournament.ini", &|path| {
        fs::write(path, THEIRS).unwrap();
    })
    .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "UnrealTournament.ini changed while Undo ran, so Undo left it as it is. Undo stopped part-way: InstaGibPlus.ini is back as it was before the import, UnrealTournament.ini and User.ini weren't changed."
                .into()
        )
    );
    assert_eq!(fx.read("UnrealTournament.ini").unwrap(), THEIRS);
    assert_eq!(
        fx.read("UnrealTournament.backup-20261218-150000.ini")
            .unwrap(),
        made
    );
    // Without a save, the file the import made is taken away.
    let fx = fixture();
    fs::remove_file(fx.system().join("UnrealTournament.ini")).unwrap();
    let imported = fx.import(&fx.plan()).unwrap();
    undo_with_locked(&fx, &imported.folder, "UnrealTournament.ini", &|_| {}).unwrap();
    assert!(fx.read("UnrealTournament.ini").is_none());
}

#[test]
fn a_save_to_the_second_file_stops_undo_there_and_it_can_run_again() {
    let fx = fixture();
    let before = fx.system_bytes();
    let imported = fx.import(&fx.plan()).unwrap();
    let err = undo_with_locked(&fx, &imported.folder, "UnrealTournament.ini", &|path| {
        fs::write(path, THEIRS).unwrap();
    })
    .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "UnrealTournament.ini changed while Undo ran, so Undo left it as it is. Undo stopped part-way: InstaGibPlus.ini is back as it was before the import, UnrealTournament.ini and User.ini weren't changed."
                .into()
        )
    );
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    assert_eq!(fx.read("UnrealTournament.ini").unwrap(), THEIRS);
    assert_ne!(fx.read("User.ini").unwrap(), TARGET_USER.as_bytes());
    // Clicked again, Undo finishes; the save is kept as a dated copy.
    assert!(latest(&fx.root).unwrap().can_undo);
    fx.undo_latest("20261218-160000").unwrap();
    assert_eq!(
        fx.read("UnrealTournament.backup-20261218-160000.ini")
            .unwrap(),
        THEIRS
    );
    let after: Vec<(String, Vec<u8>)> = fx
        .system_bytes()
        .into_iter()
        .filter(|(n, _)| !n.contains(".backup-"))
        .collect();
    assert_eq!(after, before);
}

#[test]
fn an_undone_import_is_not_followed_by_the_one_before() {
    let fx = fixture();
    let first = fx.import(&fx.plan()).unwrap();
    fs::write(
        fx.old.join("System/User.ini"),
        "[Engine.HUD]\r\nHudMode=3\r\n",
    )
    .unwrap();
    let second = fx.import(&fx.plan()).unwrap();
    assert_ne!(first.folder, second.folder);
    fx.undo_latest("20261218-150000").unwrap();
    let shown = latest(&fx.root).unwrap();
    assert_eq!(shown.folder, second.folder);
    assert!(!shown.can_undo && shown.record.state == State::Undone);
    assert_eq!(
        fx.undo_latest("20261218-150001").unwrap_err(),
        ImportError::NoImport
    );
}

// ---- a folder swapped for a link between two files --------------------------------

/// The second settings file Undo changes, in file order.
#[cfg(unix)]
const SECOND: &str = "UnrealTournament.ini";

#[cfg(unix)]
#[test]
fn undo_stops_when_system_turns_into_a_link_after_the_first_file() {
    let fx = fixture();
    fx.import(&fx.plan()).unwrap();
    let imported = fx.system_bytes();
    let shown = latest(&fx.root).unwrap();
    let other = fx.elsewhere("OtherUT").join("System");
    let outside = std::cell::RefCell::new(Vec::new());
    let err = undo_with(
        &fx.root,
        (shown.folder.as_str(), None),
        "20261218-150000",
        &|| true,
        &mut |name| {
            if name == SECOND {
                fs::rename(fx.system(), &other).unwrap();
                link(&other, &fx.system());
                *outside.borrow_mut() = files_in(&other);
            }
        },
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(format!(
            "{} is a link or junction, which the launcher does not write through. \
             Undo stopped part-way: InstaGibPlus.ini is back as it was before the import, \
             UnrealTournament.ini and User.ini weren't changed.",
            fx.system().display()
        ))
    );
    // Nothing was written into the other folder once it was a link.
    assert_eq!(files_in(&other), *outside.borrow());
    let find = |name: &str| {
        files_in(&other)
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, b)| b)
    };
    // The first file was put back before the swap; the others are as the
    // import left them, with no dated copy.
    assert_eq!(find("InstaGibPlus.ini").unwrap(), TARGET_IGP.as_bytes());
    for name in [SECOND, "User.ini"] {
        let at_import = imported.iter().find(|(n, _)| n == name).unwrap();
        assert_eq!(find(name).unwrap(), at_import.1, "{name}");
    }
    assert!(find("UnrealTournament.backup-20261218-150000.ini").is_none());
    // The import is not marked undone: Undo can finish once the folder is
    // plain again.
    let snapshot = fx.game().join(SNAPSHOTS).join(&shown.folder);
    assert_eq!(Record::load(&snapshot).unwrap().state, State::Done);
}

#[cfg(unix)]
#[test]
fn undo_stops_when_the_snapshot_folder_turns_into_a_link_after_the_first_file() {
    let fx = fixture();
    fx.import(&fx.plan()).unwrap();
    let imported = fx.system_bytes();
    let shown = latest(&fx.root).unwrap();
    let snapshot = fx.game().join(SNAPSHOTS).join(&shown.folder);
    let copy = fx.elsewhere("Copy");
    let real = fx.dir.path().join("real-snapshot");
    let err = undo_with(
        &fx.root,
        (shown.folder.as_str(), None),
        "20261218-150000",
        &|| true,
        &mut |name| {
            if name == SECOND {
                for (file, bytes) in files_in(&snapshot) {
                    fs::write(copy.join(file), bytes).unwrap();
                }
                fs::rename(&snapshot, &real).unwrap();
                link(&copy, &snapshot);
            }
        },
    )
    .unwrap_err();
    assert!(
        matches!(&err, ImportError::Io(m) if m.contains(
            "Undo stopped part-way: InstaGibPlus.ini is back as it was before the import, \
             UnrealTournament.ini and User.ini weren't changed."
        ) && m.contains("link")),
        "{err:?}"
    );
    let now = fx.system_bytes();
    let bytes = |all: &[(String, Vec<u8>)], name: &str| {
        all.iter().find(|(n, _)| n == name).map(|(_, b)| b.clone())
    };
    assert_eq!(
        bytes(&now, "InstaGibPlus.ini").unwrap(),
        TARGET_IGP.as_bytes()
    );
    for name in [SECOND, "User.ini"] {
        assert_eq!(bytes(&now, name), bytes(&imported, name), "{name}");
    }
    assert!(bytes(&now, "UnrealTournament.backup-20261218-150000.ini").is_none());
    // The copy outside the install is not marked undone.
    assert_eq!(Record::load(&copy).unwrap().state, State::Done);
}

#[cfg(unix)]
#[test]
fn an_import_stops_when_system_turns_into_a_link_after_the_first_file() {
    let fx = fixture();
    let plan = fx.plan();
    let other = fx.elsewhere("OtherUT").join("System");
    let outside = std::cell::RefCell::new(Vec::new());
    let err = fx
        .import_with(
            &plan,
            &|| true,
            &mut Steps {
                place_pack: &mut |g, dir, target, bytes| {
                    super::write_file(g, dir, target, bytes, false)
                },
                write_ini: &mut |g, tmp, path, new| {
                    super::apply::commit_ini(g, tmp, path, new)?;
                    // Right after the first file, System becomes a link.
                    if path.ends_with("InstaGibPlus.ini") {
                        fs::rename(fx.system(), &other)?;
                        link(&other, &fx.system());
                        *outside.borrow_mut() = files_in(&other);
                    }
                    Ok(())
                },
            },
        )
        .unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(format!(
            "{} is a link or junction, which the launcher does not write through. \
             The import stopped at UnrealTournament.ini; InstaGibPlus.ini was already written.",
            fx.system().display()
        ))
    );
    assert_eq!(files_in(&other), *outside.borrow());
    let find = |name: &str| {
        files_in(&other)
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, b)| b)
    };
    assert_eq!(
        find("UnrealTournament.ini").unwrap(),
        TARGET_GAME.as_bytes()
    );
    assert_eq!(find("User.ini").unwrap(), TARGET_USER.as_bytes());
    // Undo is for this import: InstaGibPlus.ini was written.
    assert_eq!(latest(&fx.root).unwrap().record.state, State::Writing);
}

/// The status of the latest import does not read settings files through a
/// `System` that is a link: they count as not there (so the files read as
/// changed since), instead of the outside copies being read as this
/// install's.
#[cfg(unix)]
#[test]
fn the_import_status_reads_nothing_through_a_linked_system_folder() {
    let fx = fixture();
    fx.import(&fx.plan()).unwrap();
    assert!(!latest(&fx.root).unwrap().changed_since);
    let other = fx.elsewhere("OtherUT");
    fs::rename(fx.system(), other.join("System")).unwrap();
    link(&other.join("System"), &fx.system());
    let shown = latest(&fx.root).unwrap();
    assert!(shown.changed_since, "nothing read through the link");
    let err = fx.undo_latest("20261218-150000").unwrap_err();
    assert!(is_link_refusal(&err), "{err:?}");
}

/// A junction at `at` to the folder `target`, made without any privilege.
#[cfg(windows)]
fn junction(at: &Path, target: &Path) {
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(at)
        .arg(target)
        .output()
        .unwrap();
    assert!(made.status.success(), "mklink /J: {made:?}");
}

/// `System` is a junction to a folder outside the install holding the
/// imported settings files: Undo refuses it as a link, and nothing under
/// that folder changes or is copied into the install.
#[cfg(windows)]
#[test]
fn undo_refuses_a_system_folder_that_is_a_junction() {
    let fx = fixture();
    fx.import(&fx.plan()).unwrap();
    let outside = fx.dir.path().join("OtherUT");
    fs::rename(fx.system(), &outside).unwrap();
    junction(&fx.system(), &outside);
    let before = files_in(&outside);
    let shown = latest(&fx.root).unwrap();
    assert!(shown.changed_since, "nothing read through the junction");
    let err = fx.undo_latest("20261218-150000").unwrap_err();
    assert!(
        matches!(&err, ImportError::Io(m) if m.contains("link or junction")),
        "{err:?}"
    );
    assert_eq!(files_in(&outside), before, "nothing changed outside");
}

/// A settings file the import created, replaced by a file link to a file
/// outside: Undo stops at the link with its sentence. File links need a
/// privilege on Windows; without it the case is skipped.
#[cfg(windows)]
#[test]
fn undo_stops_at_a_settings_file_that_is_a_file_link_where_links_can_be_made() {
    let fx = fixture();
    fs::remove_file(fx.system().join("InstaGibPlus.ini")).unwrap();
    fx.import(&fx.plan()).unwrap();
    let outside = fx.dir.path().join("private-InstaGibPlus.ini");
    fs::write(&outside, b"private settings").unwrap();
    let at = fx.system().join("InstaGibPlus.ini");
    fs::remove_file(&at).unwrap();
    if std::os::windows::fs::symlink_file(&outside, &at).is_err() {
        return;
    }
    let err = fx.undo_latest("20261218-150000").unwrap_err();
    assert_eq!(
        err,
        ImportError::Io(
            "InstaGibPlus.ini in the game's System folder is a link to a file somewhere else, \
             so nothing was undone. Put the file itself there in place of the link, then click \
             Undo the import again."
                .into()
        )
    );
    assert!(fs::symlink_metadata(&at).unwrap().file_type().is_symlink());
    assert_eq!(fs::read(&outside).unwrap(), b"private settings");
}

// ---- the InstaGibPlus crosshair question ---------------------------------------------

const OFF_LAYER: &str = "(Texture=\"\",OffsetX=0,Color=(R=0,G=0,B=0,A=0),bUse=False)";
const SHAPE_LAYER: &str =
    "(Texture=\"\",ScaleX=8.000000,ScaleY=8.000000,Color=(R=0,G=255,B=0,A=255),bUse=True,Shape=1,Thickness=0)";

/// This install's `User.ini` with a crosshair pick and list of its own.
const OWN_USER: &str =
    "[Engine.Input]\r\nF=Feign\r\n\r\n[Engine.HUD]\r\nHudMode=0\r\nCrosshair=3\r\n\r\n\
    [Botpack.ChallengeHUD]\r\nOpacity=16\r\nCrosshairCount=12\r\nCrossHairs[3]=MyOwn.X\r\n\
    CrossHairs[9]=CrossDot.CrossDot0\r\nCrosshairColor=(R=0,G=16,B=0)\r\n";

/// A texture pack holding the pictures `names`.
fn texture_pack(names: &[&str]) -> Vec<u8> {
    let exports: Vec<(i64, i32, &str)> = names.iter().map(|n| (-3, 0, *n)).collect();
    super::package::tests::package(
        &[
            ("Core", "Package", 0, "Core"),
            ("Core", "Package", 0, "Engine"),
            ("Core", "Class", -2, "Texture"),
            ("Core", "Class", -1, "Package"),
        ],
        &exports,
    )
}

/// This install's `InstaGibPlus.ini`: the factory on, all 32 layers off.
fn own_igplus() -> String {
    let layers: String = (0..32)
        .map(|i| format!("CrosshairLayers[{i}]={OFF_LAYER}\r\n"))
        .collect();
    format!("[ClientSettings]\r\nbShowFPS=False\r\nbUseCrosshairFactory=True\r\n{layers}")
}

/// An install with its own crosshair pick and the factory on, PG's
/// crosshair (pick 9, `ZaxXHair.LGCross12`) in its settings index and its
/// pack in `Textures`; the other folder has its own crosshair pick and an
/// InstaGibPlus crosshair whose layer 0 picture is missing there too.
fn crosshair_fx() -> Fx {
    let mut fx = fixture();
    fx.write("User.ini", OWN_USER);
    fx.write("InstaGibPlus.ini", own_igplus());
    fs::write(
        fx.game().join("Textures/ZaxXHair.utx"),
        texture_pack(&["LGCross12"]),
    )
    .unwrap();
    fx.index = index_of(&fx.system());
    for (key, value) in [
        ("Crosshair", "9"),
        ("CrosshairCount", "20"),
        ("CrossHairs[9]", "ZaxXHair.LGCross12"),
    ] {
        fx.index
            .known
            .iter_mut()
            .find(|k| k.key == key)
            .unwrap()
            .value = value.into();
    }
    fs::write(
        fx.old.join("System/User.ini"),
        "[Engine.HUD]\r\nCrosshair=1\r\n\r\n[Botpack.ChallengeHUD]\r\nCrosshairCount=15\r\n",
    )
    .unwrap();
    fs::write(
        fx.old.join("System/InstaGibPlus.ini"),
        format!(
            "[ClientSettings]\r\nbUseCrosshairFactory=True\r\n\
             CrosshairLayers[0]=(Texture=\"Gone.Ring\",ScaleX=1.000000,ScaleY=1.000000,bUse=True)\r\n\
             CrosshairLayers[1]={SHAPE_LAYER}\r\n"
        ),
    )
    .unwrap();
    fx
}

const IGPLUS_ROW: &str = "unit:igplus_crosshair";
const CROSSHAIR_ROW: &str = "unit:crosshairs";

fn row_of<'a>(plan: &'a Plan, id: &str) -> &'a plan::Row {
    plan.preview.rows().find(|r| r.id == id).unwrap()
}

/// The pick the tab sends for `row` with the answer `yes` to its question.
fn answered(row: &plan::Row, yes: Option<bool>) -> Pick {
    let q = row.question.as_ref();
    Pick {
        id: row.id.clone(),
        entries: match (q, yes) {
            (Some(q), Some(false)) => q.no.clone(),
            _ => row.entries.clone(),
        },
        answer: q.map(|q| Answer {
            question: q.key.clone(),
            yes,
        }),
    }
}

fn import_picks(fx: &Fx, plan: &Plan, picks: &[Pick]) -> Result<Applied, ImportError> {
    let reserved = Reserved::new([]);
    apply_with(
        &fx.root,
        Request {
            picked: &fx.old,
            digest: &plan.preview.digest,
            picks,
            packs: &plan.packs,
            accepted: &|| true,
        },
        &Context {
            index: &fx.index,
            reserved: Some(&reserved),
        },
        (STAMP, Utc::now()),
        &|| true,
        &mut Steps {
            place_pack: &mut |g, dir, target, bytes| {
                super::write_file(g, dir, target, bytes, false)
            },
            write_ini: &mut super::apply::commit_ini,
        },
    )
}

#[test]
fn no_switches_the_factory_off_selects_pg_s_crosshair_and_undo_brings_it_all_back() {
    let fx = crosshair_fx();
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    let q = igplus.question.as_ref().unwrap();
    assert_eq!(q.no_label.as_deref(), Some("No, use PG's crosshair"));
    let user_before = fx.read("User.ini").unwrap();
    let igplus_before = fx.read("InstaGibPlus.ini").unwrap();
    // The crosshair pick from the other folder is sent too: No wins.
    let applied = import_picks(
        &fx,
        &plan,
        &[
            answered(igplus, Some(false)),
            answered(row_of(&plan, CROSSHAIR_ROW), None),
        ],
    )
    .unwrap();
    assert_eq!(
        applied.lines,
        [
            "The InstaGibPlus crosshair is switched off, so the game shows PG's crosshair.",
            "Your crosshair list and pick wasn't imported, because you chose PG's crosshair.",
        ]
    );
    // Only the crosshair settings change; every other line stays as it was.
    assert_eq!(
        String::from_utf8(fx.read("User.ini").unwrap()).unwrap(),
        OWN_USER
            .replace("Crosshair=3", "Crosshair=9")
            .replace("CrosshairCount=12", "CrosshairCount=20")
            .replace(
                "CrossHairs[9]=CrossDot.CrossDot0",
                "CrossHairs[9]=ZaxXHair.LGCross12"
            )
    );
    // The factory is off; the layers are this install's.
    assert_eq!(
        String::from_utf8(fx.read("InstaGibPlus.ini").unwrap()).unwrap(),
        own_igplus().replace("bUseCrosshairFactory=True", "bUseCrosshairFactory=False")
    );
    fx.undo_latest("20261219-100000").unwrap();
    assert_eq!(fx.read("User.ini").unwrap(), user_before);
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), igplus_before);
}

const NO_PG_PACK: &str = "Your crosshair stays as it is because PG's crosshair isn't in this install; click Update to put PG's files back, then import again.";
const NO_PG_LIST: &str = "Your crosshair stays as it is because the launcher doesn't have PG's settings list yet; click Check for updates, then import again.";

/// With PG's crosshair not possible here (`unavailable`), declining the
/// question keeps both crosshair settings of this install byte for byte,
/// even with the other folder's own crosshair pick sent too, and says why
/// in `sentence`; No can't be sent, and Yes still imports.
fn declining_keeps_this_install_s_crosshairs(unavailable: impl Fn(&mut Fx), sentence: &str) {
    let mut fx = crosshair_fx();
    unavailable(&mut fx);
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    let user = fx.read("User.ini").unwrap();
    let own = fx.read("InstaGibPlus.ini").unwrap();
    // No isn't offered: sending it is a list that changed.
    assert_eq!(
        import_picks(&fx, &plan, &[answered(igplus, Some(false))]).unwrap_err(),
        ImportError::Changed
    );
    // Declined, with the crosshair pick and another setting sent too.
    let mut picks = vec![
        answered(igplus, None),
        answered(row_of(&plan, CROSSHAIR_ROW), None),
    ];
    picks.extend(
        plan.preview
            .rows()
            .filter(|r| r.id.starts_with("UnrealTournament.ini"))
            .map(|r| answered(r, None)),
    );
    assert!(picks.len() > 2);
    let applied = import_picks(&fx, &plan, &picks).unwrap();
    assert_eq!(applied.lines, [sentence]);
    assert_eq!(fx.read("User.ini").unwrap(), user);
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), own);

    // Yes still imports the crosshair.
    let mut fx = crosshair_fx();
    unavailable(&mut fx);
    let plan = fx.plan();
    import_picks(
        &fx,
        &plan,
        &[answered(row_of(&plan, IGPLUS_ROW), Some(true))],
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(fx.read("InstaGibPlus.ini").unwrap()).unwrap(),
        own_igplus().replace(
            &format!("CrosshairLayers[1]={OFF_LAYER}"),
            &format!("CrosshairLayers[1]={SHAPE_LAYER}")
        )
    );
}

#[test]
fn without_pg_s_crosshair_pack_declining_keeps_this_install_s_crosshairs() {
    declining_keeps_this_install_s_crosshairs(
        |fx| fs::remove_file(fx.game().join("Textures/ZaxXHair.utx")).unwrap(),
        NO_PG_PACK,
    );
}

#[test]
fn without_pg_s_crosshair_settings_declining_keeps_this_install_s_crosshairs() {
    declining_keeps_this_install_s_crosshairs(
        |fx| fx.index.known.retain(|k| k.key != "Crosshair"),
        NO_PG_LIST,
    );
}

#[test]
fn yes_imports_the_crosshair_without_the_missing_layer() {
    let fx = crosshair_fx();
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    let applied = import_picks(
        &fx,
        &plan,
        &[
            answered(igplus, Some(true)),
            answered(row_of(&plan, CROSSHAIR_ROW), None),
        ],
    )
    .unwrap();
    assert_eq!(
        applied.lines,
        ["IG+ crosshair layer 0 is left out: its file Gone is in neither this install nor the folder you picked."]
    );
    assert_eq!(
        String::from_utf8(fx.read("InstaGibPlus.ini").unwrap()).unwrap(),
        own_igplus().replace(
            &format!("CrosshairLayers[1]={OFF_LAYER}"),
            &format!("CrosshairLayers[1]={SHAPE_LAYER}")
        )
    );
    assert_eq!(
        String::from_utf8(fx.read("User.ini").unwrap()).unwrap(),
        OWN_USER
            .replace("Crosshair=3", "Crosshair=1")
            .replace("CrosshairCount=12", "CrosshairCount=15")
    );
}

#[test]
fn an_unanswered_question_changes_nothing_of_either_crosshair() {
    let fx = crosshair_fx();
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    let before = fx.system_bytes();
    // Alone: nothing is written.
    assert_eq!(
        import_picks(&fx, &plan, &[answered(igplus, None)]).unwrap_err(),
        ImportError::Unanswered
    );
    assert_eq!(fx.system_bytes(), before);
    assert!(!fx.game().join(super::SNAPSHOTS).exists());
    // With the crosshair list and pick: that stays this install's too, and
    // with nothing else nothing is written.
    assert_eq!(
        import_picks(
            &fx,
            &plan,
            &[
                answered(igplus, None),
                answered(row_of(&plan, CROSSHAIR_ROW), None),
            ],
        )
        .unwrap_err(),
        ImportError::Unanswered
    );
    assert_eq!(fx.system_bytes(), before);
}

/// [`crosshair_fx`] whose other folder also has its own F key.
fn crosshair_fx_with_bind() -> Fx {
    let fx = crosshair_fx();
    fs::write(
        fx.old.join("System/User.ini"),
        "[Engine.Input]\r\nF=Jump\r\n\r\n[Engine.HUD]\r\nCrosshair=1\r\n\r\n\
         [Botpack.ChallengeHUD]\r\nCrosshairCount=15\r\n",
    )
    .unwrap();
    fx
}

const BIND_ROW: &str = "User.ini|Engine.Input|F";

/// [`crosshair_fx`] whose other folder has its own F key and a crosshair
/// list naming a pack of its own.
fn crosshair_fx_with_own_pack() -> Fx {
    let fx = crosshair_fx();
    fs::write(fx.old.join("Textures/MyXhair.utx"), texture_pack(&["Ring"])).unwrap();
    fs::write(
        fx.old.join("System/User.ini"),
        "[Engine.Input]\r\nF=Jump\r\n\r\n[Engine.HUD]\r\nCrosshair=1\r\n\r\n\
         [Botpack.ChallengeHUD]\r\nCrosshairCount=15\r\nCrossHairs[3]=MyXhair.Ring\r\n",
    )
    .unwrap();
    fx
}

#[test]
fn the_crosshair_list_without_its_question_row_is_not_imported_nor_its_pack() {
    let fx = crosshair_fx_with_own_pack();
    let plan = fx.plan();
    let crosshairs = row_of(&plan, CROSSHAIR_ROW);
    assert!(
        crosshairs.packs.iter().any(|p| p.name == "MyXhair.utx"),
        "{:?}",
        crosshairs.packs
    );
    let own_pack = fx.game().join("Textures/MyXhair.utx");
    let before = fx.system_bytes();
    // The InstaGibPlus crosshair row isn't sent: its question counts as not
    // answered, so the crosshair list and pick stays this install's.
    assert_eq!(
        import_picks(&fx, &plan, &[answered(crosshairs, None)]).unwrap_err(),
        ImportError::Unanswered
    );
    assert_eq!(fx.system_bytes(), before);
    assert!(!own_pack.exists());
    // With another row, only that row comes over.
    let picks = [
        answered(crosshairs, None),
        answered(row_of(&plan, BIND_ROW), None),
    ];
    let view = super::apply::choose(&plan.preview, &picks).unwrap().view();
    let ids: Vec<&str> = view.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, [BIND_ROW]);
    let igplus = fx.read("InstaGibPlus.ini").unwrap();
    let applied = import_picks(&fx, &plan, &picks).unwrap();
    assert_eq!(
        applied.lines,
        ["Your crosshair list and pick wasn't imported either, because it goes with the crosshair question."]
    );
    assert_eq!(
        String::from_utf8(fx.read("User.ini").unwrap()).unwrap(),
        OWN_USER.replace("F=Feign", "F=Jump")
    );
    assert_eq!(fx.read("InstaGibPlus.ini").unwrap(), igplus);
    assert!(!own_pack.exists());
}

#[test]
fn the_count_the_rows_and_the_import_follow_one_choice_for_each_answer() {
    for (yes, bind) in [
        (Some(true), false),
        (Some(true), true),
        (Some(false), false),
        (Some(false), true),
        (None, false),
        (None, true),
    ] {
        let fx = if bind {
            crosshair_fx_with_bind()
        } else {
            crosshair_fx()
        };
        let plan = fx.plan();
        let igplus = row_of(&plan, IGPLUS_ROW);
        let crosshairs = row_of(&plan, CROSSHAIR_ROW);
        let q = igplus.question.as_ref().unwrap();
        assert_eq!(q.with, [CROSSHAIR_ROW]);
        let mut picks = vec![answered(igplus, yes), answered(crosshairs, None)];
        if bind {
            picks.push(answered(row_of(&plan, BIND_ROW), None));
        }
        let choice = super::apply::choose(&plan.preview, &picks).unwrap();
        let view = choice.view();
        let ids: Vec<&str> = view.rows.iter().map(|r| r.id.as_str()).collect();
        let mut expected: Vec<&str> = match yes {
            Some(true) => vec![IGPLUS_ROW, CROSSHAIR_ROW],
            Some(false) => vec![IGPLUS_ROW],
            None => vec![],
        };
        if bind {
            expected.push(BIND_ROW);
        }
        assert_eq!(ids, expected, "{yes:?} {bind}");
        let settings = match yes {
            Some(true) => igplus.entries.len() + crosshairs.entries.len(),
            Some(false) => q.no.len(),
            None => 0,
        } + usize::from(bind);
        assert_eq!(view.settings, settings, "{yes:?} {bind}");
        // No copies none of the row's packs.
        if yes == Some(false) {
            assert!(view.rows[0].packs.is_empty());
            assert_eq!(view.rows[0].entries, q.no);
        }
        let user = fx.read("User.ini").unwrap();
        let applied = import_picks(&fx, &plan, &picks);
        if settings == 0 {
            assert_eq!(applied.unwrap_err(), ImportError::Unanswered);
            continue;
        }
        let applied = applied.unwrap();
        assert_eq!(applied.record.settings, settings, "{yes:?} {bind}");
        let now = String::from_utf8(fx.read("User.ini").unwrap()).unwrap();
        // The other folder's crosshair pick comes over only with Yes.
        assert_eq!(now.contains("Crosshair=1\r\n"), yes == Some(true));
        assert_eq!(now.contains("F=Jump"), bind);
        if yes.is_none() {
            assert!(applied.lines.contains(
                &"Your crosshair list and pick wasn't imported either, because it goes with the crosshair question.".to_string()
            ));
            assert_eq!(
                now,
                String::from_utf8(user)
                    .unwrap()
                    .replace("F=Feign", "F=Jump")
            );
        }
    }
}

#[test]
fn a_question_whose_choices_changed_since_it_was_shown_is_refused() {
    // PG's crosshair pack is missing while the list is made: the question
    // has only Yes. It is back before Import: the same text now has a No.
    let fx = crosshair_fx();
    let pg = fx.game().join("Textures/ZaxXHair.utx");
    let bytes = fs::read(&pg).unwrap();
    fs::remove_file(&pg).unwrap();
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    assert_eq!(igplus.question.as_ref().unwrap().no_label, None);
    fs::write(&pg, bytes).unwrap();
    let now = fx.plan();
    let asked = row_of(&now, IGPLUS_ROW).question.as_ref().unwrap();
    assert_eq!(asked.text, igplus.question.as_ref().unwrap().text);
    assert!(asked.no_label.is_some());
    let before = fx.system_bytes();
    let picks = [
        answered(igplus, None),
        answered(row_of(&plan, CROSSHAIR_ROW), None),
    ];
    assert_eq!(
        import_picks(&fx, &plan, &picks).unwrap_err(),
        ImportError::Changed
    );
    assert_eq!(fx.system_bytes(), before);
}

#[test]
fn an_answer_counts_only_for_the_question_it_was_given_to() {
    let fx = crosshair_fx();
    let plan = fx.plan();
    let igplus = row_of(&plan, IGPLUS_ROW);
    let before = fx.system_bytes();
    // Another question's text.
    let mut other = answered(igplus, Some(true));
    other.answer.as_mut().unwrap().question = "Import the crosshair anyway?".into();
    assert_eq!(
        import_picks(&fx, &plan, &[other]).unwrap_err(),
        ImportError::Changed
    );
    // The missing picture showed up in the other folder since: the list has
    // no question any more.
    fs::write(fx.old.join("Textures/Gone.utx"), texture_pack(&["Ring"])).unwrap();
    assert_eq!(
        import_picks(&fx, &plan, &[answered(igplus, Some(false))]).unwrap_err(),
        ImportError::Changed
    );
    assert_eq!(row_of(&fx.plan(), IGPLUS_ROW).question, None);
    assert_eq!(fx.system_bytes(), before);
}

/// Every reader of the import's own files in the game folder stops at a
/// file that is a link, before reading what it points to: this install's
/// settings file (the plan), the latest import's pointer, an import's
/// record and the copy Undo puts back. A readable outside file would be
/// taken for the install's own; an unreadable one would fail another way.
#[cfg(unix)]
#[test]
fn the_imports_readers_of_game_files_refuse_a_link_before_reading_it() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture();
    fx.import(&fx.plan()).unwrap();
    let shown = latest(&fx.root).unwrap();
    let snapshot = fx.game().join(SNAPSHOTS).join(&shown.folder);
    let outside = fx.elsewhere("Outside");
    let relink = |at: &Path, mode: u32, as_name: &str| {
        let to = outside.join(as_name);
        fs::rename(at, &to).unwrap();
        fs::set_permissions(&to, fs::Permissions::from_mode(mode)).unwrap();
        link(&to, at);
        to
    };

    // The copy Undo puts back, unreadable outside.
    let copy = relink(&snapshot.join("User.ini"), 0o000, "copy-User.ini");
    let undone = fx.undo_latest("20261218-150000");
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o644)).unwrap();
    let err = undone.unwrap_err();
    assert!(
        matches!(&err, ImportError::Io(m) if m.contains("User.ini in the game's")
            && m.contains("is a link to a file somewhere else")),
        "{err:?}"
    );

    // This install's settings file, unreadable outside.
    let user = relink(&fx.system().join("User.ini"), 0o000, "User.ini");
    let target = Target::load(&fx.game());
    fs::set_permissions(&user, fs::Permissions::from_mode(0o644)).unwrap();
    let err = target.unwrap_err();
    assert!(
        err.contains("User.ini in the game's System folder is a link to a file somewhere else."),
        "{err}"
    );

    // The import's record and the latest pointer, readable outside: not
    // taken for this install's.
    relink(&snapshot.join(super::RECORD_FILE), 0o644, "import.json");
    assert!(Record::load(&snapshot).is_err(), "the record is not read");
    relink(
        &fx.game().join(SNAPSHOTS).join(super::latest::LATEST_FILE),
        0o644,
        "latest.json",
    );
    assert_eq!(
        super::latest::folder(&fx.game()),
        None,
        "the pointer is not read"
    );
}
