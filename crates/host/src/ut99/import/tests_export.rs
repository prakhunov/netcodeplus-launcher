//! Export settings and Import from export: a zip made from one install and
//! unpacked gives the import the same list as that install's folder; the
//! zip's checks; saved passwords left out; nothing written into the game
//! folder.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Cursor, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use zip::write::SimpleFileOptions;

use super::apply::{Pick, Request};
use super::export::{self, ExportError, MARKER};
use super::plan::{self, Context, Plan, Reserved, Target};
use super::policy;
use super::read::read_folder;
use super::shim::apply;
use super::tests::{fixture, index_of, pack, Fx};
use super::unpack::{self, UnpackError, MARK, MAX_ENTRIES};

const STAMP: &str = "20261219-120000";

/// Every file under `dir` with its bytes.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        for entry in fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                stack.push(path);
            } else {
                let bytes = if meta.file_type().is_symlink() {
                    fs::read_link(&path)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                        .into_bytes()
                } else {
                    fs::read(&path).unwrap()
                };
                out.insert(path.strip_prefix(dir).unwrap().to_path_buf(), bytes);
            }
        }
    }
    out
}

/// An install whose settings use a crosshair pack and a hit sound pack of
/// its own, in its `Textures` and `Sounds`.
fn source_install() -> Fx {
    let fx = fixture();
    let game = fx.game();
    fs::write(game.join("Textures/MyXHair.utx"), pack(&["Cross"], &[])).unwrap();
    fs::write(game.join("Sounds/MySounds.uax"), pack(&[], &["Ding"])).unwrap();
    // A pack no setting names stays out of the export.
    fs::write(game.join("Textures/Unused.utx"), pack(&["Other"], &[])).unwrap();
    let crosshairs: String = (0..20)
        .map(|i| {
            if i == 0 {
                "CrossHairs[0]=MyXHair.Cross\r\n".to_string()
            } else {
                format!("CrossHairs[{i}]=Botpack.CHair{}\r\n", i + 1)
            }
        })
        .collect();
    fs::write(
        fx.system().join("User.ini"),
        format!(
            "[Engine.PlayerPawn]\r\nMouseSensitivity=2.500000\r\n\r\n[Engine.HUD]\r\nCrosshair=0\r\n\r\n\
             [Botpack.ChallengeHUD]\r\nOpacity=12\r\nCrosshairCount=20\r\n{crosshairs}"
        ),
    )
    .unwrap();
    fs::write(
        fx.system().join("InstaGibPlus.ini"),
        "[ClientSettings]\r\nsHitSound[0]=MySounds.(All).Ding\r\nbShowFPS=True\r\n",
    )
    .unwrap();
    fx
}

/// The list for importing the folder `old` into the install `target`.
fn plan_for(old: &Path, target: &Fx) -> Plan {
    let old = read_folder(old, &target.root).unwrap();
    let index = index_of(target);
    let reserved = Reserved::new([]);
    plan::build(
        &old,
        &Target::load(&target.game()).unwrap(),
        &Context {
            index: &index,
            reserved: Some(&reserved),
        },
    )
}

/// The export of `fx` into `dir/name`.
fn export_to(fx: &Fx, dir: &Path, name: &str) -> PathBuf {
    let dest = dir.join(name);
    export::export(&fx.root, &dest, "1.2.3", Utc::now()).unwrap();
    dest
}

/// The bytes of each entry of the zip at `path`, by name.
fn entries(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut zip = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    (0..zip.len())
        .map(|i| {
            let mut e = zip.by_index(i).unwrap();
            let mut bytes = Vec::new();
            io::copy(&mut e, &mut bytes).unwrap();
            (e.name().unwrap().to_string(), bytes)
        })
        .collect()
}

