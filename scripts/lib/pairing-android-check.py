#!/usr/bin/env python3
"""Shows that the Android driver reads a service's address in the form the page exposes it in.

    python3 -I scripts/lib/pairing-android-check.py

The pairing screen draws an address as it is written and hides that from the accessibility tree,
which holds the address as words in its place (`ServiceAddress` in the companion's page): the
screen of the phone names "127 dot 0 dot 0 dot 1", never "127.0.0.1". The driver's waits for an
address therefore ask for the words, by the page's own rule.

The page's rule is `spokenAddress`, and its own cases hold it to a table of written addresses and
what is said for each (`apps/companion/test/service-address.test.ts`): a name, a name with a port, an
IPv4 address, and an IPv6 literal, each with or without a port. This holds the driver's rule to the
same table, read from that file, so that neither can change without the other.

It holds the steps that every leg leans on to the application's screens (the first launch that ends in the
application, the tab bar's three places, the way to the pairing flow of the Computers place), on a fake phone whose
pages are the ones the application draws. The way to a session is held to the same pages: the computer in use that the
Computers place shows, the cards that a computer's heading holds in the Sessions place, the card that is pressed, and
the session left only once the Sessions title is drawn.

It also runs the reconnection leg's loss and return (`reconnect_network`) against a fake phone on a clock the cases
move, so that the leg's own guards are held to account: the airplane-mode command's result and the phone's networks
being gone, the 180 s limit on the draft being bound again, and "Applied" staying away while the host's answer is held.
"""

import contextlib
import importlib.util
import io
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

# Loading the driver by path must leave no compiled copy beside it.
sys.dont_write_bytecode = True

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]

_spec = importlib.util.spec_from_file_location("pairing_android", HERE / "pairing-android.py")
pairing = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(pairing)


def table_in(source: str) -> dict[str, str]:
    """The addresses the page's cases say as words, as the page's test file writes them.

    A row is a line that opens with `[` at the table's indent. Every such row must be read as a pair
    of single-quoted strings, so a row written another way (a comment inside it, double quotes, a
    trailing comma) stops the run and is never dropped."""
    table = source[source.index("const SAID") : source.index("describe(")]
    pairs = re.findall(r"\[\s*'([^']*)',\s*'([^']*)'\s*\]", table)
    rows = len(re.findall(r"^  \[", table, flags=re.MULTILINE))
    if rows != len(pairs):
        raise SystemExit(f"the page's table has {rows} rows and {len(pairs)} were read as pairs of strings")
    return dict(pairs)


def pages_table() -> dict[str, str]:
    return table_in((ROOT / "apps" / "companion" / "test" / "service-address.test.ts").read_text(encoding="utf-8"))


class SpokenAddress(unittest.TestCase):
    def test_every_address_the_page_says_is_said_as_it_says_it(self):
        table = pages_table()
        # A table that was read as empty would pass for nothing: the four kinds are in it.
        for written in ("reach.kala.to", "sync.example.org:8443", "192.0.2.1", "[2001:db8::1]:8443", "::1"):
            self.assertIn(written, table)
        for written, said in table.items():
            with self.subTest(written=written):
                self.assertEqual(pairing.spoken_address(written), said)

    def test_the_addresses_the_release_leg_waits_for_are_the_words_the_phone_shows(self):
        # The Pairing service page of the settings, as `uiautomator` dumps it: the row "Pairing service",
        # then the address as words, then "Change", and no node that holds the address as written.
        self.assertEqual(pairing.spoken_address("127.0.0.1"), "127 dot 0 dot 0 dot 1")
        self.assertEqual(pairing.spoken_address(pairing.DEPLOYED_HOST), "reach dot kala dot to")


def node(label="", id="", cls="android.view.View", box=(0, 0, 10, 10)):
    """A node as `Phone.screen` reports it."""
    return {"label": label, "id": id, "class": cls, "box": list(box), "enabled": True, "focused": False}


class PickLeg(unittest.TestCase):
    """What the files leg reads of the system's own screens and tables, which have no identifiers on a
    picture and no stable words in any language: by structure and by the tables' own columns."""

    TABLE = (
        "Row: 0 _id=9, _display_name=Pictures, _size=NULL, media_type=NULL, relative_path=/\n"
        "Row: 1 _id=16, _display_name=IMG_20261021_150220.jpg, _size=0, media_type=1, relative_path=Pictures/\n"
        "Row: 2 _id=18, _display_name=Android, _size=4096, media_type=0, relative_path=/\n"
        "Row: 3 _id=20, _display_name=ui.xml, _size=7840, media_type=6, relative_path=/\n"
        "Row: 4 _id=29, _display_name=leg-test-picture.png, _size=27817, media_type=1, relative_path=Pictures/\n"
    )

    def test_the_media_table_is_read_by_its_columns(self):
        rows = pairing.library_rows(self.TABLE)
        self.assertEqual([each["id"] for each in rows], [9, 16, 18, 20, 29])
        self.assertEqual([each["media_type"] for each in rows], [None, 1, 0, 6, 1])
        self.assertEqual(rows[4]["name"], "leg-test-picture.png")
        self.assertEqual(rows[4]["size"], 27817)

    def test_an_output_that_is_not_the_table_is_never_read_as_an_empty_one(self):
        with self.assertRaises(SystemExit):
            pairing.library_rows("Error while accessing provider:media\n")
        with self.assertRaises(SystemExit):
            pairing.library_rows("Row: 0 _id=abc, _display_name=x, _size=1, media_type=1, relative_path=/\n")

    def test_only_the_rows_a_picker_lists_are_cleared(self):
        rows = pairing.library_rows(self.TABLE)
        # Images, audio, video and documents; the folders (no type, or type 0) are the system's own.
        self.assertEqual([each["id"] for each in pairing.library_rows_a_picker_lists(rows)], [16, 20, 29])

    def test_the_library_holds_only_the_legs_own_files_when_no_other_row_is_listed_by_a_picker(self):
        rows = pairing.library_rows(self.TABLE)
        others = pairing.library_rows_a_picker_lists(rows)
        self.assertEqual(
            [each["name"] for each in pairing.not_the_legs(others, ("leg-test-picture.png", "leg-test-file.txt"))],
            ["IMG_20261021_150220.jpg", "ui.xml"],
        )
        self.assertEqual(pairing.not_the_legs(others[-1:], ("leg-test-picture.png", "leg-test-file.txt")), [])

    def test_the_photo_pickers_pictures_are_the_square_tiles_that_have_a_description(self):
        nodes = [
            node("Photos", cls="android.widget.TextView", box=(0, 1100, 300, 1200)),
            node("Albums", cls="android.widget.TextView", box=(300, 1100, 600, 1200)),
            node("Photo taken on 27 Nov 2026, 23:00", box=(0, 1226, 358, 1584)),
            node("Photo taken on 26 Nov 2026, 23:00", box=(358, 1226, 716, 1584)),
            # Too small for a tile: an icon, a chip.
            node("Dismiss", box=(900, 1300, 960, 1360)),
            # A tile that has no description is not a picture of the library.
            node("", box=(716, 1226, 1074, 1584)),
            # A wide node, as a banner is.
            node("Choose a photo", box=(0, 200, 1080, 400)),
        ]
        tiles = pairing.picture_tiles(nodes)
        self.assertEqual([each["box"] for each in tiles], [[0, 1226, 358, 1584], [358, 1226, 716, 1584]])

    def test_the_photo_pickers_done_button_is_the_rightmost_button_of_the_selection_bar(self):
        button = "android.widget.Button"
        nodes = [
            node("Photos", cls="android.widget.TextView", box=(379, 723, 493, 776)),
            node("", cls=button, box=(347, 697, 525, 802)),
            node("Dismiss", cls="android.widget.TextView", box=(855, 1050, 985, 1103)),
            node("", cls=button, box=(823, 1024, 1017, 1129)),
            node("Photo taken on Nov 28, 2026 1:44 AM", box=(0, 1226, 358, 1584)),
            node("", cls=button, box=(79, 2086, 184, 2191)),
            node("", cls=button, box=(590, 2086, 782, 2191)),
            node("", cls=button, box=(803, 2086, 1012, 2191)),
            node("", box=(0, 0, 1080, 2400)),
        ]
        self.assertEqual(pairing.selection_done_button(nodes)["box"], [803, 2086, 1012, 2191])
        # Before anything is chosen the picker has no selection bar, and no button is taken for it.
        self.assertIsNone(pairing.selection_done_button(nodes[:5]))

    def test_the_file_pickers_rows_are_the_clickable_items_with_a_title(self):
        nodes = [
            node("Recent files", id="com.google.android.documentsui:id/header_title", cls="android.widget.TextView"),
            node("", id="com.google.android.documentsui:id/item_root", box=(0, 300, 540, 600)),
            node("leg-test-file.txt", id="com.google.android.documentsui:id/title", box=(10, 450, 500, 500)),
            node("", id="com.google.android.documentsui:id/item_root", box=(540, 300, 1080, 600)),
            node("leg-test-picture.png", id="com.google.android.documentsui:id/title", box=(550, 450, 1040, 500)),
            node("", id="com.google.android.documentsui:id/item_root", box=(0, 600, 540, 900)),
        ]
        rows = pairing.file_rows(nodes)
        self.assertEqual([(name, each["box"]) for name, each in rows], [
            ("leg-test-file.txt", [0, 300, 540, 600]),
            ("leg-test-picture.png", [540, 300, 1080, 600]),
        ])

    def test_a_card_whose_file_ended_without_being_added_is_told_from_one_in_progress(self):
        remove = "android.widget.Button"
        text = "android.widget.TextView"
        nodes = [
            # A card the page ended: the file's name and size, its words, and the plain Remove.
            node("29.png", cls=text, box=(89, 1164, 196, 1209)),
            node("27 KB", cls=text, box=(215, 1164, 307, 1209)),
            node("Cancelled.", cls=text, box=(89, 1233, 994, 1285)),
            node("Remove 29.png", cls=remove, box=(89, 1304, 273, 1432)),
            # A card still sending.
            node("note.txt", cls=text, box=(89, 1500, 250, 1545)),
            node("2 KB", cls=text, box=(260, 1500, 330, 1545)),
            node("Sending, 40%", cls=text, box=(89, 1570, 994, 1620)),
            node("Remove note.txt", cls=remove, box=(89, 1640, 273, 1700)),
            # A card added to the draft: its Remove names the draft, and it is not an ended card.
            node("done.txt", cls=text, box=(89, 1800, 250, 1845)),
            node("Added to this draft", cls=text, box=(89, 1870, 994, 1920)),
            node("Remove done.txt from this draft", cls=remove, box=(89, 1940, 273, 2000)),
        ]
        self.assertEqual(pairing.ended_cards(nodes), [("29.png", "Cancelled.")])

    def test_the_focused_window_is_read_from_the_systems_own_line(self):
        line = "  mCurrentFocus=Window{a1b2c3 u0 com.google.android.documentsui/com.android.documentsui.picker.PickActivity}"
        self.assertEqual(pairing.focus_of(line), "com.google.android.documentsui/com.android.documentsui.picker.PickActivity")
        self.assertEqual(pairing.focus_of("  mCurrentFocus=null"), "")


