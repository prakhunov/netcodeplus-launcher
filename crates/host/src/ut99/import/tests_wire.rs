//! The UT99 tab's side of the contract (`tests/wire`, run by
//! `npm run test:wire`): what the backend sends the tab is made here from
//! the real types, and what the tab sends back is read here as the commands
//! read it. With `NCP_WIRE_WRITE=1` the generated fixtures are written
//! instead of compared.

use std::fs;
use std::path::PathBuf;

use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;
use serde::Deserialize;
use serde_json::Value;

use super::apply::{choose, Pick};
use super::plan::{Entry, GroupView, Preview, Question, Row};
use super::policy::Group;
use crate::ut99::switch::PreviousBuild;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/wire")
        .join(name)
}

/// `value` is the committed fixture `name`, compared as JSON (a checkout
/// may change its line ends).
fn generated(name: &str, value: &Value) {
    let path = fixture(name);
    if std::env::var_os("NCP_WIRE_WRITE").is_some() {
        let text = serde_json::to_string_pretty(value).expect("JSON") + "\n";
        fs::write(&path, text).expect("write the fixture");
        return;
    }
    let committed: Value =
        serde_json::from_str(&fs::read_to_string(&path).expect("read the fixture"))
            .expect("the fixture is JSON");
    assert_eq!(
        &committed,
        value,
        "{} is not what the backend sends; run this test with NCP_WIRE_WRITE=1 to write it",
        path.display()
    );
}

fn entry(section: &str, key: &str, now: &str, yours: &str) -> Entry {
    Entry {
        file: "User.ini".into(),
        section: section.into(),
        key: key.into(),
        now: Some(now.into()),
        old: Some(yours.into()),
        yours: yours.into(),
    }
}

/// A list with a question whose key is not its text, and a row without one.
fn preview() -> Preview {
    let row = |id: &str, label: &str, entries: Vec<Entry>, question: Option<Question>| Row {
        id: id.into(),
        group: Group::CrosshairHud,
        label: label.into(),
        unit: false,
        entries,
        ticked: true,
        note: None,
        packs: Vec::new(),
        left_out: Vec::new(),
        lines: Vec::new(),
        question,
    };
    let crosshair = row(
        "Engine.HUD/Crosshair",
        "Crosshair",
        vec![entry("Engine.HUD", "Crosshair", "9", "4")],
        Some(Question {
            text: "Use the crosshair from your other UT99?".into(),
            no_label: Some("Use PG's crosshair".into()),
            no: vec![entry("Engine.HUD", "Crosshair", "9", "9")],
            no_line: "PG's crosshair is kept.".into(),
            with: Vec::new(),
            key: "crosshair-question-key-1".into(),
        }),
    );
    let opacity = row(
        "Botpack.ChallengeHUD/Opacity",
        "HUD opacity",
        vec![entry("Botpack.ChallengeHUD", "Opacity", "16", "12")],
        None,
    );
    Preview {
        source: "C:\\UnrealTournament".into(),
        found: vec!["User.ini".into()],
        unread: Vec::new(),
        digest: "c0ffee".into(),
        groups: vec![GroupView {
            group: Group::CrosshairHud,
            label: "Crosshair and HUD",
            rows: vec![crosshair, opacity],
            notes: Vec::new(),
        }],
        kept: Vec::new(),
        demos: false,
    }
}

#[test]
fn the_list_the_tab_reads_is_what_the_backend_sends() {
    generated(
        "import-preview.json",
        &serde_json::to_value(preview()).expect("JSON"),
    );
}

/// One case of `import-picks.json`: the rows the tab sends for its ticks
/// and answers (`ticked`, `answers`: read by the tab's test only).
#[derive(Deserialize)]
struct PickCase {
    name: String,
    picks: Vec<Pick>,
}

#[test]
fn the_rows_the_tab_sends_are_taken_by_import() {
    let text = fs::read_to_string(fixture("import-picks.json")).expect("read the fixture");
    let cases: Vec<PickCase> = serde_json::from_str(&text).expect("the tab's rows");
    let p = preview();
    let crosshair = &p.groups[0].rows[0];
    let question = crosshair.question.as_ref().expect("a question");
    assert_eq!(cases.len(), 4);
    for case in &cases {
        let choice =
            choose(&p, &case.picks).unwrap_or_else(|e| panic!("{}: refused: {e:?}", case.name));
        let written = |id: &str| {
            choice
                .rows
                .iter()
                .find(|c| c.row.id == id)
                .map(|c| c.entries)
        };
        match case.name.as_str() {
            "yes" => assert_eq!(written(&crosshair.id), Some(crosshair.entries.as_slice())),
            "no" => assert_eq!(written(&crosshair.id), Some(question.no.as_slice())),
            "unanswered" => {
                assert_eq!(written(&crosshair.id), None);
                assert!(choice.unanswered);
            }
            "no question" => {
                assert_eq!(choice.rows.len(), 1);
                assert!(case.picks.iter().all(|p| p.answer.is_none()));
            }
            other => panic!("unknown case {other}"),
        }
    }
}

#[test]
fn the_previous_build_the_tab_sends_back_is_what_the_backend_sends() {
    generated(
        "previous-build.json",
        &serde_json::to_value(PreviousBuild {
            tag: "v469f-rc7".into(),
            arch: Arch::WindowsX86,
            sha256: Sha256Digest::from_bytes([0xab; 32]),
            set_aside_at: Some(1_766_000_000),
            note: Some("set aside 2026-12-18 by Repair".into()),
            tree: Some("volume 2a7f, file 00c4".into()),
        })
        .expect("JSON"),
    );
}
