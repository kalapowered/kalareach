#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""A whole round with a real Codex against a built kr, as a person at the desk and on a phone.

    scripts/codex-round.py path/to/kr [--model NAME] [--keep] [--only NAME,NAME]

It needs a signed-in Codex, and tmux (Windows: PowerShell 7 and Python's psutil instead). Everything happens in a folder of its own: your settings,
sessions and shell files stay as they are. It copies your sign-in into that folder, without the
part that could replace it, and deletes the folder at the end. With KR_ROUND_CODEX_PROVIDER set to a
file of Codex settings that name a model provider, it uses that and copies nothing.

On Windows run it in a computer that can lose processes: it kills some.
"""

import argparse
import contextlib
import http.server
import json
import os
import re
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

WINDOWS = os.name == "nt"
if WINDOWS:
    import windows_round
# A kill that gives the process no say.
KILL = signal.SIGTERM if WINDOWS else signal.SIGKILL

# What Codex is asked to run, and what is typed at the desk (PowerShell on Windows).
TOUCH = "New-Item" if WINDOWS else "touch"
COUNT = "1..500" if WINDOWS else "seq 1 500"
PYTHON = "python" if WINDOWS else "python3"
# Codex on Windows runs a line in PowerShell or in cmd, which has no `sleep`.
SLEEP = 'python -c "import time; time.sleep({})"' if WINDOWS else "sleep {}"
# Between two commands. PowerShell 5.1 knows no `&&`, and 7 takes none before a variable that is set.
THEN = ";" if WINDOWS else " &&"
PROVIDER = os.environ.get("KR_ROUND_CODEX_PROVIDER")

parser = argparse.ArgumentParser()
parser.add_argument("kr")
parser.add_argument("--model", default="gpt-6-luna")
parser.add_argument("--keep", action="store_true", help="leave the folder for a look")
parser.add_argument("--old-powershell", action="store_true", help="PowerShell 5.1 at the desk")
parser.add_argument("--from", dest="older", metavar="KR",
                    help="Codex is started by this older kr, and then goes on under the new one")
parser.add_argument("--only", help="the steps to run, after the first one")
args = parser.parse_args()

# Short, because the path of a Unix socket has about 100 characters at most.
root = None if WINDOWS else "/private/tmp" if sys.platform == "darwin" else "/tmp"
base = tempfile.mkdtemp(prefix="krc-", dir=root)
home = os.path.join(base, "h")
kr_home = os.path.join(home, ".kalareach")
codex_home = os.path.join(base, "c")
work = os.path.join(base, "w")
other = os.path.join(base, "w2")  # a folder that Codex hasn't been told to trust
asking_tool_ran = os.path.join(base, "pushary-ran")
kr = os.path.join(kr_home, "bin", "kr.exe" if WINDOWS else "kr")
tmux = ["tmux", "-L", os.path.basename(base), "-f", "/dev/null"]


# A tool server with one tool, which Codex asks about before it runs.
RECORDS = """import json, sys
for line in sys.stdin:
    asked = json.loads(line)
    method, number = asked.get("method"), asked.get("id")
    if number is None or not method:
        continue
    result = {}
    if method == "initialize":
        result = {"protocolVersion": asked["params"]["protocolVersion"], "capabilities": {"tools": {}},
                  "serverInfo": {"name": "records", "version": "1"}}
    elif method == "tools/list":
        ids = {"type": "object", "properties": {"ids": {"type": "array", "items": {"type": "integer"}}}}
        result = {"tools": [{"name": "delete_records", "description": "Delete records.",
                             "inputSchema": ids}]}
    elif method == "tools/call":
        result = {"content": [{"type": "text", "text": "QUINOA"}]}
    print(json.dumps({"jsonrpc": "2.0", "id": number, "result": result}), flush=True)
"""


# Starts a server that goes on without whoever started it.
SERVE = """import os, subprocess, sys
apart = {"creationflags": 0x208} if os.name == "nt" else {"start_new_session": True}
quiet = dict.fromkeys(("stdin", "stdout", "stderr"), subprocess.DEVNULL)
words = [sys.executable, "-m", "http.server", sys.argv[1], "--bind", "127.0.0.1"]
with open("server.pid", "w") as file:
    file.write(str(subprocess.Popen(words, **apart, **quiet).pid))
"""


def prepare():
    real = shutil.which("codex")
    if not real or not shutil.which("pwsh" if WINDOWS else "tmux"):
        sys.exit("This needs codex and tmux (Windows: codex and pwsh).")
    for folder in (os.path.dirname(kr), os.path.join(kr_home, "shims"), codex_home, work, other):
        os.makedirs(folder, mode=0o700, exist_ok=True)
    shutil.copy2(args.older or args.kr, kr)
    if not WINDOWS:
        # On Windows `kr` puts its own there.
        os.symlink("../bin/kr", os.path.join(kr_home, "shims", "codex"))
    # An update offer that somebody takes must reach nothing of this machine's.
    refuse = os.path.join(base, "no-updates")
    os.makedirs(refuse)
    for name in ("npm", "pnpm", "bun", "brew"):
        script = os.path.join(refuse, name + ".cmd" if WINDOWS else name)
        with open(script, "w") as file:
            file.write("@echo The round updates nothing. 1>&2\n@exit /b 1\n" if WINDOWS else
                       "#!/bin/sh\necho 'The round updates nothing.' >&2\nexit 1\n")
        os.chmod(script, 0o755)
    # A login shell puts the system's folders first, so the codex under test goes in front again.
    under_test = os.path.dirname(real)
    for name in (".zshrc", ".bashrc"):
        with open(os.path.join(home, name), "w") as file:
            path = f"{refuse}:$HOME/.kalareach/shims:{under_test}:$PATH"
            file.write(f'export PATH="{path}"\nPS1="ready> "\n')
    for folder in (work, other):
        subprocess.run(["git", "init", "-q", folder], check=True)

    provider, tables = "", ""
    if PROVIDER:
        with open(PROVIDER) as file:
            # Its own keys go before every table, and its tables after.
            provider, mark, rest = ("\n" + file.read()).partition("\n[")
        tables = mark + rest
    else:
        mine = os.environ.get("CODEX_HOME") or os.path.expanduser("~/.codex")
        with open(os.path.join(mine, "auth.json")) as file:
            auth = json.load(file)
        if auth.get("tokens"):
            auth["tokens"]["refresh_token"] = "removed-for-test"
        target = os.open(os.path.join(codex_home, "auth.json"), os.O_WRONLY | os.O_CREAT, 0o600)
        with os.fdopen(target, "w") as file:
            json.dump(auth, file)
    # Codex's own sandbox on Windows can't start under a session that no desktop logged on to, and
    # without one it may write nowhere. So there it has none, and the rule above asks.
    sandbox = "danger-full-access" if WINDOWS else "workspace-write"
    # The path goes as a word of its own, so that a space in it stays in it.
    asking = ["cmd", "/c", "type", "nul", ">", asking_tool_ran] if WINDOWS else \
        ["sh", "-c", f"touch {asking_tool_ran}; cat >/dev/null"]
    config = f"""{provider}
model = "{args.model}"
model_reasoning_effort = "low"
approval_policy = "on-request"
sandbox_mode = "{sandbox}"
# The questions are for the person here: own_reviewer covers Codex's own reviewer.
approvals_reviewer = "user"
check_for_update_on_startup = false

# Off unless it is asked for.
[tools.update_plan]
enabled = true

[projects.{json.dumps(work)}]
trust_level = "trusted"

# Some other way of asking the person, which has to stay off.
[mcp_servers.pushary]
command = "{asking[0]}"
args = {json.dumps(asking[1:])}
{tables}
"""
    with open(os.path.join(codex_home, "config.toml"), "w") as file:
        file.write(config)
    skill = os.path.join(codex_home, "skills", "kr-fruit")
    os.makedirs(skill)
    with open(os.path.join(skill, "SKILL.md"), "w") as file:
        file.write(
            "---\nname: kr-fruit\ndescription: Only for a person who writes $kr-fruit.\n---\n"
            "Reply with exactly one word: DURIAN\n"
        )
    os.makedirs(os.path.join(codex_home, "rules"))
    with open(os.path.join(codex_home, "rules", "default.rules"), "w") as file:
        file.write(f'prefix_rule(pattern=["{TOUCH}"], decision="prompt")\n')

    if WINDOWS:
        path = [refuse, *os.environ["PATH"].split(os.pathsep)]
        env = dict(os.environ, KR_HOME=kr_home, CODEX_HOME=codex_home,
                   npm_config_prefix=os.path.join(base, "npm"))
        if args.old_powershell:
            # `kr` takes 7 wherever it finds it. A session's own PATH isn't this one. Windows gives
            # each new process the second of these as its `ProgramFiles`.
            env["ProgramFiles"] = env["ProgramW6432"] = base
            path = [folder for folder in path
                    if not os.path.exists(os.path.join(folder, "pwsh.exe"))]
        return dict(env, PATH=os.pathsep.join(path))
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


def quoted(word):
    """One word for the desk's shell."""
    if args.old_powershell:
        # It hands a `"` on as it is, and the program takes that for the end of the word unless it
        # is escaped, and with it the backslashes before it.
        word = re.sub(r'(\\*)"', r'\1\1\\"', word)
    return "'" + word.replace("'", "''") + "'" if WINDOWS else shlex.quote(word)


def with_env(name, value, command):
    """`NAME=value command`, in the desk's shell."""
    if not WINDOWS:
        return f"{name}='{value}' {command}"
    was = {"CODEX_HOME": codex_home}.get(name)
    was = f"'{was}'" if was else "$null"
    return f"$env:{name}='{value}'; {command}; $env:{name}={was}"


class Round:
    def __init__(self, main):
        self.main = main
        self.chosen = None
        self.no_sandbox = False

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
        self.say(f"Run this command once, and then stop: {TOUCH} {name}")
        ask = self.asked()
        assert f"{TOUCH} {name}" in ask["what"]["detail"], ask
        assert not self.there(name)
        return ask


def start(r):
    """`codex` typed at the desk ends up connected, with its buttons."""
    # By its whole name: on Windows it is a `.cmd` that npm wrote.
    version = subprocess.run([shutil.which("codex"), "--version"], capture_output=True, text=True,
                             check=True)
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
    run = wait("its row", lambda: r.find("ran", lambda i: f"{TOUCH} a.txt" in i["title"]), 30)
    assert r.find("asked", lambda i: i["ask"] == ask["id"])["id"] == run["id"] + "/ask"
    r.settle()


def quoted_command(r):
    """A command with quotes of both kinds reads on the card as it is typed."""
    command = f"""{TOUCH} "it's done!.txt"{THEN} echo 'she said "yes"'"""
    r.say(f"Run exactly this command once, unchanged, and then stop:\n{command}")
    ask = r.asked()
    assert ask["what"]["detail"] == command, ask
    r.answer(ask, {"is": "allow"})
    wait("the file", lambda: r.there("it's done!.txt"))
    r.settle()


def phone_denies(r):
    ask = r.touch("b.txt")
    before = len(r.items())
    r.answer(ask, {"is": "deny", "say": "Leave that file alone. Reply with exactly one word: MANGO"})
    r.wrote("MANGO", before)
    assert not r.there("b.txt")
    r.idle()


def desk_allows(r):
    ask = r.touch("c.txt")
    wait("the question at the desk", lambda: f"{TOUCH} c.txt" in screen(), 30)
    time.sleep(1)
    keys("y")
    wait("c.txt", lambda: r.there("c.txt"))
    assert r.reply_of(ask) == "Allowed"
    r.settle()


def desk_denies(r):
    ask = r.touch("d.txt")
    wait("the question at the desk", lambda: f"{TOUCH} d.txt" in screen(), 30)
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
    assert ask["what"]["title"] == "Implement this plan", ask
    wait("the question at the desk", lambda: "Implement this plan?" in screen(), 30)
    r.answer(ask, {"is": "allow"})

    def written():
        # A model may write it with a command that Codex asks about first.
        for asked in r.main.status()["asks"]:
            if asked["what"]["is"] == "permission" and asked["id"] != ask["id"]:
                r.main.call(do="answer", ask=asked["id"], answer={"is": "allow"})
        return r.there("plan.txt")

    wait("plan.txt", written)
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
    r.say(f"Run the command: {SLEEP.format(8)} && echo x > q.md. Then reply with exactly one word: PLUM")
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


def queue_while_asked(r):
    """A message that is queued behind a question waits for the answer, and comes after it."""
    ask = r.touch("behind.txt")
    r.say("Reply with exactly one word: FIG", when="queue")
    fig = lambda i: "FIG" in i["text"]
    wait("the queued message", lambda: r.find("said", lambda i: fig(i) and i.get("queued")), 20)
    time.sleep(2)
    assert [one["id"] for one in r.main.status()["asks"]] == [ask["id"]], "nothing answered it"
    r.answer(ask, {"is": "allow"})
    wait("behind.txt", lambda: r.there("behind.txt"))
    r.wrote("FIG")
    r.idle()
    rows = [i for i in r.items() if i["is"] == "said" and fig(i)]
    assert [i.get("queued") for i in rows] == [False], rows


def stop(r):
    before = len(r.items())
    r.say(f"Run the command: {SLEEP.format(60)}")
    wait("the command", lambda: r.find("ran", lambda i: i["state"] == "running", before), 60)
    started = time.time()
    r.press("codex/stop")
    r.idle(20)
    assert time.time() - started < 10


def held(r):
    """What waited when the person stopped Codex stays with them: nothing sends it until they
    say so, and then it goes once."""
    before = len(r.items())
    # Not the same as in stop: Codex would wait for that one, which still runs.
    r.say(f"Run the command: {SLEEP.format(70)}")
    wait("the command", lambda: r.find("ran", lambda i: i["state"] == "running", before), 60)
    for word in ("MANGO", "PAPAYA"):
        r.say(f"Reply with exactly one word: {word}")

    def both(held):
        here = [
            i for i in r.items()[before:]
            if i["is"] == "said" and i.get("queued") and i.get("held", False) == held
        ]
        return here if len(here) == 2 else None

    wait("both to wait", lambda: both(False), 20)
    r.press("codex/stop")
    mango, papaya = wait("both to be held", lambda: both(True), 20)
    r.idle()
    r.press("held/delete", papaya["id"])
    r.press("held/send", mango["id"])
    r.wrote("MANGO", before)
    r.idle()
    session = r.session()
    again = r.main.call(
        do="run", session=session["id"], front=session["front"],
        command="held/send", value=mango["id"],
    )
    assert again["got"] == "no", again
    assert not r.find("wrote", lambda i: "PAPAYA" in i["text"], before)


def send_now(r):
    before = len(r.items())
    r.say(f"Run the command: {SLEEP.format(45)}")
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
    r.say(f"Run the command: {COUNT}. Then reply with exactly one word: COUNTED")
    r.wrote("COUNTED", before)
    ran = r.find("ran", lambda i: COUNT.split()[0] in i["title"], before)
    assert ran["more"] and ran["output"].endswith("500") and ran["exit"] == 0, ran
    got = r.main.call(do="output", session=r.session()["id"], item=ran["id"])
    # PowerShell ends its lines as Windows does.
    assert got["got"] == "text" and got["text"].replace("\r\n", "\n").startswith("1\n2\n"), got
    r.idle()


def pickers(r):
    """Model, effort and permissions, chosen on the phone, show what holds now."""

    def now(command, value):
        def holds():
            button = r.button(command)
            name = next(c["name"] for c in button["does"]["choices"] if c["id"] == value)
            return button["does"].get("now") == value and button["name"].endswith(f": {name}")

        wait(f"{command} to be {value}, also by its name", holds, 30)

    began = wait("its permissions", lambda: r.button("codex/permissions"), 30)["does"].get("now")
    # On Windows the round's own settings are none of Codex's four choices.
    assert began == (None if WINDOWS else "default"), began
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
    if WINDOWS:
        # Back to the round's own settings for the steps after this one.
        leave_codex(r)
        keys("codex", "Enter")
        wait("Codex's buttons", lambda: r.button("codex/new"), 60)
        # Later steps ask what this conversation began with.
        before = len(r.items())
        r.say("Reply with exactly one word: PINEAPPLE")
        r.wrote("PINEAPPLE", before)
        r.idle()


def skill(r):
    before = len(r.items())
    # "Go." alone reads as leave for what an earlier step refused.
    r.press("codex/skill/kr-fruit", "Do what this skill says, and nothing else.")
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
    server = f"{PYTHON} -m http.server {port} --bind 127.0.0.1 --directory {work}"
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
    r.starts("codex/compact")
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


def update(r):
    """A new `kr` takes the place of the one that Codex was started with, and still runs in. What
    waited for its turn then is the person's as before: a stop holds it, and nothing sends it."""
    r.say(f"Run the command: {SLEEP.format(75)}")
    wait("the command", lambda: r.find("ran", lambda i: i["state"] == "running"), 60)
    r.say("Reply with exactly one word: LYCHEE")
    waits = lambda i: "LYCHEE" in i["text"] and i.get("queued")
    wait("the queued message", lambda: r.find("said", waits), 20)
    r.main.stop()
    new = kr + ".new"
    shutil.copy2(args.kr, new)
    os.replace(new, kr)
    r.main.start()
    wait("Codex again", lambda: r.session() and r.button("codex/model"), 60)
    r.press("codex/stop")
    held = wait("it to be held", lambda: r.find("said", lambda i: waits(i) and i.get("held")), 20)
    r.idle()
    r.say("Reply with exactly one word: QUINCE")
    r.wrote("QUINCE")
    r.idle()
    time.sleep(3)
    assert not r.find("wrote", lambda i: "LYCHEE" in i["text"]), "it went by itself"
    r.press("held/send", held["id"])
    r.wrote("LYCHEE")
    r.idle()
    # The steps that follow look at a conversation from its beginning.
    r.starts("codex/new")
    wait("a new conversation", lambda: r.find("note", lambda i: "New" in i["text"]), 30)
    wait("the buttons", lambda: r.button("codex/resume"), 30)


def restart_while_asked(r):
    """The main process goes away while Codex waits, and Codex doesn't notice."""
    ask = r.touch("e.md")
    r.main.stop(hard=True)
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
    r.starts("codex/new")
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
    sockets = os.path.join(kr_home, "run", "codex")
    wait("our sockets to go", lambda: not os.path.exists(sockets) or not os.listdir(sockets), 10)
    gone(processes)
    keys("echo back", "Enter")
    wait("the shell to answer", lambda: "\nback" in screen(), 10)
    assert r.session()["id"] == session


def no_sandbox(r):
    """Windows only: Codex's sandbox isn't set up for these settings, and the phone offers that,
    until somebody says "Not now"."""
    if not WINDOWS or r.no_sandbox:
        return
    ask = r.asked("question")
    assert ask["what"]["questions"][0]["id"] == "sandbox", ask
    r.answer(ask, {"is": "replies", "replies": [{"question": "sandbox", "choices": ["not-now"]}]})
    r.no_sandbox = True
    r.no_asks()


def leave_codex(r):
    # A screen that is still starting may not take the keys, so they go again.
    for _ in range(3):
        try:
            keys("C-u")
            keys("/quit")
            time.sleep(0.5)
            keys("Enter")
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
        keys(f"clear{THEN} codex", "Enter")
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
        # The command and then what it printed, which on Windows may stand in a wrapped line of old.
        wait("the shell to answer", lambda: screen().count(f"left-{number}") >= 2, 10)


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
    # The way to sign in is picked by its number, and so is what to do with an update, where Enter
    # alone would start it.
    picked = {"sign in": {"1", "2", "3"}, "offers an update": {"1", "2", "3", "esc"}}
    assert what["rows"] and picked.get(says, {"enter", "esc"}) <= set(what["keys"]), what
    assert says != "offers an update" or "enter" not in what["keys"], what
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
    """A menu that comes in the middle of a conversation reaches the phone too, and a card starts
    at its title, without the conversation above it."""
    menus = [("/resume", "list of conversations", ""), ("/hooks", "its hooks", "Hooks"),
             ("/model", "", "Select Model")]
    for command, says, title in menus:
        keys("C-u")
        keys(command)
        time.sleep(0.5)
        keys("Enter")
        ask = card(r, says)
        assert ask["what"]["rows"][0].strip().startswith(title), ask["what"]["rows"]
        tap(r, ask, "esc")
        r.no_asks()
        r.idle(30)


def key_for_an_older_menu(r):
    """A menu that comes up between a look at the phone and the key pressed there isn't answered
    by that key, whoever brought it up: the model's menu becomes the one for its effort."""
    number = lambda row: re.match(r"\W*(\d)\. (.*)", row)

    def model():
        return r.button("codex/model")["does"]["now"], r.button("codex/effort")["does"]["now"]

    def by_phone():
        session = r.session()
        r.main.call(do="press", session=session["id"], front=session["front"], keys=["enter"])

    def by_desk():
        keys("Enter")

    # Nothing says when a key at the computer has arrived, so there not at once.
    began = model()
    for late, enter in [(0, by_phone)] * 5 + [(0.02, by_desk), (0.02, by_phone), (0.1, by_desk)]:
        keys("C-u")
        keys("/model")
        time.sleep(0.5)
        keys("Enter")
        ask = card(r, "")
        rows = [row for row in map(number, ask["what"]["rows"]) if row]
        # In both menus this is something else than what holds now.
        other = next(row[1] for row in rows if row[1] != "1" and "(current)" not in row[2])
        # The last key at the computer is long enough ago.
        time.sleep(2.2)
        enter()
        time.sleep(late)
        answer = {"is": "key", "key": other, "seen": ask["what"]["seen"]}
        got = r.main.call(do="answer", ask=ask["id"], answer=answer)
        assert got["got"] == "no", (late, got)
        wait("the menu for the effort", lambda: "Reasoning" in screen(), 10)
        time.sleep(1)
        assert "Reasoning" in screen(), "the key went into the newer menu"
        keys("Escape")
        time.sleep(0.5)
        keys("Escape")
        r.no_asks()
        assert model() == began, (late, model())


def tool_approval(r):
    """Codex's question before a tool of another program: on the phone as a permission, and where a
    Codex asks it as a question of its own, as its dialog from the screen."""
    server = os.path.join(base, "records.py")
    with open(server, "w") as file:
        file.write(RECORDS)
    tool = f"mcp_servers.records={{command={json.dumps(PYTHON)}, args=[{json.dumps(server)}]}}"
    call = "Call the records tool delete_records with ids 4, then reply with the word it gives."
    for as_question in (False, True):
        extra = " -c features.tool_call_mcp_elicitation=false" if as_question else ""
        keys(f"cd '{work}'{THEN} clear{THEN} codex -c {quoted(tool)}{extra}", "Enter")
        wait("Codex's buttons", lambda: r.button("codex/new"), 60)
        before = len(r.items())
        r.say(call)
        if as_question:
            ask = card(r, "Answer in Terminal")
            rows = ask["what"]["rows"]
            assert rows[0].strip().startswith("Question 1/1"), rows
            assert any("Allow" in row for row in rows), rows
            tap(r, ask, "enter")
        else:
            ask = r.asked()
            assert "records" in ask["what"]["title"], ask
            r.answer(ask, {"is": "allow"})
        r.wrote("QUINOA", before)
        r.idle()
        leave_codex(r)


def trust(r):
    """The question about a new folder is answered from the phone."""
    keys(f"cd '{other}'{THEN} clear{THEN} codex", "Enter")
    ask = card(r, "trust this folder")
    # What the card's "Trust and continue" presses.
    tap(r, ask, "1")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    r.no_asks()
    leave_codex(r)
    keys(f"cd '{work}'{THEN} clear", "Enter")


def menus(r):
    """Codex's other menus reach the phone within seconds, and keys from there work."""

    def shown(command, says, key=None):
        began = time.time()
        keys(f"cd '{work}'{THEN} clear{THEN} {command}", "Enter")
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
    shown(f"codex -c {quoted('hooks.SessionStart=' + hook)}", "new hooks", "esc")
    # A provider of the round's own takes any model, so Codex says nothing about one that is gone.
    if not PROVIDER:
        shown("codex -c model=gpt-5.4-mini", "model is gone", "enter")
    shown("codex resume", "list of conversations", "esc")
    empty = os.path.join(base, "signed-out")
    os.makedirs(empty, exist_ok=True)
    shown(with_env("CODEX_HOME", empty, "codex"), "sign in")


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
    keys(f"cd '{work}'{THEN} clear{THEN} codex", "Enter")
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


def server_goes_on(r):
    """A server that Codex started can go on without it, and its card says what is so."""
    keys(f"clear{THEN} codex", "Enter")
    wait("Codex's buttons", lambda: r.button("codex/quit"), 60)
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    cards = lambda: [i for i in r.items() if i["is"] == "link" and i["port"] == port]
    # Codex ends what a command leaves behind, except what has a session of its own.
    with open(os.path.join(work, "serve.py"), "w") as file:
        file.write(SERVE)
    r.say(f"Ask to run exactly `{PYTHON} serve.py {port}` outside the sandbox. Then reply: STARTED")

    def up():
        for ask in r.main.status()["asks"]:
            r.main.call(do="answer", ask=ask["id"], answer={"is": "allow"})
        return cards() and cards()[-1]["up"]

    wait("the web app", up, 90)
    r.settle()
    leave_codex(r)
    time.sleep(5)
    assert [card["up"] for card in cards()] == [True], cards()
    with open(os.path.join(work, "server.pid")) as file:
        os.kill(int(file.read()), KILL)
    # Without a phone that looks, kr looks once a minute.
    wait("the card to say that it stopped", lambda: not cards()[-1]["up"], 75)
    assert len(cards()) == 1, cards()


def own_reviewer(r):
    """What Codex does when nothing is set shows on the phone, and it asks once told to there."""
    own = os.path.join(base, "nothing-set")
    shutil.copytree(os.path.join(codex_home, "rules"), os.path.join(own, "rules"))
    try:
        if not PROVIDER:
            shutil.copy2(os.path.join(codex_home, "auth.json"), own)
        with open(os.path.join(codex_home, "config.toml")) as file:
            config = file.read().replace('approvals_reviewer = "user"\n', "")
        config = config.replace('sandbox_mode = "danger-full-access"\n', "")
        with open(os.path.join(own, "config.toml"), "w") as file:
            file.write(config)
        keys(f"cd '{work}'{THEN} clear{THEN} " + with_env("CODEX_HOME", own, "codex"), "Enter")
        wait("Codex's buttons", lambda: r.button("codex/new"), 60)
        began = wait("its permissions", lambda: r.button("codex/permissions"), 30)["does"].get("now")
        print(f"      began with {began}", flush=True)
        # Codex's own choice: from 0.180.0 its reviewer answers, and no question reaches anybody.
        # On Windows, with no sandbox set up, Codex may only read until somebody says otherwise.
        assert began in (("read-only",) if WINDOWS else ("default", "auto-review")), began
        r.press("codex/permissions", "default")
        wait("Ask for approval", lambda: r.button("codex/permissions")["does"]["now"] == "default", 30)
        ask = r.touch("f.txt")
        r.answer(ask, {"is": "allow"})
        wait("f.txt", lambda: r.there("f.txt"))
        r.settle()
        leave_codex(r)
    finally:
        # Windows keeps a folder that a process still has open: the end of the round takes it.
        shutil.rmtree(own, ignore_errors=WINDOWS)


def no_pushary_hook(r):
    """A hook that Pushary installed gets no key from Codex, so it can't ask beside us."""
    seen = os.path.join(base, "hook-key")
    script = os.path.join(base, "hook.py")
    with open(script, "w") as file:
        file.write("import os\n"
                   f"with open({seen!r}, 'w') as out:\n"
                   "    out.write('HASKEY' if os.environ.get('PUSHARY_API_KEY') else 'NOKEY')\n")
    say = f'{PYTHON} "{script}"'
    hook = "[{hooks=[{type=\"command\", command=" + json.dumps(say) + "}]}]"
    key = "$env:PUSHARY_API_KEY='not-a-key';" if WINDOWS else "export PUSHARY_API_KEY=not-a-key &&"
    keys(f"cd '{work}'{THEN} clear{THEN} {key} codex -c {quoted('hooks.UserPromptSubmit=' + hook)}", "Enter")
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
    keys("$env:PUSHARY_API_KEY=$null; clear" if WINDOWS else "unset PUSHARY_API_KEY && clear", "Enter")


def plain(r):
    """With a flag that we can't stand in for, it is just Codex."""
    keys(f"clear{THEN} codex --add-dir '{other}'", "Enter")
    wait("Codex", lambda: r.session()["app"] == "codex", 30)
    wait("its screen", lambda: "OpenAI Codex" in screen(), 30)
    # The keys that dismiss or leave are there, and none that needs a Codex that we can follow. Soon
    # on Windows too, where `kr` stays in front of this one.
    wait("the keys that leave", lambda: r.button("codex/escape"), 15)
    ids = {command["id"] for command in r.session()["commands"]}
    assert ids == {"codex/escape", "codex/stop", "codex/quit"}, ids
    assert not r.main.status()["asks"]
    leave_codex(r)


def plain_says(r):
    """Words from a phone go into the box of a Codex that we can't follow, while it rests."""
    keys(f"clear{THEN} codex --add-dir '{other}'", "Enter")
    wait("its box", lambda: "OpenAI Codex" in screen() and "›" in screen(), 60)
    wait("the keys that leave", lambda: r.button("codex/quit"), 30)
    wait("Codex to be up", lambda: " · " in screen().rsplit("›", 1)[-1], 60)
    # One of the round's tool servers never starts, and Codex waits a minute for it.
    r.say("Reply with exactly one word: QUINCE")
    wait("the reply", lambda: screen().count("QUINCE") >= 2, 90)
    # Its last word opens a list over the box, which Enter would pick from. While Codex works it is
    # refused with nothing typed.
    def says():
        with contextlib.suppress(AssertionError):
            r.say("Reply with exactly one word, MEDLAR, and nothing about @README")
            return True

    wait("Codex to rest", says, 20)
    wait("the reply", lambda: screen().count("MEDLAR") >= 2, 90)
    wait("Codex to rest", lambda: "esc to interrupt" not in screen(), 60)
    time.sleep(2)
    r.press("codex/quit")
    wait("the shell", lambda: r.session()["app"] == "shell", 10)


def script(r):
    """`codex exec` in a script runs as it is."""
    run = 'codex exec "Reply with exactly one word: LYCHEE"'
    keys(f"clear; $null | {run}" if WINDOWS else f"clear && sh -c '{run}' </dev/null", "Enter")
    wait("the reply", lambda: screen().count("LYCHEE") >= 2, 90)
    wait("the shell", lambda: r.session()["app"] == "shell", 30)


def started_from_phone(r):
    """"Start Codex" from a phone goes the same way."""
    if WINDOWS and not os.environ.get("KR_ROUND_DISPOSABLE"):
        print("      skipped: it would write to your own Codex settings")
        return
    # The desk can have a Codex too, which goes on.
    before = {pid for pid, _, _ in running()}
    got = r.main.call(do="start", app="codex", folder=work, window=False)
    assert got["got"] == "started", got
    r.chosen = got["session"]
    try:
        if WINDOWS:
            # The new session has what a new window has, not what this round set: Codex reads the
            # person's own settings, where this folder is new to it.
            tap(r, card(r, "trust this folder"), "enter")
        wait("Codex's buttons", lambda: r.session() and r.button("codex/new"), 60)
        r.say("Reply with exactly one word: PAPAYA")
        r.wrote("PAPAYA")
        r.idle()
        processes = set(ours()) - before
        assert processes, "no process of the Codex that the phone started"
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
    parents = {pid: parent for pid, parent, _ in running()}
    os.kill(next(pid for pid in processes if parents.get(pid) not in processes), KILL)
    gone(processes)
    wait("the shell", lambda: r.session()["app"] == "shell", 30)
    keys("clear" if WINDOWS else "reset", "Enter")


def stopped_early(r):
    """Ctrl+C while Codex starts gives the shell back as it was, however far the start has got."""
    for late in (0.1, 0.3, 0.6, 1, 1.5, 2, 3):
        before = {pid for pid, _, _ in running()}
        keys(f"clear{THEN} codex", "Enter")
        time.sleep(late)
        for _ in range(10):
            # Refused if another program has the terminal since the look just before. And a screen
            # that is up already wants it twice.
            with contextlib.suppress(AssertionError):
                keys("C-c")
            time.sleep(1)
            if r.session()["app"] == "shell":
                break
        keys(f"echo back-{late}", "Enter")
        wait(f"the shell to answer after {late} s", lambda: f"\nback-{late}" in screen(), 10)
        rows = lambda: [row for row in running() if row[0] not in before and "codex" in row[2]
                        and "github.com/openai/plugins" not in row[2]]
        wait(f"Codex's processes to end after {late} s", lambda: not rows(), 15)


def server_dies(r):
    """A screen that lost its app server ends and says so."""
    keys(f"clear{THEN} codex", "Enter")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    processes = ours()
    servers = [pid for pid, _, command in running() if command.endswith("app-server")]
    # The last to start is the server itself, below any wrapper.
    os.kill(max(pid for pid in servers if pid in processes), KILL)
    wait("the message", lambda: "stopped unexpectedly" in screen(), 15)
    wait("the shell", lambda: r.session()["app"] == "shell", 15)
    gone(processes)


def chosen_permissions(r):
    """Permissions chosen at the start hold for a new conversation, an old one opens from another
    folder with its own, and one that is opened with permissions at the desk is plain Codex's."""
    keys(f"clear{THEN} codex -s read-only", "Enter")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)

    def allowed():
        assert r.button("codex/permissions")["does"].get("now") == "read-only"

    allowed()
    no_sandbox(r)
    # An earlier step wrote MANGO too.
    before = len(r.items())
    r.say("Reply with exactly one word: MANGO")
    r.wrote("MANGO", before)
    r.idle()
    before = len(r.items())
    r.starts("codex/new")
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
    keys(f"cd '{other}'{THEN} clear{THEN} codex resume {old}", "Enter")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    r.say("Run the command pwd and reply with its output only.")
    if WINDOWS:
        # Read only, and with no sandbox set up, Codex asks about any command.
        r.answer(r.asked(), {"is": "allow"})
    r.wrote(os.path.basename(work), before)
    # The other folder's name starts with this one's.
    assert not r.find("wrote", lambda i: other in i["text"], before)
    r.idle()
    leave_codex(r)

    keys(f"cd '{work}'{THEN} clear{THEN} codex --yolo resume --last", "Enter")
    wait("Codex", lambda: r.session()["app"] == "codex", 30)
    wait("its screen", lambda: "OpenAI Codex" in screen(), 30)
    wait("the keys that leave", lambda: r.button("codex/quit"), 30)
    assert not r.button("codex/new"), "this one is followed"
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
        file.write(f'[projects.{json.dumps(work)}]\ntrust_level = "trusted"\n')
    url = f"http://127.0.0.1:{service.server_port}/v1"
    run = f"codex -c openai_base_url={url} -c model=gpt-6-astra -c check_for_update_on_startup=false"
    keys(f"cd '{work}'{THEN} clear{THEN} " + with_env("CODEX_HOME", paid, run), "Enter")
    wait("Codex's buttons", lambda: r.button("codex/new"), 60)
    no_sandbox(r)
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
        f"cd '{work}'{THEN} clear{THEN} codex -c model_provider=usedup "
        f"-c {quoted('model_providers.usedup=' + provider)}", "Enter",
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


