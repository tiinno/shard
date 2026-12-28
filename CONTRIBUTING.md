# Contributing to Shard

Bug reports and pull requests are welcome. For a larger change, please open an issue first so
we can agree on the approach. By contributing you agree that your work is released under the
GPL-3.0, like the rest of Shard.

Shard is Tauri 2 with a Rust (`sqlx`) backend, and React, CodeMirror and Glide Data Grid in
front. It used to be called db-craft, and the crate still is. Up to 0.1.8 the app ID was
`dev.dbcraft.app`; the first start of a newer version moves that ID's folders to the current one.

## Run from source

```sh
pnpm install
cargo tauri dev        # or: pnpm tauri dev (the local CLI is pinned to 2.13)
```

`rust-toolchain.toml` pins Rust 1.94, the oldest version sqlx 0.9 supports; rustup installs it on
the first build. `@tauri-apps/api` is pinned to the same minor as the Tauri crates (2.13), so
install the CLI with `cargo install tauri-cli --version 2.13.1 --locked`.

Linux also needs: `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf
libssl-dev libdbus-1-dev`. The password vault does not need GNOME Keyring, KWallet, or another
desktop keyring.

## Tests

```sh
cd src-tauri
cargo test --lib                                        # SQLite only; the server tests skip themselves
DBCRAFT_PG_URL=postgres://postgres:pw@localhost:5432/postgres cargo test   # + Postgres smoke test
DBCRAFT_MYSQL_URL=mysql://root:pw@127.0.0.1:3306/shop cargo test          # + MySQL / MariaDB tests
cd .. && pnpm test                                      # statement splitter (node --test)
```

The server tests create and drop tables and databases, so point them at a throwaway server.
CI runs them against Postgres 16 and MySQL 8.4.

`.github/workflows/audit.yml` checks both lockfiles for known vulnerabilities every Monday and when
they change. If it fails, update the package it names.

## Layout

- `src-tauri/src/driver/`: the `Driver` / `Cursor` / `Cancel` traits plus the native sqlx
  drivers (`postgres.rs`, `mysql.rs`, `sqlite.rs`, shared streaming cursor in `native.rs`).
- `src-tauri/src/store.rs`: saved connections (`connections.json` in the app config directory)
  and encrypted vault passwords. A password pasted inside a Postgres or MySQL URL is moved to the
  vault.
- `src-tauri/src/lib.rs`: Tauri commands; queries are cursors addressed by id.
- `src/`: the UI.

## How results stream

Each query from a SQL tab runs in its own task on a fresh connection of its own (opened in the
background while the previous one runs, so it costs no login wait) and sends rows through a
bounded channel. A result left half-read therefore never holds a connection the schema tree
and table tabs need, and `USE`, `SET` or a transaction from one run never leaks into the next.
The UI pulls 500 rows at a time as you scroll, so a large result never loads all at once. Cancel calls
`pg_cancel_backend` on Postgres and `KILL QUERY` on MySQL, over a fresh connection (so it works while the query's own connection is busy), and aborts the task on SQLite.
Values are shown as text: un-parameterized SQL uses the simple-query protocol on Postgres and the
text protocol on MySQL, so every column type renders without per-type decoders.

## Adding a JDBC sidecar later

The traits only use owned, serializable values, so a separate Java process speaking JSON-RPC
over stdin/stdout can implement them without changes to the UI or commands:
`Driver::query` → `open(sql) -> id`, `Cursor::fetch` → `fetch(id, n)`,
`Cancel::cancel` → `cancel(id)` (JDBC `Statement.cancel`), dropping the cursor → `close(id)`.
Override `quote_ident` / `select_page_sql` for dialects without `LIMIT/OFFSET`. Start the
process lazily the first time a connection of that kind is opened.

## Footprint

`cargo tauri build --bundles app` gives a 6.7 MB `Shard.app`. Idle memory 8 s after launch,
measured with `scripts/bench-memory.sh` (app plus its WebKit helpers, RSS, Apple silicon,
macOS 27): about 162 MB in total, 89 MB of it in the app process.

## Local macOS builds

Run `pnpm release` to build `Shard.app` with an ad-hoc signature. No signing certificate is required.

## Releasing

1. Set the same version in `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml` and `package.json`,
   and add a `## 1.2.3` section to `CHANGELOG.md`, grouped under `### New`, `### Fixes` and
   `### Security`. It becomes the release notes; `scripts/release-notes.sh v1.2.3 v1.2.2` shows
   the whole page.
2. Push a tag: `git tag v1.2.3 && git push origin v1.2.3`. The tag must match
   `tauri.conf.json`.
3. `.github/workflows/build.yml` builds all three systems, signs the in-app updates, and attaches
   the installers, the macOS update archive and `latest.json` to a draft release. Check it and
   publish it from the Releases page. Installed apps see the update once it is published.

The updates are signed with the repo secrets `TAURI_SIGNING_PRIVATE_KEY` and
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`; the matching public key is in `tauri.conf.json`. Keep a backup
of the key and its password. Without them, installed copies can never accept another update.
