#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Turns this checkout into one that builds for older Macs and for the processor of this one: `older.py <version>`.

It is only to find out what would happen there. Warble is made for the version that `.cargo/config.toml` names.
"""

import platform
import sys

from prepare import change

CHIP = {"arm64": "arm64", "x86_64": "x86_64"}[platform.machine()]
change(".cargo/config.toml", ('MACOSX_DEPLOYMENT_TARGET = "26.0"', f'MACOSX_DEPLOYMENT_TARGET = "{sys.argv[1]}"'))
change("apps/desktop/build.rs", ("arm64-apple-macos26.0", f"{CHIP}-apple-macos{sys.argv[1]}"))
