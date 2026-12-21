// ---- UT99 tab: the "Settings backups" box ------------------------------------
//
// A full-width strip, "Settings profiles": whether the launcher backs up by
// itself or asks, Back up now, every profile (a pinned backup: locked, the
// newest copy of its line) under Profiles, then Automatic backups: the
// newest one, how many are kept (Change opens the number), and Show
// backups, which opens them (newest first, the newest few until Show all).
// A successful Back up now opens them and focuses the new one's Lock. Restore puts one back,
// Lock and Unlock pin and unpin, Rename names, Overwrite saves the current
// settings over a pinned one; Lock, Unlock and Rename work while the game
// runs. Read errors and results stay outside the list, so they show while
// it is closed.
// The note at the top of the tab offers Restore of the backend's step
// backup as its Undo (data-ut99-backup="restore" there too) and its Dismiss
// (data-ut99-backup="dismiss-step"). The commands and their answers are
// fixed by tests/wire/backups.json.

import { confirm } from "@tauri-apps/plugin-dialog";

import { askStep } from "./ut99-ask";
import { datesFor, errorText, escape } from "./ut99-format";
import { invoke } from "./ut99-log";
import { clearResult, flashResult, resultHtml, showResult, startUt99Action } from "./ut99-result";
import {
  BACKUPS_KEPT_REFUSAL,
  BACKUP_GONE,
  STEP_MOVED,
  archLabel,
  backsUpAutomatically,
  backupNowCall,
  backupAria,
  backupCalled,
  backupCellsHtml,
  backupName,
  backupReasonText,
  backupsKeptOf,
  backupsListCall,
  dismissStepCall,
  afterBackUpNow,
  isPinned,
  LOCKED_NOT_COUNTED,
  lockButton,
  lockRefusal,
  NAME_MAX,
  NO_PINNED,
  PROFILES_NOTE,
  newestMade,
  otherToggle,
  overwriteCall,
  overwriteQuestion,
  otherBuildText,
  restoreQuestion,
  refusalShown,
  renameCall,
  restoreRefusal,
  restoreRequest,
  restoreStep,
  restoredText,
  rowRemovesText,
  setBackupsKeptCall,
  setLockedCall,
  shownBackups,
  shownStep,
  splitBackups,
  type Ut99BackedUp,
  type Ut99Backup,
  type Ut99Backups,
  type Ut99Restored,
} from "./ut99-wire";

// What the tab gives the box: `redraw` draws the tab again; `filesChanged`
// reads the tab's status and the settings again after a restore;
// `backupsKept` is how many backups are kept as the tab's status has it
// (undefined without a status), and `statusChanged` takes the status its
// setter answers.
export interface BackupsHooks {
  redraw: () => void;
  filesChanged: () => void;
  backupsKept: () => number | undefined;
  statusChanged: (status: unknown) => void;
}

const box = {
  list: null as Ut99Backups | null,
  // Why the list couldn't be read; null when the last read worked.
  readError: null as string | null,
  // The step may have changed since the list was read: the note offers no
  // Undo until a list read after that answers.
  stepStale: false,
  // Back up now, a Restore or a Dismiss of the step is running.
  busy: false,
  // The list of backups is open (closed when the tab opens).
  open: false,
  // Every row shows, not only the newest few.
  all: false,
  // The number of backups kept is being changed (Change pressed).
  editing: false,
  // What the number box holds while the player edits it; null: the saved
  // number.
  keptText: null as string | null,
  // The number is being saved.
  saving: false,
  // The backup whose name is being edited (Rename pressed); null: none.
  renaming: null as string | null,
  // What the name field holds while the player edits it.
  nameText: "",
};

let hooks: BackupsHooks = {
  redraw: () => {},
  filesChanged: () => {},
  backupsKept: () => undefined,
  statusChanged: () => {},
};
let wired = false;
// Bumped by every read, every answer that carries the list and every
// change that may move the step: a read that answers after any of them is
// dropped.
let readSeq = 0;

