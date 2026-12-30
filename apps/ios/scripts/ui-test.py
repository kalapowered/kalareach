#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Runs UI tests of the app on a simulator made for them, each with the app newly installed.

    scripts/ui-test.py path/to/kr <folder given to ios-build.sh> <folder for the results> "<tests>"

A test is `Class/method`, or `Class` for all that it has; several have spaces between them. Each one
of `Real` gets a real `kr` of its own, which desk.py starts, and pairs by the code. The results are
the pictures and what Xcode and kr wrote. The environment says what the iPhone is like: KR_DEVICE is
its name in Xcode, KR_TEXT its text size as `simctl ui content_size` names it, KR_LOOK light or dark.
"""
import contextlib
import glob
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
DESK = "/private/tmp/kr-desk"
APP = "to.kala.reach"
DEVICE = os.environ.get("KR_DEVICE", "iPhone 17 Pro")
TEXT = os.environ.get("KR_TEXT", "large")
LOOK = os.environ.get("KR_LOOK", "light")


def simctl(*words, check=True):
    return subprocess.run(["xcrun", "simctl", *words], check=check, text=True,
                          stdout=subprocess.PIPE).stdout.strip()


def tests(wanted):
    """The tests that these names stand for, from the source."""
    found, name = [], None
    for path in sorted(glob.glob(os.path.join(HERE, "..", "UITests", "*.swift"))):
        with open(path, encoding="utf-8") as source:
            for line in source:
                if kind := re.match(r"(?:final )?(?:class|extension) (\w+)", line):
                    name = kind[1]
                elif test := re.match(r" +func (test\w+)\(\)", line):
                    found.append(f"{name}/{test[1]}")
    chosen = []
    for want in wanted.split():
        these = [test for test in found if want in (test, test.split("/")[0])]
        if not these:
            raise SystemExit(f"There is no test {want}. There are:\n  " + "\n  ".join(found))
        chosen += these
    return chosen


def new_iphone():
    """With the oldest iOS here that the app runs on."""
    def version(runtime):
        return [int(part) for part in runtime["version"].split(".")]
    runtimes = json.loads(simctl("list", "-j", "runtimes", "available"))["runtimes"]
    oldest = min((r for r in runtimes if r["platform"] == "iOS" and version(r)[0] >= 26), key=version)
    print(f"{DEVICE} with {oldest['name']}, {LOOK}, text {TEXT}", flush=True)
    iphone = simctl("create", "kr-ui-test", DEVICE, oldest["identifier"])
    simctl("boot", iphone)
    simctl("bootstatus", iphone)
    simctl("ui", iphone, "appearance", LOOK)
    simctl("ui", iphone, "content_size", TEXT)
    # The first time that the keyboard opens, it explains swiping in front of its keys.
    simctl("spawn", iphone, "defaults", "write", "com.apple.keyboard.preferences",
           "DidShowContinuousPathIntroduction", "-bool", "true")
    return iphone


@contextlib.contextmanager
def desk(kr, results):
    """The computer for one test, and what the test has to know about it."""
    shutil.rmtree(DESK, ignore_errors=True)
    with open(os.path.join(results, "desk.log"), "w") as log:
        running = subprocess.Popen([sys.executable, os.path.join(HERE, "desk.py"), kr], stdout=log, stderr=log)
    try:
        code = ""
        for _ in range(120):
            with contextlib.suppress(FileNotFoundError), open(os.path.join(DESK, "code")) as file:
                code = file.read()
            if code or running.poll() is not None:
                break
            time.sleep(0.5)
        if not code:
            raise RuntimeError("kr gave no code")
        with open(os.path.join(DESK, "folder")) as file:
            folder = file.read()
        name = subprocess.run(["scutil", "--get", "ComputerName"], check=True, text=True, stdout=subprocess.PIPE)
        yield {"KR_CODE": code, "KR_FOLDER": folder, "KR_MACHINE": name.stdout.strip()}
    finally:
        with contextlib.suppress(FileNotFoundError), open(os.path.join(DESK, "stop"), "w"):
            pass
        try:
            running.wait(40)
        except subprocess.TimeoutExpired:
            running.kill()
        for log in glob.glob(os.path.join(DESK, "**", "*.log"), recursive=True):
            shutil.copy(log, results)


def outcome(bundle):
    """How it went, and Xcode's words for what failed."""
    asked = subprocess.run(["xcrun", "xcresulttool", "get", "test-results", "summary", "--path", bundle],
                           text=True, capture_output=True)
    summary = json.loads(asked.stdout) if asked.returncode == 0 else {}
    if not summary.get("totalTestCount"):
        return "did not start", []
    went = {"Passed": "passed", "Skipped": "skipped"}.get(summary["result"], "failed")
    return went, [failure["failureText"] for failure in summary.get("testFailures", [])]


