# db-craft

A lightweight DBeaver-style database client: Tauri 2 + Rust (`sqlx`) backend, React +
CodeMirror + Glide Data Grid frontend. No JVM is loaded.

v1: PostgreSQL and SQLite. You can manage connections (passwords stay in the OS keychain),
browse a schema tree, run SQL with streamed results and cancel, and page through table data.
For tables with a primary key, a cell edit shows the UPDATE before it is applied.

## Run

```sh
pnpm install
cargo tauri dev        # or: pnpm tauri dev
```

`rust-toolchain.toml` pins `stable` (tested with 1.86). The Tauri crates resolve to versions
that support that compiler, so `@tauri-apps/api` is pinned to the same minor (2.11). With
rustc 1.86, install the CLI with `cargo install tauri-cli --version 2.11.5 --locked`.

## Tests

```sh
cd src-tauri
cargo test                                              # SQLite in-memory driver tests
DBCRAFT_PG_URL=postgres://postgres:pw@localhost:5432/postgres cargo test   # + Postgres smoke test
```

## Layout

- `src-tauri/src/driver/`: the `Driver` / `Cursor` / `Cancel` traits plus the native sqlx
  drivers (`postgres.rs`, `sqlite.rs`, shared streaming cursor in `native.rs`).
- `src-tauri/src/store.rs`: saved connections (`connections.json` in the app config dir) and
  keychain passwords. A password pasted inside a Postgres URL is moved to the keychain.
- `src-tauri/src/lib.rs`: Tauri commands; queries are cursors addressed by id.
- `src/`: the UI.

## How results stream

Each query runs in its own task on a dedicated pooled connection and sends rows through a
bounded channel. The UI pulls 500 rows at a time as you scroll, so a large result never loads
all at once. Cancel calls `pg_cancel_backend` on Postgres and aborts the task on SQLite.
Values are shown as text: Postgres un-parameterized SQL uses the simple-query protocol (text
format), so every column type renders without per-type decoders.

## Adding a JDBC sidecar later

The traits only use owned, serializable values, so a separate Java process speaking JSON-RPC
over stdin/stdout can implement them without changes to the UI or commands:
`Driver::query` → `open(sql) -> id`, `Cursor::fetch` → `fetch(id, n)`,
`Cancel::cancel` → `cancel(id)` (JDBC `Statement.cancel`), dropping the cursor → `close(id)`.
Override `quote_ident` / `select_page_sql` for dialects without `LIMIT/OFFSET`. Start the
process lazily the first time a connection of that kind is opened.

## Known limits (v1)

- Connections can be added and deleted but not edited.
- Editing can't set a cell to NULL (an empty edit writes `''`). Tables without a primary
  key are read-only, including SQLite rowid tables.
- A multi-statement script shows only its first result set.
- SQLite cancel stops between rows, not inside one long-running step.
- Keychain backends are enabled for macOS and Windows only.
