"""Runs one program for at most a given number of seconds.

Usage: bounded.py <seconds> -- <program> [arguments...]

The program's output and input are this process's own. When the bound passes, the program that this
process started is asked to end, and after DP_BOUND_GRACE seconds (default 5) it is forced to; both
steps address the process object held here, never a number read elsewhere or a name. Exits with the
program's own status, or 124 when the bound ended it, or 125 when it could not start.
"""
import os
import subprocess
import sys


def main(argv):
    if len(argv) < 4 or argv[2] != "--":
        print("usage: bounded.py <seconds> -- <program> [arguments...]", file=sys.stderr)
        return 125
    seconds = float(argv[1])
    grace = float(os.environ.get("DP_BOUND_GRACE", "5"))
    try:
        child = subprocess.Popen(argv[3:])  # the folder's only Popen
    except OSError as error:
        print("could not start %s: %s" % (argv[3], error), file=sys.stderr)
        return 125
    try:
        return child.wait(timeout=seconds)
    except subprocess.TimeoutExpired:
        print("TIMED OUT after %g s: %s" % (seconds, os.path.basename(argv[3])), file=sys.stderr)
        child.terminate()
        try:
            child.wait(timeout=grace)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()
        return 124


if __name__ == "__main__":
    sys.exit(main(sys.argv))
