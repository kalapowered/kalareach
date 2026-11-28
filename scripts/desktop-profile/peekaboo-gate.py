"""Says whether the screen-reading program holds the two grants the leg needs.

Reads the program's permissions report (JSON) on standard input. Prints "GRANTED" and exits 0, or
prints "PEEKABOO GRANT MISSING: <names>" and exits 1. A report that cannot be read is a refusal.
"""
import json
import sys

REQUIRED = ("Screen Recording", "Accessibility")


def main():
    try:
        document = json.load(sys.stdin)
        entries = document["data"]["permissions"]
        granted = {e.get("name"): e.get("isGranted") for e in entries if isinstance(e, dict)}
    except (ValueError, KeyError, TypeError):
        print("PEEKABOO GRANT MISSING: the permissions report cannot be read")
        return 1
    missing = [name for name in REQUIRED if granted.get(name) is not True]
    if missing: print("PEEKABOO GRANT MISSING: " + ", ".join(missing)); return 1  # guard:peekaboo-grant-missing
    print("GRANTED")
    return 0


if __name__ == "__main__":
    sys.exit(main())
