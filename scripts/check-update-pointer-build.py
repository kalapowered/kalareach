#!/usr/bin/env python3
"""Holds the address of the update pointer, which a tester cut builds into `kr`, to the one file that
gives it, and reads it back out of the built program.

    check-update-pointer-build.py check-file --address-file FILE
    check-update-pointer-build.py check-install-script --script FILE --address-file FILE
    check-update-pointer-build.py check --program FILE --address-file FILE --record-dir DIR [--built-after FILE] [--none]
    check-update-pointer-build.py check-workflow --workflow FILE
    check-update-pointer-build.py check-doctor --document FILE
    check-update-pointer-build.py self-test [CASE]

`kr` reads the address from `KR_TESTER_POINTER_ADDRESS`, which the compiler takes in at build time
(`option_env!`). A release build takes it from `release/tester-channel/pointer-address` and from nowhere
else. These checks hold each step of that, as far as the text, the record or the bytes that they read
show it; each says below what it proves and what it does not:

  * `check-file`: the file is exactly one line, which begins with `https://`, has a host that is a
    name (labels of lower-case letters, digits and inner hyphens, one dot between two labels, no label
    in the encoded form `xn--`, no empty label, no dot at the end, a last label that begins with a
    letter so that the product's reader never takes the host for a number; no port, no user
    information), a path of letters, digits, dots, hyphens and slashes alone (no empty or dot
    segment, no query or fragment), no white space and no control character, is at most 200
    characters long and ends in `/latest.json`, and the line has its line end. This is narrower than
    the product's own rule for an address (`Locations::new`), so that an address the product takes
    but that makes no place to read from never reaches a build. The host is in lower case because the
    reader writes a host in lower case: the place it keeps is then the file's line, as text.
  * `check-install-script`: tests of the install script's text. The text `KR_SITE_URL=` or
    `KR_SITE_URL+=` occurs once in the whole script, in any form (after another command, after
    `export`, in quotes, in a here-document), and its line is the constant for that address, byte for
    byte; the one fetch of the pointer reads `"$KR_SITE_URL"` and names no site of its own. Then two
    tests of the whole text. (a) No line holds `://` but the line of that constant and the line of the
    fixed base of the archives. (b) Every occurrence of the name `KR_SITE_URL` is that constant's
    line or a plain read of it (`$KR_SITE_URL` or `${KR_SITE_URL}`): so a `read`, a `printf -v`, a
    `for`, an `unset`, a default expansion and an `export` of it all refuse. A script over the limit
    is refused, not read in part. These tests read text and no more: a function that replaces a tool,
    an address put together from pieces, and `eval` of built text are not seen, and neither is a
    line that gives a fetching tool a host and a path with no scheme written (`curl host/path`),
    which holds no `://` and does not name the variable.
  * `check`: the built program holds the address. Three things decide it, and each proves one thing.
    (a) The compiler's own record: the `# env-dep:KR_TESTER_POINTER_ADDRESS=` line that rustc writes
    into the dependency record of the crate that reads the variable (the one file `kr_cli-<hash>.d` in
    `--record-dir`, the `deps` folder of the build's target folder; a record of another crate is not
    read) holds exactly the file's address, the whole value compared as text. A longer value, another
    value, two lines or none is refused. This proves the value that the compiler took in for that
    crate. (b) The record and the program are not older than the build step: both are newer than the
    file that `--built-after` names, which the build step writes before it builds (the release
    workflow writes it into the runner's temporary folder and makes no new target folder; the build
    host's job builds in a new, empty one). This proves that neither is a leftover or came from a
    cache; it does not prove that the build step used the file's address. (c) The address occurs in
    the program's bytes. This proves that the bytes are in the program; it does not prove that `kr`
    reads that copy. None of the three proves which address the program reads. The three and the
    library case of `kr-cli` named below do together: where it runs, the case holds the place that
    the debug form of `locations()` keeps to the file's line. The release form's arm for the
    built-in value is the same expression as the debug form's; a reading of the two forms side by
    side shows that, and no check runs the release form against the file's line. The bytes beside
    the address are not tested: a Rust
    string constant has no terminator, and the linker lays constants one after another in an order
    that differs by target, so what stands beside a copy is the neighbour's.
  * `check --none`: a build that must hold no pointer. It decides as the cut's path does: no record
    line has a value (the variable was not set for the crate that reads it), and the program holds no
    copy of the address itself. The text of the address's folder is not refused: other constants of
    the program may hold it.
  * `check-workflow`: a guard against an accident, and no more. It reads the text of three steps of the
    release workflow and nothing of the job around them. (1) Exactly one step runs the library case
    of `kr-cli`, `the_address_this_build_holds_makes_a_place_to_read_from`: for the Linux target alone,
    with the variable that the build reads and the variable that gives the address the case expects
    (`KR_TEST_EXPECTED_POINTER_ADDRESS`) each set from the file in that step and exported, the case
    listed before it is run (a filter that matches no case passes), run alone with `--exact`, and then
    held to its own line that it passed and to a count of exactly one case passed, so that a case that
    is ignored or filtered out cannot pass. (2) Exactly one step unpacks, verifies, installs and starts
    the built tree, and sets `KR_HOST_START_EXPECTS_UPDATE_POINTER` for the host start check. (3)
    Exactly one step runs that check's own self-test (`bash scripts/check-host-start.sh self-test`), so
    that a later edit that breaks the check's gated block cannot leave the install step green on every
    target with no success line. In
    each, a step that is gone or doubled, a line that is changed, missing or out of order, and a
    `continue-on-error` are refused. What it does not see: a line added to a step, a condition on the
    job, a matrix without the target, another default shell, lines inside another key's block. The
    list of such forms has no end, and a check of text is no reader of what a workflow means. The
    property is held where it happens: the case runs in the Linux leg and holds the ADDRESS (in
    the debug form of `locations()`), the installed program's own doctor runs on every target and
    holds only that the program holds A pointer, and the run's log is read at each cut.
  * `check-doctor`: the document that the installed program's `kr --json doctor` wrote, which
    `scripts/check-host-start.sh` takes while its daemon is up where the install step sets
    `KR_HOST_START_EXPECTS_UPDATE_POINTER`. The check `update-check` stands in it once, and its
    sentence is not the first arm's (`this build holds no update pointer, so the daily read does not run`), which
    the doctor gives for a build that holds no pointer. Any other sentence is of an arm that the
    doctor reads only for a build that does hold one, so the sentence decides, and not the status
    (`not_applicable` is also the status of the arm for a state directory that is not known). This
    is the one check that runs the shipped program's own reading, on every target of the tree. It
    shows that the build holds a pointer, and not which address.

`check` reads the built program and never runs it: the doctor of a program needs a host that runs,
which the install step starts later (`check-doctor`). Only Python's standard library is used and
nothing is started. `self-test` plants every file it reads in a temporary folder of its own (two
cases also read source files of the repository: the doctor's own sentences, and the name of the
variable that the product's case reads), starts nothing but this program, and writes
nowhere else; it puts each check through what it must refuse, and given the name of one case it runs
that case alone.
"""

import argparse
import json
import os
import re
import sys
import tempfile

