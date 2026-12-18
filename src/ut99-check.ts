// ---- UT99 tab: settings check ----------------------------------------------
//
// A short part under the installed game that lists the settings PG checks
// (vertical sync, how the mouse is read) whose value in the player's own ini
// files differs from PG's. The backend (src-tauri ut99::check) reads the
// files fresh on every call; nothing here changes a value. Asked again when
// the tab refreshes and after a settings reset or a renderer change.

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
}

const check = {
  result: null as Ut99SettingsCheck | null,
  error: null as string | null,
};
let asked = 0;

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

function flagHtml(f: Flag): string {
  switch (f.kind) {
    case "differs":
      return `<li><div>${escape(f.comment.join(" "))}</div>
        <div>Yours: <code>${escape(f.yours.join(", "))}</code>. PG's: <code>${escape(f.pg)}</code>.</div>
        ${where(f.file, f.section, f.key)}</li>`;
    case "not_set":
      return `<li><div>${escape(f.comment.join(" "))}</div>
        <div>Not set in your file, so the game uses <code>${escape(f.game_uses)}</code>. PG's: <code>${escape(
          f.pg,
        )}</code>.</div>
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

function inner(): string {
  if (check.error !== null) return `<div class="src">Couldn't check your settings: ${escape(check.error)}</div>`;
  const r = check.result;
  if (!r) return `<div class="ut99-checking">Checking your settings…</div>`;
  if (r.unavailable !== null) return `<div class="src">${escape(r.unavailable)}</div>`;
  if (r.flags.length === 0) return `<div class="src">Your settings match PG's on the ones we check.</div>`;
  const n = r.flags.length;
  return `<div class="warn">${n} setting${n === 1 ? " differs" : "s differ"} from what PG recommends.</div>
    <ul style="margin:0.3rem 0 0;padding-left:1.2rem">${r.flags.map(flagHtml).join("")}</ul>`;
}

// The part, inside a holder that is refreshed in place.
export function settingsCheckHtml(): string {
  return `<div id="ut99-check" style="margin-top:0.6rem">${inner()}</div>`;
}

function redraw(): void {
  const el = document.getElementById("ut99-check");
  if (el) el.innerHTML = inner();
}

// Check again. The last answer stays on screen until the new one arrives;
// only the latest answer is drawn.
export async function refreshUt99SettingsCheck(): Promise<void> {
  const mine = ++asked;
  try {
    const r = await invoke<Ut99SettingsCheck>("ut99_settings_check");
    if (mine !== asked) return;
    check.result = r;
    check.error = null;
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
  redraw();
}
