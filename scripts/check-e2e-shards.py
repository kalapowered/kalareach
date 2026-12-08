#!/usr/bin/env python3
"""Holds the browser run's shards to the whole list of cases.

The `companion-e2e` job of `.github/workflows/core-ci.yml` runs the companion's browser tests in
four shards on each system (`playwright test --shard=<i>/4`), and each shard keeps Playwright's
JSON report of its run, `companion-e2e-record.json`, in the artifact `<prefix><shard>-<attempt>`.
Shard 1 also keeps the report of `playwright test --list` with no shard, the whole list of the
system that it ran on, as `companion-e2e-whole.json` in the same artifact. Every case that the
tests have must run in exactly one shard, once. This reads the whole list from the artifact of
shard 1's newest attempt and the newest record of each shard, and fails when

  * a case of the whole list is in no record, or in fewer records than the list names it,
  * a case is in two records, or twice in one,
  * a record is absent or cannot be read as Playwright's JSON report,
  * a shard ran no case,
  * a record holds a case that the whole list does not,
  * the whole list is absent, cannot be read, holds no case or holds one case twice,
  * a record holds a case that is no pass: one that failed, ran over its time limit or passed
    although it is marked as known to fail, one that passed only on a retry, or one that did not
    run (skipped, with no skip by the test itself, which is what a run that stopped or was
    interrupted leaves; see `trouble`).

A case is its project, its file and the sequence of its titles (the describe blocks and the test),
kept as a sequence, so that a title that holds any separator cannot make two cases one. A shard
that was run again has an artifact for each attempt; the record of the highest attempt is the one
read, and one that cannot be read is not replaced by an older one. For each shard and in sum it
prints the counts of passed, failed, skipped and flaky cases, by the outcome that the report gives
each case; a case that the test skips itself is a skipped case and counts for the case it is.

  scripts/check-e2e-shards.py check --directory DIR --prefix PREFIX --shards N
  scripts/check-e2e-shards.py self-test [CASE]

Exit status: 0 when every case ran once, 1 when a fault is found, 2 for a usage fault.

`self-test` puts the check through records that each case writes in a temporary directory of its
own. It starts nothing but this Python and reads only the files that it made. With a case name it
runs that case alone. It prints `ok: <case>` or `FAIL: <case>: <what failed>` for each case.
"""

import argparse
import contextlib
import io
import json
import os
import re
import sys
import tempfile
from collections import Counter

# The file that each shard's artifact holds: the workflow's reporter writes it there.
RECORD = "companion-e2e-record.json"

# The file that the artifact of shard 1 holds besides: the whole list of cases of the system.
WHOLE = "companion-e2e-whole.json"

# What Playwright's JSON report calls the outcome of a case, and the word this prints for it.
STATUS = {"expected": "passed", "unexpected": "failed", "skipped": "skipped", "flaky": "flaky"}
WORDS = ("passed", "failed", "skipped", "flaky")

# How many cases of one fault are named in the output.
SHOWN = 10


class Unreadable(Exception):
    """A file that cannot be taken as Playwright's JSON report of a list or of a run."""


def walk(suite, titles, found, top):
    """Adds the cases of a suite, with their outcomes, to `found`."""
    here = titles if top else titles + [suite["title"]]
    for spec in suite["specs"]:
        for test in spec["tests"]:
            status = test["status"]
            if status not in STATUS:
                raise Unreadable(f"holds the outcome {status!r}, which Playwright does not report")
            key = (test["projectName"], spec["file"], tuple(here + [spec["title"]]))
            if not all(isinstance(part, str) for part in (key[0], key[1], *key[2])):
                raise Unreadable("is not Playwright's JSON report: a project, a file or a title is not text")
            found.append((key, status, test.get("expectedStatus")))
    for child in suite.get("suites") or []:
        walk(child, here, found, False)


