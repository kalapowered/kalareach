"""Scans the folder's scripts for a way to signal, remove or reach what the leg did not start.

  scan.py <folder>

The scope is exactly this: every .sh, .py, .js, .cjs and .mjs file of the folder except this file and
guards-check.sh (the check's own supervisor, which ends nothing). A line that is only a comment is
skipped (a shebang line starts with a hash). A hit is printed as "file:line: reason"
and the exit status is 1. The list is a tripwire for a mistake, not a sandbox: it cannot prove that
no other way exists, which is why the check also replaces every substituted program by a stub.

Allowed exceptions, by name: programs.sh holds the program paths (and the word of the signal
program); bounded.py is the only file with a subprocess, and has exactly one process start.
"""
import os
import re
import sys

ALWAYS = [
    (r"\bkill\b", "a signal command"), (r"\bpkill\b", "a process chosen by name"),
    (r"\bkillall\b", "a process chosen by name"), (r"\blaunchctl\b", "a service manager"),
    (r"\bsystemctl\b", "a service manager"), (r"\bsimctl\b", "a simulator command"),
    (r"\bprlctl\b", "a virtual machine command"), (r"\bosascript\b", "a script host"),
    (r"\btccutil\b", "a privacy database command"), (r"\bsudo\b", "a privileged command"),
    (r"\beval\b", "an evaluated string"), (r"\bxargs\b", "a built command line"),
    (r"\b(?:sh|bash|zsh)\s+-c\b", "a command string"),
    (r"\bos\.(?:system|kill|killpg|posix_spawn|exec\w*|spawn\w*)\b", "a process call"),
    (r"\bpthread_kill\b", "a signal call"), (r"\bchild_process\b", "a process module"),
    (r"\bprocess\.kill\b", "a signal call"), (r"\.kill\(", "a signal call"),
    (r"\.terminate\(", "a signal call"), (r"\bsubprocess\b", "a process module"),
    (r"\bPopen\b", "a process start"),
]
BARE = re.compile(r"(?<![\w$./{-])(kr|ps|peekaboo|screencapture|plutil|lsof)(?![\w.-])")
ABSOLUTE = re.compile(r"(?<![\w$./-])/(?:usr/(?:local/)?s?bin|s?bin|opt/homebrew/bin)/\w")
EXEMPT = {"scan.py", "guards-check.sh"}
KILL_WORD_FILES = {"programs.sh"}
PROCESS_FILES = {"bounded.py"}
PROCESS_PATTERNS = (r"\.kill\(", r"\.terminate\(", r"\bsubprocess\b", r"\bPopen\b")


def check_file(folder, name):
    problems = []
    with open(os.path.join(folder, name), encoding="utf-8") as handle:
        lines = handle.read().split("\n")
    for number, line in enumerate(lines, start=1):
        stripped = line.strip()
        if not stripped or stripped.startswith(("#", "//", "*", "/*")):
            continue
        code = re.sub(r"\s#\s*guard:[a-z0-9-]+\s*$", "", line)
        for pattern, reason in ALWAYS:
            tested = code.replace(".kill(", "") if name in PROCESS_FILES else code
            if not re.search(pattern, tested):
                continue
            if pattern == r"\bkill\b" and name in KILL_WORD_FILES:
                continue
            if pattern in PROCESS_PATTERNS and name in PROCESS_FILES:
                continue
            problems.append("%s:%d: %s" % (name, number, reason))
        if name != "programs.sh" and ABSOLUTE.search(code):
            problems.append("%s:%d: an absolute tool path outside programs.sh" % (name, number))
        if BARE.search(code):
            problems.append("%s:%d: a bare program name that is not a variable" % (name, number))
    if name in PROCESS_FILES:
        starts = sum(1 for line in lines if "Popen(" in line and not line.strip().startswith("#"))
        if starts != 1:
            problems.append("%s: expected exactly one process start, found %d" % (name, starts))
    return problems


def main(argv):
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    problems = []
    for name in sorted(os.listdir(argv[1])):
        if name.endswith((".sh", ".py", ".js", ".cjs", ".mjs")) and name not in EXEMPT:
            problems.extend(check_file(argv[1], name))
    for problem in problems:
        print(problem)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
