import { createContext, ReactNode, useContext, useEffect, useState } from "react";
import { splitUrl, withUser } from "./connurl";
import { KEYS, PASSWORD_VAULT } from "./keys";
import { api, ConnConfig, Env, Target, where } from "./api";
import { EnvTag } from "./env";
import { Modal } from "./Modal";

type Open = { sql: (c: ConnConfig) => void; table: (c: ConnConfig, schema: string, table: string) => void };

/** A tree item whose children load on first expand; `refresh` reloads them. `expand` shows them without toggling. */
function Node(props: { label: ReactNode; title?: string; load?: () => Promise<ReactNode[]>; onOpen?: () => void; actions?: ReactNode; refreshable?: boolean; expand?: boolean; onMenu?: (x: number, y: number) => void; onSelect?: () => void; selected?: boolean }) {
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
    <li role="treeitem" aria-expanded={props.load ? shown : undefined} aria-selected={props.onSelect ? !!props.selected : undefined}>
      <div
        className={props.selected ? "node selected" : "node"}
        // Mouse-down because WebKit doesn't focus buttons on click; focus covers the keyboard.
        onMouseDown={props.onSelect}
        onFocus={props.onSelect}
        onContextMenu={props.onMenu && ((e) => (e.preventDefault(), props.onMenu!(e.clientX, e.clientY)))}
      >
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
  selected?: string;
  onSelect: ConnAction;
}) {
  const { open } = props;
  const [menu, setMenu] = useState<{ conn: ConnConfig; x: number; y: number } | null>(null);
  return (
    <Filter.Provider value={props.filter}>
    {menu && (
      <ConnMenu
        x={menu.x}
        y={menu.y}
        onClose={() => setMenu(null)}
        items={[
          ["Back up…", () => props.onBackup(menu.conn)],
          ["Restore…", () => props.onRestore(menu.conn)],
          ["Edit connection…", () => props.onEdit(menu.conn)],
          ["Disconnect", () => props.onDisconnect(menu.conn)],
          ["Delete connection…", () => props.onDelete(menu.conn), true],
        ]}
      />
    )}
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
          selected={c.id === props.selected}
          onSelect={() => props.onSelect(c)}
          onMenu={(x, y) => setMenu({ conn: c, x, y })}
          actions={
            <>
              <button className="icon" title={`New SQL editor (${KEYS.newSql})`} aria-label={`New SQL editor for ${c.name}`} onClick={() => open.sql(c)}>
                SQL
              </button>
              <button
                className="icon"
                title="More actions (or right-click)"
                aria-label={`More actions for ${c.name}`}
                aria-haspopup="menu"
                onClick={(e) => {
                  const r = e.currentTarget.getBoundingClientRect();
                  setMenu({ conn: c, x: r.left, y: r.bottom + 2 });
                }}
              >
                ⋯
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

/** A floating menu at (x, y); closes on pick, outside click or Escape. */
function ConnMenu(props: { x: number; y: number; onClose: () => void; items: [string, () => void, boolean?][] }) {
  useEffect(() => {
    const close = () => props.onClose();
    const key = (e: KeyboardEvent) => e.key === "Escape" && close();
    // Deferred so the click that opened the menu doesn't close it.
    const t = setTimeout(() => window.addEventListener("mousedown", close));
    window.addEventListener("keydown", key);
    window.addEventListener("blur", close);
    return () => (clearTimeout(t), window.removeEventListener("mousedown", close), window.removeEventListener("keydown", key), window.removeEventListener("blur", close));
  }, [props]);
  return (
    <div
      className="menu"
      role="menu"
      style={{ left: Math.min(props.x, window.innerWidth - 190), top: Math.min(props.y, window.innerHeight - 170) }}
      onMouseDown={(e) => e.stopPropagation()}
    >
      {props.items.map(([label, run, danger]) => (
        <button key={label} role="menuitem" className={danger ? "danger" : undefined} autoFocus={label === props.items[0][0]} onClick={() => (props.onClose(), run())}>
          {label}
        </button>
      ))}
    </div>
  );
}

const ENVS: { value?: Env; label: string }[] = [{ label: "None" }, { value: "dev", label: "Dev" }, { value: "staging", label: "Staging" }, { value: "prod", label: "Prod" }];

const KIND_LABEL: Record<Target["kind"], string> = { postgres: "PostgreSQL", mysql: "MySQL / MariaDB", sqlite: "SQLite" };
const PLACEHOLDER: Record<Target["kind"], string> = {
  postgres: "postgres://user:password@localhost:5432/dbname",
  mysql: "mysql://user:password@localhost:3306/dbname",
  sqlite: "/path/to/database.db",
};

/** With `conn`, edits that connection in place; `reconnect` says its live connection is now stale. */
/** `canReconnect` asks before an edit that must reconnect (open transactions roll back); false keeps the dialog open, unsaved. */
export function ConnectionDialog({
  conn,
  onClose,
  onSaved,
  canReconnect,
}: {
  conn?: ConnConfig;
  onClose: () => void;
  onSaved: (c: ConnConfig, reconnect: boolean) => void;
  canReconnect?: () => Promise<boolean>;
}) {
  const [kind, setKind] = useState<Target["kind"]>(conn?.kind ?? "postgres");
  const [name, setName] = useState(conn?.name ?? "");
  // Servers: the URL without credentials; those live in their own fields.
  const saved = conn && conn.kind !== "sqlite" ? splitUrl(where(conn)) : { url: conn ? where(conn) : "" };
  const [location, setLocation] = useState(saved.url);
  const [user, setUser] = useState(saved.user ?? "");
  const [password, setPassword] = useState("");
  const [env, setEnv] = useState<Env | undefined>(conn?.env);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);

  // Any edit invalidates an earlier test result.
  const edit = <T,>(set: (v: T) => void) => (v: T) => (set(v), setMessage(""));
  // What will be saved: credentials still sitting in the URL win over the fields.
  const typed = kind === "sqlite" ? { url: location } : splitUrl(location);
  const username = typed.user ?? user;
  const pw = typed.password ?? password;
  const target = (): Target => (kind === "sqlite" ? { kind, path: location } : { kind, url: withUser(typed.url, username) });
  const fillFrom = (url: string) => {
    if (kind === "sqlite") return;
    const found = splitUrl(url);
    setLocation(found.url);
    if (found.user) setUser(found.user);
    if (found.password) setPassword(found.password);
  };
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
    if (!conn) return onSaved(await api.saveConnection(name, env, target(), pw), false);
    // Saving a new address while the old connection stays open would keep running SQL against the old one.
    const before = conn.kind === "sqlite" ? saved.url : withUser(saved.url, saved.user ?? "");
    const reconnect = !!pw || where(target()) !== before;
    if (reconnect && canReconnect && !(await canReconnect())) return;
    onSaved(await api.updateConnection(conn.id, name, env, target(), pw), reconnect);
  };

  return (
    <Modal title={conn ? `Edit ${conn.name}` : "New connection"} onClose={onClose}>
      <div className="seg" role="radiogroup" aria-label="Database type">
        {(["postgres", "mysql", "sqlite"] as const).map((k) => (
          <button
            key={k}
            role="radio"
            aria-checked={kind === k}
            disabled={!!conn && conn.kind !== k}
            onClick={() => {
              setKind(k);
              setLocation("");
              setUser("");
              setPassword("");
              setMessage("");
            }}
          >
            <b>{KIND_LABEL[k]}</b> <span className="muted">{k === "sqlite" ? "local file" : "URL"}</span>
          </button>
        ))}
      </div>
      <label>
        {kind === "sqlite" ? "File path" : "URL"}
        <input
          autoFocus
          className="mono"
          value={location}
          onChange={(e) => {
            const pasted = (e.nativeEvent as InputEvent).inputType === "insertFromPaste";
            edit(pasted ? fillFrom : setLocation)(e.target.value);
          }}
          onBlur={() => fillFrom(location)}
          placeholder={PLACEHOLDER[kind]}
        />
        {kind !== "sqlite" && <span className="muted small">A username and password in the URL move to the fields below. The password is saved to the {PASSWORD_VAULT}.</span>}
      </label>
      {kind !== "sqlite" && (
        <div className="two">
          <label>
            Username
            <input value={user} onChange={(e) => edit(setUser)(e.target.value)} autoCapitalize="off" autoCorrect="off" spellCheck={false} />
          </label>
          <label>
            Password
            <input type="password" value={password} onChange={(e) => edit(setPassword)(e.target.value)} placeholder={conn ? "unchanged" : undefined} />
          </label>
        </div>
      )}
      <label>
        Name
        <input value={name} onChange={(e) => edit(setName)(e.target.value)} placeholder="from the URL or file name" />
      </label>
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
        <button disabled={busy || !location} onClick={() => act(async () => setMessage(`✓ ${await api.testConnection(target(), pw, conn?.id)}`))}>
          {busy ? "Testing…" : "Test"}
        </button>
        <button className="primary" disabled={busy || !location} onClick={() => act(save)}>
          Save
        </button>
      </div>
    </Modal>
  );
}
