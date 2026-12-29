# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Checks KalaReach on a Mac that has never seen it.

    python3 scripts/mac-check.py --vm NAME --ssh HOST --snapshot NAME --phone PATH --out DIR
        [--updates DIR] [install pairing sessions restart update]

The Mac is a virtual machine in Parallels with a snapshot that never saw KalaReach, a person who is
logged in at its screen, and ssh. The phone is the program that
`cargo build -p kr-core --example phone` makes. Every check starts from the snapshot. The report
goes to DIR/report.txt, and pictures of what a person would see to DIR/shots, in order. `update`
needs the versions that release/test/mac-update-build.sh makes, in --updates.
"""

import argparse
import collections
import importlib.util
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time

# Nothing extra lands in the folder.
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location(
    "mac_vm", pathlib.Path(__file__).with_name("mac-vm.py")
)
mac_vm = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mac_vm)

KR = "~/.kalareach/bin/kr"
# Stamps in the person's own start files, to time a new window's prompt.
STAMPS = {
    ".zshenv": "zmodload zsh/datetime; print -r -- $$ start $EPOCHREALTIME >>/tmp/stamps",
    ".zshrc": "zmodload zsh/datetime; stamp() { print -r -- $$ prompt $EPOCHREALTIME >>/tmp/stamps;"
    " precmd_functions=(${precmd_functions:#stamp}) }; precmd_functions+=(stamp)",
}


class Check:
    def __init__(self, args):
        self.args = args
        self.mac = mac_vm.Mac(args.vm, args.ssh)
        self.out = pathlib.Path(args.out)
        self.shots = self.out / "shots"
        self.shots.mkdir(parents=True, exist_ok=True)
        self.report = open(self.out / "report.txt", "a")
        self.shot_number = len(list(self.shots.glob("*.png")))
        self.phones = {}
        self.failed = 0

    # What is said and kept.

    def say(self, text):
        print(text, flush=True)
        print(text, file=self.report, flush=True)

    def holds(self, what, held, detail=""):
        self.failed += not held
        self.say(f"{'ok  ' if held else 'FAIL'} {what} {detail}".rstrip())
        return held

    def shot(self, name):
        self.shot_number += 1
        self.mac.shot(str(self.shots / f"{self.shot_number:03}-{name}.png"))

    def until(self, test, seconds, step=1.0):
        """Waits until `test` gives something, and says how long that took."""
        began = time.time()
        while time.time() - began < seconds:
            found = test()
            if found:
                return found, time.time() - began
            time.sleep(step)
        return None, time.time() - began

    def over_ssh(self, command, **options):
        return self.mac.run(command, check=False, **options)

    def processes(self):
        return self.over_ssh("ps -axo pid=,command=")

    def windows(self):
        """How many terminal tabs are open: each has a login of its own."""
        return sum(" login " in f" {line} " for line in self.processes().splitlines())

    # The phone.

    def phone(self, *args, who="phone", timeout=90):
        folder = self.phones.setdefault(who, tempfile.mkdtemp(prefix="kr-phone-"))
        done = subprocess.run(
            [self.args.phone, folder, *args], capture_output=True, timeout=timeout
        )
        return [json.loads(line) for line in done.stdout.decode().splitlines() if line[:1] == "{"]

    def sessions(self):
        return {line["session"]: line for line in self.phone("list") if "session" in line}

    def start(self, *args):
        lines = self.phone("start", *args)
        return next((line["started"] for line in lines if "started" in line), None)

    def typed(self, session, command, seconds=3):
        lines = self.phone("type", session, command, str(seconds))
        return "".join(line.get("terminal", "") for line in lines)

    def paired(self, code, who="phone"):
        return any("paired" in line for line in self.phone("pair", code, who=who))

    # The Mac.

    def open_terminal(self):
        self.mac.chord("cmd+space")
        time.sleep(2)
        self.mac.type("terminal")
        time.sleep(1.5)
        self.mac.key("return")
        self.until(lambda: "Terminal.app" in self.processes(), 30)
        time.sleep(3)

    def new_window(self, wait=3):
        before = set(self.sessions())
        self.mac.chord("cmd+n")
        time.sleep(wait)
        new, _ = self.until(lambda: set(self.sessions()) - before, 15)
        return new.pop() if new else None

    def shown_code(self, command, seconds=90):
        """Runs `command` in the front window so that what it shows is also kept, and reads the
        code from that. It gives the code and how long it took."""
        self.mac.line("rm -f /tmp/code.log; script -q /tmp/code.log /bin/zsh -f")
        time.sleep(2)
        self.mac.type(command)
        began = time.time()
        self.mac.key("return")

        def code():
            text = self.over_ssh("cat /tmp/code.log")
            found = [line.split("Code:")[1].strip() for line in text.splitlines() if "Code:" in line]
            return found[-1] if found else None

        found, _ = self.until(code, seconds, 0.5)
        return found, time.time() - began

    def allow(self, name):
        """Allow on the question that is on the screen."""
        time.sleep(2)
        self.shot(f"question-{name}")
        self.mac.press_button(3)

    def install(self):
        """The install line on a clean Mac, to a paired phone with every question allowed."""
        self.mac.reset(self.args.snapshot)
        self.phones = {}
        self.shot("desktop")
        self.open_terminal()
        code, took = self.shown_code(f"curl -fsSL {self.args.install} | sh")
        self.shot("code")
        self.holds("a code within a minute of the install line", code and took < 60, f"{took:.1f} s")
        if not code:
            raise RuntimeError("no code")
        self.allow("local-network")
        self.pair_first(code)
        self.mac.line("exit")
        return code

    def pair_first(self, code):
        began = time.time()
        paired = self.paired(code)
        took = time.time() - began
        self.holds("the machine is on the phone within ten seconds", paired and took < 10, f"{took:.1f} s")
        for folder in ("documents", "desktop", "downloads"):
            self.allow(folder)
        time.sleep(2)
        self.shot("answered")

    # 1. The install line, and a window when kr is gone, broken or stuck.

    def check_install(self):
        self.install()
        for name, line in STAMPS.items():
            self.over_ssh(f"printf '%s\\n' {shell_quote(line)} >> ~/{name}")
        cases = {
            "with kr": None,
            "with kr deleted": "rm ~/.kalareach/bin/kr",
            "with kr broken": "rm ~/.kalareach/bin/kr; printf '#!/bin/sh\\nexit 1\\n' > ~/.kalareach/bin/kr",
            "with kr stuck": "rm ~/.kalareach/bin/kr; printf '#!/bin/sh\\nsleep 600\\n' > ~/.kalareach/bin/kr",
        }
        real = self.over_ssh("readlink ~/.kalareach/bin/kr").strip()
        for case, breaks in cases.items():
            if breaks:
                self.over_ssh(f"{breaks}; chmod 755 ~/.kalareach/bin/kr 2>/dev/null")
            self.over_ssh("rm -f /tmp/stamps /tmp/typed")
            self.mac.chord("cmd+n")
            time.sleep(4)
            self.mac.line("echo typed > /tmp/typed")
            time.sleep(1.5)
            self.shot("window-" + case.replace(" ", "-"))
            took = prompt_time(self.over_ssh("cat /tmp/stamps"))
            works = self.over_ssh("cat /tmp/typed").strip() == "typed"
            self.holds(
                f"a new window gives a normal prompt {case}",
                works and took is not None and took < 2.5,
                f"prompt after {took:.2f} s" if took is not None else "no prompt",
            )
            self.mac.chord("cmd+w")
            time.sleep(1.5)
            if breaks:
                self.over_ssh(f"rm -f ~/.kalareach/bin/kr; ln -s {shell_quote(real)} ~/.kalareach/bin/kr")

    # 2. Pairing: remove on each side, pair again, and codes that are no good any more.

    def check_pairing(self):
        first = self.install()
        self.phone("remove")
        status = self.over_ssh(f"{KR} status")
        self.holds("removed on the phone, the machine forgets it", "Test phone" not in status)
        self.open_terminal()
        second, _ = self.shown_code(f"{KR} pair")
        self.shot("pair-again")
        self.holds("it pairs again the first time", second and self.paired(second))
        self.mac.line("exit")
        self.holds("a used code is refused", not self.paired(second, who="other"))
        removed = self.over_ssh(f"{KR} remove 'Test phone'")
        listed = self.phone("list")
        self.holds(
            "removed on the machine, the phone is refused",
            "Removed" in removed and not any("machine" in line for line in listed),
            str(listed[-1:]),
        )
        old, _ = self.shown_code(f"{KR} pair")
        self.mac.chord("ctrl+c")
        time.sleep(1)
        self.mac.line("exit")
        new, _ = self.shown_code(f"{KR} pair")
        self.holds("an old code is refused", old and old != new and not self.paired(old, who="other"))
        self.holds("and the new one works", new and self.paired(new, who="third"))
        self.mac.line("exit")
        self.holds("the first code is refused too", not self.paired(first, who="other"))

    # 3. Sessions that the phone starts and closes, with a window and without, and at the desk.

    def check_sessions(self):
        self.install()
        for window in (True, False):
            kind = "with a window" if window else "without a window"
            tabs = self.windows()
            began = time.time()
            session = self.start(*(["--window"] if window else []))
            took = time.time() - began
            if not self.holds(f"the phone starts a session {kind}", session, f"{took:.1f} s"):
                continue
            time.sleep(3)
            self.shot("started-" + ("window" if window else "hidden"))
            self.holds(f"a window opens only when asked ({kind})", self.windows() == tabs + window)
            out = self.typed(session, "cd ~/Documents && ls . >/dev/null && echo at-$((40+2))-$PWD")
            self.holds(
                f"the phone changes folder and types ({kind})",
                "at-42-/Users/" in out and "/Documents" in out,
            )
            self.phone("close", session)
            gone, took = self.until(
                lambda: session not in self.sessions()
                and f"hold {session}" not in self.processes()
                and self.windows() == tabs,
                15,
            )
            self.shot("closed-" + ("window" if window else "hidden"))
            self.holds(f"closed from the phone, it and its window are gone ({kind})", gone, f"{took:.1f} s")
        self.open_terminal()
        for busy in (False, True):
            session = self.new_window()
            if not self.holds("a new Terminal window is a session", session):
                continue
            if busy:
                self.mac.line("sleep 600")
                time.sleep(2)
            self.mac.chord("cmd+w")
            time.sleep(35)
            self.shot("window-closed-" + ("busy" if busy else "idle"))
            there = session in self.sessions()
            if busy:
                self.holds("closing a window with a job asks nothing and the job goes on", there)
                self.phone("close", session)
            else:
                self.holds("closing a window with nothing running ends the session", not there)

    # 10. A restart: sessions back in their folders, once each.

    def check_restart(self):
        self.install()
        hidden = [self.start(f"/Users/tester/{name}") for name in ("Documents", "Downloads")]
        self.open_terminal()
        for folder in ("/tmp", "/usr/share"):
            self.new_window()
            self.mac.line(f"cd {folder}")
            time.sleep(1)
        time.sleep(3)
        # The way the Apple menu restarts, so that macOS opens the windows again.
        script = "osascript -e 'tell application \"loginwindow\" to «event aevtrrst»'\n"
        self.over_ssh("cat > /tmp/restart.sh", stdin=script.encode())
        self.new_window()
        time.sleep(3)
        folders = collections.Counter((s["folder"], s["window"]) for s in self.sessions().values())
        tabs = self.windows()
        self.shot("before-restart")
        began = time.time()
        self.mac.line("sh /tmp/restart.sh")
        down, _ = self.until(lambda: not self.mac.answers(), 90, 2)
        if not self.holds("the Mac restarts", down):
            self.shot("no-restart")
            return
        self.mac.wait_until_up()
        self.until(lambda: len(self.sessions()) >= sum(folders.values()), 90, 3)
        took = time.time() - began
        time.sleep(20)
        self.shot("after-restart")
        after = collections.Counter((s["folder"], s["window"]) for s in self.sessions().values())
        self.holds(
            "after a restart the sessions are back in their folders, once each",
            after == folders,
            f"{took:.0f} s; before {sorted(folders.elements())}; after {sorted(after.elements())}",
        )
        again = self.windows()
        self.holds("each window is back once", again == tabs, f"{tabs} before, {again} after")
        sessions = self.sessions()
        self.holds("the sessions without a window keep their names", all(s in sessions for s in hidden))

    # 11. Two updates under a long job whose window is closed and whose main process was killed.

    def check_update(self):
        built = pathlib.Path(self.args.updates)
        served = pathlib.Path(tempfile.mkdtemp(prefix="kr-served-"))
        shutil.copytree(built / "dl", served, dirs_exist_ok=True)
        versions = sorted(path.name for path in (built / "signed").iterdir())

        def offer(version):
            shutil.copy(built / "signed" / version, served / "test.manifest")

        offer(versions[0])
        serve = pathlib.Path(__file__).resolve().parent.parent / "release/test/serve.py"
        server = subprocess.Popen(
            [sys.executable, str(serve), str(served)], stdout=subprocess.PIPE
        )
        port = int(server.stdout.readline())
        tunnel = None
        try:
            self.mac.reset(self.args.snapshot)
            self.phones = {}
            tunnel = subprocess.Popen(
                ["ssh", "-N", "-o", "ControlPath=none", "-o", "ExitOnForwardFailure=yes",
                 "-R", f"{port}:127.0.0.1:{port}", self.args.ssh]
            )
            downloads = f"http://127.0.0.1:{port}"
            # For the main process, which the system starts.
            self.over_ssh(f"launchctl setenv KR_DOWNLOADS {downloads}; mkdir -p /tmp/kr-first")
            subprocess.run(
                ["scp", "-q", str(built / "dl" / versions[0] / "kr"), f"{self.args.ssh}:/tmp/kr-first/kr"],
                check=True, timeout=300,
            )
            self.open_terminal()
            code, _ = self.shown_code(f"KR_DOWNLOADS={downloads} /tmp/kr-first/kr setup --test")
            if not self.holds("the first version sets up", code):
                return
            self.allow("local-network")
            self.pair_first(code)
            self.mac.line("exit")
            job = self.new_window()
            self.mac.line(
                "for i in {1..600}; do echo line-$i | tee -a /tmp/job; sleep 0.5; done; echo over >>/tmp/job"
            )
            time.sleep(3)
            self.mac.chord("cmd+w")
            time.sleep(2)
            self.shot("job-window-closed")
            self.over_ssh("kill -9 $(cat ~/.kalareach/run/update.pid)")
            for version in versions[1:]:
                offer(version)
                began = time.time()
                said = self.over_ssh(f"KR_DOWNLOADS={downloads} {KR} update", timeout=180)
                runs, _ = self.until(lambda: self.main_version() == version, 60, 0.5)
                took = time.time() - began
                self.shot(f"updated-{version}")
                self.holds(
                    f"an update to {version} takes under 30 seconds",
                    runs and took < 30,
                    f"{took:.1f} s; {said.strip()}",
                )
            lines = len(self.over_ssh("cat /tmp/job").splitlines())
            self.holds(
                "the job still runs and is on the phone",
                job in self.sessions() and 0 < lines < 600,
                f"at line {lines}",
            )
            session = self.start()
            out = self.typed(
                session, "ls ~/Documents ~/Desktop ~/Downloads >/dev/null && echo files-$((1+1))", 5
            )
            self.shot("after-updates")
            self.holds("the permissions stay", "files-2" in out and "not permitted" not in out)
            done, _ = self.until(lambda: "over" in self.over_ssh("tail -1 /tmp/job"), 360, 10)
            count = self.over_ssh("grep -c line- /tmp/job").strip()
            self.holds("the job finishes with every line", done and count == "600", f"{count} lines")
        finally:
            if tunnel:
                tunnel.kill()
            server.kill()
            shutil.rmtree(served)

    def main_version(self):
        """The version of the main process that runs now."""
        opened = self.over_ssh("lsof -a -p $(cat ~/.kalareach/run/update.pid) -d txt -Fn")
        found = [
            line.split("/versions/")[1].split("/")[0]
            for line in opened.splitlines()
            if "/versions/" in line
        ]
        return found[0] if found else None


def prompt_time(stamps):
    """From the start of the last shell that reached a prompt to that prompt."""
    starts, took = {}, None
    for line in stamps.splitlines():
        pid, what, at = line.split()
        if what == "start":
            starts[pid] = float(at)
        elif pid in starts:
            took = float(at) - starts[pid]
    return took


def shell_quote(text):
    return "'" + text.replace("'", "'\\''") + "'"


def main():
    checks = ["install", "pairing", "sessions", "restart", "update"]
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("checks", nargs="*", help=f"of {', '.join(checks)}; all without any")
    parser.add_argument("--vm", required=True)
    parser.add_argument("--ssh", required=True)
    parser.add_argument("--snapshot", required=True)
    parser.add_argument("--phone", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--updates", help="what release/test/mac-update-build.sh made")
    parser.add_argument("--install", default="https://reach.kala.to/install")
    args = parser.parse_args()
    wanted = args.checks or [name for name in checks if name != "update" or args.updates]
    if unknown := set(wanted) - set(checks):
        parser.error(f"there is no check {', '.join(sorted(unknown))}")
    check = Check(args)
    for name in wanted:
        began = time.time()
        check.say(f"== {name}, {time.strftime('%Y-%m-%d %H:%M')}")
        try:
            getattr(check, f"check_{name}")()
        except (RuntimeError, subprocess.SubprocessError, KeyError, ValueError) as error:
            check.holds(f"{name} ran to its end", False, str(error))
        version = check.over_ssh(f"{KR} --version 2>/dev/null").strip()
        check.say(f"     {name}: {time.time() - began:.0f} s, {version}")
    check.say(f"{check.failed} didn't hold")
    return 1 if check.failed else 0


if __name__ == "__main__":
    sys.exit(main())
