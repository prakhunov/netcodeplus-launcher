// ---- UT99 tab: mouse row ----------------------------------------------------
//
// Sets the installed game's mouse sensitivity from the centimetres a full
// turn should take at the player's DPI, or from their UT4 sensitivity. The
// backend (src-tauri ut99::mouse) reads the game's User.ini on every call,
// so the field of view and mouse speed used are always the file's current
// ones; this file only keeps what the player typed.

import { invoke } from "@tauri-apps/api/core";

// Mirrors src-tauri ut99::mouse::Ut99MouseNow.
interface Ut99MouseNow {
  sensitivity: number | null;
  fov: number;
  cm360: number | null;
  dpi: number | null;
  look_speed_differs: boolean;
}

// Mirrors src-tauri ut99::mouse::Ut99MouseStatus.
interface Ut99MouseStatus {
  dpi: number | null;
  now: Ut99MouseNow | null;
  problem: string | null;
}

// Mirrors src-tauri ut99::mouse::Ut99MouseChange.
interface Ut99MouseChange {
  status: Ut99MouseStatus;
  message: string;
}

const mouse = {
  status: null as Ut99MouseStatus | null,
  // What the player typed, kept across redraws of the tab.
  dpi: "",
  cm: "",
  ut4Sensitivity: "",
  ut4Fov: "",
  // A change from this window is running.
  busy: false,
  // The tab disables its controls (an install or another change runs).
  tabBusy: false,
  // One-line result of the last change (already escaped HTML).
  message: "",
};

let mouseWired = false;
// Counts reads, so one overtaken by a newer one drops its answer.
let mouseRead = 0;
let dpiTimer: number | undefined;

function escape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

// The typed DPI as a whole number, or null.
function typedDpi(): number | null {
  const n = Number(mouse.dpi.trim());
  return mouse.dpi.trim() !== "" && Number.isInteger(n) && n > 0 ? n : null;
}

function typedNumber(text: string): number | null {
  const n = Number(text.trim());
  return text.trim() !== "" && Number.isFinite(n) ? n : null;
}

export function initUt99Mouse(): void {
  if (mouseWired) return;
  mouseWired = true;
  const view = document.getElementById("view-ut99");
  view?.addEventListener("input", (ev) => {
    const t = ev.target as HTMLInputElement | null;
    if (t?.id === "ut99-dpi") {
      mouse.dpi = t.value;
      clearTimeout(dpiTimer);
      dpiTimer = window.setTimeout(() => void refreshUt99Mouse(), 300);
    }
    if (t?.id === "ut99-cm360") mouse.cm = t.value;
    if (t?.id === "ut99-ut4-sens") mouse.ut4Sensitivity = t.value;
    if (t?.id === "ut99-ut4-fov") mouse.ut4Fov = t.value;
  });
  view?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99-mouse]");
    if (!btn || btn.disabled) return;
    if (btn.dataset.ut99Mouse === "set") void setFromCm();
    if (btn.dataset.ut99Mouse === "ut4") void setFromUt4();
  });
}

// Re-read the game's mouse values (cm/360 at the typed DPI) and redraw the
// row's text. Called when the tab refreshes and when the DPI is typed.
export async function refreshUt99Mouse(): Promise<void> {
  const mine = ++mouseRead;
  try {
    const s = await invoke<Ut99MouseStatus>("ut99_mouse", { dpi: typedDpi() });
    if (mine !== mouseRead) return;
    keep(s);
  } catch (err) {
    if (mine !== mouseRead) return;
    mouse.message = `<span class="warn">${escape(String(err))}</span>`;
  }
  drawMouseParts();
}

function keep(s: Ut99MouseStatus): void {
  mouse.status = s;
  // The first time, fill in the remembered DPI and the current turn.
  if (mouse.dpi.trim() === "" && s.dpi !== null) mouse.dpi = String(s.dpi);
  const cm = s.now?.cm360;
  if (mouse.cm.trim() === "" && cm != null) mouse.cm = cm.toFixed(2);
}

