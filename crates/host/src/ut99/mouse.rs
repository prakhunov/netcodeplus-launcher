//! The mouse values of an installed game's `User.ini` that decide how far
//! the view turns per mouse movement, and the one edit that sets the
//! sensitivity. The conversions are [`crate::sens`]'s.
//!
//! Read from `User.ini` on every call, never remembered: players change
//! their field of view and bindings all the time.
//!
//! - `MouseSensitivity` and `DesiredFOV` of `[Engine.PlayerPawn]`. The game
//!   scales mouse turns by `DesiredFOV * 0.01111` (`PlayerPawn.PlayerInput`).
//!   A missing `DesiredFOV` is refused, never assumed.
//! - `DefaultFOV` of the same section: the game sets `DesiredFOV` to it when
//!   the player spawns (`PlayerPawn.PostBeginPlay`), so a file where the two
//!   differ is refused.
//! - `FOVFix` of the same section: with any value but 0 ("Hor+"), the game
//!   recomputes `DesiredFOV` from `DesiredNarrowFOV` and the window's shape
//!   whenever the window size changes, so the file's value need not be the
//!   one in play. Refused. A missing `FOVFix` is the class default 2 (469f
//!   SDK `PlayerPawn.uc` defaultproperties), so it is refused too.
//! - The `Speed=` of the `Axis aMouseX` command bound to `MouseX` in
//!   `[Engine.Input]`. The engine's default for a missing `Speed=` is in its
//!   native code, which is not public, so a binding without one is refused.
//!   `MouseY`'s speed only tilts the view up and down; it is read to tell the
//!   player when it differs, and never changed.

use std::io;
use std::path::Path;

use thiserror::Error;

use super::ini::IniDoc;
use super::preset::SettingsFile;
use super::tune::{Edit, When};
use crate::sens::{self, SensError};

/// The player's own settings section.
const PLAYER_PAWN: &str = "Engine.PlayerPawn";

/// The key bindings section.
const INPUT: &str = "Engine.Input";

/// The key the sensitivity is written to.
const SENSITIVITY: &str = "MouseSensitivity";

/// Why `User.ini`'s mouse values give no turn distance. The messages are for
/// the player.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum MouseError {
    /// A key the turn depends on is missing.
    #[error("Your User.ini has no {key}. Start the game once, close it, then try again.")]
    Missing {
        /// The key.
        key: &'static str,
    },

    /// A value is not a number.
    #[error("{key}={value} in your User.ini isn't a number.")]
    NotANumber {
        /// The key.
        key: &'static str,
        /// The value as written.
        value: String,
    },

    /// `DesiredFOV` and `DefaultFOV` differ.
    #[error("Your User.ini holds two fields of view ({desired} and {default}). Set your field of view in the game, close it, then try again.")]
    FovDisagrees {
        /// `DesiredFOV`.
        desired: f64,
        /// `DefaultFOV`.
        default: f64,
    },

    /// `FOVFix` is not 0.
    #[error(
        "Your field of view mode is Hor+. Set it to Stretch in the game's video menu to use this."
    )]
    HorPlus,

    /// `MouseX` does not turn the view with exactly one `Axis aMouseX`.
    #[error("Your mouse's left and right movement isn't bound to turning the usual way (MouseX={binding}).")]
    NoTurnBinding {
        /// The `MouseX` binding as written.
        binding: String,
    },

    /// The `Axis aMouseX` command has no `Speed=`.
    #[error("Your mouse binding MouseX={binding} has no Speed= value, so the turn can't be worked out. Add Speed=1 to that line in User.ini.")]
    NoSpeed {
        /// The `MouseX` binding as written.
        binding: String,
    },

    /// A value is outside what the conversions take.
    #[error("{0}")]
    Range(#[from] SensError),
}

