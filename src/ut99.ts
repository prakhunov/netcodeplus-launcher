// ---- UT99 tab (installs, updates and launches Unreal Tournament 1999) -------
//
// Only shown when the launcher was built with the `ut99` feature
// (`ut99_enabled`). The backend does every file operation; this file only
// renders its state. The base game image comes from OldUnreal's servers or
// archive.org, the OldUnreal patch from OldUnreal's servers or GitHub; the
// image is checked against a built-in digest, the patch against PG's signed
// UT99 manifest.

import { initUt99Log, invoke, logHtml } from "./ut99-log";
import { listen } from "@tauri-apps/api/event";
import { confirm, open } from "@tauri-apps/plugin-dialog";
import { initUt99Help } from "./ut99-help";
import { aimTrainerHtml, initUt99AimTrainer, refreshUt99AimTrainer, resetUt99AimTrainer } from "./ut99-aimtrainer";
import {
  fpsCapNoteHtml,
  fpsSetHereNoteHtml,
  initUt99SettingsCheck,
  oldIniNoteHtml,
  refreshUt99SettingsCheck,
  refreshUt99SettingsCheckLocal,
  resetUt99SettingsCheck,
  setUt99SettingsCheckLocked,
  settingsCheckHtml,
} from "./ut99-check";
import { importHtml, initUt99Import, resetUt99Import, type Ut99LastImport } from "./ut99-import";
import { initUt99Mouse, mouseHtml, refreshUt99Mouse, resetUt99Mouse } from "./ut99-sens";
import { initUt99Scale } from "./ut99-scale";
import { initUt99Verify, resetUt99Verify, verifyHtml } from "./ut99-verify";
import "./ut99.css";

// Mirrors ncp_manifest::ut99::Arch (kebab-case).
type Ut99Arch = "windows-amd64" | "windows-x86";

// Mirrors the `ut99_status` command's Ut99Status.
interface Ut99Status {
  install_path: string | null;
  default_install_path: string;
  // weak_frame_limiter: the build is older than 469f RC8, whose own frame
  // rate limiter is not recommended (decided by the backend from the tag).
  installed: { tag: string; arch: Ut99Arch; weak_frame_limiter: boolean } | null;
  testing_channel: boolean;
  prefer_32bit: boolean;
  high_priority: boolean;
  busy: boolean;
  can_revert: boolean;
  kept_files: number;
  vc_runtime_missing: boolean;
  // The Visual C++ runtime files next to the game (Wine) are not all there:
  // Play refuses until Update puts them there. Read fresh.
  runtime_files_missing: boolean;
  runtime_note: string | null;
  // Set only by the Install or Update that could not bring all of PG's files.
  files_note: string | null;
  // Set only by the install or Repair that built a tree without PG's file
  // list to check it against (an operator's reference build).
  build_note: string | null;
  recovered: string | null;
  settings: Ut99Settings | null;
  // The frame rate note at the top for the installed game: cap it in the
  // graphics driver, or set the game's own limit here; null for none.
  frame_cap_note: "driver" | "set_here" | null;
  display: Ut99Display | null;
  // Why the recorded install folder is not used (not made by the launcher,
  // or its game is gone); the setup view then offers another folder.
  refused: string | null;
  // The install call took over a folder an earlier install made.
  adopted: boolean;
  // The latest settings import into this install; null before one.
  last_import: Ut99LastImport | null;
  // Our copy of the game runs now (from this install folder); looked for on
  // every status, no network.
  game_running: boolean;
}

// Mirrors src-tauri ut99::install::Ut99Settings: read from the installed
// UnrealTournament.ini on every status, never remembered.
interface Ut99Settings {
  // The renderer all three renderer keys name; null when they disagree or
  // one is missing.
  renderer: string | null;
  renderer_offered: boolean;
  renderers: { id: string; label: string }[];
  headphone_audio: boolean;
  // FrameRateLimit of the client section the game reads; null = no limit.
  frame_rate_limit: number | null;
}

// Mirrors ncp_host::ut99::pc::Display. Rates are 0 when Windows doesn't say.
interface Ut99Display {
  width: number;
  height: number;
  current_hz: number;
  max_hz: number;
}

// Mirrors the `ut99_reset_settings` command's Ut99Reset.
interface Ut99Reset {
  status: Ut99Status;
  backup: string | null;
  kept: string[];
}

// The settings files "Restore PG's settings" offers, one action each. There
// is deliberately no "all of them": Reinstall is the clean start instead.
const SETTINGS_FILES = ["InstaGibPlus.ini", "UnrealTournament.ini", "User.ini"];

// Mirrors src-tauri ut99::Ut99ManifestStatus.
interface Ut99ManifestStatus {
  sequence: number;
  expires_at: string;
  stable_tag: string;
  testing_tag: string | null;
  selected: {
    tag: string;
    arch: Ut99Arch;
    size_bytes: number;
    // Older than 469f RC8 (decided by the backend from the tag).
    weak_frame_limiter: boolean;
    downloads: { base: number; preset: number; runtime: number; content: number | null };
  } | null;
  up_to_date: boolean;
  newer: boolean;
  // What Update brings of PG's files for the installed game; null with none
  // installed or when they could not be checked (files_error). `differ`:
  // files under a PG name with other bytes, left as they are, as the game
  // folder spells them (at most 20; `differ_more` counts the rest).
  files: { files: number; bytes: number; differ: string[]; differ_more: number } | null;
  files_error: string | null;
}

interface Ut99Progress {
  phase: string;
  done: number;
  total: number;
  // A cancel can still stop the install: it is before its point of no
  // return (the switch).
  cancellable: boolean;
}

// OldUnreal's own installers show this notice and this link before they
// download the game (FullGameInstallers: Windows/NOTICE.txt and
// Linux/src/steps/eula.sh). We download from the same hosts, so we show the
// same notice.
const EPIC_TOS_URL = "https://legal.epicgames.com/en-US/epicgames/tos";