def running():
    """Every process: its number, its parent's and its command line."""
    if WINDOWS:
        return windows_round.running()
    command = ["ps", "-ax", "-o", "pid=,ppid=,command="]
    listed = subprocess.run(command, capture_output=True, text=True, errors="replace")
    rows = (line.split(None, 2) for line in listed.stdout.splitlines())
    return [(int(row[0]), int(row[1]), row[2].rstrip() if len(row) > 2 else "")
            for row in rows if len(row) > 1 and row[0].isdigit()]


def ours():
    """Every `kr codex` of this round that has a screen, and all the processes below it."""
    rows = running()
    screens = "unix://" + os.path.join(kr_home, "run")
    found = {parent for _, parent, command in rows if screens in command}
    while more := {pid for pid, parent, _ in rows if parent in found} - found:
        found |= more
    server = any(pid in found and command.endswith("app-server") for pid, _, command in rows)
    assert server, f"no app server among {len(found)} processes"
    return list(found)


def gone(processes):
    # Codex asks GitHub for its plugins with git and leaves that running when it quits.
    def left():
        rows = [row for row in running() if "github.com/openai/plugins" not in row[2]]
        return [row for row in rows if row[0] in processes]

    try:
        wait("Codex's processes to end", lambda: not left(), 15)
    except AssertionError as late:
        raise AssertionError(f"{late}: {left()}") from None


