//! The UT99 tab's mouse row: how far the installed game turns per mouse
//! movement (cm/360 at the player's DPI), setting it from a typed cm/360 or
//! from the player's UT4 sensitivity.
//!
//! Everything the turn depends on (sensitivity, field of view, the `MouseX`
//! speed) is read from the installed `User.ini` on every call
//! ([`Ut99Mouse::load`]), never remembered: players change them in the game.
//! Only the DPI is remembered, as `mouse_dpi` of the UT99 state.
//!
//! A write changes the one `MouseSensitivity` line through
//! [`tune::apply`], with the install slot held (no install, update, reset or
//! Play meanwhile) and only while the game is closed: it saves its settings
//! when it closes and would undo the change.
//!
//! UT4 keeps its sensitivity and field of view in a binary profile
//! (`user_profile_*.local`, synced with the player's account) that the
//! launcher does not read, so the player types both.

use std::ops::RangeInclusive;
use std::path::Path;

use ncp_host::sens;
use ncp_host::ut99::ini::IniDoc;
use ncp_host::ut99::mouse::{sensitivity_edit, turn_speed, Ut99Mouse};
use ncp_host::ut99::owner;
use ncp_host::ut99::preset::SettingsFile;
use ncp_host::ut99::switch::game_dir;
use ncp_host::ut99::tune;
use serde::Serialize;
use tauri::AppHandle;

use super::install::{
    game_running, installed_root, InstallSlot, GAME_RUNNING_CHANGE, NOT_INSTALLED,
};
use super::state;

/// The DPI the row takes.
const DPI: RangeInclusive<u32> = 100..=64_000;

/// The cm/360 the row takes.
const CM360: RangeInclusive<f64> = 1.0..=300.0;

/// The UT4 sensitivity the row takes: what UT4's settings menu accepts
/// (0 to 10, and at least 0.05, its stored minimum of 0.0005 times 100).
const UT4_SENSITIVITY: RangeInclusive<f64> = 0.05..=10.0;

/// The UT4 field of view the row takes: UT4's own limits
/// (`FOV_CONFIG_MIN`, `FOV_CONFIG_MAX`).
const UT4_FOV: RangeInclusive<f64> = 80.0..=120.0;

/// The mouse row's state.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Ut99MouseStatus {
    /// The DPI remembered from the last change.
    pub dpi: Option<u32>,
    /// What the installed `User.ini` holds; `None` with no build installed,
    /// or when the turn can't be worked out (`problem`).
    pub now: Option<Ut99MouseNow>,
    /// Why the turn can't be worked out, for the player.
    pub problem: Option<String>,
    /// The mouse speed (`MouseX`'s `Speed=`) when it can be read, also when
    /// something else stops the turn from being worked out.
    pub speed: Option<f64>,
}

/// The installed game's turn, read from its `User.ini` just now.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Ut99MouseNow {
    /// `MouseSensitivity`; `None` when the file has none yet.
    pub sensitivity: Option<f64>,
    /// The field of view the mouse scaling uses.
    pub fov: f64,
    /// cm/360 at `dpi`; `None` without a DPI or a sensitivity.
    pub cm360: Option<f64>,
    /// The DPI `cm360` is for: the one asked about, else the remembered one.
    pub dpi: Option<u32>,
    /// The mouse speed: `Speed=` of `MouseX`.
    pub speed: f64,
    /// Up and down, when they turn at another rate than left and right:
    /// `MouseY`'s speed and their cm/360 at `dpi` (`None` without a DPI or a
    /// sensitivity). The row sets left and right; the ratio stays.
    pub look: Option<Ut99MouseLook>,
}

/// Up and down, when `MouseY`'s speed differs from `MouseX`'s.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Ut99MouseLook {
    /// `MouseY`'s speed (negative when inverted this way).
    pub speed: f64,
    /// cm/360 of up and down at the DPI of the line it belongs to.
    pub cm360: Option<f64>,
}

impl Ut99MouseLook {
    /// Up and down for `m` at `dpi`; `None` when they turn like left and
    /// right.
    fn of(m: &Ut99Mouse, dpi: Option<u32>) -> Option<Self> {
        let speed = m.look_speed.filter(|_| m.look_speed_differs())?;
        Some(Self {
            speed,
            cm360: dpi.and_then(|d| m.look_cm360(f64::from(d)).ok().flatten()),
        })
    }
}

