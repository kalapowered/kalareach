# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""One person's computer in a container, for the tests that play a day on it: their shells, editors and
agents in a real terminal, the kr that is installed there, and the phones that are paired with it.

The tests import it. They find in /given: old.gz (the kr to install), dl (what a download server has),
phones/<name> (the test phone of each app), agents (claude, codex, model, opencode).
"""

import concurrent.futures
import contextlib
import functools
import gzip
import http.server
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import threading
import time

GIVEN = "/given"
HOME = os.path.expanduser("~")
ROOT = os.path.join(HOME, ".kalareach")
KR = os.path.join(ROOT, "bin", "kr")
CODE = os.path.join(HOME, "code")
TMUX = ["tmux", "-L", "desk", "-f", "/dev/null"]
AGENTS = [name for name in os.environ.get("AGENTS", "opencode codex claude").split() if name]
PHONES = sorted(os.listdir(f"{GIVEN}/phones"))

failed = []
began = time.time()


def say(text):
    print(f"[{time.time() - began:5.0f}] {text}", flush=True)


def head(text):
    print(f"\n== {text}", flush=True)


def expect(what, right, more=""):
    """One line of the result. It goes on after a fault, because the next one counts as well."""
    if right:
        say(f"ok      {what}")
    else:
        failed.append(what)
        say(f"FAILED  {what}  {str(more)[:900]}")
    return bool(right)


def wait(check, seconds=60, step=0.3):
    end = time.time() + seconds
    while True:
        with contextlib.suppress(OSError, KeyError, struct.error, json.JSONDecodeError):
            if found := check():
                return found
        if time.time() > end:
            return None
        time.sleep(step)


def must(what, check, seconds=60):
    found = wait(check, seconds)
    if not found:
        raise SystemExit(f"FAILED: {what} after {seconds} s")
    return found


def write(path, text, mode=0o644):
    path = os.path.join(HOME, path)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as file:
        file.write(text)
    os.chmod(path, mode)


def lines(path):
    """How often each line stands in a file, which says how often what wrote it ran."""
    try:
        with open(os.path.join(HOME, path)) as file:
            return file.read().split("\n")[:-1]
    except FileNotFoundError:
        return []


# --- The computer ---------------------------------------------------------------------------------


def serve():
    """The download server. What it offers is what lies in `offered`."""
    offered = os.path.join(HOME, "offered")
    os.makedirs(offered)
    for name in os.listdir(f"{GIVEN}/dl"):
        if name != "test.manifest":
            os.symlink(f"{GIVEN}/dl/{name}", f"{offered}/{name}")

    class Quiet(http.server.SimpleHTTPRequestHandler):
        def log_message(self, *_):
            pass

    port = int(os.environ["KR_DOWNLOADS"].rsplit(":", 1)[1])
    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), functools.partial(Quiet, directory=offered))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return offered


def ask(message):
    """The main process, asked the way `kr` asks it."""
    link = socket.socket(socket.AF_UNIX)
    link.settimeout(30)
    with contextlib.closing(link):
        link.connect(os.path.join(ROOT, "run", "main"))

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

        frame()
        body = json.dumps(message).encode()
        link.sendall(struct.pack(">I", len(body)) + body)
        return frame()


def sessions():
    return {one["session"]["id"]: one["session"] for one in ask({"to": "status"})["status"]["sessions"]}


def installed():
    return subprocess.run([KR, "--version"], capture_output=True, text=True).stdout.split()[1]


def main_pid():
    with open(os.path.join(ROOT, "run", "update.pid")) as file:
        return int(file.read())


def main_runs():
    """The version of the main process that runs."""
    program = os.readlink(f"/proc/{main_pid()}/exe")
    return re.search(r"/versions/([^/]+)/kr", program).group(1)


def answering(version):
    return wait(lambda: main_runs() == version and ask({"to": "status"})["status"], 90)


def update_state():
    with open(os.path.join(ROOT, "update.json")) as file:
        return json.load(file)


def processes(session):
    """The processes that belong to a session, each with when it started."""
    found = {}
    for pid in filter(str.isdigit, os.listdir("/proc")):
        try:
            with open(f"/proc/{pid}/environ", "rb") as file:
                if f"KR_SESSION={session}".encode() not in file.read().split(b"\0"):
                    continue
            with open(f"/proc/{pid}/stat") as file:
                started = file.read().rsplit(")", 1)[1].split()[19]
            with open(f"/proc/{pid}/cmdline") as file:
                found[int(pid), started] = file.read().replace("\0", " ").strip()[:120]
        except (OSError, IndexError):
            pass
    return found


# --- The desk -------------------------------------------------------------------------------------


def tmux(*words):
    return subprocess.run([*TMUX, *words], capture_output=True, text=True).stdout


def screen(name):
    return tmux("capture-pane", "-p", "-t", name)


def keys(name, *words):
    tmux("send-keys", "-t", name, *words)


def type_line(name, line):
    keys(name, "-l", line)
    keys(name, "Enter")


def window(name, *command):
    """A new terminal window. tmux is only the terminal here, so the shell doesn't hear of it."""
    outside = ["env", "-u", "TMUX", "-u", "TMUX_PANE", "TERM=xterm-256color", *command]
    if tmux("list-windows"):
        tmux("new-window", "-d", "-n", name, "-c", CODE, *outside)
    else:
        tmux("new-session", "-d", "-s", "desk", "-x", "110", "-y", "36", "-n", name, "-c", CODE, *outside)


