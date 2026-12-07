#!/usr/bin/env python3
"""Writes latest.json, the pointer that scripts/install.sh and the update notice read.

    make-tester-latest.py --archives DIR --sums SHA256SUMS --root ROOT --kr-release PROGRAM --output FILE
    make-tester-latest.py --check FILE
    make-tester-latest.py --self-test [--list | --exact CASE]

DIR holds the four archives of one release. Each is unpacked into a folder of its own and accepted
only if `kr-release verify --tree <folder> --root ROOT` accepts it; the release, the sequence and the
target then come from the manifest that verify accepted, and the length and the SHA-256 from the
archive itself, which must be the one SHA256SUMS lists. Nothing is written unless all four pass.
The file carries no digest of the root: install.sh holds that.

The shape (docs/host/install-script.md) is written one field to a line, so that a shell reads it
with awk:

    {
      "schema": 1,
      "release": "0.1.0+0123456789ab",
      "sequence": 7,
      "targets": {
        "aarch64-apple-darwin": {
          "url": "<release base>/host/v<release, + as %2B>/kalareach-<target>-<release, + as %2B>.tar.gz",
          "length": 12345678,
          "sha256": "<64 lower-case hexadecimal digits>"
        },
        ...
      }
    }
"""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile

TARGETS = (
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-gnu",
)
RELEASE_BASE = "https://github.com/kalapowered/kalareach/releases/download"
RELEASE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+\+[0-9a-f]{12}$")
DIGEST = re.compile(r"^[0-9a-f]{64}$")
ARCHIVE = re.compile(r"^kalareach-(?P<target>[a-z0-9_]+(?:-[a-z0-9_]+)+)-(?P<release>[0-9.]+\+[0-9a-f]{12})\.tar\.gz$")
LARGEST_ARCHIVE = 1 << 30
VERIFY_SECONDS = 900


class Refused(Exception):
    pass


def tag(release):
    return release.replace("+", "%2B")


def archive_name(target, release):
    return "kalareach-%s-%s.tar.gz" % (target, release)


def archive_url(target, release):
    return "%s/host/v%s/kalareach-%s-%s.tar.gz" % (RELEASE_BASE, tag(release), target, tag(release))


def validate(document):
    """Holds a pointer to its shape; raises Refused at the first field that is out of it."""
    if not isinstance(document, dict) or list(document) != ["schema", "release", "sequence", "targets"]:
        raise Refused("the pointer's members are schema, release, sequence and targets")
    if document["schema"] != 1 or isinstance(document["schema"], bool):
        raise Refused("the schema is 1")
    release = document["release"]
    if not isinstance(release, str) or not RELEASE.match(release):
        raise Refused("the release is <version>+<twelve hexadecimal digits>")
    sequence = document["sequence"]
    if not isinstance(sequence, int) or isinstance(sequence, bool) or not 0 <= sequence < 10**18:
        raise Refused("the sequence is a whole number below 10**18")
    targets = document["targets"]
    if not isinstance(targets, dict) or list(targets) != list(TARGETS):
        raise Refused("targets holds one entry for each of %s, in that order" % ", ".join(TARGETS))
    for target, entry in targets.items():
        if not isinstance(entry, dict) or list(entry) != ["url", "length", "sha256"]:
            raise Refused("the entry of %s holds url, length and sha256" % target)
        if entry["url"] != archive_url(target, release):
            raise Refused("the url of %s is not the release's own address under %s" % (target, RELEASE_BASE))
        length = entry["length"]
        if not isinstance(length, int) or isinstance(length, bool) or not 0 < length <= LARGEST_ARCHIVE:
            raise Refused("the length of %s is between 1 and %d" % (target, LARGEST_ARCHIVE))
        if not isinstance(entry["sha256"], str) or not DIGEST.match(entry["sha256"]):
            raise Refused("the sha256 of %s is 64 lower-case hexadecimal digits" % target)


def render(document):
    return json.dumps(document, indent=2) + "\n"


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def read_sums(path):
    sums = {}
    with open(path, "rb") as handle:
        data = handle.read()
    if b"\r" in data:
        raise Refused("SHA256SUMS holds a carriage return")
    for line in data.decode("utf-8").splitlines():
        match = re.match(r"^([0-9a-f]{64})  ([^/\s]+)$", line)
        if not match or match.group(2) in sums:
            raise Refused("SHA256SUMS has a line that is not '<digest>  <name>', or a name twice: %r" % line[:100])
        sums[match.group(2)] = match.group(1)
    return sums


def unpack(archive, destination):
    if not hasattr(tarfile, "data_filter"):
        raise Refused("this Python cannot unpack an archive safely (it has no tarfile data filter)")
    with tarfile.open(archive, "r:gz") as handle:
        handle.extractall(destination, filter="data")


def verify(kr_release, tree, root):
    result = subprocess.run(
        [kr_release, "verify", "--tree", tree, "--root", root],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=VERIFY_SECONDS,
        check=False,
    )
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).decode("utf-8", "replace").strip()[:500]
        raise Refused("kr-release verify does not accept %s: %s" % (os.path.basename(tree), detail))


