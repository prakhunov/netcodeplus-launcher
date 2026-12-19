//! Settings PG's servers require, kept by the launcher itself.
//!
//! The one exception to "the launcher never changes a player's ini
//! files by itself": PG's servers refuse other values, so
//! a game started with them would only be kicked. The rules are compiled into
//! the launcher ([`RULES`]); nothing downloaded can add one. The preset's
//! settings index marks the same settings (`"force"`) for display only.
//!
//! [`enforce`] runs with the game closed, right before Play starts it and
//! when the tab opens. It needs no network, so it works offline, on an
//! install of any build, and when the manifest can't be fetched.
//!
//! # Where a rule applies
//!
//! - In `UnrealTournament.ini`, a renderer rule ([`Sections::Renderers`])
//!   covers the section of every renderer the tab offers
//!   ([`tune::RENDERERS`]), whichever one the game uses now (a player can
//!   switch by hand), plus any other `*RenderDevice` section that already has
//!   the key.
//! - In `InstaGibPlus.ini` only when the file exists: InstaGibPlus creates it
//!   when the player first joins a server, and the next Play holds it.
//! - A value that breaks the rule is replaced by PG's; every line of a
//!   repeated key is then one line with PG's value ([`IniDoc::set`]).
//!   Values are compared as the settings check does ([`check::same`]);
//!   `at most` compares numbers, and a value that is not a number breaks it.
//! - A key the section lacks is added only to the sections a rule names in
//!   [`Rule::add_to`]: the renderers known to read it. Elsewhere the game's
//!   own value applies, which PG has not established, so it is left alone.
//! - A section the file lacks is never created: the game writes it with its
//!   own values when it first uses it, and the next Play holds those.
//! - Values that already keep a rule change nothing; a file with nothing to
//!   change is not written.

use super::boundary::Closed;
use super::check::{self, PlayerFiles};
use super::preset::SettingsFile;
use super::tune::{self, Edit, TuneError, When};

/// How a rule holds its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The player's value must be PG's.
    Exact,
    /// A number no higher than PG's; lower is allowed.
    AtMost,
}

impl Kind {
    /// The settings index's `force` value for this kind.
    #[must_use]
    pub fn index_name(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::AtMost => "at_most",
        }
    }

    /// Whether `value` keeps the rule with PG's value `pg`.
    #[must_use]
    pub fn allows(self, value: &str, pg: &str) -> bool {
        match self {
            Self::Exact => check::same(value, pg),
            Self::AtMost => matches!(
                (check::as_number(check::as_read(value)), check::as_number(check::as_read(pg))),
                (Some(v), Some(p)) if v <= p
            ),
        }
    }
}

/// Which sections a rule covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sections {
    /// Every renderer's own section (see the module docs).
    Renderers,
    /// This one section.
    Named(&'static str),
}

/// One setting PG's servers require.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    /// The file it is in.
    pub file: SettingsFile,
    /// The sections it covers.
    pub sections: Sections,
    /// The key.
    pub key: &'static str,
    /// How the value is held.
    pub kind: Kind,
    /// PG's value, written as the preset writes it.
    pub value: &'static str,
    /// The sections that get the key when they lack it.
    pub add_to: &'static [&'static str],
    /// What the tab says when the launcher set it.
    pub sentence: &'static str,
}

/// The renderers known to read `MaxLogTextureSize`, which get the key when
/// their section lacks it. Direct3D 9 for now; PG is establishing the rest.
pub const READS_MAX_LOG_TEXTURE_SIZE: &[&str] = &["D3D9Drv.D3D9RenderDevice"];

/// The rules, in the order the tab lists them.
pub const RULES: [Rule; 3] = [
    Rule {
        file: SettingsFile::UnrealTournament,
        sections: Sections::Renderers,
        key: "LODBias",
        kind: Kind::AtMost,
        value: "0.000000",
        add_to: &[],
        sentence: "Our servers don't allow a blurred texture setting (LODBias above 0).",
    },
    Rule {
        file: SettingsFile::UnrealTournament,
        sections: Sections::Renderers,
        key: "MaxLogTextureSize",
        kind: Kind::Exact,
        value: "8",
        add_to: READS_MAX_LOG_TEXTURE_SIZE,
        sentence: "Our servers require the texture size limit at 8 (MaxLogTextureSize).",
    },
    Rule {
        file: SettingsFile::InstaGibPlus,
        sections: Sections::Named("ClientSettings"),
        key: "bUseOldMouseInput",
        kind: Kind::Exact,
        value: "False",
        add_to: &[],
        sentence:
            "Our servers don't allow InstaGibPlus's old rounded mouse input (bUseOldMouseInput).",
    },
];

