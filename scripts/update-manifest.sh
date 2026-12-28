#!/usr/bin/env bash
# Signs the update file of each system and prints latest.json, which installed apps read to find a new version.
# Usage: TAURI_SIGNING_PRIVATE_KEY=... scripts/update-manifest.sh v1.2.3 <folder with the bundles>
set -euo pipefail
dir=$(cd "$2" && pwd)
cd "$(dirname "$0")/.."
v=${1#v}

# The app's dialog shows plain text: drop the Markdown marks and join wrapped lines.
notes=$(scripts/release-notes.sh "v$v" - | sed '/^## Download$/,$d' |
  awk '{gsub(/\*\*|`/, "")} /^  / {sub(/^ +/, " "); printf "%s", $0; next} {sub(/^#+ /, ""); printf "%s%s", (NR > 1 ? "\n" : ""), $0}')

platforms='{}'
add() { # <platform> <file name>
  local file
  file=$(find "$dir" -name "$2")
  [ -f "$file" ] || { echo "expected one $2 in $dir, found: ${file:-none}" >&2; exit 1; }
  pnpm exec tauri signer sign --app-version "$v" "$file" >&2
  platforms=$(jq --arg p "$1" --rawfile s "$file.sig" \
    --arg u "https://github.com/tiinno/shard/releases/download/v$v/$2" \
    '.[$p] = {url: $u, signature: $s}' <<<"$platforms")
}
add darwin-aarch64 "Shard_${v}_aarch64.app.tar.gz"
add windows-x86_64 "Shard_${v}_x64-setup.exe"
add linux-x86_64-deb "Shard_${v}_amd64.deb"
add linux-x86_64-rpm "Shard-$v-1.x86_64.rpm"

jq --arg v "$v" --arg n "$notes" '{version: $v, notes: ($n | gsub("^\\s+|\\s+$"; "")), platforms: .}' <<<"$platforms"
