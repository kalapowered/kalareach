#!/usr/bin/env python3
"""Holds the Linux test jobs of the landing workflow to the workspace.

The workspace's tests run on Linux in three jobs of `.github/workflows/core-ci.yml`, each on a runner
of its own: the `rust` job, whose `Test` step runs the packages of its own list as `-p <package>`
words, and the two legs of the `rust-tests` job, each of whose matrix entries names the packages it
tests in a `packages` value of the same words. Every test the workspace has must run in exactly one of
the three, once: this reads the three lists from the workflow, asks Cargo for the workspace's members,
and fails when

  * a member is in no list, so its tests would run in no job,
  * a member is in two lists, or twice in one, so its tests would run twice,
  * a list names a package that is not a member of the workspace,
  * a list has a word that is not `-p` or a package, or names no package (`cargo test` with no
    package selects every member of the workspace),
  * the `rust` job's `Test` step is not a plain `cargo test --locked -p <package> ...` list: a
    `--workspace` or an `--exclude` form is refused, because the lists are the division, and so is
    any other flag, and a job with no such step or with two of them,
  * a leg of the matrix job has no `Test` step, has two, or has one whose command is anything but
    `cargo test --locked ${{ matrix.packages }}` (a flag after the packages would run fewer tests
    of the leg's packages with every list holding), or the job has a `Test` step that names no leg
    in its `if`,
  * the matrix has a test leg twice, lacks one of the two, or has a test part besides them (the
    Test steps are one for each part, so an extra part would run packages no step names), where a
    part is read as GitHub reads it: quoted or plain, with a comment after it, in any case,
  * the matrix has a part or an entry in a form this does not read (a flow mapping, an expression),
    or a `part` key written other than as the bare word `part` before its colon (in quotes, in
    capitals, with a space before the colon, or as a complex key), which YAML and GitHub read as the
    same key and a line-by-line reader does not. Any quoted key is refused, whatever it spells: a
    double-quoted key can spell `part` with an escape.

A new crate therefore has to be put in one of the lists before any job passes.

    python3 scripts/check-linux-test-division.py check [--locked]
    python3 scripts/check-linux-test-division.py self-test

`self-test` puts the check through a workflow and a workspace that are written out here: the division
that holds, a member left out of each list, a member in two lists or in all three, a member twice in
one list, a name that is no member, a word that is no package, an empty list, a `--workspace` form, an
`--exclude` form, a flag beyond `--locked`, a `Test` step that is missing or written twice, a leg that
is missing, a leg twice, a third leg (also quoted, in another case, or with a comment, or with its
`part` key in quotes with or without an escape, in capitals, spaced or complex), a part in a form
not read, and a leg's `Test` step with a flag after its packages, with a command that is not the
matrix one, missing, written twice, or naming no leg. Each fault must be refused and named, and the
division that holds must pass.
"""

import argparse
import json
import os
import re
import subprocess
import sys

WORKFLOW = os.path.join(".github", "workflows", "core-ci.yml")
RUST_JOB = "rust"
MATRIX_JOB = "rust-tests"
LEGS = ["tests-2", "tests-3"]
JOBS = [RUST_JOB, *LEGS]
TEST_STEP = "Test"
LEG_COMMAND = "cargo test --locked ${{ matrix.packages }}"


def job_text(workflow, name):
    """The lines of the job `name`: from its key to the next key at the same indentation."""
    lines = workflow.splitlines()
    try:
        start = lines.index(f"  {name}:")
    except ValueError:
        raise SystemExit(f"the workflow has no {name} job")
    end = len(lines)
    for at in range(start + 1, len(lines)):
        if re.match(r"  [A-Za-z0-9_-]+:\s*$", lines[at]):
            end = at
            break
    return lines[start:end]


def decode(value):
    """The name a matrix value gives, as GitHub reads it: a plain or a quoted scalar, a comment after
    it left off, in lower case because GitHub compares and matches `startsWith` without regard to
    case. `None` for any other form, an expression among them."""
    value = re.sub(r"\s+#.*$", "", value).strip()
    if len(value) >= 2 and value[0] == value[-1] and value[0] in "'\"":
        value = value[1:-1]
    return value.lower() if re.fullmatch(r"[A-Za-z0-9_-]+", value) else None


