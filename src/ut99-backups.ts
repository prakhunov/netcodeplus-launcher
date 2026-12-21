// ---- UT99 tab: the "Settings backups" box ------------------------------------
//
// Lists the launcher's backups of the settings files (newest first; the
// backend keeps the five newest), takes one on Back up now, puts one back on
// Restore, and holds the automatic backups box. The note at the top of the
// tab offers Restore of the backend's step backup as its Undo
// (data-ut99-backup="restore" there too) and its Dismiss
// (data-ut99-backup="dismiss-step"). The commands and their answers are
// fixed by tests/wire/backups.json.

import { confirm } from "@tauri-apps/plugin-dialog";

import { askStep } from "./ut99-ask";
import { errorText, escape, when } from "./ut99-format";
import { invoke } from "./ut99-log";
import { resultHtml, showResult, startUt99Action } from "./ut99-result";
import {
  backupNowCall,
  backupRowText,
  backupsListCall,
  dismissStepCall,
  otherBuildText,
  restoreCall,
  restoreRefusal,
  restoredText,
  stepBackup,
  type Ut99BackedUp,
  type Ut99Backup,
  type Ut99Backups,
  type Ut99Restored,
} from "./ut99-wire";

// What the tab gives the box: `redraw` draws the tab again; `filesChanged`
// reads the tab's status and the settings again after a restore;
// `autoBackup` is the automatic backups box as the tab's status has it, and
// `statusChanged` takes the status its setter answers.
export interface BackupsHooks {
  redraw: () => void;
  filesChanged: () => void;
  autoBackup: () => boolean;
  statusChanged: (status: unknown) => void;
}

const box = {
  list: null as Ut99Backups | null,
  // Why the list couldn't be read; null when the last read worked.
  readError: null as string | null,
  // Back up now, a Restore or a Dismiss of the step is running.
  busy: false,
};

let hooks: BackupsHooks = {
  redraw: () => {},
  filesChanged: () => {},
  autoBackup: () => true,
  statusChanged: () => {},
};
let wired = false;
// Bumped by every read and every answer that carries the list: a read that
// answers after either is dropped.
let readSeq = 0;

function keep(list: Ut99Backups): void {
  readSeq++;
  box.list = list;
  box.readError = null;
}

// Reads the list again and draws the tab. The newest backup's folder name;
// undefined when the list can't be read.
export async function readUt99Backups(): Promise<string | null | undefined> {
  const mine = ++readSeq;
  try {
    const list = await invoke<Ut99Backups>(backupsListCall.command, backupsListCall.args);
    if (mine !== readSeq) return newestUt99Backup();
    box.list = list;
    box.readError = null;
  } catch (err) {
    if (mine !== readSeq) return undefined;
    box.readError = errorText(err);
    hooks.redraw();
    return undefined;
  }
  hooks.redraw();
  return newestUt99Backup();
}

// The newest backup's folder name as last read; null for none.
export function newestUt99Backup(): string | null {
  return box.list?.backups[0]?.id ?? null;
}

// The backup the note's Undo puts back: the backend's step, as last read.
export function stepUt99Backup(): Ut99Backup | null {
  return stepBackup(box.list);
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
}

// Sentences about old backups that couldn't be deleted, as plain notes.
export function notesHtml(notes: readonly string[]): string {
  return notes.map((n) => `<div class="src">${escape(n)}</div>`).join("");
}

function rowHtml(b: Ut99Backup, off: string): string {
  const what = escape(backupRowText(b, when));
  const action = b.restorable
    ? `<button type="button" class="ut99-secondary" data-ut99-backup="restore" data-id="${escape(b.id)}"${off}>Restore</button>`
    : `<span class="src">${escape(otherBuildText(b))}</span>`;
  return `<li><div><strong>${escape(when(b.at))}</strong><div class="src">${what}</div></div>${action}</li>`;
}

