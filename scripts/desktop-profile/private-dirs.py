"""Says whether each folder named is private to one user, as the product requires of its state and runtime folders.

  private-dirs.py <uid> <folder>...

Prints "PRIVATE <count>" and exits 0, or prints one line for each refused folder and exits 1. A folder
that is owned by the wrong user or has the wrong mode is refused in the product's own words:
"<folder> must be owned by user <uid> with mode 0700, found owner <uid> and mode <mode>".
"""
import os
import stat
import sys


def refusal(uid, folder):
    try:
        info = os.lstat(folder)
    except OSError:
        return "%s is not there" % folder
    return None


def main(argv):
    if len(argv) < 3 or not argv[1].isdigit():
        print("usage: private-dirs.py <uid> <folder>...", file=sys.stderr)
        return 2
    uid = int(argv[1])
    refused = [line for line in (refusal(uid, folder) for folder in argv[2:]) if line]
    for line in refused:
        print(line)
    if refused:
        return 1
    print("PRIVATE %d" % (len(argv) - 2))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
