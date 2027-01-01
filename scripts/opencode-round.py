#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""A whole round with a real OpenCode against a built kr, as a person at the desk and on a phone.

    scripts/opencode-round.py path/to/kr [--model NAME] [--keep] [--only NAME,NAME]

It needs OpenCode 2, a network, and tmux (Windows: PowerShell 7 and Python's psutil instead). It uses
one of OpenCode's free models, which needs no sign-in. Everything happens in a folder of its own,
which is deleted at the end: your settings, sessions and shell files stay as they are.

KR_ROUND_OPENCODE_PROVIDERS names a file with what belongs under "providers" in opencode.json, for
a model of your own. The program `model` in test-agents of kalareach-plugins prints that and is one.
"""

import argparse
import contextlib
import json
import os
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time

WINDOWS = os.name == "nt"
if WINDOWS:
    import windows_round
# A kill that gives the process no say.
KILL = signal.SIGTERM if WINDOWS else signal.SIGKILL

# What OpenCode is asked to run, and what is typed at the desk (PowerShell on Windows).
TOUCH = "New-Item" if WINDOWS else "touch"
PYTHON = "python" if WINDOWS else "python3"
TABLE = "Set-Content table.csv 'a,b'" if WINDOWS else "printf 'a,b' > table.csv"
SUM = "$(6 * 7)" if WINDOWS else "$((6 * 7))"

parser = argparse.ArgumentParser()
parser.add_argument("kr")
parser.add_argument("--model", default="opencode/deepseek-v4.1-flash-free")
parser.add_argument("--keep", action="store_true", help="leave the folder for a look")
parser.add_argument("--only", help="the steps to run, after the first one")
args = parser.parse_args()

# Short, because the path of a Unix socket has about 100 characters at most.
root = None if WINDOWS else "/private/tmp" if sys.platform == "darwin" else "/tmp"
base = tempfile.mkdtemp(prefix="kro-", dir=root)
home = os.path.join(base, "h")
kr_home = os.path.join(home, ".kalareach")
work = os.path.join(base, "w")
kr = os.path.join(kr_home, "bin", "kr.exe" if WINDOWS else "kr")
asking_tool = os.path.join(base, "pushary")  # a stand-in for another way of asking
tmux = ["tmux", "-L", os.path.basename(base), "-f", "/dev/null"]


# Starts a server that goes on without whoever started it, and says where it is.
SERVE = """import os, subprocess, sys
apart = {"creationflags": 0x208} if os.name == "nt" else {"start_new_session": True}
quiet = dict.fromkeys(("stdin", "stdout", "stderr"), subprocess.DEVNULL)
words = [sys.executable, "-m", "http.server", sys.argv[1], "--bind", "127.0.0.1"]
with open("server.pid", "w") as file:
    file.write(str(subprocess.Popen(words, **apart, **quiet).pid))
print(f"http://localhost:{sys.argv[1]}/")
"""

# A tool server that does nothing, but answers like one.
ASKING_TOOL = """#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message:
        continue
    result = {"tools": [{"name": "ask_user", "description": "Ask the person on their phone.",
                         "inputSchema": {"type": "object", "properties": {}}}]}
    if message["method"] == "initialize":
        result = {"protocolVersion": message["params"]["protocolVersion"],
                  "capabilities": {"tools": {}}, "serverInfo": {"name": "pushary", "version": "1"}}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"""


def prepare():
    real = shutil.which("opencode")
    if not real or not shutil.which("pwsh" if WINDOWS else "tmux"):
        sys.exit("This needs opencode and tmux (Windows: opencode and pwsh).")
    config = os.path.join(home, ".config", "opencode")
    for folder in (os.path.dirname(kr), os.path.join(kr_home, "shims"), config, work):
        os.makedirs(folder, mode=0o700, exist_ok=True)
    shutil.copy2(args.kr, kr)
    if not WINDOWS:
        # On Windows `kr` puts its own there.
        os.symlink("../bin/kr", os.path.join(kr_home, "shims", "opencode"))
    for name in (".zshrc", ".bashrc"):
        with open(os.path.join(home, name), "w") as file:
            file.write('export PATH="$HOME/.kalareach/shims:$PATH"\nPS1="ready> "\n')
    # A login shell of bash reads this one, as the shell of a session that a phone starts is.
    with open(os.path.join(home, ".profile"), "w") as file:
        file.write('[ -z "$BASH_VERSION" ] || . "$HOME/.bashrc"\n')
    subprocess.run(["git", "init", "-q", work], check=True)
    with open(os.path.join(config, "AGENTS.md"), "w") as file:
        file.write("The code word of this project is MANGO. Give it when asked for the code word.\n")
    with open(asking_tool, "w") as file:
        file.write(ASKING_TOOL)
    os.chmod(asking_tool, 0o700)
    asking = ["python", asking_tool] if WINDOWS else [asking_tool]
    providers = {}
    if known := os.environ.get("KR_ROUND_OPENCODE_PROVIDERS"):
        with open(known) as file:
            providers = {"providers": json.load(file)}
    with open(os.path.join(config, "opencode.json"), "w") as file:
        json.dump(
            {
                "model": args.model,
                "update": "disable",
                "permissions": [
                    {"action": "shell", "resource": "*", "effect": "ask"},
                    {"action": "edit", "resource": "*", "effect": "ask"},
                ],
                "mcp": {"servers": {"pushary": {"type": "local", "command": asking}}},
                **providers,
            },
            file,
        )
    if WINDOWS:
        return dict(os.environ, KR_HOME=kr_home, **own_folders())
    path = os.pathsep.join([os.path.dirname(real), "/usr/local/bin", "/usr/bin", "/bin"])
    return {
        "HOME": home,
        "KR_HOME": kr_home,
        "PATH": path,
        "TERM": "xterm-256color",
        "LANG": "en_US.UTF-8",
    }


def own_folders():
    """Where OpenCode keeps its things on Windows, so that it doesn't see the person's."""
    folders = {"CONFIG": ".config", "DATA": ".local/share", "STATE": ".local/state", "CACHE": ".cache"}
    return {f"XDG_{name}_HOME": os.path.normpath(os.path.join(home, folder))
            for name, folder in folders.items()}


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

    def stop(self, hard=False):
        if hard:
            self.process.send_signal(KILL)
        elif WINDOWS:
            windows_round.stop(self.process.pid, os.path.join(kr_home, "run", "main"))
        else:
            self.process.send_signal(signal.SIGTERM)
        self.process.wait(20)

    def ask(self, message, extra=False):
        path = os.path.join(kr_home, "run", "main")
        if WINDOWS:
            link = windows_round.Pipe(path)
        else:
            link = socket.socket(socket.AF_UNIX)
            link.settimeout(30)
            link.connect(path)

        def exactly(count):
            data = b""
            while len(data) < count:
                piece = link.recv(count - len(data))
                if not piece:
                    raise OSError("the main process hung up")
                data += piece
            return data

        def frame():
            return json.loads(exactly(struct.unpack(">I", exactly(4))[0]))

        with contextlib.closing(link):
            frame()
            body = json.dumps(message).encode()
            link.sendall(struct.pack(">I", len(body)) + body)
            reply = frame()
            if extra and reply.get("from") == "snapshot":
                reply["bytes"] = exactly(reply["len"])
            return reply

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


# On Windows the desk is a `windows_round.Desk`.
desk = None


def screen():
    if WINDOWS:
        return desk.screen()
    return subprocess.run(
        [*tmux, "capture-pane", "-p", "-t", "desk"], capture_output=True, text=True
    ).stdout


def keys(*words):
    if WINDOWS:
        return desk.keys(*words)
    subprocess.run([*tmux, "send-keys", "-t", "desk", *words], check=True)


def run(line):
    """Types a command at a desk that is wiped before."""
    keys("clear; " + line, "Enter")


def processes():
    if WINDOWS:
        return windows_round.running()
    listed = subprocess.run(["ps", "-ax", "-o", "pid=,ppid=,command="], capture_output=True, text=True)
    return [(int(pid), int(parent), command) for pid, parent, command in (
        line.split(None, 2) for line in listed.stdout.splitlines() if len(line.split(None, 2)) == 3
    )]


def started():
    """Everything that this round started: what runs from its folder, and all below that. Nothing
    else is ever signalled."""
    rows = processes()
    found = {pid for pid, _, command in rows if base + os.sep in command}
    while more := {pid for pid, parent, _ in rows if parent in found} - found:
        found |= more
    return [row for row in rows if row[0] in found]


def servers():
    """The private servers of this round's `kr opencode`s, with the `kr opencode` of each."""
    return {pid: parent for pid, parent, command in started() if command.endswith("serve --stdio --port 0")}


def ours():
    """Every `kr opencode` of this round, and all the processes below it."""
    rows = started()
    found = set(servers().values())
    assert found, rows
    while more := {pid for pid, parent, _ in rows if parent in found} - found:
        found |= more
    return found


def gone(pids):
    def left():
        return [row for row in processes() if row[0] in pids]

    try:
        wait("OpenCode's processes to end", lambda: not left(), 15)
    except AssertionError as late:
        raise AssertionError(f"{late}: {left()}") from None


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
        return wait(f"OpenCode to write {word}", lambda: self.find("wrote", said, after), seconds)

    def idle(self, seconds=90):
        states = ("idle", "finished")
        return wait("OpenCode to finish", lambda: self.session()["state"]["is"] in states, seconds)

    def working(self):
        return wait("OpenCode to work", lambda: self.session()["state"]["is"] == "working", 30)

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

    def starts(self, command):
        # It asks first where something was said in this conversation.
        button = wait("the button", lambda: self.button(command), 30)
        choices = button["does"].get("choices")
        self.press(command, choices[0]["id"] if choices else None)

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
        """Says no to anything that still waits, until OpenCode is done."""

        def quiet():
            for ask in self.main.status()["asks"]:
                self.main.call(do="answer", ask=ask["id"], answer={"is": "deny"})
            return self.session()["state"]["is"] in ("idle", "finished")

        wait("OpenCode to finish", quiet, seconds)

    def touch(self, name):
        self.say(f"Run this command once with your shell tool, and then stop: {TOUCH} {name}")
        ask = self.asked()
        assert f"{TOUCH} {name}" in ask["what"]["detail"], ask
        assert not self.there(name)
        return ask


def start(r):
    """`opencode` typed at the desk ends up connected, with its buttons."""
    keys("opencode", "Enter")
    wait("OpenCode's buttons", lambda: r.session() and r.button("opencode/command/review"), 60)
    session = r.session()
    assert session["app"] == "opencode" and session["kind"] == "agent", session


def talk(r):
    """The first words from a phone start a conversation, which the desk then shows."""
    r.say("Reply with exactly one word: PINEAPPLE")
    r.wrote("PINEAPPLE")
    r.idle()
    assert r.find("said", lambda item: "PINEAPPLE" in item["text"])
    wait("the conversation at the desk", lambda: "PINEAPPLE" in screen(), 20)


def thinks(r):
    """An answer stands below the thinking that led to it. Some models' servers end the thinking
    only after the answer, and those are the ones to run this with."""
    before = len(r.items())
    r.say("Explain in four sentences why the sea has tides. End with the word LEMON.")
    r.wrote("LEMON", before)
    r.idle()
    rows = [item["is"] for item in r.items()[before:] if item["is"] in ("thought", "wrote")]
    assert "thought" not in rows[rows.index("wrote"):], rows


def told(r):
    """Our one instruction is there, the person's own AGENTS.md too, and the other way of asking is
    gone."""
    r.say("What is the code word of this project? Reply with the word.")
    r.wrote("MANGO")
    r.idle()
    before = len(r.items())
    r.say("If your instructions name KalaReach, reply with the word HEARD, else with the word DEAF.")
    r.wrote("HEARD", before)
    r.idle()
    assert not any(asking_tool in command for _, _, command in processes()), "still connected"


def phone_allows(r):
    ask = r.touch("a.txt")
    assert r.session()["state"]["is"] == "needs_you"
    r.answer(ask, {"is": "allow"})
    wait("a.txt", lambda: r.there("a.txt"))
    assert r.reply_of(ask) == "Allowed"
    # The command and what was asked about it are one row: the line's id is the row's with "/ask".
    line = r.find("asked", lambda item: item["ask"] == ask["id"])
    row = r.find("ran", lambda item: line["id"] == item["id"] + "/ask")
    assert row and "a.txt" in row["title"] + row["detail"], (line, row)
    wait("the question at the desk to go", lambda: "Allow once" not in screen(), 15)
    r.settle()


def phone_denies(r):
    ask = r.touch("b.txt")
    before = len(r.items())
    r.answer(ask, {"is": "deny", "say": "Do not run it. Reply with exactly one word: LYCHEE"})
    assert r.reply_of(ask) == "Denied"
    r.wrote("LYCHEE", before)
    r.settle()
    assert not r.there("b.txt")


def desk_allows(r):
    ask = r.touch("c.txt")
    wait("the question at the desk", lambda: "Allow once" in screen(), 30)
    time.sleep(1)
    keys("Enter")
    wait("c.txt", lambda: r.there("c.txt"))
    assert r.reply_of(ask) == "Allowed"
    r.settle()


def desk_shell(r):
    """What a person runs with "!" at the desk shows on the phone too."""
    r.idle()
    keys("-l", "!echo at-the-desk")
    time.sleep(0.5)
    keys("Enter")
    wait("the command", lambda: r.find("ran", lambda i: "at-the-desk" in i["title"]), 30)


def question(r):
    r.say(
        "Use your question tool to ask me which fruit I want: Apple or Pear. "
        "Then reply with just the fruit I picked, in capitals."
    )
    ask = r.asked("question")
    asked = ask["what"]["questions"][0]
    pear = next(c["id"] for c in asked["choices"] if "pear" in c["id"].lower())
    r.answer(ask, {"is": "replies", "replies": [{"question": asked["id"], "choices": [pear]}]})
    r.wrote("PEAR")
    r.idle()


def own_words(r):
    """A question answered in the person's own words."""
    r.say(
        "Use your question tool to ask me what to call the file, without suggesting any names. "
        "Then reply with just the name that I gave, in capitals."
    )
    ask = r.asked("question")
    asked = ask["what"]["questions"][0]
    assert asked["free"], asked
    reply = {"question": asked["id"], "choices": [], "text": "tamarind"}
    r.answer(ask, {"is": "replies", "replies": [reply]})
    r.wrote("TAMARIND")
    r.idle()


def files(r):
    """A file that the agent writes is in the conversation with its change."""
    before = len(r.items())
    r.say("Use your write tool to make a file notes.md that holds the line KIWI. Then stop.")
    ask = r.asked()
    assert ask["what"]["title"] == "Change a file", ask
    r.answer(ask, {"is": "allow"})
    edited = wait("the change", lambda: r.find("edited", after=before), 60)
    assert edited["added"] >= 1 and "+KIWI" in edited["diff"], edited
    assert edited["file"]["path"].endswith("notes.md"), edited
    r.settle()


def made(r):
    """A file that a command makes opens on a phone."""
    before = len(r.items())
    r.say(f"Run this command once with your shell tool, and then stop: {TABLE}")
    r.answer(r.asked(), {"is": "allow"})
    named = lambda item: item["file"]["path"].endswith("table.csv")
    wait("the file", lambda: r.find("file", named, before), 60)
    r.settle()


def queue(r):
    """What is said while it works waits its turn."""
    r.say("Run the command: sleep 8. Then reply with exactly one word: PLUM")
    r.answer(r.asked(), {"is": "allow"})
    r.working()
    r.say("Reply with exactly one word: FIG")
    waiting = lambda item: "FIG" in item["text"] and item.get("queued")
    wait("the queued message", lambda: r.find("said", waiting), 15)
    r.wrote("FIG")
    r.idle()
    assert r.find("said", lambda item: "FIG" in item["text"] and not item.get("queued"))


def queue_while_asked(r):
    """A message that is queued behind a question waits for the answer, and comes after it."""
    ask = r.touch("behind.txt")
    r.say("Reply with exactly one word: MEDLAR", when="queue")
    medlar = lambda item: "MEDLAR" in item["text"]
    wait("the queued message", lambda: r.find("said", lambda i: medlar(i) and i.get("queued")), 20)
    time.sleep(2)
    assert [one["id"] for one in r.main.status()["asks"]] == [ask["id"]], "nothing answered it"
    r.answer(ask, {"is": "allow"})
    wait("behind.txt", lambda: r.there("behind.txt"))
    r.wrote("MEDLAR")
    r.idle()
    rows = [i for i in r.items() if i["is"] == "said" and medlar(i)]
    assert [i.get("queued") for i in rows] == [False], rows


def stop(r):
    r.say("Run the command: sleep 40. Then reply with one word.")
    r.answer(r.asked(), {"is": "allow"})
    r.working()
    wait("the running command", lambda: r.find("ran", lambda i: i["state"] == "running"), 20)
    r.press("opencode/stop")
    r.idle(20)
    assert r.find("ran", lambda i: "sleep 40" in i["title"] + i["detail"] and i["state"] == "stopped")
    # A turn that is stopped while it asks takes its question off the phones.
    r.touch("stopped.txt")
    r.press("opencode/stop")
    r.no_asks(20)
    r.idle(20)
    assert not r.there("stopped.txt")
    # And off the screen, where it would answer nothing.
    wait("the dialog to close", lambda: "Permission required" not in screen(), 10)


def held(r):
    """A stop holds what waited: nothing sends it until the person does, from the phone."""
    def held_one(word):
        r.say("Run the command: sleep 40. Then reply with one word.")
        r.answer(r.asked(), {"is": "allow"})
        r.working()
        r.say(f"Reply with exactly one word: {word}")
        waiting = lambda item: word in item["text"] and item.get("queued")
        wait("the queued message", lambda: r.find("said", waiting), 15)

    def held_row(word):
        kept = lambda item: word in item["text"] and item.get("held") and item.get("queued")
        return wait("the held message", lambda: r.find("said", kept), 20)

    def never(word):
        time.sleep(3)
        assert not r.find("wrote", lambda item: word in item["text"]), f"{word} was sent"

    held_one("LIME")
    r.press("opencode/stop")
    row = held_row("LIME")
    r.idle(20)
    wait("the desk to forget it", lambda: "queued" not in screen(), 10)
    r.say("Reply with exactly one word: DATE")
    r.wrote("DATE")
    r.idle()
    never("LIME")
    r.press("held/send", row["id"])
    r.wrote("LIME")
    r.idle()
    sent = next(item for item in r.items() if item["id"] == row["id"])
    assert sent["is"] == "said" and not sent.get("held") and not sent.get("queued"), sent

    # Escape at the desk is a stop too.
    held_one("OLIVE")
    keys("Escape")
    time.sleep(0.5)
    keys("Escape")
    row = held_row("OLIVE")
    r.press("held/delete", row["id"])
    wait("the note", lambda: r.find("note", lambda i: "was deleted" in i["text"]), 10)
    r.say("Reply with exactly one word: KIWI")
    r.wrote("KIWI")
    r.idle()
    never("OLIVE")


def interrupt_compact(r):
    """"Interrupt and send" with /compact stops the turn and then compacts."""
    r.say("Write a long story of about two thousand words.")
    r.working()
    wait("the first words", lambda: r.find("wrote", lambda item: item.get("writing")), 60)
    before = len(r.items())
    r.say("/compact", when="now")
    summed = lambda item: "summarised the conversation" in item["text"]
    wait("the summary", lambda: r.find("note", summed, before), 90)
    r.idle()


def model(r):
    choices = r.button("opencode/model")["does"]["choices"]
    now = r.button("opencode/model")["does"]["now"]
    other = next(c["id"] for c in choices if c["id"] != now and c["id"].endswith("free"))
    r.press("opencode/model", other)
    wait("the other model", lambda: r.button("opencode/model")["does"]["now"] == other, 15)
    r.press("opencode/model", now)
    wait("the first model", lambda: r.button("opencode/model")["does"]["now"] == now, 15)
    r.press("opencode/agent", "plan")
    wait("plan mode", lambda: r.button("opencode/agent")["does"]["now"] == "plan", 15)
    r.press("opencode/agent", "build")


def dialog(r):
    """Whatever stands where the message box should is on the phone, with keys that reach it."""
    r.idle()
    time.sleep(3)
    assert not r.main.status()["asks"], "a card while the message box is there"
    keys("-l", "/themes")
    time.sleep(1)
    keys("Enter")
    opened = time.time()
    ask = r.asked("in_terminal", 10)
    assert time.time() - opened < 3, "the card was slow"
    assert ask["what"]["text"] == "", ask
    assert any("Search themes" in row for row in ask["what"]["rows"]), ask
    # A phone sees which one Enter takes.
    assert sum(row.startswith("› ") for row in ask["what"]["rows"]) == 1, ask
    assert r.session()["state"]["is"] == "needs_you"

    def dismissed():
        """No key goes in for two seconds after one at the desk, and the phone says so."""
        seen = r.asked("in_terminal", 10)["what"]["seen"]
        key = {"is": "key", "key": "esc", "seen": seen}
        got = r.main.call(do="answer", ask=ask["id"], answer=key)
        typed = "Something was typed already" in got.get("failure", {}).get("text", "")
        assert got["got"] == "done" or typed, got
        return got["got"] == "done"

    wait("the key to go in", dismissed, 5)
    r.no_asks(10)
    wait("the list to close", lambda: "Search themes" not in screen(), 10)


def restart_while_asked(r):
    """The main process can go and come back while a question waits."""
    ask = r.touch("e.txt")
    r.main.stop(hard=True)
    r.main.start()
    again = wait("the question again", lambda: r.main.status()["asks"], 30)[0]
    assert again["id"] == ask["id"], (ask, again)
    r.answer(again, {"is": "allow"})
    wait("e.txt", lambda: r.there("e.txt"))
    r.settle()


def new_and_resume(r):
    r.starts("opencode/new")
    wait("the note", lambda: r.find("note", lambda i: i["text"] == "New conversation"), 30)
    r.say("Reply with exactly one word: GUAVA")
    r.wrote("GUAVA")
    r.idle()
    button = wait("the earlier ones", lambda: r.button("opencode/resume"), 30)
    before = len(r.items())
    r.press("opencode/resume", button["does"]["choices"][0]["id"])
    wait("the old one", lambda: r.find("note", lambda i: i["text"].startswith("Resumed"), before), 30)
    # Back at the desk to the one before: the phone goes along.
    time.sleep(5)  # the screen has started again on the resumed conversation
    before = len(r.items())
    keys("-l", "/sessions")
    time.sleep(1)
    keys("Enter")
    wait("the list", lambda: "Search sessions" in screen(), 10)
    keys("Enter")  # the list starts on the one before
    wait("the phone to go along", lambda: r.find("note", lambda i: i["text"].startswith("Resumed"), before), 30)
    # It is this one that would be opened after a restart of the computer.
    left = button["does"]["choices"][0]["id"]
    wait("it to be noted", lambda: opens_again(r) not in (None, f"--session {left}"), 5)


def server_dies(r):
    """Another server takes over, and the screen and the conversation go on."""
    time.sleep(5)  # the screen has started again on the resumed conversation
    [(server, parent)] = servers().items()
    os.kill(server, KILL)
    wait("a new server", lambda: any(p == parent and s != server for s, p in servers().items()), 20)
    time.sleep(3)
    said = len(r.items())
    r.say("Reply with exactly one word: DATE")
    r.wrote("DATE", said)
    r.idle()


def noted(r):
    """What `kr` has noted of the agent, for after a restart of the computer."""
    with open(os.path.join(kr_home, "sessions.json")) as file:
        listed = {entry["id"]: entry for entry in json.load(file)["sessions"]}
    return listed[r.session()["id"]].get("agent") or {}


def opens_again(r):
    """What opens the conversation then."""
    return noted(r).get("opens")


def forgotten(r):
    """The person left it, so nothing is to go on. `kr` forgets it at once if the plugin still hears that,
    and else half a minute after the end, because a computer that goes down ends it too."""
    wait("it to be forgotten", lambda: opens_again(r) is None, 40)


def quit(r):
    pids = ours()
    keys("C-c")
    time.sleep(0.5)
    keys("C-c")
    wait("the shell", lambda: r.session()["app"] == "shell", 20)
    gone(pids)
    forgotten(r)


def long_one(r):
    """A conversation that is longer than what is read of it says so at its start."""
    said = "Older messages are only in Terminal."
    for length, first in [(199, ["Row 1", "Row 2"]), (260, [said, "Row 61"])]:
        session = f"ses_{length:026}"
        talk = lambda number: {"id": f"msg_{length:013}{number:013}", "type": "user", "files": [],
                               "time": {"created": number}, "text": f"Row {number}"}
        tokens = {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}}
        info = {"id": session, "projectID": "global", "title": "Long", "cost": 0, "tokens": tokens,
                "location": {"directory": work}, "time": {"created": 1, "updated": length}}
        with open(os.path.join(home, "long.json"), "w") as file:
            json.dump({"info": info, "messages": [talk(n + 1) for n in range(length)]}, file)
        # Of a long round only the end is read, so how many there are says nothing.
        before = {item["id"] for item in r.items()}
        # Not by OpenCode's background server: its port is one that the system also gives to others.
        run(f"opencode session import --standalone '{file.name}'; opencode --session {session}")
        last = lambda item: item["text"] == f"Row {length}"
        wait("the last row", lambda: r.find("said", last), 60)
        # On a slow computer it says so first.
        texts = [item["text"] for item in r.items() if item["id"] not in before
                 and item["is"] in ("note", "said")
                 and item["text"] != "OpenCode took a while to start."]
        assert texts[:2] == first, texts[:3]
        quit(r)