const ut99 = {
  status: null as Ut99Status | null,
  manifest: null as Ut99ManifestStatus | null,
  manifestError: null as string | null,
  manifestLoading: false,
  // The folder picked for a fresh install; null = the default.
  pickedPath: null as string | null,
  // An install/update started from this window is running.
  installing: false,
  // That install is a Reinstall.
  reinstalling: false,
  // That install is an Update whose build is current: it only puts back
  // what is missing (PG's files, the runtime files), with no steps to show.
  repairing: false,
  // A Repair started from this window is running.
  fixing: false,
  // A settings reset started from this window is running.
  resetting: false,
  // The Visual C++ runtime install started from this window is running.
  installingRuntime: false,
  // A renderer or 3D headphone audio change from this window is running.
  changingSetting: false,
  // What the player typed in the frame rate limit box and has not set yet;
  // null shows the ini's value.
  fpsLimitText: null as string | null,
  cancelRequested: false,
  progress: null as Ut99Progress | null,
  // The rarely needed choices (testing, 32-bit, previous build) are shown.
  advancedOpen: false,
  // The last `recovered` sentence, kept until the tab is opened again.
  recovered: null as string | null,
  // One-line result of the last action (already escaped HTML).
  message: "",
  // Play or Aim trainer was clicked and the game has not appeared yet.
  launching: false,
  // The list of files that differ from PG's is shown.
  differOpen: false,
};

let ut99Wired = false;

// How often the tab looks whether the game runs, only while it is launching
// or running: a process lookup, no network.
const GAME_POLL_MS = 3000;

// How long Launching waits for the game to appear.
const LAUNCH_WAIT_MS = 30000;

// The next look at the game, while one is due.
let gamePoll: number | null = null;

// When the last Launching began.
let launchedAt = 0;

function escape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

// Same units as the UT4 download bars: GB for the big files, MB below that.
function size(bytes: number): string {
  if (bytes < 1e6) return bytes < 1000 ? `${bytes} B` : `${(bytes / 1000).toFixed(1)} KB`;
  return bytes >= 1e9 ? `${(bytes / 1e9).toFixed(2)} GB` : `${(bytes / 1e6).toFixed(1)} MB`;
}

function archLabel(arch: Ut99Arch): string {
  return arch === "windows-amd64" ? "64-bit" : "32-bit";
}

function phaseLabel(phase: string): string {
  switch (phase) {
    case "download_image":
      return "Downloading the game";
    case "verify_image":
      return "Checking the game download";
    case "download_patch":
      return "Downloading the patch";
    case "verify_patch":
      return "Checking the patch";
    case "download_preset":
      return "Downloading settings";
    case "verify_preset":
      return "Checking settings";
    case "copy_image":
      return "Copying the game files";
    case "unpack_patch":
      return "Unpacking the patch";
    case "decompress_maps":
      return "Unpacking the maps";
    case "preset":
      return "Writing settings";
    case "hash_files":
      return "Checking the new game files";
    case "switch":
      return "Finishing up";
    case "runtime":
      return "Downloading the Visual C++ runtime";
    case "runtime_files":
      return "Downloading the Visual C++ runtime files";
    case "content":
      return "Downloading PG's maps and files";
    default:
      return "Working";
  }
}

// The runtime runs before the build (on a Windows without it) and after the
// switch (its files next to the game): before the point of no return it is
// part of setting up the game, after it part of finishing. PG's maps and
// files are the last step.
function progressSteps(p: Ut99Progress | null): string {
  const phase = p?.phase ?? "";
  const runtime = ["runtime", "runtime_files"].includes(phase);
  const step = phase === "content" ? 3
    : phase === "switch" || (runtime && p?.cancellable === false) ? 2
    : runtime || ["copy_image", "unpack_patch", "decompress_maps", "hash_files", "preset"].includes(phase) ? 1 : 0;
  return ["Download &amp; verify", "Set up game", "Finish", "PG maps &amp; files"].map((label, i) =>
    `<span${step === i ? ' aria-current="step"' : ""}>${i + 1}. ${label}</span>`).join("");
}

// Cancel is offered only for an install started from this window, and only
// until its point of no return.
function cancelHtml(): string {
  if (!ut99.installing || ut99.progress?.cancellable === false) return "";
  return `<button type="button" class="link-btn" data-ut99="cancel"${ut99.cancelRequested ? " disabled" : ""}>${
    ut99.cancelRequested ? "Cancelling…" : "Cancel"
  }</button>`;
}

function progressText(p: Ut99Progress | null): string {
  if (!p) return "Starting…";
  // Sent with no total once the download is done and the installer runs.
  if (p.phase === "runtime" && p.total <= 0)
    return "Installing the Visual C++ runtime… Windows will ask for permission once.";
  const label = phaseLabel(p.phase);
  if (p.total <= 0) return `${label}…`;
  const pct = Math.floor((p.done / p.total) * 100);
  // decompress_maps counts files, every other phase counts bytes.
  const amount =
    p.phase === "decompress_maps" ? `${p.done} / ${p.total} files` : `${size(p.done)} / ${size(p.total)}`;
  return `${label} ${pct}% — ${amount}`;
}

function progressPct(p: Ut99Progress | null): number {
  return p && p.total > 0 ? Math.floor((p.done / p.total) * 100) : 0;
}