def pictures(bundle, results):
    """Under the names that the test gave them, and what Xcode adds when a test fails."""
    with tempfile.TemporaryDirectory() as temp:
        subprocess.run(["xcrun", "xcresulttool", "export", "attachments", "--path", bundle, "--output-path", temp],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        manifest = os.path.join(temp, "manifest.json")
        if not os.path.exists(manifest):
            return
        with open(manifest) as file:
            tests = json.load(file)
        for one in (one for test in tests for one in test["attachments"]):
            name = re.sub(r"_\d+_[0-9A-F-]{36}(?=\.|$)", "", one["suggestedHumanReadableName"]).replace("/", "-")
            if name.startswith("Synthesized Event"):
                continue
            stem, kind = os.path.splitext(name)
            again = 1
            while os.path.exists(os.path.join(results, name)):
                again += 1
                name = f"{stem} {again}{kind}"
            shutil.move(os.path.join(temp, one["exportedFileName"]), os.path.join(results, name))


def run(test, kr, runner, iphone, out):
    results = os.path.join(out, test.replace("/", "-"))
    os.makedirs(results)
    # The app's keys are in the keychain, which stays when the app goes.
    simctl("uninstall", iphone, APP, check=False)
    simctl("keychain", iphone, "reset")
    computer = desk(kr, results) if test.startswith("Real/") else contextlib.nullcontext({})
    with tempfile.TemporaryDirectory() as temp, computer as known:
        bundle = os.path.join(temp, "test.xcresult")
        known = {"KR_LOOK": LOOK, "KR_NO_AGENTS": "1", **known}
        with open(os.path.join(results, "xcodebuild.log"), "w") as log:
            with contextlib.suppress(subprocess.TimeoutExpired):
                subprocess.run(
                    ["xcodebuild", "test-without-building", "-xctestrun", runner, "-destination", f"id={iphone}",
                     f"-only-testing:KalaReachUITests/{test}", "-resultBundlePath", bundle,
                     "-collect-test-diagnostics", "never", "-test-timeouts-enabled", "YES",
                     "-default-test-execution-time-allowance", "600"],
                    env=os.environ | {f"TEST_RUNNER_{name}": value for name, value in known.items()},
                    stdout=log, stderr=log, timeout=900)
        went, why = outcome(bundle)
        pictures(bundle, results)
    return went, why


def main():
    kr, built, out, wanted = sys.argv[1:]
    chosen = tests(wanted)
    [runner] = glob.glob(os.path.join(built, "Build", "Products", "*.xctestrun"))
    iphone = new_iphone()
    all_went = []
    try:
        for test in chosen:
            started = time.monotonic()
            try:
                went, why = run(test, kr, runner, iphone, out)
            except RuntimeError as trouble:
                went, why = "did not start", [str(trouble)]
            all_went.append(went)
            line = f"{went}: {test}, {time.monotonic() - started:.0f} s"
            print("\n    ".join([line, *why]), flush=True)
            if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
                with open(summary, "a") as file:
                    file.write("\n".join([f"- {line}", *(f"  - {words}" for words in why), ""]))
    finally:
        simctl("shutdown", iphone, check=False)
        simctl("delete", iphone, check=False)
    # A test that was skipped shows nothing, so one that passed has to be there.
    return 0 if "passed" in all_went and set(all_went) <= {"passed", "skipped"} else 1


if __name__ == "__main__":
    sys.exit(main())