#[test]
fn an_export_imported_into_another_install_gives_the_list_of_the_folder() {
    let source = source_install();
    let target = fixture();
    let out = tempfile::tempdir().unwrap();
    let zip_path = export_to(&source, out.path(), "my settings.zip");

    let names: Vec<String> = entries(&zip_path).into_keys().collect();
    assert_eq!(
        names,
        [
            "Sounds/MySounds.uax",
            "System/InstaGibPlus.ini",
            "System/UnrealTournament.ini",
            "System/User.ini",
            "Textures/MyXHair.utx",
            MARKER,
        ]
    );

    let base = out.path().join("unpacked");
    let folder = unpack::unpack(&zip_path, &base).unwrap();
    let direct = plan_for(&source.game(), &target);
    let from_zip = plan_for(&folder, &target);

    // The list names the export file, not the folder it was unpacked to.
    assert_eq!(from_zip.preview.source, "my settings.zip");
    let mut same = from_zip.preview.clone();
    same.source.clone_from(&direct.preview.source);
    assert_eq!(same, direct.preview);
    let packs = |p: &Plan| {
        p.packs
            .iter()
            .map(|s| (s.row.clone(), s.pack.clone(), s.sha256))
            .collect::<Vec<_>>()
    };
    assert_eq!(packs(&from_zip), packs(&direct));
    let copied: Vec<&str> = from_zip
        .packs
        .iter()
        .map(|p| p.pack.name.as_str())
        .collect();
    assert_eq!(copied, ["MyXHair.utx", "MySounds.uax"]);

    // Import from the unpacked folder: both packs arrive.
    let index = index_of(&target);
    let reserved = Reserved::new([]);
    let picks: Vec<Pick> = from_zip
        .preview
        .rows()
        .map(|r| Pick {
            id: r.id.clone(),
            entries: r.entries.clone(),
            answer: None,
        })
        .collect();
    let applied = apply(
        &target.root,
        Request {
            picked: &folder,
            digest: &from_zip.preview.digest,
            picks: &picks,
        },
        &Context {
            index: &index,
            reserved: Some(&reserved),
        },
        STAMP,
        Utc::now(),
        &|| true,
    )
    .unwrap();
    assert_eq!(applied.record.source, "my settings.zip");
    assert_eq!(
        fs::read(target.game().join("Textures/MyXHair.utx")).unwrap(),
        pack(&["Cross"], &[])
    );
    assert_eq!(
        fs::read(target.game().join("Sounds/MySounds.uax")).unwrap(),
        pack(&[], &["Ding"])
    );

    // Closing the list removes the folder and what holds it.
    let holder = folder.parent().unwrap().to_path_buf();
    assert!(unpack::discard(&base, &folder).unwrap());
    assert!(!holder.exists());
}

#[test]
fn the_marker_says_what_the_export_is() {
    let source = source_install();
    let out = tempfile::tempdir().unwrap();
    let zip_path = export_to(&source, out.path(), "s.zip");
    let marker: serde_json::Value = serde_json::from_slice(&entries(&zip_path)[MARKER]).unwrap();
    assert_eq!(marker["format"], 1);
    assert_eq!(marker["launcher"], "1.2.3");
    assert_eq!(marker["build"], "v469f-rc7");
    assert_eq!(marker["arch"], "windows-amd64");
    assert!(marker["exported_at"].is_string());
}

// ---- saved passwords ---------------------------------------------------------

const SECRET_VALUES: [&str; 8] = [
    "pawnsecret1",
    "worldsecret2",
    "historysecret3",
    "adminsecret4",
    "savedsecret5",
    "igpsecret6",
    "leaguesecret7",
    "opensecret8",
];

/// Settings files holding saved passwords in all three files, with the
/// lines that must go marked by the secret they hold.
fn secret_files() -> [(&'static str, String); 3] {
    let [pawn, world, history, admin, saved, igp, league, open] = SECRET_VALUES;
    [
        (
            "User.ini",
            format!(
                "[Engine.PlayerPawn]\r\nMouseSensitivity=2.000000\r\nPassword={pawn}\r\nngWorldSecret={world}\r\n\
                 ngSecretSet=True\r\n\r\n[UWindow.UWindowConsoleClientWindow]\r\nHistory[0]=open 1.2.3.4?password={history}\r\n\
                 History[1]=quit\r\n\r\n[LeagueAS140.LeagueAS_Inventory]\r\nPlayerPassword={league}\nbKeep=True\r\n\
                 [Botpack.ChallengeHUD]\r\nOpacity=10"
            ),
        ),
        (
            "UnrealTournament.ini",
            format!(
                "[URL]\r\nProtocol=unreal\r\n\r\n[UTServerAdmin.UTServerAdmin]\r\nAdminUsername=admin\r\nAdminPassword ={admin}\r\n\r\n\
                 [UMenu.UMenuRootWindow]\r\nSavedPasswords[0]=1.2.3.4:7777 {saved}\r\nGUIScale=1\r\n\r\n\
                 [UBrowser.UBrowserOpenCW]\r\nOpenHistory[0]=uk1.example.eu:7797?password={open}\r\n"
            ),
        ),
        (
            "InstaGibPlus.ini",
            format!("[ClientSettings]\r\nbShowFPS=True\r\nServerAdminPasswords[0]={igp}\r\nServerAdminPasswords[1]=\r\n"),
        ),
    ]
}

/// `text` without the lines whose key [`policy::is_secret_entry`] names,
/// cut by hand at every line end.
fn without_secret_lines(text: &str) -> Vec<u8> {
    let mut out = String::new();
    let mut section = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest.find(['\r', '\n']).unwrap_or(rest.len());
        let eol = if rest[end..].starts_with("\r\n") {
            2
        } else {
            usize::from(end < rest.len())
        };
        let line = &rest[..end];
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.to_string();
        }
        let secret = line
            .split_once('=')
            .is_some_and(|(k, _)| policy::is_secret_entry(&section, k));
        if !secret {
            out.push_str(&rest[..end + eol]);
        }
        rest = &rest[end + eol..];
    }
    out.into_bytes()
}