// Reveal the nav tab when this build has UT99, and listen for install
// progress. Safe to call more than once.
export async function initUt99(): Promise<void> {
  const enabled = await invoke<boolean>("ut99_enabled").catch(() => false);
  if (!enabled || ut99Wired) return;
  ut99Wired = true;
  initUt99Scale();
  initUt99Mouse();
  initUt99AimTrainer({ starting: startLaunching, failed: stopLaunching });
  initUt99SettingsCheck();
  // After an Import or Undo: the tab's status, then the settings check and
  // the mouse card read the files again.
  initUt99Import((status) => {
    keepRecovered(status as Ut99Status);
    resetUt99SettingsCheck();
    void refreshUt99SettingsCheck();
    void refreshUt99Mouse();
    drawUt99();
  });
  initUt99Verify({ redraw: drawUt99, repair: repairUt99 });
  initUt99Log();
  const nav = document.getElementById("nav-ut99");
  if (nav) nav.style.display = "";
  initUt99Help();
  // The bar and label are re-created on every render, so the listener stays
  // attached and only touches them when they exist.
  await listen<Ut99Progress>("ut99-progress", (e) => {
    ut99.progress = e.payload;
    const steps = document.getElementById("ut99-steps");
    const key = `${e.payload.phase}:${e.payload.cancellable}`;
    if (steps && steps.dataset.phase !== key) {
      steps.dataset.phase = key;
      steps.innerHTML = progressSteps(e.payload);
    }
    const bar = document.getElementById("ut99-progress-bar");
    if (bar) bar.style.width = `${progressPct(e.payload)}%`;
    const label = document.getElementById("ut99-progress-label");
    if (label) label.textContent = progressText(e.payload);
    const cancel = document.getElementById("ut99-cancel");
    const html = cancelHtml();
    if (cancel && cancel.dataset.html !== html) {
      cancel.dataset.html = html;
      cancel.innerHTML = html;
    }
  });
  document.getElementById("view-ut99")?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99]");
    if (!btn || btn.disabled) return;
    const action = btn.dataset.ut99;
    if (action === "install") return void installUt99(false);
    if (action === "update") return void installUt99(true);
    if (action === "check") return void refreshUt99();
    if (action === "differ") {
      ut99.differOpen = !ut99.differOpen;
      return drawUt99();
    }
    if (action === "cancel") return void cancelUt99();
    if (action === "pick") return void pickUt99Folder();
    if (action === "play") return void launchUt99();
    if (action === "folder") return void openUt99Folder();
    if (action === "revert") return void revertUt99();
    if (action === "discard") return void discardUt99Previous();
    if (action === "vcruntime") return void installUt99Runtime();
    if (action === "reset") return void resetUt99Settings(btn.dataset.file ?? "");
    if (action === "reinstall") return void reinstallUt99();
    if (action === "fps-limit") return void setUt99FrameRateLimit();
    if (action === "fps-focus") {
      const box = document.getElementById("ut99-fps-limit");
      box?.scrollIntoView({ block: "center", behavior: "smooth" });
      box?.focus({ preventScroll: true });
      return;
    }
    if (action === "advanced") {
      const body = document.getElementById("ut99-options");
      if (!body) return;
      ut99.advancedOpen = !ut99.advancedOpen;
      body.hidden = !ut99.advancedOpen;
      btn.setAttribute("aria-expanded", String(ut99.advancedOpen));
    }
  });
  document.getElementById("view-ut99")?.addEventListener("change", (ev) => {
    const t = ev.target as HTMLElement | null;
    if (t?.id === "ut99-testing" || t?.id === "ut99-32bit") void setUt99Options();
    if (t?.id === "ut99-priority") void setUt99Priority((t as HTMLInputElement).checked);
    if (t?.id === "ut99-renderer") void setUt99Renderer((t as HTMLSelectElement).value);
    if (t?.id === "ut99-hrtf") void setUt99Hrtf((t as HTMLInputElement).checked);
  });
  document.getElementById("view-ut99")?.addEventListener("input", (ev) => {
    const t = ev.target as HTMLInputElement | null;
    if (t?.id === "ut99-fps-limit") ut99.fpsLimitText = t.value;
  });
  document.getElementById("view-ut99")?.addEventListener("keydown", (ev) => {
    const t = ev.target as HTMLInputElement | null;
    if (t?.id === "ut99-fps-limit" && ev.key === "Enter" && !t.disabled) {
      ev.preventDefault();
      void setUt99FrameRateLimit();
    }
  });
}

// Called whenever the UT99 tab is opened: re-read the install state (no
// network), then the manifest.
export async function renderUt99(): Promise<void> {
  ut99.recovered = null;
  if (!ut99.installing && !ut99.installingRuntime && !ut99.resetting && !ut99.changingSetting) ut99.message = "";
  await refreshUt99();
}

function keepRecovered(s: Ut99Status): void {
  ut99.status = s;
  if (s.recovered) {
    ut99.recovered = s.recovered;
    treeChanged();
  }
}

// The installed tree is another one now: what the aim trainer, the settings
// check and the mouse row said was about the old one.
function treeChanged(): void {
  resetUt99AimTrainer();
  resetUt99SettingsCheck();
  resetUt99Import();
  resetUt99Mouse();
  ut99.fpsLimitText = null;
  resetUt99Verify();
}

// The frame rate note at the top of the tab. Installed: the backend's pick.
// Before an install: the driver note unless the build the install would get
// is known to have a good limiter of its own.
function frameNoteHtml(s: Ut99Status): string {
  if (!s.installed) return ut99.manifest?.selected?.weak_frame_limiter === false ? "" : fpsCapNoteHtml();
  if (s.frame_cap_note === "driver") return fpsCapNoteHtml();
  if (s.frame_cap_note === "set_here") return fpsSetHereNoteHtml();
  return "";
}

// Counts refreshes, so one that was overtaken by a newer one drops its
// answers instead of drawing them over the newer ones.
let ut99Refresh = 0;

async function refreshUt99(): Promise<void> {
  const mine = ++ut99Refresh;
  // The last manifest answer was worked out against the install as it was
  // then. After an install, a go-back or an option change it is wrong
  // ("Update available" for the build just installed), so it is never shown
  // while a new one loads.
  ut99.manifest = null;
  ut99.manifestError = null;
  ut99.manifestLoading = true;
  // Drawn before the first wait: reading the install state can itself take a
  // while (it finishes an interrupted switch).
  drawUt99();
  try {
    const s = await invoke<Ut99Status>("ut99_status");
    if (mine !== ut99Refresh) return;
    keepRecovered(s);
    void refreshUt99Mouse();
    void refreshUt99AimTrainer();
    if (s.installed) void refreshUt99SettingsCheck();
    // A game started outside the launcher shows as Playing too.
    if (s.game_running) followGame();
  } catch (err) {
    if (mine !== ut99Refresh) return;
    ut99.message = `<span class="warn">${escape(String(err))}</span>`;
  }
  drawUt99();
  let manifest: Ut99ManifestStatus | null = null;
  let error: string | null = null;
  try {
    manifest = await invoke<Ut99ManifestStatus>("ut99_manifest_status");
  } catch (err) {
    error = String(err);
  }
  if (mine !== ut99Refresh) return;
  ut99.manifest = manifest;
  ut99.manifestError = error;
  ut99.manifestLoading = false;
  drawUt99();
}

// Build and architecture are separate from the download estimate.
function selectedLine(): string {
  if (ut99.manifestLoading && !ut99.manifest) return `<span class="ut99-checking">Checking for the latest build…</span>`;
  if (ut99.manifestError !== null)
    return `<span class="warn">Couldn't check for builds: ${escape(ut99.manifestError)}</span>`;
  const sel = ut99.manifest?.selected;
  if (!sel)
    return `<span class="warn">No build fits this computer right now. Try the other options below.</span>`;
  return `${escape(sel.tag)} · ${archLabel(sel.arch)}`;
}

