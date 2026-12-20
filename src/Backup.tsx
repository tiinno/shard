import { confirm } from "@tauri-apps/plugin-dialog";
import { useEffect, useRef, useState } from "react";
import { api, BackupHeader, ConnConfig, Content, Progress, RestoreMode, Summary } from "./api";
import { EnvTag } from "./env";
import { Modal } from "./Modal";

const CONTENT: { value: Content; label: string; hint: string }[] = [
  { value: "all", label: "Structure + data", hint: "everything" },
  { value: "schema_only", label: "Structure only", hint: "no rows" },
  { value: "data_only", label: "Data only", hint: "rows into existing tables" },
];

const size = (n: number) => (n < 1024 ? `${n} B` : n < 1 << 20 ? `${(n / 1024).toFixed(1)} KB` : `${(n / (1 << 20)).toFixed(1)} MB`);
const base = (path: string) => path.split(/[\\/]/).pop() ?? path;
const dbName = (c: ConnConfig) => ("url" in c ? decodeURIComponent(new URL(c.url).pathname.slice(1)) || c.kind : base(c.path));
const stamp = (d = new Date()) => {
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}`;
};

type Run = { state: "idle" } | { state: "running"; progress?: Progress } | { state: "done"; message: string; warnings: string[] } | { state: "error"; message: string };

/** Runs one backup or restore job at a time, with progress and cancel. */
function useJob() {
  const [run, setRun] = useState<Run>({ state: "idle" });
  const job = useRef(0);
  const start = async (f: (job: number, on: (p: Progress) => void) => Promise<{ message: string; summary: Summary }>) => {
    job.current = Math.floor(Math.random() * 2 ** 31);
    setRun({ state: "running" });
    try {
      const { message, summary } = await f(job.current, (progress) => setRun({ state: "running", progress }));
      setRun({ state: "done", message, warnings: summary.warnings });
    } catch (e) {
      setRun({ state: "error", message: String(e) === "cancelled" ? "Cancelled. Nothing was changed." : String(e) });
    }
  };
  return { run, start, cancel: () => api.cancelJob(job.current), busy: run.state === "running" };
}

function JobStatus({ run }: { run: Run }) {
  if (run.state === "running") {
    const p = run.progress;
    return (
      <div className="job" role="status">
        <progress max={p?.total || 1} value={p?.done ?? 0} />
        <span className="muted small">{p ? p.label : "Starting…"}</span>
      </div>
    );
  }
  if (run.state === "error") return <pre className="error">✗ {run.message}</pre>;
  if (run.state === "done")
    return (
      <>
        <div className="ok" role="status">✓ {run.message}</div>
        {run.warnings.length > 0 && (
          <ul className="warnings">
            {run.warnings.map((w) => (
              <li key={w}>{w}</li>
            ))}
          </ul>
        )}
      </>
    );
  return null;
}

function Title({ verb, conn }: { verb: string; conn: ConnConfig }) {
  return (
    <>
      {verb}
      <span className="modal-conn">
        <EnvTag env={conn.env} badge={false} />
        {conn.name}
      </span>
    </>
  );
}

export function BackupDialog({ conn, onClose }: { conn: ConnConfig; onClose: () => void }) {
  const [schemas, setSchemas] = useState<string[]>();
  const [checked, setChecked] = useState<Set<string>>(new Set());
  const [tables, setTables] = useState<Record<string, string[]>>({});
  const [open, setOpen] = useState<string>();
  // Schemas narrowed to some tables; a schema not in here means all of its tables.
  const [picked, setPicked] = useState<Record<string, Set<string>>>({});
  const [content, setContent] = useState<Content>("all");
  const [error, setError] = useState("");
  const { run, start, cancel, busy } = useJob();

  useEffect(() => {
    api.schemas(conn.id).then(
      (all) => {
        const s = conn.kind === "sqlite" ? all.filter((x) => x === "main") : all;
        setSchemas(s);
        // MySQL lists every database on the server; start from the one the connection is for.
        const own = conn.kind === "mysql" && s.includes(dbName(conn)) ? [dbName(conn)] : s;
        setChecked(new Set(own));
      },
      (e) => (setSchemas([]), setError(String(e))),
    );
  }, [conn]);

  const loadTables = async (s: string) => tables[s] ?? (await api.tables(conn.id, s).then((t) => (setTables((x) => ({ ...x, [s]: t })), t)));
  const toggleSchema = (s: string) => {
    const next = new Set(checked);
    next.has(s) ? next.delete(s) : next.add(s);
    setChecked(next);
    // Ticking a schema whose tables were all unticked brings them back.
    if (next.has(s) && picked[s]?.size === 0) {
      const { [s]: _, ...rest } = picked;
      setPicked(rest);
    }
  };
  const toggleTable = (s: string, t: string) => {
    const set = new Set(picked[s] ?? tables[s]);
    set.has(t) ? set.delete(t) : set.add(t);
    const rest = { ...picked };
    if (set.size === tables[s].length) delete rest[s];
    else rest[s] = set;
    setPicked(rest);
  };

  const allTables = (s: string, on: boolean) => {
    const rest = { ...picked };
    if (on) delete rest[s];
    else rest[s] = new Set();
    setPicked(rest);
  };
  const allOrNone = (all: () => void, none: () => void) => (
    <span className="all-none">
      <button className="link" disabled={busy} onClick={all}>All</button>·<button className="link" disabled={busy} onClick={none}>None</button>
    </span>
  );

  const chosen = [...checked].filter((s) => !picked[s] || picked[s].size > 0);
  const backup = async () => {
    const path = await api.pickFile(true, "SQL", ["sql"], `${dbName(conn).replace(/\.\w+$/, "")}-${stamp()}.sql`);
    if (!path) return;
    start(async (job, on) => {
      const narrowed = chosen.some((s) => picked[s]);
      const pairs = narrowed ? (await Promise.all(chosen.map(async (s) => [...(picked[s] ?? (await loadTables(s)))].map((t) => [s, t] as [string, string])))).flat() : null;
      const summary = await api.backup(conn.id, path, { schemas: chosen, tables: pairs, content }, job, on);
      return { summary, message: `Saved ${size(summary.bytes)} to ${path}` };
    });
  };

  return (
    <Modal title={<Title verb="Back up" conn={conn} />} onClose={busy ? () => {} : onClose}>
      <fieldset>
        <legend>What to include</legend>
        <div className="seg three" role="radiogroup" aria-label="Content">
          {CONTENT.map((c) => (
            <button key={c.value} role="radio" aria-checked={content === c.value} disabled={busy} onClick={() => setContent(c.value)}>
              <b>{c.label}</b> <span className="muted small">{c.hint}</span>
            </button>
          ))}
        </div>
      </fieldset>
      <fieldset>
        <legend>
          {{ postgres: "Schemas and tables", mysql: "Databases and tables", sqlite: "Tables" }[conn.kind]}
          {conn.kind !== "sqlite" && (schemas?.length ?? 0) > 1 && allOrNone(() => {
            // All means every table too: a schema narrowed to none would stay out of the backup.
            setChecked(new Set(schemas));
            setPicked(Object.fromEntries(Object.entries(picked).filter(([, t]) => t.size > 0)));
          }, () => setChecked(new Set()))}
        </legend>
        {!schemas && <span className="muted">Loading…</span>}
        {error && <pre className="error">{error}</pre>}
        <ul className="pick">
          {schemas?.map((s) => (
            <li key={s}>
              <div className="pick-row">
                {conn.kind !== "sqlite" ? (
                  <label className="check">
                    <input type="checkbox" checked={checked.has(s)} disabled={busy} onChange={() => toggleSchema(s)} /> {s}
                  </label>
                ) : (
                  <span>Database file</span>
                )}
                <button
                  className="link"
                  disabled={busy || !checked.has(s)}
                  aria-expanded={open === s}
                  onClick={async () => (open === s ? setOpen(undefined) : (await loadTables(s), setOpen(s)))}
                >
                  {picked[s] ? `${picked[s].size} of ${tables[s].length} tables` : "all tables"} {open === s ? "▴" : "▾"}
                </button>
              </div>
              {open === s && checked.has(s) && (
                <ul className="pick-tables">
                  {!!tables[s]?.length && <li className="pick-all">{allOrNone(() => allTables(s, true), () => allTables(s, false))}</li>}
                  {tables[s]?.length === 0 && <li className="muted">No tables</li>}
                  {tables[s]?.map((t) => (
                    <li key={t}>
                      <label className="check">
                        <input type="checkbox" checked={!picked[s] || picked[s].has(t)} disabled={busy} onChange={() => toggleTable(s, t)} /> {t}
                      </label>
                    </li>
                  ))}
                </ul>
              )}
            </li>
          ))}
        </ul>
        <span className="muted small">
          Saved as a plain .sql file.{" "}
          {{
            postgres: "Data uses COPY blocks, so psql can load it too. Owners and grants are not included.",
            mysql: "The mysql client can load it too. Definers, grants and events are not included.",
            sqlite: "The sqlite3 shell can load it too.",
          }[conn.kind]}
        </span>
      </fieldset>
      <JobStatus run={run} />
      <div className="actions">
        {busy ? (
          <button onClick={cancel}>Cancel backup</button>
        ) : (
          <>
            <button onClick={onClose}>{run.state === "done" ? "Close" : "Cancel"}</button>
            <button className="primary" disabled={!schemas || chosen.length === 0} onClick={backup}>
              Back up…
            </button>
          </>
        )}
      </div>
    </Modal>
  );
}

const CONTENT_LABEL: Record<Content, string> = { all: "structure + data", schema_only: "structure only", data_only: "data only" };

export function RestoreDialog(props: {
  conn: ConnConfig;
  onClose: () => void;
  /** Close the connection's tabs before Replace; false when the user keeps them. */
  onBeforeReplace: () => Promise<boolean>;
  onDone: (added: ConnConfig | null) => void;
}) {
  const { conn } = props;
  const [file, setFile] = useState<string>();
  const [header, setHeader] = useState<BackupHeader | null>();
  const [mode, setMode] = useState<RestoreMode["mode"]>("new");
  const [name, setName] = useState(conn.kind !== "sqlite" ? `${dbName(conn)}_restored` : "");
  const [add, setAdd] = useState(true);
  const [typed, setTyped] = useState("");
  const { run, start, cancel, busy } = useJob();
  const db = dbName(conn);

  const choose = async () => {
    const path = await api.pickFile(false, "SQL", ["sql"]);
    if (!path) return;
    const h = await api.backupInfo(path).catch(() => null);
    setFile(path);
    setHeader(h);
    if (h?.content === "data_only") setMode("into");
  };
  const wrongKind = header && header.dialect !== conn.kind;
  // MySQL cannot roll back DDL, so a failed replace would lose the original.
  const canReplace = conn.kind !== "mysql" && !!header && header.whole && header.content !== "data_only";
  const prodOk = mode !== "replace" || conn.env !== "prod" || typed === db;
  const ready = !!file && !wrongKind && (mode !== "new" || name.trim() !== "") && (mode !== "replace" || canReplace) && prodOk;

  const restore = async () => {
    if (mode === "replace") {
      const what = conn.kind === "postgres" ? `schemas ${header!.schemas.join(", ")} in "${db}" are dropped` : `"${db}" is replaced`;
      if (conn.env !== "prod" && !(await confirm(`Replace: ${what}, then the backup is loaded. If anything fails, nothing changes. Continue?`))) return;
      if (!(await props.onBeforeReplace())) return;
    } else if (mode === "into" && conn.env === "prod" && !(await confirm(`Run this file against PROD database "${db}"?`))) return;
    const m: RestoreMode = mode === "new" ? { mode, name } : { mode };
    start(async (job, on) => {
      const { summary, added } = await api.restore(conn.id, file!, m, add, job, on);
      props.onDone(added);
      const where = mode === "new" ? `new ${conn.kind !== "sqlite" ? "database" : "file"} "${conn.kind !== "sqlite" ? name : base(name)}"` : `"${db}"`;
      return { summary, message: `Restored into ${where}${added ? `, added to connections as "${added.name}"` : ""}` };
    });
  };

  const modes: { value: RestoreMode["mode"]; label: string; hint: string; disabled?: boolean }[] = [
    { value: "new", label: conn.kind !== "sqlite" ? "New database" : "New file", hint: "safest" },
    { value: "into", label: `Run into ${db}`, hint: "adds to what is there" },
    { value: "replace", label: `Replace ${db}`, hint: conn.kind === "mysql" ? "not for MySQL" : canReplace ? "drops first" : "needs a full Shard backup", disabled: !canReplace },
  ];

  return (
    <Modal title={<Title verb="Restore" conn={conn} />} onClose={busy ? () => {} : props.onClose}>
      <label>
        Backup file
        <div className="file-row">
          <input readOnly className="mono" value={file ?? ""} placeholder="No file chosen" />
          <button disabled={busy} onClick={choose}>
            Choose…
          </button>
        </div>
        {file && (
          <span className={wrongKind ? "error small" : "muted small"}>
            {header
              ? wrongKind
                ? `This is a ${header.dialect} backup; restore it into a ${header.dialect} connection.`
                : `Shard backup · ${header.dialect === "sqlite" ? "" : `${header.dialect === "mysql" ? "databases" : "schemas"} ${header.schemas.join(", ")} · `}${CONTENT_LABEL[header.content]}${header.whole ? "" : " · picked tables"}`
              : "SQL script (pg_dump plain format, mysqldump and sqlite3 .dump work too)"}
          </span>
        )}
      </label>
      <fieldset>
        <legend>Restore to</legend>
        <div className="seg three" role="radiogroup" aria-label="Restore to">
          {modes.map((m) => (
            <button
              key={m.value}
              role="radio"
              aria-checked={mode === m.value}
              className={m.value === "replace" && mode === "replace" ? "danger" : undefined}
              disabled={busy || m.disabled}
              onClick={() => setMode(m.value)}
            >
              <b>{m.label}</b> <span className="muted small">{m.hint}</span>
            </button>
          ))}
        </div>
      </fieldset>
      {mode === "new" &&
        (conn.kind !== "sqlite" ? (
          <label>
            Database name <span className="muted">· created on the same server</span>
            <input className="mono" value={name} disabled={busy} onChange={(e) => setName(e.target.value)} />
          </label>
        ) : (
          <label>
            New database file
            <div className="file-row">
              <input readOnly className="mono" value={name} placeholder="No file chosen" />
              <button disabled={busy} onClick={async () => setName((await api.pickFile(true, "SQLite", ["db", "sqlite", "sqlite3"], `${db.replace(/\.\w+$/, "")}-restored.db`)) ?? name)}>
                Choose…
              </button>
            </div>
          </label>
        ))}
      {mode === "new" && (
        <label className="check">
          <input type="checkbox" checked={add} disabled={busy} onChange={(e) => setAdd(e.target.checked)} /> Add it to connections
        </label>
      )}
      {mode === "replace" && conn.env === "prod" && (
        <label>
          <span>
            This is <b className="prod-text">PROD</b>. Type <b className="mono">{db}</b> to confirm
          </span>
          <input className="mono" value={typed} disabled={busy} onChange={(e) => setTyped(e.target.value)} />
        </label>
      )}
      <span className="muted small">
        {conn.kind === "mysql"
          ? "MySQL saves each statement as it runs. If a restore into a new database fails or you cancel, that database is dropped; run into an existing one, what already ran stays."
          : "The whole file runs in one transaction: if any statement fails or you cancel, nothing changes."}
      </span>
      <JobStatus run={run} />
      <div className="actions">
        {busy ? (
          <button onClick={cancel}>Cancel restore</button>
        ) : (
          <>
            <button onClick={props.onClose}>{run.state === "done" ? "Close" : "Cancel"}</button>
            <button className={mode === "replace" ? "danger-solid" : "primary"} disabled={!ready} onClick={restore}>
              {mode === "replace" ? "Replace" : "Restore"}
            </button>
          </>
        )}
      </div>
    </Modal>
  );
}
