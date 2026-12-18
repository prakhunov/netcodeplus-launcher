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
//! - [`preset`]: writing PG's settings preset into the tree of a first
//!   install.
//! - [`vcruntime`]: whether the Visual C++ runtime the 64-bit build needs is
//!   usable (read from the files: Wine's stand-ins and old versions are not),
//!   what to do about it, putting Microsoft's files next to the game, and what
//!   its installer's exit code means.
//! - [`tune`]: the one writer for every value the launcher puts into an
//!   installed game's ini files (this PC's values after the preset lands, the
//!   renderer, the 3D headphone audio box), and reading them back.
//! - [`pc`]: what this PC's display and playback devices run at.
//! - `help` (only with the `ut99` feature): checking the downloaded help
//!   for the tab against the signed manifest.
//! - `content` (only with the `ut99` feature): PG's maps and server
//!   packages, named by the signed content index, downloaded in the
//!   background and placed into the game's normal folders while it is closed.
//! - [`mouse`]: the mouse values of `User.ini` that decide how far the view
//!   turns, and the edit that sets the sensitivity.
//! - `aimtrainer` (only with the `ut99` feature): whether RT's aim trainer
//!   is in the game with the bytes the content index names, and how it is
//!   started.
//! - `check` (only with the `ut99` feature): which settings PG checks
//!   (mouse handling, vertical sync) differ in the player's own ini files
//!   from PG's preset, from the preset's signed settings index.
//! - `force` (only with the `ut99` feature): the settings PG's servers
//!   require, built into the launcher and kept by it with the game closed.
//! - `practice` (only with the `ut99` feature): the game type the game's
//!   Practice Session window opens on, put back after the aim trainer.

#[cfg(feature = "ut99")]
pub mod aimtrainer;
#[cfg(feature = "ut99")]
pub mod check;
#[cfg(feature = "ut99")]
pub mod force;
#[cfg(feature = "ut99")]
pub mod practice;

#[cfg(feature = "ut99")]
pub mod content;
#[cfg(feature = "ut99")]
pub mod help;
pub mod ini;
#[cfg(feature = "ut99")]
pub mod iso;
pub mod mouse;
pub mod pc;
pub mod preset;
pub mod record;
#[cfg(feature = "ut99")]
pub mod stage;
pub mod state;
pub mod switch;
pub mod tune;
pub mod vcruntime;

pub use self::state::{BuildOptions, InstalledBuild, Ut99State};
