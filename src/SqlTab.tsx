import { confirm } from "@tauri-apps/plugin-dialog";
import { useCallback, useEffect, useRef, useState } from "react";
import { KEYS } from "./keys";
import { EditorView, basicSetup } from "codemirror";
import { keymap } from "@codemirror/view";
import { Compartment, Prec } from "@codemirror/state";
import { CompletionContext, CompletionResult } from "@codemirror/autocomplete";
import { oneDark } from "@codemirror/theme-one-dark";
import { MySQL, PostgreSQL, SQLDialect, SQLite, SQLNamespace, sql } from "@codemirror/lang-sql";
import { api, ColumnInfo, ConnConfig } from "./api";
import { CopyCsvButton, Grid, useCsvRef } from "./Grid";
import { addHistory, ago, HistoryEntry, loadHistory } from "./history";
import { addPage, ResultSet } from "./results";
import { leavesTransactionOpen, statementAt, transactionControl } from "./sqlsplit";

const DIALECT: Record<ConnConfig["kind"], SQLDialect> = { postgres: PostgreSQL, mysql: MySQL, sqlite: SQLite };

/** Unqualified table names resolve here: MySQL's is the database named in the URL. */
const defaultSchema = (c: ConnConfig) =>
  c.kind === "postgres" ? "public" : c.kind === "sqlite" ? "main" : decodeURIComponent(new URL(c.url).pathname.slice(1)) || undefined;

const PAGE = 500;
/** Rows kept in memory per result before auto-loading stops; the user can raise it. */
const ROW_LIMIT = 100_000;

/** One array for every render without a result: the grid resets when its columns change. */
const NONE: never[] = [];

type Phase = "idle" | "starting" | "open";

