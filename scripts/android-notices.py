#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Writes the licences that ship with the Android app into apps/android/app/src/main/assets/notices.txt.

It lists what is really in the app: the Rust crates the shared core links for Android, and the
libraries on the release classpath, with the licence texts they carry. It stops at a library whose
licence it doesn't know. Run it from anywhere once Gradle and Cargo work there.
"""

import json
import os
import re
import subprocess
import sys
import xml.etree.ElementTree as ET
import zipfile
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ANDROID = ROOT / "apps" / "android"
OUT = ANDROID / "app" / "src" / "main" / "assets" / "notices.txt"
GRADLE_HOME = Path(os.environ.get("GRADLE_USER_HOME") or Path.home() / ".gradle")
GRADLE_CACHE = GRADLE_HOME / "caches" / "modules-2" / "files-2.1"
LICENCE_FILE = re.compile(r"(?i)^(licen[cs]e|copying|copyright|notice|unlicense)")
# What may be in the app. Google's own libraries come under its SDK terms.
ACCEPTED = re.compile(r"(?i)apache|\bMIT\b|BSD|Android Software Development Kit")

# datastore carries a copy of protobuf's Java library without its licence.
PROTOBUF = """Copyright 2008 Google Inc.  All rights reserved.

Redistribution and use in source and binary forms, with or without modification, are permitted
provided that the following conditions are met:

    * Redistributions of source code must retain the above copyright notice, this list of
      conditions and the following disclaimer.
    * Redistributions in binary form must reproduce the above copyright notice, this list of
      conditions and the following disclaimer in the documentation and/or other materials provided
      with the distribution.
    * Neither the name of Google Inc. nor the names of its contributors may be used to endorse or
      promote products derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR
IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND
FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR
CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER
IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT
OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE."""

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
    """Every library on the release classpath, with its licences and the texts its archive holds."""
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
        yield f"{group}:{name}", version, licences, list(carried(group, name, version))


def carried(group, name, version):
    """The licence texts inside a library's jar or aar, Google's lists of what it uses among them."""
    folder = GRADLE_CACHE / group / name / version
    # Gradle keeps an archive under the name its publisher gives it, which need not be the library's.
    archives = [a for a in folder.glob("*/*.[ja]ar") if not a.name.endswith(("-sources.jar", "-javadoc.jar"))]
    # A list of dependencies fetches no archives; without them the texts would be left out unseen.
    if not archives and not only_names_others(folder, name, version):
        sys.exit(f"{group}:{name} {version} has not been fetched: resolve the release classpath first")
    for archive in archives:
        with zipfile.ZipFile(archive) as packed:
            inside = packed.namelist()
            if "third_party_licenses.json" in inside:
                index = json.loads(packed.read("third_party_licenses.json"))
                texts = packed.read("third_party_licenses.txt")
                for at in index.values():
                    yield texts[at["start"]:at["start"] + at["length"]].decode(errors="replace")
            for each in inside:
                if re.match(r"(?i)(META-INF/)?(licen[cs]e|notice|copying)", each) and not each.endswith("/"):
                    yield packed.read(each).decode(errors="replace")


def only_names_others(folder, name, version):
    """Whether a library has no archive of its own: it only sends on to others."""
    modules = list(folder.glob(f"*/{name}-{version}.module"))
    if modules:
        said = modules[0].read_text()
        files = any(each.get("files") for each in json.loads(said).get("variants", []))
        return '"available-at"' in said or not files
    poms = list(folder.glob(f"*/{name}-{version}.pom"))
    return bool(poms) and "<packaging>pom</packaging>" in poms[0].read_text()


def trimmed(text):
    """Apache's terms are in the file once; of another copy only whose copyright it is stays."""
    text = text.strip()
    if " ".join(text.split()).startswith("Apache License Version 2.0, January 2004"):
        return "\n".join(line.strip() for line in text.splitlines()
                         if re.match(r"\s*Copyright (\(c\)|©|\d{4})", line))
    return text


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
    # The same text once, under everything that carries it.
    texts = defaultdict(list)
    for name, version, licences, carries in libraries():
        if not any(ACCEPTED.search(licence) for licence in licences):
            sys.exit(f"{name} {version} names no licence that may be in the app: {licences or 'none'}")
        parts.append(f"{name} {version}\n{', '.join(licences)}")
        for text in filter(None, map(trimmed, carries)):
            texts[text].append(f"{name} {version}")
        if name == "androidx.datastore:datastore-preferences-external-protobuf":
            texts[PROTOBUF].append(f"{name} {version}")
    parts += [apache, LIBVTERM, "JetBrains Mono (the terminal font)", ofl]
    raw = ANDROID / "app" / "src" / "main" / "res" / "raw"
    parts += ["Signs in the terminal, cut from DejaVu Sans Mono", (raw / "dejavu_signs_license.txt").read_text().strip()]
    parts += ["Signs in the terminal, cut from Noto Sans Symbols and Noto Sans Math",
              (raw / "noto_signs_ofl.txt").read_text().strip(), "Rust libraries"]

    for name, version, licence, files in crates():
        parts.append(f"{name} {version}\n{licence}")
        for text in filter(None, map(trimmed, files)):
            texts[text].append(f"{name} {version}")
    for text, users in texts.items():
        parts += [f"Used by {', '.join(dict.fromkeys(users))}:", text]

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text("\n\n".join(parts) + "\n")
    print(f"{OUT.relative_to(ROOT)}: {OUT.stat().st_size // 1024} KiB")


if __name__ == "__main__":
    main()
