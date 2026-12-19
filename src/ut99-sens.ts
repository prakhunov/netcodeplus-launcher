// ---- UT99 tab: mouse sensitivity card ---------------------------------------
//
// Sets the installed game's mouse sensitivity from the centimetres a full
// turn should take at the player's DPI, or from their UT4 sensitivity, at
// the field of view in the editor. The backend (src-tauri ut99::mouse) reads
// the game's User.ini on every call, so the mouse speed used is always the
// file's current one; this file only keeps what the player typed. The field
// of view box shows the file's until the player types in it; Apply sends a
// field of view only when the player typed one, and the backend then writes
// it together with the sensitivity. A change that rests on a box the player
// did not type in (the field of view, or the distance shown at a DPI) sends
// the basis that box was filled from; the backend refuses it when User.ini
// changed since (in the game, by a settings import or by a restore of PG's
// User.ini), and the boxes are read again. Opening the editor reads the
// file again, and Apply waits while a read is on its way, so it never sends
// a box that is about to change. The card shows a short summary of what the
// game has now; "Adjust sensitivity" and "Match my UT4 sensitivity" open the
// editor below it, one way (and its fields) at a time; the field of view is
// shared by both. While they type, an "After" line shows what Apply would
// write, asked from the same backend code (a preview that writes nothing).
// When a setting the turn formula does not model is on (mouse smoothing,
// acceleration), every distance says "about" and the summary says why.

import { invoke } from "./ut99-log";
import "./ut99-sens.css";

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
  // Why the turn is only approximate, one sentence each; empty when exact.
  inexact: string[];
}

// Mirrors src-tauri ut99::mouse::Ut99MouseBasis: what the boxes the player
// did not type in were filled from. Opaque; sent back with a change.
interface Ut99MouseBasis {
  values: string;
  dpi: number | null;
}

// Mirrors src-tauri ut99::mouse::Ut99MouseStatus.
interface Ut99MouseStatus {
  dpi: number | null;
  now: Ut99MouseNow | null;
  problem: string | null;
  speed: number | null;
  basis: Ut99MouseBasis | null;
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
    approximate: boolean;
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
  // The game's field of view, as the shared box shows it.
  fov: "",
  // The player has typed in the DPI / distance / field of view box. Until
  // then the boxes show what the game has now (remembered DPI, current turn
  // at that DPI, current field of view); after it, nothing but the player
  // changes them.
  dpiTyped: false,
  cmTyped: false,
  fovTyped: false,
  // A change from this window is running.
  busy: false,
  // A read of the game's values is on its way (or waits for typing in the
  // DPI box to pause): the boxes the player did not type in may still
  // change, so Apply waits.
  refreshing: false,
  // The tab disables its controls (an install or another change runs).
  tabBusy: false,
  // One-line result of the last change (already escaped HTML).
  message: "",
  // The "After" line of each source (already escaped HTML); empty = none.
  after: { cm: "", ut4: "" } as Record<Source, string>,
  // The editor is open, showing `mode`'s fields; `opener` is the summary
  // button that opened it, which gets focus back on Done.
  open: false,
  mode: "cm" as Source,
  opener: "cm" as Source,
};

let mouseWired = false;
// Count reads and previews, so one overtaken by a newer one (or by a
// change) drops its answer.
let mouseRead = 0;
const previewGen: Record<Source, number> = { cm: 0, ut4: 0 };
// Typing waits this long before asking the backend.
const TYPING_MS = 250;
const timers: Record<"dpi" | "fov" | Source, number | undefined> = {
  dpi: undefined,
  fov: undefined,
  cm: undefined,
  ut4: undefined,
};

function escape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

// Put `value` in the input `id` (when drawn), so the box shows what is kept.
function setBox(id: string, value: string): void {
  const el = document.getElementById(id) as HTMLInputElement | null;
  if (el && el.value !== value) el.value = value;
}

