use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;

use super::*;
use crate::ut99::boundary::testing::guarded;
use crate::ut99::switch::game_dir;

const UT: &[u8] = b"[URL]\r\nName=Player\r\n";
const USER: &[u8] = b"[Engine.HUD]\r\nHudMode=0\r\n";

/// An install at `<dir>/root` on `v469f-rc7` (64-bit) with `UnrealTournament.ini`
/// and `User.ini`, no `InstaGibPlus.ini`.
fn install(dir: &Path) -> PathBuf {
    let root = dir.join("root");
    let game = game_dir(&root);
    fs::create_dir_all(game.join("System")).unwrap();
    fs::write(game.join("System/UnrealTournament.ini"), UT).unwrap();
    fs::write(game.join("System/User.ini"), USER).unwrap();
    record("v469f-rc7").save(&game).unwrap();
    root
}

fn record(tag: &str) -> BuildRecord {
    BuildRecord {
        tag: tag.into(),
        arch: Arch::WindowsAmd64,
        sha256: Sha256Digest::from_bytes([1; 32]),
        files: Default::default(),
        hashes: Default::default(),
        options: None,
        preset: None,
        clean_install: false,
        settings_from: None,
        placed: Default::default(),
    }
}

fn at(minutes: i64) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-20T10:00:00Z").unwrap().with_timezone(&Utc)
        + Duration::minutes(minutes)
}

fn room(_: &Path) -> Option<u64> {
    None
}

/// A backup of `root` at minute `minutes`, named after it.
fn take(root: &Path, minutes: i64) -> Taken {
    let stamp = format!("20261220-{:06}", minutes);
    let plan = Plan {
        now: at(minutes),
        stamp: &stamp,
        free: &room,
    };
    guarded(root, |g| capture(g, Reason::Manual, &plan, &[])).unwrap()
}

fn read(root: &Path, name: &str) -> Option<Vec<u8>> {
    fs::read(game_dir(root).join("System").join(name)).ok()
}

/// Every file under `dir`, with its bytes.
fn files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files_under(&path));
        } else {
            out.push((path.clone(), fs::read(&path).unwrap()));
        }
    }
    out.sort();
    out
}

#[test]
fn a_backup_holds_every_file_and_which_were_missing() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let taken = take(&root, 0);
    let listed = list(&root).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, taken.id);
    assert_eq!(listed[0].files(), ["UnrealTournament.ini", "User.ini"]);
    assert!(!listed[0].meta.files[2].present);
    assert!(listed[0].restorable(&record("v469f-rc7")));
    assert!(!listed[0].restorable(&record("v469e")));
    // It lives beside the game, not in it.
    assert!(backups_dir(&root).join(&taken.id).join("backup.json").is_file());
    assert!(!game_dir(&root).join(BACKUPS).exists());
}

#[test]
fn restore_puts_back_what_it_held_and_removes_what_it_didnt_have() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = take(&root, 0);
    fs::write(game_dir(&root).join("System/User.ini"), b"changed").unwrap();
    fs::write(game_dir(&root).join("System/InstaGibPlus.ini"), b"made").unwrap();
    let plan = Plan {
        now: at(1),
        stamp: "20261220-000001",
        free: &room,
    };
    let done = guarded(&root, |g| restore(g, &first.id, Some(&plan))).unwrap();
    assert_eq!(done.restored, ["User.ini"]);
    assert_eq!(done.removed, ["InstaGibPlus.ini"]);
    assert_eq!(read(&root, "User.ini").unwrap(), USER);
    assert_eq!(read(&root, "InstaGibPlus.ini"), None);
    // The files as they were are a new backup, of reason restore.
    let listed = list(&root).unwrap();
    assert_eq!(listed[0].id, done.backup.unwrap());
    assert_eq!(
        listed[0].meta.reason,
        Reason::Restore {
            from: first_at(&root, &first.id)
        }
    );
    assert_eq!(listed[0].files(), ["UnrealTournament.ini", "User.ini", "InstaGibPlus.ini"]);
}

