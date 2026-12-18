//! UT99 tab: trust root and fetch/verify of the signed UT99 manifest.
//!
//! # Trust root
//!
//! The UT99 manifest is signed with its own keys, separate from the UT4 trust
//! root in [`crate::trust_root`] on purpose: the two manifests are separate
//! documents with separate publishers, and neither publisher's keys can sign
//! for the other. A compromise or mistake on one side cannot push builds to
//! the other game.
//!
//! It is checked exactly as the UT4 manifest is, by the same code
//! ([`ncp_manifest::TrustRoot`]): two detached signatures, both required before
//! the JSON is parsed. `manifest.json.minisig` is a pre-hashed minisign
//! signature from an Ed25519 key ([`PUBLIC_KEY_B64`], the second line of its
//! `.pub` file); `manifest.json.slhdsa` is an SLH-DSA-SHA2-256s signature with
//! the manifest crate's context string ([`SLH_DSA_PUBLIC_KEY_B64`], base64 of
//! the raw 64-byte key). Rotating either key is a breaking change exactly like
//! the UT4 keys: installed launchers trust only the values baked in here.
//!
//! # Trust boundary
//!
//! Same as [`crate::updates`]: the manifest URLs are **untrusted** and the
//! signature is the gate. The verified manifest stays in Rust; the webview gets
//! only the small [`Ut99ManifestStatus`] summary. Fetching and verifying is
//! independent of the UT4 manifest — its own URLs, keys and replay floor — so a
//! failure of one never affects the other.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Utc};
use minisign_verify::PublicKey;
use ncp_host::ut99::vcruntime::RuntimeState;
use ncp_host::{LauncherState, Ut99State};
use ncp_manifest::ut99::{Arch, Ut99Manifest};
use ncp_manifest::{ManifestSignatures, SlhDsaPublicKey, TrustRoot};
use semver::Version;
use serde::Serialize;
use tauri::AppHandle;

use crate::commands::state_path;

pub mod aimtrainer;
pub mod check;
pub mod content;
pub mod help;
pub mod install;
pub mod log;
pub mod mouse;

/// The UT99 manifest's minisign (Ed25519) public key, base64: the second line
/// of the `.pub` file.
pub const PUBLIC_KEY_B64: &str = "RWQx9fyXNuDqxVyZxpTHTlfHKp5GNce2X0IxEwUl+sCEjz7lNzuoLjGc";

/// The UT99 manifest's SLH-DSA-SHA2-256s public key: base64 of the raw 64
/// bytes.
pub const SLH_DSA_PUBLIC_KEY_B64: &str =
    "/gRdJKYoAWTm0A5Gqyu3B8nEgR7ziHxrjnmL14INpY16+C2SYOpwHVLs+lZAAFssQmeTnztWthVNYdxGwxEyBA==";

/// Where the signed UT99 manifest and its two detached signatures live.
///
/// Hosted by us, not on the launcher's GitHub releases. The host is untrusted
/// regardless; the signatures are the gate. Baked into the binary like the
/// keys they are paired with.
const MANIFEST_URL: &str = "https://launcher.ut.banko.gg/ut99/manifest.json";
const MANIFEST_MINISIG_URL: &str = "https://launcher.ut.banko.gg/ut99/manifest.json.minisig";
const MANIFEST_SLH_DSA_URL: &str = "https://launcher.ut.banko.gg/ut99/manifest.json.slhdsa";

/// The UT99 trust root: both compiled-in keys.
///
/// A key that does not parse is an error, not a panic, so a build without
/// valid keys refuses every manifest instead of crashing. The
/// `production_keys_are_set` test keeps such a build from being released.
pub fn trust_root() -> Result<TrustRoot, String> {
    let minisign = PublicKey::from_base64(PUBLIC_KEY_B64)
        .map_err(|e| format!("this launcher build has no valid UT99 manifest key: {e}"))?;
    let slh_dsa = SlhDsaPublicKey::from_base64(SLH_DSA_PUBLIC_KEY_B64)
        .map_err(|e| format!("this launcher build has no valid UT99 manifest key: {e}"))?;
    Ok(TrustRoot {
        minisign,
        slh_dsa: vec![slh_dsa],
    })
}

