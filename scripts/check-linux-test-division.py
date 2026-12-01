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
that ran the whole workspace built with the features all its packages asked for together. Two more
commands compare the two with Cargo, in two views of the graph (the host and target copies merged,
and the target build alone):

  * `features` fails on a feature that a job builds a package without, against the whole workspace,
    that `FEATURE_DIFFERENCES` does not name, keyed by package, job, direction and feature, with its
    reason;
  * `targets` fails on a test target that has `required-features`, in a package of a job, that the
    job's own build lacks, so that Cargo skips it with no failure, unless `TARGETS_NOT_BUILT` names
    it for that job with the job that runs it instead. A target moved into another job's list is
    read against that job's build.

Each asks `cargo tree` about the lists, in each view (`features` also about the whole workspace),
and `targets` asks `cargo metadata` once, with the packages already fetched.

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
into a temporary folder and puts `features` and `targets` through Cargo on it: the division that
holds, a feature that only the whole workspace unifies (named for its job, and for another job), a
target that no build gives its feature (with and without its entry), a target moved into a job
whose build lacks its feature (with an entry for the job it left, which does not hold, and for the
job it moved to), a target whose feature only the host copy of its package has, a target that needs
a feature of a dependency, an example that is no test target, and the reading of a listing of the
graph. Each fault must be refused and named, and the division
that holds must pass.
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
    check with Cargo's own words."""
    command = [os.environ.get("CARGO", "cargo"), *arguments]
    try:
        answer = subprocess.run(
            command, capture_output=True, text=True, check=False, cwd=cwd, timeout=CARGO_LIMIT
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
# alone, so a feature that only a package of another job asks for is left out of it. Two views of the
# graph, each as `cargo tree` takes its edges: the first merges the host and the target copies of a
# package, as the whole workspace's one step built them; the second is the target build alone, so
# that a merge cannot hide a difference of the copy a case runs against. The merged view is the
# union of the features of every unit that `cargo test -p <packages> --no-run` builds.
VIEWS = {"merged": "normal,build,dev", "target": "normal,dev,no-proc-macro"}
# A line of `cargo tree -f "{p} {f}"`: the name, `v` and the version, any of `(proc-macro)` and a
# source in parentheses, and the package's features.
NODE = re.compile(r"^(\S+) v(\S+)(?: \([^)]*\))*(?: (\S+))?$")


def unified_features(tree):
    """The features each package of a `cargo tree` listing has, as {(name, version): {features}}."""
    found = {}
    for line in tree.splitlines():
        line = line.strip()
        while line.endswith(" (*)"):
            line = line[: -len(" (*)")]
        matched = NODE.match(line)
        if not matched:
            continue
        name, version, features = matched.groups()
        found.setdefault((name, version), set()).update(features.split(",") if features else [])
        found[(name, version)].discard("")
    return found


def feature_differences(whole, job):
    """What the job's packages have less or more than the whole workspace's, as sorted tuples of
    (package, `less` or `more`, feature)."""
    differences = set()
    for key, features in job.items():
        if key not in whole:
            continue
        for feature in whole[key] - features:
            differences.add((key[0], "less", feature))
        for feature in features - whole[key]:
            differences.add((key[0], "more", feature))
    return sorted(differences)


def unlisted(differences, job, allowed):
    """The differences of `job`, as (package, job, direction, feature), that `allowed` does not name."""
    return [
        (package, job, direction, feature)
        for package, direction, feature in differences
        if (package, job, direction, feature) not in allowed
    ]


def resolve(arguments, cwd=None, cache=None):
    """The features Cargo resolves for the packages `arguments` select, in each view, as
    {view: {(name, version): {features}}}."""
    key = (cwd, tuple(arguments))
    if cache is not None and key in cache:
        return cache[key]
    found = {}
    for view, edges in VIEWS.items():
        found[view] = unified_features(
            cargo(
                ["tree", "--locked", "-e", edges, "--target", TRIPLE, "--prefix", "none", "-f", "{p} {f}"]
                + arguments,
                cwd,
            )
        )
    if cache is not None:
        cache[key] = found
    return found


def list_arguments(names):
    return [word for name in names for word in ("-p", name)]


def feature_faults(lists, allowed, cwd=None):
    """The differences between the features each job's list builds with and those of the whole
    workspace that `allowed` does not name, as (sentences, differences seen)."""
    cache = {}
    whole = resolve(["--workspace"], cwd, cache)
    faults = []
    seen = set()
    for job, names in lists.items():
        built = resolve(list_arguments(names), cwd, cache)
        differences = set()
        for view in VIEWS:
            differences.update(feature_differences(whole[view], built[view]))
        seen.update((package, job, direction, feature) for package, direction, feature in differences)
        for package, _, direction, feature in unlisted(sorted(differences), job, allowed):
            faults.append(
                f"{job} builds {package} with {feature} {direction} than the whole workspace's one step, "
                f"and FEATURE_DIFFERENCES has no entry for it"
            )
    return faults, seen


def features():
    with open(WORKFLOW, encoding="utf-8") as file:
        workflow = file.read()
    faults, seen = feature_faults(job_lists(workflow), FEATURE_DIFFERENCES)
    for fault in faults:
        print(f"check-linux-test-division: {fault}", file=sys.stderr)
    for entry in sorted(set(FEATURE_DIFFERENCES) - seen):
        print(f"note: FEATURE_DIFFERENCES names {entry}, which no longer differs; remove it")
    if not faults:
        print(
            f"every feature the jobs build with differently has an entry with its reason, "
            f"{len(FEATURE_DIFFERENCES)} in all"
        )
    return 1 if faults else 0


def required_targets(packages, names):
    """The test targets of the packages `names` that have `required-features`, as
    (package, target, required features): the targets `cargo test` runs by default (`test` is true)."""
    found = []
    by_name = {package["name"]: package for package in packages}
    for name in names:
        for target in by_name.get(name, {}).get("targets", []):
            if target.get("test") and target.get("required-features"):
                found.append((name, target["name"], list(target["required-features"])))
    return found


def missing_features(required, package, built):
    """The features in `required` that the build `built` ({(name, version): {features}}) gives
    `package` less of: a plain name is a feature of the package, `dependency/feature` (also
    `dependency?/feature`) a feature of one of its dependencies."""

    def features_of(name):
        return set().union(
            *(found for (named, _), found in built.items() if named.replace("_", "-") == name.replace("_", "-"))
        )

    missing = []
    for feature in required:
        dependency, slash, own = feature.partition("/")
        if slash and own not in features_of(dependency.rstrip("?")):
            missing.append(feature)
        elif not slash and feature not in features_of(package):
            missing.append(feature)
    return missing


def target_faults(lists, allowed, packages, cwd=None):
    """The test targets that the job holding their package skips for want of a required feature,
    which `allowed` does not name, as (sentences, targets seen skipped). Cargo skips a target
    without a failure when any feature it requires is off in the job's build."""
    cache = {}
    faults = []
    seen = set()
    for job, names in lists.items():
        built = resolve(list_arguments(names), cwd, cache)["target"]
        for package, target, required in required_targets(packages, names):
            missing = missing_features(required, package, built)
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
    metadata = json.loads(cargo(["metadata", "--no-deps", "--format-version", "1", "--locked"]))
    faults, seen = target_faults(job_lists(workflow), TARGETS_NOT_BUILT, metadata["packages"])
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
# keyed by package, job, direction (`less`, which is all there is today) and feature, with the reason
# that it does not change what a case does. Each row names a job or two, who asks for the features
# (the member packages whose own dependency graph brings them in: adding any one of them to the
# job's list gives the job the feature, and none of them is in it, as `cargo tree` shows), the
# effect that the reason rests on, and the (package, features) pairs it holds for, listed one by one.
# A reason is the cause and the effect, and a `{job}` in an effect is the job it holds for. Every
# program of the three jobs lists the same cases as the same program of the one workspace step's
# build (`cargo test --no-run` for the workspace and for each list, then each program's `--list`,
# on Linux when the division was made), so no case is compiled out; the effects say what that list
# does not: a feature that only adds items cannot change a case of a package that does not name them,
# and the ones that can change behaviour without changing an item are named one by one, with the code
# that answers for them. A difference with no entry here fails `features`; an entry that no longer
# differs is noted.
ITEMS = (
    "a feature that adds items or optional code to a dependency: a package of {job} that used an item it gates would not compile, and no program of {job} lists a case less than the one workspace step's build did; an effect on behaviour that leaves the interface alone was not traced"
)
MERGED = (
    "the difference is in the merged view only: the target-only view shows none, so the target copy that {job}'s cases run against has the features the whole workspace's has, and the difference is in a host copy (a build script's or a procedural macro's dependency) or in a copy that {job} does not build; not traced further"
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
    "the command line's test seams (the stand-in service manager and the start hook of `service_manager.rs`), compiled in only with the feature and taken by the crate's own tests through its dev-dependency on itself; in {job}, the one package that depends on kr-cli is kr-faults, which reads only `kr_cli::render`, and the `kr` program that its suites start is built by its program step with the whole workspace's features"
)
CLIENT_DEFAULT = (
    "kr-client's `default` is `terminal` and nothing else, `terminal` is on in {job} (no difference is listed for it), and no code names `default`, so the build is the same"
)

FEATURE_ROWS = [
    ("tests-2 tests-3", ("kr-codex-stand-in",), FLOAT_PARSING, (("serde_json", "float_roundtrip"),)),
    ("rust", ("kr-cli",), ITEMS, (("rmcp", "client transport-child-process"),)),
    ("rust", ("kr-cli", "kr-controller", "kr-worker"), ITEMS, (("proc-macro2", "span-locations"),)),
    ("tests-2", ("companion-platform", "companion-tauri", "kr-cli"), ITEMS, (("proc-macro2", "span-locations"),)),
    ("tests-2", ("companion-platform", "companion-tauri", "kr-cli", "kr-e2e-agents", "kr-faults", "kr-hook", "kr-plugin-host", "kr-plugin-runtime", "kr-plugin-sdk"), ITEMS, (("indexmap", "serde"),)),
    ("tests-2", ("kr-cli", "kr-e2e-agents", "kr-faults", "kr-hook"), ITEMS, (("chrono", "serde"), ("schemars", "chrono04"),)),
    ("tests-2", ("kr-cli", "kr-faults", "kr-term-probe"), ITEMS, (("rustix", "stdio"),)),
    ("tests-2", ("kr-cli", "kr-shell-integration"), ITEMS, (("rustix", "thread"),)),
    ("tests-2 tests-3", ("companion-platform", "companion-tauri"), ITEMS, (("bitflags", "serde serde_core"), ("futures-executor", "default"), ("icu_properties", "default"),)),
    ("tests-2 tests-3", ("companion-platform", "companion-tauri", "kr-client", "kr-transport"), ITEMS, (("serde_core", "default"), ("serde_json", "raw_value"),)),
    ("tests-2 tests-3", ("companion-platform", "companion-tauri", "kr-codex-stand-in"), ITEMS, (("regex-syntax", "default"),)),
    ("tests-2 tests-3", ("companion-platform", "companion-tauri", "kr-plugin-host", "kr-plugin-runtime"), ITEMS, (("smallvec", "union"),)),
    ("tests-2 tests-3", ("companion-tauri",), ITEMS, (("linux-raw-sys", "system"), ("rgb", "argb as-bytes bytemuck default grb"), ("rustix", "system"),)),
    ("tests-2 tests-3", ("kr-client", "kr-transport"), ITEMS, (("form_urlencoded", "default"), ("hyper-util", "server service"), ("iroh", "test-utils"), ("tower", "make"),)),
    ("tests-2 tests-3", ("kr-describe-model", "kr-plugin-host", "kr-plugin-runtime"), ITEMS, (("simdutf8", "public_imp"),)),
    ("tests-2 tests-3", ("kr-e2e-agents", "kr-e2e-m1b"), ITEMS, (("rusqlite", "serialize"),)),
    ("tests-2 tests-3", ("kr-plugin-host", "kr-plugin-runtime"), ITEMS, (("hashbrown", "serde"), ("smallvec", "serde"),)),
    ("tests-2 tests-3", ("kr-transfer",), ITEMS, (("rustix", "mount"),)),
    ("tests-3", "any one of the 48 members outside the list brings it in (it is asked for in the graph of every one of them)", ITEMS, (("nom", "default"),)),
    ("tests-3", ("companion-platform", "companion-tauri", "kr-client", "kr-controller", "kr-transport"), ITEMS, (("time", "formatting macros parsing"),)),
    ("tests-3", ("kr-client", "kr-codex-stand-in", "kr-controller", "kr-transport"), ITEMS, (("num-bigint", "default"),)),
    ("tests-3", ("kr-client", "kr-controller", "kr-describe-model", "kr-transport"), ITEMS, (("tracing-core", "default"),)),
    ("tests-3", ("kr-client", "kr-controller", "kr-transport"), ITEMS, (("chrono", "clock iana-time-zone"), ("iroh-metrics", "service"), ("iroh-relay", "server test-utils"), ("noq", "platform-verifier"), ("noq-proto", "platform-verifier"), ("reqwest", "json"), ("ring", "std"), ("simdutf8", "default"),)),
    ("tests-2", "any one of the 49 members outside the list brings it in (it is asked for in the graph of every one of them)", MERGED, (("syn", "visit"),)),
    ("tests-2 tests-3", ("companion-platform", "companion-tauri"), MERGED, (("bit-set", "default"), ("foldhash", "default std"), ("serde_json", "unbounded_depth"), ("stable_deref_trait", "alloc default std"), ("zlib-rs", "std"),)),
    ("tests-2 tests-3", ("companion-tauri",), MERGED, (("ureq", "_ring _rustls _tls rustls rustls-no-provider rustls-webpki-roots"),)),
    ("tests-2 tests-3", ("kr-plugin-host", "kr-plugin-runtime"), MERGED, (("bumpalo", "allocator-api2"),)),
    ("tests-3", "any one of the 48 members outside the list brings it in (it is asked for in the graph of every one of them)", MERGED, (("syn", "visit"),)),
    ("tests-3", ("kr-client", "kr-controller", "kr-transport"), MERGED, (("displaydoc", "default std"),)),
    ("tests-2 tests-3", ("kr-client", "kr-transport"), TOWER_EVENTS, (("tower", "log tracing"),)),
    ("tests-3", ("companion-tauri",), WINDOWS, (("open", "shellexecute-on-windows"),)),
    ("tests-3", ("kr-client", "kr-controller", "kr-transport"), WINDOWS, (("chrono", "winapi windows-link"),)),
    ("tests-3", ("kr-changeset", "kr-controller"), CHANGESET_HOOKS, (("kr-changeset", "fault-injection"),)),
    ("rust", ("kr-cli",), CLI_SEAMS, (("kr-cli", "testing"),)),
    ("tests-2 tests-3", ("kr-client",), CLIENT_DEFAULT, (("kr-client", "default"),)),
    ("tests-2 tests-3", ("kr-plugin-sdk",), PLUGIN_SDK_ORDER, (("kr-plugin-sdk", "testing"),)),
    ("tests-3", ("kr-controller", "kr-ipc"), PROTOCOL_LEVEL, (("kr-protocol", "testing"),)),
    ("tests-2", ("kr-term", "kr-worker"), TERM_ACCESSORS, (("kr-term", "testing"),)),
    ("tests-2 tests-3", ("kr-transfer",), TRANSFER_SEAMS, (("kr-transfer", "testing"),)),
]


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
    (package, job, "less", feature): f"{cause_text(who, job)}; {effect.replace('{job}', JOB_NAMES[job])}"
    for jobs, who, effect, pairs in FEATURE_ROWS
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


# A workspace of path packages that the self-test gives to Cargo itself, so that `features` and
# `targets` are put through the real `cargo metadata` and `cargo tree`. `alpha`'s one test target needs
# its `testing` feature, which `beta`'s development dependency turns on, so a list that has `alpha`
# without `beta` skips it; `eta`'s needs the same feature of its dependency; `zeta`'s needs a feature
# that nothing turns on, and its example (not a test target) needs the same; `gamma`'s `wide` feature
# is turned on by `epsilon`'s development dependency, and `delta` depends on `gamma` without it.
# `iota` turns `testing` on for `alpha` in a build dependency, which only the host copy of `alpha` has.
RESOLUTION_FIXTURE = {
    "Cargo.toml": '[workspace]\nmembers = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "iota"]\nresolver = "3"\n',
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
    '[[example]]\nname = "demo"\npath = "examples/demo.rs"\nrequired-features = ["opt"]\n',
    "iota/Cargo.toml": '[package]\nname = "iota"\nversion = "0.1.0"\nedition = "2021"\n'
    '[build-dependencies]\nalpha = { path = "../alpha", features = ["testing"] }\n',
    "eta/Cargo.toml": '[package]\nname = "eta"\nversion = "0.1.0"\nedition = "2021"\n'
    '[dependencies]\nalpha = { path = "../alpha" }\n'
    '[[test]]\nname = "viadep"\npath = "tests/viadep.rs"\nrequired-features = ["alpha/testing"]\n',
}
for _member in ("alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "iota"):
    RESOLUTION_FIXTURE[f"{_member}/src/lib.rs"] = ""
for _path in ("alpha/tests/seam.rs", "zeta/tests/never.rs", "zeta/examples/demo.rs", "eta/tests/viadep.rs"):
    RESOLUTION_FIXTURE[_path] = ""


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
    skipped = {("tests-3", "zeta", "never"): "its feature is on nowhere"}
    unified = {RUST_JOB: ["alpha", "beta", "eta", "epsilon"], "tests-2": ["gamma", "delta"], "tests-3": ["zeta"]}
    moved = {RUST_JOB: ["beta", "eta"], "tests-2": ["gamma", "delta", "epsilon"], "tests-3": ["zeta", "alpha"]}
    apart = {RUST_JOB: ["alpha", "beta"], "tests-2": ["gamma", "delta", "epsilon"], "tests-3": ["zeta", "eta"]}
    host_only = {RUST_JOB: ["alpha", "iota"], "tests-2": ["gamma", "delta", "epsilon", "beta", "eta"], "tests-3": ["zeta"]}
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
            {("gamma", "tests-2", "less", "wide"): "named"},
            [],
        ),
        (
            "features: the same, named for another job",
            "features",
            unified,
            {("gamma", RUST_JOB, "less", "wide"): "named"},
            ["tests-2 builds gamma with wide less"],
        ),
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
            ["tests-3: the target never of zeta requires `opt`"],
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
    ]
    failed = False
    with tempfile.TemporaryDirectory(prefix="check-linux-test-division-") as root:
        write_resolution_fixture(root)
        metadata = json.loads(cargo(["metadata", "--no-deps", "--format-version", "1", "--locked"], root))
        for what, command, lists, allowed, wanted in cases:
            if command == "features":
                found, _ = feature_faults(lists, allowed, root)
            else:
                found, _ = target_faults(lists, allowed, metadata["packages"], root)
            ok = all(any(want in fault for fault in found) for want in wanted) and bool(found) == bool(wanted)
            if not ok:
                failed = True
                print(f"self-test: {what}: faults found {found}")
            print(f"self-test: {what}: {'ok' if ok else 'WRONG'}")
    tree = (
        "kr-cli v0.1.0 (/w/crates/kr-cli) testing,default\n"
        "wezterm-dynamic-derive v0.1.1 (proc-macro) (https://example.org/wezterm?rev=ab#cd)\n"
        "serde v1.0.0 derive,std\n"
        "├── serde v1.0.0 derive,std (*)\n"
        "syn v2.0.0 (proc-macro) full,visit\n"
    )
    read = unified_features(tree)
    reads = [
        ("a package with a source and no features has none", read.get(("wezterm-dynamic-derive", "0.1.1")) == set()),
        ("a package's features are read", read.get(("kr-cli", "0.1.0")) == {"testing", "default"}),
        ("a repeated package is read once, with its features", read.get(("serde", "1.0.0")) == {"derive", "std"}),
        ("a procedural macro's features are read", read.get(("syn", "2.0.0")) == {"full", "visit"}),
    ]
    for what, ok in reads:
        if not ok:
            failed = True
        print(f"self-test: features: {what}: {'ok' if ok else 'WRONG'}")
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
