#!/usr/bin/env python3
"""Drives the installed companion application on the Android emulator through its own screens, for
`scripts/e2e-pairing-device.sh android`.

Six commands:

  aim <grpc port>
      Moves the emulator's virtual camera to its first view of the wall's picture. The emulator's
      controller is a gRPC service, and its one call this needs is `setPhysicalModel`, whose message
      is small enough to write by hand, so the call is made with `curl` and no library.

  drive <adb> <serial> <harness directory> <screenshot directory> <grpc port>
      Runs the cases against the host the harness directory belongs to. The application is read
      through `uiautomator`, which names the page's own buttons and texts, and driven by taps at
      the centre of what it names. Every prompt of the system is answered by the button a person
      would press. A line `PAIRING <what held>` is printed for each thing the run showed.

  issuer <adb> <serial> <issuer directory> <screenshot directory> <grpc port>
      Pairs the phone with a host whose issuing side is the real `kr pair` command, for
      `scripts/e2e-pairing-issuer-device.sh android`: scans the invitation the command drew, writes the
      value the phone shows to `phone-value.txt` in the issuer directory, and waits for the command's
      approval before it waits for the paired screen.

  sessions <adb> <serial> <harness directory> <screenshot directory> <grpc port>
      Runs the sessions leg against a host that holds two sessions and a second host that holds one
      (`KR_PAIRING_LEG=sessions`): the phone is paired with both as an owner device, lists the first
      host's sessions, opens the second of them and sends it a message and a typed line, chooses the
      second host and does the same there, and chooses the first again. Each step is read against
      what the host it concerns recorded. Lines are printed as `drive` prints them.

  files <adb> <serial> <harness directory> <screenshot directory> <grpc port>
      Runs the files leg against a host that holds two sessions (`KR_PAIRING_LEG=files`): the phone is
      paired with the first host as an owner device, opens that host's second session and picks one
      picture from the system's photo picker and one file from the system's file picker. The emulator
      is started read-only for this leg, and the leg first clears the library of every row a picker
      lists and puts its own picture and file on it, from the folder `pick` of the harness directory
      (made by `scripts/lib/pairing-files.py`). What the host's own record holds of the two files is
      compared with them by the script. Lines are printed as `drive` prints them.
  reconnect <adb> <serial> <harness directory> <screenshot directory> <grpc port>
      Runs the reconnection leg against the sessions leg's host (`KR_PAIRING_LEG=reconnect`): the phone is
      paired with the first host, a draft is written in its first session and is kept when the application
      goes to the background and comes back and when its backgrounded process is ended and it starts afresh;
      then the phone changes from its Wi-Fi network to the cellular path (the Wi-Fi radio is switched off) and
      the host is sent a message through it, and the phone changes back; then the phone's networks are taken away
      (airplane mode), the phone says the host is out of contact, and with them given back, as a new default
      network, the draft is bound again and sent once. The Wi-Fi radio and the networks are put back whatever
      the result. Lines are printed as `drive` prints them.

  release <adb> <serial> <harness directory> <screenshot directory> <port> <attempts file>
      Drives the minified release build through the first launch's pairing page, for
      `scripts/e2e-android-release.sh`: one attempt at the deployed service. The attempts that need a code
      naming another service (the local server whose certificate the system does not trust, a public
      origin) are not run: each prints `PAIRING-NOT-RUN` and its reason.

It uses the Python standard library alone.
"""

import ipaddress
import json
import os
import re
import struct
import subprocess
import sys
import time
import xml.etree.ElementTree as ElementTree
from pathlib import Path

APP = "to.kala.reach"

# The three places of the tab bar, as the bar names them. A place's own title is the same word.
NEEDS_YOU = "Needs you"
SESSIONS = "Sessions"
COMPUTERS = "Computers"

# What the phone says of a direct invitation that the host refuses (a changed secret, or a code that
# is spent): the start of the sentence on the page that says the pairing did not finish.
INVITATION_REFUSED = "The code did not work"

# The heading of the pairing flow that the Computers place opens, which the flow's start screen draws.
FLOW_TITLE = "Pair another computer"

# The first page of a phone that holds no paired computer, and the question that follows the pairing.
FIRST_LAUNCH_TITLE = "Pair your computer"
NOTIFY_QUESTION = "Tell me when an agent needs me"

# The service a fresh installation sends codes through, as the pairing screen names it.
DEPLOYED_HOST = "reach.kala.to"


def spoken_address(host: str) -> str:
    """An address in the form the page exposes it in: as words.

    The page draws a service's address as it is written and hides that from the accessibility tree,
    which holds the address as words in its place (`ServiceAddress` in the companion's page). So
    `uiautomator` names "127 dot 0 dot 0 dot 1" where the screen shows 127.0.0.1, and a wait for the
    written form never ends. This is the page's own rule, `spokenAddress`: each dot is the word
    "dot", each colon of an IPv6 literal is "colon", and a port is "port" and its number. A literal
    comes bracketed with its port after the bracket, or bare; a name or an IPv4 address has one
    colon at the most, before its port, and an IPv6 literal has two or more.
    `pairing-android-check.py` holds this to the page's own cases.
    """
    bracketed = re.fullmatch(r"\[([^\]]+)\](?::(\d+))?", host)
    if bracketed is not None:
        return _with_port(_say_colons(bracketed[1]), bracketed[2])
    if len(host.split(":")) > 2:
        return _say_colons(host)
    named = re.fullmatch(r"(.*?)(?::(\d+))?", host)
    return _with_port(named[1].replace(".", " dot "), named[2])


def _say_colons(groups: str) -> str:
    return re.sub(r"\s+", " ", " colon ".join(groups.split(":"))).strip()


def _with_port(words: str, port: str | None) -> str:
    return words if port is None else f"{words} port {port}"


# ---- The emulator's camera ---------------------------------------------------------------------


# Where the camera stands (metres) and which way it looks (degrees) at each view of the wall's
# picture, square on to it and with the picture whole. A person who cannot get a code to read moves
# the phone, and so does this run: the emulator's camera is a frame of 1280 by 960 pixels, a host's
# direct invitation is a code 109 modules wide, and whether one view reads it depends on the code,
# which is new every run. The views keep the window frame, which stands before the picture's corner
# from other places, off the code.
VIEWS = [
    ([-1.807, 0.32, 3.584], [0.0, 210.0, 0.0]),
    ([-1.807, 0.32, 3.2], [0.0, 210.0, 0.0]),
    ([-1.807, 0.32, 2.8], [0.0, 210.0, 0.0]),
    ([-1.807, 0.8, 2.4], [0.0, 210.0, 0.0]),
    ([-1.807, 0.6, 2.0], [0.0, 210.0, 0.0]),
]

# A view of the room with no picture in it.
AWAY = ([-1.807, 0.32, 3.584], [0.0, 30.0, 0.0])

# How long the scanner is given at a view before the phone is moved to the next one. The scanner
# looks at a frame about eight times a second, so this is many frames.
VIEW_SECONDS = 6

# How long a scan is given in all: every view its seconds, and a minute besides for the wrong codes
# put away on the way. A wrong code restarts the scanner at the same view. No view is moved to, and no
# wrong code put away, once that time has passed, and each step of putting one away is given only the
# time that is left (at least STEP_SECONDS, so a step that takes a second is not cut short), so a scan
# can end a few seconds after its time and never gives a view any more.
SCAN_SECONDS = len(VIEWS) * VIEW_SECONDS + 60
STEP_SECONDS = 5


def look(port: str, view) -> None:
    """Puts the virtual camera at `view`."""
    position, rotation = view
    pose(port, "position", position)
    pose(port, "rotation", rotation)


def aim(port: str) -> None:
    """Puts the virtual camera at its first view."""
    look(port, VIEWS[0])


def pose(port: str, kind: str, values: list[float]) -> None:
    """Sets the virtual camera's position (metres) or rotation (degrees)."""
    packed = struct.pack("<" + "f" * len(values), *values)
    parameter = b"\x0a" + bytes([len(packed)]) + packed  # ParameterValue.data, packed
    message = b""
    if kind == "rotation":
        message += b"\x08\x01"  # PhysicalModelValue.target = ROTATION; POSITION is the default, 0
    message += b"\x1a" + bytes([len(parameter)]) + parameter  # PhysicalModelValue.value
    frame = b"\x00" + struct.pack(">I", len(message)) + message
    answer = subprocess.run(
        [
            "curl", "-sS", "--http2-prior-knowledge", "-D", "-", "-o", "/dev/null",
            "-H", "content-type: application/grpc", "-H", "te: trailers", "--data-binary", "@-",
            f"http://127.0.0.1:{port}/android.emulation.control.EmulatorController/setPhysicalModel",
        ],
        input=frame, capture_output=True, check=False, timeout=30,
    )
    headers = answer.stdout.decode("latin-1")
    if answer.returncode != 0 or "grpc-status: 0" not in headers.lower():
        raise SystemExit(f"the camera could not be moved: {headers.strip()} {answer.stderr.decode().strip()}")


# ---- The application's screen ------------------------------------------------------------------


