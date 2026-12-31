# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""Checks KalaReach on a Mac that has never seen it.

    python3 scripts/mac-check.py --vm NAME --ssh HOST --snapshot NAME --phone PATH --out DIR
        [--updates DIR] [--kr FILE] [install pairing sessions restart iterm update]

The Mac is a virtual machine in Parallels with a snapshot that never saw KalaReach, a person who is
logged in at its screen, and ssh. The phone is the program that
`cargo build -p kr-core --example phone` makes. Every check starts from the snapshot. The report
goes to DIR/report.txt, and pictures of what a person would see to DIR/shots, in order. `update`
needs the versions that release/test/mac-update-build.sh makes, in --updates. `iterm` is `restart`
with iTerm2 in place of Terminal, which the check fetches from its makers. --kr sets up a signed kr
that was built here, in place of the install line.
"""

import argparse
import collections
import importlib.util
import json
import pathlib
import re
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
ITERM = "https://iterm2.com/downloads/stable/iTerm2-3_7_3.zip"
# Stamps in the person's own start files, to time a new window's prompt.
STAMPS = {
    ".zshenv": "zmodload zsh/datetime; [[ -o interactive ]] && print -r -- $$ start $EPOCHREALTIME >>/tmp/stamps",
    ".zshrc": "zmodload zsh/datetime; stamp() { print -r -- $$ prompt $EPOCHREALTIME >>/tmp/stamps;"
    " precmd_functions=(${precmd_functions:#stamp}) }; precmd_functions+=(stamp)",
}


LOGIN = re.compile(r"(/usr/bin/)?login ")


class Check:
    def __init__(self, args):
        self.args = args
        self.mac = mac_vm.Mac(args.vm, args.ssh)
        self.out = pathlib.Path(args.out)
        self.shots = self.out / "shots"
        self.shots.mkdir(parents=True, exist_ok=True)
        self.report = open(self.out / "report.txt", "a")
        self.shot_number = len(list(self.shots.glob("*.png")))
        self.keys = pathlib.Path(tempfile.mkdtemp(prefix="kr-phones-"))
        self.phones = 0
        self.failed = 0
        # What a person opens to type.
        self.terminal = "Terminal"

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

    def must(self, command, **options):
        """Over ssh, where an empty answer from a command that failed would read as good news."""
        return self.mac.run(command, **options)

    def processes(self):
        return self.over_ssh("ps -axo pid=,command=")

    def windows(self):
        """How many terminal tabs are open: each has a login of its own, which iTerm2 names with its
        path."""
        return sum(bool(LOGIN.match(line.strip().partition(" ")[2].strip()))
                   for line in self.processes().splitlines())

    def window_program(self):
        """What a terminal reads from the newest program that a login of its started: the name for
        its tab, and the folder that a new tab would open in."""
        listed = self.over_ssh("ps -axo pid=,ppid=,command=")
        rows = [line.split(None, 2) for line in listed.splitlines()]
        rows = [row for row in rows if len(row) == 3]
        logins = {pid for pid, _, command in rows if LOGIN.match(command)}
        ours = [(int(pid), command.strip()) for pid, parent, command in rows if parent in logins]
        if not ours:
            return None, None
        pid, command = max(ours)
        return command, self.over_ssh(f"lsof -a -p {pid} -d cwd -Fn | sed -n 's/^n//p'").strip()

    # The phone.

    def phone(self, *args, who="phone", timeout=90):
        folder = self.keys / f"{self.phones}-{who}"
        done = subprocess.run(
            [self.args.phone, str(folder), *args], capture_output=True, timeout=timeout
        )
        return [json.loads(line) for line in done.stdout.decode().splitlines() if line[:1] == "{"]

    def sessions(self):
        lines = self.phone("list")
        # No answer is not the same as no sessions.
        if not any("machine" in line for line in lines):
            raise RuntimeError(f"the phone couldn't list the sessions: {lines}")
        return {line["session"]: line for line in lines if "session" in line}

    def start(self, *args):
        lines = self.phone("start", *args)
        return next((line["started"] for line in lines if "started" in line), None)

    def typed(self, session, command, seconds=3):
        if not session:
            return ""
        lines = self.phone("type", session, command, str(seconds))
        return "".join(line.get("terminal", "") for line in lines)

    def paired(self, code, who="phone"):
        return any("paired" in line for line in self.phone("pair", code, who=who))

    def refused(self, code, who):
        """The phone tried, and the code was no good."""
        lines = self.phone("pair", code, who=who) if code else []
        why = [line["refused"] for line in lines if "refused" in line]
        return bool(why), "".join(why) or str(lines)

    # The Mac.

    def open_terminal(self):
        running = f"{self.terminal}.app" in self.processes()
        self.mac.chord("cmd+space")
        time.sleep(2)
        self.mac.type(self.terminal.lower())
        time.sleep(1.5)
        self.mac.key("return")
        self.until(lambda: f"{self.terminal}.app" in self.processes(), 30)
        time.sleep(3)
        if self.terminal == "iTerm" and not running:
            # A new iTerm2 can ask about the local network by itself as it starts, before anything
            # of ours has run, and its question takes the keys.
            asked, _ = self.until(lambda: self.over_ssh("pgrep -x UserNotificationCenter").strip(), 10)
            if asked:
                self.say("     iTerm2 asks a question of its own as it starts")
                self.allow("iterm-start")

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

        skipped = []

        def code():
            text = self.over_ssh("cat /tmp/code.log")
            # Setup asks for an email address before the code, and Enter skips that.
            if "Enter to skip" in text and not skipped:
                skipped.append(self.mac.key("return"))
            found = [line.split("Code:")[1].strip() for line in text.splitlines() if "Code:" in line]
            return found[-1] if found else None

        found, _ = self.until(code, seconds, 0.5)
        return found, time.time() - began

    def allow(self, name):
        """Allow on the question that is on the screen."""
        time.sleep(2)
        self.shot(f"question-{name}")
        self.mac.allow()

    def reset(self):
        """The clean Mac, with Dictation's shortcut off: a missed key chord on a busy computer
        would put its question in front of the permission question that is to be answered."""
        self.mac.reset(self.args.snapshot)
        self.must("defaults write com.apple.symbolichotkeys AppleSymbolicHotKeys -dict-add 164"
                  " '{enabled = 0; value = { parameters = (262144, 4294705151); type = modifier; }; }'"
                  " && /System/Library/PrivateFrameworks/SystemAdministration.framework/Resources/activateSettings -u")

    def install(self):
        """The install line on a clean Mac, to a paired phone with every question allowed."""
        self.reset()
        if self.terminal == "iTerm":
            self.add_iterm()
        self.phones += 1
        self.shot("desktop")
        self.open_terminal()
        line = f"curl -fsSL {self.args.install} | sh"
        if self.args.kr:
            self.must("mkdir -p ~/kr-first")
            subprocess.run(["scp", "-q", self.args.kr, f"{self.args.ssh}:kr-first/kr"], check=True,
                           timeout=300)
            line = "~/kr-first/kr setup --test"
        code, took = self.shown_code(line)
        self.shot("code")
        self.holds("a code within a minute of the install line", code and took < 60, f"{took:.1f} s")
        if not code:
            raise RuntimeError("no code")
        self.pair_first(code)
        self.mac.line("exit")
        self.holds("a session without a window opens the person's folders", self.opens_folders())
        return code

    def add_iterm(self):
        """iTerm2 on the clean Mac, set to open its windows again after a restart."""
        fetch = f"curl -fsSL -o /tmp/iterm.zip {ITERM} && ditto -xk /tmp/iterm.zip /Applications"
        self.must(fetch, timeout=300)
        for setting in ("SUEnableAutomaticChecks -bool false", "NoSyncTipsDisabled -bool true",
                        "NSQuitAlwaysKeepsWindows -bool true", "PromptOnQuit -bool false",
                        # It asks before it quits with more than one window, restart or not.
                        "OnlyWhenMoreTabs -bool false"):
            self.must(f"defaults write com.googlecode.iterm2 {setting}")

    def opens_folders(self):
        session = self.start()
        if not session:
            return False
        read = self.reads_folders(session)
        self.phone("close", session)
        return read

    def reads_folders(self, session):
        out = self.typed(session, "ls ~/Documents ~/Desktop ~/Downloads >/dev/null && echo files-$((1+1))", 5)
        return "files-2" in out and "not permitted" not in out

    def pair_first(self, code):
        began = time.time()
        paired = self.paired(code)
        took = time.time() - began
        self.holds("the machine is on the phone within ten seconds", paired and took < 10, f"{took:.1f} s")
        # macOS asks about the local network once a phone is paired, on top of the folders.
        for question in ("local-network", "documents", "desktop", "downloads"):
            self.allow(question)
        time.sleep(2)
        self.shot("answered")
        # A press that a busy computer lost leaves a question up, and folders closed.
        for again in range(3):
            if self.opens_folders():
                break
            self.say("     a question was still up and is answered again")
            self.allow(f"again-{again}")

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
            self.mac.line("echo typed ${KR_SESSION:-plain} > /tmp/typed")
            time.sleep(1.5)
            self.shot("window-" + case.replace(" ", "-"))
            took = prompt_time(self.over_ssh("cat /tmp/stamps"))
            typed = self.over_ssh("cat /tmp/typed").split()
            # With kr the window is a session, and without it a plain shell.
            works = typed[:1] == ["typed"] and (typed[1:] == ["plain"]) == bool(breaks)
            self.holds(
                f"a new window gives a normal prompt {case}",
                works and took is not None and took < 2.5,
                f"prompt after {took:.2f} s, {' '.join(typed)}" if took is not None else "no prompt",
            )
            self.mac.chord("cmd+w")
            time.sleep(1.5)
            if breaks:
                self.over_ssh(f"rm -f ~/.kalareach/bin/kr; ln -s {shell_quote(real)} ~/.kalareach/bin/kr")

    # 2. Pairing: remove on each side, pair again, and codes that are no good any more.

    def check_pairing(self):
        first = self.install()
        self.holds("the machine lists the phone", "Test phone" in self.must(f"{KR} status"))
        self.phone("remove")
        gone, took = self.until(lambda: "Test phone" not in self.must(f"{KR} status"), 20)
        self.holds("removed on the phone, the machine forgets it", gone, f"{took:.1f} s")
        self.open_terminal()
        second, _ = self.shown_code(f"{KR} pair")
        self.shot("pair-again")
        self.holds("it pairs again the first time", second and self.paired(second))
        self.mac.line("exit")
        used, why = self.refused(second, "other")
        self.holds("a used code is refused", used, why)
        removed = self.must(f"{KR} remove 'Test phone'")
        listed = self.phone("list")
        self.holds(
            "removed on the machine, the phone is refused",
            "Removed" in removed
            and any(line.get("error") == "removed" for line in listed)
            and "Test phone" not in self.must(f"{KR} status"),
            str(listed[-1:]),
        )
        old, _ = self.shown_code(f"{KR} pair")
        self.mac.chord("ctrl+c")
        time.sleep(1)
        self.mac.line("exit")
        new, _ = self.shown_code(f"{KR} pair")
        stale, why = self.refused(old, "stale") if old and old != new else (False, "no two codes")
        self.holds("an old code is refused", stale, why)
        self.holds("and the new one works", new and self.paired(new, who="third"))
        self.mac.line("exit")
        first_again, why = self.refused(first, "late")
        self.holds("the first code is refused too", first_again, why)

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
            # A folder that macOS asks nobody about.
            out = self.typed(session, "cd /usr/share && ls . >/dev/null && echo at-$((40+2))-$PWD")
            self.holds(f"the phone changes folder and types ({kind})", "at-42-/usr/share" in out)
            if window:
                read = self.reads_folders(session)
                self.shot("documents-in-window")
                self.holds("a window that the phone opened reads the person's folders, "
                           "with nobody at the desk", read)
            self.phone("close", session)
            gone, took = self.until(
                lambda: session not in self.sessions()
                and self.over_ssh(f"test -e ~/.kalareach/run/s/{session} || echo gone").strip() == "gone"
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
                self.mac.line("cd /usr/share && sleep 600")
                time.sleep(3)
                name, folder = self.window_program()
                self.holds(
                    "the tab is named after the job and a new tab would open in its folder",
                    name == "sleep" and folder == "/usr/share",
                    f"{name} in {folder}",
                )
            else:
                name, _ = self.window_program()
                self.holds("an idle tab is named after the shell", name == "-zsh", str(name))
            tabs = self.windows()
            self.mac.chord("cmd+w")
            time.sleep(35)
            self.shot("window-closed-" + ("busy" if busy else "idle"))
            closed = self.windows() == tabs - 1
            there = self.sessions().get(session)
            if busy:
                self.holds("closing a window with a job asks nothing", closed)
                self.holds("and the job goes on", there and not there["window"] and "sleep 600" in self.processes())
                self.phone("close", session)
            else:
                self.holds("closing a window with nothing running ends the session", closed and not there)

    def check_restart(self):
        self.install()
        home = self.must("echo $HOME").strip()
        for name in ("Documents", "Downloads"):
            self.typed(self.start(f"{home}/{name}"), "true")
        self.open_terminal()
        for folder in ("/tmp", "/usr/share"):
            self.new_window()
            self.mac.line(f"cd {folder}")
            time.sleep(1)
        # Nobody uses these two. macOS opens the window again, with a session of its own, and the one
        # from the phone is gone.
        self.new_window()
        self.start("/usr/lib")
        time.sleep(3)
        # The way the Apple menu restarts, so that macOS opens the windows again, with the box
        # "Reopen windows when logging back in" ticked, as it is on a Mac out of the box.
        self.must("defaults write com.apple.loginwindow TALLogoutSavesState -bool true")
        script = "osascript -e 'tell application \"loginwindow\" to «event aevtrrst»'\n"
        self.over_ssh("cat > /tmp/restart.sh", stdin=script.encode())
        self.new_window()
        time.sleep(3)
        folders = collections.Counter((s["folder"], s["window"]) for s in self.sessions().values())
        tabs = self.windows()
        self.shot("before-restart")
        boot = self.must("sysctl -n kern.bootsessionuuid").strip()
        expected = [(f"{home}/Documents", False), (f"{home}/Downloads", False), (home, True)]
        expected += [("/tmp", True), ("/usr/share", True), (home, True), ("/usr/lib", False)]
        self.holds(
            "the seven sessions are in their folders before the restart",
            folders == collections.Counter(expected),
            str(sorted(folders.elements())),
        )
        began = time.time()
        self.mac.line("sh /tmp/restart.sh")
        down, _ = self.until(lambda: not self.mac.answers(), 90, 2)
        if not self.holds("the Mac restarts", down):
            self.shot("no-restart")
            return
        self.mac.wait_until_up()
        self.holds("it is a new start of the computer", self.must("sysctl -n kern.bootsessionuuid").strip() != boot)
        # The window that was open before setup was none, and comes back as a session of its own.
        back = folders + collections.Counter({(home, True): 1})
        back -= collections.Counter({("/usr/lib", False): 1})
        self.until(lambda: len(self.sessions()) >= sum(back.values()), 90, 3)
        took = time.time() - began
        time.sleep(20)
        self.shot("after-restart")
        after = collections.Counter((s["folder"], s["window"]) for s in self.sessions().values())
        self.holds(
            "after a restart the used sessions are back in their folders, once each",
            after == back,
            f"{took:.0f} s; before {sorted(folders.elements())}; after {sorted(after.elements())}",
        )
        again = self.windows()
        self.holds("each window is back once", again == tabs, f"{tabs} before, {again} after")

    def check_iterm(self):
        self.terminal = "iTerm"
        try:
            self.check_restart()
        finally:
            self.terminal = "Terminal"

    # 11. Two updates under a long job whose window is closed: the first one installs itself after
    # the main process was killed, the second one is asked for.

    def check_update(self):
        built = pathlib.Path(self.args.updates)
        served = pathlib.Path(tempfile.mkdtemp(prefix="kr-served-"))
        shutil.copytree(built / "dl", served, dirs_exist_ok=True)
        versions = sorted(path.name for path in (built / "signed").iterdir())
        if len(versions) != 3:
            raise RuntimeError(f"--updates holds {len(versions)} versions, not three")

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
            self.reset()
            self.phones += 1
            tunnel = subprocess.Popen(
                ["ssh", "-N", "-o", "ControlPath=none", "-o", "ExitOnForwardFailure=yes",
                 "-R", f"{port}:127.0.0.1:{port}", self.args.ssh]
            )
            downloads = f"http://127.0.0.1:{port}"
            # Not in /tmp, which a Mac that is still starting can empty.
            self.must("mkdir -p ~/kr-first")
            subprocess.run(
                ["scp", "-q", str(built / "dl" / versions[0] / "kr"), f"{self.args.ssh}:kr-first/kr"],
                check=True, timeout=300,
            )
            self.open_terminal()
            # For the main process, which the system starts. Typed at the desk, because what ssh
            # sets reaches nothing that the desktop's session starts.
            self.mac.line(f"launchctl setenv KR_DOWNLOADS {downloads}")
            time.sleep(2)
            code, _ = self.shown_code(f"KR_DOWNLOADS={downloads} ~/kr-first/kr setup --test")
            if not self.holds("the first version sets up", code):
                return
            self.pair_first(code)
            self.mac.line("exit")
            told = self.over_ssh("ps eww -o command= -p $(cat ~/.kalareach/run/update.pid)")
            self.holds("the main process looks for updates where this check serves them",
                       f"KR_DOWNLOADS={downloads}" in told.split())
            job = self.new_window()
            if not self.holds("a window for the job is a session", job):
                return
            self.mac.line(
                "for i in {1..600}; do echo line-$i | tee -a /tmp/job; sleep 0.5; done; echo over >>/tmp/job"
            )
            time.sleep(3)
            self.mac.chord("cmd+w")
            time.sleep(2)
            self.shot("job-window-closed")
            for version, how in zip(versions[1:], ("installs itself", "with kr update")):
                offer(version)
                began = time.time()
                said = ""
                if how == "installs itself":
                    # Nobody types anything: the main process that comes back after it was killed
                    # finds that it last looked long ago.
                    self.must("cd ~/.kalareach && plutil -replace checked -integer 0 update.json"
                              " && plutil -replace tried -integer 0 update.json"
                              " && kill -9 $(cat run/update.pid)")
                else:
                    said = self.over_ssh(f"KR_DOWNLOADS={downloads} {KR} update", timeout=180)
                runs, _ = self.until(lambda: self.main_version() == version, 60, 0.5)
                took = time.time() - began
                self.shot(f"updated-{version}")
                self.holds(
                    f"an update to {version} {how} in under 30 seconds",
                    runs and took < 30,
                    f"{took:.1f} s; {said.strip()}".rstrip("; "),
                )
            lines = len(self.over_ssh("cat /tmp/job").splitlines())
            self.holds(
                "the job still runs and is on the phone",
                job in self.sessions() and 0 < lines < 600,
                f"at line {lines}",
            )
            self.shot("after-updates")
            self.holds("the permissions stay", self.opens_folders())
            # Until here each version was started by the one before. macOS asks again when it starts
            # a program from another place than the one that was allowed.
            before = self.must("cat ~/.kalareach/run/update.pid").strip()
            self.must(f"kill -9 {before}")
            back, _ = self.until(
                lambda: self.over_ssh("cat ~/.kalareach/run/update.pid").strip() not in ("", before)
                and job in self.sessions(), 60, 1
            )
            self.holds(
                "and once macOS started the new version itself",
                back and self.opens_folders() and self.main_version() == versions[-1],
            )
            done, _ = self.until(lambda: "over" in self.over_ssh("tail -1 /tmp/job"), 360, 10)
            count = self.over_ssh("grep -c line- /tmp/job").strip()
            self.holds("the job finishes with every line", done and count == "600", f"{count} lines")
            out = self.typed(job, "echo seen-$((1+1))")
            self.holds("and the phone still types into it", "seen-2" in out)
        finally:
            if tunnel:
                tunnel.kill()
            server.kill()
            shutil.rmtree(served)

    def main_version(self):
        """What the main process that runs now said of itself as it started. The file that it was
        started from can be a newer one by now."""
        said = self.over_ssh(
            "kill -0 $(cat ~/.kalareach/run/update.pid)"
            " && grep -aoE 'INFO kr [0-9.]+ runs' ~/.kalareach/kr.log | tail -1"
        ).split()
        return said[2] if said else None


def prompt_time(stamps):
    """From the first shell that the window started to the last prompt. With kr that is the shell
    that becomes the window and the prompt of the shell in the session."""
    starts, prompts = [], []
    for line in stamps.splitlines():
        _, what, at = line.split()
        (starts if what == "start" else prompts).append(float(at))
    return prompts[-1] - starts[0] if starts and prompts else None


def shell_quote(text):
    return "'" + text.replace("'", "'\\''") + "'"


def main():
    checks = ["install", "pairing", "sessions", "restart", "iterm", "update"]
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("checks", nargs="*", help=f"of {', '.join(checks)}; all without any")
    parser.add_argument("--vm", required=True)
    parser.add_argument("--ssh", required=True)
    parser.add_argument("--snapshot", required=True)
    parser.add_argument("--phone", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--updates", help="what release/test/mac-update-build.sh made")
    parser.add_argument("--install", default="https://reach.kala.to/install")
    parser.add_argument("--kr", help="a signed kr of your own to set up, instead of the install line")
    args = parser.parse_args()
    wanted = args.checks or [name for name in checks if name != "update" or args.updates]
    if unknown := set(wanted) - set(checks):
        parser.error(f"there is no check {', '.join(sorted(unknown))}")
    check = Check(args)
    try:
        for name in wanted:
            began = time.time()
            check.say(f"== {name}, {time.strftime('%Y-%m-%d %H:%M')}")
            try:
                getattr(check, f"check_{name}")()
            except (RuntimeError, subprocess.SubprocessError, KeyError, ValueError) as error:
                check.holds(f"{name} ran to its end", False, str(error))
            version = check.over_ssh(f"{KR} --version 2>/dev/null").strip()
            check.say(f"     {name}: {time.time() - began:.0f} s, {version}")
    finally:
        shutil.rmtree(check.keys)
    check.say(f"{check.failed} didn't hold")
    return 1 if check.failed else 0


if __name__ == "__main__":
    sys.exit(main())
