#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 3 ]]; then
  printf 'Usage: %s TARGET EXECUTABLE DISTRIBUTION\n' "$0" >&2
  exit 2
fi

# The shared matrix builds and checks the archives on the other platforms.
if [[ $1 == x86_64-unknown-linux-gnu ]]; then
  smoke=(python3 -I "$(dirname "$0")/linux-gui-smoke.py" "$2")
  if command -v gnome-keyring-daemon >/dev/null; then
    # A newly activated service would otherwise have no unlocked collection.
    exec bash "$(dirname "$0")/with-test-keyring.sh" "${smoke[@]}"
  fi
  exec "${smoke[@]}"
fi