def manifest(tree):
    with open(os.path.join(tree, "release.json"), "rb") as handle:
        signed = json.load(handle)["signed"]
    sequence = signed["sequence"]
    if not isinstance(sequence, str) or not re.match(r"^[0-9]{1,18}$", sequence):
        raise Refused("the manifest's sequence is not a whole number")
    return signed["release"], int(sequence), signed["target"]


def build(archives, sums_path, root, kr_release):
    names = sorted(name for name in os.listdir(archives) if name.endswith(".tar.gz"))
    found = {}
    for name in names:
        match = ARCHIVE.match(name)
        if not match or match.group("target") in found:
            raise Refused("%s is not the name of one archive of a release" % name)
        found[match.group("target")] = (name, match.group("release"))
    if sorted(found) != sorted(TARGETS):
        raise Refused("the archives are for %s, and must be for %s" % (sorted(found), sorted(TARGETS)))
    sums = read_sums(sums_path)
    releases, sequences, entries = set(), set(), {}
    for target in TARGETS:
        name, named_release = found[target]
        path = os.path.join(archives, name)
        with tempfile.TemporaryDirectory(prefix="latest-verify-") as folder:
            unpack(path, folder)
            tree = os.path.join(folder, name[: -len(".tar.gz")])
            verify(kr_release, tree, root)
            release, sequence, manifest_target = manifest(tree)
        if release != named_release or manifest_target != target:
            raise Refused("%s is not the release and target that its manifest names" % name)
        digest = sha256_file(path)
        if sums.get(name) != digest:
            raise Refused("SHA256SUMS does not list %s at its digest %s" % (name, digest))
        releases.add(release)
        sequences.add(sequence)
        entries[target] = {"url": archive_url(target, release), "length": os.path.getsize(path), "sha256": digest}
    if len(releases) != 1 or len(sequences) != 1:
        raise Refused("the four archives are not of one release and one sequence")
    document = {"schema": 1, "release": releases.pop(), "sequence": sequences.pop(), "targets": entries}
    validate(document)
    return document


def write(path, text):
    folder = os.path.dirname(os.path.abspath(path))
    handle, temporary = tempfile.mkstemp(prefix=".latest-", dir=folder)
    try:
        with os.fdopen(handle, "w") as out:
            out.write(text)
        os.chmod(temporary, 0o644)
        os.replace(temporary, path)
    except BaseException:
        if os.path.exists(temporary):
            os.remove(temporary)
        raise


# The tool's own cases. Each makes four archives in a folder of its own and a stand-in for
# `kr-release verify` that refuses a tree holding a file named REFUSE; nothing outside the folder is
# touched and no process is started but the stand-in.

def make_archives(folder, release="0.1.0+0123456789ab", sequence="7", refuse_target=None, other_release=None):
    archives = os.path.join(folder, "archives")
    os.mkdir(archives)
    lines = []
    for index, target in enumerate(TARGETS):
        used = other_release if other_release and index == 1 else release
        top = "kalareach-%s-%s" % (target, used)
        stage = os.path.join(folder, "stage-" + target)
        os.makedirs(os.path.join(stage, top, "bin"))
        with open(os.path.join(stage, top, "bin", "kr"), "w") as handle:
            handle.write("a program of %s\n" % target)
        manifest_text = json.dumps({"signed": {"release": used, "sequence": sequence, "target": target}})
        with open(os.path.join(stage, top, "release.json"), "w") as handle:
            handle.write(manifest_text)
        if target == refuse_target:
            with open(os.path.join(stage, top, "REFUSE"), "w") as handle:
                handle.write("x")
        path = os.path.join(archives, top + ".tar.gz")
        with tarfile.open(path, "w:gz") as handle:
            handle.add(os.path.join(stage, top), arcname=top)
        lines.append("%s  %s\n" % (sha256_file(path), top + ".tar.gz"))
    sums = os.path.join(folder, "SHA256SUMS")
    with open(sums, "w") as handle:
        handle.write("".join(lines))
    root = os.path.join(folder, "root.json")
    with open(root, "w") as handle:
        handle.write("{}\n")
    verifier = os.path.join(folder, "kr-release")
    with open(verifier, "w") as handle:
        handle.write(
            "#!/bin/sh\n"
            '[ "$1" = verify ] && [ "$2" = --tree ] && [ "$4" = --root ] || exit 2\n'
            'printf \'%s\\n\' "$5" >> "$(dirname "$0")/verified"\n'
            '[ ! -e "$3/REFUSE" ] || exit 1\n'
        )
    os.chmod(verifier, 0o755)
    return archives, sums, root, verifier


def attempt(folder, **options):
    archives, sums, root, verifier = make_archives(folder, **options)
    output = os.path.join(folder, "latest.json")
    try:
        write(output, render(build(archives, sums, root, verifier)))
        return None, output, root, folder
    except Refused as refusal:
        return str(refusal), output, root, folder


