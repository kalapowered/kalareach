"""Prints the state of one session of the command line's JSON session list.

Reads the list on standard input and takes the session's identifier as its one argument. Prints the
state word (creating, live, closing or closed) and exits 0; prints nothing and exits 1 when the list
is not JSON or does not show that session exactly once with a state. Ask the command line for closed
sessions too (`list --include-closed`), or a closed session is not in the list.
"""
import json
import sys


def main(argv):
    if len(argv) != 2 or not argv[1]:
        return 2
    try:
        document = json.load(sys.stdin)
    except ValueError:
        return 1
    sessions = document.get("sessions") if isinstance(document, dict) else None
    if not isinstance(sessions, list):
        return 1
    found = [s for s in sessions if isinstance(s, dict) and s.get("session_id") == argv[1]]
    if len(found) != 1 or not isinstance(found[0].get("state"), str):
        return 1
    print(found[0]["state"])
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
