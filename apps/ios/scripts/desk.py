#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""The person at the desk, for the app's test against a real Claude Code (UITests/Real.swift).

    scripts/desk.py path/to/kr

Starts that `kr` with scratch folders, writes a pairing code to <scratch>/code and the project
folder to <scratch>/folder, and presses Enter on any question about a file called desk.txt.
It needs `claude` signed in. Stop it with `touch <scratch>/stop`: it ends its sessions first.
"""
import json
import os
import pty
import re
import select
import shutil
import socket
import struct
import subprocess
import sys
import time

SCRATCH = "/private/tmp/kr-desk"


def send(home, message):
    stream = socket.socket(socket.AF_UNIX)
    stream.settimeout(20)
    try:
        stream.connect(os.path.join(home, "run", "main"))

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
        return frame()
    except OSError:
        return None
    finally:
        stream.close()


def main():
    shutil.rmtree(SCRATCH, ignore_errors=True)
    home, project, zsh = (os.path.join(SCRATCH, name) for name in ("home", "project", "zsh"))
    for folder in (home, os.path.join(project, ".claude"), zsh):
        os.makedirs(folder)
    with open(os.path.join(zsh, ".zshrc"), "w") as rc:
        rc.write("PS1='$ '\n")
    # The smallest model, and every command asks first.
    with open(os.path.join(project, ".claude", "settings.local.json"), "w") as settings:
        json.dump({"model": "haiku", "permissions": {"defaultMode": "default"}}, settings)
    subprocess.run(["git", "init", "-q", project], check=True)
    # A picture, and a command that points at it as `ls --hyperlink` would.
    icon = "../../../brand/ios/Brand.xcassets/AppIcon.appiconset/icon.png"
    shutil.copy(os.path.join(os.path.dirname(os.path.abspath(__file__)), icon), os.path.join(project, "flow.png"))
    with open(os.path.join(project, "show"), "w") as show:
        show.write('cd "$(dirname "$0")" && printf '
                   "'\\033]8;;file://%s/flow.png\\007flow.png\\033]8;;\\007\\n' \"$(pwd -P)\"\n")
    # Colours and the signs that agents draw, with enough lines after them to scroll them away.
    with open(os.path.join(project, "signs"), "w", encoding="utf-8") as signs:
        signs.write("printf '\\033[31mred \\033[32mgreen \\033[92mbright green \\033[33myellow "
                    "\\033[34mblue \\033[36mcyan\\033[0m\\n'\n"
                    "printf '%s\\n' '⏵⏵ ⏸ ✻ ◐ ⎿ accept edits on'\n"
                    "i=0; while [ $i -lt 60 ]; do i=$((i+1)); printf '\\033[35mline %s\\033[0m\\n' $i; done\n")
    kr = shutil.copy(sys.argv[1], os.path.join(SCRATCH, "kr"))
    user = os.path.expanduser("~")
    env = {name: os.environ[name] for name in ("HOME", "USER", "LOGNAME", "SHELL", "LANG") if name in os.environ}
    env |= {
        "PATH": f"{user}/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
        "TERM": "xterm-256color",
        "KR_HOME": home,
        "ZDOTDIR": zsh,
    }
    log = open(os.path.join(SCRATCH, "main.log"), "a")
    hub = subprocess.Popen([kr, "main"], env=env, stdout=log, stderr=log)
    for _ in range(100):
        if send(home, {"to": "status"}):
            break
        time.sleep(0.1)

    # `kr pair` only shows a code to a terminal, so give it one.
    pairing, terminal = pty.fork()
    if pairing == 0:
        os.execve(kr, [kr, "pair"], env)
    shown, answered = "", set()
    with open(os.path.join(SCRATCH, "folder"), "w") as out:
        out.write(os.path.realpath(project))
    while not os.path.exists(os.path.join(SCRATCH, "stop")):
        if terminal is None:
            time.sleep(0.5)
        elif select.select([terminal], [], [], 0.5)[0]:
            try:
                shown += os.read(terminal, 4096).decode("utf-8", "replace")
            except OSError:
                # `kr pair` is done and closed its side.
                terminal = None
        code = re.search(r"Code: ([A-Za-z0-9]{4}-[A-Za-z0-9]{4})", re.sub(r"\x1b\[[0-9;?]*[a-zA-Z]", "", shown))
        if code and not os.path.exists(os.path.join(SCRATCH, "code")):
            with open(os.path.join(SCRATCH, "code"), "w") as out:
                out.write(code.group(1))
        status = (send(home, {"to": "status"}) or {}).get("status", {})
        for ask in status.get("asks", []):
            if ask["id"] in answered or "desk.txt" not in ask["what"].get("detail", ""):
                continue
            answered.add(ask["id"])
            # Time for the phone to show it first. It may be gone by then, and Enter would go elsewhere.
            time.sleep(4)
            status = (send(home, {"to": "status"}) or {}).get("status", {})
            if not any(still["id"] == ask["id"] for still in status.get("asks", [])):
                continue
            front = next(s["session"]["front"] for s in status["sessions"]
                         if s["session"]["id"] == ask["session"])
            got = send(home, {"to": "call", "call": {
                "do": "press", "session": ask["session"], "front": front, "keys": ["enter"]}})
            print("pressed enter at the desk:", got, flush=True)

    for listed in (send(home, {"to": "status"}) or {}).get("status", {}).get("sessions", []):
        send(home, {"to": "call", "call": {"do": "close", "session": listed["session"]["id"]}})
    time.sleep(2)
    hub.terminate()
    hub.wait(10)


if __name__ == "__main__":
    main()
