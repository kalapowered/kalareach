#!/usr/bin/env bash
# Installs the debug Android application on a running device, starts it, and shows that it runs.
#
#   scripts/android-app-launch.sh <the .apk> <screenshot.png> --serial <adb serial>
#
# A build that packages the application says nothing of whether the phone can start it: a library
# that does not load, a plugin the system cannot instantiate and a page that never opens all leave a
# green build. This holds, one condition at a time, that on the device
#
#   * the device is quiet before the application is installed and again before it is started: its
#     low-memory killer has ended no process for 20 seconds by the device's own clock and log, the
#     looks at that log have covered those 20 seconds without a gap (each look's log reaches back
#     to the time of the look before it, so a kill that left the log between two looks cannot have
#     gone unseen), and at least 1536 MiB of memory are available to the system (its
#     /proc/meminfo). A device whose own programs are still starting, after its boot or after an
#     install, fills its memory, and the killer then ends the application with them. The figures of
#     the last full look are printed, and a device that is not quiet by the deadline fails the run
#     with them;
#   * the application installs and its main activity starts;
#   * the application's process is running with native code mapped from its package, which is the
#     Rust library (libcompanion_tauri.so): the package stores it uncompressed and the system maps
#     it from there, so its mapping is named for the package and not for the library;
#   * the web view has opened its debugging socket and lists the interface's own document, titled
#     as the interface titles it (KalaReach), which the application's own protocol served
#     (tauri.localhost) and the Rust shell loaded: an error page or a blank document has another
#     title or another address;
#   * the interface has mounted: the document's root, which index.html leaves empty, holds what the
#     interface's script drew, and the page has text on it, read over the web view's debugging
#     protocol;
#   * the screen shows the page: below the status bar it is more than a blank field;
#   * the system logged no fatal exception or signal for the application's own process (a crash of
#     another process of the device is not looked for), and the process is still the one that was
#     started;
#
# and saves a screenshot of the screen to the path given: the very frame that was found to show the
# page, so it is taken while that condition holds and not after other checks. Each wait ends when its
# condition holds; the deadline (KR_LAUNCH_DEADLINE, 240 seconds) only ends a step that is hung, or
# the wait for a device that does not become quiet, and the message names the condition. A call of adb that has not returned by the deadline of the wait it
# is made in (or by the deadline, outside a wait; four times it for the install, thirty seconds at
# most for the clean-up) is ended, and counts as a call the device did not answer. A process that ends is not waited out: once the application has a process, every wait
# stops when that process is found gone and says how it ended, from the device's log (a crash, or a
# device short of memory that kills the application's web view renderer or the application itself).
# A question to the device that it does not answer is asked again, within the deadline of the wait
# it is asked in, or within one deadline for the two looks that follow the last wait together, and
# is not taken for a process that is gone. The device is named by its serial (--serial, or ANDROID_SERIAL),
# never taken for being the first one listed: it is the caller's, it is not started or stopped
# here, a copy of the application already on it is uninstalled first, with its data, and the
# application is uninstalled again when this ends.
#
# It needs `adb` (on PATH, or under ANDROID_HOME) and `python3` and `curl`. The debug application is
# debuggable, which is what lets `run-as` read its process's maps on a device whose build is a user
# build, such as one with Google Play. Exit status: 0 when every condition held, 1 when one did not,
# 2 for a usage or environment fault.

set -uo pipefail

package=to.kala.reach
activity="$package/.MainActivity"
deadline="${KR_LAUNCH_DEADLINE:-240}"
# What a device has to be before the application is installed and again before it is started: no
# process ended by its low-memory killer for this many seconds of its own clock, with its log
# observed without a gap for as long, and this many MiB of memory available to the system. A hosted
# emulator's own Google programs fill its 4 GB while they start after the boot and after an
# install, and the killer ends the application with them.
quiet_span=20
quiet_floor_mib=1536

die() {
    printf 'android-app-launch: %s\n' "$*" >&2
    exit 2
}
say() { printf 'android-app-launch: %s\n' "$*"; }

apk="${1:-}"
screenshot="${2:-}"
[ -f "$apk" ] && [ -n "$screenshot" ] || die "usage: android-app-launch.sh <the .apk> <screenshot.png> --serial <serial>"
shift 2
serial="${ANDROID_SERIAL:-}"
while [ $# -gt 0 ]; do
    case "$1" in
        --serial)
            serial="${2:?--serial needs a value}"
            shift 2
            ;;
        *) die "unknown argument $1" ;;
    esac
done

if command -v adb > /dev/null 2>&1; then
    adb="$(command -v adb)"
elif [ -x "${ANDROID_HOME:-/nonexistent}/platform-tools/adb" ]; then
    adb="$ANDROID_HOME/platform-tools/adb"
else
    die "adb is not on the path and ANDROID_HOME names none"
fi
for tool in python3 curl; do
    command -v "$tool" > /dev/null 2>&1 || die "$tool is needed and is not on the path"
