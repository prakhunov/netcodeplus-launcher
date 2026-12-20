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

// A command's error as a sentence: the backend's text, or the `message` of
// a refusal sent as an object ({ kind, message }).
export function errorText(err: unknown): string {
  return typeof err === "object" && err !== null && "message" in err ? String(err.message) : String(err);
}