class FakePhone:
    """A device that answers `getprop` as told and records every call: what a guard must not reach is shown
    by what the record holds."""

    def __init__(self, properties: dict[str, str], serial: str = "emulator-5594"):
        self.properties, self.serial, self.calls = properties, serial, []

    def run(self, *arguments, **_):
        self.calls.append(arguments)
        answer = self.properties.get(arguments[-1], "") if arguments[:2] == ("shell", "getprop") else ""
        return subprocess.CompletedProcess(arguments, 0, stdout=answer.encode(), stderr=b"")


class FilesLegGuards(unittest.TestCase):
    """What the files leg checks before it changes a device's library, and before it says the library is its own."""

    FILES = {
        "picture": ("leg-test-picture.png", 27817, "digest-1"),
        "file": ("leg-test-file.txt", 1720, "digest-2"),
    }

    @staticmethod
    def row(name, size):
        return {"id": 1, "name": name, "size": size, "media_type": 1, "folder": "/"}

    def test_the_library_is_the_legs_only_when_both_files_are_listed_with_their_sizes(self):
        picture = self.row("leg-test-picture.png", 27817)
        file = self.row("leg-test-file.txt", 1720)
        self.assertTrue(pairing.library_is_the_legs([picture, file], self.FILES))
        self.assertTrue(pairing.library_is_the_legs([file, picture], self.FILES))
        # The picture alone is not the leg's two files.
        self.assertFalse(pairing.library_is_the_legs([picture], self.FILES))
        self.assertFalse(pairing.library_is_the_legs([file], self.FILES))
        self.assertFalse(pairing.library_is_the_legs([], self.FILES))
        # Nor are the two with another row, a file of the right name and the wrong size, or a name twice.
        self.assertFalse(pairing.library_is_the_legs([picture, file, self.row("ui.xml", 7840)], self.FILES))
        self.assertFalse(pairing.library_is_the_legs([picture, self.row("leg-test-file.txt", 0)], self.FILES))
        self.assertFalse(pairing.library_is_the_legs([picture, picture], self.FILES))

    def test_a_library_is_cleared_only_on_an_emulator_that_the_script_started_read_only(self):
        serial = "emulator-5594"
        # An emulator, and the script's mark names its serial: cleared.
        self.assertIsNone(pairing.refusal_to_clear(["1\n", ""], serial + "\n", serial))
        self.assertIsNone(pairing.refusal_to_clear(["", "1"], serial, serial))
        # A device that does not say it is an emulator is refused, whatever the mark says.
        for says in (["", ""], ["0", "0"], [" ", "2"]):
            self.assertIn("emulator", pairing.refusal_to_clear(says, serial, serial) or "")
        # An emulator that the script did not mark, or marked under another serial, is refused.
        for mark in ("", "emulator-5554\n"):
            self.assertIn("read-only", pairing.refusal_to_clear(["1", "1"], mark, serial) or "")

    def test_the_library_is_not_read_or_cleared_on_a_device_the_guard_refuses(self):
        with tempfile.TemporaryDirectory() as folder:
            run = Path(folder)
            (run / pairing.READ_ONLY_MARK).write_text("emulator-5594\n")
            # A phone: it answers neither property, so the script's mark is no reason to clear it. Then an
            # emulator that the script left no mark for.
            phone, emulator = FakePhone({}), FakePhone({"ro.boot.qemu": "1"})
            for device in (phone, emulator):
                if device is emulator:
                    (run / pairing.READ_ONLY_MARK).unlink()
                try:
                    pairing.put_the_legs_files_on(device, run / "pick", run / "shots", run)
                except SystemExit:
                    pass
                except Exception as went_on:
                    self.fail(f"{device.serial} was not refused: it went on to {went_on!r}")
                else:
                    self.fail(f"{device.serial} was not refused")
                self.assertTrue(device.calls)
                # Nothing but the two questions that the guard asks was put to the device.
                self.assertEqual({call[:2] for call in device.calls}, {("shell", "getprop")}, device.calls)


class PairedPicker(unittest.TestCase):
    """The attachment picker of a phone paired with a host that takes a file, with the camera refused for good."""

    @staticmethod
    def screen(**changes):
        nodes = {
            "Photo library": node("Photo library"),
            "Files": node("Files"),
            "notice": node("KalaReach cannot use the camera. Allow it in Settings, if this phone lets you, to take a photo."),
        }
        nodes.update(changes)
        return [each for each in nodes.values() if each is not None]

    def test_the_picker_offers_the_photo_library_and_files_and_says_why_it_offers_no_camera(self):
        self.assertIsNone(pairing.paired_picker_fault(self.screen()))

    def test_a_picker_that_offers_no_file_or_the_refused_camera_or_says_nothing_is_a_fault(self):
        disabled = node("Files")
        disabled["enabled"] = False
        # The old design: nothing is offered.
        self.assertIn("Files", pairing.paired_picker_fault(self.screen(Files=disabled)) or "")
        self.assertIn("Photo library", pairing.paired_picker_fault(self.screen(**{"Photo library": None})) or "")
        # The camera is not offered once the system will no more ask for it.
        self.assertIn("Take a photo", pairing.paired_picker_fault(self.screen(camera=node("Take a photo"))) or "")
        # Nothing says why there is no camera.
        self.assertIsNotNone(pairing.paired_picker_fault(self.screen(notice=None)))


class Clock:
    """The time the cases move: a sleep takes the seconds it is told to, and `on_sleep` is the host's turn."""

    def __init__(self):
        self.now = 5000.0
        self.on_sleep = lambda: None

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.now += seconds
        self.on_sleep()