/// What a change did.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Ut99MouseChange {
    /// The row's state after it.
    pub status: Ut99MouseStatus,
    /// One sentence for the player.
    pub message: String,
}

/// What to set the sensitivity from.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    /// A cm/360 at a DPI.
    Cm360 { dpi: u32, cm360: f64 },
    /// UT4's menu sensitivity at its field of view, with the DPI when the
    /// player typed one (only for the message: it cancels out).
    Ut4 {
        sensitivity: f64,
        fov: f64,
        dpi: Option<u32>,
    },
}

impl Target {
    fn dpi(self) -> Option<u32> {
        match self {
            Self::Cm360 { dpi, .. } => Some(dpi),
            Self::Ut4 { dpi, .. } => dpi,
        }
    }

    /// Refuse what the row does not take.
    fn check(self) -> Result<Self, String> {
        if let Some(dpi) = self.dpi() {
            if !DPI.contains(&dpi) {
                return Err(format!(
                    "Type your mouse DPI, from {} to {}.",
                    DPI.start(),
                    DPI.end()
                ));
            }
        }
        match self {
            Self::Cm360 { cm360, .. } if !CM360.contains(&cm360) => Err(format!(
                "Type the centimetres for a full turn, from {} to {}.",
                CM360.start(),
                CM360.end()
            )),
            Self::Ut4 { sensitivity, .. } if !UT4_SENSITIVITY.contains(&sensitivity) => {
                Err(format!(
                    "Type your UT4 sensitivity as UT4's settings show it, from {} to {}.",
                    UT4_SENSITIVITY.start(),
                    UT4_SENSITIVITY.end()
                ))
            }
            Self::Ut4 { fov, .. } if !UT4_FOV.contains(&fov) => Err(format!(
                "Type your UT4 field of view, from {} to {}.",
                UT4_FOV.start(),
                UT4_FOV.end()
            )),
            _ => Ok(self),
        }
    }
}

/// The `System` folder of the installed game, when one is installed in a
/// game the launcher built ([`owner::installed`]).
fn installed_system(state_file: &Path) -> Result<Option<std::path::PathBuf>, String> {
    let ut99 = state::read(state_file)?;
    Ok(ut99
        .install_path
        .filter(|root| ut99.installed_build.is_some() && owner::installed(root).is_ok())
        .map(|root| game_dir(&root).join("System")))
}

/// The row's state, `User.ini` read now; cm/360 at `dpi` when it is one the
/// row takes, else at the remembered DPI.
fn mouse_status(state_file: &Path, dpi: Option<u32>) -> Result<Ut99MouseStatus, String> {
    let remembered = state::read(state_file)?.mouse_dpi;
    let mut status = Ut99MouseStatus {
        dpi: remembered,
        now: None,
        problem: None,
        speed: None,
    };
    let Some(system) = installed_system(state_file)? else {
        return Ok(status);
    };
    let doc = match IniDoc::load(&system.join(SettingsFile::User.name())) {
        Ok(doc) => doc,
        Err(e) => {
            status.problem = Some(format!("Couldn't read your User.ini ({e})."));
            return Ok(status);
        }
    };
    status.speed = turn_speed(&doc).ok();
    match Ut99Mouse::read(&doc) {
        Err(e) => status.problem = Some(e.to_string()),
        Ok(m) => {
            let dpi = dpi.filter(|d| DPI.contains(d)).or(remembered);
            status.now = Some(Ut99MouseNow {
                sensitivity: m.sensitivity,
                fov: m.fov,
                cm360: dpi.and_then(|d| m.cm360(f64::from(d)).ok().flatten()),
                dpi,
                speed: m.turn_speed,
                look: Ut99MouseLook::of(&m, dpi),
            });
        }
    }
    Ok(status)
}

/// What setting the sensitivity from a [`Target`] would do, worked out from
/// `User.ini` as it is now.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Plan {
    /// The target it was worked out for.
    target: Target,
    /// The file's values now.
    now: Ut99Mouse,
    /// The sensitivity to write.
    new: f64,
}