/// What decides the turn in an installed game's `User.ini`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ut99Mouse {
    /// `MouseSensitivity`; `None` when the file has none (the game then uses
    /// its own default until one is written).
    pub sensitivity: Option<f64>,
    /// `DesiredFOV`, the field of view the mouse scaling uses.
    pub fov: f64,
    /// `Speed=` of the `Axis aMouseX` binding.
    pub turn_speed: f64,
    /// `Speed=` of the `Axis aMouseY` binding, when it has one.
    pub look_speed: Option<f64>,
}

impl Ut99Mouse {
    /// Read from a parsed `User.ini`.
    ///
    /// # Errors
    ///
    /// [`MouseError`] when the file does not say how far the view turns (see
    /// the module documentation).
    pub fn read(doc: &IniDoc) -> Result<Self, MouseError> {
        let number = |section: &str, key: &'static str| -> Result<Option<f64>, MouseError> {
            doc.get(section, key)
                .map(|v| {
                    let v = v.trim_ascii();
                    v.parse::<f64>().map_err(|_| MouseError::NotANumber {
                        key,
                        value: v.to_string(),
                    })
                })
                .transpose()
        };
        if number(PLAYER_PAWN, "FOVFix")? != Some(0.0) {
            return Err(MouseError::HorPlus);
        }
        let fov =
            number(PLAYER_PAWN, "DesiredFOV")?.ok_or(MouseError::Missing { key: "DesiredFOV" })?;
        if let Some(default) = number(PLAYER_PAWN, "DefaultFOV")? {
            // Both are written with six decimals.
            if (default - fov).abs() > 0.000_001 {
                return Err(MouseError::FovDisagrees {
                    desired: fov,
                    default,
                });
            }
        }
        let fov = sens::Quantity::Fov.check(fov)?;
        let binding = doc
            .get(INPUT, "MouseX")
            .ok_or(MouseError::Missing { key: "MouseX" })?
            .trim_ascii();
        let turn_speed = match axis_speed(binding, "aMouseX") {
            AxisSpeed::Speed(v) => sens::Quantity::AxisSpeed.check(v)?,
            AxisSpeed::NoSpeed => {
                return Err(MouseError::NoSpeed {
                    binding: binding.to_string(),
                })
            }
            AxisSpeed::NotOnce => {
                return Err(MouseError::NoTurnBinding {
                    binding: binding.to_string(),
                })
            }
        };
        let look_speed = match doc.get(INPUT, "MouseY").map(|b| axis_speed(b, "aMouseY")) {
            Some(AxisSpeed::Speed(v)) => Some(v),
            _ => None,
        };
        Ok(Self {
            sensitivity: number(PLAYER_PAWN, SENSITIVITY)?,
            fov,
            turn_speed,
            look_speed,
        })
    }

    /// Read the `User.ini` in the folder `system`.
    ///
    /// # Errors
    ///
    /// The I/O error reading it, or [`Self::read`]'s.
    pub fn load(system: &Path) -> io::Result<Result<Self, MouseError>> {
        let doc = IniDoc::load(&system.join(SettingsFile::User.name()))?;
        Ok(Self::read(&doc))
    }

    /// The current cm/360 at `dpi`; `None` without a `MouseSensitivity`.
    ///
    /// # Errors
    ///
    /// [`SensError`] for a value out of range.
    pub fn cm360(&self, dpi: f64) -> Result<Option<f64>, SensError> {
        self.sensitivity
            .map(|s| sens::ut99_cm360(s, dpi, self.fov, self.turn_speed))
            .transpose()
    }

    /// The `MouseSensitivity` that gives `cm360` at `dpi`.
    ///
    /// # Errors
    ///
    /// [`SensError`] for a value out of range.
    pub fn sensitivity_for(&self, cm360: f64, dpi: f64) -> Result<f64, SensError> {
        sens::ut99_sensitivity(cm360, dpi, self.fov, self.turn_speed)
    }

    /// The `MouseSensitivity` that turns as far per mouse movement as UT4
    /// menu sensitivity `ut4_sensitivity` at UT4 field of view `ut4_fov`.
    ///
    /// # Errors
    ///
    /// [`SensError`] for a value out of range.
    pub fn sensitivity_from_ut4(
        &self,
        ut4_sensitivity: f64,
        ut4_fov: f64,
    ) -> Result<f64, SensError> {
        sens::ut4_to_ut99(ut4_sensitivity, ut4_fov, self.fov, self.turn_speed)
    }

    /// `MouseY` has a speed of its own that differs from `MouseX`'s, so up
    /// and down turn at another rate than left and right.
    #[must_use]
    pub fn look_speed_differs(&self) -> bool {
        self.look_speed.is_some_and(|v| v != self.turn_speed)
    }

    /// Writing `sensitivity` changes nothing: the file already holds that
    /// value to the six decimals the game keeps.
    #[must_use]
    pub fn holds(&self, sensitivity: f64) -> bool {
        self.sensitivity.is_some_and(|s| {
            sens::ut99_sensitivity_text(s) == sens::ut99_sensitivity_text(sensitivity)
        })
    }
}