def trouble(status, expected):
    """What a case of a shard's record is that is no pass, or None where it is none.

    `status` is the outcome that the report gives the case over all its results, and `expected` the
    report's `expectedStatus` of it, the result that the case was meant to end in:
      expected    it ended as meant (also a case meant to fail that did);
      unexpected  a result other than the expected one: the case failed, ran over its time limit, or
                  passed although it is marked as known to fail;
      flaky       a retry gave it a result other than the one before;
      skipped     with an expected status of skipped, the test skipped itself (`test.skip`), which
                  is no fault; with any other expected status, the case did not run, because the
                  run stopped or was interrupted before it or an earlier case of its group failed.
    """
    if status == "unexpected":
        return "failed"
    if status == "flaky":
        return "flaky"
    if status == "skipped" and expected != "skipped":
        return "not run"
    return None


# What each case of a record that is no pass is called in the output.
TROUBLE = {
    "failed": "ended in a result other than the expected one: a failure, a time limit, or a pass of a case marked as known to fail",
    "flaky": "ended in a result other than the one before it, on a retry",
    "not run": "did not run: skipped, with no skip by the test itself (the run stopped or was interrupted)",
}


def cases_of(path):
    """The cases of one JSON report, as ((project, file, titles), outcome, expected status) of each."""
    try:
        with open(path, encoding="utf-8") as handle:
            report = json.load(handle)
    except FileNotFoundError:
        raise Unreadable("is absent") from None
    except (OSError, ValueError) as error:
        raise Unreadable(f"cannot be read ({error})") from None
    found = []
    try:
        for suite in report["suites"]:
            walk(suite, [], found, True)
    except (KeyError, TypeError, AttributeError):
        raise Unreadable("is not Playwright's JSON report") from None
    return found


def newest(directory, prefix, shard):
    """The name of the artifact of the highest attempt of a shard, or None where there is none."""
    pattern = re.compile(re.escape(f"{prefix}{shard}-") + r"([0-9]+)$")
    try:
        names = os.listdir(directory)
    except OSError:
        return None
    attempts = [int(match.group(1)) for match in map(pattern.match, names) if match]
    if not attempts:
        return None
    chosen = max(attempts)
    return f"{prefix}{shard}-{chosen}"


def whole_list(directory, prefix):
    """The artifact of shard 1's newest attempt and the cases of the whole list that it holds."""
    name = newest(directory, prefix, 1)
    if name is None:
        raise Unreadable(f"is absent: no artifact of shard 1 stands in {directory} under {prefix}1-<attempt>")
    return name, cases_of(os.path.join(directory, name, WHOLE))


def named(keys):
    """The first of some cases, one to a line: the project, the file and the titles."""
    lines = [f"  {project} | {file} | {' > '.join(titles)}" for project, file, titles in keys[:SHOWN]]
    if len(keys) > SHOWN:
        lines.append(f"  and {len(keys) - SHOWN} more")
    return lines