VARIABLE = "KR_TESTER_POINTER_ADDRESS"
RECORD_LINE = "# env-dep:" + VARIABLE
# The compiler writes the dependency record of a crate as `<crate name>-<hash of its metadata>.d` in the
# `deps` folder of the build. `option_env!` reads the variable in the library of `kr-cli`, crate name
# `kr_cli`, so its record is the one file of this form; the record of another crate says nothing of it.
RECORD_NAME = re.compile(r"kr_cli-[0-9a-f]+\.d")
LONGEST_ADDRESS = 200
ADDRESS_END = "/latest.json"
# One label of a host: lower-case letters, digits and hyphens that are not at its edge, and not in the
# encoded form that the reader of a URL decodes (`xn--`), which it refuses where it is not a good one.
LABEL = re.compile(r"(?!xn--)[a-z0-9](?:[a-z0-9-]*[a-z0-9])?")
LARGEST_RECORD = 16 * 1024 * 1024
LARGEST_SCRIPT = 4 * 1024 * 1024
# An assignment of the install script's site constant, in any form: the two texts that make one.
SITE_ASSIGNMENT = re.compile(r"KR_SITE_URL\+?=")
# Every occurrence of the site constant's name, and the line of the fixed base of the archives, which
# is the only other line of the install script that holds an address (the product's own base, in
# `crates/kr-cli/src/update/pointer.rs`).
SITE_NAME = re.compile(r"KR_SITE_URL")
RELEASE_BASE_LINE = "KR_RELEASE_BASE='https://github.com/kalapowered/kalareach/releases/download'"
LARGEST_WORKFLOW = 1024 * 1024
# The product's own case for the address a build holds, and the lines of the one workflow step that
# runs it: for the Linux target alone, with the variables set from the file in that step, the case
# listed (a filter that matches no case passes), run alone, and then held to its own line that it
# passed and to a count of exactly one case passed (an ignored case, or one that a filter leaves out,
# passes neither), in this order.
CASE = "update::pointer::tests::the_address_this_build_holds_makes_a_place_to_read_from"
CASE_STEP = (
    "if: matrix.target == 'x86_64-unknown-linux-gnu'",
    'KR_TESTER_POINTER_ADDRESS="$(cat release/tester-channel/pointer-address)"',
    "export KR_TESTER_POINTER_ADDRESS",
    'KR_TEST_EXPECTED_POINTER_ADDRESS="$(cat release/tester-channel/pointer-address)"',
    "export KR_TEST_EXPECTED_POINTER_ADDRESS",
    f"case_name={CASE}",
    'cases="$(cargo test --locked -p kr-cli --lib -- --list)"',
    'grep -qx "$case_name: test" <<<"$cases"',
    'log="$RUNNER_TEMP/the-address-case.log"',
    'cargo test --locked -p kr-cli --lib -- --exact "$case_name" > "$log" 2>&1 || { cat "$log"; exit 1; }',
    'cat "$log"',
    'grep -qxF "test $case_name ... ok" "$log"',
    "grep -q '^test result: ok\\. 1 passed; 0 failed; 0 ignored;' \"$log\"",
)
# The step that unpacks, verifies, installs and starts the built tree, found by its call of the host
# start check, and its lines: the variable that makes that check read the installed program's doctor,
# set in this step alone, then the four commands, in this order.
INSTALL_MARKER = 'bash scripts/check-host-start.sh "$store/current/bin/kr"'
INSTALL_STEP = (
    'KR_HOST_START_EXPECTS_UPDATE_POINTER: "1"',
    'tar -C "$RUNNER_TEMP/unpacked" -xzf "$RUNNER_TEMP/archive/$TOP.tar.gz"',
    'target/release/kr-release verify --tree "$unpacked" --root "$RUNNER_TEMP/keys/root.json"',
    '"$unpacked/bin/kr" host install --store "$store"',
    INSTALL_MARKER,
)
# The step that puts each check of the run through what it must refuse, found by its call of the host
# start check's own self-test: without that line, a later edit that breaks the gated block of the host
# start check leaves the install step green on every target, with no success line.
SELF_TEST_MARKER = "bash scripts/check-host-start.sh self-test"
SELF_TEST_STEP = (SELF_TEST_MARKER,)
# What each guarded step is, to name it in a refusal: (the step's words, its marker, its lines).
GUARDED_STEPS = (
    ("runs the product's own case", CASE, CASE_STEP),
    ("unpacks, verifies, installs and starts the built tree", INSTALL_MARKER, INSTALL_STEP),
    ("runs the host start check's own self-test", SELF_TEST_MARKER, SELF_TEST_STEP),
)


# What the installed program's doctor says of the daily read of the update pointer: the check's
# identifier, and the sentence of its FIRST arm (`check()` in `crates/kr-cli/src/doctor/update_check.rs`),
# which says that this build holds no pointer. The status `not_applicable` is not enough to tell: the arm
# that finds this host's state directory unknown gives it too, for a build that does hold a pointer.
DOCTOR_CHECK = "update-check"
NO_POINTER_SENTENCE = "this build holds no update pointer, so the daily read does not run"
LARGEST_DOCUMENT = 4 * 1024 * 1024


class Refused(Exception):
    """A build, a file or a program that does not hold the address as it must, with the reason."""


def read_bytes(path, limit=None):
    try:
        with open(path, "rb") as handle:
            return handle.read() if limit is None else handle.read(limit + 1)
    except FileNotFoundError:
        raise Refused(f"{path} does not exist") from None
    except OSError as error:
        raise Refused(f"{path} cannot be read: {error.strerror}") from None


def address_from(path):
    """The address in the file, which must be exactly one plain line."""
    if not os.path.isfile(path):
        raise Refused(f"{path} does not exist: a release build takes the update pointer's address from it")
    raw = read_bytes(path, 4 * LONGEST_ADDRESS)
    if not raw.endswith(b"\n"):
        raise Refused(f"{path} has no line end after its address")
    body = raw[:-1]
    if b"\n" in body:
        raise Refused(f"{path} holds more than one line")
    if not body:
        raise Refused(f"{path} holds an empty line, not an address")
    if any(byte <= 0x20 or byte >= 0x7F for byte in body):
        raise Refused(f"{path} holds white space, a control character or a byte that is not printable ASCII")
    address = body.decode("ascii")
    if not address.startswith("https://"):
        raise Refused(f"{path} does not hold an address that begins with https://")
    if len(address) > LONGEST_ADDRESS:
        raise Refused(f"{path} holds an address longer than {LONGEST_ADDRESS} characters")
    if not address.endswith(ADDRESS_END):
        raise Refused(f"{path} holds an address that does not end in {ADDRESS_END}")
    rest = address[len("https://") :]
    host = rest.split("/")[0]
    if not host:
        raise Refused(f"{path} holds an address with no host")
    if any(mark in address for mark in "@?#"):
        raise Refused(f"{path} holds an address with user information, a query or a fragment")
    # Narrower than the product's own rule (`Locations::new`), which takes a port, an escape and more:
    # an address that the product takes but that makes no place to read from must not reach a build.
    # The host is a name. The reader of a URL takes a host whose last label is a number, or begins like
    # one (`123`, `0x1f`), for an address in the form of a number, and refuses it where it is not a
    # good one (`1.2.3.256`), so the last label begins with a letter.
    labels = host.split(".")
    if not all(LABEL.fullmatch(label) for label in labels):
        raise Refused(
            f"{path} holds an address whose host is not a name: labels of lower-case letters, digits and inner hyphens, "
            "one dot between two labels, no label in the encoded form (xn--), no empty label, no dot at the end, no port, no escape"
        )
    if not re.match(r"[a-z]", labels[-1]):
        raise Refused(f"{path} holds an address whose host does not end in a label that begins with a letter, which the product's reader takes for a number")
    route = rest[len(host) :]
    if not re.fullmatch(r"/[A-Za-z0-9./-]*", route) or any(part in ("", ".", "..") for part in route.split("/")[1:]):
        raise Refused(f"{path} holds an address whose path is not letters, digits, dots, hyphens and slashes alone, with no empty or dot segment")
    return address


def shown(data):
    return repr(data[:96])


