# Shard

Formerly db-craft. The repo, crate and bundle id `dev.dbcraft.app` keep the old name, so saved
connections, history and Keychain entries carry over.

A lightweight DBeaver-style database client: Tauri 2 + Rust (`sqlx`) backend, React +
CodeMirror + Glide Data Grid frontend. No JVM is loaded.

PostgreSQL, MySQL / MariaDB and SQLite. You can manage connections (passwords stay in the OS keychain),
browse a schema tree, run SQL with streamed results and cancel, and page through table data.
For tables with a primary key, a cell edit shows the UPDATE before it is applied.

Free software under the GPL-3.0 (see `LICENSE`).

## Download and install

Get the file for your system from [Releases](https://github.com/tiinno/shard/releases):

| System | File |
|---|---|
| macOS (Apple silicon) | `Shard_<version>_aarch64.dmg` |
| Windows 10/11 (x64) | `Shard_<version>_x64-setup.exe` |
| Debian / Ubuntu (x64) | `Shard_<version>_amd64.deb` (`sudo apt install ./Shard_*.deb`) |
| Fedora / RHEL (x64) | `Shard-<version>-1.x86_64.rpm` (`sudo dnf install ./Shard-*.rpm`) |

The builds are not signed by Apple or Microsoft, so the first launch needs one extra step.

**macOS:** open the `.dmg` and drag Shard to Applications. The first time you open it, macOS
says it cannot verify the developer. Click Done, then open System Settings → Privacy & Security,
scroll to "Shard was blocked", click **Open Anyway** and confirm. If macOS instead says the app
"is damaged", remove the download quarantine flag and open it again:

```sh
xattr -dr com.apple.quarantine /Applications/Shard.app
```

Each new version is a new unsigned build, so macOS asks once more for Keychain access to saved
passwords after an update; choose Always Allow.

**Windows:** SmartScreen shows "Windows protected your PC". Click **More info**, then
**Run anyway**, and the installer starts.

## Run from source

```sh
pnpm install
cargo tauri dev        # or: pnpm tauri dev (the local CLI is pinned to 2.11)
```

`rust-toolchain.toml` pins `stable` (tested with 1.86). The Tauri crates resolve to versions
that support that compiler, so `@tauri-apps/api` is pinned to the same minor (2.11). With
rustc 1.86, install the CLI with `cargo install tauri-cli --version 2.11.5 --locked`.

## Tests

```sh
cd src-tauri
cargo test                                              # SQLite in-memory driver tests
DBCRAFT_PG_URL=postgres://postgres:pw@localhost:5432/postgres cargo test   # + Postgres smoke test
DBCRAFT_MYSQL_URL=mysql://root:pw@127.0.0.1:3306/shop cargo test          # + MySQL / MariaDB tests
cd .. && pnpm test                                      # statement splitter (node --test)
```

## Using it

- `⌘↵` runs the selection, or the statement under the cursor; `⇧⌘↵` runs the whole script;
  `⌘.` stops. `⌘T` opens a SQL editor on the current connection.
- History (per connection, last 200, kept in the webview's localStorage) holds SQL text and
  outcome only, never result rows.
- Tag a connection dev / staging / prod: its colour shows on tabs and the window edge, and
  the edit confirmation names it.
- Results keep at most 100,000 rows in memory unless you choose to keep more.

## Footprint

`cargo tauri build --bundles app` gives a 6.7 MB `Shard.app`. Idle memory 8 s after launch,
measured with `scripts/bench-memory.sh` (app plus its WebKit helpers, RSS, Apple silicon,
macOS 27): about 162 MB in total, 89 MB of it in the app process.

## Platforms

macOS, Windows and Linux. Saved passwords go to the macOS Keychain, the Windows Credential
Manager, or the Secret Service on Linux (GNOME Keyring or KWallet must be running; without one,
saving a password fails rather than silently forgetting it). `.github/workflows/build.yml`
builds and tests all three and uploads the bundles (`.app`/`.dmg`, `-setup.exe`,
`.deb`/`.rpm`). Pushing a `v*` tag that matches the version in `src-tauri/tauri.conf.json`
also creates a draft GitHub Release with those files attached; publish it from the Releases
page. macOS and Windows have been run by hand so far.

Linux build needs: `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf
libssl-dev libdbus-1-dev`.

## Signing (macOS)

The Keychain remembers which app may read a saved password by its code signature. An ad-hoc
build gets a new identity on every rebuild, so macOS asks again each time. `pnpm release` signs
with a local self-signed identity (default name `db-craft local signing`, override with
`DBCRAFT_SIGNING_IDENTITY`), so the identity stays the same across builds. Create one once:

```sh
openssl req -x509 -newkey rsa:2048 -nodes -keyout key.pem -out cert.pem -days 3650 \
  -subj "/CN=db-craft local signing" -addext "basicConstraints=critical,CA:false" \
  -addext "keyUsage=critical,digitalSignature" -addext "extendedKeyUsage=critical,codeSigning"
openssl pkcs12 -export -legacy -inkey key.pem -in cert.pem -out id.p12 -passout pass:tmp
security import id.p12 -k ~/Library/Keychains/login.keychain-db -P tmp -T /usr/bin/codesign
rm key.pem id.p12
```

It is for this Mac only; other Macs still see an unidentified developer. Plain
`cargo tauri build` stays ad-hoc signed.

## Layout

- `src-tauri/src/driver/`: the `Driver` / `Cursor` / `Cancel` traits plus the native sqlx
  drivers (`postgres.rs`, `mysql.rs`, `sqlite.rs`, shared streaming cursor in `native.rs`).
- `src-tauri/src/store.rs`: saved connections (`connections.json` in the app config dir) and
  keychain passwords. A password pasted inside a Postgres or MySQL URL is moved to the keychain.
- `src-tauri/src/lib.rs`: Tauri commands; queries are cursors addressed by id.
- `src/`: the UI.

## How results stream

Each query from a SQL tab runs in its own task on a fresh connection of its own (opened in the
background while the previous one runs, so it costs no login wait) and sends rows through a
bounded channel. A result left half-read therefore never holds a connection the schema tree
and table tabs need, and `USE`, `SET` or a transaction from one run never leaks into the next.
The UI pulls 500 rows at a time as you scroll, so a large result never loads all at once. Cancel calls `pg_cancel_backend` on Postgres and `KILL QUERY` on MySQL, over a fresh connection
(so it works while the query's own connection is busy), and aborts the task on SQLite.
Values are shown as text: un-parameterized SQL uses the simple-query protocol on Postgres and the
text protocol on MySQL, so every column type renders without per-type decoders.

## Adding a JDBC sidecar later

The traits only use owned, serializable values, so a separate Java process speaking JSON-RPC
over stdin/stdout can implement them without changes to the UI or commands:
`Driver::query` → `open(sql) -> id`, `Cursor::fetch` → `fetch(id, n)`,
`Cancel::cancel` → `cancel(id)` (JDBC `Statement.cancel`), dropping the cursor → `close(id)`.
Override `quote_ident` / `select_page_sql` for dialects without `LIMIT/OFFSET`. Start the
process lazily the first time a connection of that kind is opened.

## Known limits (v1)

- Tables without a primary key are read-only, including SQLite rowid tables. Rows whose key
  value is NULL are read-only too.
- Each open result holds one server connection until it is read to the end or stopped.
- In auto-commit mode each run closes its connection afterwards, so a script that opens a
  transaction must also `COMMIT` it; Shard refuses one that does not. For a transaction over
  several runs, turn on transaction mode.
- Column completion follows `FROM`/`JOIN` names and aliases in the editor, without subquery
  scoping.
- A multi-statement script shows only its first result set.
- SQLite cancel stops between rows, not inside one long-running step.
- MySQL: a "schema" in the tree is a database. Backups are written like `mysqldump --hex-blob`
  without DEFINER clauses (the restoring user owns views, triggers and routines); events and
  MariaDB sequences are not included. MySQL cannot roll back DDL, so restore offers a new
  database (dropped again if the restore fails) or running into an existing one, not replace.
  Cancelling `SLEEP()` or `BENCHMARK()` makes it return early rather than fail (MySQL behaviour).
  DDL commits an open transaction implicitly, as it does in any MySQL client.
- Keychain backends are enabled for macOS and Windows only.

## License

Copyright (C) 2026 Adisorn. Shard is free software: you can redistribute it and/or modify it
under the terms of the GNU General Public License version 3. It comes with no warranty. See
`LICENSE` for the full text.
