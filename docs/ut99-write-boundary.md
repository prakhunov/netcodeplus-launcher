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

pub struct Closed<'a> { door: &'a Door<'a>, owned: Owned, _local: PhantomData<*const ()>,
                        _brand: PhantomData<fn(&'a ()) -> &'a ()> }      // invariant in 'a
impl<'a> Closed<'a> {
    root(); game(); record(); recheck() -> Result<(), Refused>;
    file(rel) -> io::Result<Dest<'a>>;    folder(rel) -> io::Result<Dest<'a>>;   // in <root>/game
    in_root(rel) -> io::Result<Dest<'a>>;                                        // in <root> (kept/)
    pub(crate) file_at(&Path) / folder_at(&Path) -> io::Result<Dest<'a>>;        // a path of this guard's game only
}
pub struct Dest<'a> { path: PathBuf, _brand: PhantomData<fn(&'a ()) -> &'a ()>, _local: PhantomData<*const ()> }
impl Dest<'_> { path() -> &Path; pub(crate) into_path() -> PathBuf }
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
- `Dest` is the only thing the commit primitives accept as a destination.
  Only the guard makes one, from a `/`-separated relative path:
  1. checked by name first, before the disk is looked at
     (`boundary::plain_relative`): not empty, no empty name (leading,
     doubled or trailing `/`), no `.` or `..`, no drive or root, no
     character Windows refuses in a name (`\` and `:` included), no name
     ending in a dot or a space, no device name (`preset::is_device_name`).
     `links::plain_below` stops at the first folder that is not there, so
     `missing/../outside` would otherwise never have its `..` looked at;
  2. then every folder on the way (and the folder itself for `folder`) is
     looked at now: `links::plain_below(base, …)`, so none is a link,
     junction or file.
  `file_at`/`folder_at` (crate only) take a path found by walking the game
  folder and refuse it unless it is inside this guard's own game, then go
  through the same two checks. There is no public way to make a `Dest` from
  a path.
- Binding: `Closed<'a>` is invariant in `'a` and every `Dest<'a>` carries
  the same lifetime. Inside `work` (`for<'r, 's> FnOnce(&'r Closed<'s>)`)
  each entry's `'s` is its own universally quantified lifetime, so a `Dest`
  made by one guard can't be passed to a primitive with another guard (a
  second install entered inside the first): it does not compile. Like the
  guard, a `Dest` can't leave the closure (`T` can't name `'s`) and is not
  `Send`. Proved by `compile_fail` doctests on `Closed` (two guards) and on
  `commit::place_new` (a bare `&Path`, `E0308`), each next to a doctest that
  compiles.
- Not an OS lock: a player can start the game by hand in the instant after
  the probe. Stated once, on `with_closed_owned_game`; the other copies of
  that caveat are gone.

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

Every primitive takes the guard and a `Dest` of the same guard:

| Policy | Function | Old file | Used by |
|---|---|---|---|
| New | `place_new(&Closed<'a>, tmp, &Dest<'a>)` | must be free; no-replace move | content single files and mod sets (`move_in`), preset packages, import packs and snapshot copies |
| Atomic | `replace_atomic(&Closed<'a>, tmp, &Dest<'a>)` | replaced in one rename; never absent | every settings ini write of the game in use (`tune::apply`: renderer, 3D audio, frame cap, mouse, Use PG's value, required settings, practice session; import, Restore PG settings) and the import record |
| Kept | `replace_keeping(&Closed<'a>, tmp, old: &Dest<'a>, new: &Dest<'a>, keep, place)` (crate) | `keep` (`switch::keep_aside`, which makes its kept destination with `in_root("kept/…")`) moves it to `kept/` with no-replace; put back to `old` on failure | Repair (`replace_differing`) |
| AsideUntilSetIn | `replace_set(&Closed<'a>, Vec<SetFile<'a>>)` (`SetFile { tmp, dest: Dest<'a> }`) | each moved aside beside its file under an own name; all put back on failure; asides deleted only after the last new file is in | runtime DLLs (`vcruntime::commit_files` makes each `Dest` inside the boundary) |

The whole-tree swap (`switch`, `revert`, `discard_old`, `discard_staged`,
`recover`) has no path parameter at all: it takes only `&Closed` and
derives every tree, the kept folder, the retired tree and the journal from
`inside.root()`, so it can't be pointed at another install.

Backups stay exactly as they are: Restore PG settings writes the dated
`*.backup-*.ini` copy, then replaces atomically; the import's snapshot folder,
record and `latest.json` are unchanged.

## 4. Signatures that take the guard

Host:
- `tune::apply(&Closed, edits)` (the game in use): the files read, edited and
  written inside the boundary, `Closed::recheck` between the read and the
  first write (`TuneError::Refused` then, nothing written), each file
  through `replace_atomic`; `tune::apply_in_build(system, edits)`
  `pub(crate)`, for `game.new` and the preset scratch only.
- `force::enforce(&Closed)`, `practice::reset(&Closed)`, both through
  `tune::apply`.
- `IniDoc::save` is `pub(crate)`; the app can't write an ini file without the
  boundary.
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

App: `write_installed` (and through it the renderer, 3D audio, frame cap
and Use PG's value), `set_mouse` (nothing to write: answered without
looking for the game; otherwise read, plan and write again inside one
entry), `enforce_installed(&Closed, when)`, `reset_practice_session(Option<&Closed>)`,
`ut99_reset_settings`, `place_runtime_files`, `build_and_switch` (two
entries: clearing `game.new`, then the switch), `ut99_revert`,
`discard_previous`, `start_from` (content placement per file, then one entry
for `Demos` + required settings + `ready` (practice reset, or the aim
trainer's check), the spawn outside), import apply/undo.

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

## 6. Status

Done: every item of the plan. On top of it:

- destinations bound to the guard (`Dest`, section 1);
- the ini writers and Play as one entry (rows 14, 17 to 21);
- `downloads`, the content cache and the preset scratch looked at right
  before each write, rename or delete (rows 31 to 34, 36, 39);
- `write_installed` no longer reuses the recovery's answer about the game:
  the write asks fresh at its entry and again right before it writes;
- the import asks again right before its first pack, not only before its
  first settings file;
- deduplication: one "what is at this path" look (`links::kind`) behind
  `links::plain_folder`, `owner`'s and `switch`'s `plain_dir`, each keeping
  its own words; `state::write` and `Journal::save` close their temporary
  file through `commit::finish` (their locking unchanged); `PlaceGuard` is
  gone; the "can be started by hand" caveat is stated once, at the boundary.

Kept as it is, and why:

- Before Play and the aim trainer start, the game folder, `System`, the game
  program, the three settings files and the three runtime DLLs are looked at
  without following a link, and a link stops the start; the runtime
  installer is refused at a link and run while a no-follow handle on it is
  open. `UCC.exe` in `game.new` (a tree the launcher just unpacked itself)
  and the game's other DLLs and packages are not looked at for links.
- `CallerHolds` (app) stands for the install slot where the caller holds it
  and does not pass it down. Its doc lists every function that passes it and
  the command that claims the slot for each; Play passes its own slot, and
  the build and switch of an install, update, Clean reinstall or game-file
  Repair runs on a blocking thread with its own `share()` of the claim
  (`on_worker`), passed to every entry there (recovery, clearing `game.new`,
  the switch): the slot stays held while that thread runs, even when the
  command's future is dropped.
- Runtime files refuse a missing `System` folder instead of creating it. No
  supported path reaches them without one: a fresh install, an Update or a
  Reinstall place them after the switch of a tree whose signed file list was
  checked (every build's list has files in `System`); Verify & Repair
  rebuilds and switches the tree first when files are missing
  (`found.game`), then places the runtime files; an adopted folder needs a
  build record in `game`, which only a built tree has. Only Update's
  repair-only path (the build current) could meet a `System` the player
  deleted; it now stops with the error instead of putting three DLLs into an
  empty folder of a game that can't start, and Verify & Repair rebuilds it.
- The app still passes the game probe in two shapes besides `&dyn
  GameProbe`: `impl Fn(&Path) -> bool` (a `GameProbe` already) and `impl Fn()
  -> bool` closed over the root (recovery, adopt, the switch flow). The
  import's test shim keeps the inverted `game_closed` of its tests. All of
  them end in `Door`/`with_closed_owned_game`.

## 7. Proof: every function under `H/` and `A/` that changes the disk

Found with a grep of the non-test code for `fs::{write, rename,
remove_file, remove_dir, remove_dir_all, create_dir, create_dir_all, copy}`,
`OpenOptions`, `persist*`, `NamedTempFile::new_in`, `tempdir_in`, the
no-replace moves, the commit primitives, `.save(`, `state::update/write`,
and the launcher's own helpers around them (`make_downloads`,
`remove_download`, `remove_own`, `remove_zip`, `reserve_aside`, `own_temp`).
`H/` = `crates/host/src/ut99/`, `A/` = `src-tauri/src/ut99/`.

Classes: **G** the game in use (`<root>/game`), **T** whole trees,
**N** a tree no game runs from (`game.new`, the preset scratch, an ISO or
patch being unpacked), **L** the launcher's own files outside the game
(`downloads`, state, log, journal), **P** a primitive (called only from the
sites listed).

| Function | Cl | Policy | Why it is safe |
|---|---|---|---|
| `H/commit.rs` `place_new`, `replace_atomic`, `replace_set`, `replace_keeping` | P | New / Atomic / Set / Kept | take `&Closed<'a>` and `Dest<'a>`; nothing else reaches the live game through them |
| `H/commit.rs` `persist_new`, `persist_over`, `rename`, `replace_set_with`, `undo_set` | P | – | crate-private helpers of the primitives above and of N/L writers |
| `H/no_replace.rs` `move_to_free_name`, `move_without_replacing` | P | no-replace move | called by the primitives, `keep_aside`, `move_entry`, content's own moves |
| `H/content.rs` `stage_one` | G | own temp; folder made inside the boundary | the missing folder is made inside `enter` with `inside.folder(..)`; the temporary file is the launcher's own marked file (`.ncp-new-*`), placed only by the commit |
| `H/content.rs` `place_one` | G | New | inside `enter`: index still approved, `Dest` via `file_at` (link check now) |
| `H/content.rs` `place_set`, `move_in`, `move_aside`, `undo`, `undo_one`, `reserve_aside` | G | Set (aside beside) | inside one `enter`: every destination looked at and made a `Dest` before the first move, `move_in` places through `place_new` |
| `H/content.rs` `replace_differing` | G | Kept | inside `enter`: `Dest`s for the player's spelling and the index's; `keep_aside` makes the kept `Dest` |
| `H/content.rs` `remove_stale_temps`, `settle_aside` | G | own temps and asides only | inside `enter` (the guard is a parameter) |
| `H/content.rs` `download`, `fetch_checked`, `prune_cache`, `place_ready`, `remove_zip`, `remove_own` (zips) | L | cache files | `in_cache` (`plain_below(downloads, cache)`) right before each write, rename and delete |
| `H/content.rs` `own_temp` | G | own temp | see `stage_one` |
| `H/preset.rs` `commit_reset`, `place_packages`, `write_backup` | G | Atomic / New / new file | take `&Closed`; every file a `Dest` (`file_at`) |
| `H/preset.rs` `prepare_reset`, `copy_to_temp`, `write_temp`, `apply_with`, `open`, `apply_to_staged`, `apply_to_staged_inner` | N | scratch / staging | scratch folder looked at (`plain_below(root, scratch)`) right before each write; `game.new` is no game in use |
| `H/vcruntime.rs` `commit_files` | G | Set | takes `&Closed`; each DLL a `Dest` made inside |
| `H/vcruntime.rs` `write_temp` | G | own temp | staged in `System` before the boundary, placed only by `commit_files` |
| `H/import/apply.rs` `apply_with`, `new_snapshot`, `apply` | G | New / Atomic | everything after the read and plan runs in one `door.enter`; recheck before the first pack and before the first settings file; every file a `Dest` |
| `H/import/dest.rs` `made` | G | folder | `folder_at` inside the boundary |
| `H/import/mod.rs` `write_file`, `Record::save` | G | New / Atomic | take `&Closed`; `file_at` |
| `H/import/undo.rs` `undo_with` | G | Atomic with dated backup | inside the boundary; `write_backup` makes a `Dest` |
| `H/tune.rs` `apply` | G | Atomic | read, edit, recheck, write inside the boundary; `Dest`s |
| `H/tune.rs` `apply_in_build`, `H/ini.rs` `save`, `staged_beside` | N | atomic rename | `pub(crate)`: `game.new` and the scratch only; `staged_beside` also feeds `replace_atomic` |
| `H/force.rs` `enforce`, `H/practice.rs` `reset` | G | Atomic | take `&Closed`, write through `tune::apply` |
| `H/switch.rs` `switch`, `revert`, `discard_old`, `discard_staged`, `recover`, `keep_aside` | T / G | tree moves / Kept | take `&Closed`, every path from `inside.root()`; recheck after each long step; `keep_aside`: player's file `inside.file(..)`, destination `inside.in_root("kept/…")` |
| `H/switch.rs` `replace_with`, `move_trees`, `finish`, `carry`, `roll_back`, `salvage`, `retire`, `clear_retired`, `delete_marked`, `move_entry`, `begin_staging`, `write_nonce`, `remove_mark`, `Journal::save`, `remove_journal` | T / L | tree moves, marks, journal | reached only from the guarded entry points above (or, for `begin_staging`, from the build of `game.new`) |
| `H/stage.rs` `stage`, `ensure_empty`, `unpack_patch`, `decompress_maps`, `remove_output`, `remove_byproducts`, `remove_skipped`, `dir`, `file`; `H/iso.rs` `extract` | N | build of `game.new` | no game runs from it |
| `H/record.rs` `save` | N | build record | written into `game.new` (and by tests); the live record never changes |
| `H/state.rs` `write` | L | atomic rename | `ut99-state.json` under its own lock |
| `H/verified.rs` `open_for_reading` | – | read only (`OpenOptions` for reading) | – |
| `A/install.rs` `demos_folder` | G | folder | inside Play's entry, `inside.folder("Demos")` |
| `A/install.rs` `start_from_with` | G | one entry | `Demos` + required settings + `ready` in one `with_closed_owned_game` with Play's own slot; the spawn after it |
| `A/install.rs` `write_installed`, `A/mouse.rs` `set_mouse`, `A/check.rs` `enforce_held`, `enforce_installed`, `reset_practice_session` | G | Atomic | through `tune::apply` inside `with_closed_owned_game` |
| `A/install.rs` `ut99_reset_settings` / `reset_installed`, `place_downloaded_runtime`, `ut99_revert`, `discard_previous`, `build_and_switch`, `clear_for_staging`, `recover_owned` | G / T | via host | each commit inside `with_closed_owned_game` |
| `A/install.rs` `prepare_fresh_root` | L | root, `downloads`, marker | a root `check_fresh_root` just proved empty or new; `make_downloads` |
| `A/install.rs` `make_downloads`, `remove_download`, `prune_downloads`, `Download::{kept_is_good, fetch_with}`, `install`, `repair`, `repair_game`, `install_vc_runtime`, `ut99_install_vc_runtime`, `A/verify.rs` `ut99_repair` | L | `downloads` | `plain_downloads` (`plain_below(root, downloads)`) right before each make, write, rename and delete |
| `A/install.rs` `build_tree`, `check_against_list` | N | `game.new` | no game runs from it |
| `A/install.rs` `adopt`, `recover_and_sync_with`, `ut99_set_options`, `A/state.rs` `try_update` | L | state | state file only |
| `A/log.rs` `append`, `init` | L | log | the launcher's log, not in the install |

## 8. Audit section 5, now (39 rows)

| Class | fresh | stale | none | total |
|---|---|---|---|---|
| A | 6 (3, 4, 5, 6, 7, 10) | 0 | 0 | 6 |
| B | 9 (1, 2, 8, 9, 11, 12, 13, 15, 17) | 0 | 0 | 9 |
| C | 4 (22, 23, 24, 25) | 0 | 3 (26, 27, 28: `game.new`, by design) | 7 |
| D | 6 (14, 16, 18, 19, 20, 21) | 0 | 0 | 6 |
| E | 9 (29, 30, 31, 32, 33, 34, 35, 36, 39) | 0 | 2 (37 state, 38 log: no boundary needed) | 11 |
| **Total** | **34** | **0** | **5** | **39** |

## 9. Not covered

- The boundary is not an operating-system lock (section 1).
- A folder swapped for a link in the instant between its look and the
  write is not seen: no portable call writes relative to a folder handle
  held open (`links`). This includes the bytes the upstream downloader
  appends to a `.part` file during a long download: the folder is looked at
  right before the download starts and right before the finished file is
  renamed, not between the appends.
- Row 1: the launcher's own temporary files of PG's content are written into
  the game folder before the boundary (they are placed only by the commit,
  and a crash leaves them for `remove_stale_temps`).