def check_install_script(script, address):
    """The install script's one site constant is exactly the address, and its fetch of the pointer reads it.
    The text `KR_SITE_URL=` or `KR_SITE_URL+=` occurs once in the whole script, in whatever form (after
    another command, after `export`, inside quotes or a here-document), and that line is the constant.
    Then (a) no line holds `://` but that line and the base's, and (b) every occurrence of the name is
    that line or a plain read. A check of text: what it does not see is named in the head of this file."""
    raw = read_bytes(script, LARGEST_SCRIPT)
    if len(raw) > LARGEST_SCRIPT:
        raise Refused(f"{script} is larger than {LARGEST_SCRIPT} bytes, and a script is read whole or not at all")
    text = raw.decode("utf-8", "replace")
    total = len(SITE_ASSIGNMENT.findall(text))
    if total == 0:
        raise Refused(f"{script} holds no KR_SITE_URL constant")
    if total > 1:
        raise Refused(f"{script} sets KR_SITE_URL more than once ({total} places)")
    line = next(line for line in text.split("\n") if SITE_ASSIGNMENT.search(line))
    if line != f"KR_SITE_URL='{address}'":
        raise Refused(f"the site constant of {script} is {line.strip()[:120]!r}, not the address {address}")
    fetches = [line for line in text.split("\n") if re.match(r"\s*fetch\s", line) and "latest.json" in line]
    if len(fetches) != 1:
        raise Refused(f"{script} holds {len(fetches)} fetches of the pointer, and one must")
    if fetches[0].split()[1] != '"$KR_SITE_URL"' or "://" in fetches[0]:
        raise Refused(f"the fetch of the pointer in {script} does not read only \"$KR_SITE_URL\": {fetches[0].strip()[:120]!r}")
    lines = text.split("\n")
    # (a) The two constants are the only lines with an address in them.
    for number, line in enumerate(lines, 1):
        if "://" in line and line not in (f"KR_SITE_URL='{address}'", RELEASE_BASE_LINE):
            raise Refused(f"line {number} of {script} holds an address that is not one of its two constants: {line.strip()[:120]!r}")
    # (b) Every occurrence of the site constant's name is its constant line or a plain read of it.
    for number, line in enumerate(lines, 1):
        for found in SITE_NAME.finditer(line):
            before, after = line[: found.start()], line[found.end() :]
            constant = line == f"KR_SITE_URL='{address}'" and not before
            plain = (before.endswith("$") and not re.match(r"[A-Za-z0-9_]", after)) or (before.endswith("${") and after.startswith("}"))
            if not (constant or plain):
                raise Refused(
                    f"line {number} of {script} uses KR_SITE_URL other than as its constant or a plain read of it "
                    f"($KR_SITE_URL or ${{KR_SITE_URL}}): {line.strip()[:120]!r}"
                )


def check_workflow(path):
    """A guard against an accident: of each step in `GUARDED_STEPS` the release workflow has exactly one,
    and it holds every line of its list, in that order, and has no `continue-on-error`. It reads the
    text of the step and nothing of the job around it: a line added to a step, a condition on the job
    or a matrix without the target is not seen."""
    raw = read_bytes(path, LARGEST_WORKFLOW)
    if len(raw) > LARGEST_WORKFLOW:
        raise Refused(f"{path} is larger than {LARGEST_WORKFLOW} bytes, and a workflow is read whole or not at all")
    steps = []
    for line in raw.decode("utf-8", "replace").split("\n"):
        if re.match(r" {6}- ", line):
            steps.append([line])
        elif steps:
            steps[-1].append(line)
    for words, marker, wanted_lines in GUARDED_STEPS:
        found = [step for step in steps if any(marker in line for line in step)]
        if not found:
            raise Refused(f"no step of {path} {words} ({marker})")
        if len(found) > 1:
            raise Refused(f"{len(found)} steps of {path} name {marker}, and one must hold the step that {words}")
        lines = [line.strip() for line in found[0]]
        place = -1
        for wanted in wanted_lines:
            try:
                place = lines.index(wanted, place + 1)
            except ValueError:
                raise Refused(f"the step of {path} that {words} lacks the line {wanted!r}, in its place") from None
        if any(line.startswith("continue-on-error") for line in lines):
            raise Refused(f"the step of {path} that {words} goes on after a failure")


def check_doctor(path):
    """The document that the installed program's `kr --json doctor` wrote says that the build holds an
    update pointer: it holds exactly one check named `update-check`, and that check's sentence is not
    the one that says this build holds none. Every arm of the doctor's check after the first is read
    only when the build holds a pointer, so any other sentence, whatever its status, says that it does,
    but an empty one, which the doctor never writes and which is refused."""
    raw = read_bytes(path, LARGEST_DOCUMENT)
    if len(raw) > LARGEST_DOCUMENT:
        raise Refused(f"{path} is larger than {LARGEST_DOCUMENT} bytes")
    try:
        document = json.loads(raw.decode("utf-8"))
    except ValueError:
        raise Refused(f"{path} is not a document that kr --json doctor writes: it is not JSON") from None
    doctor = document.get("doctor") if isinstance(document, dict) else None
    checks = doctor.get("checks") if isinstance(doctor, dict) else None
    if not isinstance(checks, list):
        raise Refused(f"{path} is not a document that kr --json doctor writes: it has no list of checks under doctor")
    found = [check for check in checks if isinstance(check, dict) and check.get("id") == DOCTOR_CHECK]
    if len(found) != 1:
        raise Refused(f"the doctor's document {path} holds {len(found)} checks named {DOCTOR_CHECK}, and one must")
    detail = found[0].get("detail")
    if not isinstance(detail, str):
        raise Refused(f"the check {DOCTOR_CHECK} in {path} has no sentence")
    if not detail.strip():
        raise Refused(f"the check {DOCTOR_CHECK} in {path} has an empty sentence, which the doctor never writes")
    if detail == NO_POINTER_SENTENCE:
        raise Refused(f"the installed program's doctor says: {detail} (the check {DOCTOR_CHECK}, status {found[0].get('status')!r})")


def check_bytes(data, address, none):
    needle = address.encode("ascii")
    if none:
        # Only the address itself: the text of its folder stands in other constants of the program (the
        # phone page names it), and the linker lays the constants one after another.
        home = data.find(needle)
        if home >= 0:
            raise Refused(f"the program holds a copy of the address {address}: {shown(data[home : home + 96])}")
        return
    if needle not in data:
        raise Refused(f"the program holds no copy of the address {address}")


def modified(path):
    try:
        return os.stat(path).st_mtime_ns
    except FileNotFoundError:
        raise Refused(f"{path} does not exist") from None
    except OSError as error:
        raise Refused(f"{path} cannot be read: {error.strerror}") from None


def record_values(folder, built_after):
    """What the dependency record of the crate that reads the variable says the compiler read for it: a
    list of (file, value), the value None where the variable was not set. Only the records named by
    `RECORD_NAME` are read; a record of another crate is not looked at."""
    if not os.path.isdir(folder):
        raise Refused(f"{folder} is not a folder: the build left no dependency record there")
    names = sorted(name for name in os.listdir(folder) if RECORD_NAME.fullmatch(name) and os.path.isfile(os.path.join(folder, name)))
    if not names:
        raise Refused(f"{folder} holds no dependency record of the crate that reads {VARIABLE} (a file named kr_cli-<hash>.d)")
    since = modified(built_after) if built_after is not None else None
    found = []
    for name in names:
        path = os.path.join(folder, name)
        text = read_bytes(path, LARGEST_RECORD)
        if len(text) > LARGEST_RECORD:
            raise Refused(f"{path} is larger than {LARGEST_RECORD} bytes")
        for line in text.decode("utf-8", "replace").split("\n"):
            if not line.startswith(RECORD_LINE):
                continue
            rest = line[len(RECORD_LINE) :]
            if rest and not rest.startswith("="):
                continue
            if since is not None and modified(path) < since:
                raise Refused(f"{path} is older than the build step that should have written it")
            found.append((name, rest[1:] if rest else None))
    return found


def check_program(program, address, record_dir, built_after, none):
    seen = record_values(record_dir, built_after)
    valued = [(name, value) for name, value in seen if value is not None]
    if none:
        if valued:
            raise Refused(f"the build's own record says {VARIABLE} was set to {valued[0][1][:120]!r}")
    else:
        if not seen:
            raise Refused(f"no dependency record in {record_dir} says what {VARIABLE} was")
        if len(seen) > 1:
            raise Refused(f"{len(seen)} lines of the dependency records in {record_dir} say what {VARIABLE} was, and one must")
        if not valued:
            raise Refused(f"the build's own record says {VARIABLE} was not set")
        if valued[0][1] != address:
            raise Refused(f"the build's own record says {VARIABLE} was {valued[0][1][:120]!r}, not the address {address}")
    if built_after is not None and modified(program) < modified(built_after):
        raise Refused(f"{program} is older than the build step that should have made it")
    check_bytes(read_bytes(program), address, none)


