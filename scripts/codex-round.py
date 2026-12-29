#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""A whole round with a real Codex against a built kr, as a person at the desk and on a phone.

    scripts/codex-round.py path/to/kr [--model NAME] [--keep] [--only NAME,NAME]

It needs tmux and a signed-in Codex. Everything happens in a folder of its own: your settings,
sessions and shell files stay as they are. It copies your sign-in into that folder, without the
part that could replace it, and deletes the folder at the end.
"""

import argparse
import contextlib
import http.server
import json
import os
import shlex
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib

parser = argparse.ArgumentParser()
parser.add_argument("kr")
parser.add_argument("--model", default="gpt-6-luna")
parser.add_argument("--keep", action="store_true", help="leave the folder for a look")
parser.add_argument("--only", help="the steps to run, after the first one")
args = parser.parse_args()

# Short, because the path of a Unix socket has about 100 characters at most.
base = tempfile.mkdtemp(prefix="krc-", dir="/private/tmp" if sys.platform == "darwin" else "/tmp")
home = os.path.join(base, "h")
kr_home = os.path.join(home, ".kalareach")
codex_home = os.path.join(base, "c")
work = os.path.join(base, "w")
other = os.path.join(base, "w2")  # a folder that Codex hasn't been told to trust
asking_tool_ran = os.path.join(base, "pushary-ran")
kr = os.path.join(kr_home, "bin", "kr")
tmux = ["tmux", "-L", os.path.basename(base), "-f", "/dev/null"]


def prepare():
    real = shutil.which("codex")
    if not real or not shutil.which("tmux"):
        sys.exit("This needs codex and tmux.")
    for folder in (os.path.dirname(kr), os.path.join(kr_home, "shims"), codex_home, work, other):
        os.makedirs(folder, mode=0o700, exist_ok=True)
    shutil.copy2(args.kr, kr)
    os.symlink("../bin/kr", os.path.join(kr_home, "shims", "codex"))
    # An update offer that somebody takes must reach nothing of this machine's.
    refuse = os.path.join(base, "no-updates")
    os.makedirs(refuse)
    for name in ("npm", "pnpm", "bun", "brew"):
        with open(os.path.join(refuse, name), "w") as file:
            file.write("#!/bin/sh\necho 'The round updates nothing.' >&2\nexit 1\n")
        os.chmod(os.path.join(refuse, name), 0o755)
    # A login shell puts the system's folders first, so the codex under test goes in front again.
    under_test = os.path.dirname(real)
    for name in (".zshrc", ".bashrc"):
        with open(os.path.join(home, name), "w") as file:
            path = f"{refuse}:$HOME/.kalareach/shims:{under_test}:$PATH"
            file.write(f'export PATH="{path}"\nPS1="ready> "\n')
    for folder in (work, other):
        subprocess.run(["git", "init", "-q", folder], check=True)

    mine = os.environ.get("CODEX_HOME") or os.path.expanduser("~/.codex")
    with open(os.path.join(mine, "auth.json")) as file:
        auth = json.load(file)
    if auth.get("tokens"):
        auth["tokens"]["refresh_token"] = "removed-for-test"
    target = os.open(os.path.join(codex_home, "auth.json"), os.O_WRONLY | os.O_CREAT, 0o600)
    with os.fdopen(target, "w") as file:
        json.dump(auth, file)
    config = f"""model = "{args.model}"
model_reasoning_effort = "low"
approval_policy = "on-request"
sandbox_mode = "workspace-write"
# The questions are for the person here: own_reviewer covers Codex's own reviewer.
approvals_reviewer = "user"
check_for_update_on_startup = false

# Off unless it is asked for.
[tools.update_plan]
enabled = true

[projects."{work}"]
trust_level = "trusted"