class ReconnectFakePhone(pairing.Phone):
    """A phone in a session that holds the draft, as far as the loss and the return of the leg read it: airplane mode,
    the system's networks, the session's screen and the list the session is opened from. `how` says what it does:
    the airplane-mode commands' results, whether the networks follow them, when the page binds the draft where it
    stands (`bound_in_place_after`, seconds after the return) or in the session opened again (`reopen_bind_after`),
    when the list shows its rows (`list_row_after`), how long a reopened composer takes, and what a screen read takes.
    After the send the card shows "Sent, waiting for the host" until the answer is released, and then the word that
    `after_release` gives for the seconds since the release: a list of (seconds, word) pairs, the last one that is due.
    The host's agent has the draft `host_takes` seconds after the press of Send, and a picture takes `shot_takes`.
    The read of the system's connectivity fails or prints something else (`unread_code`, `unread_says`) in the phase
    `unread_in` ("before" the loss, "loss" while airplane mode is on, "after" it was switched off again), from
    `unread_from` seconds into that phase until `unread_until` (for ever when it is None)."""

    SEND = [100, 1000, 300, 1100]
    ROW = [100, 300, 900, 500]
    TITLE = [0, 40, 300, 100]
    BAR = [0, 2000, 300, 2100]

    def __init__(self, clock: Clock, shots: Path, **how):
        super().__init__("adb", "fake", shots)
        self.clock = clock
        self.how = {
            "enable_code": 0,
            "disable_code": 0,
            "stays_in_airplane": False,
            "radios_work": True,
            "bound_in_place_after": 6,
            "reopen_bind_after": None,
            "list_row_after": 5,
            "composer_after_tap": 1,
            "read_takes": 0.5,
            "applied_at_once": False,
            "flap_back_after": None,
            "blank_after_send": False,
            "after_release": ((0, "Applied"),),
            "tap_takes": 0,
            "host_takes": 0,
            "shot_takes": 0,
            "unread_in": None,
            "unread_from": 0,
            "unread_until": None,
            "unread_code": 0,
            "unread_says": b"",
            **how,
        }
        self.phase, self.phase_began = "before", clock.now
        self.airplane = False
        self.wifi_on = True
        self.data_on = True
        self.commands: list[str] = []
        self.number = 102
        self.returned_at = None
        self.screen_name = "session"
        self.opened_at = -1e9
        self.reopened = False
        self.send_pressed = False
        self.pressed_at = 0.0
        self.released = False
        self.released_at = 0.0
        self.enabled_at = 0.0

    def present(self) -> bool:
        """Whether the phone holds its network: its Wi-Fi radio is on, and airplane mode is off, or the image keeps its
        Wi-Fi network up in airplane mode (`stays_in_airplane`)."""
        return self.wifi_on and (not self.airplane or self.how["stays_in_airplane"])

    def bound(self) -> bool:
        if self.airplane or not self.wifi_on:
            return False
        if self.returned_at is None:
            return True
        waited = self.clock.now - self.returned_at
        if self.reopened:
            after = self.how["reopen_bind_after"]
            return after is None or waited >= after
        after = self.how["bound_in_place_after"]
        return after is not None and waited >= after

    def unread(self) -> bool:
        """Whether the read of the connectivity service fails now."""
        if self.how["unread_in"] != self.phase:
            return False
        into = self.clock.now - self.phase_began
        until = self.how["unread_until"]
        return into >= self.how["unread_from"] and (until is None or into < until)

    def connectivity(self) -> bytes:
        flapped = self.how["flap_back_after"] is not None and self.clock.now - self.enabled_at >= self.how["flap_back_after"]
        if not self.present() and not flapped:
            return b"Active default network: none\nairplane_mode_on=1\n"
        return (
            f"Active default network: {self.number}\n"
            f"  NetworkAgentInfo{{network{{{self.number}}}  handle{{1}}  ni{{WIFI[] CONNECTED extra: x}} created=now\n"
        ).encode()

    def run(self, *arguments, timeout=60):
        done = lambda out=b"", code=0: subprocess.CompletedProcess(arguments, code, out, b"")
        command = " ".join(arguments)
        self.commands.append(command)
        if command == "shell cmd connectivity airplane-mode enable":
            self.airplane = True
            self.enabled_at = self.clock.now
            self.phase, self.phase_began = "loss", self.clock.now
            return done(code=self.how["enable_code"])
        if command == "shell cmd connectivity airplane-mode disable":
            self.airplane = False
            self.phase, self.phase_began = "after", self.clock.now
            # A network the system gave back is a new one; so is the one a network that never went was replaced by.
            self.number += 2
            self.returned_at = self.clock.now
            return done(code=self.how["disable_code"])
        if command in ("shell svc wifi disable", "shell svc wifi enable", "shell svc data disable", "shell svc data enable"):
            if self.how["radios_work"]:
                on = command.endswith("enable")
                if " wifi " in command:
                    self.wifi_on = on
                else:
                    self.data_on = on
            return done()
        if command == "shell dumpsys connectivity":
            if self.unread():
                return done(self.how["unread_says"], self.how["unread_code"])
            return done(self.connectivity())
        if command == "shell dumpsys input_method":
            return done(b"mInputShown=false")
        if command == "shell input keyevent KEYCODE_BACK":
            self.screen_name = "list"
            return done()
        if arguments[:3] == ("shell", "input", "tap"):
            x, y = int(arguments[3]), int(arguments[4])
            inside = lambda box: box[0] <= x <= box[2] and box[1] <= y <= box[3]
            if self.screen_name == "session" and inside(self.SEND) and self.bound():
                self.send_pressed = True
                self.pressed_at = self.clock.now
                self.clock.now += self.how["tap_takes"]
            if self.screen_name == "list" and inside(self.ROW) and self.row_shown():
                self.screen_name, self.opened_at, self.reopened = "session", self.clock.now, True
            return done()
        if arguments[:2] == ("exec-out", "screencap"):
            self.clock.now += self.how["shot_takes"]
            return done(b"png")
        raise AssertionError(f"the fake phone was given {command}")

    def card_word(self) -> str:
        """The state word of the card after the send was pressed."""
        if self.how["applied_at_once"]:
            return "Applied"
        word = "Sent, waiting for the host"
        if self.released:
            for after, shown in self.how["after_release"]:
                if self.clock.now - self.released_at >= after:
                    word = shown
        return word

    def row_shown(self) -> bool:
        return self.returned_at is not None and self.clock.now - self.returned_at >= self.how["list_row_after"]

    def screen(self) -> list[dict]:
        node = lambda label, box, cls="android.widget.TextView", enabled=True: {
            "label": label, "id": "", "class": cls, "box": box, "enabled": enabled, "focused": False,
        }
        nodes = []
        if self.screen_name == "list":
            # The Sessions place: its title above the tab bar's `Sessions` button, then its list. A card's label
            # runs its parts together: the title, the status, the second line with the number and the folder.
            nodes.append(node("Sessions", self.TITLE))
            nodes.append(node("Sessions", self.BAR))
            nodes.append(
                node("project IdleSession 1 · /work/project", self.ROW) if self.row_shown() else node("Reading the sessions…", [0, 0, 1, 1])
            )
        elif self.send_pressed and self.how["blank_after_send"]:
            pass
        elif self.clock.now - self.opened_at >= (self.how["composer_after_tap"] if self.reopened else 0):
            bound = self.bound()
            # A session is a screen of its own under the title `Session`, and the tab bar stays drawn under it.
            nodes.append(node("Session", self.TITLE))
            nodes.append(node("Sessions", self.BAR))
            nodes.append(node(pairing.DRAFT, [0, 800, 900, 900], "android.widget.EditText"))
            nodes.append(node("Send", self.SEND, "android.widget.Button", enabled=bound and not self.send_pressed))
            if not bound:
                nodes.append(node(pairing.LOST_CONTACT, [0, 700, 900, 780]))
            if self.send_pressed:
                nodes.append(node(self.card_word(), [0, 600, 900, 680]))
        self.clock.now += self.how["read_takes"]
        return nodes


class FakeHost:
    """The host's files the leg reads and writes: the draft reaches its agent once Send is pressed and `go-sent` is
    written; its answer is held until `go-release` is written; the count is written once `go-counted` is."""

    def __init__(self, directory: Path, phone: ReconnectFakePhone):
        self.directory, self.phone = directory, phone

    def step(self) -> None:
        if (self.directory / "go-sent").exists() and self.phone.send_pressed:
            if self.phone.clock.now - self.phone.pressed_at >= self.phone.how["host_takes"]:
                (self.directory / "sent-first.txt").write_text("sent\n")
        if (self.directory / "go-release").exists() and not self.phone.released:
            self.phone.released, self.phone.released_at = True, self.phone.clock.now
        if (self.directory / "go-counted").exists():
            (self.directory / "sent-result.txt").write_text(f"prompts=1 text={pairing.DRAFT}\n")


