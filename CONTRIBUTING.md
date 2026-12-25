# Contributing to Shard

Bug reports and pull requests are welcome. For a larger change, please open an issue first so
we can agree on the approach. By contributing you agree that your work is released under the
GPL-3.0, like the rest of Shard.

Shard is Tauri 2 with a Rust (`sqlx`) backend, and React, CodeMirror and Glide Data Grid in
front. It used to be called db-craft. The crate and bundle ID `dev.dbcraft.app` keep the old name, so
saved connections and history carry over.

## Run from source

```sh
pnpm install
cargo tauri dev        # or: pnpm tauri dev (the local CLI is pinned to 2.11)
```

`rust-toolchain.toml` pins `stable` (tested with 1.86). The Tauri crates resolve to versions
that support that compiler, so `@tauri-apps/api` is pinned to the same minor (2.11). With
rustc 1.86, install the CLI with `cargo install tauri-cli --version 2.11.5 --locked`.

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

## Local macOS code signing

Code signing is optional for a local release build. `pnpm release` signs with a local self-signed
identity (default name `db-craft local signing`, override with `DBCRAFT_SIGNING_IDENTITY`). The
identity gives builds on that Mac a consistent code signature. It does not identify the app to
other Macs, and it does not affect password-vault access. Create the identity once:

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

## Releasing

1. Set the same version in `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml` and `package.json`,
   and add a `## 1.2.3` section to `CHANGELOG.md`; it becomes the release notes.
2. Push a tag: `git tag v1.2.3 && git push origin v1.2.3`. The tag must match
   `tauri.conf.json`.
3. `.github/workflows/build.yml` builds all three systems and attaches the installers to a
   draft release. Check it and publish it from the Releases page.