def case_writes_a_pointer_for_verified_archives(folder):
    refusal, output, root, _ = attempt(folder)
    assert refusal is None, refusal
    with open(output) as handle:
        text = handle.read()
    document = json.loads(text)
    validate(document)
    assert text == render(document)
    assert "root" not in text.replace(RELEASE_BASE, "")
    assert document["release"] == "0.1.0+0123456789ab" and document["sequence"] == 7
    for target in TARGETS:
        path = os.path.join(folder, "archives", archive_name(target, document["release"]))
        assert document["targets"][target]["sha256"] == sha256_file(path)
        assert document["targets"][target]["length"] == os.path.getsize(path)
    with open(os.path.join(folder, "verified")) as handle:
        assert len(handle.read().split()) == len(TARGETS)


def case_refuses_an_archive_that_verify_refuses(folder):
    refusal, output, _, _ = attempt(folder, refuse_target="aarch64-unknown-linux-gnu")
    assert refusal is not None and "aarch64-unknown-linux-gnu" in refusal, refusal
    assert not os.path.exists(output)
    assert not [name for name in os.listdir(folder) if name.startswith(".latest-")]


def case_refuses_digests_that_the_sums_do_not_list(folder):
    archives, sums, root, verifier = make_archives(folder)
    with open(sums) as handle:
        lines = handle.read().splitlines()
    lines[0] = "1" * 64 + lines[0][64:]
    with open(sums, "w") as handle:
        handle.write("\n".join(lines) + "\n")
    try:
        build(archives, sums, root, verifier)
    except Refused as refusal:
        assert "SHA256SUMS" in str(refusal)
        return
    raise AssertionError("an archive that the sums do not list was accepted")


def case_refuses_archives_of_two_releases(folder):
    refusal, output, _, _ = attempt(folder, other_release="0.1.0+aaaaaaaaaaaa")
    assert refusal is not None
    assert not os.path.exists(output)


def case_refuses_a_missing_target(folder):
    archives, sums, root, verifier = make_archives(folder)
    os.remove(os.path.join(archives, archive_name("x86_64-apple-darwin", "0.1.0+0123456789ab")))
    try:
        build(archives, sums, root, verifier)
    except Refused:
        return
    raise AssertionError("three archives were accepted")


def case_holds_the_shape(folder):
    release = "0.1.0+0123456789ab"
    good = {
        "schema": 1,
        "release": release,
        "sequence": 1,
        "targets": {t: {"url": archive_url(t, release), "length": 5, "sha256": "a" * 64} for t in TARGETS},
    }
    validate(good)
    bad = []
    for edit in (
        lambda d: d.__setitem__("root", "a" * 64),
        lambda d: d.__setitem__("schema", 2),
        lambda d: d.__setitem__("release", "0.1.0"),
        lambda d: d["targets"].pop(TARGETS[0]),
        lambda d: d["targets"][TARGETS[0]].__setitem__("url", "http://" + d["targets"][TARGETS[0]]["url"][8:]),
        lambda d: d["targets"][TARGETS[0]].__setitem__("url", "https://example.invalid/a.tar.gz"),
        lambda d: d["targets"][TARGETS[0]].__setitem__("length", 0),
        lambda d: d["targets"][TARGETS[0]].__setitem__("length", "5"),
        lambda d: d["targets"][TARGETS[0]].__setitem__("sha256", "A" * 64),
        lambda d: d["targets"][TARGETS[0]].__setitem__("extra", 1),
    ):
        document = json.loads(json.dumps(good))
        edit(document)
        try:
            validate(document)
            bad.append(document)
        except Refused:
            pass
    assert not bad, "accepted: %r" % bad[:1]


CASES = {
    name[len("case_"):]: function for name, function in sorted(globals().items()) if name.startswith("case_")
}


def self_test(exact):
    if exact is not None and exact not in CASES:
        print("no such case: %s" % exact, file=sys.stderr)
        return 2
    failed = 0
    for name, function in CASES.items():
        if exact is not None and name != exact:
            continue
        with tempfile.TemporaryDirectory(prefix="latest-case-") as folder:
            try:
                function(folder)
                print("ok %s" % name)
            except Exception as problem:  # a failed assertion or a refusal that the case did not expect
                failed += 1
                print("FAIL %s: %s %s" % (name, type(problem).__name__, problem), file=sys.stderr)
    return 1 if failed else 0


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--archives")
    parser.add_argument("--sums")
    parser.add_argument("--root")
    parser.add_argument("--kr-release")
    parser.add_argument("--output")
    parser.add_argument("--check")
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--exact")
    options = parser.parse_args(argv)
    if options.self_test:
        if options.list:
            print("\n".join(CASES))
            return 0
        return self_test(options.exact)
    try:
        if options.check:
            with open(options.check) as handle:
                validate(json.load(handle))
            return 0
        if not all((options.archives, options.sums, options.root, options.kr_release, options.output)):
            parser.error("--archives, --sums, --root, --kr-release and --output are all needed")
        write(options.output, render(build(options.archives, options.sums, options.root, options.kr_release)))
    except (Refused, ValueError, KeyError, OSError, tarfile.TarError, subprocess.TimeoutExpired) as refusal:
        print("make-tester-latest: %s: %s" % (type(refusal).__name__, refusal), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
