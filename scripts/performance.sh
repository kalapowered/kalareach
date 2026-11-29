#!/usr/bin/env bash
# Measures the two performance requirements the host answers for, in a release build.
#
# KR-PERF-003 is a five-minute average, so this script takes five minutes. KR-PERF-004 is measured
# from the connection to a screen a terminal can draw, not to the first byte on the wire.
#
# KR-PERF-003's memory bound is held, on Linux, to the memory the daemon and the twenty idle
# sessions hold: each resident page counted once for the group, each page in swap, and what the
# reader's scan may have missed, read from the kernel's page map at the end of the window. The sum
# of the processes' resident sizes, which counts the worker program once for each worker, is
# printed beside it with no alarm; it is not the requirement. Two figures that move far less than the
# sum carry alarms that ask for a ruling when they rise: what the session workers hold, and the size
# on disk of the worker program the case starts. On Linux a reading that cannot be taken fails the
# measurement, with the process and the reason named. macOS has no page map that a process of the same user can read, so
# there the bound is held to the sum, which is never below what the group holds.
#
# Every step is checked. A build that fails, a measurement that produces no samples, or a
# measurement that misses its bound all end this script with a non-zero status, because a
# performance script that exits zero without measuring anything is worse than no script. A bound
# that is a claim about a reference host is asserted only on a host with no shortfall against it:
# elsewhere the measurement records its figure and names what was missing, and says so in its
# verdict line.
#
# Section 27 measures an idle host, and a machine that has just built the workspace or finished
# another measurement is not one. A run that names a one-minute load in KR_PERF_SETTLE_LOAD has each
# measurement wait, before it starts anything, for the load to fall under it, and takes no figure
# on a machine whose load has not fallen within ten minutes. A run that names none measures at
# whatever load the machine has, which every figure records.
#
# Nothing here reaches the person's own credential store. A measurement that needs a key store
# opens one in its own temporary directory, so the keys a run creates leave with the run, and a
# figure is never the cost of writing to a store that has been filling up since the last one.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

# A bound that is not a load is refused before anything runs, because a typing mistake that left the
# run unbounded would be a run that measured a busy machine and said nothing.
settle_load=""
if [ "${KR_PERF_SETTLE_LOAD+set}" = set ]; then
  settle_load="$KR_PERF_SETTLE_LOAD"
  if ! awk -v bound="$settle_load" 'BEGIN { exit !(bound ~ /^[0-9]+([.][0-9]+)?$/ && bound + 0 > 0) }'; then
    echo "KR_PERF_SETTLE_LOAD must be a one-minute load above zero, such as 1.5, not \"$settle_load\"" >&2
    exit 2
  fi
fi

log="${1:-}"
if [ -n "$log" ]; then
  mkdir -p "$(dirname "$log")"
  exec > >(tee "$log") 2>&1
fi

# What the machine is, and what else it is doing. A resource figure is about a machine under
# conditions, so a run that does not record them cannot be compared with the next one, and a
# processor average taken while the machine was busy with something else is not the same
# measurement as one taken while it was quiet.
processors() {
  sysctl -n hw.logicalcpu 2>/dev/null || nproc 2>/dev/null || echo unknown
}

processor_name() {
  sysctl -n machdep.cpu.brand_string 2>/dev/null ||
    sed -n 's/^model name[[:space:]]*: //p' /proc/cpuinfo 2>/dev/null | head -1 ||
    echo unknown
}

power_mode() {
  local mode="" supply=""
  if command -v pmset > /dev/null 2>&1; then
    mode="$(pmset -g 2>/dev/null | awk '/^[[:space:]]*powermode/ { print $2; exit }')" || true
    supply="$(pmset -g batt 2>/dev/null | sed -n "s/Now drawing from '\(.*\)'/\1/p")" || true
    printf 'powermode %s, %s' "${mode:-unknown}" "${supply:-unknown}"
  elif [ -r /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor ]; then
    printf 'governor %s' "$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor)"
  else
    printf 'unknown'
  fi
}

load_average() {
  local reading
  reading="$(LC_ALL=C sysctl -n vm.loadavg 2>/dev/null | tr -d '{}' | awk '{ print $1, $2, $3 }')"
  if [ -z "$reading" ] && [ -r /proc/loadavg ]; then
    reading="$(cut -d' ' -f1-3 /proc/loadavg)"
  fi
  echo "${reading:-unknown}"
}