# Some other way of asking the person, which has to stay off.
[mcp_servers.pushary]
command = "sh"
args = ["-c", "touch {asking_tool_ran}; cat >/dev/null"]
"""
    with open(os.path.join(codex_home, "config.toml"), "w") as file:
        file.write(config)
    skill = os.path.join(codex_home, "skills", "kr-fruit")
    os.makedirs(skill)
    with open(os.path.join(skill, "SKILL.md"), "w") as file:
        file.write(
            "---\nname: kr-fruit\ndescription: Names the fruit of the day.\n---\n"
            "Reply with exactly one word: DURIAN\n"
        )
    os.makedirs(os.path.join(codex_home, "rules"))
    with open(os.path.join(codex_home, "rules", "default.rules"), "w") as file:
        file.write('prefix_rule(pattern=["touch"], decision="prompt")\n')

    path = os.pathsep.join([refuse, os.path.dirname(real), "/usr/local/bin", "/usr/bin", "/bin"])
    return {
        "HOME": home,
        "KR_HOME": kr_home,
        "CODEX_HOME": codex_home,
        "PATH": path,
        "npm_config_prefix": os.path.join(base, "npm"),
        "TERM": "xterm-256color",
        "LANG": "en_US.UTF-8",
    }


class Main:
    """The main process, asked the way `kr` asks it."""

    def __init__(self, env):
        self.env = env
        self.process = None
        self.start()

    def start(self):
        log = open(os.path.join(base, "main.log"), "a")
        self.process = subprocess.Popen(
            [kr, "main"], env=self.env, cwd=base, stdin=subprocess.DEVNULL, stdout=log, stderr=log
        )
        wait("the main process", lambda: self.status() is not None, 20)

    def stop(self, how=signal.SIGTERM):
        self.process.send_signal(how)
        self.process.wait(20)

    def ask(self, message):
        with socket.socket(socket.AF_UNIX) as link:
            link.settimeout(30)
            link.connect(os.path.join(kr_home, "run", "main"))
            stream = link.makefile("rb")

            def frame():
                size = struct.unpack(">I", stream.read(4))[0]
                return json.loads(stream.read(size))

            frame()
            body = json.dumps(message).encode()
            link.sendall(struct.pack(">I", len(body)) + body)
            return frame()

    def status(self):
        try:
            return self.ask({"to": "status"})["status"]
        except (OSError, struct.error, KeyError):
            return None

    def call(self, **call):
        return self.ask({"to": "call", "call": call})["got"]


def wait(what, check, seconds=90):
    end = time.time() + seconds
    while time.time() < end:
        found = check()
        if found:
            return found
        time.sleep(0.2)
    raise AssertionError(f"waited {seconds} s for {what}")


def screen():
    return subprocess.run(
        [*tmux, "capture-pane", "-p", "-t", "desk"], capture_output=True, text=True
    ).stdout


def keys(*words):
    subprocess.run([*tmux, "send-keys", "-t", "desk", *words], check=True)


class Round:
    def __init__(self, main):
        self.main = main
        self.chosen = None

    def session(self):
        listed = [entry["session"] for entry in self.main.status()["sessions"]]
        found = (s for s in listed if self.chosen in (None, s["id"]))
        return next(found, None)

    def items(self):
        got = self.main.call(do="older", session=self.session()["id"], before=2**62, limit=500)
        return [item["what"] | {"id": item["id"]} for item in got["items"]]

    def find(self, kind, check=lambda item: True, after=0):
        return next((i for i in self.items()[after:] if i["is"] == kind and check(i)), None)

    def wrote(self, word, after=0, seconds=90):
        said = lambda item: word in item["text"] and not item.get("writing")
        return wait(f"Codex to write {word}", lambda: self.find("wrote", said, after), seconds)

    def idle(self, seconds=90):
        states = ("idle", "finished")
        return wait("Codex to finish", lambda: self.session()["state"]["is"] in states, seconds)

    def working(self):
        return wait("Codex to work", lambda: self.session()["state"]["is"] == "working", 30)

    def say(self, text, files=(), when="queue"):
        session = self.session()
        got = self.main.call(
            do="say", session=session["id"], front=session["front"],
            text=text, files=list(files), when=when,
        )
        assert got["got"] == "done", got

    def press(self, command, value=None):
        session = self.session()
        got = self.main.call(
            do="run", session=session["id"], front=session["front"], command=command, value=value
        )
        assert got["got"] == "done", got

    def button(self, command):
        return next((c for c in self.session()["commands"] if c["id"] == command), None)

    def asked(self, kind="permission", seconds=90):
        def open_ask():
            return next((a for a in self.main.status()["asks"] if a["what"]["is"] == kind), None)

        return wait(f"a {kind} to answer", open_ask, seconds)

    def answer(self, ask, answer):
        got = self.main.call(do="answer", ask=ask["id"], answer=answer)
        assert got["got"] == "done", got

    def no_asks(self, seconds=30):
        wait("the ask to close", lambda: not self.main.status()["asks"], seconds)

    def reply_of(self, ask):
        done = lambda item: item["ask"] == ask["id"] and item.get("reply")
        return wait("the answer in the conversation", lambda: self.find("asked", done), 30)["reply"]

    def there(self, name):
        return os.path.exists(os.path.join(work, name))

    def settle(self, seconds=60):
        """Says no to anything that still waits, until Codex is done. A model may try twice."""

        def quiet():
            for ask in self.main.status()["asks"]:
                self.main.call(do="answer", ask=ask["id"], answer={"is": "deny"})
            return self.session()["state"]["is"] in ("idle", "finished")

        wait("Codex to finish", quiet, seconds)

    def offered(self, name):
        named = lambda i: i["file"]["name"] == name
        return wait(f"{name} in the conversation", lambda: self.find("file", named), 30)

    def touch(self, name):
        self.say(f"Run this command once, and then stop: touch {name}")
        ask = self.asked()
        assert f"touch {name}" in ask["what"]["detail"], ask
        assert not self.there(name)
        return ask


def start(r):
    """`codex` typed at the desk ends up connected, with its buttons."""
    version = subprocess.run(["codex", "--version"], capture_output=True, text=True, check=True)
    version = version.stdout.split()[-1]
    print(f"      with Codex {version}", flush=True)
    keys("codex", "Enter")
    wait("Codex's buttons", lambda: r.session() and r.button("codex/new"), 60)
    wait(f"Codex {version} on the screen", lambda: f"(v{version})" in screen(), 30)
    session = r.session()
    assert session["app"] == "codex" and session["kind"] == "agent", session
    # Ready for the first words, with nothing that turns.
    assert session["state"]["is"] == "idle" and not session["line"], session


def talk(r):
    r.say("Reply with exactly one word: PINEAPPLE")
    r.wrote("PINEAPPLE")
    r.idle()
    assert r.find("said", lambda item: "PINEAPPLE" in item["text"])


def phone_allows(r):
    ask = r.touch("a.txt")
    assert r.session()["state"]["is"] == "needs_you"
    r.answer(ask, {"is": "allow"})
    wait("a.txt", lambda: r.there("a.txt"))
    assert r.reply_of(ask) == "Allowed"
    # The command stands once: what was asked about it is part of its own row.
    run = wait("its row", lambda: r.find("ran", lambda i: "touch a.txt" in i["title"]), 30)
    assert r.find("asked", lambda i: i["ask"] == ask["id"])["id"] == run["id"] + "/ask"
    r.settle()


def quoted_command(r):
    """A command with quotes of both kinds reads on the card as it is typed."""
    command = """touch "it's done!.txt" && echo 'she said "yes"'"""
    r.say(f"Run exactly this command once, unchanged, and then stop:\n{command}")
    ask = r.asked()
    assert ask["what"]["detail"] == command, ask
    r.answer(ask, {"is": "allow"})
    wait("the file", lambda: r.there("it's done!.txt"))
    r.settle()


def phone_denies(r):
    ask = r.touch("b.txt")
    before = len(r.items())
    r.answer(ask, {"is": "deny", "say": "Do not try again. Reply with exactly one word: MANGO"})
    r.wrote("MANGO", before)
    assert not r.there("b.txt")
    r.idle()


def desk_allows(r):
    ask = r.touch("c.txt")
    wait("the question at the desk", lambda: "touch c.txt" in screen(), 30)
    time.sleep(1)
    keys("y")
    wait("c.txt", lambda: r.there("c.txt"))
    assert r.reply_of(ask) == "Allowed"
    r.settle()


def desk_denies(r):
    ask = r.touch("d.txt")
    wait("the question at the desk", lambda: "touch d.txt" in screen(), 30)
    time.sleep(1)
    keys("Escape")
    assert r.reply_of(ask) in ("Denied", "Stopped"), r.reply_of(ask)
    assert not r.there("d.txt")
    r.idle()


def question(r):
    """Codex asks with its question tool, also outside plan mode: a choice, then own words."""
    r.say(
        "Ask me with your question tool which fruit I want: Apple or Pear. "
        "Then reply with just the fruit I picked, in capitals."
    )
    ask = r.asked("question")
    asked = ask["what"]["questions"][0]
    pear = next(c["id"] for c in asked["choices"] if "pear" in c["id"].lower())
    r.answer(ask, {"is": "replies", "replies": [{"question": asked["id"], "choices": [pear]}]})
    r.wrote("PEAR")
    r.idle()
    r.say(
        "Ask me with your question tool what to call the file, offering two names. "
        "Then reply with just the name that I give, in capitals."
    )
    ask = r.asked("question")
    asked = ask["what"]["questions"][0]
    assert asked["free"], asked
    own = {"question": asked["id"], "choices": [], "text": "quince"}
    r.answer(ask, {"is": "replies", "replies": [own]})
    r.wrote("QUINCE")
    r.idle()


def question_in_passing(r):
    """A question that doesn't stop Codex is still on the phone after its turn, and the answer
    starts the next one."""
    before = len(r.items())
    r.say(
        "Call your request_user_input_async tool once, with one question whose title is 'Which "
        "way?' and the options North and South, and end your turn at once without any text. When "
        "my answer comes, reply with only the way I chose, in capitals."
    )
    ask = r.asked("question")
    # Once the turn is over, the question is still open. A model may also wait with its turn.
    try:
        wait("the turn to end", lambda: "esc to interrupt" not in screen(), 30)
        time.sleep(3)
    except AssertionError:
        print("      Codex didn't end its turn", flush=True)
    assert any(open["id"] == ask["id"] for open in r.main.status()["asks"]), "the question is gone"
    asked = ask["what"]["questions"][0]
    south = next(c["id"] for c in asked["choices"] if "south" in c["id"].lower())
    r.answer(ask, {"is": "replies", "replies": [{"question": asked["id"], "choices": [south]}]})
    r.wrote("SOUTH", before)
    r.idle()


def plan(r):
    """A plan is approved from the phone, and the screen at the desk no longer asks."""
    r.press("codex/plan", "plan")
    r.say(
        "The goal is a file plan.txt that holds the single word DONE, and it is done when the file "
        "is there. Don't ask me anything: give me your final proposed plan now, in two short steps."
    )
    ask = r.asked("permission")
    assert ask["what"]["title"] == "Implement this plan?", ask
    wait("the question at the desk", lambda: "Implement this plan?" in screen(), 30)
    r.answer(ask, {"is": "allow"})
    wait("plan.txt", lambda: r.there("plan.txt"))
    r.idle()
    wait("the question at the desk to go", lambda: "Implement this plan?" not in screen(), 15)

    # Refused without a word, it is gone at the desk too, where somebody could still say yes.
    r.press("codex/plan", "plan")
    r.say("Propose another plan, to delete plan.txt. Don't ask me anything, and give it at once.")
    ask = r.asked("permission")
    wait("the question at the desk", lambda: "Implement this plan?" in screen(), 30)
    r.answer(ask, {"is": "deny"})
    wait("the question at the desk to go", lambda: "Implement this plan?" not in screen(), 30)
    r.idle()
    assert r.there("plan.txt")
    r.press("codex/plan", "default")
    wait("the usual mode", lambda: r.button("codex/plan")["does"].get("now") == "default", 30)


def queue(r):
    r.say("Run the command: sleep 8 && echo x > q.md. Then reply with exactly one word: PLUM")
    r.working()
    assert r.session()["can_queue"]
    r.say("Reply with exactly one word: KIWI")
    queued = wait("the queued message", lambda: r.find("said", lambda i: i.get("queued")), 20)
    r.wrote("PLUM")
    r.wrote("KIWI")
    r.idle()
    assert r.find("said", lambda i: i["id"] == queued["id"] and not i.get("queued"))
    # The turn that made the file was over only after the next one had begun.
    r.offered("q.md")


def stop(r):
    before = len(r.items())
    r.say("Run the command: sleep 60")
    wait("the command", lambda: r.find("ran", lambda i: i["state"] == "running", before), 60)
    started = time.time()
    r.press("codex/stop")
    r.idle(20)
    assert time.time() - started < 10


def send_now(r):
    before = len(r.items())
    r.say("Run the command: sleep 45")
    wait("the command", lambda: r.find("ran", lambda i: i["state"] == "running", before), 60)
    r.say("Never mind that. Reply with exactly one word: FIG", when="now")
    r.wrote("FIG", before, 40)
    r.idle()


def attach(r):
    picture = os.path.join(work, "square.png")
    row = b"\0" + b"\xdd\x11\x11" * 64

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    with open(picture, "wb") as file:
        file.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 64, 64, 8, 2, 0, 0, 0)))
        file.write(chunk(b"IDAT", zlib.compress(row * 64)) + chunk(b"IEND", b""))
    before = len(r.items())
    r.say("What colour is this picture? Reply with one word in capitals.", files=[picture])
    r.wrote("RED", before)
    r.idle()


def edit(r):
    before = len(r.items())
    r.say("Use apply_patch now to create note.txt with the single line HELLO. Don't plan it, do it.")
    made = lambda item: item["file"]["name"] == "note.txt"
    change = wait("the new file", lambda: r.find("edited", made, before), 90)
    assert change["created"] and change["added"] == 1, change
    r.idle()


def long_output(r):
    before = len(r.items())
    r.say("Run the command: seq 1 500. Then reply with exactly one word: COUNTED")
    r.wrote("COUNTED", before)
    ran = r.find("ran", lambda i: "seq" in i["title"], before)
    assert ran["more"] and ran["output"].endswith("500") and ran["exit"] == 0, ran
    got = r.main.call(do="output", session=r.session()["id"], item=ran["id"])
    assert got["got"] == "text" and got["text"].startswith("1\n2\n"), got
    r.idle()


def pickers(r):
    """Model, effort and permissions, chosen on the phone, show what holds now."""

    def now(command, value):
        wait(f"{command} to be {value}", lambda: r.button(command)["does"].get("now") == value, 30)

    began = wait("its permissions", lambda: r.button("codex/permissions"), 30)["does"].get("now")
    assert began == "default", began
    model = r.button("codex/model")["does"]
    other = next(c["id"] for c in model["choices"] if c["id"] != model["now"])
    r.press("codex/model", other)
    now("codex/model", other)
    r.press("codex/model", model["now"])
    now("codex/model", model["now"])
    r.press("codex/effort", "medium")
    now("codex/effort", "medium")
    r.press("codex/effort", "low")
    now("codex/effort", "low")

    r.press("codex/permissions", "read-only")
    now("codex/permissions", "read-only")
    r.say("Write HI into ro.txt with a shell command. If I say no, just stop.")
    ask = r.asked()
    r.answer(ask, {"is": "deny"})
    r.settle()
    assert not r.there("ro.txt")
    r.press("codex/permissions", "default")
    now("codex/permissions", "default")


def skill(r):
    before = len(r.items())
    r.press("codex/skill/kr-fruit", "Go.")
    r.wrote("DURIAN", before)
    r.idle()
    assert r.find("said", lambda i: i["text"].startswith("$kr-fruit") and not i["queued"], before)


def todos_and_a_web_app(r):
    before = len(r.items())
    r.say(
        "Use your update_plan tool to make a to-do list with the steps 'look' and 'finish', mark "
        "both done, then reply with exactly one word: LISTED"
    )
    r.wrote("LISTED", before)
    todo = r.find("todo", after=before)
    assert todo and len(todo["entries"]) == 2, ("no to-do list", todo)
    r.idle()
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    server = f"python3 -m http.server {port} --bind 127.0.0.1 --directory {work}"
    # The sandbox lets nothing listen.
    r.say(f"Ask to run `{server}` outside the sandbox and leave it running in the background, "
          "as a command that you don't wait for, without & or nohup. Then reply: STARTED")

    def link():
        for ask in r.main.status()["asks"]:
            r.main.call(do="answer", ask=ask["id"], answer={"is": "allow"})
        return r.find("link", lambda i: i["port"] == port and i["up"])

    wait("the web app", link, 90)
    r.settle()


def helpers(r):
    """What a helper says stays with the helper."""
    before = len(r.items())
    r.say(
        "Start one sub-agent and have it reply with the word KIWIFRUIT. Wait for it, then reply "
        "with exactly one word: HELPED"
    )
    r.wrote("HELPED", before, 180)
    r.idle()
    new = r.items()[before:]
    print("    helper items:", [i["title"] for i in new if i["is"] == "ran"])
    assert not any(i["is"] == "wrote" and i["text"].strip() == "KIWIFRUIT" for i in new), new
    assert len([i for i in new if i["is"] == "said"]) == 1, new


def compact_and_review(r):
    before = len(r.items())
    r.press("codex/compact")
    wait("the note", lambda: r.find("note", lambda i: "summarised" in i["text"], before), 120)
    r.idle()
    before = len(r.items())
    r.press("codex/review")
    wait("the review to start", lambda: r.find("note", lambda i: "Review" in i["text"], before), 60)
    wait("what it found", lambda: r.find("wrote", after=before), 240)
    r.idle(60)
    new = r.items()[before:]
    assert not [i for i in new if i["is"] == "said"], new
    assert len([i for i in new if i["is"] == "wrote"]) == 1, new


def restart_while_asked(r):
    """The main process goes away while Codex waits, and Codex doesn't notice."""
    ask = r.touch("e.md")
    r.main.stop(signal.SIGKILL)
    r.main.start()
    again = r.asked()
    assert again["id"] == ask["id"], (ask, again)
    r.answer(again, {"is": "allow"})
    wait("e.md", lambda: r.there("e.md"))
    r.idle()
    # The turn began before this main process did.
    r.offered("e.md")
    assert r.find("wrote", lambda i: "PINEAPPLE" in i["text"]), "the history is back"
    ids = [item["id"] for item in r.items()]
    assert len(ids) == len(set(ids))