# ------------------------------------------------------------------------------------------------
# The checks, put through what they must refuse before they are trusted with a real build.

ADDRESS = "https://reach.kala.to/tester/latest.json"
STAMP_TIME = 1_000_000_000
FRESH = STAMP_TIME + 100
STALE = STAMP_TIME - 1000


def plant(path, data, when=None):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(data)
    if when is not None:
        os.utime(path, (when, when))
    return path


RECORD_FILE = "kr_cli-0123456789abcdef.d"


def build_of(scratch, program, record, program_time=FRESH, record_time=FRESH, record_file=RECORD_FILE):
    """A built program, the record of its build, and the file that the build step wrote before it built.
    `record` is the text of the one dependency record, or None for no record; `record_file` its name."""
    stamp = plant(os.path.join(scratch, "stamp"), b"", STAMP_TIME)
    deps = os.path.join(scratch, "deps")
    os.makedirs(deps, exist_ok=True)
    plant(os.path.join(deps, "other-1.d"), b"/a/b.rs: /a/b.rs\n", record_time)
    if record is not None:
        plant(os.path.join(deps, record_file), record.encode(), record_time)
    return plant(os.path.join(scratch, "kr"), program, program_time), deps, stamp


def said(value):
    """A dependency record that says the variable was read as `value`, or not set for None. The
    compiler writes a backslash, a line feed and a carriage return in a value as `\\\\`, `\\n` and `\\r`."""
    escaped = None if value is None else value.replace("\\", "\\\\").replace("\n", "\\n").replace("\r", "\\r")
    line = RECORD_LINE if escaped is None else f"{RECORD_LINE}={escaped}"
    return f"/a/kr_cli.rlib: /a/lib.rs\n\n/a/lib.rs:\n{line}\n"


def passes(call):
    try:
        call()
    except Refused as refusal:
        raise AssertionError(f"was refused: {refusal}") from None


def refuses(call, says):
    try:
        call()
    except Refused as refusal:
        if says not in str(refusal):
            raise AssertionError(f"was refused for another reason than {says!r}: {refusal}") from None
        return
    raise AssertionError(f"was not refused ({says!r} expected)")


def case_an_address_file_of_one_line_passes(scratch):
    path = plant(os.path.join(scratch, "pointer-address"), ADDRESS.encode() + b"\n")
    assert address_from(path) == ADDRESS, "the address is not read back as it stands"


def case_an_address_file_that_is_not_one_plain_https_line_is_refused(scratch):
    good = ADDRESS.encode()
    faulty = (
        (b"", "line end"),
        (good, "line end"),
        (b"\n", "empty line"),
        (good + b"\nhttps://reach.kala.to/other.json\n", "more than one line"),
        (good + b"\n\n", "more than one line"),
        (b"https://reach.kala.to/tester/late st.json\n", "white space"),
        (good + b"\r\n", "white space"),
        (b"https://reach.kala.to/tester/latest\x01.json\n", "white space"),
        (b"http://reach.kala.to/tester/latest.json\n", "begins with https://"),
        (b"ftp://reach.kala.to/tester/latest.json\n", "begins with https://"),
        (b"https://" + b"a" * LONGEST_ADDRESS + b"/latest.json\n", "longer than"),
        (b"https://reach.kala.to/tester/latest.json.bak\n", "does not end in /latest.json"),
        (b"https://reach.kala.to/tester/\n", "does not end in /latest.json"),
        (b"https:///latest.json\n", "no host"),
        (b"https://user@reach.kala.to/tester/latest.json\n", "user information"),
        (b"https://reach.kala.to/tester/latest.json?x=1/latest.json\n", "user information"),
        # An address that the product's own rule takes, and that makes no place to read from.
        (b"https://reach.kala.to/te%73ter/latest.json\n", "path is not letters"),
        (b"https://reach.kala.to/tester|x/latest.json\n", "path is not letters"),
        (b"https://reach.kala.to/tester/../latest.json\n", "path is not letters"),
        (b"https://reach.kala.to//latest.json\n", "path is not letters"),
    )
    for index, (content, says) in enumerate(faulty):
        path = plant(os.path.join(scratch, f"file-{index}"), content)
        refuses(lambda path=path: address_from(path), says)
    refuses(lambda: address_from(os.path.join(scratch, "missing")), "does not exist")


def case_an_address_file_whose_host_is_not_a_name_is_refused(scratch):
    # What the host may not be: not a name at all, or a name that the product's reader takes for a number.
    not_a_name = "host is not a name"
    number = "does not end in a label that begins with a letter"
    faulty = (
        (b"https://reach.kala.to:8443/tester/latest.json\n", not_a_name),
        (b"https://reach.kala.to:99999/tester/latest.json\n", not_a_name),
        (b"https://reach.kala.to:/tester/latest.json\n", not_a_name),
        (b"https://reach%2ekala.to/tester/latest.json\n", not_a_name),
        (b"https://reach|kala.to/tester/latest.json\n", not_a_name),
        (b"https://[::1]/tester/latest.json\n", not_a_name),
        (b"https://reach..kala.to/tester/latest.json\n", not_a_name),
        (b"https://.reach.kala.to/tester/latest.json\n", not_a_name),
        (b"https://reach.kala.to./tester/latest.json\n", not_a_name),
        (b"https://-reach.kala.to/tester/latest.json\n", not_a_name),
        (b"https://reach-.kala.to/tester/latest.json\n", not_a_name),
        (b"https://Reach.kala.to/tester/latest.json\n", not_a_name),
        (b"https://xn--reach.kala.to/tester/latest.json\n", not_a_name),
        (b"https://reach.kala.123/tester/latest.json\n", number),
        (b"https://1.2.3.256/tester/latest.json\n", number),
        (b"https://127.0.0.1/tester/latest.json\n", number),
        (b"https://reach.kala.0x1f/tester/latest.json\n", number),
        (b"https://reach.kala.1a/tester/latest.json\n", number),
    )
    for index, (content, says) in enumerate(faulty):
        path = plant(os.path.join(scratch, f"host-{index}"), content)
        refuses(lambda path=path: address_from(path), says)
    # Names that stand: one label, hyphens inside a label, digits in a label that is not the last.
    for index, host in enumerate(("localhost", "reach.kala.to", "r-e.a-ch.k1.to", "1.2.example")):
        path = plant(os.path.join(scratch, f"name-{index}"), f"https://{host}/tester/latest.json\n".encode())
        passes(lambda path=path: address_from(path))


def case_a_program_that_holds_the_address_passes(scratch):
    address = ADDRESS.encode()
    # The neighbours of a constant are the bytes of other constants, and the linker's order of them
    # differs by target: any byte, and any address of the same folder, may stand beside it. The
    # compiler's record, and not these bytes, says what value the build took in.
    beside = [address + byte + b"y" for byte in (b"\n", b" ", b"\t", b"\r", b'"', b"'", b"`", b"\x01", b"\x7f", b"/", b".bak")]
    for index, program in enumerate(
        (
            b"\x7fELF" + address + b"\x00" * 8,
            b"head" + address,
            b"reach.kala.to" + address + b"kalareach-update",
            b"https://github.com/example/download" + address + b"https://github.com/example/download",
            b"a" + address + b"/" + b"b" + address + b"\x00",
            b"x" + address + b"\x00https://reach.kala.to/tester/other.json\x00",
            b"x" + b"https://reach.kala.to/tester/" + address + b"\x00" + address,
            b"x" + address + b"\x00https://reach.kala.to/tester/latest.jso\x00",
            *(b"x" + program for program in beside),
        )
    ):
        scratch_of = os.path.join(scratch, str(index))
        program_path, deps, stamp = build_of(scratch_of, program, said(ADDRESS))
        passes(lambda: check_program(program_path, ADDRESS, deps, stamp, False))
    # The same without the file that dates the build.
    program_path, deps, stamp = build_of(os.path.join(scratch, "plain"), b"x" + address, said(ADDRESS))
    passes(lambda: check_program(program_path, ADDRESS, deps, None, False))