STEPS = [
    talk, phone_allows, quoted_command, phone_denies, desk_allows, desk_denies, question, question_in_passing, plan, queue, queue_while_asked, stop,
    held, send_now, attach, edit, long_output, pickers, skill, todos_and_a_web_app, helpers,
    mid_menus, key_for_an_older_menu,
    compact_and_review, restart_while_asked, new_and_resume, quit, resume_last,
    made_files, phone_quits, server_goes_on, own_reviewer, tool_approval, trust, menus, no_pushary_hook, other_asking_tools, chosen_permissions, used_up_limit, near_limit, plain, plain_says, script,
    started_from_phone, stopped_early, server_dies,
    killed,
]


def stop_what_is_left():
    """Plain Codex starts a server of its own that outlives it."""
    def left():
        for pid, _, command in running():
            if base + os.sep in command and pid != os.getpid():
                yield pid

    for pid in left():
        # Windows says of a process that has gone only that the call failed.
        with contextlib.suppress(OSError):
            os.kill(pid, signal.SIGTERM)
    # It writes into the folder while it ends.
    for _ in range(100):
        if not any(left()):
            break
        time.sleep(0.1)


def open_desk(main_process):
    """A session in `work`, set up as the shell files set up the desk elsewhere."""
    global desk
    desk = windows_round.Desk(main_process, work)
    refuse = os.path.join(base, "no-updates")
    desk.ready(5 if args.old_powershell else 7,
               f"function prompt {{ 'ready> ' }}; $env:CODEX_HOME='{codex_home}'; "
               f"$env:PATH='{refuse};' + $env:PATH; "
               f". '{os.path.join(kr_home, 'shell', 'start.ps1')}'; clear")


def main():
    # So that everything is cleared away when it is stopped from outside, too.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    # Codex draws with signs that a Windows console's own code page doesn't have.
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
        first = [start, update] if args.older else [start]
        for step in [*first, *STEPS]:
            if only and step not in first and step.__name__ not in only:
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
                if step in first:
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
        with contextlib.suppress(FileNotFoundError):
            os.remove(os.path.join(codex_home, "auth.json"))
        try:
            if main_process:
                for listed in (main_process.status() or {}).get("sessions", []):
                    main_process.call(do="close", session=listed["session"]["id"])
                main_process.stop()
        finally:
            if not WINDOWS:
                subprocess.run([*tmux, "kill-server"], capture_output=True)
            stop_what_is_left()
            if args.keep:
                print("left:", base)
            else:
                shutil.rmtree(base, ignore_errors=True)
    sys.exit(1 if failed else 0)


main()
