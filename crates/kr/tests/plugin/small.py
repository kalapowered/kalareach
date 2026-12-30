#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""The program that the plugin `small` is for. It says what it did in a file, asks before it runs
something, and shows what was typed behind ">" until an Enter."""

import json, os, select, subprocess, sys, termios, time, tty

home = os.path.expanduser("~/.small")
os.makedirs(home, exist_ok=True)
said = 0


def write(text):
    global said
    said += 1
    line = {"id": f"small-{os.getpid()}-{said}", "text": text, "by": "small"}
    with open(home + "/book.jsonl", "a") as book:
        book.write(json.dumps(line) + "\n")


def show(row):
    sys.stdout.write("\x1b[2J\x1b[H" + row)
    sys.stdout.flush()


def ask(command):
    event = json.dumps({"hook_event_name": "Ask", "command": command}).encode()
    hook = [os.environ["KR"], "hook", "small"]
    said = subprocess.run(hook, input=event, stdout=subprocess.PIPE).stdout
    return said and json.loads(said)["allow"]


def works(words):
    show("* working")
    if words.startswith("run "):
        allowed = ask(words[4:])
        write({True: "ran it", False: "didn't run it", b"": "nobody said"}[allowed])
    elif words == "wait":
        until = time.time() + 20
        while time.time() < until:
            if select.select([0], [], [], 0.1)[0]:
                write("stopped by " + repr(os.read(0, 100)))
                return
        write("waited")
    else:
        write("you said " + words)


before = termios.tcgetattr(0)
tty.setraw(0)
try:
    words = b""
    show(">")
    while True:
        words += os.read(0, 1000)
        if words == b"\x04":
            break
        if words.endswith(b"\r"):
            works(words[:-1].decode())
            words = b""
        show("> " + words.decode() if words else ">")
finally:
    termios.tcsetattr(0, termios.TCSADRAIN, before)
    print()