def other_spelling(text):
    """Whether a line has the key `part` in a spelling that YAML reads as the same key and this does
    not: quoted, in capitals (GitHub looks a matrix property up without regard to case), with a
    space before the colon, or as a complex key (`? part`). A quoted key of any name is refused
    without being decoded, since a double-quoted key can spell `part` with an escape."""
    if re.match(r"(?:-\s+)?\?\s+['\"]?part['\"]?\s*(?:#.*)?$", text, re.IGNORECASE):
        return True
    if re.match(r"(?:-\s+)?(['\"]).*?\1\s*:(?:\s|$)", text):
        return True
    key = re.match(r"(?:-\s+)?(['\"]?)([A-Za-z0-9_-]+)\1(\s*):(?:\s|$)", text)
    if not key or key.group(2).lower() != "part":
        return False
    return bool(key.group(1) or key.group(3)) or key.group(2) != "part"


def unreadable(workflow):
    """The lines of the matrix job that name a part or open an entry in a form this does not read: an
    entry written as a flow mapping or a flow sequence, a `part` key in another spelling, and a part
    that is not a name."""
    odd = []
    for line in job_text(workflow, MATRIX_JOB):
        text = line.strip()
        if text.startswith("#"):
            continue
        if re.match(r"-\s+[{\[]", text) or other_spelling(text):
            odd.append(text)
        elif re.search(r"\bpart:", text):
            matched = re.match(r"(?:-\s+)?part:\s*(.*)$", text)
            if not matched or decode(matched.group(1)) is None:
                odd.append(text)
    return odd


def entries(workflow):
    """The matrix entries of the matrix job, in order, as (part, words of its `packages` value or None)."""
    lines = job_text(workflow, MATRIX_JOB)
    found = []
    at = 0
    while at < len(lines):
        line = lines[at]
        at += 1
        if line.lstrip().startswith("#"):
            continue
        matched = re.match(r"\s+(?:-\s+)?part:\s*(.*)$", line)
        if matched:
            found.append([decode(matched.group(1)) or "", None])
            continue
        matched = re.match(r"(\s+)(?:-\s+)?packages:\s*(>-|>|\|-|\||)\s*(.*)$", line)
        if not matched or not found:
            continue
        indent = len(matched.group(1))
        words = matched.group(3).split()
        while at < len(lines) and (
            not lines[at].strip() or len(lines[at]) - len(lines[at].lstrip()) > indent
        ):
            words.extend(lines[at].split())
            at += 1
        found[-1][1] = words
    return [(part, words) for part, words in found]


def leg_lists(workflow):
    """The words of the `packages` value of each leg named in LEGS, by `part`."""
    return {part: words for part, words in entries(workflow) if part in LEGS and words is not None}


def test_steps(workflow, job=RUST_JOB):
    """The steps of a job (the `rust` job by default) called `Test`, each as its lines: a step starts
    at a `- ` six spaces in and runs to the next."""
    steps = []
    for line in job_text(workflow, job):
        if re.match(r"      - ", line):
            steps.append([line])
        elif steps:
            steps[-1].append(line)
    return [
        step
        for step in steps
        if re.fullmatch(rf"      - name:\s*{TEST_STEP}\s*(#.*)?", step[0])
    ]


def run_words(step):
    """The words of a step's `run:` text, the key's own line and the lines indented under it, or
    `None` for a step with no `run:` key of its own."""
    for at, line in enumerate(step):
        matched = re.match(r"        run:\s*(>-|>|\|-|\||)\s*(.*)$", line)
        if not matched:
            continue
        words = matched.group(2).split()
        for later in step[at + 1 :]:
            if later.strip() and len(later) - len(later.lstrip()) <= 8:
                break
            words.extend(later.split())
        return words
    return None


def packages_of(words):
    """The package names in a list of `-p <package>` words, and the words that are neither."""
    names = []
    odd = []
    at = 0
    while at < len(words):
        if words[at] == "-p" and at + 1 < len(words):
            names.append(words[at + 1])
            at += 2
        else:
            odd.append(words[at])
            at += 1
    return names, odd