def case_a_program_without_the_address_is_refused(scratch):
    program, deps, stamp = build_of(os.path.join(scratch, "none"), b"\x7fELF no pointer here", said(ADDRESS))
    refuses(lambda: check_program(program, ADDRESS, deps, stamp, False), "holds no copy of the address")
    # A build that took in no value, which holds none either.
    program, deps, stamp = build_of(os.path.join(scratch, "unset"), b"\x7fELF no pointer here", said(None))
    refuses(lambda: check_program(program, ADDRESS, deps, stamp, False), "was not set")
    # Another address in place of it.
    other = b"https://reach.kala.to/tester/other.json"
    program, deps, stamp = build_of(os.path.join(scratch, "other"), b"x" + other + b"\x00", said(ADDRESS))
    refuses(lambda: check_program(program, ADDRESS, deps, stamp, False), "holds no copy of the address")
    # Only the start of it.
    program, deps, stamp = build_of(os.path.join(scratch, "start"), b"x" + ADDRESS.encode()[:-3], said(ADDRESS))
    refuses(lambda: check_program(program, ADDRESS, deps, stamp, False), "holds no copy of the address")


def case_a_longer_address_or_one_inside_another_is_refused(scratch):
    longer = ADDRESS + ".bak"
    inside = "https://mirror.example/" + ADDRESS
    # What the compiler took in is not the address: the record says so, whatever bytes the program holds.
    for name, value in (("longer", longer), ("inside", inside), ("quoted", f'"{ADDRESS}"'), ("trailing", ADDRESS + "\n")):
        program, deps, stamp = build_of(os.path.join(scratch, name), b"x" + value.encode() + b"\x00", said(value))
        refuses(lambda: check_program(program, ADDRESS, deps, stamp, False), "not the address")
        # Nor does the address itself in the program's bytes make it the address, with this record.
        program, deps, stamp = build_of(os.path.join(scratch, name + "-with-bytes"), b"x" + ADDRESS.encode() + b"\x00", said(value))
        refuses(lambda: check_program(program, ADDRESS, deps, stamp, False), "not the address")


def case_a_record_that_is_absent_or_not_one_line_is_refused(scratch):
    program = b"x" + ADDRESS.encode() + b"\x00"
    path, deps, stamp = build_of(os.path.join(scratch, "no-record"), program, None)
    refuses(lambda: check_program(path, ADDRESS, deps, stamp, False), "holds no dependency record of")
    refuses(lambda: check_program(path, ADDRESS, os.path.join(scratch, "no-folder"), stamp, False), "is not a folder")
    empty = os.path.join(scratch, "empty")
    os.makedirs(empty)
    refuses(lambda: check_program(path, ADDRESS, empty, stamp, False), "holds no dependency record of")
    # The one record is of another crate, and says the address: it is no record of the crate that reads it.
    for name, other in (("the program's own crate", "kr-0123456789abcdef.d"), ("a crate of a longer name", "kr_cli_extra-0123456789abcdef.d"), ("a name with no hash", "kr_cli.d")):
        path, deps, stamp = build_of(os.path.join(scratch, "another-crate-" + name.split()[-1]), program, said(ADDRESS), record_file=other)
        refuses(lambda path=path, deps=deps, stamp=stamp: check_program(path, ADDRESS, deps, stamp, False), "holds no dependency record of")
    path, deps, stamp = build_of(os.path.join(scratch, "twice"), program, said(ADDRESS) + said(ADDRESS))
    refuses(lambda: check_program(path, ADDRESS, deps, stamp, False), "lines of the dependency records")
    # Two records, one of which says the value and one that it was not set.
    path, deps, stamp = build_of(os.path.join(scratch, "split"), program, said(ADDRESS))
    plant(os.path.join(deps, "kr_cli-fedcba9876543210.d"), said(None).encode(), FRESH)
    refuses(lambda: check_program(path, ADDRESS, deps, stamp, False), "lines of the dependency records")
    # A record that a cache restored, and a program that one did.
    path, deps, stamp = build_of(os.path.join(scratch, "cached-record"), program, said(ADDRESS), record_time=STALE)
    refuses(lambda: check_program(path, ADDRESS, deps, stamp, False), "older than the build step")
    path, deps, stamp = build_of(os.path.join(scratch, "cached-program"), program, said(ADDRESS), program_time=STALE)
    refuses(lambda: check_program(path, ADDRESS, deps, stamp, False), "older than the build step")
    refuses(lambda: check_program(path, ADDRESS, deps, os.path.join(scratch, "no-stamp"), False), "does not exist")


def case_a_program_that_must_hold_no_pointer_passes_only_without_one(scratch):
    plain = b"\x7fELF https://reach.kala.to/install https://reach.kala.to/tester\x00"
    path, deps, stamp = build_of(os.path.join(scratch, "plain"), plain, said(None))
    passes(lambda: check_program(path, ADDRESS, deps, stamp, True))
    path, deps, stamp = build_of(os.path.join(scratch, "no-line"), plain, "/a/b.rs: /a/b.rs\n")
    passes(lambda: check_program(path, ADDRESS, deps, stamp, True))
    path, deps, stamp = build_of(os.path.join(scratch, "holds"), plain + ADDRESS.encode(), said(None))
    refuses(lambda: check_program(path, ADDRESS, deps, stamp, True), "holds a copy of the address")
    # The text of the address's folder is not the address: another file of the folder, and the phone
    # page's text followed by another constant that begins with a slash, pass with a record of no value.
    for name, tail in (
        ("another", b"https://reach.kala.to/tester/other.json"),
        ("neighbour", b"https://reach.kala.to/tester" + b"/setup\x00"),
        ("folder", b"https://reach.kala.to/tester/\x00"),
    ):
        path, deps, stamp = build_of(os.path.join(scratch, name), plain + tail, said(None))
        passes(lambda path=path, deps=deps, stamp=stamp: check_program(path, ADDRESS, deps, stamp, True))
    path, deps, stamp = build_of(os.path.join(scratch, "valued"), plain, said(ADDRESS))
    refuses(lambda: check_program(path, ADDRESS, deps, stamp, True), "was set to")
    path, deps, stamp = build_of(os.path.join(scratch, "empty-value"), plain, said(""))
    refuses(lambda: check_program(path, ADDRESS, deps, stamp, True), "was set to")
    refuses(lambda: check_program(path, ADDRESS, os.path.join(scratch, "no-folder"), stamp, True), "is not a folder")


SITE_LINE = f"KR_SITE_URL='{ADDRESS}'\n"
POINTER_FETCH = "    fetch \"$KR_SITE_URL\" \"$kr_tmp/latest.json\" 65536 120 'latest.json'\n"
OTHER_ADDRESS = "https://reach.kala.to/tester/other.json"


def install_script(site=SITE_LINE, fetch=POINTER_FETCH, tail=""):
    """The parts of the install script that the check reads: the constant, then the fetches."""
    return (
        "#!/bin/sh\n# One field of latest.json, which the pointer's fetch below writes.\n{\n"
        + site
        + RELEASE_BASE_LINE
        + "\n}\n"
        + fetch
        + "    fetch \"$kr_sums_url\" \"$kr_tmp/SHA256SUMS\" 65536 120 'the checksum file'\n"
        + tail
    )


def case_an_install_script_with_the_files_site_constant_passes(scratch):
    script = plant(os.path.join(scratch, "install.sh"), install_script().encode())
    passes(lambda: check_install_script(script, ADDRESS))
    # The plain reads of the constant, in both forms, and the base's line.
    reads = 'say "A first install trusts $KR_SITE_URL and ${KR_SITE_URL}, and the archives come from $KR_RELEASE_BASE."\n'
    script = plant(os.path.join(scratch, "install-reads.sh"), install_script(tail=reads).encode())
    passes(lambda: check_install_script(script, ADDRESS))