/// Whether a built-in rule holds the setting `key` of `section` in `file`.
#[must_use]
pub fn governs(file: SettingsFile, section: &str, key: &str) -> bool {
    RULES.iter().any(|r| {
        r.file == file
            && r.key.eq_ignore_ascii_case(key.trim_ascii())
            && match r.sections {
                Sections::Renderers => check::is_renderer_section(section.trim_ascii()),
                Sections::Named(name) => name.eq_ignore_ascii_case(section.trim_ascii()),
            }
    })
}

/// One value the launcher sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fix {
    /// The rule it keeps.
    pub rule: &'static Rule,
    /// The section, as the file or the launcher spells it.
    pub section: String,
    /// The values the file had, in file order; empty when it lacked the key.
    pub old: Vec<String>,
}

impl Fix {
    /// The edit that writes it.
    #[must_use]
    pub fn edit(&self) -> Edit<'_> {
        Edit {
            file: self.rule.file,
            section: &self.section,
            when: When::Always,
            key: self.rule.key,
            value: self.rule.value.to_string(),
        }
    }
}

/// What has to change in `files` to keep every rule (see the module docs).
#[must_use]
pub fn fixes(files: &PlayerFiles) -> Vec<Fix> {
    RULES
        .iter()
        .flat_map(|rule| {
            let Some(doc) = files.doc(rule.file) else {
                return Vec::new();
            };
            let has_section =
                |name: &str| doc.section_names().any(|s| s.eq_ignore_ascii_case(name));
            let sections: Vec<String> = match rule.sections {
                Sections::Named(name) => vec![name.to_string()],
                Sections::Renderers => {
                    let mut names: Vec<String> =
                        tune::RENDERERS.iter().map(|r| r.id.to_string()).collect();
                    for name in doc.section_names() {
                        let known = names.iter().any(|n| n.eq_ignore_ascii_case(name));
                        if !known
                            && check::is_renderer_section(name)
                            && doc.get(name, rule.key).is_some()
                        {
                            names.push(name.to_string());
                        }
                    }
                    names
                }
            };
            sections
                .into_iter()
                .filter(|section| has_section(section))
                .filter_map(|section| {
                    let old: Vec<String> = doc
                        .get_all(&section, rule.key)
                        .into_iter()
                        .map(|v| v.trim_ascii().to_string())
                        .collect();
                    let breaks = if old.is_empty() {
                        rule.add_to.iter().any(|s| s.eq_ignore_ascii_case(&section))
                    } else {
                        old.iter().any(|v| !rule.kind.allows(v, rule.value))
                    };
                    breaks.then_some(Fix { rule, section, old })
                })
                .collect()
        })
        .collect()
}

