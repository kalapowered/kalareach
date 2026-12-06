# The signature edits of the reader patch that the cases need to compile, with no behaviour: ReadKey takes the top-level argument, and the
# input loop passes it; the editor reads its own platform flag. Applied to an unpacked upstream tree, for the red run.
#   usage: python3 -I red-edits.py <unpacked upstream tree>
import sys

path = sys.argv[1] + "/PSReadLine/ReadLine.cs"
with open(path, encoding="utf-8-sig") as f:
    text = f.read()
edits = [
    ("        internal static PSKeyInfo ReadKey()\n",
     "        internal static PSKeyInfo ReadKey(bool topLevel = false)\n"),
    ("                    var key = ReadKey();\n                    ProcessOneKey(key, _dispatchTable",
     "                    var key = ReadKey(topLevel: true);\n                    ProcessOneKey(key, _dispatchTable"),
    ("_singleton._inputAccepted && RuntimeInformation.IsOSPlatform(OSPlatform.Windows))",
     "_singleton._inputAccepted && _singleton._krWindows)"),
]
for old, new in edits:
    assert text.count(old) == 1, old[:60]
    text = text.replace(old, new)
with open(path, "w", encoding="utf-8-sig") as f:
    f.write(text)