// Take what the boxes show as what is kept, so a change sends exactly the
// values on screen.
function readBoxes(): void {
  const box = (id: string): string | null => (document.getElementById(id) as HTMLInputElement | null)?.value ?? null;
  mouse.dpi = box("ut99-dpi") ?? mouse.dpi;
  mouse.cm = box("ut99-cm360") ?? mouse.cm;
  mouse.ut4Sensitivity = box("ut99-ut4-sens") ?? mouse.ut4Sensitivity;
  mouse.ut4Fov = box("ut99-ut4-fov") ?? mouse.ut4Fov;
  mouse.fov = box("ut99-fov") ?? mouse.fov;
}

// Drop `source`'s After line (and its preview on the way) while its fields
// change, so it never describes values the boxes no longer show.
function staleAfter(source: Source): void {
  ++previewGen[source];
  mouse.after[source] = "";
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
// sent. The preview uses the same, so it refuses in the same words. A field
// of view goes only when the player typed one (an emptied box sends none):
// otherwise the game's own stays. `shown` is the basis of the boxes the
// change rests on that the player did not type in, sent with the change
// only.
function request(
  source: Source,
): { set: string; preview: string; args: Record<string, unknown>; shown: Ut99MouseBasis | null } | string {
  const ut99Fov = !mouse.fovTyped || mouse.fov.trim() === "" ? null : typedNumber(mouse.fov);
  if (mouse.fovTyped && mouse.fov.trim() !== "" && ut99Fov === null) return "Type your field of view.";
  // The distance box left as shown is the turn at the DPI it was read at.
  const shownTurn = source === "cm" && !mouse.cmTyped;
  const basis = mouse.status?.basis ?? null;
  const shown =
    basis && (shownTurn || !mouse.fovTyped) ? { values: basis.values, dpi: shownTurn ? basis.dpi : null } : null;
  if (source === "cm") {
    const dpi = typedDpi();
    const cm360 = typedNumber(mouse.cm);
    if (dpi === null) return "Type your mouse DPI as a whole number.";
    if (cm360 === null) return "Type the centimetres for a full turn.";
    return { set: "ut99_set_mouse", preview: "ut99_preview_mouse", args: { dpi, cm360, ut99Fov }, shown };
  }
  const sensitivity = typedNumber(mouse.ut4Sensitivity);
  const fov = typedNumber(mouse.ut4Fov) ?? (mouse.ut4Fov.trim() === "" ? 100 : null);
  if (sensitivity === null) return "Type your UT4 sensitivity.";
  if (fov === null) return "Type your UT4 field of view.";
  return {
    set: "ut99_mouse_from_ut4",
    preview: "ut99_preview_mouse_from_ut4",
    args: { sensitivity, fov, dpi: typedDpi(), ut99Fov },
    shown,
  };
}

// Run `fn` once typing in `key` has paused.
function afterTyping(key: "dpi" | "fov" | Source, fn: () => void): void {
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
      mouse.dpiTyped = true;
      // The distance box is worked out again at this DPI: Apply waits.
      mouse.refreshing = true;
      staleAfter("cm");
      staleAfter("ut4");
      drawMouseParts();
      // The DPI changes the Now line and both After lines.
      afterTyping("dpi", () => {
        // Fired: the read below is the one Apply waits for now.
        timers.dpi = undefined;
        void readNow();
        void preview("cm");
        void preview("ut4");
      });
    }
    if (t?.id === "ut99-cm360") {
      mouse.cm = t.value;
      mouse.cmTyped = true;
      staleAfter("cm");
      drawMouseParts();
      afterTyping("cm", () => void preview("cm"));
    }
    if (t?.id === "ut99-ut4-sens" || t?.id === "ut99-ut4-fov") {
      if (t.id === "ut99-ut4-sens") mouse.ut4Sensitivity = t.value;
      else mouse.ut4Fov = t.value;
      staleAfter("ut4");
      drawMouseParts();
      afterTyping("ut4", () => void preview("ut4"));
    }
    if (t?.id === "ut99-fov") {
      mouse.fov = t.value;
      mouse.fovTyped = true;
      staleAfter("cm");
      staleAfter("ut4");
      drawMouseParts();
      // The field of view changes both After lines.
      afterTyping("fov", () => {
        void preview("cm");
        void preview("ut4");
      });
    }
  });
  view?.addEventListener("click", (ev) => {
    const target = ev.target as HTMLElement | null;
    const btn = target?.closest<HTMLButtonElement>("#ut99-mouse [data-ut99-mouse]");
    if (btn && !btn.disabled) {
      const action = btn.dataset.ut99Mouse;
      if (action === "open-cm") openEditor("cm");
      else if (action === "open-ut4") openEditor("ut4");
      else if (action === "apply") void change(mouse.mode);
      return;
    }
    const ui = target?.closest<HTMLButtonElement>("#ut99-mouse [data-ut99-mouse-ui]")?.dataset.ut99MouseUi;
    if (ui === "cm" || ui === "ut4") selectMode(ui, false);
    else if (ui === "done") closeEditor();
  });
  view?.addEventListener("keydown", (ev) => {
    const t = ev.target as HTMLElement | null;
    if (!t?.closest(".ut99-sens-editor")) return;
    if (ev.key === "Escape") {
      ev.preventDefault();
      closeEditor();
      return;
    }
    // The segmented control is a tab list: arrows and Home/End move between
    // the two ways.
    if (t.getAttribute("role") !== "tab") return;
    const next: Source | null =
      ev.key === "ArrowLeft" || ev.key === "Home"
        ? "cm"
        : ev.key === "ArrowRight" || ev.key === "End"
          ? "ut4"
          : null;
    if (next === null) return;
    ev.preventDefault();
    selectMode(next, true);
  });
}

