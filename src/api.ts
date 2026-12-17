import { Channel, invoke } from "@tauri-apps/api/core";

export type Column = { name: string; type_name: string };
export type ColumnInfo = { name: string; data_type: string; nullable: boolean; primary_key: boolean };
export type Row = (string | null)[];
export type Page = { columns: Column[]; rows: Row[]; done: boolean; rows_affected: number };
export type Target = { kind: "postgres" | "mysql"; url: string } | { kind: "sqlite"; path: string };
/** The URL or file a connection points at. */
export const where = (t: Target) => ("url" in t ? t.url : t.path);
export type Env = "dev" | "staging" | "prod";
export type ConnConfig = { id: string; name: string; env?: Env } & Target;

export type Content = "all" | "schema_only" | "data_only";
export type Selection = { schemas: string[]; tables: [string, string][] | null; content: Content };
export type Progress = { done: number; total: number; label: string };
export type Summary = { warnings: string[]; bytes: number };
export type BackupHeader = { dialect: Target["kind"]; schemas: string[]; whole: boolean; content: Content };
export type RestoreMode = { mode: "new"; name: string } | { mode: "into" } | { mode: "replace" };

const channel = (on: (p: Progress) => void) => {
  const ch = new Channel<Progress>();
  ch.onmessage = on;
  return ch;
};

export const api = {
  listConnections: () => invoke<ConnConfig[]>("list_connections"),
  saveConnection: (name: string, env: Env | undefined, target: Target, password?: string) =>
    invoke<ConnConfig>("save_connection", { name, env, target, password }),
  updateConnection: (id: string, name: string, env: Env | undefined, target: Target, password?: string) =>
    invoke<ConnConfig>("update_connection", { id, name, env, target, password }),
  deleteConnection: (id: string) => invoke<void>("delete_connection", { id }),
  disconnect: (id: string) => invoke<void>("disconnect", { id }),
  testConnection: (target: Target, password?: string, id?: string) => invoke<string>("test_connection", { target, password, id }),
  schemas: (id: string) => invoke<string[]>("schemas", { id }),
  tables: (id: string, schema: string) => invoke<string[]>("tables", { id, schema }),
  columns: (id: string, schema: string, table: string) => invoke<ColumnInfo[]>("columns", { id, schema, table }),
  runQuery: (id: string, sql: string, session?: number) => invoke<number>("run_query", { id, sql, session }),
  beginSession: (id: string) => invoke<number>("begin_session", { id }),
  commitSession: (session: number) => invoke<void>("commit_session", { session }),
  rollbackSession: (session: number) => invoke<void>("rollback_session", { session }),
  endSession: (session: number) => invoke<void>("end_session", { session }),
  fetchMore: (queryId: number, pageSize: number) => invoke<Page>("fetch_more", { queryId, pageSize }),
  cancelQuery: (queryId: number) => invoke<void>("cancel_query", { queryId }),
  closeQuery: (queryId: number) => invoke<void>("close_query", { queryId }),
  tablePage: (id: string, schema: string, table: string, limit: number, offset: number) =>
    invoke<{ columns: Column[]; rows: Row[] }>("table_page", { id, schema, table, limit, offset }),
  updateSql: (id: string, schema: string, table: string, column: string, value: string | null, key: [string, string | null][]) =>
    invoke<string>("update_sql", { id, schema, table, column, value, key }),
  execute: (id: string, sql: string) => invoke<number>("execute", { id, sql }),
  pickFile: (save: boolean, filter: string, ext: string[], name?: string) => invoke<string | null>("pick_file", { save, name, filter, ext }),
  backupInfo: (path: string) => invoke<BackupHeader | null>("backup_info", { path }),
  backup: (id: string, path: string, selection: Selection, job: number, onProgress: (p: Progress) => void) =>
    invoke<Summary>("backup", { id, path, selection, job, progress: channel(onProgress) }),
  restore: (id: string, path: string, mode: RestoreMode, add: boolean, job: number, onProgress: (p: Progress) => void) =>
    invoke<{ summary: Summary; added: ConnConfig | null }>("restore", { id, path, mode, add, job, progress: channel(onProgress) }),
  cancelJob: (job: number) => invoke<void>("cancel_job", { job }),
};
