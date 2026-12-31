# Changelog

## Unreleased

### Fixes

- PostgreSQL errors no longer end with a line number that has nothing to do with your SQL, such as
  "at line 3723".

## 0.1.11

### New

- Running a script shows the results of every statement, not just the first. Pick one with the
  buttons above the grid.

### Changes

- A script now runs to its last statement without waiting for you to scroll. Results before the
  last one keep their first 10,000 rows. On PostgreSQL the last one does too.

### Fixes

- PostgreSQL: a script that changed data and ended with a large result did not save its changes
  until you had scrolled through that result, and Stop undid them. Now they are saved right away.
- PostgreSQL: with auto-commit off, a script of several statements without a result, such as two
  `INSERT`s, can be committed. Before, only a rollback was possible.

## 0.1.10

### Fixes

- Shard now moves saved connections, the password vault and query history even when the new
  folder already exists and is empty. Folders that contain data are left alone.
- If you reset and recreate the vault in another copy of Shard, the next password operation
  asks you to unlock it again.
- Cancelling an update stops the download and frees the downloaded data. You can retry right away.

## 0.1.9

### New

- The version number is shown in the top bar, next to the name.

### Changes

- Shard's internal ID is now `io.github.tiinno.shard` instead of `dev.dbcraft.app`. The first
  start moves your connections, password vault and query history to the new folder. If you go
  back to 0.1.8 or older afterwards, it won't find them.

## 0.1.8

### New

- Shard now looks for a new version when it starts. If there is one, an **Update** button
  appears in the top bar: it shows what changed, then installs the update and restarts.
  Nothing is downloaded or installed until you click it.

### Fixes

- Escape closes a dialog again after you click something in it.

## 0.1.7

### Security

- Updated Tauri to 2.13 and the other libraries. This clears every known security advisory in
  the Rust and JavaScript packages Shard is built from.

## 0.1.6

- Security: SQLite is updated from 3.46.0 to 3.54.1. Before, opening a crafted SQLite file
  together with its `-wal` file could show leftover data from Shard's memory in query results
  (CVE-2026-119375).

## 0.1.5

- If you forget the master password, you can reset the password vault from the unlock window.
  Your connections stay; you enter their passwords again.
- A connection whose password was in the system's Keychain can be deleted without setting up a
  password vault first.
- When a connection fails and no password is saved for it, the error now says so.

## 0.1.4

- Shard now stores saved database passwords in an encrypted local vault. Set a master
  password the first time Shard needs to save or read a password. The vault stays
  unlocked until you quit Shard.
- **Upgrading:** If a connection relied on your system's Keychain or credential manager,
  edit the connection and re-enter its database password to save it in the vault.
  Shard leaves your old credentials in place.
- Saving, editing, or deleting connections from two running Shard instances no longer
  overwrites the other instance's changes.

## 0.1.3

- On Linux, new PostgreSQL and MySQL connections saved without a password can open and be
  removed without a keyring. If you have an older passwordless connection on a system without
  a keyring, save it as a new connection with the password field empty.

## 0.1.2

Version 0.1.1 was never published; its fixes are included here.

New:

- The connection form has a username field. Paste a URL that holds a username and password and
  both move into their fields; leave them out and you can type them there.

Fixes:

- SQLite files open on systems without a keychain or keyring.
- The macOS app is signed as a whole (still without an Apple certificate).
- Editing a connection now takes effect at once. Before, Shard could keep using the old address.
- Several half-read results open at the same time no longer block the schema tree and table tabs.
- Questions such as "roll back and close?" and "delete connection?" now wait for your answer.
- In auto-commit mode, a script with `BEGIN` but no `COMMIT` is refused with an explanation.
  Before, its changes were silently rolled back.
- Triggers and procedures with a `BEGIN … END` body run whole, also in transaction mode.
- A query that fails after its first rows is shown as failed in the history.
- A full query history no longer makes queries fail.
- Saved connections survive a crash while they are being written.
- If a restore into a new Postgres database fails, the half-made database is also removed on
  servers older than version 13, or Shard tells you to remove it.

Faster:

- On Postgres and MySQL the next query no longer waits for a new login.

## 0.1.0

First release: PostgreSQL, MySQL / MariaDB and SQLite on macOS, Windows and Linux.
