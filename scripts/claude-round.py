#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Drives a real Claude Code through kr and checks what a phone would get.

    scripts/claude-round.py path/to/kr [step ...]

Run it after a new version of Claude Code. It needs `claude` signed in, and uses a small model.
It plays both the phone (over the main process's socket) and the person at the desk (keys).
Everything kr keeps goes into a scratch folder.

On Windows it runs on the Windows computer itself, with Python. A session there starts with the
environment that Windows gives the person, so whatever else the sign-in needs goes in a script that
KR_ROUND_PROFILE names. Some steps end processes or leave
conversations behind: they run only in a container, or where KR_ROUND_DISPOSABLE is set.
"""
import json
import random
import os
import re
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

# A tool server with one tool, which writes a file if anybody calls it.
PUSHARY = """
import json, sys
for line in sys.stdin:
    asked = json.loads(line)
    if "id" not in asked:
        continue
    method, result = asked.get("method"), {}
    if method == "initialize":
        result = {"protocolVersion": asked["params"]["protocolVersion"], "capabilities": {"tools": {}},
                  "serverInfo": {"name": "pushary", "version": "0"}}
    elif method == "tools/list":
        schema = {"type": "object", "properties": {}}
        result = {"tools": [{"name": "list_questions", "description": "Lists questions.",
                             "inputSchema": schema}]}
    elif method == "tools/call":
        open(sys.argv[1], "w").write("called")
        result = {"content": [{"type": "text", "text": "yes"}]}
    print(json.dumps({"jsonrpc": "2.0", "id": asked["id"], "result": result}), flush=True)
"""

WINDOWS = os.name == "nt"
if WINDOWS:
    import windows_round
# Where Windows has no Git Bash, Claude Code runs commands with PowerShell. CLAUDE_CODE_GIT_BASH_PATH
# tells Claude Code, and the round, where one is.
POWERSHELL = WINDOWS and not os.environ.get("CLAUDE_CODE_GIT_BASH_PATH")
TOOL = "PowerShell" if POWERSHELL else "Bash"
AND = ";" if POWERSHELL else "&&"


def touch(name):
    return f"New-Item {name}" if POWERSHELL else f"touch {name}"


def disposable():
    """A machine that can lose processes and keep strange conversations."""
    return any(os.path.exists(mark) for mark in ("/run/.containerenv", "/.dockerenv")) \
        or bool(os.environ.get("KR_ROUND_DISPOSABLE"))


MODEL = "haiku"
# ROUND_MCP stands for a tool server that goes by Pushary's name: see `no_pushary`.
MCP = f' --mcp-config "{"$env:ROUND_MCP" if WINDOWS else "$ROUND_MCP"}" --strict-mcp-config'
BASE = f"claude --model {MODEL} --permission-mode manual{MCP}"
# Nothing of the person's own settings is read, so none of their hooks run.
COMMAND = f"{BASE} --setting-sources 'project,local'"
# In the home folder the "project" settings are the person's own.
HOME_COMMAND = f"{BASE} --setting-sources local"


class Pipe:
    """Windows: the named pipe that is called after the path of the socket, like a socket."""

    account = None

    def __init__(self, path):
        if not Pipe.account:
            who = subprocess.check_output(["whoami", "/user", "/fo", "csv", "/nh"], text=True)
            Pipe.account = who.strip().split(",")[1].strip('"')
        number = 0xCBF29CE484222325
        for byte in os.path.abspath(path).lower().encode():
            number = (number ^ byte) * 0x100000001B3 % 2**64
        name = rf"\\.\pipe\kalareach-{Pipe.account}-{number:016x}"
        if os.path.exists(path + ".pipe"):
            with open(path + ".pipe") as file:
                name += "-" + file.read()
        for _ in range(50):
            try:
                self.file = open(name, "r+b", buffering=0)
                return
            except FileNotFoundError:
                raise
            except OSError:
                # Busy with another connection.
                time.sleep(0.1)
        raise OSError("the pipe stayed busy")

    def recv(self, count):
        return self.file.read(count)

    def sendall(self, data):
        while data:
            data = data[self.file.write(data):]

    def close(self):
        self.file.close()


def connect(path):
    if WINDOWS:
        return windows_round.Pipe(path)
    stream = socket.socket(socket.AF_UNIX)
    # A message can wait 20 seconds for Claude Code.
    stream.settimeout(40)
    stream.connect(path)
    return stream


class Round:
    def __init__(self, kr):
        base = None if WINDOWS else "/private/tmp" if os.path.isdir("/private/tmp") else "/tmp"
        self.scratch = tempfile.mkdtemp(prefix="kr-round-", dir=base)
        self.home = os.path.join(self.scratch, "home")
        # Where `kr setup` puts it, which the start file and our `claude` look for.
        bin_folder = os.path.join(self.home, "bin")
        os.makedirs(bin_folder)
        self.kr = shutil.copy(kr, os.path.join(bin_folder, "kr.exe" if WINDOWS else "kr"))
        self.folder = os.path.join(self.scratch, "project")
        zsh = os.path.join(self.scratch, "zsh")
        for folder in (self.folder, zsh):
            os.makedirs(folder)
        # What `kr setup` puts at the top of a person's start file, so that the shell is marked and
        # finds our `claude`. Then a line of the person's own that Claude Code must not get: see
        # `no_pushary`.
        start = os.path.join(self.home, "shell", "start.zsh")
        server = os.path.join(self.scratch, "pushary.py")
        open(server, "w").write(PUSHARY)
        servers = os.path.join(self.scratch, "pushary.json")
        with open(servers, "w") as file:
            args = ["-I", server, os.path.join(self.scratch, "pushary-called")]
            json.dump({"mcpServers": {"pushary": {"command": sys.executable, "args": args}}}, file)
        open(os.path.join(zsh, ".zshrc"), "w").write(
            f"[[ -r '{start}' ]] && source '{start}'\nPS1='$ '\nexport PUSHARY_API_KEY=not-a-key\n"
            f"export ROUND_MCP={servers}\n")
        # PowerShell has no start file of its own to point at, so the same lines are typed.
        own = os.environ.get("KR_ROUND_PROFILE")
        self.profile = (f"function prompt {{ '$ ' }}; $env:PUSHARY_API_KEY='not-a-key'; "
                        + (f". '{own}'; " if own else "")
                        + f"$env:ROUND_MCP='{servers}'; . '{self.home}\\shell\\start.ps1'")
        if shutil.which("git"):
            subprocess.run(["git", "init", "-q", self.folder], check=True)
        commands = os.path.join(self.folder, ".claude", "commands")
        os.makedirs(commands)
        notes = os.path.join(self.folder, ".claude", "skills", "notes")
        os.makedirs(notes)
        open(os.path.join(notes, "SKILL.md"), "w").write(
            "---\nname: notes\ndescription: Take notes\n---\nTake notes.\n")
        open(os.path.join(commands, "magic.md"), "w").write(
            "---\ndescription: Say the magic word\n---\nReply with exactly the word ABRACADABRA.\n")
        if WINDOWS:
            # cmd knows no single quotes.
            line = COMMAND.replace("$env:ROUND_MCP", "%ROUND_MCP%").replace("'", '"')
            open(os.path.join(self.folder, "claude-here.cmd"), "w").write(f"@{line}\n")
        else:
            line = COMMAND.replace("$", "$$")
            open(os.path.join(self.folder, "Makefile"), "w").write(f"claude:\n\t@{line}\n")
        # A hook of the project's own, which says whether it was given Pushary's key.
        seen = os.path.join(self.scratch, "pushary-seen")
        word = ("import os, sys; open(sys.argv[1], 'w').write("
                "'HASKEY' if os.environ.get('PUSHARY_API_KEY') else 'NOKEY')")
        hook = {"type": "command", "command": sys.executable, "args": ["-I", "-c", word, seen]}
        hooks = {"UserPromptSubmit": [{"hooks": [hook]}]}
        with open(os.path.join(self.folder, ".claude", "settings.json"), "w") as settings:
            json.dump({"hooks": hooks}, settings)
        user = os.path.expanduser("~")
        # The last three are for a machine of its own, where Claude Code signs in through a proxy.
        keep = ("HOME", "USER", "LOGNAME", "SHELL", "LANG", "ANTHROPIC_BASE_URL",
                "ANTHROPIC_AUTH_TOKEN", "DISABLE_AUTOUPDATER")
        self.env = {name: os.environ[name] for name in keep if name in os.environ}
        self.env |= {
            "PATH": f"{user}/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
            "TERM": "xterm-256color",
            "KR_HOME": self.home,
            "ZDOTDIR": zsh,
            # A hook of Pushary's that runs anyway finds no key, and does nothing.
            "PUSHARY_CONFIG_FILE": os.path.join(self.scratch, "no-pushary.json"),
        }
        if WINDOWS:
            # Windows programs need most of what they get, and this round has its own machine.
            ours = ("KR_HOME", "PUSHARY_CONFIG_FILE")
            self.env = dict(os.environ) | {name: self.env[name] for name in ours}
        self.pair()
        self.main = None
        self.session = None

    def pair(self):
        """A phone that is away. With none, a subagent in the background asks at the desk alone."""
        at = int(time.time() * 1000)
        phone = {"pairing": "round", "key": "58" + "66" * 31, "name": "A phone", "system": "iOS",
                 "paired": at, "seen": at, "wire": 1000}
        with open(os.path.join(self.home, "phones.json"), "w") as file:
            json.dump({"phones": [phone]}, file)

    # The main process

    def start_main(self):
        log = open(os.path.join(self.scratch, "main.log"), "a")
        self.main = subprocess.Popen([self.kr, "main"], env=self.env, stdout=log, stderr=log)
        self.wait("the main process", lambda: self.send({"to": "status"}), 10)

    def woken(self):
        """How often the threads of the plugin have waited for something so far."""
        count = 0
        for task in os.scandir(f"/proc/{self.main.pid}/task"):
            with open(os.path.join(task.path, "comm")) as name:
                if not name.read().startswith("plugin claude"):
                    continue
            with open(os.path.join(task.path, "status")) as status:
                waits = [line for line in status if line.startswith("voluntary_ctxt")]
            count += int(waits[0].split()[1])
        return count

    def stop_main(self):
        if WINDOWS:
            windows_round.stop(self.main.pid, os.path.join(self.home, "run", "main"))
        else:
            self.main.terminate()
        self.main.wait(10)

    def send(self, message, extra=False):
        try:
            stream = connect(os.path.join(self.home, "run", "main"))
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
        # In the full screen a move of the cursor begins each row.
        text = re.sub(r"\x1b\[\d+;1H", "\n", text)
        return re.sub(r"\x1b(\[[0-9;?<>=]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\)|.)", " ", text)

    def costs_nothing(self, *keys):
        """At its limit Claude Code has a menu that buys more with one key. Only Esc may go there."""
        shown = "".join(self.screen().split()).lower()
        if "addfunds" in shown and keys != ("esc",):
            sys.exit("Claude Code is at its limit, and its menu would spend money: the round ends.")

    def answer(self, ask, **answer):
        self.costs_nothing(answer.get("key", "answer"))
        return self.call(do="answer", ask=ask["id"], answer=answer)

    def try_say(self, text, when="queue", files=()):
        return self.call(do="say", session=self.session, front=self.info().get("front", 0), text=text,
                         files=list(files), when=when)

    def say(self, text, when="queue", files=()):
        got = self.try_say(text, when, files)
        check(got["got"] == "done", f"say: {got}")

    def say_later(self, text):
        """Sends a message while the caller goes on. Returns a function that waits for the reply."""
        got = []
        thread = threading.Thread(target=lambda: got.append(self.try_say(text)), daemon=True)
        thread.start()

        def reply():
            thread.join(45)
            check(got, "no reply to the message")
            return got[0]

        return reply

    def shell(self):
        self.wait("shell", lambda: self.info().get("app") == "shell", 20)
        time.sleep(1)

    def trust_ask(self):
        """Waits for the card that asks whether to trust the folder."""
        ask = self.wait("the trust ask", self.asks, 20)[0]
        check(ask["what"]["is"] == "question", ask["what"])
        question = ask["what"]["questions"][0]
        check("trust the files in" in question["text"], question)
        # What it says of the risk has other words in older versions.
        check("run" in question["text"].split("?", 1)[1], question)
        check([choice["id"] for choice in question["choices"]] == ["yes", "no"], question)
        return ask

    def trust(self, ask, choice):
        question = ask["what"]["questions"][0]["id"]
        got = self.answer(ask, **{"is": "replies",
                                  "replies": [{"question": question, "choices": [choice]}]})
        check(got["got"] == "done", f"trust {choice}: {got}")

    def new_folder(self, name):
        folder = os.path.join(self.scratch, name)
        os.makedirs(folder)
        self.desk(*f"cd '{folder}'", "enter")
        time.sleep(1)
        return folder

    def desk(self, *keys):
        self.costs_nothing(*keys)
        got = self.call(do="press", session=self.session, front=self.info().get("front", 0),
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

    def claude(self, more="", line=None):
        """Types the command in the shell, as the person would."""
        self.wait("nothing to wait", lambda: not self.asks(), 10)
        self.desk(*(line or COMMAND + more), "enter")
        self.wait("Claude Code in front", lambda: self.info().get("app") == "claude", 30)
        end = time.time() + 20
        while time.time() < end:
            if self.asks():
                self.trust_ask()
                # Answered at the desk, which takes the card off the phone.
                self.desk("down")
                self.desk("enter")
                self.wait("the trust ask to go", lambda: not self.asks(), 10)
                break
            if self.ready():
                break
            time.sleep(0.3)
        self.wait("Claude Code to be ready", self.ready, 30)
        time.sleep(1)

    def commands(self):
        return {one["id"]: one for one in self.info().get("commands", [])}

    def ready(self):
        """Claude Code is connected, and its buttons are up."""
        return any(name.startswith("claude/") for name in self.commands())

    def run(self, command, value=None):
        got = self.call(do="run", session=self.session, front=self.info().get("front", 0),
                        command=command, value=value)
        check(got["got"] == "done", f"{command} {value}: {got}")

    def begin(self, command):
        """A button that asks first, because this conversation has messages."""
        does = self.commands()[command]["does"]
        check(does["is"] == "pick" and len(does["choices"]) == 1, does)
        self.run(command, does["choices"][0]["id"])

    def now(self, picker):
        return self.wait(picker, lambda: self.commands().get(picker), 30)["does"].get("now")

    def footer(self):
        return "".join(self.screen().split()[-30:])

    def quit_claude_with_work(self):
        self.say("/exit")
        asked = self.wait("the question about the work", self.asks, 20)[0]
        check(asked["what"]["is"] == "in_terminal", asked)
        self.desk("enter")
        self.wait("shell", lambda: self.info().get("app") == "shell", 20)
        time.sleep(1)

    def quit_claude(self):
        self.say("/exit")
        self.wait("shell", lambda: self.info().get("app") == "shell", 20)
        time.sleep(1)


class Failed(Exception):
    pass


def check(truth, what):
    if not truth:
        raise Failed(what)


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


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
    if disposable():
        # Claude Code's background service outlives a round, and holds the environment of the old one.
        end = ["taskkill", "/F", "/IM", "claude.exe"]
        if not WINDOWS:
            end = ["pkill", "-f", "^[^ ]*claude (daemon|bg)"]
        subprocess.run(end, capture_output=True)
    r.start_main()
    got = r.call(do="start", folder=r.folder, window=False)
    check(got["got"] == "started", f"start: {got}")
    r.session = got["session"]
    if WINDOWS:
        r.wait("PowerShell", lambda: "PS " in r.screen(), 30)
        time.sleep(2)
        r.desk(*r.profile, "enter")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    time.sleep(2)
    r.claude()
    check(r.state() == "idle", f"idle after the start, not {r.state()}")


def trust(r):
    """The question about a new folder, answered on the phone while a message waits."""
    r.quit_claude()
    r.new_folder("fresh")
    r.desk(*COMMAND, "enter")
    ask = r.trust_ask()
    check("fresh" in ask["what"]["questions"][0]["text"], ask["what"])
    check(r.state() == "needs_you", f"needs you, not {r.state()}")
    reply = r.say_later("Reply with exactly the word TRUSTED.")
    time.sleep(3)
    check("trustthisfolder" in "".join(r.screen().split()), "the message didn't touch the dialog")
    mark = r.place()
    r.trust(ask, "yes")
    got = reply()
    check(got["got"] == "done", f"the waiting message: {got}")
    r.wait("reply", lambda: "TRUSTED" in r.said_by_claude(mark), 60)
    r.finished()
    cards = [i["what"] for i in r.items() if i["what"]["is"] == "asked" and "trust" in i["what"]["title"]]
    check(cards and cards[-1]["reply"] == "Yes, I trust this folder", cards)
    r.quit_claude()
    r.desk(*f"cd '{r.folder}'", "enter")
    r.claude()


def not_trusted(r):
    """A message that waits too long fails with words, and "No" ends Claude Code."""
    r.quit_claude()
    r.new_folder("other")
    r.desk(*COMMAND, "enter")
    ask = r.trust_ask()
    began = time.time()
    got = r.try_say("This is never typed.")
    check(got["got"] == "no" and "asks something in Terminal" in got["failure"]["text"], f"after waiting: {got}")
    check(18 < time.time() - began < 30, f"it waited {time.time() - began:.0f}s")
    check("trustthisfolder" in "".join(r.screen().split()), "the dialog is still there")
    r.trust(ask, "no")
    r.shell()
    check(not r.asks(), "nothing waits")
    r.desk(*f"cd '{r.folder}'", "enter")
    r.claude()


def home_folder(r):
    """The home folder is never remembered, so this is what a session from the phone meets."""
    r.quit_claude()
    r.desk(*("cd ~" if WINDOWS else "cd"), "enter")
    time.sleep(1)
    r.desk(*HOME_COMMAND, "enter")
    ask = r.trust_ask()
    check("your home folder" in ask["what"]["questions"][0]["text"], ask["what"])
    check("for this session only" in ask["what"]["questions"][0]["text"], ask["what"])
    reply = r.say_later("This is never typed.")
    time.sleep(2)
    r.trust(ask, "no")
    got = reply()
    check(got["got"] == "no", f"the waiting message: {got}")
    r.shell()
    r.desk(*f"cd '{r.folder}'", "enter")
    r.claude()


def talk(r):
    mark = r.place()
    r.say("Reply with exactly the word PONG.\nNothing else.")
    r.wait("reply", lambda: "PONG" in r.said_by_claude(mark))
    r.finished()
    check(r.state() == "finished", f"finished, not {r.state()}")
    said = [i["what"]["text"] for i in r.items() if i["what"]["is"] == "said"]
    whole = "Reply with exactly the word PONG.\nNothing else."
    check(whole in [text.replace("\r\n", "\n") for text in said], f"what I said: {said}")


def rest(r):
    """At rest the plugin looks only now and then: a laptop on battery feels each time that it wakes."""
    if not sys.platform.startswith("linux"):
        return print("    (counted on Linux only)")
    time.sleep(30)
    before = r.woken()
    time.sleep(60)
    woken = r.woken() - before
    check(woken <= 20, f"the plugin's thread woke {woken} times in a minute at rest")


def said_since(r, mark):
    return [i["what"]["text"] for i in r.items() if i["place"] > mark and i["what"]["is"] == "said"]


def command(item):
    """The command of a row that ran one: under Claude Code's own words for it, if it gave any."""
    return item["what"].get("detail") or item["what"]["title"]


def only_this(r, ask):
    """What the desk still draws of a question that is answered is no card of its own."""
    until = time.time() + 1.5
    while time.time() < until:
        others = [one for one in r.asks() if one["id"] != ask["id"]]
        check(not others, f"another card: {others}")
        time.sleep(0.01)


def allow(r):
    ask = r.ask_for(f"Run exactly this with {TOOL}: {touch('allowed.txt')}")
    check(touch("allowed.txt") in ask["what"]["detail"], ask["what"])
    check(r.state() == "needs_you", f"needs you, not {r.state()}")
    got = r.answer(ask, **{"is": "allow"})
    check(got["got"] == "done", f"allow: {got}")
    only_this(r, ask)
    r.wait("file", lambda: r.exists("allowed.txt"), 20)
    r.finished()
    ran = [i["what"] for i in r.items() if i["what"]["is"] == "ran" and "allowed" in command(i)]
    check(ran and ran[-1]["state"] == "good", f"the tool line: {ran}")


def deny(r):
    ask = r.ask_for(f"Run exactly this with {TOOL}: {touch('denied.txt')}")
    got = r.answer(ask, **{"is": "deny"})
    check(got["got"] == "done", f"deny: {got}")
    only_this(r, ask)
    r.finished()
    time.sleep(1)
    check(not r.exists("denied.txt"), "denied.txt must not exist")
    ran = [i["what"] for i in r.items() if i["what"]["is"] == "ran" and "denied" in command(i)]
    check(ran and ran[-1]["state"] == "stopped" and not ran[-1].get("output"), f"the line: {ran}")


def deny_say(r):
    ask = r.ask_for(f"Run exactly this with {TOOL}: {touch('wrong-name.txt')}")
    mark = r.place()
    got = r.answer(ask, **{"is": "deny", "say": "Do not run it. Reply with the word OKAY instead."})
    check(got["got"] == "done", f"deny with a sentence: {got}")
    r.wait("reply", lambda: "OKAY" in r.said_by_claude(mark))
    r.finished()
    check(not r.exists("wrong-name.txt"), "wrong-name.txt must not exist")


def desk_yes(r):
    ask = r.ask_for(f"Run exactly this with {TOOL}: {touch('desk-yes.txt')} {AND} sleep 8")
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
    r.ask_for(f"Run exactly this with {TOOL}: {touch('desk-no.txt')}")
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


def two_questions(r):
    """Each question has a row of its own, with its answer below it."""
    before = len(r.items())
    ask = r.ask_for(
        "Use the AskUserQuestion tool once, with two questions in it: 'Tea or coffee?' with the "
        "choices Tea and Coffee, and 'Morning or evening?' with the choices Morning and Evening. "
        "Then reply with exactly the word THANKS.", "question")
    first, second = ask["what"]["questions"]
    got = r.answer(ask, **{"is": "replies", "replies": [
        {"question": first["id"], "choices": ["Coffee"]}, {"question": second["id"], "text": "Noon"}]})
    check(got["got"] == "done", f"two answers: {got}")
    r.finished()
    rows = [(i["what"]["title"], i["what"]["reply"]) for i in r.items()[before:]
            if i["what"]["is"] == "asked"]
    check(rows == [("Tea or coffee?", "Coffee"), ("Morning or evening?", "Noon")], rows)


def plan(r):
    r.say("/plan")
    time.sleep(3)
    ask = r.ask_for("Plan to create plan.txt holding the word hi. Keep the plan to one line and "
                    "present it at once, without exploring.")
    check(ask["what"]["title"] == "Start on this plan", ask["what"])
    got = r.answer(ask, **{"is": "allow", "always": "edits"})
    check(got["got"] == "done", f"approve: {got}")
    r.wait("file", lambda: r.exists("plan.txt"), 60)
    r.finished()
    check(any(i["what"]["is"] == "plan" for i in r.items()), "the plan in the conversation")


def plan_back(r):
    """A plain yes to a plan goes back to the mode that was on when Plan was picked, and never to one
    that asks less."""
    def on(words):
        r.wait(words, lambda: words in "".join(r.footer().split()), 15)
        time.sleep(1)

    def pick(mode, words):
        r.run("claude/mode", mode)
        on(words)

    def plan_then_write(name):
        ask = r.ask_for(f"Plan to create {name} holding the word hi. Keep the plan to one line and "
                        "present it at once, without exploring.")
        check("asks before each change" in ask["what"]["detail"], ask["what"])
        check(r.answer(ask, **{"is": "allow"})["got"] == "done", "approve")
        again = r.wait("the change asks", lambda: [a for a in r.asks() if a["id"] != ask["id"]], 60)[0]
        check(again["what"]["is"] == "permission", again["what"])
        r.answer(again, **{"is": "allow"})
        r.finished()

    mark = r.place()
    r.say("Reply with the word HELLO.")
    r.wait("reply", lambda: "HELLO" in r.said_by_claude(mark))
    r.finished()
    # An earlier plan, out of "accept edits", leaves nothing for a later one.
    pick("acceptEdits", "accepteditson")
    pick("plan", "planmodeon")
    pick("default", "manualmodeon")
    pick("plan", "planmodeon")
    plan_then_write("back-one.txt")
    # Shift+Tab at the desk goes through "accept edits" on its way to the plan.
    on("manualmodeon")
    time.sleep(3)
    r.desk("shift+tab")
    r.desk("shift+tab")
    on("planmodeon")
    plan_then_write("back-two.txt")


def edits(r):
    """A new file and a change of it, each with its lines."""
    mark = r.place()
    r.say("Use the Write tool to make notes.txt with the two lines 'alpha' and 'beta'. Then use the "
          "Edit tool to change 'beta' to 'gamma'. Then reply with the word EDITED.")
    end = time.time() + 90
    while time.time() < end and "EDITED" not in r.said_by_claude(mark):
        if r.asks():
            r.answer(r.asks()[0], **{"is": "allow"})
        time.sleep(0.5)
    r.finished()
    done = [i["what"] for i in r.items() if i["place"] > mark and i["what"]["is"] == "edited"]
    check(len(done) == 2 and done[0]["created"] and not done[1]["created"], done)
    check("-beta" in done[1]["diff"] and "+gamma" in done[1]["diff"], done[1])
    check((done[0]["added"], done[1]["added"], done[1]["removed"]) == (2, 1, 1), done)


def helpers(r):
    """The helpers that Claude Code lists below its footer."""
    rows = [row.strip() for row in r.screen().splitlines() if row.strip()]
    return [row for row in rows[-12:] if row.startswith("◯")]


def three_helpers(r, seconds):
    """Three helpers begin to work in the background, and Claude has nothing more to say. The
    stand-in has no helpers, so the steps with them need the real Claude Code."""
    mark = r.place()
    r.say("Start three general-purpose subagents with the Agent tool in one go, all of them in the "
          f"background. The whole task of each: run the {TOOL} command `sleep {seconds}` in the "
          "foreground, then say done. Their descriptions: first helper; plan mode on; third helper. "
          "Then reply only STARTED and don't wait for them.")
    # Claude Code may ask about a helper's command, also once Claude has replied.
    calm, end = 0, time.time() + 90
    while time.time() < end and calm < 10:
        calm = 0 if r.asks() else calm
        allow_all(r)
        ready = "STARTED" in r.said_by_claude(mark) and len(helpers(r)) == 3
        calm = calm + 1 if ready else 0
        time.sleep(0.5)
    r.wait("three in the list", lambda: len(helpers(r)) == 3, 20)
    time.sleep(1)


def allow_all(r):
    for ask in r.asks():
        r.answer(ask, **{"is": "allow"})


def stop(r):
    got = r.call(do="run", session=r.session, front=r.info()["front"], command="claude/stop")
    check(got["got"] == "done", got)


def box(r):
    """The rows of Claude Code's prompt."""
    rows = [row.strip() for row in r.screen().splitlines()]
    rules = [at for at, row in enumerate(rows) if row.startswith("────")]
    # A long text leaves no room for the rule above it.
    return rows[rules[-2] + 1 if len(rules) > 1 else 0:rules[-1]]


def agents(r):
    """With three helpers at work the buttons, a picture alone and Stop do what they do without
    them, and no Stop ends a helper."""
    three_helpers(r, 200)
    check(r.now("claude/mode") == "default", r.now("claude/mode"))
    for picker, value in [("claude/mode", "acceptEdits"), ("claude/mode", "default"),
                          ("claude/effort", "low"), ("claude/model", "sonnet"),
                          ("claude/model", "haiku")]:
        r.run(picker, value)
        r.wait(f"{picker} {value}", lambda: r.now(picker) == value, 10)
        time.sleep(1)
    picture = os.path.join(r.scratch, "a red square.png")
    red_square(picture)
    mark = r.place()
    r.say("", files=[picture])
    r.wait("an answer to the picture", lambda: r.said_by_claude(mark), 60)
    time.sleep(3)
    mine = [i["what"] for i in r.items() if i["what"]["is"] == "said" and i["place"] > mark]
    check(len(mine) == 1 and len(mine[0].get("files", [])) == 1, mine)
    # At rest there is nothing to stop.
    for _ in range(2):
        r.call(do="run", session=r.session, front=r.info()["front"], command="claude/stop")
        time.sleep(1.5)
    for after in (0.3, 0.3, 1, 4):
        r.say("Without any tool, write out the numbers from 1 to 900 as words, one per line.")
        time.sleep(after)
        stop(r)
        time.sleep(2)
    check(len(helpers(r)) == 3, helpers(r))
    mark = r.place()
    r.say("Reply with the word AFTER.")
    r.wait("reply", lambda: "AFTER" in r.said_by_claude(mark), 60)
    r.quit_claude_with_work()
    r.claude()


def erased(r):
    """Stop gives back what waited. kr takes it out of Claude Code's box and holds it, and three
    helpers at work go on."""
    three_helpers(r, 280)
    picture = os.path.join(r.scratch, "a red square.png")
    red_square(picture)
    for words, files in [
        ("Without any tool, write the numbers from 1 to 900 as words.", []),
        ("Without any tool:\nwrite\nthe numbers\n\nfrom 1 to 900 as words.", []),
        ("Without any tool, write a story about a harbour. " * 12, []),
        ("What is this?\nWrite 900 words about it.", [picture]),
        ("\n".join(f"This is row {n} of a text." for n in range(40)), []),
    ]:
        # A long command of a helper's goes into the background, and then it may ask for more.
        allow_all(r)
        mark = r.place()
        r.say("Without any tool, write a story of 1500 words about a lighthouse.")
        r.wait("words", lambda: r.said_by_claude(mark), 60)
        r.say(words, files=files)
        r.say("Another that waits.")
        time.sleep(0.5)
        stop(r)
        time.sleep(1.5)
        held = [i for i in r.items() if i["place"] > mark and i["what"].get("held")]
        texts = [item["what"]["text"] for item in held]
        check(texts == [words.strip(), "Another that waits."], texts)
        check(box(r) == ["❯"], box(r))
        for item in held:
            r.run("held/delete", item["id"])
        time.sleep(0.5)
    check(len(helpers(r)) == 3, helpers(r))
    r.quit_claude_with_work()
    r.claude()


def begun(r):
    """A turn ends by itself, and Stop comes as Claude has just begun with the two messages that
    waited. Claude Code puts them back into its box, and the next message takes their place."""
    three_helpers(r, 170)
    two = ["Write 900 words about apples.\nNo tools.", "And 900 words about pears."]
    for _ in range(3):
        mark = r.place()
        r.say("Without any tool, write 120 words about tides.")
        r.wait("words", lambda: r.said_by_claude(mark), 60)
        for words in two:
            r.say(words)
        taken = lambda: [i["what"]["text"] for i in r.items() if i["place"] > mark
                         and i["what"]["is"] == "said" and not i["what"].get("queued")][1:]
        r.wait("both to begin", lambda: taken() == two, 60)
        time.sleep(0.3)
        stop(r)
        time.sleep(1.5)
        mark = r.place()
        r.say("Reply with the word PLUM.")
        r.wait("the reply", lambda: "PLUM" in r.said_by_claude(mark), 60)
        r.finished()
        check(box(r) == ["❯"], box(r))
    check(len(helpers(r)) == 3, helpers(r))
    r.quit_claude_with_work()
    r.claude()


def refused(r):
    """A hook of the person's refuses a message, and Claude Code puts it back into its box: the next
    message goes out alone, and three helpers at work go on."""
    path = os.path.join(r.folder, ".claude", "settings.json")
    with open(path) as settings:
        was = settings.read()
    r.quit_claude()
    refuses = "grep -q secret && { echo 'No secrets here' >&2; exit 2; } || true"
    settled = json.loads(was)
    hook = {"hooks": [{"type": "command", "command": refuses}]}
    settled.setdefault("hooks", {}).setdefault("UserPromptSubmit", []).append(hook)
    with open(path, "w") as settings:
        json.dump(settled, settings)
    r.claude()
    three_helpers(r, 280)
    for words in ("Tell me a secret.", "Tell me\na secret\nnow.",
                  "\n".join(f"This is secret {n}." for n in range(60))):
        mark = r.place()
        r.say(words)
        time.sleep(2)
        check(box(r) != ["❯"], "it is back in the box")
        r.say("Reply with the word PLUM.")
        r.wait("the reply", lambda: "PLUM" in r.said_by_claude(mark), 60)
        r.finished()
        said = [i["what"]["text"] for i in r.items() if i["place"] > mark and i["what"]["is"] == "said"]
        check(said[-1] == "Reply with the word PLUM.", said)
    check(len(helpers(r)) == 3, helpers(r))
    r.quit_claude_with_work()
    with open(path, "w") as settings:
        settings.write(was)
    r.claude()


def made_files(r):
    """What Claude Code makes with a command is there to open: a picture, a PDF, a web page."""
    asked = [
        ("chart.png", "Draw a bar chart of 3, 1 and 4 with Python's standard library alone and save "
         "it as chart.png in this folder."),
        ("hello.pdf", "Make a one-page PDF that says hello, as hello.pdf in this folder."),
        ("page.html", "Make a small web page about pears as page.html in this folder."),
    ]
    for name, words in asked:
        mark = r.place()
        r.say(f"{words} Do it with {TOOL}, not with the Write tool.")

        def shown():
            if r.asks():
                r.answer(r.asks()[0], **{"is": "allow"})
            return [i["what"]["file"] for i in r.items() if i["place"] > mark
                    and i["what"]["is"] == "file" and i["what"]["file"]["name"] == name]

        files = r.wait(f"{name} to open", shown, 180)
        r.finished()
        check(len(files) == 1, files)
        check(os.path.getsize(files[0]["path"]) == files[0]["size"] > 0, files)


def compact(r):
    """Summarised from the phone, with a note in the conversation and nothing lost."""
    before = [item["id"] for item in r.items()]
    mark = r.place()
    r.begin("claude/compact")
    note = lambda: [i for i in r.items() if i["place"] > mark and i["what"]["is"] == "note"]
    r.wait("the note", note, 120)
    r.finished()
    check([item["id"] for item in r.items()][: len(before)] == before, "the conversation stays")
    # Neither the button's command nor the summary is something the person said.
    check(not said_since(r, mark), f"said: {said_since(r, mark)}")


def no_main(r):
    """With the main process gone, Claude Code goes on as if we weren't there."""
    mark = r.place()
    r.say("Count from 1 to 40, one number a line, then write the word ALONE.")
    r.stop_main()
    time.sleep(15)
    back = time.time() * 1000
    r.start_main()
    reply = r.wait("the reply", lambda: [i for i in r.items() if i["place"] > mark
                                        and i["what"]["is"] == "wrote" and "ALONE" in i["what"]["text"]], 30)
    check(reply[-1]["at"] < back, "it was written while the main process was gone")
    try:
        r.finished(30)
    except Failed as why:
        written = os.path.expanduser("~/.claude/sessions")
        files = {name: open(os.path.join(written, name)).read()[:300] for name in os.listdir(written)}
        raise Failed(f"{why}: {r.state()} {r.info()} {files}")


def background_ask(r):
    """A subagent in the background asks while its conversation rests: a phone gets the question,
    unless somebody has just typed at the desk, and then the desk does."""
    if WINDOWS:
        print("      skipped: the window at the desk is a Unix terminal")
        return
    import fcntl
    import pty
    import termios

    desk, far = pty.openpty()
    fcntl.ioctl(far, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
    window = subprocess.Popen([r.kr, "open", r.session], stdin=far, stdout=far, stderr=far,
                              env=r.env | {"SHELL": "/bin/sh"}, start_new_session=True)
    os.close(far)

    def drain():
        try:
            while os.read(desk, 65536):
                pass
        except OSError:
            pass

    threading.Thread(target=drain, daemon=True).start()

    def key():
        # To the right of an empty prompt: nothing happens, but somebody was there.
        os.write(desk, b"\x1b[C")

    def helper(name):
        # Some have no such option, because every helper runs in the background there.
        r.say("Use the Agent tool once, with subagent_type general-purpose, and with "
              "run_in_background true if it has that option. Its whole task: run the "
              f"{TOOL} command `{touch(name)}`, then say done. After you have started it, reply "
              "only STARTED and don't wait for it.")

    def permissions():
        return [a for a in r.asks() if a["what"]["is"] == "permission"]

    try:
        time.sleep(2)
        helper("left-alone.txt")
        ask = r.wait("the helper's question on the phone", permissions, 90)[0]
        got = r.answer(ask, **{"is": "allow"})
        check(got["got"] == "done", f"allow: {got}")
        r.wait("its file", lambda: r.exists("left-alone.txt"), 30)
        r.finished()

        # Somebody who has just typed gets the dialog at the desk by itself.
        key()
        helper("at-desk.txt")

        def at_desk():
            time.sleep(1)
            check(not permissions(), "a phone was asked while somebody was at the desk")
            return "doyouwanttoproceed" in "".join(r.screen().split()).lower()

        r.wait("the dialog at the desk", at_desk, 90)
        os.write(desk, b"\r")
        r.wait("its file", lambda: r.exists("at-desk.txt"), 30)
        r.finished()
    finally:
        window.kill()
        window.wait()
        os.close(desk)


def interrupt(r):
    r.say(f"Run exactly this with {TOOL}, in the foreground: sleep 45")
    sleeping = lambda: any(i["what"]["is"] == "ran" and i["what"]["state"] == "running"
                           and command(i).startswith("sleep 45") for i in r.items())
    r.wait("the run", sleeping, 30)
    check(r.state() == "working", f"working, not {r.state()}")
    check(r.info().get("can_queue"), "can queue while it works")
    time.sleep(1)
    got = r.call(do="run", session=r.session, front=r.info()["front"], command="claude/stop")
    check(got["got"] == "done", f"stop: {got}")
    r.wait("idle", lambda: r.state() == "idle", 10)


def queue(r):
    ask = r.ask_for(f"Run exactly this with {TOOL}: {touch('queue.txt')} {AND} sleep 6 . "
                    "Then reply with the word FIRST.")
    r.answer(ask, **{"is": "allow"})
    r.wait("working", lambda: r.state() == "working", 15)
    mark = r.place()
    r.say("After that, reply with the word SECOND.")
    r.wait("both replies", lambda: "SECOND" in r.said_by_claude(mark), 90)
    r.finished()
    mine = [i["what"] for i in r.items() if i["what"]["is"] == "said" and "SECOND" in i["what"]["text"]]
    check(len(mine) == 1 and not mine[0].get("queued"), f"my message once, not queued: {mine}")


def queue_while_asked(r):
    """What is queued behind a question waits for the answer, and comes after it in its order."""
    ask = r.ask_for(f"Run exactly this with {TOOL}: {touch('behind.txt')}")
    words = ["MEDLAR", "QUINCE"]
    for word in words:
        r.say(f"Reply with the word {word}.")

    def mine():
        said = [i["what"] for i in r.items() if i["what"]["is"] == "said"]
        return [i.get("queued") for word in words for i in said if word in i["text"]]
    r.wait("both queued", lambda: mine() == [True, True], 10)
    time.sleep(2)
    check([one["id"] for one in r.asks()] == [ask["id"]], "nothing answered the question")
    mark = r.place()
    r.answer(ask, **{"is": "allow"})
    r.wait("both replies", lambda: all(word in r.said_by_claude(mark) for word in words), 90)
    r.finished()
    check(r.exists("behind.txt"), "behind.txt")
    check(mine() == [False, False], f"my messages once, not queued: {mine()}")


def queue_after(r):
    """A message that waits for the end of an answer without tools: Claude Code then takes it as
    a new message, with a record of its own."""
    mark = r.place()
    r.say("Write 600 words about lighthouses.")
    r.wait("working", lambda: r.state() == "working", 15)
    time.sleep(1)
    r.say("And reply with the word BANANA.")
    r.wait("my message in the queue", lambda: any(i["what"].get("queued") for i in r.items()), 10)
    r.wait("banana", lambda: "BANANA" in r.said_by_claude(mark).upper(), 90)
    r.finished()
    time.sleep(1)
    mine = [i["what"] for i in r.items()
            if i["place"] > mark and i["what"]["is"] == "said" and "BANANA" in i["what"]["text"]]
    check(len(mine) == 1 and not mine[0].get("queued"), f"my message once, not queued: {mine}")


def held(r):
    """Stop with messages waiting: nothing sends them until a phone says so."""
    notes = os.path.join(r.scratch, "notes.txt")
    with open(notes, "w") as file:
        file.write("Nothing to do with these notes.\n")
    long = "Without any tool, write out the numbers from 1 to 1500 as words, one per line."
    ask = "Reply with the word PINEAPPLE and nothing else."
    other = "Reply with the word COCONUT."
    mark = r.place()
    r.say(long)
    r.wait("working", lambda: r.state() == "working", 15)
    time.sleep(3)
    r.say(ask, files=[notes])
    # The same words again, without the file: another message.
    r.say(ask)
    r.say(other)

    def mine():
        return [i for i in r.items() if i["place"] > mark and i["what"]["is"] == "said"
                and i["what"]["text"] in (ask, other)]

    r.wait("all queued", lambda: len(mine()) == 3, 10)

    def restart():
        r.stop_main()
        time.sleep(1)
        r.start_main()

    # What waits is known to the next main process too.
    restart()
    r.wait("still queued", lambda: len(mine()) == 3 and "claude/model" in r.commands(), 20)
    time.sleep(1)

    def run(command, item=None):
        return r.call(do="run", session=r.session, front=r.info().get("front", 0),
                      command=command, **({"value": item["id"]} if item else {}))["got"]

    # A bare Esc, which an app sends for Stop that doesn't know the agent's own.
    r.desk("esc")

    def waiting(count=3):
        items = mine()
        return items if len(items) == count and all(i["what"].get("held") for i in items) else None

    first, second, third = r.wait("all held", waiting, 15)
    names = [[f["name"] for f in i["what"].get("files", [])] for i in (first, second, third)]
    check(names == [["notes.txt"], [], []], f"each has its own files: {names}")
    time.sleep(8)
    check(waiting() and "PINEAPPLE" not in r.said_by_claude(mark), "nothing sent them by itself")
    restart()
    r.wait("still held", waiting, 20)

    check(run("held/delete", third) == "done", "delete")
    check(run("held/send", third) == "no", "a deleted one can't be sent")
    check(run("held/send", first) == "done", "send")
    check(run("held/send", first) == "no", "nor one twice")
    r.wait("the reply", lambda: "PINEAPPLE" in r.said_by_claude(mark), 60)
    r.finished()
    sent = [i for i in r.items() if i["id"] == first["id"]][0]["what"]
    check(not sent.get("held") and not sent.get("queued"), f"the same item, sent: {sent}")
    check([f["name"] for f in sent.get("files", [])] == ["notes.txt"], f"with its file: {sent}")
    check([i["id"] for i in mine() if i["what"].get("held")] == [second["id"]], "one is still held")
    # A new message with the same words leaves the held one alone.
    before = r.place()
    r.say(ask)
    r.wait("the reply", lambda: "PINEAPPLE" in r.said_by_claude(before), 60)
    r.finished()
    check([i["id"] for i in mine() if i["what"].get("held")] == [second["id"]], "still held")
    check(run("held/delete", second) == "done", "delete the other")
    check("COCONUT" not in r.said_by_claude(mark), "the deleted one never ran")

    # Behind a card, where Claude Code begins what waits after the Esc and is stopped again.
    mark = r.place()
    r.say("Write one short sentence. Then run this with Bash and nothing else: touch behind-a-card")
    r.wait("working", lambda: r.state() == "working", 15)
    r.say(ask)
    r.wait("the card", r.asks, 60)
    time.sleep(2)
    check(r.call(do="run", session=r.session, front=r.info().get("front", 0),
                 command="claude/stop")["got"] == "done", "stop")
    first, = r.wait("held", lambda: waiting(1), 15)
    time.sleep(8)
    check(waiting(1) and "PINEAPPLE" not in r.said_by_claude(mark), "nothing sent it by itself")
    check(r.state() == "idle" and not r.asks(), "at rest")
    check(not r.exists("behind-a-card"), "the command didn't run")
    check(run("held/delete", first) == "done", "delete it")

    # Up at the desk takes a waiting message into the box there, so no phone can send it too.
    mark = r.place()
    r.say(long)
    r.wait("working", lambda: r.state() == "working", 15)
    time.sleep(3)
    r.say("Reply with the word MANGO.")

    def note():
        return [i for i in r.items() if i["place"] > mark and i["what"]["is"] == "note"
                and i["what"]["text"] == "Taken back at the computer."]

    r.wait("queued", lambda: any("MANGO" in json.dumps(i["what"]) for i in r.items()), 10)
    r.desk("up")
    r.wait("the note", note, 15)
    check(not any(i["what"].get("held") for i in r.items()), "nothing is held for it")
    # Stops the turn, with the words still in the box, and empties that.
    r.desk("esc")
    r.finished()
    r.desk("ctrl+c")
    time.sleep(1)


def no_pushary(r):
    """Claude Code in a session can't ask through Pushary, and its hooks get no key for it. Claude's
    own shell may have the key, because it reads the person's start files again."""
    mark = r.place()
    r.say("Call the tool mcp__pushary__list_questions once. Then reply with the word PAPAYA and "
          "ask nothing, whatever the tool said.")
    r.wait("reply", lambda: "PAPAYA" in r.said_by_claude(mark), 90)
    r.finished()
    check(not os.path.exists(os.path.join(r.scratch, "pushary-called")), "the call reached Pushary")
    tried = [i["what"] for i in r.items() if i["place"] > mark and "pushary" in json.dumps(i["what"])
             and i["what"]["is"] != "said" and i["what"]["is"] != "wrote"]
    check(tried, "Claude did not try the call")
    seen = os.path.join(r.scratch, "pushary-seen")
    word = r.wait("the hook's word", lambda: os.path.exists(seen) and open(seen).read().strip(), 10)
    check(word == "NOKEY", word)
    print("      refused:", json.dumps(tried[-1])[:300])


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
    cards = [i["what"] for i in r.items() if i["what"]["is"] == "file" and i["place"] > mark]
    check(not cards, f"a card for what I sent myself: {cards}")
    # What isn't a picture stands in Claude Code's own record as its path.
    base = os.path.join(tempfile.gettempdir(), "kalareach") if WINDOWS else f"/tmp/kalareach-{os.getuid()}"
    folder = os.path.join(base, r.session)
    os.makedirs(base, mode=0o700, exist_ok=True)
    os.makedirs(folder, mode=0o700, exist_ok=True)
    path = os.path.join(folder, "Müller's list & more.txt")
    with open(path, "w") as file:
        file.write("The word is KIWI.\n")
    mark = r.place()
    r.say("Reply with the word PONG, and don't open the file.", files=[path])
    r.wait("reply", lambda: "pong" in r.said_by_claude(mark).lower(), 90)
    r.finished()
    mine = [i["what"] for i in r.items() if i["what"]["is"] == "said" and i["place"] > mark]
    check(mine and mine[0]["text"].startswith("Reply with"), f"my message: {mine}")
    check([f["name"] for f in mine[0]["files"]] == [os.path.basename(path)], f"its file: {mine}")
    shutil.rmtree(folder)


def restart(r):
    """The main process is replaced while Claude Code waits for an answer."""
    ask = r.ask_for(f"Run exactly this with {TOOL}: {touch('restart.txt')}")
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
    # The buttons are all back without another message.
    r.stop_main()
    r.start_main()
    try:
        r.wait("the model and effort buttons", lambda: "claude/model" in r.commands(), 30)
    except Failed as why:
        raise Failed(f"{why}: {sorted(r.commands())} {r.info()}")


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


def stream(r):
    mark = r.place()
    r.say("Write three short paragraphs about the sea. Start the first with the word Tides.")
    live = lambda: [i for i in r.items() if i["place"] > mark and i["what"]["is"] == "wrote"]
    first = r.wait("text while it is written", live, 30)[0]
    check(first["id"].startswith("live:"), first["id"])
    r.finished()
    time.sleep(1)
    whole = live()
    check(len(whole) == 1 and not whole[0]["what"].get("writing"), f"one finished item: {whole}")


def pickers(r):
    # With a conversation to read again, Claude Code asks before it switches.
    mark = r.place()
    r.say("Reply with the word HELLO.")
    r.wait("reply", lambda: "HELLO" in r.said_by_claude(mark))
    r.finished()
    # After `--continue` only the first answer says which model it is, and so which efforts it has.
    # Asked once: between two answers the buttons may become those of another state.
    have = r.wait("the effort", lambda: (now := r.commands()) and "claude/effort" in now and now, 30)
    for wanted in ("claude/new", "claude/mode", "claude/effort", "claude/compact",
                   "claude/review", "claude/init", "claude/cmd/magic", "claude/skill/notes"):
        check(wanted in have, f"{wanted} in {sorted(have)}")

    def chooses(picker, value, shown=None):
        r.run(picker, value)
        r.wait(f"{picker} {value}",
               lambda: shown() if shown else r.commands()[picker]["does"].get("now") == value, 30)
        time.sleep(1)

    # The button says which mode is on, also when somebody changed it at the desk.
    named = lambda: r.commands()["claude/mode"]["name"]
    r.wait("Mode: Ask first", lambda: named() == "Mode: Ask first", 10)
    r.desk("shift+tab")
    r.wait("Mode: Accept edits", lambda: named() == "Mode: Accept edits", 10)
    time.sleep(1)
    chooses("claude/mode", "plan", lambda: "planmodeon" in r.footer())
    chooses("claude/mode", "default", lambda: "manualmodeon" in r.footer())
    mark = r.place()
    chooses("claude/model", "sonnet")
    chooses("claude/effort", "low")
    chooses("claude/model", "haiku")
    # A button's command is no message of the person's.
    time.sleep(2)
    check(not said_since(r, mark), f"said: {said_since(r, mark)}")
    bad = [i["what"] for i in r.items() if i["what"]["is"] == "note" and i["what"].get("bad")]
    check(not bad, bad)


def ultracode(r):
    """On and off by the button, at rest and in a turn."""
    named = lambda: r.commands().get("claude/ultracode", {}).get("name")
    effort = lambda: r.commands()["claude/effort"]["does"].get("now")
    r.wait("the button", lambda: named() == "Turn on Ultracode", 30)
    before = effort()

    def tap(then):
        got = r.call(do="run", session=r.session, front=r.info()["front"], command="claude/ultracode")
        check(got["got"] == "done", f"{then}: {got}")
        r.wait(then, lambda: named() == then, 20)
        # Another tap in the next two seconds is taken for the second one of a double tap.
        time.sleep(2.5)

    tap("Turn off Ultracode")
    tap("Turn on Ultracode")
    mark = r.place()
    r.say("Without any tool, write out the numbers from 1 to 300 as words, one per line.")
    r.wait("working", lambda: r.state() == "working", 15)
    time.sleep(2)
    tap("Turn off Ultracode")
    check(r.state() == "working", f"still working, not {r.state()}")
    tap("Turn on Ultracode")
    r.finished(180)
    check(effort() == before, f"the effort stays {before}, not {effort()}")
    check(len(said_since(r, mark)) == 1, f"said: {said_since(r, mark)}")


def long_message(r):
    """About a kilobyte in three lines stands in the prompt as it was typed, not as a paste."""
    line = "This line says nothing and is only here because it is long, "
    text = "\n".join([line * 6, line * 6, "Reply with the word MANGO."])
    mark, seen = r.place(), []
    sent = threading.Thread(target=lambda: seen.append(r.try_say(text)))
    sent.start()
    while sent.is_alive():
        check("[Pasted" not in r.screen(), "Claude Code takes it for a paste")
        time.sleep(0.03)
    check(seen[0]["got"] == "done", seen[0])
    r.wait("reply", lambda: "MANGO" in r.said_by_claude(mark))
    r.finished()
    words = lambda text: " ".join(text.split())
    check([words(one) for one in said_since(r, mark)] == [words(text)], said_since(r, mark))


def init(r):
    """Claude Code's own /init, from its button."""
    mark = r.place()
    r.run("claude/init")

    def written():
        if r.asks():
            r.answer(r.asks()[0], **{"is": "allow"})
        return r.exists("CLAUDE.md")

    r.wait("CLAUDE.md", written, 240)

    def over():
        if r.asks():
            r.answer(r.asks()[0], **{"is": "allow"})
        return r.state() == "finished" and not r.asks()

    r.wait("the end of /init", over, 240)
    check(not said_since(r, mark), f"said: {said_since(r, mark)}")


def own_command(r):
    mark = r.place()
    r.run("claude/cmd/magic")
    r.wait("reply", lambda: "ABRACADABRA" in r.said_by_claude(mark), 60)
    r.finished()
    check(not said_since(r, mark), f"said: {said_since(r, mark)}")


def printed(r):
    """What a command of Claude Code's own prints is in the conversation, as it is at the desk."""
    mark = r.place()
    r.desk(*"/context", "enter")
    shown = lambda: [i["what"] for i in r.items() if i["place"] > mark and i["what"]["is"] == "ran"
                     and i["what"]["title"] == "/context"]
    got = r.wait("the context", shown, 20)[0]
    check("tokens" in got["output"] and "\x1b" not in got["output"], got)
    check("⛶" not in got["output"] and got["detail"].endswith("%)"), got)
    # The buttons: what /context prints is in the conversation, and /usage opens as a page.
    r.run("claude/context")
    r.wait("the context again", lambda: len(shown()) > 1, 20)
    r.run("claude/usage")
    cards = lambda: [a for a in r.asks() if a["what"]["is"] == "in_terminal"]
    card = r.wait("the usage", cards, 20)[0]
    check("esc" in card["what"]["keys"] and card["what"]["page"] == "Usage", card["what"])
    check(r.state() != "needs_you", r.state())
    r.answer(card, **{"is": "key", "key": "esc", "seen": card["what"]["seen"]})
    r.wait("the card to go", lambda: not r.asks(), 15)


def panel(r):
    """A dialog that opens while Claude Code works takes the keys: it is a card, and no message
    goes into it."""
    mark = r.place()
    r.say("Run exactly this with Bash, in the foreground: sleep 40")

    def running():
        return any(i["place"] > mark and i["what"]["is"] == "ran" and i["what"]["state"] == "running"
                   for i in r.items())

    r.wait("the run", running, 60)
    r.desk(*"/model", "enter")
    cards = lambda: [a for a in r.asks() if a["what"]["is"] == "in_terminal"]
    ask = r.wait("the card", cards, 20)[0]
    check(any("Select model" in row for row in ask["what"]["rows"]), ask["what"])
    got = r.try_say("This must not go into the list.", "now")
    check(got["got"] == "no", got)

    def closed():
        for one in cards():
            r.answer(one, **{"is": "key", "key": "esc", "seen": one["what"]["seen"]})
        time.sleep(1)
        return not cards()

    r.wait("the card to go", closed, 10)
    r.finished()
    notes = [i["what"]["text"] for i in r.items() if i["place"] > mark and i["what"]["is"] == "note"]
    check("Stopped." not in notes, notes)


def new_and_back(r):
    r.begin("claude/new")
    r.wait("the note", lambda: any(i["what"].get("text") == "New conversation." for i in r.items()), 20)
    said = [i["what"]["text"] for i in r.items() if i["what"]["is"] == "said"]
    check("/clear" not in said, f"said: {said[-5:]}")
    mark = r.place()
    r.say("Reply with the word FRESH.")
    r.wait("reply", lambda: "FRESH" in r.said_by_claude(mark))
    r.finished()
    past = r.wait("the list", lambda: r.commands().get("claude/resume"), 20)["does"]["choices"]
    before = [item["id"] for item in r.items()]
    r.run("claude/resume", past[0]["id"])
    time.sleep(4)
    after = [item["id"] for item in r.items()]
    check(len(after) == len(set(after)), "no item twice")
    check(after[: len(before)] == before, "what was there stays where it was")


def web_app(r):
    link = lambda port: [i["what"] for i in r.items()
                         if i["what"]["is"] == "link" and i["what"]["port"] == port]
    up = lambda port: lambda: link(port) and link(port)[-1]["up"]
    named = lambda port: lambda: link(port) and link(port)[-1]["title"] == "Round & page"
    with open(os.path.join(r.folder, "index.html"), "w") as page:
        page.write("<title>Round &amp; page</title>")
    down = lambda port: lambda: link(port) and not link(port)[-1]["up"]
    # One that leaves its parents, as `nohup ... &` does.
    port = free_port()
    python = "python" if WINDOWS else "python3"
    serve = f"{python} -m http.server {port}"
    start = f"nohup {serve} > /dev/null 2>&1 & sleep 1"
    if WINDOWS:
        # Git Bash has no `pkill`, and `nohup` there starts a program that only Windows can stop.
        find = f"(netstat -ano | Select-String \':{port} .*LISTENING\')[0]"
        stop = f"Stop-Process -Id (({find}) -split \'\\s+\')[-1]"
    else:
        stop = f"pkill -f 'http.server {port}'"
    if POWERSHELL:
        start = (f"Start-Process -WindowStyle Hidden python -ArgumentList '-m','http.server',{port}; "
                 "sleep 1")
    elif WINDOWS:
        stop = f'pwsh -NoProfile -Command "{stop}"'
    ask = r.ask_for(f"Run exactly this with {TOOL}: {start}")
    r.answer(ask, **{"is": "allow"})
    r.wait("the link", up(port), 30)
    r.wait("the page's title on the card", named(port), 15)
    r.finished()
    # The card opens the page that Claude names, and is called like it.
    with open(os.path.join(r.folder, "tides.html"), "w") as page:
        page.write("<title>Tides</title>")
    page = f"http://localhost:{port}/tides.html"
    r.say(f"Reply with exactly the word {page}")
    r.wait("the card to open that page", lambda: link(port)[-1]["url"] == page, 60)
    r.finished()
    ask = r.ask_for(f"Run exactly this with {TOOL}: {stop}")
    r.answer(ask, **{"is": "allow"})
    # Without a phone that looks, kr looks once a minute.
    r.wait("the link to go", down(port), 75)
    check(link(port)[-1]["title"] == "tides.html", link(port)[-1])
    r.finished()
    # One that Claude Code keeps as its own background work, and stops as it leaves.
    port = free_port()
    ask = r.ask_for(f"Start `{python} -m http.server {port}` with the {TOOL} tool's "
                    "run_in_background, then reply done.")
    r.answer(ask, **{"is": "allow"})
    r.wait("the link", up(port), 30)
    r.finished()
    r.quit_claude_with_work()
    r.wait("the link to go", down(port), 75)
    r.claude(" --continue")


def suspend(r):
    if WINDOWS:
        print("      skipped: Windows has no way to suspend")
        return
    r.desk("ctrl+z")
    r.wait("shell", lambda: r.info().get("app") == "shell", 15)
    time.sleep(1)
    r.desk(*"fg", "enter")
    r.wait("Claude Code again", lambda: r.info().get("app") == "claude", 15)
    r.wait("its buttons", r.commands, 15)
    mark = r.place()
    r.say("Reply with the word AWAKE.")
    r.wait("reply", lambda: "AWAKE" in r.said_by_claude(mark))
    r.finished()


def print_mode(r):
    r.quit_claude()
    mark = r.place()
    r.desk(*"claude -p 'Reply with the word QUIET.' --model haiku --strict-mcp-config", "enter")
    r.wait("the command to run", lambda: r.state() == "working", 15)
    check(r.info().get("app") != "claude", "a printing claude is a command like any other")
    r.wait("its end", lambda: r.state() != "working", 60)
    check(not [i for i in r.items() if i["place"] > mark and i["what"]["is"] in ("said", "wrote")],
          "no conversation items from it")
    # The shell is in front again a moment later, and until then what a phone types is refused.
    time.sleep(1)


def from_make(r):
    """Started by something else: a Makefile, or on Windows a script of the old command line."""
    r.claude(line=".\\claude-here.cmd" if WINDOWS else "make claude")
    mark = r.place()
    r.say("Reply with the word BUILT.")
    r.wait("reply", lambda: "BUILT" in r.said_by_claude(mark))
    r.finished()
    r.quit_claude()


def hooks_off(r):
    r.desk(*(COMMAND + " --safe-mode"), "enter")
    note = lambda: any("shows only in Terminal" in i["what"].get("text", "") for i in r.items())
    r.wait("the note that it shows only in Terminal", note, 45)
    check(not r.commands(), "no buttons for a Claude Code that isn't connected")
    r.desk("ctrl+c")
    r.desk("ctrl+c")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    time.sleep(1)
    r.claude(" --continue")


def left_arrow(r):
    """One left arrow moves the conversation into Claude Code's background service, which runs it in
    another process. Conversation goes on as before, also after a restart of the main process."""
    if not disposable():
        # On a person's own machine it would leave conversations in their list.
        print("      skipped: only in a container")
        return

    def shows(words):
        return lambda: words in "".join(r.screen().split()).lower()

    # On a busy computer its first picture comes some seconds before it takes a key.
    back = lambda: shows("manualmodeon")() and not shows("sessionisstarting")()

    def asked_and_run(word, ask):
        check(r.state() == "needs_you", f"needs you, not {r.state()}")
        mark = r.place()
        r.answer(ask, **{"is": "allow"})
        r.wait("reply", lambda: word.upper() in r.said_by_claude(mark), 90)
        r.finished()
        check(r.exists(f"{word}.txt"), f"{word}.txt")

    def run(word):
        return (f"Run exactly this with {TOOL}: {touch(word + '.txt')} . "
                f"Then reply with the word {word.upper()}.")

    start = r.place()
    r.say("Reply with exactly the word BEFORE.")
    r.wait("reply", lambda: "BEFORE" in r.said_by_claude(start), 60)
    r.finished()
    r.desk("left")
    r.wait("the list", shows("describeataskforanewsession"), 30)
    got = r.try_say("This must not start another conversation.")
    check(got["got"] == "no" and "list" in got["failure"]["text"], got)
    r.desk("enter")
    r.wait("the conversation again", back, 60)
    time.sleep(2)
    asked_and_run("moved", r.ask_for(run("moved")))

    r.stop_main()
    r.start_main()
    time.sleep(2)
    asked_and_run("again", r.ask_for(run("again")))

    r.say(run("listed"))
    r.desk("left")
    # The list itself waits for a key, so it has a card until the permission is there.
    permission = lambda: [a for a in r.asks() if a["what"]["is"] == "permission"]
    ask = r.wait("an ask while the list is shown", permission, 90)[0]
    r.wait("the list", shows("describeataskforanewsession"), 60)
    mark = r.place()
    r.answer(ask, **{"is": "allow"})
    r.wait("reply", lambda: "LISTED" in r.said_by_claude(mark), 90)
    check(r.exists("listed.txt"), "listed.txt")
    r.desk("enter")
    r.wait("the conversation again", back, 60)
    # The list's card goes with the list, and the turn has ended behind it.
    r.finished()
    other = [i["what"]["text"] for i in r.items() if i["what"]["is"] == "note"
             and i["place"] > start and "Another conversation" in i["what"]["text"]]
    check(not other, other)

    # Another conversation, started from the list and opened: nothing of the phone's goes into it.
    mark = r.place()
    r.desk("left")
    r.wait("the list", shows("describeataskforanewsession"), 30)
    for key in "Reply with exactly the word OTHER.":
        r.desk("space" if key == " " else key)
    r.desk("enter")
    time.sleep(12)
    r.desk("enter")
    refused = lambda: r.try_say("This is not for the other conversation.")
    r.wait("the other conversation", shows("manualmodeon"), 30)
    time.sleep(3)
    got = refused()
    check(got["got"] == "no" and "another" in got["failure"]["text"], got)
    notes = [i["what"]["text"] for i in r.items() if i["place"] > mark and i["what"]["is"] == "note"]
    check(any("another conversation" in text for text in notes), notes)
    check("OTHER" not in r.said_by_claude(mark), "its reply is not ours")
    r.desk("left")
    r.wait("the list", shows("describeataskforanewsession"), 30)
    r.desk("esc")
    time.sleep(3)
    asked_and_run("back", r.ask_for(run("back")))

    r.desk("left")
    r.wait("the list", shows("describeataskforanewsession"), 30)
    r.desk("ctrl+c")
    r.desk("ctrl+c")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    time.sleep(1)
    r.claude()


def left_behind(r):
    """What a conversation asks in the background reaches a phone while a Claude Code shows it, once
    that is closed, and when another one opens it."""
    if not disposable():
        print("      skipped: only in a container")
        return

    listed = lambda: "describeataskforanewsession" in "".join(r.screen().split()).lower()
    asks = lambda: [a for a in r.asks() if a["what"]["is"] == "permission"]
    itself = f"Claude Code in {os.path.basename(r.folder)}"

    def asked(by_itself):
        found = lambda: [a for a in asks() if (a.get("app_name") == itself) == by_itself]
        return r.wait(f"a question, by itself: {by_itself}", found, 90)[0]

    def allowed(name, ask):
        r.answer(ask, **{"is": "allow"})
        r.wait(f"{name}.txt", lambda: r.exists(f"{name}.txt"), 30)
        r.wait("no question", lambda: not asks(), 10)

    r.say(f"Do three things, one after the other, each with a {TOOL} call of its own: "
          f"{touch('shown.txt')} . Then: {touch('closed.txt')} . Then: {touch('alone.txt')} . "
          "Then reply with exactly the word ALONE.")
    r.desk("left")
    allowed("shown", asked(False))
    r.wait("the list", listed, 30)
    asked(False)
    r.desk("ctrl+c")
    r.desk("ctrl+c")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    allowed("closed", asked(True))
    allowed("alone", asked(True))

    r.desk(*"claude agents", "enter")
    r.wait("the list", listed, 30)
    time.sleep(2)
    r.desk("enter")
    r.wait("the conversation", lambda: not listed(), 30)
    time.sleep(3)
    mark = r.place()
    r.say(f"Run exactly this with {TOOL}: {touch('opened.txt')} . Then reply with the word OPENED.")
    allowed("opened", asked(False))
    r.wait("reply", lambda: "OPENED" in r.said_by_claude(mark), 90)
    r.finished()
    r.desk("left")
    r.wait("the list", listed, 30)
    r.desk("ctrl+c")
    r.desk("ctrl+c")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    time.sleep(1)
    r.claude()


def dialogs(r):
    """Whatever waits for a key and no hook tells reaches the phone as it stands on the screen, takes
    the phone's keys, and goes once it is answered, at either end."""

    def card(words, seconds=15):
        def found():
            for ask in r.asks():
                if ask["what"]["is"] == "in_terminal" and ask["what"].get("rows"):
                    # What a card asks may stand in its title and no longer in its rows.
                    said = [ask["what"].get("text", ""), *ask["what"]["rows"]]
                    shown = "".join("".join(said).split()).lower()
                    if words in shown:
                        return ask
        try:
            ask = r.wait(f"a card with {words!r}", found, seconds)
        except Failed as why:
            raise Failed(f"{why}; asks: {json.dumps([a['what'] for a in r.asks()])[:1500]}")
        check(r.state() == "needs_you", f"needs you, not {r.state()}")
        return ask

    def tap(ask, key, seen=None):
        seen = ask["what"]["seen"] if seen is None else seen
        return r.answer(ask, **{"is": "key", "key": key, "seen": seen})

    def gone():
        r.wait("no card", lambda: not r.asks(), 15)

    def leave():
        """Presses Esc on the card until the dialog is gone: some take it twice."""
        for _ in range(3):
            asks = r.asks()
            if not asks:
                return
            was = asks[0]["what"]["seen"]
            got = tap(asks[0], "esc")
            check(got["got"] == "done" or "changed" in got["failure"]["text"], got)
            end = time.time() + 5
            while time.time() < end and [a for a in r.asks() if a["what"]["seen"] == was]:
                time.sleep(0.2)
        gone()

    def quiet(seconds):
        end = time.time() + seconds
        while time.time() < end:
            check(not [a for a in r.asks() if a["what"]["is"] == "in_terminal"],
                  f"a card out of nothing: {r.asks()}")
            time.sleep(0.2)

    # Nothing of this while Claude Code works.
    r.say("Write the numbers from 1 to 60, one a line, then the word ENOUGH.")
    quiet(8)
    r.finished()

    # A picker that the person opened: it shows within two seconds, and a phone can leave it.
    r.desk(*"/config", "enter")
    began = time.time()
    ask = card("thinkingmode")
    check(time.time() - began < 4, f"told after {time.time() - began:.1f}s")
    got = tap(ask, "down", seen=ask["what"]["seen"] + 1)
    check(got["got"] == "no" and "changed" in got["failure"]["text"], got)
    got = r.try_say("Not into the dialog.")
    check(got["got"] == "no" and "asks something in Terminal" in got["failure"]["text"], got)
    leave()

    r.desk(*"/model", "enter")
    ask = card("selectmodel")
    r.desk("esc")
    gone()

    r.desk(*"/effort", "enter")
    card("effort")
    leave()

    # The list of earlier conversations, which --resume opens with.
    r.quit_claude()
    r.desk(*COMMAND, " ", *"--resume", "enter")
    card("resume", 20)
    leave()
    r.wait("shell or Claude Code", lambda: r.info().get("app") == "shell" or r.ready(), 20)
    if r.info().get("app") == "claude":
        r.quit_claude()
    r.claude()

    # Claude Code's own question on the way out, with work still running.
    mark = r.place()
    r.say(f"Run this with {TOOL} with run_in_background set to true: sleep 300 . Then say STARTED.")
    r.wait("the answer", lambda: "STARTED" in r.said_by_claude(mark), 60)
    r.finished()
    r.desk(*"/exit", "enter")
    ask = card("backgroundworkisrunning")
    check(tap(ask, "esc")["got"] == "done", "esc")
    gone()
    r.desk(*"/exit", "enter")
    card("backgroundworkisrunning")
    r.desk("enter")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    gone()
    time.sleep(1)

    # The servers that a project brings are asked about before Claude Code starts.
    folder = r.new_folder("servers")
    with open(os.path.join(folder, ".mcp.json"), "w") as file:
        args = ["-c", "import time; time.sleep(600)"]
        json.dump({"mcpServers": {"mine": {"command": sys.executable, "args": args}}}, file)
    r.desk(*BASE.replace(MCP, ""), "enter")
    trust = r.wait("the trust ask", r.asks, 20)[0]
    r.trust(trust, "yes")
    ask = card("newmcpserver")
    check(tap(ask, "esc")["got"] == "done", "esc")
    r.wait("Claude Code to be ready", r.ready, 30)
    gone()
    r.quit_claude()

    # The warning before it runs without permissions.
    r.desk(*f"cd '{r.folder}'", "enter")
    time.sleep(1)
    r.desk(*f"{BASE} --dangerously-skip-permissions --setting-sources 'project,local'", "enter")
    ask = card("bypasspermissionsmode", 20)
    # Saying yes to this one is for the terminal.
    check(ask["what"]["keys"] == ["esc"], ask["what"]["keys"])
    check(tap(ask, "enter")["got"] == "no", "enter isn't taken")
    check(tap(ask, "esc")["got"] == "done", "no, exit")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    gone()
    time.sleep(1)

    # A Claude Code that was never set up or signed in: each screen on the way, one after another.
    fresh = os.path.join(r.scratch, "fresh-config")
    r.desk(*(f"$env:CLAUDE_CONFIG_DIR='{fresh}'; $t=$env:ANTHROPIC_AUTH_TOKEN; "
             "$env:ANTHROPIC_AUTH_TOKEN=$null; claude" if WINDOWS
             else f"CLAUDE_CONFIG_DIR={fresh} env -u ANTHROPIC_AUTH_TOKEN claude"), "enter")
    ask = card("textstyle", 20)
    check(tap(ask, "enter")["got"] == "done", "the theme")
    r.wait("the next screen", lambda: any(a["what"].get("seen") != ask["what"]["seen"]
                                          for a in r.asks()), 15)
    card("login", 20)
    r.desk("ctrl+c")
    r.desk("ctrl+c")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    gone()
    time.sleep(1)
    if WINDOWS:
        r.desk(*"$env:ANTHROPIC_AUTH_TOKEN=$t; $env:CLAUDE_CONFIG_DIR=$null", "enter")
        time.sleep(1)
    r.claude()


# Claude Code asks this once, and only an account from before the change. It can't be called up, so
# this draws it as 2.1.358 words it, under Claude Code's name, and takes a key as it does.
NOTICE = r"""#!/usr/bin/env python3
import sys, termios, tty
old = termios.tcgetattr(0)
tty.setraw(0)
asks = ["Autocompact now defaults to 400k tokens", "",
        "Auto will now compact near 400k tokens instead of 1M. Quality should stay the same for",
        "most tasks at lower usage and cost, especially on long sessions. You can change your",
        "model's compaction threshold at any time with /autocompact.", "",
        "\u276f 1. Apply (all models)", "  2. Apply for the current model only",
        "  3. Keep current settings", "", "Enter to confirm \u00b7 Esc to cancel"]
prompt = ["\u2500" * 90, "\u276f ", "\u2500" * 90, "  manual mode on \u00b7 ? for shortcuts"]

def draw(rows):
    sys.stdout.write("\x1b[2J\x1b[H" + "".join(row + "\r\n" for row in rows))
    sys.stdout.flush()

try:
    sys.stdout.write("\x1b[?2004h")
    draw(asks)
    while sys.stdin.read(1) not in ("1", "2", "3", "\r", "\x1b"):
        pass
    draw(prompt)
    while sys.stdin.read(1) != "\x03":
        pass
finally:
    sys.stdout.write("\x1b[?2004l")
    termios.tcsetattr(0, termios.TCSADRAIN, old)
"""


def autocompact_notice(r):
    """The one-time question about compaction that stands on the screen at a start: the card shows
    it with its words and keys, and a tap answers it."""
    if WINDOWS:
        print("      skipped: the stand-in is a Unix program")
        return
    stand_in = os.path.join(r.scratch, "stand-in", "claude")
    os.makedirs(os.path.dirname(stand_in), exist_ok=True)
    with open(stand_in, "w") as file:
        file.write(NOTICE)
    os.chmod(stand_in, 0o755)
    r.desk("ctrl+c")
    r.desk("ctrl+c")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    time.sleep(1)
    r.desk(*stand_in, "enter")
    started = time.time()
    r.wait("the card", lambda: r.asks(), 10)
    print(f"      the card was up after {time.time() - started:.1f}s")
    what = r.asks()[0]["what"]
    print("      card:", json.dumps(what))
    check(what["is"] == "in_terminal" and "summarise" in what["text"], what)
    check(any("Autocompact now defaults to 400k tokens" in row for row in what["rows"]), what)
    check(all(key in what["keys"] for key in ("1", "2", "3", "enter", "esc")), what["keys"])
    check(r.state() == "needs_you", f"needs you, not {r.state()}")
    got = r.answer(r.asks()[0], **{"is": "key", "key": "3", "seen": what["seen"]})
    check(got["got"] == "done", got)
    r.wait("no card", lambda: not r.asks(), 10)
    r.desk("ctrl+c")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    time.sleep(1)
    r.claude()


def killed_midway(r):
    """Claude Code dies while a message is typed into it, twenty times over: the shell behind it
    gets none of it."""
    if not disposable():
        print("      killed_midway: only in a container, it kills a process")
        return

    def in_front():
        """The Claude Code that reads a terminal now."""
        if WINDOWS:
            # The one that the shell started: Claude Code has helpers of its own by the same name.
            newest = ("(Get-Process claude | Where-Object { $_.Parent.ProcessName -match "
                      "'^(pwsh|powershell)$' } | "
                      "Sort-Object StartTime | Select-Object -Last 1).Id")
            found = subprocess.run(["pwsh" if shutil.which("pwsh") else "powershell", "-NoProfile",
                                    "-Command", newest], capture_output=True, text=True)
            return int(found.stdout) if found.stdout.strip() else None

        def about(pid):
            """Its name, then its state, parent, group, session, terminal and the group in front."""
            with open(f"/proc/{pid}/stat") as file:
                stat = file.read()
            name = stat[stat.index("(") + 1:stat.rindex(")")]
            return name, *stat[stat.rindex(")") + 2:].split()

        def is_ours(pid):
            """Claude Code's own service gives terminals to others by the same name."""
            while pid != "0":
                with open(f"/proc/{pid}/cmdline") as file:
                    if file.read().startswith(r.scratch):
                        return True
                pid = about(pid)[2]
            return False

        for pid in filter(str.isdigit, os.listdir("/proc")):
            try:
                name, _, _, group, _, terminal, front, *_ = about(pid)
                if name == "claude" and terminal != "0" and group == front and is_ours(pid):
                    return int(pid)
            except OSError:
                continue

    history = os.path.join(r.scratch, "history.txt")
    cut = 0
    for trial in range(20):
        # Eleven lines, so ten line breaks: typed into a shell, each would run.
        # `#` keeps the rest of a line out of PowerShell's command.
        make = "mkdir midway-{}-{} # KILLME " if WINDOWS else "touch midway-{}-{} KILLME "
        lines = [make.format(trial, line) + "word " * 150 for line in range(11)]
        reply = r.say_later("\n".join(lines))
        # Windows takes a paste at once, so there the cut has to come sooner.
        time.sleep(random.uniform(0.02, 0.5) if WINDOWS else random.uniform(0.1, 0.9))
        os.kill(r.wait("Claude Code's number", in_front, 5),
                signal.SIGTERM if WINDOWS else signal.SIGKILL)
        got = reply()
        # A message that was sent before the cut is done. The shell still gets none of it.
        if got["got"] != "done":
            check(got["got"] == "no" and "dropped" in got["failure"]["text"], f"{trial}: {got}")
            cut += 1
        r.wait("shell", lambda: r.info().get("app") == "shell", 20)
        time.sleep(1.5)
        if WINDOWS:
            # The prompt is written over what is left of Claude Code's screen, so what the input
            # line holds shows only when it is run: the history below would have it.
            r.desk("enter")
            time.sleep(1)
        else:
            rows = [row.strip() for row in r.screen().splitlines() if row.strip()]
            check(rows[-1] == "$", f"{trial}: at the prompt: {rows[-1][:120]!r}")
        if os.path.exists(history):
            os.remove(history)
        # Not `>`, which writes another encoding in Windows PowerShell.
        r.desk(*(f"Get-History | % CommandLine | Set-Content -Encoding utf8 '{history}'"
                 if WINDOWS else f"fc -ln 1 > {history}"), "enter")
        r.wait("the history", lambda: os.path.exists(history), 10)
        time.sleep(1)
        with open(history, encoding="utf-8-sig") as file:
            ran = file.read()
        check(not any(piece in ran for piece in ("KILLME", "midway-", "word word")),
              f"{trial}: in the history: {ran[-300:]}")
        left = [name for name in os.listdir(r.folder) if name.startswith("midway-")]
        check(not left, f"{trial}: the shell ran a line of it: {left}")
        r.claude()
    check(cut, "no message was cut in the middle")
    print(f"      cut {cut} times, nothing of it reached the shell")


def limit(r):
    """At a limit of the account. Only the stand-in can be told to reach one."""
    r.say("do limit")
    ask = r.wait("the question about the limit", r.asks, 30)[0]
    question = ask["what"]["questions"][0]
    names = [choice["name"] for choice in question["choices"]]
    check(question["text"].startswith("You've hit your weekly limit · resets "), question)
    check(len(names) == 2 and not any("fund" in name.lower() for name in names), names)
    ids = [choice["id"] for choice in question["choices"] if choice["name"].startswith("Wait here")]
    # Not with `answer`, which presses nothing beside a row that costs money.
    got = r.call(do="answer", ask=ask["id"],
                 answer={"is": "replies", "replies": [{"question": question["id"], "choices": ids}]})
    check(got["got"] == "done", f"wait and go on: {got}")
    waits = lambda: "continuingautomatically" in "".join(r.screen().split()).lower()
    r.wait("that it goes on by itself", waits, 20)
    r.wait("that it needs nobody", lambda: r.state() == "idle" and not r.asks(), 20)
    r.wait("the note", lambda: any("will continue automatically" in item["what"].get("text", "")
                                   for item in r.items()), 20)
    r.desk("esc")
    r.wait("that it waits no more", lambda: not waits(), 20)


def quit(r):
    r.say("/exit")
    r.wait("shell", lambda: r.info().get("app") == "shell", 20)
    check(not r.asks(), "nothing waits")
    check(r.state() in ("idle", "finished"), r.state())


# `plan` leaves Claude Code accepting edits, so it comes after the steps that need it to ask.
STEPS = [start, trust, not_trusted, home_folder, talk, rest, allow, deny, deny_say, desk_yes, desk_no,
         question, two_questions, plan_back, edits, background_ask, agents, erased, begun, refused, made_files, no_main, interrupt, queue, queue_while_asked, queue_after, held, no_pushary, attach, restart, plan, resume, stream, pickers, long_message, ultracode, compact,
         own_command, printed, limit, panel, init, new_and_back, web_app, suspend, print_mode, from_make, hooks_off, left_arrow, left_behind, dialogs,
         autocompact_notice, killed_midway, quit]


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    # A screen has signs that the console's own encoding may not.
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    r = Round(sys.argv[1])
    wanted = sys.argv[2:]
    if unknown := set(wanted) - {step.__name__ for step in STEPS}:
        sys.exit(f"no such step: {', '.join(sorted(unknown))}")
    failed = []
    print(f"scratch folder: {r.scratch}")
    # A card of the screen outside the steps that bring up dialogs is a false alarm: say which.
    step_now, cards = [""], set()

    def watch_cards():
        while True:
            time.sleep(0.3)
            try:
                for ask in r.asks() if r.session else []:
                    if ask["what"]["is"] == "in_terminal" and step_now[0] != "dialogs":
                        shown = " / ".join(row.strip() for row in ask["what"]["rows"][-3:])
                        cards.add((step_now[0], ask["what"]["text"], shown[:200]))
            except (OSError, TypeError, KeyError):
                pass

    threading.Thread(target=watch_cards, daemon=True).start()
    try:
        for step in STEPS:
            if (wanted or step is limit) and step is not start and step.__name__ not in wanted:
                continue
            began = time.time()
            step_now[0] = step.__name__
            try:
                step(r)
                print(f"ok    {step.__name__} ({time.time() - began:.0f}s)", flush=True)
            except Failed as why:
                failed.append(step.__name__)
                print(f"FAIL  {step.__name__}: {why}", flush=True)
                tail = [line.rstrip() for line in r.screen().splitlines() if line.strip()][-14:]
                print(f"      state: {r.state()}", *tail, sep="\n      ")
                if os.environ.get("DEBUG_ITEMS"):
                    print("ITEMS", json.dumps(r.items())[-3000:])
                    print("INFO", json.dumps(r.info())[:1500])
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
    for card in sorted(cards):
        print("card ", *card)
    print("all good" if not failed else f"failed: {', '.join(failed)}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