/// Serialises the UT99 module's read-modify-write of the launcher state file,
/// so two overlapping UT99 manifest checks apply one after the other.
///
/// # Review note: this lock covers only UT99 code
///
/// The state file has no lock shared by the whole app. Every command reads
/// `state.json`, changes its copy and writes the whole copy back, and several
/// of them do so across a network wait:
///
/// - `updates::fetch_verify` reads the state, awaits the manifest and
///   signature fetches, then writes that earlier copy back when the UT4 replay
///   floor moved. Two overlapping checks finishing out of order can lower
///   `highest_manifest_sequence` again.
/// - `updates::pak_status`, `set_pak_opt_out`, `install_plugin` and
///   `verify_plugin`, and one path in `editor_commands`, save the copy
///   `fetch_verify` returned, taken before the fetch (and, for
///   `install_plugin`, before a download).
///
/// Any of those can therefore undo a change another command saved in the
/// meantime. That includes everything under `ut99` in the same file: a UT99
/// setting such as the testing box, the install path, or the UT99 replay
/// floor. This lock cannot prevent it, because those writers do not take it.
/// What the UT99 side does on its own is keep its window as small as it can:
/// [`apply_manifest`] re-reads the file after the fetch and writes it back
/// straight away, with no await in between, changing only the UT99 floor.
///
/// The UT4 code is left as it is here on purpose; it is not ours to
/// restructure in this change. A proper fix would be one lock (or one
/// `update_state(|state| ...)` helper that re-reads, applies and writes) used
/// by every writer on both sides, with this static replaced by it.
static STATE_LOCK: Mutex<()> = Mutex::new(());

/// Fetch the UT99 manifest and both its signatures, verify against the UT99
/// keys, and advance the persisted UT99 replay floor.
///
/// Returns the verified [`Ut99Manifest`] together with the persisted
/// [`LauncherState`] (already reflecting the advanced floor). The state file is
/// written only when the floor actually moved. No state is held across the
/// fetches; see [`apply_manifest`].
pub(crate) async fn fetch_verify(app: &AppHandle) -> Result<(Ut99Manifest, LauncherState), String> {
    let verified = log::scope(fetch_verify_at(&state_path(app)?)).await?;
    content::note_manifest(verified.0.content.as_ref());
    Ok(verified)
}

/// [`fetch_verify`] against the state file at `path`.
async fn fetch_verify_at(path: &Path) -> Result<(Ut99Manifest, LauncherState), String> {
    // Without valid keys nothing could verify: fail before any network work.
    let keys = trust_root()?;

    // Fetch the manifest JSON and its two detached signatures. All are small
    // (the SLH-DSA signature is about 40 KB, far under the 4 MiB cap); the
    // bounded fetch caps the body so a hostile host cannot stream us
    // gigabytes. The URLs are untrusted — the signatures are the gate.
    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    let json = ncp_net::fetch_text(&client, MANIFEST_URL, ncp_net::DEFAULT_MAX_MANIFEST_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    let minisig = ncp_net::fetch_text(
        &client,
        MANIFEST_MINISIG_URL,
        ncp_net::DEFAULT_MAX_MANIFEST_BYTES,
    )
    .await
    .map_err(|e| e.to_string())?;
    let slh_dsa = ncp_net::fetch_text(
        &client,
        MANIFEST_SLH_DSA_URL,
        ncp_net::DEFAULT_MAX_MANIFEST_BYTES,
    )
    .await
    .map_err(|e| e.to_string())?;
    let signatures = ManifestSignatures { minisig, slh_dsa };

    // The current launcher version arms the min-launcher gate.
    let current_version = Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| format!("launcher version is not valid semver: {e}"))?;
    apply_manifest(
        path,
        json.as_bytes(),
        &signatures,
        &keys,
        Utc::now(),
        &current_version,
    )
}

/// Verify fetched UT99 manifest bytes against the replay floor in the state
/// file at `path`, and advance that floor.
///
/// The state is read here, after the fetch, not before it. A copy read before
/// the fetch would be written back over anything another command saved while
/// the fetch ran, and a slow check finishing after a faster, newer one would
/// lower the floor again. Reading the file, verifying against the floor just
/// read and writing it back happen under [`STATE_LOCK`] with no await in
/// between, and only the UT99 floor changes.
///
/// A manifest older than the floor is rejected with the manifest crate's
/// `SequenceTooOld` error and nothing is written. One equal to the floor is
/// accepted without a write.
fn apply_manifest(
    path: &Path,
    json: &[u8],
    signatures: &ManifestSignatures,
    trust_root: &TrustRoot,
    now: DateTime<Utc>,
    launcher_version: &Version,
) -> Result<(Ut99Manifest, LauncherState), String> {
    // The lock guards no data, so a panic while it was held left nothing
    // half-updated; the state file itself is replaced atomically.
    let _guard = STATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);

    // A missing state file is a legitimate first run (floor 0).
    let mut state = ncp_host::state::read(path)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();

    // Verify both signatures first, then all invariants, against the UT99
    // keys. The floor just read arms the replay/downgrade defense.
    let manifest = Ut99Manifest::load_and_verify(
        json,
        signatures,
        trust_root,
        now,
        launcher_version,
        state.ut99.highest_manifest_sequence,
    )
    .map_err(|e| e.to_string())?;

    // Verified and passed every invariant. Advance the UT99 replay floor and
    // persist, so a later run rejects any lower-sequence replay. Persist only
    // when the floor actually moved — an idempotent re-fetch needs no write.
    if state.ut99.record_manifest_sequence(manifest.sequence) {
        ncp_host::state::write(path, &state).map_err(|e| e.to_string())?;
    }

    Ok((manifest, state))
}

