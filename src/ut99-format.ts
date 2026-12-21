// ---- UT99 tab: text helpers shared by its files ----------------------------

// Text made safe to put into HTML, in an element or an attribute.
export function escape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

// Same units as the UT4 download bars: GB for the big files, MB below that.
export function size(bytes: number): string {
  if (bytes < 1e6) return bytes < 1000 ? `${bytes} B` : `${(bytes / 1000).toFixed(1)} KB`;
  return bytes >= 1e9 ? `${(bytes / 1e9).toFixed(2)} GB` : `${(bytes / 1e6).toFixed(1)} MB`;
}

// An RFC 3339 time as the tab says it: "2026-12-20 19:16", local time,
// with seconds ("19:16:05") when `seconds`; the text as sent when it isn't
// a time.
export function when(at: string, seconds = false): string {
  const d = new Date(at);
  if (Number.isNaN(d.getTime())) return at;
  const two = (n: number) => String(n).padStart(2, "0");
  const day = `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())}`;
  const time = `${two(d.getHours())}:${two(d.getMinutes())}${seconds ? `:${two(d.getSeconds())}` : ""}`;
  return `${day} ${time}`;
}

// How times are said next to the times `ats`: as [`when`] says them, with
// seconds for a time that another one shares its minute with, so no two of
// them read the same.
export function datesFor(ats: readonly string[]): (at: string) => string {
  const instants = new Map<string, Set<number>>();
  for (const at of ats) {
    const t = new Date(at).getTime();
    if (Number.isNaN(t)) continue;
    const minute = when(at);
    instants.set(minute, (instants.get(minute) ?? new Set()).add(t));
  }
  return (at) => when(at, (instants.get(when(at))?.size ?? 0) > 1);
}

// A command's error as a sentence: the backend's text, or the `message` of
// a refusal sent as an object ({ kind, message }).
export function errorText(err: unknown): string {
  return typeof err === "object" && err !== null && "message" in err ? String(err.message) : String(err);
}
