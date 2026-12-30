#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Writes crates/kr/licences.txt, the work of others that is in `kr` and in its plugins, with the
notices that go along with it. `kr licences` prints it below KalaReach's own licence.

Run it after a change of Cargo.lock. It writes the same bytes on every computer, and the gate fails
when they aren't those in the repository. It stops at a library whose notice it can't find.
"""

import html
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "crates" / "kr" / "licences.txt"
# What release/release.sh builds, and what the plugins are built as.
PROGRAMS = ["aarch64-apple-darwin", "x86_64-apple-darwin", "aarch64-unknown-linux-musl",
            "x86_64-unknown-linux-musl", "x86_64-pc-windows-msvc"]
MODULES = ["wasm32-unknown-unknown"]
OURS = "git+https://github.com/kalapowered/"
# Rust's own library has these only on systems that `kr` isn't built for.
ELSEWHERE = {"fortanix-sgx-abi", "vex-sdk", "wasip1"}

LICENCE_FILE = re.compile(r"(?i)^(licen[cs]e|copying|copyright|notice|unlicense)")
COPYRIGHT = re.compile(r"(?i)^\W*(copyright\b|\(c\)|©)")
ALL_RIGHTS = re.compile(r"(?i)^all rights reserved\.?$")
TITLE = re.compile(r"(?i)^\W*(the )?(mit|isc|zlib)( license)?\W*(\(?(mit|isc)( license)?\)?)?\W*$")
MIT = "permission is hereby granted, free of charge, to any person obtaining a copy of this software"


def run(*command):
    return subprocess.run(command, cwd=ROOT, check=True, capture_output=True, text=True).stdout


def names(package, targets):
    """The libraries that are in it, without those of the macros, which run only while it is built."""
    chosen = [part for target in targets for part in ("--target", target)]
    tree = run("cargo", "tree", "--locked", "-p", package, *chosen,
               "-e", "normal,no-proc-macro", "--prefix", "none", "-f", "{p}")
    return {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}


def parted(text):
    """Whose copyright a text names at its top, and the terms below. Those are often the same."""
    lines = [line.rstrip() for line in text.strip().splitlines()]
    whose = []
    if " ".join(text.split()).startswith("Apache License Version 2.0, January 2004"):
        # Apache's text has the place for it at its end.
        return [line.strip() for line in lines if re.match(r"\s*Copyright (\(c\)|©|\d{4})", line)], None
    while lines and (not lines[0] or any(kind.match(lines[0]) for kind in (TITLE, COPYRIGHT, ALL_RIGHTS))):
        line = lines.pop(0).strip()
        if line and not TITLE.match(line):
            whose.append(line)
    return whose, "\n".join(lines)


def same(terms):
    """Two texts that differ only in their line breaks and quotes are one."""
    return " ".join(terms.translate(str.maketrans("“”‘’", "\"\"''")).split()).lower()


wanted = names("kr", PROGRAMS) | names("kr-plugins", MODULES)
packages = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1"))["packages"]
apache = (ROOT / "LICENSES" / "Apache-2.0.txt").read_text(encoding="utf-8").strip()
# The terms once, below all that they are for: their text, and then name and copyright of each.
found = {}


def add(name, text, by=()):
    whose, terms = parted(text)
    terms = apache if terms is None else terms
    found.setdefault(same(terms), (terms, {}))[1].setdefault(name, []).extend([*by, *whose])


count = 0
# Those that don't carry their licence with them, and who made them.
bare = []
for package in sorted(packages, key=lambda package: (package["name"], package["version"])):
    if (package["name"], "v" + package["version"]) not in wanted:
        continue
    if package["source"] is None or package["source"].startswith(OURS):
        continue
    count += 1
    name = f'{package["name"]} {package["version"]} ({package["license"]})'
    folder = Path(package["manifest_path"]).parent
    files = sorted(file for file in folder.iterdir() if file.is_file() and LICENCE_FILE.match(file.name))
    for file in files:
        add(name, file.read_text(encoding="utf-8", errors="replace"))
    if not files:
        by = ", ".join(re.sub(r" <.*?>", "", author) for author in package["authors"])
        bare.append((name, [f'By {by or "the authors of " + package["repository"]}']))

# Rust's own library, and what is in it. Every toolchain brings the list along.
page = Path(run("rustc", "--print", "sysroot").strip()) / "share" / "doc" / "rust" / "COPYRIGHT-library.html"
own, *inside = page.read_text(encoding="utf-8").split("<h3>\N{PACKAGE} ")
plain = [html.unescape(re.sub(r"<.*?>", "", line)).strip() for line in own.splitlines()]
bare.append(("Rust's standard library (MIT OR Apache-2.0)",
             [line for line in plain if line.startswith("Copyright: ")]))
for part in inside:
    library, version, licence = re.match(r"(?s)([\w-]+?)-(\d\S*)</h3>.*?<b>License:</b> (.*?)</p>", part).groups()
    if library in ELSEWHERE:
        continue
    texts = re.findall(r"(?s)<pre>\n?(.*?)</pre>", part)
    if not texts:
        sys.exit(f"Rust's library has {library} in it, and its notice has to be added here by hand")
    for text in texts:
        add(f"{library} {version} ({licence}), in Rust's library", html.unescape(text))

mit = next(terms for key, (terms, _) in found.items() if key.startswith(MIT))
for name, by in bare:
    if "MIT" in name:
        add(name, mit, by)
    elif "(Unlicense)" not in name:
        sys.exit(f"{name} has no licence file, so its notice has to be added here by hand")
add("musl (MIT), in kr for Linux", (ROOT / "scripts" / "musl-copyright.txt").read_text(encoding="utf-8"))

out = []
for terms, users in found.values():
    out.append("-" * 72 + "\n")
    for name, whose in users.items():
        out += [name + "\n", *(f"    {line}\n" for line in dict.fromkeys(whose))]
    out.append("\n" + terms + "\n\n")
OUT.write_text("".join(out), encoding="utf-8", newline="\n")
print(f"{OUT.relative_to(ROOT)}: {count} libraries, {len(found)} texts, {OUT.stat().st_size // 1024} KiB")
