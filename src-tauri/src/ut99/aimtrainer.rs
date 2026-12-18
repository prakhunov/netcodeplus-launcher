//! UT99 tab: the "Aim trainer" button. RT's aim trainer comes with PG's maps
//! ([`ncp_host::ut99::aimtrainer`]); the button shows when every file of it
//! is in the game with PG's bytes, and starts the game the way Play does
//! ([`start_game`]), on the trainer's map and game type.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use ncp_host::ut99::aimtrainer::{self, DigestCache, Trainer, START};
use ncp_host::ut99::switch::game_dir;
use serde::Serialize;
use tauri::AppHandle;

use super::content::with_index;
use super::install::{game_running, read_state, start_game};
use crate::commands::state_path;

/// Digests of the trainer's files, kept between calls.
static DIGESTS: Mutex<Option<DigestCache>> = Mutex::new(None);

/// The refusal while the game runs: a new start would go to the open game.
const GAME_RUNNING: &str =
    "Close Unreal Tournament first — the aim trainer starts a game of its own.";

/// The line shown instead of the button when a file differs from PG's.
const DIFFERS: &str =
    "Your aim trainer files differ from PG's, so the button is off. Remove them from the game folder and PG's copy comes back.";

/// The refusal when the files are not (or no longer) all there.
const NOT_READY: &str = "The aim trainer isn't in your game yet. It comes with PG's maps.";

/// What the tab shows for the trainer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ut99AimTrainer {
    /// Every file is in the game with PG's bytes: show the button.
    pub ready: bool,
    /// One line instead of the button; empty shows nothing.
    pub line: String,
}

/// Where the trainer stands in the game folder `game`, from the last
/// verified index.
fn trainer_state(game: &Path) -> Trainer {
    let files = with_index(|index| index.map(aimtrainer::group_files));
    let Some(files) = files else {
        return Trainer::Absent;
    };
    let mut digests = DIGESTS.lock().unwrap_or_else(PoisonError::into_inner);
    // A file that can't be read counts as not there.
    aimtrainer::state(
        &files,
        game,
        digests.get_or_insert_with(DigestCache::default),
    )
    .unwrap_or(Trainer::Absent)
}

fn view_of(state: Trainer) -> Ut99AimTrainer {
    Ut99AimTrainer {
        ready: state == Trainer::Ready,
        line: if state == Trainer::Differs {
            DIFFERS.into()
        } else {
            String::new()
        },
    }
}

/// The check right before the start: refused while the game runs, and
/// unless every file is there with PG's bytes.
fn ready_to_start(
    game: &Path,
    running: impl FnOnce() -> bool,
    state: impl FnOnce(&Path) -> Trainer,
) -> Result<(), String> {
    if running() {
        return Err(GAME_RUNNING.into());
    }
    match state(game) {
        Trainer::Ready => Ok(()),
        Trainer::Absent => Err(NOT_READY.into()),
        Trainer::Differs => Err(DIFFERS.into()),
    }
}

/// Whether the button shows. Reads the trainer's files from disk (each
/// hashed once, then only when it changes); no network.
#[tauri::command]
pub async fn ut99_aimtrainer_status(app: AppHandle) -> Result<Ut99AimTrainer, String> {
    let path = state_path(&app)?;
    let Some(root) = read_state(&path)?.ut99.install_path else {
        return Ok(view_of(Trainer::Absent));
    };
    tauri::async_runtime::spawn_blocking(move || view_of(trainer_state(&game_dir(&root))))
        .await
        .map_err(|e| format!("the aim trainer check failed to run: {e}"))
}

/// Start the game on the aim trainer, as Play does, with
/// `DM-AimRange?game=AimTrainer.ATGame`. Refused while the game runs.
#[tauri::command]
pub async fn ut99_aimtrainer_launch(app: AppHandle) -> Result<(), String> {
    start_game(&app, &[START], |game| {
        ready_to_start(game, game_running, trainer_state)
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::PathBuf;

    use super::super::install::game_command;
    use super::*;

    #[test]
    fn the_command_line_is_the_game_with_the_trainer_map_from_system() {
        let exe = PathBuf::from(r"C:\UT99\game\System64\UnrealTournament.exe");
        let work = PathBuf::from(r"C:\UT99\game\System64");
        let command = game_command(&exe, &work, &[START]);
        assert_eq!(command.get_program(), exe.as_os_str());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec![OsStr::new("DM-AimRange?game=AimTrainer.ATGame")]
        );
        assert_eq!(command.get_current_dir(), Some(work.as_path()));
        // Play's command line has no argument.
        assert_eq!(game_command(&exe, &work, &[]).get_args().count(), 0);
    }

    #[test]
    fn refused_while_the_game_runs_whatever_the_files() {
        let game = Path::new("game");
        assert_eq!(
            ready_to_start(game, || true, |_| Trainer::Ready),
            Err(GAME_RUNNING.to_string())
        );
        assert_eq!(ready_to_start(game, || false, |_| Trainer::Ready), Ok(()));
    }

    #[test]
    fn refused_unless_every_file_is_pgs() {
        let game = Path::new("game");
        assert_eq!(
            ready_to_start(game, || false, |_| Trainer::Absent),
            Err(NOT_READY.to_string())
        );
        assert_eq!(
            ready_to_start(game, || false, |_| Trainer::Differs),
            Err(DIFFERS.to_string())
        );
    }

    #[test]
    fn the_button_shows_only_when_ready_and_a_difference_says_one_line() {
        assert_eq!(
            view_of(Trainer::Ready),
            Ut99AimTrainer {
                ready: true,
                line: String::new()
            }
        );
        assert_eq!(
            view_of(Trainer::Absent),
            Ut99AimTrainer {
                ready: false,
                line: String::new()
            }
        );
        let differs = view_of(Trainer::Differs);
        assert!(!differs.ready);
        assert_eq!(differs.line, DIFFERS);
    }
}