def case_an_install_script_with_another_site_constant_is_refused(scratch):
    for name, site, says in (
        ("other", f"KR_SITE_URL='{OTHER_ADDRESS}'\n", "not the address"),
        ("host", "KR_SITE_URL='https://mirror.example/tester/latest.json'\n", "not the address"),
        ("longer", f"KR_SITE_URL='{ADDRESS}x'\n", "not the address"),
        ("unquoted", f"KR_SITE_URL={ADDRESS}\n", "not the address"),
        ("line end", f"KR_SITE_URL='{ADDRESS}'\r\n", "not the address"),
        # The one assignment stands after another command or after `export`: it is not the constant's line.
        ("after a command", f"true && KR_SITE_URL='{ADDRESS}'\n", "not the address"),
        ("after a semicolon", f"x=1; KR_SITE_URL='{ADDRESS}'\n", "not the address"),
        ("exported", f"export KR_SITE_URL='{ADDRESS}'\n", "not the address"),
        ("indented", f"  KR_SITE_URL='{ADDRESS}'\n", "not the address"),
        ("none", "", "no KR_SITE_URL"),
    ):
        script = plant(os.path.join(scratch, name), install_script(site=site).encode())
        refuses(lambda script=script: check_install_script(script, ADDRESS), says)
    refuses(lambda: check_install_script(os.path.join(scratch, "missing"), ADDRESS), "does not exist")


def case_an_install_script_that_sets_the_site_a_second_time_is_refused(scratch):
    # The constant's own line stands, and the site is set again in a form that a check of the lines
    # that start with the assignment does not see.
    for name, again in (
        ("after a command", f"true && KR_SITE_URL='{OTHER_ADDRESS}'\n"),
        ("after a colon", f":; KR_SITE_URL='{OTHER_ADDRESS}'\n"),
        ("on the same line", f"KR_SITE_URL='{ADDRESS}'; KR_SITE_URL='{OTHER_ADDRESS}'\n"),
        ("twice", f"KR_SITE_URL='{OTHER_ADDRESS}'\n"),
        ("exported", f"export KR_SITE_URL='{OTHER_ADDRESS}'\n"),
        ("appended", "KR_SITE_URL+='.bak'\n"),
        ("in quotes", f"eval \"KR_SITE_URL='{OTHER_ADDRESS}'\"\n"),
        ("in a here-document", f"cat <<EOF\nKR_SITE_URL='{OTHER_ADDRESS}'\nEOF\n"),
    ):
        script = plant(os.path.join(scratch, name), install_script(site=SITE_LINE, tail=again).encode())
        refuses(lambda script=script: check_install_script(script, ADDRESS), "more than once")


def case_an_install_script_that_does_not_fetch_the_pointer_from_its_constant_is_refused(scratch):
    for name, fetch, says in (
        ("another site", f"    fetch '{OTHER_ADDRESS}' \"$kr_tmp/latest.json\" 65536 120 'latest.json'\n", "does not read only"),
        ("another variable", "    fetch \"$kr_url\" \"$kr_tmp/latest.json\" 65536 120 'latest.json'\n", "does not read only"),
        ("a site after it", POINTER_FETCH.rstrip("\n") + " https://other.example/latest.json\n", "does not read only"),
        ("two", POINTER_FETCH + POINTER_FETCH, "2 fetches of the pointer"),
        ("none", "", "0 fetches of the pointer"),
    ):
        script = plant(os.path.join(scratch, name), install_script(fetch=fetch).encode())
        refuses(lambda script=script: check_install_script(script, ADDRESS), says)
    # A script larger than the limit is refused, and not read in part: what stands past the limit is
    # a second assignment, which a read of the first part alone would not see.
    padded = install_script(tail="\n" * LARGEST_SCRIPT + f"KR_SITE_URL='{OTHER_ADDRESS}'\n")
    script = plant(os.path.join(scratch, "large"), padded.encode())
    refuses(lambda: check_install_script(script, ADDRESS), "larger than")


def case_an_install_script_that_holds_an_address_outside_its_constants_is_refused(scratch):
    # Each form puts an address into a line that is not one of the two constants, in a way that the
    # lines of the constant and of the one fetch do not see.
    other = "https://other.example/latest.json"
    for name, tail in (
        ("curl", f'curl -fsS {other} -o "$kr_tmp/latest.json"\n'),
        ("wget", f'wget -q -O "$kr_tmp/latest.json" {other}\n'),
        ("a fetch split by a backslash", f"    fetch \\\n    '{other}' \"$kr_tmp/latest.json\" 65536 120 'latest.json'\n"),
        ("a second fetch from another site", "    fetch 'https://other.example/pointer' \"$kr_tmp/p\" 65536 120 'pointer'\n"),
        ("a here-document", f"cat <<EOF\n{other}\nEOF\n"),
        ("a read fed by a here-document", f"read -r KR_SITE_URL <<EOF\n{other}\nEOF\n"),
        ("a comment", "# the notes are at https://other.example/notes\n"),
        ("a second base", "KR_RELEASE_BASE='https://other.example/releases'\n"),
    ):
        script = plant(os.path.join(scratch, name), install_script(tail=tail).encode())
        refuses(lambda script=script: check_install_script(script, ADDRESS), "holds an address that is not one of its two constants")


def case_an_install_script_that_uses_the_site_variable_in_another_way_is_refused(scratch):
    # Each form changes or reads the site constant in a way that is not a plain read, and holds no
    # address of its own: only the test of the name sees it.
    for name, tail in (
        ("a read fed by a here-document", "read -r KR_SITE_URL <<EOF\n$kr_other\nEOF\n"),
        ("a read from a file", 'read -r KR_SITE_URL < "$kr_tmp/site"\n'),
        ("unset and a default expansion", 'unset KR_SITE_URL\n: "${KR_SITE_URL:=$kr_other}"\n'),
        ("a default expansion", 'site="${KR_SITE_URL:-$kr_other}"\n'),
        ("printf -v", "printf -v KR_SITE_URL '%s' \"$kr_other\"\n"),
        ("for", 'for KR_SITE_URL in "$kr_other"; do :; done\n'),
        ("export", "export KR_SITE_URL\n"),
        ("a longer name", 'echo "$KR_SITE_URL_OTHER"\n'),
        ("a name in a word", "echo WITH_KR_SITE_URL\n"),
    ):
        script = plant(os.path.join(scratch, name), install_script(tail=tail).encode())
        refuses(lambda script=script: check_install_script(script, ADDRESS), "other than as its constant or a plain read")


def step_of(name, lines=CASE_STEP, more=""):
    """A step whose first line is the `if:` line and whose script is the other `lines`; `more` ends it."""
    script = "".join(f"          {line}\n" for line in lines[1:])
    return f"      - name: {name}\n        {lines[0]}\n        run: |\n{script}{more}"


def install_step_of(lines=INSTALL_STEP, more=""):
    """The install step: the first of `lines` stands in its `env:` block, the others are its script; `more` ends it."""
    script = "".join(f"          {line}\n" for line in lines[1:])
    return f"      - name: Unpack, verify, install and start it\n        env:\n          {lines[0]}\n        run: |\n{script}{more}"


def self_test_step_of(lines=SELF_TEST_STEP, more=""):
    """The step of the run's own self-tests, whose script is the `lines`; `more` ends it."""
    script = "".join(f"          {line}\n" for line in lines)
    return f"      - name: Test the checks this run makes\n        run: |\n{script}{more}"


def workflow_text(*steps, install=None, tests=None):
    """A workflow of the steps, between a build step before them and a build step after them, the
    self-test step (the text of `tests`, which is `""` for none) before the steps, and the install
    step (the text of `install`, which is `""` for none) after them."""
    return (
        "jobs:\n  tree:\n    steps:\n      - name: Build the host executables\n        run: cargo build --locked\n\n"
        + (self_test_step_of() if tests is None else tests)
        + "\n"
        + "\n".join(steps)
        + "\n"
        + (install_step_of() if install is None else install)
        + "      - name: Build the release tool\n        run: cargo build --locked --release -p kr-release\n"
    )


