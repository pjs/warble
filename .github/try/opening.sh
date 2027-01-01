#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

# What a Mac says when someone opens the download: `opening.sh <disk image> <folder>`. It may be one that Warble isn't for.
set -uo pipefail
out=$2
mkdir -p "$out" "$HOME/Downloads"
sw_vers
uname -m
spctl --status
name=$(basename "$1")
cp "$1" "$HOME/Downloads/$name"
mark="0083;$(printf %x "$(date +%s)");Safari;"
xattr -w com.apple.quarantine "$mark" "$HOME/Downloads/$name"
echo "== the disk image"
spctl --assess --type open --context context:primary-signature -vv "$HOME/Downloads/$name"
open "$HOME/Downloads/$name"
sleep 12
screencapture -x "$out/1-image.png"
at=$(find /Volumes -maxdepth 1 -name 'Warble*' | head -1)
echo "mounted at: $at"
[ -n "$at" ] || at=$(hdiutil attach -nobrowse "$1" | sed -n 's|.*\(/Volumes/.*\)|\1|p' | tail -1)
app=$(find "$at" -maxdepth 1 -name '*.app' | head -1)
echo "== the app, copied as the Finder does it"
cp -R "$app" /Applications/
new="/Applications/$(basename "$app")"
xattr -r -w com.apple.quarantine "$mark" "$new"
spctl --assess -vv "$new"
open "$new"
echo "open ended with $?"
sleep 12
screencapture -x "$out/2-app.png"
pgrep -fl "$(basename "$new")/Contents/MacOS"
echo "== allowed by hand, so without the mark"
xattr -dr com.apple.quarantine "$new"
open "$new"
echo "open ended with $?"
sleep 12
screencapture -x "$out/3-allowed.png"
pgrep -fl "$(basename "$new")/Contents/MacOS"
pkill -f "$(basename "$new")/Contents/MacOS"
"$new/Contents/MacOS/Warble" --version
echo "the program itself ended with $?"
exit 0