function downloadHtml(): string {
  const sel = ut99.manifest?.selected;
  if (!sel) return "";
  const { base, preset, runtime, content } = sel.downloads;
  const row = (label: string, bytes: number | null) => bytes === 0 ? "" :
    `<div><dt>${label}</dt><dd>${bytes === null ? "Size unavailable" : size(bytes)}</dd></div>`;
  const total = base + sel.size_bytes + preset + runtime + (content ?? 0);
  return `<section class="ut99-sizes">
    <h3>Estimated download</h3>
    <dl>
      ${row("Base game", base)}
      ${row("OldUnreal patch", sel.size_bytes)}
      ${row("PG settings", preset)}
      ${row("Visual C++ files", runtime)}
      ${row("PG maps &amp; add-ons", content)}
      ${row(content === null ? "Before maps &amp; add-ons" : "Total", total)}
    </dl>
    <div class="src">Cached files can reduce the download. PG's maps and add-ons are the last step of the install.</div>
  </section>`;
}

// Whether moving to the selected build is said as a switch and not as an
// update. Only a later OldUnreal release is an update; an older release, the
// other architecture or a re-issued file is a switch. The tab does not guess
// whether the player's boxes or a change on our side caused it.
function isSwitch(): boolean {
  return !ut99.manifest?.newer;
}

// The one answer of the check: the game build, PG's files and the runtime
// files. "Up to date" only when all three are; otherwise what Update brings,
// in plain words, with the Update button. Files that differ from PG's are
// never hidden behind a plain "Up to date". Check for updates asks again.
function updateHtml(s: Ut99Status): string {
  const m = ut99.manifest;
  const check = `<button type="button" class="link-btn" data-ut99="check">Check for updates</button>`;
  if (ut99.manifestLoading && !m) return `<div class="ut99-update ut99-checking">Checking for updates…</div>`;
  const parts: string[] = [];
  const problems: string[] = [];
  if (ut99.manifestError !== null) {
    problems.push(`Couldn't check for updates: ${ut99.manifestError}`);
  } else if (m && !m.selected) {
    problems.push("No build fits this computer right now. Try the other options below.");
  } else if (m?.selected && !m.up_to_date) {
    const build = `OldUnreal ${m.selected.tag} (${size(m.selected.size_bytes)})`;
    parts.push(isSwitch() ? `a switch to ${build}, ${archLabel(m.selected.arch)}` : build);
  }
  if (m?.files && m.files.files > 0) {
    const files = `${m.files.files} PG file${m.files.files === 1 ? "" : "s"}`;
    parts.push(m.files.bytes > 0 ? `${files}, ${size(m.files.bytes)}` : files);
  }
  if (m?.files_error) problems.push(m.files_error);
  if (s.runtime_files_missing) parts.push("the Visual C++ runtime files");
  const differ = m?.files?.differ ?? [];
  const more = m?.files?.differ_more ?? 0;
  const n = differ.length + more;
  const one = n === 1;
  const files = `${n} file${one ? "" : "s"}`;
  const leaves = `The launcher leaves ${one ? "it as it is" : "them as they are"}.`;
  const toggle = `<button type="button" class="link-btn" data-ut99="differ" aria-expanded="${ut99.differOpen}">${
    ut99.differOpen ? "Hide" : "Show"
  }</button>`;
  const clean = parts.length === 0 && problems.length === 0 && !!m?.up_to_date;
  const answer =
    parts.length > 0
      ? `<div class="warn">Update available: ${escape(parts.join("; "))}.
      <button type="button" data-ut99="update"${gameOpen() ? " disabled" : ""}>Update</button></div>`
      : !clean
      ? ""
      : n > 0
      ? `<div class="ok">✓ Up to date, except ${files} in your game folder that ${one ? "differs" : "differ"} from PG's. ${leaves} ${toggle}</div>`
      : `<div class="ok">✓ Up to date</div>`;
  const lines = problems.map((p) => `<div class="warn">${escape(p)}</div>`).join("");
  // After an update line or a problem, the files that differ follow as a
  // sentence of their own.
  const differLine =
    n > 0 && !clean
      ? `<div class="src">${files} in your game folder ${one ? "differs" : "differ"} from PG's. ${leaves} ${toggle}</div>`
      : "";
  const list =
    n > 0 && ut99.differOpen
      ? `<ul class="ut99-differ">${differ.map((p) => `<li><code>${escape(p)}</code></li>`).join("")}${
          more > 0 ? `<li>and ${more} more</li>` : ""
        }</ul>
      <div class="src">To get PG's copy of one, move or delete that file while the game is closed, then click Check for updates.</div>`
      : "";
  return `<div class="ut99-update">${answer}${lines}${differLine}${list}${check}</div>`;
}

// Almost nobody needs these: there is one approved build. They stay folded
// away until asked for.
function optionsHtml(s: Ut99Status, disabled: boolean): string {
  const dis = disabled ? " disabled" : "";
  // Shown but off while the game runs: each needs it closed.
  const closed = gameOpen() ? " disabled" : "";
  const toggle = `<button type="button" data-ut99="advanced" aria-controls="ut99-options"
    aria-expanded="${ut99.advancedOpen}">Advanced options</button>`;
  const previous =
    s.can_revert && !disabled
      ? `<div class="ut99-advanced-row">Previous build
          <button type="button" class="link-btn" data-ut99="revert"${closed}>Restore previous build</button>
          <button type="button" class="link-btn ut99-danger" data-ut99="discard"${closed}>Delete previous build</button></div>`
      : "";
  // Only for an installed game, and not while something else runs. Verify &
  // Repair comes first: it is the thing to try before resetting anything.
  const restore =
    s.installed && !disabled
      ? `${verifyHtml(!(ut99.resetting || gameOpen()))}
        <h3>Restore PG settings</h3>
        <div class="src">Reset one settings file to PG's defaults.</div>
        <div class="ut99-advanced-row">${SETTINGS_FILES.map(
          (f) =>
            `<button type="button" class="ut99-secondary" data-ut99="reset" data-file="${f}"${
              ut99.resetting || gameOpen() ? " disabled" : ""
            }>${f}</button>`,
        ).join(" ")}</div>
        <h3>Installation</h3>
        <div class="ut99-advanced-row"><code>${escape(s.install_path ?? s.default_install_path)}</code>
          <button type="button" class="ut99-secondary ut99-danger" data-ut99="reinstall"${
            ut99.resetting || gameOpen() ? " disabled" : ""
          }>Clean reinstall</button></div>`
      : "";
  return `
    <div class="ut99-advanced">
      ${toggle}
      <div id="ut99-options"${ut99.advancedOpen ? "" : " hidden"}>
      <h3>Game build</h3>
      <label class="discord-rpc-toggle ut99-advanced-row"><input id="ut99-testing" type="checkbox"${
        s.testing_channel ? " checked" : ""
      }${dis} /> Testing builds (try the next build before it is approved for everyone${
        ut99.manifest && !ut99.manifest.testing_tag ? "; none right now" : ""
      })</label>
      <label class="discord-rpc-toggle ut99-advanced-row"><input id="ut99-32bit" type="checkbox"${
        s.prefer_32bit ? " checked" : ""
      }${dis} /> Use the 32-bit build</label>
      ${previous}
      ${restore}
      <h3>Troubleshooting</h3>
      ${logHtml()}
      </div>
    </div>`;
}

