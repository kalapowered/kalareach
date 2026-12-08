#!/usr/bin/env python3
"""Checks a release archive the way a host stages one, before it is signed for release or published.

    check-release-archive.py check --archive FILE [--sums SHA256SUMS]
    check-release-archive.py self-test [CASE]

A release archive is `kalareach-<target>-<release>.tar.gz` (a `.zip` on Windows): one top directory
that holds `bin/`, `shells/`, `share/` and `release.json`. This refuses an archive that a host would
refuse, from the archive alone and never from a host:

  * a zip whose end is not the one form a host reads: an end record that is the last 22 bytes of the
    file, with no comment, one disk and no 64-bit form, a directory that is exactly the bytes before
    it and holds that many entries one after another (each with a name within the host's bounds, no
    extra data and no comment), no more entries than a host reads, and a directory that the zip
    library reads from where the end record says;
  * an entry named with more parts than a host reads or with a control character in its name, or
    compressed any way but stored or deflated;
  * an entry that is a link, a hard link, a device, a pipe or a sparse file, or anything but a file
    or a directory, and a zip entry that its name, its Unix mode and its DOS attributes do not give
    as one kind (a directory's mode with no slash at the end of the name, for one, or a name that
    ends in a slash with the DOS directory bit clear where the entry's host system is MS-DOS);
  * an absolute path, a path that climbs out of the top directory (`..`), a path with a backslash,
    a NUL or a drive letter, a path outside the one top directory, a file where the top directory
    is, a path that is a file and a directory, and two paths that are one path on a system that
    folds case;
  * a file the manifest in the archive does not list, a listed file that is missing, and a listed
    file whose length or SHA-256 digest differs;
  * a top directory that is not the one the manifest's target and release name;
  * a `SHA256SUMS` that does not give the archive's own digest;
  * from the command line, an archive that does not carry `share/LICENSE` and
    `share/THIRD-PARTY-NOTICES.txt` as files with something in them (every release tree has both,
    from `scripts/build-release.sh`). A caller of `check()` in Python names the files it requires
    with `required`, and every caller that reads a host archive gives `CARRIED`: the command line and
    the tester pointer's maker (`scripts/make-tester-latest.py`) do.

What it does not read is a signature: `kr-release verify` holds the manifest to the channel's root,
and the host holds it again when it installs the release.

`self-test` makes an archive that passes and then one with each fault above planted in it, and the
check has to refuse every one and pass the first. Given the label of one case it runs that case alone.
"""

import argparse
import base64
import hashlib
import io
import json
import os
import struct
import sys
import tarfile
import tempfile
import unicodedata
import zipfile
import zlib

MANIFEST = "release.json"
# What every release tree carries beside its programs, and what the command line requires of an archive.
CARRIED = ("share/LICENSE", "share/THIRD-PARTY-NOTICES.txt")


class Refused(Exception):
    """An archive a host would refuse, with the reason."""


def sha256_hex(data):
    return hashlib.sha256(data).hexdigest()


def digest_text(raw):
    """A manifest digest, which is unpadded base64url of the 32 bytes, as lower-case hex."""
    padded = raw + "=" * (-len(raw) % 4)
    return base64.urlsafe_b64decode(padded).hex()


# What a host reads of a zip's end (crates/kr-cli/src/update/archive.rs): one end record, the last 22
# bytes of the file, and the directory of entries exactly before it.
ZIP_END_RECORD = b"PK\x05\x06"
ZIP_DEPTH = 32
ZIP_ENTRY_HEADER = b"PK\x01\x02"
ZIP_ENTRIES = 50_000
ZIP_DIRECTORY_BYTES = 64 * 1024 * 1024
ZIP_NAME_BYTES = 1024


