//! UT99 tab: trust root and fetch/verify of the signed UT99 manifest.
//!
//! # Trust root
//!
//! The UT99 manifest is signed with its own key, separate from the UT4 trust
//! root in [`crate::trust_root`] on purpose: the two manifests are separate
//! documents with separate publishers, and neither key can sign for the other.
//! A compromise or mistake on one side cannot push builds to the other game.
//!
//! It is an SLH-DSA key, signed with minisign 2, so the detached signature is a
//! `.minisig2` file (about 10.6 KB) rather than the classic `.minisig`. The
//! constant below is the raw base64 form (the second line of the `.pub` file),
//! which [`minisign_verify::PublicKey::from_base64`] parses. Rotating it is a
//! breaking change exactly like the UT4 key: installed launchers trust only the
//! value baked in here.
//!
//! # Trust boundary
//!
//! Same as [`crate::updates`]: the manifest URLs are **untrusted** and the
//! signature is the gate. The verified manifest stays in Rust; the webview gets
//! only the small [`Ut99ManifestStatus`] summary. Fetching and verifying is
//! independent of the UT4 manifest — its own URLs, key and replay floor — so a
//! failure of one never affects the other.

use minisign_verify::PublicKey;
use ncp_host::{LauncherState, Ut99State};
use ncp_manifest::ut99::{Arch, Ut99Manifest};
use serde::Serialize;
use tauri::AppHandle;

use crate::commands::state_path;

/// The UT99 manifest signing public key (minisign 2 / SLH-DSA, base64).
pub const PUBLIC_KEY_B64: &str = "U0w2Qw5aQkSEEZukDlu7hgeGTaIx1m9eh5VIaTdFB5h3AaTFgP4yOMOi";

/// Where the signed UT99 manifest and its detached signature live.
///
/// Hosted by us, not on the launcher's GitHub releases. The host is untrusted
/// regardless; the signature is the gate. Baked into the binary like the key it
/// is paired with.
const MANIFEST_URL: &str = "https://launcher.ut.banko.gg/ut99/manifest.json";
const MANIFEST_SIG_URL: &str = "https://launcher.ut.banko.gg/ut99/manifest.json.minisig2";

/// Parse the compiled-in UT99 public key.
///
/// Infallible in practice: the input is a compile-time constant validated by
/// the `public_key_parses` test.
pub fn public_key() -> PublicKey {
    PublicKey::from_base64(PUBLIC_KEY_B64)
        .expect("compiled-in UT99 public key must be valid base64 minisign key")
}

/// Fetch the UT99 manifest + signature, verify against the UT99 key, and
/// advance the persisted UT99 replay floor.
///
/// Returns the verified [`Ut99Manifest`] together with the persisted
/// [`LauncherState`] (already reflecting the advanced floor). The state file is
/// written only when the floor actually moved.
pub(crate) async fn fetch_verify(app: &AppHandle) -> Result<(Ut99Manifest, LauncherState), String> {
    // Load persisted state for the replay floor. A missing state file is a
    // legitimate first run (floor 0).
    let path = state_path(app)?;
    let mut state = ncp_host::state::read(&path)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let min_sequence = state.ut99.highest_manifest_sequence;

    // Fetch the manifest JSON and its detached signature. Both are small (the
    // SLH-DSA signature is about 10.6 KB, far under the 4 MiB cap); the bounded
    // fetch caps the body so a hostile host cannot stream us gigabytes. The
    // URLs are untrusted — the signature is the gate.
    let client = ncp_net::Client::new().map_err(|e| e.to_string())?;
    let json = ncp_net::fetch_text(&client, MANIFEST_URL, ncp_net::DEFAULT_MAX_MANIFEST_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    let sig = ncp_net::fetch_text(
        &client,
        MANIFEST_SIG_URL,
        ncp_net::DEFAULT_MAX_MANIFEST_BYTES,
    )
    .await
    .map_err(|e| e.to_string())?;

    // Verify signature-first, then all invariants, against the UT99 key.
    // `min_sequence` arms the replay/downgrade defense; the current launcher
    // version arms the min-launcher gate.
    let current_version = semver::Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| format!("launcher version is not valid semver: {e}"))?;
    let manifest = Ut99Manifest::load_and_verify(
        json.as_bytes(),
        &sig,
        &public_key(),
        chrono::Utc::now(),
        &current_version,
        min_sequence,
    )
    .map_err(|e| e.to_string())?;

    // Verified and passed every invariant. Advance the UT99 replay floor and
    // persist, so a later run rejects any lower-sequence replay. Persist only
    // when the floor actually moved — an idempotent re-fetch needs no write.
    if state.ut99.record_manifest_sequence(manifest.sequence) {
        ncp_host::state::write(&path, &state).map_err(|e| e.to_string())?;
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
    /// Download size in bytes.
    pub size_bytes: u64,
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
}

/// Build the UI summary from a verified manifest and the UT99 state.
///
/// `machine_64bit` is whether this machine can run 64-bit programs; the
/// player's `prefer_32bit` choice can only narrow it.
fn status(manifest: &Ut99Manifest, state: &Ut99State, machine_64bit: bool) -> Ut99ManifestStatus {
    let allow_64bit = !state.prefer_32bit && machine_64bit;
    let selected = manifest.select_build(state.testing_channel, allow_64bit);
    let up_to_date = match (selected, &state.installed_build) {
        (Some(sel), Some(installed)) => installed.sha256 == sel.artifact.sha256,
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
        }),
        up_to_date,
    }
}

/// Fetch and verify the signed UT99 manifest and summarise it for the UT99 tab.
///
/// Any verification failure or transport error is surfaced as a stringified
/// error — the manifest is never partially trusted.
#[tauri::command]
pub async fn ut99_manifest_status(app: AppHandle) -> Result<Ut99ManifestStatus, String> {
    let (manifest, state) = fetch_verify(&app).await?;
    // The launcher itself is a 64-bit program on every target we ship, so if
    // it runs, the machine can run 64-bit programs; a 32-bit build of the
    // launcher conservatively assumes it cannot.
    let machine_64bit = cfg!(target_pointer_width = "64");
    Ok(status(&manifest, &state.ut99, machine_64bit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ncp_host::InstalledBuild;

    /// The compiled-in key must parse as a minisign public key, so a bad edit
    /// to the constant fails CI rather than the field.
    #[test]
    fn public_key_parses() {
        let _ = public_key();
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
        let s = status(&m, &Ut99State::default(), true);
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
            })
        );
        assert!(!s.up_to_date);
    }

    #[test]
    fn testing_player_on_64bit_machine_gets_amd64() {
        let m = manifest();
        let state = Ut99State {
            testing_channel: true,
            ..Ut99State::default()
        };
        let sel = status(&m, &state, true).selected.unwrap();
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
            status(&m, &prefer, true).selected.unwrap().arch,
            Arch::WindowsX86
        );
        let testing = Ut99State {
            testing_channel: true,
            ..Ut99State::default()
        };
        assert_eq!(
            status(&m, &testing, false).selected.unwrap().arch,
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
        assert!(status(&m, &state, true).up_to_date);
        // Same release, other architecture selected: an update is due.
        state.prefer_32bit = true;
        assert!(!status(&m, &state, true).up_to_date);
        // Switching back to stable: also due.
        state.prefer_32bit = false;
        state.testing_channel = false;
        assert!(!status(&m, &state, true).up_to_date);
    }
}
