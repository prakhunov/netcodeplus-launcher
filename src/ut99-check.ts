// ---- UT99 tab: settings check ----------------------------------------------
//
// A short part under the installed game that lists the settings PG checks
// (vertical sync, how the mouse is read) whose value in the player's own ini
// files differs from PG's, each with a "Use PG's value" button, plus one
// for all of them. The backend (src-tauri ut99::check) reads the files fresh
// on every call and writes only when the player clicks, with the game
// closed. It also keeps the settings PG's servers require; when it changed
// one, this part says so once. Asked again when the tab refreshes, after a
// settings reset or a renderer change, and after Play.
//
// Also the note about old ini files, shown where a player looks before and
// after installing.

import { confirm } from "@tauri-apps/plugin-dialog";

import { invoke } from "./ut99-log";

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
interface Ut99SettingsCheck {
  flags: Flag[];
  unavailable: string | null;
  enforced: { count: number; reasons: string[] } | null;
  // What the flags were worked out for; sent back with "Use PG's value".
  basis: string | null;
  // Why a "Use PG's value" wrote nothing.
  note: string | null;
}

const check = {
  result: null as Ut99SettingsCheck | null,
  error: null as string | null,
  // What the launcher set to keep the settings our servers require, shown
  // with the answer it came with; the next answer drops it.
  notice: "",
  // A "Use PG's value" write is running.
  writing: false,
  // A refused or failed write, for the player.
  message: "",
};
let asked = 0;
let wired = false;

function escape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function where(file: string, section: string, key: string): string {
  return `<div class="src">${escape(file)} [${escape(section)}] ${escape(key)}</div>`;
}

function useButton(i: number): string {
  return ` <button type="button" class="link-btn" data-ut99-check="use" data-i="${i}"${
    check.writing ? " disabled" : ""
  }>Use PG's value</button>`;
}

function flagHtml(f: Flag, i: number): string {
  switch (f.kind) {
    case "differs":
      return `<li><div>${escape(f.comment.join(" "))}</div>
        <div>Yours: <code>${escape(f.yours.join(", "))}</code>. PG's: <code>${escape(f.pg)}</code>.${useButton(
          i,
        )}</div>
        ${where(f.file, f.section, f.key)}</li>`;
    case "not_set":
      return `<li><div>${escape(f.comment.join(" "))}</div>
        <div>Not set in your file, so the game uses <code>${escape(f.game_uses)}</code>. PG's: <code>${escape(
          f.pg,
        )}</code>.${useButton(i)}</div>
        ${where(f.file, f.section, f.key)}</li>`;
    case "renderer": {
      const line = (key: string, value: string | null) => `${key}=${value ?? "(missing)"}`;
      return `<li><div>Your game's renderer lines don't all name one of the renderers above, so your renderer settings weren't checked. Pick a renderer above to fix it.</div>
        <div class="src">UnrealTournament.ini [Engine.Engine] ${escape(
          [
            line("GameRenderDevice", f.game),
            line("WindowedRenderDevice", f.windowed),
            line("RenderDevice", f.render),
          ].join(", "),
        )}</div></li>`;
    }
  }
}

function fixable(r: Ut99SettingsCheck): number {
  return r.flags.filter((f) => f.kind !== "renderer").length;
}

function body(): string {
  if (check.error !== null) return `<div class="src">Couldn't check your settings: ${escape(check.error)}</div>`;
  const r = check.result;
  if (!r) return `<div class="ut99-checking">Checking your settings…</div>`;
  if (r.unavailable !== null) return `<div class="src">${escape(r.unavailable)}</div>`;
  if (r.flags.length === 0) return `<div class="src">Your settings match PG's on the ones we check.</div>`;
  const n = r.flags.length;
  const many = fixable(r);
  const all =
    many > 1
      ? ` <button type="button" class="link-btn" data-ut99-check="all"${
          check.writing ? " disabled" : ""
        }>Use PG's value for all ${many}</button>`
      : "";
  return `<div class="warn">${n} setting${n === 1 ? " differs" : "s differ"} from what PG recommends.${all}</div>
    <ul style="margin:0.3rem 0 0;padding-left:1.2rem">${r.flags.map(flagHtml).join("")}</ul>`;
}

function inner(): string {
  const notice = check.notice ? `<div class="ok">${escape(check.notice)}</div>` : "";
  const message = check.message ? `<div class="warn">${escape(check.message)}</div>` : "";
  return notice + body() + message;
}

// The part, inside a holder that is refreshed in place.
export function settingsCheckHtml(): string {
  return `<div id="ut99-check" style="margin-top:0.6rem">${inner()}</div>`;
}

function redraw(): void {
  const el = document.getElementById("ut99-check");
  if (el) el.innerHTML = inner();
}

function take(r: Ut99SettingsCheck): void {
  check.result = r;
  check.error = null;
  check.message = r.note ?? "";
  const e = r.enforced;
  check.notice = e
    ? `The launcher set ${e.count} setting${e.count === 1 ? "" : "s"} our servers require: ${e.reasons.join(" ")}`
    : "";
}

// Check again. The last answer stays on screen until the new one arrives;
// only the latest answer is drawn.
export async function refreshUt99SettingsCheck(): Promise<void> {
  const mine = ++asked;
  try {
    const r = await invoke<Ut99SettingsCheck>("ut99_settings_check");
    if (mine !== asked) return;
    take(r);
  } catch (err) {
    if (mine !== asked) return;
    check.result = null;
    check.error = String(err);
  }
  redraw();
}

// The installed tree changed: the old answer was about other files.
export function resetUt99SettingsCheck(): void {
  asked++;
  check.result = null;
  check.error = null;
  check.notice = "";
  check.message = "";
  redraw();
}

// Writes PG's value for one flag, or for all of them; the answer is the
// check after the write.
async function usePg(command: string, args?: Record<string, string>): Promise<void> {
  if (check.writing) return;
  check.writing = true;
  check.message = "";
  redraw();
  const mine = ++asked;
  try {
    const r = await invoke<Ut99SettingsCheck>(command, args);
    if (mine === asked) take(r);
  } catch (err) {
    check.message = String(err);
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

// The note about old ini files, with a link into the Help view. It stands at
// the top of the tab, before and after the install, where nobody misses it.
export function oldIniNoteHtml(): string {
  return `<div class="ut99-old-ini" role="note"><strong>Don't copy your old ini files into this install.</strong>
    Old <code>UnrealTournament.ini</code>, <code>User.ini</code> and <code>InstaGibPlus.ini</code> files undo what this install sets up.
    Set your keys in the game's controls menu instead.
    <button type="button" class="link-btn" data-ut99-open-help>Read why</button></div>`;
}

// Wires the buttons. Called once from initUt99.
export function initUt99SettingsCheck(): void {
  if (wired) return;
  wired = true;
  document.getElementById("view-ut99")?.addEventListener("click", (ev) => {
    const t = ev.target as HTMLElement | null;
    if (t?.closest("[data-ut99-open-help]")) {
      document.getElementById("ut99-help-toggle")?.click();
      return;
    }
    const btn = t?.closest<HTMLElement>("[data-ut99-check]");
    if (!btn) return;
    if (btn.dataset.ut99Check === "use") void useOne(Number(btn.dataset.i));
    else if (btn.dataset.ut99Check === "all") void useAll();
  });
}