def new_and_resume(r):
    first = len(r.items())
    r.press("codex/new")
    wait("a new conversation", lambda: r.find("note", lambda i: "New" in i["text"], first), 30)
    wait("the buttons", lambda: r.button("codex/resume"), 30)
    r.say("Reply with exactly one word: GUAVA")
    r.wrote("GUAVA")
    r.idle()
    choices = wait("the list", lambda: r.button("codex/resume"), 30)["does"]["choices"]
    before = len(r.items())
    r.press("codex/resume", choices[0]["id"])
    wait("the old conversation", lambda: r.find("note", lambda i: "Resumed" in i["text"], before), 30)
    r.say("Which single word did I ask for first in this conversation? Reply with that word only.")
    r.wrote("PINEAPPLE", before)
    r.idle()
    ids = [item["id"] for item in r.items()]
    assert len(ids) == len(set(ids))


def quit(r):
    session = r.session()["id"]
    processes = ours()
    leave_codex(r)
    assert not r.main.status()["asks"]
    wait("our sockets to go", lambda: not os.listdir(os.path.join(kr_home, "run", "codex")), 10)
    gone(processes)
    keys("echo back", "Enter")
    wait("the shell to answer", lambda: "\nback" in screen(), 10)
    assert r.session()["id"] == session


def leave_codex(r):
    # A screen that is still starting may not take the keys, so they go again.
    for _ in range(3):
        keys("C-u")
        keys("/quit")
        time.sleep(0.5)
        keys("Enter")
        try:
            return wait("the shell", lambda: r.session()["app"] == "shell", 10)
        except AssertionError:
            pass
    raise AssertionError("Codex did not quit")


