import { useCallback, useEffect, useRef, useState } from "react";
import type { Item } from "@glideapps/glide-data-grid";
import { api, Column, ColumnInfo, ConnConfig, Row } from "./api";
import { EnvTag } from "./env";
import { CopyCsvButton, Grid, useCsvRef } from "./Grid";
import { Modal } from "./Modal";

const LIMIT = 200;

type Pending = { sql: string; row: number; column: string; before: string | null; after: string | null };

export function TableTab({ conn, schema, table }: { conn: ConnConfig; schema: string; table: string }) {
  const [info, setInfo] = useState<ColumnInfo[]>([]);
  const [page, setPage] = useState<{ offset: number; columns: Column[]; rows: Row[] }>({ offset: 0, columns: [], rows: [] });
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [pending, setPending] = useState<Pending | null>(null);
  const [applying, setApplying] = useState(false);
  const [cell, setCell] = useState<Item | null>(null);
  const seq = useRef(0);

  // Rows and the offset they belong to are committed together; a stale reply is ignored.
  const load = useCallback(
    async (offset: number) => {
      const my = ++seq.current;
      setLoading(true);
      setError("");
      try {
        const res = await api.tablePage(conn.id, schema, table, LIMIT, offset);
        if (my === seq.current) setPage({ offset, columns: res.columns, rows: res.rows });
      } catch (e) {
        if (my === seq.current) setError(String(e));
      } finally {
        if (my === seq.current) setLoading(false);
      }
    },
    [conn.id, schema, table],
  );

  useEffect(() => {
    api.columns(conn.id, schema, table).then(setInfo, (e) => setError(String(e)));
    load(0);
  }, [conn.id, schema, table, load]);

  const { offset, columns, rows } = page;
  const csvRef = useCsvRef();
  const pk = info.filter((c) => c.primary_key).map((c) => c.name);
  const pkIdx = pk.map((k) => columns.findIndex((c) => c.name === k));
  const hasKey = pk.length > 0 && pkIdx.every((i) => i >= 0);
  // Rows with a NULL key value can't be targeted uniquely, so they stay read-only.
  const canEdit = useCallback((r: number) => hasKey && !loading && pkIdx.every((i) => rows[r]?.[i] != null), [hasKey, loading, rows, pkIdx.join()]);

  const propose = async (row: number, col: number, value: string | null) => {
    if (!canEdit(row) || rows[row][col] === value) return;
    const key = pk.map((k, n): [string, string | null] => [k, rows[row][pkIdx[n]]]);
    try {
      const sql = await api.updateSql(conn.id, schema, table, columns[col].name, value, key);
      setPending({ sql, row, column: columns[col].name, before: rows[row][col], after: value });
    } catch (e) {
      setError(String(e));
    }
  };

  const apply = async () => {
    if (!pending || applying) return;
    setApplying(true);
    try {
      const n = await api.execute(conn.id, pending.sql);
      setNotice(n === 0 ? "No row updated: it changed or was deleted since it loaded; page reloaded" : `${n} row(s) updated`);
      setPending(null);
      load(offset);
    } catch (e) {
      setError(String(e));
      setPending(null);
    } finally {
      setApplying(false);
    }
  };

  const selCol = cell ? info.find((c) => c.name === columns[cell[0]]?.name) : undefined;
  const canSetNull = !!cell && !!selCol?.nullable && canEdit(cell[1]) && rows[cell[1]]?.[cell[0]] !== null;

  return (
    <div className="table-tab">
      <div className="toolbar">
        <button aria-label="Previous page" onClick={() => load(Math.max(0, offset - LIMIT))} disabled={offset === 0 || loading}>
          ◀
        </button>
        <span className="status">
          rows {rows.length ? offset + 1 : 0}–{offset + rows.length}
        </span>
        <button aria-label="Next page" onClick={() => load(offset + LIMIT)} disabled={rows.length < LIMIT || loading}>
          ▶
        </button>
        <span className="muted">{hasKey ? `ordered by ${pk.join(", ")}` : "read-only: no primary key, row order not guaranteed"}</span>
        <span className="spacer" />
        {notice && <span className="status">{notice}</span>}
        {hasKey && (
          <button onClick={() => cell && propose(cell[1], cell[0], null)} disabled={!canSetNull}>
            Set NULL
          </button>
        )}
        <CopyCsvButton csvRef={csvRef} />
        <button onClick={() => load(offset)} disabled={loading}>
          {loading ? "Loading…" : "Refresh"}
        </button>
      </div>
      {error && <pre className="error">{error}</pre>}
      <div className="grid">
        <Grid columns={columns} rows={rows} canEdit={hasKey ? canEdit : undefined} onEdit={(r, c, v) => propose(r, c, v)} onSelectCell={setCell} csvRef={csvRef} />
      </div>
      {pending && (
        <Modal
          title={
            <>
              Apply 1 change?
              <span className="modal-conn">
                <EnvTag env={conn.env} /> {conn.name}
              </span>
            </>
          }
          onClose={() => !applying && setPending(null)}
        >
          <div className="change">
            <span className="muted">{pending.column}</span>
            <span>
              <del>{pending.before ?? "NULL"}</del> → <ins>{pending.after ?? "NULL"}</ins>
            </span>
          </div>
          <pre className="sql-preview">{pending.sql}</pre>
          <p className="muted small">Should change exactly 1 row. If 0 rows match, the row changed since it loaded and the page reloads.</p>
          <div className="actions">
            <button onClick={() => setPending(null)} disabled={applying} autoFocus>
              Discard
            </button>
            <button className={conn.env === "prod" ? "danger-solid" : "primary"} onClick={apply} disabled={applying}>
              {applying ? "Applying…" : conn.env === "prod" ? "Apply to PROD" : "Apply"}
            </button>
          </div>
        </Modal>
      )}
    </div>
  );
}
