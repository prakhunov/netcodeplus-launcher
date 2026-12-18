// ---- UT99 tab: mouse row ----------------------------------------------------
//
// Sets the installed game's mouse sensitivity from the centimetres a full
// turn should take at the player's DPI, or from their UT4 sensitivity. The
// backend (src-tauri ut99::mouse) reads the game's User.ini on every call,
// so the field of view and mouse speed used are always the file's current
// ones; this file only keeps what the player typed. While they type, an
// "After" line shows what the button would write, asked from the same
// backend code (a preview that writes nothing).

import { invoke } from "@tauri-apps/api/core";

// Mirrors src-tauri ut99::mouse::Ut99MouseLook: up and down, when MouseY's
// mouse speed differs from MouseX's.
interface Ut99MouseLook {
  speed: number;
  cm360: number | null;
}

// Mirrors src-tauri ut99::mouse::Ut99MouseNow.
interface Ut99MouseNow {
  sensitivity: number | null;
  fov: number;
  cm360: number | null;
  dpi: number | null;
  speed: number;
  look: Ut99MouseLook | null;
}

// Mirrors src-tauri ut99::mouse::Ut99MouseStatus.
interface Ut99MouseStatus {
  dpi: number | null;
  now: Ut99MouseNow | null;
  problem: string | null;
  speed: number | null;
}

// Mirrors src-tauri ut99::mouse::Ut99MouseChange.
interface Ut99MouseChange {
  status: Ut99MouseStatus;
  message: string;
}

// Mirrors src-tauri ut99::mouse::Ut99MousePreview.
interface Ut99MousePreview {
  after: {
    sensitivity: string;
    cm360: number | null;
    dpi: number | null;
    fov: number;
    speed: number;
    look: Ut99MouseLook | null;
    unchanged: boolean;
  } | null;
  refused: string | null;
}

// The two ways to set the sensitivity: from cm at a DPI, or from UT4.
type Source = "cm" | "ut4";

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
  // The "After" line of each source (already escaped HTML); empty = none.
  after: { cm: "", ut4: "" } as Record<Source, string>,
};

let mouseWired = false;
// Count reads and previews, so one overtaken by a newer one (or by a
// change) drops its answer.
let mouseRead = 0;
const previewGen: Record<Source, number> = { cm: 0, ut4: 0 };
// Typing waits this long before asking the backend.
const TYPING_MS = 250;
const timers: Record<"dpi" | Source, number | undefined> = { dpi: undefined, cm: undefined, ut4: undefined };

function escape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function warn(text: string): string {
  return `<div class="warn">${escape(text)}</div>`;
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

// The command and arguments a source's button sends, or why it can't be
// sent. The preview uses the same, so it refuses in the same words.
function request(source: Source): { set: string; preview: string; args: Record<string, unknown> } | string {
  if (source === "cm") {
    const dpi = typedDpi();
    const cm360 = typedNumber(mouse.cm);
    if (dpi === null) return "Type your mouse DPI as a whole number.";
    if (cm360 === null) return "Type the centimetres for a full turn.";
    return { set: "ut99_set_mouse", preview: "ut99_preview_mouse", args: { dpi, cm360 } };
  }
  const sensitivity = typedNumber(mouse.ut4Sensitivity);
  const fov = typedNumber(mouse.ut4Fov) ?? (mouse.ut4Fov.trim() === "" ? 100 : null);
  if (sensitivity === null) return "Type your UT4 sensitivity.";
  if (fov === null) return "Type your UT4 field of view.";
  return {
    set: "ut99_mouse_from_ut4",
    preview: "ut99_preview_mouse_from_ut4",
    args: { sensitivity, fov, dpi: typedDpi() },
  };
}

// Run `fn` once typing in `key` has paused.
function afterTyping(key: "dpi" | Source, fn: () => void): void {
  clearTimeout(timers[key]);
  timers[key] = window.setTimeout(fn, TYPING_MS);
}

export function initUt99Mouse(): void {
  if (mouseWired) return;
  mouseWired = true;
  const view = document.getElementById("view-ut99");
  // `input` also fires for the number fields' arrows.
  view?.addEventListener("input", (ev) => {
    const t = ev.target as HTMLInputElement | null;
    if (t?.id === "ut99-dpi") {
      mouse.dpi = t.value;
      // The DPI changes the Now line and both After lines.
      afterTyping("dpi", () => {
        void readNow();
        void preview("cm");
        void preview("ut4");
      });
    }
    if (t?.id === "ut99-cm360") {
      mouse.cm = t.value;
      afterTyping("cm", () => void preview("cm"));
    }
    if (t?.id === "ut99-ut4-sens" || t?.id === "ut99-ut4-fov") {
      if (t.id === "ut99-ut4-sens") mouse.ut4Sensitivity = t.value;
      else mouse.ut4Fov = t.value;
      afterTyping("ut4", () => void preview("ut4"));
    }
  });
  view?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99-mouse]");
    if (!btn || btn.disabled) return;
    if (btn.dataset.ut99Mouse === "cm" || btn.dataset.ut99Mouse === "ut4") void change(btn.dataset.ut99Mouse);
  });
}

