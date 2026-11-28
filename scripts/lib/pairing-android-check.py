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
"""

import importlib.util
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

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
        # The pairing screen of the release build, as `uiautomator` dumped it: "Codes go through",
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


if __name__ == "__main__":
    unittest.main()
