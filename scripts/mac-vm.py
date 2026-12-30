# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""What it takes to drive a Mac in Parallels from the outside: its keyboard, its screen and ssh.

Used by mac-check.py, and by hand:

    python3 scripts/mac-vm.py --vm NAME c:cmd+space s:2 t:terminal k:return shot:/tmp/a.png

k:key[*times]  t:text  f:file (types what is in it)  c:mod+key  allow  s:seconds  shot:file
"""

import json
import subprocess
import sys
import time

KEYS = {
    "return": 36, "tab": 23, "space": 65, "esc": 9, "up": 98, "down": 104, "left": 100,
    "right": 102, "end": 103, "bs": 22, "cmd": 115, "ctrl": 37, "opt": 64, "shift": 50, "f5": 71,
}
_ROWS = {"1234567890": 10, "-=": 20, "qwertyuiop[]": 24, "asdfghjkl;'`": 38, "\\zxcvbnm,./": 51}
CHARS = {char: base + at for chars, base in _ROWS.items() for at, char in enumerate(chars)}
CHARS[" "] = 65
SHIFTED = dict(zip('!@#$%^&*()_+{}|:"<>?~', "1234567890-=[]\\;',./`"))


class Mac:
    def __init__(self, vm, ssh=None):
        self.vm = vm
        self.ssh = ssh

    def parallels(self, *args, **options):
        return subprocess.run(
            ["prlctl", *args], check=True, capture_output=True, timeout=300, **options
        ).stdout.decode()

    def _send(self, events, delay):
        body = [{"key": key, "event": event, "delay": delay} for key, event in events]
        self.parallels("send-key-event", self.vm, "-j", input=json.dumps(body).encode())

    def key(self, name, times=1):
        for _ in range(times):
            self._send([(KEYS[name], "press"), (KEYS[name], "release")], 40)
            time.sleep(0.15)

    def chord(self, keys):
        """"cmd+w": the modifiers go down, the last key is pressed, and they come up again."""
        *mods, last = keys.split("+")
        code = KEYS.get(last, CHARS.get(last))
        events = [(KEYS[mod], "press") for mod in mods] + [(code, "press"), (code, "release")]
        events += [(KEYS[mod], "release") for mod in reversed(mods)]
        self._send(events, 40)

    def type(self, text):
        # One call for the whole text: a call a key loses some and repeats others.
        events = []
        for char in text:
            shift = char.isupper() or char in SHIFTED
            code = CHARS[SHIFTED[char]] if char in SHIFTED else CHARS[char.lower()]
            keys = [(code, "press"), (code, "release")]
            if shift:
                keys = [(KEYS["shift"], "press"), *keys, (KEYS["shift"], "release")]
            events += keys
        self._send(events, 30)

    def line(self, text):
        self.type(text)
        self.key("return")

    def shot(self, file):
        # Parallels now and then fails a picture, and gives it when asked again.
        for again in (True, True, False):
            try:
                self.parallels("capture", self.vm, "--file", file)
                return
            except subprocess.CalledProcessError:
                if not again:
                    raise
                time.sleep(2)

    def allow(self):
        """Presses Allow on the permission question on the screen. Keys alone can't, so VoiceOver
        goes to the last thing in the dialog, which is that button."""
        self._voice_over(True)
        # The first start of VoiceOver on a Mac is the slow one.
        time.sleep(8)
        self.chord("ctrl+opt+end")
        time.sleep(1.5)
        self.chord("ctrl+opt+space")
        time.sleep(1.5)
        self._voice_over(False)
        time.sleep(2)

    def _voice_over(self, on):
        """Turns VoiceOver on or off and waits until it is: on a busy computer it takes its time,
        and keys that come before that go nowhere. Now and then the shortcut itself is lost, which
        would leave every later press the wrong way round, so it is looked at first and pressed
        again. Without ssh there is nothing to look at."""
        def runs():
            return bool(self.run("pgrep -x VoiceOver >/dev/null && echo on", check=False).strip())

        if not self.ssh:
            self.chord("cmd+f5")
            return
        for _ in range(3):
            if runs() == on:
                return
            self.chord("cmd+f5")
            until = time.time() + 30
            while runs() != on and time.time() < until:
                time.sleep(1)

    def run(self, command, check=True, timeout=120, stdin=None):
        """A command over ssh. What it prints comes back."""
        done = subprocess.run(
            ["ssh", "-o", "ConnectTimeout=20", self.ssh, command],
            capture_output=True, timeout=timeout, input=stdin,
        )
        if check and done.returncode != 0:
            raise RuntimeError(f"{command}: {done.stderr.decode().strip()}")
        # A file that is still being written can end in half a character.
        return done.stdout.decode(errors="replace")

    def answers(self):
        try:
            subprocess.run(
                ["ssh", "-o", "ConnectTimeout=3", self.ssh, "true"],
                check=True, capture_output=True, timeout=15,
            )
            return True
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            return False

    def wait_until_up(self, seconds=300):
        until = time.time() + seconds
        while time.time() < until:
            # The desktop, not only the network: keys go nowhere before it.
            if self.answers() and self.run("pgrep -x Dock >/dev/null && pgrep -x Finder >/dev/null && echo up", check=False):
                time.sleep(15)
                return
            time.sleep(3)
        raise RuntimeError("the Mac didn't come up")

    def reset(self, snapshot):
        """Back to the snapshot of this name, and started."""
        listed = json.loads(self.parallels("snapshot-list", self.vm, "-j"))
        found = [key for key, value in listed.items() if value["name"] == snapshot]
        if not found:
            raise RuntimeError(f"there is no snapshot {snapshot}")
        subprocess.run(["prlctl", "stop", self.vm, "--kill"], capture_output=True, timeout=120)
        self.parallels("snapshot-switch", self.vm, "-i", found[0])
        self.parallels("start", self.vm)
        self.wait_until_up()


def act(mac, step):
    kind, _, value = step.partition(":")
    if kind == "k":
        name, _, times = value.partition("*")
        mac.key(name, int(times or 1))
    elif kind == "t":
        mac.type(value)
    elif kind == "f":
        # A password never sits on a command line this way.
        with open(value) as file:
            mac.type(file.read().strip())
    elif kind == "c":
        mac.chord(value)
    elif kind == "allow":
        mac.allow()
    elif kind == "s":
        time.sleep(float(value))
    elif kind == "shot":
        mac.shot(value)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    if len(sys.argv) < 4 or sys.argv[1] != "--vm":
        sys.exit(__doc__)
    machine = Mac(sys.argv[2])
    for step in sys.argv[3:]:
        act(machine, step)
