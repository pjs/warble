#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

# What a Mac says when someone opens the download: `opening.sh <disk image> <folder> <hands>`. It may be one that Warble isn't for.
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
open "$new" & # It only ends once someone has answered.
sleep 12
screencapture -x "$out/2-app.png"
pgrep -fl "$(basename "$new")/Contents/MacOS"
echo "== the way that the download page describes"
hands() { python3 - "$3" "$1" "$2" <<'END'
import json, subprocess, sys
print(subprocess.run([sys.argv[1]], input=json.dumps({"do": sys.argv[2], **json.loads(sys.argv[3])}), capture_output=True, text=True, timeout=40).stdout.strip())
END
}
press() {
    for p in $(pgrep -x "$1"); do hands press "{\"pid\": $p, \"name\": \"$2\"}" "$hands"; done
}
hands=$3
# The window that says it wasn't opened belongs to one of these. Its words are in the picture too.
for who in CoreServicesUIAgent syspolicyd UserNotificationCenter; do
    for p in $(pgrep -x "$who"); do echo "$who: $(hands tree "{\"pid\": $p}" "$hands")"; done
done
press CoreServicesUIAgent Done
open "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Security"
sleep 8
for p in $(pgrep -x "System Settings"); do hands tree "{\"pid\": $p}" "$hands"; done
screencapture -x "$out/2-settings.png"
press "System Settings" "Open Anyway"
sleep 4
screencapture -x "$out/2-really.png"
words() {
    for who in CoreServicesUIAgent SecurityAgent LocalAuthenticationRemoteService coreauthd; do
        for p in $(pgrep -x "$who"); do echo "$who: $(hands tree "{\"pid\": $p}" "$hands" | grep -o '"AX[BSW][utihe][^"]*"' | grep -v Menu | tr '\n' ' ')"; done
    done
}
words
press CoreServicesUIAgent "Open Anyway"
sleep 4
screencapture -x "$out/2-password.png"
words
pgrep -fl "$(basename "$new")/Contents/MacOS"
pkill -x "System Settings"
echo "== allowed by hand, so without the mark"
xattr -dr com.apple.quarantine "$new"
open "$new" & # It only ends once someone has answered.
sleep 12
screencapture -x "$out/3-allowed.png"
pgrep -fl "$(basename "$new")/Contents/MacOS"
pkill -f "$(basename "$new")/Contents/MacOS"
perl -e 'alarm 20; exec @ARGV' "$new/Contents/MacOS/Warble" --version
echo "the program itself ended with $?"
exit 0
