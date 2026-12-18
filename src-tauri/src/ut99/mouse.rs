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
use ncp_host::ut99::mouse::{sensitivity_edit, Ut99Mouse};
use ncp_host::ut99::switch::game_dir;
use ncp_host::ut99::tune;
use serde::Serialize;
use tauri::AppHandle;

use super::install::{
    game_running, read_state, recover_and_sync, update_ut99, InstallSlot, GAME_RUNNING_CHANGE,
};
use crate::commands::state_path;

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
    /// Up and down turn at another speed than left and right (`MouseY`'s
    /// `Speed=` differs). The row sets left and right; the ratio stays.
    pub look_speed_differs: bool,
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

/// The `System` folder of the installed game, when one is installed.
fn installed_system(state_file: &Path) -> Result<Option<std::path::PathBuf>, String> {
    let ut99 = read_state(state_file)?.ut99;
    Ok(ut99
        .install_path
        .filter(|root| ut99.installed_build.is_some() && root.is_dir())
        .map(|root| game_dir(&root).join("System")))
}

/// The row's state, `User.ini` read now; cm/360 at `dpi` when it is one the
/// row takes, else at the remembered DPI.
fn mouse_status(state_file: &Path, dpi: Option<u32>) -> Result<Ut99MouseStatus, String> {
    let remembered = read_state(state_file)?.ut99.mouse_dpi;
    let mut status = Ut99MouseStatus {
        dpi: remembered,
        now: None,
        problem: None,
    };
    let Some(system) = installed_system(state_file)? else {
        return Ok(status);
    };
    match Ut99Mouse::load(&system) {
        Err(e) => status.problem = Some(format!("Couldn't read your User.ini ({e}).")),
        Ok(Err(e)) => status.problem = Some(e.to_string()),
        Ok(Ok(m)) => {
            let dpi = dpi.filter(|d| DPI.contains(d)).or(remembered);
            status.now = Some(Ut99MouseNow {
                sensitivity: m.sensitivity,
                fov: m.fov,
                cm360: dpi.and_then(|d| m.cm360(f64::from(d)).ok().flatten()),
                dpi,
                look_speed_differs: m.look_speed_differs(),
            });
        }
    }
    Ok(status)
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
    let root = read_state(state_file)?
        .ut99
        .install_path
        .filter(|root| root.is_dir())
        .ok_or("UT99 isn't installed")?;
    recover_and_sync(state_file, &root)?;
    let system = installed_system(state_file)?.ok_or("UT99 isn't installed")?;
    if let Some(dpi) = target.dpi() {
        update_ut99(state_file, |s| s.mouse_dpi = Some(dpi))?;
    }
    let m = Ut99Mouse::load(&system)
        .map_err(|e| format!("Couldn't read your User.ini ({e})."))?
        .map_err(|e| e.to_string())?;
    let new = match target {
        Target::Cm360 { dpi, cm360 } => m.sensitivity_for(cm360, f64::from(dpi)),
        Target::Ut4 {
            sensitivity, fov, ..
        } => m.sensitivity_from_ut4(sensitivity, fov),
    }
    .map_err(|e| format!("That gives no sensitivity the game can use ({e})."))?;
    let text = sens::ut99_sensitivity_text(new);
    // The turn the written value gives, rounded as the game keeps it.
    let written = Ut99Mouse {
        sensitivity: text.parse().ok(),
        ..m
    };
    let turn = match target.dpi() {
        Some(dpi) => match written.cm360(f64::from(dpi)) {
            Ok(Some(cm)) => format!("{cm:.2} cm/360 at {dpi} DPI, field of view {}", m.fov),
            _ => format!("field of view {}", m.fov),
        },
        None => format!("field of view {}", m.fov),
    };
    let same_as_ut4 = match target {
        Target::Ut4 { .. } => " the same turn as in UT4,",
        Target::Cm360 { .. } => "",
    };
    if m.holds(new) {
        return Ok(format!(
            "Your sensitivity is already {text}:{same_as_ut4} {turn}. Nothing changed."
        ));
    }
    if game_running() {
        return Err(GAME_RUNNING_CHANGE.into());
    }
    tune::apply(&system, &[sensitivity_edit(new)])
        .map_err(|e| format!("couldn't change the setting: {e}"))?;
    Ok(format!("Sensitivity set to {text}:{same_as_ut4} {turn}."))
}

/// [`set_mouse`] with the install slot held, then the row's state.
fn change(app: &AppHandle, target: Target) -> Result<Ut99MouseChange, String> {
    let slot = InstallSlot::claim()?;
    let path = state_path(app)?;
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
    mouse_status(&state_path(&app)?, dpi)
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;

    use ncp_host::ut99::record::BuildRecord;
    use ncp_manifest::ut99::Arch;
    use ncp_manifest::Sha256Digest;

    use super::*;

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
        }
        .save(&game_dir(&root))
        .unwrap();
        let ini = system.join("User.ini");
        fs::write(&ini, user_ini).unwrap();
        let state_file = dir.path().join("state.json");
        update_ut99(&state_file, |s| s.install_path = Some(root.clone())).unwrap();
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
            "Sensitivity set to 1.248845: 44.38 cm/360 at 1600 DPI, field of view 110."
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
            "Sensitivity set to 1.248845: the same turn as in UT4, field of view 110."
        );
        assert!(fs::read_to_string(&ini)
            .unwrap()
            .contains("MouseSensitivity=1.248845\r\n"));
        assert_eq!(mouse_status(&state_file, None).unwrap().dpi, None);
        let msg = set_mouse(&state_file, ut4(Some(1600)), || false).unwrap();
        assert_eq!(
            msg,
            "Your sensitivity is already 1.248845: the same turn as in UT4, 44.38 cm/360 at 1600 DPI, field of view 110. Nothing changed."
        );
        assert_eq!(mouse_status(&state_file, None).unwrap().dpi, Some(1600));
    }

    #[test]
    fn out_of_range_input_is_refused_before_anything_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join("state.json");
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
        let err = set_mouse(&state_file, cm(800, 30.0), || false).unwrap_err();
        assert!(err.contains("Hor+"), "{err}");
        assert_eq!(fs::read_to_string(&ini).unwrap(), hor);
    }

    #[test]
    fn without_an_install_there_is_nothing_to_show() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join("state.json");
        let s = mouse_status(&state_file, Some(800)).unwrap();
        assert_eq!((s.dpi, s.now, s.problem), (None, None, None));
        let err = set_mouse(&state_file, cm(800, 30.0), || false).unwrap_err();
        assert!(err.contains("isn't installed"), "{err}");
    }
}
