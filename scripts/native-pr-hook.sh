#!/usr/bin/env bash
set -euo pipefail

# The common workflow also calls this hook for the quality-only job.
if [[ -z ${ARTIFACT_PLATFORM:-} ]]; then
  exit 0
fi

if [[ ${1:?phase is required} == after ]]; then
  # The release hook delegates here too. Only PR runners run the store tests.
  if [[ -z ${RELEASE_SHA:-} ]]; then
    cargo test --locked --manifest-path src-tauri/Cargo.toml --target "${NATIVE_PR_TARGET:?}" \
      --test credential_native -- --ignored
  fi

  python=python3
  case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) python=python ;;
  esac
  "$python" -I scripts/render-rust-notices.py "$(rustc --print sysroot)" \
    >> licenses/THIRD-PARTY-NOTICES.txt
  exit 0
fi

if [[ $ARTIFACT_PLATFORM != linux-x86_64 ]]; then
  exit 0
fi

# Ubuntu 22.04's FFmpeg 4.4 does not support the -fps_mode used by analysis.
version=8.1.3-2
package="jellyfin-ffmpeg8_${version}-jammy_amd64.deb"
directory=$(mktemp -d "${RUNNER_TEMP:?}/gameplay-tools.XXXXXX")
trap 'rm -rf "$directory"' EXIT
curl --fail --silent --show-error --location --retry 3 \
  "https://github.com/jellyfin/jellyfin-ffmpeg/releases/download/v$version/$package" \
  --output "$directory/$package"
(
  cd "$directory"
  printf '%s  %s\n' 48ed3742040dda6ec1d0189a049366a851d4f9ea979a3b02b1ee0ef1758329c6 "$package" |
    sha256sum --check
)
sudo apt-get install --yes --no-install-recommends "$directory/$package" \
  gstreamer1.0-libav gstreamer1.0-plugins-good webkit2gtk-driver x11-utils xdotool
if [[ -z ${RELEASE_SHA:-} ]]; then
  sudo apt-get install --yes --no-install-recommends dbus gnome-keyring
fi
printf '%s\n' /usr/lib/jellyfin-ffmpeg >> "${GITHUB_PATH:?}"