impl Plan {
    /// Read `User.ini` in `system` and work out the sensitivity for `target`
    /// (already [`Target::check`]ed).
    fn make(system: &Path, target: Target) -> Result<Self, String> {
        let now = Ut99Mouse::load(system)
            .map_err(|e| format!("Couldn't read your User.ini ({e})."))?
            .map_err(|e| e.to_string())?;
        let new = match target {
            Target::Cm360 { dpi, cm360 } => now.sensitivity_for(cm360, f64::from(dpi)),
            Target::Ut4 {
                sensitivity, fov, ..
            } => now.sensitivity_from_ut4(sensitivity, fov),
        }
        .map_err(|e| format!("That gives no sensitivity the game can use ({e})."))?;
        Ok(Self { target, now, new })
    }

    /// The value as written, with the game's six decimals.
    fn text(&self) -> String {
        sens::ut99_sensitivity_text(self.new)
    }

    /// The file already holds it: writing changes nothing.
    fn unchanged(&self) -> bool {
        self.now.holds(self.new)
    }

    /// The file's values with the written sensitivity, rounded as the game
    /// keeps it.
    fn written(&self) -> Ut99Mouse {
        Ut99Mouse {
            sensitivity: self.text().parse().ok(),
            ..self.now
        }
    }

    /// cm/360 at the target's DPI of the written value; `None` without a
    /// DPI.
    fn cm360(&self) -> Option<f64> {
        self.written()
            .cm360(f64::from(self.target.dpi()?))
            .ok()
            .flatten()
    }

    /// "1.248845: 44.38 cm/360 at 1600 DPI, mouse speed 1, field of view
    /// 110", with "the same turn as in UT4" for a UT4 target.
    fn summary(&self) -> String {
        let speed = self.now.turn_speed;
        let fov = self.now.fov;
        let turn = match (self.cm360(), self.target.dpi()) {
            (Some(cm), Some(dpi)) => format!("{cm:.2} cm/360 at {dpi} DPI, "),
            _ => String::new(),
        };
        let same_as_ut4 = match self.target {
            Target::Ut4 { .. } => " the same turn as in UT4,",
            Target::Cm360 { .. } => "",
        };
        format!(
            "{}:{same_as_ut4} {turn}mouse speed {speed}, field of view {fov}",
            self.text()
        )
    }
}

/// Set the installed game's sensitivity from `target`, reading `User.ini`
/// right before the write. The caller holds the install slot. Refused while
/// the game runs (`game_running`, looked for only when there is something to
/// write). Remembers the DPI. Returns the sentence for the player.
fn set_mouse(
    state_file: &Path,
    target: Target,
    game_running: impl FnOnce() -> bool,
) -> Result<String, String> {
    let target = target.check()?;
    let (root, _) = installed_root(state_file)?;
    let system = game_dir(&root).join("System");
    if let Some(dpi) = target.dpi() {
        state::update(state_file, |s| s.mouse_dpi = Some(dpi))?;
    }
    let plan = Plan::make(&system, target)?;
    if plan.unchanged() {
        return Ok(format!(
            "Your sensitivity is already {}. Nothing changed.",
            plan.summary()
        ));
    }
    if game_running() {
        return Err(GAME_RUNNING_CHANGE.into());
    }
    tune::apply(&system, &[sensitivity_edit(plan.new)])
        .map_err(|e| format!("couldn't change the setting: {e}"))?;
    Ok(format!("Sensitivity set to {}.", plan.summary()))
}

/// What a change would write, for the row's "After" line.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Ut99MousePreview {
    /// What would be written; `None` when the change would be refused.
    pub after: Option<Ut99MouseAfter>,
    /// Why the change would be refused, in the words the button would use.
    pub refused: Option<String>,
}

