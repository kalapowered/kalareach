#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Real pushes from end to end: a real Claude Code asks, `kr` sends through our server and Apple,
and the locked simulator answers with the app closed.

    scripts/push-round.py path/to/kr <simulator id> <built.xctestrun> [rounds]
    scripts/push-round.py path/to/kr <simulator id> <built.xctestrun> screen path/to/phone [times]
    scripts/push-round.py path/to/kr <simulator id> <built.xctestrun> finished

The first answers Allow and Deny in turn, the first of them on a long change, and prints a table of
times. The second chooses one of several answers, types a reply, and taps "Remove" when another phone
is paired; `phone` is the example of kr-core (`cargo build -p kr-core --example phone`). The third ends
a long turn with the phone's switch "When work finishes" on, and one with it off.

It needs `claude` signed in, a booted simulator, and the app and its tests built for it
(`xcodebuild build-for-testing`). Everything kr keeps goes into a scratch folder.
"""
import glob
import importlib.util
import json
import os
import plistlib
import random
import shutil
import socket
import statistics
import struct
import subprocess
import sys
import threading
import time

sys.dont_write_bytecode = True  # nothing is left in the repository
HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location(
    "claude_round", os.path.join(HERE, "..", "..", "..", "scripts", "claude-round.py"))
claude_round = importlib.util.module_from_spec(spec)
spec.loader.exec_module(claude_round)


class Pairing:
    """`kr pair` over the main process's socket: the code first, then who paired."""

    def __init__(self, home):
        self.stream = socket.socket(socket.AF_UNIX)
        self.stream.settimeout(240)
        self.stream.connect(os.path.join(home, "run", "main"))
        self.frame()  # hello
        body = json.dumps({"to": "pair"}).encode()
        self.stream.sendall(struct.pack(">I", len(body)) + body)

    def frame(self):
        def exactly(count):
            data = b""
            while len(data) < count:
                piece = self.stream.recv(count - len(data))
                if not piece:
                    raise OSError("the main process hung up")
                data += piece
            return data

        return json.loads(exactly(struct.unpack(">I", exactly(4))[0]))

    def news(self, wanted):
        while True:
            news = self.frame().get("news", {})
            if news.get("news") == wanted:
                return news
            if news.get("news") in ("trouble", "failed", "over"):
                raise claude_round.Failed(f"pairing: {news}")


def right(rows):
    return sum(1 for row in rows if row["right"] and not row["miss"])


def pictures(events, device):
    """Takes the pictures the test asks for."""
    taken = 0
    while True:
        with open(events) as file:
            asked = [line.split()[0] for line in file if line.startswith("picture-") and line.endswith("\n")]
        for word in asked[taken:]:
            path = f"/tmp/kr-push-{word.removeprefix('picture-')}"
            subprocess.run(["xcrun", "simctl", "io", device, "screenshot", "--type=png", path + ".part"],
                           check=False, capture_output=True)
            if os.path.exists(path + ".part"):
                os.replace(path + ".part", path + ".png")
        taken = len(asked)
        time.sleep(0.2)


def prose(length, seed):
    """German words with an emoji now and then, so that a note of them packs like real words."""
    words = ("Grüße Prüfung läuft über alle Dateien und Ordner damit nichts fehlt wenn die Änderung "
             "später zurückkommt Straße Köln Wörter zählen schön 🎉 heute früh genügt für jeden Lauf").split()
    pick = random.Random(seed)
    text = ""
    while len(text) < length:
        text += pick.choice(words) + " "
    return text[:length].rstrip()


def long_turn(r, device):
    """A turn of over 30 seconds ends, and the locked phone says so. Looked at by eye."""
    time.sleep(3)
    r.say("Run exactly this with Bash: sleep 40. Then reply with the word DONE.")
    # It still says "finished" from the round before until the message has arrived.
    r.wait("the long turn to start", lambda: r.state() != "finished", 60)
    end = time.time() + 150
    while time.time() < end:
        for ask in r.asks():
            r.answer(ask, **{"is": "allow"})
        if r.state() == "finished":
            break
        time.sleep(0.5)
    time.sleep(8)
    subprocess.run(["xcrun", "simctl", "io", device, "screenshot", "/tmp/kr-push-finished.png"], check=False)


