import { useEffect, useState } from "react";
import { api, ConnConfig } from "./api";
import { ConnectionDialog, ConnectionTree } from "./Sidebar";
import { SqlTab } from "./SqlTab";
import { TableTab } from "./TableTab";

type Tab =
  | { key: string; title: string; kind: "sql"; connId: string }
  | { key: string; title: string; kind: "table"; connId: string; schema: string; table: string };

let counter = 0;

export default function App() {
  const [conns, setConns] = useState<ConnConfig[]>([]);
  const [tabs, setTabs] = useState<Tab[]>([]);
  const [active, setActive] = useState("");
  const [adding, setAdding] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    api.listConnections().then(setConns, (e) => setError(String(e)));
  }, []);

  const addTab = (tab: Tab) => {
    setTabs((t) => (t.some((x) => x.key === tab.key) ? t : [...t, tab]));
    setActive(tab.key);
  };
  const nameOf = (id: string) => conns.find((c) => c.id === id)?.name ?? id;
  const closeTab = (key: string) => {
    const rest = tabs.filter((t) => t.key !== key);
    setTabs(rest);
    if (active === key) setActive(rest[rest.length - 1]?.key ?? "");
  };

  const open = {
    sql: (connId: string) => addTab({ key: `sql-${++counter}`, title: `SQL · ${nameOf(connId)}`, kind: "sql", connId }),
    table: (connId: string, schema: string, table: string) =>
      addTab({ key: `t-${connId}-${schema}-${table}`, title: `${schema}.${table}`, kind: "table", connId, schema, table }),
  };

  const remove = async (c: ConnConfig) => {
    if (!confirm(`Delete connection "${c.name}"? Its saved password is removed from the keychain.`)) return;
    try {
      await api.deleteConnection(c.id);
      setConns(conns.filter((x) => x.id !== c.id));
      setTabs(tabs.filter((t) => t.connId !== c.id));
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <div className="app">
      <aside>
        <div className="aside-head">
          <span>Connections</span>
          <button onClick={() => setAdding(true)}>+ New</button>
        </div>
        {error && <pre className="error small">{error}</pre>}
        <ConnectionTree conns={conns} open={open} onDelete={remove} />
      </aside>
      <main>
        <nav className="tabs">
          {tabs.map((t) => (
            <span key={t.key} className={t.key === active ? "tab active" : "tab"} onClick={() => setActive(t.key)}>
              {t.title}
              <button className="icon" onClick={(e) => (e.stopPropagation(), closeTab(t.key))}>
                ✕
              </button>
            </span>
          ))}
        </nav>
        {tabs.length === 0 && <div className="empty">Add a connection, then open a table or a SQL editor.</div>}
        {tabs.map((t) => (
          <section key={t.key} className="tab-body" hidden={t.key !== active}>
            {t.kind === "sql" ? (
              <SqlTab connId={t.connId} initialSql="SELECT 1;" />
            ) : (
              <TableTab connId={t.connId} schema={t.schema} table={t.table} />
            )}
          </section>
        ))}
      </main>
      {adding && (
        <ConnectionDialog
          onClose={() => setAdding(false)}
          onSaved={(c) => {
            setConns([...conns, c]);
            setAdding(false);
          }}
        />
      )}
    </div>
  );
}