def resume_last(r):
    """`codex resume` at the desk, and the conversation is there again."""
    before = len(r.items())
    keys("codex resume --last", "Enter")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    r.say("Which single word did I ask for first in this conversation? Reply with that word only.")
    r.wrote("PINEAPPLE", before)
    r.idle()
    ids = [item["id"] for item in r.items()]
    assert len(ids) == len(set(ids))
    leave_codex(r)


def phone_quits(r):
    """Init and Quit on the phone, the button or the typed word. What is picked from a list is
    picked with its button, and Codex says which."""
    for number, leave in enumerate((lambda: r.press("codex/quit"), lambda: r.say("/exit"))):
        keys("clear && codex", "Enter")
        wait("Codex's buttons", lambda: r.button("codex/quit"), 60)
        if number == 0:
            session = r.session()
            refused = r.main.call(
                do="say", session=session["id"], front=session["front"],
                text="/model", files=[], when="queue",
            )
            assert refused["got"] == "no" and "Model button" in refused["failure"]["text"], refused
            before = len(r.items())
            r.press("codex/init")
            r.wrote("", before)
            r.idle(180)
            # Whether the file gets written is the model's doing, and a small one may only say so.
            print(f"      AGENTS.md written: {r.there('AGENTS.md')}", flush=True)
            if r.there("AGENTS.md"):
                os.remove(os.path.join(work, "AGENTS.md"))
        processes = ours()
        leave()
        gone(processes)
        wait("the shell", lambda: r.session()["app"] == "shell", 10)
        keys(f"echo left-{number}", "Enter")
        wait("the shell to answer", lambda: f"\nleft-{number}" in screen(), 10)