function keep(list: Ut99Backups): void {
  readSeq++;
  box.list = list;
  box.readError = null;
  box.stepStale = false;
}

// A change that may have moved the step finished (or stopped part-way):
// the Undo shown goes before the tab is drawn again, and a read already
// under way can't bring it back; the next read that answers does.
export function stepMayChange(): void {
  readSeq++;
  box.stepStale = true;
}

// Draws the tab again and puts the focus back on the box's control `sel`
// (the drawing replaces every control).
function redrawFocus(sel: string): void {
  hooks.redraw();
  document.querySelector<HTMLElement>(`#ut99-backups ${sel}`)?.focus();
}

// Reads the list again and draws the tab. The newest backup's folder name;
// undefined when the list can't be read. A read that fails leaves no Undo:
// the step may have changed without the tab knowing.
export async function readUt99Backups(): Promise<string | null | undefined> {
  const mine = ++readSeq;
  try {
    const list = await invoke<Ut99Backups>(backupsListCall.command, backupsListCall.args);
    if (mine !== readSeq) return newestUt99Backup();
    box.list = list;
    box.readError = null;
    box.stepStale = false;
  } catch (err) {
    if (mine !== readSeq) return undefined;
    box.readError = errorText(err);
    box.stepStale = true;
    hooks.redraw();
    return undefined;
  }
  hooks.redraw();
  return newestUt99Backup();
}

// The newest backup's folder name as last read; null for none.
export function newestUt99Backup(): string | null {
  return newestMade(box.list?.backups ?? [])?.id ?? null;
}

// The backup the note's Undo puts back: the backend's step, as last read;
// none while the step may have changed since.
export function stepUt99Backup(): Ut99Backup | null {
  return shownStep(box.list, box.stepStale);
}

// How the tab says the times of the list: no two of them read the same.
export function backupDate(): (at: string) => string {
  const ats = (box.list?.backups ?? []).flatMap((b) => [
    b.at,
    ...(b.restored_at === null ? [] : [b.restored_at]),
    ...(b.reason.kind === "restore" ? [b.reason.from] : []),
  ]);
  return datesFor(ats);
}

// The note's Dismiss of the step line shown, `id` being its backup.
export function stepDismissHtml(id: string): string {
  return `<button type="button" class="link-btn" data-ut99-backup="dismiss-step" data-id="${escape(id)}"${box.busy ? " disabled" : ""}>Dismiss</button>`;
}

// Another install is in use: its list is read again.
export function resetUt99Backups(): void {
  readSeq++;
  box.list = null;
  box.readError = null;
  box.stepStale = false;
}

// Sentences about old backups that couldn't be deleted, as plain notes.
export function notesHtml(notes: readonly string[]): string {
  return notes.map((n) => `<div class="src">${escape(n)}</div>`).join("");
}

