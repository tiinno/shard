# Security

Please do not open a public issue for a security problem. Report it privately with
[Report a vulnerability](https://github.com/tiinno/shard/security/advisories/new), and say
which version and system you use and how to reproduce it.

Only the latest release gets fixes. Shard is maintained in spare time, so there is no promised
response time.

Useful to know:

- Saved database passwords are stored in the local `vault.json` file. The vault derives its
  encryption key from a master password with Argon2id and encrypts its contents with
  XChaCha20-Poly1305. The vault file cannot exceed 16 MiB.
- The master password must have at least 12 Unicode characters. Shard prompts for it when a saved
  password is first needed in an app process. After a successful unlock, the vault stays unlocked
  until that process exits. A master password cannot be recovered; resetting the vault drops every
  saved password and keeps the old encrypted file as `vault-old-<number>.json`.
- Shard does not import, read, modify, or delete existing macOS Keychain, Windows Credential
  Manager, or Linux Secret Service entries. Re-enter the database password when you edit an old
  saved connection.
- Backup files are plain SQL and are not encrypted.
- Restoring a `.sql` file runs the SQL in it, with your database user's rights. Restore only
  files you trust.
- In-app updates are signed with a key that only this repo's release workflow uses. Shard refuses an
  update whose signature or version does not match.
- The installers are not signed by Apple or Microsoft yet. Download them only from this repo's
  Releases page. From 0.1.8 on, you can check with the [GitHub CLI](https://cli.github.com) that a
  file was built by this repo: `gh attestation verify <file> --repo tiinno/shard`.