def check(directory, prefix, shards, say):
    """Reads the whole list that shard 1 kept and the shards' records; returns the faults found."""
    faults = []
    try:
        folder, listing = whole_list(directory, prefix)
        listed = Counter(key for key, _, _ in listing)
    except Unreadable as error:
        listed = None
        faults.append(f"the whole list of shard 1 {error}")
    else:
        say(f"the whole list: {folder}/{WHOLE}: {len(listing)} cases")
        if not listed:
            faults.append("the whole list holds no case")
        doubled = sorted(key for key, times in listed.items() if times > 1)
        if doubled:
            faults.append(
                f"{len(doubled)} case(s) stand more than once in the whole list, which then cannot tell their runs apart:\n"
                + "\n".join(named(doubled))
            )
    seen = Counter()
    total = Counter()
    for shard in range(1, shards + 1):
        label = f"shard {shard}/{shards}"
        name = newest(directory, prefix, shard)
        if name is None:
            faults.append(f"{label}: no record stands in {directory} under {prefix}{shard}-<attempt>")
            say(f"{label}: no record")
            continue
        try:
            cases = cases_of(os.path.join(directory, name, RECORD))
        except Unreadable as error:
            faults.append(f"{label}: the record {name}/{RECORD} {error}")
            say(f"{label}: the record of {name} cannot be read")
            continue
        counts = Counter(STATUS[status] for _, status, _ in cases)
        total.update(counts)
        seen.update(key for key, _, _ in cases)
        say(f"{label}: {name}: {len(cases)} cases: " + ", ".join(f"{counts[word]} {word}" for word in WORDS))
        if not cases:
            faults.append(f"{label} ran no case")
        for kind, what in TROUBLE.items():
            keys = sorted(key for key, status, expected in cases if trouble(status, expected) == kind)
            if keys:
                faults.append(f"{label}: {len(keys)} case(s) {what}:\n" + "\n".join(named(keys)))
    say(
        f"sum: {sum(total.values())} cases: "
        + ", ".join(f"{total[word]} {word}" for word in WORDS)
        + f"; the whole list: {sum(listed.values()) if listed is not None else 'not read'}"
    )
    if listed is not None:
        lost = sorted(key for key in listed if seen[key] < listed[key])
        twice = sorted(key for key in seen if key in listed and seen[key] > listed[key])
        foreign = sorted(key for key in seen if key not in listed)
        for what, keys in (
            ("ran in no shard, or in fewer than the whole list names it", lost),
            ("ran in more than one shard, or more than once", twice),
            ("is in a record and not in the whole list", foreign),
        ):
            if keys:
                faults.append(f"{len(keys)} case(s) {what}:\n" + "\n".join(named(keys)))
    return faults


def run_check(args):
    if args.shards < 1:
        print("check-e2e-shards: --shards is at least 1", file=sys.stderr)
        return 2
    faults = check(args.directory, args.prefix, args.shards, print)
    for fault in faults:
        print(f"::error::{fault}")
    if faults:
        print(f"check-e2e-shards: FAILED ({len(faults)} fault(s))")
        return 1
    print(f"check-e2e-shards: every case of the whole list ran once, in one of {args.shards} shards")
    return 0


# ---- the self-test ----

PREFIX = "companion-e2e-evidence-test-"

# Two projects over two files, one of them with a describe block: twelve cases.
UNIVERSE = [
    (project, file, describes, title)
    for project in ("chromium", "webkit")
    for file, describes, titles in (
        ("first.spec.ts", ("a group",), ("one", "two", "three")),
        ("second.spec.ts", (), ("four", "five", "six")),
    )
    for title in titles
]


class Failed(Exception):
    """A case of the self-test that did not hold."""


def expect(case, condition, message):
    if not condition:
        raise Failed(f"{case}: {message}")


def report(rows):
    """Playwright's JSON report of rows (project, file, describes, title, outcome), as it nests them."""
    files = {}
    for project, file, describes, title, status in rows:
        suite = files.setdefault(
            file, {"title": file, "file": file, "line": 0, "column": 0, "specs": [], "suites": []}
        )
        for name in describes:
            child = next((one for one in suite["suites"] if one["title"] == name), None)
            if child is None:
                child = {"title": name, "file": file, "line": 1, "column": 1, "specs": [], "suites": []}
                suite["suites"].append(child)
            suite = child
        spec = next((one for one in suite["specs"] if one["title"] == title), None)
        if spec is None:
            spec = {"title": title, "ok": True, "tests": [], "file": file, "line": 1, "column": 1}
            suite["specs"].append(spec)
        # A case that the test skips itself is expected to be skipped; `not-run` is the outcome of a
        # case that a list or an interrupted run leaves, which was expected to run.
        expected = "skipped" if status == "skipped" else "passed"
        outcome = "skipped" if status == "not-run" else status
        spec["tests"].append(
            {"projectName": project, "expectedStatus": expected, "status": outcome, "results": []}
        )
    return {"config": {}, "suites": list(files.values()), "errors": []}


