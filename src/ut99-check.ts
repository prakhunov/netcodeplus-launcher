// ---- UT99 tab: settings check ----------------------------------------------
//
// A short part under the installed game that lists the settings PG checks
// (vertical sync, how the mouse is read) whose value in the player's own ini
// files differs from PG's, each with a "Use PG's value" button, plus one
// for all of them. The backend (src-tauri ut99::check) reads the files fresh
// on every call and writes only when the player clicks, with the game
// closed. It also keeps the settings PG fixes at its value; when it changed
// one, this part says so once. The tab's check for updates brings the
// answer with it (one manifest request for both). After a settings import,
// a renderer change, Play and when the game closes it is worked out from
// the settings list this session already holds, without the network.
//
// Also the note about old ini files, shown where a player looks before and
// after installing.

import { confirm } from "@tauri-apps/plugin-dialog";

import { openUt99Help } from "./ut99-help";
import { escape } from "./ut99-format";
import { invoke } from "./ut99-log";
import { resultHtml, showResult, startUt99Action } from "./ut99-result";
import { refreshUt99Mouse } from "./ut99-sens";

// Mirrors src-tauri ncp_host::ut99::check::Flag.
type Flag =
  | {
      kind: "differs";
      file: string;
      section: string;
      key: string;
      comment: string[];
      yours: string[];
      pg: string;
    }
  | {
      kind: "not_set";
      file: string;
      section: string;
      key: string;
      comment: string[];
      game_uses: string;
      pg: string;
    }
  | { kind: "renderer"; game: string | null; windowed: string | null; render: string | null };

// Mirrors src-tauri ut99::check::Ut99SettingsCheck.
export interface Ut99SettingsCheck {
  flags: Flag[];
  unavailable: string | null;
  enforced: { count: number; reasons: string[] } | null;
  // What the flags were worked out for; sent back with "Use PG's value".
  basis: string | null;
  // Why a "Use PG's value" wrote nothing, or not all of it.
  note: string | null;
  // When the files began to be read; a later check has a higher one.
  revision: number;
}

// Mirrors src-tauri ut99::check::Ut99LocalCheck.
interface Ut99LocalCheck {
  check: Ut99SettingsCheck | null;
  enforced: Ut99SettingsCheck["enforced"];
}

const check = {
  result: null as Ut99SettingsCheck | null,
  error: null as string | null,
  // A "Use PG's value" write is running.
  writing: false,
  // Nothing was checked and no check is on its way: the session holds no
  // settings list yet.
  unchecked: false,
};
// The revision of the answer on screen: an answer whose read began earlier
// never replaces it.
let shownRevision = 0;
let asked = 0;
let wired = false;
// Our game runs: "Use PG's value" needs it closed, so it is shown off.
let locked = false;

function where(file: string, section: string, key: string): string {
  return `<details class="src"><summary>INI details</summary>${escape(file)} [${escape(section)}] ${escape(key)}</details>`;
}

function useButton(i: number): string {
  return ` <button type="button" class="link-btn" data-ut99-check="use" data-i="${i}"${
    check.writing || locked ? " disabled" : ""
  }>Use PG's value</button>`;
}

function flagHtml(f: Flag, i: number): string {
  switch (f.kind) {
    case "differs":
    case "not_set": {
      const value = f.kind === "differs" ? f.yours.join(", ") : `${f.game_uses} (default)`;
      return `<li class="ut99-comparison">
        <div>${escape(f.comment.join(" "))}${where(f.file, f.section, f.key)}</div>
        <div>Yours: <code>${escape(value)}</code></div>
        <div>PG: <code>${escape(f.pg)}</code></div>
        ${useButton(i)}</li>`;
    }
    case "renderer": {
      const line = (key: string, value: string | null) => `${key}=${value ?? "(missing)"}`;
      return `<li><div>Your renderer settings couldn't be checked. Choose a renderer in Video &amp; audio below.</div>
        <details class="src"><summary>INI details</summary>UnrealTournament.ini [Engine.Engine] ${escape(
          [
            line("GameRenderDevice", f.game),
            line("WindowedRenderDevice", f.windowed),
            line("RenderDevice", f.render),
          ].join(", "),
        )}</details></li>`;
    }
  }
}

function fixable(r: Ut99SettingsCheck): number {
  return r.flags.filter((f) => f.kind !== "renderer").length;
}

function body(): string {
  if (check.error !== null) return `<div class="src">Couldn't check your settings: ${escape(check.error)}</div>`;
  const r = check.result;
  if (!r)
    return check.unchecked
      ? `<div class="src">Your settings weren't checked. Click Check for updates to check them.</div>`
      : `<div class="ut99-checking">Checking your settings…</div>`;
  if (r.unavailable !== null) return `<div class="src">${escape(r.unavailable)}</div>`;
  if (r.flags.length === 0) return `<div class="ok">✓ Checked settings match PG</div>`;
  const n = r.flags.length;
  const many = fixable(r);
  const all =
    many > 1
      ? ` <button type="button" class="link-btn" data-ut99-check="all"${
          check.writing || locked ? " disabled" : ""
        }>Use PG's value for all ${many}</button>`
      : "";
  return `<div class="ut99-recommendations">
    <div class="ut99-row warn">${n} setting${n === 1 ? "" : "s"} to review${all}</div>
    <ul>${r.flags.map(flagHtml).join("")}</ul>
    <div class="src">These recommendations are optional. You can still play.</div></div>`;
}

