# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""What the rounds need on Windows in place of Unix sockets, signals and tmux. A round there runs on
the Windows computer itself, with Python and, for the rounds of Codex and OpenCode, psutil."""

import contextlib
import ctypes
import os
import re
import subprocess
import time


class Pipe:
    """The named pipe that is called after the path of the socket, with a socket's methods."""

    account = None

    def __init__(self, path):
        if not Pipe.account:
            who = subprocess.check_output(["whoami", "/user", "/fo", "csv", "/nh"], text=True)
            Pipe.account = who.strip().split(",")[1].strip('"')
        number = 0xCBF29CE484222325
        for byte in os.path.abspath(path).lower().encode():
            number = (number ^ byte) * 0x100000001B3 % 2**64
        name = rf"\\.\pipe\kalareach-{Pipe.account}-{number:016x}{suffix(path)}"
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


def suffix(socket):
    """What a path's pipe has at the end of its name, if it was given a number."""
    try:
        with open(socket + ".pipe") as file:
            return "-" + file.read()
    except FileNotFoundError:
        return ""


def stop(process, main_socket):
    """Windows has no signals: `kr` asks its main process to end with an event of its own name."""
    kernel = ctypes.windll.kernel32
    kernel.OpenEventW.restype = ctypes.c_void_p
    # 2 is the right to set it.
    event = kernel.OpenEventW(2, False, f"Global\\kalareach-{process}{suffix(main_socket)}-stop")
    if not event:
        raise OSError("no way to ask the main process to stop")
    kernel.SetEvent(ctypes.c_void_p(event))
    kernel.CloseHandle(ctypes.c_void_p(event))


def running():
    """Every process: its number, its parent's and its command line."""
    # Windows lets a plain user ask about their own processes this way, and not through WMI.
    import psutil

    rows = [row.info for row in psutil.process_iter(["pid", "ppid", "cmdline", "create_time"])]
    began = {row["pid"]: row["create_time"] for row in rows}
    # The number of a parent that has ended can be another process's by now: that one is younger.
    parent = lambda row: row["ppid"] if began.get(row["ppid"], row["create_time"]) <= row["create_time"] else 0
    return [(row["pid"], parent(row), " ".join(row["cmdline"] or [])) for row in rows]


class Desk:
    """A session of its own that is typed into and read through `kr`, in PowerShell."""

    NAMED = {"Enter": "enter", "Escape": "esc", "C-u": "ctrl+u", "C-c": "ctrl+c"}

    def __init__(self, main, folder):
        got = main.call(do="start", folder=folder, window=False)
        assert got["got"] == "started", got
        self.main, self.id = main, got["session"]

    def session(self):
        listed = self.main.status()["sessions"]
        return next(s["session"] for s in listed if s["session"]["id"] == self.id)

    def screen(self):
        reply = self.main.ask({"to": "snapshot", "session": self.id}, extra=True)
        text = reply.get("bytes", b"").decode("utf-8", "replace")
        height = self.session()["size"]["rows"]
        if "\x1b[?1049h" in text:
            # A full screen is drawn after its history.
            text = text.split("\x1b[?1049h", 1)[1]
        else:
            # The history and then the screen, up to where the cursor is put.
            cursor = list(re.finditer(r"\x1b\[[0-9]+;[0-9]+H", text))
            text = text[:cursor[-1].start()] if cursor else text
        # A row may say where it goes rather than follow the one before it.
        text = re.sub(r"\x1b\[[0-9;]*H", "\r\n", text)
        text = re.sub(r"\x1b(\[[0-9;:?<>=]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\)|.)", "", text)
        rows = [row.rstrip() for row in text.split("\r\n")][-height:]
        return "\n".join(rows)

    def keys(self, *words):
        """As `tmux send-keys` takes them: the name of a key, or what is typed. Behind "-l" nothing is
        a name."""
        literal = words[0] == "-l"
        pressed = []
        for word in words[literal:]:
            named = None if literal else self.NAMED.get(word)
            pressed += [named] if named else list(word)
        front = self.session()["front"]
        got = self.main.call(do="press", session=self.id, front=front, keys=pressed)
        assert got["got"] == "done", got

    def ready(self, version, line):
        """Waits until PowerShell of this version reads what is typed, and then types this line, which
        gives it the prompt "ready> " and clears the screen."""
        end = time.time() + 90
        # Ctrl+C while it starts would end it.
        while "PS " not in self.screen():
            assert time.time() < end, "PowerShell doesn't start"
            time.sleep(0.2)
        while f"\nversion {version}" not in self.screen():
            assert time.time() < end, f"no answer from PowerShell {version}"
            # On a busy computer it shows its prompt long before it reads a key.
            with contextlib.suppress(AssertionError):
                self.keys("C-c")
                self.keys("'version ' + $PSVersionTable.PSVersion.Major", "Enter")
            time.sleep(2)
        self.keys(line, "Enter")
        # The words of the prompt are in the line too, which runs for a while the first time.
        while not self.screen().strip().startswith("ready>"):
            assert time.time() < end, "the start file doesn't end"
            time.sleep(0.2)
