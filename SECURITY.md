# Security

Please do not open a public issue for a security problem. Report it privately with
[Report a vulnerability](https://github.com/tiinno/shard/security/advisories/new), and say
which version and system you use and how to reproduce it.

Only the latest release gets fixes. Shard is maintained in spare time, so there is no promised
response time.

Useful to know:

- Passwords are saved only in the macOS Keychain, the Windows Credential Manager or the Linux
  Secret Service. A password inside a pasted connection URL is moved there too.
- Backup files are plain SQL and are not encrypted.
- Restoring a `.sql` file runs the SQL in it, with your database user's rights. Restore only
  files you trust.
- The installers are not signed by Apple or Microsoft yet. Download them only from this repo's
  Releases page.