# --- The phones -----------------------------------------------------------------------------------


def phone(name, *words, seconds=60):
    """What the test phone prints, as a list."""
    ran = subprocess.run(
        [f"{GIVEN}/phones/{name.split('-')[0]}", f"{HOME}/phones/{name}", *words],
        capture_output=True, text=True, timeout=seconds, env={**os.environ, "PHONE": f"Phone {name}"},
    )
    said = []
    for line in ran.stdout.splitlines():
        with contextlib.suppress(json.JSONDecodeError):
            said.append(json.loads(line))
    if not said and ran.returncode:
        said.append({"error": f"ended with {ran.returncode}: {ran.stderr[-300:]}"})
    return said


def pair(name):
    """`kr pair` at the desk, and the code typed on the phone."""
    window(f"pair-{name}", KR, "pair")
    code = must("a code", lambda: re.search(r"Code: *([^\s]+(?: [0-9A-Za-z]+)*)", screen(f"pair-{name}")))
    said = phone(name, "pair", code.group(1).strip())
    # Our server takes only so many phones in a minute from one address, and all these computers and
    # phones share one.
    for _ in range(6):
        if "Too many" not in str(error(said)):
            break
        time.sleep(20)
        said = phone(name, "pair", code.group(1).strip())
    ok = expect(f"{name}: pairs with kr {main_runs()}", any("paired" in one for one in said),
                [said, screen(f"pair-{name}")])
    tmux("kill-window", "-t", f"pair-{name}")
    return ok


def error(said):
    return next((one["error"] for one in said if "error" in one), None)


# --- What is open ---------------------------------------------------------------------------------


class Open:
    """One window of the person, which is one session."""

    every = {}

    def __init__(self, name, shell):
        before = set(sessions())
        self.name, self.was, self.gone = name, {}, []
        window(name, shell, "-i")
        self.id = must(f"a session for {name}", lambda: next(iter(set(sessions()) - before), None), 40)
        must(f"{shell} in {name}", lambda: self.now()["app"] == "shell", 40)
        self.every[name] = self

    def now(self):
        return sessions().get(self.id) or {}

    def button(self, start):
        """The first button whose id starts so."""
        return next((c["id"] for c in self.now().get("commands", []) if c["id"].startswith(start)), None)

    def runs(self, line, buttons=""):
        """`buttons` is how the ids of its buttons start, for a program that has some."""
        front = self.now()["front"]
        type_line(self.name, line)
        if not wait(lambda: self.now()["front"] > front and self.button(buttons), 60):
            raise SystemExit(f"FAILED: {line}: {self.now()}\n{screen(self.name)}")
        return self

    def rows(self):
        """Its conversation."""
        got = ask({"to": "call", "call": {"do": "older", "session": self.id, "before": 2**62, "limit": 500}})
        return [item["what"] | {"id": item["id"]} for item in got["got"]["items"]]

    def asks(self):
        return [one for one in ask({"to": "status"})["status"]["asks"]
                if one["session"] == self.id and one["what"]["is"] != "in_terminal"]


def buttons():
    """What each phone offers in each session."""

    def of(name):
        return {one.name: phone(name, "commands", one.id) for one in Open.every.values()}

    with concurrent.futures.ThreadPoolExecutor() as both:
        return dict(zip(PHONES, both.map(of, PHONES), strict=True))


def ids(buttons):
    return [one["id"] for one in buttons if "id" in one]