/// The build the manifest selects for this player, summarised for the UI.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99SelectedBuild {
    /// OldUnreal's release tag.
    pub tag: String,
    /// Which architecture's archive was chosen.
    pub arch: Arch,
    /// Download size in bytes of the patch archive.
    pub size_bytes: u64,
    /// What a fresh install of this build downloads besides the patch.
    pub downloads: Ut99FreshDownloads,
}

/// The bytes a fresh install (first install or Reinstall) of the selected
/// build downloads, by part, each counted in full: what an earlier attempt
/// left in the downloads folder is not subtracted, and no installed tree is
/// looked at. The patch archive is [`Ut99SelectedBuild::size_bytes`].
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Ut99FreshDownloads {
    /// The game's CD image.
    pub base: u64,
    /// PG's settings preset for the build and its settings index; `0` when
    /// the build has neither.
    pub preset: u64,
    /// Visual C++ files or installer for this machine, if required.
    pub runtime: u64,
    /// The zips of every PG map, server package and add-on the content index
    /// names (not the index itself). `0` when the manifest names no index;
    /// `None` when its size is not known (the index could not be fetched or
    /// checked); the install does not wait for it either way.
    pub content: Option<u64>,
}

/// Outcome of a UT99 manifest check, summarised for the UI.
///
/// Deliberately small: it never carries the raw manifest or download URLs.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Ut99ManifestStatus {
    /// Monotonic publish sequence of the verified manifest.
    pub sequence: u64,
    /// RFC 3339 expiry instant carried by the manifest.
    pub expires_at: String,
    /// Tag of the stable release.
    pub stable_tag: String,
    /// Tag of the testing release, if one is published.
    pub testing_tag: Option<String>,
    /// The build for this player, or `None` when the release has no archive
    /// this machine can run.
    pub selected: Option<Ut99SelectedBuild>,
    /// `true` when the installed build already is the selected one.
    pub up_to_date: bool,
    /// `true` only when the selected build is a later OldUnreal release than
    /// the installed one, judged by their tags. The tab says "update" for
    /// that and nothing else: a move to an older release, to the other
    /// architecture, to a re-issued archive of the same release, or to a tag
    /// this launcher cannot read is a plain "switch", whatever caused it.
    pub newer: bool,
}

/// Build the UI summary from a verified manifest and the UT99 state.
///
/// `machine_64bit` is whether this machine can run 64-bit programs; the
/// player's `prefer_32bit` choice can only narrow it. `system_runtime` is what
/// [`install::system_runtime`] found, `content` what
/// [`content::fresh_install_bytes`] answered; both are passed in so tests do
/// not depend on the machine or the network.
fn status(
    manifest: &Ut99Manifest,
    state: &Ut99State,
    machine_64bit: bool,
    system_runtime: Option<RuntimeState>,
    content: Option<u64>,
) -> Ut99ManifestStatus {
    let allow_64bit = !state.prefer_32bit && machine_64bit;
    let selected = manifest.select_build(state.testing_channel, allow_64bit);
    let up_to_date = match (selected, &state.installed_build) {
        (Some(sel), Some(installed)) => installed.sha256 == sel.artifact.sha256,
        _ => false,
    };
    let newer = match (selected, &state.installed_build) {
        (Some(sel), Some(installed)) => {
            matches!(
                (release_rank(&sel.build.tag), release_rank(&installed.tag)),
                (Some(new), Some(old)) if new > old
            )
        }
        _ => false,
    };
    Ut99ManifestStatus {
        sequence: manifest.sequence,
        expires_at: manifest.expires_at.to_rfc3339(),
        stable_tag: manifest.stable.tag.clone(),
        testing_tag: manifest.testing.as_ref().map(|b| b.tag.clone()),
        selected: selected.map(|sel| Ut99SelectedBuild {
            tag: sel.build.tag.clone(),
            arch: sel.arch,
            size_bytes: sel.artifact.size_bytes,
            downloads: Ut99FreshDownloads {
                base: manifest.base_game.size_bytes,
                preset: [&sel.build.preset, &sel.build.preset_settings]
                    .into_iter()
                    .flatten()
                    .fold(0, |total: u64, a| total.saturating_add(a.size_bytes)),
                runtime: install::fresh_runtime_bytes(manifest, sel.arch, system_runtime),
                content,
            },
        }),
        up_to_date,
        newer,
    }
}

