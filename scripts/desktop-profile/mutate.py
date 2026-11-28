"""Lists or removes the guard lines of this folder's scripts.

  mutate.py list <folder>             one "<file> <tag>" line per tagged guard line
  mutate.py remove <folder> <tag>...  in the given folder, replaces each named guard line by a line
                                      that does nothing (":" in a shell script, "pass" in Python)
  mutate.py remove-all <folder>       the same for every tagged line

A guard line ends in a comment "guard:<tag>". The tag must appear exactly once in the folder.
"""
import os
import re
import sys

TAG = re.compile(r"\s#\s*guard:([a-z0-9-]+)\s*$")
FILES = (".sh", ".py")


def scripts(folder):
    return sorted(n for n in os.listdir(folder) if n.endswith(FILES) and n not in ("mutate.py", "scan.py", "guards-check.sh"))


def tagged(folder):
    found = []
    for name in scripts(folder):
        with open(os.path.join(folder, name), encoding="utf-8") as handle:
            for number, line in enumerate(handle):
                match = TAG.search(line.rstrip("\n"))
                if match:
                    found.append((name, number, match.group(1)))
    return found


def replace(folder, wanted):
    by_file = {}
    for name, number, tag in tagged(folder):
        if tag in wanted:
            by_file.setdefault(name, []).append((number, tag))
    done = sorted(tag for items in by_file.values() for _, tag in items)
    if done != sorted(wanted):
        print("each tag must appear exactly once; found %s for %s" % (done, sorted(wanted)), file=sys.stderr)
        return 1
    for name, items in by_file.items():
        path = os.path.join(folder, name)
        with open(path, encoding="utf-8") as handle:
            lines = handle.readlines()
        for number, _ in items:
            indent = lines[number][: len(lines[number]) - len(lines[number].lstrip())]
            lines[number] = indent + ("pass" if name.endswith(".py") else ":") + "\n"
        with open(path, "w", encoding="utf-8") as handle:
            handle.writelines(lines)
    return 0


def main(argv):
    if len(argv) >= 3 and argv[1] == "list":
        tags = [tag for _, _, tag in tagged(argv[2])]
        if len(tags) != len(set(tags)):
            print("a tag appears twice", file=sys.stderr)
            return 1
        for name, _, tag in tagged(argv[2]):
            print(name, tag)
        return 0
    if len(argv) >= 4 and argv[1] == "remove":
        return replace(argv[2], argv[3:])
    if len(argv) == 3 and argv[1] == "remove-all":
        return replace(argv[2], [tag for _, _, tag in tagged(argv[2])])
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