/** `onPending` reports statements run in the open transaction since the last commit or rollback. */
export function SqlTab({ conn, active, onPending }: { conn: ConnConfig; active: boolean; onPending?: (n: number) => void }) {
  const editorHost = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView>();
  const sets = useRef<ResultSet[]>([]);
  /** The result the last page belonged to: once the script is at its last statement, the one that loads on scroll. */
  const loading = useRef<ResultSet>();
  // Every run gets a generation; late replies from an older run are dropped (and their cursors closed).
  const gen = useRef(0);
  const queryId = useRef<number | null>(null);
  const fetching = useRef(false);
  const run = useRef({ sql: "", started: 0, firstMs: 0, totalMs: 0, recorded: false });
  const limit = useRef(ROW_LIMIT);

  const [phase, setPhase] = useState<Phase>("idle");
  const [picked, setPicked] = useState(0);
  const csvRef = useCsvRef();
  const [version, setVersion] = useState(0);
  const current = sets.current.find((s) => s.set === picked) ?? sets.current[0];
  const [status, setStatus] = useState("");
  const [error, setError] = useState("");
  const [capped, setCapped] = useState(false);
  const [showHistory, setShowHistory] = useState(true);
  const [history, setHistory] = useState<HistoryEntry[]>(() => loadHistory());
  const [historyFilter, setHistoryFilter] = useState("");
  // Manual-commit mode: a transaction on its own connection; null = auto-commit.
  const session = useRef<number | null>(null);
  const [inTx, setInTx] = useState(false);
  const [pending, setPendingState] = useState(0);
  const [txBusy, setTxBusy] = useState(false);
  const setPending = (n: number) => {
    setPendingState(n);
    onPending?.(n);
  };

  const record = (s: HistoryEntry["status"], detail: string) => {
    if (run.current.recorded) return;
    run.current.recorded = true;
    setHistory(addHistory({ conn: conn.id, sql: run.current.sql, at: Date.now(), status: s, detail }));
  };

  const keptRows = () => sets.current.reduce((n, s) => n + s.rows.length, 0);

  const describe = (done: boolean, affected: number) => {
    const loaded = loading.current?.rows.length ?? 0;
    const n = loaded.toLocaleString();
    // Without the time spent looking at the last result before loading more of it.
    const total = (run.current.totalMs ||= Math.round(performance.now() - run.current.started));
    if (!loading.current) return `${affected.toLocaleString()} row(s) affected · ${total} ms`;
    if (!done && loaded >= limit.current) return `${n} rows kept (limit) · more available`;
    const changed = affected ? ` · ${affected.toLocaleString()} row(s) affected` : "";
    if (sets.current.length > 1)
      return `${sets.current.length} results${done ? `${changed} · ${total} ms` : " · last one has more, scroll to load"}`;
    return `${n} row(s)${done ? "" : " · more available, scroll to load"}${changed} · first rows ${run.current.firstMs} ms`;
  };

  const pull = useCallback(async () => {
    const g = gen.current;
    const id = queryId.current;
    if (id === null || fetching.current) return;
    if ((loading.current?.rows.length ?? 0) >= limit.current) return setCapped(true);
    fetching.current = true;
    try {
      // A script only goes on while it is read, so do not wait for scrolling before its last result.
      for (;;) {
        const page = await api.fetchMore(id, PAGE);
        if (g !== gen.current) return;
        if (!run.current.firstMs) run.current.firstMs = Math.round(performance.now() - run.current.started);
        if (!sets.current.length && page.set !== null) setPicked(page.set);
        loading.current = addPage(sets.current, page) ?? loading.current;
        setVersion((v) => v + 1);
        if (page.more) {
          setStatus(`Running the script · ${sets.current.length} result(s) so far`);
          continue;
        }
        if (page.done) {
          queryId.current = null;
          setPhase("idle");
        }
        setCapped(!page.done && (loading.current?.rows.length ?? 0) >= limit.current);
        setStatus(describe(page.done, page.rows_affected));
        const n = sets.current.length;
        record("ok", n > 1 ? `${n} results` : n ? `${keptRows()}${page.done ? "" : "+"} rows` : `${page.rows_affected} affected`);
        break;
      }
    } catch (e) {
      if (g !== gen.current) return;
      queryId.current = null;
      setPhase("idle");
      setError(String(e));
      setStatus("");
      run.current.recorded = false; // an error after the first page replaces its "ok" entry
      record("error", String(e).split("\n")[0]);
    } finally {
      if (g === gen.current) fetching.current = false;
    }
  }, [conn.id]);

  const start = useCallback(
    async (text: string) => {
      text = text.trim();
      if (!text) return;
      const control = session.current !== null && transactionControl(text);
      if (control) return setError(`${control} is not run in transaction mode: use the Commit and Rollback buttons.`);
      if (session.current === null && leavesTransactionOpen(text))
        return setError("This script opens a transaction without COMMIT; auto-commit closes the connection after each run, which would roll it back. Turn on transaction mode, or end the script with COMMIT.");
      const g = ++gen.current;
      if (queryId.current !== null) api.closeQuery(queryId.current).catch(() => {});
      queryId.current = null;
      fetching.current = false;
      limit.current = ROW_LIMIT;
      sets.current = [];
      loading.current = undefined;
      run.current = { sql: text, started: performance.now(), firstMs: 0, totalMs: 0, recorded: false };
      setVersion((v) => v + 1);
      setError("");
      setCapped(false);
      setStatus("Running…");
      setPhase("starting");
      try {
        const inSession = session.current;
        const id = await api.runQuery(conn.id, text, inSession ?? undefined);
        if (inSession !== null && inSession === session.current) setPending(pendingRef.current + 1);
        if (g !== gen.current) return void api.closeQuery(id).catch(() => {}); // stopped or superseded meanwhile
        queryId.current = id;
        setPhase("open");
        await pull();
      } catch (e) {
        if (g !== gen.current) return;
        setPhase("idle");
        setError(String(e));
        setStatus("");
        record("error", String(e).split("\n")[0]);
      }
    },
    [conn.id, pull],
  );

  const pendingRef = useRef(0);
  pendingRef.current = pending;

  /** Commit, roll back, or leave the transaction. A statement still streaming is stopped first. */
  const txAction = async (kind: "commit" | "rollback" | "begin" | "end") => {
    if (queryId.current !== null) stop();
    setTxBusy(true);
    setError("");
    const s = session.current;
    try {
      if (kind === "begin") {
        session.current = await api.beginSession(conn.id);
        setInTx(true);
      } else if (s !== null && kind === "commit") {
        await api.commitSession(s);
        setStatus("Committed");
      } else if (s !== null && kind === "rollback") {
        try {
          await api.rollbackSession(s);
        } catch {
          // The connection is in an unknown state (e.g. a stopped SQLite statement): start over.
          await api.endSession(s);
          session.current = await api.beginSession(conn.id);
        }
        setStatus("Rolled back");
      } else if (s !== null && kind === "end") {
        session.current = null;
        setInTx(false);
        await api.endSession(s);
      }
      if (kind !== "begin") setPending(0);
    } catch (e) {
      setError(String(e));
    } finally {
      setTxBusy(false);
    }
  };
  const toggleAutoCommit = async () => {
    if (!inTx) return txAction("begin");
    if (pending && !(await confirm(`Roll back ${pending} uncommitted statement(s) and return to auto-commit?`))) return;
    txAction("end");
  };

  /** Stop the statement but keep the rows already shown. */
  const stop = useCallback(() => {
    const id = queryId.current;
    gen.current++;
    queryId.current = null;
    fetching.current = false;
    setPhase("idle");
    setCapped(false);
    setStatus(`Stopped · ${keptRows().toLocaleString()} row(s) kept`);
    record("stopped", `stopped after ${((performance.now() - run.current.started) / 1000).toFixed(1)} s`);
    if (id !== null) api.closeQuery(id).catch((e) => setError(String(e)));
  }, []);

  const runStatement = () => {
    const v = view.current!;
    const sel = v.state.selection.main;
    if (!sel.empty) return start(v.state.sliceDoc(sel.from, sel.to));
    const stmt = statementAt(v.state.doc.toString(), sel.head);
    if (stmt) {
      v.dispatch({ selection: { anchor: stmt.from, head: stmt.to } }); // show what runs
      start(stmt.text);
    }
  };
  const runScript = () => start(view.current!.state.doc.toString());

  const actions = useRef({ runStatement, runScript, stop });
  actions.current = { runStatement, runScript, stop };

  // Schema-aware completion: tables up front (cheap), columns fetched per table on first use.
  const completion = useRef(new Compartment());
  useEffect(() => {
    let cancelled = false;
    const cols = new Map<string, Promise<ColumnInfo[]>>();
    const tables: { schema: string; table: string }[] = [];
    const columnsOf = (schema: string, table: string) => {
      const k = `${schema}.${table}`;
      if (!cols.has(k)) cols.set(k, api.columns(conn.id, schema, table).catch(() => []));
      return cols.get(k)!;
    };
    const columnSource = async (ctx: CompletionContext): Promise<CompletionResult | null> => {
      const before = ctx.matchBefore(/(?:[\w"]+\.)?\w*$/);
      if (!before || (before.from === before.to && !ctx.explicit)) return null;
      const [qual, word] = before.text.includes(".") ? before.text.split(".") : ["", before.text];
      const doc = ctx.state.doc.toString();
      // Tables referenced in FROM/JOIN, with optional aliases (shortcut: no subquery scoping).
      const refs: { schema: string; table: string; alias: string }[] = [];
      for (const m of doc.matchAll(/\b(?:from|join|update|into)\s+(?:"?(\w+)"?\.)?"?(\w+)"?(?:\s+(?:as\s+)?(?!where|join|on|group|order|limit|set|left|right|inner|outer|cross)(\w+))?/gi)) {
        const t = tables.find((x) => x.table === m[2] && (!m[1] || x.schema === m[1]));
        if (t) refs.push({ ...t, alias: m[3] ?? t.table });
      }
      const q = qual.replace(/"/g, "");
      const targets = q ? refs.filter((r) => r.alias === q || r.table === q) : refs;
      if (!targets.length) return null;
      const lists = await Promise.all(targets.map((t) => columnsOf(t.schema, t.table)));
      return {
        from: before.to - word.length,
        options: lists.flatMap((l, i) =>
          l.map((c) => ({ label: c.name, type: "property", detail: `${c.data_type} · ${targets[i].alias}`, boost: 1 })),
        ),
      };
    };
    (async () => {
      try {
        const schemas = (await api.schemas(conn.id)).slice(0, 30);
        const ns: Record<string, SQLNamespace> = {};
        for (const s of schemas) {
          const ts = await api.tables(conn.id, s);
          ns[s] = Object.fromEntries(ts.map((t) => [t, []]));
          tables.push(...ts.map((table) => ({ schema: s, table })));
        }
        if (cancelled || !view.current) return;
        const lang = sql({ dialect: DIALECT[conn.kind], schema: ns, defaultSchema: defaultSchema(conn) });
        view.current.dispatch({
          effects: completion.current.reconfigure([lang, lang.language.data.of({ autocomplete: columnSource })]),
        });
      } catch {
        // Completion is optional; the editor works without it.
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [conn.id, conn.kind]);

  useEffect(() => {
    view.current = new EditorView({
      doc: "SELECT 1;\n",
      parent: editorHost.current!,
      extensions: [
        basicSetup,
        oneDark,
        completion.current.of(sql({ dialect: DIALECT[conn.kind] })),
        Prec.highest(
          keymap.of([
            { key: "Mod-Enter", run: () => (actions.current.runStatement(), true) },
            { key: "Shift-Mod-Enter", run: () => (actions.current.runScript(), true) },
            { key: "Mod-.", run: () => (actions.current.stop(), true) },
          ]),
        ),
      ],
    });
    view.current.focus();
    const sync = () => setHistory(loadHistory());
    window.addEventListener("dbcraft-history", sync);
    return () => {
      window.removeEventListener("dbcraft-history", sync);
      view.current?.destroy();
      gen.current++;
      if (queryId.current !== null) api.closeQuery(queryId.current).catch(() => {});
      // Closing the tab rolls back; App asks first when work is uncommitted.
      if (session.current !== null) api.endSession(session.current).catch(() => {});
    };
  }, []);

  useEffect(() => {
    if (active) view.current?.focus();
  }, [active]);

  const insert = (text: string) => {
    const v = view.current!;
    const end = v.state.doc.length;
    const pre = end && !v.state.doc.toString().endsWith("\n\n") ? "\n\n" : "";
    v.dispatch({ changes: { from: end, insert: pre + text }, selection: { anchor: end + pre.length, head: end + pre.length + text.length } });
    v.focus();
  };

  const busy = phase !== "idle";
  const shown = history.filter((h) => h.conn === conn.id && h.sql.toLowerCase().includes(historyFilter.toLowerCase()));

  return (
    <div className="sql-tab">
      <div className="sql-main">
        <div className="toolbar">
          <button className="primary" onClick={runStatement} disabled={phase === "starting"} title="Runs the selection, or the statement at the cursor">
            Run statement <kbd>{KEYS.run}</kbd>
          </button>
          <button onClick={runScript} disabled={phase === "starting"} title={`Run the whole editor (${KEYS.script})`}>
            Run script
          </button>
          <button className="danger" onClick={stop} disabled={!busy} title={`Stop (${KEYS.stop})`}>
            Stop
          </button>
          <span className="spacer" />
          <button
            aria-pressed={!inTx}
            onClick={toggleAutoCommit}
            disabled={txBusy}
            title={inTx ? "Manual commit: statements run in one transaction until you commit or roll back" : "Each statement commits on its own. Turn off to work in a transaction."}
          >
            Auto-commit
          </button>
          {inTx && (
            <>
              <button className="primary" onClick={() => txAction("commit")} disabled={txBusy || !pending} title={`${pending} uncommitted statement(s)`} aria-live="polite">
                Commit{pending ? ` (${pending})` : ""}
              </button>
              <button onClick={() => txAction("rollback")} disabled={txBusy || !pending}>
                Rollback
              </button>
            </>
          )}
          {!!current?.columns.length && <CopyCsvButton csvRef={csvRef} />}
          <button aria-pressed={showHistory} onClick={() => setShowHistory(!showHistory)}>
            History
          </button>
        </div>
        <div className="editor" ref={editorHost} />
        <div className="statusbar" aria-live="polite">
          {busy ? <span className="st-run">● {phase === "starting" ? "Running…" : "Fetching"}</span> : error ? <span className="st-err">● Error</span> : status && <span className="st-ok">● Done</span>}
          <span>{status}</span>
          {capped && (
            <button
              onClick={() => {
                limit.current += ROW_LIMIT;
                setCapped(false);
                pull();
              }}
            >
              Keep {ROW_LIMIT.toLocaleString()} more rows
            </button>
          )}
          {current?.truncated && <span>First {current.rows.length.toLocaleString()} rows only. Run this statement alone for all.</span>}
          {phase === "open" && !capped && current === loading.current && (
            <button onClick={pull} disabled={fetching.current}>
              Fetch more
            </button>
          )}
        </div>
        {error && <pre className="error">{error}</pre>}
        {error && sets.current.length > 0 && (
          <div className="error">
            {conn.kind === "postgres"
              ? "The results below were read before the error. PostgreSQL undid what this script changed since its last COMMIT."
              : "The results below were read before the error. Statements before it already ran: outside a transaction, their changes are saved."}
          </div>
        )}
        {sets.current.length > 1 && (
          <div className="results" role="group" aria-label="Results of the script">
            {sets.current.map((s, i) => (
              <button key={s.set} aria-pressed={s === current} onClick={() => setPicked(s.set)}>
                Result {i + 1} <span className="muted">{s.rows.length.toLocaleString()}{s.truncated ? "+" : ""}</span>
              </button>
            ))}
          </div>
        )}
        <div className="grid">
          <Grid
            key={current?.set ?? 0}
            columns={current?.columns ?? NONE}
            rows={current?.rows ?? NONE}
            version={version}
            onNearEnd={phase === "open" && !capped && current === loading.current ? pull : undefined}
            csvRef={csvRef}
          />
        </div>
      </div>
      {showHistory && (
        <aside className="history" aria-label="Query history">
          <div className="history-head">
            <b>History</b>
            <span className="muted">this connection · 200 max</span>
          </div>
          <input aria-label="Search history" placeholder="Search history…" value={historyFilter} onChange={(e) => setHistoryFilter(e.target.value)} />
          <div className="history-list">
            {shown.length === 0 && <div className="muted pad">No queries yet.</div>}
            {shown.map((h) => (
              <button key={h.at + h.sql} className="history-item" onClick={() => insert(h.sql)} title="Add to the editor">
                <code>{h.sql}</code>
                <span className="history-meta">
                  <span className={`st-${h.status === "ok" ? "ok" : h.status === "error" ? "err" : "run"}`}>{h.status}</span>
                  <span>{h.detail} · {ago(h.at)}</span>
                </span>
              </button>
            ))}
          </div>
        </aside>
      )}
    </div>
  );
}