// The rows of one table: a title cell (the name in bold, or the time; then
// the time of a named row and what made it, smaller), the build, and the
// row's buttons. `off`: Restore and Overwrite are off (the game runs or
// another change runs); `lockOff`: Lock, Unlock and Rename are off (another
// change of the box runs), never for the game.
function rowHtml(b: Ut99Backup, off: string, lockOff: string, date: (at: string) => string): string {
  const id = escape(b.id);
  const other = b.same_build
    ? ""
    : ` <span class="ut99-backups-other" title="${escape(otherBuildText(b))}">Other build</span>`;
  const build = `${escape(b.build.tag)} · ${escape(archLabel(b.build.arch))}${other}`;
  const cells = backupCellsHtml(b, date);
  const lockText = lockButton(b);
  const buttons = [
    `<button type="button" class="ut99-secondary" data-ut99-backup="restore" data-id="${id}" aria-label="${backupAria("Restore", b, date)}"${off}>Restore</button>`,
    isPinned(b)
      ? `<button type="button" class="ut99-secondary" data-ut99-backup="overwrite" data-id="${id}" aria-label="${backupAria("Overwrite", b, date)}"${off}>Overwrite</button>`
      : "",
    lockText === null
      ? ""
      : `<button type="button" class="ut99-secondary" data-ut99-backup="lock" data-id="${id}" data-lock="${lockText === "Lock"}" aria-label="${backupAria(lockText, b, date)}"${lockOff}>${lockText}</button>`,
    `<button type="button" class="ut99-secondary" data-ut99-backup="rename" data-id="${id}" aria-label="${backupAria("Rename", b, date)}"${lockOff}>Rename</button>`,
  ].join("");
  const title =
    box.renaming === b.id
      ? `<div class="ut99-row ut99-backups-rename"><input id="ut99-backups-name" type="text" maxlength="${NAME_MAX}" aria-label="${backupAria("Name for", b, date)}" value="${escape(box.nameText)}"${lockOff} />
      <button type="button" class="ut99-secondary" data-ut99-backup="save-name" data-id="${id}"${lockOff}>Save</button>
      <button type="button" class="link-btn" data-ut99-backup="cancel-name"${lockOff}>Cancel</button></div>`
      : cells.title;
  const removes = rowRemovesText(b);
  return `<tr${b.same_build ? "" : ` class="ut99-backups-cross"`}>
    <td class="ut99-backups-when">${title}<div class="ut99-backups-sub">${cells.sub}</div>${
      removes === null ? "" : `<div class="ut99-backups-removes">${escape(removes)}</div>`
    }</td>
    <td class="ut99-backups-build">${build}</td>
    <td class="ut99-backups-act">${buttons}</td></tr>`;
}

// A table of `rows`.
function tableHtml(rows: readonly Ut99Backup[], off: string, lockOff: string, date: (at: string) => string): string {
  return `<table class="ut99-backups-table">
      <thead><tr><th scope="col">Backup</th><th scope="col">Game build</th><th scope="col"><span class="ut99-backups-sr">Actions</span></th></tr></thead>
      <tbody>${rows.map((b) => rowHtml(b, off, lockOff, date)).join("")}</tbody>
    </table>`;
}

// The automatic backups, opened: what a backup holds, the rows, and Show all.
function historyHtml(list: Ut99Backups, other: readonly Ut99Backup[], off: string, lockOff: string): string {
  const shown = shownBackups(other, box.all);
  const date = backupDate();
  const more =
    shown.more === null
      ? ""
      : `<button type="button" class="link-btn ut99-backups-more" data-ut99-backup="all" aria-expanded="${box.all}">${escape(shown.more)}</button>`;
  const cross = list.backups.some((b) => !b.same_build)
    ? `<div class="src">A backup marked Other build was made on another game build. Restore puts its settings files back too; settings that are new in the build you have now get PG's values or the game's defaults.</div>`
    : "";
  return `<div id="ut99-backups-history" class="ut99-backups-history">
    <div class="src">Restore puts your settings files back as they were at that time. These are your settings files only: to go back to the game build you had before an update, use Restore previous build under Advanced options.</div>
    ${cross}
    ${tableHtml(shown.rows, off, lockOff, date)}${more}</div>`;
}