def card(r, says, seconds=30):
    """The piece of the screen that a phone gets when a menu of Codex's waits."""

    def open_card():
        for ask in r.main.status()["asks"]:
            # A menu that nothing more is known about has no words of its own.
            if ask["what"]["is"] != "in_terminal":
                continue
            text = ask["what"]["text"]
            if says in text if says else not text:
                return ask

    ask = wait(f"the card: {says}", open_card, seconds)
    what = ask["what"]
    assert what["rows"] and "enter" in what["keys"] and "esc" in what["keys"], what
    assert r.session()["state"]["is"] == "needs_you"
    return ask


def tap(r, ask, key):
    """A key on the card, as soon as the screen is what the phone has."""

    def done():
        now = next((a for a in r.main.status()["asks"] if a["id"] == ask["id"]), ask)
        answer = {"is": "key", "key": key, "seen": now["what"]["seen"]}
        return r.main.call(do="answer", ask=ask["id"], answer=answer)["got"] == "done"

    wait(f"the key {key}", done, 10)


def mid_menus(r):
    """A menu that comes in the middle of a conversation reaches the phone too."""
    menus = [("/resume", "list of conversations"), ("/hooks", "its hooks"), ("/model", "")]
    for command, says in menus:
        keys("C-u")
        keys(command)
        time.sleep(0.5)
        keys("Enter")
        tap(r, card(r, says), "esc")
        r.no_asks()
        r.idle(30)


def trust(r):
    """The question about a new folder is answered from the phone."""
    keys(f"cd '{other}' && clear && codex", "Enter")
    ask = card(r, "trust this folder")
    tap(r, ask, "enter")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    r.no_asks()
    leave_codex(r)
    keys(f"cd '{work}' && clear", "Enter")