// Called when the tab refreshes: re-read the game's mouse values, and redo
// the After lines that are shown (the file may have changed).
export async function refreshUt99Mouse(): Promise<void> {
  (["cm", "ut4"] as const).filter((s) => mouse.after[s] !== "").forEach((s) => void preview(s));
  await readNow();
}

// Re-read the game's mouse values (cm/360 at the typed DPI) and redraw.
async function readNow(): Promise<void> {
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

// Ask what `source`'s button would write now and show it as its After line.
// An empty main field shows no line.
async function preview(source: Source): Promise<void> {
  const mine = ++previewGen[source];
  const field = source === "cm" ? mouse.cm : mouse.ut4Sensitivity;
  const req = request(source);
  let line: string;
  if (field.trim() === "") line = "";
  else if (typeof req === "string") line = warn(req);
  else {
    try {
      line = afterHtml(source, await invoke<Ut99MousePreview>(req.preview, req.args));
    } catch (err) {
      line = warn(String(err));
    }
  }
  if (mine !== previewGen[source]) return;
  mouse.after[source] = line;
  drawMouseParts();
}

// "Up and down: 37.50 cm for a full turn, because their mouse speed is
// 0.8." for MouseY's own speed; empty when it has none.
function lookHtml(look: Ut99MouseLook | null): string {
  if (!look) return "";
  const turn = look.cm360 !== null ? `${look.cm360.toFixed(2)} cm for a full turn` : "a different turn";
  return `<div class="src">${escape(`Up and down: ${turn}, because their mouse speed is ${look.speed}.`)}</div>`;
}

// The After line for a preview.
function afterHtml(source: Source, p: Ut99MousePreview): string {
  if (p.refused !== null || p.after === null) return warn(p.refused ?? "");
  const a = p.after;
  let text: string;
  if (a.unchanged)
    text =
      source === "ut4"
        ? "After: no change. Your sensitivity already turns the same as in UT4."
        : "After: no change. Your sensitivity already gives this turn.";
  else {
    const values = `(sensitivity ${a.sensitivity}, mouse speed ${a.speed}, field of view ${a.fov})`;
    const cm = a.cm360 !== null && a.dpi !== null ? `${a.cm360.toFixed(2)} cm for a full turn at ${a.dpi} DPI` : null;
    if (source === "cm") text = `After: ${cm ?? "the turn you typed"} ${values}.`;
    else text = cm ? `After: ${cm}, the same as in UT4 ${values}.` : `After: the same turn as in UT4 ${values}.`;
  }
  return `<div class="src">${escape(text)}</div>${a.unchanged ? "" : lookHtml(a.look)}`;
}

// What the game has now, read from its User.ini. When the turn can't be
// worked out, why, and the mouse speed when it could be read.
function nowHtml(): string {
  const s = mouse.status;
  if (!s) return "";
  if (s.problem)
    return `${warn(s.problem)}${
      s.speed !== null ? `<div class="src">${escape(`Your mouse speed is ${s.speed}.`)}</div>` : ""
    }`;
  const now = s.now;
  if (!now) return "";
  const values = `mouse speed ${now.speed}, field of view ${now.fov}`;
  let line: string;
  if (now.sensitivity === null) line = `Your game has no mouse sensitivity set yet (${values}).`;
  else if (now.cm360 !== null && now.dpi !== null)
    line = `Now: ${now.cm360.toFixed(2)} cm for a full turn at ${now.dpi} DPI (sensitivity ${now.sensitivity}, ${values}).`;
  else line = `Now: sensitivity ${now.sensitivity}, ${values}. Type your DPI to see it in cm.`;
  return `<div class="src">${escape(line)}</div>${lookHtml(now.look)}`;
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
        <button type="button" data-ut99-mouse="cm"${dis}>Set sensitivity</button>
      </div>
      <div id="ut99-mouse-now">${nowHtml()}</div>
      <div id="ut99-mouse-after-cm">${mouse.after.cm}</div>
      <div class="src">Your field of view and mouse speed change how far you turn. If you change them, set this again. Mouse speed is the Speed= number of MouseX under [Engine.Input] in your User.ini (MouseY for up and down).</div>
      <div class="controls ut99-mouse-row">
        <label>UT4 sensitivity<input id="ut99-ut4-sens" type="number" min="0.05" max="10" step="0.01" value="${escape(
          mouse.ut4Sensitivity,
        )}"${dis} /></label>
        <label>UT4 field of view<input id="ut99-ut4-fov" type="number" min="80" max="120" step="1" placeholder="100" value="${escape(
          mouse.ut4Fov,
        )}"${dis} /></label>
        <button type="button" data-ut99-mouse="ut4"${dis}>Use my UT4 sensitivity</button>
      </div>
      <div id="ut99-mouse-after-ut4">${mouse.after.ut4}</div>
      <div class="src">Type both as UT4's settings show them. You then turn as far per hand movement as in UT4.</div>
      <div id="ut99-mouse-msg">${mouse.message}</div>
    </div>`;
}

// Redraw the row's text and the controls' disabled state, leaving the
// inputs (and what has focus) alone.
function drawMouseParts(): void {
  const parts: [string, string][] = [
    ["ut99-mouse-now", nowHtml()],
    ["ut99-mouse-after-cm", mouse.after.cm],
    ["ut99-mouse-after-ut4", mouse.after.ut4],
    ["ut99-mouse-msg", mouse.message],
  ];
  parts.forEach(([id, html]) => {
    const el = document.getElementById(id);
    if (el) el.innerHTML = html;
  });
  const off = mouse.busy || mouse.tabBusy;
  document
    .querySelectorAll<HTMLInputElement | HTMLButtonElement>("#ut99-mouse input, #ut99-mouse button")
    .forEach((el) => (el.disabled = off));
}

// Send `source`'s button. A change that went through hides both After lines
// (and drops previews still on their way) until the player types again.
async function change(source: Source): Promise<void> {
  if (mouse.busy) return;
  const req = request(source);
  if (typeof req === "string") {
    mouse.message = `<span class="warn">${escape(req)}</span>`;
    return drawMouseParts();
  }
  mouse.busy = true;
  mouse.message = "";
  drawMouseParts();
  ++mouseRead;
  try {
    const c = await invoke<Ut99MouseChange>(req.set, req.args);
    mouse.status = c.status;
    mouse.message = `<span class="ok">${escape(c.message)}</span>`;
    clearTimeout(timers.dpi);
    (["cm", "ut4"] as const).forEach((s) => {
      ++previewGen[s];
      clearTimeout(timers[s]);
      mouse.after[s] = "";
    });
  } catch (err) {
    mouse.message = `<span class="warn">${escape(String(err))}</span>`;
  } finally {
    mouse.busy = false;
  }
  drawMouseParts();
}
