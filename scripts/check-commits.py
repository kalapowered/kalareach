#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Fails when some commits add an internet address, or a word from a list of blocked ones.

    scripts/check-commits.py [--words <file>] [--authors] <what git log takes, such as HEAD>

It reads every commit's message and every file the commit adds or changes, names included. The
list has one word or phrase a line, matched in any case. A short word counts only on its own, a
longer one also inside another word. It says in which commit and file, and never what it found,
because the log may be public.

--authors also reads who made each commit, leaving out the name and address git has here.
"""

import ipaddress
import re
import subprocess
import sys

ADDRESS = re.compile(
    r"(?<![0-9.])(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?!\.?[0-9])"
    r"|(?<![\w:.])[23][0-9a-f]{3}:[0-9a-f:]{2,}(?![\w:])"
)
SHARED = ipaddress.ip_network("100.64.0.0/10")


def is_public(text):
    try:
        address = ipaddress.ip_address(text)
    except ValueError:
        return False
    # Version numbers have four parts too, and end like this where a machine's address doesn't.
    if address.version == 4 and text.endswith(".0"):
        return False
    if address in SHARED:
        return True
    return address.is_global and not address.is_multicast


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


def read_words(file):
    with open(file, encoding="utf-8") as lines:
        entries = [line.strip().lower() for line in lines]
    entries = [entry for entry in entries if entry and not entry.startswith("#")]
    if not entries:
        sys.exit("The list of blocked words is empty.")
    return entries


def pattern(entries):
    return re.compile("|".join(map(one_word, entries))) if entries else None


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
    entries, authors = [], False
    if arguments[:1] == ["--words"]:
        entries = read_words(arguments[1])
        arguments = arguments[2:]
    if arguments[:1] == ["--authors"]:
        authors = True
        arguments = arguments[1:]
    if not arguments:
        sys.exit(__doc__)
    words = pattern(entries)

    def wrong(data, words=words):
        # Without the zero bytes, so that two bytes a letter reads like one.
        text = data.replace(b"\0", b"").decode(errors="replace").lower()
        # A font or a picture holds numbers that only look like addresses.
        if b"\0" not in data and any(is_public(found) for found in ADDRESS.findall(text)):
            yield "an internet address"
        if words and words.search(text):
            yield "a blocked word"

    found = []
    messages = git("log", "--format=%H%x00%B%x00", *arguments).split(b"\0")
    for commit, message in zip(messages[0::2], messages[1::2]):
        found += [f"{commit.decode().strip()[:10]}: {what} in the message" for what in wrong(message)]

    if authors:
        # Whoever commits here is named on purpose. A machine's own address is not.
        own = b" ".join(git("config", "--default", "", key) for key in ("user.name", "user.email"))
        own = own.decode().lower()
        others = pattern([e for e in entries if not re.search(one_word(e), own)])
        made = git("log", "--format=%H%x00%an <%ae> %cn <%ce>%x00", *arguments).split(b"\0")
        for commit, names in zip(made[0::2], made[1::2]):
            found += [f"{commit.decode().strip()[:10]}: {what} in who made it" for what in wrong(names, others)]

    # Every file a commit adds or changes, also against the first side of a merge.
    raw = git(
        "log", "--format=commit %h", "--raw", "--no-abbrev", "--no-renames",
        "--diff-merges=first-parent", "-z", *arguments,
    ).split(b"\0")
    changed = {}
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
            # Not a removal, and not another repository.
            if blob.strip("0") and mode != b"160000":
                changed.setdefault(blob, []).append((commit, path))
        at += 1

    for blob, data in blobs(list(changed)):
        whats = list(wrong(data))
        for commit, path in changed[blob]:
            found += [f"{commit}: {what} in {path.decode(errors='replace')}" for what in whats]
    for commit, path in {entry for entries in changed.values() for entry in entries}:
        # Not the name itself, which would show it.
        found += [f"{commit}: {what} in the name of a file" for what in wrong(path)]

    for one in sorted(set(found)):
        print(one)
    if found:
        sys.exit(1)


if __name__ == "__main__":
    main()