// What the game has now, read from its User.ini.
function nowHtml(): string {
  const s = mouse.status;
  if (!s) return "";
  if (s.problem) return `<div class="warn">${escape(s.problem)}</div>`;
  const now = s.now;
  if (!now) return "";
  const fov = `field of view ${now.fov}`;
  let line: string;
  if (now.sensitivity === null) line = `Your game has no mouse sensitivity set yet (${fov}).`;
  else if (now.cm360 !== null && now.dpi !== null)
    line = `Now: ${now.cm360.toFixed(2)} cm for a full turn at ${now.dpi} DPI (sensitivity ${now.sensitivity}, ${fov}).`;
  else line = `Now: sensitivity ${now.sensitivity} at ${fov}. Type your DPI to see it in cm.`;
  const look = now.look_speed_differs
    ? `<div class="src">In your settings, up and down turn at another speed than left and right. This sets left and right; up and down change with it.</div>`
    : "";
  return `<div class="src">${escape(line)}</div>${look}`;
}

// The mouse row, shown with the installed game. `disabled` is the tab's own
// busy state.
export function mouseHtml(disabled: boolean): string {
  mouse.tabBusy = disabled;
  const dis = mouse.busy || disabled ? " disabled" : "";
  return `
    <div id="ut99-mouse" class="ut99-mouse">
      <div class="controls ut99-mouse-row">
        <label>Mouse DPI<input id="ut99-dpi" type="number" min="100" max="64000" step="50" value="${escape(
          mouse.dpi,
        )}"${dis} /></label>
        <label>cm for a full turn<input id="ut99-cm360" type="number" min="1" max="300" step="0.1" value="${escape(
          mouse.cm,
        )}"${dis} /></label>
        <button type="button" data-ut99-mouse="set"${dis}>Set sensitivity</button>
      </div>
      <div id="ut99-mouse-now">${nowHtml()}</div>
      <div class="src">Your field of view changes how far you turn. If you change it in the game, set this again.</div>
      <div class="controls ut99-mouse-row">
        <label>UT4 sensitivity<input id="ut99-ut4-sens" type="number" min="0.05" max="10" step="0.01" value="${escape(
          mouse.ut4Sensitivity,
        )}"${dis} /></label>
        <label>UT4 field of view<input id="ut99-ut4-fov" type="number" min="80" max="120" step="1" placeholder="100" value="${escape(
          mouse.ut4Fov,
        )}"${dis} /></label>
        <button type="button" data-ut99-mouse="ut4"${dis}>Use my UT4 sensitivity</button>
      </div>
      <div class="src">Type both as UT4's settings show them. You then turn as far per hand movement as in UT4.</div>
      <div id="ut99-mouse-msg">${mouse.message}</div>
    </div>`;
}

// Redraw the row's text and the controls' disabled state, leaving the
// inputs (and what has focus) alone.
function drawMouseParts(): void {
  const now = document.getElementById("ut99-mouse-now");
  if (now) now.innerHTML = nowHtml();
  const msg = document.getElementById("ut99-mouse-msg");
  if (msg) msg.innerHTML = mouse.message;
  const off = mouse.busy || mouse.tabBusy;
  document
    .querySelectorAll<HTMLInputElement | HTMLButtonElement>("#ut99-mouse input, #ut99-mouse button")
    .forEach((el) => (el.disabled = off));
}

async function change(command: string, args: Record<string, unknown>): Promise<void> {
  if (mouse.busy) return;
  mouse.busy = true;
  mouse.message = "";
  drawMouseParts();
  ++mouseRead;
  try {
    const c = await invoke<Ut99MouseChange>(command, args);
    mouse.status = c.status;
    mouse.message = `<span class="ok">${escape(c.message)}</span>`;
  } catch (err) {
    mouse.message = `<span class="warn">${escape(String(err))}</span>`;
  } finally {
    mouse.busy = false;
  }
  drawMouseParts();
}

function refuse(text: string): void {
  mouse.message = `<span class="warn">${escape(text)}</span>`;
  drawMouseParts();
}

async function setFromCm(): Promise<void> {
  const dpi = typedDpi();
  const cm360 = typedNumber(mouse.cm);
  if (dpi === null) return refuse("Type your mouse DPI as a whole number.");
  if (cm360 === null) return refuse("Type the centimetres for a full turn.");
  await change("ut99_set_mouse", { dpi, cm360 });
}

async function setFromUt4(): Promise<void> {
  const sensitivity = typedNumber(mouse.ut4Sensitivity);
  const fov = typedNumber(mouse.ut4Fov) ?? (mouse.ut4Fov.trim() === "" ? 100 : null);
  if (sensitivity === null) return refuse("Type your UT4 sensitivity.");
  if (fov === null) return refuse("Type your UT4 field of view.");
  await change("ut99_mouse_from_ut4", { sensitivity, fov, dpi: typedDpi() });
}
