/** A statement's span in the editor text. */
export type Span = { from: number; to: number; text: string };

/**
 * Split SQL into statements on top-level `;`, skipping semicolons inside
 * '…' / "…" strings, -- and /* *\/ comments, and Postgres $tag$…$tag$ bodies.
 */
export function splitStatements(sql: string): Span[] {
  const spans: Span[] = [];
  let start = 0;
  let i = 0;
  // CREATE TRIGGER/FUNCTION/PROCEDURE may hold `;` inside BEGIN ... END (as backup/split.rs does).
  let words: string[] = [];
  let depth = 0;
  const hasBody = () => words[0] === "CREATE" && words.some((w) => w === "TRIGGER" || w === "FUNCTION" || w === "PROCEDURE");
  const push = (end: number) => {
    const raw = sql.slice(start, end);
    const lead = raw.length - raw.trimStart().length;
    const text = raw.trim();
    if (text) spans.push({ from: start + lead, to: start + lead + text.length, text });
    words = [];
    depth = 0;
  };
  while (i < sql.length) {
    const c = sql[i];
    const word = /^[A-Za-z_]\w*/.exec(sql.slice(i, i + 64));
    if (word && !/\w/.test(sql[i - 1] ?? "")) {
      const w = word[0].toUpperCase();
      if (words.length < 6) words.push(w);
      if (hasBody()) {
        if (w === "BEGIN" || w === "CASE") depth++;
        // MySQL closes IF/LOOP/WHILE/REPEAT with END too; only BEGIN and CASE were counted.
        else if (w === "END" && !/^\s+(if|loop|while|repeat)\b/i.test(sql.slice(i + 3, i + 20))) depth--;
      }
      i += word[0].length;
    } else if (c === "'" || c === '"') {
      i++;
      while (i < sql.length) {
        if (sql[i] === c && sql[i + 1] === c) i += 2; // escaped quote
        else if (sql[i] === c) break;
        else i++;
      }
      i++;
    } else if (c === "-" && sql[i + 1] === "-") {
      while (i < sql.length && sql[i] !== "\n") i++;
    } else if (c === "/" && sql[i + 1] === "*") {
      const end = sql.indexOf("*/", i + 2);
      i = end < 0 ? sql.length : end + 2;
    } else if (c === "$") {
      const tag = /^\$[A-Za-z_]*\$/.exec(sql.slice(i));
      if (tag) {
        const end = sql.indexOf(tag[0], i + tag[0].length);
        i = end < 0 ? sql.length : end + tag[0].length;
      } else i++;
    } else if (c === ";" && depth > 0) {
      i++;
    } else if (c === ";") {
      push(i + 1);
      start = ++i;
    } else i++;
  }
  push(sql.length);
  return spans;
}

/** The statement the cursor is in or right after (cursor in trailing blank space counts for the previous one). */
export function statementAt(sql: string, pos: number): Span | null {
  const spans = splitStatements(sql);
  let best: Span | null = null;
  for (const s of spans) {
    if (s.from <= pos) best = s;
    if (pos <= s.to) break;
  }
  return best ?? spans[0] ?? null;
}

/** Statements that start or end a transaction themselves (BEGIN, COMMIT, ROLLBACK, END…), as their first word. */
function controls(sql: string): string[] {
  const found: string[] = [];
  for (const { text } of splitStatements(sql)) {
    const body = text.replace(/^(\s+|--[^\n]*(\n|$)|\/\*[\s\S]*?\*\/)*/, "");
    if (/^(begin|commit|end|abort|start\s+transaction|rollback(?!\s+(work\s+|transaction\s+)?to\b))\b/i.test(body)) found.push(body.split(/[\s;]/)[0].toUpperCase());
  }
  return found;
}

/** The first statement that starts or ends a transaction itself, if any. */
export function transactionControl(sql: string): string | null {
  return controls(sql)[0] ?? null;
}

/** The script opens a transaction it does not close: in auto-commit mode its connection closes afterwards and rolls it back. */
export function leavesTransactionOpen(sql: string): boolean {
  const found = controls(sql);
  const last = found[found.length - 1];
  return last === "BEGIN" || last === "START";
}
