#!/bin/sh
# Launch an app bundle in the background, wait, and sum the RSS of the app process plus the
# WebKit/helper processes that appeared with it. Usage: scripts/bench-memory.sh path/to/App.app [seconds]
# shortcut: any WebKit process another app starts during the wait is counted too; run on an idle desktop.
set -eu
app="$(cd "$1" && pwd)"; wait="${2:-8}"
exe="$app/Contents/MacOS/$(defaults read "$app/Contents/Info" CFBundleExecutable)"

before=$(mktemp)
ps -axo pid= | sort -n > "$before"
"$exe" > /dev/null 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null; rm -f "$before"' EXIT
sleep "$wait"

new=$(ps -axo pid= | sort -n | comm -13 "$before" -)
# The app plus new WebKit / networking helpers (XPC services are not children of the app).
pids=$(for p in $new; do
  cmd=$(ps -o comm= -p "$p" 2>/dev/null || true)
  case "$cmd" in ("$exe"|*WebKit*|*WebContent*|*Networking*|*GPU*) echo "$p";; esac
done)
ps -o pid=,rss=,comm= -p "$(echo $pids | tr ' ' ',')" | awk '{ printf "%8.1f MB  %s\n", $2/1024, $3; t += $2 } END { printf "%8.1f MB  total\n", t/1024 }'
echo "measured ${wait}s after launch"
