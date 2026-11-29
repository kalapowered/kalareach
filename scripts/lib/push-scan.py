#!/usr/bin/env python3
"""Scans what a push run left behind for what must never reach the artefacts, and copies the rest.

    push-scan.py --raw <folder> --out <folder> [--state <folder>] [--sender <file>]
                 [--adb <program> --serial <serial> --app <package>] [--in-place <file>]...

The run keeps every raw output in one folder. This reads each file of it, and of the gateway's state
folder where the inventory below names one, for the marks of a credential, and copies a file to
`--out` only when it holds none. A file that holds a mark, cannot be read, or is not a plain file is
not copied. Nothing printed names a value: a line holds a file's name relative to its folder and the
kind of mark.

What is copied is the bytes that were checked: a file is read once. A folder that cannot be read, a
path that cannot be looked at (a folder above it cannot be searched) and a link where the inventory
expects a folder or a file hold back what is under it; only a path that is not there is absent.
Nothing is written through a link at the destination, whether at the file or at a folder above it.
A copy that an earlier run left for a file or a folder that is now held back is removed, with what
is in it, and no link is followed to remove it. The raw folder must be a folder, and neither it nor
the state folder nor the output folder may be a link, with or without a trailing `/` or `/.` in
its name, and none of the three may be named with a `..` part: the scan refuses to run.

The marks are a private-key header, a Google access token's prefix, any 32-character run of the
sender key's base64 body (also across the line ends a log writes the key with), the key's id, the
service account's address, the phone's registration token, and the shape of a registration token
(`<id>:<body>`, matched inside words, with edges). The last is the only token mark when no phone is
asked, so a run that ended early is scanned for it too.

The phone's token is read here, through `adb`, from the application's own preferences, and held in
memory: it is on no command line and in no file. When it is asked for and cannot be read, nothing is
copied. A scan with no phone says `token-scan=no`, and a run does not count it as a token scan.

The inventory of the state folder is fixed. The gateway's and the send gate's logs are copied when
clean. The folders `wrangler-logs`, `registry` and `tmp` and the trace store of the gateway's local
state are read in place and never copied. The files that hold the account, the send gate's secret,
the records and the rest of the local state (which holds the registration token by design) are not
read: they stay where they are and go with the run's folder.

Exit status: 0 when every file was copied, 2 when any was kept or the scan could not be made.
"""

import argparse
import json
import os
import re
import shutil
import stat
import subprocess
import sys

# The gateway's deployment name in the script's state folder.
DEPLOYMENT = "push"
STATE_LOGS = {f"{DEPLOYMENT}.log": "gateway.log", "send-gate.log": "send-gate.log"}
STATE_FOLDERS = (
    "wrangler-logs",
    "registry",
    "tmp",
    os.path.join(DEPLOYMENT, "v3", "observability"),
)
TOKEN_STORE = "shared_prefs/to.kala.reach.push.xml"
TOKEN_ENTRY = re.compile(r'<string name="registration_token">([^<]+)</string>')

DASHES = "-" * 5
PRIVATE_KEY_HEADER = re.compile(DASHES + "BEGIN [A-Z ]*" + "PRIVATE" + " KEY" + DASHES)
ACCESS_TOKEN = re.compile(r"ya29\.[A-Za-z0-9_-]")
TOKEN_SHAPE = re.compile(r"(?<![A-Za-z0-9_-])[A-Za-z0-9_-]{11,}:[A-Za-z0-9_-]{100,}(?![A-Za-z0-9_-])")
BASE64_RUN = re.compile(r"[A-Za-z0-9+/=]{32,}")
LINE_ENDS = re.compile(r"\\n|\\r|\r|\n")
WINDOW = 32


class ScanRefused(Exception):
    """The scan could not be made; the word names why and holds no value."""


def sender_marks(path):
    """The exact strings and the key-body windows that the sender file's account gives."""
    try:
        with open(path, encoding="utf-8") as handle:
            account = json.load(handle)
        key = account["private_key"]
    except (OSError, ValueError, KeyError, TypeError):
        raise ScanRefused("sender-unreadable") from None
    body = "".join(line for line in str(key).splitlines() if line and not line.startswith(DASHES))
    windows = {body[at : at + WINDOW] for at in range(len(body) - WINDOW + 1)}
    exact = {}
    for kind, field in (("key-id", "private_key_id"), ("client-email", "client_email")):
        value = account.get(field)
        if isinstance(value, str) and value:
            exact[kind] = value
    return exact, windows