// The box. `locked` while the game runs or may run, or another change runs:
// Back up now and Restore are off then. The automatic backups box only
// changes the launcher's state, so it is never off.
export function backupsHtml(locked: boolean): string {
  const off = locked || box.busy ? " disabled" : "";
  const list = box.list;
  let body = "";
  if (box.readError !== null) {
    body = `<div class="warn">${escape(box.readError)}</div>`;
  } else if (list && list.backups.length === 0) {
    body = `<div class="src">No backups yet. The launcher makes one before an import and before Restore PG settings.</div>`;
  } else if (list) {
    body = `<ul class="ut99-backups-list">${list.backups.map((b) => rowHtml(b, off)).join("")}</ul>`;
  }
  return `<div id="ut99-backups" class="ut99-card">
    <div class="ut99-row ut99-backups-head"><h3>Settings backups</h3>
      <button type="button" class="ut99-secondary" data-ut99-backup="now"${off}>Back up now</button></div>
    <label class="ut99-advanced-row"><input id="ut99-auto-backup" type="checkbox"${hooks.autoBackup() ? " checked" : ""} />
      Back up my settings before the launcher changes them</label>
    <div class="src">The launcher keeps your 5 newest backups.</div>
    <div class="src">The launcher saves your settings files here before it changes them. Restore puts them back as they were at that time.</div>
    <div class="src">These are your settings files only. To go back to the game build you had before an update, use Restore previous build under Advanced options.</div>
    ${body}${resultHtml("backups")}</div>`;
}

async function setAutoBackup(on: boolean): Promise<void> {
  try {
    hooks.statusChanged(await invoke<unknown>("ut99_set_auto_backup", { on }));
  } catch (err) {
    startUt99Action();
    showResult("backups", `<span class="warn">${escape(errorText(err))}</span>`);
  }
  hooks.redraw();
}

async function backUpNow(): Promise<void> {
  if (box.busy) return;
  box.busy = true;
  startUt99Action();
  hooks.redraw();
  try {
    const r = await invoke<Ut99BackedUp>(backupNowCall.command, backupNowCall.args);
    keep(r.list);
    showResult("backups", `<span class="ok">✓ Backed up your settings.</span>${notesHtml(r.notes)}`);
  } catch (err) {
    showResult("backups", `<span class="warn">${escape(errorText(err))}</span>`);
  } finally {
    box.busy = false;
  }
  hooks.redraw();
}

// `fromNote`: asked from the note at the top; the box, with the result, is
// brought into view.
async function restore(id: string, fromNote: boolean): Promise<void> {
  const b = box.list?.backups.find((x) => x.id === id);
  if (!b || box.busy) return;
  const backup = await askStep(hooks.autoBackup(), { kind: "restore", date: when(b.at) }, () =>
    confirm(
      `Put your settings back as they were on ${when(b.at)}?\n\nYour settings as they are now are saved as a new backup first.`,
      { title: "Restore settings", kind: "warning", okLabel: "Restore", cancelLabel: "Cancel" },
    ),
  );
  if (backup === null) return;
  box.busy = true;
  startUt99Action();
  hooks.redraw();
  const call = restoreCall(b, backup);
  try {
    const r = await invoke<Ut99Restored>(call.command, call.args);
    keep(r.list);
    showResult("backups", `<span class="ok">${escape(restoredText(r, b.at, when))}</span>${notesHtml(r.notes)}`);
    box.busy = false;
    // Already as in the backup: no file changed.
    if (!r.already) hooks.filesChanged();
  } catch (err) {
    const refused = restoreRefusal(err);
    showResult("backups", `<span class="warn">${escape(refused.message)}</span>`);
    box.busy = false;
    // Part-way: files may have been put back.
    if (refused.restored.length > 0) hooks.filesChanged();
    await readUt99Backups();
  } finally {
    box.busy = false;
  }
  hooks.redraw();
  if (fromNote) document.getElementById("ut99-backups")?.scrollIntoView({ block: "nearest" });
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
    showResult("tab", `<span class="warn">${escape(errorText(err))}</span>`);
    box.busy = false;
    await readUt99Backups();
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
  });
  view?.addEventListener("change", (ev) => {
    const t = ev.target as HTMLInputElement | null;
    if (t?.id === "ut99-auto-backup") void setAutoBackup(t.checked);
  });
}