def check_zip_shape(archive):
    """Refuses a zip whose end or directory is not the form a host gives its reader, and returns the
    number of entries and where the directory starts.

    An entry carries no extra data: a reader that cannot take an entry's extra data (a Unicode path
    field whose checksum is not the name's is one) falls back to another end record, and the fields
    of a directory can spell one, a file's checksum among them, so a host refuses every entry that
    has any, and the packer writes none.
    """
    with open(archive, "rb") as handle:
        handle.seek(0, os.SEEK_END)
        length = handle.tell()
        if length < 22:
            raise Refused("is not a zip archive a host reads")
        handle.seek(length - 22)
        signature, disk, directory_disk, on_disk, entries, size, start, comment = struct.unpack("<4sHHHHIIH", handle.read(22))
        if signature != ZIP_END_RECORD or disk or directory_disk or on_disk != entries or comment:
            raise Refused("does not end in one end record of one disk with no comment")
        if entries == 0xFFFF or size == 0xFFFFFFFF or start == 0xFFFFFFFF:
            raise Refused("needs the 64-bit zip form, which a host does not read")
        if start + size != length - 22:
            raise Refused("has a directory that does not end where the end record begins")
        if entries == 0:
            raise Refused("is empty")
        if entries > ZIP_ENTRIES:
            raise Refused(f"holds more than {ZIP_ENTRIES} entries")
        if size > ZIP_DIRECTORY_BYTES:
            raise Refused("has a directory larger than a host reads")
        handle.seek(start)
        directory = handle.read(size)
    at = 0
    for _ in range(entries):
        header = directory[at : at + 46]
        if len(header) < 46 or header[:4] != ZIP_ENTRY_HEADER:
            raise Refused("has a directory that does not hold the entries the end record counts")
        name, extra, remark, first_disk = struct.unpack_from("<HHHH", header, 28)
        if remark or first_disk:
            raise Refused("has an entry with a comment or on another disk")
        if extra:
            raise Refused("has an entry with extra data, which a host does not read")
        if name > ZIP_NAME_BYTES:
            raise Refused("has an entry name longer than a host reads")
        at += 46 + name
    if at != len(directory):
        raise Refused("has a directory with bytes beyond its entries")
    return entries, start


def split(name):
    return name.replace("\\", "/").split("/")


def check_name(name, top):
    """Refuses a path that names something outside the release or that a system reads differently."""
    if "\x00" in name or "\\" in name:
        raise Refused(f"{name!r} holds a NUL or a backslash")
    if name.startswith("/") or (len(name) > 1 and name[1] == ":"):
        raise Refused(f"{name!r} is an absolute path")
    parts = name.rstrip("/").split("/")
    if ".." in parts or "." in parts[1:] or "" in parts:
        raise Refused(f"{name!r} climbs out of the release or names a part a system reads differently")
    if parts[0] != top:
        raise Refused(f"{name!r} is not inside the one top directory {top!r}")
    return "/".join(parts[1:])


def members(archive):
    """Yields (name, kind, bytes) for each entry of an archive, refusing what a release never holds."""
    if archive.endswith(".zip"):
        entries, start = check_zip_shape(archive)
        with zipfile.ZipFile(archive) as opened:
            # The library reads the directory a host reads: from where the end record says, and the
            # entries it counts. It looks for a 64-bit locator before the end record whatever the end
            # record holds, which the shape check has refused where it can be.
            if opened.start_dir != start or len(opened.infolist()) != entries:
                raise Refused("is read as another directory by the zip library than the end record names")
            for info in opened.infolist():
                if len(info.filename.rstrip("/").split("/")) > ZIP_DEPTH:
                    raise Refused(f"{info.filename!r} is nested deeper than a host reads")
                if any(unicodedata.category(character) == "Cc" for character in info.filename):
                    raise Refused(f"{info.filename!r} holds a control character, which a host's name rules refuse")
                if info.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
                    raise Refused(f"{info.filename!r} is compressed in a way a host does not read")
                mode = info.external_attr >> 16
                if (mode & 0o170000) not in (0, 0o100000, 0o040000):
                    raise Refused(f"{info.filename!r} is neither a file nor a directory")
                # An entry says what it is by its name's last character, by its Unix mode and by the DOS
                # directory bit, and a reader may take any one of them: they must not differ.
                ways = {info.is_dir()}
                if mode & 0o170000:
                    ways.add((mode & 0o170000) == 0o040000)
                # The DOS attributes are the low byte of the external attributes. They apply where the
                # entry says its host is MS-DOS (host system 0): there the directory bit is clear for a
                # file, so a clear bit is an answer. Where the host is another, as for an entry made
                # on a Unix system, a writer may leave the byte empty, and only a set bit is an answer.
                if info.create_system == 0 or info.external_attr & 0x10:
                    ways.add(bool(info.external_attr & 0x10))
                if len(ways) > 1:
                    raise Refused(f"{info.filename!r} is given as a file and as a directory by different parts of its entry")
                if info.is_dir():
                    yield info.filename, "dir", b""
                else:
                    yield info.filename, "file", opened.read(info)
        return
    with tarfile.open(archive, "r:*") as opened:
        for member in opened:
            if member.issym() or member.islnk():
                raise Refused(f"{member.name!r} is a link")
            if member.ischr() or member.isblk() or member.isfifo():
                raise Refused(f"{member.name!r} is a device or a pipe")
            if member.issparse() or any(key.startswith("GNU.sparse") for key in member.pax_headers):
                raise Refused(f"{member.name!r} is a sparse file")
            if member.isdir():
                yield member.name, "dir", b""
            elif member.isfile():
                yield member.name, "file", opened.extractfile(member).read()
            else:
                raise Refused(f"{member.name!r} is neither a file nor a directory")


