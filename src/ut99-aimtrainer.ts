// ---- UT99 tab: aim trainer button ---------------------------------------------
//
// "Aim trainer" under Play, shown only when the backend (src-tauri
// ut99::aimtrainer) says every file of RT's aim trainer is in the game with
// PG's bytes; the tab never guesses from the maps list. The trainer comes
// with PG's maps, so the status is asked again whenever their line changes.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

// Mirrors src-tauri ut99::aimtrainer::Ut99AimTrainer.
interface Ut99AimTrainer {
  ready: boolean;
  version: string | null;
  line: string;
  problem: boolean;
}

const trainer = {
  status: { ready: false, version: null, line: "", problem: false } as Ut99AimTrainer,
  // Play is off (e.g. the Visual C++ runtime is missing).
  disabled: false,
  // A start from this button is running.
  starting: false,
  message: "",
};
let wired = false;
let asked = 0;

function escape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function inner(): string {
  const s = trainer.status;
  const button = s.ready
    ? `<div class="game-install-actions"><button type="button" data-ut99-aim="play"${
        trainer.disabled || trainer.starting ? " disabled" : ""
      }>Aim trainer</button></div>
      <div class="src">${
        s.version ? `Aim trainer ${escape(s.version)}. ` : ""
      }Made by RT (MIT licence). Practise your aim offline.</div>`
    : "";
  const line = s.line ? `<div class="${s.problem ? "warn" : "src"}">${escape(s.line)}</div>` : "";
  return button + line + trainer.message;
}

// The button, inside a holder that is refreshed in place.
export function aimTrainerHtml(disabled: boolean): string {
  trainer.disabled = disabled;
  return `<div id="ut99-aimtrainer">${inner()}</div>`;
}

function redraw(): void {
  const el = document.getElementById("ut99-aimtrainer");
  if (el) el.innerHTML = inner();
}

// Ask whether the button shows. Only the latest answer is drawn.
export async function refreshUt99AimTrainer(): Promise<void> {
  const mine = ++asked;
  try {
    const s = await invoke<Ut99AimTrainer>("ut99_aimtrainer_status");
    if (mine !== asked) return;
    trainer.status = s;
  } catch {
    if (mine !== asked) return;
    trainer.status = { ready: false, version: null, line: "", problem: false };
  }
  redraw();
}

// The installed tree changed: drop the old tree's answer at once (and any
// still on its way). It is asked again once the new tree's maps line settles.
export function resetUt99AimTrainer(): void {
  asked++;
  trainer.status = { ready: false, version: null, line: "", problem: false };
  trainer.message = "";
  redraw();
}

async function startTrainer(): Promise<void> {
  if (trainer.starting) return;
  trainer.starting = true;
  trainer.message = "";
  redraw();
  try {
    await invoke("ut99_aimtrainer_launch");
    trainer.message = `<div class="ok">Started the aim trainer.</div>`;
  } catch (err) {
    trainer.message = `<div class="warn">${escape(String(err))}</div>`;
  } finally {
    trainer.starting = false;
  }
  await refreshUt99AimTrainer();
}

// Wires the button and follows the maps line. Called once at launcher start.
export function initUt99AimTrainer(): void {
  if (wired) return;
  wired = true;
  document.getElementById("view-ut99")?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99-aim]");
    if (!btn || btn.disabled) return;
    void startTrainer();
  });
  // Not during a download (its progress is reported often); once it settles.
  void listen<{ busy: boolean }>("ut99-content", (e) => {
    if (!e.payload.busy) void refreshUt99AimTrainer();
  });
}