def rust_list(workflow):
    """The `rust` job's list as (names, odd words, faults of the step itself)."""
    steps = test_steps(workflow)
    if not steps:
        return [], [], [f"the {RUST_JOB} job has no step called {TEST_STEP}"]
    if len(steps) > 1:
        return [], [], [f"the {RUST_JOB} job has {len(steps)} steps called {TEST_STEP}"]
    words = run_words(steps[0])
    if words is None:
        return [], [], [f"the {RUST_JOB} job's {TEST_STEP} step has no `run:` text this check reads"]
    faults = []
    if words[:3] != ["cargo", "test", "--locked"]:
        faults.append(f"the {RUST_JOB} job's {TEST_STEP} step does not start with `cargo test --locked`")
        return [], [], faults
    names, odd = packages_of(words[3:])
    return names, odd, faults


def leg_of(step):
    """The leg a step runs on, read from its own `if:` as `${{ matrix.part == '<leg>' }}`, or `None`
    for a step with no such condition, and the condition's text."""
    for line in step[1:]:
        matched = re.match(r"        if:\s*(.*)$", line)
        if matched:
            condition = re.sub(r"\s+#.*$", "", matched.group(1)).strip()
            named = re.fullmatch(r"\$\{\{\s*matrix\.part\s*==\s*'([A-Za-z0-9_-]+)'\s*\}\}", condition)
            return (named.group(1) if named else None), condition
    return None, ""


def leg_test_faults(workflow):
    """What is wrong with the `Test` steps of the matrix job: each leg has one, on the leg its `if`
    names, and its command is exactly LEG_COMMAND. The leg's `packages` value is the division, and a
    flag after it (`--lib`, `--no-run`, a test name) would run fewer tests of those packages than
    the list says, with every list still holding."""
    faults = []
    held = {leg: [] for leg in LEGS}
    for step in test_steps(workflow, MATRIX_JOB):
        leg, condition = leg_of(step)
        if leg in held:
            held[leg].append(step)
        else:
            faults.append(
                f"a {TEST_STEP} step of the {MATRIX_JOB} job does not run on one leg: its condition is `{condition or 'none'}`"
            )
    for leg in LEGS:
        if not held[leg]:
            faults.append(f"the {leg} leg has no step called {TEST_STEP}")
        elif len(held[leg]) > 1:
            faults.append(f"the {leg} leg has {len(held[leg])} steps called {TEST_STEP}")
        for step in held[leg]:
            for line in step[1:]:
                matched = re.match(r"        (continue-on-error|shell):\s*(.*)$", line)
                if not matched:
                    continue
                value = re.sub(r"\s+#.*$", "", matched.group(2)).strip().strip("'\"")
                if matched.group(1) == "shell":
                    faults.append(
                        f"the {leg} leg's {TEST_STEP} step names a shell (`{value}`), which can change what its command does"
                    )
                elif value != "false":
                    faults.append(
                        f"the {leg} leg's {TEST_STEP} step has `continue-on-error: {value}`, so a failure of its tests passes"
                    )
            words = run_words(step)
            if words != LEG_COMMAND.split():
                shown = " ".join(words) if words is not None else "no `run:` text"
                faults.append(
                    f"the {leg} leg's {TEST_STEP} step runs `{shown}`, not `{LEG_COMMAND}`: the leg's packages are its division"
                )
    return faults


def problems(workflow, members):
    """What is wrong with the division of `members` in `workflow`, one sentence for each fault."""
    leg_faults = leg_test_faults(workflow)
    faults = [
        f"the matrix has a line in a form the check does not read: {text}"
        for text in unreadable(workflow)
    ]
    parts = [part for part, _ in entries(workflow)]
    for part in sorted(
        {part for part in parts if part.lower().startswith("tests") and part not in LEGS}
    ):
        faults.append(f"the matrix has a test leg {part}, which the check does not hold to the workspace")
    for leg in LEGS:
        if parts.count(leg) == 0:
            faults.append(f"the {MATRIX_JOB} job's matrix has no {leg} leg")
        elif parts.count(leg) > 1:
            faults.append(f"the {MATRIX_JOB} job's matrix has the {leg} leg {parts.count(leg)} times")
    found = leg_lists(workflow)
    for leg in LEGS:
        if parts.count(leg) == 1 and leg not in found:
            faults.append(f"{leg} has no packages list")
    rust_names, rust_odd, step_faults = rust_list(workflow)
    faults.extend(step_faults)
    if faults:
        return faults + leg_faults
    lists = {RUST_JOB: (rust_names, rust_odd)}
    for leg in LEGS:
        lists[leg] = packages_of(found[leg])
    named = {}
    for job in JOBS:
        names, odd = lists[job]
        if not names:
            faults.append(f"{job} names no package, and `cargo test` with none selects every member")
        for word in odd:
            if job == RUST_JOB and word in ("--workspace", "--exclude", "--all"):
                faults.append(
                    f"the {RUST_JOB} job's {TEST_STEP} step has the form `{word}`: its list of -p words is the division"
                )
            elif job == RUST_JOB and word.startswith("--"):
                faults.append(f"the {RUST_JOB} job's {TEST_STEP} step has the flag `{word}`, beyond `--locked`")
            else:
                faults.append(f"{job}: `{word}` is not `-p` or the name of a package after it")
        for name in sorted({name for name in names if names.count(name) > 1}):
            faults.append(f"{job}: {name} is named more than once")
        named[job] = set(names)
    for at, first in enumerate(JOBS):
        for second in JOBS[at + 1 :]:
            for name in sorted(named[first] & named[second]):
                faults.append(f"{name} is in {first} and {second}, so its tests run twice")
    for name in sorted(set(members).difference(*named.values())):
        faults.append(f"{name} is in no job, so its tests run nowhere")
    for job in JOBS:
        for name in sorted(named[job] - set(members)):
            faults.append(f"{job}: {name} is not a package of the workspace")
    return faults + leg_faults


