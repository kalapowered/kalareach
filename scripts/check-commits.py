#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Fails when some commits add an internet address, a link to a Claude Code session, or a word
from a list of blocked ones.

    scripts/check-commits.py [--words <file>] [--authors] <what git log takes, such as HEAD>

It reads every commit's message and every file the commit adds or changes, names included. The
list has one word or phrase a line, matched in any case. A short word counts only on its own, a
longer one also inside another word. It says in which commit and file, and never what it found,
because the log may be public.

--authors also reads who made each commit. A line of the list that starts with "!" is a name and
address, as git writes them, that may be there all the same.
"""

import ipaddress
import re
import subprocess
import sys

FOUR = re.compile(r"(?<![0-9.])(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?!\.?[0-9])")
# Colons and hex digits, which may have a label in front of them.
SIX = re.compile(r"[0-9a-f]*(?::[0-9a-f]*){2,}")
# The ranges that private networks between computers use, which count as ours.
SHARED = (ipaddress.ip_network("100.64.0.0/10"), ipaddress.ip_network("fd7a:115c:a1e0::/48"))
# The address of a session somebody had. An id of zeros is a made-up one.
SESSION = re.compile(r"claude\.ai/code/session_(?=[0-9a-z]*[1-9a-z])")
# Numbers in these only look like addresses.
NOT_TEXT = (b".ttf", b".otf", b".png", b".jpg", b".jpeg", b".gif", b".webp", b".icns", b".ico", b".jar")


def is_public(text):
    try:
        address = ipaddress.ip_address(text)
    except ValueError:
        return False
    # A version number like 120.0.0.0 has four parts too.
    if address.version == 4 and text.endswith(".0.0"):
        return False
    if any(address in shared for shared in SHARED):
        # The range's own first address is no machine, and is written where the range is named.
        return address not in [shared.network_address for shared in SHARED]
    return address.is_global and not address.is_multicast


def has_address(text):
    if any(is_public(found) for found in FOUR.findall(text)):
        return True
    for found in SIX.findall(text):
        parts = found.split(":")
        for start in range(len(parts)):
            # Those on the internet start with 2 or 3, ours between computers with fd7a.
            rest = ":".join(parts[start:])
            if re.match(r"(?:[23][0-9a-f]{3}|fd7a):", rest) and is_public(rest):
                return True
    return False


def one_word(entry):
    """A pattern for one line of the list. Where it has a space, any space or join will do."""
    if " " in entry:
        pattern = r"[\s_.-]*".join(map(re.escape, entry.split()))
    elif len(entry) >= 8:
        return re.escape(entry)
    else:
        pattern = re.escape(entry)
    start = r"(?<![a-z0-9])" if entry[0].isalnum() else ""
    end = r"(?![a-z0-9])" if entry[-1].isalnum() else ""
    return start + pattern + end


def read_list(file):
    """The pattern for the blocked words, and who may be named as the maker of a commit."""
    with open(file, encoding="utf-8") as lines:
        entries = [line.strip().lower() for line in lines]
    entries = [entry for entry in entries if entry and not entry.startswith("#")]
    words = [entry for entry in entries if not entry.startswith("!")]
    if not words:
        sys.exit("The list of blocked words is empty.")
    allowed = [entry[1:] for entry in entries if entry.startswith("!")]
    return re.compile("|".join(map(one_word, words))), allowed


def git(*arguments, read=None):
    run = subprocess.run(["git", *arguments], input=read, check=True, capture_output=True)
    return run.stdout


def blobs(ids):
    """What each of these files holds."""
    out = git("cat-file", "--batch", read="".join(f"{one}\n" for one in ids).encode())
    at = 0
    for one in ids:
        end = out.index(b"\n", at)
        size = int(out[at:end].split()[2])
        yield one, out[end + 1 : end + 1 + size]
        at = end + 2 + size


def main():
    arguments = sys.argv[1:]
    words, allowed, authors = None, [], False
    if arguments[:1] == ["--words"]:
        words, allowed = read_list(arguments[1])
        arguments = arguments[2:]
    if arguments[:1] == ["--authors"]:
        authors = True
        arguments = arguments[1:]
    if not arguments:
        sys.exit(__doc__)

    def wrong(data, addresses=True):
        # Without the zero bytes, so that two bytes a letter reads like one.
        text = data.replace(b"\0", b"").decode(errors="replace").lower()
        if addresses and has_address(text):
            yield "an internet address"
        if SESSION.search(text):
            yield "a session link"
        if words and words.search(text):
            yield "a blocked word"

    found = []
    messages = git("log", "--format=%H%x00%B%x00", *arguments).split(b"\0")
    for commit, message in zip(messages[0::2], messages[1::2]):
        found += [f"{commit.decode().strip()[:10]}: {what} in the message" for what in wrong(message)]

    if authors:
        made = git("log", "--format=%H%x00%an <%ae>%x00%cn <%ce>%x00", *arguments).split(b"\0")
        for commit, *people in zip(made[0::3], made[1::3], made[2::3]):
            for person in people:
                if person.decode(errors="replace").lower() in allowed:
                    continue
                found += [f"{commit.decode().strip()[:10]}: {what} in who made it" for what in wrong(person)]

    # Every file a commit adds or changes, also against the first side of a merge.
    raw = git(
        "log", "--format=commit %h", "--raw", "--no-abbrev", "--no-renames",
        "--diff-merges=first-parent", "-z", *arguments,
    ).split(b"\0")
    changed, names = {}, set()
    commit = ""
    at = 0
    while at < len(raw):
        entry = raw[at].lstrip(b"\n")
        if entry.startswith(b"commit "):
            # The first file of a commit follows its name after a new line.
            name, _, entry = entry.partition(b"\n")
            commit = name.split()[1].decode()[:10]
            entry = entry.lstrip(b"\n")
        if entry.startswith(b":"):
            mode, blob = entry.split()[1], entry.split()[3].decode()
            path = raw[at + 1]
            at += 1
            # Not a removal.
            if blob.strip("0"):
                names.add((commit, path))
                # Another repository has a name here and nothing to read.
                if mode != b"160000":
                    changed.setdefault(blob, []).append((commit, path))
        at += 1

    def shown(path):
        # A name that is itself wrong would show what it is that must not be shown.
        return "a file" if list(wrong(path)) else path.decode(errors="replace")

    for blob, data in blobs(list(changed)):
        for commit, path in changed[blob]:
            text = not path.lower().endswith(NOT_TEXT)
            found += [f"{commit}: {what} in {shown(path)}" for what in wrong(data, addresses=text)]
    for commit, path in names:
        found += [f"{commit}: {what} in the name of a file" for what in wrong(path)]

    for one in sorted(set(found)):
        print(one)
    if found:
        sys.exit(1)


if __name__ == "__main__":
    main()