// The number of backups kept: the line with Change, or, after Change (or
// while a typed number is not saved yet), the box to change it.
function keptHtml(kept: number | undefined): string {
  if (!box.editing && box.keptText === null) {
    const count = kept === undefined ? "Backups kept" : kept === 0 ? "Automatic backups off" : `Keep last ${kept}`;
    return `<span class="ut99-backups-keep">${count} · <button type="button" class="link-btn" data-ut99-backup="edit-kept" aria-expanded="false" aria-controls="ut99-backups-kept-edit">Change</button></span>`;
  }
  const text = box.keptText ?? String(kept ?? "");
  const saving = box.saving ? " disabled" : "";
  return `<div id="ut99-backups-kept-edit" class="ut99-backups-kept-edit">
    <div class="ut99-row ut99-backups-kept"><label for="ut99-backups-kept">Keep my last</label>
      <input id="ut99-backups-kept" type="number" min="0" max="100" step="1" inputmode="numeric" aria-describedby="ut99-backups-kept-hint" value="${escape(text)}"${saving} />
      <span>settings backups</span>
      <button type="button" class="ut99-secondary" data-ut99-backup="kept"${saving}>Save</button>
      <button type="button" class="link-btn" data-ut99-backup="cancel-kept"${saving}>Cancel</button></div>
    <div id="ut99-backups-kept-hint" class="src">Keep 1–100 backups. Set 0 to ask before imports, resets and build changes. You can still back up manually.</div></div>`;
}

// The box. `locked` while the game runs or may run, or another change runs:
// Back up now, Restore and Overwrite are off then. The number of backups
// kept only changes the launcher's state, so it is never off; Lock, Unlock
// and Rename change only the backups, outside the game folder, so they are
// off only while the box runs a change. The pinned backups always show,
// every one; the others behind the toggle.
export function backupsHtml(locked: boolean): string {
  const off = locked || box.busy ? " disabled" : "";
  const lockOff = box.busy ? " disabled" : "";
  const list = box.list;
  const kept = hooks.backupsKept();
  const auto = backsUpAutomatically(kept);
  const badge = auto
    ? `<span class="ut99-backups-badge ut99-backups-auto" title="Back up before imports, resets and build changes.">Automatic</span>`
    : `<span class="ut99-backups-badge" title="Choose whether to back up before imports, resets and build changes.">Ask every time</span>`;
  const split = splitBackups(list?.backups ?? []);
  const newest = newestMade(split.other);
  const date = backupDate();
  let summary = "";
  if (box.readError !== null) {
    summary = `<div class="ut99-danger">${escape(box.readError)}</div>`;
  } else if (list && list.backups.length === 0) {
    summary = `<div class="src">No backups yet. Use Back up now to save your current settings.</div>`;
  } else if (newest) {
    summary = `<div class="src ut99-backups-last">Last backup: <strong>${escape(date(newest.at))}</strong> · ${escape(backupReasonText(newest.reason, date))}</div>`;
  }
  const pinned =
    list === null || box.readError !== null
      ? ""
      : `<h4 class="ut99-backups-part">Profiles</h4>${
          split.pinned.length === 0
            ? `<div class="src">${escape(NO_PINNED)}</div>`
            : `<div class="src">${escape(PROFILES_NOTE)}</div>${tableHtml(split.pinned, off, lockOff, date)}`
        }`;
  const toggleText = box.readError === null ? otherToggle(split.other, box.open) : null;
  const toggle =
    toggleText === null
      ? ""
      : `<button type="button" class="link-btn ut99-backups-toggle" data-ut99-backup="history" aria-expanded="${box.open}" aria-controls="ut99-backups-history">${escape(toggleText)}</button>`;
  const history = box.open && list && toggleText !== null ? historyHtml(list, split.other, off, lockOff) : "";
  return `<div id="ut99-backups" class="ut99-card ut99-backups">
    <div class="ut99-row ut99-backups-head">
      <h3>Settings profiles</h3>${badge}
      <button type="button" class="ut99-secondary" data-ut99-backup="now"${off}>Back up now</button></div>
    ${pinned}
    <h4 class="ut99-backups-part">Automatic backups</h4>
    ${summary}
    <div class="ut99-row ut99-backups-bar">${toggle}${keptHtml(kept)}</div>
    <div class="src ut99-backups-locked-note">${escape(LOCKED_NOT_COUNTED)}</div>
    ${resultHtml("backups")}${history}</div>`;
}

