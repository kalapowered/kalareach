#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Fails when KalaReach itself names an agent, a shell or another program that people run in a
session. What depends on one of them belongs in its plugin.

    scripts/check-names.py             # look
    scripts/check-names.py --shorten   # look, and take out of the list what isn't needed any more

It reads the code and the texts in crates/*/src and in the apps, and the names of the files there, but
no comments and no tests. It takes the names from the plugins, which cargo knows where to find, and
those that no plugin has from the list below.

scripts/names.txt says where a name may stand, and why. A line there that isn't needed fails as well,
so the list only ever gets shorter.
"""

import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIST = "scripts/names.txt"

# The apps that a window opens in aren't here: they don't run in a session, a session runs in them.
OTHERS = """
    anthropic openai gpt sonnet haiku fable ultracode ultrathink
    zsh bash fish powershell pwsh sh cmd dash ash ksh mksh csh tcsh nu ion elvish xonsh busybox
    pico fzf sk peco hstr atuin mcfly
    ssh mosh su sudo doas run0 podman kubectl gdb irb mysql
    npm npx bun deno tsx nodejs starship
""".split()
# These are ordinary words too, so they count only as a whole string: "less", "/usr/bin/less". So does
# each name of two letters.
ORDINARY = """
    amp ash cmd conda dash git iex ion less man micro nice node rscript script setsid ssh sudo swift tig
    timeout top
""".split()
# Two pagers, the language R, `env`, `time` and GNU screen, whose names are words of ours: a file ends
# in ".env", and a session has a screen.
OURS = ["more", "most", "r", "env", "time", "screen"]
# How the names of a shell's scripts end.
SCRIPTS = {".sh": "sh", ".ps1": "powershell"}

TESTS = re.compile(r"/(tests?|testdata|androidTest|debug|Fake|UITests)/|[/_]tests\.rs$")
# Of Rust, Swift, Kotlin and Java.
CODE = re.compile(
    r"""
      (?P<comment> //[^\n]* | /\*.*?\*/ )
    | (?P<string> b?r?(?P<hashes>\#+)".*?"(?P=hashes) | b?r".*?" | \"{3}.*?\"{3} | b?"(?:\\.|[^"\\])*" )
    | '(?:\\(?:u\{[^}]*\}|u[0-9a-fA-F]{4}|x..|.)|[^\\'])'
    | (?P<word> [A-Za-z_]\w* )
    | .
    """,
    re.X | re.S,
)
XML = re.compile(r"(?P<comment><!--.*?-->)|(?P<string>[^<>]+)|.", re.S)


def tracked(*where):
    files = subprocess.run(
        ["git", "-C", ROOT, "ls-files", "-z", "--", *where], capture_output=True, check=True
    )
    return [name for name in files.stdout.decode().split("\0") if name and (ROOT / name).is_file()]


def manifests():
    """The file of each plugin: `programs/htop.toml` for one without code, `codex/codex.toml` for others."""
    told = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked"], cwd=ROOT, stdout=subprocess.PIPE
    )
    if told.returncode:
        sys.exit("cargo can't say where the plugins are")
    packages = json.loads(told.stdout)["packages"]
    all_of_them = next(package for package in packages if package["name"] == "kr-plugins")
    folder = Path(all_of_them["manifest_path"]).parent.parent
    files = [*folder.glob("programs/*.toml"), *folder.glob("*/*.toml")]
    return [file for file in files if file.parent.name in ("programs", file.stem)]


def names():
    known = set(OTHERS)
    for file in manifests():
        manifest = tomllib.loads(file.read_text())
        program = manifest.get("program", manifest)
        shells = [kind["name"] for kind in manifest.get("shell", {}).get("kinds", [])]
        parents = program.get("parents", [])
        for name in program.get("commands", []) + program.get("called", []) + parents + shells:
            known.add(name.lower())
    return known - set(OURS)


class Finder:
    def __init__(self, known):
        ordinary = {name for name in known if name in ORDINARY or len(name) < 3}
        sure = known - ordinary
        # Also inside a longer word: `codexes`. A short one only as a word, or in the name of a file
        # such as `.bashrc`: `nanos` isn't about nano.
        long = sorted((name for name in sure if len(name) > 4), key=len, reverse=True)
        short = sorted(name for name in sure if len(name) <= 4)
        self.long = re.compile("|".join(long))
        self.short = re.compile(r"(?<![a-z])(%s)(?:rc|env)?(?![a-z])" % "|".join(short))
        # Not `/bin/sh`, which every Unix has for its own use, whatever anybody's shell is.
        whole = "|".join(sorted(ordinary))
        self.whole = re.compile(r'b?r?#*"(?!/bin/sh")(?:[^"]*[/\\])?(%s)(?:\.exe)?"#*' % whole)

    def words(self, text):
        """In an identifier, a text or a path: `isZshPrompt`, `CLAUDE_CONFIG_DIR`."""
        apart = re.sub(r"(?<=[a-z0-9])(?=[A-Z])|(?<=[A-Z])(?=[A-Z][a-z])", " ", text).lower()
        return self.long.findall(text.lower()) + self.short.findall(apart)

    def file(self, file):
        """Each name in a file, with its line, or 0 for the name of the file itself."""
        for name in self.words(file):
            yield 0, name
        ending = Path(file).suffix
        if file.startswith("crates/") and ending in SCRIPTS:
            yield 0, SCRIPTS[ending]
        if ending in (".rs", ".swift", ".kt", ".java"):
            tokens = CODE
        elif ending == ".xml" and "/res/values" in file:
            tokens = XML
        else:
            return
        text = (ROOT / file).read_text()
        tokens = list(tokens.finditer(text))
        for token in without_tests(tokens) if ending == ".rs" else tokens:
            if token.lastgroup in ("word", "string"):
                whole = self.whole.fullmatch(token[0])
                for name in self.words(token[0]) + ([whole[1]] if whole else []):
                    yield text.count("\n", 0, token.start()) + 1, name


def without_tests(tokens):
    """Leaves out what `#[cfg(test)]` or `#[test]` stands in front of."""
    kept, at = [], 0
    while at < len(tokens):
        ahead = "".join(token[0] for token in tokens[at : at + 12] if not token[0].isspace())
        if re.match(r"#\[(cfg\((test|all\(test\b)|(\w+::)*test\b)", ahead):
            at = after_item(tokens, at)
        else:
            kept.append(tokens[at])
            at += 1
    return kept


def after_item(tokens, at):
    """Where the item ends whose attributes start here."""
    depth, attribute = 0, False
    while at < len(tokens):
        text = tokens[at][0]
        at += 1
        if text == "#" and depth == 0:
            attribute = True
        elif text in ("(", "[", "{"):
            depth += 1
        elif text in (")", "]", "}"):
            depth -= 1
            if depth < 0:
                return at - 1
            if depth == 0 and text == "}":
                return at
            if depth == 0 and text == "]":
                attribute = False
        elif text in (";", ",") and depth == 0 and not attribute:
            return at
    return at


class Line:
    """One of the list: a file or a folder, and the names that may stand there."""

    def __init__(self, number, place, names):
        self.number, self.place, self.names, self.found = number, place, names, set()

    def allows(self, file, name):
        inside = file.startswith(self.place) if self.place.endswith("/") else file == self.place
        for allowed in self.names:
            if inside and allowed in (name, "*"):
                self.found.add(allowed)
                return True
        return False


def lines():
    reason, found = False, []
    for number, line in enumerate((ROOT / LIST).read_text().splitlines(), 1):
        if not line.strip():
            reason = False
        elif line.startswith("#"):
            reason = True
        elif reason:
            place, *names = line.split()
            found.append(Line(number, place, names))
        else:
            sys.exit(f"{LIST}:{number}: needs a reason in the lines above it")
    return found


def shorten(listed):
    text = (ROOT / LIST).read_text().splitlines()
    for line in listed:
        needed = [name for name in line.names if name in line.found]
        text[line.number - 1] = " ".join([line.place, *needed]) if needed else None
    head, *paragraphs = "\n".join(line for line in text if line is not None).split("\n\n")
    # One whose lines are all gone needs no reason either.
    kept = [each for each in paragraphs if not each.splitlines()[-1].startswith("#")]
    (ROOT / LIST).write_text("\n\n".join([head, *kept]) + "\n")


def main():
    finder, listed, bad = Finder(names()), lines(), False
    code = [file for file in tracked(":(glob)crates/*/src/**", "apps") if not TESTS.search(file)]
    if not code:
        sys.exit("there is no code where this looks for it")
    for file in code:
        for number, name in finder.file(file):
            # Every line is asked, or a second one that allows it too would look unneeded.
            if not any([line.allows(file, name) for line in listed]):
                print(f"{file}:{number}: names {name}" if number else f"{file}: is named after {name}")
                bad = True
    if bad:
        print("What depends on one of these belongs in its plugin. (Is it an ordinary word? See ORDINARY.)")
    if "--shorten" in sys.argv:
        shorten(listed)
        sys.exit(bad)
    long = False
    for line in listed:
        if unneeded := [name for name in line.names if name not in line.found]:
            print(f"{LIST}:{line.number}: {line.place} doesn't name {' '.join(unneeded)} any more")
            long = True
    if long:
        print("--shorten takes that out of the list.")
    sys.exit(bad or long)


main()
