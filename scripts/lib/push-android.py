#!/usr/bin/env python3
"""Drives the Android emulator's notification shade and the application's Attention screen, for
`scripts/e2e-push-device.sh android`.

Commands, each given the adb program, the emulator's serial and a screenshot directory:

  tap <words>
      Leaves the application on its Hosts screen in the background (`PUSH-ON-HOSTS`, after closing a
      sheet an earlier answer left open), opens the notification shade, taps the notification that
      shows those words and waits for the page's own heading to say Attention: the tap moved it
      there. The words are the host's generic alert, so a notification that carried any of the
      question's text would not be found. Prints `PUSH-TAPPED <what the screen shows>`.

  choose <words of the question> <Yes|No> [blind]
      On the Attention screen, opens the item that shows those words and chooses the answer, without
      sending it. Prints `PUSH-CHOSEN <what the screen shows>`.

  send [blind]
      Presses the button that sends the chosen answer and prints `PUSH-SENT <what the screen shows
      once the host has answered>`.

  observe
      Waits until the page says that the question was answered by someone else, with what the person
      had chosen, and offers nothing to send. Prints `PUSH-ENDED <what the screen shows>`.

  tap-empty <words>
      As `tap`, and then waits until the Attention screen says that no item there says that anything needs the person, with no
      waiting question and nothing to send. Prints `PUSH-TAPPED ...` and then `PUSH-EMPTY <what the
      screen shows>`.

  expired
      Waits until the page says that the question expired, with what the person had chosen, and
      offers nothing to send. Prints `PUSH-EXPIRED <what the screen shows>`.

  shade <words>
      Opens the notification shade, waits for the notification that shows those words, takes a picture
      of it and closes the shade again. Prints `PUSH-SHADE <what the screen shows>`.

The environment variable `KR_PUSH_SHOT_PREFIX`, when it is set, goes in front of every picture's name
and a hyphen, so that two steps that take a picture of the same screen keep both.

`blind` is for a sheet the application opens over the Attention screen, which the web view does not
always hand over to `uiautomator`: when the choice or the button is not on the screen, it is pressed
where the form draws it (`SHEET_CHOICES`, `SHEET_SEND`) and the run's own checks, the worker's
ledger and the page's words afterwards, say whether the answer was made.

It reads the application through `uiautomator`, which names the page's own buttons and texts, and
drives it with taps at the centre of what it names, as `pairing-android.py` does, whose `Phone` it
uses. It uses the Python standard library alone.
"""

import importlib.util
import os
import sys
import time
from pathlib import Path

_here = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("pairing_android", _here / "pairing-android.py")
_pairing = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_pairing)
Phone = _pairing.Phone


def texts(phone: Phone) -> str:
    """The labels the screen names, in one line."""
    return " | ".join(each["label"] for each in phone.screen() if each["label"])[:3000]


def seen_within(phone: Phone, wanted, seconds: float) -> dict | None:
    """The first node `wanted` accepts that the screen shows within `seconds`, or None."""
    end = time.monotonic() + seconds
    while True:
        node = phone.find(wanted)
        if node is not None or time.monotonic() >= end:
            return node
        time.sleep(0.4)


APPLICATION = "to.kala.reach"


def on_screen(nodes: list[dict], heading: str) -> bool:
    """Whether the screen's heading, the page's own title and not a tab's label, says `heading`."""
    return any(each["class"].endswith("TextView") and each["label"] == heading for each in nodes)