/// The sensitivity a change would write and the turn it gives.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Ut99MouseAfter {
    /// The value as it would be written (six decimals).
    pub sensitivity: String,
    /// cm/360 at `dpi`; `None` without a DPI.
    pub cm360: Option<f64>,
    /// The DPI typed, if any.
    pub dpi: Option<u32>,
    /// The field of view read from `User.ini` just now.
    pub fov: f64,
    /// The mouse speed read from `User.ini` just now.
    pub speed: f64,
    /// Up and down with the written value, when they turn at another rate
    /// than left and right.
    pub look: Option<Ut99MouseLook>,
    /// `User.ini` already holds this value: the change would write nothing.
    pub unchanged: bool,
}

/// What [`set_mouse`] would write for `target`, `User.ini` read now. Writes
/// nothing (no state, no ini), takes no slot and works while the game runs.
/// Refusals that need no file come first, in [`set_mouse`]'s order and words.
fn preview(state_file: &Path, target: Target) -> Result<Ut99MousePreview, String> {
    let refused = |why: String| {
        Ok(Ut99MousePreview {
            after: None,
            refused: Some(why),
        })
    };
    let target = match target.check() {
        Ok(t) => t,
        Err(why) => return refused(why),
    };
    let Some(system) = installed_system(state_file)? else {
        return refused(NOT_INSTALLED.into());
    };
    match Plan::make(&system, target) {
        Err(why) => refused(why),
        Ok(plan) => Ok(Ut99MousePreview {
            after: Some(Ut99MouseAfter {
                sensitivity: plan.text(),
                cm360: plan.cm360(),
                dpi: target.dpi(),
                fov: plan.now.fov,
                speed: plan.now.turn_speed,
                look: Ut99MouseLook::of(&plan.written(), target.dpi()),
                unchanged: plan.unchanged(),
            }),
            refused: None,
        }),
    }
}

/// [`set_mouse`] with the install slot held, then the row's state.
fn change(app: &AppHandle, target: Target) -> Result<Ut99MouseChange, String> {
    let slot = InstallSlot::claim()?;
    let path = state::path(app)?;
    let message = set_mouse(&path, target, game_running);
    drop(slot);
    Ok(Ut99MouseChange {
        status: mouse_status(&path, target.dpi())?,
        message: message?,
    })
}

/// The mouse row's state, with the cm/360 at `dpi` (else at the remembered
/// DPI), read from the installed `User.ini` now.
#[tauri::command]
pub fn ut99_mouse(app: AppHandle, dpi: Option<u32>) -> Result<Ut99MouseStatus, String> {
    mouse_status(&state::path(&app)?, dpi)
}

/// Set the installed game's `MouseSensitivity` so a full turn takes `cm360`
/// centimetres at `dpi`, at the field of view and `MouseX` speed its
/// `User.ini` holds now. Remembers `dpi`.
#[tauri::command]
pub fn ut99_set_mouse(app: AppHandle, dpi: u32, cm360: f64) -> Result<Ut99MouseChange, String> {
    change(&app, Target::Cm360 { dpi, cm360 })
}

/// Set the installed game's `MouseSensitivity` to turn as far per mouse
/// movement as UT4 menu sensitivity `sensitivity` at UT4 field of view
/// `fov`. Needs no DPI; `dpi`, when given, is remembered and named in the
/// message.
#[tauri::command]
pub fn ut99_mouse_from_ut4(
    app: AppHandle,
    sensitivity: f64,
    fov: f64,
    dpi: Option<u32>,
) -> Result<Ut99MouseChange, String> {
    change(
        &app,
        Target::Ut4 {
            sensitivity,
            fov,
            dpi,
        },
    )
}

/// What [`ut99_set_mouse`] would write now, without writing anything.
#[tauri::command]
pub fn ut99_preview_mouse(
    app: AppHandle,
    dpi: u32,
    cm360: f64,
) -> Result<Ut99MousePreview, String> {
    preview(&state::path(&app)?, Target::Cm360 { dpi, cm360 })
}

