#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

# Writes small copies of the pictures into the log, for whoever can read only that: `show.sh <folder>`, on a Mac.
set -uo pipefail
small=$(mktemp -d)
for f in "$1"/*.png; do
    [ -e "$f" ] || continue
    name=$(basename "$f" .png)
    sips -s format jpeg -s formatOptions 45 -Z 1100 "$f" --out "$small/$name.jpg" >/dev/null 2>&1 || continue
    echo "picture $name $(base64 -i "$small/$name.jpg" | tr -d '\n')"
done