// Open the editor on `source`, read the game's values again (the player may
// have changed them in the game since they were shown) and move focus to
// its first empty field (else its first field).
function openEditor(source: Source): void {
  mouse.open = true;
  mouse.mode = source;
  mouse.opener = source;
  drawEditor();
  void readNow();
  const panel = document.getElementById(`ut99-sens-panel-${source}`);
  const inputs: HTMLInputElement[] = panel ? Array.from(panel.querySelectorAll<HTMLInputElement>("input")) : [];
  (inputs.find((i) => i.value.trim() === "") ?? inputs[0])?.focus();
}

// Show `source`'s fields; `focusTab` moves focus to its tab (arrow keys).
function selectMode(source: Source, focusTab: boolean): void {
  mouse.mode = source;
  drawEditor();
  if (focusTab) document.getElementById(`ut99-sens-tab-${source}`)?.focus();
}

// Fold the editor away (what was typed stays) and give focus back to the
// button that opened it.
function closeEditor(): void {
  mouse.open = false;
  drawEditor();
  document.querySelector<HTMLButtonElement>(`#ut99-mouse [data-ut99-mouse="open-${mouse.opener}"]`)?.focus();
}

// Show the summary's buttons or the editor, and the chosen way's fields,
// leaving the inputs alone.
function drawEditor(): void {
  const root = document.getElementById("ut99-mouse");
  if (!root) return;
  root.querySelector(".ut99-sens-actions")?.toggleAttribute("hidden", mouse.open);
  root.querySelector(".ut99-sens-editor")?.toggleAttribute("hidden", !mouse.open);
  (["cm", "ut4"] as const).forEach((s) => {
    const on = s === mouse.mode;
    const tab = document.getElementById(`ut99-sens-tab-${s}`);
    tab?.setAttribute("aria-selected", String(on));
    tab?.setAttribute("tabindex", on ? "0" : "-1");
    document.getElementById(`ut99-sens-panel-${s}`)?.toggleAttribute("hidden", !on);
  });
}

