# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""What setup says last really gets a window that was open before the install onto the phone.

For each shell, in a clean container: two windows are opened, the one-line install runs in one of
them, Ctrl-C ends the wait at the code, and the line that setup says to type is typed in the other
window and in the first. Each must then be a session, and know `kr`, which it didn't before. The files
that setup says it added a line to must be all that it touched, and uninstall must leave none of them
with a word of ours.

    python3 release/test/quickstart.py <static kr for x86_64 Linux> [zsh bash fish sh tcsh]

Needs Linux with podman or docker, and our server for the code.
"""

import fcntl
import gzip
import hashlib
import os
import pty
import re
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
ENGINE = shutil.which("podman") or shutil.which("docker")
IMAGE = "kr-quickstart-test"
SHELLS = {"zsh": "zsh", "bash": "bash", "fish": "fish", "sh": "dash", "tcsh": "tcsh"}
ESCAPES = re.compile(r"\x1b(\][^\x07\x1b]*(\x07|\x1b\\)|\[[0-9;?<>=]*[ -/]*[@-~]|[()][AB0]|.)")


def run(*args, **kwargs):
    return subprocess.run(args, check=True, capture_output=True, text=True, **kwargs).stdout


class Window:
    """A terminal with a shell in it, as a person has."""

    def __init__(self, box, shell, env):
        args = [ENGINE, "exec", "-it", "-e", "TERM=xterm-256color", "-e", "HOME=/root"]
        for name, value in env.items():
            args += ["-e", f"{name}={value}"]
        args += ["-w", "/root", box, shell, "-i"]
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.execv(ENGINE, args)
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
        self.seen = ""
        time.sleep(1.5)
        self.read()

    def read(self, seconds=0.5):
        until = time.time() + seconds
        while (left := until - time.time()) > 0:
            if select.select([self.fd], [], [], left)[0]:
                try:
                    data = os.read(self.fd, 65536)
                except OSError:
                    break
                if not data:
                    break
                # A shell or kr may ask the terminal what it is. A real one answers.
                if b"\x1b[6n" in data:
                    os.write(self.fd, b"\x1b[1;1R")
                if b"\x1b[c" in data:
                    os.write(self.fd, b"\x1b[?62;22c")
                self.seen += data.decode(errors="replace")

    def type(self, line):
        self.seen = ""
        os.write(self.fd, line.encode() + b"\r")

    def wait(self, pattern, seconds=60):
        until = time.time() + seconds
        while time.time() < until:
            found = re.search(pattern, self.text())
            if found:
                return found
            self.read(0.2)
        raise SystemExit(f"FAILED: no {pattern!r} on the screen:\n{self.text()}")

    def text(self):
        return ESCAPES.sub("", self.seen).replace("\r", "")


def install(window):
    """Runs the install without signing in, ends the wait at the code, and gives what comes then."""
    window.type('curl -fsSL "$KR_DOWNLOADS/install.sh" | sh')
    code = r"Code: |To add your phone|No code"
    if "skip" in window.wait(rf"Enter to skip|{code}").group():
        os.write(window.fd, b"\r")
        window.wait(code)
    time.sleep(1)
    window.seen = ""
    os.write(window.fd, b"\x03")
    window.read(4)
    return window.text()


def quick_start(window):
    """Installs, and gives what setup said last."""
    said = install(window)
    found = re.search(r"(?m)^(New terminal windows|With \S+, windows)[\s\S]*", said)
    if not found:
        raise SystemExit(f"FAILED: no quick start after Ctrl-C:\n{said}")
    return found.group(0)


def joined(window, shell):
    """Whether the window is a session now, and says which."""
    ask = 'echo "in:$KR_SESSION:"' if shell != "tcsh" else 'printenv KR_SESSION | sed "s/.*/in:&:/"'
    for _ in range(3):
        time.sleep(1)
        window.type(ask)
        window.read(1.5)
        found = re.search(r"(?m)in:([a-z0-9]{4,}):", window.text())
        if found:
            return found.group(1)
    raise SystemExit(f"FAILED: the window isn't a session:\n{window.text()}")


def knows_kr(window):
    """Whether this shell finds `kr` by its name."""
    window.type("which kr >/dev/null && echo it-is-'there' || echo it-is-'missing'")
    return window.wait(r"it-is-(there|missing)\b").group(1) == "there"


def touched(box):
    """The person's own files with a word of ours in them, as setup writes their names."""
    ours = "--exclude-dir=.kalareach --exclude-dir=systemd --exclude='*history*'"
    found = run(ENGINE, "exec", box, "sh", "-c", f"grep -rlis kalareach /root {ours} || true")
    return sorted(line.replace("/root/", "~/", 1) for line in found.split())