# Waits, when a bound was named, until the one-minute load is under it: at most sixty waits, ten
# seconds apart. Says what it found, and fails when the load never fell or could not be read as a
# number, which is what a host that gives no reading at all leaves.
number='^[0-9]+([.][0-9]+)?$'
settle() {
  local name="$1" waits=0 load _
  [ -n "$settle_load" ] || return 0
  while :; do
    read -r load _ <<<"$(load_average)"
    if [[ "$load" =~ $number ]] &&
      awk -v one_minute="$load" -v bound="$settle_load" 'BEGIN { exit !(one_minute + 0 < bound + 0) }'; then
      echo "  settled: the one-minute load was $load, under the $settle_load asked for, after $waits waits of ten seconds"
      return 0
    fi
    [ "$waits" -lt 60 ] || break
    waits=$((waits + 1))
    sleep 10
  done
  if [[ "$load" =~ $number ]]; then
    echo "  the one-minute load was still $load after ten minutes, not under the $settle_load asked for"
  else
    echo "  the one-minute load could not be read as a number: the host gave \"$load\""
  fi
  echo "FAILED: $name was not measured: the machine did not settle"
  return 1
}

echo "kalareach performance measurements"
echo "  commit: $(git rev-parse HEAD)"
echo "  host: $(uname -sr) $(uname -m)"
echo "  processors: $(processors) logical, $(processor_name)"
echo "  power: $(power_mode)"
echo "  taken at: $(date -u '+%Y-%m-%dT%H:%M:%SZ')"
echo "  secret store: a directory inside each measurement's own temporary host"
echo
# Nothing this script started may outlive it. A worker is deliberately not a child of whatever
# created it, which is what makes a session survive a control daemon's restart, so a suite that
# failed to close a session leaves a worker running until the machine is restarted.
#
# This run gets a temporary root of its own and every process it starts lives under it: the suites
# put their runtime directories, state directories and copied binaries there, so a process whose
# command line names that root is one of ours and nothing else is. That is what makes the check
# below an answer about this run rather than about whatever else the machine happens to be doing.
#
# The suites read the evidence directory through their own reader, which accepts a folder inside
# THEIR temporary folder, and that is now the run root. So the directory that the caller named (or,
# where none is named, one that this run makes under its own temporary folder and says where it is)
# is read here, before the temporary folder moves; the suites record under the run root; and what
# they recorded is appended to the files of the directory that the caller named as soon as each
# measurement ends, so that a run that a time-out or a cancel cuts keeps the records of every
# measurement that had ended. The exit trap appends what the cut one had recorded when the script
# ends of its own accord or by TERM, and so does the end of the survivor check, before the run
# root goes. INT and HUP have traps of their own that end the script, so that the exit trap runs
# for them where the script starts with those two signals not ignored: a shell cannot trap a
# signal that it inherits as ignored, and then the signal does nothing to it. A newer bash can end
# the script on HUP before it runs the exit trap, and the HUP trap stops that. INT to the script's
# whole process group ran the exit trap on every bash that was measured, trap or none, and no case
# holds the INT trap: only bash 5.3.9 was measured with it. As far as the bash manual is read, the
# INT trap changes two things. Where the command that the script waits for ends by INT, the script
# ends with status 130, not killed by the signal. Where that command does not end by INT (an INT to
# the script alone, during the build or a sleep), bash 5.3 runs the trap for compatibility and the
# run ends; with no trap the run goes on. KILL runs no trap: the cut measurement's records then
# stay in the run root.
#
# Only the end of the survivor check removes the run root, and only when no process of this run is
# left and the records are kept. A run that a signal ends, and one that stops before that check (a
# build that fails), leaves the run root in the temporary folder. The records of the measurements
# that ended are in the caller's directory, and the exit trap appends there the record files that
# it finds in the run root's own evidence folder (KILL leaves the cut measurement's records in it).
#
# The run root is a directory that the reader makes for this run, in the temporary folder as the
# reader reads and checks it. The reader runs in a subshell with the variable not set, so that it
# makes a directory of its own and the caller's value stays as it is. A temporary folder that the
# reader refuses (a relative one, or one that is no temporary root) ends this script here, with the
# reader's words and before anything is made or started. The reader's line that says the run keeps
# its evidence in the directory it made is kept out of this script's output: it would name the run
# root as the place of the evidence and say that the variable is not set where the caller named
# it. Where the caller named no directory, the line of the first read names the caller's.
# The reader's words are one line and then the run root, so a line feed after the first one means
# that the temporary folder's name holds one: what follows the last line feed would then name a
# folder that the reader did not make, which this script would remove and make others by. That ends
# the run too, before this script removes or makes anything, with one line of its own that names
# the temporary folder quoted, so that the line feed shows. The reader's lines of this second read
# are not printed then: the one about the evidence directory would be false, as the run stops.
#
# The reader names its directory `kr-test-artifacts.` and six characters, 24 bytes, and the suites
# make their hosts below the run root. A Unix socket path is limited to 103 bytes on macOS, where the
# temporary folder is 57 bytes once the reader has resolved it (`/private/var/folders/...`) and the
# longest endpoint the suites use is 32 bytes below the run root (`/kr-<8 characters>/r/<8
# characters>/w20.sock`): a run root of 24 bytes leaves no room for the first session's endpoint,
# and one of 11 leaves three bytes to spare for the twentieth's. So the run root is renamed, in
# the folder the reader made it in, to `kr-p.` and the six characters that the reader chose, which
# keeps it unique to this run and in the folder the reader checked. A name that is taken, or a
# directory that the reader named differently, leaves it as the reader made it.
# Nothing is written outside the run root and the caller's directory.
# shellcheck source=scripts/lib/artifacts-dir.sh
. "$root/scripts/lib/artifacts-dir.sh"
kr_artifacts_dir
evidence="$kr_artifacts"
made="$(unset KR_TEST_ARTIFACTS_DIR; kr_artifacts_dir 2>&1 && printf '%s' "$kr_artifacts")" || {
  printf '%s\n' "$made" >&2
  exit 1
}
case "${made#*$'\n'}" in
  *$'\n'*)
    printf 'performance: the temporary folder %q resolves to a path whose name holds a line feed, so the run root cannot be taken from what the reader prints\n' "${TMPDIR:-/tmp}" >&2
    exit 1
    ;;