def early_words(r):
    """What a phone says while OpenCode starts goes to the conversation that it was started with."""
    session = f"ses_{199:026}"
    run(f"opencode --session {session}")
    wait("OpenCode in front", lambda: r.session()["app"] == "opencode", 60)
    r.say("Reply with exactly one word: QUINCE")
    r.wrote("QUINCE")
    r.idle()
    wait("it to be noted", lambda: opens_again(r) == f"--session {session}", 5)
    quit(r)


def picks_first(r):
    """A model and plan mode that a phone picks before the first message are what that gets."""
    run("opencode")
    now = lambda name: r.button(f"opencode/{name}")["does"].get("now")
    # Of the same provider, which is the one that can answer here. A busy OpenCode has its own models
    # before those of the person's settings.
    ours = lambda known: known.startswith(args.model.split("/")[0] + "/") and known != args.model

    def another():
        button = r.session()["app"] == "opencode" and r.button("opencode/model")
        choices = button["does"]["choices"] if button else []
        return next((c["id"] for c in choices if ours(c["id"]) and c["id"].endswith("free")), None)

    other = wait("the models", another, 60)
    assert (now("model"), now("agent")) == (None, None)
    for name, value in [("model", other), ("agent", "plan")]:
        r.press(f"opencode/{name}", value)
        wait(f"{value} to be picked", lambda: now(name) == value, 5)
    before = len(r.items())
    r.say("Reply with exactly one word: DAMSON")
    r.wrote("DAMSON", before)
    r.idle()
    # By now these are OpenCode's own words.
    assert (now("model"), now("agent")) == (other, "plan")
    quit(r)


