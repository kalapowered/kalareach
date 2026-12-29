# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""The App Store Connect half of testflight.sh.

testflight.py after-upload <version> <build> <what to test>   wait, add to the testers' group, ask for review
testflight.py check                                       read-only: what the above would see now
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import asc  # noqa: E402

APP = os.environ["APP_ID"]
GROUP = os.environ["TESTFLIGHT_GROUP"]


def say(text):
    print(time.strftime("%H:%M:%S"), text, flush=True)


def find_build(version, number):
    """A build number can come again with another version, so both are asked for."""
    found = asc.get(f"/v1/builds?filter[app]={APP}&filter[version]={number}"
                    f"&filter[preReleaseVersion.version]={version}&filter[preReleaseVersion.platform]=IOS")["data"]
    if len(found) > 1:
        raise SystemExit(f"Apple lists {len(found)} builds {version} ({number})")
    return found[0] if found else None


def in_group(build):
    return any(b["id"] == build for b in asc.every(f"/v1/betaGroups/{GROUP}/builds?limit=200&fields[builds]=version"))


def states(build):
    detail = asc.get(f"/v1/builds/{build}/buildBetaDetail")["data"]["attributes"]
    review = asc.get(f"/v1/builds/{build}/betaAppReviewSubmission").get("data")
    return detail.get("externalBuildState"), review and review["attributes"]["betaReviewState"]


def wait_until(what, minutes, probe, pause=30):
    end = time.time() + 60 * minutes
    while True:
        try:
            result = probe()
        except OSError as error:  # the network; the wait is long, so go on
            say(f"no answer: {error}")
            result = None
        if result:
            return result
        if time.time() > end:
            raise SystemExit(f"gave up after {minutes} minutes: {what}")
        time.sleep(pause)


def processed(version, number):
    build = find_build(version, number)
    state = build["attributes"]["processingState"] if build else "not listed yet"
    say(f"build {number}: {state}")
    if state in ("FAILED", "INVALID"):
        raise SystemExit("Apple's processing rejected the build: the account gets an e-mail that says why")
    return build["id"] if state == "VALID" else None


def what_to_test(build, text):
    have = asc.get(f"/v1/builds/{build}/betaBuildLocalizations")["data"]
    for item in have:
        status, body = asc.call("PATCH", f"/v1/betaBuildLocalizations/{item['id']}", {"data": {
            "type": "betaBuildLocalizations", "id": item["id"], "attributes": {"whatsNew": text}}})
        say(f"what to test ({item['attributes']['locale']}): {status} {asc.errors(body)}")
        if status != 200:
            raise SystemExit("Apple did not take the text for testers")
    if not have:
        status, body = asc.call("POST", "/v1/betaBuildLocalizations", {"data": {
            "type": "betaBuildLocalizations", "attributes": {"locale": "en-GB", "whatsNew": text},
            "relationships": {"build": {"data": {"type": "builds", "id": build}}}}})
        say(f"what to test (en-GB): {status} {asc.errors(body)}")
        if status != 201:
            raise SystemExit("Apple did not take the text for testers")


def add_to_group(build):
    """Right after processing, Apple can answer 404 here for several minutes: try both directions until the
    group lists the build."""
    if in_group(build):
        return True
    for path, kind, other in ((f"/v1/betaGroups/{GROUP}/relationships/builds", "builds", build),
                              (f"/v1/builds/{build}/relationships/betaGroups", "betaGroups", GROUP)):
        status, body = asc.call("POST", path, {"data": [{"type": kind, "id": other}]})
        say(f"add to the group: {status} {asc.errors(body)}")
        if status < 300:
            break
    return in_group(build)


def after_upload(version, number, text):
    build = wait_until("the build was not processed", 90, lambda: processed(version, number), 60)
    what_to_test(build, text)
    wait_until("the build is not in the testers' group", 20, lambda: add_to_group(build))
    say("the testers' group lists the build")
    _, review = states(build)
    if not review:
        status, body = asc.call("POST", "/v1/betaAppReviewSubmissions", {"data": {
            "type": "betaAppReviewSubmissions",
            "relationships": {"build": {"data": {"type": "builds", "id": build}}}}})
        say(f"beta review request: {status} {asc.errors(body)}")
        if status != 201:
            raise SystemExit("the review request was refused")

    def testing():
        state, review = states(build)
        say(f"external state {state}, review {review}")
        if state == "BETA_REJECTED" or review == "REJECTED":
            raise SystemExit("beta review rejected the build")
        return state == "IN_BETA_TESTING" and in_group(build)

    wait_until("beta review has not finished; run after-upload again later",
               int(os.environ.get("REVIEW_MINUTES", "90")), testing, 120)
    say(f"testers can install build {number}")


def check():
    group = asc.get(f"/v1/betaGroups/{GROUP}")["data"]["attributes"]
    print(f"group: {group['name']} (internal={group['isInternalGroup']})")
    latest = asc.get(f"/v1/builds?filter[app]={APP}&sort=-uploadedDate&limit=1")["data"]
    if latest:
        build, attributes = latest[0]["id"], latest[0]["attributes"]
        state, review = states(build)
        print(f"latest build {attributes['version']}: processing {attributes['processingState']}, external {state}, "
              f"review {review}, listed in the group {in_group(build)}")
    detail = asc.get(f"/v1/apps/{APP}/betaAppReviewDetail")["data"]["attributes"]
    print("review contact filled in:", all(detail.get(k) for k in ("contactFirstName", "contactEmail", "contactPhone")))
    print("next build number:", asc.next_build_number())


if __name__ == "__main__":
    if sys.argv[1:] == ["check"]:
        check()
    elif len(sys.argv) == 5 and sys.argv[1] == "after-upload":
        after_upload(sys.argv[2], sys.argv[3], sys.argv[4])
    else:
        raise SystemExit(__doc__)
