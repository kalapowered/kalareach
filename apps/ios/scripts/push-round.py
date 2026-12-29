#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Real pushes from end to end: a real Claude Code asks, `kr` sends through our server and Apple,
and the locked simulator answers Allow and Deny in turn with the app closed. Prints a table of times.

    scripts/push-round.py path/to/kr <simulator id> <built.xctestrun> [rounds]

It needs `claude` signed in, a booted simulator, and the app and its tests built for it
(`xcodebuild build-for-testing`). Everything kr keeps goes into a scratch folder.
"""
import importlib.util
import json
import os
import socket
import statistics
import struct
import subprocess
import sys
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


def main():
    if len(sys.argv) < 4:
        raise SystemExit(__doc__)
    kr, device, built = sys.argv[1:4]
    rounds = int(sys.argv[4]) if len(sys.argv) > 4 else 20
    r = claude_round.Round(kr)
    events = os.path.join(r.scratch, "events")
    open(events, "w").close()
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
        runner = subprocess.Popen(
            ["xcodebuild", "test-without-building", "-xctestrun", built, "-destination", f"id={device}",
             "-only-testing:KalaReachUITests/PushRound"],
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

        for number in range(1, rounds + 1):
            allow = number % 2 == 1
            watch(f"locked phone for round {number}", lambda: seen("ready", number), 180)
            name = f"r{number}.txt"
            asked_at = time.time()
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
        long_turn(r, device)
    finally:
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
    if right(rows) != rounds:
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