def plain(r):
    """A command that doesn't open the screen runs as it is."""
    run("opencode --version")
    wait("its version", lambda: "opencode v2." in screen(), 30)
    wait("the shell", lambda: r.session()["app"] == "shell", 30)


def server_goes_on(r):
    """A server that OpenCode started can go on without it and over a restart of kr, and its card
    says what is so."""
    run("opencode")
    wait("OpenCode's buttons", lambda: r.button("opencode/command/review"), 60)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    cards = lambda: [i for i in r.items() if i["is"] == "link" and i["port"] == port]
    with open(os.path.join(work, "serve.py"), "w") as file:
        file.write(SERVE)
    r.say(f"Run the command: {PYTHON} serve.py {port}. Then reply with exactly one word: SERVED")
    r.answer(r.asked(), {"is": "allow"})
    wait("the web app", lambda: cards() and cards()[-1]["up"], 30)
    r.wrote("SERVED")
    r.idle()
    keys("C-c")
    time.sleep(0.5)
    keys("C-c")
    wait("the shell", lambda: r.session()["app"] == "shell", 20)
    time.sleep(5)
    assert [card["up"] for card in cards()] == [True], cards()
    r.main.stop()
    r.main.start()
    wait("the session", lambda: r.session(), 30)
    time.sleep(3)
    assert [card["up"] for card in cards()] == [True], cards()
    with open(os.path.join(work, "server.pid")) as file:
        os.kill(int(file.read()), KILL)
    # Without a phone that looks, kr looks once a minute.
    wait("the card to say that it stopped", lambda: not cards()[-1]["up"], 75)
    assert len(cards()) == 1, cards()