async function discardUt99Previous(): Promise<void> {
  const ok = await confirm("Delete the build you had before the last change? You can't go back to it afterwards.", {
    title: "Delete the previous build",
    kind: "warning",
    okLabel: "Delete",
    cancelLabel: "Cancel",
  });
  if (!ok) return;
  try {
    keepRecovered(await invoke<Ut99Status>("ut99_discard_previous"));
    ut99.message = `<span class="ok">✓ Previous build deleted.</span>`;
  } catch (err) {
    ut99.message = `<span class="warn">${escape(String(err))}</span>`;
  }
  drawUt99();
}

function drawUt99(): void {
  const panel = document.getElementById("ut99-panel");
  if (!panel) return;
  const s = ut99.status;
  if (!s) {
    panel.innerHTML = ut99.message || `<span class="ut99-checking">Loading…</span>`;
    return;
  }
  const msg = `<div id="ut99-msg" role="status">${ut99.message}</div>`;
  const recovered = ut99.recovered ? `<div class="src">${escape(ut99.recovered)}</div>` : "";

  if (ut99.installing || s.busy) {
    panel.innerHTML = `
      <div class="ut99-card">
        <h3>${ut99.fixing ? "Repairing UT99" : ut99.reinstalling ? "Reinstalling UT99" : s.installed ? "Updating UT99" : "Installing UT99"}</h3>
        ${ut99.repairing ? "" : `<div id="ut99-steps">${progressSteps(ut99.progress)}</div>`}
        <div class="game-progress"><div id="ut99-progress-bar" class="game-progress-bar" style="width:${progressPct(
          ut99.progress,
        )}%"></div></div>
        <div class="ut99-row"><span id="ut99-progress-label">${escape(progressText(ut99.progress))}</span>
          <span id="ut99-cancel">${cancelHtml()}</span></div>
      </div>
      ${msg}
      ${optionsHtml(s, true)}`;
    return;
  }

  if (!s.installed) {
    // Until a build is installed, the folder can still be changed: a picked
    // folder replaces one recorded by an install that never finished.
    const folder = ut99.pickedPath ?? s.install_path ?? s.default_install_path;
    const change = ` <button type="button" class="link-btn" data-ut99="pick">Change</button>`;
    const canInstall = !!ut99.manifest?.selected && ut99.manifestError === null;
    const refused = s.refused ? `<div class="warn">${escape(s.refused)}</div>` : "";
    panel.innerHTML = `
      ${frameNoteHtml(s)}
      ${oldIniNoteHtml(false)}
      <div class="ut99-card ut99-setup">
        ${refused}
        <div class="ut99-setup-grid">
          <div>
            <h3>Get ready to play</h3>
            <p>Install a fresh copy of UT99 with OldUnreal's patch and PG's competitive settings. Your existing game stays untouched.</p>
            <div class="ut99-row"><span class="src">Game version</span> ${selectedLine()}</div>
            <div class="ut99-row"><span class="src">Install folder</span> <code>${escape(folder)}</code>${change}</div>
          </div>
          ${downloadHtml()}
        </div>
        <section class="ut99-community">
          <h3>Included from our community</h3>
          <dl>
            <div><dt>Berserker</dt><dd>10 CrossDot crosshairs</dd></div>
            <div><dt>finalz</dt><dd>finalzje hit sounds</dd></div>
            <div><dt>xtreme</dt><dd>Hit sound pack</dd></div>
            <div><dt>RT</dt><dd>Offline aim trainer</dd></div>
          </dl>
        </section>
        <div class="ut99-row ut99-install">
          <div class="src">Epic Games <button type="button" class="link-btn" data-extlink="${EPIC_TOS_URL}">Terms of Service</button> apply to the use and distribution of the game.</div>
          <button type="button" class="ut99-primary" data-ut99="install"${canInstall ? "" : " disabled"}>Install</button>
        </div>
      </div>
      ${msg}
      ${recovered}
      ${optionsHtml(s, false)}`;
    return;
  }

  const update = updateHtml(s);
  const kept =
    s.kept_files > 0
      ? `<div class="src">${s.kept_files} file${s.kept_files === 1 ? "" : "s"} of yours clashed with the new build, so ${
          s.kept_files === 1 ? "it was" : "they were"
        } moved to the <code>kept</code> folder.</div>`
      : "";
  const runtime = s.vc_runtime_missing
    ? `<div class="ut99-blocker">UT99 needs Microsoft Visual C++ 14.44 or newer.
      <button type="button" data-ut99="vcruntime"${ut99.installingRuntime ? " disabled" : ""}>Install runtime</button></div>`
    : s.runtime_files_missing
    ? `<div class="ut99-blocker">The Visual C++ runtime files are missing from the game folder. Click Update to put them back.</div>`
    : "";
  const blocked = s.vc_runtime_missing || s.runtime_files_missing;
  const open = gameOpen();
  const play = ut99.launching ? "Launching…" : s.game_running ? "Playing" : "Play";
  // Everything that only works with the game closed is shown off meanwhile.
  const busy = s.busy || ut99.installing || ut99.resetting || ut99.installingRuntime || ut99.changingSetting;
  setUt99SettingsCheckLocked(open);
  panel.innerHTML = `
    ${frameNoteHtml(s)}
    ${oldIniNoteHtml(true, open)}
    <div class="ut99-card ut99-overview">
      <div class="ut99-row ut99-launch">
        <div>
          <h3>${blocked ? "Setup required" : "Ready to play"}</h3>
          <div class="src">OldUnreal ${escape(s.installed.tag)} · ${archLabel(s.installed.arch)}</div>
        </div>
        ${aimTrainerHtml(blocked || open)}
        <button type="button" class="ut99-primary" data-ut99="play"${blocked || open ? " disabled" : ""}>${play}</button>
      </div>
      ${priorityHtml(s, busy || open)}
      ${runtime}
      ${msg}
      <div class="ut99-row ut99-health">
        ${update}
        <button type="button" class="link-btn" data-ut99="folder">Open folder</button>
        ${settingsCheckHtml()}
      </div>
      ${kept}
      ${recovered}
    </div>
    <h3 class="ut99-section">Game settings</h3>
    <div class="ut99-grid">
      ${settingsHtml(s)}
      ${mouseHtml(busy || open)}
      ${importHtml(s.last_import, busy || open)}
    </div>
    ${optionsHtml(s, false)}`;
}

