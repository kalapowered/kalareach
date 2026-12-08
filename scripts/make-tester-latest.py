#!/usr/bin/env python3
"""Writes latest.json, the pointer that scripts/install.sh and the update notice read.

    make-tester-latest.py --archives DIR --sums SHA256SUMS --kr-release PROGRAM --output FILE
    make-tester-latest.py --check FILE
    make-tester-latest.py --self-test [--list | --exact CASE]

DIR holds the four archives of one release. Each is copied once into a private folder; its length
and SHA-256 are taken from that copy, its bounds are read, the repository's own archive check
(scripts/check-release-archive.py) is run on the copy, and only then is the copy unpacked with the
system's tar, as install.sh does. The tree must carry the update channel's root, which is
release/tester-channel/root.json of this repository and must be the file whose SHA-256 install.sh
holds; it is read and checked once and copied once into the private folder, and
`kr-release verify --tree <tree> --root <copy>` must accept the tree. The release, the sequence and
the target then come from the manifest that verify accepted, and the copy must be the archive that
SHA256SUMS lists. Nothing is written unless all four pass. The file carries no digest of the root: install.sh holds that. For each accepted archive
the tool prints its expanded bytes and its count of entries.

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
import base64
import hashlib
import importlib.util
import io
import json
import os
import re
import shutil
import stat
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
RELEASE = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+\+[0-9a-f]{12}")
DIGEST = re.compile(r"[0-9a-f]{64}")
ARCHIVE = re.compile(r"kalareach-(?P<target>[a-z0-9_]+(?:-[a-z0-9_]+)+)-(?P<release>[0-9.]+\+[0-9a-f]{12})\.tar\.gz")
REPOSITORY = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ROOT_FILE = os.path.join(REPOSITORY, "release", "tester-channel", "root.json")
INSTALL_SCRIPT = os.path.join(REPOSITORY, "scripts", "install.sh")
ARCHIVE_CHECK = os.path.join(REPOSITORY, "scripts", "check-release-archive.py")
LARGEST_ARCHIVE = 1 << 30
LARGEST_POINTER = 65536
LARGEST_SUMS = 65536
LARGEST_ROOT = 1 << 20
LONGEST_RELEASE = 64
# The bounds of an archive's tree. They are set from the archive's own limit (4 times 1 GiB
# expanded) and from the kinds of file a release holds, not from a measured tree: the bytes and the
# entries that this tool prints for each accepted archive are the real numbers, and the bounds may
# be made smaller once they are known.
MAX_EXPANDED = 4 << 30
MAX_ENTRIES = 20000
VERIFY_SECONDS = 900


class Refused(Exception):
    pass


def tag(release):
    return release.replace("+", "%2B")


def archive_name(target, release):
    return "kalareach-%s-%s.tar.gz" % (target, release)


def archive_url(target, release):
    return "%s/host/v%s/kalareach-%s-%s.tar.gz" % (RELEASE_BASE, tag(release), target, tag(release))


def whole_number(value):
    """A JSON integer, and not a float, a string or a boolean (a bool is an int in Python)."""
    return type(value) is int


def validate(document):
    """Holds a pointer to its shape; raises Refused at the first field that is out of it."""
    if not isinstance(document, dict) or list(document) != ["schema", "release", "sequence", "targets"]:
        raise Refused("the pointer's members are schema, release, sequence and targets")
    if not whole_number(document["schema"]) or document["schema"] != 1:
        raise Refused("the schema is the whole number 1")
    release = document["release"]
    if not isinstance(release, str) or not RELEASE.fullmatch(release) or len(release) > LONGEST_RELEASE:
        raise Refused("the release is <version>+<twelve hexadecimal digits>, at most %d characters" % LONGEST_RELEASE)
    sequence = document["sequence"]
    if not whole_number(sequence) or not 0 <= sequence < 10**18:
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
        if not whole_number(length) or not 0 < length <= LARGEST_ARCHIVE:
            raise Refused("the length of %s is between 1 and %d" % (target, LARGEST_ARCHIVE))
        if not isinstance(entry["sha256"], str) or not DIGEST.fullmatch(entry["sha256"]):
            raise Refused("the sha256 of %s is 64 lower-case hexadecimal digits" % target)


def render(document):
    return json.dumps(document, indent=2) + "\n"


def one_member_each(pairs):
    keys = [key for key, _ in pairs]
    if len(set(keys)) != len(keys):
        raise Refused("a member is written twice")
    return dict(pairs)


def not_a_whole_number(text):
    raise Refused("a number that is not a whole number: %s" % text[:30])


def parse(data):
    """Reads the bytes of a pointer whole: size, UTF-8, line feeds, JSON with no member twice and
    no number but a whole one, the shape, and the layout that render writes."""
    if len(data) > LARGEST_POINTER:
        raise Refused("the file is longer than %d bytes" % LARGEST_POINTER)
    if b"\r" in data:
        raise Refused("the file holds a carriage return: its line ends are line feeds")
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        raise Refused("the file is not UTF-8") from None
    try:
        document = json.loads(
            text, object_pairs_hook=one_member_each, parse_float=not_a_whole_number, parse_constant=not_a_whole_number
        )
    except ValueError as problem:
        raise Refused("the file is not JSON: %s" % problem) from None
    validate(document)
    if text != render(document):
        raise Refused("the file is not in the layout of the document: two spaces, one field to a line, in order")
    return document


def check_file(path):
    with open(path, "rb") as handle:
        return parse(handle.read(LARGEST_POINTER + 1))


def digest_and_length(path):
    digest = hashlib.sha256()
    length = 0
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
            length += len(block)
    return digest.hexdigest(), length


def read_sums(path):
    sums = {}
    with open(path, "rb") as handle:
        data = handle.read(LARGEST_SUMS + 1)
    if len(data) > LARGEST_SUMS:
        raise Refused("SHA256SUMS is longer than %d bytes" % LARGEST_SUMS)
    if b"\r" in data:
        raise Refused("SHA256SUMS holds a carriage return")
    lines = data.decode("utf-8").split("\n")
    if lines[-1] == "":
        lines.pop()
    for line in lines:
        match = re.fullmatch(r"([0-9a-f]{64})  ([^/\s]+)", line)
        if not match or match.group(2) in sums:
            raise Refused("SHA256SUMS has a line that is not '<digest>  <name>', or a name twice: %r" % line[:100])
        sums[match.group(2)] = match.group(1)
    return sums


def committed_root(root_file, install_script):
    """The channel's root file, which must be the one whose SHA-256 install.sh holds."""
    with open(install_script, "rb") as handle:
        held = re.findall(r"^KR_ROOT_SHA256='([0-9a-f]{64})'$", handle.read().decode("utf-8"), re.MULTILINE)
    if len(held) != 1:
        raise Refused("install.sh does not hold one root digest")
    with open(root_file, "rb") as handle:
        root = handle.read(LARGEST_ROOT + 1)
    if len(root) > LARGEST_ROOT or hashlib.sha256(root).hexdigest() != held[0]:
        raise Refused("the root file is not the one whose SHA-256 install.sh holds")
    return root


