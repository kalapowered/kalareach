#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Writes Resources/Licences.txt, the notices the app must carry: every Rust crate in the core's
# build for the iPhone, and SwiftTerm. Macros run while the app is built and aren't in it. Run this
# after the dependencies change.

import collections
import json
import pathlib
import subprocess

here = pathlib.Path(__file__).resolve().parent
root = here.parent.parent


def run(*command):
    return subprocess.run(command, cwd=root, check=True, capture_output=True, text=True).stdout


tree = run("cargo", "tree", "--locked", "-p", "kr-core", "--target", "aarch64-apple-ios",
           "-e", "normal,no-proc-macro", "--prefix", "none", "-f", "{p}")
wanted = {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
packages = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1"))["packages"]

# The same text once, with the names of everything it covers.
texts = collections.OrderedDict()


def add(name, text):
    texts.setdefault("\n".join(line.rstrip() for line in text.strip().splitlines()), []).append(name)


add("SwiftTerm", (here / "swiftterm-licence.txt").read_text())
for package in sorted(packages, key=lambda p: (p["name"], p["version"])):
    if (package["name"], "v" + package["version"]) not in wanted or package["source"] is None:
        continue
    name = f'{package["name"]} {package["version"]} ({package["license"]})'
    folder = pathlib.Path(package["manifest_path"]).parent
    files = sorted(f for f in folder.iterdir()
                   if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE")))
    if not files:
        add(name, f'Licensed under {package["license"]}. By {", ".join(package["authors"]) or "its authors"}.')
    for file in files:
        add(name, file.read_text(errors="replace"))

out = ["KalaReach is free software under the GNU General Public License, version 3 or later.",
       "It contains the work listed here."]
for text, names in texts.items():
    out += ["", "-" * 40, *dict.fromkeys(names), "", text]
(here / "Resources" / "Licences.txt").write_text("\n".join(out) + "\n")
print(f"{len(wanted)} packages, {len(texts)} texts")
