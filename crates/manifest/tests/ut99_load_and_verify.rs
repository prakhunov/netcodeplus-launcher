//! Integration tests for [`ncp_manifest::ut99::Ut99Manifest`]: verification
//! and build selection.

use std::io::Cursor;

use chrono::{DateTime, Duration, Utc};
use minisign::{sign, KeyPair, PublicKeyBox, SignatureBox};
use minisign_verify::PublicKey;
use ncp_manifest::ut99::{Arch, Artifact, BaseGame, Build, Ut99Manifest, UT99_SCHEMA_VERSION};
use ncp_manifest::{Error, Sha256Digest};
use semver::Version;

// ---------- helpers --------------------------------------------------

struct TestKeys {
    keypair: KeyPair,
    verify_pk: PublicKey,
}

fn fresh_keys() -> TestKeys {
    let kp = KeyPair::generate_unencrypted_keypair().expect("keypair generation should not fail");
    let pk_box: PublicKeyBox = kp.pk.to_box().expect("pk to box");
    let verify_pk =
        PublicKey::decode(&pk_box.to_string()).expect("pubkey roundtrip should not fail");
    TestKeys {
        keypair: kp,
        verify_pk,
    }
}

fn sign_blob(data: &[u8], keys: &TestKeys) -> String {
    let sig_box: SignatureBox = sign(None, &keys.keypair.sk, Cursor::new(data), None, None)
        .expect("signing should not fail");
    sig_box.into_string()
}

fn current_launcher() -> Version {
    Version::parse("1.0.0").expect("static version literal parses")
}

fn artifact(name: &str, fill: u8) -> Artifact {
    Artifact {
        url: format!("https://example.test/{name}"),
        sha256: Sha256Digest::from_bytes([fill; 32]),
        size_bytes: 1_000 + u64::from(fill),
    }
}

/// The shape of the real thing: a final release that only exists in 32-bit and
/// a release candidate that ships both.
fn sample_manifest(now: DateTime<Utc>) -> Ut99Manifest {
    Ut99Manifest {
        schema_version: UT99_SCHEMA_VERSION,
        generated_at: now - Duration::minutes(5),
        expires_at: now + Duration::days(30),
        sequence: 1,
        min_launcher_version: Version::parse("0.1.0").unwrap(),
        base_game: BaseGame {
            urls: vec![
                "https://mirror-a.example.test/UT_GOTY_CD1.ISO".to_string(),
                "https://mirror-b.example.test/UT_GOTY_CD1.ISO".to_string(),
            ],
            sha256: Sha256Digest::from_bytes([9; 32]),
            size_bytes: 649_633_792,
        },
        stable: Build {
            tag: "v469e".to_string(),
            windows_amd64: None,
            windows_x86: Some(artifact("469e-x86.zip", 1)),
            preset: None,
            preset_settings: None,
        },
        testing: Some(Build {
            tag: "v469f-rc7".to_string(),
            windows_amd64: Some(artifact("469f-amd64.zip", 2)),
            windows_x86: Some(artifact("469f-x86.zip", 3)),
            preset: None,
            preset_settings: None,
        }),
        vc_redist_amd64: None,
        vc_runtime_files_amd64: None,
        help: None,
        content: None,
    }
}

fn verify(manifest: &Ut99Manifest, now: DateTime<Utc>) -> Result<Ut99Manifest, Error> {
    let keys = fresh_keys();
    let json = serde_json::to_vec(manifest).unwrap();
    let sig = sign_blob(&json, &keys);
    Ut99Manifest::load_and_verify(&json, &sig, &keys.verify_pk, now, &current_launcher(), 0)
}

// ---------- verification ---------------------------------------------

#[test]
fn valid_manifest_round_trips() {
    let now = Utc::now();
    let manifest = sample_manifest(now);
    assert_eq!(verify(&manifest, now).expect("should verify"), manifest);
}

#[test]
fn tampered_bytes_are_rejected_before_parsing() {
    let now = Utc::now();
    let keys = fresh_keys();
    let json = serde_json::to_vec(&sample_manifest(now)).unwrap();
    let sig = sign_blob(&json, &keys);
    // Not even JSON any more: the signature check must reject it first.
    let tampered = b"not json at all";
    let err =
        Ut99Manifest::load_and_verify(tampered, &sig, &keys.verify_pk, now, &current_launcher(), 0)
            .unwrap_err();
    assert!(matches!(err, Error::SignatureInvalid), "got {err:?}");
}