/// What a binding says about one axis.
enum AxisSpeed {
    /// One `Axis <name>` command, with this `Speed=`.
    Speed(f64),
    /// One `Axis <name>` command, without a readable `Speed=`.
    NoSpeed,
    /// None, or more than one.
    NotOnce,
}

/// The `Speed=` of the `Axis <axis>` command in `binding`, whose commands are
/// separated by `|` (ASCII case ignored, as the engine does).
fn axis_speed(binding: &str, axis: &str) -> AxisSpeed {
    let mut found = binding.split('|').filter_map(|command| {
        let mut words = command.split_ascii_whitespace();
        let is_axis = words.next().is_some_and(|w| w.eq_ignore_ascii_case("Axis"))
            && words.next().is_some_and(|w| w.eq_ignore_ascii_case(axis));
        is_axis.then(|| {
            words
                .find_map(|w| {
                    w.get(..6)
                        .filter(|p| p.eq_ignore_ascii_case("Speed="))
                        .map(|_| w[6..].parse::<f64>())
                })
                .and_then(Result::ok)
        })
    });
    match (found.next(), found.next()) {
        (Some(Some(v)), None) => AxisSpeed::Speed(v),
        (Some(None), None) => AxisSpeed::NoSpeed,
        _ => AxisSpeed::NotOnce,
    }
}

