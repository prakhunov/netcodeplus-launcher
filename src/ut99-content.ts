// ---- UT99 tab: PG maps status line ------------------------------------------
//
// One line under the installed game saying where PG's maps and server files
// stand. The backend (src-tauri ut99::content) downloads them in the
// background and puts them into the game while it is closed; this file only
// starts a round and shows its line.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

// Mirrors src-tauri ut99::content::Ut99ContentView.
interface Ut99ContentView {
  line: string;
  note: string;
  busy: boolean;
  problem: boolean;
}

let view: Ut99ContentView = { line: "", note: "", busy: false, problem: false };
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
  const line = view.line ? `<div class="${view.problem ? "warn" : "src"}">${escape(view.line)}</div>` : "";
  const note = view.note ? `<div class="src">${escape(view.note)}</div>` : "";
  return line + note;
}

// The line, inside a holder the event listener refreshes in place.
export function contentHtml(): string {
  return `<div id="ut99-content">${inner()}</div>`;
}

function redraw(): void {
  const el = document.getElementById("ut99-content");
  if (el) el.innerHTML = inner();
}

export async function initUt99Content(): Promise<void> {
  if (wired) return;
  wired = true;
  await listen<Ut99ContentView>("ut99-content", (e) => {
    view = e.payload;
    redraw();
  });
}

// Start a background round (download, then place when the game is closed).
// Returns at once; never waits on downloads.
export function syncUt99Content(): void {
  invoke<Ut99ContentView>("ut99_content_sync")
    .then((v) => {
      view = v;
      redraw();
    })
    .catch(() => {});
}