def leave_on_hosts(phone: Phone) -> None:
    """Brings the application to the front, shows its Computers place and leaves it there, in the
    background, as a person who has gone to another place and then away is. A tap on the
    notification is then shown to move the page to Needs you, and not to open on it by default."""
    phone.run("shell", "am", "start", "-n", f"{APPLICATION}/.MainActivity")
    # A sheet from an earlier question can still be open. It covers the tab bar, yet the web view
    # keeps the tab bar's buttons in the tree, and a tap at a covered button lands on the sheet (it
    # pressed "Open the session"). The sheet is closed as a person closes it, by its own control.
    close = seen_within(phone, lambda each: each == "Close item", 6)
    if close is not None:
        phone.tap(close)
        phone.wait_screen(
            lambda nodes: any(each["label"] == "Computers" for each in nodes)
            and not any(each["label"] == "Close item" for each in nodes),
            "the sheet over the screen to close",
            30,
        )
    tab = seen_within(phone, lambda each: each == "Computers", 10)
    if tab is None:
        # A sheet that has no such control is over the screen: the system's back key closes it.
        phone.run("shell", "input", "keyevent", "KEYCODE_BACK")
        tab = phone.wait(lambda each: each == "Computers", "the Computers tab", 60)
    phone.tap(tab)
    phone.wait_screen(lambda nodes: on_screen(nodes, "Computers"), "the Computers place", 45)
    phone.run("shell", "input", "keyevent", "KEYCODE_HOME")
    print("PUSH-ON-HOSTS the application was left on its Computers place", flush=True)


def tap_notification(phone: Phone, words: str) -> None:
    leave_on_hosts(phone)
    phone.run("shell", "cmd", "statusbar", "expand-notifications")
    node = phone.wait(lambda each: words in each, f"the notification that shows {words!r}", 45)
    phone.shot("notification")
    phone.tap(node)
    # The page is on the Needs you place because the tap moved it there: the heading is the page's.
    phone.wait_screen(lambda nodes: on_screen(nodes, "Needs you"), "the Needs you place the tap opens", 45)
    phone.shot("tapped")
    print(f"PUSH-TAPPED {texts(phone)}", flush=True)


# Where a question's form puts its choices and its button when the sheet over the Attention screen
# has just opened, on the emulator this script is run on (1080 by 2400 pixels at its normal font
# size). The sheet grows upward from the foot of the screen, so the form's lines above the choices
# do not move them. The web view does not always hand over the tree of a sheet that has just opened,
# and a sheet it has not handed over cannot be read, so the press is made at the place the form is
# drawn; the screen is read again afterwards, since the press changes the page.
SHEET_CHOICES = {"yes": (180, 1514), "no": (180, 1646)}
SHEET_SEND = (280, 1940)


def tap_at(phone: Phone, place: tuple[int, int]) -> None:
    phone.run("shell", "input", "tap", str(place[0]), str(place[1]))


def choose(phone: Phone, words: str, choice: str, blind: bool) -> None:
    # The item is a card whose Review control carries its words; Review opens the answer sheet.
    item = phone.wait(lambda each: words in each, f"the Needs you item that shows {words!r}", 60, nudging=True)
    phone.tap(item)
    wanted = lambda each: each.lower() == choice.lower()  # noqa: E731
    node = seen_within(phone, wanted, 8)
    if node is None and not blind:
        node = phone.wait(wanted, f"the {choice} choice", 60, nudging=True)
    if node is not None:
        phone.tap(node)
    else:
        print(f"PUSH-NOTE the sheet was not in the tree; {choice} was pressed where the form draws it", flush=True)
        tap_at(phone, SHEET_CHOICES[choice.lower()])
    # The page draws the choice after the press, so the picture waits for it.
    time.sleep(1.5)
    phone.shot("chosen")
    print(f"PUSH-CHOSEN {texts(phone)}", flush=True)


def send(phone: Phone, blind: bool) -> None:
    node = seen_within(phone, lambda each: each == "Send answer", 8)
    if node is None and not blind:
        node = phone.wait(lambda each: each == "Send answer", "the button that sends the answer", 60, nudging=True)
    if node is not None:
        phone.tap(node)
    else:
        print("PUSH-NOTE the sheet was not in the tree; Send answer was pressed where the form draws it", flush=True)
        tap_at(phone, SHEET_SEND)
    # The page decides on a completed press: a tap is a press and a release.
    # The answer is decided when the host has answered: the button goes, or the question is said to
    # be no longer waiting.
    phone.wait_screen(
        lambda nodes: not any(each["label"] == "Send answer" for each in nodes)
        or any(each["label"].startswith("No longer waiting") for each in nodes),
        "the page to say what became of the answer",
        45,
    )
    phone.shot("sent")
    # The page tells the person what became of the answer in a notice that stays a few seconds: the
    # screen is read until it holds those words, and the first read that does is what is printed.
    end = time.monotonic() + 8
    while True:
        labels = [each["label"] for each in phone.screen() if each["label"]]
        if (
            any(label.startswith("Your answer was recorded") or label.lower() == "no longer waiting" for label in labels)
            or time.monotonic() >= end
        ):
            break
        time.sleep(0.2)
    print(f"PUSH-SENT {' | '.join(labels)[:3000]}", flush=True)


