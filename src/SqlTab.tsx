import { useCallback, useEffect, useRef, useState } from "react";
import { EditorView, basicSetup } from "codemirror";
import { keymap } from "@codemirror/view";
import { Prec } from "@codemirror/state";
import { sql } from "@codemirror/lang-sql";
import { api, Column, Row } from "./api";
import { Grid } from "./Grid";

const PAGE = 500;

export function SqlTab({ connId, initialSql }: { connId: string; initialSql?: string }) {
  const editorHost = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView>();
  const rows = useRef<Row[]>([]);
  const queryId = useRef<number | null>(null);
  const loading = useRef(false);
  const [columns, setColumns] = useState<Column[]>([]);
  const [version, setVersion] = useState(0);
  const [running, setRunning] = useState(false);
  const [done, setDone] = useState(true);
  const [status, setStatus] = useState("");
  const [error, setError] = useState("");

  const pull = useCallback(async () => {
    const id = queryId.current;
    if (id === null || loading.current) return;
    loading.current = true;
    const started = performance.now();
    try {
      const page = await api.fetchMore(id, PAGE);
      if (queryId.current !== id) return; // superseded by a newer run
      if (page.columns.length) setColumns(page.columns);
      rows.current.push(...page.rows);
      setVersion((v) => v + 1);
      setDone(page.done);
      if (page.done) queryId.current = null;
      const ms = Math.round(performance.now() - started);
      setStatus(
        page.columns.length || rows.current.length
          ? `${rows.current.length} row(s)${page.done ? "" : "+ (scroll for more)"} · ${ms} ms`
          : `${page.rows_affected} row(s) affected · ${ms} ms`,
      );
    } catch (e) {
      if (queryId.current === id) {
        queryId.current = null;
        setDone(true);
        setError(String(e));
      }
    } finally {
      // A superseded pull must not reset the state of the run that replaced it.
      if (queryId.current === id || queryId.current === null) {
        loading.current = false;
        setRunning(false);
      }
    }
  }, []);

  const run = useCallback(async () => {
    const v = view.current!;
    const sel = v.state.selection.main;
    const text = (sel.empty ? v.state.doc.toString() : v.state.sliceDoc(sel.from, sel.to)).trim();
    if (!text) return;
    if (queryId.current !== null) api.closeQuery(queryId.current);
    queryId.current = null;
    rows.current = [];
    setColumns([]);
    setVersion((x) => x + 1);
    setError("");
    setStatus("Running…");
    setRunning(true);
    try {
      queryId.current = await api.runQuery(connId, text);
      loading.current = false;
      await pull();
    } catch (e) {
      setError(String(e));
      setStatus("");
      setRunning(false);
    }
  }, [connId, pull]);

  const runRef = useRef(run);
  runRef.current = run;

  useEffect(() => {
    view.current = new EditorView({
      doc: initialSql ?? "",
      parent: editorHost.current!,
      extensions: [
        basicSetup,
        sql(),
        Prec.highest(keymap.of([{ key: "Mod-Enter", run: () => (runRef.current(), true) }])),
      ],
    });
    return () => {
      view.current?.destroy();
      if (queryId.current !== null) api.closeQuery(queryId.current);
    };
  }, []);

  return (
    <div className="sql-tab">
      <div className="editor" ref={editorHost} />
      <div className="toolbar">
        <button onClick={run} disabled={running} title="Run (⌘↵); runs the selection if any">
          ▶ Run
        </button>
        <button onClick={() => queryId.current !== null && api.cancelQuery(queryId.current)} disabled={!running}>
          ■ Cancel
        </button>
        {!done && !running && <button onClick={pull}>Fetch more</button>}
        <span className="status">{status}</span>
      </div>
      {error && <pre className="error">{error}</pre>}
      <div className="grid">
        <Grid columns={columns} rows={rows.current} version={version} onNearEnd={done ? undefined : pull} />
      </div>
    </div>
  );
}