def menus(r):
    """Codex's other menus reach the phone within seconds, and keys from there work."""

    def shown(command, says, key=None):
        began = time.time()
        keys(f"cd '{work}' && clear && {command}", "Enter")
        ask = card(r, says)
        print(f"    {says}: {time.time() - began:.1f} s after the command", flush=True)
        if key:
            tap(r, ask, key)
            wait("its buttons", lambda: r.button("codex/new"), 60)
            r.no_asks()
            leave_codex(r)
        else:
            keys("C-c")
            wait("the shell", lambda: r.session()["app"] != "codex", 30)
            r.no_asks()

    latest = os.path.join(codex_home, "version.json")
    with open(latest, "w") as file:
        checked = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        json.dump({"latest_version": "99.0.0", "last_checked_at": checked}, file)
    shown("codex -c check_for_update_on_startup=true", "offers an update", "esc")
    os.remove(latest)
    hook = '[{hooks=[{type="command", command="true"}]}]'
    shown(f"codex -c 'hooks.SessionStart={hook}'", "new hooks", "esc")
    shown("codex -c model=gpt-5.4-mini", "model is gone", "enter")
    shown("codex resume", "list of conversations", "esc")
    empty = os.path.join(base, "signed-out")
    os.makedirs(empty, exist_ok=True)
    shown(f"CODEX_HOME='{empty}' codex", "sign in")


def made_files(r):
    """What Codex makes with a command is there to open: a picture, a PDF, a web page."""
    asked = [
        ("chart.png", "Draw a bar chart of 3, 1 and 4 with Python's standard library alone and save "
         "it as chart.png in this folder."),
        ("hello.pdf", "Make a one-page PDF that says hello, as hello.pdf in this folder, with a "
         "command and no other tool."),
        ("page.html", "Make a small web page about pears as page.html in this folder, with one shell "
         "command and no other tool."),
    ]
    keys(f"cd '{work}' && clear && codex", "Enter")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    for name, words in asked:
        before = len(r.items())
        r.say(words)

        def shown():
            return [i for i in r.items()[before:] if i["is"] == "file" and i["file"]["name"] == name]

        # The turn has ended when the file is there.
        files = wait(f"{name} to open", shown, 180)
        r.idle()
        assert len(files) == 1, files
        assert os.path.getsize(files[0]["file"]["path"]) == files[0]["file"]["size"] > 0, files
    leave_codex(r)


def own_reviewer(r):
    """What Codex does when nothing is set shows on the phone, and it asks once told to there."""
    own = os.path.join(base, "nothing-set")
    shutil.copytree(os.path.join(codex_home, "rules"), os.path.join(own, "rules"))
    try:
        shutil.copy2(os.path.join(codex_home, "auth.json"), own)
        with open(os.path.join(codex_home, "config.toml")) as file:
            config = file.read().replace('approvals_reviewer = "user"\n', "")
        with open(os.path.join(own, "config.toml"), "w") as file:
            file.write(config)
        keys(f"cd '{work}' && clear && CODEX_HOME='{own}' codex", "Enter")
        wait("Codex's buttons", lambda: r.button("codex/new"), 60)
        began = wait("its permissions", lambda: r.button("codex/permissions"), 30)["does"].get("now")
        print(f"      began with {began}", flush=True)
        # Codex's own choice: from 0.180.0 its reviewer answers, and no question reaches anybody.
        assert began in ("default", "auto-review")
        r.press("codex/permissions", "default")
        wait("Ask for approval", lambda: r.button("codex/permissions")["does"]["now"] == "default", 30)
        ask = r.touch("f.txt")
        r.answer(ask, {"is": "allow"})
        wait("f.txt", lambda: r.there("f.txt"))
        r.settle()
        leave_codex(r)
    finally:
        shutil.rmtree(own)


def no_pushary_hook(r):
    """A hook that Pushary installed gets no key from Codex, so it can't ask beside us."""
    seen = os.path.join(base, "hook-key")
    say = f'test -z "$PUSHARY_API_KEY" && echo NOKEY > {seen} || echo HASKEY > {seen}'
    hook = "[{hooks=[{type=\"command\", command=" + json.dumps(say) + "}]}]"
    keys(f"cd '{work}' && clear && export PUSHARY_API_KEY=not-a-key && codex -c "
         f"{shlex.quote('hooks.UserPromptSubmit=' + hook)}", "Enter")
    ask = card(r, "new hooks")
    tap(r, ask, "down")
    tap(r, ask, "enter")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    before = len(r.items())
    r.say("Reply with exactly one word: PAPRIKA")
    r.wrote("PAPRIKA", before)
    with open(seen) as file:
        assert file.read().strip() == "NOKEY"
    r.idle()
    leave_codex(r)
    keys("unset PUSHARY_API_KEY && clear", "Enter")


def plain(r):
    """With a flag that we can't stand in for, it is just Codex."""
    keys(f"clear && codex --add-dir '{other}'", "Enter")
    wait("Codex", lambda: r.session()["app"] == "codex", 30)
    wait("its screen", lambda: "OpenAI Codex" in screen(), 30)
    # The buttons of any full screen are there, and none of Codex's.
    assert not any(command["id"].startswith("codex/") for command in r.session()["commands"])
    assert not r.main.status()["asks"]
    leave_codex(r)


def script(r):
    """`codex exec` in a script runs as it is."""
    keys("clear && sh -c 'codex exec \"Reply with exactly one word: LYCHEE\"' </dev/null", "Enter")
    wait("the reply", lambda: screen().count("LYCHEE") >= 2, 90)
    wait("the shell", lambda: r.session()["app"] == "shell", 30)


def started_from_phone(r):
    """"Start Codex" from a phone goes the same way."""
    got = r.main.call(do="start", app="codex", folder=work, window=False)
    assert got["got"] == "started", got
    r.chosen = got["session"]
    try:
        wait("Codex's buttons", lambda: r.session() and r.button("codex/new"), 60)
        r.say("Reply with exactly one word: PAPAYA")
        r.wrote("PAPAYA")
        r.idle()
        processes = ours()
    finally:
        r.main.call(do="close", session=r.chosen)
        r.chosen = None
    gone(processes)


