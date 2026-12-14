import { invoke } from "@tauri-apps/api/core";

export type Column = { name: string; type_name: string };
export type ColumnInfo = { name: string; data_type: string; nullable: boolean; primary_key: boolean };
export type Row = (string | null)[];
export type Page = { columns: Column[]; rows: Row[]; done: boolean; rows_affected: number };
export type Target = { kind: "postgres"; url: string } | { kind: "sqlite"; path: string };
export type Env = "dev" | "staging" | "prod";
export type ConnConfig = { id: string; name: string; env?: Env } & Target;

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
};