/// Where an OldUnreal release tag sits in release order: `v469e` before
/// `v469f-rc7` before `v469f-rc8` before `v469f`. `None` for a tag of any
/// other shape, which is then never called newer or older than anything.
fn release_rank(tag: &str) -> Option<(u32, char, u32)> {
    let rest = tag.strip_prefix('v')?;
    let (release, candidate) = match rest.split_once("-rc") {
        Some((release, n)) => (release, n.parse::<u32>().ok()?),
        // A final release comes after every candidate for it.
        None => (rest, u32::MAX),
    };
    let letter = release
        .chars()
        .next_back()
        .filter(char::is_ascii_lowercase)?;
    let number = release[..release.len() - 1].parse::<u32>().ok()?;
    Some((number, letter, candidate))
}

/// Whether this machine can run the 64-bit game build. The one answer both
/// the tab's preview and the installer use, so they can never disagree.
///
/// The launcher is a 64-bit program on every target it ships for, so if it
/// runs, the machine can run 64-bit programs. A 32-bit build of the launcher
/// (none exists) would answer `false` even on 64-bit Windows; if one is ever
/// shipped, this is the place for a real probe (`IsWow64Process2`).
pub(crate) fn machine_64bit() -> bool {
    cfg!(target_pointer_width = "64")
}

