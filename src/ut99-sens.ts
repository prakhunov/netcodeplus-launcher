// ---- UT99 tab: mouse sensitivity card ---------------------------------------
//
// Sets the installed game's mouse sensitivity, at the field of view and the
// two mouse speeds in the editor, in one of two ways. "Distance / 360°" has
// a distance box (centimetres for a full turn at the player's DPI) and a
// Game sensitivity box. The distance (typed, or as shown) is what is kept:
// the Game sensitivity box shows the sensitivity that gives it at the DPI,
// field of view and left/right speed, so a new field of view or speed alone
// keeps the turn and changes the sensitivity. Only once the player types in
// the Game sensitivity box (and until they type a distance again, or an
// Apply goes through) is that value kept and sent, and the distance box
// shows the turn it gives. Both filled-in values come from the backend's
// preview. "Match UT4" works the sensitivity out from the player's UT4
// sensitivity. The backend (src-tauri ut99::mouse) reads the game's
// User.ini on every call; this file only keeps what the player typed and
// does no turn maths of its own. The field of view and the two mouse speed
// boxes (left/right and up/down, each on its own) show the file's values
// until the player types in them; Apply sends each only when the player
// typed it since the last Apply that went through, and the backend then
// writes it together with the sensitivity; the rest it reads from the file
// at that moment. A change that rests on a box
// the player did not type in (a shared box, the game's sensitivity as shown,
// or the box filled in from the other one) sends the basis that box was
// filled from; the backend refuses it when User.ini changed since (in the
// game, by a settings import or by a restore of PG's User.ini), and the
// boxes are read again. Opening the editor reads the file again, and Apply
// waits while a read is on its way, so it never sends a box that is about to
// change. The card shows a short summary of what the game has now; "Adjust
// sensitivity" and "Match my UT4 sensitivity" open the editor below it, one
// way (and its fields) at a time; the field of view and mouse speed boxes
// are shared by both. While they type, an "After" line shows what Apply
// would write, asked from the same backend code (a preview that writes
// nothing). When up and down turn at another rate than left and right,
// their distance is shown too. When a setting the turn formula does not
// model is on (mouse smoothing, acceleration), every distance says "about"
// and the summary says why.

import { invoke } from "./ut99-log";
import { flashResult, resultHtml, showResult, startUt99Action } from "./ut99-result";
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

// The editor's two ways: the distance (or the game's sensitivity), or UT4.
type Way = "cm" | "ut4";
// What Apply sends: a distance, a UT4 sensitivity, or the game's own
// sensitivity.
type Command = "cm" | "ut4" | "game";
const COMMANDS: Record<Command, { set: string; preview: string }> = {
  cm: { set: "ut99_set_mouse", preview: "ut99_preview_mouse" },
  ut4: { set: "ut99_mouse_from_ut4", preview: "ut99_preview_mouse_from_ut4" },
  game: { set: "ut99_set_game_sensitivity", preview: "ut99_preview_game_sensitivity" },
};

const mouse = {
  status: null as Ut99MouseStatus | null,
  // What the boxes hold, kept across redraws of the tab.
  dpi: "",
  cm: "",
  // The turn the distance box shows when the player did not type in it, at
  // full precision, to notice a new one the rounded box hides. Apply then
  // sends no distance: the backend keeps the turn the file gives.
  cmExact: null as number | null,
  gameSens: "",
  ut4Sensitivity: "",
  ut4Fov: "",
  // The game's field of view and mouse speeds, as the shared boxes show
  // them.
  fov: "",
  turnSpeed: "",
  lookSpeed: "",
  // Which of the distance and Game sensitivity boxes the player typed in
  // last. Unless it is the Game sensitivity box, the distance (typed, or the
  // game's turn as shown) is sent and the Game sensitivity box is filled in
  // from it; otherwise the sensitivity is sent and the distance filled in.
  // Until either is typed, both show the game's values until a preview
  // fills the Game sensitivity box.
  last: null as "cm" | "sens" | null,
  // The player has typed in that box since the last Apply that went
  // through. Until then the boxes show what the game has now (remembered
  // DPI, field of view and mouse speeds); after it, nothing but the player
  // changes them. An Apply that went through retires them, so a value
  // already written is never sent again over a newer one in the file.
  dpiTyped: false,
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
  // Why the game's mouse values couldn't be read; "" when the last read
  // worked.
  readError: "",
  // The "After" line of each way (already escaped HTML); empty = none.
  after: { cm: "", ut4: "" } as Record<Way, string>,
  // The editor is open, showing `mode`'s fields; `opener` is the summary
  // button that opened it, which gets focus back on Done.
  open: false,
  mode: "cm" as Way,
  opener: "cm" as Way,
};