class LossAndReturn(unittest.TestCase):
    """`reconnect_network` on a fake phone: the networks go, the draft is bound again after they come back, and
    the draft is sent with the host's answer held."""

    def leg(self, fault: str = "", **how) -> str:
        """Runs the loss and the return and returns what the leg printed; a stop raises SystemExit, and what was
        printed until then stands in `self.printed`."""
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder:
            directory, shots = Path(folder) / "harness", Path(folder) / "shots"
            directory.mkdir()
            shots.mkdir()
            phone = self.last_phone = ReconnectFakePhone(clock, shots, **how)
            clock.on_sleep = FakeHost(directory, phone).step
            printed = self.printed = io.StringIO()
            with contextlib.ExitStack() as stack:
                stack.enter_context(mock.patch.object(pairing.time, "monotonic", clock.monotonic))
                stack.enter_context(mock.patch.object(pairing.time, "sleep", clock.sleep))
                stack.enter_context(mock.patch.object(pairing, "host_recorded", lambda *each, **kept: None))
                stack.enter_context(mock.patch.dict(pairing.os.environ, {"KR_PAIRING_FAULT": fault}))
                stack.enter_context(contextlib.redirect_stdout(printed))
                pairing.reconnect_network(phone, directory, "h1s1=0 h1s2=2 h2s1=0 target=h1s2 text=x")
            return printed.getvalue()

    def completes(self, fault: str = "", **how) -> str:
        """Runs the loss and the return and returns what the leg printed; a stop is a failed assertion."""
        try:
            return self.leg(fault, **how)
        except SystemExit as stopped:
            self.fail(f"the leg stopped: {stopped}")

    def stops(self, fault: str = "", **how) -> str:
        with self.assertRaises(SystemExit) as stopped:
            self.leg(fault, **how)
        return str(stopped.exception)

    def test_a_draft_bound_where_it_stands_is_reported_as_bound_in_place_with_its_seconds(self):
        said = self.leg()
        self.assertRegex(said, r"detail=bound in place \d+ s after the networks' return \(limit 180 s\)")
        self.assertIn("no connected network and no default network", said)

    def test_a_draft_bound_after_the_session_was_reopened_is_reported_as_that(self):
        said = self.leg(bound_in_place_after=None, list_row_after=70, composer_after_tap=3)
        self.assertRegex(said, r"detail=bound after the session was reopened \d+ s after the networks' return \(limit 180 s\)")

    def test_a_reopen_that_cannot_finish_within_the_limit_stops_the_leg_at_the_limit(self):
        # The list shows its row at 140 s and the composer takes 50 s more: each wait alone is inside its own bound,
        # and the draft is bound at 191 s.
        said = self.stops(bound_in_place_after=None, list_row_after=140, composer_after_tap=50)
        self.assertIn("timed out waiting for the composer after the networks' return", said)

    def test_a_draft_bound_after_the_limit_is_refused(self):
        # Each read of the screen takes 3 s: the one that finds the draft bound began before the limit and ended after it.
        with self.assertRaises(SystemExit) as stopped:
            self.leg(bound_in_place_after=None, list_row_after=100, reopen_bind_after=177.5, read_takes=3)
        said = str(stopped.exception)
        self.assertIn("after the 180 s limit", said)

    def test_a_reopen_that_ends_after_the_limit_leaves_no_time_for_the_last_wait(self):
        # The list shows its row at 110 s and the composer 55 s after the tap, and each read of the screen takes 3 s: the read
        # that finds the composer began before the limit and ended after it.
        said = self.stops(bound_in_place_after=None, list_row_after=110, composer_after_tap=55, read_takes=3)
        self.assertIn("the 180 s limit had passed before the draft to be bound again after the networks' return", said)

    def test_the_wait_for_the_list_row_of_the_reopen_names_the_return(self):
        said = self.stops(bound_in_place_after=None, list_row_after=500)
        self.assertIn("session 1 in the list after the networks' return", said)

    def test_airplane_mode_that_the_command_refused_is_not_a_loss(self):
        with self.assertRaises(SystemExit) as stopped:
            self.leg(enable_code=1)
        said = str(stopped.exception)
        self.assertIn("airplane mode was not switched on: the command ended with 1", said)

    def test_a_network_that_airplane_mode_leaves_up_is_taken_away_by_the_radios_own_commands(self):
        # The image keeps its Wi-Fi network up in airplane mode: the leg switches the Wi-Fi radio and the mobile data off,
        # sees no network and no default network, and switches both on again after airplane mode is off. The commands are
        # read first, so that a leg that stops for want of one of them is told by that command.
        ended = ""
        try:
            said = self.leg(stays_in_airplane=True)
        except SystemExit as stopped:
            said, ended = self.printed.getvalue(), str(stopped)
        commands = self.last_phone.commands
        for each in ("shell svc wifi disable", "shell svc data disable", "shell svc wifi enable", "shell svc data enable"):
            self.assertIn(each, commands, f"the leg stopped: {ended}")
        off, on = commands.index("shell svc wifi disable"), commands.index("shell svc wifi enable")
        airplane_off = commands.index("shell cmd connectivity airplane-mode disable")
        self.assertLess(off, airplane_off)
        self.assertLess(airplane_off, on)
        self.assertLess(airplane_off, commands.index("shell svc data enable"))
        self.assertEqual(ended, "", "the leg stopped")
        self.assertIn("after airplane mode and the Wi-Fi and mobile data radios were switched off", said)

    def test_a_network_that_stays_after_airplane_mode_and_the_radios_switched_off_is_not_a_loss(self):
        said = self.stops(stays_in_airplane=True, radios_work=False)
        self.assertIn("the phone still holds networks ['WIFI'] (default 102) 30 s after airplane mode was switched on and the radios were switched off", said)

    def test_the_hook_that_keeps_the_networks_up_switches_no_radio_either(self):
        with self.assertRaises(SystemExit) as stopped:
            self.leg("networks-stay-up", stays_in_airplane=True)
        said = str(stopped.exception)
        self.assertIn("the phone still holds networks ['WIFI'] (default 102) 30 s after airplane mode was switched on", said)
        self.assertNotIn("radios were switched off", said)
        self.assertNotIn("shell svc wifi disable", self.last_phone.commands)

    def test_networks_that_are_back_when_the_words_show_are_not_a_loss(self):
        # They were gone when the command ended and came back before the words were read.
        with self.assertRaises(SystemExit) as stopped:
            self.leg(flap_back_after=0.2)
        said = str(stopped.exception)
        self.assertIn("the phone holds a network again while it says it lost its host", said)

    def test_the_radios_are_put_back_with_airplane_mode_off_first(self):
        # Wi-Fi switched on while airplane mode is on is a setting the image keeps: it then keeps its Wi-Fi network up in a later
        # run's airplane mode.
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder:
            phone = ReconnectFakePhone(clock, Path(folder))
            phone.airplane, phone.wifi_on = True, False
            with mock.patch.object(pairing.time, "monotonic", clock.monotonic), mock.patch.object(pairing.time, "sleep", clock.sleep):
                pairing.restore_network(phone)
        self.assertEqual(
            phone.commands,
            ["shell cmd connectivity airplane-mode disable", "shell svc wifi enable", "shell svc data enable"],
        )

    def test_airplane_mode_that_cannot_be_switched_off_ends_the_leg(self):
        with self.assertRaises(SystemExit) as stopped:
            self.leg(disable_code=1)
        said = str(stopped.exception)
        self.assertIn("airplane mode was not switched off: the command ended with 1", said)

    def test_a_failed_read_of_the_networks_while_airplane_mode_is_on_is_not_a_loss(self):
        # The read ends with 1 for as long as the leg looks: nothing was seen to be gone.
        with self.assertRaises(SystemExit) as stopped:
            self.leg(unread_in="loss", unread_code=1, unread_says=b"Can't find service: connectivity\n")
        said = str(stopped.exception)
        self.assertIn("the phone's networks could not be read in 30 s after airplane mode was switched on", said)
        self.assertIn("the command ended with 1", said)
        self.assertNotIn("still holds networks", said)

    def test_a_read_that_printed_nothing_is_not_a_sighting_of_no_network(self):
        # The read prints nothing for 4 s and then shows the networks gone: the leg sees them gone at 4 s, not at 0 s.
        try:
            said = self.leg(unread_in="loss", unread_until=4)
        except SystemExit as stopped:
            self.fail(f"the leg stopped: {stopped}")
        seen = int(re.search(r"no connected network and no default network (\d+) s after", said).group(1))
        self.assertGreaterEqual(seen, 4)

    def test_networks_that_cannot_be_read_when_the_words_show_are_not_a_confirmed_loss(self):
        # The first read finds them gone; the read that the leg makes when the words show ends with 1.
        with self.assertRaises(SystemExit) as stopped:
            self.leg(unread_in="loss", unread_from=0.25, unread_code=1)
        said = str(stopped.exception)
        self.assertIn("the phone's networks could not be read when the phone said it lost its host", said)
        self.assertIn("the command ended with 1", said)
        self.assertNotIn("the phone holds a network again", said)

    def test_a_default_network_that_cannot_be_read_before_the_loss_is_not_the_one_the_phone_lost(self):
        with self.assertRaises(SystemExit) as stopped:
            self.leg(unread_in="before", unread_code=1)
        self.assertIn("the phone's networks could not be read before the loss", str(stopped.exception))

    def test_a_default_network_that_cannot_be_read_after_the_return_is_not_a_new_one(self):
        with self.assertRaises(SystemExit) as stopped:
            self.leg(unread_in="after", unread_code=1)
        said = str(stopped.exception)
        self.assertIn("the phone's networks could not be read after the return", said)
        self.assertNotIn("not a new one", said)

    def test_a_phone_that_says_applied_while_the_answer_is_held_stops_the_leg(self):
        with self.assertRaises(SystemExit) as stopped:
            self.leg(applied_at_once=True)
        said = str(stopped.exception)
        self.assertIn("the phone says an action was applied while the host's answer was held", said)

    def test_a_screen_that_shows_nothing_of_the_session_is_no_evidence_that_applied_is_away(self):
        said = self.stops(blank_after_send=True)
        self.assertIn("the session's screen could not be read while the host's answer was held", said)

    def test_a_host_answer_that_is_never_released_leaves_applied_away(self):
        with self.assertRaises(SystemExit) as stopped:
            self.leg("answer-stays-held")
        said = str(stopped.exception)
        self.assertIn("the phone to say the send is applied once the host's answer was released", said)

    def test_applied_comes_once_the_answer_is_released_and_the_line_says_so(self):
        said = self.leg()
        self.assertIn("Applied came only after the host answered detail=bound in place", said)
        self.assertRegex(said, r"the host's answer was held \d+\.\d s \(limit 5 s\) with no Applied and then released")

    def test_the_hold_of_the_answer_is_printed_from_the_press_of_send_to_the_release(self):
        # The host's agent has the draft 2.5 s after the press and the tap itself takes 1 s: both are inside the hold, which is
        # measured from the press.
        said = self.completes(host_takes=2.5, tap_takes=1)
        held = re.search(r"the host's answer was held (\d+\.\d) s from the press of Send to the release \(limit 5 s\)", said)
        self.assertIsNotNone(held, said)
        self.assertGreaterEqual(float(held.group(1)), 3.0)
        self.assertLessEqual(float(held.group(1)), pairing.HELD_LIMIT)
        self.assertEqual(said.count("from the press of Send to the release"), 1)
        self.assertIn(f"the host's answer was held {held.group(1)} s (limit 5 s) with no Applied and then released", said)

    def test_a_hold_that_runs_past_its_limit_stops_the_leg_with_its_own_sentence(self):
        # The picture of the held screen takes 2.5 s on this phone: the hold, with the picture inside it, is just past 5 s.
        with self.assertRaises(SystemExit) as stopped:
            self.leg(shot_takes=2.5)
        said = str(stopped.exception)
        self.assertRegex(said, r"the host's answer was held 5\.\d s from the press of Send to the release, longer than the 5 s limit of the hold")

    def test_a_hold_just_inside_its_limit_passes(self):
        try:
            said = self.leg(shot_takes=1.5)
        except SystemExit as stopped:
            self.fail(f"the leg stopped: {stopped}")
        held = float(re.search(r"the host's answer was held (\d+\.\d) s from the press", said).group(1))
        self.assertGreater(held, 4.0)
        self.assertLessEqual(held, pairing.HELD_LIMIT)

    def test_a_press_that_takes_the_whole_watch_stops_the_leg(self):
        # The tap itself takes 3 s: the press is inside the hold, so no reading of the screen fits in it.
        said = self.stops(tap_takes=3)
        self.assertIn("the session's screen could not be read while the host's answer was held", said)

    def test_a_host_that_is_slow_to_take_the_draft_leaves_no_room_for_the_hold(self):
        said = self.stops(host_takes=10)
        self.assertRegex(said, r"the host had not taken the draft \d+\.\d s after the press of Send, which leaves no room for a hold of 5 s")

    def test_slow_reads_of_the_screen_still_keep_the_hold_inside_its_limit(self):
        # Each read of the screen takes 2 s: one read fits before the picture, and the hold is kept inside its limit.
        try:
            said = self.leg(read_takes=2, host_takes=0.5)
        except SystemExit as stopped:
            self.fail(f"the leg stopped: {stopped}")
        held = float(re.search(r"the host's answer was held (\d+\.\d) s", said).group(1))
        self.assertLessEqual(held, pairing.HELD_LIMIT)

    def test_no_hold_is_printed_when_the_answer_is_never_released(self):
        self.stops("answer-stays-held")
        self.assertNotIn("from the press of Send to the release", self.printed.getvalue())

    def test_the_cards_words_are_printed_at_the_release_and_5_15_and_60_s_after_it(self):
        # The host's answer is released and the card turns to "Outcome unknown" 12 s later, and stays so.
        words = ((0, "Sent, waiting for the host"), (12, "Outcome unknown"))
        with contextlib.suppress(SystemExit):
            self.leg(after_release=words)
        said = self.printed.getvalue()
        samples = [each for each in said.splitlines() if "card sample at" in each]
        self.assertEqual([re.search(r"card sample at (\d+) s", each).group(1) for each in samples], ["0", "5", "15", "60"], said)
        shown = [re.search(r"the card's words: (\[[^\]]*\])", each).group(1) for each in samples]
        self.assertEqual(
            shown,
            ["['Sent, waiting for the host']", "['Sent, waiting for the host']", "['Outcome unknown']", "['Outcome unknown']"],
        )
        for each in samples:
            self.assertRegex(each, r"PAIRING-NOTE \d\d:\d\d:\d\d epoch \d+\.\d{3} \(\d+ s after the release of the host's answer, card sample")

    def test_the_wait_after_the_release_prints_each_change_of_the_cards_words_with_its_time(self):
        words = ((0, "Sent, waiting for the host"), (12, "Outcome unknown"))
        self.stops(after_release=words)
        changes = [each for each in self.printed.getvalue().splitlines() if "the page's words about the host" in each and "s after the release of the host's answer):" in each]
        self.assertGreaterEqual(len(changes), 2, self.printed.getvalue())
        self.assertIn("the card's words: ['Sent, waiting for the host']", changes[0])
        self.assertIn("the card's words: ['Outcome unknown']", changes[-1])

    def test_a_card_that_turns_to_applied_ends_the_wait_with_that_word_printed(self):
        said = self.completes(after_release=((0, "Sent, waiting for the host"), (3, "Applied")))
        changes = [each for each in said.splitlines() if "the page's words about the host" in each and "s after the release of the host's answer):" in each]
        self.assertTrue(changes, said)
        self.assertIn("the card's words: ['Applied']", changes[-1])
        # The wait ended at Applied: the samples of later marks were not due.
        self.assertNotIn("card sample at 60 s", said)