done
[ -n "$serial" ] || die "android needs --serial (or ANDROID_SERIAL), the serial of the device to run on: no device is taken for being the first listed"
# When the wait that is running began (0 outside one), which a call of adb and a question to the
# device that it does not answer are held to (a condition that keeps its own time reads it too).
wait_started=0

# Runs a command and ends it if it has not returned in `$1` seconds, with status 124. A call of adb
# that hangs (a transport that stopped answering, a server that does not come up) would otherwise
# hold the run for ever, past the deadline that every wait keeps.
IFS= read -r -d '' bounded_program << 'PYTHON' || true
import subprocess
import sys

try:
    status = subprocess.run(sys.argv[2:], timeout=float(sys.argv[1])).returncode
except subprocess.TimeoutExpired:
    print("android-app-launch: a call of adb did not return in " + sys.argv[1] + " seconds", file=sys.stderr)
    sys.exit(124)
sys.exit(status if status >= 0 else 128 - status)
PYTHON
bounded() { python3 -I -c "$bounded_program" "$@"; }

case "$(bounded "$deadline" "$adb" devices | awk -v serial="$serial" '$1 == serial { print $2 }')" in
    device) ;;
    *) die "no Android device with the serial $serial is running" ;;
esac

# adb on the device, held to what is left of the wait it is called in, or to the deadline outside
# one.
dev() {
    local left=$deadline
    if [ "$wait_started" -ne 0 ]; then
        left=$((wait_started + deadline - $(date +%s)))
        [ "$left" -ge 1 ] || left=1
    fi
    bounded "$left" "$adb" -s "$serial" "$@"
}

installed=0
forwarded=""
cleanup() {
    # The run may end inside a wait or a look, whose window is over: the clean-up keeps a bound of
    # its own, and a device that is hung is not waited for.
    wait_started=0
    [ "$deadline" -le 30 ] || deadline=30
    [ -z "$forwarded" ] || dev forward --remove "tcp:$forwarded" > /dev/null 2>&1 || true
    [ "$installed" -eq 0 ] || dev uninstall "$package" > /dev/null 2>&1 || true
}
trap cleanup EXIT

# The application's process, once it has one: every wait after that is held to it.
watched=""

# The process numbers the device gives the application, on one line (none when there is no process),
# and 0 when the device answered. A call of adb that fails (a device that dropped off for a moment, a
# transport that closed) has answered nothing and returns 1: it is not a process that is not there.
# The shell on the device prints the status of `pidof` after the numbers, which is what tells an
# answer of no such process from no answer at all.
application_pids() {
    local answer
    answer="$(dev shell "pidof $package; echo status:\$?" 2> /dev/null | tr -d '\r')" || return 1
    case "$answer" in
        *status:[01]) ;;
        *) return 1 ;;
    esac
    printf '%s\n' "${answer%status:*}" | tr '\n' ' '
}

# 0 when the watched process runs, 1 when the device was asked and it does not, 2 when the device
# could not be asked.
application_runs() {
    local pids
    pids="$(application_pids)" || return 2
    case " $pids " in
        *" $watched "*) return 0 ;;
    esac
    return 1
}

# What the device says of the watched process, asked again every second for as long as it does not
# answer: 0 when the process runs, 1 when it does not. The questions end with the deadline of the
# wait they are asked in, or of the look they are asked for (`application_has_ended` opens one
# outside a wait): a device that gives no answer until then fails the run, saying so.
application_answer() {
    local until answer
    until=$((wait_started + deadline))
    while :; do
        application_runs
        answer=$?
        [ "$answer" -eq 2 ] || return "$answer"
        if [ "$(date +%s)" -ge "$until" ]; then
            printf "android-app-launch: FAIL: the device gave no answer about the application's process (%s) until the deadline of %s seconds\n" "$watched" "$deadline" >&2
            exit 1
        fi
        sleep 1
    done
}

# True when the process being watched is gone. A look that finds it gone is looked at again after a
# second. Outside a wait the two questions share one deadline, which the look opens and closes: a
# device that answers the first late and not the second does not get a deadline for each.
application_has_ended() {
    [ -n "$watched" ] || return 1
    local own_window=0 ended=0
    if [ "$wait_started" -eq 0 ]; then
        own_window=1
        wait_started=$(date +%s)
    fi
    if ! application_answer; then
        sleep 1
        application_answer || ended=1
    fi
    [ "$own_window" -eq 0 ] || wait_started=0
    [ "$ended" -eq 1 ]
}

# What the device has to spare: a device that is short of memory ends the application's processes,
# which is how this check has failed on a hosted runner.
device_memory() {
    printf 'device memory: %s' "$(dev shell cat /proc/meminfo 2> /dev/null | tr -d '\r' | awk '/^(MemTotal|MemAvailable):/ { printf "%s %d MiB  ", $1, $2 / 1024 }')"
}

