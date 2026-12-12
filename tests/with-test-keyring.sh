#!/usr/bin/env bash
set -euo pipefail

# Isolate both the service started by D-Bus and the process unlocking it.
home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT
unset GNOME_KEYRING_CONTROL
export HOME="$home" XDG_RUNTIME_DIR="$home" XDG_DATA_HOME="$home/data"
dbus-run-session -- bash -euc '
  printf %s fixture | gnome-keyring-daemon --unlock --components=secrets >/dev/null
  exec "$@"
' test-keyring "$@"