def case_a_workflow_that_runs_the_products_case_passes(scratch):
    passes(lambda: check_workflow(plant(os.path.join(scratch, "workflow.yml"), workflow_text(step_of("Make a place")).encode())))


def case_a_workflow_that_does_not_ask_the_installed_programs_doctor_is_refused(scratch):
    # The step that starts the installed program, taken out of the workflow or changed: the step that
    # holds the host start check's call is the one the check finds, and it must hold every other line.
    case = step_of("Make a place")
    lacking = [
        (f"without line {index}", workflow_text(case, install=install_step_of(INSTALL_STEP[:index] + INSTALL_STEP[index + 1 :])), "lacks the line")
        for index, line in enumerate(INSTALL_STEP)
        if line != INSTALL_MARKER
    ]
    for name, text, says in (
        ("no step", workflow_text(case, install=""), "unpacks, verifies, installs and starts the built tree"),
        *lacking,
        ("another value", workflow_text(case, install=install_step_of(('KR_HOST_START_EXPECTS_UPDATE_POINTER: ""',) + INSTALL_STEP[1:])), "lacks the line"),
        ("out of order", workflow_text(case, install=install_step_of(INSTALL_STEP[:1] + INSTALL_STEP[2:3] + INSTALL_STEP[1:2] + INSTALL_STEP[3:])), "lacks the line"),
        ("goes on", workflow_text(case, install=install_step_of(more="        continue-on-error: true\n")), "goes on after a failure"),
        ("twice", workflow_text(case, install=install_step_of() + install_step_of()), "2 steps"),
    ):
        path = plant(os.path.join(scratch, "install-" + name.replace(" ", "-") + ".yml"), text.encode())
        refuses(lambda path=path: check_workflow(path), says)


def case_a_workflow_that_does_not_run_the_host_start_checks_own_self_test_is_refused(scratch):
    # The line that calls the self-test, taken out of a step that has other self-tests, and the step
    # taken out whole: the step that holds the marker is the one the check finds.
    case = step_of("Make a place")
    others = ("python3 scripts/check-update-pointer-build.py self-test",)
    for name, text, says in (
        ("the line taken out", workflow_text(case, tests=self_test_step_of(others)), "runs the host start check's own self-test"),
        ("no step", workflow_text(case, tests=""), "runs the host start check's own self-test"),
        ("twice", workflow_text(case, tests=self_test_step_of() + self_test_step_of()), "2 steps"),
        ("goes on", workflow_text(case, tests=self_test_step_of(more="        continue-on-error: true\n")), "goes on after a failure"),
    ):
        path = plant(os.path.join(scratch, "tests-" + name.replace(" ", "-") + ".yml"), text.encode())
        refuses(lambda path=path: check_workflow(path), says)


def case_a_workflow_that_does_not_run_the_products_case_is_refused(scratch):
    # Each line of the step, taken out in turn: the step that holds the case's name is the one the
    # check finds, and it must hold every other line. (The line with the name is what finds it.) The
    # two lines at its end hold the case to its own line that it passed and to a count of one case.
    lacking = [
        (f"without line {index}", workflow_text(step_of("Make a place", CASE_STEP[:index] + CASE_STEP[index + 1 :])), "lacks the line")
        for index, line in enumerate(CASE_STEP)
        if line != f"case_name={CASE}"
    ]
    exact = 'cargo test --locked -p kr-cli --lib -- --exact "$case_name" > "$log" 2>&1 || { cat "$log"; exit 1; }'
    assert exact in CASE_STEP
    for name, text, says in (
        ("no step", workflow_text(), "runs the product's own case"),
        *lacking,
        ("not exact", workflow_text(step_of("Make a place", tuple(exact.replace("--exact ", "") if line == exact else line for line in CASE_STEP))), "lacks the line"),
        ("another target", workflow_text(step_of("Make a place", ("if: matrix.target == 'aarch64-apple-darwin'",) + CASE_STEP[1:])), "lacks the line"),
        ("no condition", workflow_text(step_of("Make a place", ("name: x",) + CASE_STEP[1:])), "lacks the line"),
        ("out of order", workflow_text(step_of("Make a place", CASE_STEP[:1] + CASE_STEP[2:3] + CASE_STEP[1:2] + CASE_STEP[3:])), "lacks the line"),
        ("goes on", workflow_text(step_of("Make a place", more="        continue-on-error: true\n")), "goes on after a failure"),
        ("twice", workflow_text(step_of("Make a place"), step_of("Make a place again")), "2 steps"),
    ):
        path = plant(os.path.join(scratch, name.replace(" ", "-") + ".yml"), text.encode())
        refuses(lambda path=path: check_workflow(path), says)
    refuses(lambda: check_workflow(os.path.join(scratch, "missing.yml")), "does not exist")


# The other sentences of the doctor's check, each of an arm that is read only when the build holds a pointer.
SAID_OFF_BY_VARIABLE = "KR_NO_UPDATE_CHECK is set, so the daily read does not run"
SAID_OFF_BY_KEY = "updates.check is off, so the daily read does not run"
SAID_NOT_TOLD = "setup has not yet told what the daily read does, so it does not run"
SAID_NO_STATE = "this host's state directory is not known, so the last read is not either"
UPDATE_TITLE = "The daily read of the update pointer that says when a newer host release is out"


def doctor_text(status, detail, checks_named=(DOCTOR_CHECK,)):
    """The document of `kr --json doctor` (the `doctor` member as `doctor()` in the doctor module writes
    it: healthy, checks with id, title, status, detail and remedy), with one check for each name."""
    checks = [
        {"id": name, "title": UPDATE_TITLE, "status": status, "detail": detail, "remedy": None}
        for name in checks_named
    ]
    document = {"ok": True, "doctor": {"healthy": True, "checks": checks, "command_integrations": [], "launch_probes": [], "metrics": None}}
    return json.dumps(document)


def case_a_doctor_document_of_a_build_with_a_pointer_passes(scratch):
    # Every arm of the check after the first is read only where the build holds a pointer: the read turned
    # off by the variable and by the configuration, the person not told yet, the state directory not known
    # (which has the status of the first arm), and a last read that found something.
    for index, (status, detail) in enumerate(
        (
            ("ok", SAID_OFF_BY_VARIABLE),
            ("ok", SAID_OFF_BY_KEY),
            ("ok", SAID_NOT_TOLD),
            ("not_applicable", SAID_NO_STATE),
            ("ok", "kr has not read the update pointer yet"),
            ("warning", "the update pointer, last asked for at second 86400 since 1970, names a release above the one that runs"),
        )
    ):
        path = plant(os.path.join(scratch, f"holds-{index}.json"), doctor_text(status, detail).encode())
        passes(lambda path=path: check_doctor(path))


def case_a_doctor_document_of_a_build_with_no_pointer_is_refused(scratch):
    refused = (
        ("no pointer", doctor_text("not_applicable", NO_POINTER_SENTENCE), "the installed program's doctor says: " + NO_POINTER_SENTENCE),
        ("no pointer under another status", doctor_text("ok", NO_POINTER_SENTENCE), "the installed program's doctor says"),
        ("no such check", doctor_text("ok", SAID_NOT_TOLD, ("startup-definition",)), "holds 0 checks"),
        ("the check twice", doctor_text("ok", SAID_NOT_TOLD, (DOCTOR_CHECK, DOCTOR_CHECK)), "holds 2 checks"),
        ("no sentence", json.dumps({"doctor": {"checks": [{"id": DOCTOR_CHECK, "status": "ok"}]}}), "has no sentence"),
        ("an empty sentence", doctor_text("ok", ""), "has an empty sentence"),
        ("a sentence of white space", doctor_text("ok", " \t "), "has an empty sentence"),
        ("no checks", json.dumps({"doctor": {}}), "no list of checks"),
        ("not a document", json.dumps([]), "no list of checks"),
        ("empty", "", "not JSON"),
        ("text", "kr: the control daemon is not running", "not JSON"),
    )
    for name, text, says in refused:
        path = plant(os.path.join(scratch, name.replace(" ", "-") + ".json"), text.encode())
        refuses(lambda path=path: check_doctor(path), says)
    refuses(lambda: check_doctor(os.path.join(scratch, "missing.json")), "does not exist")


