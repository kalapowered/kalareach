"""Says whether one session of the daemon's list is bound to a desktop.

Reads the output of the command line's JSON session list on standard input and takes the session's
identifier as its one argument. Prints "OK <session> <display number> <desktop session>" and exits 0,
or prints "NO RECEIPT: <reason>" and exits 1. Each refusal is one line tagged "guard:<name>", which
the folder's check removes in turn to show that a case notices.
"""
import json
import sys


def main(argv):
    if len(argv) != 2 or not argv[1]:
        print("NO RECEIPT: the session identifier is missing")
        return 2
    try:
        document = json.load(sys.stdin)
    except ValueError:
        print("NO RECEIPT: the list is not JSON")
        return 1
    sessions = document.get("sessions") if isinstance(document, dict) else None
    if not isinstance(sessions, list):
        print("NO RECEIPT: the list holds no sessions field")
        return 1
    found = [s for s in sessions if isinstance(s, dict) and s.get("session_id") == argv[1]]
    if len(found) != 1: print("NO RECEIPT: the session is not listed exactly once"); return 1  # guard:receipt-listed
    session = found[0]
    if session.get("worker_profile") != "desktop_bound": print("NO RECEIPT: the session is not desktop_bound"); return 1  # guard:receipt-bound
    desktop = session.get("desktop")
    desktop_id = desktop.get("desktop_session_id") if isinstance(desktop, dict) else None
    if not isinstance(desktop_id, str) or not desktop_id: print("NO RECEIPT: the session has no desktop session identifier"); return 1  # guard:receipt-desktop-id
    print("OK %s %s %s" % (argv[1], session.get("display_number"), desktop_id))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
