#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Drives a real Claude Code through kr and checks what a phone would get.

    scripts/claude-round.py path/to/kr [step ...]

Run it after a new version of Claude Code. It needs `claude` signed in, and uses a small model.
It plays both the phone (over the main process's socket) and the person at the desk (keys).
Everything kr keeps goes into a scratch folder.
"""
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
import zlib

MODEL = "haiku"
COMMAND = f"claude --model {MODEL} --permission-mode manual --setting-sources project,local --strict-mcp-config"


class Round:
    def __init__(self, kr):
        base = "/private/tmp" if os.path.isdir("/private/tmp") else "/tmp"
        self.scratch = tempfile.mkdtemp(prefix="kr-round-", dir=base)
        self.kr = shutil.copy(kr, os.path.join(self.scratch, "kr"))
        self.home = os.path.join(self.scratch, "home")
        self.folder = os.path.join(self.scratch, "project")
        zsh = os.path.join(self.scratch, "zsh")
        for folder in (self.home, self.folder, zsh):
            os.makedirs(folder)
        open(os.path.join(zsh, ".zshrc"), "w").write("PS1='$ '\n")
        subprocess.run(["git", "init", "-q", self.folder], check=True)
        user = os.path.expanduser("~")
        keep = ("HOME", "USER", "LOGNAME", "SHELL", "LANG")
        self.env = {name: os.environ[name] for name in keep if name in os.environ}
        self.env |= {
            "PATH": f"{user}/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
            "TERM": "xterm-256color",
            "KR_HOME": self.home,
            "ZDOTDIR": zsh,
            # Until the holder sets it for every session.
            "CLAUDE_CODE_PLUGIN_DIRS": os.path.join(self.home, "claude-plugin"),
        }
        self.main = None
        self.session = None

    # The main process

    def start_main(self):
        log = open(os.path.join(self.scratch, "main.log"), "a")
        self.main = subprocess.Popen([self.kr, "main"], env=self.env, stdout=log, stderr=log)
        self.wait("the main process", lambda: self.send({"to": "status"}), 10)

    def stop_main(self):
        self.main.terminate()
        self.main.wait(10)

    def send(self, message, extra=False):
        stream = socket.socket(socket.AF_UNIX)
        stream.settimeout(20)
        try:
            stream.connect(os.path.join(self.home, "run", "main"))
        except OSError:
            return None

        def exactly(count):
            data = b""
            while len(data) < count:
                piece = stream.recv(count - len(data))
                if not piece:
                    raise OSError("the main process hung up")
                data += piece
            return data

        def frame():
            return json.loads(exactly(struct.unpack(">I", exactly(4))[0]))

        frame()  # hello
        body = json.dumps(message).encode()
        stream.sendall(struct.pack(">I", len(body)) + body)
        reply = frame()
        if extra and reply.get("from") == "snapshot":
            reply["bytes"] = exactly(reply["len"])
        stream.close()
        return reply

    def call(self, **call):
        return self.send({"to": "call", "call": call})["got"]

    # What a phone sees

    def status(self):
        return self.send({"to": "status"})["status"]

    def info(self):
        for listed in self.status()["sessions"]:
            if listed["session"]["id"] == self.session:
                return listed["session"]
        return {}

    def state(self):
        return self.info().get("state", {}).get("is")

    def asks(self):
        return [ask for ask in self.status()["asks"] if ask["session"] == self.session]

    def items(self):
        got = self.call(do="older", session=self.session, before=2**62, limit=500)
        return got.get("items", [])

    def said_by_claude(self, after=0):
        return " ".join(i["what"]["text"] for i in self.items()
                        if i["what"]["is"] == "wrote" and i["place"] > after)

    def place(self):
        return max((item["place"] for item in self.items()), default=0)

    def screen(self):
        reply = self.send({"to": "snapshot", "session": self.session}, extra=True)
        text = reply.get("bytes", b"").decode("utf-8", "replace")
        return re.sub(r"\x1b(\[[0-9;?<>=]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\)|.)", " ", text)

    def answer(self, ask, **answer):
        return self.call(do="answer", ask=ask["id"], answer=answer)

    def say(self, text, when="queue", files=()):
        got = self.call(do="say", session=self.session, front=self.info()["front"], text=text,
                        files=list(files), when=when)
        check(got["got"] == "done", f"say: {got}")

    def desk(self, *keys):
        got = self.call(do="press", session=self.session, front=self.info()["front"],
                        keys=list(keys))
        check(got["got"] == "done", f"keys: {got}")

    def wait(self, what, found, seconds=60):
        end = time.time() + seconds
        while time.time() < end:
            result = found()
            if result:
                return result
            time.sleep(0.1)
        raise Failed(f"no {what} after {seconds}s")

    def ask_for(self, prompt, kind="permission"):
        self.say(prompt)
        ask = self.wait(f"{kind} ask", lambda: self.asks(), 90)[0]
        check(ask["what"]["is"] == kind, f"an ask of kind {kind}: {ask['what']}")
        return ask

    def finished(self, seconds=90):
        self.wait("end of the turn", lambda: self.state() in ("finished", "idle") and not self.asks(),
                  seconds)

    def exists(self, name):
        return os.path.exists(os.path.join(self.folder, name))

    def claude(self, more=""):
        """Types the command in the shell, as the person would."""
        self.desk(*(COMMAND + more), "enter")
        self.wait("Claude Code in front", lambda: self.info().get("app") == "claude", 30)
        end = time.time() + 20
        while time.time() < end:
            if "trustthisfolder" in "".join(self.screen().split()):
                time.sleep(0.5)
                self.desk("down")
                self.desk("enter")
                break
            if self.info().get("commands"):
                break
            time.sleep(0.3)
        self.wait("Claude Code to be ready", lambda: self.info().get("commands"), 30)
        time.sleep(1)


class Failed(Exception):
    pass


def check(truth, what):
    if not truth:
        raise Failed(what)


def red_square(path):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    rows = b"".join(b"\x00" + b"\xd0\x10\x10" * 64 for _ in range(64))
    with open(path, "wb") as file:
        file.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 64, 64, 8, 2, 0, 0, 0))
                   + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


# The steps, in order. Each leaves Claude Code waiting for the next message.

def start(r):
    r.start_main()
    got = r.call(do="start", folder=r.folder, window=False)
    check(got["got"] == "started", f"start: {got}")
    r.session = got["session"]
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    time.sleep(2)
    r.claude()
    check(r.state() == "idle", f"idle after the start, not {r.state()}")


def talk(r):
    mark = r.place()
    r.say("Reply with exactly the word PONG.\nNothing else.")
    r.wait("reply", lambda: "PONG" in r.said_by_claude(mark))
    r.finished()
    check(r.state() == "finished", f"finished, not {r.state()}")
    said = [i["what"]["text"] for i in r.items() if i["what"]["is"] == "said"]
    check(any("PONG" in text for text in said), f"what I said: {said}")


def allow(r):
    ask = r.ask_for("Run exactly this with Bash: touch allowed.txt")
    check("touch allowed.txt" in ask["what"]["detail"], ask["what"])
    check(r.state() == "needs_you", f"needs you, not {r.state()}")
    got = r.answer(ask, **{"is": "allow"})
    check(got["got"] == "done", f"allow: {got}")
    r.wait("file", lambda: r.exists("allowed.txt"), 20)
    r.finished()
    ran = [i["what"] for i in r.items() if i["what"]["is"] == "ran" and "allowed" in i["what"]["title"]]
    check(ran and ran[-1]["state"] == "good", f"the tool line: {ran}")


def deny(r):
    ask = r.ask_for("Run exactly this with Bash: touch denied.txt")
    got = r.answer(ask, **{"is": "deny"})
    check(got["got"] == "done", f"deny: {got}")
    r.finished()
    time.sleep(1)
    check(not r.exists("denied.txt"), "denied.txt must not exist")
    ran = [i["what"] for i in r.items() if i["what"]["is"] == "ran" and "denied" in i["what"]["title"]]
    check(ran and ran[-1]["state"] == "stopped" and not ran[-1].get("output"), f"the line: {ran}")


def deny_say(r):
    ask = r.ask_for("Run exactly this with Bash: touch wrong-name.txt")
    mark = r.place()
    got = r.answer(ask, **{"is": "deny", "say": "Do not run it. Reply with the word OKAY instead."})
    check(got["got"] == "done", f"deny with a sentence: {got}")
    r.wait("reply", lambda: "OKAY" in r.said_by_claude(mark))
    r.finished()
    check(not r.exists("wrong-name.txt"), "wrong-name.txt must not exist")


def desk_yes(r):
    ask = r.ask_for("Run exactly this with Bash: touch desk-yes.txt && sleep 8")
    time.sleep(1.5)
    began = time.time()
    r.desk("enter")
    r.wait("the ask to go", lambda: not r.asks(), 10)
    r.told = time.time() - began
    print(f"    the phone was told after {r.told:.2f}s")
    got = r.answer(ask, **{"is": "deny"})
    check(got["got"] == "no" and got["failure"]["why"] == "already_answered", f"too late: {got}")
    r.wait("file", lambda: r.exists("desk-yes.txt"), 20)
    r.finished()


def desk_no(r):
    r.ask_for("Run exactly this with Bash: touch desk-no.txt")
    time.sleep(1.5)
    began = time.time()
    r.desk("esc")
    r.wait("the ask to go", lambda: not r.asks(), 10)
    print(f"    the phone was told after {time.time() - began:.2f}s")
    r.wait("idle", lambda: r.state() == "idle", 15)
    check(not r.exists("desk-no.txt"), "desk-no.txt must not exist")


def question(r):
    prompt = ("Use the AskUserQuestion tool to ask me one question, 'Which pet?', with the choices "
              "Cat and Dog. Then reply with exactly what I answered.")
    ask = r.ask_for(prompt, "question")
    one = ask["what"]["questions"][0]
    mark = r.place()
    got = r.answer(ask, **{"is": "replies", "replies": [{"question": one["id"], "choices": ["Dog"]}]})
    check(got["got"] == "done", f"choice: {got}")
    r.wait("reply", lambda: "Dog" in r.said_by_claude(mark))
    r.finished()
    ask = r.ask_for(prompt, "question")
    one = ask["what"]["questions"][0]
    mark = r.place()
    got = r.answer(ask, **{"is": "replies",
                           "replies": [{"question": one["id"], "text": "A goldfish"}]})
    check(got["got"] == "done", f"free text: {got}")
    r.wait("reply", lambda: "goldfish" in r.said_by_claude(mark).lower())
    r.finished()


def plan(r):
    r.say("/plan")
    time.sleep(3)
    ask = r.ask_for("Plan to create plan.txt holding the word hi. Keep the plan to one line and "
                    "present it at once, without exploring.")
    check(ask["what"]["title"] == "Start on this plan?", ask["what"])
    got = r.answer(ask, **{"is": "allow", "always": "edits"})
    check(got["got"] == "done", f"approve: {got}")
    r.wait("file", lambda: r.exists("plan.txt"), 60)
    r.finished()
    check(any(i["what"]["is"] == "plan" for i in r.items()), "the plan in the conversation")


def interrupt(r):
    r.say("Run exactly this with Bash, in the foreground: sleep 45")
    sleeping = lambda: any(i["what"]["is"] == "ran" and i["what"]["state"] == "running"
                           for i in r.items())
    r.wait("the run", sleeping, 30)
    check(r.state() == "working", f"working, not {r.state()}")
    check(r.info().get("can_queue"), "can queue while it works")
    time.sleep(1)
    got = r.call(do="run", session=r.session, front=r.info()["front"], command="claude/stop")
    check(got["got"] == "done", f"stop: {got}")
    r.wait("idle", lambda: r.state() == "idle", 10)


def queue(r):
    ask = r.ask_for("Run exactly this with Bash: touch queue.txt && sleep 6 . Then reply with the word FIRST.")
    r.answer(ask, **{"is": "allow"})
    r.wait("working", lambda: r.state() == "working", 15)
    mark = r.place()
    r.say("After that, reply with the word SECOND.")
    r.wait("both replies", lambda: "SECOND" in r.said_by_claude(mark), 90)
    r.finished()
    mine = [i["what"] for i in r.items() if i["what"]["is"] == "said" and "SECOND" in i["what"]["text"]]
    check(len(mine) == 1 and not mine[0].get("queued"), f"my message once, not queued: {mine}")


def attach(r):
    path = os.path.join(r.scratch, "a red square.png")
    red_square(path)
    mark = r.place()
    r.say("What colour is the attached picture? Answer with one word.", files=[path])
    r.wait("reply", lambda: "red" in r.said_by_claude(mark).lower(), 90)
    r.finished()
    mine = [i["what"] for i in r.items() if i["what"]["is"] == "said" and i["place"] > mark]
    check(mine and "[Image" not in mine[0]["text"], f"my message: {mine}")
    check([f["name"] for f in mine[0].get("files", [])] == ["a red square.png"], f"its file: {mine}")


def restart(r):
    """The main process is replaced while Claude Code waits for an answer."""
    ask = r.ask_for("Run exactly this with Bash: touch restart.txt")
    before = [item["id"] for item in r.items()]
    time.sleep(1.5)
    r.stop_main()
    time.sleep(1)
    r.start_main()
    again = r.wait("the ask again", lambda: r.asks(), 30)[0]
    check(again["id"] == ask["id"], "the same ask")
    after = [item["id"] for item in r.items()]
    check(after[: len(before)] == before, "the same conversation in the same order")
    got = r.answer(again, **{"is": "allow"})
    check(got["got"] == "done", f"allow: {got}")
    r.wait("file", lambda: r.exists("restart.txt"), 20)
    r.finished()


def resume(r):
    before = [item["id"] for item in r.items()]
    r.say("/exit")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    time.sleep(1)
    r.claude(" --continue")
    time.sleep(2)
    after = [item["id"] for item in r.items()]
    check(len(after) == len(set(after)), "no item twice")
    check(after[: len(before)] == before, "the same items in the same order")


def quit(r):
    r.say("/exit")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    check(not r.asks(), "nothing waits")
    check(r.state() in ("idle", "finished"), r.state())


# `plan` leaves Claude Code accepting edits, so it comes after the steps that need it to ask.
STEPS = [start, talk, allow, deny, deny_say, desk_yes, desk_no, question, interrupt, queue,
         attach, restart, plan, resume, quit]


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    r = Round(sys.argv[1])
    wanted = sys.argv[2:]
    failed = []
    print(f"scratch folder: {r.scratch}")
    try:
        for step in STEPS:
            if wanted and step is not start and step.__name__ not in wanted:
                continue
            began = time.time()
            try:
                step(r)
                print(f"ok    {step.__name__} ({time.time() - began:.0f}s)", flush=True)
            except Failed as why:
                failed.append(step.__name__)
                print(f"FAIL  {step.__name__}: {why}", flush=True)
                tail = [line.rstrip() for line in r.screen().splitlines() if line.strip()][-14:]
                print(f"      state: {r.state()}", *tail, sep="\n      ")
                if step is start:
                    break
                # Clear whatever is open, so that the next step has a fair start.
                r.desk("esc")
                time.sleep(2)
    finally:
        if r.session and r.main and r.main.poll() is None:
            r.call(do="close", session=r.session)
        if r.main and r.main.poll() is None:
            r.stop_main()
    print("all good" if not failed else f"failed: {', '.join(failed)}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
