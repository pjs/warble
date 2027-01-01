#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

# Lets one version of Warble update to another on this machine of GitHub's: `try.sh <folder with the old downloads>
# <folder with the signed files of the new one> <site> [public]`. It takes the download for this system out of the first
# folder.
set -euo pipefail

case "$RUNNER_OS-$RUNNER_ARCH" in
Linux-X64) name='*-linux-x86_64.AppImage' ;;
Windows-X64) name='*-windows-x64-setup.exe' ;;
Windows-ARM64) name='*-windows-arm64-setup.exe' ;;
macOS-ARM64) name='*-macos-arm64.dmg' ;;
*) echo "Warble isn't offered for $RUNNER_OS on $RUNNER_ARCH" >&2 && exit 1 ;;
esac
old=$(find "$1" -name "$name")
# It would be wrong to go on without one, or to take just any of several.
[ "$(printf '%s' "$old" | grep -c .)" = 1 ] || { echo "one $name was expected in $1, and not: $old" >&2 && exit 1; }

case "$RUNNER_OS" in
Linux)
    sudo apt-get update -q
    sudo apt-get install -y -q --no-install-recommends xvfb dbus-x11 libfuse2t64 libpipewire-0.3-0t64 libasound2t64 \
        libxkbcommon0 libxkbcommon-x11-0 mesa-vulkan-drivers
    xvfb-run dbus-run-session python3 .github/update.py "$old" "${@:2}"
    ;;
Windows) python .github/update.py "$old" "${@:2}" ;;
macOS) python3 .github/update.py "$old" "${@:2}" ;;
esac
