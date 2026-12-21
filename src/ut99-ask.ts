// ---- UT99 tab: "Back up your current settings first?" --------------------------
//
// Asked in the tab, with automatic backups off, after a step's own
// confirmation and before its request: an import, a Restore PG settings, a
// restore. Nothing is remembered between steps.

import { backupArg } from "./ut99-wire";

// Where the question is drawn: the import list, the Restore PG settings
// option, the "Settings backups" box.
export type AskPlace = "import" | "restore" | "backups";

let asking: { place: AskPlace; answer: (yes: boolean | null) => void } | null = null;
let wired = false;

// The question, when it is asked at `place`.
export function backupQuestionHtml(place: AskPlace): string {
  if (asking?.place !== place) return "";
  return `<div class="ut99-backup-question" role="group" aria-labelledby="ut99-backup-ask">
    <div id="ut99-backup-ask">Back up your current settings first?</div>
    <div class="ut99-row">
      <button type="button" class="ut99-primary" data-ut99-ask="backup">Back up and continue</button>
      <button type="button" class="ut99-secondary" data-ut99-ask="without">Continue without a backup</button>
      <button type="button" class="link-btn" data-ut99-ask="cancel">Cancel</button></div></div>`;
}

// The `backup` a step sends ([`backupArg`]): asks at `place` when `auto` is
// off, drawing it with `redraw`. null: send nothing.
export async function decideBackup(auto: boolean, place: AskPlace, redraw: () => void): Promise<boolean | null> {
  if (auto) return backupArg(true, null);
  // A question still open elsewhere is cancelled by the new one.
  asking?.answer(null);
  const answer = await new Promise<boolean | null>((resolve) => {
    asking = { place, answer: resolve };
    redraw();
    document.querySelector<HTMLButtonElement>('[data-ut99-ask="backup"]')?.focus();
  });
  asking = null;
  redraw();
  return backupArg(false, answer);
}

export function initUt99Ask(): void {
  if (wired) return;
  wired = true;
  document.getElementById("view-ut99")?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99-ask]");
    if (!btn || !asking) return;
    const a = btn.dataset.ut99Ask;
    asking.answer(a === "backup" ? true : a === "without" ? false : null);
  });
}