// The high priority box under Play. Off while the game runs: it counts from
// the next start.
function priorityHtml(s: Ut99Status, locked: boolean): string {
  return `<label class="discord-rpc-toggle ut99-advanced-row"><input id="ut99-priority" type="checkbox"${
    s.high_priority ? " checked" : ""
  }${locked ? " disabled" : ""} /> Run the game at high priority</label>
    <div class="src">Windows gives the game more processor time than other programs. Turn it off if other programs stutter while you play.</div>`;
}

// The renderer, 3D headphone audio and frame rate limit, shown with the
// installed game, plus a notice when the desktop runs below what the monitor
// can do. The controls show what the game's ini holds; a renderer of the
// player's own is shown as "Custom" and left until they pick an entry.
function settingsHtml(s: Ut99Status): string {
  const d = s.display;
  const notice =
    d && d.current_hz > 0 && d.current_hz < d.max_hz
      ? `<div class="warn">Your desktop runs at ${d.current_hz} Hz, but your monitor can do ${d.max_hz} Hz at this resolution. Change it in Windows display settings.</div>`
      : "";
  const set = s.settings;
  if (!set) return notice;
  const dis =
    s.busy || ut99.installing || ut99.resetting || ut99.installingRuntime || ut99.changingSetting || gameOpen()
      ? " disabled"
      : "";
  const custom = set.renderer_offered
    ? ""
    : `<option value="" selected disabled>${set.renderer ? `Custom (${escape(set.renderer)})` : "Custom"}</option>`;
  const options = set.renderers
    .map(
      (r) =>
        `<option value="${escape(r.id)}"${set.renderer_offered && r.id === set.renderer ? " selected" : ""}>${escape(
          r.label,
        )}</option>`,
    )
    .join("");
  const limit = ut99.fpsLimitText ?? (set.frame_rate_limit !== null ? String(set.frame_rate_limit) : "");
  const weak = s.installed?.weak_frame_limiter ?? true;
  const fpsWarning = weak
    ? `<div class="warn">⚠ Not recommended on this version of the game. Set the limit in your graphics driver instead.
      <button type="button" class="link-btn" data-ut99-open-help="cap-your-frame-rate">How to set it</button></div>`
    : "";
  return `
    <div class="ut99-card ut99-settings">
      <h3>Video &amp; audio</h3>
      <div class="controls"><label>Renderer<select id="ut99-renderer"${dis}>${custom}${options}</select></label></div>
      <div class="src">All renderers are tuned for low input lag. Direct3D 11 is the default.</div>
      <label class="ut99-audio">3D headphone audio<input id="ut99-hrtf" type="checkbox"${
        set.headphone_audio ? " checked" : ""
      }${dis} /></label>
      <div class="src">Turn off Windows Sonic and other surround effects.</div>
      <div class="ut99-fps-limit">
        <label for="ut99-fps-limit">Frame rate limit</label>
        <input id="ut99-fps-limit" type="number" min="30" max="1000" step="1" inputmode="numeric" placeholder="Off" value="${escape(
          limit,
        )}"${dis} />
        <button type="button" data-ut99="fps-limit"${dis}>Set</button>
      </div>
      <div class="src">Frames per second, from 30 to 1000. Leave it empty for no limit.</div>
      ${fpsWarning}
      ${notice}
    </div>`;
}

function setMessage(html: string): void {
  ut99.message = html;
  const el = document.getElementById("ut99-msg");
  if (el) el.innerHTML = html;
}

async function pickUt99Folder(): Promise<void> {
  let dir: string | string[] | null;
  try {
    dir = await open({
      directory: true,
      multiple: false,
      defaultPath: ut99.pickedPath ?? ut99.status?.default_install_path,
      title: "Choose a folder for UT99 (empty, or one this launcher installed UT99 in)",
    });
  } catch (err) {
    console.error("ut99 folder dialog failed:", err);
    return;
  }
  if (typeof dir !== "string") return;
  ut99.pickedPath = dir;
  drawUt99();
}

