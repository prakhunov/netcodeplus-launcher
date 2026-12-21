//! The fill owed to the settings files carried into another build.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ncp_host::ut99::backup::{self, Build, Keys, NewSettings, Plan, Reason};
use ncp_host::ut99::boundary::{Door, Ownership};
use ncp_host::ut99::check::{Index, Known};
use ncp_host::ut99::preset::SettingsFile;
use ncp_host::ut99::record::BuildRecord;
use ncp_host::ut99::state::{FillStep, STATE_FILE};
use ncp_host::ut99::switch::{game_dir, journal_path, old_dir, staging_dir};
use ncp_manifest::ut99::Arch;

use super::super::boundary_tests::{installed, record, Slot};
use super::super::state;
use super::{owe, settle_held, take_notice, FillNotAdded, List, Ut99Filled};

fn index(settings: &[(&str, &str)]) -> Index {
    Index {
        known: settings
            .iter()
            .map(|(key, value)| Known {
                file: SettingsFile::User,
                section: "Mine".into(),
                key: (*key).into(),
                value: (*value).into(),
            })
            .collect(),
        ..Index::default()
    }
}

/// PG's list for the build left: `OldGone`, which the player's file
/// deliberately lacks.
fn older() -> Index {
    index(&[("OldGone", "1")])
}

/// PG's list for the build switched to: `OldGone` too, `User.ini` (new in
/// it, but the player's file has it with another value) and `NewKey`.
fn newer() -> Index {
    index(&[("OldGone", "1"), ("User.ini", "9"), ("NewKey", "7")])
}

/// The player's `User.ini` before (as [`installed`] writes it) and after the
/// fill.
const BEFORE: &[u8] = b"[Mine]\r\nUser.ini=1\r\n";
const AFTER: &[u8] = b"[Mine]\r\nUser.ini=1\r\nNewKey=7\r\n";

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
    state: PathBuf,
}

/// An install of `v469f-rc7` (64-bit) whose list's names were recorded,
/// with automatic backups off and no backup.
fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = installed(dir.path());
    let state_file = dir.path().join(STATE_FILE);
    let r = root.clone();
    state::update(&state_file, |s| {
        s.install_path = Some(r);
        s.installed_build = Some(ncp_host::InstalledBuild {
            tag: "v469f-rc7".into(),
            arch: Arch::WindowsAmd64,
            sha256: ncp_manifest::Sha256Digest::from_bytes([1; 32]),
        });
        s.backups_kept = 0;
    })
    .unwrap();
    state::remember_keys(&state_file, "v469f-rc7", &older());
    Fx {
        _dir: dir,
        root,
        state: state_file,
    }
}

impl Fx {
    fn user(&self) -> Vec<u8> {
        fs::read(game_dir(&self.root).join("System/User.ini")).unwrap()
    }

    /// Owe the fill of a switch by `step` to `to`, from the tree in use.
    fn owe(&self, step: FillStep, to: &Build) {
        let from = ncp_host::ut99::owner::installed(&self.root).unwrap();
        owe(&self.state, &self.root, step, Some(&from), to.clone());
    }

    /// The switch to `to` done: its record is the one in use.
    fn switched(&self, to: &Build) {
        let mut r = record();
        r.tag = to.tag.clone();
        r.arch = to.arch;
        r.save(&game_dir(&self.root)).unwrap();
        let installed = ncp_host::InstalledBuild {
            tag: to.tag.clone(),
            arch: to.arch,
            sha256: ncp_manifest::Sha256Digest::from_bytes([1; 32]),
        };
        state::update(&self.state, |s| s.installed_build = Some(installed)).unwrap();
    }

    fn owed(&self) -> bool {
        state::read(&self.state).unwrap().owed_fill.is_some()
    }

    /// Settle as the tab's status does, with `list` for the build `tag`.
    fn settle(&self, list: fn() -> List, running: bool) {
        settle_held(&self.state, |_| list(), |_| running);
    }
}

fn rc8() -> Build {
    Build {
        tag: "v469f-rc8".into(),
        arch: Arch::WindowsAmd64,
    }
}

fn held() -> List {
    List::Held(Arc::new(newer()))
}

#[test]
fn an_update_adds_pg_s_value_only_for_settings_new_in_the_build_switched_to() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let rc8_x86 = Build {
        tag: "v469f-rc8".into(),
        arch: Arch::WindowsX86,
    };
    for (step, to) in [
        (FillStep::Update, rc8()),
        (FillStep::Update, rc8_x86.clone()),
        (FillStep::RestorePrevious, rc8_x86),
    ] {
        let fx = fixture();
        let _ = take_notice(Some(&game_dir(&fx.root)));
        fx.owe(step, &to);
        fx.switched(&to);
        fx.settle(held, false);
        let context = format!("{step:?} to {to:?}");
        // `NewKey` added; `OldGone` stays absent; `User.ini` keeps the
        // player's value.
        assert_eq!(fx.user(), AFTER, "{context}");
        assert!(!fx.owed(), "{context}");
        assert_eq!(
            take_notice(Some(&game_dir(&fx.root))),
            Some(Ut99Filled {
                step,
                added: vec!["NewKey".into()],
                not_added: None,
            }),
            "{context}"
        );
        // No backup was needed, and none was made.
        assert!(!backup::backups_dir(&fx.root).exists(), "{context}");
        // Once more: nothing owed, nothing added.
        fx.settle(held, false);
        assert_eq!(fx.user(), AFTER, "{context}");
        assert_eq!(take_notice(Some(&game_dir(&fx.root))), None, "{context}");
    }
}