esac
run_root="${made##*$'\n'}"
case "${run_root##*/}" in
  kr-test-artifacts.*)
    shorter="${run_root%/*}/kr-p.${run_root##*.}"
    if [ ! -e "$shorter" ] && mv "$run_root" "$shorter"; then
      run_root="$shorter"
    fi
    ;;
esac
export TMPDIR="$run_root"
run_evidence="$run_root/evidence"
export KR_TEST_ARTIFACTS_DIR="$run_evidence"

# Appends each record file that the suites made under the run root to the file of the same name in
# the directory that the caller named, and removes it from the run root, so that a second call
# keeps nothing twice. The suites write flat files of Markdown. A name from the glob holds no
# separator, so each write goes to a file directly inside the caller's directory.
keep_evidence() {
  local file
  [ -d "$run_evidence" ] || return 0
  if ! mkdir -p "$evidence"; then
    echo "performance: the records of this run could not be kept in $evidence" >&2
    return 1
  fi
  for file in "$run_evidence"/*; do
    [ -f "$file" ] || continue
    if ! cat "$file" >> "$evidence/${file##*/}"; then
      echo "performance: the record $file could not be kept in $evidence" >&2
      return 1
    fi
    rm -f "$file"
  done
}
trap keep_evidence EXIT
# The exit trap runs for INT and HUP through these, whatever the shell's version does with the
# signal by itself, where the script did not inherit the signal as ignored.
trap 'exit 130' INT
trap 'exit 129' HUP

survivors() {
  # By the root's own name, which the reader made unique to this run, rather than by its whole path:
  # a process that resolved its paths carries the physical path (/private/var/... on macOS), which
  # may not be the form this script holds.
  local name
  name="$(basename "$run_root")"
  pgrep -u "$(id -u)" -f "${name//./\\.}" 2>/dev/null | grep -v "^$$\$" || true
}