def check(archive, sums=None, required=()):
    """Checks one archive, and returns the manifest's members as the archive holds them. Each path in
    `required` (under the top directory) must be a file with something in it."""
    base = os.path.basename(archive)
    for suffix in (".tar.gz", ".zip"):
        if base.endswith(suffix):
            top = base[: -len(suffix)]
            break
    else:
        raise Refused(f"{base} is not a .tar.gz or a .zip")

    files = {}
    # Every path the archive names, file or directory, explicit or as the parent of another: a path
    # is one or the other, and two spellings that a system folding case reads as one are refused.
    kinds = {}
    folded = {}

    def note(path, kind):
        lowered = path.lower()
        if lowered in folded and folded[lowered] != path:
            raise Refused(f"{path!r} and {folded[lowered]!r} are one path on a system that folds case")
        folded[lowered] = path
        if kinds.setdefault(path, kind) != kind:
            raise Refused(f"{path!r} is a file and a directory in the archive")

    for name, kind, data in members(archive):
        relative = check_name(name, top) if name.rstrip("/") != top else ""
        if relative == "":
            if kind == "file":
                raise Refused(f"{name!r} is a file where the top directory is")
            continue
        parts = relative.split("/")
        for depth in range(1, len(parts)):
            note("/".join(parts[:depth]), "dir")
        note(relative, kind)
        if kind == "dir":
            continue
        if relative in files:
            raise Refused(f"{name!r} is in the archive twice")
        files[relative] = data

    if MANIFEST not in files:
        raise Refused(f"the archive holds no {MANIFEST}")
    signed = json.loads(files[MANIFEST])["signed"]
    expected_top = f"kalareach-{signed['target']}-{signed['release']}"
    if top != expected_top:
        raise Refused(f"the archive is named {top!r} and its manifest is of {expected_top!r}")
    listed = {entry["path"]: entry for entry in signed["files"]}
    for path, entry in sorted(listed.items()):
        if path not in files:
            raise Refused(f"{path} is listed and not in the archive")
        data = files[path]
        if len(data) != int(entry["length"]) or sha256_hex(data) != digest_text(entry["sha256"]):
            raise Refused(f"{path} is not the file the manifest lists")
    unlisted = sorted(path for path in files if path not in listed and path != MANIFEST)
    if unlisted:
        raise Refused(f"{unlisted[0]} is in the archive and the manifest does not list it")
    for path in required:
        if kinds.get(path) == "dir":
            raise Refused(f"{path} is a directory, and the archive must carry it as a file")
        if path not in files:
            raise Refused(f"{path} is not in the archive")
        if not files[path]:
            raise Refused(f"{path} is empty")

    if sums is not None:
        digest = hashlib.sha256()
        with open(archive, "rb") as handle:
            for block in iter(lambda: handle.read(1 << 20), b""):
                digest.update(block)
        stated = {}
        with open(sums, encoding="utf-8") as handle:
            for line in handle:
                if line.strip():
                    value, _, name = line.strip().partition("  ")
                    stated[name.lstrip("*")] = value
        if stated.get(base) != digest.hexdigest():
            raise Refused(f"SHA256SUMS does not give the digest of {base}")
    return signed


# ------------------------------------------------------------------------------------------------
# The check, put through archives made to fail before it is trusted with a real one.


def manifest_for(files, target="x86_64-unknown-linux-gnu", release="0.1.0+aaaaaaaaaaaa"):
    def digest(data):
        return base64.urlsafe_b64encode(hashlib.sha256(data).digest()).decode().rstrip("=")

    return json.dumps(
        {
            "signed": {
                "_type": "kalareach-release",
                "release": release,
                "target": target,
                "files": [
                    {"path": path, "length": str(len(data)), "sha256": digest(data), "mode": "regular"}
                    for path, data in sorted(files.items())
                ],
            },
            "signatures": [],
        }
    ).encode()


