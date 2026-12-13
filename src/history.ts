/** Bounded query history kept in localStorage: SQL text and outcome only, never result rows. */
export type HistoryEntry = { conn: string; sql: string; at: number; status: "ok" | "error" | "stopped"; detail: string };

const KEY = "dbcraft.history";
const MAX = 200;

export function loadHistory(): HistoryEntry[] {
  try {
    return JSON.parse(localStorage.getItem(KEY) ?? "[]");
  } catch {
    return [];
  }
}

export function addHistory(e: HistoryEntry): HistoryEntry[] {
  // Re-running the same SQL moves it to the top instead of duplicating it.
  const all = [e, ...loadHistory().filter((h) => !(h.conn === e.conn && h.sql === e.sql))].slice(0, MAX);
  localStorage.setItem(KEY, JSON.stringify(all));
  window.dispatchEvent(new Event("dbcraft-history"));
  return all;
}

export function ago(at: number): string {
  const s = Math.round((Date.now() - at) / 1000);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.round(s / 60)} min ago`;
  if (s < 86400) return `${Math.round(s / 3600)} h ago`;
  return new Date(at).toLocaleDateString();
}