#[test]
fn a_manifest_signed_by_another_key_is_rejected() {
    // The UT4 key must not be able to publish UT99 content, nor the reverse:
    // each manifest verifies only against its own key.
    let now = Utc::now();
    let (ours, theirs) = (fresh_keys(), fresh_keys());
    let json = serde_json::to_vec(&sample_manifest(now)).unwrap();
    let sig = sign_blob(&json, &theirs);
    let err =
        Ut99Manifest::load_and_verify(&json, &sig, &ours.verify_pk, now, &current_launcher(), 0)
            .unwrap_err();
    assert!(matches!(err, Error::SignatureInvalid), "got {err:?}");
}

#[test]
fn expired_manifest_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.expires_at = now;
    assert!(matches!(verify(&manifest, now), Err(Error::Expired { .. })));
}

#[test]
fn unsupported_schema_version_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.schema_version = UT99_SCHEMA_VERSION + 1;
    assert!(matches!(
        verify(&manifest, now),
        Err(Error::SchemaVersionUnsupported { .. })
    ));
}

#[test]
fn manifest_needing_a_newer_launcher_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.min_launcher_version = Version::parse("9.0.0").unwrap();
    assert!(matches!(
        verify(&manifest, now),
        Err(Error::LauncherTooOld { .. })
    ));
}

#[test]
fn replayed_older_sequence_is_rejected_and_equal_is_accepted() {
    let now = Utc::now();
    let keys = fresh_keys();
    let mut manifest = sample_manifest(now);
    manifest.sequence = 4;
    let json = serde_json::to_vec(&manifest).unwrap();
    let sig = sign_blob(&json, &keys);
    let load = |floor| {
        Ut99Manifest::load_and_verify(
            &json,
            &sig,
            &keys.verify_pk,
            now,
            &current_launcher(),
            floor,
        )
    };
    assert!(load(4).is_ok());
    assert!(matches!(
        load(5),
        Err(Error::SequenceTooOld { got: 4, minimum: 5 })
    ));
}

#[test]
fn plain_http_download_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.testing.as_mut().unwrap().windows_amd64 = Some(Artifact {
        url: "http://example.test/469f-amd64.zip".to_string(),
        ..artifact("x", 2)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "testing.windows_amd64"),
        "got {err:?}"
    );

    let mut manifest = sample_manifest(now);
    manifest.base_game.urls[1] = "http://mirror-b.example.test/UT_GOTY_CD1.ISO".to_string();
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "base_game"),
        "got {err:?}"
    );
}

#[test]
fn base_game_without_a_mirror_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.base_game.urls.clear();
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::NoArtifact { what } if what == "base_game"),
        "got {err:?}"
    );
}

#[test]
fn build_without_any_archive_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.stable.windows_x86 = None;
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::NoArtifact { what } if what == "stable"),
        "got {err:?}"
    );
}

#[test]
fn manifest_without_testing_and_with_unknown_fields_parses() {
    // A later launcher may add blocks (mods, announcements) and architectures;
    // this one must keep reading the manifest and ignore what it does not know.
    let now = Utc::now();
    let keys = fresh_keys();
    let mut value = serde_json::to_value(sample_manifest(now)).unwrap();
    let object = value.as_object_mut().unwrap();
    object.remove("testing");
    object.insert("mods".to_string(), serde_json::json!({"aimtrainer": {}}));
    object["stable"]["linux_amd64"] = serde_json::json!({"url": "https://example.test/x"});
    let json = serde_json::to_vec(&value).unwrap();
    let sig = sign_blob(&json, &keys);
    let loaded =
        Ut99Manifest::load_and_verify(&json, &sig, &keys.verify_pk, now, &current_launcher(), 0)
            .expect("should verify");
    assert_eq!(loaded.testing, None);
    assert_eq!(loaded.stable.tag, "v469e");
}

#[test]
fn manifest_without_the_runtime_installer_has_none() {
    let now = Utc::now();
    let json = serde_json::to_value(sample_manifest(now)).unwrap();
    assert!(json.get("vc_redist_amd64").is_none());
    assert_eq!(
        verify(&sample_manifest(now), now).unwrap().vc_redist_amd64,
        None
    );
}

