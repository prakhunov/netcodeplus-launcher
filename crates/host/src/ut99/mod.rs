//! Unreal Tournament (1999) support for the UT99 tab.
//!
//! Kept apart from the UT4 modules on purpose: the two games share nothing on
//! disk (install layout, config format, how a build is updated), and keeping
//! this side in its own tree means work on either game does not touch the
//! other's files.
//!
//! - [`state`]: what the tab remembers between runs, stored as the `ut99`
//!   object of the launcher's state file.
//! - [`ini`]: reading and editing the game's `.ini` files without disturbing
//!   anything the launcher does not manage.
//! - `iso` (only with the `ut99` feature): reading the original GOTY CD image,
//!   which the install copies the game's data folders from.

pub mod ini;
#[cfg(feature = "ut99")]
pub mod iso;
pub mod record;
#[cfg(feature = "ut99")]
pub mod stage;
pub mod state;
pub mod switch;

pub use self::state::{BuildOptions, InstalledBuild, Ut99State};
