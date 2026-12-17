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

A job builds its tests with the features of its own packages' dependency graph, and the one step
that ran the whole workspace built with the features all its packages asked for together. A package
that Cargo builds twice (for a build script's dependency, or as a procedural macro and what it uses)
has two copies, each with the features of its own: the target copy, which a case runs against, and
the host copy, which a build script or a macro runs with. Two more commands compare each job's
copies with the whole workspace's, each copy apart from the other:

  * `features` fails on a feature that a job builds a package without, in either copy, against the
    whole workspace, that `FEATURE_DIFFERENCES` does not name, keyed by package (its name, with its
    version where the lock holds several, and its source where one version comes from several
    sources), job, view (`target` or `host`), direction and feature, with its reason. It also holds
    the premises that a reason rests on beyond the listing (`SEAM_PREMISES`): the packages that the
    job builds that depend on a crate, and the modules of it that the one package uses;
  * `targets` fails on a test target that has `required-features`, in a package of a job, that the
    job's own build lacks, so that Cargo skips it with no failure, unless `TARGETS_NOT_BUILT` names
    it for that job with the job that runs it instead. A target moved into another job's list is
    read against that job's build. A `dependency/feature` is read in the copy and the version that
    the package's own dependency edge builds.

Each asks Cargo for the lists' resolution, with colour off: `cargo tree` for the target view (the
build alone, without build dependencies and procedural macros) and for the host view (the full
listing, in which a package is a host copy below a build dependency or a procedural macro, and a
selected package has a line for each copy it has), and `cargo metadata` once for the packages, their
edges and their targets (`features` also reads `Cargo.lock` and `rustc -vV`; `targets` uses the
packages already fetched). Build scripts and macros are built for the machine's own platform, so the
host view is the runner's only where the machine is x86_64 Linux: elsewhere `features` says so and
judges no host entry stale.

    python3 scripts/check-linux-test-division.py check [--locked]
    python3 scripts/check-linux-test-division.py features
    python3 scripts/check-linux-test-division.py targets
    python3 scripts/check-linux-test-division.py self-test

