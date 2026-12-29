#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Writes the licences that ship with the Android app into apps/android/app/src/main/assets/notices.txt.

It lists what is really in the app: the Rust crates the shared core links for Android, and the
libraries on the release classpath. Run it from anywhere once Gradle and Cargo work there.
"""

import json
import os
import re
import subprocess
import sys
import xml.etree.ElementTree as ET
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ANDROID = ROOT / "apps" / "android"
OUT = ANDROID / "app" / "src" / "main" / "assets" / "notices.txt"
GRADLE_HOME = Path(os.environ.get("GRADLE_USER_HOME") or Path.home() / ".gradle")
GRADLE_CACHE = GRADLE_HOME / "caches" / "modules-2" / "files-2.1"
LICENCE_FILE = re.compile(r"(?i)^(licen[cs]e|copying|copyright|notice|unlicense)")

# termlib compiles libvterm into its own native library, so no package lists it.
LIBVTERM = """libvterm (in the terminal view)

The MIT License

Copyright (c) 2008 Paul Evans <leonerd@leonerd.org.uk>

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction,
including without limitation the rights to use, copy, modify, merge, publish, distribute,
sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or
substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT
OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""


def run(args, cwd):
    return subprocess.run(args, cwd=cwd, check=True, capture_output=True, text=True).stdout


def crates():
    """Every crate linked into the core for Android, with its licence and licence files."""
    meta = json.loads(run(["cargo", "metadata", "--format-version", "1", "--locked",
                           "--filter-platform", "aarch64-linux-android"], ROOT))
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    start = next(i for i, p in packages.items() if p["name"] == "kr-core")
    seen, queue = set(), [start]
    while queue:
        node = queue.pop()
        if node in seen:
            continue
        seen.add(node)
        for dep in nodes[node]["deps"]:
            # Build scripts and tests are not in the app.
            if any(kind["kind"] is None for kind in dep["dep_kinds"]):
                queue.append(dep["pkg"])
    for i in sorted(seen, key=lambda i: (packages[i]["name"], packages[i]["version"])):
        p = packages[i]
        if p["source"] is None:
            continue
        folder = Path(p["manifest_path"]).parent
        files = sorted(f for f in folder.iterdir() if f.is_file() and LICENCE_FILE.match(f.name))
        yield p["name"], p["version"], p["license"] or "see its licence file", [
            f.read_text(errors="replace").strip() for f in files]


def libraries():
    """Every library on the release classpath, with the licences its POM names."""
    tree = run(["./gradlew", "--no-daemon", "-q", ":app:dependencies",
                "--configuration", "releaseRuntimeClasspath"], ANDROID)
    line = re.compile(r"--- ([\w.\-]+):([\w.\-]+)(?::([\w.\-+]+))?(?: -> ([\w.\-+]+))?(?: \(([*cn])\))?\s*$")
    found = set()
    for text in tree.splitlines():
        match = line.search(text)
        if match and match.group(5) != "c":
            group, name, version, resolved, _ = match.groups()
            # A bill of materials only names versions.
            if (resolved or version) and not name.endswith("-bom"):
                found.add((group, name, resolved or version))
    for group, name, version in sorted(found):
        licences = pom_licences(group, name, version)
        yield f"{group}:{name}", version, licences


def pom_licences(group, name, version, depth=0):
    poms = list((GRADLE_CACHE / group / name / version).glob(f"*/{name}-{version}.pom"))
    if not poms:
        # A platform variant may only have its module file; its licence is the main artifact's.
        return []
    root = ET.parse(poms[0]).getroot()
    space = root.tag[: root.tag.index("}") + 1] if root.tag.startswith("{") else ""
    named = [(lic.findtext(f"{space}name") or "").strip() for lic in root.iter(f"{space}license")]
    if named or depth > 4:
        return named
    parent = root.find(f"{space}parent")
    if parent is None:
        return []
    return pom_licences(parent.findtext(f"{space}groupId"), parent.findtext(f"{space}artifactId"),
                        parent.findtext(f"{space}version"), depth + 1)


def main():
    apache = (ROOT / "LICENSES" / "Apache-2.0.txt").read_text().strip()
    ofl = (ANDROID / "app" / "src" / "main" / "res" / "raw" / "jetbrains_mono_ofl.txt").read_text().strip()
    parts = [
        "KalaReach",
        (ROOT / "PLUGIN-EXCEPTION").read_text().strip(),
        (ROOT / "LICENSE").read_text().strip(),
        "Android libraries",
    ]
    unnamed = []
    for name, version, licences in libraries():
        if not licences:
            unnamed.append(f"{name} {version}")
        parts.append(f"{name} {version}\n{', '.join(licences) or 'The Apache Software License, Version 2.0'}")
    parts += [apache, LIBVTERM, "JetBrains Mono (the terminal font)", ofl, "Rust libraries"]

    # The same text once, under every crate that carries it.
    texts = defaultdict(list)
    for name, version, licence, files in crates():
        parts.append(f"{name} {version}\n{licence}")
        for text in files:
            flat = " ".join(text.split())
            if flat.startswith("Apache License Version 2.0, January 2004"):
                # The terms are already above, once. Keep only whose copyright it is.
                text = "\n".join(line.strip() for line in text.splitlines()
                                 if re.match(r"\s*Copyright (\(c\)|©|\d{4})", line))
            if text:
                texts[text].append(f"{name} {version}")
    for text, users in texts.items():
        parts += [f"Used by {', '.join(users)}:", text]

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text("\n\n".join(parts) + "\n")
    print(f"{OUT.relative_to(ROOT)}: {OUT.stat().st_size // 1024} KiB")
    if unnamed:
        print("no licence named in the POM, listed as Apache 2.0, check: " + ", ".join(unnamed), file=sys.stderr)


if __name__ == "__main__":
    main()