// Save of the number of backups kept: a number that isn't a whole number
// from 0 to 100 is refused here and nothing is sent.
async function saveBackupsKept(): Promise<void> {
  if (box.saving) return;
  const input = document.getElementById("ut99-backups-kept") as HTMLInputElement | null;
  const text = input?.value ?? box.keptText ?? "";
  box.keptText = text;
  // A number box gives "" for text that is no number.
  const count = input && !input.validity.valid ? null : backupsKeptOf(text);
  startUt99Action();
  if (count === null) {
    showResult("backups", `<span class="warn">${escape(BACKUPS_KEPT_REFUSAL)}</span>`);
    return;
  }
  box.saving = true;
  hooks.redraw();
  const call = setBackupsKeptCall(count);
  let saved = false;
  try {
    hooks.statusChanged(await invoke<unknown>(call.command, call.args));
    box.keptText = null;
    box.editing = false;
    saved = true;
    flashResult("backups", `<span class="ok">✓ Saved</span>`);
  } catch (err) {
    showResult("backups", `<span class="ut99-danger">${escape(errorText(err))}</span>`);
  } finally {
    box.saving = false;
  }
  redrawFocus(saved ? `[data-ut99-backup="edit-kept"]` : "#ut99-backups-kept");
}

// Change closes the line and opens the box with the number; Cancel puts the
// line back and forgets what was typed.
function editKept(on: boolean): void {
  box.editing = on;
  if (!on) {
    box.keptText = null;
    clearResult("backups");
  }
  redrawFocus(on ? "#ut99-backups-kept" : `[data-ut99-backup="edit-kept"]`);
}

async function backUpNow(): Promise<void> {
  if (box.busy) return;
  let focus: string | null = null;
  box.busy = true;
  startUt99Action();
  hooks.redraw();
  try {
    const r = await invoke<Ut99BackedUp>(backupNowCall.command, backupNowCall.args);
    keep(r.list);
    showResult("backups", `<span class="ok">✓ Backed up your settings.</span>${notesHtml(r.notes)}`);
    // The new backup, with its Lock, in view.
    const after = afterBackUpNow(r.list, r.id);
    if (after.open) box.open = true;
    focus = after.focus;
  } catch (err) {
    showResult("backups", `<span class="ut99-danger">${escape(errorText(err))}</span>`);
  } finally {
    box.busy = false;
  }
  if (focus === null) hooks.redraw();
  else redrawFocus(focus);
}

// Nothing was sent for a Restore click: why, at the place the click was.
function notSent(undo: boolean): void {
  showResult(undo ? "tab" : "backups", `<span class="warn">${escape(undo ? STEP_MOVED : BACKUP_GONE)}</span>`);
  hooks.redraw();
}

// `undo`: the Undo of the note at the top, for the step it showed (`id`);
// the box, with the result, is brought into view. An Undo is sent only
// while the step still names `id`, checked at the click and again once the
// question is answered, and the backend checks it once more. The files the
// question names as deleted are the ones sent: the backend restores
// nothing when they are no longer the ones it would delete.
async function restore(id: string, undo: boolean): Promise<void> {
  if (box.busy) return;
  if (restoreRequest(id, undo, true, box.list, box.stepStale, []) === null) return notSent(undo);
  const b = box.list?.backups.find((x) => x.id === id);
  if (!b) return notSent(undo);
  const step = restoreStep(b, backupDate()(b.at));
  const backup = await askStep(backsUpAutomatically(hooks.backupsKept()), step, () =>
    confirm(restoreQuestion(step), { title: "Restore settings", kind: "warning", okLabel: "Restore", cancelLabel: "Cancel" }),
  );
  if (backup === null || box.busy) return;
  // A list or a change that answered while the question was open counts.
  const call = restoreRequest(id, undo, backup, box.list, box.stepStale, step.removes);
  if (call === null) return notSent(undo);
  box.busy = true;
  startUt99Action();
  hooks.redraw();
  let reread = false;
  // The result shows in the box, not at the top.
  let inBox = true;
  try {
    const r = await invoke<Ut99Restored>(call.command, call.args);
    if (r.list === null) {
      stepMayChange();
      reread = true;
    } else {
      keep(r.list);
    }
    showResult("backups", `<span class="ok">${escape(restoredText(r, b.at, backupDate()))}</span>${notesHtml(r.notes)}`);
    box.busy = false;
    // Already as in the backup: no file changed.
    if (!r.already) hooks.filesChanged();
  } catch (err) {
    const shown = refusalShown(restoreRefusal(err));
    showResult(shown.top ? "tab" : "backups", `<span class="${shown.top ? "warn" : "ut99-danger"}">${escape(shown.message)}</span>`);
    inBox = !shown.top;
    // A refusal that touched nothing comes with the list as it is now.
    if (shown.list !== null) keep(shown.list);
    box.busy = false;
    if (shown.filesChanged) hooks.filesChanged();
    if (shown.reread) {
      stepMayChange();
      reread = true;
    }
  } finally {
    box.busy = false;
  }
  hooks.redraw();
  if (reread) await readUt99Backups();
  if (undo && inBox) document.getElementById("ut99-backups")?.scrollIntoView({ block: "nearest" });
}

