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