#[test]
fn saved_passwords_are_left_out_of_the_export_and_nothing_else_changes() {
    let source = fixture();
    for (name, text) in secret_files() {
        fs::write(source.system().join(name), text).unwrap();
    }
    let before = tree(&source.root);
    let out = tempfile::tempdir().unwrap();
    let zip_path = export_to(&source, out.path(), "s.zip");
    assert_eq!(tree(&source.root), before, "the game folder is unchanged");

    let files = entries(&zip_path);
    for (name, text) in secret_files() {
        let bytes = &files[&format!("System/{name}")];
        let lossy = String::from_utf8_lossy(bytes);
        for secret in SECRET_VALUES {
            assert!(!lossy.contains(secret), "{name} still holds {secret}");
        }
        assert_eq!(*bytes, without_secret_lines(&text), "{name}");
    }
    // Only the secret lines went: the rest is still there.
    let user = String::from_utf8_lossy(&files["System/User.ini"]).into_owned();
    assert!(
        !user.contains("History[1]"),
        "the console history goes whole"
    );
    assert!(user.contains("bKeep=True\r\n[Botpack.ChallengeHUD]\r\nOpacity=10"));
    let game = String::from_utf8_lossy(&files["System/UnrealTournament.ini"]).into_owned();
    assert!(game.contains("AdminUsername=admin\r\n\r\n[UMenu.UMenuRootWindow]\r\nGUIScale=1\r\n"));

    // Imported, no row writes a secret.
    let target = fixture();
    let folder = unpack::unpack(&zip_path, &out.path().join("u")).unwrap();
    let plan = plan_for(&folder, &target);
    for row in plan.preview.rows() {
        for e in &row.entries {
            assert!(!policy::is_secret_entry(&e.section, &e.key), "{}", e.key);
            for secret in SECRET_VALUES {
                assert!(!e.yours.contains(secret));
            }
        }
    }
}

#[test]
fn typed_histories_count_as_saved_passwords() {
    assert!(policy::is_secret_entry(
        "UWindow.UWindowConsoleClientWindow",
        "History[12]"
    ));
    assert!(policy::is_secret_entry(
        "UBrowser.UBrowserOpenCW",
        "OpenHistory[3]"
    ));
    assert!(!policy::is_secret_entry("Engine.PlayerPawn", "History[0]"));
    assert_eq!(
        policy::never(
            crate::ut99::preset::SettingsFile::User,
            "UWindow.UWindowConsoleClientWindow",
            "History[0]"
        ),
        Some(policy::Never::Secret)
    );
}

// ---- what an export reads and writes ----------------------------------------

#[cfg(unix)]
#[test]
fn a_linked_settings_file_refuses_the_export() {
    use crate::ut99::ini::link_refusal;

    let source = fixture();
    let elsewhere = tempfile::tempdir().unwrap();
    let real = elsewhere.path().join("User.ini");
    fs::write(&real, "[Engine.PlayerPawn]\r\nMouseSensitivity=1\r\n").unwrap();
    let user = source.system().join("User.ini");
    fs::remove_file(&user).unwrap();
    std::os::unix::fs::symlink(&real, &user).unwrap();
    let before = tree(&source.root);

    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("s.zip");
    fs::write(&dest, b"the player's older file").unwrap();
    let err = export::export(&source.root, &dest, "1.2.3", Utc::now()).unwrap_err();
    assert_eq!(err, ExportError::Read(link_refusal(&user).to_string()));
    assert_eq!(tree(&source.root), before);
    // The file at the chosen name is as it was, and nothing else is there.
    assert_eq!(
        tree(out.path()),
        BTreeMap::from([(PathBuf::from("s.zip"), b"the player's older file".to_vec())])
    );
}

