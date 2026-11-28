#!/usr/bin/env -S python3 -I
"""The one adb client of the capture-silenced call leg.

Every adb command that the leg sends goes through this program, called as `adb -s <serial> <verb>
...` (the leg's own serial) from a script whose environment holds the folder `KR_LEG_DIR`. The
folder holds what the leg decided before the first command: `port` (the adb server the leg started
and holds), `serial`, `real` (the path of the real adb), and, once the leg has adopted its device,
`adopted` (the server's transport id of that device). The program execs the real adb with the
server's loopback address and port and the adopted transport id, so a call reaches that one
connection or fails; it never selects a device by name, never starts or stops a server and passes
nothing of the caller's adb environment on.

`--list` lists the server's devices. `--adopt` reads that list and keeps the transport id of the one
device on it, once; every other form needs that id and a server that has not ended. A refusal ends
with status 95, one line on stderr and the same line in `<folder>/refused.log`, and nothing is run.
"""

import os
import re
import subprocess
import sys

LOOPBACK = "127.0.0.1"
REFUSED = 95
# The verbs that no call of the leg uses and that change a server, a connection or the device's
# transport; the table below refuses every verb it does not list, and these are the ones named.
SERVER_VERBS = (
    "kill-server start-server server reconnect usb tcpip connect disconnect pair mdns emu root "
    "unroot devices get-state wait-for-device"
).split()
ID_PATTERN = re.compile(r"[1-9][0-9]{0,17}")
TCP_PATTERN = re.compile(r"tcp:([1-9][0-9]{0,4})")


def refuse(folder, why):
    line = "leg-adb: refused: " + why
    print(line, file=sys.stderr)
    if folder:
        try:
            with open(os.path.join(folder, "refused.log"), "a") as log:
                log.write(line + "\n")
        except OSError:
            pass
    sys.exit(REFUSED)


def read_word(folder, name):
    try:
        with open(os.path.join(folder, name)) as handle:
            return handle.read().rstrip("\n")
    except OSError:
        return None


def child_environment():
    return {
        "PATH": "/usr/bin:/bin",
        "HOME": os.path.expanduser("~"),
        "ADB_USB": "0",
        "ADB_EMU": "0",
        "ADB_MDNS": "0",
    }


def tcp_spec(word):
    found = TCP_PATTERN.fullmatch(word)
    return bool(found) and 1 <= int(found.group(1)) <= 65535


def verb_refusal(verb, rest):
    """The reason a verb with its words is not one of the leg's, or None."""
    if verb in ("shell", "exec-out", "logcat"):
        return None
    if verb == "install":
        if len(rest) == 2 and rest[0] == "-r" and not rest[1].startswith("-"):
            return None
        return "install takes -r and one path"
    if verb == "uninstall":
        if len(rest) == 1 and not rest[0].startswith("-"):
            return None
        return "uninstall takes one package name"
    if verb == "push":
        if len(rest) == 2 and not any(word.startswith("-") for word in rest):
            return None
        return "push takes a local path and a remote path"
    if verb in ("forward", "reverse"):
        if len(rest) == 3 and rest[0] == "--no-rebind" and tcp_spec(rest[1]) and tcp_spec(rest[2]):
            return None
        return verb + " takes --no-rebind and two tcp:<number> specs"
    if verb in SERVER_VERBS:
        return "the verb " + verb + " changes the server or the connection and the leg sends none"
    return "the verb " + verb + " is not one the leg sends"


def main(argv):
    folder = os.environ.get("KR_LEG_DIR", "")
    if not folder or not os.path.isabs(folder):
        refuse(folder, "KR_LEG_DIR is not an absolute folder")
    port = read_word(folder, "port")
    serial = read_word(folder, "serial")
    real = read_word(folder, "real")
    if port is None or not re.fullmatch(r"[1-9][0-9]{3,4}", port) or not 1024 <= int(port) <= 65535:
        refuse(folder, "the port in the folder is not a number from 1024 to 65535")
    if int(port) == 5037:
        refuse(folder, "the port is the shared adb server's, which the leg never uses")
    if serial is None or not re.fullmatch(r"emulator-[0-9]{4}", serial):
        refuse(folder, "the serial in the folder is not emulator- and four digits")
    if real is None or not os.path.isabs(real) or not os.path.isfile(real) or not os.access(real, os.X_OK):
        refuse(folder, "the real adb in the folder is not an absolute path of an executable file")
    server = [real, "-H", LOOPBACK, "-P", port]
    args = argv[1:]
    if args == ["--adopt"]:
        adopt(folder, server, serial)
        return
    command = ["devices", "-l"] if args == ["--list"] else call(folder, serial, args)
    os.execve(real, server + command, child_environment())


def ended(folder):
    return os.path.exists(os.path.join(folder, "server-gone")) or os.path.exists(
        os.path.join(folder, "server-unconfirmed")
    )


def adopt(folder, server, serial):
    """Keeps the transport id of the one device the server lists, once, or refuses and keeps none."""
    if os.path.exists(os.path.join(folder, "adopted")):
        refuse(folder, "the device was adopted already and the id is not replaced")
    if ended(folder):
        refuse(folder, "the leg's server has ended")
    try:
        listed = subprocess.run(
            server + ["devices", "-l"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=child_environment(),
            timeout=10,
            text=True,
        )
    except (OSError, subprocess.TimeoutExpired, UnicodeDecodeError) as problem:
        refuse(folder, "the server's list could not be read: " + type(problem).__name__)
    held = " | ".join(line.strip() for line in listed.stdout.splitlines() if line.strip())[:300]
    if listed.returncode != 0:
        refuse(folder, "the server's list ended with status " + str(listed.returncode) + ": " + held)
    lines = [line.strip() for line in listed.stdout.splitlines() if line.strip()]
    if not lines or lines[0] != "List of devices attached" or len(lines) != 2:
        refuse(folder, "the list does not hold exactly one device: " + held)
    fields = lines[1].split()
    found = [field for field in fields if field.startswith("transport_id:")]
    if (
        len(fields) < 3
        or fields[0] != serial
        or fields[1] != "device"
        or any(field.startswith("usb:") for field in fields)
        or len(found) != 1
        or fields[-1] != found[0]
        or not ID_PATTERN.fullmatch(found[0][len("transport_id:") :])
    ):
        refuse(folder, "the one line is not the leg's emulator as a device with one transport id: " + held)
    transport = found[0][len("transport_id:") :]
    path = os.path.join(folder, "adopted")
    try:
        with open(path + ".new", "w") as handle:
            handle.write(transport)
        os.replace(path + ".new", path)
    except OSError as problem:
        refuse(folder, "the adopted id could not be written: " + type(problem).__name__)
    print("adopted transport id " + transport)


def call(folder, serial, args):
    """The words after the server's address for one call of the leg, or a refusal."""
    if any(word == "" for word in args):
        refuse(folder, "a word of the call is empty")
    if not args or args[0] != "-s":
        refuse(folder, "the call does not start with -s and the leg's serial")
    if len(args) < 3 or args[1] != serial:
        refuse(folder, "the call names another serial or none")
    verb, rest = args[2], args[3:]
    if verb.startswith("-"):
        refuse(folder, "an option stands before the verb")
    why = verb_refusal(verb, rest)
    if why:
        refuse(folder, why)
    adopted = read_word(folder, "adopted")
    if adopted is None or not ID_PATTERN.fullmatch(adopted):
        refuse(folder, "no device was adopted")
    if ended(folder):
        refuse(folder, "the leg's server has ended")
    return ["-t", adopted, verb] + rest


main(sys.argv)