fn first_at(root: &Path, id: &str) -> DateTime<Utc> {
    list(root).unwrap().into_iter().find(|b| b.id == id).unwrap().meta.at
}

#[test]
fn a_file_saved_while_restore_runs_stops_it_there_and_restore_runs_again() {
    for backup in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let first = take(&root, 0);
        fs::write(game_dir(&root).join("System/UnrealTournament.ini"), b"ut changed").unwrap();
        fs::write(game_dir(&root).join("System/User.ini"), b"user changed").unwrap();
        let plan = Plan {
            now: at(1),
            stamp: "20261220-000001",
            free: &room,
        };
        let user = game_dir(&root).join("System/User.ini");
        let err = guarded(&root, |g| {
            restore_with(g, &first.id, backup.then_some(&plan), &mut |step| {
                if step == "put back User.ini" {
                    fs::write(&user, b"saved meanwhile")?;
                }
                Ok(())
            })
        })
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "User.ini changed while the launcher was putting your settings back, so it was left as it is. UnrealTournament.ini is back as it was. Click Restore again."
        );
        let BackupError::PartWay {
            backup: taken,
            restored,
            left,
            ..
        } = &err
        else {
            panic!("{err:?}")
        };
        assert_eq!(taken.is_some(), backup);
        assert_eq!(restored, &["UnrealTournament.ini"]);
        assert_eq!(left, &["User.ini"]);
        assert_eq!(fs::read(&user).unwrap(), b"saved meanwhile");
        assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), UT);
        // Clicked again it finishes.
        let plan = Plan {
            now: at(2),
            stamp: "20261220-000002",
            free: &room,
        };
        guarded(&root, |g| restore(g, &first.id, backup.then_some(&plan))).unwrap();
        assert_eq!(read(&root, "User.ini").unwrap(), USER);
    }
}

#[test]
fn a_stop_before_any_step_leaves_valid_files_whole_backups_and_restore_finishes() {
    for stop_at in 1..=8 {
        for crash in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = install(dir.path());
            let first = take(&root, 0);
            let source = files_under(&backups_dir(&root).join(&first.id));
            fs::write(game_dir(&root).join("System/User.ini"), b"new user").unwrap();
            fs::write(game_dir(&root).join("System/InstaGibPlus.ini"), b"new igp").unwrap();
            let plan = Plan {
                now: at(1),
                stamp: "20261220-000001",
                free: &room,
            };
            let mut n = 0;
            let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                guarded(&root, |g| {
                    restore_with(g, &first.id, Some(&plan), &mut |_| {
                        n += 1;
                        if n == stop_at {
                            if crash {
                                panic!("stopped");
                            }
                            return Err(io::Error::other("stopped"));
                        }
                        Ok(())
                    })
                })
            }));
            let context = format!("stop {stop_at} crash {crash}");
            // Each file is the old or the new bytes.
            let user = read(&root, "User.ini").unwrap();
            assert!(user == USER || user == b"new user", "{context}");
            let igp = read(&root, "InstaGibPlus.ini");
            assert!(igp.is_none() || igp.as_deref() == Some(b"new igp"), "{context}");
            // The backup restored is whole; any other listed one verifies.
            assert_eq!(
                files_under(&backups_dir(&root).join(&first.id)),
                source,
                "{context}"
            );
            assert!(list(&root).unwrap().iter().any(|b| b.id == first.id), "{context}");
            let _ = stopped;
            // Restore again finishes.
            let plan = Plan {
                now: at(2),
                stamp: "20261220-000002",
                free: &room,
            };
            guarded(&root, |g| restore(g, &first.id, Some(&plan))).unwrap();
            assert_eq!(read(&root, "User.ini").unwrap(), USER, "{context}");
            assert_eq!(read(&root, "InstaGibPlus.ini"), None, "{context}");
        }
    }
}