#[test]
fn an_export_never_writes_into_the_install() {
    let source = source_install();
    let before = tree(&source.root);
    let err = export::export(
        &source.root,
        &source.game().join("System/s.zip"),
        "1.2.3",
        Utc::now(),
    )
    .unwrap_err();
    assert_eq!(err, ExportError::InInstall);
    assert_eq!(tree(&source.root), before);

    let out = tempfile::tempdir().unwrap();
    export_to(&source, out.path(), "s.zip");
    assert_eq!(tree(&source.root), before, "byte for byte as before");
}

#[test]
fn a_failed_write_leaves_the_chosen_name_as_it_was() {
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("s.zip");
    fs::write(&dest, b"older").unwrap();
    let err = export::place(&dest, |file| {
        file.write_all(b"half a zip")?;
        Err(io::Error::other("disk full"))
    })
    .unwrap_err();
    assert_eq!(err.to_string(), "disk full");
    assert_eq!(
        tree(out.path()),
        BTreeMap::from([(PathBuf::from("s.zip"), b"older".to_vec())])
    );

    // Without a file there, none is left behind either.
    fs::remove_file(&dest).unwrap();
    export::place(&dest, |_| Err(io::Error::other("disk full"))).unwrap_err();
    assert!(tree(out.path()).is_empty());
}

#[test]
fn an_existing_file_at_the_chosen_name_is_replaced_whole() {
    let source = source_install();
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("s.zip");
    fs::write(&dest, b"older").unwrap();
    export::export(&source.root, &dest, "1.2.3", Utc::now()).unwrap();
    assert!(entries(&dest).contains_key(MARKER));
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), 1);
}

// ---- checking a zip before anything is unpacked -------------------------------

const MARKER_JSON: &[u8] = br#"{"format":1,"launcher":"1.2.3"}"#;
const USER: &[u8] = b"[Engine.PlayerPawn]\r\nMouseSensitivity=1\r\n";

/// A zip of `files`, each added as a regular file.
fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        w.start_file(*name, SimpleFileOptions::default()).unwrap();
        w.write_all(bytes).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// Unpack `bytes` as `name` under a fresh base: the result and whether the
/// base is still empty.
fn try_unpack(bytes: &[u8]) -> (Result<PathBuf, UnpackError>, bool) {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("in.zip");
    fs::write(&zip_path, bytes).unwrap();
    let base = dir.path().join("base");
    let result = unpack::unpack(&zip_path, &base);
    let empty = !base.exists() || fs::read_dir(&base).unwrap().next().is_none();
    (result, empty)
}

fn refused(bytes: &[u8], why: &UnpackError, what: &str) {
    let (result, empty) = try_unpack(bytes);
    assert_eq!(result.as_ref().err(), Some(why), "{what}");
    assert!(empty, "{what}: something was unpacked");
}