let mouseWired = false;
// Count reads and previews, so one overtaken by a newer one (or by a
// change) drops its answer.
let mouseRead = 0;
const previewGen: Record<Way, number> = { cm: 0, ut4: 0 };
// Typing waits this long before asking the backend.
const TYPING_MS = 250;
const timers: Record<"dpi" | "shared" | Way, number | undefined> = {
  dpi: undefined,
  shared: undefined,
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
  mouse.gameSens = box("ut99-game-sens") ?? mouse.gameSens;
  mouse.ut4Sensitivity = box("ut99-ut4-sens") ?? mouse.ut4Sensitivity;
  mouse.ut4Fov = box("ut99-ut4-fov") ?? mouse.ut4Fov;
  mouse.fov = box("ut99-fov") ?? mouse.fov;
  mouse.turnSpeed = box("ut99-speed-x") ?? mouse.turnSpeed;
  mouse.lookSpeed = box("ut99-speed-y") ?? mouse.lookSpeed;
}

// Drop `way`'s After line (and its preview on the way) while its fields
// change, so it never describes values the boxes no longer show.
function staleAfter(way: Way): void {
  ++previewGen[way];
  mouse.after[way] = "";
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

// What `way`'s Apply sends, or why it can't be sent. The preview uses the
// same, so it refuses in the same words. The field of view and each mouse
// speed go only when the player typed them: otherwise the game's own stay.
// The distance way sends the distance (typed, or as shown) unless the Game
// sensitivity box was typed in last; then it sends that sensitivity.
// `shown` is the basis of the boxes the change rests on that the player did
// not type in, sent with the change only; with the distance as shown it
// carries the DPI that distance was worked out at.
function request(way: Way): { command: Command; args: Record<string, unknown>; shown: Ut99MouseBasis | null } | string {
  const fov = sharedValue(mouse.fovTyped, mouse.fov);
  const turnSpeed = sharedValue(mouse.turnSpeedTyped, mouse.turnSpeed);
  const lookSpeed = sharedValue(mouse.lookSpeedTyped, mouse.lookSpeed);
  if (fov === "bad") return "Type your field of view.";
  if (turnSpeed === "bad") return "Type your mouse speed left/right.";
  if (lookSpeed === "bad") return "Type your mouse speed up/down.";
  const shared: Ut99MouseShared = { fov, turnSpeed, lookSpeed };
  // A box the player did not type in shows the file's value, or one filled
  // in from it: the change rests on the basis. On the distance way that is
  // also the box not sent (filled in from the other one), when it shows a
  // value.
  const sendsSens = mouse.last === "sens";
  const other = sendsSens ? mouse.cm : mouse.gameSens;
  const rests =
    !mouse.fovTyped ||
    !mouse.turnSpeedTyped ||
    !mouse.lookSpeedTyped ||
    (way === "cm" && (mouse.last === null || other.trim() !== ""));
  // The distance box left as shown is the turn at the DPI it was read at.
  const shownTurn = way === "cm" && mouse.last === null;
  const basis = mouse.status?.basis ?? null;
  const shown = basis && rests ? { values: basis.values, dpi: shownTurn ? basis.dpi : null } : null;
  if (way === "ut4") {
    const sensitivity = typedNumber(mouse.ut4Sensitivity);
    const ut4Fov = typedNumber(mouse.ut4Fov) ?? (mouse.ut4Fov.trim() === "" ? 100 : null);
    if (sensitivity === null) return "Type your UT4 sensitivity.";
    if (ut4Fov === null) return "Type your UT4 field of view.";
    return { command: "ut4", args: { sensitivity, fov: ut4Fov, dpi: typedDpi(), shared }, shown };
  }
  if (sendsSens) {
    const sensitivity = typedNumber(mouse.gameSens);
    if (sensitivity === null) return "Type the game's sensitivity.";
    return { command: "game", args: { sensitivity, dpi: typedDpi(), shared }, shown };
  }
  const dpi = typedDpi();
  // An untouched distance box sends no distance: the backend keeps the turn
  // the file gives when it reads it, exactly, outside the typed limits too.
  const typedCm = mouse.last === "cm";
  const cm360 = typedCm ? typedNumber(mouse.cm) : null;
  if (dpi === null) return "Type your mouse DPI as a whole number.";
  if (typedCm ? cm360 === null : mouse.cm.trim() === "") return "Type the centimetres for a full turn.";
  return { command: "cm", args: { dpi, cm360, shared }, shown };
}

// Run `fn` once typing in `key` has paused.
function afterTyping(key: "dpi" | "shared" | Way, fn: () => void): void {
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
      // The boxes not typed in are worked out again at this DPI: Apply
      // waits.
      mouse.refreshing = true;
      staleAfter("cm");
      staleAfter("ut4");
      drawMouseParts();
      // The DPI changes the Now line, the box not typed last and both
      // After lines.
      afterTyping("dpi", () => {
        // Fired: the read below is the one Apply waits for now.
        timers.dpi = undefined;
        void readNow();
        void preview("cm");
        void preview("ut4");
      });
    }
    if (t?.id === "ut99-cm360" || t?.id === "ut99-game-sens") {
      if (t.id === "ut99-cm360") {
        mouse.cm = t.value;
        mouse.last = "cm";
      } else {
        mouse.gameSens = t.value;
        mouse.last = "sens";
      }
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
      staleAfter("cm");
      staleAfter("ut4");
      drawMouseParts();
      // The shared boxes change the box not typed last and both After
      // lines.
      afterTyping("shared", () => {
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
    const next: Way | null =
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

// Open the editor on `way`, read the game's values again (the player may
// have changed them in the game since they were shown) and move focus to
// its first empty field (else its first field).
function openEditor(way: Way): void {
  mouse.open = true;
  mouse.mode = way;
  mouse.opener = way;
  drawEditor();
  void readNow();
  const panel = document.getElementById(`ut99-sens-panel-${way}`);
  const inputs: HTMLInputElement[] = panel ? Array.from(panel.querySelectorAll<HTMLInputElement>("input")) : [];
  (inputs.find((i) => i.value.trim() === "") ?? inputs[0])?.focus();
}

// Show `way`'s fields; `focusTab` moves focus to its tab (arrow keys).
function selectMode(way: Way, focusTab: boolean): void {
  mouse.mode = way;
  drawEditor();
  if (focusTab) document.getElementById(`ut99-sens-tab-${way}`)?.focus();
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
  (["cm", "ut4"] as const).forEach((w) => {
    const on = w === mouse.mode;
    const tab = document.getElementById(`ut99-sens-tab-${w}`);
    tab?.setAttribute("aria-selected", String(on));
    tab?.setAttribute("tabindex", on ? "0" : "-1");
    document.getElementById(`ut99-sens-panel-${w}`)?.toggleAttribute("hidden", !on);
  });
}

// The installed tree changed: the game's mouse values, the result of the
// last change and the After lines were about the old files. Reads and
// previews still on their way are dropped. What the player typed stays;
// the boxes filled in from the file or from another box are emptied.
export function resetUt99Mouse(): void {
  ++mouseRead;
  staleAfter("cm");
  staleAfter("ut4");
  mouse.status = null;
  mouse.readError = "";
  // The read that was on its way is dropped; Apply waits only for typing
  // in the DPI box, whose read comes later.
  mouse.refreshing = timers.dpi !== undefined;
  const clear = (filled: boolean, id: string, set: (v: string) => void): void => {
    if (!filled) return;
    set("");
    setBox(id, "");
  };
  clear(mouse.last !== "cm", "ut99-cm360", (v) => (mouse.cm = v));
  if (mouse.last !== "cm") mouse.cmExact = null;
  clear(mouse.last !== "sens", "ut99-game-sens", (v) => (mouse.gameSens = v));
  clear(!mouse.fovTyped, "ut99-fov", (v) => (mouse.fov = v));
  clear(!mouse.turnSpeedTyped, "ut99-speed-x", (v) => (mouse.turnSpeed = v));
  clear(!mouse.lookSpeedTyped, "ut99-speed-y", (v) => (mouse.lookSpeed = v));
  drawMouseParts();
}

// Called when the tab refreshes: re-read the game's mouse values, and redo
// the After lines that are shown (the file may have changed).
export async function refreshUt99Mouse(): Promise<void> {
  (["cm", "ut4"] as const).filter((w) => mouse.after[w] !== "").forEach((w) => void preview(w));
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
    mouse.readError = "";
  } catch (err) {
    if (mine !== mouseRead) return;
    mouse.readError = warn(String(err));
  }
  // Typing in the DPI box since this read asked for another one.
  mouse.refreshing = timers.dpi !== undefined;
  drawMouseParts();
}

// Keep a status. Boxes the player has not typed in show the remembered DPI,
// the game's field of view and mouse speeds, and (until the distance or
// Game sensitivity box is typed in) its sensitivity and the turn at the
// DPI; a new value there redoes the After lines and filled-in boxes it
// changes.
function keep(s: Ut99MouseStatus): void {
  mouse.status = s;
  if (!mouse.dpiTyped && mouse.dpi.trim() === "" && s.dpi !== null) {
    mouse.dpi = String(s.dpi);
    setBox("ut99-dpi", mouse.dpi);
  }
  const now = s.now;
  // Until the distance or Game sensitivity box is typed in, the distance
  // sent is the game's own turn, exact.
  const exact = now?.cm360 ?? null;
  const exactChanged = mouse.last === null && exact !== mouse.cmExact;
  if (mouse.last === null) mouse.cmExact = exact;
  // A box the player did not type in takes the file's value.
  const fileBoxes: [boolean, string, string, (v: string) => void, string][] = [
    [mouse.fovTyped, mouse.fov, now ? String(now.fov) : "", (v) => (mouse.fov = v), "ut99-fov"],
    [mouse.turnSpeedTyped, mouse.turnSpeed, now ? String(now.speed) : "", (v) => (mouse.turnSpeed = v), "ut99-speed-x"],
    [
      mouse.lookSpeedTyped,
      mouse.lookSpeed,
      now?.look_speed != null ? String(now.look_speed) : "",
      (v) => (mouse.lookSpeed = v),
      "ut99-speed-y",
    ],
    [
      mouse.last !== null,
      mouse.gameSens,
      now?.sensitivity != null ? String(now.sensitivity) : "",
      (v) => (mouse.gameSens = v),
      "ut99-game-sens",
    ],
    [
      mouse.last !== null,
      mouse.cm,
      exact !== null ? exact.toFixed(2) : "",
      (v) => (mouse.cm = v),
      "ut99-cm360",
    ],
  ];
  const changed = fileBoxes.filter(([typed, kept, file]) => !typed && file !== kept);
  changed.forEach(([, , file, set, id]) => {
    set(file);
    setBox(id, file);
  });
  if (changed.length === 0 && !exactChanged) return;
  staleAfter("cm");
  staleAfter("ut4");
  void preview("cm");
  void preview("ut4");
}

// Ask what `way`'s Apply would write now and show it as its After line; on
// the distance way, also fill the box not sent from the answer (the
// sensitivity for the distance, or the distance the typed sensitivity
// gives). An empty box to send shows no line; then the Game sensitivity box
// keeps the game's value until a box is typed in.
async function preview(way: Way): Promise<void> {
  const mine = ++previewGen[way];
  const req = request(way);
  const sendsSens = mouse.last === "sens";
  const field = way === "ut4" ? mouse.ut4Sensitivity : sendsSens ? mouse.gameSens : mouse.cm;
  let line = "";
  let answer: Ut99MousePreview | null = null;
  if (field.trim() === "") line = "";
  else if (typeof req === "string") line = warn(req);
  else {
    try {
      answer = await invoke<Ut99MousePreview>(COMMANDS[req.command].preview, req.args);
      line = afterHtml(req.command, answer);
    } catch (err) {
      line = warn(String(err));
    }
  }
  if (mine !== previewGen[way]) return;
  mouse.after[way] = line;
  const after = answer?.after ?? null;
  if (way === "cm" && sendsSens) {
    mouse.cmExact = after?.cm360 ?? null;
    mouse.cm = mouse.cmExact !== null ? mouse.cmExact.toFixed(2) : "";
    setBox("ut99-cm360", mouse.cm);
  } else if (way === "cm" && (after !== null || mouse.last === "cm")) {
    // The value as it would be written, shown without trailing zeros (the
    // game's own 6 shows as 6).
    mouse.gameSens = after ? String(Number(after.sensitivity)) : "";
    setBox("ut99-game-sens", mouse.gameSens);
  }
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

// The After line for a preview of `command`.
function afterHtml(command: Command, p: Ut99MousePreview): string {
  if (p.refused !== null || p.after === null) return warn(p.refused ?? "");
  const a = p.after;
  let text: string;
  if (a.unchanged)
    text =
      command === "ut4"
        ? "After: no change. Your sensitivity already turns the same as in UT4."
        : command === "game"
          ? "After: no change. The game already has these values."
          : "After: no change. Your sensitivity already gives this turn.";
  else {
    const set = `sensitivity ${a.sensitivity}, mouse speed ${a.speed}, field of view ${a.fov}`;
    const values = `(${set})`;
    const about = a.approximate ? "about " : "";
    const cm =
      a.cm360 !== null && a.dpi !== null ? `${about}${a.cm360.toFixed(2)} cm for a full turn at ${a.dpi} DPI` : null;
    if (command === "cm") text = `After: ${cm ?? "the turn you typed"} ${values}.`;
    else if (command === "game")
      text = cm ? `After: ${cm} ${values}.` : `After: ${set}. Enter your DPI to see cm / 360°.`;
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
  const tab = (w: Way, label: string): string => {
    const on = mouse.mode === w;
    return `<button type="button" role="tab" id="ut99-sens-tab-${w}" aria-controls="ut99-sens-panel-${w}" aria-selected="${on}" tabindex="${
      on ? 0 : -1
    }" data-ut99-mouse-ui="${w}">${label}</button>`;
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
      </div>
      <div class="ut99-sens-editor"${hide(!mouse.open)}>
        <div class="ut99-sens-seg" role="tablist" aria-label="Set the sensitivity from">
          ${tab("cm", "Distance / 360°")}${tab("ut4", "Match UT4")}
        </div>
        <div id="ut99-sens-panel-cm" role="tabpanel" aria-labelledby="ut99-sens-tab-cm"${hide(mouse.mode !== "cm")}>
          <div class="controls ut99-sens-fields ut99-sens-three">
            ${box("Mouse DPI", "ut99-dpi", `min="100" max="64000" step="50"`, mouse.dpi)}
            ${box("cm / 360°", "ut99-cm360", `min="1" max="300" step="0.1"`, mouse.cm)}
            ${box("Game sensitivity", "ut99-game-sens", `min="0.000001" max="10000" step="0.01"`, mouse.gameSens)}
          </div>
          <div class="src ut99-sens-hint">Type the distance or the game sensitivity; the other one follows.</div>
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
        <div class="controls ut99-sens-fields ut99-sens-three">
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
      <div id="ut99-mouse-error">${mouse.readError}</div>
      ${resultHtml("mouse")}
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
    ["ut99-mouse-error", mouse.readError],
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

// Send `way`'s Apply. A change that went through hides both After lines
// (and drops previews still on their way) until the player types again,
// and retires what was typed: every box then shows what the file holds now,
// the one filled in from the other too. A refused one reads the game's
// values again: it may have been refused because the game changed them
// since they were shown.
async function change(way: Way): Promise<void> {
  if (mouse.busy || mouse.refreshing) return;
  readBoxes();
  const req = request(way);
  startUt99Action();
  if (typeof req === "string") {
    showResult("mouse", `<span class="warn">${escape(req)}</span>`);
    return drawMouseParts();
  }
  mouse.busy = true;
  drawMouseParts();
  ++mouseRead;
  let refused = false;
  try {
    const c = await invoke<Ut99MouseChange>(COMMANDS[req.command].set, { ...req.args, shown: req.shown });
    mouse.last = null;
    mouse.fovTyped = false;
    mouse.turnSpeedTyped = false;
    mouse.lookSpeedTyped = false;
    keep(c.status);
    flashResult("mouse", `<span class="ok">${escape(c.message)}</span>`);
    clearTimeout(timers.dpi);
    timers.dpi = undefined;
    clearTimeout(timers.shared);
    (["cm", "ut4"] as const).forEach((w) => {
      ++previewGen[w];
      clearTimeout(timers[w]);
      mouse.after[w] = "";
    });
  } catch (err) {
    refused = true;
    showResult("mouse", `<span class="warn">${escape(String(err))}</span>`);
  } finally {
    mouse.busy = false;
  }
  drawMouseParts();
  if (refused) void readNow();
}