def rows_of(statuses=()):
    """The universe with an outcome for each case: passed unless `statuses` names another."""
    return [(*case, statuses[at] if at < len(statuses) else "expected") for at, case in enumerate(UNIVERSE)]


def lay(directory, shard, attempt, rows=None, text=None):
    """Writes the record of one attempt of a shard: a report of `rows`, or `text` as it is."""
    folder = os.path.join(directory, f"{PREFIX}{shard}-{attempt}")
    os.makedirs(folder)
    with open(os.path.join(folder, RECORD), "w", encoding="utf-8") as handle:
        handle.write(text if text is not None else json.dumps(report(rows)))


def divide(rows, shards):
    """The rows dealt to shards 1 to `shards`, one to each in turn."""
    return {shard: rows[shard - 1 :: shards] for shard in range(1, shards + 1)}


def run_over(directory, shards=4):
    """Runs the check over `directory`, which holds the records and the whole list; returns its exit status and output."""
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        status = main(["check", "--directory", directory, "--prefix", PREFIX, "--shards", str(shards)])
    return status, out.getvalue()


def lay_whole(directory, shard, attempt, listed=UNIVERSE, text=None):
    """Writes the whole list into the artifact of one attempt of a shard: a list of `listed`, or `text` as it is."""
    path = os.path.join(directory, f"{PREFIX}{shard}-{attempt}", WHOLE)
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(text if text is not None else json.dumps(report([(*case, "not-run") for case in listed])))


def run(directory, shards=4, listed=UNIVERSE):
    """Puts the whole list of `listed` into shard 1's first attempt, runs the check over `directory`, and returns its exit status and output."""
    lay_whole(directory, 1, 1, listed)
    return run_over(directory, shards)


def lay_division(directory, rows, shards=4, skip=()):
    for shard, held in divide(rows, shards).items():
        if shard not in skip:
            lay(directory, shard, 1, held)


def a_full_division_passes():
    case = "a_full_division_passes"
    with tempfile.TemporaryDirectory() as directory:
        lay_division(directory, rows_of(["skipped", "expected", "skipped"]))
        status, out = run(directory)
        expect(case, status == 0, f"a division that runs every case once failed with {status}: {out}")
        expect(
            case,
            "sum: 12 cases: 10 passed, 0 failed, 2 skipped, 0 flaky; the whole list: 12" in out,
            f"the counts are not the division's: {out}",
        )
        expect(case, "shard 4/4" in out, f"the output does not name each shard: {out}")
        expect(case, f"the whole list: {PREFIX}1-1/{WHOLE}: 12 cases" in out, f"the output does not name shard 1's list: {out}")


def a_case_that_no_shard_ran_fails():
    case = "a_case_that_no_shard_ran_fails"
    with tempfile.TemporaryDirectory() as directory:
        rows = rows_of()
        lay_division(directory, rows[1:])
        status, out = run(directory)
        expect(case, status == 1, f"a case that no shard ran passed with {status}: {out}")
        expect(case, "ran in no shard" in out, f"the lost case is not named as lost: {out}")
        expect(case, "chromium | first.spec.ts | a group > one" in out, f"the lost case is not named: {out}")


def a_case_that_two_shards_ran_fails():
    case = "a_case_that_two_shards_ran_fails"
    with tempfile.TemporaryDirectory() as directory:
        rows = rows_of()
        for shard, held in divide(rows, 4).items():
            lay(directory, shard, 1, held + [rows[0]] if shard == 3 else held)
        status, out = run(directory)
        expect(case, status == 1, f"a case that two shards ran passed with {status}: {out}")
        expect(case, "ran in more than one shard" in out, f"the doubled case is not named as doubled: {out}")
        expect(case, "ran in no shard" not in out, f"a doubled case is named as lost: {out}")