#[test]
fn manifest_with_the_runtime_installer_carries_it() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.vc_redist_amd64 = Some(artifact("VC_redist.x64.exe", 4));
    let loaded = verify(&manifest, now).expect("should verify");
    assert_eq!(
        loaded.vc_redist_amd64,
        Some(artifact("VC_redist.x64.exe", 4))
    );
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(
        json["vc_redist_amd64"]["url"],
        "https://example.test/VC_redist.x64.exe"
    );
}

#[test]
fn runtime_installer_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.vc_redist_amd64 = Some(Artifact {
        url: "http://example.test/VC_redist.x64.exe".to_string(),
        ..artifact("x", 4)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "vc_redist_amd64"),
        "got {err:?}"
    );
}

#[test]
fn runtime_files_zip_parses_and_its_absence_too() {
    let now = Utc::now();
    let json = serde_json::to_value(sample_manifest(now)).unwrap();
    assert!(json.get("vc_runtime_files_amd64").is_none());
    assert_eq!(
        verify(&sample_manifest(now), now)
            .unwrap()
            .vc_runtime_files_amd64,
        None
    );

    let mut manifest = sample_manifest(now);
    manifest.vc_runtime_files_amd64 = Some(artifact("vc-runtime-14.44.35211-amd64.zip", 5));
    let loaded = verify(&manifest, now).expect("should verify");
    assert_eq!(
        loaded.vc_runtime_files_amd64,
        Some(artifact("vc-runtime-14.44.35211-amd64.zip", 5))
    );
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(
        json["vc_runtime_files_amd64"]["sha256"],
        Sha256Digest::from_bytes([5; 32]).to_string()
    );
}

#[test]
fn runtime_files_zip_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.vc_runtime_files_amd64 = Some(Artifact {
        url: "http://example.test/vc-runtime.zip".to_string(),
        ..artifact("x", 5)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "vc_runtime_files_amd64"),
        "got {err:?}"
    );
}

/// A field a launcher does not know yet is ignored, so a manifest that names
/// something new still works for launchers released before it.
#[test]
fn a_field_this_launcher_does_not_know_is_ignored() {
    let now = Utc::now();
    let mut json = serde_json::to_value(sample_manifest(now)).unwrap();
    json["something_added_later"] = serde_json::json!({ "url": "https://example.test/x" });
    let bytes = serde_json::to_vec(&json).unwrap();
    let keys = fresh_keys();
    let sig = sign_blob(&bytes, &keys);
    let loaded =
        Ut99Manifest::load_and_verify(&bytes, &sig, &keys.verify_pk, now, &current_launcher(), 0)
            .expect("should verify");
    assert_eq!(loaded, sample_manifest(now));
}

#[test]
fn manifest_without_a_preset_has_none() {
    let now = Utc::now();
    let json = serde_json::to_value(sample_manifest(now)).unwrap();
    assert!(json["stable"].get("preset").is_none());
    let loaded = verify(&sample_manifest(now), now).unwrap();
    assert_eq!(loaded.stable.preset, None);
    assert_eq!(loaded.testing.unwrap().preset, None);
}

#[test]
fn manifest_with_a_preset_carries_it_per_build() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    let preset = Artifact {
        url: "https://launcher.ut.banko.gg/ut99/preset/v469f-rc7/0505050505050505.zip".to_string(),
        ..artifact("preset", 5)
    };
    manifest.testing.as_mut().unwrap().preset = Some(preset.clone());
    let loaded = verify(&manifest, now).expect("should verify");
    assert_eq!(loaded.stable.preset, None);
    assert_eq!(
        loaded.testing.as_ref().unwrap().preset,
        Some(preset.clone())
    );
    // The same preset serves both architectures of the build.
    for allow_64bit in [true, false] {
        let chosen = loaded.select_build(true, allow_64bit).unwrap();
        assert_eq!(chosen.build.preset.as_ref(), Some(&preset));
    }
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(json["testing"]["preset"]["url"], preset.url.as_str());
    assert_eq!(json["testing"]["preset"]["size_bytes"], 1_005);
}