class ConnectivityReads(unittest.TestCase):
    """The readers of the phone's networks: a read that failed, or printed nothing the leg can use, says nothing about the
    networks and is never taken for "no network"."""

    NONE = b"Active default network: none\nairplane_mode_on=1\n"

    def unreadable(self, folder: str, clock: Clock | None = None, **how) -> ReconnectFakePhone:
        return ReconnectFakePhone(clock or Clock(), Path(folder), unread_in="before", **how)

    def test_a_failed_read_of_the_default_network_is_not_observed(self):
        # Ending with 1 is a failed read whatever the command printed, a dump that says "none" included.
        for says in (b"", self.NONE):
            with tempfile.TemporaryDirectory() as folder, self.assertRaises(Exception) as unread:
                pairing.default_network(self.unreadable(folder, unread_code=1, unread_says=says))
            self.assertIsInstance(unread.exception, pairing.NotObserved)
            self.assertIn("the command ended with 1", str(unread.exception))

    def test_an_empty_read_of_the_default_network_is_not_observed(self):
        for says, why in ((b"", "the command printed nothing"), (b"Not the service's dump\n", "no line for the default network")):
            with tempfile.TemporaryDirectory() as folder, self.assertRaises(Exception) as unread:
                pairing.default_network(self.unreadable(folder, unread_says=says))
            self.assertIsInstance(unread.exception, pairing.NotObserved)
            self.assertIn(why, str(unread.exception))

    def test_a_failed_read_of_the_connected_networks_is_not_observed(self):
        for says in (b"", self.NONE):
            with tempfile.TemporaryDirectory() as folder, self.assertRaises(Exception) as unread:
                pairing.connected_kinds(self.unreadable(folder, unread_code=1, unread_says=says))
            self.assertIsInstance(unread.exception, pairing.NotObserved)
            self.assertIn("the command ended with 1", str(unread.exception))

    def test_an_empty_read_of_the_connected_networks_is_not_observed(self):
        for says, why in ((b"", "the command printed nothing"), (b"Not the service's dump\n", "no line for the default network")):
            with tempfile.TemporaryDirectory() as folder, self.assertRaises(Exception) as unread:
                pairing.connected_kinds(self.unreadable(folder, unread_says=says))
            self.assertIsInstance(unread.exception, pairing.NotObserved)
            self.assertIn(why, str(unread.exception))

    def test_a_phone_that_says_it_has_no_default_network_is_an_observation(self):
        with tempfile.TemporaryDirectory() as folder:
            phone = self.unreadable(folder, unread_says=self.NONE)
            try:
                seen = pairing.default_network(phone), pairing.connected_kinds(phone)
            except pairing.NotObserved as unread:
                self.fail(f"the read was refused: {unread}")
            self.assertEqual(seen, (("none", "none"), set()))

    def test_the_wait_for_a_default_network_goes_on_past_a_read_that_failed(self):
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder, mock.patch.object(pairing.time, "monotonic", clock.monotonic), mock.patch.object(pairing.time, "sleep", clock.sleep):
            phone = self.unreadable(folder, clock, unread_until=3, unread_code=1)
            try:
                number = pairing.wait_for_default_kind(phone, "WIFI", "the phone to be on its Wi-Fi network", 10)
            except SystemExit as stopped:
                self.fail(f"the wait stopped: {stopped}")
        self.assertEqual(number, "102")

    def test_a_wait_for_a_default_network_that_cannot_be_read_ends_with_that_sentence(self):
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder, mock.patch.object(pairing.time, "monotonic", clock.monotonic), mock.patch.object(pairing.time, "sleep", clock.sleep):
            phone = self.unreadable(folder, clock, unread_code=1)
            with self.assertRaises(SystemExit) as stopped:
                pairing.wait_for_default_kind(phone, "WIFI", "the phone to be on its Wi-Fi network", 10)
        self.assertIn("the phone to be on its Wi-Fi network: the phone's networks could not be read: the command ended with 1", str(stopped.exception))

    def test_a_start_whose_networks_cannot_be_read_ends_with_that_sentence(self):
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder, mock.patch.object(pairing.time, "monotonic", clock.monotonic), mock.patch.object(pairing.time, "sleep", clock.sleep):
            phone = ReconnectFakePhone(clock, Path(folder), unread_in="after", unread_code=1)
            with self.assertRaises(SystemExit) as stopped:
                pairing.start_from_known_networks(phone)
        self.assertIn("the phone's networks could not be read: the command ended with 1", str(stopped.exception))
        self.assertNotIn("has not both of its networks", str(stopped.exception))


class SampledPhone(ReconnectFakePhone):
    """A fake phone that answers the commands of the phone's samples: its connectivity service (ReconnectFakePhone), the
    application's uid, the route to the host, the interfaces' addresses and the UDP sockets of two applications.
    `refuse` names a command's words that end with 1."""

    SOCKETS = (
        "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n"
        "  12: 1002000A:C350 0202000A:1F90 01 00000000:00000010 00:00000000 00000000 10213        0 1234 2 0000000000000000 0\n"
        "  13: 0100000A:0044 00000000:0000 07 00000000:00000000 00:00000000 00000000  1000        0 5678 2 0000000000000000 0\n"
    )

    def __init__(self, clock: Clock, shots: Path, refuse: str = "", **how):
        super().__init__(clock, shots, **how)
        self.refuse = refuse

    def run(self, *arguments, timeout=60):
        command = " ".join(arguments)
        done = lambda out=b"", code=0: subprocess.CompletedProcess(arguments, code, out, b"")
        if self.refuse and self.refuse in command:
            self.commands.append(command)
            return done(b"", 1)
        if command == f"shell pm list packages -U {pairing.APP}":
            self.commands.append(command)
            return done(f"package:{pairing.APP} uid:10213\n".encode())
        if command.startswith("shell ip route get"):
            self.commands.append(command)
            return done(f"10.0.2.2 via 10.0.2.2 dev wlan0 src 10.0.2.16 {command.split(' ', 4)[-1] if 'uid' in command else ''}\n".encode())
        if command == "shell ip -o -4 addr show":
            self.commands.append(command)
            return done(b"16: wlan0    inet 10.0.2.16/24 brd 10.0.2.255 scope global wlan0\n")
        if command == "shell cat /proc/net/udp /proc/net/udp6":
            self.commands.append(command)
            return done(self.SOCKETS.encode())
        return super().run(*arguments, timeout=timeout)