def an_absent_or_unreadable_record_fails():
    case = "an_absent_or_unreadable_record_fails"
    broken = {
        "empty": "",
        "truncated": '{"suites": [{"title": "first.spec.ts", "specs": [',
        "another shape": '{"unrelated": 1}',
        "a list": "[]",
        "an outcome Playwright does not report": json.dumps(report(rows_of(["weird"]))),
    }
    with tempfile.TemporaryDirectory() as directory:
        lay_division(directory, rows_of(), skip=(2,))
        status, out = run(directory)
        expect(case, status == 1, f"a shard with no record passed with {status}: {out}")
        expect(case, "::error::shard 2/4: no record" in out, f"the absent record is not named: {out}")
    for kind, text in broken.items():
        with tempfile.TemporaryDirectory() as directory:
            lay_division(directory, rows_of(), skip=(2,))
            lay(directory, 2, 1, text=text)
            status, out = run(directory)
            expect(case, status == 1, f"a record that is {kind} passed with {status}: {out}")
            expect(
                case,
                "::error::shard 2/4: the record" in out,
                f"a record that is {kind} is not named as unreadable: {out}",
            )


def a_record_whose_project_file_or_title_is_no_text_is_unreadable():
    case = "a_record_whose_project_file_or_title_is_no_text_is_unreadable"

    def first_spec(report_of):
        return report_of["suites"][0]["suites"][0]["specs"][0]

    spoiled = {
        "a project that is not text": lambda report_of: first_spec(report_of)["tests"][0].update(projectName=7),
        "a file that is not text": lambda report_of: first_spec(report_of).update(file=["first.spec.ts"]),
        "a test title that is not text": lambda report_of: first_spec(report_of).update(title=5),
        "a group title that is not text": lambda report_of: report_of["suites"][0]["suites"][0].update(title=None),
    }
    for kind, spoil in spoiled.items():
        with tempfile.TemporaryDirectory() as directory:
            held = divide(rows_of(), 4)
            lay_division(directory, rows_of(), skip=(2,))
            record = report(held[2])
            spoil(record)
            lay(directory, 2, 1, text=json.dumps(record))
            status, out = run(directory)
            expect(case, status == 1, f"a record with {kind} passed with {status}: {out}")
            expect(
                case,
                "::error::shard 2/4: the record" in out and "is not Playwright's JSON report" in out,
                f"a record with {kind} is not named as unreadable, with its shard: {out}",
            )


def a_shard_that_ran_no_case_fails():
    case = "a_shard_that_ran_no_case_fails"
    with tempfile.TemporaryDirectory() as directory:
        for shard, held in divide(rows_of(), 3).items():
            lay(directory, shard, 1, held)
        lay(directory, 4, 1, [])
        status, out = run(directory)
        expect(case, status == 1, f"a shard that ran no case passed with {status}: {out}")
        expect(case, "::error::shard 4/4 ran no case" in out, f"the empty shard is not named: {out}")
        expect(
            case,
            "ran in no shard" not in out and "ran in more than one" not in out,
            f"a division of every case once is named as lost or doubled: {out}",
        )


def a_case_the_whole_list_lacks_fails():
    case = "a_case_the_whole_list_lacks_fails"
    with tempfile.TemporaryDirectory() as directory:
        rows = rows_of()
        for shard, held in divide(rows, 4).items():
            lay(directory, shard, 1, held + [("chromium", "third.spec.ts", (), "ghost", "expected")] if shard == 2 else held)
        status, out = run(directory)
        expect(case, status == 1, f"a record with a case outside the whole list passed with {status}: {out}")
        expect(case, "is in a record and not in the whole list" in out, f"the foreign case is not named: {out}")
        expect(case, "chromium | third.spec.ts | ghost" in out, f"the foreign case is not shown: {out}")


