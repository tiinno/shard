/** Bounded query history kept in localStorage: SQL text and outcome only, never result rows. */
export type HistoryEntry = { conn: string; sql: string; at: number; status: "ok" | "error" | "stopped"; detail: string };

const KEY = "dbcraft.history";
const MAX = 200;
/** Longer SQL (a pasted dump) is not kept: localStorage holds only a few MB. */
const MAX_SQL = 100_000;

export function loadHistory(): HistoryEntry[] {
  try {
    return JSON.parse(localStorage.getItem(KEY) ?? "[]");
  } catch {
    return [];
  }
}

export function addHistory(e: HistoryEntry): HistoryEntry[] {
  // Re-running the same SQL moves it to the top instead of duplicating it.
  const old = loadHistory().filter((h) => !(h.conn === e.conn && h.sql === e.sql));
  if (e.sql.length > MAX_SQL) return old;
  // Storage full: drop the oldest half until it fits; never fail the query over its history.
  for (let all = [e, ...old].slice(0, MAX); all.length; all = all.slice(0, all.length >> 1)) {
    try {
      localStorage.setItem(KEY, JSON.stringify(all));
    } catch {
      continue;
    }
    window.dispatchEvent(new Event("dbcraft-history"));
    return all;
  }
  return old;
}

export function ago(at: number): string {
  const s = Math.round((Date.now() - at) / 1000);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.round(s / 60)} min ago`;
  if (s < 86400) return `${Math.round(s / 3600)} h ago`;
  return new Date(at).toLocaleDateString();
}