class PageAndPhoneEvidence(unittest.TestCase):
    """What a run that fails must say for itself: every change of what the page says about the host, with its time, and
    the phone's readings at fixed seconds after the change of network."""

    def watch(self, phone: ReconnectFakePhone, clock: Clock, seconds: float, samples=None) -> str:
        printed = io.StringIO()
        with contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.object(pairing.time, "monotonic", clock.monotonic))
            stack.enter_context(mock.patch.object(pairing.time, "sleep", clock.sleep))
            stack.enter_context(contextlib.redirect_stdout(printed))
            extra = () if samples is None else (samples,)
            pairing.watch_screen(phone, clock.now, seconds, lambda nodes: False, "the change", *extra)
        return printed.getvalue()

    def test_socket_addresses_are_read_as_the_kernel_writes_them(self):
        self.assertEqual(pairing.socket_address("1002000A:C350"), "10.0.2.16:50000")
        self.assertEqual(pairing.socket_address("0000000000000000FFFF00001002000A:1F90"), "[10.0.2.16]:8080")

    def test_a_change_of_the_banner_alone_is_a_line_of_its_own(self):
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder:
            phone = ReconnectFakePhone(clock, Path(folder))
            # The banner of the change comes up three seconds in; nothing else on the screen changes.
            phone.screen = lambda: [
                {"label": label, "id": "", "class": "c", "box": [0, 0, 1, 1], "enabled": True, "focused": False}
                for label in [pairing.HEADER_OFFLINE, pairing.LOST_CONTACT]
                + (["The network changed", "1 draft kept. Nothing was sent again."] if clock.now >= 5003 else [])
            ]
            said = self.watch(phone, clock, 6)
        lines = [each for each in said.splitlines() if "the page's words about the host" in each]
        self.assertGreaterEqual(len(lines), 2, said)
        self.assertNotIn("The network changed", lines[0])
        self.assertIn("The network changed", lines[-1])
        self.assertRegex(lines[0], r"PAIRING-NOTE \d\d:\d\d:\d\d epoch \d+\.\d{3} \(\d+ s after the change\)")

    def test_a_change_of_the_cards_words_alone_is_a_line_of_its_own(self):
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder:
            phone = ReconnectFakePhone(clock, Path(folder))
            phone.screen = lambda: [
                {"label": label, "id": "", "class": "c", "box": [0, 0, 1, 1], "enabled": True, "focused": False}
                for label in [pairing.HEADER_OFFLINE, "Sent, waiting for the host" if clock.now < 5003 else "Outcome unknown"]
            ]
            said = self.watch(phone, clock, 6)
        lines = [each for each in said.splitlines() if "the card's words" in each]
        self.assertEqual(len(lines), 2, said)
        self.assertIn("the card's words: ['Sent, waiting for the host']", lines[0])
        self.assertIn("the card's words: ['Outcome unknown']", lines[1])

    def test_the_samples_are_taken_once_each_at_their_seconds_and_name_the_applications_sockets(self):
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder:
            phone = SampledPhone(clock, Path(folder))
            samples = pairing.PhoneSamples(phone, clock.now, "the change")
            said = self.watch(phone, clock, 62, samples)
        for mark in pairing.SAMPLE_MARKS:
            self.assertEqual(said.count(f"sample at {mark} s)"), 4, f"{mark}: {said}")
        self.assertIn("the application's UDP sockets (1): 10.0.2.16:50000 to 10.0.2.2:8080 queues 00000000:00000010", said)
        self.assertNotIn("5678", said)
        self.assertIn("route to 10.0.2.2: 10.0.2.2 via 10.0.2.2 dev wlan0 src 10.0.2.16", said)
        self.assertIn("networks held: 102: WIFI CONNECTED", said)

    def test_a_reading_the_phone_refuses_is_printed_as_failed_and_does_not_end_the_run(self):
        for refused, shown in (
            ("cat /proc/net/udp", "the application's UDP sockets could not be read: failed (1)"),
            ("ip route get", "route to 10.0.2.2: failed (1)"),
            ("dumpsys connectivity", "networks held: failed (1)"),
        ):
            clock = Clock()
            with tempfile.TemporaryDirectory() as folder:
                phone = SampledPhone(clock, Path(folder), refuse=refused)
                samples = pairing.PhoneSamples(phone, clock.now, "the change")
                said = self.watch(phone, clock, 3, samples)
            self.assertIn(shown, said, refused)

    def test_the_session_opened_again_is_watched_too(self):
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder:
            phone = ReconnectFakePhone(clock, Path(folder), bound_in_place_after=None, list_row_after=5, composer_after_tap=2, reopen_bind_after=3)
            clock.on_sleep = lambda: None
            printed = io.StringIO()
            with contextlib.ExitStack() as stack:
                stack.enter_context(mock.patch.object(pairing.time, "monotonic", clock.monotonic))
                stack.enter_context(mock.patch.object(pairing.time, "sleep", clock.sleep))
                stack.enter_context(contextlib.redirect_stdout(printed))
                phone.returned_at = clock.now
                limit = pairing.Limit(180)
                pairing.bind_again(phone, limit, pairing.stays_in_contact, "the change", "x")
        said = printed.getvalue()
        lines = [each for each in said.splitlines() if "the page's words about the host" in each]
        self.assertGreaterEqual(len(lines), 2, said)
        self.assertIn(f"the composer's line '{pairing.LOST_CONTACT}' is shown", lines[0])
        self.assertIn(f"the composer's line '{pairing.LOST_CONTACT}' is not shown", lines[-1])
        self.assertIn("bound after the session was reopened", said)


class PagedFakePhone(pairing.Phone):
    """A phone whose screen is one page of a list at a time. A tap on a node whose label a move of `leads` names goes to the
    page that move names, and counts only once the page has been shown for `settle` seconds, as the notifications question
    counts a press. A read of the screen takes half a second on the clock the cases move."""

    BAR = [0, 2000, 300, 2100]
    TOP = [0, 40, 300, 100]

    def __init__(self, clock: Clock, shots: Path, pages: dict, leads: dict, first: str, settle: float = 0.0):
        super().__init__("adb", "fake", shots)
        self.clock, self.pages, self.leads = clock, pages, leads
        self.page, self.shown_at, self.settle = first, clock.now, settle
        self.taps: list[str] = []

    def screen(self) -> list[dict]:
        self.clock.now += 0.5
        return [node(label, box=box) for label, box in self.pages[self.page]]

    def tap(self, target: dict) -> None:
        self.taps.append(target["label"])
        leads = self.leads.get((self.page, target["label"]))
        if leads is not None and self.clock.now - self.shown_at >= self.settle:
            self.page, self.shown_at = leads, self.clock.now

    def run(self, *arguments, timeout=60):
        if arguments[:2] == ("exec-out", "screencap"):
            return subprocess.CompletedProcess(arguments, 0, b"png", b"")
        raise AssertionError(f"the fake phone was given {' '.join(arguments)}")


class ShellSteps(unittest.TestCase):
    """The driver's steps that every leg leans on, against the screens that the application draws: the first launch
    that ends in the application, the tab bar, and the way to the pairing flow of the Computers place."""

    BAR = PagedFakePhone.BAR
    TOP = PagedFakePhone.TOP
    TABS = [("Needs you", BAR), ("Sessions", BAR), ("Computers", BAR)]

    def run_steps(self, pages, leads, first, step, settle=0.0):
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder, contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.object(pairing.time, "monotonic", clock.monotonic))
            stack.enter_context(mock.patch.object(pairing.time, "sleep", clock.sleep))
            phone = PagedFakePhone(clock, Path(folder), pages, leads, first, settle)
            step(phone)
            return phone

    def first_launch_pages(self):
        return {
            "paired": [("Paired with a computer", self.TOP), ("Set up notifications", self.BAR)],
            "question": [(pairing.NOTIFY_QUESTION, self.TOP), ("Turn on notifications", self.BAR), ("Not now", self.BAR)],
            "shell": [("Needs you", self.TOP), *self.TABS],
        }

    def test_the_first_launch_ends_in_the_application_with_the_question_answered_not_now(self):
        leads = {("paired", "Set up notifications"): "question", ("question", "Not now"): "shell"}
        phone = self.run_steps(self.first_launch_pages(), leads, "paired", pairing.finish_first_launch)
        self.assertEqual(phone.page, "shell")
        self.assertNotIn("Turn on notifications", phone.taps)

    def test_a_press_before_the_question_has_stood_still_is_pressed_again(self):
        leads = {("paired", "Set up notifications"): "question", ("question", "Not now"): "shell"}
        phone = self.run_steps(self.first_launch_pages(), leads, "paired", pairing.finish_first_launch, settle=2.5)
        self.assertEqual(phone.page, "shell")
        self.assertGreater(phone.taps.count("Not now"), 1)

    def test_a_first_launch_that_does_not_end_stops_the_run_within_its_time(self):
        with self.assertRaises(SystemExit) as stopped:
            self.run_steps(self.first_launch_pages(), {}, "paired", lambda phone: pairing.finish_first_launch(phone, 20))
        self.assertIn("the first launch did not lead to the application", str(stopped.exception))

    def test_the_tab_bar_is_told_from_a_heading_of_the_same_word(self):
        title_and_bar = [("Sessions", self.TOP), *self.TABS]
        self.assertTrue(pairing.place_is_open([node(label, box=box) for label, box in title_and_bar], "Sessions"))
        bar_only = [node(label, box=box) for label, box in self.TABS]
        self.assertFalse(pairing.place_is_open(bar_only, "Sessions"))
        # A tab that counts what waits reads "Needs you, 1 waiting for you": the title is the exact word above it.
        counted = [node("Needs you", box=self.TOP), node("Needs you, 1 waiting for you", box=self.BAR)]
        self.assertTrue(pairing.place_is_open(counted, "Needs you"))
        self.assertFalse(pairing.place_is_open(counted[1:], "Needs you"))

    def test_only_the_application_draws_the_bar(self):
        self.assertTrue(pairing.shell_is_up([node(label, box=box) for label, box in self.first_launch_pages()["shell"]]))
        for page in ("paired", "question"):
            nodes = [node(label, box=box) for label, box in self.first_launch_pages()[page]]
            self.assertFalse(pairing.shell_is_up(nodes), page)

    def test_the_pairing_flow_opens_from_the_computers_place_by_its_button(self):
        pages = {
            "sessions": [("Sessions", self.TOP), *self.TABS],
            "computers": [("Computers", self.TOP), ("Pair another computer", [0, 900, 300, 1000]), *self.TABS],
            "flow": [("Back to computers", self.TOP), ("Pair another computer", [0, 100, 300, 160]), *self.TABS],
        }
        leads = {("sessions", "Computers"): "computers", ("computers", "Pair another computer"): "flow"}
        phone = self.run_steps(pages, leads, "sessions", pairing.open_pairing_flow)
        self.assertEqual(phone.page, "flow")