# Reads the device's log for how the process `$1` of the package `$2` ended, and says it.
IFS= read -r -d '' ended_program << 'PYTHON' || true
import re
import sys

pid, package = sys.argv[1], sys.argv[2]
# The log is read as bytes: a byte that is not UTF-8 is a replacement character.
lines = sys.stdin.buffer.read().decode("utf-8", "replace").replace("\r", "").splitlines()
# The renderer processes of the application's own web view, which it names when one is lost.
renderers = set()
for line in lines:
    fields = line.split(None, 5)
    if len(fields) == 6 and fields[2] == pid and ("aw_browser_terminator" in line or "onServiceDisconnected" in line):
        named = re.search(r"[Rr]ender(?:er)? process \((\d+)\)|pid=(\d+)", line)
        if named:
            renderers.add(named.group(1) or named.group(2))
crashed = application_killed = renderer_killed = renderer_lost = ended_from_outside = False
evidence = []
for number, line in enumerate(lines):
    fields = line.split(None, 5)
    if len(fields) < 6:
        continue
    kill = re.search(r"lowmemorykiller: Kill '[^']*' \((\d+)\)", line)
    if "FATAL EXCEPTION" in line and any("Process: " + package + ", PID: " + pid in near for near in lines[number : number + 6]):
        crashed = True
        evidence.extend(lines[number : number + 8])
    elif "Fatal signal" in line and "pid " + pid + " (" + package + ")" in line:
        crashed = True
        evidence.append(line)
    elif kill and kill.group(1) == pid:
        application_killed = True
        evidence.append(line)
    elif kill and kill.group(1) in renderers:
        renderer_killed = True
        evidence.append(line)
    elif fields[2] == pid and ("aw_browser_terminator" in line or "onServiceDisconnected" in line):
        renderer_lost = renderer_lost or "killing application" in line
        evidence.append(line)
    elif re.search(r"Process " + pid + r" exited due to signal \d+", line) or (
        "ActivityManager" in line and "Process " + package + " (pid " + pid + ") has died" in line
    ):
        ended_from_outside = True
        evidence.append(line)
if crashed:
    print("the application crashed: the system logged a fatal exception or signal for it")
elif application_killed:
    print("the low-memory killer of the system ended the application: the device is short of memory")
elif renderer_killed and renderer_lost:
    print("the low-memory killer of the system ended the renderer of the web view and the web view then ended the application: the device is short of memory")
elif renderer_lost:
    print("the web view lost its renderer process and ended the application with it")
elif ended_from_outside:
    print("the process was ended from outside, and the log names no reason")
else:
    print("the log names no reason")
for line in evidence[:14]:
    print("    " + line.strip()[:200])
PYTHON

# Fails the run because the watched process ended `$1` (a phrase that says when), with how it ended
# as far as the device's log tells.
ended() {
    # The wait that found the process gone is over: reading the log is held to a deadline of its own.
    wait_started=0
    printf "android-app-launch: FAIL: the application's process (%s) ended %s\n" "$watched" "$1" >&2
    dev logcat -d -b all | python3 -I -c "$ended_program" "$watched" "$package" >&2
    printf 'android-app-launch: %s\n' "$(device_memory)" >&2
    exit 1
}

# Waits until `$2` (a command line) succeeds, or fails the run naming `$1` after the deadline, or as
# soon as the process being watched is found gone. The wait started at `wait_started`, which a
# condition that keeps its own time reads to know how much of the deadline is left.
wait_for() {
    local what=$1
    shift
    wait_started=$(date +%s)
    until "$@"; do
        if application_has_ended; then
            ended "while waiting for $what"
        fi
        if [ $(($(date +%s) - wait_started)) -ge "$deadline" ]; then
            printf 'android-app-launch: FAIL: gave up waiting for %s\n' "$what" >&2
            [ -z "${mount_answers:-}" ] || printf 'android-app-launch: the page check answered:%s\n' "$mount_answers" >&2
            [ -z "${screen_note:-}" ] || printf 'android-app-launch: the last look at the screen: %s\n' "$screen_note" >&2
            [ -z "${quiet_note:-}" ] || printf 'android-app-launch: the last look at the device: %s\n' "$quiet_note" >&2
            exit 1
        fi
        sleep 1
    done
    wait_started=0
    say "ok: $what"
}

booted() { [ "$(dev shell getprop sys.boot_completed 2> /dev/null | tr -d '\r')" = 1 ]; }
wait_for "the device to finish starting" booted
say "device: $serial, API $(dev shell getprop ro.build.version.sdk | tr -d '\r'), $(dev shell getprop ro.product.cpu.abilist | tr -d '\r')"

