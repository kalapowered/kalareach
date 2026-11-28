"""Says whether the screen-reading program's window list shows a window of the program asked about.

Reads the program's JSON window list (for one process number) on standard input. Prints
"WINDOWS <count>" and exits 0, or prints "NO WINDOW: <reason>" and exits 1.
"""
import json
import sys


def main():
    try:
        document = json.load(sys.stdin)
    except ValueError:
        print("NO WINDOW: the window list is not JSON")
        return 1
    data = document.get("data") if isinstance(document, dict) else None
    windows = data.get("windows") if isinstance(data, dict) else None
    if not isinstance(windows, list): print("NO WINDOW: the window list holds no windows field"); return 1  # guard:window-list-form
    if not windows: print("NO WINDOW: the list is empty"); return 1  # guard:window-listed
    print("WINDOWS %d" % len(windows))
    return 0


if __name__ == "__main__":
    sys.exit(main())
