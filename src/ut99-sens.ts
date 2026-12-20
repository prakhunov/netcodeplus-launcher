// ---- UT99 tab: mouse sensitivity card ---------------------------------------
//
// Sets the installed game's mouse sensitivity from the centimetres a full
// turn should take at the player's DPI, from their UT4 sensitivity, or from
// the game's own sensitivity typed as it is, at the field of view and the
// two mouse speeds in the editor. The backend (src-tauri ut99::mouse) reads
// the game's User.ini on every call; this file only keeps what the player
// typed. The field of view and the two mouse speed boxes (left/right and
// up/down, each on its own) show the file's values until the player types
// in them; Apply sends each only when the player typed it, and the backend
// then writes it together with the sensitivity. A change that rests on a box
// the player did not type in (the field of view, a mouse speed, the game's
// sensitivity as shown, or the distance shown at a DPI) sends the basis that
// box was filled from; the backend refuses it when User.ini changed since
// (in the game, by a settings import or by a restore of PG's User.ini), and
// the boxes are read again. Opening the editor reads the file again, and
// Apply waits while a read is on its way, so it never sends a box that is
// about to change. The card shows a short summary of what the game has now;
// "Adjust sensitivity", "Match my UT4 sensitivity" and "Set the game's
// sensitivity" open the editor below it, one way (and its fields) at a time;
// the field of view and mouse speed boxes are shared by all three. While
// they type, an "After" line shows what Apply would write, asked from the
// same backend code (a preview that writes nothing). When up and down turn
// at another rate than left and right, their distance is shown too. When a
// setting the turn formula does not model is on (mouse smoothing,
// acceleration), every distance says "about" and the summary says why.

import { invoke } from "./ut99-log";
import "./ut99-sens.css";

// Mirrors src-tauri ut99::mouse::Ut99MouseLook: up and down, when MouseY's
// mouse speed differs from MouseX's (negative speed: inverted).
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
  look_speed: number | null;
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

// Mirrors src-tauri ut99::mouse::Ut99MouseShared: the shared boxes the
// player typed in; null keeps the file's value.
interface Ut99MouseShared {
  fov: number | null;
  turnSpeed: number | null;
  lookSpeed: number | null;
}

// The three ways to set the sensitivity: from cm at a DPI, from UT4, or the
// game's own value.
type Source = "cm" | "ut4" | "game";
const SOURCES: Source[] = ["cm", "ut4", "game"];