# Whether the device is quiet, decided from one look at it: its clock (`date +%s`), its uptime
# (`/proc/uptime`), /proc/meminfo, its log (`logcat -v epoch -d -b all`), then the word `oldest` and
# the oldest line of the main buffer (read last, so that it is never older than the log's own first
# line: the low-memory killer writes its kills to the main buffer, and the oldest line of `-b all`
# would be the oldest of the slowest buffer). The arguments are the span in seconds, the floor of
# MemAvailable in MiB, the newest kill an earlier look found (`<moment> <process> <MiB>`, or `-`), and
# what the looks have covered so far (`<the clock of the last full look> <its uptime> <the moment from
# which the log has been observed without a gap>`, or `-`). A moment is a number of seconds since
# 1970: the device's clock and the stamp of each line of its log (`-v epoch`) are read as they are, so
# an age is a plain difference and no calendar, year or time zone enters it. The device's own clock is
# used for the age of a line, since the log is stamped by it. A kill that an earlier look found is kept
# and counts for the span after the log no longer holds it. The log of one look says nothing of the
# time before its oldest line: it covers the time since the last full look only when its oldest line
# is not younger than that look's clock; otherwise the observation restarts at the oldest line, and a
# kill that left the log in between cannot have been seen. The first look has nothing before it.
# A step of the device's clock would move every age by the size of the step, and the clock cannot tell
# of it: the uptime can, as no step moves it. The clock minus the uptime is the moment the device
# started, and it is the same at every look unless the clock stepped (the clock counts whole seconds,
# so two seconds of difference are noise). Where it moved since the last full look, or at the first
# look where the log begins before the device started or after the clock, the clock and the log
# are not known to agree: the observation of the log restarts at that look, the kill known so far is
# dropped, and no line stamped before that look is read as a kill (a step back can leave kill lines
# stamped ahead of the clock, which keep the start waiting until the clock passes them). The kill line is read
# in the form of the emulator image that CI uses (`kB rss`); the form of earlier versions of Android
# has not been read. The first line printed says how the device was found, the second is the newest
# kill known and the third is what has been covered, both to be given to the next look (a look that
# gave no clock, no uptime or no figures leaves them as they were), the fourth is the oldest line of
# the main buffer as the device printed it, or `-`, and the fifth says why the observation restarted,
# or `-`. The status is 0 for a quiet device, 1 when a kill is younger than the span or the log has
# been observed for less than the span, and 2 when memory is short or the device gave no clock, no
# uptime or no memory figures.
IFS= read -r -d '' quiet_program << 'PYTHON' || true
import re
import sys
import time

span, floor, seen, watched = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3].split(), sys.argv[4].split()
watched = watched if len(watched) == 3 else []
# The seconds of difference between two readings of the clock and the uptime that are noise.
noise = 2
# The log is read as bytes: a byte that is not UTF-8 is a replacement character, and does not stop the look.
lines = sys.stdin.buffer.read().decode("utf-8", "replace").replace("\r", "").splitlines()


def moment(seconds):
    # Seconds since 1970, as the clock and a stamp of the log give them.
    return float(seconds)


def age(now, then):
    return now - then


def stamp(line):
    found = re.match(r"\s*(\d+\.\d+)\s", line)
    return moment(found.group(1)) if found else None


def text(seconds):
    return time.strftime("%H:%M:%S", time.gmtime(seconds)) + " UTC"


clock = re.fullmatch(r"\d+", lines[0].strip()) if lines else None
running = re.fullmatch(r"(\d+(?:\.\d+)?)\s+\d+(?:\.\d+)?", lines[1].strip()) if len(lines) > 1 else None
now = moment(clock.group()) if clock else None
uptime = float(running.group(1)) if running else None
shown = None
restarted = None
newest = (float(seen[0]), seen[1], int(seen[2])) if len(seen) == 3 else None


def remembered():
    return "%s %s %d" % newest if newest else "-"


def unchanged(note):
    # A look that gave no clock, no uptime or no figures observed nothing: what the looks have covered stays.
    print(note)
    print(remembered())
    print(" ".join(watched) if watched else "-")
    print(shown or "-")
    print("-")


if now is None or uptime is None:
    unchanged("the device gave no clock or no uptime")
    sys.exit(2)