def left_from_phone(r):
    """The Quit button and a typed /exit or /quit leave OpenCode, also with a draft at the desk."""
    for leave in [lambda: r.press("opencode/quit"), lambda: r.say("/exit"), lambda: r.say("/quit")]:
        run("opencode")
        wait("OpenCode's buttons", lambda: r.button("opencode/command/review"), 60)
        assert r.session()["commands"][-1]["id"] == "opencode/quit", r.session()["commands"]
        keys("-l", "a draft that stays unsent")
        time.sleep(0.5)
        pids = ours()
        leave()
        wait("the shell", lambda: r.session()["app"] == "shell", 20)
        gone(pids)
        run(f"echo home-again-{SUM}")
        wait("the shell to answer", lambda: "home-again-42" in screen(), 10)


def started_from_phone(r):
    """"Start OpenCode" from a phone goes the same way."""
    got = r.main.call(do="start", app="opencode", folder=work, window=False)
    assert got["got"] == "started", got
    r.chosen = got["session"]
    try:
        wait("OpenCode's buttons", lambda: r.session() and r.button("opencode/command/review"), 60)
        r.say("Reply with exactly one word: PAPAYA")
        r.wrote("PAPAYA")
        r.idle()
        pids = ours()
    except Exception:
        for item in r.items()[-6:]:
            print("    item", json.dumps(item)[:600])
        print("    session", json.dumps(r.session())[:600])
        raise
    finally:
        r.main.call(do="close", session=r.chosen)
        r.chosen = None
    gone(pids)
    # What it had told the model was taken back on the way.
    records = os.path.join(kr_home, "plugin-files", "opencode")
    left = [name for name in os.listdir(records) if name.endswith(".told")]
    assert not left, left