// The installed tree changed: the game's mouse values, the result of the
// last change and the After lines were about the old files. Reads and
// previews still on their way are dropped. What the player typed stays.
export function resetUt99Mouse(): void {
  ++mouseRead;
  staleAfter("cm");
  staleAfter("ut4");
  mouse.status = null;
  mouse.message = "";
  // The read that was on its way is dropped; Apply waits only for typing
  // in the DPI box, whose read comes later.
  mouse.refreshing = timers.dpi !== undefined;
  if (!mouse.cmTyped) {
    mouse.cm = "";
    setBox("ut99-cm360", "");
  }
  if (!mouse.fovTyped) {
    mouse.fov = "";
    setBox("ut99-fov", "");
  }
  drawMouseParts();
}

// Called when the tab refreshes: re-read the game's mouse values, and redo
// the After lines that are shown (the file may have changed).
export async function refreshUt99Mouse(): Promise<void> {
  (["cm", "ut4"] as const).filter((s) => mouse.after[s] !== "").forEach((s) => void preview(s));
  await readNow();
}

// Re-read the game's mouse values (cm/360 at the typed DPI) and redraw.
// Apply waits until the newest read is in.
async function readNow(): Promise<void> {
  const mine = ++mouseRead;
  mouse.refreshing = true;
  drawMouseParts();
  try {
    const s = await invoke<Ut99MouseStatus>("ut99_mouse", { dpi: typedDpi() });
    if (mine !== mouseRead) return;
    keep(s);
  } catch (err) {
    if (mine !== mouseRead) return;
    mouse.message = `<span class="warn">${escape(String(err))}</span>`;
  }
  // Typing in the DPI box since this read asked for another one.
  mouse.refreshing = timers.dpi !== undefined;
  drawMouseParts();
}

// Keep a status. Boxes the player has not typed in show the remembered DPI,
// the game's current turn at the DPI and its field of view; a new value
// there redoes the After lines it changes.
function keep(s: Ut99MouseStatus): void {
  mouse.status = s;
  if (!mouse.dpiTyped && mouse.dpi.trim() === "" && s.dpi !== null) {
    mouse.dpi = String(s.dpi);
    setBox("ut99-dpi", mouse.dpi);
  }
  const fov = s.now ? String(s.now.fov) : "";
  if (!mouse.fovTyped && fov !== mouse.fov) {
    mouse.fov = fov;
    setBox("ut99-fov", fov);
    staleAfter("cm");
    staleAfter("ut4");
    void preview("cm");
    void preview("ut4");
  }
  if (mouse.cmTyped) return;
  const cm = s.now?.cm360;
  const shown = cm != null ? cm.toFixed(2) : "";
  if (shown === mouse.cm) return;
  mouse.cm = shown;
  setBox("ut99-cm360", shown);
  staleAfter("cm");
  void preview("cm");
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

// "Up and down: 37.50 cm for a full turn (vertical mouse speed 0.8)." for
// MouseY's own speed; empty when it has none.
function lookHtml(look: Ut99MouseLook | null, approximate: boolean): string {
  if (!look) return "";
  const about = approximate ? "about " : "";
  const turn = look.cm360 !== null ? `${about}${look.cm360.toFixed(2)} cm for a full turn` : "a different turn";
  return `<div class="src">${escape(`Up and down: ${turn} (vertical mouse speed ${look.speed}).`)}</div>`;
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
    const about = a.approximate ? "about " : "";
    const cm =
      a.cm360 !== null && a.dpi !== null ? `${about}${a.cm360.toFixed(2)} cm for a full turn at ${a.dpi} DPI` : null;
    if (source === "cm") text = `After: ${cm ?? "the turn you typed"} ${values}.`;
    else
      text = cm
        ? `After: ${cm}, ${about}the same as in UT4 ${values}.`
        : `After: ${about}the same turn as in UT4 ${values}.`;
  }
  return `<div class="src">${escape(text)}</div>${a.unchanged ? "" : lookHtml(a.look, a.approximate)}`;
}