total = available = oldest = None
kills = []
section = "log"
for line in lines[2:]:
    if line == "oldest":
        section = "oldest"
        continue
    if section == "oldest":
        # The oldest line of the main buffer, the one the low-memory killer writes to.
        if oldest is None:
            oldest = stamp(line)
        if shown is None and not line.startswith("---------"):
            shown = line.rstrip()
        continue
    memory = re.match(r"(MemTotal|MemAvailable):\s+(\d+) kB", line)
    if memory:
        if memory.group(1) == "MemTotal":
            total = int(memory.group(2)) // 1024
        else:
            available = int(memory.group(2)) // 1024
    kill = re.match(r"\s*\d+\.\d+\s.*lowmemorykiller: Kill '([^']*)' \(\d+\).* to free (\d+)kB rss", line)
    if kill:
        kills.append((stamp(line), kill.group(1), int(kill.group(2)) // 1024))
if available is None or total is None:
    unchanged("the device gave no memory figures")
    sys.exit(2)
# Whether the clock and the log of this look continue those of the look before it (or, at the first
# look, agree with the time the device has been up).
started = now - uptime
if watched:
    moved = started - (float(watched[0]) - float(watched[1]))
    if abs(moved) > noise:
        restarted = "its clock moved by %+d s against its uptime since the look before" % round(moved)
elif oldest is not None and not started - noise <= oldest <= now + noise:
    restarted = "the first line of its log is stamped outside the time that it has been up"
# What the looks have covered without a gap: the log reaches back to the time of the look before, or
# it begins where it begins, and nothing is known of the time before that. A line stamped ahead of
# the clock is one of before a step back, not a log that begins later: it does not end the observation.
if restarted:
    covered = now
    newest = None
elif watched and oldest is not None and (age(float(watched[0]), oldest) >= 0 or oldest > now + noise):
    covered = float(watched[2])
elif oldest is not None:
    covered = oldest
else:
    covered = now
for when, process, size in kills:
    if when >= covered and (newest is None or age(now, when) < age(now, newest[0])):
        newest = (when, process, size)
state = "%d %.2f %.3f" % (now, uptime, covered)
figures = "MemAvailable %d MiB of %d MiB (floor %d MiB)" % (available, total, floor)
since = int(max(age(now, newest[0]), 0)) if newest else None
observed = int(max(age(now, covered), 0))
if newest and age(now, newest[0]) < span:
    print("the last low-memory kill was %d s ago (%s, %d MiB), and the device needs %d s without one; %s" % (since, newest[1], newest[2], span, figures))
    print(remembered())
    print(state)
    print(shown or "-")
    print(restarted or "-")
    sys.exit(1)
if age(now, covered) < span:
    print("the log of the device has been observed for %d s (from %s), and the device needs %d s of it without a low-memory kill; %s" % (observed, text(covered), span, figures))
    print(remembered())
    print(state)
    print(shown or "-")
    print(restarted or "-")
    sys.exit(1)
if available < floor:
    print("MemAvailable %d MiB of %d MiB is below the floor of %d MiB" % (available, total, floor))
    print(remembered())
    print(state)
    print(shown or "-")
    print(restarted or "-")
    sys.exit(2)
last = "the last one %d s ago: %s, %d MiB" % (since, newest[1], newest[2]) if newest else "none in the log"
print("no low-memory kill in the last %d s (%s), %s; the log has been observed for %d s" % (span, last, figures, observed))
print(remembered())
print(state)
print(shown or "-")
print(restarted or "-")
PYTHON

quiet_note=""
quiet_newest_kill="-"
quiet_covered="-"
quiet_looks=0
quiet_full_look=0
quiet_last_note=""
quiet_shown=0
# One look at the device, which says what it found when it is not quiet, on the first look and on
# every tenth after it. A call of adb that failed or was cut by its bound is not a look: its output
# is dropped whole, and it neither becomes the note nor moves what the looks have covered; the note
# of the last look read whole then says how many calls failed after it. The
# commands of the look are joined by `&&`, so that one that fails ends the call with its status: the
# read of the oldest line cannot hide a read of the whole log that failed.
device_is_quiet() {
    local raw answer status note newest covered shown restarted
    quiet_looks=$((quiet_looks + 1))
    if raw="$(dev shell "date +%s && cat /proc/uptime && cat /proc/meminfo && logcat -v epoch -d -b all && echo oldest && logcat -v epoch -d -b main -m 1" 2> /dev/null)"; then
        answer="$(printf '%s\n' "$raw" | python3 -I -c "$quiet_program" "$quiet_span" "$quiet_floor_mib" "$quiet_newest_kill" "$quiet_covered")"
        status=$?
        { IFS= read -r note; IFS= read -r newest; IFS= read -r covered; IFS= read -r shown; IFS= read -r restarted; } <<< "$answer"
        quiet_full_look=$quiet_looks
        quiet_last_note="${note:-the device gave no answer}"
        quiet_note="$quiet_last_note"
        [ -z "$newest" ] || quiet_newest_kill="$newest"
        [ -z "$covered" ] || quiet_covered="$covered"
        # The first line of the log, as the device prints it, shows the format that the program reads.
        if [ "$quiet_shown" -eq 0 ] && [ -n "$shown" ] && [ "$shown" != - ]; then
            quiet_shown=1
            say "the log of the device begins: $shown"
        fi
        if [ -n "$restarted" ] && [ "$restarted" != - ]; then
            say "the observation of the log of the device starts again: $restarted"
        fi
    else
        status=1
        if [ -n "$quiet_last_note" ]; then
            quiet_note="$quiet_last_note; calls to the device that failed since then: $((quiet_looks - quiet_full_look))"
        else
            quiet_note="the device gave no answer"
        fi
    fi
    [ "$status" -ne 0 ] || return 0
    [ $(((quiet_looks - 1) % 10)) -ne 0 ] || say "waiting for the device to be quiet: $quiet_note"
    return 1
}

# The Google programs of the device start after the boot and again when a package is installed, and
# fill its memory while they do: the application is installed, and then started, on a device that has
# stopped losing programs to its low-memory killer.
quiet_looks=0 quiet_full_look=0 quiet_last_note=""
wait_for "the device to be quiet before the application is installed" device_is_quiet
say "the device is quiet: $quiet_note"
quiet_note=""

dev uninstall "$package" > /dev/null 2>&1 || true
# An install of the whole package is not a question to the device and takes as long as the device
# takes to write it: it is held to four deadlines, which only a hung call reaches.
bounded $((deadline * 4)) "$adb" -s "$serial" install -r "$apk" > /dev/null || { echo "android-app-launch: FAIL: the application did not install" >&2; exit 1; }
installed=1
say "ok: the application installed"

quiet_looks=0 quiet_full_look=0 quiet_last_note=""
wait_for "the device to be quiet before the application is started" device_is_quiet
say "the device is quiet: $quiet_note"
quiet_note=""

dev logcat -b all -c
started="$(dev shell am start -W -n "$activity" | tr -d '\r')"
grep -q '^Status: ok' <<< "$started" || { printf 'android-app-launch: FAIL: the main activity did not start:\n%s\n' "$started" >&2; exit 1; }
say "ok: the main activity started"

pid=""
running() {
    pid="$(application_pids | awk '{ print $1 }')"
    [ -n "$pid" ]
}
wait_for "the application's process" running
watched="$pid"

# At least a mebibyte of the package mapped as code.
native_code_mapped() {
    dev shell "run-as $package cat /proc/$pid/maps" 2> /dev/null | tr -d '\r' | python3 -c '
import sys

total = 0
for line in sys.stdin:
    fields = line.split()
    if len(fields) >= 6 and fields[1] == "r-xp" and fields[5].endswith("/base.apk"):
        start, end = fields[0].split("-")
        total += int(end, 16) - int(start, 16)
sys.exit(0 if total >= 1 << 20 else 1)
'
}
wait_for "native code of the package to be mapped into process $pid" native_code_mapped

# The web view's debugging socket is named for the process; forwarding it to a free port of this
# machine reaches the page list.
socket=""
socket_open() {
    socket="$(dev shell cat /proc/net/unix 2> /dev/null | tr -d '\r' | awk '{ print $NF }' | grep -x "@webview_devtools_remote_$pid" | head -n 1)"
    [ -n "$socket" ]
}
wait_for "the web view to open its debugging socket" socket_open
port="$(dev forward tcp:0 "localabstract:${socket#@}" | tr -d '\r')"
case "$port" in
    '' | *[!0-9]*) die "the web view's socket could not be forwarded" ;;
esac
forwarded="$port"

title=""
page_has_title() {
    title="$(curl -fsS --max-time 5 "http://127.0.0.1:$port/json" 2> /dev/null | python3 -c '
import json
import sys

try:
    pages = [entry for entry in json.load(sys.stdin) if entry.get("type") == "page"]
except ValueError:
    pages = []
for page in pages:
    # The document of the interface itself: it has the title that index.html gives it, and the
    # protocol of the application served it.
    if page.get("title") == "KalaReach" and "://tauri.localhost" in page.get("url", ""):
        print(page["title"])
        break
')"
    [ -n "$title" ]
}
wait_for "the web view to list the interface's own document, served by the application's own protocol" page_has_title
say "page title: $title"

# The interface mounted. index.html holds an empty root that the interface's script fills, so a
# document that loaded and whose script failed has a title and an address and nothing in its root.
# The page is asked, over the debugging protocol on the forwarded port (a WebSocket, which Python's
# own library has no client for: the handshake and one text frame each way are written here),
# whether its root has children and its body has text. One connection is kept for the whole wait and
# asked once a second, because the web view's debugging socket takes a connection that ends without
# a closing frame badly, and a page that is still starting is asked again and not reconnected to.
# The wait is the one the other waits have, with one deadline for the whole of it: each exchange is
# given what is left of it, so neither a page that keeps sending events nor a second exchange, after
# a first that ended early, can hold the wait past its end. Every distinct answer of a failed wait
# is printed. The program is kept in a variable, since the system's own bash cannot parse a
# here-document inside a command substitution.
mount_answers=""
started_at=$(date +%s)
IFS= read -r -d '' mount_program << 'PYTHON' || true
import base64
import json
import os
import socket
import struct
import sys
import time
import urllib.request

port = int(sys.argv[1])
limit = time.monotonic() + int(sys.argv[2])


def refuse(reason):
    print(reason)
    sys.exit(1)


def remaining():
    left = limit - time.monotonic()
    if left <= 0:
        raise OSError("the wait ran out of time")
    return left


def mask_frame(opcode, payload):
    mask = os.urandom(4)
    masked = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
    if len(payload) < 126:
        header = bytes([0x80 | opcode, 0x80 | len(payload)])
    else:
        header = bytes([0x80 | opcode, 0x80 | 126]) + struct.pack(">H", len(payload))
    return header + mask + masked


# The forwarded port is on this machine: no proxy, whatever the machine's settings say.
direct = urllib.request.build_opener(urllib.request.ProxyHandler({}))
try:
    with direct.open(f"http://127.0.0.1:{port}/json", timeout=remaining()) as listing:
        entries = json.load(listing)
except (OSError, ValueError) as error:
    refuse(f"the page list could not be read: {type(error).__name__}: {error}")
pages = [p for p in entries if p.get("type") == "page" and "://tauri.localhost" in p.get("url", "")]
if not pages:
    refuse(f"no page of the application's protocol is listed: {json.dumps(entries)[:300]}")
try:
    path = "/" + pages[0]["webSocketDebuggerUrl"].split("/", 3)[3]
except (KeyError, IndexError):
    refuse(f"the page names no debugging address: {json.dumps(pages[0])[:300]}")

expression = (
    "(() => { const root = document.getElementById('root');"
    " return JSON.stringify({ children: root ? root.childElementCount : -1,"
    " text: document.body ? document.body.innerText.trim().length : 0 }); })()"
)
last = "the page was not asked"
try:
    connection = socket.create_connection(("127.0.0.1", port), timeout=remaining())
    key = base64.b64encode(os.urandom(16)).decode()
    connection.sendall(
        (
            f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\n"
            f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        ).encode()
    )
    buffer = b""
    while b"\r\n\r\n" not in buffer:
        connection.settimeout(remaining())
        chunk = connection.recv(4096)
        if not chunk:
            refuse(f"the connection closed during the handshake after {buffer[:200]!r}")
        buffer += chunk
    head, _, buffer = buffer.partition(b"\r\n\r\n")
    if not head.startswith(b"HTTP/1.1 101"):
        refuse(f"the handshake was answered {head[:200]!r}")

    def take(count):
        global buffer
        while len(buffer) < count:
            connection.settimeout(remaining())
            chunk = connection.recv(65536)
            if not chunk:
                raise OSError("the connection closed")
            buffer += chunk
        taken, buffer = buffer[:count], buffer[count:]
        return taken

    asked = 0
    while True:
        asked += 1
        payload = json.dumps(
            {"id": asked, "method": "Runtime.evaluate", "params": {"expression": expression, "returnByValue": True}}
        ).encode()
        connection.settimeout(remaining())
        connection.sendall(mask_frame(1, payload))
        while True:
            first, second = take(2)
            length = second & 0x7F
            if length == 126:
                length = struct.unpack(">H", take(2))[0]
            elif length == 127:
                length = struct.unpack(">Q", take(8))[0]
            frame = take(length)
            if first & 0x0F != 1:
                continue
            message = json.loads(frame)
            if message.get("id") == asked:
                break
        answer = message.get("result", {}).get("result", {})
        if "value" not in answer:
            refuse(f"the page answered {json.dumps(message)[:300]}")
        value = json.loads(answer["value"])
        if value["children"] > 0 and value["text"] > 0:
            connection.sendall(mask_frame(8, struct.pack(">H", 1000)))
            sys.exit(0)
        last = f"the page's root held {value['children']} elements and its body {value['text']} characters of text"
        time.sleep(min(1, remaining()))
except (OSError, ValueError, KeyError, TypeError) as error:
    refuse(f"the debugging exchange failed: {type(error).__name__}: {error}; the last answer: {last}")
PYTHON
interface_mounted() {
    local answer status left=$((deadline - ($(date +%s) - wait_started)))
    [ "$left" -gt 0 ] || return 1
    answer="$(python3 -I -c "$mount_program" "$port" "$left" 2>&1)"
    status=$?
    case "$mount_answers" in
        *"$answer"*) ;;
        *) mount_answers="$mount_answers $(($(date +%s) - started_at))s: $answer;" ;;
    esac
    return "$status"
}
wait_for "the interface to have drawn into the document's root" interface_mounted