/// The edit that writes `sensitivity` as `MouseSensitivity` into
/// `[Engine.PlayerPawn]` of `User.ini`, with the game's six decimals, for
/// [`super::tune::apply`]. Only that one line changes.
#[must_use]
pub fn sensitivity_edit(sensitivity: f64) -> Edit {
    Edit {
        file: SettingsFile::User,
        section: PLAYER_PAWN,
        when: When::Always,
        key: SENSITIVITY,
        value: sens::ut99_sensitivity_text(sensitivity),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ut99::tune;

    /// Cut from a launcher-made install's `User.ini` (CRLF, sections in the
    /// game's order), with Banko's values from his `ut-sens` script.
    const USER_INI: &str = "[DefaultPlayer]\r\nName=Player\r\nClass=BotPack.TMale1\r\nteam=255\r\n\r\n[Engine.Input]\r\nAlt=\r\nLeftMouse=Fire\r\nRightMouse=Jump\r\nMiddleMouse=\r\nRightBracket=InventoryNext\r\nMouseX=Axis aMouseX Speed=1\r\nMouseY=Axis aMouseY Speed=1\r\nMouseW=\r\nMouseWheelDown=NextWeapon\r\nMouseWheelUp=PrevWeapon\r\n\r\n[Engine.PlayerPawn]\r\nWeaponPriority[0]=None\r\nbMaxMouseSmoothing=False\r\nbNoMouseSmoothing=True\r\nDodgeClickTime=0.230000\r\nBob=0.000000\r\nDesiredFOV=101.000000\r\nDefaultFOV=101.000000\r\nMyAutoAim=1.000000\r\nbAlwaysMouseLook=True\r\nMouseSensitivity=1.360128\r\nWeaponPriority[20]=None\r\nFOVFix=0\r\nWeaponFOVScale=0.670000\r\nDesiredNarrowFOV=101.000000\r\n\r\n[Engine.HUD]\r\nHudMode=0\r\n";

    fn read(ini: &str) -> Result<Ut99Mouse, MouseError> {
        Ut99Mouse::read(&IniDoc::parse(ini.as_bytes()))
    }

    fn close(a: f64, b: f64, rel: f64) -> bool {
        ((a - b) / b).abs() <= rel
    }

    // Parity with Banko's ut-sens script: its own target written back.
    #[test]
    fn reads_the_turn_banko_s_script_wrote() {
        let m = read(USER_INI).unwrap();
        assert_eq!(m.sensitivity, Some(1.360_128));
        assert_eq!((m.fov, m.turn_speed, m.look_speed), (101.0, 1.0, Some(1.0)));
        assert!(close(m.cm360(1600.0).unwrap().unwrap(), 44.38, 0.0025));
        assert!(m.holds(m.sensitivity_for(44.38, 1600.0).unwrap()));
        assert!(!m.look_speed_differs());
    }

    #[test]
    fn the_written_value_follows_the_file_s_field_of_view() {
        let at = |fov: &str| {
            let m = read(&USER_INI.replace("FOV=101.000000", &format!("FOV={fov}"))).unwrap();
            sens::ut99_sensitivity_text(m.sensitivity_for(37.0, 800.0).unwrap())
        };
        // 37 cm/360 at 800 DPI and speed 1. FOV 90 is the pair sens.alde.dev's
        // own `Ne` gives (3.661627); the others scale with 90 / FOV.
        assert_eq!(at("90.000000"), "3.661627");
        assert_eq!(at("106.000000"), "3.108929");
        assert_eq!(at("110.000000"), "2.995877");
    }

    #[test]
    fn a_different_up_down_speed_is_reported_and_only_left_right_counts() {
        let m = read(&USER_INI.replace("aMouseY Speed=1", "aMouseY Speed=0.8")).unwrap();
        assert_eq!(m.turn_speed, 1.0);
        assert_eq!(m.look_speed, Some(0.8));
        assert!(m.look_speed_differs());
        let fast = read(&USER_INI.replace("aMouseX Speed=1", "aMouseX Speed=2.0")).unwrap();
        assert!(fast.look_speed_differs());
        assert!(close(
            fast.sensitivity_for(30.0, 800.0).unwrap() * 2.0,
            m.sensitivity_for(30.0, 800.0).unwrap(),
            1e-12
        ));
    }

    #[test]
    fn bindings_are_read_as_the_engine_splits_them() {
        let speed = |b: &str| match axis_speed(b, "aMouseX") {
            AxisSpeed::Speed(v) => Ok(v),
            AxisSpeed::NoSpeed => Err("no speed"),
            AxisSpeed::NotOnce => Err("not once"),
        };
        assert_eq!(speed("Axis aMouseX Speed=1.0"), Ok(1.0));
        assert_eq!(speed("axis AMOUSEX speed=6"), Ok(6.0));
        assert_eq!(speed("Count bXAxis | Axis aMouseX Speed=2.0"), Ok(2.0));
        assert_eq!(speed("Axis aMouseX"), Err("no speed"));
        assert_eq!(speed("Axis aMouseX Speed=fast"), Err("no speed"));
        assert_eq!(speed(""), Err("not once"));
        assert_eq!(speed("Axis aStrafe Speed=1"), Err("not once"));
        assert_eq!(
            speed("Axis aMouseX Speed=1 | Axis aMouseX Speed=1"),
            Err("not once")
        );
    }

    #[test]
    fn what_can_not_be_worked_out_is_refused() {
        let no_speed = USER_INI.replace("aMouseX Speed=1", "aMouseX");
        assert!(matches!(read(&no_speed), Err(MouseError::NoSpeed { .. })));
        let unbound = USER_INI.replace("MouseX=Axis aMouseX Speed=1", "MouseX=");
        assert!(matches!(
            read(&unbound),
            Err(MouseError::NoTurnBinding { .. })
        ));
        let no_fov = USER_INI.replace("DesiredFOV=101.000000\r\n", "");
        assert_eq!(
            read(&no_fov),
            Err(MouseError::Missing { key: "DesiredFOV" })
        );
        let split = USER_INI.replace("DefaultFOV=101.000000", "DefaultFOV=106.000000");
        assert!(matches!(read(&split), Err(MouseError::FovDisagrees { .. })));
        let text = USER_INI.replace("DesiredFOV=101.000000", "DesiredFOV=wide");
        assert!(matches!(
            read(&text),
            Err(MouseError::NotANumber {
                key: "DesiredFOV",
                ..
            })
        ));
        let wide = USER_INI.replace(
            "DesiredFOV=101.000000\r\nDefaultFOV=101.000000",
            "DesiredFOV=200.000000\r\nDefaultFOV=200.000000",
        );
        assert!(matches!(read(&wide), Err(MouseError::Range(_))));
    }

    #[test]
    fn hor_plus_is_refused_and_so_is_a_missing_fovfix() {
        let hor = read(&USER_INI.replace("FOVFix=0", "FOVFix=2")).unwrap_err();
        assert_eq!(hor, MouseError::HorPlus);
        assert_eq!(
            hor.to_string(),
            "Your field of view mode is Hor+. Set it to Stretch in the game's video menu to use this."
        );
        assert_eq!(
            read(&USER_INI.replace("FOVFix=0\r\n", "")),
            Err(MouseError::HorPlus)
        );
    }

    #[test]
    fn no_sensitivity_yet_still_gives_the_new_one() {
        let m = read(&USER_INI.replace("MouseSensitivity=1.360128\r\n", "")).unwrap();
        assert_eq!(m.sensitivity, None);
        assert_eq!(m.cm360(800.0), Ok(None));
        assert!(!m.holds(1.0));
    }

    #[test]
    fn the_edit_changes_only_the_sensitivity_line() {
        let dir = tempfile::tempdir().unwrap();
        let ini = dir.path().join("User.ini");
        let fov110 = USER_INI.replace("FOV=101.000000", "FOV=110.000000");
        std::fs::write(&ini, &fov110).unwrap();
        let m = Ut99Mouse::load(dir.path()).unwrap().unwrap();
        let new = m.sensitivity_for(44.38, 1600.0).unwrap();
        tune::apply(dir.path(), &[sensitivity_edit(new)]).unwrap();
        let text = sens::ut99_sensitivity_text(new);
        assert_eq!(text, "1.248845");
        assert_eq!(
            std::fs::read_to_string(&ini).unwrap(),
            fov110.replace(
                "MouseSensitivity=1.360128",
                &format!("MouseSensitivity={text}")
            )
        );
        let after = Ut99Mouse::load(dir.path()).unwrap().unwrap();
        assert!(close(after.cm360(1600.0).unwrap().unwrap(), 44.38, 1e-6));
        assert!(after.holds(new));
    }

    #[test]
    fn ut4_sensitivity_converts_without_a_dpi() {
        let m = read(USER_INI).unwrap();
        // UT4 0.5572519 at FOV 104 is 44.38 cm/360 at 1600 DPI
        // (sens.alde.dev's `ze`), the same as this file.
        let s = m.sensitivity_from_ut4(0.557_251_9, 104.0).unwrap();
        assert!(m.holds(s));
    }
}