#[test]
fn only_the_five_newest_are_kept_and_nothing_else_is_counted_or_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let base = backups_dir(&root);
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    // Not backups: a foreign folder, one with an extra file, one whose copy
    // doesn't match, and (on Unix) a link.
    fs::create_dir_all(base.join("foreign")).unwrap();
    fs::write(base.join("foreign/notes.txt"), b"mine").unwrap();
    let extra = take(&root, -10).id;
    fs::write(base.join(&extra).join("extra.txt"), b"x").unwrap();
    let wrong = take(&root, -20).id;
    fs::write(base.join(&wrong).join("System/User.ini"), b"edited").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(base.join(&ids[0]), base.join("linked")).unwrap();
    let others = [
        files_under(&base.join("foreign")),
        files_under(&base.join(&extra)),
        files_under(&base.join(&wrong)),
    ];
    assert_eq!(list(&root).unwrap().len(), 5);
    let sixth = take(&root, 5);
    assert_eq!(sixth.pruned, [ids[0].clone()]);
    assert!(sixth.notes.is_empty());
    let left: Vec<String> = list(&root).unwrap().into_iter().map(|b| b.id).collect();
    assert_eq!(left.len(), 5);
    assert!(!left.contains(&ids[0]));
    assert!(!base.join(&ids[0]).exists());
    assert_eq!(files_under(&base.join("foreign")), others[0]);
    assert_eq!(files_under(&base.join(&extra)), others[1]);
    assert_eq!(files_under(&base.join(&wrong)), others[2]);
    #[cfg(unix)]
    assert!(fs::symlink_metadata(base.join("linked")).unwrap().file_type().is_symlink());
}

#[cfg(unix)]
#[test]
fn a_deletion_that_fails_is_a_note_and_the_backup_is_still_taken() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    let locked = backups_dir(&root).join(&ids[0]).join("System");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    let sixth = take(&root, 5);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(sixth.pruned.is_empty());
    assert_eq!(sixth.notes.len(), 1, "{:?}", sixth.notes);
    assert!(sixth.notes[0].starts_with(&format!("An old backup ({}) couldn't be deleted:", ids[0])));
    assert!(sixth.notes[0].ends_with("The launcher tries again after the next backup."));
    assert!(list(&root).unwrap().iter().any(|b| b.id == sixth.id));
}

#[test]
fn too_little_disk_space_refuses_before_anything_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let before = files_under(&root);
    let tight = |_: &Path| Some(512 * 1024);
    let plan = Plan {
        now: at(0),
        stamp: "20261220-000000",
        free: &tight,
    };
    let err = guarded(&root, |g| capture(g, Reason::Manual, &plan, &[])).unwrap_err();
    assert_eq!(
        err.to_string(),
        "There isn't enough free disk space for a settings backup (1.1 MB needed, 512 KB free), so nothing was changed."
    );
    assert_eq!(files_under(&root), before);
    assert!(!backups_dir(&root).exists());
}