/// What [`ut99_mouse_from_ut4`] would write now, without writing anything.
#[tauri::command]
pub fn ut99_preview_mouse_from_ut4(
    app: AppHandle,
    sensitivity: f64,
    fov: f64,
    dpi: Option<u32>,
) -> Result<Ut99MousePreview, String> {
    preview(
        &state::path(&app)?,
        Target::Ut4 {
            sensitivity,
            fov,
            dpi,
        },
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;

    use ncp_host::ut99::record::BuildRecord;
    use ncp_host::ut99::state::STATE_FILE;
    use ncp_manifest::ut99::Arch;
    use ncp_manifest::Sha256Digest;

    use super::*;
    use crate::ut99::install::recover_and_sync;

    /// The mouse lines of a launcher-made `User.ini` at FOV 110, speed 1.
    const USER_INI: &str = "[Engine.Input]\r\nMouseX=Axis aMouseX Speed=1.0\r\nMouseY=Axis aMouseY Speed=1.0\r\n\r\n[Engine.PlayerPawn]\r\nDesiredFOV=110.000000\r\nDefaultFOV=110.000000\r\nMouseSensitivity=6.000000\r\nFOVFix=0\r\nDesiredNarrowFOV=110.000000\r\n";

    /// An installed game with `user_ini` as its `User.ini`. Returns (dir,
    /// state file, the ini's path).
    fn installed_with(user_ini: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("UnrealTournament99");
        let system = game_dir(&root).join("System");
        fs::create_dir_all(&system).unwrap();
        BuildRecord {
            tag: "v469f-rc7".to_string(),
            arch: Arch::WindowsAmd64,
            sha256: Sha256Digest::from_bytes([1u8; 32]),
            files: ["System/UnrealTournament.exe".to_string()]
                .into_iter()
                .collect::<BTreeSet<_>>(),
            options: None,
            preset: None,
            clean_install: false,
            settings_from: None,
        }
        .save(&game_dir(&root))
        .unwrap();
        let ini = system.join("User.ini");
        fs::write(&ini, user_ini).unwrap();
        let state_file = dir.path().join(STATE_FILE);
        state::update(&state_file, |s| s.install_path = Some(root.clone())).unwrap();
        recover_and_sync(&state_file, &root).unwrap();
        (dir, state_file, ini)
    }

    fn cm(dpi: u32, cm360: f64) -> Target {
        Target::Cm360 { dpi, cm360 }
    }

    #[test]
    fn sets_the_sensitivity_for_the_file_s_field_of_view() {
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let msg = set_mouse(&state_file, cm(1600, 44.38), || false).unwrap();
        // 44.38 cm/360 at 1600 DPI is 1.360128 at FOV 101; at 110 it is
        // smaller by 101 / 110.
        assert_eq!(
            msg,
            "Sensitivity set to 1.248845: 44.38 cm/360 at 1600 DPI, mouse speed 1, field of view 110."
        );
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            USER_INI.replace("MouseSensitivity=6.000000", "MouseSensitivity=1.248845")
        );
        let s = mouse_status(&state_file, None).unwrap();
        assert_eq!(s.dpi, Some(1600));
        let now = s.now.unwrap();
        assert_eq!((now.fov, now.dpi), (110.0, Some(1600)));
        assert!((now.cm360.unwrap() - 44.38).abs() < 0.001);

        // The field of view changed in the game: the row shows the new
        // turn, and setting it again follows the new field of view.
        fs::write(
            &ini,
            fs::read_to_string(&ini)
                .unwrap()
                .replace("FOV=110", "FOV=90"),
        )
        .unwrap();
        let now = mouse_status(&state_file, None).unwrap().now.unwrap();
        assert_eq!(now.fov, 90.0);
        assert!((now.cm360.unwrap() - 44.38 * 110.0 / 90.0).abs() < 0.01);
        set_mouse(&state_file, cm(1600, 44.38), || false).unwrap();
        assert!(fs::read_to_string(&ini)
            .unwrap()
            .contains("MouseSensitivity=1.526366\r\n"));
    }

    #[test]
    fn nothing_to_do_writes_nothing_and_does_not_look_for_the_game() {
        let (_dir, state_file, ini) = installed_with(USER_INI);
        set_mouse(&state_file, cm(800, 30.0), || false).unwrap();
        let before = fs::read_to_string(&ini).unwrap();
        let msg = set_mouse(&state_file, cm(800, 30.0), || panic!("looked for the game")).unwrap();
        assert!(msg.ends_with("Nothing changed."), "{msg}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), before);
    }

    #[test]
    fn a_game_the_launcher_did_not_build_is_neither_read_nor_written() {
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let game = ini.parent().unwrap().parent().unwrap().to_path_buf();
        fs::remove_file(game.join(ncp_host::ut99::record::RECORD_FILE)).unwrap();
        let err = set_mouse(&state_file, cm(1600, 44.38), || false).unwrap_err();
        assert!(err.contains("wasn't made by this launcher"), "{err}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), USER_INI);
        assert!(mouse_status(&state_file, None).unwrap().now.is_none());
    }

    #[test]
    fn a_change_is_refused_while_the_game_runs() {
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let err = set_mouse(&state_file, cm(800, 30.0), || true).unwrap_err();
        assert!(err.contains("Close Unreal Tournament"), "{err}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), USER_INI);
    }

    #[test]
    fn ut4_sensitivity_needs_no_dpi() {
        let (_dir, state_file, ini) = installed_with(USER_INI);
        // UT4 0.5572519 at FOV 104 is 44.38 cm/360 at 1600 DPI (sens.alde.dev).
        let ut4 = |dpi| Target::Ut4 {
            sensitivity: 0.557_251_9,
            fov: 104.0,
            dpi,
        };
        let msg = set_mouse(&state_file, ut4(None), || false).unwrap();
        assert_eq!(
            msg,
            "Sensitivity set to 1.248845: the same turn as in UT4, mouse speed 1, field of view 110."
        );
        assert!(fs::read_to_string(&ini)
            .unwrap()
            .contains("MouseSensitivity=1.248845\r\n"));
        assert_eq!(mouse_status(&state_file, None).unwrap().dpi, None);
        let msg = set_mouse(&state_file, ut4(Some(1600)), || false).unwrap();
        assert_eq!(
            msg,
            "Your sensitivity is already 1.248845: the same turn as in UT4, 44.38 cm/360 at 1600 DPI, mouse speed 1, field of view 110. Nothing changed."
        );
        assert_eq!(mouse_status(&state_file, None).unwrap().dpi, Some(1600));
    }

    #[test]
    fn out_of_range_input_is_refused_before_anything_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        for target in [
            cm(99, 30.0),
            cm(64_001, 30.0),
            cm(800, 0.5),
            cm(800, f64::NAN),
            Target::Ut4 {
                sensitivity: 11.0,
                fov: 100.0,
                dpi: None,
            },
            Target::Ut4 {
                sensitivity: 1.0,
                fov: 130.0,
                dpi: None,
            },
        ] {
            let err = set_mouse(&state_file, target, || panic!("looked for the game")).unwrap_err();
            assert!(err.starts_with("Type "), "{err}");
        }
        assert!(!state_file.exists());
    }

    #[test]
    fn a_hor_plus_file_shows_why_and_is_not_written() {
        let hor = USER_INI.replace("FOVFix=0", "FOVFix=2");
        let (_dir, state_file, ini) = installed_with(&hor);
        let s = mouse_status(&state_file, Some(800)).unwrap();
        assert_eq!(s.now, None);
        assert!(s.problem.unwrap().contains("Hor+"));
        // The mouse speed is still shown.
        assert_eq!(s.speed, Some(1.0));
        let err = set_mouse(&state_file, cm(800, 30.0), || false).unwrap_err();
        assert!(err.contains("Hor+"), "{err}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), hor);
    }

    #[test]
    fn without_an_install_there_is_nothing_to_show() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        let s = mouse_status(&state_file, Some(800)).unwrap();
        assert_eq!((s.dpi, s.now, s.problem), (None, None, None));
        let err = set_mouse(&state_file, cm(800, 30.0), || false).unwrap_err();
        assert!(err.contains("isn't installed"), "{err}");
    }

    #[test]
    fn the_preview_is_what_the_next_set_writes_and_writes_nothing() {
        let (_dir, state_file, ini) = installed_with(USER_INI);
        let state_before = fs::read(&state_file).unwrap();
        let p = preview(&state_file, cm(1600, 44.38)).unwrap();
        assert_eq!(p.refused, None);
        let after = p.after.unwrap();
        assert_eq!(
            (
                after.sensitivity.as_str(),
                after.dpi,
                after.fov,
                after.unchanged
            ),
            ("1.248845", Some(1600), 110.0, false)
        );
        assert!((after.cm360.unwrap() - 44.38).abs() < 0.001);
        // Neither the ini nor the state (the DPI) changed.
        assert_eq!(fs::read_to_string(&ini).unwrap(), USER_INI);
        assert_eq!(fs::read(&state_file).unwrap(), state_before);

        set_mouse(&state_file, cm(1600, 44.38), || false).unwrap();
        assert!(fs::read_to_string(&ini)
            .unwrap()
            .contains(&format!("MouseSensitivity={}\r\n", after.sensitivity)));
        let again = preview(&state_file, cm(1600, 44.38))
            .unwrap()
            .after
            .unwrap();
        assert!(again.unchanged);
        assert_eq!(again.sensitivity, after.sensitivity);
    }

    #[test]
    fn the_preview_follows_the_file_s_field_of_view_and_ut4() {
        let (_dir, state_file, ini) = installed_with(USER_INI);
        fs::write(&ini, USER_INI.replace("FOV=110", "FOV=90")).unwrap();
        let p = preview(&state_file, cm(1600, 44.38))
            .unwrap()
            .after
            .unwrap();
        assert_eq!((p.sensitivity.as_str(), p.fov), ("1.526366", 90.0));
        // UT4 0.5572519 at FOV 104: no DPI, no cm; with one, the cm too.
        let ut4 = |dpi| Target::Ut4 {
            sensitivity: 0.557_251_9,
            fov: 104.0,
            dpi,
        };
        let p = preview(&state_file, ut4(None)).unwrap().after.unwrap();
        assert_eq!((p.sensitivity.as_str(), p.cm360), ("1.526366", None));
        let p = preview(&state_file, ut4(Some(1600)))
            .unwrap()
            .after
            .unwrap();
        assert!((p.cm360.unwrap() - 44.38).abs() < 0.001);
    }

    #[test]
    fn a_refused_preview_says_what_the_button_would() {
        let hor = USER_INI.replace("FOVFix=0", "FOVFix=2");
        let no_speed = USER_INI.replace("aMouseX Speed=1.0", "aMouseX");
        for (ini, target) in [
            (USER_INI.to_string(), cm(99, 30.0)),
            (USER_INI.to_string(), cm(800, 400.0)),
            (hor, cm(800, 30.0)),
            (no_speed, cm(800, 30.0)),
        ] {
            let (_dir, state_file, path) = installed_with(&ini);
            let p = preview(&state_file, target).unwrap();
            assert_eq!(p.after, None);
            let err = set_mouse(&state_file, target, || false).unwrap_err();
            assert_eq!(p.refused.as_deref(), Some(err.as_str()));
            assert_eq!(fs::read_to_string(&path).unwrap(), ini);
        }
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join(STATE_FILE);
        let p = preview(&state_file, cm(800, 30.0)).unwrap();
        assert_eq!(p.refused.as_deref(), Some(NOT_INSTALLED));
        assert!(!state_file.exists());
    }

    #[test]
    fn up_and_down_are_shown_when_mouse_y_has_another_speed() {
        let (_dir, state_file, _ini) = installed_with(USER_INI);
        let s = mouse_status(&state_file, Some(800)).unwrap();
        assert_eq!(s.now.unwrap().look, None);

        let slow = USER_INI.replace("aMouseY Speed=1.0", "aMouseY Speed=0.8");
        let (_dir, state_file, _ini) = installed_with(&slow);
        let s = mouse_status(&state_file, Some(800)).unwrap();
        assert_eq!(s.speed, Some(1.0));
        let now = s.now.unwrap();
        assert_eq!(now.speed, 1.0);
        let look = now.look.unwrap();
        assert_eq!(look.speed, 0.8);
        assert!((look.cm360.unwrap() - now.cm360.unwrap() / 0.8).abs() < 1e-9);

        // The After line's up and down is for the value that would be written.
        let after = preview(&state_file, cm(800, 30.0)).unwrap().after.unwrap();
        assert_eq!(after.speed, 1.0);
        let look = after.look.unwrap();
        assert!((look.cm360.unwrap() - 30.0 / 0.8).abs() < 0.01);
    }
}
