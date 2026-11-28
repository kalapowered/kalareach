#!/usr/bin/env -S python3 -I
"""Holds the adb server of the capture-silenced call leg and its port.

    leg-server.py <folder>

The leg starts this program first, as a job of its shell with standard input from a FIFO, and keeps
the FIFO's write end open until it ends. The program binds a loopback TCP port of its own, writes the
number to `<folder>/port` and starts the real adb (the path in `<folder>/real`) as a server on that
socket, for the one device whose serial is in `<folder>/serial`. It keeps the socket until it ends, so
that no other program can bind the port while the server lives or after it has ended. The server's end
is written to `<folder>/server-gone`. When standard input ends, which is when the leg and every call
in flight have ended, the program ends the server once, with one TERM, and writes `server-gone` when
it has ended, or `server-unconfirmed` when it had not ended ten seconds later. It signals no other
process. A signal sent to this program does nothing: only the end of its standard input or a SIGKILL
ends it.
"""

import os
import re
import select
import signal
import socket
import subprocess
import sys
import time

WAIT_AFTER_TERM = 10.0


def note(text):
    try:
        os.write(2, ("leg-server: " + text + "\n").encode())
    except OSError:
        pass


def write_file(folder, name, text):
    """Writes a file whole by rename; a failure is noted and goes on."""
    path = os.path.join(folder, name)
    try:
        with open(path + ".new", "w") as handle:
            handle.write(text)
        os.replace(path + ".new", path)
    except OSError as problem:
        note("could not write " + name + ": " + type(problem).__name__)


def read_word(folder, name):
    try:
        with open(os.path.join(folder, name)) as handle:
            return handle.read().strip()
    except OSError:
        return ""


def do_nothing(signum, frame):
    pass


def main(argv):
    folder = argv[1]
    real = read_word(folder, "real")
    serial = read_word(folder, "serial")
    signal.signal(signal.SIGCHLD, signal.SIG_DFL)
    for name in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT, signal.SIGQUIT):
        signal.signal(name, do_nothing)
    if not os.path.isabs(real) or not re.fullmatch(r"emulator-[0-9]{4}", serial):
        write_file(folder, "server-gone", "spawn-failed")
        return 2
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.bind(("127.0.0.1", 0))
    listener.listen(128)
    write_file(folder, "port", str(listener.getsockname()[1]))
    environment = {
        "PATH": "/usr/bin:/bin",
        "HOME": os.path.expanduser("~"),
        "ADB_USB": "0",
        "ADB_EMU": "0",
        "ADB_MDNS": "0",
        "ADB_REJECT_KILL_SERVER": "1",
    }
    try:
        with open(os.path.join(folder, "server.log"), "ab") as output:
            server = subprocess.Popen(
                [real, "-L", "acceptfd:" + str(listener.fileno()), "--one-device", serial, "server", "nodaemon"],
                stdin=subprocess.DEVNULL,
                stdout=output,
                stderr=subprocess.STDOUT,
                pass_fds=(listener.fileno(),),
                env=environment,
            )
    except OSError as problem:
        note("the server did not start: " + type(problem).__name__)
        write_file(folder, "server-gone", "spawn-failed")
        return 2
    write_file(folder, "server-pid", str(server.pid))
    recorded = False
    watching = True
    ended_input = 0.0
    while True:
        ready, _, _ = select.select([0] if watching else [], [], [], 1.0 if watching else 0.1)
        status = server.poll()
        if status is not None and not recorded:
            write_file(folder, "server-gone", str(status))
            recorded = True
        if not watching and (recorded or time.monotonic() - ended_input >= WAIT_AFTER_TERM):
            break
        if ready:
            try:
                more = os.read(0, 4096)
            except OSError:
                more = b""
            if not more:
                watching = False
                ended_input = time.monotonic()
                if status is None:
                    server.send_signal(signal.SIGTERM)
    if not recorded:
        write_file(folder, "server-unconfirmed", "the server was still running ten seconds after the TERM")
    return 0


sys.exit(main(sys.argv))