const mouse = {
  status: null as Ut99MouseStatus | null,
  // What the player typed, kept across redraws of the tab.
  dpi: "",
  cm: "",
  ut4Sensitivity: "",
  ut4Fov: "",
  // The game's sensitivity, as its box shows it.
  gameSens: "",
  // The game's field of view and mouse speeds, as the shared boxes show
  // them.
  fov: "",
  turnSpeed: "",
  lookSpeed: "",
  // The player has typed in that box. Until then the boxes show what the
  // game has now (remembered DPI, current turn at that DPI, the game's
  // sensitivity, field of view and mouse speeds); after it, nothing but the
  // player changes them.
  dpiTyped: false,
  cmTyped: false,
  gameSensTyped: false,
  fovTyped: false,
  turnSpeedTyped: false,
  lookSpeedTyped: false,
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
  after: { cm: "", ut4: "", game: "" } as Record<Source, string>,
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
const previewGen: Record<Source, number> = { cm: 0, ut4: 0, game: 0 };
// Typing waits this long before asking the backend.
const TYPING_MS = 250;
const timers: Record<"dpi" | "shared" | Source, number | undefined> = {
  dpi: undefined,
  shared: undefined,
  cm: undefined,
  ut4: undefined,
  game: undefined,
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
  mouse.gameSens = box("ut99-game-sens") ?? mouse.gameSens;
  mouse.fov = box("ut99-fov") ?? mouse.fov;
  mouse.turnSpeed = box("ut99-speed-x") ?? mouse.turnSpeed;
  mouse.lookSpeed = box("ut99-speed-y") ?? mouse.lookSpeed;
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

// A shared box's value to send: null when the player did not type in it or
// emptied it (the game's own stays), else the number, or `bad` when it is
// not one.
function sharedValue(typed: boolean, text: string): number | null | "bad" {
  if (!typed || text.trim() === "") return null;
  return typedNumber(text) ?? "bad";
}

// The command and arguments a source's button sends, or why it can't be
// sent. The preview uses the same, so it refuses in the same words. The
// field of view and each mouse speed go only when the player typed them:
// otherwise the game's own stay. `shown` is the basis of the boxes the
// change rests on that the player did not type in, sent with the change
// only.
function request(
  source: Source,
): { set: string; preview: string; args: Record<string, unknown>; shown: Ut99MouseBasis | null } | string {
  const fov = sharedValue(mouse.fovTyped, mouse.fov);
  const turnSpeed = sharedValue(mouse.turnSpeedTyped, mouse.turnSpeed);
  const lookSpeed = sharedValue(mouse.lookSpeedTyped, mouse.lookSpeed);
  if (fov === "bad") return "Type your field of view.";
  if (turnSpeed === "bad") return "Type your mouse speed left/right.";
  if (lookSpeed === "bad") return "Type your mouse speed up/down.";
  const shared: Ut99MouseShared = { fov, turnSpeed, lookSpeed };
  // The distance box left as shown is the turn at the DPI it was read at;
  // the game's sensitivity box left as shown is the file's value.
  const shownTurn = source === "cm" && !mouse.cmTyped;
  const shownSens = source === "game" && !mouse.gameSensTyped;
  const restsOnFile =
    shownTurn || shownSens || !mouse.fovTyped || !mouse.turnSpeedTyped || !mouse.lookSpeedTyped;
  const basis = mouse.status?.basis ?? null;
  const shown = basis && restsOnFile ? { values: basis.values, dpi: shownTurn ? basis.dpi : null } : null;
  if (source === "cm") {
    const dpi = typedDpi();
    const cm360 = typedNumber(mouse.cm);
    if (dpi === null) return "Type your mouse DPI as a whole number.";
    if (cm360 === null) return "Type the centimetres for a full turn.";
    return { set: "ut99_set_mouse", preview: "ut99_preview_mouse", args: { dpi, cm360, shared }, shown };
  }
  if (source === "game") {
    const sensitivity = typedNumber(mouse.gameSens);
    if (sensitivity === null) return "Type the game's sensitivity.";
    return {
      set: "ut99_set_game_sensitivity",
      preview: "ut99_preview_game_sensitivity",
      args: { sensitivity, dpi: typedDpi(), shared },
      shown,
    };
  }
  const sensitivity = typedNumber(mouse.ut4Sensitivity);
  const ut4Fov = typedNumber(mouse.ut4Fov) ?? (mouse.ut4Fov.trim() === "" ? 100 : null);
  if (sensitivity === null) return "Type your UT4 sensitivity.";
  if (ut4Fov === null) return "Type your UT4 field of view.";
  return {
    set: "ut99_mouse_from_ut4",
    preview: "ut99_preview_mouse_from_ut4",
    args: { sensitivity, fov: ut4Fov, dpi: typedDpi(), shared },
    shown,
  };
}

// Run `fn` once typing in `key` has paused.
function afterTyping(key: "dpi" | "shared" | Source, fn: () => void): void {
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
      SOURCES.forEach(staleAfter);
      drawMouseParts();
      // The DPI changes the Now line and every After line.
      afterTyping("dpi", () => {
        // Fired: the read below is the one Apply waits for now.
        timers.dpi = undefined;
        void readNow();
        SOURCES.forEach((s) => void preview(s));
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
    if (t?.id === "ut99-game-sens") {
      mouse.gameSens = t.value;
      mouse.gameSensTyped = true;
      staleAfter("game");
      drawMouseParts();
      afterTyping("game", () => void preview("game"));
    }
    if (t?.id === "ut99-fov" || t?.id === "ut99-speed-x" || t?.id === "ut99-speed-y") {
      if (t.id === "ut99-fov") {
        mouse.fov = t.value;
        mouse.fovTyped = true;
      } else if (t.id === "ut99-speed-x") {
        mouse.turnSpeed = t.value;
        mouse.turnSpeedTyped = true;
      } else {
        mouse.lookSpeed = t.value;
        mouse.lookSpeedTyped = true;
      }
      SOURCES.forEach(staleAfter);
      drawMouseParts();
      // The shared boxes change every After line.
      afterTyping("shared", () => SOURCES.forEach((s) => void preview(s)));
    }
  });
  view?.addEventListener("click", (ev) => {
    const target = ev.target as HTMLElement | null;
    const btn = target?.closest<HTMLButtonElement>("#ut99-mouse [data-ut99-mouse]");
    if (btn && !btn.disabled) {
      const action = btn.dataset.ut99Mouse;
      if (action === "open-cm") openEditor("cm");
      else if (action === "open-ut4") openEditor("ut4");
      else if (action === "open-game") openEditor("game");
      else if (action === "apply") void change(mouse.mode);
      return;
    }
    const ui = target?.closest<HTMLButtonElement>("#ut99-mouse [data-ut99-mouse-ui]")?.dataset.ut99MouseUi;
    if (ui === "cm" || ui === "ut4" || ui === "game") selectMode(ui, false);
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
    // the ways.
    if (t.getAttribute("role") !== "tab") return;
    const at = SOURCES.indexOf(mouse.mode);
    const next: Source | null =
      ev.key === "Home"
        ? SOURCES[0]
        : ev.key === "End"
          ? SOURCES[SOURCES.length - 1]
          : ev.key === "ArrowLeft"
            ? SOURCES[(at + SOURCES.length - 1) % SOURCES.length]
            : ev.key === "ArrowRight"
              ? SOURCES[(at + 1) % SOURCES.length]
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
  SOURCES.forEach((s) => {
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
  SOURCES.forEach(staleAfter);
  mouse.status = null;
  mouse.message = "";
  // The read that was on its way is dropped; Apply waits only for typing
  // in the DPI box, whose read comes later.
  mouse.refreshing = timers.dpi !== undefined;
  const clear = (typed: boolean, id: string, set: (v: string) => void): void => {
    if (typed) return;
    set("");
    setBox(id, "");
  };
  clear(mouse.cmTyped, "ut99-cm360", (v) => (mouse.cm = v));
  clear(mouse.gameSensTyped, "ut99-game-sens", (v) => (mouse.gameSens = v));
  clear(mouse.fovTyped, "ut99-fov", (v) => (mouse.fov = v));
  clear(mouse.turnSpeedTyped, "ut99-speed-x", (v) => (mouse.turnSpeed = v));
  clear(mouse.lookSpeedTyped, "ut99-speed-y", (v) => (mouse.lookSpeed = v));
  drawMouseParts();
}

// Called when the tab refreshes: re-read the game's mouse values, and redo
// the After lines that are shown (the file may have changed).
export async function refreshUt99Mouse(): Promise<void> {
  SOURCES.filter((s) => mouse.after[s] !== "").forEach((s) => void preview(s));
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
// the game's current turn at the DPI, its sensitivity, field of view and
// mouse speeds; a new value there redoes the After lines it changes.
function keep(s: Ut99MouseStatus): void {
  mouse.status = s;
  if (!mouse.dpiTyped && mouse.dpi.trim() === "" && s.dpi !== null) {
    mouse.dpi = String(s.dpi);
    setBox("ut99-dpi", mouse.dpi);
  }
  const now = s.now;
  // A shared box the player did not type in takes the file's value.
  const sharedBoxes: [boolean, string, string, (v: string) => void, string][] = [
    [mouse.fovTyped, mouse.fov, now ? String(now.fov) : "", (v) => (mouse.fov = v), "ut99-fov"],
    [mouse.turnSpeedTyped, mouse.turnSpeed, now ? String(now.speed) : "", (v) => (mouse.turnSpeed = v), "ut99-speed-x"],
    [
      mouse.lookSpeedTyped,
      mouse.lookSpeed,
      now?.look_speed != null ? String(now.look_speed) : "",
      (v) => (mouse.lookSpeed = v),
      "ut99-speed-y",
    ],
  ];
  const sharedChanged = sharedBoxes.filter(([typed, kept, file]) => !typed && file !== kept);
  sharedChanged.forEach(([, , file, set, id]) => {
    set(file);
    setBox(id, file);
  });
  if (sharedChanged.length > 0) {
    SOURCES.forEach(staleAfter);
    SOURCES.forEach((s) => void preview(s));
  }
  if (!mouse.gameSensTyped) {
    const sens = now?.sensitivity != null ? String(now.sensitivity) : "";
    if (sens !== mouse.gameSens) {
      mouse.gameSens = sens;
      setBox("ut99-game-sens", sens);
      staleAfter("game");
      void preview("game");
    }
  }
  if (mouse.cmTyped) return;
  const cm = now?.cm360;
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
  const req = request(source);
  const field = source === "cm" ? mouse.cm : source === "ut4" ? mouse.ut4Sensitivity : mouse.gameSens;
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

// "Up and down: 37.50 cm for a full turn (mouse speed up/down 0.8)." for
// MouseY's own speed, ", inverted" when it is negative; empty when it has
// none.
function lookHtml(look: Ut99MouseLook | null, approximate: boolean): string {
  if (!look) return "";
  const about = approximate ? "about " : "";
  const turn = look.cm360 !== null ? `${about}${look.cm360.toFixed(2)} cm for a full turn` : "a different turn";
  const inverted = look.speed < 0 ? ", inverted" : "";
  return `<div class="src">${escape(`Up and down: ${turn} (mouse speed up/down ${look.speed}${inverted}).`)}</div>`;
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
        : source === "game"
          ? "After: no change. The game already has these values."
          : "After: no change. Your sensitivity already gives this turn.";
  else {
    const set = `sensitivity ${a.sensitivity}, mouse speed ${a.speed}, field of view ${a.fov}`;
    const values = `(${set})`;
    const about = a.approximate ? "about " : "";
    const cm =
      a.cm360 !== null && a.dpi !== null ? `${about}${a.cm360.toFixed(2)} cm for a full turn at ${a.dpi} DPI` : null;
    if (source === "cm") text = `After: ${cm ?? "the turn you typed"} ${values}.`;
    else if (source === "game")
      text = cm
        ? `After: ${cm} ${values}.`
        : `After: ${set}. Enter your DPI under Distance / 360° to see the turn.`;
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
// mouse speed; "inverted" when its speed is negative.
function upDownText(now: Ut99MouseNow, approximate: boolean): string {
  const look = now.look;
  const inverted = (now.look_speed ?? 0) < 0;
  if (!look) return inverted ? "Same as left/right, inverted" : "Same as left/right";
  const speed = `speed ${look.speed}${inverted ? ", inverted" : ""}`;
  return look.cm360 !== null
    ? `${approximate ? "about " : ""}${look.cm360.toFixed(2)} cm / 360° (${speed})`
    : `${speed.charAt(0).toUpperCase()}${speed.slice(1)}`;
}

// The summary of what the game has now, read from its User.ini: the turn
// in cm at the DPI when known ("about" and why when it is approximate), then
// its values. When the turn can't be worked out, why, and the mouse speed
// when it could be read.
function nowHtml(): string {
  const s = mouse.status;
  if (!s) return "";
  if (s.problem)
    return `${warn(s.problem)}${s.speed !== null ? statsHtml([["Mouse speed left/right", String(s.speed)]]) : ""}`;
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
    ["Mouse speed left/right", String(now.speed)],
    ["Up/down", upDownText(now, approximate)],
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
  const box = (label: string, id: string, attrs: string, value: string): string =>
    `<label>${label}<input id="${id}" type="number" ${attrs} value="${escape(value)}"${dis} /></label>`;
  return `
    <div id="ut99-mouse" class="ut99-card ut99-sens">
      <h3>Mouse sensitivity</h3>
      <div id="ut99-mouse-now">${nowHtml()}</div>
      <div class="ut99-sens-actions"${hide(mouse.open)}>
        <button type="button" class="ut99-secondary" data-ut99-mouse="open-cm"${dis}>Adjust sensitivity</button>
        <button type="button" class="ut99-secondary" data-ut99-mouse="open-ut4"${dis}>Match my UT4 sensitivity</button>
        <button type="button" class="ut99-secondary" data-ut99-mouse="open-game"${dis}>Set the game's sensitivity</button>
      </div>
      <div class="ut99-sens-editor"${hide(!mouse.open)}>
        <div class="ut99-sens-seg" role="tablist" aria-label="Set the sensitivity from">
          ${tab("cm", "Distance / 360°")}${tab("ut4", "Match UT4")}${tab("game", "Game sensitivity")}
        </div>
        <div id="ut99-sens-panel-cm" role="tabpanel" aria-labelledby="ut99-sens-tab-cm"${hide(mouse.mode !== "cm")}>
          <div class="controls ut99-sens-fields">
            ${box("Mouse DPI", "ut99-dpi", `min="100" max="64000" step="50"`, mouse.dpi)}
            ${box("cm / 360°", "ut99-cm360", `min="1" max="300" step="0.1"`, mouse.cm)}
          </div>
          <div id="ut99-mouse-after-cm" class="ut99-sens-after">${mouse.after.cm}</div>
        </div>
        <div id="ut99-sens-panel-ut4" role="tabpanel" aria-labelledby="ut99-sens-tab-ut4"${hide(mouse.mode !== "ut4")}>
          <div class="controls ut99-sens-fields">
            ${box("UT4 sensitivity", "ut99-ut4-sens", `min="0.05" max="10" step="0.01"`, mouse.ut4Sensitivity)}
            ${box("UT4 field of view", "ut99-ut4-fov", `min="80" max="120" step="1" placeholder="100"`, mouse.ut4Fov)}
          </div>
          <div class="src ut99-sens-hint">Enter both as UT4's settings show them.</div>
          <div id="ut99-mouse-after-ut4" class="ut99-sens-after">${mouse.after.ut4}</div>
        </div>
        <div id="ut99-sens-panel-game" role="tabpanel" aria-labelledby="ut99-sens-tab-game"${hide(mouse.mode !== "game")}>
          <div class="controls ut99-sens-fields">
            ${box("Game sensitivity", "ut99-game-sens", `min="0.000001" max="10000" step="0.01"`, mouse.gameSens)}
          </div>
          <div class="src ut99-sens-hint">The sensitivity number the game itself uses. The turn is shown at the DPI under Distance / 360°.</div>
          <div id="ut99-mouse-after-game" class="ut99-sens-after">${mouse.after.game}</div>
        </div>
        <div class="controls ut99-sens-fields">
          ${box("Mouse speed left/right", "ut99-speed-x", `min="0.001" max="1000" step="0.1"`, mouse.turnSpeed)}
          ${box("Mouse speed up/down", "ut99-speed-y", `min="-1000" max="1000" step="0.1"`, mouse.lookSpeed)}
          ${box("Field of view", "ut99-fov", `min="80" max="130" step="1"`, mouse.fov)}
        </div>
        <div class="src ut99-sens-note">Apply sets the sensitivity together with this field of view and these mouse speeds. Boxes you leave as they are keep the game's values. A negative up/down speed turns up and down the other way.</div>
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
    ["ut99-mouse-after-game", mouse.after.game],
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

// Send `source`'s button. A change that went through hides every After line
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
    clearTimeout(timers.shared);
    SOURCES.forEach((s) => {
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