def remember():
    """How everything is now, on the computer and as each phone has it."""
    seen = buttons()
    first = {one.name: processes(one.id) for one in Open.every.values()}
    time.sleep(1.5)
    for one in Open.every.values():
        one.was, one.had, one.gone = one.now(), one.rows(), []
        # Without what only comes by, such as the sleep of a job.
        now = processes(one.id)
        one.processes = {key: words for key, words in now.items() if key in first[one.name]}
        one.buttons = {name: ids(seen[name][one.name]) for name in PHONES}
        say(f"        {one.name}: {one.was.get('app')}, {one.was['state']['is']}, {len(one.processes)} "
            f"processes, {len(one.had)} rows, buttons {one.buttons[PHONES[0]]}")


def computer():
    """The person's start files, with aliases, and their agents."""
    path = 'export PATH="$HOME/.local/bin:$HOME/bin:$PATH"\n'
    for shell in ("zsh", "bash"):
        write(f".{shell}rc", f"{path}PS1='ready> '\nalias hello='echo hello >> ~/alias-{shell}'\n"
                             "alias gst='git status'\n")
    write(".config/fish/config.fish", "fish_add_path -g $HOME/.local/bin $HOME/bin\n"
          "alias hello 'echo hello >> ~/alias-fish'\nabbr -a gst git status\n")
    write(".vimrc", "set nocompatible\n")
    os.makedirs(CODE)
    os.makedirs(f"{HOME}/bin")
    os.makedirs(f"{HOME}/.local/bin")
    os.makedirs(f"{HOME}/phones")
    subprocess.run(["git", "init", "-q", CODE], check=True)
    # A job that goes on until the person lets it end, and says that it is there.
    write("job.sh", 'i=0\nwhile [ ! -e ~/go ]; do echo "T$i"; i=$((i + 1)); sleep 1; done\necho over\n')
    # OpenCode moves a command that runs for two minutes into the background, so one ends sooner, and
    # the agent then runs the next. Claude Code hands on what waits whenever one ends: there it is one
    # that lasts.
    write("until-go.sh", "for n in $(seq ${1:-100}); do [ -e ~/go ] && exit; sleep 1; done\n")
    write("code/long.txt", "".join(f"line {n} of a long file\n" for n in range(1, 2001)))
    for name in ("opencode", "codex"):
        os.symlink(f"{GIVEN}/agents/{name}", f"{HOME}/bin/{name}")
    shutil.copy2(f"{GIVEN}/agents/claude", f"{HOME}/.local/bin/claude")
    write(".codex/config.toml", 'model_provider = "none"\nmodel = "gpt-6"\napproval_policy = "on-request"\n'
          'sandbox_mode = "workspace-write"\napprovals_reviewer = "user"\n'
          f'check_for_update_on_startup = false\n\n[projects."{CODE}"]\ntrust_level = "trusted"\n')
    model = subprocess.Popen([f"{GIVEN}/agents/model"], stdout=subprocess.PIPE, text=True)
    write(".config/opencode/opencode.json", json.dumps({
        "model": "test/asks", "update": "disable",
        "permissions": [{"action": "shell", "resource": "*", "effect": "allow"},
                        {"action": "shell", "resource": "touch *", "effect": "ask"}],
        "providers": json.loads(model.stdout.readline()),
    }))
    threading.Thread(target=model.stdout.read, daemon=True).start()


def install(program):
    """The one-line install without its download. `program` lies in /given."""
    with gzip.open(f"{GIVEN}/{program}") as packed, open(f"{HOME}/kr", "wb") as file:
        shutil.copyfileobj(packed, file)
    os.chmod(f"{HOME}/kr", 0o755)
    ran = subprocess.run([f"{HOME}/kr", "setup", "--test"], cwd=HOME, capture_output=True, text=True,
                         stdin=subprocess.DEVNULL, timeout=120)
    os.remove(f"{HOME}/kr")
    version = installed()
    if not answering(version):
        raise SystemExit(f"FAILED: no main process of {version}\n{ran.stdout[-1500:]}\n{ran.stderr[-500:]}")
    say(f"kr {version} is installed and runs")
    return version


def open_agent(agent, name):
    one = Open(name, "zsh")
    type_line(name, agent)
    ready = wait(lambda: one.asks() or one.button(f"{agent}/"), 60)
    expect(f"{name} is open, with its buttons", ready, screen(name))
    for card in one.asks():
        # Claude Code's question about a folder that it doesn't know.
        phone(PHONES[0], "answer", card["id"], "choose", "yes")
        expect(f"{name} goes on after its question about the folder", wait(
            lambda: not one.asks() and one.button(f"{agent}/"), 60), one.rows())
    return one
