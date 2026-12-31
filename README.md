# Shard

A small, fast desktop client for PostgreSQL, MySQL / MariaDB and SQLite, on macOS, Windows and
Linux. The download is about 4 MB, and it needs no Java.

![A query and its results in Shard](docs/query.jpg)

## Features

- Browse schemas, tables and columns, and page through table data.
- Run SQL with completion for tables and columns. Results stream in as you scroll, and a
  running query can be stopped. A script shows the result of every statement.
- Edit a cell in a table that has a primary key. You see the exact `UPDATE` before it runs.
- Auto-commit, or a transaction you commit or roll back yourself.
- Back up to a plain `.sql` file and restore from one, including `pg_dump` plain files and
  `mysqldump` output.
- Tag connections dev, staging or prod, so a production tab is hard to mistake.
- Saved database passwords are encrypted in a local password vault.

![Shard shows the UPDATE before a cell edit is applied](docs/edit.jpg)

## Install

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

macOS asks again when you download a newer `.dmg` yourself, but not after an update from inside Shard.

**Windows:** SmartScreen shows "Windows protected your PC". Click **More info**, then
**Run anyway**, and the installer starts.

**Linux:** No desktop keyring is required. Database passwords use Shard's encrypted password vault.

## Using it

- `⌘↵` runs the selection, or the statement under the cursor; `⇧⌘↵` runs the whole script;
  `⌘.` stops. `⌘T` opens a SQL editor on the current connection. On Windows and Linux, use
  `Ctrl` instead of `⌘`.
- History (per connection, last 200, kept in the webview's localStorage) holds SQL text and
  outcome only, never result rows.
- Tag a connection dev / staging / prod: its colour shows on tabs and the window edge, and
  the edit confirmation names it.
- Results keep at most 100,000 rows in memory unless you choose to keep more.

## Your data

Shard connects to the databases you add, and to GitHub: once at each start it reads the latest
version number from this repo's releases, and it downloads an update when you click **Update**. It
sends nothing about you or your databases, and it has no telemetry. Connection settings are in
`connections.json` in the app's config folder. Saved database passwords are in the encrypted
`vault.json` file in the same folder. Query history (SQL text, not results) is in the app's local
storage.

Saving the first database password prompts you to create the vault; using one prompts you to unlock it.
The master password must have at least 12 Unicode characters. After a successful unlock, Shard
does not prompt again until the app process exits.

A master password cannot be recovered. If you forget it, click **Forgot it? Reset vault…** in the
unlock window, then enter your database passwords again. Your connections stay. The old encrypted
vault is kept next to `vault.json` as `vault-old-<number>.json`; delete it when you no longer need it.

Shard does not import, read, modify, or delete existing macOS Keychain, Windows Credential
Manager, or Linux Secret Service entries. To use an old saved connection that relied on one of
those entries, edit the connection and re-enter its database password.

## Known limits

- Tables without a primary key are read-only, including SQLite rowid tables. Rows whose key
  value is NULL are read-only too.
- Each open result holds one server connection until it is read to the end or stopped.
- In auto-commit mode each run closes its connection afterwards, so a script that opens a
  transaction must also `COMMIT` it; Shard refuses one that does not. For a transaction over
  several runs, turn on transaction mode.
- Column completion follows `FROM`/`JOIN` names and aliases in the editor, without subquery
  scoping.
- In a script, each result keeps its first 10,000 rows, except the last one, which loads more as
  you scroll. PostgreSQL limits the last one too, because it saves a script's changes only once all
  of it has run. Run a statement alone to see all of its rows.
- SQLite cancel stops between rows, not inside one long-running step.
- The encrypted `vault.json` file cannot exceed 16 MiB.
- MySQL: a "schema" in the tree is a database. Backups are written like `mysqldump --hex-blob`
  without DEFINER clauses (the restoring user owns views, triggers and routines); events and
  MariaDB sequences are not included. MySQL cannot roll back DDL, so restore offers a new
  database (dropped again if the restore fails) or running into an existing one, not replace.
  Cancelling `SLEEP()` or `BENCHMARK()` makes it return early rather than fail (MySQL behaviour).
  DDL commits an open transaction implicitly, as it does in any MySQL client.

## Help and contributing

- Found a bug or missing something? [Open an issue](https://github.com/tiinno/shard/issues/new/choose).
- Security problem? Please report it privately, see [SECURITY.md](SECURITY.md).
- Want to build it or change it? See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

Copyright (C) 2026 Adisorn. Shard is free software: you can redistribute it and/or modify it
under the terms of the GNU General Public License version 3. It comes with no warranty. See
`LICENSE` for the full text.