// Fresh install (asks first), update of the recorded install, or a
// Reinstall (asked for by reinstallUt99).
async function installUt99(isUpdate: boolean, reinstall = false): Promise<void> {
  if (ut99.installing) return;
  if (!isUpdate && !reinstall) {
    const ok = await confirm(
      `The game and OldUnreal's patch are downloaded from OldUnreal's servers, archive.org or GitHub.\n\nThe Epic Games Terms of Service apply to the use and distribution of the game:\n${EPIC_TOS_URL}`,
      { title: "Install UT99", kind: "info", okLabel: "Accept and install", cancelLabel: "Cancel" },
    );
    if (!ok) return;
  }
  // Worked out now: the manifest answer is cleared while the install runs.
  // An Update whose build is current only puts back what is missing.
  const repairing = isUpdate && !reinstall && !!ut99.manifest?.up_to_date;
  const done = reinstall ? "Reinstalled" : !isUpdate ? "Installed" : isSwitch() ? "Switched to" : "Updated to";
  const what = reinstall ? "Reinstall" : !isUpdate ? "Install" : isSwitch() ? "Switch" : "Update";
  ut99.installing = true;
  ut99.reinstalling = reinstall;
  ut99.repairing = repairing;
  ut99.cancelRequested = false;
  ut99.progress = null;
  ut99.message = "";
  drawUt99();
  try {
    const s = reinstall
      ? await invoke<Ut99Status>("ut99_reinstall")
      : await invoke<Ut99Status>("ut99_install", { path: isUpdate ? null : ut99.pickedPath });
    keepRecovered(s);
    if (!repairing) treeChanged();
    const notes = [s.runtime_note, s.files_note, s.build_note].filter((n): n is string => !!n);
    ut99.message = s.adopted
      ? `<span class="ok">✓ Using UT99 ${escape(s.installed?.tag ?? "")} from that folder.</span>`
      : repairing
      ? notes.length > 0 ? "" : `<span class="ok">✓ Updated.</span>`
      : `<span class="ok">✓ ${done} ${escape(s.installed?.tag ?? "UT99")}.</span>`;
    if (!isUpdate && !reinstall && !s.adopted && s.installed) {
      ut99.message += ` Have settings in another UT99? <button type="button" class="link-btn" data-ut99-import="pick">Bring them over</button>`;
    }
    for (const note of notes) ut99.message += ` <span class="warn">${escape(note)}</span>`;
  } catch (err) {
    // Only the backend's own "cancelled" is a cancel; any other error is
    // shown as it is, also after a Cancel click.
    ut99.message = String(err) !== "cancelled"
      ? `<span class="warn">${escape(String(err))}</span>`
      : repairing
      ? `<span class="warn">Update cancelled. What was already downloaded stays in the install folder, so the next Update picks up from there.</span>`
      : `<span class="warn">${what} cancelled. The game you have wasn't changed. What was already downloaded stays in the install folder, so the next try picks up from there.</span>`;
  } finally {
    ut99.installing = false;
    ut99.reinstalling = false;
    ut99.repairing = false;
    ut99.cancelRequested = false;
    ut99.progress = null;
  }
  await refreshUt99();
}

// A clean install of the selected build with PG's settings; the install in
// use becomes the previous build.
async function reinstallUt99(): Promise<void> {
  const ok = await confirm(
    "Make a clean install with PG's settings?\n\nYour settings and downloaded maps are not carried over to the new install. Your demos and screenshots are.\n\nYour current install is kept as the previous build, so you can go back to it, until you delete it or the next change replaces it.",
    { title: "Clean reinstall", kind: "warning", okLabel: "Clean reinstall", cancelLabel: "Cancel" },
  );
  if (!ok) return;
  await installUt99(true, true);
}

// Repairs what the last Verify found: the game's files (the same build made
// again), PG's files and the runtime files. Shown like an install, with its
// progress and Cancel until the new files are put in place.
async function repairUt99(): Promise<void> {
  if (ut99.installing) return;
  ut99.installing = true;
  ut99.fixing = true;
  ut99.cancelRequested = false;
  ut99.progress = null;
  ut99.message = "";
  drawUt99();
  try {
    const s = await invoke<Ut99Status>("ut99_repair");
    keepRecovered(s);
    treeChanged();
    const notes = [s.runtime_note, s.files_note, s.build_note].filter((n): n is string => !!n);
    ut99.message = `<span class="ok">✓ Repaired. Click Verify to check again.</span>`;
    for (const note of notes) ut99.message += ` <span class="warn">${escape(note)}</span>`;
  } catch (err) {
    ut99.message = String(err) !== "cancelled"
      ? `<span class="warn">${escape(String(err))}</span>`
      : `<span class="warn">Repair cancelled. The game you have wasn't changed.</span>`;
  } finally {
    ut99.installing = false;
    ut99.fixing = false;
    ut99.cancelRequested = false;
    ut99.progress = null;
  }
  await refreshUt99();
}

// Puts one settings file back to PG's, keeping a dated copy of the old one.
async function resetUt99Settings(file: string): Promise<void> {
  if (ut99.resetting || !SETTINGS_FILES.includes(file)) return;
  const stem = file.replace(/\.ini$/, "");
  const ok = await confirm(
    `Replace ${file} with PG's settings?\n\nYour current ${file} is kept next to it in the game's System folder as a dated copy (${stem}.backup-<date>-<time>.ini). Your other settings files are not changed.`,
    { title: `Restore PG's ${file}`, kind: "warning", okLabel: "Replace", cancelLabel: "Cancel" },
  );
  if (!ok) return;
  ut99.resetting = true;
  ut99.message = `<span class="ut99-checking">Restoring PG's ${escape(file)}…</span>`;
  drawUt99();
  try {
    const r = await invoke<Ut99Reset>("ut99_reset_settings", { file });
    keepRecovered(r.status);
    const kept = r.kept.length
      ? ` Kept your own ${escape(r.kept.join(", "))}; PG's ${r.kept.length === 1 ? "copy was" : "copies were"} not placed.`
      : "";
    ut99.message = r.backup
      ? `<span class="ok">✓ ${escape(file)} has PG's settings again; your old one is ${escape(r.backup)}.${kept}</span>`
      : `<span class="ok">✓ ${escape(file)} written with PG's settings.${kept}</span>`;
  } catch (err) {
    ut99.message = `<span class="warn">${escape(String(err))}</span>`;
  } finally {
    ut99.resetting = false;
  }
  await refreshUt99();
}

async function cancelUt99(): Promise<void> {
  ut99.cancelRequested = true;
  drawUt99();
  let taken = false;
  try {
    taken = await invoke<boolean>("ut99_cancel");
  } catch (err) {
    setMessage(`<span class="warn">${escape(String(err))}</span>`);
  }
  if (!taken) {
    // Past the point of no return (or nothing to cancel): the install
    // finishes.
    ut99.cancelRequested = false;
    if (ut99.installing) setMessage(`<span class="warn">Too late to cancel: the new build is being put in place.</span>`);
    drawUt99();
  }
}

async function launchUt99(): Promise<void> {
  startLaunching();
  try {
    await invoke("ut99_launch");
    // Play may have set settings our servers require: say so, from the
    // settings list this session already holds (no network).
    void refreshUt99SettingsCheckLocal();
  } catch (err) {
    stopLaunching();
    setMessage(`<span class="warn">Launch failed: ${escape(String(err))}</span>`);
  }
}

// Whether our game runs or is launching: Play, Aim trainer and everything
// that only works with the game closed are off meanwhile.
function gameOpen(): boolean {
  return ut99.launching || !!ut99.status?.game_running;
}

// Play or Aim trainer was clicked: the button reads "Launching…" until the
// game is seen.
function startLaunching(): void {
  ut99.launching = true;
  launchedAt = Date.now();
  ut99.message = "";
  drawUt99();
  followGame();
}

