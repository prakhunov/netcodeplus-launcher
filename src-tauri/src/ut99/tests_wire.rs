//! The UT99 tab's side of the contract (`tests/wire`, run by
//! `npm run test:wire`) for the commands of this crate: what the backend
//! sends the tab is made here from the real types, and what the tab sends
//! back is read here as the commands read it. With `NCP_WIRE_WRITE=1` the
//! generated fixture is written instead of compared.

use std::fs;
use std::path::PathBuf;

use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;
use serde::Deserialize;
use serde_json::Value;

use super::install::Ut99Offer;
use super::mouse::{Ut99MouseBasis, Ut99MouseShared};
use super::{Ut99FreshDownloads, Ut99SelectedBuild};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/wire")
        .join(name)
}

fn read(name: &str) -> Value {
    serde_json::from_str(&fs::read_to_string(fixture(name)).expect("read the fixture"))
        .expect("the fixture is JSON")
}

fn selected() -> Ut99SelectedBuild {
    Ut99SelectedBuild {
        tag: "v469f-rc7".into(),
        arch: Arch::WindowsAmd64,
        sha256: Sha256Digest::from_bytes([0x5e; 32]),
        size_bytes: 31_457_280,
        weak_frame_limiter: true,
        downloads: Ut99FreshDownloads {
            base: 649_633_792,
            preset: 40_960,
            runtime: 25_165_824,
            content: Some(104_857_600),
        },
    }
}

/// The selected build the tab makes its offer from is what the check sends
/// (compared as JSON: a checkout may change the file's line ends).
#[test]
fn the_selected_build_the_tab_reads_is_what_the_backend_sends() {
    let sent = serde_json::to_value(selected()).expect("JSON");
    if std::env::var_os("NCP_WIRE_WRITE").is_some() {
        let text = serde_json::to_string_pretty(&sent).expect("JSON") + "\n";
        fs::write(fixture("selected-build.json"), text).expect("write the fixture");
        return;
    }
    assert_eq!(
        read("selected-build.json"),
        sent,
        "tests/wire/selected-build.json is not what the backend sends; run this test with NCP_WIRE_WRITE=1 to write it"
    );
}

/// The offers the tab sends (`offers.json`) are the selected build and
/// files only, as Install, Update and Clean reinstall read them.
#[test]
fn the_offers_the_tab_sends_are_read_as_offers() {
    let offers = read("offers.json");
    let build: Ut99Offer = serde_json::from_value(offers["build"].clone()).expect("an offer");
    let sel = selected();
    assert_eq!(
        build,
        Ut99Offer::Build {
            tag: sel.tag,
            arch: sel.arch,
            sha256: sel.sha256,
        }
    );
    let files: Ut99Offer = serde_json::from_value(offers["files"].clone()).expect("an offer");
    assert_eq!(files, Ut99Offer::Files);
}

/// The arguments of `ut99_set_mouse`, as the command takes them.
#[derive(Deserialize)]
struct SetMouse {
    dpi: Option<u32>,
    cm360: Option<f64>,
    shared: Ut99MouseShared,
    shown: Option<Ut99MouseBasis>,
}

/// Each Apply the tab sends (`mouse-apply.json`) is read by the command:
/// the distance and the shared boxes as sent, the basis unchanged.
#[test]
fn the_mouse_apply_the_tab_sends_is_read_by_the_command() {
    let cases = read("mouse-apply.json");
    let cases = cases["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 4);
    for case in cases {
        let call = &case["call"];
        assert_eq!(call["command"], "ut99_set_mouse");
        let args = &call["args"];
        let set: SetMouse = serde_json::from_value(args.clone())
            .unwrap_or_else(|e| panic!("{}: {e}", case["name"]));
        assert_eq!(set.dpi.map(u64::from), args["dpi"].as_u64());
        assert_eq!(set.cm360, args["cm360"].as_f64());
        assert_eq!(set.shared.fov, args["shared"]["fov"].as_f64());
        assert_eq!(set.shared.turn_speed, args["shared"]["turnSpeed"].as_f64());
        assert_eq!(set.shared.look_speed, args["shared"]["lookSpeed"].as_f64());
        assert_eq!(
            serde_json::to_value(&set.shown).expect("JSON"),
            args["shown"]
        );
        // No value sent under a name the command doesn't read.
        let sent = args["shared"].as_object().expect("shared");
        let got = [set.shared.fov, set.shared.turn_speed, set.shared.look_speed];
        assert_eq!(
            sent.values().filter(|v| !v.is_null()).count(),
            got.iter().flatten().count(),
            "{}",
            case["name"]
        );
    }
}