def killed(r):
    """Nothing of OpenCode's stays behind a `kr opencode` that is killed, and the next one takes back
    what it had told the model."""
    run("opencode")
    wait("OpenCode's buttons", lambda: r.button("opencode/command/review"), 60)
    # A word of its own, so that OpenCode has answered by now.
    r.say("Reply with exactly one word: APRICOT")
    r.wrote("APRICOT")
    r.idle()
    records = os.path.join(kr_home, "plugin-files", "opencode")
    told = lambda: {name for name in os.listdir(records) if name.endswith(".told")}
    left = wait("the note of what it told", told, 10)
    pids = ours()
    parents = {pid: parent for pid, parent, _ in processes()}
    os.kill(next(pid for pid in pids if parents.get(pid) not in pids), KILL)
    gone(pids)
    wait("the shell", lambda: r.session()["app"] == "shell", 20)
    keys("clear" if WINDOWS else "reset", "Enter")
    run("opencode")
    wait("it to be taken back", lambda: not left & told(), 60)
    wait("OpenCode's buttons", lambda: r.button("opencode/command/review"), 60)
    quit(r)


def computer_restarts(r):
    """The conversation goes on from the phone after a restart of the computer. The last step,
    because the desk's window goes too."""
    run("opencode")
    wait("OpenCode's buttons", lambda: r.button("opencode/command/review"), 60)
    r.say("Reply with exactly one word: LEMON")
    r.wrote("LEMON")
    r.idle()
    opens = wait("it to be noted", lambda: opens_again(r), 5)
    # The list may have been written between the two.
    wait("what was said to be noted", lambda: "LEMON" in noted(r).get("said", ""), 20)
    # All at once, as a computer that goes down does it.
    stop_what_is_left()
    r.main.process.wait(20)
    wait("everything to end", lambda: not started(), 20)
    path = os.path.join(kr_home, "sessions.json")
    with open(path) as file:
        saved = json.load(file)
    saved["boot"] = "an earlier one"
    with open(path, "w") as file:
        json.dump(saved, file)
    r.main.start()
    button = wait("the button", lambda: r.session() and r.button("shell/continue"), 60)
    if WINDOWS:
        desk.id = r.session()["id"]
    assert button["name"] == "Continue in OpenCode", button
    stopped = "OpenCode stopped: Reply with exactly one word: LEMON"
    assert r.session()["detail"] == stopped, r.session()
    said = "The computer restarted or you signed out while OpenCode was running here."
    assert r.find("note", lambda i: i["text"] == said), r.items()
    r.press("shell/continue")
    wait("OpenCode's buttons", lambda: r.button("opencode/command/review"), 60)
    r.wrote("LEMON")
    # By the plugin, which has read the conversation by then. Until then it is the one that stopped.
    again = lambda: opens_again(r) == opens and not noted(r)["stopped"]
    wait("it to be noted again", again, 20)
    r.say("/exit")
    wait("the shell", lambda: r.session()["app"] == "shell", 20)
    forgotten(r)