# The device's screen as the raw pixels `screencap` writes: a small header and then four bytes a
# pixel. The page is drawn when more than half a percent of the sampled pixels below the status bar
# differ from the colour that covers most of them. The frame that shows it is written out as the
# screenshot (a PNG made from those same pixels), so the picture kept is the one the condition was
# found to hold on, and no later look at the screen can find the application gone. The frame is the
# application's only if its process was there when the frame was read, which is looked at at once.
# The program says 0 when the page is drawn and the picture is written, 1 when the page is not
# drawn or the stream is not a whole frame (read again), and 2 when the screen's frames cannot be
# read (a whole frame in a pixel format that is not RGBA_8888) or the picture cannot be kept, which
# no later frame would change.
mkdir -p "$(dirname "$screenshot")"
screen_note=""
screen_shows_the_page() {
    local result status
    result="$(dev exec-out screencap 2> /dev/null | python3 -I -c '
import binascii
import collections
import struct
import sys
import zlib

data = sys.stdin.buffer.read()
if len(data) < 16:
    print(f"the capture was {len(data)} bytes, too few for a frame: {data[:60]!r}")
    sys.exit(1)
width, height, pixel_format = struct.unpack_from("<III", data, 0)
# A whole frame is a header (three words, and a fourth on newer systems) and then every pixel of
# the screen in the size the format gives it. A capture that failed writes its error text, and one
# that was cut off writes less than a frame: neither says what the screen is, so they are read again
# and the format is judged only on a stream that is a whole frame for it.
bytes_a_pixel = {1: 4, 2: 4, 3: 3, 4: 2, 5: 4, 0x16: 8, 0x2B: 4}
sizes = [bytes_a_pixel[pixel_format]] if pixel_format in bytes_a_pixel else range(1, 9)
header = next((h for h in (12, 16) for size in sizes if len(data) - h == width * height * size), None)
if header is None or width == 0 or height == 0:
    print(f"the capture was {len(data)} bytes, not a whole frame of {width} x {height} pixels; it began {data[:40]!r}")
    sys.exit(1)
if pixel_format != 1:
    print(f"the screen is in pixel format {pixel_format}, and only RGBA_8888 is read", file=sys.stderr)
    sys.exit(2)
sampled = []
for row in range(height * 12 // 100, height, 4):
    start = header + row * width * 4
    line = data[start : start + width * 4]
    sampled.extend(line[i : i + 3] for i in range(0, len(line), 16))
common = collections.Counter(sampled).most_common(1)[0][0]
different = sum(1 for pixel in sampled if max(abs(a - b) for a, b in zip(pixel, common)) > 30)
if different * 200 <= len(sampled):
    print(f"the capture was a whole frame of {width} x {height} pixels, and the page is not drawn in it")
    sys.exit(1)


def chunk(kind, body):
    return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", binascii.crc32(kind + body))


rows = b"".join(
    b"\0" + data[header + row * width * 4 : header + (row + 1) * width * 4] for row in range(height)
)
try:
    with open(sys.argv[1], "wb") as image:
        image.write(b"\x89PNG\r\n\x1a\n")
        image.write(chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)))
        image.write(chunk(b"IDAT", zlib.compress(rows, 6)))
        image.write(chunk(b"IEND", b""))