def good_files():
    return {
        "bin/kr": b"a program",
        "share/update-root.json": b"{}",
        "share/LICENSE": b"a licence",
        "share/THIRD-PARTY-NOTICES.txt": b"the notices",
        "shells/zsh/current": b"abc",
    }


def without(files, *paths):
    return {path: data for path, data in files.items() if path not in paths}


def write_tar(path, top, files, extra=(), manifest=None):
    """A tar.gz of `files` under `top`, with each of `extra` added: (name, TarInfo type, data, edit)."""
    with tarfile.open(path, "w:gz") as archive:
        body = dict(files)
        body[MANIFEST] = manifest if manifest is not None else manifest_for(files)
        for name, data in sorted(body.items()):
            info = tarfile.TarInfo(f"{top}/{name}")
            info.size = len(data)
            info.mode = 0o644
            archive.addfile(info, io.BytesIO(data))
        for name, kind, data, edit in extra:
            info = tarfile.TarInfo(name)
            info.type = kind
            info.size = len(data) if kind in (tarfile.REGTYPE, tarfile.AREGTYPE) else 0
            info.mode = 0o644
            if edit:
                edit(info)
            archive.addfile(info, io.BytesIO(data) if info.size else None)


def write_zip(path, top, files, extra=(), comment=b"", entry_comment=b"", entry_extra=b"", compression=zipfile.ZIP_STORED, attributes=None, dos=(), host_system=None):
    """A zip of `files` under `top`, with each of `extra` added: (name, unix mode, data).

    `comment` is the archive's, `entry_comment` and `entry_extra` the manifest's entry's,
    `attributes` gives the external attributes of the listed files it names, `dos` adds entries
    that say their host is MS-DOS: (name, DOS attributes, data), and `host_system` is the host that
    the listed files say (the one the zip library says where it is None, which is MS-DOS on Windows,
    where the release's zip is packed).
    """
    with zipfile.ZipFile(path, "w", compression) as archive:
        archive.comment = comment
        body = dict(files)
        body[MANIFEST] = manifest_for(files, target="x86_64-pc-windows-msvc")
        for name, data in sorted(body.items()):
            info = zipfile.ZipInfo(f"{top}/{name}")
            info.compress_type = compression
            if host_system is not None:
                info.create_system = host_system
            if name == MANIFEST:
                info.comment = entry_comment
                info.extra = entry_extra
            if attributes and name in attributes:
                info.external_attr = attributes[name]
            archive.writestr(info, data)
        for name, mode, data in extra:
            info = zipfile.ZipInfo(name)
            info.external_attr = mode << 16
            archive.writestr(info, data)
        for name, attributes_of_name, data in dos:
            info = zipfile.ZipInfo(name)
            info.create_system = 0
            info.external_attr = attributes_of_name
            archive.writestr(info, data)


def four_bytes_with_checksum(target):
    """Four bytes whose CRC-32 is `target`: the CRC-32 of a four-byte message takes every value once,
    and the message is found by undoing the four steps from the end, each step's table index being
    known by the top byte of the state it leaves."""
    table = []
    for index in range(256):
        crc = index
        for _ in range(8):
            crc = (crc >> 1) ^ 0xEDB88320 if crc & 1 else crc >> 1
        table.append(crc)
    state = target ^ 0xFFFFFFFF
    indexes = [0] * 4
    for step in reversed(range(4)):
        index = next(i for i in range(256) if table[i] >> 24 == state >> 24)
        indexes[step] = index
        state = ((state ^ table[index]) << 8) & 0xFFFFFFFF
    crc = 0xFFFFFFFF
    forged = bytearray()
    for index in indexes:
        forged.append(index ^ (crc & 0xFF))
        crc = table[index] ^ (crc >> 8)
    assert zlib.crc32(bytes(forged)) == target
    return bytes(forged)