#[test]
fn a_backup_of_another_build_is_listed_but_not_put_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let first = take(&root, 0);
    record("v469e").save(&game_dir(&root)).unwrap();
    let err = guarded(&root, |g| restore(g, &first.id, None)).unwrap_err();
    assert_eq!(
        err.to_string(),
        "This backup was made on v469f-rc7 (64-bit). It can't be put back on this build."
    );
    assert_eq!(list(&root).unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn a_backups_folder_that_is_a_link_is_refused_and_not_read_through() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, backups_dir(&root)).unwrap();
    assert!(list(&root).is_err());
    let plan = Plan {
        now: at(0),
        stamp: "20261220-000000",
        free: &room,
    };
    assert!(guarded(&root, |g| capture(g, Reason::Manual, &plan, &[])).is_err());
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn old_import_snapshots_and_dated_copies_are_never_read_or_touched() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let game = game_dir(&root);
    fs::create_dir_all(game.join("LauncherImport/20261201-100000")).unwrap();
    fs::write(game.join("LauncherImport/20261201-100000/import.json"), b"{}").unwrap();
    fs::write(game.join("LauncherImport/latest.json"), b"{}").unwrap();
    fs::write(game.join("System/User.backup-20261201-100000.ini"), b"old").unwrap();
    let old = [
        files_under(&game.join("LauncherImport")),
        vec![(
            game.join("System/User.backup-20261201-100000.ini"),
            b"old".to_vec(),
        )],
    ];
    let first = take(&root, 0);
    fs::write(game.join("System/User.ini"), b"changed").unwrap();
    guarded(&root, |g| restore(g, &first.id, None)).unwrap();
    assert_eq!(files_under(&game.join("LauncherImport")), old[0]);
    assert_eq!(
        fs::read(game.join("System/User.backup-20261201-100000.ini")).unwrap(),
        old[1][0].1
    );
    assert_eq!(list(&root).unwrap().len(), 1);
}

#[test]
fn restoring_the_oldest_of_five_leaves_five_even_when_it_stops_part_way() {
    for stop in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = install(dir.path());
        let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
        fs::write(game_dir(&root).join("System/UnrealTournament.ini"), b"ut now").unwrap();
        fs::write(game_dir(&root).join("System/User.ini"), b"user now").unwrap();
        let plan = Plan {
            now: at(10),
            stamp: "20261220-000010",
            free: &room,
        };
        let user = game_dir(&root).join("System/User.ini");
        let done = guarded(&root, |g| {
            restore_with(g, &ids[0], Some(&plan), &mut |step| {
                if stop && step == "put back User.ini" {
                    fs::write(&user, b"saved meanwhile")?;
                }
                Ok(())
            })
        });
        let listed: Vec<String> = list(&root).unwrap().into_iter().map(|b| b.id).collect();
        assert_eq!(listed.len(), 5, "{stop}");
        assert!(!listed.contains(&ids[0]), "{stop}");
        assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), UT, "{stop}");
        let newest = listed[0].clone();
        match done {
            Ok(done) => {
                assert!(!stop);
                assert_eq!(done.backup.as_deref(), Some(newest.as_str()));
                assert_eq!(done.pruned, [ids[0].clone()]);
                assert_eq!(read(&root, "User.ini").unwrap(), USER);
            }
            Err(BackupError::PartWay { restored, pruned, .. }) => {
                assert!(stop);
                assert_eq!(restored, ["UnrealTournament.ini"]);
                assert_eq!(pruned, [ids[0].clone()]);
                // The newest backup brings the earlier state back.
                let plan = Plan {
                    now: at(11),
                    stamp: "20261220-000011",
                    free: &room,
                };
                guarded(&root, |g| restore(g, &newest, Some(&plan))).unwrap();
                assert_eq!(read(&root, "UnrealTournament.ini").unwrap(), b"ut now");
                assert_eq!(read(&root, "User.ini").unwrap(), b"user now");
                assert_eq!(list(&root).unwrap().len(), 5);
            }
            Err(e) => panic!("{e:?}"),
        }
    }
}

#[test]
fn a_restore_refused_before_its_backup_is_complete_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = install(dir.path());
    let ids: Vec<String> = (0..5).map(|m| take(&root, m).id).collect();
    let tight = |_: &Path| Some(1);
    let plan = Plan {
        now: at(10),
        stamp: "20261220-000010",
        free: &tight,
    };
    let err = guarded(&root, |g| restore(g, &ids[0], Some(&plan))).unwrap_err();
    assert!(matches!(err, BackupError::Space { .. }), "{err:?}");
    let listed: Vec<String> = list(&root).unwrap().into_iter().map(|b| b.id).collect();
    assert_eq!(listed.len(), 5);
    assert!(listed.contains(&ids[0]));
}