def archive_check():
    """The repository's own archive check (scripts/check-release-archive.py): the one checker that
    the release workflow runs on each sealed archive and that an installed host's reader agrees
    with. It is loaded without writing bytecode beside it."""
    kept = sys.dont_write_bytecode
    sys.dont_write_bytecode = True
    try:
        spec = importlib.util.spec_from_file_location("check_release_archive", ARCHIVE_CHECK)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    finally:
        sys.dont_write_bytecode = kept
    return module


def check_copy(check_archive, copy, name):
    """The archive check on the one copy, before anything is unpacked. It refuses what a host refuses:
    a link or a special file, a sparse entry, a name with a backslash or a NUL, an absolute path, a
    parent or current-folder component, an entry outside the one top folder, an entry twice, two
    names that differ only in case, a file where a folder stands, a manifest that does not match
    the files, and an archive that does not carry the licence and the notices as files with
    something in them. The tool keeps no refusal of these of its own."""
    try:
        check_archive.check(copy, required=check_archive.CARRIED)
    except check_archive.Refused as refusal:
        raise Refused("%s: %s" % (name, refusal)) from None
    except (ValueError, KeyError, TypeError) as problem:
        raise Refused("%s: the archive check cannot read its manifest: %s" % (name, problem)) from None


def list_entries(archive):
    """The bounds of the archive, and what its unpacked tree must hold, read before anything is
    unpacked. The names and the kinds of the entries are the archive check's (check_copy runs it on
    the same copy before the unpack). What it does not hold is here: the number of entries, the
    expanded bytes, and the listing that check_unpacked compares with the tree that tar made.
    Returns (what the tree must hold, expanded bytes)."""
    listing = {}
    expanded = 0
    with tarfile.open(archive, "r:gz") as handle:
        for member in handle:
            if len(listing) >= MAX_ENTRIES:
                raise Refused("the archive holds more than %d entries" % MAX_ENTRIES)
            if member.isdir():
                listing[member.name] = ("dir", 0)
            else:
                expanded += member.size
                if expanded > MAX_EXPANDED:
                    raise Refused("the archive expands to more than %d bytes" % MAX_EXPANDED)
                listing[member.name] = ("file", member.size)
    for name in list(listing):
        parent = name
        while "/" in parent:
            parent = parent.rsplit("/", 1)[0]
            listing.setdefault(parent, ("dir", 0))
    return listing, expanded