except OSError as error:
    print(f"the screenshot could not be written: {error}", file=sys.stderr)
    sys.exit(2)
' "$screenshot"; printf 'status:%s' "${PIPESTATUS[1]}")"
    status=${result##*status:}
    screen_note=${result%status:*}
    screen_note=${screen_note%$'\n'}
    if [ "$status" -ne 0 ] && [ "$status" -ne 1 ]; then
        echo "android-app-launch: FAIL: the screen cannot be read as a picture, or the screenshot cannot be written" >&2
        exit 1
    fi
    [ "$status" -eq 0 ] || return 1
    if application_has_ended; then
        ended "when the screen was read"
    fi
}
wait_for "the screen to show the page" screen_shows_the_page
say "$(device_memory)"

log="$(dev logcat -d -b all | tr -d '\r')" || { echo "android-app-launch: FAIL: the device's log could not be read" >&2; exit 1; }
# A Java crash logs `FATAL EXCEPTION` and, within the next lines, `Process: <package>, PID: ...`; a
# native one logs `Fatal signal ... pid <pid> (<package>)`. A crash of another process of the device
# (a system service, Google Play) is not the application's and is left alone.
crashed="$(awk -v package="$package" '
    BEGIN { process = "Process: " package ","; native = "(" package ")" }
    /FATAL EXCEPTION/ { watching = NR; next }
    watching && NR <= watching + 5 && index($0, process) { print; watching = 0 }
    /Fatal signal/ && index($0, native) { print }
' <<< "$log")"
if [ -n "$crashed" ]; then
    echo "android-app-launch: FAIL: the system logged a fatal exception or signal for the application:" >&2
    grep -E -A8 'FATAL EXCEPTION|Fatal signal' <<< "$log" | head -40 >&2
    exit 1
fi
say "ok: no fatal exception or signal for the application in the log"
if application_has_ended; then
    ended "after the log was read"
fi
say "ok: the application's process ($watched) is still the one that started"

[ "$(head -c 8 "$screenshot" | od -An -tx1 | tr -d ' \n')" = 89504e470d0a1a0a ] || { echo "android-app-launch: FAIL: the screenshot is not a PNG image" >&2; exit 1; }
say "screenshot: $screenshot ($(wc -c < "$screenshot" | tr -d ' ') bytes)"