def workspace_members(locked):
    """The names of the workspace's member packages, from Cargo."""
    command = [os.environ.get("CARGO", "cargo"), "metadata", "--no-deps", "--format-version", "1"]
    if locked:
        command.append("--locked")
    answer = subprocess.run(command, capture_output=True, text=True, check=False)
    if answer.returncode != 0:
        sys.stderr.write(answer.stderr)
        raise SystemExit("cargo metadata failed")
    metadata = json.loads(answer.stdout)
    member_ids = set(metadata["workspace_members"])
    return sorted(
        package["name"] for package in metadata["packages"] if package["id"] in member_ids
    )


def check(locked):
    with open(WORKFLOW, encoding="utf-8") as file:
        workflow = file.read()
    members = workspace_members(locked)
    faults = problems(workflow, members)
    if faults:
        for fault in faults:
            print(f"check-linux-test-division: {fault}", file=sys.stderr)
        return 1
    rust_names, _, _ = rust_list(workflow)
    found = leg_lists(workflow)
    counts = ", ".join(
        [f"the {RUST_JOB} job {len(rust_names)}"]
        + [f"the {leg} leg {len(packages_of(found[leg])[0])}" for leg in LEGS]
    )
    print(f"packages in {counts}: the workspace's {len(members)} members, each in one job")
    return 0


def fixture(
    rust, first, second, extra=(), raw="", test="cargo test --locked", steps=1, legs=None, raw_steps=""
):
    """A workflow with a `rust` job whose `Test` step runs `rust` (a list of names), a `rust-tests`
    job whose two legs name `first` and `second` (a leg given as `None` is left out), and a job
    before and after them. `test` is the step's command up to its packages, and `steps` the number
    of steps called Test. The matrix job has a Test step for each part, running the command in
    `legs` (a map of a part to the commands of its Test steps, one step for each, by default the
    command the check holds each leg to), and `raw_steps` after them."""
    legs = {part: [LEG_COMMAND] for part in LEGS} | (legs or {})
    def leg_step(part, item):
        command, extra = item if isinstance(item, tuple) else (item, "")
        return f"      - name: Test\n        if: ${{{{ matrix.part == '{part}' }}}}\n{extra}        run: {command}\n"

    leg_steps = "".join(leg_step(part, item) for part in LEGS for item in legs[part])

    def entry(part, names):
        words = " ".join(f"-p {name}" for name in names)
        return (
            f"          - name: rust-{part}\n"
            f"            part: {part}\n"
            f"            packages: >-\n"
            f"              {words}\n"
        )

    packages = " ".join(f"-p {name}" for name in rust)
    step = (
        "      - name: Test\n"
        "        timeout-minutes: 140\n"
        "        run: >-\n"
        f"          {test} {packages}\n"
    )
    return (
        "jobs:\n"
        "  other:\n"
        "    name: other\n"
        "    strategy:\n"
        "      matrix:\n"
        "        include:\n"
        "          - name: other\n"
        "            part: tests-2\n"
        "            packages: >-\n"
        "              -p not-a-linux-package\n"
        "    steps:\n"
        "      - name: Test\n"
        "        run: cargo test --locked -p not-a-linux-package\n"
        f"  {RUST_JOB}:\n"
        "    name: rust\n"
        "    steps:\n"
        "      - name: Format\n"
        "        run: cargo fmt --all -- --check\n"
        + step * steps
        + "      - name: The deployment answers every leg\n"
        "        run: bash scripts/e2e-deployment.sh\n"
        f"  {MATRIX_JOB}:\n"
        "    name: ${{ matrix.name }}\n"
        "    strategy:\n"
        "      matrix:\n"
        "        include:\n"
        + (entry("tests-2", first) if first is not None else "")
        + (entry("tests-3", second) if second is not None else "")
        + "".join(entry(part, names) for part, names in extra)
        + raw
        + "    steps:\n"
        + leg_steps
        + raw_steps
        + "  after:\n"
        "    runs-on: x\n"
    )