def unpack(archive, destination):
    """Unpacks with the system's tar, as install.sh does."""
    result = subprocess.run(
        ["tar", "-xzf", archive, "-C", destination],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=VERIFY_SECONDS,
        check=False,
    )
    if result.returncode != 0:
        raise Refused("tar cannot unpack the archive: %s" % result.stderr.decode("utf-8", "replace").strip()[:300])


def refuse_unreadable(error):
    raise Refused("cannot read %s while checking the unpacked tree" % error.filename)


def check_unpacked(destination, listing):
    """The tree on disk must be exactly what the archive's entries list: tar and this tool read the
    archive alike, or the archive is refused."""
    found = {}
    for folder, dirs, files in os.walk(destination, followlinks=False, onerror=refuse_unreadable):
        for name in dirs + files:
            path = os.path.join(folder, name)
            relative = os.path.relpath(path, destination)
            mode = os.lstat(path)
            if stat.S_ISDIR(mode.st_mode):
                found[relative] = ("dir", 0)
            elif stat.S_ISREG(mode.st_mode):
                found[relative] = ("file", mode.st_size)
            else:
                raise Refused("the unpacked tree holds a link or a special file: %r" % relative[:100])
    if found != listing:
        raise Refused("the unpacked tree is not what the archive's entries list")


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
    if not isinstance(sequence, str) or not re.fullmatch(r"[0-9]{1,18}", sequence):
        raise Refused("the manifest's sequence is not a whole number")
    return signed["release"], int(sequence), signed["target"]


