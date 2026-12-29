# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""What the rounds need on Windows in place of Unix sockets and signals. A round there runs on the
Windows computer itself, with Python and, for the Codex round, psutil."""

import ctypes
import os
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