def a_shard_run_again_is_read_from_its_newest_attempt():
    case = "a_shard_run_again_is_read_from_its_newest_attempt"
    with tempfile.TemporaryDirectory() as directory:
        held = divide(rows_of(), 4)
        lay(directory, 1, 1, held[1])
        lay(directory, 2, 1, [])
        lay(directory, 2, 2, held[2])
        lay(directory, 3, 9, [])
        lay(directory, 3, 10, held[3])
        lay(directory, 4, 1, held[4])
        status, out = run(directory)
        expect(case, status == 0, f"a shard run again, with its newest record whole, failed with {status}: {out}")
        expect(case, f"{PREFIX}2-2" in out and f"{PREFIX}3-10" in out, f"the newest attempts are not the ones read: {out}")
    with tempfile.TemporaryDirectory() as directory:
        held = divide(rows_of(), 4)
        for shard in (1, 3, 4):
            lay(directory, shard, 1, held[shard])
        lay(directory, 2, 1, held[2])
        lay(directory, 2, 2, text="")
        status, out = run(directory)
        expect(case, status == 1, f"a newest record that cannot be read was replaced by an older one: {status}: {out}")


def a_failed_case_fails_the_check():
    case = "a_failed_case_fails_the_check"
    with tempfile.TemporaryDirectory() as directory:
        lay_division(directory, rows_of(["unexpected"]))
        status, out = run(directory)
        expect(case, status == 1, f"a record with a case that failed passed with {status}: {out}")
        expect(case, "::error::shard 1/4: 1 case(s) ended in a result other than the expected one" in out, f"the failed case is not named as failed: {out}")
        expect(case, "chromium | first.spec.ts | a group > one" in out, f"the failed case is not shown: {out}")
        expect(
            case,
            "sum: 12 cases: 11 passed, 1 failed, 0 skipped, 0 flaky; the whole list: 12" in out,
            f"the counts do not name the failed case as failed: {out}",
        )
        expect(case, "every case of the whole list ran once" not in out, f"the last line stands above a failure: {out}")


def a_flaky_case_fails_the_check():
    case = "a_flaky_case_fails_the_check"
    with tempfile.TemporaryDirectory() as directory:
        lay_division(directory, rows_of(["expected", "flaky"]))
        status, out = run(directory)
        expect(case, status == 1, f"a record with a flaky case passed with {status}: {out}")
        expect(case, "::error::shard 2/4: 1 case(s) ended in a result other than the one before it" in out, f"the flaky case is not named: {out}")
        expect(
            case,
            "sum: 12 cases: 11 passed, 0 failed, 0 skipped, 1 flaky; the whole list: 12" in out,
            f"the counts do not name the flaky case as flaky: {out}",
        )

def an_interrupted_case_fails_the_check_and_a_skip_by_the_test_does_not():
    case = "an_interrupted_case_fails_the_check_and_a_skip_by_the_test_does_not"
    # An interrupted run leaves its cases skipped, with the expected status that they had: passed.
    with tempfile.TemporaryDirectory() as directory:
        lay_division(directory, rows_of(["not-run"]))
        status, out = run(directory)
        expect(case, status == 1, f"a record with a case that an interrupted run left unrun passed with {status}: {out}")
        expect(case, "::error::shard 1/4: 1 case(s) did not run" in out, f"the unrun case is not named: {out}")
    # A case that the test skips itself is skipped with the expected status skipped, and is no fault.
    with tempfile.TemporaryDirectory() as directory:
        lay_division(directory, rows_of(["skipped"]))
        status, out = run(directory)
        expect(case, status == 0, f"a case that the test skips itself failed the check with {status}: {out}")
        expect(case, "1 skipped" in out, f"the skip is not counted: {out}")


