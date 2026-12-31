#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""The program that the plugin `small` is for. It says what it did in a file, asks before it runs
something, and shows what was typed behind ">" until an Enter."""

import json, os, select, signal, socket, subprocess, sys, termios, threading, time, tty

if sys.argv[1:] == ["--version"]:
    print("small 3 in", os.path.basename(os.environ.get("SMALL_HOME", "")))
    sys.exit()
home = os.environ.get("SMALL_HOME") or os.path.expanduser("~/.small")
os.makedirs(home, exist_ok=True)
said = 0
servers = []


def write(text, by="small"):
    global said
    said += 1
    line = {"id": f"small-{os.getpid()}-{said}", "text": text, "by": by}
    with open(home + "/book.jsonl", "a") as book:
        book.write(json.dumps(line) + "\n")


def show(row):
    sys.stdout.write("\x1b[2J\x1b[H" + row)
    sys.stdout.flush()


def turn():
    sys.stdout.write("\x1b[10;1H*")
    sys.stdout.flush()
    time.sleep(0.005)


def wait_for(file):
    while not os.path.exists(file):
        time.sleep(0.001)


def ask(**about):
    event = json.dumps({"hook_event_name": "Ask", **about}).encode()
    hook = [os.environ["KR"], "hook", "small"]
    env = dict(os.environ, SMALL_PID=str(os.getpid()))
    said = subprocess.run(hook, input=event, stdout=subprocess.PIPE, env=env).stdout
    return said and json.loads(said)["allow"]


def run(command):
    return {True: "ran it", False: "didn't run it", b"": "nobody said"}[ask(command=command)]


def works(words):
    show("* working")
    if words.startswith("run "):
        write(run(words[4:]))
    elif words == "ask much":
        # Quotes take twice their space on the way to a phone.
        for number in range(18):
            about = {"command": str(number) + '"' * 240_000}
            threading.Thread(target=ask, kwargs=about, daemon=True).start()
    elif words.startswith("inside "):
        # Another one, in this one's shell and without a screen of its own.
        subprocess.run([sys.executable, sys.argv[0], "--ask", words[7:]])
    elif words == "edit":
        path = os.path.abspath("tea.txt")
        allowed = ask(path=path, old="black", new="green")
        write("edited" if allowed else "didn't edit")
    elif words == "write":
        allowed = ask(path=os.path.abspath("tea.txt"), whole=True)
        write("written" if allowed else "didn't write")
    elif words == "choose":
        drawn = "Which tea?\r\n  black\r\n  green"
        show(drawn)
        typed = b""
        while not typed.endswith(b"\r"):
            typed += os.read(0, 100)
        write("chose with " + repr(typed))
    elif words == "choose twice":
        for asked in ("Which tea?", "Which cup?"):
            show(asked + "\r\n  black\r\n  green")
            os.read(0, 100)
        write("chose twice")
    elif words == "pages":
        # Two to read, side by side.
        pages, at, keys = ["Usage", "Status"], 0, b""
        while keys != b"\x1b":
            if keys == b"d":
                show("\x1b[?25lWhich tea?\r\n  black\r\n  green")
                keys = os.read(0, 100)
                continue
            show("\x1b[?25l" + pages[at] + " page\r\n  3 of 5   1 of 9\r\n  buy credits: b")
            while (keys := os.read(0, 100)) == b"q":
                pass
            at = {b"\x1b[C": 1, b"\x1b[D": 0}.get(keys, at)
        write("closed " + pages[at])
        sys.stdout.write("\x1b[?25h")
    elif words == "swap":
        # Another dialog takes the place of this one, a moment after something else has moved.
        show("Which tea?\r\n  black\r\n  green")
        wait_for("swap")
        turn()
        show("Pay now?\r\n  yes\r\n  no")
        time.sleep(0.04)
        early = select.select([0], [], [], 0)[0] and os.read(0, 100)
        late = select.select([0], [], [], 1)[0] and os.read(0, 100)
        write("paid" if late else "chose just before" if early else "paid nothing")
    elif words == "slowly":
        show("Which tea?\r\n  black\r\n  green")
        os.read(0, 100)
        wait_for("next")
        show("Pay now?\r\n  yes\r\n  no")
        write("paid" if select.select([0], [], [], 1)[0] else "chose once")
    elif words == "news":
        write("The tea is ready", by="news")
    elif words == "news later":
        wait_for("away")
        write("The tea is cold", by="news")
        wait_for("gone")
        write("The tea is gone", by="reply")
    elif words == "nap":
        show("Nap")
        wait_for("wake")
        woken = select.select([0], [], [], 0.5)[0] and os.read(0, 100)
        write(f"woken by {woken}" if woken else "slept on")
    elif words == "serve":
        # What listens is a program of its own, as with every server of a project.
        listens = "import socket, time; s = socket.create_server(('127.0.0.1', 0)); time.sleep(60)"
        servers.append(subprocess.Popen([sys.executable, "-c", listens]))
        time.sleep(1)
        write("serving")
    elif words in ("stand", "listen"):
        # The socket by which the main process finds a `kr` that stands in front of a program.
        at = os.path.expanduser(f"~/.kalareach/run/small/{os.getpgrp()}")
        if words == "stand":
            os.makedirs(os.path.dirname(at), exist_ok=True)
            open(at, "w").close()
            write("stands there")
            return
        os.remove(at)
        with socket.socket(socket.AF_UNIX) as line:
            line.bind(at)
            line.listen()
            write("somebody came" if select.select([line], [], [], 3)[0] else "nobody came")
        os.remove(at)
    elif words == "wait":
        until = time.time() + 20
        while time.time() < until:
            if select.select([0], [], [], 0.1)[0]:
                write("stopped by " + repr(os.read(0, 100)))
                return
        write("waited")
    elif words == "doze":
        # It reads what comes next, and nothing on its screen says so.
        wait_for("wake")
        show(">")
        write("heard " + os.read(0, 1000).decode())
        time.sleep(60)
    elif words == "draw":
        # As one that never rests, and that no key stops.
        until = time.time() + 15
        while time.time() < until:
            turn()
            if select.select([0], [], [], 0.05)[0]:
                os.read(0, 100)
        write("drawn")
    elif words == "busy":
        # It reads nothing for a while.
        show("* busy")
        time.sleep(3)
        write("read " + repr(os.read(0, 100)))
    elif words == "pick":
        show("\x1b[?25l? May I run make?\r\n❯ Yes\r\n  No")
        write("picked with " + repr(os.read(0, 100)))
        sys.stdout.write("\x1b[?25h")
    elif words == "secret":
        # As a password is read.
        hidden = termios.tcgetattr(0)
        hidden[3] = before[3] & ~termios.ECHO
        termios.tcsetattr(0, termios.TCSANOW, hidden)
        show("Password:")
        time.sleep(2)
        tty.setraw(0)
    elif words == "mark":
        # The shell's word that this was started, as a busy computer reads it late.
        mark = "\x1b]133;C;cmdline_url=.%2Fsmall;aid=" + os.environ["KR_SESSION"] + "\x07"
        sys.stdout.write(mark)
        write("marked")
    elif words == "crash":
        time.sleep(1)
        termios.tcsetattr(0, termios.TCSADRAIN, before)
        os._exit(1)
    elif words in ("sleep", "sleep unseen"):
        if words == "sleep unseen":
            open("unseen", "w").close()
        # As Ctrl+Z does it.
        termios.tcsetattr(0, termios.TCSADRAIN, before)
        os.kill(os.getpid(), signal.SIGTSTP)
        tty.setraw(0)
    else:
        write("you said " + words)


if sys.argv[1:2] == ["--ask"]:
    write("the other " + run(sys.argv[2]))
    sys.exit()
before = termios.tcgetattr(0)
tty.setraw(0)
try:
    words = b""
    if len(sys.argv) > 1:
        write("opened " + sys.argv[1])
    if slow := os.environ.get("SMALL_SLOW"):
        # Whatever is typed until then is lost, as it is with some.
        time.sleep(float(slow))
        termios.tcflush(0, termios.TCIFLUSH)
    show(">")
    while True:
        words += os.read(0, 1000)
        if words in (b"\x04", b"leave\r"):
            break
        # Nothing runs that it could stop.
        words = words.replace(b"\x1b", b"")
        if words.startswith(b"long"):
            # A dialog opens while somebody types.
            turn()
            show("Really?")
            more, until = 0, time.time() + 1
            while time.time() < until:
                if select.select([0], [], [], 0.1)[0]:
                    more += len(os.read(0, 1000))
            write("kept the rest" if more < 500 else f"took {more} more")
            words = b""
        if words.endswith(b"\r"):
            works(words[:-1].decode())
            words = b""
        show("> " + words.decode() if words else ">")
finally:
    for server in servers:
        server.kill()
    termios.tcsetattr(0, termios.TCSADRAIN, before)
    # It leaves no picture behind. The next one would be taken for ready by it, and what is typed
    # before that one reads key by key is lost.
    show("\n")
