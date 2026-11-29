#!/usr/bin/env python3
"""Shows that the push run's scan keeps every mark of a credential out of the artefacts.

    python3 -I scripts/lib/push-scan-check.py

Each case builds a run's folders in a temporary folder of its own, runs the scan in this process,
and reads what was printed and what was copied. The scan's call to `adb` is a stand-in that
answers from the case, so nothing is started and nothing is signalled.
"""

import base64
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.dont_write_bytecode = True

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("push_scan", HERE / "push-scan.py")
push_scan = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(push_scan)

DASHES = "-" * 5
BODY = base64.b64encode(os.urandom(1200)).decode()
KEY_ID = "0123456789abcdef0123456789abcdef01234567"
EMAIL = "sender@demo-project.iam.gserviceaccount.com"
TOKEN = "dGhlLXRva2Vu:" + "A" * 20 + "-_" * 60
LINES = [BODY[at : at + 64] for at in range(0, len(BODY), 64)]
PEM = DASHES + "BEGIN " + "PRIVATE" + " KEY" + DASHES + "\n" + "\n".join(LINES) + "\n"
PEM += DASHES + "END " + "PRIVATE" + " KEY" + DASHES + "\n"


def adb_with(token_xml, code=0):
    def run(command, **_):
        run.calls.append(command)
        return subprocess.CompletedProcess(command, code, token_xml, "")

    run.calls = []
    return run


class Case:
    def __init__(self):
        self._folder = tempfile.TemporaryDirectory()
        root = Path(self._folder.name)
        self.raw, self.out, self.state = root / "raw", root / "out", root / "state"
        for folder in (self.raw, self.state):
            folder.mkdir()
        self.sender = root / "sender.json"
        self.sender.write_text(
            json.dumps({"private_key": PEM, "private_key_id": KEY_ID, "client_email": EMAIL})
        )
        self.said = []

    def put(self, folder, name, text):
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="latin-1")
        return path

    def scan(self, *extra, runner=None):
        arguments = ["--raw", str(self.raw), "--out", str(self.out), "--state", str(self.state)]
        code = push_scan.main(arguments + list(extra), runner or adb_with(""), self.said.append)
        return code, "\n".join(self.said)

    def copied(self):
        return sorted(
            str(path.relative_to(self.out)) for path in self.out.rglob("*") if path.is_file()
        )

    def close(self):
        self._folder.cleanup()


