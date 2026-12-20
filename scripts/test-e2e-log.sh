#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/e2e-log.sh

tmp="$(mktemp -d "${TMPDIR:-/tmp}/prontera-e2e-log.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

printf 'INFO role selected: \e[36mscene\e[0m=\e[1;32m20222\e[0m\n' > "$tmp/ansi.log"
printf 'INFO role selected: scene=10111\n' > "$tmp/wrong-scene.log"
printf 'INFO post-item-use wait complete \e[3mseconds\e[0m=\e[2m6\e[0m\n' > "$tmp/ansi-wait.log"
printf 'INFO post-item-use wait complete seconds=5\n' > "$tmp/wrong-wait.log"
e2e_log_matches "$tmp/ansi.log" 'role selected.*scene=20222'
e2e_log_matches "$tmp/ansi-wait.log" 'post-item-use wait complete seconds=6'
if e2e_log_matches "$tmp/wrong-scene.log" 'role selected.*scene=20222'; then
  echo 'wrong scene unexpectedly matched' >&2
  exit 1
fi
if e2e_log_matches "$tmp/wrong-wait.log" 'post-item-use wait complete seconds=6'; then
  echo 'wrong wait unexpectedly matched' >&2
  exit 1
fi
echo 'e2e log assertions passed'