class DevicePhone(PagedFakePhone):
    """A paged phone that also answers the display's size, the input method's state and the system's Back (the page
    that the key `back` of its table of moves names)."""

    def run(self, *arguments, timeout=60):
        if arguments == ("shell", "wm", "size"):
            return subprocess.CompletedProcess(arguments, 0, b"Physical size: 1080x2400", b"")
        if arguments[:2] == ("shell", "dumpsys"):
            return subprocess.CompletedProcess(arguments, 0, b"mInputShown=false", b"")
        if arguments == ("shell", "input", "keyevent", "KEYCODE_BACK"):
            self.page, self.shown_at = self.leads[(self.page, "back")], self.clock.now
            return subprocess.CompletedProcess(arguments, 0, b"", b"")
        return super().run(*arguments, timeout=timeout)


class SessionsPlace(unittest.TestCase):
    """The way from the Computers place and the Sessions place to a session: which computer is in use, which cards a
    computer's heading holds, which card is pressed, and when a session has been left."""

    BAR = PagedFakePhone.BAR
    TOP = PagedFakePhone.TOP
    TABS = ShellSteps.TABS
    FIRST, SECOND = "aaaaaaaa", "bbbbbbbb"

    def name(self, environment):
        return f"environment {environment} on linux"

    def place(self):
        """The Sessions place of a phone that holds two computers: the computer in use under its heading with its two
        sessions (a card's label runs the title and the status into the second line), and the other computer under
        its own with its one session, listed by number."""
        return [
            node("Sessions", box=self.TOP),
            node(self.name(self.FIRST), box=[0, 120, 600, 170]),
            node(f"{self.name(self.FIRST)}", box=[0, 120, 400, 170]),
            node("alphaIdleSession 1 · /work/alpha", box=[0, 180, 900, 330]),
            node("Session 1 · /work/alpha", box=[100, 250, 600, 320]),
            node("Session 2 · /work/beta", box=[0, 340, 900, 490]),
            node(self.name(self.SECOND), box=[0, 520, 600, 570]),
            node("Session 1", box=[0, 580, 900, 700]),
            *[node(label, box=box) for label, box in self.TABS],
        ]

    def test_the_cards_of_a_computer_are_the_cards_under_its_heading(self):
        nodes = self.place()
        self.assertEqual(pairing.cards_listed(nodes, self.FIRST), [1, 2])
        self.assertEqual(pairing.cards_listed(nodes, self.SECOND), [1])
        self.assertEqual(pairing.cards_listed(nodes, "cccccccc"), [])
        # A phone with one computer draws no heading, and every card is its own.
        self.assertEqual(pairing.cards_listed([each for each in nodes if not each["label"].startswith("environment")]), [1, 2, 1])

    def test_a_card_that_the_tree_gives_as_two_nodes_is_one_card(self):
        found = pairing.cards_in(self.place(), self.FIRST)
        self.assertEqual([number for number, _ in found], [1, 2])
        # The card is the wide node: a tap at its centre is a tap on the row, and not on the title inside it.
        self.assertEqual(found[0][1]["box"], [0, 180, 900, 330])

    def test_a_session_number_is_not_taken_for_a_longer_one_and_a_place_name_is_no_card(self):
        nodes = [node("Sessions", box=[0, 40, 300, 100]), node("Needs you, 2 waiting for you", box=[0, 2000, 300, 2100]), node("Session 12 · /work", box=[0, 200, 900, 300])]
        self.assertEqual(pairing.cards_listed(nodes), [12])

    def test_the_computer_in_use_is_the_name_nearest_the_line_that_ends_in_in_use(self):
        card_in_use = [
            node(self.name(self.FIRST), box=[0, 200, 700, 250]),
            node("Linux · 2 sessions · In use", box=[0, 250, 700, 300]),
            node(f"Details of {self.name(self.FIRST)}", box=[800, 200, 900, 300]),
        ]
        other = [node(f"{self.name(self.SECOND)}Linux · 1 sessionUse this computer", box=[0, 400, 700, 520])]
        self.assertEqual(pairing.host_in_use_of(card_in_use + other), self.FIRST)
        # The line may stand alone, as it does before the host has told the system and the count of sessions.
        alone = [node(self.name(self.FIRST), box=[0, 200, 700, 250]), node("In use", box=[0, 250, 700, 300])]
        self.assertEqual(pairing.host_in_use_of(other + alone), self.FIRST)
        self.assertIsNone(pairing.host_in_use_of(other))
        self.assertTrue(pairing.in_use_line("In use"))
        self.assertFalse(pairing.in_use_line(other[0]["label"]))

    def test_the_card_that_is_pressed_stands_under_the_computers_heading(self):
        for computer, number, label in ((self.FIRST, 1, "alphaIdleSession 1 · /work/alpha"), (self.SECOND, 1, "Session 1"), (self.FIRST, 2, "Session 2 · /work/beta")):
            clock = Clock()
            with tempfile.TemporaryDirectory() as folder, contextlib.ExitStack() as stack:
                stack.enter_context(mock.patch.object(pairing.time, "monotonic", clock.monotonic))
                stack.enter_context(mock.patch.object(pairing.time, "sleep", clock.sleep))
                pages = {"sessions": [(each["label"], each["box"]) for each in self.place()]}
                phone = PagedFakePhone(clock, Path(folder), pages, {}, "sessions")
                pairing.tap_the_row(phone, number, computer, "the row", 20)
                self.assertEqual(phone.taps, [label], (computer, number))

    def test_a_card_of_the_other_computer_is_no_row_of_the_computer_in_use(self):
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder, contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.object(pairing.time, "monotonic", clock.monotonic))
            stack.enter_context(mock.patch.object(pairing.time, "sleep", clock.sleep))
            # The first computer lists session 1 only: its session 2 is a card of the other computer.
            nodes = [each for each in self.place() if each["label"] != "Session 2 · /work/beta"]
            nodes.append(node("Session 2", box=[0, 710, 900, 800]))
            phone = PagedFakePhone(clock, Path(folder), {"sessions": [(each["label"], each["box"]) for each in nodes]}, {}, "sessions")
            with self.assertRaises(SystemExit) as stopped:
                pairing.tap_the_row(phone, 2, self.FIRST, "session 2 in the list", 20)
            self.assertIn("timed out waiting for session 2 in the list", str(stopped.exception))
            # The waits that draw the place again press the bar's buttons; no card is pressed.
            self.assertNotIn("Session 2", phone.taps)
            self.assertTrue(all(each in ("Needs you", "Sessions") for each in phone.taps), phone.taps)

    def test_the_bar_is_found_by_its_buttons_when_the_tree_has_no_navigation_view(self):
        nodes = [node("Computers", box=self.TOP), *[node(label, box=box) for label, box in self.TABS]]
        self.assertEqual(pairing.bar_top(nodes), 2000)
        nodes.append(node("", cls="com.google.android.material.navigation.NavigationView", box=[0, 1900, 300, 2100]))
        self.assertEqual(pairing.bar_top(nodes), 1900)

    def test_a_button_is_pressed_once_it_stands_clear_of_the_bar(self):
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder, contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.object(pairing.time, "monotonic", clock.monotonic))
            stack.enter_context(mock.patch.object(pairing.time, "sleep", clock.sleep))
            pages = {"computers": [("environment bbbbbbbb on linuxUse this computer", [0, 900, 700, 1000]), *self.TABS]}
            phone = PagedFakePhone(clock, Path(folder), pages, {}, "computers")
            pairing.press_clear_of_the_bar(phone, "Use this computer", 20)
            self.assertEqual(phone.taps, ["environment bbbbbbbb on linuxUse this computer"])

    def leave(self, back_to, within=30):
        clock = Clock()
        pages = {
            "session": [("Session", self.TOP), *self.TABS],
            "sessions": [("Sessions", self.TOP), *self.TABS],
        }
        with tempfile.TemporaryDirectory() as folder, contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.object(pairing.time, "monotonic", clock.monotonic))
            stack.enter_context(mock.patch.object(pairing.time, "sleep", clock.sleep))
            phone = DevicePhone(clock, Path(folder), pages, {("session", "back"): back_to}, "session")
            pairing.leave_session(phone, within)
            return phone

    def test_a_session_is_left_when_the_sessions_title_is_drawn(self):
        self.assertEqual(self.leave("sessions").page, "sessions")

    def test_the_bar_button_alone_is_not_a_session_left(self):
        # The bar names `Sessions` in a session too: a Back that leaves the session open must not count.
        with self.assertRaises(SystemExit) as stopped:
            self.leave("session", within=5)
        self.assertIn("timed out waiting for the Sessions place after the session was left", str(stopped.exception))


