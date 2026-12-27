#!/usr/bin/env bash
# Release notes on stdout: the CHANGELOG.md section of a version, the download table, the full diff.
# Usage: scripts/release-notes.sh v1.2.3 v1.2.2
set -euo pipefail
cd "$(dirname "$0")/.."
v=${1#v} repo=https://github.com/tiinno/shard

body=$(awk -v h="## $v" '$0 == h {f=1; next} /^## / {f=0} f' CHANGELOG.md)
[ -n "${body//[[:space:]]/}" ] || { echo "CHANGELOG.md has no section for $v" >&2; exit 1; }

cat <<NOTES
$body

## Download

| System | File |
|---|---|
| macOS (Apple silicon) | [Shard_${v}_aarch64.dmg]($repo/releases/download/v$v/Shard_${v}_aarch64.dmg) |
| Windows 10/11 (x64) | [Shard_${v}_x64-setup.exe]($repo/releases/download/v$v/Shard_${v}_x64-setup.exe) |
| Debian / Ubuntu (x64) | [Shard_${v}_amd64.deb]($repo/releases/download/v$v/Shard_${v}_amd64.deb) |
| Fedora / RHEL (x64) | [Shard-$v-1.x86_64.rpm]($repo/releases/download/v$v/Shard-$v-1.x86_64.rpm) |

The first launch on macOS and Windows needs one extra step: see [Install]($repo#install).

**Full Changelog**: $repo/compare/$2...v$v
NOTES