// The note's Dismiss of the step line shown (`id`, its backup): the list
// the backend answers is kept; a refused dismiss reads the list again.
async function dismissStep(id: string): Promise<void> {
  if (box.busy || id === "") return;
  box.busy = true;
  startUt99Action();
  hooks.redraw();
  try {
    const call = dismissStepCall(id);
    // The answer is shown as it comes: a newer step's line stays.
    keep(await invoke<Ut99Backups>(call.command, call.args));
  } catch (err) {
    showResult("tab", `<span class="ut99-danger">${escape(errorText(err))}</span>`);
    box.busy = false;
    await readUt99Backups();
  } finally {
    box.busy = false;
  }
  hooks.redraw();
}

// Lock (`locked`) or Unlock of the backup `id`: the list the backend
// answers is kept; a refusal shows its sentence in the box and the list it
// carries (a backup gone meanwhile drops out of it), or keeps the list as
// it is when none came.
async function setLocked(id: string, locked: boolean): Promise<void> {
  if (box.busy || id === "") return;
  box.busy = true;
  startUt99Action();
  hooks.redraw();
  try {
    const call = setLockedCall(id, locked);
    keep(await invoke<Ut99Backups>(call.command, call.args));
  } catch (err) {
    const r = lockRefusal(err);
    showResult("backups", `<span class="ut99-danger">${escape(r.message)}</span>`);
    if (r.list !== null) keep(r.list);
  } finally {
    box.busy = false;
  }
  redrawFocus(`[data-ut99-backup="lock"][data-id="${CSS.escape(id)}"]`);
}

// Rename opens the name field on the row `id` with its name; Cancel (or
// Esc) closes it and forgets what was typed.
function editName(id: string | null): void {
  const b = id === null ? undefined : box.list?.backups.find((x) => x.id === id);
  box.renaming = b ? b.id : null;
  box.nameText = b ? (backupName(b) ?? "") : "";
  if (id === null) clearResult("backups");
  redrawFocus(box.renaming === null ? `[data-ut99-backup="now"]` : "#ut99-backups-name");
}

// Save (or Enter) of the name field: the list the backend answers is kept
// and the field closes; a refusal shows its sentence in the box and the
// list it carries, and the field stays open with what was typed while the
// backup is still listed.
async function saveName(): Promise<void> {
  const id = box.renaming;
  if (box.busy || id === null) return;
  const input = document.getElementById("ut99-backups-name") as HTMLInputElement | null;
  box.nameText = input?.value ?? box.nameText;
  box.busy = true;
  startUt99Action();
  hooks.redraw();
  try {
    const call = renameCall(id, box.nameText);
    keep(await invoke<Ut99Backups>(call.command, call.args));
    box.renaming = null;
  } catch (err) {
    const r = lockRefusal(err);
    showResult("backups", `<span class="ut99-danger">${escape(r.message)}</span>`);
    if (r.list !== null) keep(r.list);
    if (!box.list?.backups.some((b) => b.id === id)) box.renaming = null;
  } finally {
    box.busy = false;
  }
  redrawFocus(box.renaming === null ? `[data-ut99-backup="rename"][data-id="${CSS.escape(id)}"]` : "#ut99-backups-name");
}