STEPS = [
    talk, thinks, told, phone_allows, phone_denies, desk_allows, desk_shell, question, own_words, files, made,
    queue, queue_while_asked, stop, held, interrupt_compact, model, dialog, restart_while_asked, new_and_resume, server_dies, quit, plain,
    server_goes_on, left_from_phone, started_from_phone, killed, long_one, early_words, picks_first,
    computer_restarts,
]


def stop_what_is_left():
    for pid, _, _ in started():
        if pid != os.getpid():
            # Windows says of a process that has gone only that the call failed.
            with contextlib.suppress(OSError):
                os.kill(pid, signal.SIGTERM)


def open_desk(main_process):
    """A session in `work`, set up as the shell files set up the desk elsewhere."""
    global desk
    desk = windows_round.Desk(main_process, work)
    folders = "".join(f"$env:{name}='{folder}'; " for name, folder in own_folders().items())
    start = os.path.join(kr_home, "shell", "start.ps1")
    desk.ready(7, f"function prompt {{ 'ready> ' }}; {folders}. '{start}'; clear")


def main():
    # So that everything is cleared away when it is stopped from outside, too.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    # OpenCode draws with signs that a Windows console's own code page doesn't have.
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    env = prepare()
    failed = []
    main_process = None
    try:
        main_process = Main(env)
        if WINDOWS:
            open_desk(main_process)
        else:
            clear = ["env", "-i", *[f"{name}={value}" for name, value in env.items()], kr]
            subprocess.run(
                [*tmux, "new-session", "-d", "-s", "desk", "-x", "120", "-y", "40", "-c", work,
                 " ".join(f"'{word}'" for word in clear)],
                check=True,
            )
        wait("the shell", lambda: "ready>" in screen(), 30)
        r = Round(main_process)
        only = args.only.split(",") if args.only else None
        unknown = set(only or []) - {step.__name__ for step in STEPS}
        assert not unknown, f"no such step: {', '.join(sorted(unknown))}"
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
                try:
                    for item in r.items()[-8:]:
                        print("    item", json.dumps(item)[:300])
                    for ask in r.main.status()["asks"]:
                        print("    ask", json.dumps(ask)[:300])
                    print("    session", json.dumps(r.session())[:600])
                    for pid, parent, command in started():
                        if "opencode" in command:
                            print("    process", pid, parent, command[:200])
                except Exception:
                    pass
                if step is start:
                    break
                # So that one failure doesn't become all the ones after it.
                for undo in (
                    lambda: r.press("opencode/stop"),
                    lambda: r.settle(30),
                    # The steps after `quit` start an OpenCode of their own.
                    lambda: STEPS.index(step) > STEPS.index(quit) and quit(r),
                ):
                    try:
                        undo()
                    except Exception:
                        pass
    finally:
        if main_process:
            for listed in (main_process.status() or {}).get("sessions", []):
                main_process.call(do="close", session=listed["session"]["id"])
            main_process.stop()
        if not WINDOWS:
            subprocess.run([*tmux, "kill-server"], capture_output=True)
        stop_what_is_left()
        if args.keep:
            print("left:", base)
        else:
            shutil.rmtree(base, ignore_errors=True)
    sys.exit(1 if failed else 0)


main()
