# UT99 tab: one write boundary for the live game folder

Plan and record of the refactor that puts every change to the live game folder
(`<root>/game`) behind one synchronous boundary and a small set of commit
primitives. Source of the inventory: `ut99-launcher-write-audit.md` in the
FragMath repo (39 mutation sites, classes A to E).

## 1. Types (host crate, `crates/host/src/ut99/boundary.rs`)

```rust
pub trait SlotHeld {}                                   // the app's install slot implements it
pub trait GameProbe { fn running_in(&self, root: &Path) -> bool; }
impl<F: Fn(&Path) -> bool> GameProbe for F {}           // the app's process check, tests' fakes

pub enum Ownership { Installed, Root }                  // owner::installed | owner::check flavour
pub enum Refused { GameRunning, NotOurs(NotOurs) }

pub struct Door<'a> { root, slot: &'a dyn SlotHeld, probe: &'a dyn GameProbe, ownership }
impl Door<'_> { pub fn new(..) -> Self; pub fn enter<T>(&self, work: impl FnOnce(&Closed<'_>) -> T) -> Result<T, Refused> }
pub fn with_closed_owned_game<T>(root, slot, probe, ownership, work) -> Result<T, Refused>

pub struct Closed<'a> { door: &'a Door<'a>, owned: Owned, _local: PhantomData<*const ()> }
impl Closed<'_> { root(); game(); record(); recheck() -> Result<(), Refused>; folder(rel) -> io::Result<PathBuf> }
```

- `enter` checks, in this order and with nothing in between: ownership
  (`owner::installed` for `Installed`; `owner::check` accepting Installed,
  Switching or Prepared for `Root`), which also refuses a root or tree that is
  a link or junction; then the probe. A `Root` that is only Prepared (a fresh
  install: no game of ours was ever there) skips the probe, as the install
  did before. Then it runs `work` with `&Closed`.
- The guard is a borrow that cannot leave the closure: `work` is
  `for<'r> FnOnce(&'r Closed<'_>) -> T` and `T` can't name `'r`; `Closed` is
  `!Send + !Sync` (`PhantomData<*const ()>`), so `&Closed` can't go to another
  thread; `work` is synchronous, so the guard can't be held across an
  `.await` of the caller. `Closed` has private fields and no constructor
  outside `enter` (a `#[cfg(test)]` one inside the crate only). Proved by
  `compile_fail` doctests on `with_closed_owned_game`.
- `Closed::recheck` asks ownership and the probe again: for the class C swap,
  right before its first rename (after the long pre-work), and for the import
  right before the first settings file.
- `Closed::folder(rel)` is the one link check for a folder inside the game:
  `links::plain_below(game, game/rel)` at the moment of use.
- Not an OS lock: a player can start the game by hand in the instant after
  the probe. Stated once, on `with_closed_owned_game`; the scattered copies
  of that caveat go.

## 2. Bridge between the crates

- Host defines `SlotHeld`, `GameProbe`, `Door`, `Closed`. It never sees the app.
- App: `InstallSlot` implements `SlotHeld`; it becomes an `Arc` around the
  claim, with `share()`, so a `spawn_blocking` thread holds the slot itself
  (no slot release while a blocking thread still writes). The probe is the
  plain function `process::game_running_in` (a `Fn(&Path) -> bool`).
- App helper `install::closed_game(root, &slot, ownership, work)` with the
  real probe; `*_with` variants take `&dyn GameProbe` for tests. The six
  shapes of the probe collapse into `&dyn GameProbe`.

## 3. Commit primitives (host, `crates/host/src/ut99/commit.rs`)

Staging (unzip, copy, hash, verify) happens before the boundary into the
launcher's own marked temporary files; inside the boundary only the commit
runs. One retry backoff (`retry`), one "temp file, fsync, close" (`finish`).
The commit itself takes `&Closed`; what becomes of the old file is a policy
chosen by the caller:

