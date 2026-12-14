import { createContext, ReactNode, useContext, useEffect, useState } from "react";
import { api, ConnConfig, Env, Target } from "./api";
import { EnvTag } from "./env";
import { Modal } from "./Modal";

type Open = { sql: (c: ConnConfig) => void; table: (c: ConnConfig, schema: string, table: string) => void };

/** A tree item whose children load on first expand; `refresh` reloads them. `expand` shows them without toggling. */
function Node(props: { label: ReactNode; title?: string; load?: () => Promise<ReactNode[]>; onOpen?: () => void; actions?: ReactNode; refreshable?: boolean; expand?: boolean }) {
  const [open, setOpen] = useState(false);
  const [kids, setKids] = useState<ReactNode[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  const fetch = async () => {
    setBusy(true);
    setError("");
    try {
      setKids(await props.load!());
      return true;
    } catch (e) {
      setError(String(e));
      return false;
    } finally {
      setBusy(false);
    }
  };
  useEffect(() => {
    if (props.expand && kids === null && !busy) fetch();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [props.expand]);
  const shown = open || !!props.expand;
  const toggle = async () => {
    if (!props.load) return;
    if (!open && kids === null && !(await fetch())) return;
    setOpen(!open);
  };

  return (
    <li role="treeitem" aria-expanded={props.load ? shown : undefined}>
      <div className="node">
        {props.load ? (
          <button className="caret" aria-label={shown ? "Collapse" : "Expand"} onClick={toggle}>
            {busy ? "…" : shown ? "▾" : "▸"}
          </button>
        ) : (
          <span className="caret" />
        )}
        <button className="label" title={props.title} onClick={props.onOpen ?? toggle} onDoubleClick={props.onOpen ? toggle : undefined}>
          {props.label}
        </button>
        <span className="node-actions">
          {props.refreshable && shown && (
            <button className="icon" aria-label="Refresh" title="Refresh" onClick={fetch}>
              ⟳
            </button>
          )}
          {props.actions}
        </span>
      </div>
      {error && <div className="error small">{error}</div>}
      {shown && kids && <ul role="group">{kids}</ul>}
    </li>
  );
}

const Filter = createContext("");

const useFilter = () => useContext(Filter).trim().toLowerCase();

/** A table row that hides itself when it doesn't match the explorer filter. */
function TableNode(props: Parameters<typeof Node>[0] & { name: string }) {
  const filter = useFilter();
  if (filter && !props.name.toLowerCase().includes(filter)) return null;
  return <Node {...props} />;
}

/**
 * While the filter is set, a schema of an expanded connection fetches its table list,
 * opens itself when a table matches and hides itself when none does. Collapsed
 * connections are left alone, so filtering never opens a database connection.
 */
function SchemaNode({ conn, schema, open }: { conn: ConnConfig; schema: string; open: Open }) {
  const filter = useFilter();
  const [names, setNames] = useState<string[] | null>(null);
  useEffect(() => {
    if (filter && names === null) api.tables(conn.id, schema).then(setNames, () => setNames([]));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [filter]);
  const matches = !!names?.some((t) => t.toLowerCase().includes(filter));
  if (filter && names && !matches) return null;
  return (
    <Node
      refreshable
      label={schema}
      expand={!!filter && matches}
      load={async () => {
        const tables = await api.tables(conn.id, schema);
        setNames(tables);
        return tables.map((t) => (
          <TableNode
            key={t}
            name={t}
            label={t}
            title="Open data (double-click for columns)"
            onOpen={() => open.table(conn, schema, t)}
            load={async () =>
              (await api.columns(conn.id, schema, t)).map((col) => (
                <Node
                  key={col.name}
                  label={
                    <>
                      {col.primary_key && <span className="pk">key </span>}
                      {col.name} <span className="muted">{col.data_type || "any"}{col.nullable ? "" : " not null"}</span>
                    </>
                  }
                />
              ))
            }
          />
        ));
      }}
    />
  );
}

type ConnAction = (c: ConnConfig) => void;

export function ConnectionTree(props: {
  conns: ConnConfig[];
  filter: string;
  open: Open;
  onDelete: ConnAction;
  onEdit: ConnAction;
  onDisconnect: ConnAction;
  onBackup: ConnAction;
  onRestore: ConnAction;
}) {
  const { open } = props;
  return (
    <Filter.Provider value={props.filter}>
    <ul className="tree" role="tree" aria-label="Connections">
      {props.conns.map((c) => (
        <Node
          key={c.id}
          refreshable
          label={
            <>
              <EnvTag env={c.env} badge={false} />
              <b>{c.name}</b> <span className="muted">{c.kind}</span>
            </>
          }
          actions={
            <>
              <button className="icon" title="New SQL editor (⌘T)" aria-label={`New SQL editor for ${c.name}`} onClick={() => open.sql(c)}>
                SQL
              </button>
              <button className="icon" title="Back up to a .sql file" aria-label={`Back up ${c.name}`} onClick={() => props.onBackup(c)}>
                ⤓
              </button>
              <button className="icon" title="Restore from a .sql file" aria-label={`Restore into ${c.name}`} onClick={() => props.onRestore(c)}>
                ⤒
              </button>
              <button className="icon" title="Disconnect" aria-label={`Disconnect ${c.name}`} onClick={() => props.onDisconnect(c)}>
                ⏏
              </button>
              <button className="icon" title="Edit connection" aria-label={`Edit ${c.name}`} onClick={() => props.onEdit(c)}>
                ✎
              </button>
              <button className="icon" title="Delete connection" aria-label={`Delete ${c.name}`} onClick={() => props.onDelete(c)}>
                ✕
              </button>
            </>
          }
          load={async () => (await api.schemas(c.id)).map((s) => <SchemaNode key={s} conn={c} schema={s} open={open} />)}
        />
      ))}
    </ul>
    </Filter.Provider>
  );
}

const ENVS: { value?: Env; label: string }[] = [{ label: "None" }, { value: "dev", label: "Dev" }, { value: "staging", label: "Staging" }, { value: "prod", label: "Prod" }];

/** With `conn`, edits that connection in place; `reconnect` says its live connection is now stale. */
export function ConnectionDialog({ conn, onClose, onSaved }: { conn?: ConnConfig; onClose: () => void; onSaved: (c: ConnConfig, reconnect: boolean) => void }) {
  const [kind, setKind] = useState<Target["kind"]>(conn?.kind ?? "postgres");
  const [name, setName] = useState(conn?.name ?? "");
  const [location, setLocation] = useState(conn ? (conn.kind === "postgres" ? conn.url : conn.path) : "");
  const [password, setPassword] = useState("");
  const [env, setEnv] = useState<Env | undefined>(conn?.env);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);

  // Any edit invalidates an earlier test result.
  const edit = <T,>(set: (v: T) => void) => (v: T) => (set(v), setMessage(""));
  const target = (): Target => (kind === "postgres" ? { kind, url: location } : { kind, path: location });
  const act = async (f: () => Promise<void>) => {
    setBusy(true);
    setMessage("");
    try {
      await f();
    } catch (e) {
      setMessage(`✗ ${e}`);
    } finally {
      setBusy(false);
    }
  };

  const save = async () => {
    if (!conn) return onSaved(await api.saveConnection(name, env, target(), password), false);
    const saved = await api.updateConnection(conn.id, name, env, target(), password);
    const where = (c: ConnConfig) => (c.kind === "postgres" ? c.url : c.path);
    onSaved(saved, !!password || where(saved) !== where(conn));
  };

  return (
    <Modal title={conn ? `Edit ${conn.name}` : "New connection"} onClose={onClose}>
      <div className="seg" role="radiogroup" aria-label="Database type">
        {(["postgres", "sqlite"] as const).map((k) => (
          <button
            key={k}
            role="radio"
            aria-checked={kind === k}
            disabled={!!conn && conn.kind !== k}
            onClick={() => {
              setKind(k);
              setLocation("");
              setPassword("");
              setMessage("");
            }}
          >
            <b>{k === "postgres" ? "PostgreSQL" : "SQLite"}</b> <span className="muted">{k === "postgres" ? "URL" : "local file"}</span>
          </button>
        ))}
      </div>
      <label>
        {kind === "postgres" ? "URL" : "File path"}
        <input
          autoFocus
          className="mono"
          value={location}
          onChange={(e) => edit(setLocation)(e.target.value)}
          placeholder={kind === "postgres" ? "postgres://user@localhost:5432/dbname" : "/path/to/database.db"}
        />
        {kind === "postgres" && <span className="muted small">A password inside the URL is moved to the Keychain and removed from the URL.</span>}
      </label>
      <div className="two">
        <label>
          Name
          <input value={name} onChange={(e) => edit(setName)(e.target.value)} placeholder="from the URL or file name" />
        </label>
        {kind === "postgres" && (
          <label>
            Password <span className="muted">· saved to Keychain</span>
            <input type="password" value={password} onChange={(e) => edit(setPassword)(e.target.value)} placeholder={conn ? "unchanged" : undefined} />
          </label>
        )}
      </div>
      <fieldset className="envs">
        <legend>Environment</legend>
        <div className="seg four">
          {ENVS.map((e) => (
            <button key={e.label} aria-pressed={env === e.value} className={e.value ? `env-btn env-${e.value}` : "env-btn"} onClick={() => setEnv(e.value)}>
              {e.label}
            </button>
          ))}
        </div>
        <span className="muted small">Prod tabs get a red marker and the edit confirmation says PROD.</span>
      </fieldset>
      {message && <pre className={message.startsWith("✗") ? "error" : "ok"}>{message}</pre>}
      <div className="actions">
        <button onClick={onClose}>Cancel</button>
        <button disabled={busy || !location} onClick={() => act(async () => setMessage(`✓ ${await api.testConnection(target(), password, conn?.id)}`))}>
          {busy ? "Testing…" : "Test"}
        </button>
        <button className="primary" disabled={busy || !location} onClick={() => act(save)}>
          Save
        </button>
      </div>
    </Modal>
  );
}