def screen(r, watch, seen, phone, times):
    """The choice, the typed reply and "Remove", the test's order."""
    rows = []

    def done(kind, number, right):
        ends = [f"{what}-{kind}" for what in ("outcome", "missed", "no-buttons", "no-outcome")]
        watch(f"end of {kind} {number}", lambda: any(seen(end, number) for end in ends), 90)
        miss = next((end for end in ends[1:] if seen(end, number)), None)
        rows.append({"kind": kind, "round": number, "right": right and not miss, "miss": miss})
        print(rows[-1], flush=True)

    def question(kind, number, text, choices, expected):
        watch(f"locked phone for {kind} {number}", lambda: seen(f"ready-{kind}", number), 180)
        mark = r.place()
        r.say(f"Use the AskUserQuestion tool to ask me one question, '{text}', with the choices {choices}. "
              "Then reply with only the words I answered.")
        ask = watch(f"question {number}", lambda: [a for a in r.asks() if text in json.dumps(a)], 90)[0]

        def over():
            if any(seen(f"{miss}-{kind}", number) for miss in ("missed", "no-buttons")):
                r.answer(ask, **{"is": "deny"})
            return not any(a["id"] == ask["id"] for a in r.asks())

        watch(f"answer to {text}", over, 120)
        r.finished()
        done(kind, number, expected in r.said_by_claude(mark))

    for number in range(1, times + 1):
        choices = "Red, Green, Blue and Yellow"
        if number == times:
            # Long ones, to see that they can be read on their buttons.
            choices = ("'Green', 'Keep the colour scheme as it is', 'Ask the designer before any change' "
                       "and 'Wait until the next release is out'")
        question("choose", number, f"Which colour, number {number}?", choices, "Green")
    for number in range(1, times + 1):
        question("type", number, f"Which fruit {number}?", "Apple and Pear", f"Mango {number}")

    for number in range(1, times + 1):
        watch(f"locked phone for remove {number}", lambda: seen("ready-remove", number), 180)
        other = Pairing(r.home)
        code = other.news("code")["code"].replace("-", "")
        folder = os.path.join(r.scratch, f"other{number}")
        home = os.path.join(r.scratch, f"other{number}-home")
        os.makedirs(home)
        paired = subprocess.run([phone, folder, "pair", code], env={"HOME": home, "PATH": "/usr/bin:/bin"},
                                capture_output=True, text=True, timeout=90)
        claude_round.check(paired.returncode == 0, f"the other phone: {paired.stdout[-300:]}")
        other.news("paired")

        def removed():
            with open(os.path.join(r.home, "phones.json")) as file:
                return not any(p["name"] == "Test phone" for p in json.load(file)["phones"])

        watch(f"the other phone removed {number}", lambda: removed() or seen("no-buttons-remove", number)
              or seen("missed-remove", number), 120)
        done("remove", number, removed())
    for row in rows:
        print(row)
    good = sum(1 for row in rows if row["right"])
    print(f"{good} of {len(rows)} right; folder {r.scratch}")
    return good == 3 * times


def finished(r, watch, seen, events, words):
    """A long turn with "When work finishes" on, and one with it off. What asks comes both times."""

    def sent():
        with open(os.path.join(r.home, "kr.log")) as log:
            return log.read().count("went out")

    def tell(name):
        with open(events, "a") as file:
            file.write(f"{name} 0 {time.time()}\n")

    def quiet():
        with open(os.path.join(r.home, "phones.json")) as file:
            return any(phone.get("quiet") for phone in json.load(file)["phones"])

    rows = []
    for word, state in zip(words, ("on", "off")):
        if state == "off":
            watch("the switch to be off", lambda: seen("switched", 0), 90)
            watch("the machine to hear of it", quiet, 60)
            tell("told")
        watch(f"locked phone, switch {state}", lambda: seen(f"ready-{state}", 0), 120)
        r.say(f"Run exactly this with Bash: sleep 40. Then reply with only the word {word}.")
        ask = watch("the ask", r.asks, 90)[0]
        watch("the ask on the phone", lambda: seen(f"asked-{state}", 0) or seen(f"unasked-{state}", 0), 120)
        r.answer(ask, **{"is": "allow"})
        time.sleep(10)
        before = sent()
        r.finished(150)
        # Long enough for a push to arrive.
        time.sleep(30)
        pushed = sent() - before
        tell(f"ended-{state}")
        watch(f"end of the turn, switch {state}",
              lambda: seen(f"announced-{state}", 0) or seen(f"silent-{state}", 0), 60)
        asked, announced = bool(seen(f"asked-{state}", 0)), bool(seen(f"announced-{state}", 0))
        right_way = asked and announced == (state == "on") and (pushed > 0) == (state == "on")
        rows.append((state, asked, pushed, announced, right_way))
        print(f"switch {state}: the question came {asked}; pushes after the turn {pushed}; "
              f"'{word}' on the locked phone {announced}", flush=True)
    print(f"{sum(row[-1] for row in rows)} of 2 right; folder {r.scratch}")
    return len(rows) == 2 and all(row[-1] for row in rows)