def build(archives, sums_path, kr_release, root_file=ROOT_FILE, install_script=INSTALL_SCRIPT):
    """Returns the pointer's document and, for each archive, (name, expanded bytes, entries)."""
    root = committed_root(root_file, install_script)
    names = sorted(name for name in os.listdir(archives) if name.endswith(".tar.gz"))
    found = {}
    for name in names:
        match = ARCHIVE.fullmatch(name)
        if not match or match.group("target") in found:
            raise Refused("%s is not the name of one archive of a release" % name)
        found[match.group("target")] = (name, match.group("release"))
    if sorted(found) != sorted(TARGETS):
        raise Refused("the archives are for %s, and must be for %s" % (sorted(found), sorted(TARGETS)))
    sums = read_sums(sums_path)
    check_archive = archive_check()
    releases, sequences, entries, measures = set(), set(), {}, []
    with tempfile.TemporaryDirectory(prefix="latest-verify-") as private:  # a private folder (mode 0700)
        # The root file was read once, by committed_root, which held its digest to the one in
        # install.sh. Those bytes are written here once, and every verification below reads this
        # copy: the repository's file is not read again, so a change to it after the check changes
        # nothing that is verified.
        checked_root = os.path.join(private, "root.json")
        with open(checked_root, "xb") as handle:
            handle.write(root)
        for target in TARGETS:
            name, named_release = found[target]
            source = os.path.join(archives, name)
            if os.path.islink(source) or not os.path.isfile(source):
                raise Refused("%s is not a regular file" % name)
            with tempfile.TemporaryDirectory(prefix="archive-", dir=private) as folder:
                copy = os.path.join(folder, name)
                shutil.copyfile(source, copy)  # the one read of the archive: all that follows is of the copy
                digest, length = digest_and_length(copy)
                if not 0 < length <= LARGEST_ARCHIVE:
                    raise Refused("%s is not between 1 and %d bytes" % (name, LARGEST_ARCHIVE))
                listing, expanded = list_entries(copy)
                check_copy(check_archive, copy, name)
                destination = os.path.join(folder, "tree")
                os.mkdir(destination)
                unpack(copy, destination)
                check_unpacked(destination, listing)
                tree = os.path.join(destination, name[: -len(".tar.gz")])
                try:
                    with open(os.path.join(tree, "share", "update-root.json"), "rb") as handle:
                        tree_root = handle.read(LARGEST_ROOT + 1)
                except OSError:
                    raise Refused("%s holds no share/update-root.json" % name) from None
                if tree_root != root:
                    raise Refused("the share/update-root.json of %s is not the channel's root file" % name)
                verify(kr_release, tree, checked_root)
                release, sequence, manifest_target = manifest(tree)
            if release != named_release or manifest_target != target:
                raise Refused("%s is not the release and target that its manifest names" % name)
            if sums.get(name) != digest:
                raise Refused("SHA256SUMS does not list %s at its digest %s" % (name, digest))
            releases.add(release)
            sequences.add(sequence)
            entries[target] = {"url": archive_url(target, release), "length": length, "sha256": digest}
            measures.append((name, expanded, len(listing)))
    if len(releases) != 1 or len(sequences) != 1:
        raise Refused("the four archives are not of one release and one sequence")
    document = {"schema": 1, "release": releases.pop(), "sequence": sequences.pop(), "targets": entries}
    validate(document)
    return document, measures


def write(path, text):
    parse(text.encode("utf-8"))  # the reader that refuses a bad file reads this one before it is written
    folder = os.path.dirname(os.path.abspath(path))
    handle, temporary = tempfile.mkstemp(prefix=".latest-", dir=folder)
    try:
        with os.fdopen(handle, "w", newline="\n") as out:
            out.write(text)
        os.chmod(temporary, 0o644)
        os.replace(temporary, path)
    except BaseException:
        if os.path.exists(temporary):
            os.remove(temporary)
        raise


# The tool's own cases. Each makes four archives in a folder of its own and a stand-in for
# `kr-release verify` that refuses a tree holding a file named REFUSE; nothing outside the folder is
# touched and no process is started but the stand-in and tar.

ROOT_TEXT = '{"signed": {"_type": "root", "version": 1}}\n'


class Fixture:
    def __init__(self, archives, sums, root, script, verifier):
        self.archives, self.sums, self.root, self.script, self.verifier = archives, sums, root, script, verifier

    def build(self):
        return build(self.archives, self.sums, self.verifier, self.root, self.script)


def stage_tree(folder, target, used, sequence, refuse, tree_root, carried=None):
    top = "kalareach-%s-%s" % (target, used)
    stage = os.path.join(folder, "stage-" + target)
    os.makedirs(os.path.join(stage, top, "bin"))
    os.makedirs(os.path.join(stage, top, "share"))
    texts = {
        "bin/kr": "a program of %s\n" % target,
        "share/update-root.json": tree_root,
        "share/LICENSE": "the licence of %s\n" % target,
        "share/THIRD-PARTY-NOTICES.txt": "the notices of %s\n" % target,
    }
    # `carried` changes what a tree holds of the two files that every release tree carries: the text
    # to hold in place of the fixture's, or None to leave the file out.
    for relative, text in (carried or {}).items():
        if text is None:
            del texts[relative]
        else:
            texts[relative] = text
    if refuse:
        texts["REFUSE"] = "x"
    listed = []
    for relative, text in texts.items():
        with open(os.path.join(stage, top, *relative.split("/")), "w") as handle:
            handle.write(text)
        # the manifest lists each file as the archive check reads it: its length and its digest
        # as unpadded base64url
        data = text.encode("utf-8")
        digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode("ascii")
        listed.append({"path": relative, "length": len(data), "sha256": digest})
    with open(os.path.join(stage, top, "release.json"), "w") as handle:
        handle.write(json.dumps({"signed": {"release": used, "sequence": sequence, "target": target, "files": listed}}))
    return stage, top


