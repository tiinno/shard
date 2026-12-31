import type { Column, Page, Row } from "./api";

export type ResultSet = { set: number; columns: Column[]; rows: Row[]; truncated: boolean };

/** Adds a page to the result sets of a run, in statement order, and returns the set it belongs to. */
export function addPage(sets: ResultSet[], page: Page): ResultSet | undefined {
  if (page.set === null) return;
  let r = sets.find((s) => s.set === page.set);
  if (!r) {
    r = { set: page.set, columns: [], rows: [], truncated: false };
    sets.push(r);
    sets.sort((a, b) => a.set - b.set);
  }
  if (!r.columns.length) r.columns = page.columns;
  for (const row of page.rows) r.rows.push(row);
  r.truncated ||= page.truncated;
  return r;
}