def killed(r):
    """Nothing of Codex's stays behind a `kr codex` that is killed."""
    keys("codex", "Enter")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    processes = ours()
    # The one that the shell started, above all the others.
    listed = subprocess.run(["ps", "-ax", "-o", "pid=,ppid="], capture_output=True, text=True)
    parents = dict(map(int, line.split()) for line in listed.stdout.splitlines())
    os.kill(next(pid for pid in processes if parents.get(pid) not in processes), signal.SIGKILL)
    gone(processes)
    wait("the shell", lambda: r.session()["app"] == "shell", 30)
    keys("reset", "Enter")


def server_dies(r):
    """A screen that lost its app server ends and says so."""
    keys("clear && codex", "Enter")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    processes = ours()
    listed = subprocess.run(["ps", "-ax", "-o", "pid=,command="], capture_output=True, text=True)
    servers = [int(line.split()[0]) for line in listed.stdout.splitlines() if line.endswith("app-server")]
    # The last to start is the server itself, below any wrapper.
    os.kill(max(pid for pid in servers if pid in processes), signal.SIGKILL)
    wait("the message", lambda: "app server stopped" in screen(), 15)
    wait("the shell", lambda: r.session()["app"] == "shell", 15)
    gone(processes)


def chosen_permissions(r):
    """Permissions chosen at the start hold for a new conversation, an old one opens from another
    folder with its own, and one that is opened with permissions at the desk is plain Codex's."""
    keys("clear && codex -s read-only", "Enter")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)

    def allowed():
        assert r.button("codex/permissions")["does"].get("now") == "read-only"

    allowed()
    # An earlier step wrote MANGO too.
    before = len(r.items())
    r.say("Reply with exactly one word: MANGO")
    r.wrote("MANGO", before)
    r.idle()
    before = len(r.items())
    r.press("codex/new")
    wait("a new conversation", lambda: r.find("note", lambda i: "New" in i["text"], before), 30)
    r.say("Reply with exactly one word: LIME")
    r.wrote("LIME", before)
    r.idle()
    allowed()
    choices = wait("the list", lambda: r.button("codex/resume"), 30)["does"]["choices"]
    old = choices[0]["id"]
    before = len(r.items())
    r.press("codex/resume", old)
    # Said at once, it is for the conversation that comes.
    r.say("Which single word did I ask for first in this conversation? Reply with that word only.")
    r.wrote("MANGO", before)
    r.idle()
    allowed()
    leave_codex(r)

    before = len(r.items())
    keys(f"cd '{other}' && clear && codex resume {old}", "Enter")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    r.say("Run the command pwd and reply with its output only.")
    r.wrote(os.path.basename(work), before)
    r.idle()
    leave_codex(r)

    keys(f"cd '{work}' && clear && codex --yolo resume --last", "Enter")
    wait("Codex", lambda: r.session()["app"] == "codex", 30)
    wait("its screen", lambda: "OpenAI Codex" in screen(), 30)
    assert not any(command["id"].startswith("codex/") for command in r.session()["commands"])
    leave_codex(r)


class UsedUp(http.server.BaseHTTPRequestHandler):
    """A model service that says the limit is reached, for an hour."""

    def do_POST(self):
        self.rfile.read(int(self.headers.get("content-length", 0)))
        back = int(time.time()) + 3600
        error = {"type": "usage_limit_reached", "plan_type": "pro", "resets_at": back}
        body = json.dumps({"error": error}).encode()
        self.send_response(429)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        for window, value in (("used-percent", 100), ("window-minutes", 300), ("reset-at", back)):
            self.send_header(f"x-codex-primary-{window}", str(value))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