def phone_token(adb, serial, app, runner):
    """The registration token the application keeps, read through `adb` and never written."""
    try:
        done = runner(
            [adb, "-s", serial, "shell", "run-as", app, "cat", TOKEN_STORE],
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError:
        raise ScanRefused("token-unreadable") from None
    found = TOKEN_ENTRY.search(done.stdout or "") if done.returncode == 0 else None
    if found is None:
        raise ScanRefused("token-unreadable")
    return found.group(1)


def kinds_in(text, exact, windows):
    """The kinds of mark `text` holds, each once."""
    found = []
    if PRIVATE_KEY_HEADER.search(text):
        found.append("private-key-header")
    if ACCESS_TOKEN.search(text):
        found.append("access-token")
    if TOKEN_SHAPE.search(text):
        found.append("token-shape")
    for kind, value in exact.items():
        if value in text:
            found.append(kind)
    if windows:
        # A log writes a key's line ends as `\\n` or as a line end, and a short line cuts a run.
        for run in BASE64_RUN.findall(LINE_ENDS.sub("", text)):
            if any(run[at : at + WINDOW] in windows for at in range(len(run) - WINDOW + 1)):
                found.append("key-body")
                break
    return found


def read_whole(path):
    """The file as text with one character for each byte, or None when it cannot be read."""
    try:
        with open(path, "rb") as handle:
            return handle.read().decode("latin-1")
    except OSError:
        return None


def is_plain(path):
    return os.path.isfile(path) and not os.path.islink(path)


def walk(root, unreadable):
    """Every entry under `root`, as (relative name, path); links and folders are not followed.

    A folder that cannot be read is given to `unreadable` by its name relative to `root`.
    """

    def failed(error):
        unreadable(os.path.relpath(error.filename, root) if error.filename else ".")

    for here, folders, files in os.walk(root, followlinks=False, onerror=failed):
        for name in sorted(folders + files):
            path = os.path.join(here, name)
            if name in files or os.path.islink(path):
                yield os.path.relpath(path, root), path


def lookup(base, relative):
    """What `relative` is, taken from `base` down: "absent", "linked", "unreadable" or "present".

    Only a part that is not there makes the path absent. A part that cannot be looked at, as one
    below a folder that cannot be searched, makes it unreadable: that is not an absence.
    """
    here = base
    for part in os.path.normpath(relative).split(os.sep):
        here = os.path.join(here, part)
        try:
            mode = os.lstat(here).st_mode
        except FileNotFoundError:
            return "absent"
        except OSError:
            return "unreadable"
        if stat.S_ISLNK(mode):
            return "linked"
    return "present"


def copy_clean(data, out, name):
    """Writes `data` to `name` under `out`. Gives None once written, else the kind of refusal.

    Nothing is written through a link: not at the file, and not at a folder above it.
    """
    if lookup(out, name) == "linked":
        return "destination-is-a-link"
    destination = os.path.join(out, name)
    try:
        os.makedirs(os.path.dirname(destination), mode=0o700, exist_ok=True)
        descriptor = os.open(destination, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    except OSError:
        return "unwritable"
    with os.fdopen(descriptor, "wb") as sink:
        sink.write(data)
    return None


def drop_earlier_copy(out, name):
    """Removes the copy of `name` that an earlier run left in `out`: a plain file, or a folder with
    what is in it. A link at `name` or above it is left alone, a link inside a folder is removed as a
    link, and the output folder itself (a name that is `.` or leaves it) is never removed.
    """
    if os.path.isabs(name) or os.path.normpath(name).split(os.sep)[0] in (".", ".."):
        return
    path = os.path.join(out, name)
    if lookup(out, name) != "present":
        return
    try:
        if os.path.isdir(path):
            shutil.rmtree(path)
        elif os.path.isfile(path):
            os.unlink(path)
    except OSError:
        pass


def clean_root(name):
    """A root's name without a trailing "/" or "/." (a link named with one is looked at through).

    The clean-up is lexical: no link is resolved, and the cleaned name is the one used. A name with
    a ".." part is refused: on the file system it goes up from where a link before it points, and
    the lexical clean-up would take it to another folder.
    """
    if ".." in name.split(os.sep):
        raise ScanRefused("parent-part-in-root")
    return os.path.normpath(name)


def scan(raw, out, state, sender, in_place, token, say):
    raw = clean_root(raw)
    state = clean_root(state) if state else state
    if os.path.islink(raw) or (state and os.path.islink(state)):
        raise ScanRefused("linked-root")
    if not os.path.isdir(raw):
        raise ScanRefused("raw-unreadable")
    exact, windows = sender_marks(sender) if sender else ({}, set())
    if token:
        exact["token"] = token
    to_copy = []  # (path, name in the artefacts)
    to_read = []  # (path, name in the lines)
    kept = set()

    def refuse(name, kind):
        say(f"scan hit file={name} kind={kind}")
        kept.add(name)

    def hold_back(name, kind):  # a raw entry that is not copied: no earlier copy of it stays
        refuse(name, kind)
        drop_earlier_copy(out, name)

    for name, path in walk(raw, lambda name: hold_back(name, "unreadable")):
        if is_plain(path):
            to_copy.append((path, name))
        else:
            hold_back(name, "not-a-plain-file")
    if state:
        for name, target in STATE_LOGS.items():
            where = lookup(state, name)
            if where == "absent":
                continue
            path = os.path.join(state, name)
            if where == "present" and is_plain(path):
                to_copy.append((path, target))
            else:
                refuse(name, "unreadable" if where == "unreadable" else "not-a-plain-file")
                drop_earlier_copy(out, target)
        for folder in STATE_FOLDERS:
            count = 0
            root = os.path.join(state, folder)
            where = lookup(state, folder)
            if where == "linked":
                refuse(folder, "linked-folder")
            elif where == "unreadable":
                refuse(folder, "unreadable")
            elif where == "present":
                for name, path in walk(
                    root, lambda name: refuse(os.path.normpath(os.path.join(folder, name)), "unreadable")
                ):
                    count += 1
                    if is_plain(path):
                        to_read.append((path, os.path.join(folder, name)))
                    else:
                        refuse(os.path.join(folder, name), "not-a-plain-file")
            say(f"scan listed folder={folder} files={count}")
    for path in in_place:
        where = lookup(os.path.dirname(path) or ".", os.path.basename(path))
        if where == "unreadable":
            refuse(os.path.basename(path), "unreadable")
        elif where != "absent":
            to_read.append((path, os.path.basename(path)))

    copied = 0
    for path, name in to_copy:
        text = read_whole(path)
        if text is None:
            hold_back(name, "unreadable")
            continue
        kinds = kinds_in(text, exact, windows)
        for kind in kinds:
            hold_back(name, kind)
        if kinds:
            continue
        # The bytes that were checked are the bytes that are written: the file is not read again.
        refusal = copy_clean(text.encode("latin-1"), out, name)
        if refusal:
            refuse(name, refusal)
        else:
            copied += 1
    for path, name in to_read:
        text = read_whole(path)
        if text is None:
            refuse(name, "unreadable")
            continue
        kinds = kinds_in(text, exact, windows)
        for kind in kinds:
            refuse(name, kind)
    say(f"scan summary scanned={len(to_copy) + len(to_read)} copied={copied} kept={len(kept)}")
    return 2 if kept else 0


def main(argv, runner=subprocess.run, write=print):
    parser = argparse.ArgumentParser(add_help=False)
    for flag in ("--raw", "--out", "--state", "--sender", "--adb", "--serial", "--app"):
        parser.add_argument(flag)
    parser.add_argument("--in-place", action="append", default=[])
    options = parser.parse_args(argv)
    if not options.raw or not options.out or bool(options.adb) != bool(options.serial) or bool(
        options.adb
    ) != bool(options.app):
        write("scan refused reason=usage")
        return 2
    try:
        out = clean_root(options.out)
        if os.path.islink(out):
            raise ScanRefused("linked-output")
        token = (
            phone_token(options.adb, options.serial, options.app, runner) if options.adb else None
        )
        write(f"scan token-scan={'yes' if token else 'no'}")
        os.makedirs(out, mode=0o700, exist_ok=True)
        return scan(options.raw, out, options.state, options.sender, options.in_place, token, write)
    except ScanRefused as refusal:
        write(f"scan refused reason={refusal}")
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
