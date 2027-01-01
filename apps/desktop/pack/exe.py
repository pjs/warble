#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Stops if Windows couldn't start a program: `exe.py <program>...`.

Windows puts a program at another place in memory each time, and corrects the addresses in it. In a 64-bit program, each
of them has 64 bits. A linker that takes one for an address of 32 bits makes a program that starts on some computers and
crashes on others, or only now and then.
"""

import struct
import sys
from pathlib import Path

NOTHING, LONG = 0, 10


def addresses(data):
    """What Windows corrects: the kind and the place of each address."""
    head = struct.unpack_from("<I", data, 60)[0]
    if data[:2] != b"MZ" or data[head : head + 4] != b"PE\0\0":
        raise ValueError("it isn't a program for Windows")
    sections, size = struct.unpack_from("<H", data, head + 6)[0], struct.unpack_from("<H", data, head + 20)[0]
    more = head + 24
    if struct.unpack_from("<H", data, more)[0] != 0x20B:
        raise ValueError("it isn't a 64-bit program")
    start, length = struct.unpack_from("<II", data, more + 112 + 5 * 8)
    for i in range(sections):
        virtual, at, raw, offset = struct.unpack_from("<IIII", data, more + size + 40 * i + 8)
        if length and at <= start < at + max(virtual, raw):
            here = start - at + offset
            break
    else:
        raise ValueError("it has no addresses that can be corrected")
    end = here + length
    while here < end:
        page, block = struct.unpack_from("<II", data, here)
        if block < 8:
            break
        for entry in struct.unpack_from(f"<{(block - 8) // 2}H", data, here + 8):
            if entry >> 12 != NOTHING:
                yield entry >> 12, page + (entry & 0xFFF)
        here += block


def check(program):
    try:
        found = list(addresses(Path(program).read_bytes()))
    except (ValueError, struct.error) as e:
        sys.exit(f"{program} wouldn't start: {e}")
    wrong = [hex(place) for kind, place in found if kind != LONG]
    if wrong or not found:
        sys.exit(f"{program} wouldn't start everywhere: {len(wrong)} wrong addresses, such as {wrong[:3]}")
    print(f"{program}: {len(found)} addresses, and all of them have 64 bits")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    for p in sys.argv[1:]:
        check(p)