#[test]
fn a_fill_owed_when_the_launcher_stopped_after_the_switch_is_added_once_at_the_next_status() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let _ = take_notice(Some(&game_dir(&fx.root)));
    fx.owe(FillStep::Update, &rc8());
    fx.switched(&rc8());
    // Stopped here. The list isn't read yet this session: still owed.
    fx.settle(|| List::Unknown, false);
    assert!(fx.owed());
    assert_eq!(fx.user(), BEFORE);
    // The game runs: still owed, nothing written.
    fx.settle(held, true);
    assert!(fx.owed());
    assert_eq!(fx.user(), BEFORE);
    assert_eq!(take_notice(Some(&game_dir(&fx.root))), None);
    // Closed, list read: added once.
    fx.settle(held, false);
    assert_eq!(fx.user(), AFTER);
    assert!(!fx.owed());
    assert!(take_notice(Some(&game_dir(&fx.root))).is_some());
}

#[test]
fn nothing_is_added_without_a_record_of_the_build_left_or_a_list_of_the_build_in_use() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // No names recorded for the build left.
    let fx = fixture();
    let _ = take_notice(Some(&game_dir(&fx.root)));
    fs::remove_file(
        fx.state
            .with_file_name(ncp_host::ut99::state::KEY_SETS_FILE),
    )
    .unwrap();
    fx.owe(FillStep::Update, &rc8());
    fx.switched(&rc8());
    fx.settle(held, false);
    assert_eq!(fx.user(), BEFORE);
    assert!(!fx.owed());
    assert_eq!(
        take_notice(Some(&game_dir(&fx.root))).and_then(|n| n.not_added),
        Some(FillNotAdded::NoRecord)
    );
    // PG publishes no list for the build in use.
    let fx = fixture();
    fx.owe(FillStep::Update, &rc8());
    fx.switched(&rc8());
    fx.settle(|| List::Unpublished, false);
    assert_eq!(fx.user(), BEFORE);
    assert!(!fx.owed());
    assert_eq!(
        take_notice(Some(&game_dir(&fx.root))).and_then(|n| n.not_added),
        Some(FillNotAdded::Unpublished)
    );
}

#[test]
fn a_switch_that_went_back_owes_nothing_and_writes_nothing() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let _ = take_notice(Some(&game_dir(&fx.root)));
    fx.owe(FillStep::Update, &rc8());
    // The switch was refused or rolled back: rc7 is still in use.
    fx.settle(held, false);
    assert_eq!(fx.user(), BEFORE);
    assert!(!fx.owed());
    assert_eq!(take_notice(Some(&game_dir(&fx.root))), None);
}

#[test]
fn a_clean_reinstall_owes_nothing_and_a_rebuild_of_the_same_build_keeps_what_is_owed() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    fx.owe(FillStep::Update, &rc8());
    // A rebuild of the build in use (Repair) leaves it.
    let same = Build::of(&record());
    fx.owe(FillStep::Update, &same);
    assert!(fx.owed());
    // A clean reinstall carries nothing: nothing is owed.
    owe(&fx.state, &fx.root, FillStep::Update, None, rc8());
    assert!(!fx.owed());
    fx.switched(&rc8());
    fx.settle(held, false);
    assert_eq!(fx.user(), BEFORE);
    // A Repair of the same build owes nothing either.
    let fx = fixture();
    fx.owe(FillStep::Update, &same);
    assert!(!fx.owed());
}

#[cfg(unix)]
#[test]
fn a_fill_that_can_t_be_written_stays_owed_and_the_update_stands() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let _ = take_notice(Some(&game_dir(&fx.root)));
    fx.owe(FillStep::Update, &rc8());
    fx.switched(&rc8());
    let user = game_dir(&fx.root).join("System/User.ini");
    let aside = fx.root.with_file_name("User.ini");
    fs::rename(&user, &aside).unwrap();
    std::os::unix::fs::symlink(&aside, &user).unwrap();
    fx.settle(held, false);
    assert!(fx.owed());
    assert_eq!(
        take_notice(Some(&game_dir(&fx.root))).and_then(|n| n.not_added),
        Some(FillNotAdded::NotWritten)
    );
    assert_eq!(
        fs::read(&aside).unwrap(),
        BEFORE,
        "nothing written through the link"
    );
    // The update stands.
    let state = state::read(&fx.state).unwrap();
    assert_eq!(state.installed_build.unwrap().tag, "v469f-rc8");
    assert_eq!(
        BuildRecord::load(&game_dir(&fx.root)).unwrap().tag,
        "v469f-rc8"
    );
    // Put right: added at the next status.
    fs::remove_file(&user).unwrap();
    fs::rename(&aside, &user).unwrap();
    fx.settle(held, false);
    assert_eq!(fx.user(), AFTER);
    assert!(!fx.owed());
}