// The notice of what the launcher set is the result of the Play that set
// it; a refused write is the result of its click (ut99-result).
function inner(): string {
  return resultHtml("checkNotice") + body() + resultHtml("check");
}

// The part, inside a holder that is refreshed in place.
export function settingsCheckHtml(): string {
  return `<div id="ut99-check">${inner()}</div>`;
}

function redraw(): void {
  const el = document.getElementById("ut99-check");
  if (el) el.innerHTML = inner();
}

// What the launcher set to keep the required settings: shown whenever it
// comes, with any answer, also one that is not drawn.
function notice(e: Ut99SettingsCheck["enforced"]): void {
  if (e)
    showResult(
      "checkNotice",
      `<div class="ok">${escape(`The launcher set ${e.count} setting${e.count === 1 ? "" : "s"} to PG's value: ${e.reasons.join(" ")}`)}</div>`,
    );
}

// The note and the notice an answer brings: shown whether or not the
// answer itself is drawn.
function messages(r: Ut99SettingsCheck): void {
  if (r.note) showResult("check", `<div class="warn">${escape(r.note)}</div>`);
  notice(r.enforced);
}

// Keep `r` unless the answer on screen was read later; false when it is
// older.
function take(r: Ut99SettingsCheck): boolean {
  messages(r);
  if (r.revision < shownRevision) return false;
  shownRevision = r.revision;
  check.result = r;
  check.error = null;
  check.unchecked = false;
  return true;
}

// The answer that came with the tab's check for updates. Without one (that
// check failed, or the settings list couldn't be read), the settings are
// checked from the list this session already holds; with none held, `why`
// is shown. An answer older than the one on screen (the settings changed
// while the check for updates ran) is checked again from disk.
export async function showUt99SettingsCheck(r: Ut99SettingsCheck | null, why: string | null): Promise<void> {
  if (r === null) return checkLocal(why);
  if (!take(r)) return checkLocal(null);
  redraw();
}

// Check again from the settings list this session already holds: no
// network. With none held, the last answer stays on screen.
export async function refreshUt99SettingsCheckLocal(): Promise<void> {
  return checkLocal(null);
}

// The local check; `why` is shown when the session holds no list, else the
// last answer stays (or, with none, that nothing was checked).
async function checkLocal(why: string | null): Promise<void> {
  const mine = ++asked;
  try {
    const a = await invoke<Ut99LocalCheck>("ut99_settings_check_local");
    notice(a.enforced);
    if (mine !== asked) return redraw();
    if (a.check !== null) take(a.check);
    else if (why !== null) {
      check.result = null;
      check.error = why;
    } else if (check.result === null && check.error === null) check.unchecked = true;
  } catch (err) {
    if (mine !== asked) return;
    check.result = null;
    check.error = String(err);
  }
  redraw();
}

// Whether the game runs; read when the part is drawn next.
export function setUt99SettingsCheckLocked(on: boolean): void {
  locked = on;
}

// The installed tree changed: the old answer was about other files.
export function resetUt99SettingsCheck(): void {
  asked++;
  check.result = null;
  check.error = null;
  check.unchecked = false;
  redraw();
}

// Writes PG's value for one flag, or for all of them; the answer is the
// check after the write (with the error when only some went in). The mouse
// summary is read again: a mouse smoothing setting changes its turn.
async function usePg(command: string, args?: Record<string, string>): Promise<void> {
  if (check.writing) return;
  check.writing = true;
  startUt99Action();
  redraw();
  const mine = ++asked;
  try {
    const r = await invoke<Ut99SettingsCheck>(command, args);
    if (mine === asked) take(r);
    else messages(r);
    void refreshUt99Mouse();
  } catch (err) {
    showResult("check", `<div class="warn">${escape(String(err))}</div>`);
  } finally {
    check.writing = false;
  }
  redraw();
}

async function useOne(i: number): Promise<void> {
  const f = check.result?.flags[i];
  const basis = check.result?.basis;
  if (!f || f.kind === "renderer" || !basis) return;
  await usePg("ut99_settings_use_pg", { basis, file: f.file, section: f.section, key: f.key });
}

async function useAll(): Promise<void> {
  const r = check.result;
  if (!r?.basis) return;
  const basis = r.basis;
  const n = fixable(r);
  const ok = await confirm(`Set all ${n} settings to PG's values? The game must be closed.`, {
    title: "PG's settings",
    kind: "warning",
  });
  if (ok) await usePg("ut99_settings_use_pg_all", { basis });
}

// Wires the buttons. Called once from initUt99.
export function initUt99SettingsCheck(): void {
  if (wired) return;
  wired = true;
  document.getElementById("view-ut99")?.addEventListener("click", (ev) => {
    const t = ev.target as HTMLElement | null;
    const help = t?.closest<HTMLElement>("[data-ut99-open-help]");
    if (help) {
      openUt99Help(help.dataset.ut99OpenHelp || undefined);
      return;
    }
    const btn = t?.closest<HTMLElement>("[data-ut99-check]");
    if (!btn) return;
    if (btn.dataset.ut99Check === "use") void useOne(Number(btn.dataset.i));
    else if (btn.dataset.ut99Check === "all") void useAll();
  });
}