def main():
    if len(sys.argv) < 4:
        raise SystemExit(__doc__)
    kr, device, built = sys.argv[1:4]
    on_screen = len(sys.argv) > 5 and sys.argv[4] == "screen"
    switch = len(sys.argv) > 4 and sys.argv[4] == "finished"
    words = ("PELICAN", "HERON")
    if on_screen:
        phone = sys.argv[5]
        times = int(sys.argv[6]) if len(sys.argv) > 6 else 3
    rounds = 0 if on_screen or switch else int(sys.argv[4]) if len(sys.argv) > 4 else 20
    # A simulator's push token is a development one. Apple refuses it from a build that says
    # otherwise, and then no push arrives and nothing says why.
    products = os.path.join(os.path.dirname(built), "*-iphonesimulator", "KalaReach.app", "Info.plist")
    for info in glob.glob(products):
        with open(info, "rb") as file:
            if plistlib.load(file).get("KRPushEnvironment") != "development":
                raise SystemExit("Build the app with APS_ENVIRONMENT=development.")
    r = claude_round.Round(kr)
    events = os.path.join(r.scratch, "events")
    open(events, "w").close()
    threading.Thread(target=pictures, args=(events, device), daemon=True).start()
    runner = None

    def seen(name, number):
        with open(events) as file:
            for line in file:
                parts = line.split()
                if parts[:2] == [name, str(number)]:
                    return float(parts[2])
        return None

    def watch(what, found, seconds):
        def both():
            result = found()
            if not result and runner.poll() is not None:
                raise claude_round.Failed(f"the runner stopped; see {r.scratch}/runner.log")
            return result

        return r.wait(what, both, seconds)

    rows = []
    try:
        r.start_main()
        pairing = Pairing(r.home)
        code = pairing.news("code")["code"]
        # A phone that was paired before shows no place to type a code.
        subprocess.run(["xcrun", "simctl", "uninstall", device, "to.kala.reach"], check=False)
        env = os.environ | {"TEST_RUNNER_KR_CODE": code.replace("-", ""), "TEST_RUNNER_KR_EVENTS": events,
                            "TEST_RUNNER_KR_ROUNDS": str(rounds)}
        test = "testAnswerFromTheLockScreen"
        if on_screen:
            env["TEST_RUNNER_KR_TIMES"] = str(times)
            test = "testChooseTypeAndRemove"
        if switch:
            env["TEST_RUNNER_KR_FINISHED"] = " ".join(words)
            test = "testFinishedSwitch"
        runner = subprocess.Popen(
            ["xcodebuild", "test-without-building", "-xctestrun", built, "-destination", f"id={device}",
             f"-only-testing:KalaReachUITests/PushRound/{test}"],
            env=env, stdout=open(os.path.join(r.scratch, "runner.log"), "w"), stderr=subprocess.STDOUT)
        pairing.news("paired")
        paired_at = time.time()

        def has_pass():
            with open(os.path.join(r.home, "phones.json")) as file:
                return '"pass"' in file.read()

        watch("pass for this machine from the phone", has_pass, 120)
        print(f"the machine has the phone's pass {time.time() - paired_at:.1f} s after pairing", flush=True)
        with open(events, "a") as file:
            file.write(f"passed 0 {time.time()}\n")
        got = r.call(do="start", folder=r.folder, window=False)
        claude_round.check(got["got"] == "started", f"start: {got}")
        r.session = got["session"]
        r.claude()

        if on_screen:
            phone = shutil.copy(phone, os.path.join(r.scratch, "phone"))
            all_right = screen(r, watch, seen, phone, times)
        if switch:
            all_right = finished(r, watch, seen, events, words)
        for number in range(1, rounds + 1):
            allow = number % 2 == 1
            watch(f"locked phone for round {number}", lambda: seen("ready", number), 180)
            name = f"r{number}.txt"
            asked_at = time.time()
            # KR_NOTES: what the rounds ask in turn, a command of so many characters or "60" lines.
            notes = [note for note in os.environ.get("KR_NOTES", "").split(",") if note]
            note = notes[(number - 1) % len(notes)] if notes else ""
            if note == "lines":
                lines = "\n".join(f"Zeile {i}: {prose(40, number * 100 + i)}" for i in range(1, 61))
                r.say(f"Use the Write tool once to create the file {name} with exactly these 60 lines. If "
                      f"it is refused just say so.\n{lines}")
            elif note:
                # The name first, so that the start of the words still says which round it is.
                r.say("Run exactly this with Bash, once, and if it is refused just say so: "
                      f"F={name}; echo \"{prose(int(note), number)}\" > \"$F\"")
            elif number == 1:
                # A long one: iOS keeps only the start of its words, and the buttons must still work.
                r.say(f"Use the Write tool once to create the file {name} with 30 lines, line N reading "
                      "'Grüße 🎉 für N'. If it is refused just say so.")
            else:
                # With percent signs, which a notification must show as they are.
                r.say(f"Run exactly this with Bash, once, and if it is refused just say so: date +%s > {name}")
            ask = watch(f"ask about {name}", lambda: [a for a in r.asks() if name in json.dumps(a)], 90)[0]
            ask_at = time.time()

            def over():
                if any(seen(miss, number) for miss in ("missed", "no-buttons")):
                    r.answer(ask, **{"is": "deny"})
                return not any(a["id"] == ask["id"] for a in r.asks())

            watch(f"answer for {name}", over, 100)
            answered_at = time.time()
            r.finished()
            ran = r.exists(name)
            watch(f"end of round {number}",
                  lambda: any(seen(end, number) for end in ("outcome", "no-outcome", "missed", "no-buttons")), 60)
            miss = next((what for what in ("missed", "no-buttons", "no-outcome") if seen(what, number)), None)
            rows.append({
                "round": number, "answer": "Allow" if allow else "Deny", "miss": miss,
                "right": ran == allow,
                "asked": ask_at - asked_at,
                "shown": seen("shown", number) and seen("shown", number) - ask_at,
                "tap": seen("tapped", number) and answered_at - seen("tapped", number),
                "outcome": seen("outcome", number) and seen("outcome", number) - seen("tapped", number),
            })
            print(rows[-1], flush=True)
        if rounds:
            long_turn(r, device)
    finally:
        if rounds:
            report(rows, rounds, r)
        if runner:
            try:
                runner.wait(60)
            except subprocess.TimeoutExpired:
                runner.terminate()
        if r.session:
            r.call(do="close", session=r.session)
            time.sleep(2)
        r.stop_main()
    if ((on_screen or switch) and not all_right) or right(rows) != rounds:
        raise SystemExit(1)


def report(rows, rounds, r):
    def cell(value):
        return "-" if value is None else f"{value:.1f}"

    print("\n| Round | Answer | Ask after message | On the lock screen | Answer at kr | Outcome shown | Right | Miss |")
    print("|---|---|---|---|---|---|---|---|")
    for row in rows:
        print(f"| {row['round']} | {row['answer']} | {cell(row['asked'])} | {cell(row['shown'])} | {cell(row['tap'])} "
              f"| {cell(row['outcome'])} | {'yes' if row['right'] else 'NO'} | {row['miss'] or ''} |")
    for key, label in (("shown", "ask to lock screen"), ("tap", "tap to answer at kr"), ("outcome", "tap to outcome")):
        values = [row[key] for row in rows if row[key] is not None]
        if values:
            print(f"{label}: median {statistics.median(values):.1f} s, slowest {max(values):.1f} s")
    good = right(rows)
    try:
        with open(os.path.join(r.home, "kr.log")) as log:
            sent = sum(1 for line in log if "went out" in line)
    except OSError:
        sent = 0
    print(f"{good} of {rounds} rounds right; {sent} pushes accepted by the server; folder {r.scratch}")


if __name__ == "__main__":
    main()