// The start failed before the game could appear.
function stopLaunching(): void {
  ut99.launching = false;
  drawUt99();
}

// Look whether the game runs again in a few seconds, while it is launching
// or running. A process lookup only: no network.
function followGame(): void {
  if (gamePoll === null) gamePoll = window.setTimeout(() => void lookForGame(), GAME_POLL_MS);
}

async function lookForGame(): Promise<void> {
  gamePoll = null;
  let running = false;
  try {
    running = await invoke<boolean>("ut99_game_running");
  } catch {
    running = false;
  }
  const s = ut99.status;
  if (running) {
    if (ut99.launching || (s && !s.game_running)) {
      ut99.launching = false;
      if (s) ut99.status = { ...s, game_running: true };
      drawUt99();
    }
    followGame();
    return;
  }
  if (ut99.launching) {
    if (Date.now() - launchedAt < LAUNCH_WAIT_MS) return followGame();
    ut99.launching = false;
    ut99.message = `<span class="warn">Unreal Tournament didn't start within 30 seconds.</span>`;
    drawUt99();
    return;
  }
  if (s?.game_running) await refreshAfterGame();
}

// The game closed: the tab reads again what is on disk. No network: the
// settings check uses the list this session already holds.
async function refreshAfterGame(): Promise<void> {
  try {
    keepRecovered(await invoke<Ut99Status>("ut99_status"));
  } catch (err) {
    ut99.message = `<span class="warn">${escape(String(err))}</span>`;
  }
  void refreshUt99Mouse();
  void refreshUt99AimTrainer();
  void refreshUt99SettingsCheckLocal();
  drawUt99();
  if (ut99.status?.game_running) followGame();
}

// Installs Microsoft's Visual C++ runtime, which the 64-bit build needs.
async function installUt99Runtime(): Promise<void> {
  if (ut99.installingRuntime) return;
  ut99.installingRuntime = true;
  ut99.message = `<span class="ut99-checking">Installing the Visual C++ runtime… Windows will ask for permission once.</span>`;
  drawUt99();
  try {
    keepRecovered(await invoke<Ut99Status>("ut99_install_vc_runtime"));
    ut99.message = `<span class="ok">✓ Visual C++ runtime installed.</span>`;
  } catch (err) {
    ut99.message = `<span class="warn">${escape(String(err))}</span>`;
  } finally {
    ut99.installingRuntime = false;
  }
  await refreshUt99();
}

async function openUt99Folder(): Promise<void> {
  try {
    await invoke("ut99_open_folder");
  } catch (err) {
    setMessage(`<span class="warn">${escape(String(err))}</span>`);
  }
}

async function revertUt99(): Promise<void> {
  const ok = await confirm("Go back to the build you had before the last change?", {
    title: "Go back to the previous build",
    kind: "warning",
    okLabel: "Go back",
    cancelLabel: "Cancel",
  });
  if (!ok) return;
  try {
    keepRecovered(await invoke<Ut99Status>("ut99_revert"));
    treeChanged();
    ut99.message = `<span class="ok">✓ Back on ${escape(ut99.status?.installed?.tag ?? "the previous build")}.</span>`;
  } catch (err) {
    ut99.message = `<span class="warn">${escape(String(err))}</span>`;
  }
  await refreshUt99();
}

async function setUt99Options(): Promise<void> {
  const testing = (document.getElementById("ut99-testing") as HTMLInputElement | null)?.checked ?? false;
  const bit32 = (document.getElementById("ut99-32bit") as HTMLInputElement | null)?.checked ?? false;
  try {
    keepRecovered(await invoke<Ut99Status>("ut99_set_options", { testingChannel: testing, prefer32bit: bit32 }));
    ut99.message = "";
  } catch (err) {
    ut99.message = `<span class="warn">${escape(String(err))}</span>`;
  }
  await refreshUt99();
}

async function setUt99Priority(on: boolean): Promise<void> {
  try {
    keepRecovered(await invoke<Ut99Status>("ut99_set_high_priority", { on }));
    ut99.message = "";
  } catch (err) {
    ut99.message = `<span class="warn">${escape(String(err))}</span>`;
  }
  await refreshUt99();
}

// Writes one setting into the installed game's UnrealTournament.ini. The
// answer is drawn only when no refresh started meanwhile; when one did, its
// status may have been read before the write, so another refresh follows. A
// refused write (the game is running) redraws the controls from the status,
// which still holds the ini's value.
async function changeUt99Setting(command: string, args: Record<string, unknown>): Promise<boolean> {
  if (ut99.changingSetting) return false;
  ut99.changingSetting = true;
  const mine = ut99Refresh;
  drawUt99();
  let overtaken = false;
  let written = false;
  try {
    const s = await invoke<Ut99Status>(command, args);
    written = true;
    overtaken = mine !== ut99Refresh;
    if (!overtaken) {
      keepRecovered(s);
      ut99.message = "";
    }
  } catch (err) {
    ut99.message = `<span class="warn">${escape(String(err))}</span>`;
  } finally {
    ut99.changingSetting = false;
  }
  if (overtaken) await refreshUt99();
  else {
    drawUt99();
    // The renderer picks which renderer's settings are checked.
    void refreshUt99SettingsCheck();
  }
  return written;
}

async function setUt99Renderer(id: string): Promise<void> {
  await changeUt99Setting("ut99_set_renderer", { id });
}

async function setUt99Hrtf(enabled: boolean): Promise<void> {
  await changeUt99Setting("ut99_set_hrtf", { enabled });
}

// Sets the game's own frame rate limit from the box; empty is no limit. The
// backend refuses what is out of range. A limit that went in shows the ini's
// value again.
async function setUt99FrameRateLimit(): Promise<void> {
  const box = document.getElementById("ut99-fps-limit") as HTMLInputElement | null;
  const text = (box?.value ?? ut99.fpsLimitText ?? "").trim();
  ut99.fpsLimitText = text;
  // A number box gives "" for text that is no number; that must not read
  // as "no limit".
  if (box?.validity.badInput) {
    setMessage(
      `<span class="warn">Type a frame rate limit from 30 to 1000, or leave it empty for no limit.</span>`,
    );
    return;
  }
  const limit = text === "" ? null : Number(text);
  if (await changeUt99Setting("ut99_set_frame_rate_limit", { limit })) {
    ut99.fpsLimitText = null;
    drawUt99();
  }
}