check_no_survivors() {
  local deadline left
  # Closure is a sequence (a grace period, a forced stop and a drain), so a worker that is on its
  # way out is given time to finish going rather than reported as a leak.
  deadline=$(( $(date +%s) + 60 ))
  while :; do
    left="$(survivors)"
    if [ -z "$left" ]; then
      echo "no process this run started is still running"
      keep_evidence || return 1
      rm -rf "$run_root"
      return 0
    fi
    if [ "$(date +%s)" -ge "$deadline" ]; then
      break
    fi
    sleep 1
  done
  echo "FAILED: these processes outlived the script"
  local pids; read -r -a pids <<< "$(printf '%s' "$left" | tr '\n' ' ')"
  ps -o pid=,command= -p "${pids[@]}" || true
  return 1
}


# A release build, because the requirements are about the product rather than about a build with
# every check compiled into it.
echo "building the release profile"
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo build --release --workspace

# The session worker program's size by its largest parts, recorded at every run: each idle session
# runs one worker, and the sum of resident sizes counts what they all map once for each of them.
bash "$root/scripts/worker-size.sh" || true

# Runs one measurement out of a named target.
#
# The target matters: the resource and attach measurements live beside the suite that closes the
# sessions they create, and the two input measurements live in their own target, because what they
# measure is one keystroke's path rather than a whole host's footprint.
measurement_in() {
  local target_flag="$1" target="$2" name="$3"
  echo
  echo "running $name"
  settle "$name" || return 1
  # The load at each edge of the measurement, so a figure can be read against what else the machine
  # was doing while it was taken.
  echo "  load average entering this measurement: $(load_average)"
  local output status=0 kept=0
  # The measurement prints its own conditions. `--nocapture` is what lets them reach this log.
  output="$(CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo test --release -p kr-worker \
    "$target_flag" "$target" -- --ignored --exact --nocapture "$name" 2>&1)" || status=$?
  # Its records go to the caller's directory now, before anything else is done with its result.
  keep_evidence || kept=1
  echo "$output"
  echo "  load average leaving this measurement: $(load_average)"
  if [ "$status" -ne 0 ]; then
    echo "FAILED: $name failed: its own message above says why"
    return 1
  fi
  if [ "$kept" -ne 0 ]; then
    echo "FAILED: the records of $name were not kept in $evidence"
    return 1
  fi
  if ! grep -q "measurement" <<<"$output"; then
    echo "FAILED: $name produced no measurement"
    return 1
  fi
  if ! grep -qE "^test result: ok\. 1 passed" <<<"$output"; then
    echo "FAILED: $name did not run"
    return 1
  fi
}

failed=0

# The suite's own regressions, before the measurements. What closes the sessions a run creates is
# code like any other, and this is the script that owns this suite: `cargo test --workspace` stops
# at the failing upstream suite before it and nothing else runs it.
echo
echo "running the measurement suite's own regressions"
if ! regressions="$(CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo test --release -p kr-worker \
  --test performance 2>&1)"; then
  echo "$regressions"
  echo "FAILED: the measurement suite's own regressions"
  failed=1
elif ! grep -qE "^test result: ok\. [1-9]" <<<"$regressions"; then
  echo "$regressions"
  echo "FAILED: the measurement suite ran no regression"
  failed=1
else
  grep -E "^test " <<<"$regressions" || true
fi

# The input measurements' own regressions, for the same reason: the percentile helper and the root
# programs each measurement needs are code, and nothing else runs them.
echo
echo "running the input measurements' own regressions"
if ! regressions="$(CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo test --release -p kr-worker \
  --bench input_latency 2>&1)"; then
  echo "$regressions"
  echo "FAILED: the input measurements' own regressions"
  failed=1
elif ! grep -qE "^test result: ok\. [1-9]" <<<"$regressions"; then
  echo "$regressions"
  echo "FAILED: the input measurements ran no regression"
  failed=1
else
  grep -E "^test " <<<"$regressions" || true
fi

measurement_in --test performance attach_to_a_usable_screen || failed=1
measurement_in --bench input_latency added_input_forwarding_latency || failed=1
measurement_in --bench input_latency paste_prefix_recogniser_deadline || failed=1
measurement_in --test performance idle_resources_for_twenty_sessions_and_thirty_two_views || failed=1

echo
if ! check_no_survivors; then
  failed=1
fi

echo
if [ "$failed" -ne 0 ]; then
  echo "one or more measurements failed"
  exit 1
fi
echo "all asserted bounds were met; a figure recorded on a host short of the reference host without being asserted is read from its verdict line above"
