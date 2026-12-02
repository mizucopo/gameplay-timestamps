#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 3 ]]; then
  printf 'Usage: %s TARGET EXECUTABLE ZIP\n' "$0" >&2
  exit 2
fi

# The shared matrix builds and checks the archives on the other platforms.
if [[ $1 == x86_64-unknown-linux-gnu ]]; then
  exec python3 -I "$(dirname "$0")/linux-gui-smoke.py" "$2"
fi