def self_test():
    members = ["alpha", "beta", "gamma", "delta", "epsilon"]
    holds = (["alpha", "beta"], ["gamma"], ["delta", "epsilon"])
    cases = [
        ("the division that holds", fixture(*holds), []),
        (
            "a member left out of the rust list",
            fixture(["alpha"], ["gamma"], ["delta", "epsilon"]),
            ["beta is in no job"],
        ),
        (
            "a member left out of the second leg's list",
            fixture(["alpha", "beta"], ["gamma"], ["delta"]),
            ["epsilon is in no job"],
        ),
        (
            "a member left out of the first leg's list",
            fixture(["alpha"], ["beta"], ["delta", "epsilon"]),
            ["gamma is in no job"],
        ),
        (
            "a member in the rust list and a leg",
            fixture(["alpha", "beta", "gamma"], ["gamma"], ["delta", "epsilon"]),
            ["gamma is in rust and tests-2"],
        ),
        (
            "a member in both legs",
            fixture(["alpha", "beta"], ["gamma", "delta"], ["delta", "epsilon"]),
            ["delta is in tests-2 and tests-3"],
        ),
        (
            "a member in all three lists",
            fixture(["alpha", "beta", "gamma"], ["gamma"], ["gamma", "delta", "epsilon"]),
            [
                "gamma is in rust and tests-2",
                "gamma is in rust and tests-3",
                "gamma is in tests-2 and tests-3",
            ],
        ),
        (
            "a member twice in one list",
            fixture(["alpha", "beta", "alpha"], ["gamma"], ["delta", "epsilon"]),
            ["rust: alpha is named more than once"],
        ),
        (
            "a member twice in a leg's list",
            fixture(["alpha", "beta"], ["gamma", "gamma"], ["delta", "epsilon"]),
            ["tests-2: gamma is named more than once"],
        ),
        (
            "a name that is no member",
            fixture(["alpha", "beta", "zeta"], ["gamma"], ["delta", "epsilon"]),
            ["rust: zeta is not a package of the workspace"],
        ),
        (
            "a name in a leg that is no member",
            fixture(["alpha", "beta"], ["gamma"], ["delta", "epsilon", "zeta"]),
            ["tests-3: zeta is not a package of the workspace"],
        ),
        (
            "a word that is no package in a leg",
            fixture(["alpha", "beta"], ["gamma"], ["delta", "epsilon"]).replace(
                "              -p gamma\n", "              gamma\n"
            ),
            ["tests-2: `gamma` is not `-p` or the name of a package after it"],
        ),
        (
            "an empty leg list",
            fixture(["alpha", "beta"], [], ["gamma", "delta", "epsilon"]),
            ["tests-2 names no package"],
        ),
        (
            "an empty rust list",
            fixture([], ["gamma"], ["delta", "epsilon", "alpha", "beta"]),
            ["rust names no package"],
        ),
        (
            "a --workspace form in the rust job",
            fixture(["alpha", "beta"], ["gamma"], ["delta", "epsilon"], test="cargo test --locked --workspace"),
            ["has the form `--workspace`"],
        ),
        (
            "an --exclude form in the rust job",
            fixture(
                ["alpha", "beta"],
                ["gamma"],
                ["delta", "epsilon"],
                test="cargo test --locked --workspace --exclude gamma",
            ),
            ["has the form `--exclude`"],
        ),
        (
            "a flag beyond --locked in the rust job",
            fixture(["alpha", "beta"], ["gamma"], ["delta", "epsilon"], test="cargo test --locked --no-fail-fast"),
            ["has the flag `--no-fail-fast`"],
        ),
        (
            "a rust command that is not cargo test",
            fixture(["alpha", "beta"], ["gamma"], ["delta", "epsilon"], test="cargo nextest run --locked"),
            ["does not start with `cargo test --locked`"],
        ),
        (
            "no Test step in the rust job",
            fixture(["alpha", "beta"], ["gamma"], ["delta", "epsilon"], steps=0),
            ["has no step called Test"],
        ),
        (
            "two Test steps in the rust job",
            fixture(["alpha", "beta"], ["gamma"], ["delta", "epsilon"], steps=2),
            ["has 2 steps called Test"],
        ),
        (
            "the first leg missing",
            fixture(["alpha", "beta", "gamma"], None, ["delta", "epsilon"]),
            ["has no tests-2 leg"],
        ),
        (
            "the second leg missing",
            fixture(["alpha", "beta", "delta", "epsilon"], ["gamma"], None),
            ["has no tests-3 leg"],
        ),
        (
            "a leg twice",
            fixture(["alpha", "beta"], ["gamma"], ["delta", "epsilon"], extra=[("tests-3", ["delta", "epsilon"])]),
            ["has the tests-3 leg 2 times"],
        ),
        (
            "a third test leg",
            fixture(["alpha", "beta"], ["gamma"], ["delta", "epsilon"], extra=[("tests-4", ["alpha"])]),
            ["has a test leg tests-4"],
        ),
        (
            "a third test leg in quotes",
            fixture(
                ["alpha", "beta"],
                ["gamma"],
                ["delta", "epsilon"],
                raw="          - name: rust-tests-4\n            part: 'tests-4'\n            packages: >-\n              -p alpha\n",
            ),
            ["has a test leg tests-4"],
        ),
        (
            "a third test leg in another case",
            fixture(
                ["alpha", "beta"],
                ["gamma"],
                ["delta", "epsilon"],
                raw="          - name: rust-tests-4\n            part: Tests-4\n            packages: >-\n              -p alpha\n",
            ),
            ["has a test leg tests-4"],
        ),
        (
            "a third test leg with a comment after its part",
            fixture(
                ["alpha", "beta"],
                ["gamma"],
                ["delta", "epsilon"],
                raw="          - name: rust-tests-4\n            part: tests-4 # more\n            packages: >-\n              -p alpha\n",
            ),
            ["has a test leg tests-4"],
        ),
        (
            "a part key in quotes",
            fixture(
                ["alpha", "beta"],
                ["gamma"],
                ["delta", "epsilon"],
                raw="          - name: rust-tests-4\n            'part': tests-4\n            packages: >-\n              -p alpha\n",
            ),
            ["a form the check does not read: 'part': tests-4"],
        ),
        (
            "a part key spelled with an escape",
            fixture(
                ["alpha", "beta"],
                ["gamma"],
                ["delta", "epsilon"],
                raw='          - name: rust-tests-4\n            "p\\x61rt": tests-4\n            packages: >-\n              -p alpha\n',
            ),
            ["a form the check does not read"],
        ),
        (
            "a part key in capitals",
            fixture(
                ["alpha", "beta"],
                ["gamma"],
                ["delta", "epsilon"],
                raw="          - name: rust-tests-4\n            PART: tests-4\n            packages: >-\n              -p alpha\n",
            ),
            ["a form the check does not read: PART: tests-4"],
        ),
        (
            "a part key with a space before its colon",
            fixture(
                ["alpha", "beta"],
                ["gamma"],
                ["delta", "epsilon"],
                raw="          - name: rust-tests-4\n            part : tests-4\n            packages: >-\n              -p alpha\n",
            ),
            ["a form the check does not read: part : tests-4"],
        ),
        (
            "a part key as a complex key",
            fixture(
                ["alpha", "beta"],
                ["gamma"],
                ["delta", "epsilon"],
                raw="          - name: rust-tests-4\n            ? part\n            : tests-4\n            packages: >-\n              -p alpha\n",
            ),
            ["a form the check does not read: ? part"],
        ),
        (
            "a part that is an expression",
            fixture(
                ["alpha", "beta"],
                ["gamma"],
                ["delta", "epsilon"],
                raw="          - name: rust-tests-4\n            part: ${{ github.sha }}\n            packages: >-\n              -p alpha\n",
            ),
            ["a form the check does not read: part: ${{ github.sha }}"],
        ),
        (
            "an entry written as a flow mapping",
            fixture(
                ["alpha", "beta"],
                ["gamma"],
                ["delta", "epsilon"],
                raw="          - { name: rust-tests-4, part: tests-4 }\n",
            ),
            ["a form the check does not read: - { name: rust-tests-4, part: tests-4 }"],
        ),
        (
            "a flag after a leg's packages",
            fixture(*holds, legs={"tests-2": [LEG_COMMAND + " --lib"]}),
            [f"the tests-2 leg's Test step runs `{LEG_COMMAND} --lib`, not `{LEG_COMMAND}`"],
        ),
        (
            "a leg's command without --locked",
            fixture(*holds, legs={"tests-3": ["cargo test ${{ matrix.packages }}"]}),
            ["the tests-3 leg's Test step runs `cargo test ${{ matrix.packages }}`"],
        ),
        (
            "a leg's command that does not run the matrix packages",
            fixture(*holds, legs={"tests-3": ["cargo test --locked -p alpha"]}),
            ["the tests-3 leg's Test step runs `cargo test --locked -p alpha`"],
        ),
        (
            "a leg with no Test step",
            fixture(*holds, legs={"tests-2": []}),
            ["the tests-2 leg has no step called Test"],
        ),
        (
            "a leg with two Test steps",
            fixture(*holds, legs={"tests-3": [LEG_COMMAND, LEG_COMMAND]}),
            ["the tests-3 leg has 2 steps called Test"],
        ),
        (
            "a leg's Test step that lets its failure pass",
            fixture(*holds, legs={"tests-2": [(LEG_COMMAND, "        continue-on-error: true\n")]}),
            ["the tests-2 leg's Test step has `continue-on-error: true`"],
        ),
        (
            "a leg's Test step with continue-on-error false",
            fixture(*holds, legs={"tests-2": [(LEG_COMMAND, "        continue-on-error: false\n")]}),
            [],
        ),
        (
            "a leg's Test step that names a shell",
            fixture(*holds, legs={"tests-3": [(LEG_COMMAND, "        shell: bash\n")]}),
            ["the tests-3 leg's Test step names a shell (`bash`)"],
        ),
        (
            "a leg's Test step that is disabled",
            fixture(*holds, raw_steps="      - name: Test\n        if: false\n        run: cargo test --locked ${{ matrix.packages }}\n"),
            ["a Test step of the rust-tests job does not run on one leg: its condition is `false`"],
        ),
        (
            "a Test step of the matrix job that names no leg",
            fixture(
                *holds,
                raw_steps="      - name: Test\n        run: cargo test --locked ${{ matrix.packages }}\n",
            ),
            ["a Test step of the rust-tests job does not run on one leg"],
        ),
    ]
    failed = False
    for what, workflow, wanted in cases:
        found = problems(workflow, members)
        ok = all(any(want in fault for fault in found) for want in wanted) and bool(found) == bool(wanted)
        if not ok:
            failed = True
            print(f"self-test: {what}: faults found {found}")
        print(f"self-test: {what}: {'ok' if ok else 'WRONG'}")
    # The rust job's list and the legs' lists are read as they are written.
    holding = fixture(*holds)
    reads = [
        ("the rust list is read", rust_list(holding)[0] == ["alpha", "beta"]),
        ("each leg's list is read", leg_lists(holding) == {"tests-2": ["-p", "gamma"], "tests-3": ["-p", "delta", "-p", "epsilon"]}),
        ("a Test step of another job is not the rust job's", rust_list(holding)[0] != ["not-a-linux-package"]),
    ]
    for what, ok in reads:
        if not ok:
            failed = True
        print(f"self-test: {what}: {'ok' if ok else 'WRONG'}")
    return 1 if failed else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    checking = commands.add_parser("check", help="the workflow's lists against the workspace")
    checking.add_argument("--locked", action="store_true")
    commands.add_parser("self-test", help="the check against faults it must refuse")
    arguments = parser.parse_args()
    if arguments.command == "check":
        return check(arguments.locked)
    return self_test()


if __name__ == "__main__":
    sys.exit(main())