#[test]
fn preset_digest_in_upper_case_hex_is_accepted() {
    let now = Utc::now();
    let keys = fresh_keys();
    let mut value = serde_json::to_value(sample_manifest(now)).unwrap();
    value["stable"]["preset"] = serde_json::json!({
        "url": "https://launcher.ut.banko.gg/ut99/preset/v469e/ABCDEF0123456789.zip",
        "sha256": "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789",
        "size_bytes": 4096
    });
    let json = serde_json::to_vec(&value).unwrap();
    let sig = sign_blob(&json, &keys);
    let loaded =
        Ut99Manifest::load_and_verify(&json, &sig, &keys.verify_pk, now, &current_launcher(), 0)
            .expect("should verify");
    let preset = loaded.stable.preset.unwrap();
    assert_eq!(
        preset.sha256.to_string(),
        "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
    );
    assert_eq!(preset.size_bytes, 4096);
}

#[test]
fn preset_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.stable.preset = Some(Artifact {
        url: "http://launcher.ut.banko.gg/ut99/preset/v469e/x.zip".to_string(),
        ..artifact("x", 5)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "stable.preset"),
        "got {err:?}"
    );
}

#[test]
fn manifest_with_a_settings_index_carries_it_per_build() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    let index = Artifact {
        url: "https://launcher.ut.banko.gg/ut99/preset/v469f-rc7/0606060606060606.settings.json"
            .to_string(),
        ..artifact("index", 6)
    };
    manifest.testing.as_mut().unwrap().preset_settings = Some(index.clone());
    let loaded = verify(&manifest, now).expect("should verify");
    assert_eq!(loaded.stable.preset_settings, None);
    assert_eq!(
        loaded
            .build_by_tag("v469f-rc7")
            .and_then(|b| b.preset_settings.as_ref()),
        Some(&index)
    );
    assert_eq!(loaded.build_by_tag("v469e").unwrap().tag, "v469e");
    assert_eq!(loaded.build_by_tag("v469f-rc8"), None);
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(
        json["testing"]["preset_settings"]["url"],
        index.url.as_str()
    );
    assert!(json["stable"].get("preset_settings").is_none());
}

#[test]
fn settings_index_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.testing.as_mut().unwrap().preset_settings = Some(Artifact {
        url: "http://launcher.ut.banko.gg/ut99/preset/v469f-rc7/x.settings.json".to_string(),
        ..artifact("x", 6)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "testing.preset_settings"),
        "got {err:?}"
    );
}

#[test]
fn help_parses_and_its_absence_too() {
    let now = Utc::now();
    let json = serde_json::to_value(sample_manifest(now)).unwrap();
    assert!(json.get("help").is_none());
    assert_eq!(verify(&sample_manifest(now), now).unwrap().help, None);

    let mut manifest = sample_manifest(now);
    let help = Artifact {
        url: "https://launcher.ut.banko.gg/ut99/help/0606060606060606.html".to_string(),
        ..artifact("help", 6)
    };
    manifest.help = Some(help.clone());
    let loaded = verify(&manifest, now).expect("should verify");
    assert_eq!(loaded.help, Some(help.clone()));
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(json["help"]["url"], help.url.as_str());
    assert_eq!(json["help"]["size_bytes"], 1_006);
}

#[test]
fn help_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.help = Some(Artifact {
        url: "http://launcher.ut.banko.gg/ut99/help/x.html".to_string(),
        ..artifact("x", 6)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "help"),
        "got {err:?}"
    );
}

#[test]
fn content_parses_and_its_absence_too() {
    let now = Utc::now();
    let json = serde_json::to_value(sample_manifest(now)).unwrap();
    assert!(json.get("content").is_none());
    assert_eq!(verify(&sample_manifest(now), now).unwrap().content, None);

    let mut manifest = sample_manifest(now);
    let content = Artifact {
        url: "https://launcher.ut.banko.gg/ut99/content/index/0707070707070707.json".to_string(),
        ..artifact("content", 7)
    };
    manifest.content = Some(content.clone());
    let loaded = verify(&manifest, now).expect("should verify");
    assert_eq!(loaded.content, Some(content.clone()));
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(json["content"]["url"], content.url.as_str());
}

