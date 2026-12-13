import { ReactNode, useState } from "react";
import { api, ConnConfig, Target } from "./api";

type Open = { sql: (connId: string) => void; table: (connId: string, schema: string, table: string) => void };

/** A tree node whose children are loaded on first expand. */
function Node(props: { label: ReactNode; load?: () => Promise<ReactNode[]>; onOpen?: () => void; actions?: ReactNode }) {
  const [open, setOpen] = useState(false);
  const [kids, setKids] = useState<ReactNode[] | null>(null);
  const [error, setError] = useState("");
  const toggle = async () => {
    if (!props.load) return;
    if (!open && kids === null) {
      try {
        setError("");
        setKids(await props.load());
      } catch (e) {
        setError(String(e));
        return;
      }
    }
    setOpen(!open);
  };
  return (
    <li>
      <div className="node">
        <span className="caret" onClick={toggle}>
          {props.load ? (open ? "▾" : "▸") : " "}
        </span>
        <span className="label" onClick={props.onOpen ?? toggle} onDoubleClick={toggle}>
          {props.label}
        </span>
        {props.actions}
      </div>
      {error && <div className="error small">{error}</div>}
      {open && kids && <ul>{kids}</ul>}
    </li>
  );
}

export function ConnectionTree({ conns, open, onDelete }: { conns: ConnConfig[]; open: Open; onDelete: (c: ConnConfig) => void }) {
  return (
    <ul className="tree">
      {conns.map((c) => (
        <Node
          key={c.id}
          label={
            <>
              <b>{c.name}</b> <span className="muted">{c.kind}</span>
            </>
          }
          actions={
            <>
              <button className="icon" title="New SQL editor" onClick={() => open.sql(c.id)}>
                SQL
              </button>
              <button className="icon" title="Delete connection" onClick={() => onDelete(c)}>
                ✕
              </button>
            </>
          }
          load={async () =>
            (await api.schemas(c.id)).map((s) => (
              <Node
                key={s}
                label={s}
                load={async () =>
                  (await api.tables(c.id, s)).map((t) => (
                    <Node
                      key={t}
                      label={<span title="Click to open data">▦ {t}</span>}
                      onOpen={() => open.table(c.id, s, t)}
                      load={async () =>
                        (await api.columns(c.id, s, t)).map((col) => (
                          <Node
                            key={col.name}
                            label={
                              <>
                                {col.primary_key ? "🔑 " : ""}
                                {col.name} <span className="muted">{col.data_type}{col.nullable ? "" : " not null"}</span>
                              </>
                            }
                          />
                        ))
                      }
                    />
                  ))
                }
              />
            ))
          }
        />
      ))}
    </ul>
  );
}

export function ConnectionDialog({ onClose, onSaved }: { onClose: () => void; onSaved: (c: ConnConfig) => void }) {
  const [kind, setKind] = useState<Target["kind"]>("postgres");
  const [name, setName] = useState("");
  const [location, setLocation] = useState("");
  const [password, setPassword] = useState("");
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);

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

  return (
    <div className="modal-backdrop">
      <div className="modal">
        <h3>New connection</h3>
        <label>
          Type
          <select value={kind} onChange={(e) => setKind(e.target.value as Target["kind"])}>
            <option value="postgres">PostgreSQL</option>
            <option value="sqlite">SQLite</option>
          </select>
        </label>
        <label>
          Name
          <input value={name} onChange={(e) => setName(e.target.value)} placeholder="My database" />
        </label>
        <label>
          {kind === "postgres" ? "URL" : "File path"}
          <input
            value={location}
            onChange={(e) => setLocation(e.target.value)}
            placeholder={kind === "postgres" ? "postgres://user@localhost:5432/dbname" : "/path/to/database.db"}
          />
        </label>
        {kind === "postgres" && (
          <label>
            Password <span className="muted">(stored in the system keychain)</span>
            <input type="password" value={password} onChange={(e) => setPassword(e.target.value)} />
          </label>
        )}
        {message && <pre className={message.startsWith("✗") ? "error" : "ok"}>{message}</pre>}
        <div className="actions">
          <button onClick={onClose}>Cancel</button>
          <button disabled={busy || !location} onClick={() => act(async () => setMessage(`✓ ${await api.testConnection(target(), password)}`))}>
            Test
          </button>
          <button
            className="primary"
            disabled={busy || !location}
            onClick={() => act(async () => onSaved(await api.saveConnection(name || location, target(), password)))}
          >
            Save
          </button>
        </div>
      </div>
    </div>
  );
}