/// A root whose switch to `v469f-rc8` stopped part-way: `forward`, after
/// the new tree went in and before the player's `User.ini` was carried
/// (recovery finishes it); otherwise before the first rename (recovery
/// undoes it).
fn interrupted(fx: &Fx, forward: bool) {
    let left = record();
    let mut incoming = record();
    incoming.tag = "v469f-rc8".into();
    incoming.sha256 = ncp_manifest::Sha256Digest::from_bytes([2; 32]);
    let (now, other) = if forward {
        (game_dir(&fx.root), old_dir(&fx.root))
    } else {
        (game_dir(&fx.root), staging_dir(&fx.root))
    };
    if forward {
        fs::rename(game_dir(&fx.root), old_dir(&fx.root)).unwrap();
        fs::create_dir_all(now.join("System")).unwrap();
        incoming.save(&now).unwrap();
        left.save(&other).unwrap();
    } else {
        fs::create_dir_all(other.join("System")).unwrap();
        incoming.save(&other).unwrap();
    }
    let name = |tree: PathBuf| tree.file_name().unwrap().to_string_lossy().into_owned();
    let journal = serde_json::json!({
        "operation": "switch",
        "incoming": name(staging_dir(&fx.root)),
        "outgoing": name(old_dir(&fx.root)),
        "moves": [{ "from": "System/User.ini", "to": "System/User.ini", "kept": false }],
    });
    fs::write(
        journal_path(&fx.root),
        serde_json::to_vec(&journal).unwrap(),
    )
    .unwrap();
}

#[test]
fn a_switch_recovered_forward_gets_the_fill_and_one_recovered_backward_owes_none() {
    // A recovery tells the content check the tree changed.
    let _serial = super::super::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for forward in [true, false] {
        let fx = fixture();
        let _ = take_notice(Some(&game_dir(&fx.root)));
        fx.owe(FillStep::Update, &rc8());
        interrupted(&fx, forward);
        fx.settle(held, false);
        assert!(!journal_path(&fx.root).exists(), "forward {forward}");
        assert!(!fx.owed(), "forward {forward}");
        let in_use = BuildRecord::load(&game_dir(&fx.root)).unwrap();
        if forward {
            assert_eq!(in_use.tag, "v469f-rc8");
            assert_eq!(fx.user(), AFTER);
            assert!(take_notice(Some(&game_dir(&fx.root))).is_some());
        } else {
            assert_eq!(in_use.tag, "v469f-rc7");
            assert_eq!(fx.user(), BEFORE);
            assert_eq!(take_notice(Some(&game_dir(&fx.root))), None);
        }
    }
}

/// Restore of the backup taken before the update, on the build updated to:
/// the old values come back, and the settings new in this build keep PG's
/// values.
#[test]
fn restoring_the_backup_from_before_an_update_keeps_pg_s_values_for_new_settings() {
    let _serial = crate::ut99::content::tests::GLOBALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fx = fixture();
    let keys = Keys::of(&older());
    let probe = |_: &Path| false;
    let door = Door::new(&fx.root, &Slot, &probe, Ownership::Installed);
    let limit = || 5;
    let none = |_: &Path| None;
    let plan = Plan {
        now: chrono::Utc::now(),
        stamp: "20261220-090000",
        limit: &limit,
        free: &none,
        keys: Some(&keys),
    };
    let taken = door
        .enter(|inside| {
            backup::capture(
                inside,
                Reason::Update {
                    tag: "v469f-rc8".into(),
                    arch: Arch::WindowsAmd64,
                },
                &plan,
                &[],
            )
        })
        .unwrap()
        .unwrap();
    fx.owe(FillStep::Update, &rc8());
    fx.switched(&rc8());
    fx.settle(held, false);
    assert_eq!(fx.user(), AFTER);
    // The player changes a value on the new build, then restores.
    fs::write(
        game_dir(&fx.root).join("System/User.ini"),
        b"[Mine]\r\nUser.ini=5\r\nNewKey=7\r\n",
    )
    .unwrap();
    let pg = newer();
    let done = door
        .enter(|inside| {
            backup::restore_onto(
                inside,
                &taken.id,
                chrono::Utc::now(),
                &limit,
                None,
                Some(&pg),
                None,
                &mut |_| Ok(()),
            )
        })
        .unwrap()
        .unwrap();
    assert_eq!(done.new_settings, NewSettings::Added(vec!["NewKey".into()]));
    assert_eq!(fx.user(), AFTER);
    assert!(fx.user().starts_with(BEFORE));
}