// Label/value pairs of the summary.
function statsHtml(rows: [string, string][]): string {
  return `<dl class="ut99-sens-stats">${rows
    .map(([k, v]) => `<div><dt>${escape(k)}</dt><dd>${escape(v)}</dd></div>`)
    .join("")}</dl>`;
}

// Up and down against left and right: the same unless MouseY has its own
// mouse speed.
function verticalText(look: Ut99MouseLook | null, approximate: boolean): string {
  if (!look) return "Same as horizontal";
  return look.cm360 !== null
    ? `${approximate ? "about " : ""}${look.cm360.toFixed(2)} cm / 360° (speed ${look.speed})`
    : `Speed ${look.speed}`;
}

// The summary of what the game has now, read from its User.ini: the turn
// in cm at the DPI when known ("about" and why when it is approximate), then
// its values. When the turn can't be worked out, why, and the mouse speed
// when it could be read.
function nowHtml(): string {
  const s = mouse.status;
  if (!s) return "";
  if (s.problem) return `${warn(s.problem)}${s.speed !== null ? statsHtml([["Mouse speed", String(s.speed)]]) : ""}`;
  const now = s.now;
  if (!now) return "";
  const approximate = now.inexact.length > 0;
  let turn: string;
  if (now.sensitivity === null) turn = `<div class="ut99-sens-turn"><span class="ut99-sens-none">No sensitivity set yet</span></div>`;
  else if (now.cm360 !== null && now.dpi !== null)
    turn = `<div class="ut99-sens-turn">${
      approximate ? `<span class="ut99-sens-unit">about</span>` : ""
    }<span class="ut99-sens-cm">${now.cm360.toFixed(
      2,
    )}</span><span class="ut99-sens-unit">cm / 360°</span><span class="ut99-sens-dpi">at ${now.dpi} DPI</span></div>`;
  else turn = `<div class="ut99-sens-turn src">Enter your DPI under Adjust sensitivity to see cm / 360°.</div>`;
  const why = now.inexact.map((w) => `<div class="src">${escape(w)}</div>`).join("");
  return `${turn}${why}${statsHtml([
    ["Sensitivity", now.sensitivity === null ? "Not set" : String(now.sensitivity)],
    ["Field of view", String(now.fov)],
    ["Mouse speed", String(now.speed)],
    ["Vertical", verticalText(now.look, approximate)],
  ])}`;
}