def observe(phone: Phone) -> None:
    """Waits for the page to say that a question the person had chosen Yes to, and had not sent,
    was answered by someone else, and to offer nothing to send."""
    def said(nodes: list[dict]) -> bool:
        labels = [each["label"] for each in nodes]
        return (
            not any(label == "Send answer" for label in labels)
            and any(label.lower() == "no longer waiting" for label in labels)
            and any("answered by someone else" in label for label in labels)
            and any(label.startswith("You had chosen Yes") for label in labels)
        )

    phone.wait_screen(said, "the page to say the question was answered by someone else", 60, nudging=True)
    phone.shot("ended")
    print(f"PUSH-ENDED {texts(phone)}", flush=True)


def empty(phone: Phone) -> None:
    """Waits for the Needs you place to say that nothing needs the person: no waiting question card and
    nothing to send. The words are the page's own for an empty list."""
    def said(nodes: list[dict]) -> bool:
        labels = [each["label"] for each in nodes]
        return (
            any(label == "Nothing needs you." for label in labels)
            and not any("A question is waiting" in label for label in labels)
            and not any(label == "Send answer" for label in labels)
        )

    phone.wait_screen(said, "the Needs you place to say that nothing needs you", 60, nudging=True)
    phone.shot("empty")
    print(f"PUSH-EMPTY {texts(phone)}", flush=True)


def expired(phone: Phone) -> None:
    """Waits for the page to say that a question the person had chosen Yes to, and had not sent,
    expired, and to offer nothing to send."""
    def said(nodes: list[dict]) -> bool:
        labels = [each["label"] for each in nodes]
        return (
            not any(label == "Send answer" for label in labels)
            and any(label.lower() == "no longer waiting" for label in labels)
            and any(label.startswith("This question expired") for label in labels)
            and any(label.startswith("You had chosen Yes") for label in labels)
        )

    phone.wait_screen(said, "the page to say the question expired", 60, nudging=True)
    phone.shot("expired")
    print(f"PUSH-EXPIRED {texts(phone)}", flush=True)


def shade(phone: Phone, words: str) -> None:
    phone.run("shell", "cmd", "statusbar", "expand-notifications")
    phone.wait(lambda each: words in each, f"the notification that shows {words!r}", 45)
    phone.shot("shade")
    print(f"PUSH-SHADE {texts(phone)}", flush=True)
    phone.run("shell", "cmd", "statusbar", "collapse")


def main() -> None:
    arguments = sys.argv[1:]
    if len(arguments) >= 4 and arguments[0] in {"tap", "tap-empty", "choose", "send", "observe", "expired", "shade"}:
        phone = Phone(arguments[1], arguments[2], Path(arguments[3]))
        prefix = os.environ.get("KR_PUSH_SHOT_PREFIX", "")
        if prefix:
            take = phone.shot
            phone.shot = lambda name: take(f"{prefix}-{name}")
        if arguments[0] == "expired" and len(arguments) == 4:
            expired(phone)
            return
        if arguments[0] == "shade" and len(arguments) == 5:
            shade(phone, arguments[4])
            return
        if arguments[0] == "tap" and len(arguments) == 5:
            tap_notification(phone, arguments[4])
            return
        if arguments[0] == "tap-empty" and len(arguments) == 5:
            tap_notification(phone, arguments[4])
            empty(phone)
            return
        if arguments[0] == "observe" and len(arguments) == 4:
            observe(phone)
            return
        blind = arguments[-1] == "blind"
        if blind:
            arguments = arguments[:-1]
        if arguments[0] == "choose" and len(arguments) == 6:
            choose(phone, arguments[4], arguments[5], blind)
            return
        if arguments[0] == "send" and len(arguments) == 4:
            send(phone, blind)
            return
    raise SystemExit(__doc__)


if __name__ == "__main__":
    main()