def case_the_sentences_that_the_doctor_documents_here_hold_are_the_doctors_own(scratch):
    """The reader refuses by the first arm's sentence, byte for byte, so a change of that sentence in the
    doctor must show here, and not pass every build. The documents above are made of the doctor's own
    sentences. This reads the source of the check and of the names that it quotes, from the repository
    this script stands in."""
    base = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    sources = {}
    for name in ("doctor/update_check.rs", "update_notice.rs"):
        try:
            sources[name] = read_bytes(os.path.join(base, "crates", "kr-cli", "src", name)).decode("utf-8")
        except Refused as refusal:
            raise AssertionError(f"the source of the doctor's check cannot be read: {refusal}") from None
    check, notice = sources["doctor/update_check.rs"], sources["update_notice.rs"]
    assert f'pub const UPDATE_CHECK: &str = "{DOCTOR_CHECK}";' in check, "the doctor's check is no longer named " + DOCTOR_CHECK
    for sentence in (NO_POINTER_SENTENCE, SAID_NOT_TOLD, SAID_NO_STATE):
        assert check.count(f'"{sentence}"') == 1, f"the doctor's own text does not hold exactly one {sentence!r}"
    for name, rest in (("KR_NO_UPDATE_CHECK", " is set, so the daily read does not run"), ("updates.check", " is off, so the daily read does not run")):
        assert check.count(f'"{rest}"') == 1, f"the doctor's own text does not hold exactly one {rest!r}"
        assert f'= "{name}";' in notice, f"the name {name} is not the one the notice module holds"
    assert check.index(f'"{NO_POINTER_SENTENCE}"') < check.index('" is set, so the daily read does not run"'), "the sentence of a build with no pointer is no longer the first arm's"


# The constant of the product's case that names the variable giving the address the case expects.
EXPECTED_NAME = re.compile(r'const EXPECTED_ADDRESS: &str = "([A-Z][A-Z0-9_]*)";')
# The case's read of the environment through that constant.
READ_THROUGH_CONSTANT = re.compile(r"std::env::var\(\s*EXPECTED_ADDRESS\s*\)")


def hold_case_variable(source):
    """The product's case reads the address it expects from the variable that its constant
    `EXPECTED_ADDRESS` names, and the workflow's step (`CASE_STEP`) sets and exports one: nothing else
    ties the two names. With either changed, the case finds no variable, returns early, prints its
    passed line and counts as one passed case, and the comparison is never made. The source holds the
    constant once and reads the environment once through it (a case that reads a literal name is not
    tied to the constant), and the step sets that name from the address file and exports it."""
    found = EXPECTED_NAME.findall(source)
    if len(found) != 1:
        raise Refused(f"the source of the product's case holds {len(found)} constants named EXPECTED_ADDRESS, and one must")
    reads = READ_THROUGH_CONSTANT.findall(source)
    if len(reads) != 1:
        raise Refused(f"the source of the product's case reads the environment through EXPECTED_ADDRESS {len(reads)} times, and one must")
    name = found[0]
    if f'{name}="$(cat release/tester-channel/pointer-address)"' not in CASE_STEP or f"export {name}" not in CASE_STEP:
        raise Refused(f"the product's case reads the address it expects from {name}, and the lines of the workflow's step do not set and export it")


def case_the_variable_of_the_case_is_the_one_the_step_sets(scratch):
    """Reads the source of the product's case from the repository this script stands in."""
    base = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    try:
        source = read_bytes(os.path.join(base, "crates", "kr-cli", "src", "update", "pointer.rs")).decode("utf-8")
    except Refused as refusal:
        raise AssertionError(f"the source of the product's case cannot be read: {refusal}") from None
    declared = EXPECTED_NAME.search(source)
    assert declared is not None, "the product's case no longer declares EXPECTED_ADDRESS"
    passes(lambda: hold_case_variable(source))
    other = declared.group(0).replace(declared.group(1), declared.group(1) + "_ELSE")
    refuses(lambda: hold_case_variable(source.replace(declared.group(0), other)), "do not set and export it")
    refuses(lambda: hold_case_variable(source.replace(declared.group(0), "")), "holds 0 constants")
    refuses(lambda: hold_case_variable(source + "\n    " + declared.group(0) + "\n"), "holds 2 constants")
    refuses(lambda: hold_case_variable(READ_THROUGH_CONSTANT.sub('std::env::var("A_LITERAL_NAME")', source)), "through EXPECTED_ADDRESS 0 times")
    refuses(lambda: hold_case_variable(source + "\n    let _ = std::env::var(EXPECTED_ADDRESS);\n"), "through EXPECTED_ADDRESS 2 times")


CASES = [(name[len("case_") :], function) for name, function in sorted(globals().items()) if name.startswith("case_")]


def self_test(only=None):
    names = [name for name, _ in CASES]
    if only is not None and only not in names:
        print(f"check-update-pointer-build: no case named {only!r}; the cases are: {', '.join(names)}", file=sys.stderr)
        return 2
    failures = 0
    for name, function in CASES:
        if only is not None and name != only:
            continue
        with tempfile.TemporaryDirectory(prefix="kr-pointer-build-") as scratch:
            try:
                function(scratch)
                print(f"ok   {name}")
            except AssertionError as failure:
                failures += 1
                print(f"FAIL {name}: {failure}")
    return 1 if failures else 0


def main(arguments):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("check-file", help="hold the address file to one plain line").add_argument("--address-file", required=True)
    installing = commands.add_parser("check-install-script", help="hold the install script's site constant to the address")
    installing.add_argument("--script", required=True)
    installing.add_argument("--address-file", required=True)
    flowing = commands.add_parser("check-workflow", help="hold the release workflow to the step that runs the product's own case")
    flowing.add_argument("--workflow", required=True)
    asking = commands.add_parser("check-doctor", help="read the installed program's doctor for a build that holds an update pointer")
    asking.add_argument("--document", required=True)
    reading = commands.add_parser("check", help="read a built program for the address")
    reading.add_argument("--program", required=True)
    reading.add_argument("--address-file", required=True)
    reading.add_argument("--record-dir", required=True)
    reading.add_argument("--built-after")
    reading.add_argument("--none", action="store_true", help="the program must hold no pointer")
    commands.add_parser("self-test", help="put the checks through what they must refuse").add_argument("case", nargs="?")
    parsed = parser.parse_args(arguments)
    if parsed.command == "self-test":
        return self_test(parsed.case)
    if parsed.command == "check-doctor":
        try:
            check_doctor(parsed.document)
        except Refused as refusal:
            print(f"check-update-pointer-build: {refusal}", file=sys.stderr)
            return 1
        print("check-update-pointer-build: the installed kr holds an update pointer: its doctor does not say that this build holds none")
        return 0
    if parsed.command == "check-workflow":
        try:
            check_workflow(parsed.workflow)
        except Refused as refusal:
            print(f"check-update-pointer-build: {refusal}", file=sys.stderr)
            return 1
        print(f"check-update-pointer-build: {parsed.workflow} runs the product's own case for the address")
        return 0
    try:
        address = address_from(parsed.address_file)
        if parsed.command == "check-file":
            what = f"{parsed.address_file} holds one plain https address"
        elif parsed.command == "check-install-script":
            check_install_script(parsed.script, address)
            what = f"{parsed.script} holds the address of {parsed.address_file}"
        else:
            check_program(parsed.program, address, parsed.record_dir, parsed.built_after, parsed.none)
            what = f"{parsed.program} holds " + ("no pointer address" if parsed.none else "the address, as the build's record says")
    except Refused as refusal:
        print(f"check-update-pointer-build: {refusal}", file=sys.stderr)
        return 1
    print(f"check-update-pointer-build: {what}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
