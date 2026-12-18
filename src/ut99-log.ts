// ---- UT99 tab: the log file ------------------------------------------------
//
// `invoke` for the UT99 tab's files: the same call, and a command that fails
// is also written to the UT99 log (src-tauri ut99::log), one line with its
// name and error text. The "Open log" row under Advanced options shows the
// file, for a tester to send with a problem report.

import { invoke as tauriInvoke, type InvokeArgs, type InvokeOptions } from "@tauri-apps/api/core";

export async function invoke<T>(command: string, args?: InvokeArgs, options?: InvokeOptions): Promise<T> {
  try {
    return await tauriInvoke<T>(command, args, options);
  } catch (err) {
    // Never in the way of the caller's own handling.
    void tauriInvoke("ut99_log_error", { command, error: String(err) }).catch(() => {});
    throw err;
  }
}

let message = "";
let wired = false;

function escape(value: string): string {
  return value.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
}

function inner(): string {
  return `Send this file when you report a problem.
    <button type="button" class="link-btn" data-ut99-log>Open log</button>${message}`;
}

function redraw(): void {
  const el = document.getElementById("ut99-log");
  if (el) el.innerHTML = inner();
}

// The row for Advanced options.
export function logHtml(): string {
  return `<div class="ut99-advanced-row" id="ut99-log">${inner()}</div>`;
}

async function openLog(): Promise<void> {
  message = "";
  try {
    await invoke("ut99_open_log");
  } catch (err) {
    message = ` <span class="warn">${escape(String(err))}</span>`;
  }
  redraw();
}

// Wires the button. Called once at launcher start.
export function initUt99Log(): void {
  if (wired) return;
  wired = true;
  document.getElementById("view-ut99")?.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-ut99-log]");
    if (!btn || btn.disabled) return;
    void openLog();
  });
}