// Overwrite of the pinned backup `id`, once its question is answered: the
// list the backend answers is kept; a refusal shows its sentence in the box
// and the list it carries.
async function overwrite(id: string): Promise<void> {
  if (box.busy) return;
  const b = box.list?.backups.find((x) => x.id === id && isPinned(x));
  if (!b) return;
  const date = backupDate();
  const yes = await confirm(overwriteQuestion(b, date), { title: "Overwrite", kind: "warning", okLabel: "Overwrite", cancelLabel: "Cancel" });
  if (!yes || box.busy) return;
  box.busy = true;
  startUt99Action();
  hooks.redraw();
  try {
    const call = overwriteCall(id);
    const r = await invoke<Ut99BackedUp>(call.command, call.args);
    keep(r.list);
    showResult("backups", `<span class="ok">✓ Saved your current settings in ${escape(backupCalled(b, date))}.</span>${notesHtml(r.notes)}`);
  } catch (err) {
    const r = lockRefusal(err);
    showResult("backups", `<span class="ut99-danger">${escape(r.message)}</span>`);
    if (r.list !== null) keep(r.list);
  } finally {
    box.busy = false;
  }
  hooks.redraw();
}

export function initUt99Backups(given: BackupsHooks): void {
  hooks = given;
  if (wired) return;
  wired = true;
  const view = document.getElementById("view-ut99");
  view?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99-backup]");
    if (!btn || btn.disabled) return;
    const action = btn.dataset.ut99Backup;
    if (action === "now") void backUpNow();
    else if (action === "restore") void restore(btn.dataset.id ?? "", !btn.closest("#ut99-backups"));
    else if (action === "dismiss-step") void dismissStep(btn.dataset.id ?? "");
    else if (action === "lock") void setLocked(btn.dataset.id ?? "", btn.dataset.lock === "true");
    else if (action === "overwrite") void overwrite(btn.dataset.id ?? "");
    else if (action === "rename") editName(btn.dataset.id ?? null);
    else if (action === "save-name") void saveName();
    else if (action === "cancel-name") editName(null);
    else if (action === "kept") void saveBackupsKept();
    else if (action === "edit-kept") editKept(true);
    else if (action === "cancel-kept") editKept(false);
    else if (action === "history") {
      box.open = !box.open;
      redrawFocus(`[data-ut99-backup="history"]`);
    } else if (action === "all") {
      box.all = !box.all;
      redrawFocus(`[data-ut99-backup="all"]`);
    }
  });
  view?.addEventListener("input", (ev) => {
    const t = ev.target as HTMLInputElement | null;
    if (t?.id === "ut99-backups-name") {
      box.nameText = t.value;
      return;
    }
    if (t?.id !== "ut99-backups-kept") return;
    box.keptText = t.value;
    clearResult("backups");
  });
  view?.addEventListener("keydown", (ev) => {
    const t = ev.target as HTMLInputElement | null;
    if (t?.id === "ut99-backups-name" && !t.disabled) {
      if (ev.key === "Enter") {
        ev.preventDefault();
        void saveName();
      } else if (ev.key === "Escape") {
        ev.preventDefault();
        editName(null);
      }
      return;
    }
    if (t?.id !== "ut99-backups-kept" || t.disabled) return;
    if (ev.key === "Enter") {
      ev.preventDefault();
      void saveBackupsKept();
    } else if (ev.key === "Escape") {
      ev.preventDefault();
      editKept(false);
    }
  });
}