def make_archives(folder, release="0.1.0+0123456789ab", sequence="7", refuse_target=None, other_release=None, other_root=None, carried=None):
    archives = os.path.join(folder, "archives")
    os.mkdir(archives)
    lines = []
    for index, target in enumerate(TARGETS):
        used = other_release if other_release and index == 1 else release
        tree_root = other_root if other_root and index == 2 else ROOT_TEXT
        stage, top = stage_tree(folder, target, used, sequence, target == refuse_target, tree_root, carried)
        path = os.path.join(archives, top + ".tar.gz")
        with tarfile.open(path, "w:gz") as handle:
            handle.add(os.path.join(stage, top), arcname=top)
        lines.append("%s  %s\n" % (digest_and_length(path)[0], top + ".tar.gz"))
    sums = os.path.join(folder, "SHA256SUMS")
    with open(sums, "w") as handle:
        handle.write("".join(lines))
    root = os.path.join(folder, "root.json")
    with open(root, "w") as handle:
        handle.write(ROOT_TEXT)
    with open(os.path.join(folder, "root.expected"), "w") as handle:
        handle.write(ROOT_TEXT)
    script = os.path.join(folder, "install.sh")
    with open(script, "w") as handle:
        handle.write("KR_ROOT_SHA256='%s'\n" % digest_and_length(root)[0])
    verifier = os.path.join(folder, "kr-release")
    with open(verifier, "w") as handle:
        handle.write(
            "#!/bin/sh\n"
            '[ "$1" = verify ] && [ "$2" = --tree ] && [ "$4" = --root ] || exit 2\n'
            'printf \'%s\\n\' "$5" >> "$(dirname "$0")/verified"\n'
            'cmp -s "$5" "$(dirname "$0")/root.expected" || exit 3\n'
            '[ ! -e "$3/REFUSE" ] || exit 1\n'
            '[ -z "$KR_TEST_TOUCH" ] || printf x >> "$KR_TEST_TOUCH"\n'
        )
    os.chmod(verifier, 0o755)
    return Fixture(archives, sums, root, script, verifier)


def attempt(folder, **options):
    fixture = make_archives(folder, **options)
    output = os.path.join(folder, "latest.json")
    try:
        document, measures = fixture.build()
        write(output, render(document))
        return None, output, measures, folder
    except Refused as refusal:
        return str(refusal), output, None, folder


def refused_with(fixture, words):
    try:
        fixture.build()
    except Refused as refusal:
        assert words in str(refusal), "the refusal %r does not say %r" % (str(refusal), words)
        return
    raise AssertionError("accepted, though it must be refused for: %s" % words)


def case_writes_a_pointer_for_verified_archives(folder):
    refusal, output, measures, _ = attempt(folder)
    assert refusal is None, refusal
    with open(output) as handle:
        text = handle.read()
    document = json.loads(text)
    validate(document)
    check_file(output)
    assert text == render(document)
    assert "root" not in text.replace(RELEASE_BASE, "")
    assert document["release"] == "0.1.0+0123456789ab" and document["sequence"] == 7
    for target in TARGETS:
        path = os.path.join(folder, "archives", archive_name(target, document["release"]))
        assert document["targets"][target]["sha256"] == digest_and_length(path)[0]
        assert document["targets"][target]["length"] == os.path.getsize(path)
    with open(os.path.join(folder, "verified")) as handle:
        assert len(handle.read().split()) == len(TARGETS)
    assert [name for name, _, _ in measures] == [archive_name(t, document["release"]) for t in TARGETS]
    assert all(expanded > 0 and count >= 4 for _, expanded, count in measures), measures


def case_refuses_an_archive_that_verify_refuses(folder):
    refusal, output, _, _ = attempt(folder, refuse_target="aarch64-unknown-linux-gnu")
    assert refusal is not None and "aarch64-unknown-linux-gnu" in refusal, refusal
    assert not os.path.exists(output)
    assert not [name for name in os.listdir(folder) if name.startswith(".latest-")]


