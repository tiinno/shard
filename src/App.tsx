import { getVersion } from "@tauri-apps/api/app";
import { confirm } from "@tauri-apps/plugin-dialog";
import { useEffect, useRef, useState } from "react";
import { KEYS, PASSWORD_VAULT } from "./keys";
import { VaultDialog } from "./VaultDialog";
import { api, ConnConfig, where } from "./api";
import { BackupDialog, RestoreDialog } from "./Backup";
import { ENV_LABEL, EnvTag } from "./env";
import { ConnectionDialog, ConnectionTree } from "./Sidebar";
import { SqlTab } from "./SqlTab";
import { TableTab } from "./TableTab";
import { UpdateButton } from "./Update";

type Tab =
  | { key: string; title: string; kind: "sql"; connId: string }
  | { key: string; title: string; kind: "table"; connId: string; schema: string; table: string };

let counter = 0;

export default function App() {
  const [conns, setConns] = useState<ConnConfig[]>([]);
  const [tabs, setTabs] = useState<Tab[]>([]);
  const [active, setActive] = useState("");
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<ConnConfig>();
  const [backingUp, setBackingUp] = useState<ConnConfig>();
  const [restoring, setRestoring] = useState<ConnConfig>();
  const [error, setError] = useState("");
  const [version, setVersion] = useState("");
  const [filter, setFilter] = useState("");
  const [treeKey, setTreeKey] = useState(0);
  // A connection picked in the explorer; the top-bar toolbar acts on it, else on the active tab's.
  // Opening or switching tabs drops the pick, so closing tabs never leaves the toolbar on a stale one.
  const [selectedId, setSelectedId] = useState("");

  useEffect(() => {
    api.listConnections().then(setConns, (e) => setError(String(e)));
    getVersion().then((v) => setVersion(`v${v}`));
  }, []);

  const connOf = (id: string) => conns.find((c) => c.id === id);
  const addTab = (tab: Tab) => {
    setTabs((t) => (t.some((x) => x.key === tab.key) ? t : [...t, tab]));
    setActive(tab.key);
    setSelectedId("");
  };
  // Keep a tab selected whenever any remain.
  const keep = (rest: Tab[]) => {
    setTabs(rest);
    if (!rest.some((t) => t.key === active)) setActive(rest[rest.length - 1]?.key ?? "");
  };
  // Uncommitted statements per SQL tab in manual-commit mode.
  const [uncommitted, setUncommitted] = useState<Record<string, number>>({});
  /** Closing tabs rolls back their transactions; ask first when there is uncommitted work. */
  const discardOk = async (closing: Tab[]) => {
    const n = closing.reduce((sum, t) => sum + (uncommitted[t.key] ?? 0), 0);
    return n === 0 || (await confirm(`${n} uncommitted statement(s) will be rolled back. Continue?`));
  };
  const closeTab = async (key: string) => {
    if (await discardOk(tabs.filter((t) => t.key === key))) keep(tabs.filter((t) => t.key !== key));
  };

  const open = {
    sql: (c: ConnConfig) => addTab({ key: `sql-${++counter}`, title: `SQL ${counter}`, kind: "sql", connId: c.id }),
    table: (c: ConnConfig, schema: string, table: string) =>
      addTab({ key: `t-${c.id}-${schema}-${table}`, title: `${schema}.${table}`, kind: "table", connId: c.id, schema, table }),
  };

  // ⌘T / Ctrl+T: new SQL editor on the toolbar's connection (or the only one). ⌘W belongs to the native menu.
  const shortcut = useRef<(e: KeyboardEvent) => void>();
  shortcut.current = (e) => {
    if (!(e.metaKey || e.ctrlKey) || e.key.toLowerCase() !== "t") return;
    const c = current ?? (conns.length === 1 ? conns[0] : undefined);
    if (c) {
      e.preventDefault();
      open.sql(c);
    }
  };
  useEffect(() => {
    const h = (e: KeyboardEvent) => shortcut.current!(e);
    window.addEventListener("keydown", h);
    return () => window.removeEventListener("keydown", h);
  }, []);

  const remove = async (c: ConnConfig) => {
    if (!(await discardOk(tabs.filter((t) => t.connId === c.id)))) return;
    if (!(await confirm(`Delete connection "${c.name}"? Its saved password is removed from the ${PASSWORD_VAULT}.`))) return;
    try {
      await api.deleteConnection(c.id);
      setConns(conns.filter((x) => x.id !== c.id));
      keep(tabs.filter((t) => t.connId !== c.id));
    } catch (e) {
      setError(String(e));
    }
  };

  const disconnect = async (c: ConnConfig, asked = false) => {
    if (!asked && !(await discardOk(tabs.filter((t) => t.connId === c.id)))) return;
    // Close its tabs first so their open cursors are released before the pool closes.
    if (selectedId === c.id) setSelectedId("");
    keep(tabs.filter((t) => t.connId !== c.id));
    api.disconnect(c.id).catch((e) => setError(String(e)));
  };

  const activeConn = connOf(tabs.find((t) => t.key === active)?.connId ?? "");
  const current = connOf(selectedId) ?? activeConn;
  const tool = (label: string, icon: string, run: (c: ConnConfig) => void, title: string) => (
    <button className="tool" disabled={!current} title={current ? `${title} — ${current.name}` : "Pick a connection in the explorer first"} onClick={() => current && run(current)}>
      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
        <path d={icon} />
      </svg>
      {label}
    </button>
  );

  return (
    <div className={`app env-frame-${activeConn?.env ?? "none"}`}>
      <header className="topbar">
        <span className="brand">Shard</span>
        <span className="muted">{version}</span>
        <span className="sep" />
        {current ? (
          <span className="conn-chip" title={where(current)}>
            <EnvTag env={current.env} badge={false} />
            {current.name}
            {current.env && <span className={`badge env-${current.env}`}>{ENV_LABEL[current.env]}</span>}
          </span>
        ) : (
          <span className="muted">No connection selected</span>
        )}
        <div className="conn-tools" role="group" aria-label="Connection actions">
          {tool("SQL", "M4 17l6-5-6-5M12 19h8", open.sql, `New SQL editor (${KEYS.newSql})`)}
          {tool("Back up", "M12 3v12M7 10l5 5 5-5M5 21h14", setBackingUp, "Back up to a .sql file")}
          {tool("Restore", "M12 21V9M7 14l5-5 5 5M5 3h14", setRestoring, "Restore from a .sql file")}
          {tool("Edit", "M4 20h4L19 9l-4-4L4 16v4zM14 6l4 4", setEditing, "Edit connection")}
          {tool("Disconnect", "M18 6L6 18M8 6h-2a2 2 0 0 0-2 2v2M16 18h2a2 2 0 0 0 2-2v-2", disconnect, "Disconnect")}
        </div>
        <span className="spacer" />
        <UpdateButton uncommitted={tabs.reduce((sum, t) => sum + (uncommitted[t.key] ?? 0), 0)} />
      </header>
      <div className="workspace">
      <nav className="explorer" aria-label="Database explorer">
        <div className="explorer-head">
          <span>Explorer</span>
          <button className="icon-btn" aria-label="Refresh schema" title="Refresh schema" onClick={() => setTreeKey((k) => k + 1)}>
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true"><path d="M21 12a9 9 0 1 1-3-6.7L21 8" /><path d="M21 3v5h-5" /></svg>
          </button>
          <button className="icon-btn" aria-label="New connection" title="New connection" onClick={() => setAdding(true)}>
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true"><path d="M12 5v14M5 12h14" /></svg>
          </button>
        </div>
        <div className="explorer-filter">
          <input aria-label="Filter tables" placeholder="Filter tables…" title="Searches every schema of expanded connections" value={filter} onChange={(e) => setFilter(e.target.value)} />
        </div>
        {error && (
          <pre className="error small" onClick={() => setError("")} title="Click to dismiss">
            {error}
          </pre>
        )}
        {conns.length === 0 && (
          <div className="muted pad">
            No connections yet. <button onClick={() => setAdding(true)}>Add connection</button>
          </div>
        )}
        <ConnectionTree key={treeKey} selected={current?.id} onSelect={(c) => setSelectedId(c.id)} conns={conns} filter={filter} open={open} onDelete={remove} onEdit={setEditing} onDisconnect={disconnect} onBackup={setBackingUp} onRestore={setRestoring} />
      </nav>
      <main>
        <div className="tabs" role="tablist">
          {tabs.map((t) => {
            const c = connOf(t.connId);
            return (
              <div key={t.key} className={`tab env-${c?.env ?? "none"}${t.key === active ? " active" : ""}`}>
                <button role="tab" aria-selected={t.key === active} className="tab-label" onClick={() => (setActive(t.key), setSelectedId(""))} title={`${t.title} · ${c?.name}`}>
                  <EnvTag env={c?.env} badge={false} />
                  {t.title} <span className="muted">· {c?.name}</span>
                </button>
                <button className="icon" aria-label={`Close ${t.title}`} onClick={() => closeTab(t.key)}>
                  ✕
                </button>
              </div>
            );
          })}
        </div>
        {tabs.length === 0 && (
          <div className="empty">
            Add a connection, then open a table or a SQL editor.
            <br />
            <span className="muted">{KEYS.newSql} new SQL editor · {KEYS.run} run statement · {KEYS.script} run script · {KEYS.stop} stop</span>
          </div>
        )}
        {tabs.map((t) => {
          const c = connOf(t.connId);
          if (!c) return null;
          return (
            <section key={t.key} className="tab-body" hidden={t.key !== active}>
              {t.kind === "sql" ? <SqlTab conn={c} active={t.key === active} onPending={(n) => setUncommitted((u) => ({ ...u, [t.key]: n }))} /> : <TableTab conn={c} schema={t.schema} table={t.table} />}
            </section>
          );
        })}
      </main>
      </div>
      {adding && (
        <ConnectionDialog
          onClose={() => setAdding(false)}
          onSaved={(c) => {
            setConns([...conns, c]);
            setAdding(false);
          }}
        />
      )}
      {backingUp && <BackupDialog conn={backingUp} onClose={() => setBackingUp(undefined)} />}
      {restoring && (
        <RestoreDialog
          conn={restoring}
          onClose={() => setRestoring(undefined)}
          onBeforeReplace={async () => {
            if (!(await discardOk(tabs.filter((t) => t.connId === restoring.id)))) return false;
            // The backend disconnects; its tabs would only show errors afterwards.
            keep(tabs.filter((t) => t.connId !== restoring.id));
            return true;
          }}
          onDone={(added) => {
            if (added) setConns((cs) => [...cs, added]);
            setTreeKey((k) => k + 1);
          }}
        />
      )}
      {editing && (
        <ConnectionDialog
          conn={editing}
          onClose={() => setEditing(undefined)}
          canReconnect={() => discardOk(tabs.filter((t) => t.connId === editing.id))}
          onSaved={(c, reconnect) => {
            setConns(conns.map((x) => (x.id === c.id ? c : x)));
            setEditing(undefined);
            if (reconnect) {
              disconnect(c, true);
              setTreeKey((k) => k + 1);
            }
          }}
        />
      )}
      <VaultDialog />
    </div>
  );
}
