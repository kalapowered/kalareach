#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Writes FakeRows.swift and FakeRows.kt: the buttons that the demo of both apps shows in an agent and in
nano. They are what the plugins offer in each state, which the plugins' own tests hold against
tests/rows.txt, so a picture of the demo never shows a button that a real session doesn't have.

Run it after a change of the plugins. The gate fails when it changes one of the files.
"""

import json
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SWIFT = ROOT / "apps/ios/Sources/App/Fake/FakeRows.swift"
KOTLIN = ROOT / "apps/android/app/src/debug/kotlin/to/kala/reach/fake/FakeRows.kt"
HEAD = """// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What the plugins offer in each state. scripts/demo-rows.py writes this file.

"""


def rows():
    """The buttons of each state, by a name such as "claudeRests"."""
    metadata = subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked"],
                              cwd=ROOT, check=True, capture_output=True, text=True).stdout
    found = {}
    for package in json.loads(metadata)["packages"]:
        plugin = package["name"].removeprefix("kr-")
        file = Path(package["manifest_path"]).parent / "tests" / "rows.txt"
        if plugin == package["name"] or not file.exists():
            continue
        for line in file.read_text("utf-8").splitlines():
            if line.startswith("== "):
                state = found[plugin + line[3:].capitalize()] = []
            else:
                button = json.loads(line)
                state.append(button | {"id": f"{plugin}/{button['id']}"})
    return sorted(found.items())


def swift(text):
    return "nil" if text is None else json.dumps(text, ensure_ascii=False)


def kotlin(text):
    return "null" if text is None else swift(text).replace("$", "\\$")


def in_swift(button):
    does = button["does"]
    if does["is"] == "pick":
        choices = "".join(
            f"            PickChoice(id: {swift(one['id'])}, name: {swift(one['name'])}, detail: {swift(one['detail'])}),\n"
            for one in does["choices"])
        does = f".pick(choices: [\n{choices}        ], now: {swift(does['now'])})"
    else:
        does = f".fill(hint: {swift(does['hint'])})" if does["is"] == "fill" else ".run"
    texts = ", ".join(f"{key}: {swift(button[key])}" for key in ("id", "name", "hint", "icon"))
    return f"        PaletteCommand({texts}, does: {does}, order: {button['order']}),\n"


def in_kotlin(button):
    does = button["does"]
    if does["is"] == "pick":
        choices = "".join(
            f"            PickChoice({', '.join(kotlin(one[key]) for key in ('id', 'name', 'detail'))}),\n"
            for one in does["choices"])
        does = f"Does.Pick(listOf(\n{choices}        ), {kotlin(does['now'])})"
    else:
        does = f"Does.Fill({kotlin(does['hint'])})" if does["is"] == "fill" else "Does.Run"
    texts = ", ".join(kotlin(button[key]) for key in ("id", "name", "hint", "icon"))
    return f"        PaletteCommand({texts}, {does}, {button['order']}u),\n"


def main():
    found = rows()
    lists = "\n".join(f"    static let {name}: [PaletteCommand] = [\n{''.join(map(in_swift, row))}    ]\n"
                      for name, row in found)
    SWIFT.write_text(f"{HEAD}#if DEBUG\nenum FakeRows {{\n{lists}}}\n#endif\n", "utf-8")
    lists = "\n".join(f"    val {name} = listOf(\n{''.join(map(in_kotlin, row))}    )\n" for name, row in found)
    imports = "".join(f"import uniffi.kr_wire.{name}\n" for name in ("Does", "PaletteCommand", "PickChoice"))
    KOTLIN.write_text(f"{HEAD}package to.kala.reach.fake\n\n{imports}\nobject FakeRows {{\n{lists}}}\n", "utf-8")


if __name__ == "__main__":
    main()
