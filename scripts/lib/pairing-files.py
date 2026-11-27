#!/usr/bin/env python3
"""Makes the two files the pick leg puts on a phone, and the record the leg compares the host's own
record of what it received with.

    python3 -I scripts/lib/pairing-files.py <folder>

`scripts/e2e-pairing-device.sh` runs it for `KR_PAIRING_LEG=files` and puts the result in a folder of
the run's own. The folder gets:

  leg-test-picture.png   a small picture of fixed pixels: the bytes are the same in every run, so that
                         the digest the host verified can be compared with this one's.
  leg-test-file.txt      a short text file.
  test-files.txt         one line for each: `<kind> <name> <size in bytes> <SHA-256 in hex>`, where the
                         kind is `picture` or `file`.

The picture is drawn from a hash chain, not from a random generator, so that no version of Python
changes it. It is noise on purpose: nothing a person keeps looks like it, so a picture of a screen
that shows it shows that the phone's own library held the leg's picture and nothing else.

It uses the Python standard library alone.
"""

import hashlib
import struct
import sys
import zlib
from pathlib import Path

PICTURE = "leg-test-picture.png"
FILE = "leg-test-file.txt"
RECORD = "test-files.txt"


def noise(count: int) -> bytes:
    """`count` bytes of a hash chain that always starts the same."""
    out = bytearray()
    block = b"kalareach pick leg picture"
    while len(out) < count:
        block = hashlib.sha256(block).digest()
        out += block
    return bytes(out[:count])


def picture(width: int = 96, height: int = 96) -> bytes:
    """A PNG of `width` by `height` pixels of noise."""
    pixels = noise(width * height * 3)
    rows = b"".join(b"\x00" + pixels[row * width * 3 : (row + 1) * width * 3] for row in range(height))

    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b"")


def text_file() -> bytes:
    return ("This file is the pick leg's own test file.\n" * 40).encode()


def record(files: list[tuple[str, str, bytes]]) -> str:
    """One line for each `(kind, name, bytes)`: kind, name, size and SHA-256."""
    return "".join(f"{kind} {name} {len(data)} {hashlib.sha256(data).hexdigest()}\n" for kind, name, data in files)


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    folder = Path(sys.argv[1])
    folder.mkdir(parents=True, exist_ok=True)
    files = [("picture", PICTURE, picture()), ("file", FILE, text_file())]
    for _, name, data in files:
        (folder / name).write_bytes(data)
    text = record(files)
    (folder / RECORD).write_text(text)
    print(text, end="")


if __name__ == "__main__":
    main()
