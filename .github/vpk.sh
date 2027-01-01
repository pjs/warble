#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

# Installs vpk, which packs Warble: exactly this file of this version, and from nowhere else.
set -euo pipefail

version=1.2.161
sha256=ac9be73846d9a7a76483f8684abd1503cd50703b992727429dcdc045589c5e08

folder=$(mktemp -d)
trap 'rm -rf "$folder"' EXIT
file=vpk.$version.nupkg
curl --fail --silent --show-error --location --retry 3 --output "$folder/$file" \
    "https://api.nuget.org/v3-flatcontainer/vpk/$version/$file"
# A Mac has no sha256sum, and Windows no shasum everywhere.
python=$(command -v python3 || command -v python)
"$python" - "$folder/$file" "$sha256" <<'END'
import hashlib, sys
if hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest() != sys.argv[2]:
    sys.exit("This isn't the vpk that was expected")
END
cat >"$folder/nuget.config" <<'END'
<configuration><packageSources><clear /><add key="here" value="." /></packageSources></configuration>
END
cd "$folder"
dotnet tool install --global vpk --version "$version" --configfile nuget.config