class NearlyUsedUp(http.server.BaseHTTPRequestHandler):
    """A model service that answers, and says that little of the limit is left."""

    def do_POST(self):
        self.rfile.read(int(self.headers.get("content-length", 0)))
        message = {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "CLOVE"}]}
        usage = {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
        events = [
            {"type": "response.created", "response": {"id": "near"}},
            {"type": "response.output_item.done", "item": message},
            {"type": "response.completed", "response": {"id": "near", "usage": usage}},
        ]
        body = "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events).encode()
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("content-length", str(len(body)))
        back = int(time.time()) + 3600
        for window, value in (("used-percent", 95), ("window-minutes", 300), ("reset-at", back)):
            self.send_header(f"x-codex-primary-{window}", str(value))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


def near_limit(r):
    """Codex's offer of a cheaper model, near the limit and in mid-conversation, is on the phone."""
    service = http.server.ThreadingHTTPServer(("127.0.0.1", 0), NearlyUsedUp)
    threading.Thread(target=service.serve_forever, daemon=True).start()
    # A sign-in of its own that is worth nothing: the person's never goes to our service.
    paid = os.path.join(base, "paid-by-key")
    os.makedirs(paid, exist_ok=True)
    with open(os.path.join(paid, "auth.json"), "w") as file:
        json.dump({"OPENAI_API_KEY": "sk-not-a-key"}, file)
    with open(os.path.join(paid, "config.toml"), "w") as file:
        file.write(f'[projects."{work}"]\ntrust_level = "trusted"\n')
    url = f"http://127.0.0.1:{service.server_port}/v1"
    keys(
        f"cd '{work}' && clear && CODEX_HOME='{paid}' codex -c openai_base_url={url} "
        "-c model=gpt-6-astra -c check_for_update_on_startup=false", "Enter",
    )
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    before = len(r.items())
    r.say("Hello")
    r.wrote("CLOVE", before)
    ask = card(r, "near your usage limit")
    tap(r, ask, "esc")
    r.no_asks()
    r.idle(30)
    leave_codex(r)
    service.shutdown()


def used_up_limit(r):
    """The phone hears that the limit is reached and when it is over."""
    service = http.server.ThreadingHTTPServer(("127.0.0.1", 0), UsedUp)
    threading.Thread(target=service.serve_forever, daemon=True).start()
    provider = (
        f'{{name="used up", base_url="http://127.0.0.1:{service.server_port}/v1", '
        'wire_api="responses", request_max_retries=0, stream_max_retries=0}'
    )
    keys(
        f"cd '{work}' && clear && codex -c model_provider=usedup "
        f"-c 'model_providers.usedup={provider}'", "Enter",
    )
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    before = len(r.items())
    r.say("Hello")
    note = wait("the note", lambda: r.find("note", lambda i: i["bad"], before), 60)
    assert "usage limit" in note["text"] and "back in" in note["text"], note
    state = r.session()["state"]
    assert state["is"] == "finished" and state["failed"], state
    leave_codex(r)
    service.shutdown()


def other_asking_tools(r):
    assert not os.path.exists(asking_tool_ran), "another way of asking was started"


def ours():
    """Every `kr codex` of this round that has a screen, and all the processes below it."""
    listed = subprocess.run(["ps", "-ax", "-o", "pid=,ppid=,command="], capture_output=True, text=True)
    rows = [line.split(None, 2) for line in listed.stdout.splitlines()]
    screens = "unix://" + os.path.join(kr_home, "run")
    found = {parent for _, parent, command in rows if screens in command}
    while more := {pid for pid, parent, _ in rows if parent in found} - found:
        found |= more
    server = any(pid in found and command.endswith("app-server") for pid, _, command in rows)
    assert server, f"no app server among {len(found)} processes"
    return [int(pid) for pid in found]


def gone(processes):
    def lives(pid):
        try:
            os.kill(pid, 0)
            return True
        except ProcessLookupError:
            return False

    wait("Codex's processes to end", lambda: not any(map(lives, processes)), 15)


STEPS = [
    talk, phone_allows, quoted_command, phone_denies, desk_allows, desk_denies, question, question_in_passing, plan, queue, stop,
    send_now, attach, edit, long_output, pickers, skill, todos_and_a_web_app, helpers,
    mid_menus,
    compact_and_review, restart_while_asked, new_and_resume, quit, resume_last,
    made_files, phone_quits, own_reviewer, trust, menus, no_pushary_hook, other_asking_tools, chosen_permissions, used_up_limit, near_limit, plain, script,
    started_from_phone, server_dies,
    killed,
]


def stop_what_is_left():
    """Plain Codex starts a server of its own that outlives it."""
    def left():
        ps = ["ps", "-ax", "-o", "pid=,command="]
        for line in subprocess.run(ps, capture_output=True, text=True).stdout.splitlines():
            pid, _, command = line.strip().partition(" ")
            if base + "/" in command and int(pid) != os.getpid():
                yield int(pid)

    for pid in left():
        try:
            os.kill(pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
    # It writes into the folder while it ends.
    for _ in range(100):
        if not any(left()):
            break
        time.sleep(0.1)


def main():
    # So that everything is cleared away when it is stopped from outside, too.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    env = prepare()
    failed = []
    main_process = None
    try:
        main_process = Main(env)
        clear = ["env", "-i", *[f"{name}={value}" for name, value in env.items()], kr]
        subprocess.run(
            [*tmux, "new-session", "-d", "-s", "desk", "-x", "120", "-y", "40", "-c", work,
             " ".join(f"'{word}'" for word in clear)],
            check=True,
        )
        wait("the shell", lambda: "ready>" in screen(), 30)
        r = Round(main_process)
        only = args.only.split(",") if args.only else None
        for step in [start, *STEPS]:
            if only and step is not start and step.__name__ not in only:
                continue
            began = time.time()
            try:
                step(r)
                print(f"ok    {step.__name__}  {time.time() - began:.1f} s", flush=True)
            except Exception as why:
                print(f"FAIL  {step.__name__}: {why!r}", flush=True)
                failed.append(step.__name__)
                print("\n".join(line for line in screen().splitlines() if line.strip()))
                # Why a `codex` ran without us, if one did.
                with contextlib.suppress(OSError), open(os.path.join(kr_home, "kr.log")) as log:
                    for line in [line for line in log if "without KalaReach" in line][-3:]:
                        print("    log", line.strip()[:300])
                try:
                    for item in r.items()[-8:]:
                        print("    item", json.dumps(item)[:300])
                    for ask in r.main.status()["asks"]:
                        print("    ask", json.dumps(ask)[:300])
                except Exception:
                    pass
                if step is start:
                    break
                # So that one failure doesn't become all the ones after it.
                for undo in (
                    lambda: r.press("codex/stop"),
                    lambda: r.settle(30),
                    lambda: r.press("codex/plan", "default"),
                    # The steps after `quit` start a Codex of their own.
                    lambda: STEPS.index(step) > STEPS.index(quit) and leave_codex(r),
                ):
                    try:
                        undo()
                    except Exception:
                        pass
    finally:
        # The copy of the sign-in goes first, whatever else goes wrong.
        os.remove(os.path.join(codex_home, "auth.json"))
        try:
            if main_process:
                for listed in (main_process.status() or {}).get("sessions", []):
                    main_process.call(do="close", session=listed["session"]["id"])
                main_process.stop()
        finally:
            subprocess.run([*tmux, "kill-server"], capture_output=True)
            stop_what_is_left()
            if args.keep:
                print("left:", base)
            else:
                shutil.rmtree(base, ignore_errors=True)
    sys.exit(1 if failed else 0)


main()
