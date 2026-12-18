// ---- UT99 tab: PG maps status line ------------------------------------------
//
// One line under the installed game saying where PG's maps and server files
// stand, with a bar while they download. The backend (src-tauri
// ut99::content) runs the rounds on a schedule of its own, started once at
// launcher start; this file starts it, asks for a round when the tab shows an
// installed game, and shows what it reports.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

// Mirrors src-tauri ut99::content::Ut99ContentView.
interface Ut99ContentView {
  line: string;
  note: string;
  busy: boolean;
  problem: boolean;
  done: number;
  total: number;
}

let view: Ut99ContentView = { line: "", note: "", busy: false, problem: false, done: 0, total: 0 };
let wired = false;

function escape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function inner(): string {
  const bar =
    view.busy && view.total > 0
      ? `<div class="game-progress"><div class="game-progress-bar" style="width:${Math.floor(
          (Math.min(view.done, view.total) / view.total) * 100,
        )}%"></div></div>`
      : "";
  const line = view.line ? `<div class="${view.problem ? "warn" : "src"}">${escape(view.line)}</div>` : "";
  const note = view.note ? `<div class="src">${escape(view.note)}</div>` : "";
  return bar + line + note;
}

// The line, inside a holder the event listener refreshes in place.
export function contentHtml(): string {
  return `<div id="ut99-content">${inner()}</div>`;
}

function redraw(): void {
  const el = document.getElementById("ut99-content");
  if (el) el.innerHTML = inner();
}

// Listens for the backend's reports and starts its schedule (a first round
// right away when UT99 is installed). Called once at launcher start.
export async function initUt99Content(): Promise<void> {
  if (wired) return;
  wired = true;
  await listen<Ut99ContentView>("ut99-content", (e) => {
    view = e.payload;
    redraw();
  });
  void invoke("ut99_content_start").catch(() => {});
}

// Ask for a round now (the backend decides whether one is needed). Returns
// at once; never waits on downloads.
export function syncUt99Content(): void {
  invoke<Ut99ContentView>("ut99_content_sync")
    .then((v) => {
      view = v;
      redraw();
    })
    .catch(() => {});
}
