import { useCallback, useEffect, useState } from "react";
import { api, Column, ColumnInfo, Row } from "./api";
import { Grid } from "./Grid";

const LIMIT = 200;

type Props = { connId: string; schema: string; table: string };

export function TableTab({ connId, schema, table }: Props) {
  const [info, setInfo] = useState<ColumnInfo[]>([]);
  const [columns, setColumns] = useState<Column[]>([]);
  const [rows, setRows] = useState<Row[]>([]);
  const [offset, setOffset] = useState(0);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [pending, setPending] = useState<string | null>(null);

  const load = useCallback(async () => {
    setError("");
    try {
      const page = await api.tablePage(connId, schema, table, LIMIT, offset);
      setColumns(page.columns);
      setRows(page.rows);
    } catch (e) {
      setError(String(e));
    }
  }, [connId, schema, table, offset]);

  useEffect(() => {
    api.columns(connId, schema, table).then(setInfo, (e) => setError(String(e)));
  }, [connId, schema, table]);
  useEffect(() => {
    load();
  }, [load]);

  const pk = info.filter((c) => c.primary_key).map((c) => c.name);
  // Edits are only safe when every key column is present in the result.
  const editable = pk.length > 0 && pk.every((k) => columns.some((c) => c.name === k));

  const onEdit = async (row: number, col: number, value: string) => {
    if (rows[row][col] === value) return;
    const key = pk.map((k): [string, string | null] => [k, rows[row][columns.findIndex((c) => c.name === k)]]);
    try {
      setPending(await api.updateSql(connId, schema, table, columns[col].name, value, key));
    } catch (e) {
      setError(String(e));
    }
  };

  const apply = async () => {
    try {
      const n = await api.execute(connId, pending!);
      setNotice(`${n} row(s) updated`);
      setPending(null);
      load();
    } catch (e) {
      setError(String(e));
      setPending(null);
    }
  };

  return (
    <div className="table-tab">
      <div className="toolbar">
        <button onClick={() => setOffset(Math.max(0, offset - LIMIT))} disabled={offset === 0}>
          ◀ Prev
        </button>
        <span className="status">
          rows {rows.length ? offset + 1 : 0}–{offset + rows.length}
        </span>
        <button onClick={() => setOffset(offset + LIMIT)} disabled={rows.length < LIMIT}>
          Next ▶
        </button>
        <button onClick={load}>⟳ Refresh</button>
        <span className="status">
          {editable ? "Double-click a cell to edit" : "Read-only: table has no primary key"} {notice && `· ${notice}`}
        </span>
      </div>
      {error && <pre className="error">{error}</pre>}
      <div className="grid">
        <Grid columns={columns} rows={rows} editable={editable} onEdit={onEdit} />
      </div>
      {pending && (
        <div className="modal-backdrop">
          <div className="modal">
            <h3>Apply this change?</h3>
            <pre className="sql-preview">{pending}</pre>
            <div className="actions">
              <button onClick={() => setPending(null)}>Discard</button>
              <button className="primary" onClick={apply}>
                Apply
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