| Policy | Function | Old file | Used by |
|---|---|---|---|
| New | `place_new(&Closed, tmp, target)` | must be free; no-replace move | content single files, preset packages, import packs |
| Atomic | `replace_atomic(&Closed, tmp, target)` | replaced in one rename; never absent | every settings ini write (tune, force, practice, mouse, renderer, import, undo, Restore PG settings) |
| Kept | `switch::keep_aside(&Closed, ..)` + `place_new`, put back on failure | moved to `kept/` with no-replace | Repair (`replace_differing`); the switch's carried files |
| AsideUntilSetIn | `replace_set(&Closed, items)` | each moved aside beside its file under an own name; all put back on failure; asides deleted only after the last new file is in | runtime DLLs; PG's superseded mod files (`content::place_set`, which also re-checks each aside holds PG's earlier copy) |

Backups stay exactly as they are: Restore PG settings writes the dated
`*.backup-*.ini` copy, then replaces atomically; the import's snapshot folder,
record and `latest.json` are unchanged.

## 4. Signatures that take the guard

Host:
- `tune::apply(&Closed, edits)` (live); `tune::apply_in_build(system, edits)`
  `pub(crate)`, for `game.new` and the preset scratch only.
- `force::enforce(&Closed)`, `practice::reset(&Closed)`.
- `IniDoc::save` becomes `pub(crate)`; live callers reach it only through the
  guarded functions above or `commit::replace_atomic`.
- `preset::prepare_reset(..) -> PreparedReset` (scratch, unzip, pc values;
  outside) and `preset::commit_reset(&Closed, PreparedReset, stamp)`.
- `vcruntime::stage_files(archive, sha, system) -> StagedRuntime` (outside) and
  `vcruntime::commit_files(&Closed, StagedRuntime)`.
- `content`: `Layout` loses `game_running`; gets `door: &Door` and
  `current: &dyn Fn() -> Result<(), ContentError>` (index approved, same
  tree, no switch pending), asked inside the boundary. `download`'s `gate`
  and `PlaceGuard` go: a commit the door refuses with `GameRunning` keeps the
  "pile the zips up, place later" outcome.
- `switch::{switch, revert, discard_old, discard_staged, keep_aside}` take
  `&Closed`; `recover` takes `&Closed` (the app enters only while a journal is
  pending, as now).
- `import::apply(.., &Door, ..)`: read, plan and pack checks outside, the
  snapshot, packs and settings writes inside one entry; `undo_latest(&Closed, ..)`.

App: `write_installed`, `set_mouse`, `use_pg`, `enforce_installed`,
`reset_practice_session`, `ut99_reset_settings`, `place_runtime_files`,
`build_and_switch` (two entries: clearing `game.new`, then the switch),
`ut99_revert`, `discard_previous`, `start_from` (content placement per file,
then one entry for `Demos` + required settings + practice reset, spawn
outside), import apply/undo.

## 5. Commits

1. Boundary types, traits, compile-fail proof, tests; app slot bridge.
2. Commit primitives (`commit.rs`) and their first users (retry and temp
   dedup, `no_replace`, `persist_*`).
3. Settings restore (rows 7 to 9, 39).
4. Runtime files (row 10), set policy.
5. Content placement (rows 1 to 5) and Repair.
6. Import apply/undo (rows 11 to 16).
7. Switch, revert, discard, recover (rows 22 to 25).
8. Ini writers and the Play path (rows 17 to 21).
9. `downloads` link checks (rows 31 to 34, 36).
10. Deduplication leftovers; final table.

## 6. Status (end of this run)

Done (commits 1 to 6): boundary, commit primitives, Restore PG settings,
runtime files, PG files (download, place, Play placement, Repair), import
apply and undo. Not yet migrated: switch/revert/discard/recover (rows 22 to
25: still enter with the old closed check, no `&Closed`), the ini writers
`tune::apply`/`force::enforce`/`practice::reset`/mouse/renderer (rows 18 to
21, still fresh-by-sequence but not guard-typed), `Demos` in Play (row 17),
`downloads` link checks (rows 31 to 34, 36), and the deduplication leftovers
(two `plain_dir`s, `IniDoc::save` still `pub`, `state::write` and
`Journal::save` temp code).