def an_absent_or_unreadable_whole_list_fails():
    case = "an_absent_or_unreadable_whole_list_fails"
    # The whole list in shard 1's artifact in each state that it cannot be taken in, with the words
    # that name the fault.
    broken = {
        "absent from the artifact of shard 1": (None, "the whole list of shard 1 is absent"),
        "empty": ("", "the whole list of shard 1 cannot be read"),
        "truncated": (
            '{"suites": [{"title": "first.spec.ts", "specs": [',
            "the whole list of shard 1 cannot be read",
        ),
        "another shape": ('{"unrelated": 1}', "the whole list of shard 1 is not Playwright's JSON report"),
        "a list of no case": (json.dumps(report([])), "the whole list holds no case"),
    }
    for kind, (text, words) in broken.items():
        with tempfile.TemporaryDirectory() as directory:
            lay_division(directory, rows_of())
            if text is not None:
                lay_whole(directory, 1, 1, text=text)
            status, out = run_over(directory)
            expect(case, status == 1, f"four readable records passed with a whole list that is {kind}: {status}: {out}")
            expect(case, f"::error::{words}" in out, f"a whole list that is {kind} is not named: {out}")
    with tempfile.TemporaryDirectory() as directory:
        lay_division(directory, rows_of(), skip=(1,))
        status, out = run_over(directory)
        expect(case, status == 1, f"three shards passed with no artifact of shard 1, which holds the whole list: {status}: {out}")
        expect(case, "::error::the whole list of shard 1 is absent" in out, f"the missing list is not named: {out}")


def a_whole_list_in_another_shard_alone_is_not_read():
    case = "a_whole_list_in_another_shard_alone_is_not_read"
    with tempfile.TemporaryDirectory() as directory:
        lay_division(directory, rows_of())
        for shard in (2, 3, 4):
            lay_whole(directory, shard, 1)
        status, out = run_over(directory)
        expect(case, status == 1, f"whole lists in shards 2 to 4 stood for the list of shard 1: {status}: {out}")
        expect(case, "::error::the whole list of shard 1 is absent" in out, f"the list that shard 1 lacks is not named: {out}")


def the_whole_list_of_a_shard_run_again_is_read_from_its_newest_attempt():
    case = "the_whole_list_of_a_shard_run_again_is_read_from_its_newest_attempt"
    held = divide(rows_of(), 4)
    # The first attempt of shard 1 made a list that lacks a case; the list of its second attempt is whole.
    with tempfile.TemporaryDirectory() as directory:
        lay(directory, 1, 1, held[1])
        lay_whole(directory, 1, 1, UNIVERSE[1:])
        lay(directory, 1, 2, held[1])
        lay_whole(directory, 1, 2)
        for shard in (2, 3, 4):
            lay(directory, shard, 1, held[shard])
        status, out = run_over(directory)
        expect(case, status == 0, f"the whole list of the newest attempt was not the one read: {status}: {out}")
        expect(case, f"the whole list: {PREFIX}1-2/{WHOLE}: 12 cases" in out, f"the newest attempt's list is not named: {out}")
    # The second attempt kept no list: the whole list of the first attempt is not read in its place.
    with tempfile.TemporaryDirectory() as directory:
        lay(directory, 1, 1, held[1])
        lay_whole(directory, 1, 1)
        lay(directory, 1, 2, held[1])
        for shard in (2, 3, 4):
            lay(directory, shard, 1, held[shard])
        status, out = run_over(directory)
        expect(case, status == 1, f"an older attempt's list stood for the newest attempt's: {status}: {out}")
        expect(case, "::error::the whole list of shard 1 is absent" in out, f"the newest attempt's missing list is not named: {out}")


# Two cases whose titles read alike once they are joined with " > ": the group `a > b` with the test
# `c`, and the group `a` with the test `b > c`.
ALIKE = [
    ("chromium", "alike.spec.ts", ("a > b",), "c"),
    ("chromium", "alike.spec.ts", ("a",), "b > c"),
]


