// ---- UT99 tab: what Install, Update, Clean reinstall and Repair send --------
//
// The requests of ut99.ts whose values the backend compares with its own,
// built here without the page so tests/wire can check them.

// Mirrors ncp_manifest::ut99::Arch (kebab-case).
export type Ut99Arch = "windows-amd64" | "windows-x86";

// Mirrors ncp_host::ut99::switch::PreviousBuild: the previous build as the
// player agrees to replace it, sent back exactly as received.
export interface Ut99PreviousBuild {
  tag: string;
  arch: Ut99Arch;
  sha256: string;
  // Seconds since 1970 (UTC); null when it was not noted.
  set_aside_at: number | null;
  note: string | null;
  // The folder's own identity; a folder put in its place has another.
  tree: string | null;
}

// Mirrors src-tauri ut99::install::Ut99Offer.
export type Ut99Offer = { kind: "files" } | { kind: "build"; tag: string; arch: Ut99Arch; sha256: string };

// The part of the check's answer (src-tauri ut99::Ut99ManifestStatus) an
// offer is made from.
export interface OfferSource {
  selected: { tag: string; arch: Ut99Arch; sha256: string } | null;
  up_to_date: boolean;
}

// What an Install, Update or Clean reinstall click sends: the build the
// check (`m`, or `error` when it failed) selected, or files only when the
// build is current (`filesOnly`). null when the tab can't tell which: then
// there is no button to click, only Check for updates, because the backend
// takes no click without an offer.
export function offerOf(m: OfferSource | null, error: string | null, filesOnly: boolean): Ut99Offer | null {
  if (!m || error !== null) return null;
  if (filesOnly) return m.up_to_date ? { kind: "files" } : null;
  return m.selected ? { kind: "build", tag: m.selected.tag, arch: m.selected.arch, sha256: m.selected.sha256 } : null;
}

// The command and arguments of an Install or Update (`path`: the folder
// picked for a fresh install, null for the recorded one) or a Clean
// reinstall, with `offer`.
export function installRequest(
  reinstall: boolean,
  path: string | null,
  offer: Ut99Offer,
): { command: "ut99_reinstall"; args: { offer: Ut99Offer } } | { command: "ut99_install"; args: { path: string | null; offer: Ut99Offer } } {
  return reinstall ? { command: "ut99_reinstall", args: { offer } } : { command: "ut99_install", args: { path, offer } };
}

// What a Repair sends: the previous build the player agreed to replace, as
// the backend sent it, and the yes to installing the runtime first.
export interface RepairArgs {
  consent: Ut99PreviousBuild | null;
  runtimeConsent: boolean;
}

// What a Repair that did nothing asks before it can go on.
export interface RepairAsk {
  previous: Ut99PreviousBuild | null;
  runtime: boolean;
}

// The first Repair request: nothing agreed to yet.
export const FIRST_REPAIR: RepairArgs = { consent: null, runtimeConsent: false };

// The next Repair request after the player said yes to what `ask` asked;
// earlier answers stay.
export function repairAgain(sent: RepairArgs, ask: RepairAsk): RepairArgs {
  return { consent: ask.previous ?? sent.consent, runtimeConsent: sent.runtimeConsent || ask.runtime };
}

// How the tab names an architecture.
export function archLabel(arch: Ut99Arch): string {
  return arch === "windows-amd64" ? "64-bit" : "32-bit";
}

// ---- UT99 tab: Clean reinstall -------------------------------------------

// The build a Clean reinstall would install now: the check's selected build,
// or null while there is none to name (a check running or failed). Clean
// reinstall is off while this is null.
export function reinstallOffer(
  m: OfferSource | null,
  error: string | null,
): Extract<Ut99Offer, { kind: "build" }> | null {
  const offer = offerOf(m, error, false);
  return offer?.kind === "build" ? offer : null;
}

// The question Clean reinstall asks, naming the build `offer` it installs.
export function reinstallQuestion(offer: Extract<Ut99Offer, { kind: "build" }>): string {
  return `Make a clean install of ${offer.tag} (${archLabel(offer.arch)}) with PG's settings?\n\nYour settings and downloaded maps are not carried over to the new install. Your demos and screenshots are.\n\nYour current install is kept as the previous build, so you can go back to it, until you delete it or the next change replaces it.`;
}

// What Clean reinstall sends once the player said yes: the offer named in
// the question (`asked`), only while the check still offers exactly that
// build (`now`, from reinstallOffer). null: the offer changed while the
// question was open, so nothing is sent and the player clicks again.
export function reinstallAfterQuestion(
  asked: Extract<Ut99Offer, { kind: "build" }>,
  now: Ut99Offer | null,
): Extract<Ut99Offer, { kind: "build" }> | null {
  return now?.kind === "build" && now.tag === asked.tag && now.arch === asked.arch && now.sha256 === asked.sha256
    ? asked
    : null;
}

// What the tab says when the offer changed while the question was open.
export const REINSTALL_OFFER_CHANGED =
  "The build on offer changed before you answered, so nothing was done: click Clean reinstall again.";

// ---- UT99 tab: whether the game runs -------------------------------------

// Looks in a row that got no answer before the tab says it can't tell
// whether the game runs.
export const GAME_LOOK_TRIES = 3;

// What the tab knows about its looks at the game: failed looks in a row,
// and whether it can tell at all. While it can't, the game counts as
// running: Play and everything that needs the game closed stay off.
export interface GameLook {
  failures: number;
  unknown: boolean;
}

// A look that worked, by the game poll or by reading the status (opening
// the tab, Check for updates): the tab can tell again.
export const GAME_KNOWN: GameLook = { failures: 0, unknown: false };

// A look that got no answer; `waitOver`: the wait for a launch is over.
export function lookFailed(look: GameLook, waitOver: boolean): GameLook {
  const failures = look.failures + 1;
  return { failures, unknown: look.unknown || waitOver || failures >= GAME_LOOK_TRIES };
}

// The heading's words about the game, from what the tab knows now; null
// when it says nothing about the game.
export function gameHeading(look: GameLook, launching: boolean, running: boolean): string | null {
  if (launching) return "Launching…";
  if (look.unknown) return "Can't tell if the game is running";
  return running ? "Game running" : null;
}

// The line under the heading, from what the tab knows now: drawn with the
// tab, so it goes with the state that made it and never replaces a result.
export function gameLine(look: GameLook, launching: boolean, running: boolean): string | null {
  if (look.unknown)
    return "The launcher can't tell whether Unreal Tournament is running. Click Check for updates to look again.";
  return launching || running ? "Close UT99 to change settings, import files or install updates." : null;
}