/// Read the settings files of the game in use and set every value a rule
/// needs, each file written once and only when something changed; read and
/// written inside the boundary (`inside`), through [`tune::apply`]. Returns
/// what it set.
///
/// A file a rule covers that is damaged ([`PlayerFiles::damaged`]) reads as
/// empty, which would look like nothing to change: it is refused instead,
/// before anything is written, and its bytes stay as they are.
///
/// # Errors
///
/// [`TuneError::Damaged`] for such a file, [`TuneError::Io`] when a file
/// can't be read or written, or another [`tune::apply`] error; nothing is
/// then written to the file it was about.
pub fn enforce(inside: &Closed<'_>) -> Result<Vec<Fix>, TuneError> {
    let system = inside.game().join("System");
    let files = PlayerFiles::load(&system).map_err(|source| TuneError::Io {
        action: "read",
        path: system.clone(),
        source,
    })?;
    if let Some(file) = files
        .damaged()
        .into_iter()
        .find(|file| RULES.iter().any(|rule| rule.file == *file))
    {
        return Err(TuneError::Damaged { file: file.name() });
    }
    let fixes = fixes(&files);
    if !fixes.is_empty() {
        let edits: Vec<Edit<'_>> = fixes.iter().map(Fix::edit).collect();
        tune::apply(inside, &edits)?;
    }
    Ok(fixes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ut99::boundary::testing::{guarded_system, System};

    /// [`enforce`] inside a test guard of the game whose `System` is `system`.
    fn enforce_in(system: &std::path::Path) -> Result<Vec<Fix>, TuneError> {
        guarded_system(system, enforce)
    }
    use std::fs;
    use std::path::PathBuf;

    fn system(game: &str, igplus: Option<&str>) -> System {
        let dir = System::new();
        fs::write(dir.path().join("UnrealTournament.ini"), game).unwrap();
        fs::write(
            dir.path().join("User.ini"),
            "[Engine.PlayerPawn]\r\nBob=0\r\n",
        )
        .unwrap();
        if let Some(text) = igplus {
            fs::write(dir.path().join("InstaGibPlus.ini"), text).unwrap();
        }
        dir
    }

    fn read(dir: &System, name: &str) -> String {
        fs::read_to_string(dir.path().join(name)).unwrap()
    }

    fn summary(fixes: &[Fix]) -> Vec<String> {
        fixes
            .iter()
            .map(|f| format!("[{}] {} {:?}", f.section, f.rule.key, f.old))
            .collect()
    }

    /// Every renderer section as the preset writes it, rules kept.
    const KEPT: &str = "[Engine.Engine]\r\nGameRenderDevice=D3D11Drv.D3D11RenderDevice\r\n\r\n\
        [D3D11Drv.D3D11RenderDevice]\r\nLODBias=0.000000\r\n\r\n\
        [VulkanDrv.VulkanRenderDevice]\r\nLODBias=0.000000\r\n\r\n\
        [OpenGLDrv.OpenGLRenderDevice]\r\nLODBias=0.000000\r\n\r\n\
        [D3D9Drv.D3D9RenderDevice]\r\nLODBias=0.000000\r\nMaxLogTextureSize=8\r\n\r\n\
        [XOpenGLDrv.XOpenGLRenderDevice]\r\nLODBias=0.000000\r\n";

    const IGPLUS_KEPT: &str = "[ClientSettings]\r\nbUseOldMouseInput=False\r\n";

    /// A damaged file a rule covers is refused before anything is written,
    /// whichever one it is, and keeps its bytes; a damaged file no rule
    /// covers does not stop the rules.
    #[test]
    fn a_damaged_file_is_refused_and_kept_byte_for_byte() {
        // A UTF-16 BOM with an unpaired surrogate after it.
        let damaged: &[u8] = b"\xFF\xFE[\x00A\x00]\x00\r\x00\n\x00X\x00=\x00\x00\xD8\r\x00\n\x00";
        let breaks = KEPT.replacen("LODBias=0.000000", "LODBias=2", 1);
        for name in ["UnrealTournament.ini", "InstaGibPlus.ini"] {
            let dir = system(
                &breaks,
                Some("[ClientSettings]\r\nbUseOldMouseInput=True\r\n"),
            );
            fs::write(dir.path().join(name), damaged).unwrap();
            let before: Vec<Vec<u8>> = ["UnrealTournament.ini", "InstaGibPlus.ini"]
                .iter()
                .map(|f| fs::read(dir.path().join(f)).unwrap())
                .collect();
            let err = enforce_in(dir.path()).unwrap_err();
            assert!(
                matches!(err, TuneError::Damaged { file } if file == name),
                "{err}"
            );
            let after: Vec<Vec<u8>> = ["UnrealTournament.ini", "InstaGibPlus.ini"]
                .iter()
                .map(|f| fs::read(dir.path().join(f)).unwrap())
                .collect();
            assert_eq!(after, before, "{name}");
        }
        let dir = system(&breaks, None);
        fs::write(dir.path().join("User.ini"), damaged).unwrap();
        assert_eq!(enforce_in(dir.path()).unwrap().len(), 1);
        assert_eq!(read(&dir, "UnrealTournament.ini"), KEPT);
        assert_eq!(fs::read(dir.path().join("User.ini")).unwrap(), damaged);
    }

    #[test]
    fn values_that_keep_the_rules_change_no_byte() {
        let lower = KEPT.replacen("LODBias=0.000000", "LODBias=-1.5", 1);
        let spelled = IGPLUS_KEPT.replace("False", " false ");
        for (game, igplus) in [(KEPT, IGPLUS_KEPT), (lower.as_str(), spelled.as_str())] {
            let dir = system(game, Some(igplus));
            let before: Vec<_> = ["UnrealTournament.ini", "User.ini", "InstaGibPlus.ini"]
                .iter()
                .map(|n| fs::read(dir.path().join(n)).unwrap())
                .collect();
            assert_eq!(enforce_in(dir.path()).unwrap(), []);
            let after: Vec<_> = ["UnrealTournament.ini", "User.ini", "InstaGibPlus.ini"]
                .iter()
                .map(|n| fs::read(dir.path().join(n)).unwrap())
                .collect();
            assert_eq!(before, after);
        }
    }

    /// A value in quotes with blanks after it is read as the game reads it
    /// (blanks off, then the quotes): `LODBias="-1"` followed by two spaces
    /// is -1, which the rule allows, so no byte of any file changes.
    #[test]
    fn a_quoted_allowed_value_with_blanks_after_it_changes_no_byte() {
        let game = KEPT.replacen("LODBias=0.000000", "LODBias=\"-1\"  ", 1);
        let igplus = IGPLUS_KEPT.replace("False", "\"False\"\t");
        let dir = system(&game, Some(&igplus));
        let files = PlayerFiles::load(dir.path()).unwrap();
        assert_eq!(fixes(&files), []);
        assert_eq!(enforce_in(dir.path()).unwrap(), []);
        assert_eq!(read(&dir, "UnrealTournament.ini"), game);
        assert_eq!(read(&dir, "InstaGibPlus.ini"), igplus);
        // A quoted value that breaks the rule is still replaced.
        let dir = system(
            &KEPT.replacen("LODBias=0.000000", "LODBias=\"2\"  ", 1),
            None,
        );
        assert_eq!(
            summary(&enforce_in(dir.path()).unwrap()),
            ["[D3D11Drv.D3D11RenderDevice] LODBias [\"2\"]"]
        );
        assert_eq!(read(&dir, "UnrealTournament.ini"), KEPT);
    }

    #[test]
    fn at_most_allows_lower_and_equal_and_replaces_higher_and_non_numbers() {
        for (value, breaks) in [
            ("-1", false),
            ("0", false),
            ("0.000000", false),
            ("0.5", true),
            ("2", true),
            ("sharp", true),
            ("", true),
        ] {
            assert_eq!(!Kind::AtMost.allows(value, "0.000000"), breaks, "{value:?}");
        }
        assert!(Kind::Exact.allows("8", "8"));
        assert!(Kind::Exact.allows("8.0", "8"));
        assert!(!Kind::Exact.allows("7", "8"));
        assert!(!Kind::Exact.allows("9", "8"));
        assert!(Kind::Exact.allows("FALSE", "False"));
        assert!(!Kind::Exact.allows("True", "False"));
    }

    /// The no-network case of Play: no index anywhere, two renderer sections
    /// with a positive LODBias and IG+'s old mouse input on. All of it is
    /// set before the game starts.
    #[test]
    fn positive_lodbias_in_two_renderers_and_old_mouse_input_are_fixed() {
        let game = KEPT
            .replace(
                "[VulkanDrv.VulkanRenderDevice]\r\nLODBias=0.000000",
                "[VulkanDrv.VulkanRenderDevice]\r\nLODBias=1.000000",
            )
            .replace(
                "[XOpenGLDrv.XOpenGLRenderDevice]\r\nLODBias=0.000000",
                "[XOpenGLDrv.XOpenGLRenderDevice]\r\nLODBias=blurry",
            );
        let dir = system(
            &game,
            Some("[ClientSettings]\r\nbUseOldMouseInput=True\r\nFoo=1\r\n"),
        );
        let fixes = enforce_in(dir.path()).unwrap();
        assert_eq!(
            summary(&fixes),
            [
                "[VulkanDrv.VulkanRenderDevice] LODBias [\"1.000000\"]",
                "[XOpenGLDrv.XOpenGLRenderDevice] LODBias [\"blurry\"]",
                "[ClientSettings] bUseOldMouseInput [\"True\"]",
            ]
        );
        assert_eq!(read(&dir, "UnrealTournament.ini"), KEPT);
        assert_eq!(
            read(&dir, "InstaGibPlus.ini"),
            "[ClientSettings]\r\nbUseOldMouseInput=False\r\nFoo=1\r\n"
        );
        // Nothing left to do: the next run writes nothing.
        assert_eq!(enforce_in(dir.path()).unwrap(), []);
    }

    #[test]
    fn every_renderer_section_is_held_and_an_unknown_one_only_with_the_key() {
        let game = format!(
            "{KEPT}\r\n[GlideDrv.GlideRenderDevice]\r\nLODBias=3\r\n\r\n\
             [MetalDrv.MetalRenderDevice]\r\nOther=1\r\n\r\n\
             [Engine.Other]\r\nLODBias=9\r\n"
        );
        let game = game.replace("LODBias=0.000000", "LODBias=2");
        let dir = system(&game, None);
        let fixes = enforce_in(dir.path()).unwrap();
        let sections: Vec<&str> = fixes.iter().map(|f| f.section.as_str()).collect();
        assert_eq!(
            sections,
            [
                "D3D11Drv.D3D11RenderDevice",
                "VulkanDrv.VulkanRenderDevice",
                "OpenGLDrv.OpenGLRenderDevice",
                "XOpenGLDrv.XOpenGLRenderDevice",
                "D3D9Drv.D3D9RenderDevice",
                "GlideDrv.GlideRenderDevice",
            ]
        );
        let after = read(&dir, "UnrealTournament.ini");
        assert_eq!(after.matches("LODBias=0.000000").count(), 6);
        // Not a renderer section: left alone; nor is a section with no key.
        assert!(after.contains("[Engine.Other]\r\nLODBias=9"));
        assert!(after.contains("[MetalDrv.MetalRenderDevice]\r\nOther=1\r\n"));
        // ICBIND's section is not in the file and is not made up.
        assert!(!after.contains("ICBINDx11"));
    }

    #[test]
    fn a_missing_key_is_added_only_where_a_renderer_is_known_to_read_it() {
        let game = KEPT.replace("MaxLogTextureSize=8\r\n", "").replace(
            "[D3D11Drv.D3D11RenderDevice]\r\nLODBias=0.000000\r\n",
            "[D3D11Drv.D3D11RenderDevice]\r\n",
        );
        let dir = system(&game, Some("[ClientSettings]\r\nFoo=1\r\n"));
        let fixes = enforce_in(dir.path()).unwrap();
        // D3D9 gets MaxLogTextureSize; D3D11's missing LODBias (at most, no
        // known default), the other renderers' MaxLogTextureSize and IG+'s
        // missing bUseOldMouseInput stay as they are.
        assert_eq!(
            summary(&fixes),
            ["[D3D9Drv.D3D9RenderDevice] MaxLogTextureSize []"]
        );
        let after = read(&dir, "UnrealTournament.ini");
        assert!(after
            .contains("[D3D9Drv.D3D9RenderDevice]\r\nLODBias=0.000000\r\nMaxLogTextureSize=8\r\n"));
        assert!(after.contains("[D3D11Drv.D3D11RenderDevice]\r\n\r\n"));
        assert_eq!(
            read(&dir, "InstaGibPlus.ini"),
            "[ClientSettings]\r\nFoo=1\r\n"
        );
        // A D3D9 section the file lacks is not created for it.
        let dir = system(
            &KEPT.replace(
                "[D3D9Drv.D3D9RenderDevice]\r\nLODBias=0.000000\r\nMaxLogTextureSize=8\r\n",
                "",
            ),
            None,
        );
        assert_eq!(enforce_in(dir.path()).unwrap(), []);
    }

    #[test]
    fn maxlogtexturesize_present_in_any_renderer_must_be_8() {
        let game = KEPT.replace(
            "[OpenGLDrv.OpenGLRenderDevice]\r\nLODBias=0.000000",
            "[OpenGLDrv.OpenGLRenderDevice]\r\nLODBias=0.000000\r\nMaxLogTextureSize=12",
        );
        let game = game.replace("MaxLogTextureSize=8", "MaxLogTextureSize=7");
        let dir = system(&game, None);
        let fixes = enforce_in(dir.path()).unwrap();
        assert_eq!(
            summary(&fixes),
            [
                "[OpenGLDrv.OpenGLRenderDevice] MaxLogTextureSize [\"12\"]",
                "[D3D9Drv.D3D9RenderDevice] MaxLogTextureSize [\"7\"]",
            ]
        );
        let after = read(&dir, "UnrealTournament.ini");
        assert_eq!(after.matches("MaxLogTextureSize=8").count(), 2);
    }

    #[test]
    fn no_instagibplus_file_is_made() {
        let dir = system(KEPT, None);
        assert_eq!(enforce_in(dir.path()).unwrap(), []);
        assert!(!dir.path().join("InstaGibPlus.ini").exists());
    }

    #[test]
    fn a_repeated_key_becomes_one_line_with_pg_s_value() {
        let dir = system(
            KEPT,
            Some("[ClientSettings]\r\nbUseOldMouseInput=False\r\nbUseOldMouseInput=True\r\n"),
        );
        assert_eq!(enforce_in(dir.path()).unwrap().len(), 1);
        assert_eq!(read(&dir, "InstaGibPlus.ini"), IGPLUS_KEPT);
    }

    #[test]
    fn the_rules_govern_only_their_own_keys() {
        assert!(governs(
            SettingsFile::UnrealTournament,
            "D3D11Drv.D3D11RenderDevice",
            "lodbias"
        ));
        assert!(governs(
            SettingsFile::UnrealTournament,
            "GlideDrv.GlideRenderDevice",
            "LODBias"
        ));
        assert!(!governs(
            SettingsFile::UnrealTournament,
            "Engine.Engine",
            "LODBias"
        ));
        assert!(!governs(
            SettingsFile::UnrealTournament,
            "D3D11Drv.D3D11RenderDevice",
            "UseVSync"
        ));
        assert!(governs(
            SettingsFile::InstaGibPlus,
            "ClientSettings",
            "bUseOldMouseInput"
        ));
        assert!(!governs(
            SettingsFile::User,
            "ClientSettings",
            "bUseOldMouseInput"
        ));
    }

    /// An index that marks another key as forced makes the launcher write
    /// nothing: only the built-in rules ever write.
    #[test]
    fn an_index_forcing_another_key_causes_no_write() {
        let json = serde_json::json!({
            "schema": 1, "build": "v469f-rc7",
            "files": [{ "file": "UnrealTournament.ini", "sections": [{
                "section": "D3D11Drv.D3D11RenderDevice", "settings": [
                    { "key": "UseVSync", "value": "True", "comment": [], "group": 1,
                      "disabled": false, "visible": true, "force": "exact" }
                ]}]}]
        })
        .to_string();
        let index = check::parse_index(json.as_bytes(), "v469f-rc7", None).unwrap();
        assert_eq!(index.forced.len(), 1);
        assert!(index.checked.is_empty());
        let game = KEPT.replace(
            "[D3D11Drv.D3D11RenderDevice]\r\n",
            "[D3D11Drv.D3D11RenderDevice]\r\nUseVSync=False\r\n",
        );
        let dir = system(&game, None);
        assert_eq!(enforce_in(dir.path()).unwrap(), []);
        assert_eq!(read(&dir, "UnrealTournament.ini"), game);
    }

    /// The built-in rules and the preset agree: every rule's key is marked
    /// `force` in the built index with the same kind and value in each of
    /// the rule's sections the preset sets, and the index marks nothing
    /// else. Ignored until FragMath's preset carries the markers; run with
    /// `UT99_PRESET_DIR=/tmp/pg-preset cargo test -p ncp-host --features ut99
    /// rules_match -- --ignored`.
    #[test]
    #[ignore = "needs a preset built by FragMath's just launcher-preset-build with force markers"]
    fn rules_match_the_built_preset() {
        let dir = PathBuf::from(
            std::env::var("UT99_PRESET_DIR").unwrap_or_else(|_| "/tmp/pg-preset".into()),
        );
        let tag = std::env::var("UT99_PRESET_BUILD").unwrap_or_else(|_| "v469f-rc7".into());
        let index =
            check::parse_index(&fs::read(dir.join("settings.json")).unwrap(), &tag, None).unwrap();
        for mark in &index.forced {
            let rule = RULES
                .iter()
                .find(|r| {
                    governs(r.file, &mark.section, &mark.key)
                        && r.key.eq_ignore_ascii_case(&mark.key)
                })
                .unwrap_or_else(|| panic!("the index forces {mark:?}, no built-in rule does"));
            assert_eq!(mark.kind, rule.kind.index_name(), "{mark:?}");
            assert!(
                check::same(&mark.value, rule.value),
                "{mark:?} vs {}",
                rule.value
            );
        }
        for rule in &RULES {
            assert!(
                index
                    .forced
                    .iter()
                    .any(|m| m.file == rule.file && m.key.eq_ignore_ascii_case(rule.key)),
                "the index does not mark {} as forced",
                rule.key
            );
        }
        // A launcher-made install keeps every rule as it lands.
        let files = PlayerFiles::load(&dir).unwrap();
        assert_eq!(fixes(&files), []);
    }
}
