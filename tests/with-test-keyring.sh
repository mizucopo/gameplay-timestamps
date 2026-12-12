#!/usr/bin/env bash
set -euo pipefail

# Isolate both the service started by D-Bus and the process unlocking it.
home=$(mktemp -d /tmp/gameplay-keyring.XXXXXXXX)
portal_mounted() {
  grep -Fq " $home/doc " /proc/self/mountinfo
}

cleanup() {
  # WebKit starts xdg-document-portal. Its FUSE mount can outlive the bus.
  # Inspect the mount table without trying to access the portal's files.
  if portal_mounted; then
    local unmount=fusermount3
    command -v "$unmount" >/dev/null || unmount=fusermount
    if ! "$unmount" -uz "$home/doc" && portal_mounted; then
      return 1
    fi
  fi
  rm -rf --one-file-system -- "$home"
}
trap cleanup EXIT
unset GNOME_KEYRING_CONTROL
export HOME="$home" XDG_RUNTIME_DIR="$home" XDG_DATA_HOME="$home/data"
dbus-run-session -- bash -euc '
  printf %s fixture | gnome-keyring-daemon --unlock --components=secrets >/dev/null
  exec "$@"
' test-keyring "$@"