class PushScan(unittest.TestCase):
    def case(self):
        made = Case()
        self.addCleanup(made.close)
        return made

    def test_a_clean_run_is_copied_whole_with_the_state_logs_beside_it(self):
        c = self.case()
        c.put(c.raw, "logcat.log", "an ordinary line\n")
        c.put(c.raw, "recorded/inject-1.json", "{}")
        c.put(c.state, "push.log", "the gateway\n")
        c.put(c.state, "send-gate.log", "attempt 1\n")
        code, said = c.scan("--sender", str(c.sender))
        self.assertEqual(code, 0, said)
        self.assertEqual(
            c.copied(),
            ["gateway.log", "logcat.log", "recorded/inject-1.json", "send-gate.log"],
        )
        self.assertIn("token-scan=no", said)

    def test_each_mark_keeps_its_file_back_and_names_the_file_and_the_kind_only(self):
        spliced = BODY[100:140]
        escaped = "\\n".join(BODY[at : at + 15] for at in range(10, 70, 15))
        split = "\n".join(BODY[at : at + 15] for at in range(10, 70, 15))
        marks = {
            "private-key-header": DASHES + "BEGIN " + "PRIVATE" + " KEY" + DASHES,
            "access-token": "Bearer ya29." + "a0AfH6" * 8,
            "key-body": "key " + spliced,
            "key-body-escaped": "key " + escaped,
            "key-body-split": "key " + split,
            "key-id": "id " + KEY_ID,
            "client-email": "mail " + EMAIL,
            "token-shape": 'registration_token="' + TOKEN + '"',
        }
        for label, text in marks.items():
            with self.subTest(label):
                c = self.case()
                c.put(c.raw, "bad.log", "before\n" + text + "\nafter\n")
                c.put(c.raw, "good.log", "nothing here\n")
                code, said = c.scan("--sender", str(c.sender))
                self.assertEqual(code, 2, said)
                self.assertEqual(c.copied(), ["good.log"])
                self.assertIn("scan hit file=bad.log kind=", said)
                for value in (BODY[100:140], KEY_ID, EMAIL, "ya29.", TOKEN):
                    self.assertNotIn(value, said)

    def test_the_phone_token_is_read_through_adb_and_is_a_mark(self):
        c = self.case()
        c.put(c.raw, "run.txt", "token=short-made-up-value\n")
        runner = adb_with('<map><string name="registration_token">short-made-up-value</string></map>')
        code, said = c.scan("--adb", "adb", "--serial", "emulator-5596", "--app", "to.kala.reach", runner=runner)
        self.assertEqual(code, 2, said)
        self.assertIn("token-scan=yes", said)
        self.assertIn("scan hit file=run.txt kind=token", said)
        self.assertNotIn("short-made-up-value", said)
        self.assertEqual(
            runner.calls,
            [["adb", "-s", "emulator-5596", "shell", "run-as", "to.kala.reach", "cat", push_scan.TOKEN_STORE]],
        )
        self.assertEqual(c.copied(), [])

    def test_a_token_that_cannot_be_read_copies_nothing(self):
        for runner in (adb_with("", 1), adb_with("<map></map>"), adb_with('<string name="registration_token_at_ms">1</string>')):
            c = self.case()
            c.put(c.raw, "clean.log", "fine\n")
            code, said = c.scan("--adb", "adb", "--serial", "s", "--app", "a", runner=runner)
            self.assertEqual(code, 2, said)
            self.assertIn("scan refused reason=token-unreadable", said)
            self.assertEqual(c.copied(), [])

    def test_a_sender_that_cannot_be_read_copies_nothing(self):
        c = self.case()
        c.put(c.raw, "clean.log", "fine\n")
        code, said = c.scan("--sender", str(c.raw / "absent.json"))
        self.assertEqual((code, c.copied()), (2, []))
        self.assertIn("reason=sender-unreadable", said)

    def test_the_state_inventory_reads_the_named_places_and_no_others(self):
        c = self.case()
        c.put(c.state, "wrangler-logs/log.txt", "key " + KEY_ID)
        c.put(c.state, "registry/one", "clean")
        c.put(c.state, "tmp/miniflare/x", "mail " + EMAIL)
        c.put(c.state, "push/v3/observability/trace", "id " + KEY_ID)
        # What holds the account, the gate's secret and the local state's registration is not read.
        c.put(c.state, "push.env", PEM + KEY_ID)
        c.put(c.state, "send-gate.token", KEY_ID)
        c.put(c.state, "push/v3/do/store", TOKEN)
        code, said = c.scan("--sender", str(c.sender))
        self.assertEqual(code, 2, said)
        for name in ("wrangler-logs/log.txt", "tmp/miniflare/x", "push/v3/observability/trace"):
            self.assertIn(f"scan hit file={name} ", said)
        for name in ("push.env", "send-gate.token", "push/v3/do/store", "registry/one"):
            self.assertNotIn(name + " ", said.replace("listed folder=registry", ""))
        self.assertIn("scan listed folder=registry files=1", said)
        self.assertEqual(c.copied(), [])

    def test_a_log_of_the_state_with_a_mark_is_not_copied(self):
        c = self.case()
        c.put(c.state, "push.log", "mail " + EMAIL)
        c.put(c.raw, "ok.log", "fine")
        code, said = c.scan("--sender", str(c.sender))
        self.assertEqual((code, c.copied()), (2, ["ok.log"]))
        self.assertIn("scan hit file=gateway.log kind=client-email", said)

    def test_a_link_and_an_unreadable_file_are_kept_back(self):
        c = self.case()
        c.put(c.raw, "real.log", "fine")
        os.symlink(c.raw / "real.log", c.raw / "link.log")
        locked = c.put(c.raw, "locked.log", "fine")
        os.chmod(locked, 0)
        self.addCleanup(os.chmod, locked, 0o600)
        code, said = c.scan()
        self.assertEqual(code, 2, said)
        self.assertIn("scan hit file=link.log kind=not-a-plain-file", said)
        self.assertIn("scan hit file=locked.log kind=unreadable", said)
        self.assertEqual(c.copied(), ["real.log"])

    def test_the_run_log_is_read_in_place_and_never_copied(self):
        c = self.case()
        log = c.put(c.raw.parent, "run.log", "id " + KEY_ID)
        code, said = c.scan("--in-place", str(log), "--sender", str(c.sender))
        self.assertEqual((code, c.copied()), (2, []))
        self.assertIn("scan hit file=run.log kind=key-id", said)

    def test_the_bytes_that_were_checked_are_the_bytes_that_are_copied(self):
        c = self.case()
        grown = c.put(c.raw, "grows.log", "an ordinary line\n")
        checked = push_scan.kinds_in

        def check_then_grow(text, exact, windows):
            found = checked(text, exact, windows)
            if "ordinary" in text:
                with open(grown, "a", encoding="latin-1") as handle:
                    handle.write("mail " + EMAIL + "\n")
            return found

        with mock.patch.object(push_scan, "kinds_in", check_then_grow):
            code, said = c.scan("--sender", str(c.sender))
        self.assertEqual(code, 0, said)
        self.assertEqual((c.out / "grows.log").read_bytes(), b"an ordinary line\n")

    def test_a_folder_that_cannot_be_read_is_kept_back_and_an_absent_one_is_not(self):
        c = self.case()
        c.put(c.raw, "fine.log", "fine")
        c.put(c.raw, "locked/inside.log", "fine")
        c.put(c.state, "tmp/inside", "fine")
        for folder in (c.raw / "locked", c.state / "tmp"):
            os.chmod(folder, 0)
            self.addCleanup(os.chmod, folder, 0o700)
        code, said = c.scan()
        self.assertEqual(code, 2, said)
        self.assertIn("scan hit file=locked kind=unreadable", said)
        self.assertIn("scan hit file=tmp kind=unreadable", said)
        self.assertIn("scan listed folder=registry files=0", said)
        self.assertNotIn("file=registry", said)
        self.assertEqual(c.copied(), ["fine.log"])
        clean = self.case()
        clean.put(clean.raw, "fine.log", "fine")
        code, said = clean.scan()
        self.assertEqual((code, clean.copied()), (0, ["fine.log"]), said)

    def test_a_raw_root_that_is_missing_or_a_link_refuses_the_scan(self):
        c = self.case()
        shutil.rmtree(c.raw)
        code, said = c.scan()
        self.assertEqual(code, 2, said)
        self.assertIn("scan refused reason=raw-unreadable", said)
        elsewhere = self.case()
        elsewhere.put(elsewhere.raw, "inside.log", "fine")
        linked = self.case()
        shutil.rmtree(linked.raw)
        os.symlink(elsewhere.raw, linked.raw)
        code, said = linked.scan()
        self.assertEqual((code, linked.copied()), (2, []), said)
        self.assertIn("scan refused reason=linked-root", said)
        self.assertNotIn("inside.log", said)

    def test_a_linked_state_folder_is_not_followed(self):
        c = self.case()
        outside = self.case()
        outside.put(outside.raw, "secret.log", "id " + KEY_ID)
        outside.put(outside.raw, "tmp/x", "id " + KEY_ID)
        os.symlink(outside.raw, c.state / "tmp")
        os.symlink(outside.raw, c.state / "push")
        c.put(c.raw, "fine.log", "fine")
        code, said = c.scan("--sender", str(c.sender))
        self.assertEqual(code, 2, said)
        self.assertIn("scan hit file=tmp kind=linked-folder", said)
        self.assertIn("scan hit file=push/v3/observability kind=linked-folder", said)
        self.assertNotIn("secret.log", said)
        self.assertEqual((outside.raw / "secret.log").read_text(), "id " + KEY_ID)
        linked_state = self.case()
        os.rmdir(linked_state.state)
        os.symlink(outside.raw, linked_state.state)
        code, said = linked_state.scan()
        self.assertEqual((code, linked_state.copied()), (2, []), said)
        self.assertIn("scan refused reason=linked-root", said)

    def test_a_link_at_a_destination_is_not_written_through(self):
        c = self.case()
        elsewhere = self.case()
        victim = elsewhere.put(elsewhere.raw, "victim.txt", "keep")
        c.put(c.raw, "recorded/inject-1.json", "{}")
        c.put(c.raw, "a.log", "fine")
        c.put(c.raw, "b.log", "fine")
        c.out.mkdir()
        os.symlink(elsewhere.raw, c.out / "recorded")
        os.symlink(victim, c.out / "a.log")
        code, said = c.scan()
        self.assertEqual(code, 2, said)
        self.assertIn("scan hit file=recorded/inject-1.json kind=destination-is-a-link", said)
        self.assertIn("scan hit file=a.log kind=destination-is-a-link", said)
        self.assertEqual(victim.read_text(), "keep")
        self.assertEqual(sorted(path.name for path in elsewhere.raw.iterdir()), ["victim.txt"])
        self.assertEqual((c.out / "b.log").read_text(), "fine")

    def test_a_file_that_is_held_back_leaves_no_earlier_copy(self):
        c = self.case()
        c.put(c.raw, "bad.log", "mail " + EMAIL)
        c.put(c.raw, "good.log", "fine")
        earlier = c.put(c.out, "bad.log", "from an earlier run")
        code, said = c.scan("--sender", str(c.sender))
        self.assertEqual(code, 2, said)
        self.assertFalse(earlier.exists(), said)
        self.assertEqual(c.copied(), ["good.log"])

    def test_a_linked_output_folder_refuses_the_scan_and_nothing_is_written_through_it(self):
        c = self.case()
        elsewhere = self.case()
        keep = elsewhere.put(elsewhere.raw, "keep.txt", "keep")
        earlier = elsewhere.put(elsewhere.raw, "bad.log", "a file that is not ours")
        c.put(c.raw, "good.log", "fine")
        c.put(c.raw, "bad.log", "mail " + EMAIL)
        os.symlink(elsewhere.raw, c.out)
        code, said = c.scan("--sender", str(c.sender))
        self.assertEqual(code, 2, said)
        self.assertIn("scan refused reason=linked-output", said)
        self.assertEqual(sorted(path.name for path in elsewhere.raw.iterdir()), ["bad.log", "keep.txt"])
        self.assertEqual((keep.read_text(), earlier.read_text()), ("keep", "a file that is not ours"))
        dangling = self.case()
        os.symlink(dangling.raw.parent / "nowhere", dangling.out)
        dangling.put(dangling.raw, "good.log", "fine")
        code, said = dangling.scan()
        self.assertEqual(code, 2, said)
        self.assertIn("scan refused reason=linked-output", said)
        self.assertFalse((dangling.raw.parent / "nowhere").exists())

    def test_a_linked_output_folder_is_refused_when_it_is_named_with_trailing_components(self):
        for tail in ("/", "/."):
            c = self.case()
            elsewhere = self.case()
            same_name = elsewhere.put(elsewhere.raw, "good.log", "a file that is not ours")
            earlier = elsewhere.put(elsewhere.raw, "bad.log", "another file that is not ours")
            c.put(c.raw, "good.log", "fine")
            c.put(c.raw, "bad.log", "mail " + EMAIL)
            os.symlink(elsewhere.raw, c.out)
            said = []
            arguments = ["--raw", str(c.raw), "--out", str(c.out) + tail, "--state", str(c.state)]
            code = push_scan.main(arguments + ["--sender", str(c.sender)], adb_with(""), said.append)
            lines = "\n".join(said)
            self.assertEqual(code, 2, (tail, lines))
            self.assertIn("scan refused reason=linked-output", lines, tail)
            self.assertEqual(
                sorted(path.name for path in elsewhere.raw.iterdir()), ["bad.log", "good.log"], tail
            )
            self.assertEqual(same_name.read_text(), "a file that is not ours", tail)
            self.assertEqual(earlier.read_text(), "another file that is not ours", tail)

    def test_a_linked_raw_or_state_root_is_refused_when_it_is_named_with_trailing_components(self):
        for flag in ("--raw", "--state"):
            for tail in ("/", "/."):
                c = self.case()
                elsewhere = self.case()
                elsewhere.put(elsewhere.raw, "inside.log", "fine")
                elsewhere.put(elsewhere.raw, "push.log", "fine")
                linked = c.raw if flag == "--raw" else c.state
                shutil.rmtree(linked)
                os.symlink(elsewhere.raw, linked)
                arguments = {"--raw": str(c.raw), "--out": str(c.out), "--state": str(c.state)}
                arguments[flag] += tail
                said = []
                code = push_scan.main(
                    [part for pair in arguments.items() for part in pair], adb_with(""), said.append
                )
                lines = "\n".join(said)
                self.assertEqual((code, c.copied()), (2, []), (flag, tail, lines))
                self.assertIn("scan refused reason=linked-root", lines, (flag, tail))
                self.assertEqual(
                    sorted(path.name for path in elsewhere.raw.iterdir()),
                    ["inside.log", "push.log"],
                    (flag, tail),
                )

    def test_a_root_named_with_a_parent_part_is_refused_and_no_folder_is_touched(self):
        for flag in ("--raw", "--out", "--state"):
            c = self.case()
            root = c.raw.parent
            os.makedirs(root / "other" / "child")
            os.symlink(root / "other" / "child", root / "link")
            for place, folder in (("here", root), ("there", root / "other")):
                for name in ("raw", "out", "state"):
                    for leaf in ("good.log", "bad.log", "push.log"):
                        c.put(folder / name, leaf, "kept " + place + " " + leaf)
            c.put(c.raw, "bad.log", "mail " + EMAIL)

            def files():
                return {
                    str(path.relative_to(root)): path.read_text(encoding="latin-1")
                    for path in sorted(root.rglob("*"))
                    if path.is_file()
                }

            before = files()
            arguments = {"--raw": str(c.raw), "--out": str(c.out), "--state": str(c.state)}
            arguments[flag] = str(root / "link" / ".." / flag[2:])  # the file system's folder is other/
            said = []
            code = push_scan.main(
                [part for pair in arguments.items() for part in pair] + ["--sender", str(c.sender)],
                adb_with(""),
                said.append,
            )
            lines = "\n".join(said)
            self.assertEqual(files(), before, (flag, lines))
            self.assertEqual(code, 2, (flag, lines))
            self.assertIn("scan refused reason=parent-part-in-root", lines, flag)

    def test_a_state_path_that_cannot_be_looked_at_is_kept_back_and_not_taken_for_absent(self):
        everything = ["push.log", "send-gate.log", "wrangler-logs", "registry", "tmp", "push/v3/observability"]
        for label, parts, held, copied in (
            ("state", (), everything, ["fine.log"]),
            ("push", ("push",), ["push/v3/observability"], ["fine.log", "gateway.log"]),
            ("v3", ("push", "v3"), ["push/v3/observability"], ["fine.log", "gateway.log"]),
        ):
            with self.subTest(label):
                c = self.case()
                c.put(c.raw, "fine.log", "fine")
                c.put(c.state, "push.log", "the gateway\n")
                c.put(c.state, "push/v3/observability/trace", "id " + KEY_ID)
                folder = c.state.joinpath(*parts)
                os.chmod(folder, 0)
                self.addCleanup(os.chmod, folder, 0o700)
                code, said = c.scan("--sender", str(c.sender))
                self.assertEqual(code, 2, said)
                for name in held:
                    self.assertIn(f"scan hit file={name} kind=unreadable", said)
                self.assertEqual(c.copied(), copied, said)

    def test_what_an_earlier_run_copied_for_a_folder_that_is_held_back_goes_and_no_link_is_followed(self):
        c = self.case()
        elsewhere = self.case()
        c.put(c.raw, "fine.log", "fine")
        c.put(c.raw, "locked/inside.log", "fine")
        c.put(c.raw, "driving-test.xcresult/Info.plist", "fine")
        c.put(c.raw, "driving-test.xcresult/Data/data.0", "fine")
        code, said = c.scan()
        self.assertEqual(code, 0, said)
        self.assertEqual(len(c.copied()), 4, said)
        # The next run: one folder cannot be read, a result bundle is now a link, and a folder of the
        # artefacts above another that cannot be read is a link to a place that is not ours.
        os.chmod(c.raw / "locked", 0)
        self.addCleanup(os.chmod, c.raw / "locked", 0o700)
        shutil.rmtree(c.raw / "driving-test.xcresult")
        os.symlink(elsewhere.raw, c.raw / "driving-test.xcresult")
        c.put(c.raw, "shared/sub/inside.log", "fine")
        os.chmod(c.raw / "shared/sub", 0)
        self.addCleanup(os.chmod, c.raw / "shared/sub", 0o700)
        keep = elsewhere.put(elsewhere.raw, "sub/x.txt", "keep")
        os.symlink(elsewhere.raw, c.out / "shared")
        c.said.clear()
        code, said = c.scan()
        self.assertEqual(code, 2, said)
        self.assertIn("scan hit file=locked kind=unreadable", said)
        self.assertIn("scan hit file=driving-test.xcresult kind=not-a-plain-file", said)
        self.assertIn("scan hit file=shared/sub kind=unreadable", said)
        self.assertFalse((c.out / "locked").exists(), said)
        self.assertFalse((c.out / "driving-test.xcresult").exists(), said)
        self.assertEqual((c.out / "fine.log").read_text(), "fine")
        self.assertTrue((c.out / "shared").is_symlink())
        self.assertTrue(keep.exists(), said)
        self.assertEqual(keep.read_text(), "keep")
        self.assertEqual(sorted(path.name for path in elsewhere.raw.iterdir()), ["sub"])

    def test_a_raw_folder_that_cannot_be_listed_removes_nothing_of_the_artefacts(self):
        c = self.case()
        c.put(c.out, "run.log", "this run's log")
        c.put(c.out, "earlier/inside.log", "an earlier run")
        c.put(c.raw, "x.log", "fine")
        os.chmod(c.raw, 0)
        self.addCleanup(os.chmod, c.raw, 0o700)
        code, said = c.scan()
        self.assertEqual(code, 2, said)
        self.assertIn("scan hit file=. kind=unreadable", said)
        self.assertEqual(c.copied(), ["earlier/inside.log", "run.log"])

    def test_copies_are_private(self):
        c = self.case()
        c.put(c.raw, "a/b.log", "fine")
        c.scan()
        self.assertEqual(os.stat(c.out / "a/b.log").st_mode & 0o077, 0)
        self.assertEqual(os.stat(c.out / "a").st_mode & 0o077, 0)


if __name__ == "__main__":
    unittest.main()