def case_refuses_digests_that_the_sums_do_not_list(folder):
    fixture = make_archives(folder)
    with open(fixture.sums) as handle:
        lines = handle.read().splitlines()
    lines[0] = "1" * 64 + lines[0][64:]
    with open(fixture.sums, "w") as handle:
        handle.write("\n".join(lines) + "\n")
    refused_with(fixture, "SHA256SUMS")


def case_refuses_archives_of_two_releases(folder):
    refusal, output, _, _ = attempt(folder, other_release="0.1.0+aaaaaaaaaaaa")
    assert refusal is not None
    assert not os.path.exists(output)


def case_refuses_a_missing_target(folder):
    fixture = make_archives(folder)
    os.remove(os.path.join(fixture.archives, archive_name("x86_64-apple-darwin", "0.1.0+0123456789ab")))
    refused_with(fixture, "must be for")


def case_refuses_an_archive_without_the_licence_or_the_notices(folder):
    # Each archive is a release tree that the archive check reads before anything is unpacked, and
    # every release tree carries both files with something in them.
    for number, (path, text, words) in enumerate(
        (
            ("share/LICENSE", None, "share/LICENSE is not in the archive"),
            ("share/THIRD-PARTY-NOTICES.txt", None, "share/THIRD-PARTY-NOTICES.txt is not in the archive"),
            ("share/LICENSE", "", "share/LICENSE is empty"),
            ("share/THIRD-PARTY-NOTICES.txt", "", "share/THIRD-PARTY-NOTICES.txt is empty"),
        )
    ):
        work = os.path.join(folder, "carried-%d" % number)
        os.mkdir(work)
        refused_with(make_archives(work, carried={path: text}), words)
        assert not os.path.exists(os.path.join(work, "verified")), "a tree was verified: " + words


def case_refuses_a_root_that_install_does_not_hold(folder):
    fixture = make_archives(folder)
    with open(fixture.script, "w") as handle:
        handle.write("KR_ROOT_SHA256='%s'\n" % ("0" * 64))
    refused_with(fixture, "whose SHA-256 install.sh holds")
    assert not os.path.exists(os.path.join(folder, "verified"))
    with open(fixture.script, "w") as handle:
        handle.write("no digest here\n")
    refused_with(fixture, "does not hold one root digest")


def case_refuses_a_tree_with_another_root_file(folder):
    fixture = make_archives(folder, other_root='{"signed": {"_type": "root", "version": 2}}\n')
    refused_with(fixture, "is not the channel's root file")


def case_takes_everything_from_one_copy(folder):
    # The stand-in verifier runs after the copy: it appends to the archive in DIR. The pointer must
    # still carry the digest and the length of the archive that was copied, which SHA256SUMS lists.
    fixture = make_archives(folder)
    first = os.path.join(fixture.archives, archive_name(TARGETS[0], "0.1.0+0123456789ab"))
    before = digest_and_length(first)
    with open(fixture.verifier, "a") as handle:
        handle.write('[ "$(wc -l < "$(dirname "$0")/verified")" -ne 1 ] || printf "late" >> "%s"\n' % first)
    document, _ = fixture.build()
    assert digest_and_length(first) != before, "the stand-in did not change the archive"
    assert document["targets"][TARGETS[0]]["sha256"] == before[0]
    assert document["targets"][TARGETS[0]]["length"] == before[1]


def craft(path, members):
    """members: (name, type, data, link) tuples, or with a fifth member, the extended header's
    fields; written as they are (no name is made safe)."""
    with tarfile.open(path, "w:gz", format=tarfile.PAX_FORMAT) as handle:
        for name, kind, data, link, *extended in members:
            info = tarfile.TarInfo(name)
            info.type = kind
            info.mode = 0o755 if kind == tarfile.DIRTYPE else 0o644
            info.linkname = link
            if extended:
                info.pax_headers = extended[0]
            if kind == tarfile.REGTYPE:
                info.size = len(data)
                handle.addfile(info, io.BytesIO(data))
            else:
                handle.addfile(info)