/// Fetch and verify the signed UT99 manifest and summarise it for the UT99 tab.
///
/// Any verification failure or transport error is surfaced as a stringified
/// error — the manifest is never partially trusted.
///
/// The content part of the fresh-install sizes may fetch the content index,
/// but only while nothing is installed (and the build has an archive here):
/// with an install, only a size already known for that index is used (a
/// content round verifies it soon after the launcher starts), so a refresh
/// of an installed tab never waits on it.
#[tauri::command]
pub async fn ut99_manifest_status(app: AppHandle) -> Result<Ut99ManifestStatus, String> {
    let (manifest, state) = fetch_verify(&app).await?;
    let machine_64bit = machine_64bit();
    let selected = manifest.select_build(
        state.ut99.testing_channel,
        machine_64bit && !state.ut99.prefer_32bit,
    );
    let may_fetch = selected.is_some() && state.ut99.installed_build.is_none();
    let content = content::fresh_install_bytes(manifest.content.as_ref(), may_fetch).await;
    let system_runtime = selected
        .filter(|sel| sel.arch == Arch::WindowsAmd64)
        .and_then(|_| install::system_runtime());
    Ok(status(
        &manifest,
        &state.ut99,
        machine_64bit,
        system_runtime,
        content,
    ))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use fips205::slh_dsa_sha2_256s as slh;
    use fips205::traits::{SerDes, Signer};
    use minisign::{sign, KeyPair, PublicKeyBox, SignatureBox};
    use ncp_host::InstalledBuild;
    use ncp_manifest::slh_dsa;

    use super::*;

    /// What the two key constants hold until the release keys are made.
    const PLACEHOLDER: &str = "SET_BY_INTEGRATOR_BEFORE_MERGE";

    /// The release keys must be filled in, and must parse, before this tab
    /// ships: a build without them refuses every manifest.
    #[test]
    fn production_keys_are_set() {
        assert_ne!(
            PUBLIC_KEY_B64, PLACEHOLDER,
            "make the UT99 manifest keys and fill in PUBLIC_KEY_B64"
        );
        assert_ne!(
            SLH_DSA_PUBLIC_KEY_B64, PLACEHOLDER,
            "make the UT99 manifest keys and fill in SLH_DSA_PUBLIC_KEY_B64"
        );
        trust_root().expect("the compiled-in UT99 keys must parse");
    }

    /// Neither publisher can sign for the other game.
    #[test]
    fn the_ut99_keys_are_not_the_ut4_keys() {
        assert_ne!(PUBLIC_KEY_B64, crate::trust_root::PUBLIC_KEY_B64);
        assert!(!crate::trust_root::SLH_DSA_PUBLIC_KEYS_B64.contains(&SLH_DSA_PUBLIC_KEY_B64));
    }

    /// A manifest shaped like the first real one: stable 469e (32-bit only),
    /// testing 469f-rc7 (both architectures).
    fn manifest() -> Ut99Manifest {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-15T00:00:00Z",
            "expires_at": "2027-01-15T00:00:00Z",
            "sequence": 7,
            "min_launcher_version": "0.1.0",
            "base_game": {
                "urls": ["https://files.oldunreal.net/UT_GOTY_CD1.ISO"],
                "sha256": "e184984ca88f001c5ddd52035d76cd64e266e26c74975161b5ed72366c74704f",
                "size_bytes": 649633792u64
            },
            "stable": {
                "tag": "v469e",
                "windows_x86": {
                    "url": "https://example.invalid/469e-x86.zip",
                    "sha256": "8c94eb7e990f5480b1fb7bcb1bd15c2512da134dbf01bfa16e7f99f0a8a0ee86",
                    "size_bytes": 106165760u64
                }
            },
            "testing": {
                "tag": "v469f-rc7",
                "windows_amd64": {
                    "url": "https://example.invalid/469f-amd64.zip",
                    "sha256": "b32335f3d37091c3e3b994aa3249372403af8fe6a42b952c30a5ac84a3428114",
                    "size_bytes": 108232989u64
                },
                "windows_x86": {
                    "url": "https://example.invalid/469f-x86.zip",
                    "sha256": "668e09a9bb21ef095e6ed564978ecef4231ac8b6e59a657d25f15586d6a1f8ac",
                    "size_bytes": 111386372u64
                }
            }
        }))
        .expect("test manifest parses")
    }

    fn installed(m: &Ut99Manifest, tag: &str, arch: Arch) -> InstalledBuild {
        let build = if m.stable.tag == tag {
            &m.stable
        } else {
            m.testing.as_ref().unwrap()
        };
        let artifact = match arch {
            Arch::WindowsAmd64 => build.windows_amd64.as_ref(),
            Arch::WindowsX86 => build.windows_x86.as_ref(),
        };
        InstalledBuild {
            tag: tag.to_string(),
            arch,
            sha256: artifact.unwrap().sha256,
        }
    }

    #[test]
    fn stable_player_gets_32bit_469e_and_no_install_is_not_up_to_date() {
        let m = manifest();
        let s = status(&m, &Ut99State::default(), true, None, Some(42));
        assert_eq!(s.sequence, 7);
        assert_eq!(s.expires_at, "2027-01-15T00:00:00+00:00");
        assert_eq!(s.stable_tag, "v469e");
        assert_eq!(s.testing_tag.as_deref(), Some("v469f-rc7"));
        assert_eq!(
            s.selected,
            Some(Ut99SelectedBuild {
                tag: "v469e".to_string(),
                arch: Arch::WindowsX86,
                size_bytes: 106165760,
                downloads: Ut99FreshDownloads {
                    base: 649633792,
                    preset: 0,
                    runtime: 0,
                    content: Some(42),
                },
            })
        );
        assert!(!s.up_to_date);
    }

    /// The fresh-install sizes follow the selected build: its own preset
    /// and settings index, and the runtime files only for the 64-bit build
    /// where the install fetches them by itself.
    #[test]
    fn fresh_downloads_follow_the_selected_build_and_this_machine() {
        let mut m = manifest();
        let artifact = |name: &str, sha256, size_bytes| ncp_manifest::ut99::Artifact {
            url: format!("https://example.invalid/{name}"),
            sha256,
            size_bytes,
        };
        let byte = |b: u8| ncp_manifest::Sha256Digest::from_bytes([b; 32]);
        let approved = ncp_manifest::Sha256Digest::from_hex(
            ncp_host::ut99::vcruntime::APPROVED_RUNTIME_FILES[0],
        )
        .unwrap();
        let testing = m.testing.as_mut().unwrap();
        testing.preset = Some(artifact("preset.zip", byte(1), 1_000));
        testing.preset_settings = Some(artifact("settings.json", byte(2), 200));
        m.vc_runtime_files_amd64 = Some(artifact("vc-runtime.zip", approved, 5_000));
        m.vc_redist_amd64 = Some(artifact("VC_redist.x64.exe", byte(3), 25_000_000));

        let on = |m: &Ut99Manifest, testing_channel, prefer_32bit, system| {
            let state = Ut99State {
                testing_channel,
                prefer_32bit,
                ..Ut99State::default()
            };
            let sel = status(m, &state, true, system, None).selected.unwrap();
            (sel.arch, sel.downloads)
        };
        let wine = Some(RuntimeState::WineBuiltin);

        let (arch, d) = on(&m, true, false, wine);
        assert_eq!(arch, Arch::WindowsAmd64);
        assert_eq!(
            d,
            Ut99FreshDownloads {
                base: 649633792,
                preset: 1_200,
                runtime: 5_000,
                content: None,
            }
        );
        // A missing or old runtime downloads the installer, but only
        // when this launcher trusts the digest in the manifest.
        let missing = Some(RuntimeState::Missing);
        assert_eq!(on(&m, true, false, missing).1.runtime, 0);
        let digest = ncp_host::ut99::vcruntime::APPROVED_INSTALLERS[0];
        let installer = ncp_manifest::Sha256Digest::from_hex(digest).unwrap();
        m.vc_redist_amd64 = Some(artifact("VC_redist.x64.exe", installer, 25_000_000));
        for system in [missing, Some(RuntimeState::TooOld)] {
            assert_eq!(on(&m, true, false, system).1.runtime, 25_000_000);
        }
        for system in [Some(RuntimeState::Ok), None] {
            assert_eq!(on(&m, true, false, system).1.runtime, 0, "{system:?}");
        }
        // The 32-bit build of the same release needs no runtime; the preset
        // serves both architectures.
        let (arch, d) = on(&m, true, true, wine);
        assert_eq!(arch, Arch::WindowsX86);
        assert_eq!((d.preset, d.runtime), (1_200, 0));
        // Stable has no preset of its own.
        assert_eq!(on(&m, false, false, wine).1.preset, 0);

        // A runtime zip this launcher would not unpack is never fetched.
        m.vc_runtime_files_amd64 = Some(artifact("vc-runtime.zip", byte(4), 5_000));
        assert_eq!(on(&m, true, false, wine).1.runtime, 0);
        m.vc_runtime_files_amd64 = None;
        assert_eq!(on(&m, true, false, wine).1.runtime, 0);
    }

    #[test]
    fn testing_player_on_64bit_machine_gets_amd64() {
        let m = manifest();
        let state = Ut99State {
            testing_channel: true,
            ..Ut99State::default()
        };
        let sel = status(&m, &state, true, None, None).selected.unwrap();
        assert_eq!(
            (sel.tag.as_str(), sel.arch),
            ("v469f-rc7", Arch::WindowsAmd64)
        );
    }

    #[test]
    fn prefer_32bit_or_32bit_machine_gets_x86() {
        let m = manifest();
        let prefer = Ut99State {
            testing_channel: true,
            prefer_32bit: true,
            ..Ut99State::default()
        };
        assert_eq!(
            status(&m, &prefer, true, None, None).selected.unwrap().arch,
            Arch::WindowsX86
        );
        let testing = Ut99State {
            testing_channel: true,
            ..Ut99State::default()
        };
        assert_eq!(
            status(&m, &testing, false, None, None)
                .selected
                .unwrap()
                .arch,
            Arch::WindowsX86
        );
    }

    #[test]
    fn up_to_date_only_when_installed_digest_matches_selection() {
        let m = manifest();
        let mut state = Ut99State {
            testing_channel: true,
            installed_build: Some(installed(&m, "v469f-rc7", Arch::WindowsAmd64)),
            ..Ut99State::default()
        };
        assert!(status(&m, &state, true, None, None).up_to_date);
        // Same release, other architecture selected: an update is due.
        state.prefer_32bit = true;
        assert!(!status(&m, &state, true, None, None).up_to_date);
        // Switching back to stable: also due.
        state.prefer_32bit = false;
        state.testing_channel = false;
        assert!(!status(&m, &state, true, None, None).up_to_date);
    }

    #[test]
    fn release_order_follows_oldunreal_tags() {
        let rank = |t| release_rank(t).unwrap();
        assert!(rank("v469e") < rank("v469f-rc7"));
        assert!(rank("v469f-rc7") < rank("v469f-rc8"));
        assert!(rank("v469f-rc8") < rank("v469f-rc10"));
        assert!(rank("v469f-rc10") < rank("v469f"));
        assert!(rank("v469f") < rank("v470a-rc1"));
        for odd in [
            "",
            "469f",
            "v469",
            "vf",
            "v469f-rc",
            "v469f-rcx",
            "v469F",
            "latest",
        ] {
            assert_eq!(release_rank(odd), None, "{odd}");
        }
    }

    /// "Update" is said only for a later release. The cause is never guessed.
    /// Only the tags are judged here; whether a change is due at all is the
    /// digest's business (`up_to_date`).
    #[test]
    fn newer_only_for_a_later_release() {
        let m = manifest();
        let on = |tag: &str, arch, testing| {
            let mut build = installed(&m, "v469f-rc7", Arch::WindowsAmd64);
            build.tag = tag.to_owned();
            build.arch = arch;
            let state = Ut99State {
                testing_channel: testing,
                installed_build: Some(build),
                ..Ut99State::default()
            };
            status(&m, &state, true, None, None)
        };
        // Installed 469e, testing selects RC7.
        assert!(on("v469e", Arch::WindowsX86, true).newer);
        // The community rolled back: installed RC8, the manifest offers RC7.
        assert!(!on("v469f-rc8", Arch::WindowsAmd64, true).newer);
        // Unticking the testing box selects the older 469e.
        assert!(!on("v469f-rc7", Arch::WindowsAmd64, false).newer);
        // Same release: the other architecture, or a re-issued archive.
        assert!(!on("v469f-rc7", Arch::WindowsX86, true).newer);
        // A tag this launcher cannot read.
        assert!(!on("nightly", Arch::WindowsAmd64, true).newer);
        // Nothing installed.
        assert!(!status(&m, &Ut99State::default(), true, None, None).newer);
    }

    // ---------- applying a fetched manifest to the state file ----------

    /// Throwaway keys of both kinds, made the way the manifest crate's tests
    /// make theirs.
    struct TestKeys {
        keypair: KeyPair,
        slh_secret: slh::PrivateKey,
        trust: TrustRoot,
    }

    fn fresh_keys() -> TestKeys {
        let keypair = KeyPair::generate_unencrypted_keypair().expect("keypair generation");
        let pk_box: PublicKeyBox = keypair.pk.to_box().expect("pk to box");
        let minisign = PublicKey::decode(&pk_box.to_string()).expect("pubkey round trip");
        let (slh_public, slh_secret) =
            slh::try_keygen_with_rng(&mut rand_core::OsRng).expect("slh-dsa keygen");
        let slh_public = SlhDsaPublicKey::from_base64(&STANDARD.encode(slh_public.into_bytes()))
            .expect("slh-dsa key round trip");
        TestKeys {
            keypair,
            slh_secret,
            trust: TrustRoot {
                minisign,
                slh_dsa: vec![slh_public],
            },
        }
    }

    /// The test manifest at `sequence`, serialised and signed both ways: what
    /// a fetch returns.
    fn fetched(keys: &TestKeys, sequence: u64) -> (Vec<u8>, ManifestSignatures) {
        let mut m = manifest();
        m.sequence = sequence;
        let json = serde_json::to_vec(&m).unwrap();
        let minisig: SignatureBox = sign(None, &keys.keypair.sk, Cursor::new(&json), None, None)
            .expect("signing should not fail");
        let slh_sig = keys
            .slh_secret
            .try_sign_with_rng(&mut rand_core::OsRng, &json, slh_dsa::CONTEXT, true)
            .expect("slh-dsa signing should not fail");
        let signatures = ManifestSignatures {
            minisig: minisig.into_string(),
            slh_dsa: format!("{}\n{}\n", slh_dsa::ALGORITHM, STANDARD.encode(slh_sig)),
        };
        (json, signatures)
    }

    fn apply(
        path: &Path,
        keys: &TestKeys,
        (json, signatures): &(Vec<u8>, ManifestSignatures),
    ) -> Result<(Ut99Manifest, LauncherState), String> {
        // Inside the test manifest's validity window.
        let now: DateTime<Utc> = "2026-12-20T00:00:00Z".parse().unwrap();
        apply_manifest(
            path,
            json,
            signatures,
            &keys.trust,
            now,
            &Version::new(1, 0, 0),
        )
    }

    fn on_disk(path: &Path) -> LauncherState {
        ncp_host::state::read(path)
            .unwrap()
            .expect("state file exists")
    }

    /// Two checks overlap and the newer one finishes first: the older one is
    /// rejected instead of writing its lower floor back.
    #[test]
    fn an_older_check_finishing_last_does_not_lower_the_floor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let keys = fresh_keys();
        // Both fetched before either is applied.
        let (five, six) = (fetched(&keys, 5), fetched(&keys, 6));

        let (_, state) = apply(&path, &keys, &six).unwrap();
        assert_eq!(state.ut99.highest_manifest_sequence, 6);
        let err = apply(&path, &keys, &five).unwrap_err();
        let too_old = ncp_manifest::Error::SequenceTooOld { got: 5, minimum: 6 };
        assert_eq!(err, too_old.to_string());
        assert_eq!(on_disk(&path).ut99.highest_manifest_sequence, 6);
    }

    /// What other commands save while the fetch runs survives the apply; only
    /// the UT99 floor changes.
    #[test]
    fn a_change_saved_during_the_fetch_survives() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let keys = fresh_keys();
        let mut before = LauncherState::default();
        before.ut99.highest_manifest_sequence = 3;
        ncp_host::state::write(&path, &before).unwrap();

        // The fetch starts; meanwhile the player turns on the testing box and a
        // UT4 check advances the UT4 floor.
        let seven = fetched(&keys, 7);
        let mut during = on_disk(&path);
        during.ut99.testing_channel = true;
        during.highest_manifest_sequence = 40;
        ncp_host::state::write(&path, &during).unwrap();

        // Then the fetch completes.
        let (_, returned) = apply(&path, &keys, &seven).unwrap();
        let mut expected = during;
        expected.ut99.highest_manifest_sequence = 7;
        assert_eq!(on_disk(&path), expected);
        assert_eq!(returned, expected);
    }

    /// Re-fetching the manifest already accepted is fine and writes nothing.
    #[test]
    fn an_equal_sequence_is_accepted_without_a_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let keys = fresh_keys();
        // Compact JSON, unlike the launcher's pretty-printed writes, so any
        // rewrite would change the bytes.
        let before = br#"{"ut99":{"highest_manifest_sequence":7}}"#;
        std::fs::write(&path, before).unwrap();

        let (m, state) = apply(&path, &keys, &fetched(&keys, 7)).unwrap();
        assert_eq!(m.sequence, 7);
        assert_eq!(state.ut99.highest_manifest_sequence, 7);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// The first check on a fresh machine creates the state file, and its
    /// directory, with the floor set.
    #[test]
    fn a_first_run_creates_the_state_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app-data").join("state.json");
        let keys = fresh_keys();

        let (_, returned) = apply(&path, &keys, &fetched(&keys, 3)).unwrap();
        let mut expected = LauncherState::default();
        expected.ut99.highest_manifest_sequence = 3;
        assert_eq!(on_disk(&path), expected);
        assert_eq!(returned, expected);
    }

    /// A manifest with either signature made by another key is refused and
    /// leaves the state file exactly as it was: the floor does not move.
    #[test]
    fn a_manifest_failing_either_signature_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let before = br#"{"ut99":{"highest_manifest_sequence":3}}"#;
        std::fs::write(&path, before).unwrap();
        let keys = fresh_keys();
        let (json, good) = fetched(&keys, 9);
        // The same bytes, signed by someone else's keys.
        let (_, theirs) = fetched(&fresh_keys(), 9);

        for signatures in [
            ManifestSignatures {
                minisig: theirs.minisig.clone(),
                ..good.clone()
            },
            ManifestSignatures {
                slh_dsa: theirs.slh_dsa.clone(),
                ..good.clone()
            },
        ] {
            assert!(apply(&path, &keys, &(json.clone(), signatures)).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        // The pair as published still applies.
        let (m, _) = apply(&path, &keys, &(json, good)).unwrap();
        assert_eq!(m.sequence, 9);
    }
}

/// Checks against the real, published UT99 manifest, through the launcher's
/// own client and fetch-and-verify code. Ignored by default so CI never
/// depends on it. Run after publishing a manifest, after a change to
/// `ncp_net`'s client, and before releasing a launcher:
///
/// ```text
/// cargo test -p netcodeplus-launcher --features ut99 --lib ut99::live_manifest -- --ignored --nocapture
/// ```
#[cfg(test)]
mod live_manifest {
    use super::fetch_verify_at;

    #[test]
    #[ignore = "needs the network and the published UT99 manifest"]
    fn the_published_ut99_manifest_verifies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let (manifest, state) = tauri::async_runtime::block_on(fetch_verify_at(&path)).unwrap();
        println!(
            "live UT99 manifest seq {} verified; expires {}",
            manifest.sequence, manifest.expires_at
        );
        assert_eq!(state.ut99.highest_manifest_sequence, manifest.sequence);
    }
}