`self-test` puts the check through a workflow and a workspace that are written out here: the division
that holds, a member left out of each list, a member in two lists or in all three, a member twice in
one list, a name that is no member, a word that is no package, an empty list, a `--workspace` form, an
`--exclude` form, a flag beyond `--locked`, a `Test` step that is missing or written twice, a leg that
is missing, a leg twice, a third leg (also quoted, in another case, or with a comment, or with its
`part` key in quotes with or without an escape, in capitals, spaced or complex), a part in a form
not read, and a leg's `Test` step with a flag after its packages, with a command that is not the
matrix one, missing, written twice, or naming no leg. It then writes a workspace of path packages
into a temporary folder and puts `features` and `targets` through Cargo on it, two of the cases with
colour asked for in the environment: the division that holds; a feature that only the whole
workspace unifies (named for its job, and for another job); a feature that the host copy or the
target copy of a package lacks while the other has it (named for each copy); a host copy built for a
build dependency or a procedural macro; a selected package that has two copies with the same
features; a name in two versions, named with and without its version; a target that no build gives
its feature (with and without its entry); a target moved into a job whose build lacks its feature; a
target whose feature only the host copy of its package has; a target that needs a feature of a
dependency, through the dependency's own edge (another version, a renamed dependency, a build
dependency, a procedural macro); a program with a test harness; an example that is no test target.
On listings, metadata and a lock written out in the script it reads a package with its source (two
sources of one name and version are two packages), and it takes a member's test targets from the
member, not from a package of its name from another source. It puts the seam premises through the
workspace (a second package that depends on the crate, a package built only as a dependency, through
a normal or a build edge, a use under a renamed dependency's name, a use of another module or by an
absolute path), and through metadata written out in the script (a package of another source that has
the crate's name is no dependent and gives no name to read). Each fault must be refused and named,
and the division that holds must pass.
"""

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile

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


TRIPLE = "x86_64-unknown-linux-gnu"
# Seconds each call of Cargo may take here. A resolution takes a second or less, so a call that
# reaches this is stuck, and the check fails with that, not with the step's limit.
CARGO_LIMIT = 120


def cargo(arguments, cwd=None):
    """Runs Cargo (`$CARGO` when set, as a test run sets it) and returns its output, or ends the
    check with Cargo's own words. Colour is off: a listing that Cargo colours has escape codes in its
    section lines and branches, and the workflow asks for colour."""
    command = [os.environ.get("CARGO", "cargo"), *arguments]
    try:
        answer = subprocess.run(
            command,
            capture_output=True,
            text=True,
            check=False,
            cwd=cwd,
            timeout=CARGO_LIMIT,
            env={**os.environ, "CARGO_TERM_COLOR": "never"},
        )
    except subprocess.TimeoutExpired:
        raise SystemExit(f"cargo {arguments[0]} took more than {CARGO_LIMIT} seconds")
    if answer.returncode != 0:
        sys.stderr.write(answer.stderr)
        raise SystemExit(f"cargo {arguments[0]} failed")
    return answer.stdout


def job_lists(workflow):
    """The package names of each job's list, as the workflow gives them: the `rust` job's and each
    leg's. A list that cannot be read ends the check: `check` names why."""
    names = {RUST_JOB: rust_list(workflow)[0]}
    found = leg_lists(workflow)
    for leg in LEGS:
        names[leg] = packages_of(found[leg])[0] if leg in found else []
    for job, packages in names.items():
        if not packages:
            raise SystemExit(f"{job} has no list of packages to read; `check` says why")
    return names


# What a job builds its packages with, against what the one step that ran the whole workspace built
# with. A leg runs `cargo test -p <its packages>`, and Cargo unifies features over those packages
# alone, so a feature that only a package of another job asks for is left out of it. A package is
# built twice when something builds it for the host (a build script's dependency, a procedural macro
# and what it uses), and each copy has the features of its own: the target copy is the one a case
# runs against, the host copy the one that a build script or a macro runs with. The two are compared
# apart, each against the whole workspace's, so that the features of one copy never stand in for the
# other's. The target copy is read from the target build alone (`cargo tree` without build
# dependencies and procedural macros); the host copy is every node of the full listing that stands
# below a build dependency or a procedural macro.
VIEWS = ("target", "host")
TARGET_EDGES = "normal,dev,no-proc-macro"
ALL_EDGES = "normal,build,dev"
# A line of `cargo tree -f "{p} {f}"`: the name, `v` and the version, any of `(proc-macro)` and a
# source in parentheses, and the package's features.
NODE = re.compile(r"^(\S+) v(\S+)((?: \([^)]*\))*)(?: (\S+))?$")
# The leading columns of a line of the indented listing: four columns for each level, the last four of a
# package's line being its branch; a `[build-dependencies]` or `[dev-dependencies]` line has none.
INDENT = re.compile(r"^((?:│   |    )*)((?:├── |└── )?)(.*)$")
# A package is its name, its version and its source, since a lock can hold one name and version from
# two sources. The source is one word that the listing, the metadata and the lock agree on: `crates.io`,
# `path` (a package of the workspace or of a local path), a git source's URL without its commit, or
# `registry` (any other registry).
CRATES_IO = ("registry+https://github.com/rust-lang/crates.io-index", "sparse+https://index.crates.io/")


def source_of(spec):
    """The source word of a `Cargo.lock` or `cargo metadata` source: None for a path package."""
    if spec is None:
        return "path"
    if spec in CRATES_IO:
        return "crates.io"
    if spec.startswith("git+"):
        return spec[len("git+"):].split("#")[0]
    return "registry"


def tree_source(text):
    """The source word of what stands in parentheses on a `cargo tree` line: nothing for crates.io, a
    URL for a git source, a path for a package of a path."""
    if text is None:
        return "crates.io"
    if "://" in text:
        return text.split("#")[0]
    if text.startswith("registry"):
        return "registry"
    return "path"


def read_node(text):
    """The ((name, version, source), features, procedural macro) of a package's line, or None."""
    text = text.strip()
    while text.endswith(" (*)"):
        text = text[: -len(" (*)")].rstrip()
    matched = NODE.match(text)
    if not matched:
        return None
    name, version, marks, features = matched.groups()
    marks = re.findall(r"\(([^)]*)\)", marks)
    source = next((mark for mark in marks if mark != "proc-macro"), None)
    found = set(features.split(",")) if features else set()
    found.discard("")
    return (name, version, tree_source(source)), found, "proc-macro" in marks


def unified_features(tree):
    """The features each package of a `cargo tree` listing has, as {(name, version, source): {features}}."""
    found = {}
    for line in tree.splitlines():
        node = read_node(line)
        if node:
            found.setdefault(node[0], set()).update(node[1])
    return found


def host_features(tree, target):
    """The features of each package's host copy in a listing made with the indented prefix, as
    {(name, version, source): {features}}, with a package that has no host copy left out. A package's
    line is a host copy when it stands below a `[build-dependencies]` line, is a procedural macro, or
    stands below a host copy. A selected package has a line at the top for each copy it has: the one
    that has other features than the target copy's (`target`) is the host copy, and when both have
    the target copy's features the first is the host copy, since Cargo lists the copies of a package
    by features and then by kind, the host first."""
    tops = {}
    for line in tree.splitlines():
        indent, branch, text = INDENT.match(line.rstrip()).groups()
        node = read_node(text)
        if node and not indent and not branch and node[1] == target.get(node[0]):
            tops[node[0]] = tops.get(node[0], 0) + 1
    host = {}
    host_at = {}
    edge = {}
    seen = {}
    for line in tree.splitlines():
        indent, branch, text = INDENT.match(line.rstrip()).groups()
        if text.startswith("["):
            level = len(indent) // 4 + 1
            for deeper in [known for known in edge if known > level]:
                del edge[deeper]
            edge[level] = text
            continue
        node = read_node(text)
        if not node:
            continue
        key, found, macro = node
        level = len(indent) // 4 + (1 if branch else 0)
        for deeper in [known for known in edge if known > level]:
            del edge[deeper]
        if level == 0:
            is_host = found != target.get(key)
            if not is_host:
                seen[key] = seen.get(key, 0) + 1
                is_host = tops[key] > 1 and seen[key] == 1
        else:
            is_host = host_at.get(level - 1, False) or macro or edge.get(level) == "[build-dependencies]"
        host_at[level] = is_host
        if is_host:
            host.setdefault(key, set()).update(found)
    return host


def read_lock(text):
    """The (name, version, source) of each package that a `Cargo.lock` holds, as a set."""
    found = set()
    for block in text.split("[[package]]")[1:]:
        name = re.search(r'^name = "([^"]+)"$', block, re.M)
        version = re.search(r'^version = "([^"]+)"$', block, re.M)
        source = re.search(r'^source = "([^"]+)"$', block, re.M)
        if name and version:
            found.add((name.group(1), version.group(1), source_of(source.group(1) if source else None)))
    return found


def lock_packages(cwd=None):
    """The packages that `Cargo.lock` holds, read from the lock file in `cwd`."""
    with open(os.path.join(cwd or ".", "Cargo.lock"), encoding="utf-8") as file:
        return read_lock(file.read())


def label(key, held):
    """How a table names a package: its name; for a name that the lock holds in several versions its
    version too, as `name@version`; and for a name and version that it holds from several sources the
    source too, as `name@version (source)`."""
    name, version, source = key
    if sum(1 for other in held if other[:2] == (name, version)) > 1:
        return f"{name}@{version} ({source})"
    if any(other[0] == name and other[1] != version for other in held):
        return f"{name}@{version}"
    return name


def feature_differences(whole, job, held):
    """What the job's packages have less or more than the whole workspace's, as sorted tuples of
    (package label, `less` or `more`, feature)."""
    differences = set()
    for key, features in job.items():
        if key not in whole:
            continue
        for feature in whole[key] - features:
            differences.add((label(key, held), "less", feature))
        for feature in features - whole[key]:
            differences.add((label(key, held), "more", feature))
    return sorted(differences)


def resolve(arguments, cwd=None, cache=None):
    """The features Cargo resolves for the packages `arguments` select, in each view, as
    {view: {(name, version, source): {features}}}."""
    key = (cwd, tuple(arguments))
    if cache is not None and key in cache:
        return cache[key]
    base = ["tree", "--locked", "--target", TRIPLE, "-f", "{p} {f}"]
    target = unified_features(cargo(base + ["-e", TARGET_EDGES, "--prefix", "none"] + arguments, cwd))
    host = host_features(cargo(base + ["-e", ALL_EDGES] + arguments, cwd), target)
    found = {"target": target, "host": host}
    if cache is not None:
        cache[key] = found
    return found


def list_arguments(names):
    return [word for name in names for word in ("-p", name)]


def feature_faults(lists, allowed, cwd=None):
    """The differences between the features each job's list builds with and those of the whole
    workspace that `allowed` does not name, as (sentences, differences seen). A difference is keyed
    by package label, job, view, direction and feature."""
    cache = {}
    held = lock_packages(cwd)
    whole = resolve(["--workspace"], cwd, cache)
    faults = []
    seen = set()
    for job, names in lists.items():
        built = resolve(list_arguments(names), cwd, cache)
        for view in VIEWS:
            for package, direction, feature in feature_differences(whole[view], built[view], held):
                key = (package, job, view, direction, feature)
                seen.add(key)
                if key not in allowed:
                    faults.append(
                        f"{job} builds {package} with {feature} {direction} than the whole workspace's one step "
                        f"in the {view} copy, and FEATURE_DIFFERENCES has no entry for it"
                    )
    return faults, seen


def host_triple():
    """The platform that Cargo builds build scripts and procedural macros for here."""
    answer = subprocess.run(
        [os.environ.get("RUSTC", "rustc"), "-vV"], capture_output=True, text=True, check=False, timeout=CARGO_LIMIT
    )
    for line in answer.stdout.splitlines():
        if line.startswith("host: "):
            return line[len("host: "):].strip()
    raise SystemExit("rustc -vV names no host")


def features():
    with open(WORKFLOW, encoding="utf-8") as file:
        workflow = file.read()
    lists = job_lists(workflow)
    faults, seen = feature_faults(lists, FEATURE_DIFFERENCES)
    metadata = json.loads(cargo(["metadata", "--format-version", "1", "--locked", "--filter-platform", TRIPLE]))
    faults += seam_faults(lists, metadata)
    for fault in faults:
        print(f"check-linux-test-division: {fault}", file=sys.stderr)
    stale = sorted(set(FEATURE_DIFFERENCES) - seen)
    host = host_triple()
    if host != TRIPLE:
        # Build scripts and procedural macros are built for the machine's own platform, so the host
        # copies read here are not the runner's: an entry of the host view cannot be judged stale.
        print(f"the host copies here are built for {host}, not for {TRIPLE}: entries of the host view are not judged")
        stale = [entry for entry in stale if entry[2] != "host"]
    for entry in stale:
        print(f"note: FEATURE_DIFFERENCES names {entry}, which no longer differs; remove it")
    if not faults:
        print(
            f"every feature the jobs build with differently has an entry with its reason, "
            f"{len(FEATURE_DIFFERENCES)} in all"
        )
    return 1 if faults else 0


def required_targets(metadata, names):
    """The test targets of the workspace members `names` that have `required-features`, as
    (package, target, required features): the targets `cargo test` runs by default (`test` is true).
    A member is found among the workspace members only, so a package of another source that has its
    name does not stand for it."""
    found = []
    members = set(metadata["workspace_members"])
    by_name = {package["name"]: package for package in metadata["packages"] if package["id"] in members}
    for name in names:
        for target in by_name.get(name, {}).get("targets", []):
            if target.get("test") and target.get("required-features"):
                found.append((name, target["name"], list(target["required-features"])))
    return found


def normal(name):
    return name.replace("-", "_")


def missing_features(required, package, built, metadata):
    """The features in `required` that the build `built` ({view: {(name, version, source): {features}}})
    gives `package` less of. A plain name is a feature of the package itself. `dependency/feature`
    (also `dependency?/feature`) is a feature of the package that the package's own dependency
    `dependency` names, by the name in its manifest (a renamed dependency by its new name), in the
    version that edge resolves to, and in the copy that edge builds: the host copy when the edge is a
    build dependency only or the dependency is a procedural macro, the target copy otherwise."""
    identity = {
        entry["id"]: (entry["name"], entry["version"], source_of(entry.get("source"))) for entry in metadata["packages"]
    }
    macros = {
        entry["id"] for entry in metadata["packages"] if any("proc-macro" in target["kind"] for target in entry["targets"])
    }
    owner = next(member for member in metadata["workspace_members"] if identity[member][0] == package)
    edges = {}
    for node in metadata["resolve"]["nodes"]:
        if node["id"] == owner:
            for edge in node["deps"]:
                edges.setdefault(normal(edge["name"]), []).append(edge)
    missing = []
    for feature in required:
        dependency, slash, own = feature.partition("/")
        if not slash:
            if feature not in built["target"].get(identity[owner], set()):
                missing.append(feature)
            continue
        found = edges.get(normal(dependency.rstrip("?")), [])
        if not found:
            missing.append(feature)
            continue
        for edge in found:
            host = edge["pkg"] in macros or all(kind["kind"] == "build" for kind in edge["dep_kinds"])
            if own not in built["host" if host else "target"].get(identity[edge["pkg"]], set()):
                missing.append(feature)
                break
    return missing


def target_faults(lists, allowed, metadata, cwd=None):
    """The test targets that the job holding their package skips for want of a required feature,
    which `allowed` does not name, as (sentences, targets seen skipped). Cargo skips a target
    without a failure when any feature it requires is off in the job's build."""
    cache = {}
    faults = []
    seen = set()
    for job, names in lists.items():
        built = resolve(list_arguments(names), cwd, cache)
        for package, target, required in required_targets(metadata, names):
            missing = missing_features(required, package, built, metadata)
            if not missing:
                continue
            seen.add((job, package, target))
            if (job, package, target) not in allowed:
                faults.append(
                    f"{job}: the target {target} of {package} requires `{missing[0]}`, which the build of {package} "
                    f"in {job} lacks, so Cargo skips it, and TARGETS_NOT_BUILT has no entry for it"
                )
    return faults, seen


def targets():
    with open(WORKFLOW, encoding="utf-8") as file:
        workflow = file.read()
    metadata = json.loads(
        cargo(["metadata", "--format-version", "1", "--locked", "--filter-platform", TRIPLE])
    )
    faults, seen = target_faults(job_lists(workflow), TARGETS_NOT_BUILT, metadata)
    for fault in faults:
        print(f"check-linux-test-division: {fault}", file=sys.stderr)
    for entry in sorted(set(TARGETS_NOT_BUILT) - seen):
        print(f"note: TARGETS_NOT_BUILT names {entry}, which its job builds now; remove it")
    if not faults:
        print(
            f"every test target that needs a feature is built by the job that holds its package "
            f"or has an entry with its reason, {len(TARGETS_NOT_BUILT)} in all"
        )
    return 1 if faults else 0


# What a job's build has less of than the one step that ran the whole workspace, each feature
# keyed by package, job, view (`target`, the copy a case runs against, or `host`, the copy that build
# scripts and procedural macros run with), direction (`less`, which is all there is today) and
# feature, with the reason that it does not change what a case does. A package that Cargo holds in
# more than one version is named `name@version`, and one that it holds from more than one source in a
# version `name@version (source)`. Each row names a job or two, the view, who asks for
# the features (the member packages whose own dependency graph brings them in: adding any one of them
# to the job's list gives the job that copy of the feature, and none of them is in it, as `cargo tree`
# shows), the effect that the reason rests on, and the (package, features) pairs it holds for, listed
# one by one. A reason is the cause and the effect, and a `{job}` in an effect is the job it holds for.
# Every program of the three jobs lists the same cases as the same program of the one workspace step's
# build (`cargo test --no-run` for the workspace and for each list, then each program's `--list`, on
# Linux when the division was made), so no case is compiled out; the effects say what that list does
# not: a feature that only adds items cannot change a case of a package that does not name them, and
# the ones that can change behaviour without changing an item are named one by one, with the code that
# answers for them. A difference with no entry here fails `features`; an entry that no longer differs
# is noted.
ITEMS = (
    "a feature that adds items or optional code to a dependency: a package of {job} that used an item it gates would not compile, and no program of {job} lists a case less than the one workspace step's build did; an effect on behaviour that leaves the interface alone was not traced"
)
HOST_COPY = (
    "a feature that adds items or optional code to a dependency that only build scripts and procedural macros of {job} are built with (the host copy, which no case runs against): one that used an item it gates would not compile, and no program of {job} lists a case less than the one workspace step's build did; what the host copy computes with the feature (code that a script or macro generates) was not traced"
)
WINDOWS = (
    "turns on code, or a dependency, that exists only for Windows targets (`cfg(windows)`), so nothing of it is built for the Linux target"
)
TOWER_EVENTS = (
    "emits log or tracing events, which show only where a case installs a subscriber; not traced for such a case"
)
FLOAT_PARSING = (
    "changes how serde_json turns a decimal number into a float (an exact round trip), which only a case that compares a parsed float with a literal of more digits than a float holds can show; not traced for such a case"
)
TRANSFER_SEAMS = (
    "kr-transfer's test seams: every item of them is compiled in only with the feature, and the one place where the code differs when it is off (the removal's `authority.rs`) reports a step to a seam and does nothing else; the crate's own tests, in the `rust` list, run with the feature through the crate's dev-dependency on itself, and a package of {job} that used a seam would not compile"
)
TERM_ACCESSORS = (
    "accessors and constructors that kr-term's engine tests read it through, items only (no code of the crate differs when the feature is off); a package of {job} that used one would not compile; besides the crate's own tests, kr-worker's dev-dependency takes it"
)
PLUGIN_SDK_ORDER = (
    "one seam that sets the order in which the package check meets a directory's entries, taken by the crate's own tests through its dev-dependency on itself; the one item it gates is read only through that seam, so a package of {job} that used it would not compile"
)
PROTOCOL_LEVEL = (
    "a level of the tests' own, for the host crates' tests of what a retained level changes, taken by kr-controller's and kr-ipc's dev-dependencies; it gates three items and no code that differs when it is off, so a package of {job} that used it would not compile"
)
CHANGESET_HOOKS = (
    "kr-changeset's seams that a test arms to stop an apply, or a capture, at a point: each place that differs when the feature is off is the shipping path (the clock, the stop point), and without the feature no hook can be armed, so the cases of {job} run the shipping path; a package of {job} that armed a hook would not compile; the crate's own tests and kr-controller's dev-dependency take it"
)
CLI_SEAMS = (
    "the command line's test seams (the stand-in service manager and the start hook of `service_manager.rs`, with the refusals that keep a test run off the real service manager), compiled in only with the feature and taken by the crate's own tests through its dev-dependency on itself; in {job}, the one package that depends on kr-cli is kr-faults, which reads only `kr_cli::render` (`SEAM_PREMISES` holds both facts, and `features` checks them; what `render` itself does with the seams was not traced), and the `kr` program that its suites start is built by its program step with the whole workspace's features"
)
CLIENT_DEFAULT = (
    "kr-client's `default` is `terminal` and nothing else, `terminal` is on in {job} (no difference is listed for it), and no code names `default`, so the build is the same"
)
PASTE_SEAMS = (
    "kr-worker's paste seams: a scripted control-daemon endpoint (the `scripted_paste` module of `daemon_link.rs`) and a method that records one blocked hook, with its helper (`record_wait_during_paste_for_test` in `service/paste.rs`), all compiled in only with the feature or in the crate's own unit-test build, and taken by the crate's own tests through its dev-dependency on itself; no other code of the crate differs when it is off, the cases that call them are those tests, which are `tests-3`'s and run with the feature, and a package of {job} that called one would not compile"
)

FEATURE_ROWS = [
    ("tests-3", "target", ('kr-changeset', 'kr-controller'), CHANGESET_HOOKS, (("kr-changeset", "fault-injection"),)),
    ("tests-2 tests-3", "target", ('kr-client',), CLIENT_DEFAULT, (("kr-client", "default"),)),
    ("rust", "target", ('kr-cli',), CLI_SEAMS, (("kr-cli", "testing"),)),
    ("tests-2 tests-3", "target", ('kr-codex-stand-in',), FLOAT_PARSING, (("serde_json", "float_roundtrip"),)),
    ("rust", "target", ('kr-cli',), ITEMS, (("rmcp", "client transport-child-process"),)),
    ("rust tests-2", "target", ('kr-cli',), ITEMS, (("proc-macro2", "span-locations"),)),
    ("tests-2", "target", ('kr-cli', 'kr-e2e-agents', 'kr-faults', 'kr-hook'), ITEMS, (("chrono", "serde"), ("schemars@1.2.2", "chrono04"),)),
    ("tests-2", "target", ('kr-cli', 'kr-e2e-agents', 'kr-faults', 'kr-hook', 'kr-plugin-host', 'kr-plugin-runtime', 'kr-plugin-sdk'), ITEMS, (("indexmap@2.14.2", "serde"),)),
    ("tests-2", "target", ('kr-cli', 'kr-faults', 'kr-term-probe'), ITEMS, (("rustix", "stdio"),)),
    ("tests-2", "target", ('kr-cli', 'kr-shell-integration'), ITEMS, (("rustix", "thread"),)),
    ("tests-2 tests-3", "target", ('companion-platform', 'companion-tauri'), ITEMS, (("bitflags@2.13.2", "serde serde_core"), ("futures-executor", "default"), ("icu_properties", "default"),)),
    ("tests-2 tests-3", "target", ('companion-platform', 'companion-tauri', 'kr-client', 'kr-transport'), ITEMS, (("serde_json", "raw_value"),)),
    ("tests-2 tests-3", "target", ('companion-platform', 'companion-tauri', 'kr-codex-stand-in'), ITEMS, (("regex-syntax", "default"),)),
    ("tests-2 tests-3", "target", ('companion-platform', 'companion-tauri', 'kr-plugin-host', 'kr-plugin-runtime'), ITEMS, (("smallvec", "union"),)),
    ("tests-2 tests-3", "target", ('companion-tauri',), ITEMS, (("linux-raw-sys", "system"), ("rgb", "argb as-bytes bytemuck default grb"), ("rustix", "system"),)),
    ("tests-2 tests-3", "target", ('kr-client', 'kr-transport'), ITEMS, (("form_urlencoded", "default"), ("hyper-util", "server service"), ("iroh", "test-utils"), ("serde_core", "default"), ("tower", "make"),)),
    ("tests-2 tests-3", "target", ('kr-describe-model', 'kr-plugin-host', 'kr-plugin-runtime'), ITEMS, (("simdutf8", "public_imp"),)),
    ("tests-2 tests-3", "target", ('kr-e2e-agents', 'kr-e2e-m1b'), ITEMS, (("rusqlite", "serialize"),)),
    ("tests-2 tests-3", "target", ('kr-plugin-host', 'kr-plugin-runtime'), ITEMS, (("hashbrown@0.17.1", "serde"), ("smallvec", "serde"),)),
    ("tests-2 tests-3", "target", ('kr-transfer',), ITEMS, (("rustix", "mount"),)),
    ("tests-3", "target", ('companion-platform', 'companion-tauri', 'kr-client', 'kr-controller', 'kr-transport'), ITEMS, (("time", "formatting macros parsing"),)),
    ("tests-3", "target", ('kr-client', 'kr-codex-stand-in', 'kr-controller', 'kr-transport'), ITEMS, (("num-bigint", "default"),)),
    ("tests-3", "target", ('kr-client', 'kr-controller', 'kr-describe-model', 'kr-transport'), ITEMS, (("tracing-core", "default"),)),
    ("tests-3", "target", ('kr-client', 'kr-controller', 'kr-transport'), ITEMS, (("chrono", "clock iana-time-zone"), ("iroh-metrics", "service"), ("iroh-relay", "server test-utils"), ("nom@7.1.3", "default"), ("noq", "platform-verifier"), ("noq-proto", "platform-verifier"), ("reqwest", "json"), ("ring", "std"), ("simdutf8", "default"),)),
    ("rust tests-2", "target", ('kr-worker',), PASTE_SEAMS, (("kr-worker", "paste-stand-in"),)),
    ("tests-2 tests-3", "target", ('kr-plugin-sdk',), PLUGIN_SDK_ORDER, (("kr-plugin-sdk", "testing"),)),
    ("tests-3", "target", ('kr-controller', 'kr-ipc'), PROTOCOL_LEVEL, (("kr-protocol", "testing"),)),
    ("tests-2", "target", ('kr-term', 'kr-worker'), TERM_ACCESSORS, (("kr-term", "testing"),)),
    ("tests-2 tests-3", "target", ('kr-client', 'kr-transport'), TOWER_EVENTS, (("tower", "log tracing"),)),
    ("tests-2 tests-3", "target", ('kr-transfer',), TRANSFER_SEAMS, (("kr-transfer", "testing"),)),
    ("tests-3", "target", ('companion-tauri',), WINDOWS, (("open", "shellexecute-on-windows"),)),
    ("tests-3", "target", ('kr-client', 'kr-controller', 'kr-transport'), WINDOWS, (("chrono", "winapi windows-link"),)),
    ("tests-2 tests-3", "host", ('companion-platform', 'companion-tauri'), HOST_COPY, (("base64@0.23.1", "default simd-unsafe"), ("flate2", "default miniz_oxide runtime_detection rust_backend"), ("foldhash@0.2.0", "default std"), ("http", "default"), ("proc-macro2", "span-locations"), ("semver", "serde"), ("serde_core", "default"), ("simd-adler32", "const-generics default"), ("toml_datetime@1.1.1+spec-1.1.0", "serde"), ("zlib-rs", "std"),)),
    ("tests-2 tests-3", "host", ('companion-platform', 'companion-tauri', 'kr-plugin-host', 'kr-plugin-runtime'), HOST_COPY, (("serde", "alloc"), ("serde_core", "alloc"),)),
    ("tests-2 tests-3", "host", ('companion-tauri',), HOST_COPY, (("linux-raw-sys", "prctl"), ("rustix", "default process"),)),
    ("tests-2 tests-3", "host", ('kr-describe-model', 'kr-plugin-host', 'kr-plugin-runtime'), HOST_COPY, (("syn@3.0.5", "visit"),)),
    ("tests-2 tests-3", "host", ('kr-plugin-host', 'kr-plugin-runtime'), HOST_COPY, (("hashbrown@0.17.1", "default-hasher"), ("indexmap@2.14.2", "serde"),)),
    ("tests-3", "host", ('companion-platform', 'companion-tauri'), HOST_COPY, (("serde_json", "alloc unbounded_depth"),)),
    ("tests-3", "host", ('kr-client', 'kr-controller', 'kr-transport'), HOST_COPY, (("displaydoc", "default std"),)),
]


# What a reason above rests on beyond `cargo tree`, held here so that a change of it fails `features`
# instead of leaving the reason false: (job, dependency, the one package that the job builds that
# depends on it, the one module of the dependency that package uses). A package that the job builds
# is a member of its list or anything they depend on, and a use is read in the package's own sources
# under the name its manifest gives the dependency. The command line's test seams
# (`CLI_SEAMS`) reach a case of the `rust` job only through a package that depends on the command
# line, and the one that does reads only its `render` module.
SEAM_PREMISES = (("rust", "kr-cli", "kr-faults", "render"),)


def foreign_uses(text, crate):
    """The modules of `crate` (its name with underscores) that `text` names, as a set. The crate named
    alone counts as the module ``, and so does a use that goes no further than the crate (a group
    `crate::{a, b}`, an alias, `extern crate`): such a use is refused unless it names the module. A
    path that begins with `::` is the crate's, one that has `name::` before it is a module of another
    crate, and the `::` may have spaces around it."""
    found = set()
    for matched in re.finditer(rf"(?<!\w)(?<!\w::){re.escape(crate)}(?!\w)(?:\s*::\s*(\w+))?", text):
        found.add(matched.group(1) or "")
    return found


def built_edges(metadata, names):
    """The dependency edges that a job builds with the list `names`, as {package id: [edge]}: the
    members it names with every edge (development dependencies too), and each package they reach with
    its normal and build edges."""
    packages = {entry["id"]: entry for entry in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    members = {member for member in metadata["workspace_members"] if packages[member]["name"] in names}
    built = {}
    todo = list(members)
    while todo:
        node = todo.pop()
        if node in built:
            continue
        built[node] = [
            edge
            for edge in nodes[node]["deps"]
            if node in members or {kind["kind"] for kind in edge["dep_kinds"]} & {None, "normal", "build"}
        ]
        todo.extend(edge["pkg"] for edge in built[node])
    return built


def seam_faults(lists, metadata, premises=SEAM_PREMISES):
    """The premises that do not hold, as sentences: more or other packages that the job builds depend
    on the dependency than the one named, or the one named uses a module of it beyond the one named,
    under any name that its manifest gives the dependency."""
    faults = []
    packages = {entry["id"]: entry for entry in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    for job, dependency, reader, module in premises:
        ids = {member for member in metadata["workspace_members"] if packages[member]["name"] == dependency}
        dependents = sorted(
            packages[built]["name"]
            for built, edges in built_edges(metadata, lists[job]).items()
            if built not in ids and any(edge["pkg"] in ids for edge in edges)
        )
        if dependents != [reader]:
            who = ", ".join(dependents) + (" depend" if len(dependents) > 1 else " depends") if dependents else "no package depends"
            faults.append(f"{job}: {who} on {dependency}, and SEAM_PREMISES holds that only {reader} does")
        for member in metadata["workspace_members"]:
            if packages[member]["name"] != reader:
                continue
            names = {normal(edge["name"]) for edge in nodes[member]["deps"] if edge["pkg"] in ids}
            for folder, _, files in os.walk(os.path.dirname(packages[member]["manifest_path"])):
                for name in sorted(files):
                    if name.endswith(".rs"):
                        with open(os.path.join(folder, name), encoding="utf-8") as file:
                            text = file.read()
                        for crate in sorted(names or {normal(dependency)}):
                            for other in sorted(foreign_uses(text, crate) - {module}):
                                faults.append(
                                    f"{job}: {reader} uses {dependency}{'::' + other if other else ''} in "
                                    f"{os.path.join(folder, name)}, and SEAM_PREMISES holds that it reads only `{module}`"
                                )
    return faults


JOB_NAMES = {RUST_JOB: "the rust job", "tests-2": "the tests-2 leg", "tests-3": "the tests-3 leg"}


def cause_text(who, job):
    """The sentence that names who asks for a row's features."""
    if isinstance(who, str):
        return f"asked for in the whole workspace: {who}"
    if len(who) == 1:
        return (
            f"asked for in the whole workspace through the dependency graph of {who[0]} "
            f"(adding it to the list of {JOB_NAMES[job]} brings it in)"
        )
    return (
        f"asked for in the whole workspace through the dependency graph of {', '.join(who)} "
        f"(adding any one of them to the list of {JOB_NAMES[job]} brings it in)"
    )


FEATURE_DIFFERENCES = {
    (package, job, view, "less", feature): f"{cause_text(who, job)}; {effect.replace('{job}', JOB_NAMES[job])}"
    for jobs, view, who, effect, pairs in FEATURE_ROWS
    for job in jobs.split()
    for package, names in pairs
    for feature in names.split()
}

# The test targets that a job's list holds and that Cargo skips there for want of a required
# feature, keyed by job, package and target, with where each runs instead. A target whose required
# feature the job's build lacks is skipped without a failure, so a program moved into a list whose
# build lacks the feature it needs would stop running with every list and every test still green.
# The three here are skipped by every `cargo test` of the workspace, `--workspace` included.
TARGETS_NOT_BUILT = {
    ("tests-3", "kr-cli", "upgrade"): "needs `upgrade-suite`, which no `cargo test` of the workspace turns on, `--workspace` included; the `contract-tests` job runs it with the feature (`bash scripts/contract-cases.sh upgrade`)",
    ("tests-3", "kr-cli", "upgrade_windows"): "needs `upgrade-suite`, which no `cargo test` of the workspace turns on, `--workspace` included; the `contract-tests-windows` job runs it with the feature (`bash scripts/contract-cases.sh windows`)",
    ("rust", "kr-boundary-windows", "kr-launch-stand-in"): "the program that the Windows launch cases start inside a disposable Windows guest, whose builds set `testing`; those cases are `cfg(all(windows, feature = \"testing\"))`, so no Linux build has them, and no `cargo test` of this workflow turns the feature on, `--workspace` included",
}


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


def _package(name):
    return f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n'


# A workspace of path packages that the self-test gives to Cargo itself, so that `features` and
# `targets` are put through the real `cargo metadata` and `cargo tree`. `alpha`'s one test target needs
# its `testing` feature, which `beta`'s development dependency turns on, so a list that has `alpha`
# without `beta` skips it; `eta`'s needs the same feature of its dependency; `zeta`'s needs a feature
# that nothing turns on, its example (not a test target) needs the same, and its program (a test
# target with a harness, as a program is) too; `gamma`'s `wide` feature is turned on by `epsilon`'s
# development dependency, and `delta` depends on `gamma` without it. `iota` turns `testing` on for
# `alpha` in a build dependency, which only the host copy of `alpha` has, and `kappa` builds `alpha`
# for the host with none. `dup` stands in two versions outside the workspace, each with a feature `x`:
# `nu` and `sigma` take the first without it, `xi` takes it with it, `pi` takes the second with it,
# `omicron` takes both under other names, and `tau` and `taux` build the first for the host, `taux`
# with the feature; `sigma`, `omicron` and `tau` each have a test target that needs `x` of their own
# dependency. `psi` is a procedural macro that depends on the first `dup`, taken by `chi` without its
# feature `y` and by `chi2` with it; each has a test target that needs `psi/y`.
RESOLUTION_FIXTURE = {
    "Cargo.toml": '[workspace]\nmembers = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "iota", "kappa", "nu", "xi", "pi", "omicron", "sigma", "tau", "taux", "psi", "chi", "chi2", "rho", "zbuild", "aaa", "hw", "theta", "lambda", "mu", "mur", "phi", "upsilon"]\n'
    'exclude = ["dup1", "dup2"]\nresolver = "3"\n',
    "alpha/Cargo.toml": '[package]\nname = "alpha"\nversion = "0.1.0"\nedition = "2021"\n[features]\ntesting = []\n'
    '[[test]]\nname = "seam"\npath = "tests/seam.rs"\nrequired-features = ["testing"]\n',
    "beta/Cargo.toml": '[package]\nname = "beta"\nversion = "0.1.0"\nedition = "2021"\n'
    '[dev-dependencies]\nalpha = { path = "../alpha", features = ["testing"] }\n',
    "gamma/Cargo.toml": '[package]\nname = "gamma"\nversion = "0.1.0"\nedition = "2021"\n[features]\nwide = []\n',
    "delta/Cargo.toml": '[package]\nname = "delta"\nversion = "0.1.0"\nedition = "2021"\n'
    '[dependencies]\ngamma = { path = "../gamma" }\n',
    "epsilon/Cargo.toml": '[package]\nname = "epsilon"\nversion = "0.1.0"\nedition = "2021"\n'
    '[dev-dependencies]\ngamma = { path = "../gamma", features = ["wide"] }\n',
    "zeta/Cargo.toml": '[package]\nname = "zeta"\nversion = "0.1.0"\nedition = "2021"\n[features]\nopt = []\n'
    '[[test]]\nname = "never"\npath = "tests/never.rs"\nrequired-features = ["opt"]\n'
    '[[example]]\nname = "demo"\npath = "examples/demo.rs"\nrequired-features = ["opt"]\n'
    '[[bin]]\nname = "tool"\npath = "src/tool.rs"\nrequired-features = ["opt"]\n',
    "iota/Cargo.toml": '[package]\nname = "iota"\nversion = "0.1.0"\nedition = "2021"\n'
    '[build-dependencies]\nalpha = { path = "../alpha", features = ["testing"] }\n',
    "eta/Cargo.toml": '[package]\nname = "eta"\nversion = "0.1.0"\nedition = "2021"\n'
    '[dependencies]\nalpha = { path = "../alpha" }\n'
    '[[test]]\nname = "viadep"\npath = "tests/viadep.rs"\nrequired-features = ["alpha/testing"]\n',
    # `kappa` builds `alpha` for the host with none of its features, `iota` with `testing`.
    "kappa/Cargo.toml": _package("kappa") + '[build-dependencies]\nalpha = { path = "../alpha" }\n',
    # Two versions of `dup`, each with a feature `x`, outside the workspace: `nu` and `sigma` take
    # the first without it, `xi` with it, `pi` takes the second with it, `omicron` takes both
    # under other names, and `tau` and `taux` build the first for the host.
    "dup1/Cargo.toml": '[package]\nname = "dup"\nversion = "1.0.0"\nedition = "2021"\n[features]\nx = []\n',
    "dup2/Cargo.toml": '[package]\nname = "dup"\nversion = "2.0.0"\nedition = "2021"\n[features]\nx = []\n',
    "nu/Cargo.toml": _package("nu") + '[dependencies]\ndup = { path = "../dup1" }\n',
    "xi/Cargo.toml": _package("xi") + '[dependencies]\ndup = { path = "../dup1", features = ["x"] }\n',
    "pi/Cargo.toml": _package("pi") + '[dependencies]\ndup = { path = "../dup2", features = ["x"] }\n',
    "omicron/Cargo.toml": _package("omicron")
    + '[dependencies]\nold = { path = "../dup1", package = "dup" }\nnew = { path = "../dup2", package = "dup" }\n'
    '[[test]]\nname = "viaold"\npath = "tests/viaold.rs"\nrequired-features = ["old/x"]\n'
    '[[test]]\nname = "vianew"\npath = "tests/vianew.rs"\nrequired-features = ["new/x"]\n',
    "sigma/Cargo.toml": _package("sigma")
    + '[dependencies]\ndup = { path = "../dup1" }\n'
    '[[test]]\nname = "vialone"\npath = "tests/vialone.rs"\nrequired-features = ["dup/x"]\n',
    "tau/Cargo.toml": _package("tau")
    + '[build-dependencies]\ndup = { path = "../dup1" }\n'
    '[[test]]\nname = "viabuild"\npath = "tests/viabuild.rs"\nrequired-features = ["dup/x"]\n',
    "taux/Cargo.toml": _package("taux") + '[build-dependencies]\ndup = { path = "../dup1", features = ["x"] }\n',
    # A procedural macro with a feature `y` and a dependency on the first `dup`: `chi` takes it
    # without the feature, `chi2` with it.
    "psi/Cargo.toml": _package("psi") + '[lib]\nproc-macro = true\n[features]\ny = []\n'
    '[dependencies]\ndup = { path = "../dup1" }\n',
    "chi/Cargo.toml": _package("chi")
    + '[dependencies]\npsi = { path = "../psi" }\n'
    '[[test]]\nname = "viamacro"\npath = "tests/viamacro.rs"\nrequired-features = ["psi/y"]\n',
    "chi2/Cargo.toml": _package("chi2")
    + '[dependencies]\npsi = { path = "../psi", features = ["y"] }\n'
    '[[test]]\nname = "viamacro"\npath = "tests/viamacro.rs"\nrequired-features = ["psi/y"]\n',
    # `rho` depends on `gamma` and is built for the host by `zbuild` and by `aaa` (a build
    # dependency, which sorts after `rho` and before it), so it has two copies with no features each:
    # `hw` builds `gamma` for the host with `wide`, which `rho`'s host copy lacks.
    "rho/Cargo.toml": _package("rho") + '[dependencies]\ngamma = { path = "../gamma" }\n',
    "zbuild/Cargo.toml": _package("zbuild") + '[build-dependencies]\nrho = { path = "../rho" }\n',
    "aaa/Cargo.toml": _package("aaa") + '[build-dependencies]\nrho = { path = "../rho" }\n',
    "hw/Cargo.toml": _package("hw") + '[build-dependencies]\ngamma = { path = "../gamma", features = ["wide"] }\n',
    # `theta` depends on `eta`, which depends on `alpha`: a list with `theta` builds `eta` too.
    # `lambda` depends on `alpha` under the name `aleph`.
    "theta/Cargo.toml": _package("theta") + '[dependencies]\neta = { path = "../eta" }\n',
    "lambda/Cargo.toml": _package("lambda") + '[dependencies]\naleph = { path = "../alpha", package = "alpha" }\n',
    # `mu` has a development dependency on itself, as the command line crate does to turn on its own
    # `testing` feature, and `mur` depends on it.
    "mu/Cargo.toml": _package("mu") + '[features]\nf = []\n[dev-dependencies]\nmu = { path = ".", features = ["f"] }\n',
    "mur/Cargo.toml": _package("mur") + '[dependencies]\nmu = { path = "../mu" }\n',
    # `phi` depends on `upsilon`, which has a build dependency on `alpha`: a list with `phi` builds
    # `upsilon`, and so builds `alpha` for the host through it.
    "phi/Cargo.toml": _package("phi") + '[dependencies]\nupsilon = { path = "../upsilon" }\n',
    "upsilon/Cargo.toml": _package("upsilon") + '[build-dependencies]\nalpha = { path = "../alpha" }\n',
    "dup1/src/lib.rs": "",
    "dup2/src/lib.rs": "",
}
for _member in ("alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "iota", "kappa", "nu", "xi", "pi", "omicron", "sigma", "tau", "taux", "psi", "chi", "chi2", "rho", "zbuild", "aaa", "hw", "theta", "lambda", "mu", "mur", "phi", "upsilon"):
    RESOLUTION_FIXTURE[f"{_member}/src/lib.rs"] = ""
for _path in (
    "alpha/tests/seam.rs", "zeta/tests/never.rs", "zeta/examples/demo.rs", "eta/tests/viadep.rs",
    "omicron/tests/viaold.rs", "omicron/tests/vianew.rs", "sigma/tests/vialone.rs", "tau/tests/viabuild.rs",
    "chi/tests/viamacro.rs", "chi2/tests/viamacro.rs",
):
    RESOLUTION_FIXTURE[_path] = ""
RESOLUTION_FIXTURE["zeta/src/tool.rs"] = "fn main() {}\n"
# `beta` names a module of `alpha`, which the seam premises read.
RESOLUTION_FIXTURE["beta/src/lib.rs"] = "use alpha::seam::Item;\n"
# `lambda` names the module `seam` and another one under its own name for `alpha`.
RESOLUTION_FIXTURE["lambda/src/lib.rs"] = "use aleph::seam::Item;\npub fn run() {\n    aleph::other::run();\n}\n"


def write_resolution_fixture(root):
    """Writes RESOLUTION_FIXTURE under `root`, with the repository's pinned toolchain beside it so
    that Cargo there is the Cargo the checks run with, and gives it a lock file. Nothing is built
    and nothing is fetched."""
    for path, text in RESOLUTION_FIXTURE.items():
        full = os.path.join(root, path)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        with open(full, "w", encoding="utf-8") as file:
            file.write(text)
    if os.path.exists("rust-toolchain.toml"):
        with open("rust-toolchain.toml", encoding="utf-8") as source:
            with open(os.path.join(root, "rust-toolchain.toml"), "w", encoding="utf-8") as file:
                file.write(source.read())
    cargo(["generate-lockfile", "--offline"], root)


def resolution_self_test():
    """The two checks through Cargo, on RESOLUTION_FIXTURE: each fault must be refused and named,
    and the division that holds must pass. Returns whether every case did."""
    holds = {RUST_JOB: ["alpha", "beta", "eta"], "tests-2": ["gamma", "delta", "epsilon"], "tests-3": ["zeta"]}
    skipped = {
        ("tests-3", "zeta", "never"): "its feature is on nowhere",
        ("tests-3", "zeta", "tool"): "a program with a test harness, its feature on nowhere",
    }
    unified = {RUST_JOB: ["alpha", "beta", "eta", "epsilon"], "tests-2": ["gamma", "delta"], "tests-3": ["zeta"]}
    moved = {RUST_JOB: ["beta", "eta"], "tests-2": ["gamma", "delta", "epsilon"], "tests-3": ["zeta", "alpha"]}
    apart = {RUST_JOB: ["alpha", "beta"], "tests-2": ["gamma", "delta", "epsilon"], "tests-3": ["zeta", "eta"]}
    host_only = {RUST_JOB: ["alpha", "iota"], "tests-2": ["gamma", "delta", "epsilon", "beta", "eta"], "tests-3": ["zeta"]}
    # `alpha` has `testing` in the whole workspace's target copy (`beta`) and host copy (`iota`); this
    # list gives the target copy `testing` and the host copy none (`kappa`).
    host_less = {RUST_JOB: ["alpha", "beta", "eta", "kappa"], "tests-2": holds["tests-2"], "tests-3": holds["tests-3"]}
    rest = {"tests-2": holds["tests-2"], "tests-3": holds["tests-3"]}
    # `dup` 1.0.0 has `x` in the whole workspace (`xi`) and not here; `dup` 2.0.0 has it in both.
    one_version = {RUST_JOB: ["nu"]} | rest
    host_alone = {RUST_JOB: ["kappa"]} | rest
    macro = {RUST_JOB: ["chi"]} | rest
    macro_on = {RUST_JOB: ["chi2"]} | rest
    own_edge = {RUST_JOB: ["sigma", "pi"]} | rest
    own_edge_on = {RUST_JOB: ["sigma", "xi"]} | rest
    renamed = {RUST_JOB: ["omicron", "xi"]} | rest
    built = {RUST_JOB: ["tau", "xi"]} | rest
    built_on = {RUST_JOB: ["tau", "taux"]} | rest
    # `rho` has a host copy and a target copy that each have no features, and `gamma` below the host
    # copy has none of `wide` while `epsilon` gives it to the target copy; the whole workspace has `wide`
    # in the host copy through `hw`.
    after = {RUST_JOB: ["rho", "epsilon", "zbuild"]} | rest
    before = {RUST_JOB: ["rho", "epsilon", "aaa"]} | rest
    with_hw = {RUST_JOB: ["rho", "epsilon", "zbuild", "hw"]} | rest
    cases = [
        ("features: the division that holds", "features", holds, {}, []),
        (
            "features: a feature that only the whole workspace unifies",
            "features",
            unified,
            {},
            ["tests-2 builds gamma with wide less than the whole workspace's one step"],
        ),
        (
            "features: the same, named for its job",
            "features",
            unified,
            {("gamma", "tests-2", "target", "less", "wide"): "named"},
            [],
        ),
        (
            "features: the same, named for another job",
            "features",
            unified,
            {("gamma", RUST_JOB, "target", "less", "wide"): "named"},
            ["tests-2 builds gamma with wide less"],
        ),
        (
            "features: a feature that the job's host copy lacks and its target copy has",
            "features",
            host_less,
            {},
            ["rust builds alpha with testing less than the whole workspace's one step in the host copy"],
        ),
        (
            "features: the same, named for the target copy",
            "features",
            host_less,
            {("alpha", RUST_JOB, "target", "less", "testing"): "named"},
            ["rust builds alpha with testing less than the whole workspace's one step in the host copy"],
        ),
        (
            "features: the same, named for the host copy",
            "features",
            host_less,
            {("alpha", RUST_JOB, "host", "less", "testing"): "named"},
            [],
        ),
        (
            "features: a difference of the target copy, named for the host copy",
            "features",
            unified,
            {("gamma", "tests-2", "host", "less", "wide"): "named"},
            ["tests-2 builds gamma with wide less than the whole workspace's one step in the target copy"],
        ),
        (
            "features: a host copy that no package of the list names, built for a build dependency",
            "features",
            host_alone,
            {},
            ["rust builds alpha with testing less than the whole workspace's one step in the host copy"],
        ),
        (
            "features: a procedural macro and what it uses, built with less",
            "features",
            macro,
            {},
            [
                "rust builds psi with y less than the whole workspace's one step in the host copy",
                "rust builds dup@1.0.0 with x less than the whole workspace's one step in the host copy",
            ],
        ),
        (
            "features: a package of two versions, one of them short of a feature",
            "features",
            one_version,
            {},
            ["rust builds dup@1.0.0 with x less than the whole workspace's one step in the target copy"],
        ),
        (
            "features: the same, named for its version",
            "features",
            one_version,
            {("dup@1.0.0", RUST_JOB, "target", "less", "x"): "named"},
            [],
        ),
        (
            "features: the same, named without a version",
            "features",
            one_version,
            {("dup", RUST_JOB, "target", "less", "x"): "named"},
            ["rust builds dup@1.0.0 with x less"],
        ),
        (
            "features: the same, named for the other version",
            "features",
            one_version,
            {("dup@2.0.0", RUST_JOB, "target", "less", "x"): "named"},
            ["rust builds dup@1.0.0 with x less"],
        ),
        (
            "features: a selected package with two copies of the same features, built for the host after it",
            "features",
            after,
            {},
            ["rust builds gamma with wide less than the whole workspace's one step in the host copy"],
        ),
        (
            "features: the same, built for the host by a package that sorts before it",
            "features",
            before,
            {},
            ["rust builds gamma with wide less than the whole workspace's one step in the host copy"],
        ),
        ("features: the same, with the package that gives the host copy the feature", "features", with_hw, {}, []),
        (
            "targets: the division that holds, a skipped target with its entry, and an example that needs a feature",
            "targets",
            holds,
            skipped,
            [],
        ),
        (
            "targets: a required feature that the job lacks, and no entry",
            "targets",
            holds,
            {},
            ["tests-3: the target never of zeta requires `opt`", "tests-3: the target tool of zeta requires `opt`"],
        ),
        (
            "targets: a target moved to a job whose build lacks its feature",
            "targets",
            moved,
            skipped,
            ["tests-3: the target seam of alpha requires `testing`"],
        ),
        (
            "targets: the same, with an entry for the job it left",
            "targets",
            moved,
            skipped | {(RUST_JOB, "alpha", "seam"): "the job it was in"},
            ["tests-3: the target seam of alpha requires `testing`"],
        ),
        (
            "targets: the same, with an entry for the job it moved to",
            "targets",
            moved,
            skipped | {("tests-3", "alpha", "seam"): "named"},
            [],
        ),
        (
            "targets: a feature that only the host copy of the package has",
            "targets",
            host_only,
            skipped,
            ["rust: the target seam of alpha requires `testing`"],
        ),
        (
            "targets: a feature of a dependency that the job lacks",
            "targets",
            apart,
            skipped,
            ["tests-3: the target viadep of eta requires `alpha/testing`"],
        ),
        (
            "targets: a feature that only another version of the dependency has",
            "targets",
            own_edge,
            skipped,
            ["rust: the target vialone of sigma requires `dup/x`"],
        ),
        ("targets: the version that the target's own dependency reads has it", "targets", own_edge_on, skipped, []),
        (
            "targets: a renamed dependency, one version with its feature and one without",
            "targets",
            renamed,
            skipped,
            ["rust: the target vianew of omicron requires `new/x`"],
            ["viaold"],
        ),
        (
            "targets: a build dependency whose host copy lacks the feature that the target copy has",
            "targets",
            built,
            skipped,
            ["rust: the target viabuild of tau requires `dup/x`"],
        ),
        ("targets: a build dependency whose host copy has the feature", "targets", built_on, skipped, []),
        (
            "targets: a procedural macro whose host copy lacks the feature",
            "targets",
            macro,
            skipped,
            ["rust: the target viamacro of chi requires `psi/y`"],
        ),
        ("targets: a procedural macro whose host copy has the feature", "targets", macro_on, skipped, []),
    ]
    failed = False
    with tempfile.TemporaryDirectory(prefix="check-linux-test-division-") as root:
        write_resolution_fixture(root)
        metadata = json.loads(
            cargo(["metadata", "--format-version", "1", "--locked", "--filter-platform", TRIPLE], root)
        )
        def judge(what, command, lists, allowed, wanted, *unwanted):
            if command == "features":
                found, _ = feature_faults(lists, allowed, root)
            else:
                found, _ = target_faults(lists, allowed, metadata, root)
            ok = all(any(want in fault for fault in found) for want in wanted) and bool(found) == bool(wanted)
            ok = ok and not any(word in fault for word in (unwanted[0] if unwanted else []) for fault in found)
            if not ok:
                print(f"self-test: {what}: faults found {found}")
            print(f"self-test: {what}: {'ok' if ok else 'WRONG'}")
            return ok

        for case in cases:
            failed = not judge(*case) or failed
        # The workflow asks Cargo for colour (`CARGO_TERM_COLOR: always`), and a listing that Cargo
        # colours has escape codes in its section lines and its branches, which the host view reads
        # by: the two checks must read the same with colour on.
        asked = os.environ.get("CARGO_TERM_COLOR")
        os.environ["CARGO_TERM_COLOR"] = "always"
        try:
            for what, command, lists, allowed, wanted in (
                (
                    "features: a host copy that the list builds with less, with colour asked for",
                    "features",
                    host_alone,
                    {},
                    ["rust builds alpha with testing less than the whole workspace's one step in the host copy"],
                ),
                (
                    "targets: a build dependency whose host copy has the feature, with colour asked for",
                    "targets",
                    built_on,
                    skipped,
                    [],
                ),
            ):
                failed = not judge(what, command, lists, allowed, wanted) or failed
        finally:
            if asked is None:
                del os.environ["CARGO_TERM_COLOR"]
            else:
                os.environ["CARGO_TERM_COLOR"] = asked
    tree = (
        "kr-cli v0.1.0 (/w/crates/kr-cli) testing,default\n"
        "wezterm-dynamic-derive v0.1.1 (proc-macro) (https://example.org/wezterm?rev=ab#cd)\n"
        "serde v1.0.0 derive,std\n"
        "├── serde v1.0.0 derive,std (*)\n"
        "syn v2.0.0 (proc-macro) full,visit\n"
    )
    read = unified_features(tree)
    reads = [
        ("a package with a source and no features has none", read.get(("wezterm-dynamic-derive", "0.1.1", "https://example.org/wezterm?rev=ab")) == set()),
        ("a package's features are read", read.get(("kr-cli", "0.1.0", "path")) == {"testing", "default"}),
        ("a repeated package is read once, with its features", read.get(("serde", "1.0.0", "crates.io")) == {"derive", "std"}),
        ("a procedural macro's features are read", read.get(("syn", "2.0.0", "crates.io")) == {"full", "visit"}),
        ("a repeated package with no features is read", read_node("rho v0.1.0 (/w/rho)  (*)") is not None),
    ]
    for what, ok in reads:
        if not ok:
            failed = True
        print(f"self-test: features: {what}: {'ok' if ok else 'WRONG'}")
    seams = seam_self_test()
    sources = source_self_test()
    return not failed and seams and sources


def source_self_test():
    """How a package's source is read, on listings, metadata and a lock that are written out here: a
    name and version that two sources hold are two packages, in the listings, in a required
    `dependency/feature`, in a table's label and in the lock. A member's test targets are read from the
    member, not from a package of its name from another source. Returns whether every case did."""
    crates = ("dup", "1.0.0", "crates.io")
    git = ("dup", "1.0.0", "https://example.org/dup?rev=ab")
    flat = (
        "app v0.1.0 (/w/app)\n"
        "dup v1.0.0 x\n"
        "dup v1.0.0 (https://example.org/dup?rev=ab#cdef0123)\n"
    )
    indented = (
        "app v0.1.0 (/w/app) \n"
        "[build-dependencies]\n"
        "├── dup v1.0.0 x\n"
        "└── dup v1.0.0 (https://example.org/dup?rev=ab#cdef0123) \n"
    )
    app = ("app", "0.1.0", "path")

    def metadata(edge):
        return {
            "workspace_members": ["path+file:///w/app#0.1.0"],
            "packages": [
                {"id": "path+file:///w/app#0.1.0", "name": "app", "version": "0.1.0", "source": None, "targets": []},
                {
                    "id": "registry+https://github.com/rust-lang/crates.io-index#dup@1.0.0",
                    "name": "dup",
                    "version": "1.0.0",
                    "source": "registry+https://github.com/rust-lang/crates.io-index",
                    "targets": [],
                },
                {
                    "id": "git+https://example.org/dup?rev=abcdef#dup@1.0.0",
                    "name": "dup",
                    "version": "1.0.0",
                    "source": "git+https://example.org/dup?rev=ab#cdef0123456789",
                    "targets": [],
                },
            ],
            "resolve": {
                "nodes": [
                    {
                        "id": "path+file:///w/app#0.1.0",
                        "deps": [{"name": "dup", "pkg": edge, "dep_kinds": [{"kind": None, "target": None}]}],
                    }
                ]
            },
        }

    from_crates = metadata("registry+https://github.com/rust-lang/crates.io-index#dup@1.0.0")
    from_git = metadata("git+https://example.org/dup?rev=abcdef#dup@1.0.0")
    built = {"target": unified_features(flat), "host": host_features(indented, {app: set()})}
    shadowed = {
        "workspace_members": ["path+file:///w/app#0.1.0"],
        "packages": [
            {
                "id": "path+file:///w/app#0.1.0",
                "name": "app",
                "targets": [{"name": "t", "test": True, "required-features": ["x"]}],
            },
            {"id": "registry+https://github.com/rust-lang/crates.io-index#app@9.0.0", "name": "app", "targets": []},
        ],
    }
    held = {crates, git}
    whole = {crates: {"x"}, git: set()}
    job = {crates: set(), git: {"x"}}
    differences = feature_differences(whole, job, held)
    cases = [
        (
            "two sources of one name and version are read apart in a listing",
            unified_features(flat) == {app: set(), crates: {"x"}, git: set()},
        ),
        (
            "the same in the host copies of an indented listing",
            host_features(indented, {app: set()}) == {crates: {"x"}, git: set()},
        ),
        (
            "a required feature of the dependency that only the other source has",
            missing_features(["dup/x"], "app", built, from_git) == ["dup/x"],
        ),
        (
            "a required feature of the dependency that the edge's own source has",
            missing_features(["dup/x"], "app", built, from_crates) == [],
        ),
        (
            "a difference in each of two sources, named by source",
            differences
            == [("dup@1.0.0 (crates.io)", "less", "x"), ("dup@1.0.0 (https://example.org/dup?rev=ab)", "more", "x")],
        ),
        (
            "a package of another source that has a member's name does not hide the member's targets",
            required_targets(shadowed, ["app"]) == [("app", "t", ["x"])],
        ),
        (
            "a name that has one version and one source is named plain",
            feature_differences({("solo", "2.0.0", "crates.io"): {"x"}}, {("solo", "2.0.0", "crates.io"): set()}, held)
            == [("solo", "less", "x")],
        ),
    ]
    failed = False
    for what, ok in cases:
        failed = failed or not ok
        print(f"self-test: sources: {what}: {'ok' if ok else 'WRONG'}")
    lock = (
        'version = 4\n\n[[package]]\nname = "dup"\nversion = "1.0.0"\n'
        'source = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "ab"\n\n'
        '[[package]]\nname = "dup"\nversion = "1.0.0"\n'
        'source = "git+https://example.org/dup?rev=ab#cdef0123456789"\n\n'
        '[[package]]\nname = "app"\nversion = "0.1.0"\ndependencies = [\n "dup 1.0.0",\n]\n'
    )
    with tempfile.TemporaryDirectory(prefix="check-linux-test-division-") as root:
        with open(os.path.join(root, "Cargo.lock"), "w", encoding="utf-8") as file:
            file.write(lock)
        ok = lock_packages(root) == {app, crates, git}
    failed = failed or not ok
    print(f"self-test: sources: the lock holds a name and version once for each source: {'ok' if ok else 'WRONG'}")
    return not failed


def same_name_metadata(root):
    """Metadata written out here, for a premise on the member `alpha` that `kappa` reads: `kappa` also
    depends, as `aleph`, on a registry package that is named `alpha` too, and `zed` depends on that
    registry package only. The source of `kappa` goes into `root`: it uses `alpha::seam` and
    `aleph::other`."""
    os.makedirs(os.path.join(root, "kappa", "src"))
    with open(os.path.join(root, "kappa", "src", "lib.rs"), "w", encoding="utf-8") as file:
        file.write("use alpha::seam::run;\nuse aleph::other::run as other;\n")
    kappa = "path+file:///w/kappa#0.1.0"
    alpha = "path+file:///w/alpha#0.1.0"
    zed = "path+file:///w/zed#0.1.0"
    registry = "registry+https://github.com/rust-lang/crates.io-index#alpha@2.0.0"
    normal_edge = [{"kind": None, "target": None}]

    def package(identity, name, manifest, source=None):
        return {
            "id": identity,
            "name": name,
            "version": "2.0.0" if source else "0.1.0",
            "source": source,
            "manifest_path": manifest,
            "targets": [],
        }

    return {
        "workspace_members": [kappa, alpha, zed],
        "packages": [
            package(kappa, "kappa", os.path.join(root, "kappa", "Cargo.toml")),
            package(alpha, "alpha", "/w/alpha/Cargo.toml"),
            package(zed, "zed", "/w/zed/Cargo.toml"),
            package(registry, "alpha", "/registry/alpha/Cargo.toml", "registry+https://github.com/rust-lang/crates.io-index"),
        ],
        "resolve": {
            "nodes": [
                {
                    "id": kappa,
                    "deps": [
                        {"name": "alpha", "pkg": alpha, "dep_kinds": normal_edge},
                        {"name": "aleph", "pkg": registry, "dep_kinds": normal_edge},
                    ],
                },
                {"id": alpha, "deps": []},
                {"id": zed, "deps": [{"name": "alpha", "pkg": registry, "dep_kinds": normal_edge}]},
                {"id": registry, "deps": []},
            ]
        },
    }


def seam_self_test():
    """The premises that a table reason rests on, on RESOLUTION_FIXTURE and on source text: a premise
    that holds passes, and a second package that depends on the dependency, or a use of it beyond the
    module named, is refused. On metadata written out in the script, a package of another source that
    has the dependency's name is no dependent and gives no name to read, as a member of that name does.
    Returns whether every case did."""
    lists = {RUST_JOB: ["alpha", "beta"]}
    more = {RUST_JOB: ["alpha", "beta", "kappa"]}
    other = {RUST_JOB: ["alpha", "kappa"]}
    deep = {RUST_JOB: ["alpha", "beta", "theta"]}
    through_build = {RUST_JOB: ["alpha", "beta", "phi"]}
    renamed = {RUST_JOB: ["alpha", "lambda"]}
    own = {RUST_JOB: ["mu", "mur"]}
    # (what, the list, the package that the premise names, the module that it allows, what must be
    # refused): `beta` names `alpha::seam` in its source, `lambda` names `aleph::seam` and
    # `aleph::other`, `aleph` being its name for `alpha`.
    cases = [
        ("the one package that depends on the dependency", lists, "beta", "seam", []),
        ("a use of a module beyond the one named", lists, "beta", "other", ["rust: beta uses alpha::seam in"]),
        ("a second package that depends on it", more, "beta", "seam", ["rust: beta, kappa depend on alpha"]),
        ("the named package left out of the list", other, "beta", "seam", ["rust: kappa depends on alpha"]),
        (
            "a package that the list builds only as a dependency, and that depends on it",
            deep,
            "beta",
            "seam",
            ["rust: beta, eta depend on alpha"],
        ),
        (
            "a package that the list builds only as a dependency, and that has a build dependency on it",
            through_build,
            "beta",
            "seam",
            ["rust: beta, upsilon depend on alpha"],
        ),
        (
            "a use under the name that the manifest gives the dependency",
            renamed,
            "lambda",
            "seam",
            ["rust: lambda uses alpha::other in"],
        ),
    ]
    own_case = ("a package with a development dependency on itself is no dependent", own, "mur", "m", [])
    failed = False
    with tempfile.TemporaryDirectory(prefix="check-linux-test-division-") as root:
        write_resolution_fixture(root)
        metadata = json.loads(
            cargo(["metadata", "--format-version", "1", "--locked", "--filter-platform", TRIPLE], root)
        )
        for what, found, reader, module, wanted in [*cases, own_case]:
            faults = seam_faults(found, metadata, (("rust", "mu" if reader == "mur" else "alpha", reader, module),))
            ok = all(any(want in fault for fault in faults) for want in wanted) and bool(faults) == bool(wanted)
            failed = failed or not ok
            print(f"self-test: seams: {what}: {'ok' if ok else 'WRONG'}")
    with tempfile.TemporaryDirectory(prefix="check-linux-test-division-") as root:
        written = same_name_metadata(root)
        ok = not seam_faults({RUST_JOB: ["kappa", "zed"]}, written, (("rust", "alpha", "kappa", "seam"),))
    failed = failed or not ok
    print(f"self-test: seams: a package of another source that has the dependency's name is not the dependency: {'ok' if ok else 'WRONG'}")
    reads = [
        ("a use of the named module", foreign_uses("use alpha::seam::Item;\nalpha::seam::run();", "alpha") == {"seam"}),
        ("a use of another module", foreign_uses("alpha::other::run();", "alpha") == {"other"}),
        ("a use of the crate itself", foreign_uses("use alpha;", "alpha") == {""}),
        ("a longer name is no use", foreign_uses("use alpha_two::x; // alphabet", "alpha") == set()),
        ("an absolute path", foreign_uses("let _ = ::alpha::other::run();", "alpha") == {"other"}),
        ("a separator with spaces around it", foreign_uses("use alpha ::other::X;", "alpha") == {"other"}),
        ("a module of another crate that has the name is no use", foreign_uses("use beta::alpha::Item;", "alpha") == set()),
        ("a group is a use of the crate", foreign_uses("use alpha::{seam, other};", "alpha") == {""}),
        ("an alias is a use of the crate", foreign_uses("extern crate alpha as other;", "alpha") == {""}),
    ]
    for what, ok in reads:
        failed = failed or not ok
        print(f"self-test: seams: {what}: {'ok' if ok else 'WRONG'}")
    return not failed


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
    if not resolution_self_test():
        failed = True
    return 1 if failed else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    checking = commands.add_parser("check", help="the workflow's lists against the workspace")
    checking.add_argument("--locked", action="store_true")
    commands.add_parser("features", help="the jobs' unified features against the whole workspace's")
    commands.add_parser("targets", help="the test targets that need a feature against the jobs' builds")
    commands.add_parser("self-test", help="the check against faults it must refuse")
    arguments = parser.parse_args()
    if arguments.command == "check":
        return check(arguments.locked)
    if arguments.command == "features":
        return features()
    if arguments.command == "targets":
        return targets()
    return self_test()


if __name__ == "__main__":
    sys.exit(main())