def check(shell, served, port):
    box = f"{IMAGE}-{shell}"
    subprocess.run([ENGINE, "rm", "-f", "-t", "0", box], capture_output=True, check=False)
    run(ENGINE, "run", "-d", "--init", "--name", box, "--network", "host", IMAGE, "sleep", "600")
    program = SHELLS[shell]
    path = run(ENGINE, "exec", box, "sh", "-c", f"command -v {program}").strip()
    run(ENGINE, "exec", box, "sh", "-c", f"chsh -s {path} root")
    # What a person who uses the shell has.
    fish, zsh = "mkdir -p /root/.config/fish", "echo 'PS1=\"$ \"' >/root/.zshrc"
    # One has three shells set up, and one has four, with more start files than one row names.
    setup = {"zsh": f"{zsh}; {fish}", "fish": fish, "sh": f"{zsh}; {fish}"}
    run(ENGINE, "exec", box, "sh", "-c", setup.get(shell, "true"))
    env = {"SHELL": path, "KR_DOWNLOADS": f"http://127.0.0.1:{port}"}

    print(f"== {shell}")
    older = Window(box, path, env)
    first = Window(box, path, env)
    said = quick_start(first)
    lines = said.rstrip().split("\n")
    # The prompt after it is not part of it.
    while lines and not lines[-1].endswith("kr uninstall takes it out again."):
        lines.pop()
    assert lines, f"it doesn't say what takes its line out again:\n{said}"
    print("\n".join("  | " + line for line in lines))
    assert len(lines) <= 14, f"{len(lines)} lines"
    assert all(len(line) <= 80 for line in lines), "wider than 80 columns"
    page = "\n".join(lines)
    added = touched(box)
    named = re.search(r"It added a line to (.*)\.\s+(\S+/)?kr uninstall takes it out again\.$", page)
    # A shell that our lines aren't for never finds kr by its name.
    assert bool(named.group(2)) == (shell == "tcsh"), page
    # In one row, where that is long enough for them. If not, it names the shells.
    files = " and ".join([", ".join(added[:-1]), *added[-1:]]).removeprefix(" and ")
    if len(f"It added a line to {files}.") <= 80:
        assert sorted(re.split(r", | and ", named.group(1))) == added, f"it touched {added}"
    else:
        assert named.group(1).startswith("the start files of "), f"it touched {added}"
    line = next(line.strip() for line in lines if line.startswith("    "))
    if shell in ("zsh", "bash", "fish"):
        # What to type first comes before the commands, which this window doesn't know yet.
        open_yet = page.index("like this one, don't, and they don't know kr yet.\nType this in them first:")
        assert open_yet < page.index(line) < page.index("kr status"), page
    for name, window in (("the window that was open before", older), ("the install window", first)):
        assert not knows_kr(window), f"{name} knows kr before anything was typed"
        window.type(line)
        window.read(4)
        session = joined(window, shell) if shell not in ("sh", "tcsh") else None
        if session is None:
            # No lines that join: after the line, kr must be there, or the line itself started it.
            if shell == "sh":
                window.type("kr")
                window.read(4)
            session = joined(window, shell)
        window.type(("command -v kr; kr " if shell != "tcsh" else "~/.kalareach/bin/kr ") + "status --details")
        window.wait(rf"(?s)(KalaReach is.*\b{session}\b|\b{session}\b.*KalaReach is)", 20)
        listed = [line.strip() for line in window.text().split("\n") if session in line]
        print(f"  {name}: typed `{line}`, and kr status lists it: {listed[-1]}")
    # An install over this one says only what is new for the window.
    said = install(first)
    assert "kr remove" not in said and "type:" not in said and "It added" not in said, said
    print("  an install over it, in a window that has it: nothing more to type")
    if shell == "bash":
        # Another shell that the person has set up since gets the line then, and that is said.
        run(ENGINE, "exec", box, "touch", "/root/.zshrc")
        said = install(first)
        assert "It added a line to ~/.zshrc. kr uninstall takes it out again." in said, said
        added = touched(box)
        assert added == ["~/.bashrc", "~/.zshrc"], added
        print("  an install over it, with zsh set up since: it names ~/.zshrc alone")
    run(ENGINE, "exec", "-e", "HOME=/root", box, "/root/.kalareach/bin/kr", "uninstall", "--yes")
    assert not touched(box), f"still there after kr uninstall: {touched(box)}"
    print(f"  kr uninstall: nothing of ours is left in {', '.join(added)}")
    run(ENGINE, "rm", "-f", "-t", "0", box)


def main():
    kr, *shells = sys.argv[1:]
    shells = shells or list(SHELLS)
    with tempfile.TemporaryDirectory() as served:
        os.mkdir(f"{served}/build")
        with open(kr, "rb") as program, gzip.open(f"{served}/build/kr.gz", "wb", 1) as packed:
            shutil.copyfileobj(program, packed)
        with open(f"{served}/build/kr.gz", "rb") as packed:
            checksum = hashlib.file_digest(packed, "sha256").hexdigest()
        shutil.copy(f"{REPO}/install/install.sh", f"{served}/install.sh")
        with open(f"{served}/test.txt", "w") as listing:
            listing.write(f"build\nkr-linux-x86_64.gz {checksum} build/kr.gz\n")
        build = f"{served}/image"
        os.mkdir(build)
        with open(f"{build}/Containerfile", "w") as recipe:
            recipe.write(
                "FROM docker.io/library/debian:trixie\n"
                "RUN apt-get update -qq && apt-get install -qq -y curl ca-certificates zsh fish tcsh passwd\n"
            )
        run(ENGINE, "build", "-q", "-t", IMAGE, "-f", f"{build}/Containerfile", build)
        server = subprocess.Popen(
            [sys.executable, f"{REPO}/release/test/serve.py", served],
            stdout=subprocess.PIPE,
            text=True,
        )
        try:
            port = server.stdout.readline().strip()
            for shell in shells:
                check(shell, served, port)
        finally:
            server.kill()
            for shell in shells:
                subprocess.run(
                    [ENGINE, "rm", "-f", "-t", "0", f"{IMAGE}-{shell}"],
                    capture_output=True,
                    check=False,
                )
            subprocess.run([ENGINE, "rmi", IMAGE], capture_output=True, check=False)
    print("ok")


if __name__ == "__main__":
    main()