#[test]
fn content_over_plain_http_is_rejected() {
    let now = Utc::now();
    let mut manifest = sample_manifest(now);
    manifest.content = Some(Artifact {
        url: "http://launcher.ut.banko.gg/ut99/content/index/x.json".to_string(),
        ..artifact("x", 7)
    });
    let err = verify(&manifest, now).unwrap_err();
    assert!(
        matches!(&err, Error::InsecureUrl { what, .. } if what == "content"),
        "got {err:?}"
    );
}

// ---------- build selection ------------------------------------------

#[test]
fn testing_on_a_64bit_machine_gets_the_64bit_candidate() {
    let manifest = sample_manifest(Utc::now());
    let chosen = manifest.select_build(true, true).unwrap();
    assert_eq!(chosen.build.tag, "v469f-rc7");
    assert_eq!(chosen.arch, Arch::WindowsAmd64);
    assert_eq!(chosen.artifact.url, "https://example.test/469f-amd64.zip");
}

#[test]
fn testing_without_64bit_falls_back_to_the_32bit_candidate() {
    let manifest = sample_manifest(Utc::now());
    let chosen = manifest.select_build(true, false).unwrap();
    assert_eq!(chosen.build.tag, "v469f-rc7");
    assert_eq!(chosen.arch, Arch::WindowsX86);
}

#[test]
fn stable_that_only_ships_32bit_is_installed_on_a_64bit_machine() {
    let manifest = sample_manifest(Utc::now());
    let chosen = manifest.select_build(false, true).unwrap();
    assert_eq!(chosen.build.tag, "v469e");
    assert_eq!(chosen.arch, Arch::WindowsX86);
}

#[test]
fn testing_choice_gets_stable_when_no_candidate_is_published() {
    let mut manifest = sample_manifest(Utc::now());
    manifest.testing = None;
    let chosen = manifest.select_build(true, true).unwrap();
    assert_eq!(chosen.build.tag, "v469e");
}

#[test]
fn a_64bit_only_release_offers_nothing_to_a_32bit_only_machine() {
    let mut manifest = sample_manifest(Utc::now());
    manifest.testing.as_mut().unwrap().windows_x86 = None;
    assert_eq!(manifest.select_build(true, false), None);
}

// ---------- post-quantum signatures ----------------------------------

/// A manifest signed with the `minisign` 2 command line and its default
/// SLH-DSA key, as the UT99 manifest is in production. The helpers above sign
/// with Ed25519, so this checked-in fixture is what proves the launcher reads
/// the other algorithm. The key was made for this fixture and then discarded.
mod slh_dsa_fixture {
    use super::*;

    const MANIFEST: &[u8] = include_bytes!("fixtures/ut99-slh-dsa/manifest.json");
    const SIGNATURE: &str = include_str!("fixtures/ut99-slh-dsa/manifest.json.minisig2");
    const PUBLIC_KEY: &str = include_str!("fixtures/ut99-slh-dsa/test-key.pub");

    fn load(json: &[u8]) -> Result<Ut99Manifest, Error> {
        let key = PublicKey::decode(PUBLIC_KEY).expect("fixture public key parses");
        // Inside the fixture's validity window, so the test does not age out.
        let now = "2026-12-20T00:00:00Z".parse().unwrap();
        Ut99Manifest::load_and_verify(json, SIGNATURE, &key, now, &current_launcher(), 0)
    }

    #[test]
    fn cli_signed_slh_dsa_manifest_verifies() {
        // Signed before builds could name a settings preset: still verifies.
        let manifest = load(MANIFEST).expect("should verify");
        assert_eq!(manifest.stable.tag, "v469e");
        assert_eq!(manifest.stable.preset, None);
        assert_eq!(manifest.stable.preset_settings, None);
        // ...and before it could name the help or the content index.
        assert_eq!(manifest.help, None);
        assert_eq!(manifest.content, None);
    }

    #[test]
    fn cli_signed_slh_dsa_manifest_with_one_changed_byte_is_rejected() {
        let mut tampered = MANIFEST.to_vec();
        let at = tampered.iter().position(|&b| b == b'9').unwrap();
        tampered[at] = b'8';
        let err = load(&tampered).unwrap_err();
        assert!(matches!(err, Error::SignatureInvalid), "got {err:?}");
    }
}