def case_refuses_unsafe_entries(folder):
    # Each archive is refused by the repository's archive check, before anything is unpacked; the
    # words are that check's. The last three are what an earlier reader of this tool let through: a
    # POSIX sparse entry (it reads as a regular file), a name with a backslash, and two names that
    # differ only in case.
    top = "kalareach-%s-0.1.0+0123456789ab" % TARGETS[0]
    good = [
        (top, tarfile.DIRTYPE, b"", ""),
        (top + "/bin", tarfile.DIRTYPE, b"", ""),
        (top + "/bin/kr", tarfile.REGTYPE, b"x", ""),
    ]
    variants = [
        ("is not inside the one top directory", [("stray", tarfile.REGTYPE, b"x", "")]),
        ("is not inside the one top directory", [("kalareach-%s-0.1.0+0123456789ab/bin/kr" % TARGETS[1], tarfile.REGTYPE, b"x", "")]),
        ("is in the archive twice", [(top + "/bin/kr", tarfile.REGTYPE, b"y", "")]),
        ("is a link", [(top + "/link", tarfile.SYMTYPE, b"", "bin/kr")]),
        ("is a link", [(top + "/hard", tarfile.LNKTYPE, b"", top + "/bin/kr")]),
        ("is a device or a pipe", [(top + "/device", tarfile.CHRTYPE, b"", "")]),
        ("is an absolute path", [("/etc/kalareach", tarfile.REGTYPE, b"x", "")]),
        ("climbs out of the release", [(top + "/../escape", tarfile.REGTYPE, b"x", "")]),
        ("climbs out of the release", [(top + "/./bin/other", tarfile.REGTYPE, b"x", "")]),
        ("is a sparse file", [(top + "/bin/sparse", tarfile.REGTYPE, b"x", "", {"GNU.sparse.test": "1"})]),
        ("a NUL or a backslash", [(top + "/bin\\kr", tarfile.REGTYPE, b"x", "")]),
        ("one path on a system that folds case", [(top + "/bin/KR", tarfile.REGTYPE, b"y", "")]),
    ]
    calls = []
    real_unpack = globals()["unpack"]
    globals()["unpack"] = lambda *arguments: calls.append(arguments) or real_unpack(*arguments)
    try:
        for number, (words, extra) in enumerate(variants):
            work = os.path.join(folder, "variant-%d" % number)
            os.mkdir(work)
            fixture = make_archives(work)
            craft(os.path.join(fixture.archives, top + ".tar.gz"), good + extra)
            refused_with(fixture, words)
            assert not os.path.exists(os.path.join(work, "verified")), "a tree was verified: " + words
    finally:
        globals()["unpack"] = real_unpack
    assert not calls, "an archive with an unsafe entry was unpacked"


def case_verifies_the_root_that_was_checked(folder):
    # The stand-in verifier changes the repository's root file after its first verification, and
    # refuses a root that is not the checked bytes. Every verification must read the one private copy
    # that was made after the digest check, never the repository's file.
    fixture = make_archives(folder)
    with open(fixture.verifier, "a") as handle:
        handle.write('printf late >> "%s"\n' % fixture.root)
    fixture.build()
    with open(fixture.root) as handle:
        assert handle.read() != ROOT_TEXT, "the stand-in did not change the repository's root file"
    with open(os.path.join(folder, "verified")) as handle:
        roots = handle.read().split()
    assert len(roots) == len(TARGETS), roots
    assert fixture.root not in roots, "a verification read the repository's root file"
    assert len(set(roots)) == 1, "the verifications read more than one copy of the root: %r" % roots


def case_refuses_too_many_entries_and_bytes(folder):
    global MAX_ENTRIES, MAX_EXPANDED
    kept = MAX_ENTRIES, MAX_EXPANDED
    try:
        fixture = make_archives(folder)
        MAX_ENTRIES = 3
        refused_with(fixture, "more than 3 entries")
        MAX_ENTRIES = kept[0]
        MAX_EXPANDED = 10
        refused_with(fixture, "expands to more than 10 bytes")
    finally:
        MAX_ENTRIES, MAX_EXPANDED = kept
    assert not os.path.exists(os.path.join(folder, "verified"))