def two_cases_whose_titles_join_alike_stay_two():
    case = "two_cases_whose_titles_join_alike_stay_two"
    first, second = (*ALIKE[0], "expected"), (*ALIKE[1], "expected")
    with tempfile.TemporaryDirectory() as directory:
        lay(directory, 1, 1, [first])
        lay(directory, 2, 1, [second])
        status, out = run(directory, shards=2, listed=ALIKE)
        expect(case, status == 0, f"two cases that each ran once failed with {status}: {out}")
    with tempfile.TemporaryDirectory() as directory:
        lay(directory, 1, 1, [first])
        lay(directory, 2, 1, [first])
        status, out = run(directory, shards=2, listed=ALIKE)
        expect(case, status == 1, f"one of two cases twice and the other lost passed with {status}: {out}")
        expect(case, "ran in no shard" in out, f"the case that no shard ran is not named as lost: {out}")
        expect(case, "ran in more than one shard" in out, f"the case that two shards ran is not named as doubled: {out}")


def a_case_twice_in_the_whole_list_is_a_fault():
    case = "a_case_twice_in_the_whole_list_is_a_fault"
    with tempfile.TemporaryDirectory() as directory:
        lay_division(directory, rows_of() + [(*UNIVERSE[0], "expected")])
        status, out = run(directory, listed=UNIVERSE + [UNIVERSE[0]])
        expect(case, status == 1, f"a whole list that holds a case twice passed with {status}: {out}")
        expect(case, "more than once in the whole list" in out, f"the doubled case of the list is not named: {out}")
        expect(case, "chromium | first.spec.ts | a group > one" in out, f"the doubled case is not shown: {out}")


CASES = {
    function.__name__: function
    for function in (
        a_full_division_passes,
        a_case_that_no_shard_ran_fails,
        a_case_that_two_shards_ran_fails,
        an_absent_or_unreadable_record_fails,
        a_record_whose_project_file_or_title_is_no_text_is_unreadable,
        a_shard_that_ran_no_case_fails,
        a_case_the_whole_list_lacks_fails,
        a_shard_run_again_is_read_from_its_newest_attempt,
        an_absent_or_unreadable_whole_list_fails,
        a_whole_list_in_another_shard_alone_is_not_read,
        the_whole_list_of_a_shard_run_again_is_read_from_its_newest_attempt,
        a_failed_case_fails_the_check,
        a_flaky_case_fails_the_check,
        an_interrupted_case_fails_the_check_and_a_skip_by_the_test_does_not,
        two_cases_whose_titles_join_alike_stay_two,
        a_case_twice_in_the_whole_list_is_a_fault,
    )
}


def run_self_test(only):
    if only is not None and only not in CASES:
        print(f"check-e2e-shards: no case {only!r}; the cases are {', '.join(CASES)}", file=sys.stderr)
        return 2
    failed = 0
    for name, function in CASES.items():
        if only is not None and name != only:
            continue
        try:
            function()
        except Failed as error:
            failed += 1
            print(f"FAIL: {error}")
        except Exception as error:  # a case that broke in a way that is not one of its checks
            failed += 1
            print(f"FAIL: {name}: it stopped with {type(error).__name__}: {error}")
        else:
            print(f"ok: {name}")
    return 1 if failed else 0


def main(argv):
    parser = argparse.ArgumentParser(description="Holds the browser run's shards to the whole list.")
    commands = parser.add_subparsers(dest="command", required=True)
    checking = commands.add_parser("check", help="the shards' records against the whole list")
    checking.add_argument("--directory", required=True, help="where the shards' artifacts were downloaded")
    checking.add_argument("--prefix", required=True, help="the artifact name up to the shard's number")
    checking.add_argument("--shards", required=True, type=int, help="the number of shards")
    testing = commands.add_parser("self-test", help="the check against records it must refuse")
    testing.add_argument("case", nargs="?", help="one case alone")
    args = parser.parse_args(argv)
    if args.command == "check":
        return run_check(args)
    return run_self_test(args.case)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