#[test]
fn a_zip_without_the_marker_or_with_another_format_is_refused() {
    refused(
        &zip_of(&[("System/User.ini", USER)]),
        &UnpackError::NotExport,
        "no marker",
    );
    refused(
        &zip_of(&[(MARKER, b"not json"), ("System/User.ini", USER)]),
        &UnpackError::NotExport,
        "marker that doesn't read",
    );
    refused(
        &zip_of(&[(MARKER, br#"{"format":2}"#), ("System/User.ini", USER)]),
        &UnpackError::NewerFormat,
        "newer format",
    );
    refused(
        &zip_of(&[(MARKER, MARKER_JSON)]),
        &UnpackError::NotExport,
        "no settings file",
    );
    refused(b"not a zip", &UnpackError::NotExport, "not a zip");
    let (ok, _) = try_unpack(&zip_of(&[(MARKER, MARKER_JSON), ("System/User.ini", USER)]));
    assert!(ok.is_ok());
}

#[test]
fn every_entry_an_export_never_has_refuses_the_whole_zip() {
    let pack_bytes = pack(&["Cross"], &[]);
    for (bad, bytes) in [
        ("../Textures/X.utx", pack_bytes.as_slice()),
        ("Textures/../../X.utx", pack_bytes.as_slice()),
        ("/System/UnrealTournament.ini", USER),
        ("C:/System/UnrealTournament.ini", USER),
        ("C:System/UnrealTournament.ini", USER),
        ("System\\UnrealTournament.ini", USER),
        ("Textures\\..\\X.utx", pack_bytes.as_slice()),
        ("system/user.ini", USER),
        ("System/Core.u", b"code".as_slice()),
        ("Textures/X.u", b"code".as_slice()),
        ("Sounds/X.utx", pack_bytes.as_slice()),
        ("Maps/CTF-X.unr", b"map".as_slice()),
        ("System/ACE.ini", USER),
        ("readme.txt", b"hi".as_slice()),
        ("Textures/sub/X.utx", pack_bytes.as_slice()),
        ("Textures/X y.utx", pack_bytes.as_slice()),
        ("Textures/CON.utx", pack_bytes.as_slice()),
        ("System//User.ini", USER),
    ] {
        refused(
            &zip_of(&[
                (MARKER, MARKER_JSON),
                ("System/User.ini", USER),
                (bad, bytes),
            ]),
            &UnpackError::Refused,
            bad,
        );
    }
}

#[test]
fn a_link_or_a_folder_entry_refuses_the_whole_zip() {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    w.start_file(MARKER, SimpleFileOptions::default()).unwrap();
    w.write_all(MARKER_JSON).unwrap();
    w.start_file("System/User.ini", SimpleFileOptions::default())
        .unwrap();
    w.write_all(USER).unwrap();
    w.add_symlink(
        "Textures/X.utx",
        "/etc/passwd",
        SimpleFileOptions::default(),
    )
    .unwrap();
    refused(
        &w.finish().unwrap().into_inner(),
        &UnpackError::Refused,
        "link",
    );

    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    w.start_file(MARKER, SimpleFileOptions::default()).unwrap();
    w.write_all(MARKER_JSON).unwrap();
    w.start_file("System/User.ini", SimpleFileOptions::default())
        .unwrap();
    w.write_all(USER).unwrap();
    w.add_directory("Textures/", SimpleFileOptions::default())
        .unwrap();
    refused(
        &w.finish().unwrap().into_inner(),
        &UnpackError::Refused,
        "folder",
    );
}

#[test]
fn too_many_or_too_large_entries_refuse_the_whole_zip() {
    let pack_bytes = pack(&["Cross"], &[]);
    let names: Vec<String> = (0..MAX_ENTRIES)
        .map(|i| format!("Textures/P{i}.utx"))
        .collect();
    let mut files: Vec<(&str, &[u8])> = vec![(MARKER, MARKER_JSON), ("System/User.ini", USER)];
    files.extend(names.iter().map(|n| (n.as_str(), pack_bytes.as_slice())));
    refused(&zip_of(&files), &UnpackError::TooLarge, "too many entries");

    let big = vec![b'a'; usize::try_from(super::read::MAX_FILE_BYTES).unwrap() + 1];
    refused(
        &zip_of(&[(MARKER, MARKER_JSON), ("System/User.ini", &big)]),
        &UnpackError::TooLarge,
        "settings file over 1 MB",
    );
}

// ---- the launcher's own unpack folders ------------------------------------------

#[test]
fn only_folders_with_the_launcher_s_mark_are_removed() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    fs::create_dir(&base).unwrap();
    // Left over from an earlier run.
    let ours = base.join("0123abcd");
    fs::create_dir_all(ours.join("s.zip/System")).unwrap();
    fs::write(ours.join(MARK), "0123abcd").unwrap();
    // Not marked, marked for another name, or a mark that is a folder.
    let unmarked = base.join("player-folder");
    fs::create_dir_all(unmarked.join("System")).unwrap();
    let wrong = base.join("feedbeef");
    fs::create_dir(&wrong).unwrap();
    fs::write(wrong.join(MARK), "0123abcd").unwrap();
    let odd = base.join("cafe");
    fs::create_dir_all(odd.join(MARK)).unwrap();
    fs::write(base.join("a-file"), "x").unwrap();

    assert_eq!(unpack::sweep(&base).unwrap(), 1);
    assert!(!ours.exists());
    assert!(unmarked.join("System").is_dir());
    assert!(wrong.join(MARK).is_file());
    assert!(odd.join(MARK).is_dir());
    assert!(base.join("a-file").is_file());
    assert!(!unpack::discard(&base, &unmarked.join("System")).unwrap());
    assert!(unmarked.is_dir());
}

#[cfg(unix)]
#[test]
fn a_link_in_the_unpack_folder_is_never_followed() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    fs::create_dir(&base).unwrap();
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join(MARK), "linked").unwrap();
    std::os::unix::fs::symlink(&elsewhere, base.join("linked")).unwrap();
    assert_eq!(unpack::sweep(&base).unwrap(), 0);
    assert!(elsewhere.join(MARK).is_file());

    // A base that is a link is not unpacked into.
    let source = source_install();
    let zip_path = export_to(&source, dir.path(), "s.zip");
    let linked_base = dir.path().join("linked-base");
    std::os::unix::fs::symlink(&elsewhere, &linked_base).unwrap();
    assert!(unpack::unpack(&zip_path, &linked_base).is_err());
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 1);
}