def self_test(only=None):
    """Runs every case, or the one whose label is `only`, and returns the number of failures."""
    failures = 0
    ran = 0
    with tempfile.TemporaryDirectory() as scratch:
        top = "kalareach-x86_64-unknown-linux-gnu-0.1.0+aaaaaaaaaaaa"
        target = os.path.join(scratch, top + ".tar.gz")

        def made(files=None, extra=(), manifest=None, name=None, top_name=None):
            path = os.path.join(scratch, name or (top + ".tar.gz"))
            write_tar(path, top_name or top, files if files is not None else good_files(), extra, manifest)
            return path

        def selected(label):
            nonlocal ran
            if only is not None and only != label:
                return False
            ran += 1
            return True

        def expect(label, refused, build, says=None):
            """`says` is a text that the refusal must hold: the name of the file it is about."""
            nonlocal failures
            if not selected(label):
                return
            path = build()
            try:
                check(path, required=CARRIED)
                outcome = "passed"
            except Refused as error:
                outcome = f"refused: {error}"
            ok = (outcome != "passed") if refused else (outcome == "passed")
            if ok and says is not None and says not in outcome:
                ok = False
            print(f"{'ok  ' if ok else 'FAIL'} {label}: {outcome}")
            if not ok:
                failures += 1

        expect("a release of regular files", False, made)
        expect("an absolute path", True, lambda: made(extra=[("/etc/passwd", tarfile.REGTYPE, b"x", None)]))
        expect("a path that climbs out", True, lambda: made(extra=[(f"{top}/../x", tarfile.REGTYPE, b"x", None)]))
        expect("a path outside the top directory", True, lambda: made(extra=[("other/x", tarfile.REGTYPE, b"x", None)]))
        expect(
            "a link",
            True,
            lambda: made(extra=[(f"{top}/bin/link", tarfile.SYMTYPE, b"", lambda info: setattr(info, "linkname", "kr"))]),
        )
        expect(
            "a hard link",
            True,
            lambda: made(extra=[(f"{top}/bin/again", tarfile.LNKTYPE, b"", lambda info: setattr(info, "linkname", f"{top}/bin/kr"))]),
        )
        expect("a device", True, lambda: made(extra=[(f"{top}/bin/null", tarfile.CHRTYPE, b"", None)]))
        expect("a pipe", True, lambda: made(extra=[(f"{top}/bin/pipe", tarfile.FIFOTYPE, b"", None)]))
        expect(
            "a sparse file",
            True,
            lambda: made(
                extra=[
                    (f"{top}/share/hole", tarfile.REGTYPE, b"x", lambda info: info.pax_headers.update({"GNU.sparse.major": "1"}))
                ]
            ),
        )
        expect("a file the manifest does not list", True, lambda: made(extra=[(f"{top}/bin/extra", tarfile.REGTYPE, b"x", None)]))
        expect(
            "a listed file that is missing",
            True,
            lambda: made(files={"bin/kr": b"a program"}, manifest=manifest_for(good_files())),
        )
        expect(
            "a file that is not the listed one",
            True,
            lambda: made(files={**good_files(), "bin/kr": b"another program"}, manifest=manifest_for(good_files())),
        )
        expect(
            "two paths that are one where case is folded",
            True,
            lambda: made(
                files={**good_files(), "share/A": b"x", "share/a": b"y"},
            ),
        )
        expect(
            "a file where the top directory is",
            True,
            lambda: made(extra=[(top, tarfile.REGTYPE, b"x", None)]),
        )
        expect(
            "a path that is a file and a directory",
            True,
            lambda: made(extra=[(f"{top}/bin/kr/", tarfile.DIRTYPE, b"", None)]),
        )
        expect(
            "a file that is the parent of another",
            True,
            lambda: made(files={**good_files(), "share": b"x"}),
        )
        # The archive's file name and its top directory agree, and only the manifest names another.
        expect(
            "a top directory the manifest does not name",
            True,
            lambda: made(top_name="kalareach-other", name="kalareach-other.tar.gz"),
            says="and its manifest is of",
        )

        # The licence and the notices that every release tree carries: each line fails for the reason
        # that it names, and for no other (the archive is otherwise a release that passes).
        licence, notices = CARRIED
        expect("an archive without share/LICENSE", True, lambda: made(files=without(good_files(), licence)), says=f"{licence} is not in the archive")
        expect(
            "an archive without share/THIRD-PARTY-NOTICES.txt",
            True,
            lambda: made(files=without(good_files(), notices)),
            says=f"{notices} is not in the archive",
        )
        expect("an archive with an empty share/LICENSE", True, lambda: made(files={**good_files(), licence: b""}), says=f"{licence} is empty")
        expect(
            "an archive with an empty share/THIRD-PARTY-NOTICES.txt",
            True,
            lambda: made(files={**good_files(), notices: b""}),
            says=f"{notices} is empty",
        )
        expect(
            "an archive that holds share/LICENSE as a link",
            True,
            lambda: made(
                files=without(good_files(), licence),
                extra=[(f"{top}/{licence}", tarfile.SYMTYPE, b"", lambda info: setattr(info, "linkname", "THIRD-PARTY-NOTICES.txt"))],
            ),
            says="is a link",
        )
        expect(
            "an archive that holds share/LICENSE as a directory",
            True,
            lambda: made(files=without(good_files(), licence), extra=[(f"{top}/{licence}/", tarfile.DIRTYPE, b"", None)]),
            says="is a directory",
        )

        # The same faults in a zip, which is what a Windows release is.
        ztop = "kalareach-x86_64-pc-windows-msvc-0.1.0+aaaaaaaaaaaa"

        def zipped(extra=(), files=None, **options):
            path = os.path.join(scratch, ztop + ".zip")
            write_zip(path, ztop, files if files is not None else good_files(), extra, **options)
            return path

        def with_tail(extra_bytes):
            path = zipped()
            with open(path, "ab") as handle:
                handle.write(extra_bytes)
            return path

        def in_the_64_bit_form():
            # More entries than the 32-bit form counts: the library ends the archive in the 64-bit
            # form, and the release is otherwise whole.
            many = {f"share/f{index}": b"" for index in range(0xFFFF)}
            return zipped(files={**good_files(), **many})

        def expect_zip(label, refused, build, says=None):
            nonlocal failures
            if not selected(label):
                return
            try:
                check(build(), required=CARRIED)
                outcome = "passed"
            except Refused as error:
                outcome = f"refused: {error}"
            ok = (outcome != "passed") if refused else (outcome == "passed")
            if ok and says is not None and says not in outcome:
                ok = False
            print(f"{'ok  ' if ok else 'FAIL'} {label}: {outcome}")
            if not ok:
                failures += 1

        expect_zip("a zip release of regular files", False, lambda: zipped())
        expect_zip(
            "a zip without share/THIRD-PARTY-NOTICES.txt",
            True,
            lambda: zipped(files=without(good_files(), notices)),
            says=f"{notices} is not in the archive",
        )
        expect_zip("a zip with an empty share/LICENSE", True, lambda: zipped(files={**good_files(), licence: b""}), says=f"{licence} is empty")
        # An entry whose kind is given two ways that differ is refused, whichever way a reader takes it.
        # In each, the archive is otherwise a release that passes, with the file listed and whole.
        says_two_ways = "as a file and as a directory"
        expect_zip(
            "a zip with a file whose mode is a directory's",
            True,
            lambda: zipped(attributes={licence: 0o040755 << 16}),
            says=says_two_ways,
        )
        expect_zip("a zip with a file that the DOS attributes call a directory", True, lambda: zipped(attributes={licence: 0x10}), says=says_two_ways)
        expect_zip(
            "a zip with a directory whose mode is a file's",
            True,
            lambda: zipped([(f"{ztop}/bin/folder/", 0o100644, b"")]),
            says=says_two_ways,
        )
        # The two ways of the DOS directory bit, for an entry whose host system is MS-DOS: a directory's
        # name with the bit clear is refused, a file's name with the bit clear (as the Windows run's
        # packer writes, which sets no DOS bit) and a directory's name with the bit set pass.
        expect_zip(
            "a zip with a directory that the DOS attributes call a file",
            True,
            lambda: zipped(dos=[(f"{ztop}/bin/folder/", 0x20, b"")]),
            says=says_two_ways,
        )
        expect_zip("a zip packed on a host that says MS-DOS, with no DOS bit set", False, lambda: zipped(host_system=0))
        expect_zip("a zip with a directory that the DOS attributes call a directory", False, lambda: zipped(dos=[(f"{ztop}/bin/folder/", 0x10, b"")]))
        expect_zip("a zip with a link", True, lambda: zipped([(f"{ztop}/bin/link", 0o120777, b"kr")]))
        expect_zip("a zip with a file where the top directory is", True, lambda: zipped([(ztop, 0o100644, b"x")]))
        expect_zip("a zip with a file that is also a directory", True, lambda: zipped([(f"{ztop}/bin/kr/", 0o040755, b"")]))
        expect_zip("a zip with a path that climbs out", True, lambda: zipped([(f"{ztop}/../x", 0o100644, b"x")]))
        expect_zip("a zip with a comment after its end record", True, lambda: zipped(comment=b"a comment"))
        expect_zip("a zip with bytes after its end record", True, lambda: with_tail(b"\x00"))
        expect_zip("a zip in the 64-bit form", True, in_the_64_bit_form)
        expect_zip("a zip with a comment on an entry", True, lambda: zipped(entry_comment=b"a comment"))
        # The extra data of an entry: any is refused, and a host's reader gives up on a Unicode path
        # field whose checksum is not the name's, which the zip library here reads past.
        expect_zip(
            "a zip with extra data on an entry",
            True,
            lambda: zipped(entry_extra=struct.pack("<HH", 0xAAAA, 4) + b"x" * 4),
        )
        manifest_name = f"{ztop}/{MANIFEST}".encode()

        def unicode_path(checksum):
            return struct.pack("<HHBI", 0x7075, 5 + 5, 1, checksum) + b"other"

        expect_zip(
            "a zip with a Unicode path field whose checksum is not the name's",
            True,
            lambda: zipped(entry_extra=unicode_path(zlib.crc32(manifest_name) ^ 1)),
        )
        expect_zip(
            "a zip with a Unicode path field whose checksum is the name's",
            True,
            lambda: zipped(entry_extra=unicode_path(zlib.crc32(manifest_name))),
        )
        expect_zip(
            "a zip with an end record's signature, and so control characters, in a name",
            True,
            lambda: zipped(files={**good_files(), "share/PK\x05\x06": b"x"}),
        )
        deep = "/".join(["d"] * (ZIP_DEPTH + 1))
        expect_zip("a zip with a path of more parts than a host reads", True, lambda: zipped(files={**good_files(), deep: b"x"}))
        expect_zip("a zip with an entry compressed with bzip2", True, lambda: zipped(compression=zipfile.ZIP_BZIP2))
        zip64_field = struct.pack("<HHQQ", 0x0001, 16, 1, 1)
        expect_zip("a zip with a 64-bit extra field on an entry", True, lambda: zipped(entry_extra=zip64_field))
        # A file whose checksum is the four bytes of an end record's signature is no fault: the
        # directory's fixed fields are not searched for signatures, and with no entry a reader gives
        # up on, no record there is followed.
        spelling = four_bytes_with_checksum(struct.unpack("<I", ZIP_END_RECORD)[0])
        expect_zip(
            "a zip whose file has the checksum of an end record's signature",
            False,
            lambda: zipped(files={**good_files(), "share/spelling": spelling}),
        )

        sums = os.path.join(scratch, "SHA256SUMS")
        made()
        with open(target, "rb") as handle:
            digest = sha256_hex(handle.read())
        for label, content, refused in (
            ("sums that give the digest", f"{digest}  {top}.tar.gz\n", False),
            ("sums that give another digest", f"{'0' * 64}  {top}.tar.gz\n", True),
            ("sums that name no archive", f"{digest}  other.tar.gz\n", True),
        ):
            if not selected(label):
                continue
            with open(sums, "w", encoding="utf-8") as handle:
                handle.write(content)
            try:
                check(target, sums, required=CARRIED)
                outcome = "passed"
            except Refused as error:
                outcome = f"refused: {error}"
            ok = (outcome != "passed") if refused else (outcome == "passed")
            print(f"{'ok  ' if ok else 'FAIL'} {label}: {outcome}")
            if not ok:
                failures += 1
    if only is not None and ran == 0:
        print(f"FAIL no case is labelled {only!r}")
        failures += 1
    return failures


def main(arguments):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    checking = commands.add_parser("check", help="check one archive")
    checking.add_argument("--archive", required=True)
    checking.add_argument("--sums")
    testing = commands.add_parser("self-test", help="check the check against archives made to fail")
    testing.add_argument("case", nargs="?", help="the label of one case, to run it alone")
    parsed = parser.parse_args(arguments)
    if parsed.command == "self-test":
        return 1 if self_test(parsed.case) else 0
    try:
        check(parsed.archive, parsed.sums, required=CARRIED)
    except Refused as error:
        print(f"check-release-archive: {error}", file=sys.stderr)
        return 1
    print(f"check-release-archive: {os.path.basename(parsed.archive)} is a release archive")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