class Phone:
    def __init__(self, adb: str, serial: str, shots: Path):
        self.adb, self.serial, self.shots = adb, serial, shots

    def run(self, *arguments: str, timeout: int = 60) -> subprocess.CompletedProcess:
        return subprocess.run(
            [self.adb, "-s", self.serial, *arguments], capture_output=True, timeout=timeout, check=False
        )

    def screen(self) -> list[dict]:
        """What `uiautomator` names on the screen: each node's label, bounds and class."""
        answer = self.run("exec-out", "uiautomator", "dump", "/dev/tty")
        text = answer.stdout.decode("utf-8", "replace")
        end = text.find("</hierarchy>")
        if end < 0:
            return []
        nodes = []
        for node in ElementTree.fromstring(text[: end + len("</hierarchy>")]).iter("node"):
            label = node.get("text") or node.get("content-desc") or ""
            bounds = [int(each) for each in re.findall(r"\d+", node.get("bounds", ""))]
            if len(bounds) == 4:
                nodes.append(
                    {
                        "label": label,
                        "id": node.get("resource-id", ""),
                        "class": node.get("class", ""),
                        "box": bounds,
                        "enabled": node.get("enabled") == "true",
                        "focused": node.get("focused") == "true",
                    }
                )
        return nodes

    def find(self, wanted) -> dict | None:
        """The first node on the screen whose label `wanted` accepts."""
        for node in self.screen():
            if node["label"] and wanted(node["label"]):
                return node
        return None

    def wait(self, wanted, what: str, timeout: float = 60, nudging: bool = False, settle_on: str = NEEDS_YOU) -> dict:
        """Waits until a node on the screen is labelled as `wanted` says, never by a fixed delay.

        A wait that is for content the page draws after the screen was first read passes `nudging`,
        and `settle_on` when that content is on a place other than Needs you: see `draw_again`."""
        found: list[dict] = []

        def seen(nodes: list[dict]) -> bool:
            node = next((each for each in nodes if each["label"] and wanted(each["label"])), None)
            if node is not None:
                found.append(node)
            return node is not None

        self.wait_screen(seen, what, timeout, nudging, settle_on)
        return found[-1]

    def wait_gone(self, unwanted, what: str, timeout: float = 60) -> None:
        """Waits until no node on the screen is labelled as `unwanted` says, never by a fixed delay."""
        self.wait_screen(
            lambda nodes: not any(each["label"] and unwanted(each["label"]) for each in nodes), f"{what} to go", timeout
        )

    def wait_screen(self, holds, what: str, timeout: float = 60, nudging: bool = False, settle_on: str = NEEDS_YOU) -> None:
        """Waits until `holds` says the screen's nodes are as wanted, never by a fixed delay.

        The web view hands its accessibility tree over a piece at a time: content the page draws
        after the tree was first read can be missing from it while it is on the screen, and a screen
        that shows nothing of what a condition needs is never taken for one where that is gone, so a
        wait for an absence names what must be there beside it. A wait for such content (`nudging`)
        has the screen of the tab `settle_on` drawn afresh now and then, and says when it needed to."""
        end = time.monotonic() + timeout
        started = time.monotonic()
        nudges = 0
        while time.monotonic() < end:
            if holds(self.screen()):
                if nudges:
                    print(f"PAIRING-NOTE {what} appeared after {nudges} round trips to another tab", flush=True)
                return
            if nudging and (time.monotonic() - started) > 8 * (nudges + 1):
                self.draw_again(settle_on)
                nudges += 1
            time.sleep(0.4)
        self.give_up(f"timed out waiting for {what}")

    def bar_tab(self, name: str) -> dict | None:
        """The tab bar's button for the place `name`: of the nodes the name starts, the lowest on the
        screen, which is the bar and not a heading or a row above it. A tab that counts what waits
        for the person reads `Needs you, 1 waiting for you`, so the name only starts its label."""
        named = [each for each in self.screen() if each["label"].startswith(name) and len(each["label"]) < 60]
        return max(named, key=lambda each: each["box"][1], default=None)

    def draw_again(self, settle_on: str = NEEDS_YOU) -> None:
        """Goes to the other of the Needs you and Sessions places and back to `settle_on`, which draws
        that place's screen afresh and has the web view send all of it, and leaves the wait on the
        place it is for."""
        away = self.bar_tab(SESSIONS if settle_on == NEEDS_YOU else NEEDS_YOU)
        back = self.bar_tab(settle_on)
        if away is not None and back is not None:
            # Each tap is its own call to the device, which is longer than the screen takes to
            # change tab.
            self.tap(away)
            self.tap(back)

    def give_up(self, message: str) -> None:
        """Ends the run, saying what the screen showed, for whoever reads the failure."""
        nodes = self.screen()
        labels = " | ".join(each["label"] for each in nodes if each["label"])
        self.shot("timeout")
        # Every node `uiautomator` reported, with its class, box and focus, for whoever reads the failure.
        (self.shots / "android-timeout-nodes.txt").write_text(
            "\n".join(f"{each['class']} {each['box']} {each['label']!r}{' focused' if each['focused'] else ''}" for each in nodes)
            + "\n",
            encoding="utf-8",
        )
        raise SystemExit(f"{message}; the screen shows: {labels}")

    def tap(self, node: dict) -> None:
        left, top, right, bottom = node["box"]
        self.run("shell", "input", "tap", str((left + right) // 2), str((top + bottom) // 2))

    def press(self, label: str, timeout: float = 30) -> None:
        """Presses the button named `label`, however the system writes its capitals."""
        self.tap(self.wait(lambda each: each.lower() == label.lower(), f"the {label} button", timeout))

    def shot(self, name: str) -> None:
        picture = self.run("exec-out", "screencap", "-p", timeout=60).stdout
        (self.shots / f"android-{name}.png").write_bytes(picture)

    def colours_in_the_middle(self) -> int:
        """How many different colours the middle of the screen shows in a screenshot of it.

        The system blanks a window that is marked secure, so the middle of a screenshot of the
        scanner is one colour, and the middle of any other screen of this application is many. The
        frame is the raw one `screencap` writes (a header, then four bytes to a pixel), so a
        screenshot that could not be taken is a failure of the run and never a blank screen.
        """
        answer = self.run("exec-out", "screencap", timeout=60)
        raw = answer.stdout
        if answer.returncode != 0 or len(raw) < 12:
            self.give_up("the screen could not be captured")
        width, height = struct.unpack("<II", raw[:8])
        size = width * height * 4
        if width == 0 or height == 0 or len(raw) < size:
            self.give_up("the screenshot is not a frame of the size its header names")
        pixels = raw[len(raw) - size :]
        colours = set()
        for row in range(height // 4, height * 3 // 4, 8):
            for column in range(0, width, 4):
                at = (row * width + column) * 4
                colours.add(pixels[at : at + 3])
        return len(colours)


def touch(directory: Path, name: str) -> None:
    (directory / name).write_text("1\n")


def read(directory: Path, name: str) -> str:
    try:
        return (directory / name).read_text().strip()
    except FileNotFoundError:
        return ""


def wait_for_file(directory: Path, name: str, timeout: float = 180) -> None:
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if (directory / name).exists():
            return
        time.sleep(0.25)
    raise SystemExit(f"timed out waiting for the host to write {name}")


def say(text: str) -> None:
    print(f"PAIRING {text}", flush=True)


def scan(
    phone: Phone,
    directory: Path,
    picture: str,
    port: str,
    wanted,
    what: str,
    stale=lambda each: False,
    opener: str = "Scan code",
    entry: str = FLOW_TITLE,
) -> None:
    """Has the camera see `picture`, presses `opener`, and waits for what a scan of it opens. `entry`
    is the heading of the screen a wrong code is put away to: the flow's start screen, or the first
    launch's page.

    The first scan asks to use the camera, and the answer a person gives is given. When a view of the
    picture is not read in its time, the phone is moved to the next one. The emulator's wall takes a
    moment to show a new picture, so the scanner may read the one before it: a person who sees the
    wrong code put it away and scans again, and so does this, for what `stale` says is the wrong one.
    """
    wait_for_file(directory, f"{picture}.png.added")
    phone.press(opener)
    began = time.monotonic()
    limit = began + SCAN_SECONDS

    def left() -> float:
        """The time the scan has left, and nothing once its time has passed."""
        return max(limit - time.monotonic(), 0.0)

    def step_time(most: float) -> float:
        """What a step of putting a wrong code away is given: its own limit, or what is left."""
        return min(most, max(left(), STEP_SECONDS))

    given = 0
    for view in VIEWS:
        # A view is moved to only while the scan has time; once it has none, no view is given any.
        if left() <= 0:
            break
        look(port, view)
        given += 1
        end = min(time.monotonic() + VIEW_SECONDS, limit)
        while time.monotonic() < end:
            nodes = phone.screen()
            asking = [node for node in nodes if node["label"] in ("While using the app", "Only this time", "Allow")]
            if asking:
                phone.tap(asking[0])
                continue
            labels = [node["label"] for node in nodes if node["label"]]
            if any(wanted(each) for each in labels):
                return
            if any(stale(each) for each in labels):
                # The wrong code is put away and the scanner opened again only while there is time for it,
                # and each step is given the time that is left, so a retry that starts before the limit
                # does not run on past it for the steps' own limits.
                if left() <= 0:
                    break
                phone.press("Cancel", step_time(30))
                if left() <= 0:
                    break
                phone.wait(
                    lambda each: each == entry,
                    "the pairing screen after the wrong code was put away",
                    step_time(60),
                )
                if left() <= 0:
                    break
                phone.press("Scan code", step_time(30))
                end = min(time.monotonic() + VIEW_SECONDS, limit)
                continue
            time.sleep(0.3)
    phone.give_up(
        f"timed out waiting for {what}: the scanner did not read the picture at any of the {given} of "
        f"{len(VIEWS)} views the scan had time for, in {time.monotonic() - began:.0f} s (a scan's time is "
        f"{SCAN_SECONDS} s; no view or wrong-code retry starts after it)"
    )


# What the card for the host's own invitation says: it grants the phone an owner's rights, which the
# fixture's invitation, the picture the emulator's wall starts with, does not.
def owner_card(each: str) -> bool:
    return each.startswith("Code from a computer on your network") and "manage the host as an owner" in each


def another_card(each: str) -> bool:
    return each.startswith("Code from a computer on your network") and "manage the host as an owner" not in each


def any_card(each: str) -> bool:
    return each.startswith("Code from a computer on your network")


def overlap(one: list[int], other: list[int]) -> bool:
    """Whether two boxes (left, top, right, bottom) share any area."""
    return one[0] < other[2] and other[0] < one[2] and one[1] < other[3] and other[1] < one[3]


def scanner_fits_the_largest_text(phone: Phone, port: str) -> None:
    """At the largest text size the scanner's hint and controls lie inside the screen, and the hint
    does not run under Cancel.

    The scanner's window is secure, so a screenshot shows none of it, but `uiautomator` still names
    what the window holds and where. The application is started again with the larger text, and with
    the normal size again afterwards, because a change of size while the application is open
    recreates it.
    """
    hint_words = "Point the camera at the code on your host"

    def start() -> None:
        phone.run("shell", "am", "force-stop", APP)
        phone.run("shell", "am", "start", "-n", f"{APP}/.MainActivity")
        wait_for_first_launch(phone)

    phone.run("shell", "settings", "put", "system", "font_scale", "2.0")
    try:
        start()
        look(port, AWAY)
        phone.press("Scan code")
        end = time.monotonic() + 60
        while time.monotonic() < end:
            nodes = phone.screen()
            asking = [node for node in nodes if node["label"] in ("While using the app", "Only this time", "Allow")]
            if asking:
                phone.tap(asking[0])
                continue
            if any(node["label"] == hint_words for node in nodes):
                break
            time.sleep(0.3)
        else:
            phone.give_up("the scanner did not open at the largest text size")
        # The display's own size, not the widest node's: a node that runs past the screen is
        # measured against the screen. `uiautomator` clips what it reports to the window, so a
        # control wider than the screen shows as one that ends at its edge and this half cannot
        # see it; the overlap below, and the page's own checks of the same layout, are what can.
        size = re.findall(r"(\d+)x(\d+)", phone.run("shell", "wm", "size").stdout.decode("utf-8", "replace"))
        if not size:
            phone.give_up("the display's size could not be read")
        width, height = (int(each) for each in size[-1])
        found = {node["label"]: node["box"] for node in nodes if node["label"] in (hint_words, "Cancel")}
        for name, box in found.items():
            if box[0] < 0 or box[1] < 0 or box[2] > width or box[3] > height:
                phone.give_up(f"{name} runs past the screen at the largest text size")
        if overlap(found["Cancel"], found[hint_words]):
            phone.give_up("the hint runs under Cancel at the largest text size")
        phone.press("Cancel")
        phone.wait(lambda each: each == FIRST_LAUNCH_TITLE, "the first launch's page after the scanner closed")
    finally:
        phone.run("shell", "settings", "put", "system", "font_scale", "1.0")
    say("the scanner fits the largest text size")


# The PIN the emulator's screen lock is given while the confirmations are answered. The emulator is
# one of this run's own, and the lock is taken off again as soon as the case ends.
SCREEN_LOCK_PIN = "1234"


def enter_screen_lock(phone: Phone) -> None:
    """Answers the system's prompt for the screen lock as its owner would: types the PIN.

    The prompt is the system's own, drawn over the application, and its title names the application's
    request. The PIN is typed into the keypad it shows, and the key that ends it is pressed; when the
    keypad takes no typed text, the digits it shows are touched one by one.
    """
    phone.wait(lambda each: each == "Confirm on this phone", "the system's prompt for the screen lock", 30)
    phone.run("shell", "input", "text", SCREEN_LOCK_PIN)
    phone.run("shell", "input", "keyevent", "KEYCODE_ENTER")
    end = time.monotonic() + 5
    while time.monotonic() < end:
        if phone.find(lambda each: each == "Confirm on this phone") is None:
            return
        time.sleep(0.3)
    for digit in SCREEN_LOCK_PIN:
        key = phone.find(lambda each, digit=digit: each == digit)
        if key is not None:
            phone.tap(key)
    phone.run("shell", "input", "keyevent", "KEYCODE_ENTER")


def owner_confirmations(phone: Phone, directory: Path) -> None:
    """The paired phone is an owner device: the host's own request and a second device the host would
    add are confirmed with the phone's screen lock, and a prompt that is cancelled confirms nothing.

    The emulator has no screen lock at first, so the phone offers no ceremony; it is given a PIN
    before the first request is answered, and the ceremony is then its screen lock, and the prompt is
    the system's. The request is listed in the Needs you place; the first prompt is cancelled (the
    request is still listed and the invitation behind it is refused); the same request is then
    confirmed, and the host spends that confirmation on the invitation. A second device the host is
    asked to add shows a value, which the request on the phone shows too. While that request is
    listed the PIN is taken away: the button that confirms goes, the request and its value stay
    listed, and the button returns when the PIN is set again.
    """
    confirm = "Confirm with your screen lock"
    try:
        start_on(phone, NEEDS_YOU)
        touch(directory, "go-confirm")
        wait_for_file(directory, "challenge.txt")
        # The request is in the Needs you place, whose tab counts it. The lock is set while it is listed,
        # and the button appears named for it without the request coming or going.
        phone.wait(lambda each: "1 waiting for you" in each, "the host's request counted on the Needs you tab", 120)
        phone.run("shell", "locksettings", "set-pin", SCREEN_LOCK_PIN)
        phone.tap(phone.wait(lambda each: each == confirm, "the button that confirms the host's request", 45, nudging=True))
        phone.wait(lambda each: each == "Confirm on this phone", "the system's prompt", 30)
        phone.shot("confirm-prompt")
        phone.run("shell", "input", "keyevent", "KEYCODE_BACK")
        phone.wait(lambda each: each == "Not confirmed. Nothing changed.", "the words for a prompt that was cancelled", 30)
        say("the host's request is cancelled at the prompt")
        touch(directory, "confirm-cancelled")
        wait_for_file(directory, "challenge-open.txt")
        if not read(directory, "challenge-open.txt").startswith("unanswered=1"):
            raise SystemExit(f"the cancelled request was answered: {read(directory, 'challenge-open.txt')}")
        touch(directory, "confirm-go")
        phone.tap(phone.wait(lambda each: each == confirm, "the button that confirms the host's request", 30, nudging=True))
        enter_screen_lock(phone)
        phone.wait(lambda each: each.startswith("Confirmed."), "the words for a confirmed request", 60)
        wait_for_file(directory, "confirm-result.txt", 60)
        phone.shot("confirmed")
        say("the host's request is confirmed with the screen lock")

        touch(directory, "go-device")
        wait_for_file(directory, "device-value.txt", 90)
        value = read(directory, "device-value.txt").replace(" ", "")
        spelled = ", ".join(" ".join(group) for group in (value[:4], value[4:]))
        phone.wait(lambda each: spelled in each, f"the value {value} the second device shows", 60, nudging=True)
        phone.wait(lambda each: each == confirm, "the button that confirms the second device", 30, nudging=True)
        # The page is shown the request with a ceremony; the lock goes while it is listed, and the
        # page is told: the button goes, and the request and its value stay. The screen must show the
        # request's value without the button: a screen that shows neither is a tree not yet drawn.
        phone.run("shell", "locksettings", "clear", "--old", SCREEN_LOCK_PIN)

        def listed_without_the_button(nodes: list[dict]) -> bool:
            labels = [each["label"] for each in nodes if each["label"]]
            return any(spelled in each for each in labels) and not any(each.startswith("Confirm with") for each in labels)

        phone.wait_screen(
            listed_without_the_button,
            "the request listed with no button, once the phone has no screen lock",
            120,
            nudging=True,
        )
        phone.shot("confirm-no-lock")
        say("a phone with no screen lock offers no way to confirm, and still lists the request")
        phone.run("shell", "locksettings", "set-pin", SCREEN_LOCK_PIN)
        phone.tap(phone.wait(lambda each: each == confirm, "the button, once the screen lock is back", 120, nudging=True))
        enter_screen_lock(phone)
        phone.wait(lambda each: each.startswith("Confirmed."), "the words for a confirmed request", 60)
        wait_for_file(directory, "device-result.txt", 90)
        say("a new device is confirmed against its value")
    finally:
        phone.run("shell", "locksettings", "clear", "--old", SCREEN_LOCK_PIN)


# The text the person writes as a draft in the session, which the host's agent is later sent.
DRAFT = "Check the release notes before tagging"


def start_on(phone: Phone, tab: str) -> None:
    """Starts the application afresh, on a phone that holds a paired computer, and opens the place
    named `tab` in the tab bar."""
    phone.run("shell", "am", "force-stop", APP)
    phone.run("shell", "am", "start", "-n", f"{APP}/.MainActivity")
    phone.wait(lambda each: each.startswith(tab), f"the shell's {tab} tab", 90)
    open_tab(phone, tab)


def place_is_open(nodes: list[dict], tab: str) -> bool:
    """Whether the place named `tab` is open: its title, a node of exactly that name, is drawn above
    the bar's button for it. The button is the lowest node that the name starts."""
    starting = [each for each in nodes if each["label"].startswith(tab) and len(each["label"]) < 60]
    if not starting:
        return False
    bar = max(starting, key=lambda each: each["box"][1])
    return any(each["label"] == tab and each["box"][1] < bar["box"][1] for each in starting)


def open_tab(phone: Phone, tab: str) -> None:
    """Opens the place named `tab` by its button in the tab bar, the lowest node that the name
    starts. A tap that lands while the shell settles is made again."""
    for _ in range(3):
        phone.wait(lambda each: each.startswith(tab) and len(each) < 60, f"the {tab} tab")
        button = phone.bar_tab(tab)
        if button is not None:
            phone.tap(button)
        end = time.monotonic() + 10
        while time.monotonic() < end:
            if place_is_open(phone.screen(), tab):
                return
            time.sleep(0.4)
    phone.give_up(f"the {tab} tab never opened")


def shell_is_up(nodes: list[dict]) -> bool:
    """Whether the application's own screen is drawn: the tab bar's buttons for Computers and for
    Sessions, which the first launch never draws."""
    labels = [each["label"] for each in nodes]
    return COMPUTERS in labels and any(each.startswith(SESSIONS) for each in labels)


def wait_for_first_launch(phone: Phone, timeout: float = 90) -> None:
    """Waits for the first page of a phone that holds no paired computer. That page is the whole
    screen: no tab bar and no settings control are drawn before a computer is paired."""
    phone.wait(lambda each: each == FIRST_LAUNCH_TITLE, "the first launch's pairing page", timeout)


def finish_first_launch(phone: Phone, timeout: float = 90) -> None:
    """Walks the first launch from the computer's confirmation to the application.

    The page that names the paired computer ends with `Set up notifications`; the question about
    notifications that follows is answered with `Not now`, which raises no prompt of the system. A
    phone with no notifications, or whose computer already has them on, goes on without the question.
    A press that begins before the question has stood still for half a second counts for nothing (the
    page's own rule), so the button in view is pressed again each second until the application is
    drawn, within `timeout`."""
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        nodes = phone.screen()
        if shell_is_up(nodes):
            return
        step = next((each for each in nodes if each["label"] in ("Set up notifications", "Not now")), None)
        if step is not None:
            phone.tap(step)
        time.sleep(1.0)
    phone.give_up("the first launch did not lead to the application")


def open_pairing_flow(phone: Phone) -> None:
    """From a phone that holds a paired computer: the Computers place, its `Pair another computer`
    button, and the flow that opens. The button and the flow's heading carry the same words, so the
    flow is open once `Back to computers`, which only the flow draws, is drawn."""
    open_tab(phone, COMPUTERS)
    for _ in range(3):
        phone.press("Pair another computer", 60)
        end = time.monotonic() + 10
        while time.monotonic() < end:
            if phone.find(lambda each: each == "Back to computers") is not None:
                return
            time.sleep(0.4)
    phone.give_up("the pairing flow of the Computers place never opened")


def open_settings(phone: Phone) -> None:
    """Opens the settings sheet from the control in the top bar, which every screen of the
    application draws once a computer is paired, and waits for the sheet's own close control."""
    wait_after_touch(phone, lambda each: each == "Settings", "the Settings control", at=(0.5, 0.07))
    phone.press("Settings")
    wait_after_touch(phone, lambda each: each == "Close settings", "the control that closes the settings")


def close_settings(phone: Phone) -> None:
    """Closes the settings sheet and waits for the application under it: the tab bar is drawn again
    and the close control is gone."""
    phone.press("Close settings")
    phone.wait_screen(
        lambda nodes: shell_is_up(nodes) and not any(each["label"] == "Close settings" for each in nodes),
        "the settings sheet to close",
        30,
    )


def open_advanced_page(phone: Phone, page: str) -> None:
    """From the open settings sheet: the Advanced row, then the page named `page` (`Sync service`,
    `Pairing service`, `Settings sync`, `Saved commands` or `Licences`). A page's own back control is
    labelled `Settings`, which the sheet's own title also is on its first page, so the page is open
    once its back control is drawn and the Advanced row of the first page is gone."""
    phone.press("Advanced")
    phone.press(page)
    phone.wait_screen(
        lambda nodes: any(each["label"] == "Settings" for each in nodes)
        and not any(each["label"] == "Advanced" for each in nodes),
        f"the {page} page",
        30,
    )


def composer_of(phone: Phone) -> dict | None:
    """The field a message is written in."""
    return next((node for node in phone.screen() if node["class"] == "android.widget.EditText"), None)


def composer_text(phone: Phone) -> str:
    field = composer_of(phone)
    return "" if field is None or field["label"] == "Message this session" else field["label"]


def hide_keyboard(phone: Phone) -> None:
    """Puts the software keyboard away, when it is up: a Back with no keyboard would leave the
    session."""
    for _ in range(3):
        shown = phone.run("shell", "dumpsys", "input_method").stdout.decode("utf-8", "replace")
        if "mInputShown=true" not in shown:
            return
        phone.run("shell", "input", "keyevent", "KEYCODE_BACK")
        time.sleep(0.8)


def open_the_session(phone: Phone) -> None:
    """Opens the host's first session from the Sessions tab, as a person does."""
    open_tab(phone, SESSIONS)
    phone.tap(phone.wait(lambda each: "Session 1" in each and not each.startswith((SESSIONS, NEEDS_YOU)), "the host's session in the list", 90))
    phone.wait(lambda each: each == "Message this session" or each == DRAFT, "the composer", 60)


def switch_view(phone: Phone, name: str) -> None:
    """Chooses the Conversation or the Terminal view and waits until the pane shows it: the
    conversation of a session with no entries says so, and the terminal's pane does not."""
    phone.press(name)
    empty = "Nothing in this conversation yet."

    def shows(nodes: list[dict]) -> bool:
        said = any(each["label"] == empty for each in nodes)
        return said if name == "Conversation" else not said and any(each["label"] == name for each in nodes)

    phone.wait_screen(shows, f"the {name} view", 30)


def wait_after_touch(phone: Phone, wanted, what: str, timeout: float = 60, at: tuple[float, float] = (0.2, 0.3)) -> None:
    """Waits for text the page drew over the screen the tree was last read for: a sheet opened over
    the inbox, or a row that appeared in it.

    The web view hands its accessibility tree over a piece at a time, and what the page draws after
    the screen was first read can be missing from it while it is on the screen, as content drawn
    after the first read is (`Phone.wait_screen`). A touch on text that does nothing, at `at` (a
    fraction of the width and of the height), has the web view send what it holds; the tab switch
    `nudging` makes would close a sheet and remount the inbox."""
    size = re.findall(r"(\d+)x(\d+)", phone.run("shell", "wm", "size").stdout.decode("utf-8", "replace"))
    if not size:
        phone.give_up("the display's size could not be read")
    width, height = (int(each) for each in size[-1])
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if phone.find(wanted) is not None:
            return
        phone.run("shell", "input", "tap", str(int(width * at[0])), str(int(height * at[1])))
        time.sleep(1.5)
    phone.give_up(f"timed out waiting for {what}")


def ask_host(directory: Path, phase: str, timeout: float) -> None:
    """Asks the host to be switched off or on and waits until it says it has been. The host takes the
    request away when it is done, so a later request is a new one."""
    (directory / f"done-{phase}").unlink(missing_ok=True)
    touch(directory, f"go-{phase}")
    wait_for_file(directory, f"done-{phase}", timeout)


def wait_in_all_view(phone: Phone, wanted, what: str, timeout: float = 60) -> None:
    """Waits for a row of the All view of the Needs you place. The view is the chip's, and the nudge
    that the other waits make (a round trip to another place) would set it back to Needs you, so the
    chip is pressed each second while the row is not there: that touch also has the web view send
    what it holds."""
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        nodes = phone.screen()
        if any(each["label"] and wanted(each["label"]) for each in nodes):
            return
        chip = next((each for each in nodes if each["label"] == "All"), None)
        if chip is not None:
            phone.tap(chip)
        time.sleep(1.0)
    phone.give_up(f"timed out waiting for {what}")


def paired_host_used(phone: Phone, directory: Path) -> None:
    """The paired host as a person uses it: the inbox tells four kinds apart and a question names
    who asked (13.01, 11.61); the tabs and the settings over a session are walked (13.09); a draft
    is carried across the views and across the host being out of contact (13.03, 13.13, 13.01); and
    the host asks the phone to confirm a hand-over of a session (18.15)."""
    start_on(phone, NEEDS_YOU)
    touch(directory, "go-seed")
    wait_for_file(directory, "seed-result.txt", 120)
    # A paired device is given the host's own words for each item and none of a session's text. What
    # waits for an answer is a card whose Review control carries the words after `Review. `; the
    # other kinds are rows of the All view.
    for kind, text in (
        ("Waiting for you", "An approval is waiting for you"),
        ("Did not finish", "A command ended with a failure"),
        ("Ready to review", "Finished work is ready to review"),
        ("Waiting for you", "A question is waiting for an answer"),
    ):
        lead = "Review. " if kind == "Waiting for you" else ""
        wait_in_all_view(
            phone,
            lambda each, kind=kind, text=text, lead=lead: each.startswith(f"{lead}{kind}. ") and text in each,
            f'a "{kind}" row holding "{text}"',
            120,
        )
    phone.shot("attention-four-kinds")
    say("the inbox tells an approval, a failure, finished work and a question apart")
    # The question's card is opened by its Review control, which opens the answer sheet.
    phone.tap(phone.wait(lambda each: each.startswith("Review. Waiting for you. ") and "A question is waiting for an answer" in each, "the question's card"))
    wait_after_touch(phone, lambda each: each.startswith("Asked by"), "the asker of the question")
    # The identity is the program the host verified, and the name it gave itself comes after it, said
    # not to be verified. The page draws them as parts of one line, which the screen reader's tree
    # may give as one text or as several, so the texts are read in order as one line.
    line = " ".join(node["label"] for node in phone.screen() if node["label"])
    asked = re.search(
        r"Asked by\s+claude\s+\(\s*process \d+\s*\)\s*\u00b7\s*calls itself\s*\u201c\s*claude \(verified by KalaReach\)\s*\u201d\s*\(not verified\)",
        line,
    )
    if asked is None:
        phone.give_up("the question does not name the verified program as the asker and its own name as unverified")
    if phone.find(lambda each: each == "/usr/local/bin/claude") is None:
        phone.give_up("the verified path is not shown")
    phone.shot("question-identity")
    say("the question names the verified program and shows the name it gave itself as unverified")
    wait_after_touch(phone, lambda each: each == "Close item", "the control that closes the question's sheet")
    phone.press("Close item")

    # The host is switched off: the inbox says so in so many words, keeps what it last read from
    # the host beneath, said to be from then, and shows no failure.
    ask_host(directory, "down", 120)
    # Touched at the bar's title, which does nothing: a round trip to another tab would remount the
    # inbox, which reads again from nothing, and a touch on the list could open a row.
    wait_after_touch(
        phone, lambda each: "is out of contact" in each, "the inbox to say the host is out of contact", 120, at=(0.5, 0.07)
    )
    # The row is one node whose text is its parts one after another.
    if phone.find(lambda each: "No contact for" in each or "No contact." in each) is None:
        phone.give_up("the inbox does not say how long")
    if phone.find(lambda each: "may still be running" in each) is None:
        phone.give_up("the inbox does not say the sessions may still be running")
    if phone.find(lambda each: "What is listed here from it was read" in each) is None:
        phone.give_up("the rows it last read are not said to be from that read")
    if phone.find(lambda each: each.startswith("Review. Waiting for you. An approval is waiting for you")) is None:
        phone.give_up("the rows last read were dropped")
    if phone.find(lambda each: each == "The inbox could not be read") is not None:
        phone.give_up("the inbox says it failed")
    # The question's sheet is closed by now. A touch on the page behind a sheet that is still up
    # closes it, as the title bar does, so the photograph is of the inbox and nothing over it.
    for _ in range(4):
        if phone.find(lambda each: each == "Close item") is None:
            break
        phone.press("Close item")
        time.sleep(1.5)
    else:
        phone.give_up("the question's sheet did not close")
    phone.shot("inbox-host-out-of-contact")
    say("the inbox shows the host as out of contact above what it last read from it")
    ask_host(directory, "up", 180)
    phone.wait_gone(lambda each: "is out of contact" in each, "the host out of contact", 180)

    start_on(phone, COMPUTERS)
    phone.wait(in_use_line, "the computer in use", 60)
    phone.shot("tab-hosts")
    open_the_session(phone)
    phone.shot("tab-sessions-open-session")
    # The bar's control is an icon the tree can lack until the web view is touched on the bar's title.
    # The sheet opens over the session, which stays under it.
    open_settings(phone)
    wait_after_touch(phone, lambda each: each == "Advanced", "the settings over the session")
    phone.shot("settings-over-the-session")
    phone.press("Close settings")
    # What is drawn afresh reaches the tree late, and what is gone can stay in it: a touch on the
    # bar's title has the web view send what it holds, and the control is pressed again if the sheet
    # is still there then.
    for attempt in range(4):
        end = time.monotonic() + 8
        while time.monotonic() < end:
            phone.run("shell", "input", "tap", "540", "168")
            time.sleep(1.5)
            if phone.find(lambda each: each == "Close settings") is None:
                break
        else:
            phone.press("Close settings")
            continue
        break
    else:
        phone.give_up("the settings did not close")
    if composer_of(phone) is None:
        phone.give_up("the session is not where it was once the settings closed")
    phone.shot("settings-closed")
    say("the tabs list the host and its session, and the settings open over a session and close to it")

    # A draft is the same text in both views of the session.
    for _ in range(3):
        # The settings sheet closes with an animation and the tree can still hold it: it is looked
        # at again, and closed again if it is still up, before the field is touched.
        if phone.find(lambda each: each == "Close settings") is not None:
            phone.press("Close settings")
            time.sleep(2)
            continue
        phone.tap(composer_of(phone))
        phone.run("shell", "input", "text", DRAFT.replace(" ", "%s"))
        end = time.monotonic() + 10
        while time.monotonic() < end and phone.find(lambda each: each == DRAFT) is None:
            time.sleep(0.5)
        if phone.find(lambda each: each == DRAFT) is not None:
            break
    phone.wait_screen(lambda nodes: any(each["label"] == DRAFT for each in nodes), "the composer to hold the draft", 30)
    hide_keyboard(phone)
    switch_view(phone, "Terminal")
    phone.wait_screen(lambda nodes: any(each["label"] == DRAFT for each in nodes), "the draft in the terminal view", 30)
    phone.shot("draft-terminal-view")
    switch_view(phone, "Conversation")
    phone.wait_screen(lambda nodes: any(each["label"] == DRAFT for each in nodes), "the draft in the conversation view", 30)
    phone.shot("draft-conversation-view")
    say("the draft is the same text in both views")

    # The host stops answering: the draft stays, and the session says so.
    ask_host(directory, "down", 120)
    lost = "Not in contact with this host. The draft is kept here."
    phone.wait(lambda each: each == lost, "the words for a draft that lost its host", 90)
    if composer_text(phone) != DRAFT:
        phone.give_up("the draft was changed when the host stopped answering")
    send = phone.find(lambda each: each == "Send")
    if send is None or send["enabled"]:
        phone.give_up("a draft that lost its host can be sent")
    phone.shot("draft-host-out-of-contact")

    # The person leaves the session, the host is switched on again at the same address while they
    # are elsewhere, and the draft is bound to its conversation again and is sent there.
    # The system's back leaves the session as the bar's control does; the control is an icon the
    # tree can lack.
    phone.run("shell", "input", "keyevent", "KEYCODE_BACK")
    wait_after_touch(
        phone,
        lambda each: each in (HEADER_OFFLINE, "Reading the sessions…"),
        "the sessions list, which says the phone is offline",
        30,
        at=(0.5, 0.07),
    )
    ask_host(directory, "up", 180)
    open_the_session(phone)
    phone.wait_screen(
        lambda nodes: not any(each["label"] == lost for each in nodes)
        and any(each["label"] == "Send" and each["enabled"] for each in nodes),
        "the draft to be bound again",
        180,
    )
    if composer_text(phone) != DRAFT:
        phone.give_up("the draft was changed while the host was out of contact")
    phone.shot("draft-host-back")
    phone.press("Send")
    touch(directory, "go-sent")
    wait_for_file(directory, "sent-first.txt", 90)
    # The phone itself says the send is applied once the host has answered it, and sends nothing more
    # for it: the host is asked how many times it was sent after that, and not after a time.
    phone.wait_screen(lambda nodes: any(each["label"] == "Applied" for each in nodes), "the phone to say the send is applied", 60)
    touch(directory, "go-counted")
    wait_for_file(directory, "sent-result.txt", 90)
    if read(directory, "sent-result.txt") != f"prompts=1 text={DRAFT}":
        raise SystemExit(f"the agent was not sent the draft once: {read(directory, 'sent-result.txt')}")
    say("the draft was kept across the views and the host being out of contact, and sent once")

    # The host asks the owner to confirm a hand-over of the session to another device.
    confirm = "Confirm with your screen lock"
    try:
        start_on(phone, NEEDS_YOU)
        touch(directory, "go-handover")
        wait_for_file(directory, "handover-asked.txt", 120)
        phone.wait(lambda each: each == "Hand control of a session to another device", "the hand-over", 120, nudging=True)
        phone.wait(lambda each: "who may act as the session's owner for" in each, "the role the receiving device is given", 30)
        phone.wait(lambda each: each == "Allows", "what the hand-over allows", 30)
        phone.wait(lambda each: "share sessions with others" in each, "the kinds of action listed", 30)
        # The phone is given its screen lock while the request is listed, and the button appears
        # named for it; the photograph shows the request with the button a person would press.
        phone.run("shell", "locksettings", "set-pin", SCREEN_LOCK_PIN)
        phone.wait(lambda each: each == confirm, "the button that confirms the hand-over", 60, nudging=True)
        phone.shot("handover-sheet")
        say("the hand-over is shown with the role and each kind of action it allows")
        phone.tap(phone.wait(lambda each: each == confirm, "the button that confirms the hand-over", 60, nudging=True))
        enter_screen_lock(phone)
        phone.wait(lambda each: each.startswith("Confirmed."), "the words for a confirmed request", 60)
        wait_for_file(directory, "handover-result.txt", 120)
        if not read(directory, "handover-result.txt").endswith("receiver_holds=1 giver_holds=0"):
            raise SystemExit(f"the hand-over did not move the session: {read(directory, 'handover-result.txt')}")
        phone.shot("handover-confirmed")
        say("the hand-over is confirmed with the screen lock and the session changes hands")
    finally:
        phone.run("shell", "locksettings", "clear", "--old", SCREEN_LOCK_PIN)


# What a host's row says it refused, after the host's name: one title for each request of a visit
# (the page's `refusalTitle`), and the one for a connection refused before any request.
REFUSED_TITLES = (
    "refused to say who it is",
    "refused to open a session for this device",
    "refused to show its inbox",
    "did not take this device",
)
# The titles a host under a lapsed bound can have. It admits the connection and refuses the requests
# alike, so its row names the request of the visit that met the refusal: who the host is over a new
# connection, and the inbox over one that was open before the bound lapsed.
LAPSED_TITLES = "refused to say who it is|refused to open a session for this device|refused to show its inbox"


def a_host_that_refuses(phone: Phone, directory: Path, port: str) -> None:
    """A second host, paired by the same scan as a guest, which then refuses the phone its requests
    (13.01): the inbox of the host in use says what that host refused (who it is, the opening of the
    connection, or its inbox), in the host's own words and without calling it lost, beside what the
    host in use holds. Nothing before the refusal says it did, and the host chooses to refuse after.
    The host keeps only a count of the phone's connections, no request of the phone's, so which
    request of the phone's it refused is not recorded: the row's title names it, and the picture of
    the host's lapsed words on the phone's screen is the evidence of the refusal. A device under a
    lapsed bound is still admitted, and the host refuses its requests alike: who the host is and the
    opening of the connection (the first two a connection of the application makes) as much as the
    inbox read. The application says which of them the host refused, with the host's words. So a
    control stands beside the screen: another guest of that host, paired as the phone is, is served
    before the choice, and the host's answer to each of those three requests after it is recorded."""
    # The picker case took the camera's permission away for good. A person who scans a second host
    # allows it again, in the system's settings.
    camera = "android.permission.CAMERA"
    phone.run("shell", "pm", "clear-permission-flags", APP, camera, "user-fixed", "user-set")
    phone.run("shell", "pm", "grant", APP, camera)
    start_on(phone, COMPUTERS)
    open_pairing_flow(phone)
    touch(directory, "go-second")
    opener = "Scan code"
    stale = lambda each: owner_card(each) or each == "Use another pairing service?"
    for _ in range(3):
        scan(phone, directory, "second", port, another_card, "the second host's invitation", stale=stale, opener=opener)
        phone.shot("second-scanned-summary")
        phone.press("Pair")
        outcome = phone.wait(
            lambda each: each == "Type this value on your computer" or each.startswith(INVITATION_REFUSED),
            "the value or a refusal",
            90,
        )
        if outcome["label"] == "Type this value on your computer":
            break
        opener = "Scan again"
    # Three scans that each ended in a refusal leave the screen on the refusal: it is named here, with
    # the screen, and not found out by the host's file that never comes.
    phone.wait(lambda each: each == "Type this value on your computer", "the second host's value", 90)
    wait_for_file(directory, "second-value.txt")
    host = read(directory, "second-value.txt").replace(" ", "")
    spelled = ", ".join(" ".join(group) for group in (host[:4], host[4:]))
    phone.wait(lambda each: each == spelled, f"the second host's value {host} on the phone", 15)
    touch(directory, "second-approve")
    phone.wait(lambda each: each.startswith("Paired with"), "the paired screen of the second host", 120)
    wait_for_file(directory, "done-second")
    phone.press("Close")
    phone.wait(lambda each: each == "Pair another computer", "the pairing screen after the second host")
    # The host the phone uses stays the first: a phone that already reaches a host keeps it.
    # The other computer's card is one button whose name ends with the hidden words `Use this computer`; the card
    # in use is no button, and its line ends in `In use`.
    phone.wait(lambda each: "Use this computer" in each, "the second host listed to be used", 60)
    phone.wait(in_use_line, "the first host still in use", 60)
    phone.shot("tab-hosts-two-hosts")
    say("the second host is paired by the same scan and listed beside the first, which stays in use")

    # Nothing of the second host is refused yet. The host chooses to refuse once it is serving a
    # connection of the phone, which the phone's visit of the second host's inbox opened and which
    # may not have read yet: it waits for that itself.
    environment = read(directory, "second-environment.txt")[:8]
    if re.fullmatch(r"[0-9a-f]{8}", environment) is None:
        phone.give_up(f"the second host named no environment: {environment!r}")
    open_tab(phone, NEEDS_YOU)
    phone.wait(lambda each: each.startswith("Review. Waiting for you. ") and "An approval is waiting for you" in each, "the first host's rows", 120, nudging=True)
    if phone.find(lambda each: any(title in each for title in REFUSED_TITLES)) is not None:
        phone.give_up("the inbox says a host refused it before any host did")
    ask_host(directory, "bound", 180)
    # The row is one node whose text is its parts one after another with nothing between them: its
    # kind, the host its head names, the title's name and the title's rest (" refused to say who it
    # is", " refused to open a session for this device" or " refused to show its inbox", whichever
    # request of the visit met the refusal), then the host's words. So the host's name stands twice,
    # the second just before the rest of the title, and a title that names no host or another one does
    # not match.
    named = rf"environment {environment} on [a-z]+\s*environment {environment} on [a-z]+\s+(?:{LAPSED_TITLES})"
    refusal = lambda each: re.search(named, each) is not None
    wait_after_touch(phone, refusal, "the inbox to say the second host refused it", 180, at=(0.5, 0.07))
    # Everything is judged on one reading of the screen, so that what it lacks is lacking from a screen
    # that holds the refusal.
    labels = [(node["label"], node["box"]) for node in phone.screen() if node["label"]]
    refused = next(((label, box) for label, box in labels if refusal(label)), None)
    if refused is None:
        phone.give_up("the screen read for the refusal does not hold it")
    row, refused_box = refused
    holds = lambda text: any(text in label for label, _ in labels)
    print(f"PAIRING-NOTE the refusal's node reads: {row!r}", flush=True)
    # The host's own words, which the row gives after its title: in this row's own text, not in some
    # other row of the screen.
    if "offline-validity policy has lapsed" not in row:
        phone.give_up("the refusal's row does not give the host's own words for the refusal")
    if "It answered, so contact is not lost" not in row:
        phone.give_up("the refusal's row does not say the host answered, so contact is not lost")
    if holds("is out of contact"):
        phone.give_up("the inbox calls a host that refused it out of contact")
    approval = next((box for label, box in labels if label.startswith("Review. Waiting for you. An approval is waiting for you")), None)
    if approval is None:
        phone.give_up("the first host's rows are not listed beside the refusal")
    # What waits for an answer is drawn first, so the refusal is under the approval's card and over
    # the other rows of the All view.
    if refused_box[1] <= approval[1]:
        phone.give_up("the refusal is drawn above what waits for an answer")
    phone.shot("inbox-host-refused")
    say("the inbox shows a host that refused it, in the host's words, beside what the host in use holds")
    result = read(directory, "bound-result.txt")
    # The host's count of the phone's connections when it chose, and the control's answers: its inbox
    # served before, then each of the three requests refused alike after the choice, with the lapsed
    # words.
    lapsed = r"refused PermissionDenied: [^\n]*offline-validity policy has lapsed[^\n]*"
    wanted = (
        r"phone connections served at the choice: [1-9][0-9]*\n"
        r"control before read: served items=0\n"
        rf"control after host\.info: {lapsed}\n"
        rf"control after session\.open: {lapsed}\n"
        rf"control after read: {lapsed}"
    )
    if re.fullmatch(wanted, result) is None:
        raise SystemExit(f"the second host did not answer as expected: {result}")


CAMERA_REFUSED_WORDS = "KalaReach cannot use the camera"


def paired_picker_fault(nodes: list[dict]) -> str | None:
    """What is wrong with the attachment picker of a phone paired with a host, whose camera is refused for good,
    or None when it is as the page draws it.

    The host takes a file from the phone, so the picker offers the photo library and Files, enabled. The
    camera is the one source the system will no more ask for: the picker does not offer it, and says why."""
    def named(wanted):
        return next((each for each in nodes if wanted(each["label"])), None)

    for name in ("Photo library", "Files"):
        source = named(lambda each, name=name: each == name)
        if source is None or not source["enabled"]:
            return f"the picker does not offer {name} on a phone paired with a host"
    if named(lambda each: each == "Take a photo") is not None:
        return "the picker offers Take a photo although the camera is refused for good"
    if named(lambda each: each.startswith(CAMERA_REFUSED_WORDS)) is None:
        return "the picker does not say why it offers no camera"
    return None


def picker_on_a_paired_phone(phone: Phone) -> None:
    """The attachment picker on a phone paired with a host, with the camera refused for good.

    The host takes a file from the phone, so the picker offers the photo library and Files. The camera's
    permission is taken away the way "Don't allow" with "Don't ask again" leaves it, and the application is
    started again (the system ends a process that loses a permission), so the session screen reads the
    permission through the platform plugin and decides from it: the camera is not offered, and the screen
    says why. The decision from the permission to what the picker offers and says is the page's own case,
    over every state of it; this shows what the real phone does with the same permission and a host that
    takes a file (`paired_picker_fault` reads the screen)."""
    camera = "android.permission.CAMERA"
    phone.run("shell", "pm", "revoke", APP, camera)
    phone.run("shell", "pm", "set-permission-flags", APP, camera, "user-fixed", "user-set")
    phone.run("shell", "am", "start", "-n", f"{APP}/.MainActivity")
    phone.wait(lambda each: each.startswith("Sessions"), "the shell's Sessions tab", 90)
    phone.press("Sessions")
    tabs = (NEEDS_YOU, SESSIONS, COMPUTERS)
    row = phone.wait(
        lambda each: not each.startswith(tabs) and each != SESSIONS and "session" in each.lower(),
        "the host's session in the list",
        90,
    )
    phone.tap(row)
    phone.wait(lambda each: each == "Photo library", "the attachment picker", 60)
    # The permission is read after the picker is drawn: the camera is offered until it has been.
    phone.wait(lambda each: each.startswith(CAMERA_REFUSED_WORDS), "the picker's words about the refused camera", 60)
    fault = paired_picker_fault(phone.screen())
    if fault is not None:
        phone.give_up(fault)
    phone.shot("picker-paired")
    say("the attachment picker on a paired phone offers the photo library and Files, and says why it offers no camera")


def drive(adb: str, serial: str, directory: Path, shots: Path, port: str) -> None:
    phone = Phone(adb, serial, shots)
    shots.mkdir(parents=True, exist_ok=True)
    # A fresh phone holds no computer, so the first launch's pairing page is the whole screen.
    phone.run("shell", "am", "start", "-n", f"{APP}/.MainActivity")
    wait_for_first_launch(phone)
    scanner_fits_the_largest_text(phone, port)
    # The application was started again with the normal size, so the screen is looked for again.
    phone.run("shell", "am", "force-stop", APP)
    phone.run("shell", "am", "start", "-n", f"{APP}/.MainActivity")
    wait_for_first_launch(phone)

    # A QR code whose secret has one bit changed opens nothing.
    touch(directory, "go-control")
    scan(phone, directory, "control", port, owner_card, "the scanned invitation", stale=another_card, entry=FIRST_LAUNCH_TITLE)
    phone.press("Pair")
    phone.wait(lambda each: each.startswith(INVITATION_REFUSED), "the refusal")
    touch(directory, "control-done")
    wait_for_file(directory, "done-control")
    if read(directory, "control-result.txt") != "candidate_locked=0":
        raise SystemExit("the host locked a candidate on a changed secret")
    say("a changed secret locked nothing")
    # Scan again opens the scanner, and Cancel closes it: the person is back at the start. The phone
    # is turned away from the picture first, since the scanner reads a code the moment it sees one.
    look(port, AWAY)
    shown_before = phone.colours_in_the_middle()
    phone.press("Scan again")
    phone.wait(lambda each: each == "Point the camera at the code on your host", "the scanner")
    # The scanner's window is secure: what the camera sees is kept out of screenshots. The control is
    # the screen before it, which a screenshot does show.
    if shown_before < 8:
        phone.give_up("a screenshot of the pairing screen shows nothing, so a blank one proves nothing")
    if phone.colours_in_the_middle() != 1:
        phone.give_up("a screenshot shows what the scanner's camera sees")
    say("the scanner is kept out of screenshots")
    phone.press("Cancel")
    phone.wait(lambda each: each == FIRST_LAUNCH_TITLE, "the first launch's page after the scanner closed")
    say("the scanner closes on Cancel")

    # The host's invitation: the phone shows the value the host shows, and is paired once approved.
    touch(directory, "go-direct")
    opener = "Scan code"
    for _ in range(3):
        scan(phone, directory, "direct", port, owner_card, "the scanned invitation", opener=opener, entry=FIRST_LAUNCH_TITLE)
        phone.shot("scanned-summary")
        phone.press("Pair")
        outcome = phone.wait(
            lambda each: each == "Type this value on your computer" or each.startswith(INVITATION_REFUSED),
            "the value or a refusal",
            90,
        )
        if outcome["label"] == "Type this value on your computer":
            break
        # The scanner read the picture of the changed secret that was on the wall before this one,
        # which the host refuses: a person scans again.
        opener = "Scan again"
    phone.wait(lambda each: each == "Type this value on your computer", "the value", 90)
    wait_for_file(directory, "host-value.txt")
    host = read(directory, "host-value.txt").replace(" ", "")
    spelled = ", ".join(" ".join(group) for group in (host[:4], host[4:]))
    phone.wait(lambda each: each == spelled, f"the host's value {host} on the phone", 15)
    say(f"the phone shows the host's value {host}")
    phone.shot("value")
    touch(directory, "approve")
    phone.wait(lambda each: each.startswith("Paired with"), "the paired screen", 120)
    wait_for_file(directory, "done-direct")
    say("the phone is paired")
    phone.shot("paired")
    # The first launch goes on to the question about notifications and then to the application.
    finish_first_launch(phone)
    # With a computer paired, the built-in service's address is read under Settings, Advanced.
    open_settings(phone)
    open_advanced_page(phone, "Pairing service")
    phone.wait(lambda each: each == spoken_address(DEPLOYED_HOST), "the built-in service as the one codes go through", 30)
    say("codes go through the built-in service")
    close_settings(phone)

    # A code that names another service asks before anything is contacted.
    touch(directory, "go-code")
    wait_for_file(directory, "code.png.added")
    open_pairing_flow(phone)
    asks = lambda each: each == "Use another pairing service?"
    scan(phone, directory, "code", port, asks, "the alert naming the other service", stale=any_card)
    # The alert names the service the code names: the host's other service, on the port the host says.
    service = f"https://127.0.0.1:{json.loads(read(directory, 'ready.json'))['service_port']}"
    named = phone.find(lambda each: each.startswith(f"This code belongs to {service}."))
    if named is None:
        phone.give_up(f"the alert does not name {service}")
    phone.shot("origin-alert")
    phone.press("Cancel")
    phone.wait(lambda each: each == "Pair another computer", "the pairing screen after Cancel")
    if read(directory, "connections.txt") != "0":
        raise SystemExit("a service was contacted before the person agreed")
    say("cancelled: no connection")
    scan(phone, directory, "code", port, asks, "the alert the second time", stale=any_card)
    # The button that accepts is "Use <the service>", and the alert's title is a question that starts
    # with the same word.
    accepts = lambda each: each.lower().startswith("use ") and not each.endswith("?")
    phone.tap(phone.wait(accepts, "the button that accepts the service"))
    phone.wait(lambda each: each.startswith("Code for a computer that pairs through"), "the held code")
    phone.press("Pair")
    end = time.monotonic() + 60
    while read(directory, "connections.txt") != "1":
        if time.monotonic() > end:
            phone.give_up("the other service was not contacted once the person agreed")
        time.sleep(0.25)
    say("accepted: one connection")
    touch(directory, "code-done")
    wait_for_file(directory, "done-code")
    picker_on_a_paired_phone(phone)
    owner_confirmations(phone, directory)
    paired_host_used(phone, directory)
    a_host_that_refuses(phone, directory, port)


# The value the phone shows, spelled for a screen reader one character at a time in two groups of four.
SPELLED_VALUE = re.compile(r"(?:[0-9a-f] ){3}[0-9a-f], (?:[0-9a-f] ){3}[0-9a-f]", re.IGNORECASE)


def issuer(adb: str, serial: str, directory: Path, shots: Path, port: str) -> None:
    """The phone's side of a pairing whose issuing side is the real `kr pair` command: the command's
    drawn invitation is the picture on the emulator's wall, the value the phone shows is read from its
    screen and given to the script, and the phone is paired once the command has approved it."""
    phone = Phone(adb, serial, shots)
    shots.mkdir(parents=True, exist_ok=True)
    phone.run("shell", "am", "start", "-n", f"{APP}/.MainActivity")
    wait_for_first_launch(phone)
    # The wall starts with the fixture's invitation, which is no owner's: a scanner that reads it first is put away and opened again.
    scan(phone, directory, "direct", port, owner_card, "the scanned invitation", stale=another_card, entry=FIRST_LAUNCH_TITLE)
    phone.shot("scanned-summary")
    phone.press("Pair")
    node = phone.wait(lambda each: SPELLED_VALUE.fullmatch(each) is not None, "the value", 90)
    value = node["label"].replace(",", "").replace(" ", "")
    (directory / "phone-value.txt").write_text(value + "\n")
    say(f"the phone shows the value {value}")
    phone.shot("value")
    wait_for_file(directory, "approve", 300)
    phone.wait(lambda each: each.startswith("Paired with"), "the paired screen", 120)
    say("the phone is paired")
    phone.shot("paired")


# ---- The sessions leg ----------------------------------------------------------------------------

# What the person writes in the composer of the first host's second session, and then of the second host's
# session; and the line typed into the first host's second session's terminal view. The host's own files
# say what each agent was sent and what each session's screen shows.
COMMAND_FIRST = "Summarise the open changes on the first host"
COMMAND_SECOND = "Summarise the open changes on the second host"
COMMAND_THIRD = "Summarise the open changes in the first session of the first host"
TERMINAL_LINE = "hello from the phone on the first host"


def ask_about(directory: Path, phase: str, wanted: str, timeout: float = 150) -> None:
    """Asks the sessions leg's host a question and returns what it wrote. What it is asked for goes in
    `want-<phase>.txt` before the request, and the host takes the request away when it is done, so a
    later request is a new one."""
    (directory / f"done-{phase}").unlink(missing_ok=True)
    (directory / f"want-{phase}.txt").write_text(f"{wanted}\n")
    touch(directory, f"go-{phase}")
    wait_for_file(directory, f"done-{phase}", timeout)


def keep(directory: Path, name: str, as_name: str) -> str:
    """Reads one of the host's answers and keeps it under another name, which the script reads after
    the host's next answer of that kind has replaced it."""
    text = read(directory, name)
    (directory / as_name).write_text(text + "\n")
    return text


# A computer's name as the host gives it: `environment <eight hexadecimal characters> on <system>`. The
# eight characters tell the computers of one run apart. A computer's heading in the Sessions place and
# its card in the Computers place both start with the name.
COMPUTER_NAME = re.compile(r"environment ([0-9a-f]{8}) on ")


def computer_headings(nodes: list[dict]) -> list[tuple[str, int]]:
    """The computers whose names the screen draws as headings, from the top down: the eight characters
    of each and the top of its heading. Once more than one computer is paired the Sessions place groups
    the cards under one heading for each computer, the one in use first. A heading may reach the tree as
    one node or as two (the heading and its name), so the highest of them stands for it."""
    tops: dict[str, int] = {}
    for each in nodes:
        named = COMPUTER_NAME.match(each["label"])
        if named is not None:
            tops[named.group(1)] = min(tops.get(named.group(1), each["box"][1]), each["box"][1])
    return sorted(tops.items(), key=lambda each: each[1])


def cards_in(nodes: list[dict], computer: str | None = None) -> list[tuple[int, dict]]:
    """The session cards on the screen, one for each card, from the top down, as the session's display
    number and the card's own node. A card names its session in its second line (`Session N` and its
    folder) and may name it again as its title, so the nodes that name a session are counted by card: a
    node whose centre lies inside the bounds of a wider node that names a session is part of that node's
    card, and the wider node is the card. With `computer` (the eight characters of its name) only the
    cards of the group that computer's heading opens count, down to the next computer's heading; with
    none, every card does, which is the list of a phone that holds one computer and draws no heading."""
    named = []
    for node in nodes:
        found = re.search(r"Session (\d+)(?!\d)", node["label"])
        if found is not None and not node["label"].startswith((SESSIONS, NEEDS_YOU)):
            named.append((int(found.group(1)), node))
    if computer is not None:
        headings = computer_headings(nodes)
        index = next((at for at, (name, _) in enumerate(headings) if name == computer), None)
        if index is None:
            return []
        top = headings[index][1]
        end = headings[index + 1][1] if index + 1 < len(headings) else None
        named = [each for each in named if each[1]["box"][1] >= top and (end is None or each[1]["box"][1] < end)]
    named.sort(key=lambda each: -(each[1]["box"][2] - each[1]["box"][0]) * (each[1]["box"][3] - each[1]["box"][1]))
    cards: list[tuple[int, dict]] = []
    for number, node in named:
        box = node["box"]
        across, down = (box[0] + box[2]) / 2, (box[1] + box[3]) / 2
        if not any(held["box"][0] <= across <= held["box"][2] and held["box"][1] <= down <= held["box"][3] for _, held in cards):
            cards.append((number, node))
    return sorted(cards, key=lambda each: each[1]["box"][1])


def cards_listed(nodes: list[dict], computer: str | None = None) -> list[int]:
    """The display numbers of the session cards `cards_in` finds, from the top down."""
    return [number for number, _ in cards_in(nodes, computer)]


def rows_listed(phone: Phone, numbers: list[int], what: str, computer: str | None = None) -> None:
    """Waits until the list shows one card for each of these sessions and no other card, under the heading
    of `computer` when more than one is paired. The first host holds sessions 1 and 2 and the second host
    holds session 1, and the place lists the computer in use in full and each other computer by the
    numbers of its sessions, so the list of one host is told from the other's by the heading it stands under."""
    phone.wait_screen(
        lambda nodes: sorted(cards_listed(nodes, computer)) == sorted(numbers), what, 90, nudging=True, settle_on=SESSIONS
    )


def in_use_line(label: str) -> bool:
    """Whether a label is the line of the computer in use: its card's line ends in `In use`, alone or after
    the system and the count of sessions (`places/computers.tsx:224-230` joins them with ` · `). No other
    card says it."""
    return label.endswith("In use")


def host_in_use_of(nodes: list[dict]) -> str | None:
    """The eight characters of the computer the Computers place shows as in use: the name nearest the line
    that ends in `In use`, among the nodes that start with a computer's name (a card's `Details of <name>`
    control starts with other words)."""
    used = next((each for each in nodes if in_use_line(each["label"])), None)
    names = [each for each in nodes if COMPUTER_NAME.match(each["label"])]
    if used is None or not names:
        return None
    centre = (used["box"][1] + used["box"][3]) / 2
    nearest = min(names, key=lambda each: abs((each["box"][1] + each["box"][3]) / 2 - centre))
    return COMPUTER_NAME.match(nearest["label"]).group(1)


def host_in_use(phone: Phone) -> str | None:
    """`host_in_use_of` the screen as it is now."""
    return host_in_use_of(phone.screen())


def bar_top(nodes: list[dict]) -> int | None:
    """The top of the tab bar: of a native navigation view where the tree has one, else of the highest of
    the bar's three buttons (for each place's name the lowest node that the name starts)."""
    bar = next((each for each in nodes if each["class"].endswith("NavigationView")), None)
    if bar is not None:
        return bar["box"][1]
    lowest = []
    for place in (NEEDS_YOU, SESSIONS, COMPUTERS):
        named = [each for each in nodes if each["label"].startswith(place) and len(each["label"]) < 60]
        if named:
            lowest.append(max(named, key=lambda each: each["box"][1]))
    return min((each["box"][1] for each in lowest), default=None)


def press_clear_of_the_bar(phone: Phone, label: str, timeout: float = 60) -> None:
    """Presses the button named `label` once the page shows all of it above the tab bar. A row the
    page has scrolled under the bar is still reported, with a box the bar covers, and a tap at the
    centre of that box lands on one of the bar's tabs: the page is scrolled until the button is clear."""
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        nodes = phone.screen()
        top = bar_top(nodes)
        button = next((each for each in nodes if label.lower() in each["label"].lower()), None)
        if button is not None and (top is None or button["box"][3] <= top):
            phone.tap(button)
            return
        if button is not None:
            phone.run("shell", "input", "swipe", "540", "1600", "540", "1000", "300")
        time.sleep(0.4)
    phone.give_up(f"timed out waiting for the {label} button to show clear of the tab bar")


def leave_session(phone: Phone, within: float = 30) -> None:
    """Leaves the open session by the system's back, which leaves it as the bar's control does (the
    application's own history entry), and waits for the Sessions place: the bar's `Sessions` button is
    drawn in a session too, so the place is open once its title, which a session's own title (`Session`)
    is not, is drawn above that button."""
    hide_keyboard(phone)
    phone.run("shell", "input", "keyevent", "KEYCODE_BACK")
    phone.wait_screen(lambda nodes: place_is_open(nodes, SESSIONS), "the Sessions place after the session was left", within)


def tap_the_row(phone: Phone, number: int, computer: str | None, what: str, seconds: float) -> None:
    """Waits for the card of session `number` in the list (under `computer`'s heading where more than one
    computer is paired) and taps it."""
    found: list[dict] = []

    def listed(nodes: list[dict]) -> bool:
        card = next((node for each, node in cards_in(nodes, computer) if each == number), None)
        if card is not None:
            found.append(card)
        return card is not None

    phone.wait_screen(listed, what, seconds, nudging=True, settle_on=SESSIONS)
    phone.tap(found[-1])


def open_a_session(phone: Phone, number: int, computer: str | None = None) -> None:
    """Opens the session `number` from the list and waits for its composer."""
    tap_the_row(phone, number, computer, f"session {number} in the list", 90)
    phone.wait(lambda each: each == "Message this session", "the composer", 60)


def write_and_send(phone: Phone, text: str) -> None:
    """Writes `text` in the open session's composer and sends it, and waits until the phone says the
    host answered it."""
    for _ in range(3):
        phone.tap(composer_of(phone))
        phone.run("shell", "input", "text", text.replace(" ", "%s"))
        end = time.monotonic() + 10
        while time.monotonic() < end and phone.find(lambda each: each == text) is None:
            time.sleep(0.5)
        if phone.find(lambda each: each == text) is not None:
            break
    else:
        phone.give_up("the composer did not take what was written")
    hide_keyboard(phone)
    phone.wait_screen(
        lambda nodes: any(each["label"] == "Send" and each["enabled"] for each in nodes), "the Send control to be enabled", 60
    )
    phone.press("Send")
    phone.wait_screen(lambda nodes: any(each["label"] == "Applied" for each in nodes), "the phone to say the send is applied", 60)


# The bounds of the line typed into the terminal view: how long the keyboard has to come up after the field
# is touched, how long a key has to show in the pane before it is judged missing, and how many keys may be
# sent again, in all, before the run ends.
KEYBOARD_UP_WAIT = 20.0
KEY_SHOWN_WAIT = 6.0
MOST_KEYS_SENT_AGAIN = 6


def wait_for_the_field(phone: Phone) -> None:
    """Waits until the touched field has the focus and the software keyboard is up, as a person waits
    before typing: keys sent while the keyboard is still starting its session are not a person's keys."""
    end = time.monotonic() + KEYBOARD_UP_WAIT
    while time.monotonic() < end:
        field = composer_of(phone)
        shown = phone.run("shell", "dumpsys", "input_method").stdout.decode("utf-8", "replace")
        if field is not None and field["focused"] and "mInputShown=true" in shown:
            return
        time.sleep(0.3)
    phone.give_up("the terminal's field did not get the focus with the keyboard up")


def pane_line(phone: Phone) -> str:
    """The last line of text the terminal's pane shows. The pane is the largest tall text view of the
    terminal tab; a pane with no text is not reported at all, which reads as an empty line."""
    panes = [
        each
        for each in phone.screen()
        if each["class"] == "android.widget.TextView" and each["box"][3] - each["box"][1] >= 300
    ]
    if not panes:
        return ""
    pane = max(panes, key=lambda each: (each["box"][2] - each["box"][0]) * (each["box"][3] - each["box"][1]))
    lines = [line.rstrip() for line in pane["label"].split("\n") if line.strip()]
    return lines[-1] if lines else ""


def pane_shows(phone: Phone, typed: str) -> str:
    """Reads the pane's last line until it is `typed`, for at most KEY_SHOWN_WAIT, and returns the last
    reading."""
    end = time.monotonic() + KEY_SHOWN_WAIT
    while True:
        shown = pane_line(phone)
        if shown == typed or time.monotonic() >= end:
            return shown
        time.sleep(0.2)


def type_the_line(phone: Phone, line: str, touched: float, keyboard_up: float) -> tuple[int, int]:
    """Types `line` into the terminal's field one key at a time, as the keys of a hardware keyboard, and
    reads the pane after each letter until it shows the line so far. A key that adb did not send, or that
    the pane does not show within KEY_SHOWN_WAIT, is sent again, after erasing what the pane shows beyond
    the line so far. Each such key is told in a PAIRING-NOTE, and the count of them is returned with the
    count of erased keys. A space cannot be read from the pane (a line shows no trailing space), so the
    letter after it shows whether it landed."""
    typed = ""
    sent = erased = 0

    def when() -> str:
        now = time.monotonic()
        return f"{now - touched:.1f} s after the touch and {now - keyboard_up:.1f} s after the keyboard was up"

    while typed != line:
        if sent - len(line) > MOST_KEYS_SENT_AGAIN:
            phone.give_up(f"more than {MOST_KEYS_SENT_AGAIN} keys had to be sent again while the line was typed ({typed!r} of {line!r})")
        each = line[len(typed)]
        answer = phone.run("shell", "input", "keyevent", str(62 if each == " " else 29 + ord(each) - ord("a")))
        sent += 1
        if answer.returncode != 0:
            print(
                f"PAIRING-NOTE key {len(typed) + 1} of {len(line)} ({each!r}) was not sent: adb exited {answer.returncode}, {when()}; sending it again",
                flush=True,
            )
            continue
        typed += each
        if each == " ":
            continue
        shown = pane_shows(phone, typed)
        if shown == typed:
            continue
        kept = len(os.path.commonprefix([shown, typed]))
        surplus = len(shown) - kept
        if surplus == 0 and typed[kept:-1].strip(" ") == "":
            # Only spaces lie between what the pane shows and the letter just sent, and a pane does not show
            # them: the letter alone is the one missing.
            kept = len(typed) - 1
        print(
            f"PAIRING-NOTE key {kept + 1} of {len(line)} is missing from the pane {when()}: it shows {shown!r} where it should show {typed!r};"
            f" erasing {surplus} and sending {len(typed) - kept} again",
            flush=True,
        )
        if surplus:
            phone.run("shell", "input", "keyevent", *(["KEYCODE_DEL"] * surplus))
            erased += surplus
        typed = typed[:kept]
    return sent - len(line), erased


def pair_by_scan(
    phone: Phone, directory: Path, picture: str, port: str, shot: str, answers: tuple[str, str], opener: str,
    entry: str = FLOW_TITLE,
) -> None:
    """Scans the host's picture and pairs: the value the host shows is the one the phone shows, and the
    host approves it. A scan that reads a picture a host no longer holds is refused, and a person scans
    again. `entry` is the heading of the screen the person is put back at: the flow's start screen, or
    the first launch's page."""
    value_file, approve_file = answers
    for _ in range(4):
        scan(phone, directory, picture, port, owner_card, "the scanned invitation", stale=another_card, opener=opener, entry=entry)
        phone.shot(f"{shot}-scanned-summary")
        phone.press("Pair")
        outcome = phone.wait(
            lambda each: each == "Type this value on your computer"
            or each.startswith("The code did not work")
            or each == "Pairing did not finish",
            "the value or a refusal",
            90,
        )
        if outcome["label"] == "Type this value on your computer":
            break
        if outcome["label"] == "Pairing did not finish":
            # The camera still saw the picture of the host paired before: the phone says it is paired
            # with that host already, and a person closes that and scans again.
            phone.press("Close")
            phone.wait(lambda each: each == entry, "the pairing screen after the stale picture")
            opener = "Scan code"
        else:
            opener = "Scan again"
    phone.wait(lambda each: each == "Type this value on your computer", "the value", 90)
    wait_for_file(directory, value_file)
    host = read(directory, value_file).replace(" ", "")
    spelled = ", ".join(" ".join(group) for group in (host[:4], host[4:]))
    phone.wait(lambda each: each == spelled, f"the host's value {host} on the phone", 15)
    touch(directory, approve_file)
    phone.wait(lambda each: each.startswith("Paired with"), "the paired screen", 120)


def sessions(adb: str, serial: str, directory: Path, shots: Path, port: str) -> None:
    phone = Phone(adb, serial, shots)
    shots.mkdir(parents=True, exist_ok=True)
    phone.run("shell", "am", "start", "-n", f"{APP}/.MainActivity")
    wait_for_first_launch(phone)

    # The phone is paired with the first host at the first launch, and then with the second through the
    # Computers place, as an owner device of each.
    touch(directory, "go-direct")
    pair_by_scan(phone, directory, "direct", port, "first", ("host-value.txt", "approve"), "Scan code", entry=FIRST_LAUNCH_TITLE)
    wait_for_file(directory, "done-direct")
    finish_first_launch(phone)
    open_pairing_flow(phone)
    touch(directory, "go-second")
    pair_by_scan(phone, directory, "second", port, "second", ("second-value.txt", "second-approve"), "Scan code")
    wait_for_file(directory, "done-second")
    phone.press("Close")
    phone.wait(lambda each: each == "Pair another computer", "the pairing screen after the second host")
    first = read(directory, "first-environment.txt")[:8]
    second = read(directory, "second-environment.txt")[:8]
    for environment in (first, second):
        if re.fullmatch(r"[0-9a-f]{8}", environment) is None:
            raise SystemExit(f"a host named no environment: {environment!r}")
    phone.wait(lambda each: "Use this computer" in each, "the second host listed to be used", 60)
    phone.wait(in_use_line, "the first host in use", 60)
    if host_in_use(phone) != first:
        phone.give_up(f"the host in use is not the first ({first}): {host_in_use(phone)}")
    phone.shot("hosts-two-hosts")
    say("the phone is paired with two hosts as an owner device of each, and the first stays in use")

    # The first host's sessions: what the phone lists is what the host lists.
    start_on(phone, "Sessions")
    # The place groups its cards by computer: the one in use is listed in full under its own heading, and the
    # other by the numbers of its sessions under its heading, so each list is read under the heading it stands under.
    rows_listed(phone, [1, 2], "the first host's two sessions", first)
    ask_about(directory, "listed", "1")
    if read(directory, "listed-1.txt") != "host=1 sessions=1,2":
        raise SystemExit(f"the first host lists other sessions: {read(directory, 'listed-1.txt')}")
    phone.shot("sessions-first-host")
    say("the phone lists the first host's two sessions under that host's heading, as the host lists them")

    # The second of them, and a message written in it.
    open_a_session(phone, 2, first)
    phone.shot("session-two-open")
    write_and_send(phone, COMMAND_FIRST)
    phone.shot("session-two-message-sent")
    ask_about(directory, "received", "1:2")
    keep(directory, "received-1-2.txt", "received-1-2-first.txt")
    expected = f"h1s1=0 h1s2=1 h2s1=0 target=h1s2 text={COMMAND_FIRST}"
    if read(directory, "received-1-2.txt") != expected:
        raise SystemExit(f"the agents were not sent what was written: {read(directory, 'received-1-2.txt')}")
    say("a message written in the first host's second session reached the agent of that session once and no other agent")

    # A line typed into the terminal view of the same session.
    switch_view(phone, "Terminal")
    # The terminal takes keys only once the person has taken control of the session's input.
    phone.press("Take control")
    # The program's keyboard is the one text field of the view, which holds an invisible character.
    phone.wait_screen(lambda nodes: any(each["class"] == "android.widget.EditText" for each in nodes), "the terminal's keyboard field", 30)
    phone.tap(composer_of(phone))
    touched = time.monotonic()
    # A person types once the field has the focus and the keyboard is up.
    wait_for_the_field(phone)
    keyboard_up = time.monotonic()
    # Typed as the keys of a hardware keyboard (the software keyboard composes a word and drops or changes
    # parts of it), and ended by the Enter key once the whole line is in the pane.
    sent_again, erased = type_the_line(phone, TERMINAL_LINE, touched, keyboard_up)
    phone.wait_screen(
        lambda nodes: any(TERMINAL_LINE in each["label"] for each in nodes),
        "the line to reach the terminal's pane",
        20,
    )
    phone.run("shell", "input", "keyevent", "KEYCODE_ENTER")
    phone.shot("session-two-terminal-line")
    ask_about(directory, "received", "1:2:line", 150)
    shown = read(directory, "screen-1-2.txt")
    if re.fullmatch(rf"h1s1=0 h1s2=[2-9] h2s1=0 text={TERMINAL_LINE}", shown) is None:
        raise SystemExit(f"the session's program was not sent the typed line: {shown}")
    say(
        "a line typed into the first host's second session's terminal view reached that session's program and no other"
        f" (keys sent again: {sent_again}, keys erased: {erased}, keyboard up {keyboard_up - touched:.1f} s after the touch)"
    )
    leave_session(phone)

    # The second host is chosen, and its session is listed in place of the first host's.
    open_tab(phone, COMPUTERS)
    # A computer's card is one button whose name holds its facts and, last, `Use this computer`.
    phone.wait(lambda each: "Use this computer" in each, "the second host listed to be used", 60)
    press_clear_of_the_bar(phone, "Use this computer")
    phone.wait_screen(lambda nodes: host_in_use_of(nodes) == second, "the second host to be in use", 60)
    phone.shot("hosts-second-in-use")
    ask_about(directory, "chosen", "2")
    chosen = read(directory, "chosen-2.txt")
    if re.fullmatch(r"host=2 h1=[0-9]+ h2=[1-9][0-9]*", chosen) is None:
        raise SystemExit(f"the second host serves no connection of the phone: {chosen}")
    open_tab(phone, "Sessions")
    rows_listed(phone, [1], "the second host's one session, and not the first host's two", second)
    ask_about(directory, "listed", "2")
    if read(directory, "listed-2.txt") != "host=2 sessions=1":
        raise SystemExit(f"the second host lists other sessions: {read(directory, 'listed-2.txt')}")
    phone.shot("sessions-second-host")
    say("the phone chose the second host and lists its one session under that host's heading, as that host lists it")

    # A message written in the second host's session reaches that host's agent, and nothing reaches the first's.
    open_a_session(phone, 1, second)
    write_and_send(phone, COMMAND_SECOND)
    phone.shot("second-host-session-message-sent")
    ask_about(directory, "received", "2:1")
    expected = f"h1s1=0 h1s2=1 h2s1=1 target=h2s1 text={COMMAND_SECOND}"
    if read(directory, "received-2-1.txt") != expected:
        raise SystemExit(f"the second host's agent was not sent the message alone: {read(directory, 'received-2-1.txt')}")
    say("a message written in the second host's session reached that host's agent once and none of the first host's")
    leave_session(phone)

    # The first host is chosen again: its two sessions return, and choosing sent nothing.
    open_tab(phone, COMPUTERS)
    phone.wait(lambda each: "Use this computer" in each, "the first host listed to be used", 60)
    press_clear_of_the_bar(phone, "Use this computer")
    phone.wait_screen(lambda nodes: host_in_use_of(nodes) == first, "the first host to be in use", 60)
    phone.shot("hosts-first-in-use-again")
    ask_about(directory, "chosen", "1")
    chosen = read(directory, "chosen-1.txt")
    if re.fullmatch(r"host=1 h1=[1-9][0-9]* h2=[0-9]+", chosen) is None:
        raise SystemExit(f"the first host serves no connection of the phone: {chosen}")
    open_tab(phone, "Sessions")
    rows_listed(phone, [1, 2], "the first host's two sessions again", first)
    phone.shot("sessions-first-host-again")
    ask_about(directory, "received", "1:2")
    if read(directory, "received-1-2.txt") != f"h1s1=0 h1s2=1 h2s1=1 target=h1s2 text={COMMAND_FIRST}":
        raise SystemExit(f"choosing a host sent something: {read(directory, 'received-1-2.txt')}")
    say("the phone chose the first host again and lists its two sessions, and choosing a host sent no agent anything")

    # A message written in the first host's first session reaches that host's agent: the phone sends it to the host
    # in use again, which the host's connection count alone does not show (the phone keeps both).
    open_a_session(phone, 1, first)
    write_and_send(phone, COMMAND_THIRD)
    phone.shot("first-host-session-one-message-sent")
    ask_about(directory, "received", "1:1")
    expected = f"h1s1=1 h1s2=1 h2s1=1 target=h1s1 text={COMMAND_THIRD}"
    if read(directory, "received-1-1.txt") != expected:
        raise SystemExit(f"the first host's first agent was not sent the message alone: {read(directory, 'received-1-1.txt')}")
    say("a message written in the first host's first session, once that host was chosen again, reached the agent of that session once and no other agent")


# ---- The files leg: a picture from the photo library and a file from Files ----------------------------

# The system's own windows the leg waits for, by the package that owns the window with the input focus.
PHOTO_PICKER = "com.google.android.photopicker"
FILES_PICKER = "com.google.android.documentsui"
# The media types of the files table that a system picker lists: images, audio, video and documents.
PICKER_TYPES = (1, 2, 3, 6)
MEDIA_QUERY = (
    "content",
    "query",
    "--uri",
    "content://media/external/file",
    "--projection",
    "_id:_display_name:_size:media_type:relative_path",
)
MEDIA_ROW = re.compile(
    r"Row: \d+ _id=(\d+), _display_name=(.*), _size=(\d+|NULL), media_type=(\d+|NULL), relative_path=(.*)"
)


def library_rows(text: str) -> list[dict]:
    """The rows `content query` prints for the files table, by the columns it was asked for. Output that
    is not that table is a failure and never an empty library: a reader that fails prints nothing, and
    nothing holds no leftover."""
    rows = []
    for line in text.splitlines():
        if not line.startswith("Row:"):
            continue
        found = MEDIA_ROW.fullmatch(line.rstrip("\r"))
        if found is None:
            raise SystemExit(f"a line of the media table is not one: {line!r}")
        identifier, name, size, kind, folder = found.groups()
        rows.append(
            {
                "id": int(identifier),
                "name": name,
                "size": None if size == "NULL" else int(size),
                "media_type": None if kind == "NULL" else int(kind),
                "folder": folder,
            }
        )
    if not rows:
        raise SystemExit(f"the media table was not read: {text[:200]!r}")
    return rows


def library_rows_a_picker_lists(rows: list[dict]) -> list[dict]:
    """The rows a system picker would list: images, audio, video and documents. The folders (no type, or
    type 0) are the system's own."""
    return [each for each in rows if each["media_type"] in PICKER_TYPES]


def not_the_legs(rows: list[dict], names: tuple[str, ...]) -> list[dict]:
    """The rows whose names are not the leg's own."""
    return [each for each in rows if each["name"] not in names]


def picture_tiles(nodes: list[dict]) -> list[dict]:
    """The pictures the system's photo picker lists, newest first. The picker's tiles carry no identifier
    and a description in the device's language, so they are told by their shape: a node that is described,
    square (within 40 pixels) and at least a fifth of the screen wide. A control, a handle or a banner is
    smaller or not square."""
    width = max((each["box"][2] for each in nodes), default=0)
    tiles = []
    for each in nodes:
        left, top, right, bottom = each["box"]
        if each["label"] and right - left >= width // 5 and bottom - top >= width // 5 and abs((right - left) - (bottom - top)) <= 40:
            tiles.append(each)
    return sorted(tiles, key=lambda each: (each["box"][1], each["box"][0]))


def selection_done_button(nodes: list[dict]) -> dict | None:
    """The control that ends a choice in the photo picker, once a picture is selected. The page's input takes
    more than one file, so the picker keeps a selection bar at the bottom (deselect all, the count, preview,
    done) until the choice is confirmed. Its buttons carry no identifier and a label in the device's language, so
    the one that ends the choice is told by its place: the rightmost button in the bottom fifth of the screen.
    Before anything is selected the picker has no such bar."""
    height = max((each["box"][3] for each in nodes), default=0)
    bar = [each for each in nodes if each["class"] == "android.widget.Button" and each["box"][1] >= height * 4 // 5]
    return max(bar, key=lambda each: each["box"][0], default=None)


def file_rows(nodes: list[dict]) -> list[tuple[str, dict]]:
    """The rows the system's file picker lists, in order: each row is the clickable `item_root` that holds
    a `title`, with the title's text, which is the file's own name (the one label the leg reads)."""
    titles = [each for each in nodes if each["id"].endswith(":id/title") and each["label"]]
    rows = []
    for each in nodes:
        if not each["id"].endswith(":id/item_root"):
            continue
        left, top, right, bottom = each["box"]
        for title in titles:
            across, down = (title["box"][0] + title["box"][2]) / 2, (title["box"][1] + title["box"][3]) / 2
            if left <= across <= right and top <= down <= bottom:
                rows.append((title["label"], each))
                break
    return rows


def focus_of(text: str) -> str:
    """The window that has the input focus, from `dumpsys window`: its package and activity, or nothing."""
    found = re.search(r"mCurrentFocus=Window\{\S+ \S+ ([^ }]+)\}", text)
    return found.group(1) if found else ""


def focus(phone: Phone) -> str:
    return focus_of(phone.run("shell", "dumpsys window | grep -E mCurrentFocus").stdout.decode("utf-8", "replace"))


def wait_focus(phone: Phone, wanted, what: str, timeout: float = 40) -> str:
    """Waits until the window with the input focus is one `wanted` says yes to."""
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        now = focus(phone)
        if wanted(now):
            return now
        time.sleep(0.5)
    phone.give_up(f"timed out waiting for {what}; the focus is on {focus(phone) or 'nothing'}")
    return ""


def the_legs_files(pick: Path) -> dict[str, tuple[str, int, str]]:
    """The files the leg made, by kind: the name, the size and the SHA-256 that `pairing-files.py` recorded."""
    files = {}
    for line in (pick / "test-files.txt").read_text().splitlines():
        kind, name, size, digest = line.split()
        files[kind] = (name, int(size), digest)
    return files


def media_table(phone: Phone) -> str:
    return phone.run("shell", *MEDIA_QUERY).stdout.decode("utf-8", "replace").replace("\r", "")


# The file the script writes into the run's folder, holding the serial of the emulator it started with `-read-only`.
READ_ONLY_MARK = "read-only-emulator"
# The properties that say a device is an emulator: each holds 1 on one.
EMULATOR_PROPERTIES = ("ro.boot.qemu", "ro.kernel.qemu")


def refusal_to_clear(says: list[str], mark: str, serial: str) -> str | None:
    """Why the library of the device on `serial` must not be cleared, or None when it may be.

    Clearing deletes every image, audio, video and document row of the device, which on a phone that is a
    person's. It is done only on an emulator, and only on the one this run's script started read-only, so
    that what is cleared does not outlive the run. Two conditions, each enough to refuse: the device does not
    say that it is an emulator (`says` holds what each of `EMULATOR_PROPERTIES` answered), or the script's
    mark does not name this device's serial (`mark` is the mark's text, empty when there is none)."""
    if not any(answer.strip() == "1" for answer in says):
        return "the device does not say that it is an emulator"
    if mark.strip() != serial:
        return "the script did not say that it started this emulator read-only"
    return None


def library_is_the_legs(listed: list[dict], files: dict[str, tuple[str, int, str]]) -> bool:
    """Whether the rows a picker lists are exactly the leg's two files, each with the size the leg made.

    A library that holds only the picture, or the picture and another row, or a file of the right name and
    the wrong size, is not the leg's."""
    wanted = sorted((name, size) for name, size, _ in files.values())
    return sorted((each["name"], each["size"]) for each in listed) == wanted


def put_the_legs_files_on(phone: Phone, pick: Path, shots: Path, directory: Path) -> None:
    """Leaves the emulator's library holding the leg's own picture and file and nothing else a picker lists.

    The emulator runs read-only (the script starts it so for this leg), so nothing cleared or put here
    outlives the run; before the first row is deleted, the device is checked to be an emulator and to be
    the one the script started so (`refusal_to_clear`). The files table is listed before and after, into
    the screenshot folder, so that the README can say how it is known that a picker's list shows only
    the leg's own."""
    refusal = refusal_to_clear(
        [phone.run("shell", "getprop", name).stdout.decode("utf-8", "replace") for name in EMULATOR_PROPERTIES],
        read(directory, READ_ONLY_MARK),
        phone.serial,
    )
    if refusal is not None:
        raise SystemExit(f"nothing was cleared or put on {phone.serial}: {refusal}")
    files = the_legs_files(pick)
    names = tuple(name for name, _, _ in files.values())
    before = media_table(phone)
    (shots / "android-library-before.txt").write_text(before)
    rows = library_rows(before)
    leftovers = library_rows_a_picker_lists(rows)
    print(f"PAIRING-NOTE the library held {len(leftovers)} rows a picker lists before the leg cleared it: {[each['name'] for each in leftovers]}", flush=True)
    for each in leftovers:
        answer = phone.run("shell", "content", "delete", "--uri", f"content://media/external/file/{each['id']}")
        print(f"PAIRING-NOTE cleared row {each['id']}: {answer.stdout.decode('utf-8', 'replace').strip() or answer.stderr.decode('utf-8', 'replace').strip()}", flush=True)
    remaining = not_the_legs(library_rows_a_picker_lists(library_rows(media_table(phone))), names)
    if remaining:
        raise SystemExit(f"the library still holds rows a picker lists after they were cleared: {[each['name'] for each in remaining]}")
    for kind, folder in (("picture", "Pictures"), ("file", "Documents")):
        name = files[kind][0]
        remote = f"/sdcard/{folder}/{name}"
        pushed = phone.run("push", str(pick / name), remote)
        if pushed.returncode != 0:
            raise SystemExit(f"{name} could not be put on the emulator: {pushed.stderr.decode('utf-8', 'replace').strip()}")
        phone.run("shell", "am", "broadcast", "-a", "android.intent.action.MEDIA_SCANNER_SCAN_FILE", "-d", f"file://{remote}")
    end = time.monotonic() + 60
    after = ""
    while time.monotonic() < end:
        after = media_table(phone)
        listed = library_rows_a_picker_lists(library_rows(after))
        if library_is_the_legs(listed, files):
            break
        time.sleep(1)
    else:
        (shots / "android-library-after.txt").write_text(after)
        raise SystemExit(f"the library does not hold the leg's picture and file and nothing else a picker lists: {after[-600:]!r}")
    (shots / "android-library-after.txt").write_text(after)
    say(f"the library holds the leg's own picture and file and no other row that a picker lists ({len(listed)} rows: {', '.join(each['name'] for each in listed)})")


# The lines of the page's own upload card (`lineOf` in the page's `paired-uploads.ts`) that say a file is still
# on its way; any other line of a card that has its plain Remove says the file ended without being added.
IN_PROGRESS = (
    "Checking with the host",
    "Sending, ",
    "Resuming at chunk",
    "Waiting for the host",
    "Finishing with the host",
    "Sent in full. Adding it to this draft",
    "Cancelling",
    "Paused:",
)


def ended_cards(nodes: list[dict]) -> list[tuple[str, str]]:
    """The cards of the composer whose file ended without being added to the draft: the file's name and the card's
    words, in order from the top. A card is told by its Remove control, whose label names the file (a file that
    was added has one that names the draft). Its words are the texts between the file's name and that control,
    bar the size; a card whose line is one of those in progress has not ended."""
    cards = []
    for each in sorted(nodes, key=lambda each: each["box"][1]):
        found = re.fullmatch(r"Remove (.+)", each["label"])
        if found is None or each["class"] != "android.widget.Button" or "draft" in each["label"]:
            continue
        name = found.group(1)
        named = [other for other in nodes if other["label"] == name and other["box"][3] <= each["box"][1]]
        if not named:
            continue
        above = max(named, key=lambda other: other["box"][3])
        between = [
            other["label"]
            for other in sorted(nodes, key=lambda other: (other["box"][1], other["box"][0]))
            if other["label"]
            and above["box"][3] <= other["box"][1]
            and other["box"][3] <= each["box"][1]
            and not re.fullmatch(r"[\d.,]+ ?[KMG]?B", other["label"])
        ]
        if between and not any(line.startswith(IN_PROGRESS) for line in between):
            cards.append((name, " | ".join(between)))
    return cards


def pick_outcome(phone: Phone, added_before: int, ended_before: int) -> tuple[bool, str]:
    """Waits until the page shows one more file as added to the draft (True, and the names on the Remove controls,
    which name each file the draft holds), or one more card that ended without the file being added (False, and the
    card's words, once they have stood still for five seconds: the page's tree arrives in pieces). A page that shows
    neither within 90 seconds ends the run."""
    end = time.monotonic() + 90
    standing_since = None
    while time.monotonic() < end:
        nodes = phone.screen()
        if sum(1 for each in nodes if each["label"] == "Added to this draft") > added_before:
            return True, "; ".join(each["label"] for each in nodes if each["label"].startswith("Remove ") and "draft" in each["label"])
        ended = ended_cards(nodes)
        if len(ended) > ended_before:
            standing_since = standing_since or time.monotonic()
            if time.monotonic() - standing_since >= 5:
                name, words = ended[-1]
                return False, f"{name}: {words}"
        else:
            standing_since = None
        time.sleep(0.4)
    phone.give_up("timed out waiting for the page to show the file as added to this draft, or as ended without it")
    return False, ""


def files(adb: str, serial: str, directory: Path, shots: Path, port: str) -> None:
    """The files leg (`KR_PAIRING_LEG=files`): the phone is paired with the first host, opens that host's second
    session, and picks the picture the leg put in its photo library and the file it put in its documents. The
    host's own record of what it received is read by the script, which compares it with what the leg made."""
    phone = Phone(adb, serial, shots)
    shots.mkdir(parents=True, exist_ok=True)
    pick = directory / "pick"
    made = the_legs_files(pick)
    put_the_legs_files_on(phone, pick, shots, directory)

    phone.run("shell", "am", "start", "-n", f"{APP}/.MainActivity")
    wait_for_first_launch(phone)
    touch(directory, "go-direct")
    pair_by_scan(phone, directory, "direct", port, "first", ("host-value.txt", "approve"), "Scan code", entry=FIRST_LAUNCH_TITLE)
    wait_for_file(directory, "done-direct")
    finish_first_launch(phone)
    say("the phone is paired with the first host as an owner device")

    start_on(phone, "Sessions")
    rows_listed(phone, [1, 2], "the first host's two sessions")
    ask_about(directory, "listed", "1")
    if read(directory, "listed-1.txt") != "host=1 sessions=1,2":
        raise SystemExit(f"the first host lists other sessions: {read(directory, 'listed-1.txt')}")
    open_a_session(phone, 2)
    phone.shot("session-two-open")
    say("the phone opened the first host's second session")

    # The photo library: the picker lists the picture of the leg and no other, and choosing it returns to the page.
    picture, _, _ = made["picture"]
    phone.tap(phone.wait(lambda each: each == "Photo library", "the Photo library control", 60))
    wait_focus(phone, lambda now: now.startswith(PHOTO_PICKER), "the system's photo picker")
    phone.wait_screen(lambda nodes: len(picture_tiles(nodes)) >= 1, "the photo picker to list a picture", 60)
    time.sleep(2)
    tiles = picture_tiles(phone.screen())
    phone.shot("photo-picker")
    if len(tiles) != 1:
        phone.give_up(f"the photo picker lists {len(tiles)} pictures, and the leg put one in the library")
    say("the system's photo picker listed one picture, the leg's own")
    phone.tap(tiles[0])
    # The page's input takes more than one file, so the picker keeps the choice open and shows its selection bar:
    # the choice is ended by the bar's done button.
    done: list[dict] = []

    def bar_is_up(nodes: list[dict]) -> bool:
        button = selection_done_button(nodes)
        if button is not None:
            done.append(button)
        return button is not None

    phone.wait_screen(bar_is_up, "the photo picker's selection bar", 20)
    phone.shot("photo-picker-selected")
    phone.tap(done[-1])
    wait_focus(phone, lambda now: now.startswith(APP), "the application after the choice was confirmed", 30)
    added = ended = 0
    sent, words = pick_outcome(phone, added, ended)
    phone.shot("picture-added" if sent else "picture-refused")
    if sent:
        added += 1
        say(f"the page shows the picture as added to this draft ({words})")
    else:
        ended += 1
        print(f"PAIRING-FAILED the page shows the picture as added to this draft: the page says {words!r}", flush=True)

    # Files: the picker lists the leg's picture and file and no other, and choosing the file returns to the page.
    name, _, _ = made["file"]
    phone.tap(phone.wait(lambda each: each == "Files", "the Files control", 60))
    wait_focus(phone, lambda now: now.startswith(FILES_PICKER), "the system's file picker")
    phone.wait_screen(lambda nodes: any(each == name for each, _ in file_rows(nodes)), "the file picker to list the leg's file", 60)
    time.sleep(2)
    listed = file_rows(phone.screen())
    phone.shot("file-picker")
    if sorted(each for each, _ in listed) != sorted([name, picture]):
        phone.give_up(f"the file picker lists {[each for each, _ in listed]}, and the leg put {[name, picture]} on the device")
    say("the system's file picker listed the leg's own picture and file and no other")
    phone.tap(next(row for each, row in listed if each == name))
    wait_focus(phone, lambda now: now.startswith(APP), "the application after the file was chosen", 30)
    sent, words = pick_outcome(phone, added, ended)
    phone.shot("file-added" if sent else "file-refused")
    if sent:
        say(f"the page shows the file as added to this draft ({words})")
    else:
        print(f"PAIRING-FAILED the page shows the file as added to this draft: the page says {words!r}", flush=True)

    ask_about(directory, "uploaded", "1")
    say("the host wrote what its transfer journal holds of the phone's two files")
    if ended or not sent:
        raise SystemExit("the page did not add a file the phone picked to the draft")


# ---- The reconnection leg ----------------------------------------------------------------------

# A message sent in the host's second session before the draft is written in its first: it makes the host's agent
# record show, for the whole leg, that the first session's agent was sent nothing (the host's record of a session's
# prompts is only written once something was sent to the session it names).
PRIMING = "List the files changed since yesterday"
# The message sent to the first host's second session through the cellular path.
SECOND = "Summarise the open pull requests"
LOST_CONTACT = "Not in contact with this host. The draft is kept here."
# How long the application stays in the background before it is brought back: not a wait for a condition but the
# time a person is away, which is what the system's handling of a cached process needs to be seen.
AWAY_SECONDS = 15
BACKGROUND_WAIT = 90
KILL_WAIT = 30
# The draft is bound again within this many seconds of a change of network or of the path's return: where it
# stands for the first IN_PLACE_WAIT of them, and after the session is left and opened again for what is left.
RECOVERY_LIMIT = 180
IN_PLACE_WAIT = 60
NETWORK_WAIT = 90
# The phone's networks are gone within this many seconds of the command for airplane mode; when airplane mode alone has not
# taken them in AIRPLANE_ALONE_WAIT seconds (an image can keep its Wi-Fi network up in airplane mode), the leg switches the
# Wi-Fi radio and the mobile data off by their own commands.
NETWORKS_GONE_WAIT = 30
AIRPLANE_ALONE_WAIT = 10
# The longest the host's answer to the send is held, in seconds from the press of Send to the release, with every wait and the
# picture inside it: the host's worker waits at most 10 s for an answer and then records the action as unknown, so the hold
# is kept well inside that. The screen is read for "Applied" in that time. The picture is given HELD_PICTURE seconds of it.
HELD_LIMIT = 5.0
HELD_PICTURE = 2.0
# The seconds after a network change at which the phone is sampled, and the address the host is reached at.
SAMPLE_MARKS = (2, 10, 20, 35, 60)
HOST_ADDRESS = "10.0.2.2"


class Limit:
    """The time a recovery has, counted from `started`: each wait of it is cut to what is left, so that the
    sum of the waits cannot pass the limit, and a success that came after it is refused."""

    def __init__(self, seconds: float, started: float | None = None):
        self.seconds = seconds
        self.started = time.monotonic() if started is None else started

    def elapsed(self) -> float:
        return time.monotonic() - self.started

    def left(self) -> float:
        return self.seconds - self.elapsed()

    def cap(self, phone: "Phone", what: str, seconds: float) -> float:
        """The time to wait for `what`: `seconds`, or what is left of the limit when that is less. Ends the run
        when nothing is left."""
        left = self.left()
        if left <= 0:
            phone.give_up(f"the {self.seconds:.0f} s limit had passed before {what}")
        return min(seconds, left)

    def refuse_late(self, phone: "Phone", what: str) -> None:
        """Ends the run when `what` came after the limit."""
        if self.elapsed() > self.seconds:
            phone.give_up(f"{what} {self.elapsed():.0f} s in, after the {self.seconds:.0f} s limit")


def application_is_resumed(phone: Phone) -> bool:
    """Whether the system's resumed activity is the application's."""
    shown = phone.run("shell", "dumpsys", "activity", "activities").stdout.decode("utf-8", "replace")
    return any(APP in each for each in shown.splitlines() if "ResumedActivity" in each)


def application_pid(phone: Phone) -> str:
    """The process number of the application, or nothing when it has no process."""
    return phone.run("shell", "pidof", APP).stdout.decode("utf-8", "replace").strip()


def process_state(phone: Phone) -> str:
    """The activity manager's line for the application's process: its process state shows a cached
    process after the application left the screen."""
    shown = phone.run("shell", "dumpsys", "activity", "processes").stdout.decode("utf-8", "replace")
    return " ".join(
        each.strip()[:140] for each in shown.splitlines() if f"{APP}/u0" in each and each.lstrip().startswith("Proc #")
    )[:300]


def go_to_background(phone: Phone, what: str) -> None:
    """Sends the application to the background as the Home button does, and waits until the system's
    resumed activity is another one."""
    hide_keyboard(phone)
    phone.run("shell", "input", "keyevent", "KEYCODE_HOME")
    end = time.monotonic() + BACKGROUND_WAIT
    while time.monotonic() < end:
        if not application_is_resumed(phone):
            return
        time.sleep(0.5)
    phone.give_up(f"the application did not go to the background ({what})")


def come_back(phone: Phone, what: str) -> None:
    """Brings the application to the front as the launcher does: the main intent of its launcher
    activity, which resumes the task the application is in and starts one only when there is none."""
    phone.run(
        "shell", "am", "start", "-a", "android.intent.action.MAIN", "-c", "android.intent.category.LAUNCHER", "-n", f"{APP}/.MainActivity"
    )
    end = time.monotonic() + 60
    while time.monotonic() < end:
        if application_is_resumed(phone):
            return
        time.sleep(0.5)
    phone.give_up(f"the application did not come back to the front ({what})")


def shows(nodes: list[dict], text: str) -> bool:
    return any(each["label"] == text for each in nodes)


def send_is_enabled(nodes: list[dict]) -> bool:
    return any(each["label"] == "Send" and each["enabled"] for each in nodes)


def open_a_session_holding(phone: Phone, number: int, text: str, limit: Limit | None = None, after: str = "") -> None:
    """Opens the session `number` from the list and waits for its composer, which holds `text` when
    the session has a draft and its prompt when it has none. Under a `limit` each wait is cut to what is left of
    it, and `after` says what the session is opened after, in the words of a failure."""

    def within(what: str, seconds: float) -> float:
        return seconds if limit is None else limit.cap(phone, what, seconds)

    row = f"session {number} in the list{after}"
    tap_the_row(phone, number, None, row, within(row, 90))
    composer = f"the composer{after}"
    phone.wait(lambda each: each in ("Message this session", text), composer, within(composer, 60))


def type_the_draft(phone: Phone, text: str) -> None:
    """Types `text` in the open session's composer, and puts the keyboard away."""
    phone.wait(lambda each: each in ("Message this session", text), "the composer", 30)
    for _ in range(3):
        phone.tap(composer_of(phone))
        phone.run("shell", "input", "text", text.replace(" ", "%s"))
        end = time.monotonic() + 10
        while time.monotonic() < end and phone.find(lambda each: each == text) is None:
            time.sleep(0.5)
        if phone.find(lambda each: each == text) is not None:
            break
    else:
        phone.give_up("the composer did not take the draft")
    hide_keyboard(phone)
    phone.wait_screen(lambda nodes: shows(nodes, text), "the composer to hold the draft", 30)


def host_recorded(directory: Path, session: str, kept: str, expected: str, what: str) -> None:
    """Asks the host what each agent was sent and keeps its answer under `kept` for the script; the
    answer must be `expected`."""
    ask_about(directory, "received", session)
    got = keep(directory, f"received-{session.replace(':', '-')}.txt", kept)
    if got != expected:
        raise SystemExit(f"{what}: the host recorded {got!r}, expected {expected!r}")


def reconnect(adb: str, serial: str, directory: Path, shots: Path, port: str) -> None:
    phone = Phone(adb, serial, shots)
    shots.mkdir(parents=True, exist_ok=True)
    try:
        reconnect_steps(phone, directory, port)
    finally:
        # Whatever the steps reached, the radios are put back (the script's exit trap does it too).
        restore_network(phone)


def reconnect_steps(phone: Phone, directory: Path, port: str) -> None:
    start_from_known_networks(phone)
    phone.run("shell", "am", "start", "-n", f"{APP}/.MainActivity")
    wait_for_first_launch(phone)
    touch(directory, "go-direct")
    pair_by_scan(phone, directory, "direct", port, "first", ("host-value.txt", "approve"), "Scan code", entry=FIRST_LAUNCH_TITLE)
    wait_for_file(directory, "done-direct")
    finish_first_launch(phone)

    # The host's second session is sent a message, so that its agent's record shows what the first session's
    # agent was sent: nothing, until the draft is sent.
    start_on(phone, "Sessions")
    rows_listed(phone, [1, 2], "the host's two sessions")
    open_a_session(phone, 2)
    write_and_send(phone, PRIMING)
    leave_session(phone)
    primed = f"h1s1=0 h1s2=1 h2s1=0 target=h1s2 text={PRIMING}"
    host_recorded(directory, "1:2", "received-1-2-primed.txt", primed, "the second session's message")

    # The draft is written in the first session.
    open_a_session_holding(phone, 1, DRAFT)
    type_the_draft(phone, DRAFT)
    phone.shot("reconnect-draft-written")

    # (a) The application goes to the background and comes back.
    pid = application_pid(phone)
    if not pid:
        phone.give_up("the application has no process before it goes to the background")
    go_to_background(phone, "the first time")
    time.sleep(AWAY_SECONDS)
    away = process_state(phone)
    phone.shot("reconnect-in-background")
    come_back(phone, "the first time")
    phone.wait_screen(lambda nodes: shows(nodes, DRAFT) and send_is_enabled(nodes), "the draft and an enabled Send after the return", 60)
    if application_pid(phone) != pid:
        phone.give_up(f"the application's process is not the one that went to the background ({pid} before, {application_pid(phone)} after)")
    phone.shot("reconnect-back-from-background")
    host_recorded(directory, "1:2", "received-1-2-background.txt", primed, "after the return from the background")
    print(f"PAIRING-NOTE the process {pid} was in the background {AWAY_SECONDS} s; its state there: {away or 'not listed'}", flush=True)
    say("a draft was kept when the application went to the background and came back, Send was enabled and the host's agent was sent nothing")

    # (b) The system ends the backgrounded process, and the application starts afresh.
    go_to_background(phone, "the second time")
    time.sleep(AWAY_SECONDS)
    before = application_pid(phone)
    phone.run("shell", "am", "kill", APP)
    end = time.monotonic() + KILL_WAIT
    while time.monotonic() < end and application_pid(phone):
        time.sleep(0.5)
    if application_pid(phone):
        phone.give_up(f"the process {before} of the backgrounded application was not ended")
    phone.shot("reconnect-process-ended")
    come_back(phone, "after the process was ended")
    phone.wait(lambda each: each.startswith("Sessions"), "the shell's tabs after the fresh start", 90)
    after = application_pid(phone)
    if not after or after == before:
        phone.give_up(f"the fresh start has no new process ({before} before, {after or 'none'} after)")
    open_tab(phone, "Sessions")
    open_a_session_holding(phone, 1, DRAFT)
    phone.wait_screen(lambda nodes: shows(nodes, DRAFT) and send_is_enabled(nodes), "the draft and an enabled Send after the fresh start", 60)
    phone.shot("reconnect-after-fresh-start")
    host_recorded(directory, "1:2", "received-1-2-killed.txt", primed, "after the fresh start")
    print(f"PAIRING-NOTE the process {before} was ended by the system's activity manager; the fresh start is process {after}", flush=True)
    say("a draft was kept when the backgrounded process was ended and the application started afresh, and the host's agent was sent nothing")

    after_cellular = reconnect_wifi_change(phone, directory)
    reconnect_network(phone, directory, after_cellular)


def set_network(phone: Phone, lost: bool) -> subprocess.CompletedProcess:
    """Takes all of the phone's networks away, or gives them back, through the system's airplane mode: the emulator's
    phone really loses its network and gets new ones back. Returns the command's result."""
    return phone.run("shell", "cmd", "connectivity", "airplane-mode", "enable" if lost else "disable")


def command_failed(answer: subprocess.CompletedProcess) -> str:
    """What a command that did not end well said, or nothing when it ended with 0."""
    if answer.returncode == 0:
        return ""
    said = (answer.stdout + answer.stderr).decode("utf-8", "replace").strip()
    return f"ended with {answer.returncode}{': ' + said[:200] if said else ''}"


def lose_networks(phone: Phone) -> tuple[str, bool]:
    """Takes the phone's networks away and sees that they are gone: no connected network and no default network. The
    leg makes the loss itself and does not rest on what an earlier run left in the image: airplane mode first (the
    command must end with 0), and when a network is still there after AIRPLANE_ALONE_WAIT seconds, the Wi-Fi radio and
    the mobile data are switched off by their own commands (each ends with 0); whatever is still there after
    NETWORKS_GONE_WAIT seconds ends the run. A read of the networks that fails or prints nothing is no sighting of their
    loss: the poll goes on, and the run ends with a sentence of its own when no read showed them gone. Returns what was
    seen, for the check's line, and whether the radios were switched off by their own commands (the return then
    switches them on)."""
    stays_up = os.environ.get("KR_PAIRING_FAULT") == "networks-stay-up"
    if stays_up:
        print("PAIRING-NOTE KR_PAIRING_FAULT=networks-stay-up: neither airplane mode nor the radios are switched, to show how the leg stops", flush=True)
    else:
        failed = command_failed(set_network(phone, lost=True))
        if failed:
            phone.give_up(f"airplane mode was not switched on: the command {failed}")
    asked = time.monotonic()
    radios_off = False
    kinds: set[str] = set()
    default = "none"
    unread = "no read was made"
    while time.monotonic() - asked < NETWORKS_GONE_WAIT:
        try:
            kinds, default = networks_now(phone)
            unread = ""
        except NotObserved as why:
            # A read that failed is no sighting of the loss: the poll goes on, and only a read that shows it counts.
            unread = str(why)
        if not unread:
            if not kinds and default == "none":
                how = "after airplane mode and the Wi-Fi and mobile data radios were switched off" if radios_off else "after airplane mode was switched on"
                seen = f"no connected network and no default network {time.monotonic() - asked:.0f} s {how}"
                print(f"PAIRING-NOTE {time.strftime('%H:%M:%S')} {seen}", flush=True)
                return seen, radios_off
            if not stays_up and not radios_off and time.monotonic() - asked >= AIRPLANE_ALONE_WAIT:
                print(f"PAIRING-NOTE airplane mode left the networks {sorted(kinds)} up for {AIRPLANE_ALONE_WAIT} s; the Wi-Fi radio and the mobile data are switched off by their own commands", flush=True)
                for command in (("svc", "wifi", "disable"), ("svc", "data", "disable")):
                    failed = command_failed(phone.run("shell", *command))
                    if failed:
                        phone.give_up(f"{' '.join(command)} was not accepted: the command {failed}")
                radios_off = True
        time.sleep(1)
    if unread:
        phone.give_up(f"the phone's networks could not be read in {NETWORKS_GONE_WAIT} s after airplane mode was switched on, so no loss was seen: {unread}")
    phone.give_up(
        f"the phone still holds networks {sorted(kinds)} (default {default}) "
        f"{NETWORKS_GONE_WAIT} s after airplane mode was switched on{' and the radios were switched off' if radios_off else ''}"
    )
    return "", radios_off


class NotObserved(Exception):
    """The phone's networks could not be read. A read that failed, or printed nothing the leg can use, says nothing about
    the networks and is never taken for "no network"."""


DEFAULT_NETWORK_LINE = re.compile(r"Active default network: (\d+|none)\b")


def read_connectivity(phone: Phone) -> str:
    """What the system's connectivity service says. The command must end with 0 and its output must hold the line for the
    default network (`Active default network: none` when the phone has none); anything else is NotObserved."""
    answer = phone.run("shell", "dumpsys", "connectivity")
    failed = command_failed(answer)
    if failed:
        raise NotObserved(f"the command {failed}")
    text = answer.stdout.decode("utf-8", "replace")
    if not text.strip():
        raise NotObserved("the command printed nothing")
    if not DEFAULT_NETWORK_LINE.search(text):
        raise NotObserved("the command's output has no line for the default network")
    return text


def observed(phone: Phone, reader, when: str):
    """What `reader` reads of the phone's networks, or the end of the run when they could not be read."""
    try:
        return reader(phone)
    except NotObserved as why:
        phone.give_up(f"the phone's networks could not be read {when}: {why}")


def networks_now(phone: Phone) -> tuple[set[str], str]:
    """The kinds of the networks that are connected and the number of the default network (`none`), or NotObserved."""
    return connected_kinds(phone), default_network(phone)[0]


def default_network(phone: Phone) -> tuple[str, str]:
    """The number and the kind (`WIFI`, `MOBILE`) of the phone's default network, or `none`: the system gives a
    network a new number each time the phone gets one back. NotObserved when the read failed."""
    text = read_connectivity(phone)
    number = DEFAULT_NETWORK_LINE.search(text).group(1)
    if number == "none":
        return "none", "none"
    kind = re.search(r"NetworkAgentInfo\{network\{" + number + r"\}.*?ni\{([A-Z]+)", text)
    return number, kind.group(1) if kind else "unknown"


def wait_for_default_kind(phone: Phone, kind: str, what: str, timeout: float) -> str:
    """Waits until the phone's default network is of `kind` and returns its number."""
    end = time.monotonic() + timeout
    seen, unread = ("none", "none"), ""
    while time.monotonic() < end:
        try:
            number, found = default_network(phone)
            seen, unread = (number, found), ""
            if found == kind:
                return number
        except NotObserved as why:
            unread = str(why)
        time.sleep(1)
    phone.give_up(f"{what}: " + (f"the phone's networks could not be read: {unread}" if unread else f"the phone's default network is {seen}, not a {kind} one"))
    return ""


def connected_kinds(phone: Phone) -> set[str]:
    """The kinds (`WIFI`, `MOBILE`) of the networks the phone holds that are connected. NotObserved when the read failed."""
    text = read_connectivity(phone)
    return set(re.findall(r"ni\{([A-Z]+)(?:\[[^\]]*\])? CONNECTED", text))


def start_from_known_networks(phone: Phone) -> None:
    """Starts from the networks a new phone has: airplane mode off, the Wi-Fi radio and the mobile data on, and both
    networks connected. The emulator's settings outlive a run, so a run that came before on the same device may have
    left its mobile data off; this leg sets its own start rather than read the last one's."""
    phone.run("shell", "cmd", "connectivity", "airplane-mode", "disable")
    phone.run("shell", "svc", "wifi", "enable")
    phone.run("shell", "svc", "data", "enable")
    end = time.monotonic() + 120
    held, unread = set(), ""
    while time.monotonic() < end:
        try:
            held, unread = connected_kinds(phone), ""
            if held >= {"WIFI", "MOBILE"}:
                return
        except NotObserved as why:
            unread = str(why)
        time.sleep(2)
    phone.give_up(f"the phone's networks could not be read: {unread}" if unread else f"the phone has not both of its networks (connected: {sorted(held)})")


def restore_network(phone: Phone) -> None:
    """Gives the networks back, unless the run is asked to leave the path down (`KR_PAIRING_FAULT=path-stays-down`,
    which shows what the leg says when the phone never gets its path back: the script's exit trap still gives the
    networks back when the run ends)."""
    if os.environ.get("KR_PAIRING_FAULT") == "path-stays-down":
        return
    # Airplane mode is switched off first: Wi-Fi switched on while it is on is a setting that the image keeps, and it then
    # keeps its Wi-Fi network up in a later run's airplane mode.
    set_network(phone, lost=False)
    phone.run("shell", "svc", "wifi", "enable")
    phone.run("shell", "svc", "data", "enable")


HEADER_OFFLINE = "Offline"


PAGE_WORDS = re.compile(r"contact|network changed|draft kept|reaching|offline", re.IGNORECASE)


def page_words(nodes: list[dict]) -> list[str]:
    """The words on the screen that speak of the host, the network and the kept draft, each once: the top line of the
    session, the composer's line and the banner of the change."""
    return sorted({each["label"] for each in nodes if PAGE_WORDS.search(each["label"])})


# The words the session's card shows for the state of the last send (`describeState` in `receipts.ts`).
CARD_STATES = (
    "Queued on this device",
    "Sent, waiting for the host",
    "Applied",
    "Refused by the host",
    "Rejected",
    "Not taken for now",
    "Outcome unknown",
)


def card_words(nodes: list[dict]) -> list[str]:
    """The words the session's card shows about the last send, each once: the badge's state word and the line that says
    the send was made under an earlier opening of the session. The card shows no message of the host beside them
    (`lastState` in `MobileSession.tsx` is the badge and that line), so the reason of a refusal or of an unknown outcome
    is not on the screen."""
    return sorted({each["label"] for each in nodes if each["label"] in CARD_STATES or each["label"].startswith("Sent under an earlier opening")})


def watch_screen(phone: Phone, since: float, timeout: float, holds, what: str, samples: "PhoneSamples | CardSamples | None" = None) -> bool:
    """Polls the screen until `holds` is true of it or `timeout` seconds have passed, and prints each change of what
    the line at the top of the session, the composer's line about the host, Send, the page's other words about the
    host, the network and the kept draft, and the card's state words show, with the time of day, the time in seconds
    since the epoch and the seconds since `since` (the moment of `what`). Takes the samples when they are due
    (`samples`). Returns whether `holds` came true."""
    end = time.monotonic() + timeout
    last = None
    while time.monotonic() < end:
        if samples is not None:
            samples.poll()
        nodes = phone.screen()
        words = page_words(nodes)
        card = card_words(nodes)
        seen = (shows(nodes, HEADER_OFFLINE), shows(nodes, LOST_CONTACT), send_is_enabled(nodes), words, card)
        if seen != last:
            print(
                f"PAIRING-NOTE {time.strftime('%H:%M:%S')} epoch {time.time():.3f} ({time.monotonic() - since:.0f} s after {what}): "
                f"the top line '{HEADER_OFFLINE}' is {'shown' if seen[0] else 'not shown'}, "
                f"the composer's line '{LOST_CONTACT}' is {'shown' if seen[1] else 'not shown'}, "
                f"Send is {'enabled' if seen[2] else 'disabled'}; the page's words about the host: {words}; the card's words: {card}",
                flush=True,
            )
            last = seen
        if holds(nodes):
            return True
        time.sleep(0.4)
    if samples is not None:
        samples.poll()
    return False


def socket_address(hexed: str) -> str:
    """An address and port as `/proc/net/udp` and `/proc/net/udp6` write them (the address as little-endian words, the
    port in hexadecimal), in the form a person reads."""
    address, _, port = hexed.partition(":")
    if len(address) == 8:
        shown = ".".join(str(int(address[each : each + 2], 16)) for each in (6, 4, 2, 0))
    else:
        raw = b"".join(bytes.fromhex(address[each : each + 8])[::-1] for each in range(0, 32, 8))
        parsed = ipaddress.IPv6Address(raw)
        shown = f"[{parsed.ipv4_mapped or parsed.compressed}]"
    return f"{shown}:{int(port, 16)}"


# The seconds after the release of the host's answer at which the session's card is read.
CARD_MARKS = (0, 5, 15, 60)


class CardSamples:
    """Reads the session's screen at fixed seconds after `since` (CARD_MARKS) and prints the card's words and the page's
    words about the host with the time of each reading, as `PhoneSamples` does for the phone."""

    def __init__(self, phone: Phone, since: float, what: str):
        self.phone, self.since, self.what, self.taken = phone, since, what, 0

    def poll(self) -> None:
        """Takes each sample whose time has come."""
        while self.taken < len(CARD_MARKS) and time.monotonic() - self.since >= CARD_MARKS[self.taken]:
            self.take(CARD_MARKS[self.taken])
            self.taken += 1

    def take(self, mark: int) -> None:
        stamp = f"{time.strftime('%H:%M:%S')} epoch {time.time():.3f} ({time.monotonic() - self.since:.0f} s after {self.what}, card sample at {mark} s)"
        nodes = self.phone.screen()
        print(f"PAIRING-NOTE {stamp}: the card's words: {card_words(nodes)}; the page's words about the host: {page_words(nodes)}", flush=True)


class PhoneSamples:
    """Reads the phone at fixed seconds after a change of its network (SAMPLE_MARKS, counted from `since`) and prints
    each reading as notes: the networks the connectivity service holds and which is the default, which way the system
    routes the host's address, the interfaces' addresses, and the UDP sockets the application holds, with their local
    and remote addresses and their queues. A command that fails or does not answer is printed as failed: a sample is
    evidence and never ends the run."""

    def __init__(self, phone: Phone, since: float, what: str):
        self.phone, self.since, self.what, self.taken, self.uid = phone, since, what, 0, ""

    def poll(self) -> None:
        """Takes each sample whose time has come."""
        while self.taken < len(SAMPLE_MARKS) and time.monotonic() - self.since >= SAMPLE_MARKS[self.taken]:
            self.take(SAMPLE_MARKS[self.taken])
            self.taken += 1

    def read(self, *command: str) -> str:
        try:
            answer = self.phone.run("shell", *command, timeout=20)
        except subprocess.TimeoutExpired:
            return "failed: it did not answer in 20 s"
        said = answer.stdout.decode("utf-8", "replace").strip()
        if answer.returncode != 0:
            return f"failed ({answer.returncode}): {(said or answer.stderr.decode('utf-8', 'replace').strip())[:200]}"
        return said

    def application_uid(self) -> str:
        if not self.uid:
            found = re.search(rf"package:{re.escape(APP)} uid:(\d+)", self.read("pm", "list", "packages", "-U", APP))
            self.uid = found.group(1) if found else ""
        return self.uid

    def take(self, mark: int) -> None:
        stamp = f"{time.strftime('%H:%M:%S')} epoch {time.time():.3f} ({time.monotonic() - self.since:.0f} s after {self.what}, sample at {mark} s)"
        connectivity = self.read("dumpsys", "connectivity")
        default = re.search(r"Active default network: (\d+)", connectivity)
        held: dict[str, str] = {}
        for line in connectivity.splitlines():
            found = re.search(r"NetworkAgentInfo\{network\{(\d+)\}.*?ni\{([A-Z]+)(?:\[[^\]]*\])? ([A-Z]+)", line)
            if found:
                held[found.group(1)] = f"{found.group(2)} {found.group(3)}{' validated' if 'IS_VALIDATED' in line else ''}"
        networks = ", ".join(f"{number}: {state}" for number, state in sorted(held.items())) or (connectivity if connectivity.startswith("failed") else "none")
        print(f"PAIRING-NOTE {stamp} phone sample: default network {default.group(1) if default else 'none'}; networks held: {networks}", flush=True)
        uid = self.application_uid()
        route = self.read("ip", "route", "get", HOST_ADDRESS).replace("\n", " ")[:240]
        owned = self.read("ip", "route", "get", HOST_ADDRESS, "uid", uid).replace("\n", " ")[:240] if uid else "the application's uid is not known"
        addresses = self.read("ip", "-o", "-4", "addr", "show").replace("\n", "; ")
        print(f"PAIRING-NOTE {stamp} phone sample: route to {HOST_ADDRESS}: {route}; as the application (uid {uid or '?'}): {owned}", flush=True)
        print(f"PAIRING-NOTE {stamp} phone sample: interface addresses: {addresses[:400]}", flush=True)
        sockets = self.read("cat", "/proc/net/udp", "/proc/net/udp6")
        if sockets.startswith("failed"):
            print(f"PAIRING-NOTE {stamp} phone sample: the application's UDP sockets could not be read: {sockets}", flush=True)
            return
        mine = []
        for line in sockets.splitlines():
            fields = line.split()
            if uid and len(fields) > 7 and fields[7] == uid and ":" in fields[1] and ":" in fields[2]:
                try:
                    mine.append(f"{socket_address(fields[1])} to {socket_address(fields[2])} queues {fields[4]}")
                except ValueError:
                    mine.append(f"a socket line that could not be read: {line.strip()[:80]}")
        print(f"PAIRING-NOTE {stamp} phone sample: the application's UDP sockets ({len(mine)}): {'; '.join(mine[:12])}", flush=True)


def stays_in_contact(nodes: list[dict]) -> bool:
    """Whether the screen holds the draft with Send enabled and without the words for a lost host."""
    return shows(nodes, DRAFT) and send_is_enabled(nodes) and not shows(nodes, LOST_CONTACT)


def reconnect_wifi_change(phone: Phone, directory: Path) -> str:
    """(c1) The phone changes from its Wi-Fi network to the cellular path and back: the emulator's phone joins its
    Wi-Fi network a few seconds after it boots, so the Wi-Fi radio is switched off while that network is the default
    one, and the host, still reached at 10.0.2.2, is sent a message through the cellular path. Returns what the
    host's record of the first host reads after that message."""
    wifi = wait_for_default_kind(phone, "WIFI", "the phone to be on its Wi-Fi network", NETWORK_WAIT)
    phone.run("shell", "svc", "wifi", "disable")
    mobile = wait_for_default_kind(phone, "MOBILE", "the phone to change to the cellular path", 60)
    limit = Limit(RECOVERY_LIMIT)
    print(f"PAIRING-NOTE {time.strftime('%H:%M:%S')} epoch {time.time():.3f} the phone's default network changed from {wifi} (WIFI) to {mobile} (MOBILE) when its Wi-Fi radio was switched off", flush=True)
    what = "the change to the cellular path"
    samples = PhoneSamples(phone, limit.started, what)
    said = watch_screen(phone, limit.started, 20, lambda nodes: shows(nodes, LOST_CONTACT), what, samples)
    print(f"PAIRING-NOTE after the change to the cellular path the phone {'said' if said else 'did not say'} within 20 s that the host was out of contact", flush=True)
    cellular = bind_again(phone, limit, stays_in_contact, what, "reconnect-on-cellular-not-bound", samples)
    phone.shot("reconnect-on-cellular")
    leave_session(phone)
    open_a_session(phone, 2)
    write_and_send(phone, SECOND)
    leave_session(phone)
    after = f"h1s1=0 h1s2=2 h2s1=0 target=h1s2 text={SECOND}"
    host_recorded(directory, "1:2", "received-1-2-cellular.txt", after, "after the message sent through the cellular path")
    open_a_session_holding(phone, 1, DRAFT)
    phone.wait_screen(stays_in_contact, "the draft and an enabled Send after the message sent through the cellular path", 60)
    # The message went through the cellular path: it is still the phone's default network when the host's record shows it.
    path_now = observed(phone, default_network, "after the host recorded the message sent through the cellular path")[1]
    if path_now != "MOBILE":
        phone.give_up(f"the phone's default network is a {path_now} one after the host recorded the message sent through the cellular path")
    say(f"the phone changed from its Wi-Fi network to the cellular path, kept the draft with Send enabled, and the host was sent a message through the cellular path detail={cellular}")
    phone.run("shell", "svc", "wifi", "enable")
    again = wait_for_default_kind(phone, "WIFI", "the phone to be on its Wi-Fi network again", NETWORK_WAIT)
    limit = Limit(RECOVERY_LIMIT)
    print(f"PAIRING-NOTE {time.strftime('%H:%M:%S')} the phone's default network changed from {mobile} (MOBILE) to {again} (WIFI) when its Wi-Fi radio was switched on", flush=True)
    back = bind_again(phone, limit, stays_in_contact, "the change back to Wi-Fi", "reconnect-back-on-wifi-not-bound")
    phone.shot("reconnect-back-on-wifi")
    say(f"the phone changed back to its Wi-Fi network, kept the draft and Send was still enabled detail={back}")
    return after


def bind_again(phone: Phone, limit: Limit, bound, what: str, shot: str, samples: "PhoneSamples | None" = None) -> str:
    """Waits for the draft to be bound again after `what`, as a person would: it stands where it is for IN_PLACE_WAIT
    seconds, then the person leaves the session and opens it again. The whole is held to `limit`: each wait is cut to
    what is left of it, and a success that came after it is refused. Every change of what the page says is printed with
    its time, in the session opened again as well, and the phone's samples are taken when they are due (`samples`).
    Returns how the draft was bound, in words for the check's line."""
    after = f"after {what}"
    how = "in place"
    in_place = limit.cap(phone, f"the draft to be bound again {after}", IN_PLACE_WAIT)
    if not watch_screen(phone, limit.started, in_place, bound, what, samples):
        phone.shot(shot)
        print(f"PAIRING-NOTE the draft was not bound again within {in_place:.0f} s where it stood {after}; the session was left and opened again", flush=True)
        leave_session(phone, limit.cap(phone, f"the session to be left {after}", 30))
        open_a_session_holding(phone, 1, DRAFT, limit, f" {after}")
        how = "after the session was reopened"
    wanted = f"the draft to be bound again {after}, within the {limit.seconds:.0f} s limit"
    if not watch_screen(phone, limit.started, limit.cap(phone, wanted, limit.left()), bound, what, samples):
        phone.give_up(f"timed out waiting for {wanted}")
    limit.refuse_late(phone, f"the draft was bound again {after}")
    print(f"PAIRING-NOTE the draft was bound {how} {limit.elapsed():.0f} s {after}", flush=True)
    return f"bound {how} {limit.elapsed():.0f} s {after} (limit {limit.seconds:.0f} s)"


def send_with_the_answer_held(phone: Phone, directory: Path) -> float:
    """Presses Send while the host's agent holds its answer: the host has the draft (`sent-first.txt`), the phone
    must not say "Applied" while the answer is held, and must say it once the answer is released. The hold is measured
    from the press to the release, with the wait for the host, the readings of the screen and the picture inside it,
    and the leg stops when it was longer than HELD_LIMIT. Returns the hold in seconds."""
    send = phone.wait(lambda each: each.lower() == "send", "the Send button", 30)
    pressed = time.monotonic()
    watch_ends = pressed + HELD_LIMIT - HELD_PICTURE
    phone.tap(send)
    touch(directory, "go-sent")
    while not (directory / "sent-first.txt").exists():
        if time.monotonic() > watch_ends:
            phone.give_up(
                f"the host had not taken the draft {time.monotonic() - pressed:.1f} s after the press of Send, "
                f"which leaves no room for a hold of {HELD_LIMIT:.0f} s"
            )
        time.sleep(0.25)
    composers_read = 0
    slowest = 0.0
    # A reading of the screen is started only when the slowest one so far ends before the picture is due.
    while time.monotonic() + slowest < watch_ends:
        began = time.monotonic()
        nodes = phone.screen()
        slowest = max(slowest, time.monotonic() - began)
        if shows(nodes, "Applied"):
            phone.give_up("the phone says an action was applied while the host's answer was held")
        # A screen that shows nothing of the session is no evidence that "Applied" is absent.
        if any(each["class"] == "android.widget.EditText" or each["label"] == "Send" for each in nodes):
            composers_read += 1
        time.sleep(0.2)
    if composers_read < 1:
        phone.give_up("the session's screen could not be read while the host's answer was held")
    phone.shot("reconnect-answer-held")
    if os.environ.get("KR_PAIRING_FAULT") == "answer-stays-held":
        print("PAIRING-NOTE KR_PAIRING_FAULT=answer-stays-held: the host's answer is not released, to show how the leg stops", flush=True)
        held = time.monotonic() - pressed
    else:
        touch(directory, "go-release")
        held = time.monotonic() - pressed
        print(f"PAIRING-NOTE the host's answer was held {held:.1f} s from the press of Send to the release (limit {HELD_LIMIT:.0f} s)", flush=True)
        if held > HELD_LIMIT:
            phone.give_up(f"the host's answer was held {held:.1f} s from the press of Send to the release, longer than the {HELD_LIMIT:.0f} s limit of the hold")
    # From the release on the card's words are printed with their time, so that a state other than "Applied" is on record.
    released = time.monotonic()
    after = "the release of the host's answer"
    if not watch_screen(phone, released, 60, lambda nodes: shows(nodes, "Applied"), after, CardSamples(phone, released, after)):
        phone.give_up("timed out waiting for the phone to say the send is applied once the host's answer was released")
    return held


def reconnect_network(phone: Phone, directory: Path, recorded: str) -> None:
    # (c) The phone's networks go: the phone says it is out of contact, keeps the draft, cannot send it and
    # says nothing was applied.
    before_number, before_kind = observed(phone, default_network, "before the loss")
    gone, radios_off = lose_networks(phone)
    phone.wait(lambda each: each == LOST_CONTACT, "the words for a draft that lost its host", 90)
    kinds, default = observed(phone, networks_now, "when the phone said it lost its host")
    if kinds or default != "none":
        phone.give_up("the phone holds a network again while it says it lost its host")
    if composer_text(phone) != DRAFT:
        phone.give_up("the draft was changed when the phone lost its networks")
    send = phone.find(lambda each: each == "Send")
    if send is None or send["enabled"]:
        phone.give_up("a draft that lost its host can be sent")
    if phone.find(lambda each: each == "Applied") is not None:
        phone.give_up("the phone says an action was applied while it has no network")
    phone.shot("reconnect-networks-gone")
    say(f"with the phone's networks gone the phone said the host was out of contact, kept the draft, showed Send disabled and no Applied detail={gone}")

    # The networks come back: the draft is bound to its session again within 180 s, and is sent once.
    limit = Limit(RECOVERY_LIMIT)
    if os.environ.get("KR_PAIRING_FAULT") == "path-stays-down":
        print("PAIRING-NOTE KR_PAIRING_FAULT=path-stays-down: the networks are left off, to show how the leg stops", flush=True)
    else:
        failed = command_failed(set_network(phone, lost=False))
        if failed:
            phone.give_up(f"airplane mode was not switched off: the command {failed}")
        if radios_off:
            # Airplane mode is off first: a radio switched on while it is on is a setting the image keeps.
            for command in (("svc", "wifi", "enable"), ("svc", "data", "enable")):
                failed = command_failed(phone.run("shell", *command))
                if failed:
                    phone.give_up(f"{' '.join(command)} was not accepted: the command {failed}")
    bound = lambda nodes: not shows(nodes, LOST_CONTACT) and send_is_enabled(nodes)
    returned = bind_again(phone, limit, bound, "the networks' return", "reconnect-networks-back-not-bound")
    after_number, after_kind = observed(phone, default_network, "after the return")
    if after_kind in ("unknown", "none") or after_number == before_number:
        phone.give_up(f"the phone's default network was {before_number} ({before_kind}) before the loss and is {after_number} ({after_kind}) after the return: not a new one")
    print(f"PAIRING-NOTE the phone's default network was {before_number} ({before_kind}) before the loss and is {after_number} ({after_kind}) after the return", flush=True)
    say("the phone's networks came back as a new default network, not the one it lost")
    if composer_text(phone) != DRAFT:
        phone.give_up("the draft was changed while the phone had no network")
    phone.shot("reconnect-networks-back")
    # The host's agent holds its answer to the draft, so that "Applied" can only come once the answer is released.
    held = send_with_the_answer_held(phone, directory)
    phone.shot("reconnect-draft-sent")
    touch(directory, "go-counted")
    wait_for_file(directory, "sent-result.txt", 90)
    if read(directory, "sent-result.txt") != f"prompts=1 text={DRAFT}":
        raise SystemExit(f"the agent was not sent the draft once: {read(directory, 'sent-result.txt')}")
    host_recorded(directory, "1:2", "received-1-2-final.txt", recorded.replace("h1s1=0", "h1s1=1"), "after the draft was sent")
    say(f"the draft was bound again once the host was reachable, sent once, and Applied came only after the host answered detail={returned}; the host's answer was held {held:.1f} s (limit {HELD_LIMIT:.0f} s) with no Applied and then released")


# ---- The release build's verified TLS ----------------------------------------------------------


def a_code_no_host_holds() -> str:
    """Ten characters of the pairing alphabet that no host was given: a locator nobody reserved."""
    import secrets

    alphabet = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
    return "".join(secrets.choice(alphabet) for _ in range(10))


def start_pairing_screen(phone: Phone) -> None:
    """Starts the application afresh on a phone that holds no computer and opens the page that takes
    a typed code: the first launch's `Enter code`."""
    phone.run("shell", "am", "force-stop", APP)
    phone.run("shell", "am", "start", "-n", f"{APP}/.MainActivity")
    wait_for_first_launch(phone)
    phone.press("Enter code")
    phone.wait(lambda each: each == "Pair", "the button that starts an attempt", 30)


def not_run(reason: str) -> None:
    """Says that a step was not run, and why, in the line the calling script reads."""
    print(f"PAIRING-NOT-RUN {reason}", flush=True)


def type_into_field(phone: Phone, text: str, replacing: int = 0, holding: str = "") -> None:
    """Types `text` into the text field on the screen whose text starts with `holding` (the code
    field, empty or showing its placeholder, when it is blank), after taking out `replacing`
    characters."""
    fields = [node for node in phone.screen() if node["class"] == "android.widget.EditText"]
    field = next(
        (
            node
            for node in fields
            if node["label"].startswith(holding) and (holding or not node["label"].startswith("https://"))
        ),
        None,
    )
    if field is None:
        phone.give_up("the screen shows no such text field")
    phone.tap(field)
    if replacing:
        phone.run("shell", "input", "keyevent", "KEYCODE_MOVE_END")
        phone.run("shell", "input", "keyevent", *(["KEYCODE_DEL"] * replacing))
    phone.run("shell", "input", "text", text)
    # What the field holds is read back, and an input method's stray character taken out: the field's
    # text is what the application is told, and a run never depends on what it was meant to hold.
    for _ in range(3):
        time.sleep(0.8)
        held = next(
            (
                node["label"]
                for node in phone.screen()
                if node["class"] == "android.widget.EditText" and node["label"].startswith(text[:4])
            ),
            None,
        )
        if held == text:
            return
        if held is not None and held.startswith(text):
            phone.run("shell", "input", "keyevent", "KEYCODE_MOVE_END")
            phone.run("shell", "input", "keyevent", *(["KEYCODE_DEL"] * (len(held) - len(text))))
    phone.give_up(f"the field does not hold what was typed ({text})")


def one_attempt(phone: Phone, shot: str) -> str:
    """Sends one random code through the service the screen names, and says how it ended:
    `admitted` (no host answered for it), `not_pairing` (the origin does not offer pairing), or
    `unreachable` (the service could not be reached), or `none` when nothing came in time."""
    type_into_field(phone, a_code_no_host_holds())
    phone.run("shell", "input", "keyevent", "KEYCODE_ENTER")
    end = time.monotonic() + 180
    outcome = "none"
    while time.monotonic() < end:
        words = " | ".join(node["label"] for node in phone.screen() if node["label"])
        # The first launch's short sentences (`mobile/first-run/words.ts`); the long ones are behind Details.
        if "No computer answered for this code" in words:
            outcome = "admitted"
            break
        if "cannot pair a computer" in words:
            outcome = "not_pairing"
            break
        if "could not connect" in words:
            outcome = "unreachable"
            break
        time.sleep(1)
    phone.shot(shot)
    return outcome


def release(adb: str, serial: str, directory: Path, shots: Path, port: str, attempts: Path) -> None:
    """Drives the minified release build through the first launch's pairing page.

    The deployed room: one attempt with a code no host holds. The room admits a socket for any
    locator and gives an unknown one the shape of a known one, so the attempt ends the way an
    admitted attempt does, with the words for a code no host answered. A build that lost the
    platform verifier cannot get as far, and says the service could not be reached. The two
    sentences differ, so the screen decides it.

    The local server whose certificate the system does not trust, and a public origin, need a code
    that names that origin, which the calling script does not give: they print `PAIRING-NOT-RUN`.
    """
    phone = Phone(adb, serial, shots)
    shots.mkdir(parents=True, exist_ok=True)
    failed = False

    deployed = os.environ.get("KR_RELEASE_NO_DEPLOYED") != "1"
    if deployed:
        start_pairing_screen(phone)
        # An unpaired phone draws no row that names the service codes go through: the address is read
        # under Settings, Advanced, Pairing service, which only a phone with a paired computer opens.
        # The outcome below (a room that admits the attempt) is the proof that the built-in service
        # answered.
        not_run(
            f"the check that codes go through {DEPLOYED_HOST} before the attempt: an unpaired phone draws no "
            "service row, and the address is read under Settings, Advanced, Pairing service after a pairing"
        )
        attempts.parent.mkdir(parents=True, exist_ok=True)
        with attempts.open("a", encoding="utf-8") as record:
            record.write(f"attempt at the deployed service at {time.strftime('%Y-%m-%d %H:%M:%S %Z')} local time\n")
        say_plain(f"one attempt at the deployed service at {time.strftime('%H:%M:%S')} local time")
        outcome = one_attempt(phone, "release-deployed")
        with attempts.open("a", encoding="utf-8") as record:
            record.write(f"  outcome: {outcome}\n")
        if outcome == "admitted":
            print("RELEASE-TLS the application admitted the attempt at the deployed service", flush=True)
        else:
            failed = True
            print(f"RELEASE-TLS-FAILED the deployed service was not reached as an admitted attempt: {outcome}", flush=True)

    # A public origin the system trusts, as a positive control for the verifier, when one is named:
    # the product's own lookup with a random code, and no credential.
    public = os.environ.get("KR_RELEASE_PUBLIC_ORIGIN", "")
    if public:
        # The service is no longer changed from the first launch: a person who runs a service of their
        # own brings in a code that names it, and the phone asks `Use another pairing service?`. The
        # script gives the driver no such code (it holds only the port and the attempts file), so the
        # attempt is not run here.
        not_run(
            f"the attempt through {public}: it needs a code that names that origin, which the calling "
            "script does not give (e2e-android-release.sh, the `release` call)"
        )

    # The same for the local server whose certificate the system does not trust.
    not_run(
        f"the attempt at the local server on port {port}: it needs a code that names https://127.0.0.1:{port}, "
        "which the calling script does not give (e2e-android-release.sh, the `release` call)"
    )
    if failed:
        raise SystemExit(1)


def say_plain(text: str) -> None:
    print(f"RELEASE-TLS-NOTE {text}", flush=True)


def main() -> None:
    arguments = sys.argv[1:]
    if len(arguments) == 2 and arguments[0] == "aim":
        aim(arguments[1])
    elif len(arguments) == 6 and arguments[0] == "drive":
        drive(arguments[1], arguments[2], Path(arguments[3]), Path(arguments[4]), arguments[5])
    elif len(arguments) == 6 and arguments[0] == "issuer":
        issuer(arguments[1], arguments[2], Path(arguments[3]), Path(arguments[4]), arguments[5])
    elif len(arguments) == 6 and arguments[0] == "sessions":
        sessions(arguments[1], arguments[2], Path(arguments[3]), Path(arguments[4]), arguments[5])
    elif len(arguments) == 6 and arguments[0] == "files":
        files(arguments[1], arguments[2], Path(arguments[3]), Path(arguments[4]), arguments[5])
    elif len(arguments) == 6 and arguments[0] == "reconnect":
        reconnect(arguments[1], arguments[2], Path(arguments[3]), Path(arguments[4]), arguments[5])
    elif len(arguments) == 7 and arguments[0] == "release":
        release(arguments[1], arguments[2], Path(arguments[3]), Path(arguments[4]), arguments[5], Path(arguments[6]))
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main()