def case_refuses_a_tree_that_the_listing_does_not_describe(folder):
    destination = os.path.join(folder, "tree")
    os.makedirs(os.path.join(destination, "top", "bin"))
    with open(os.path.join(destination, "top", "bin", "kr"), "w") as handle:
        handle.write("x")
    listing = {"top": ("dir", 0), "top/bin": ("dir", 0), "top/bin/kr": ("file", 1)}
    check_unpacked(destination, listing)
    with open(os.path.join(destination, "top", "extra"), "w") as handle:
        handle.write("x")
    try:
        check_unpacked(destination, listing)
        raise AssertionError("an extra file was accepted")
    except Refused:
        pass
    os.remove(os.path.join(destination, "top", "extra"))
    os.symlink("bin/kr", os.path.join(destination, "top", "link"))
    try:
        check_unpacked(destination, listing)
        raise AssertionError("a link was accepted")
    except Refused:
        pass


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
        lambda d: d.__setitem__("schema", 1.0),
        lambda d: d.__setitem__("schema", True),
        lambda d: d.__setitem__("release", "0.1.0"),
        lambda d: d.__setitem__("release", release + "\n"),
        lambda d: d.__setitem__("release", "1" * 60 + ".0.0+0123456789ab"),
        lambda d: d.__setitem__("sequence", 10**18),
        lambda d: d.__setitem__("sequence", -1),
        lambda d: d.__setitem__("sequence", 1.5),
        lambda d: d["targets"].pop(TARGETS[0]),
        lambda d: d.__setitem__("targets", dict(reversed(list(d["targets"].items())))),
        lambda d: d["targets"][TARGETS[0]].__setitem__("url", "http://" + d["targets"][TARGETS[0]]["url"][8:]),
        lambda d: d["targets"][TARGETS[0]].__setitem__("url", "https://example.invalid/a.tar.gz"),
        lambda d: d["targets"][TARGETS[0]].__setitem__("length", 0),
        lambda d: d["targets"][TARGETS[0]].__setitem__("length", "5"),
        lambda d: d["targets"][TARGETS[0]].__setitem__("length", 5.0),
        lambda d: d["targets"][TARGETS[0]].__setitem__("length", LARGEST_ARCHIVE + 1),
        lambda d: d["targets"][TARGETS[0]].__setitem__("sha256", "A" * 64),
        lambda d: d["targets"][TARGETS[0]].__setitem__("sha256", "a" * 64 + "\n"),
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


def case_refuses_a_file_outside_the_format(folder):
    release = "0.1.0+0123456789ab"
    good = render(
        {
            "schema": 1,
            "release": release,
            "sequence": 1,
            "targets": {t: {"url": archive_url(t, release), "length": 5, "sha256": "a" * 64} for t in TARGETS},
        }
    )
    parse(good.encode("utf-8"))
    variants = {
        "longer than": good.encode("utf-8") + b" " * LARGEST_POINTER + b"\n",
        "carriage return": good.replace("\n", "\r\n").encode("utf-8"),
        "not UTF-8": good.replace("0.1.0", "0.1.\xe9").encode("latin-1"),
        "written twice": good.replace('"sha256"', '"sha256": "' + "b" * 64 + '",\n      "sha256"', 1).encode("utf-8"),
        "members are": good.replace('"schema": 1,', '"schema": 1,\n  "note": "x",', 1).encode("utf-8"),
        "whole number": good.replace('"schema": 1,', '"schema": 1.0,', 1).encode("utf-8"),
        "layout": good.replace("\n", "\n  ").encode("utf-8"),
        "layout ": json.dumps(json.loads(good)).encode("utf-8"),
        "not JSON": good[:-3].encode("utf-8"),
        "layout  ": good.encode("utf-8") + b"\n",
    }
    for words, data in variants.items():
        try:
            parse(data)
        except Refused as refusal:
            assert words.strip() in str(refusal), "%r does not say %r" % (str(refusal), words)
        else:
            raise AssertionError("accepted a file that is %s" % words)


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
            check_file(options.check)
            return 0
        if not all((options.archives, options.sums, options.kr_release, options.output)):
            parser.error("--archives, --sums, --kr-release and --output are all needed")
        document, measures = build(options.archives, options.sums, options.kr_release)
        write(options.output, render(document))
        for name, expanded, count in measures:
            print("%s: %d bytes expanded in %d entries" % (name, expanded, count))
    except (Refused, ValueError, KeyError, OSError, tarfile.TarError, subprocess.TimeoutExpired) as refusal:
        print("make-tester-latest: %s: %s" % (type(refusal).__name__, refusal), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