// The mouse sensitivity card, shown with the installed game. `disabled` is
// the tab's own busy state.
export function mouseHtml(disabled: boolean): string {
  mouse.tabBusy = disabled;
  const dis = mouse.busy || disabled ? " disabled" : "";
  const applyDis = mouse.busy || disabled || mouse.refreshing ? " disabled" : "";
  const hide = (hidden: boolean): string => (hidden ? " hidden" : "");
  const tab = (s: Source, label: string): string => {
    const on = mouse.mode === s;
    return `<button type="button" role="tab" id="ut99-sens-tab-${s}" aria-controls="ut99-sens-panel-${s}" aria-selected="${on}" tabindex="${
      on ? 0 : -1
    }" data-ut99-mouse-ui="${s}">${label}</button>`;
  };
  return `
    <div id="ut99-mouse" class="ut99-card ut99-sens">
      <h3>Mouse sensitivity</h3>
      <div id="ut99-mouse-now">${nowHtml()}</div>
      <div class="ut99-sens-actions"${hide(mouse.open)}>
        <button type="button" class="ut99-secondary" data-ut99-mouse="open-cm"${dis}>Adjust sensitivity</button>
        <button type="button" class="ut99-secondary" data-ut99-mouse="open-ut4"${dis}>Match my UT4 sensitivity</button>
      </div>
      <div class="ut99-sens-editor"${hide(!mouse.open)}>
        <div class="ut99-sens-seg" role="tablist" aria-label="Set the sensitivity from">
          ${tab("cm", "Distance / 360°")}${tab("ut4", "Match UT4")}
        </div>
        <div id="ut99-sens-panel-cm" role="tabpanel" aria-labelledby="ut99-sens-tab-cm"${hide(mouse.mode !== "cm")}>
          <div class="controls ut99-sens-fields">
            <label>Mouse DPI<input id="ut99-dpi" type="number" min="100" max="64000" step="50" value="${escape(
              mouse.dpi,
            )}"${dis} /></label>
            <label>cm / 360°<input id="ut99-cm360" type="number" min="1" max="300" step="0.1" value="${escape(
              mouse.cm,
            )}"${dis} /></label>
          </div>
          <div id="ut99-mouse-after-cm" class="ut99-sens-after">${mouse.after.cm}</div>
        </div>
        <div id="ut99-sens-panel-ut4" role="tabpanel" aria-labelledby="ut99-sens-tab-ut4"${hide(mouse.mode !== "ut4")}>
          <div class="controls ut99-sens-fields">
            <label>UT4 sensitivity<input id="ut99-ut4-sens" type="number" min="0.05" max="10" step="0.01" value="${escape(
              mouse.ut4Sensitivity,
            )}"${dis} /></label>
            <label>UT4 field of view<input id="ut99-ut4-fov" type="number" min="80" max="120" step="1" placeholder="100" value="${escape(
              mouse.ut4Fov,
            )}"${dis} /></label>
          </div>
          <div class="src ut99-sens-hint">Enter both as UT4's settings show them.</div>
          <div id="ut99-mouse-after-ut4" class="ut99-sens-after">${mouse.after.ut4}</div>
        </div>
        <div class="controls ut99-sens-fields">
          <label>Field of view<input id="ut99-fov" type="number" min="80" max="130" step="1" value="${escape(
            mouse.fov,
          )}"${dis} /></label>
        </div>
        <div class="src ut99-sens-note">Apply sets this field of view and the sensitivity for it together. Mouse speed also changes how far you turn; it is read from the game.</div>
        <div class="ut99-sens-buttons">
          <button type="button" data-ut99-mouse="apply"${applyDis}>Apply sensitivity</button>
          <button type="button" class="ut99-secondary" data-ut99-mouse-ui="done">Done</button>
        </div>
      </div>
      <div id="ut99-mouse-msg" aria-live="polite">${mouse.message}</div>
    </div>`;
}

// Redraw the card's text and the controls' disabled state, leaving the
// inputs (and what has focus) alone. The tabs and Done stay usable while a
// change runs; Apply also waits while a read is on its way.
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
    .querySelectorAll<HTMLInputElement | HTMLButtonElement>("#ut99-mouse input, #ut99-mouse [data-ut99-mouse]")
    .forEach((el) => (el.disabled = off || (el.dataset.ut99Mouse === "apply" && mouse.refreshing)));
}

// Send `source`'s button. A change that went through hides both After lines
// (and drops previews still on their way) until the player types again. A
// refused one reads the game's values again: it may have been refused
// because the game changed them since they were shown.
async function change(source: Source): Promise<void> {
  if (mouse.busy || mouse.refreshing) return;
  readBoxes();
  const req = request(source);
  if (typeof req === "string") {
    mouse.message = `<span class="warn">${escape(req)}</span>`;
    return drawMouseParts();
  }
  mouse.busy = true;
  mouse.message = "";
  drawMouseParts();
  ++mouseRead;
  let refused = false;
  try {
    const c = await invoke<Ut99MouseChange>(req.set, { ...req.args, shown: req.shown });
    keep(c.status);
    mouse.message = `<span class="ok">${escape(c.message)}</span>`;
    clearTimeout(timers.dpi);
    timers.dpi = undefined;
    clearTimeout(timers.fov);
    (["cm", "ut4"] as const).forEach((s) => {
      ++previewGen[s];
      clearTimeout(timers[s]);
      mouse.after[s] = "";
    });
  } catch (err) {
    refused = true;
    mouse.message = `<span class="warn">${escape(String(err))}</span>`;
  } finally {
    mouse.busy = false;
  }
  drawMouseParts();
  if (refused) void readNow();
}
