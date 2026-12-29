#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Checks that a signed Windows program is the one that was sent to be signed, with nothing but a
signature added. It doesn't judge the signature itself: Windows does that.

    release/check-signed.py <sent> <signed>   fails unless they are the same program
    release/check-signed.py --has <program>   fails unless there is a signature at its end
"""

import struct
import sys


def fields(data):
    """Where a program keeps its checksum, and where it says where its signature is."""
    if data[:2] != b"MZ":
        sys.exit("check-signed: not a Windows program")
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    optional = pe + 24
    if data[pe : pe + 4] != b"PE\0\0" or struct.unpack_from("<H", data, optional)[0] != 0x20B:
        sys.exit("check-signed: not a 64-bit Windows program")
    # The signature is the fifth of the data directories.
    return optional + 64, optional + 112 + 4 * 8


def signature(data):
    """Where the signature starts and how long it is."""
    return struct.unpack_from("<II", data, fields(data)[1])


def unsigned(data):
    """The program without what signing writes into its headers."""
    checksum, directory = fields(data)
    data = bytearray(data)
    data[checksum : checksum + 4] = bytes(4)
    data[directory : directory + 8] = bytes(8)
    return data


def at_the_end(data):
    """Where the signature starts, if it is one and nothing follows it."""
    at, size = signature(data)
    if not at or size < 8 or at + size != len(data):
        sys.exit("check-signed: there is no signature at the end")
    if (struct.unpack_from("<I", data, at)[0] + 7) // 8 * 8 != size:
        sys.exit("check-signed: there is more than one signature, or something beside it")
    return at


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    if sys.argv[1] == "--has":
        with open(sys.argv[2], "rb") as program:
            at_the_end(program.read())
        return
    with open(sys.argv[1], "rb") as first, open(sys.argv[2], "rb") as second:
        sent, signed = first.read(), second.read()
    if signature(sent) != (0, 0):
        sys.exit("check-signed: what was sent had a signature already")
    at = at_the_end(signed)
    # Signing fills the program up to eight bytes and puts the signature after that.
    padding = bytes(-len(sent) % 8)
    if at != len(sent) + len(padding) or unsigned(signed[:at]) != unsigned(sent) + padding:
        sys.exit("check-signed: it isn't the program that was sent")


main()