class SettingsSheet(unittest.TestCase):
    """The settings steps against the pages the application draws: the control in the top bar, the sheet with its close
    control and its Advanced row, a page under that row, and the way back to the application."""

    TOP = PagedFakePhone.TOP
    TABS = ShellSteps.TABS
    CONTROL = [900, 40, 1000, 100]
    CLOSE = ("Close settings", [900, 120, 1000, 180])
    LEADS = {
        ("shell", "Settings"): "sheet",
        ("sheet", "Advanced"): "advanced",
        ("advanced", "Pairing service"): "pairing",
        ("pairing", "Close settings"): "shell",
    }

    def pages(self):
        return {
            "shell": [("Needs you", self.TOP), ("Settings", self.CONTROL), *self.TABS],
            "sheet": [("Settings", self.TOP), self.CLOSE, ("Advanced", [0, 400, 900, 500]), *self.TABS],
            "advanced": [
                ("Settings", self.TOP), self.CLOSE, ("Sync service", [0, 300, 900, 400]), ("Pairing service", [0, 420, 900, 520]), *self.TABS
            ],
            "pairing": [("Settings", self.TOP), self.CLOSE, ("reach dot kala dot to", [0, 300, 900, 400]), *self.TABS],
        }

    def steps(self, leads, step, first="shell"):
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder, contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.object(pairing.time, "monotonic", clock.monotonic))
            stack.enter_context(mock.patch.object(pairing.time, "sleep", clock.sleep))
            phone = DevicePhone(clock, Path(folder), self.pages(), leads, first)
            step(phone)
            return phone

    def test_the_settings_open_from_the_top_bar_an_advanced_page_opens_and_the_sheet_closes(self):
        def step(phone):
            pairing.open_settings(phone)
            self.assertEqual(phone.page, "sheet")
            pairing.open_advanced_page(phone, "Pairing service")
            self.assertEqual(phone.page, "pairing")
            pairing.close_settings(phone)

        phone = self.steps(self.LEADS, step)
        self.assertEqual(phone.page, "shell")
        self.assertEqual(phone.taps, ["Settings", "Advanced", "Pairing service", "Close settings"])

    def test_a_sheet_whose_close_control_is_still_drawn_is_not_closed(self):
        with self.assertRaises(SystemExit) as stopped:
            self.steps({}, pairing.close_settings, first="sheet")
        self.assertIn("timed out waiting for the settings sheet to close", str(stopped.exception))


class ReleasePhone(pairing.Phone):
    """A phone that holds no computer, as the release leg meets it: the first launch's page, the page that takes a typed
    code, and the page that says how the attempt ended, in the words `says`."""

    TOP = PagedFakePhone.TOP
    FIELD = [100, 500, 900, 600]
    ENTER = [100, 900, 900, 1000]
    PAIR = [100, 1100, 900, 1200]

    def __init__(self, clock: Clock, shots: Path, says: str):
        super().__init__("adb", "fake", shots)
        self.clock, self.says = clock, says
        self.page, self.typed = "off", ""
        self.codes: list[str] = []

    def screen(self) -> list[dict]:
        self.clock.now += 0.5
        return {
            "off": [],
            "first": [node("Pair your computer", box=self.TOP), node("Scan code", box=[100, 800, 900, 880]), node("Enter code", box=self.ENTER)],
            "code": [
                node("Enter code", box=self.TOP),
                node(self.typed or "XXXX-XXX-XXX", cls="android.widget.EditText", box=self.FIELD),
                node("Pair", box=self.PAIR),
            ],
            "outcome": [node("Pairing did not finish", box=self.TOP), node(self.says, box=[0, 300, 900, 500])],
        }[self.page]

    def run(self, *arguments, timeout=60):
        done = subprocess.CompletedProcess(arguments, 0, b"", b"")
        if arguments[:3] == ("shell", "am", "force-stop"):
            self.page = "off"
            return done
        if arguments[:3] == ("shell", "am", "start"):
            self.page = "first"
            return done
        if arguments[:3] == ("shell", "input", "tap"):
            x, y = int(arguments[3]), int(arguments[4])
            if self.page == "first" and self.ENTER[0] <= x <= self.ENTER[2] and self.ENTER[1] <= y <= self.ENTER[3]:
                self.page = "code"
            return done
        if arguments[:3] == ("shell", "input", "text"):
            if self.page == "code":
                self.typed = arguments[3]
                self.codes.append(arguments[3])
            return done
        if arguments == ("shell", "input", "keyevent", "KEYCODE_ENTER"):
            if self.page == "code" and self.typed:
                self.page = "outcome"
            return done
        if arguments[:2] == ("exec-out", "screencap"):
            return subprocess.CompletedProcess(arguments, 0, b"png", b"")
        raise AssertionError(f"the fake phone was given {' '.join(arguments)}")


class ReleaseLeg(unittest.TestCase):
    """The release leg against a phone that holds no computer: the one attempt at the deployed service goes the first
    launch's way and is told by the page's short sentences, and every check that needs a code naming another service
    stands down in the line the calling script reads."""

    ADMITTED = "No computer answered for this code. Check it and try again."
    UNREACHABLE = "KalaReach could not connect. Check the network."
    NOT_PAIRING = "That address cannot pair a computer. Use the address of a pairing service."

    def leg(self, says, public="", deployed=True):
        clock = Clock()
        with tempfile.TemporaryDirectory() as folder, contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.object(pairing.time, "monotonic", clock.monotonic))
            stack.enter_context(mock.patch.object(pairing.time, "sleep", clock.sleep))
            environment = {"KR_RELEASE_PUBLIC_ORIGIN": public, "KR_RELEASE_NO_DEPLOYED": "" if deployed else "1"}
            stack.enter_context(mock.patch.dict(pairing.os.environ, environment))
            printed = io.StringIO()
            stack.enter_context(contextlib.redirect_stdout(printed))
            phone = ReleasePhone(clock, Path(folder) / "shots", says)
            stack.enter_context(mock.patch.object(pairing, "Phone", lambda *each: phone))
            attempts = Path(folder) / "release" / "attempts.txt"
            stopped = None
            try:
                pairing.release("adb", "fake", Path(folder) / "harness", Path(folder) / "shots", "8443", attempts)
            except SystemExit as raised:
                stopped = raised
            record = attempts.read_text(encoding="utf-8") if attempts.exists() else ""
            return printed.getvalue(), stopped, record, phone

    def test_an_attempt_that_no_computer_answered_is_admitted_and_the_origin_checks_stand_down(self):
        said, stopped, record, phone = self.leg(self.ADMITTED)
        self.assertIsNone(stopped)
        self.assertIn("RELEASE-TLS the application admitted the attempt at the deployed service", said)
        self.assertIn("outcome: admitted", record)
        # The pre-check of the built-in service and the local server's attempt, and no public origin was named.
        self.assertEqual(said.count("PAIRING-NOT-RUN"), 2)
        self.assertEqual([len(each) for each in phone.codes], [10])

    def test_a_public_origin_that_is_named_is_a_check_that_stands_down_too(self):
        said, stopped, _, _ = self.leg(self.ADMITTED, public="https://public.example.org")
        self.assertIsNone(stopped)
        self.assertEqual(said.count("PAIRING-NOT-RUN"), 3)
        self.assertIn("the attempt through https://public.example.org", said)

    def test_a_service_that_could_not_be_reached_or_does_not_pair_ends_the_leg_with_its_word(self):
        for says, word in ((self.UNREACHABLE, "unreachable"), (self.NOT_PAIRING, "not_pairing")):
            said, stopped, record, _ = self.leg(says)
            self.assertEqual(stopped.code, 1, word)
            self.assertIn(f"RELEASE-TLS-FAILED the deployed service was not reached as an admitted attempt: {word}", said)
            self.assertIn(f"outcome: {word}", record)

    def test_a_page_that_says_nothing_of_the_attempt_in_time_ends_the_leg(self):
        said, stopped, _, _ = self.leg("")
        self.assertEqual(stopped.code, 1)
        self.assertIn("admitted attempt: none", said)

    def test_a_run_without_the_deployed_attempt_types_no_code(self):
        said, stopped, record, phone = self.leg(self.ADMITTED, deployed=False)
        self.assertIsNone(stopped)
        self.assertEqual(phone.codes, [])
        self.assertEqual(record, "")
        self.assertEqual(said.count("PAIRING-NOT-RUN"), 1)


if __name__ == "__main__":
    unittest.main()
