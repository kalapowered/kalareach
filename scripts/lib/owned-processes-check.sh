#!/usr/bin/env bash
# Shows that owned-processes.sh signals a recorded process only while it is still that process.
#
#   bash scripts/lib/owned-processes-check.sh
#
# It starts two processes of its own and asks the helper to end the second under records that no
# longer describe it: the start time of the first, which is what a number handed on to a new
# process looks like, and another program. Each must leave it running. Then the true record must
# end it, and a record of a process that has gone must be passed over in silence. Every process it
# starts it ends by the number it recorded, and it exits non-zero if any of this did not hold.
#
# The second half shows the job-table stop, end_own_job, on stand-in jobs that start in the form the
# end-to-end script starts its daemon: a running job is ended through its spec and a bystander job is
# not, and a job that has ended, still listed or removed, is not signalled and does not stop the
# script. It signals real processes, so it runs inside a process namespace and on a hosted runner,
# never on a person's machine.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/owned-processes.sh
. "$here/owned-processes.sh"

failed=0
fail() {
  echo "FAILED: $*"
  failed=1
}

sleep 300 &
first=$!
first_started="$(process_started "$first")"
# The kernel's start time is to the second, so the second process starts in a later one.
sleep 1.2
sleep 300 &
second=$!
second_started="$(process_started "$second")"
sleep_program="$(process_command "$second")"
sleep_program="${sleep_program%% *}"
# Whatever happens below, each is ended on the way out by its own record, so a number that has
# been collected and handed on by then is not signalled.
cleanup() {
  end_process "$first" "$first_started" "$sleep_program" >/dev/null
  end_process "$second" "$second_started" "$sleep_program" >/dev/null
  # The job-table section's own stand-ins, each by the record taken when it started.
  [ -z "${bystander:-}" ] || end_process "$bystander" "$bystander_started" "$sleep_program" >/dev/null
  [ -z "${daemon:-}" ] || end_process "$daemon" "$daemon_started" "$sleep_program" >/dev/null
}
trap cleanup EXIT

[ -n "$first_started" ] && [ -n "$second_started" ] || fail "both processes are described"
[ "$first_started" != "$second_started" ] || fail "the two processes started in different seconds"
echo "the second process is $second, $sleep_program, started $second_started"

# A number whose process started at another time is another process.
said="$(end_process "$second" "$first_started" "$sleep_program")"
echo "  under the first process's start time: $said"
if is_same_process "$second" "$second_started" "$sleep_program"; then
  echo "  ok: a number that names a process started at another time is left alone"
else
  fail "a number that names a process started at another time was signalled"
fi

# A number whose process runs another program is another process.
said="$(end_process "$second" "$second_started" "/usr/bin/not-what-was-started")"
echo "  under another program: $said"
if is_same_process "$second" "$second_started" "$sleep_program"; then
  echo "  ok: a number that names a process running another program is left alone"
else
  fail "a number that names a process running another program was signalled"
fi

# The record that describes it ends it.
end_process "$second" "$second_started" "$sleep_program"
wait "$second" 2>/dev/null || true
if is_same_process "$second" "$second_started" "$sleep_program"; then
  fail "the process the record describes was not ended"
else
  echo "  ok: the process the record describes is ended"
fi

# A process that has gone leaves nothing to signal and nothing to say.
end_process "$first" "$first_started" "$sleep_program"
wait "$first" 2>/dev/null || true
said="$(end_process "$first" "$first_started" "$sleep_program")"
if [ -z "$said" ] || [ "$(process_started "$first")" != "$first_started" ]; then
  echo "  ok: a record of a process that has gone signals nothing"
else
  fail "a record of a process that has gone was taken for a live one: $said"
fi

# And a process that has gone before it is recorded is not recorded, without ending a script that
# runs under `set -e` and `pipefail`, as this one does.
remember_process "$first" "$sleep_program"
if [ "${#owned_processes[@]}" -eq 0 ]; then
  echo "  ok: a process that has gone is not recorded, and the script carries on"
else
  fail "a process that has gone was recorded: ${owned_processes[*]}"
fi

# The job-table stop, end_own_job. The stand-ins start in the form e2e-permissions.sh starts its
# daemon: a subshell that execs a program named through a variable, with redirections, so the job
# spec is matched against the job's own text, before expansion. A third job is a bystander that no
# spec here names. Only processes this check starts are ever signalled.
stubs="$(mktemp -d "${TMPDIR:-/tmp}/owned-jobs.XXXXXX")"
mkdir "$stubs/bin"
printf '#!/bin/sh\nexec sleep 300\n' >"$stubs/bin/kr-stub-daemon"
printf '#!/bin/sh\nexit 0\n' >"$stubs/bin/kr-stub-quick"
chmod +x "$stubs/bin/kr-stub-daemon" "$stubs/bin/kr-stub-quick"

sleep 300 &
bystander=$!
bystander_started="$(process_started "$bystander")"
( cd "$stubs" && exec "$stubs/bin/kr-stub-daemon" --stub "$stubs/r" ) >"$stubs/daemon.log" 2>&1 &
daemon=$!
daemon_started="$(process_started "$daemon")"
# What follows the sleep is the program's own start, which `exec` has not necessarily reached yet.
sleep 0.5
if [ -n "$(jobs -p '%?/bin/kr-stub-daemon' 2>/dev/null)" ]; then
  echo "  ok: the spec is matched against the job's own text, before expansion"
else
  fail "the job spec %?/bin/kr-stub-daemon names no job of the script's own start form"
fi

# (1) A running job is ended through its spec, and nothing else is.
end_own_job '%?/bin/kr-stub-daemon' >"$stubs/said"
said="$(cat "$stubs/said")"
rc=0
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if ! { jobs -rp | grep -q -x "$daemon"; }; then break; fi
  sleep 0.5
done
wait "$daemon" 2>/dev/null || rc=$?
# 143 is the status of a call ended by TERM; 127 where the shell had already reported the job and let it go.
if { [ "$rc" -eq 143 ] || [ "$rc" -eq 127 ]; } && [ -z "$said" ] && ! is_same_process "$daemon" "$daemon_started" "$sleep_program"; then
  echo "  ok: a running job is ended through its spec (status $rc)"
else
  fail "the running job was not ended by its spec (status $rc, said: $said)"
fi
if jobs -rp | grep -q -x "$bystander"; then
  echo "  ok: a job no spec names is left running"
else
  fail "the bystander job did not stay running"
fi

# (2) A job that ended and was collected, and that the table still lists, is not signalled. The
# shell answers 0 with nothing sent for such a job, or 1 for one it has removed: both are taken, and
# what is asserted is that nothing else was reached and the script went on.
( cd "$stubs" && exec "$stubs/bin/kr-stub-quick" "$stubs/r" ) >"$stubs/quick.log" 2>&1 &
quick=$!
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if ! { jobs -rp | grep -q -x "$quick"; }; then break; fi
  sleep 0.5
done
end_own_job '%?/bin/kr-stub-quick' >"$stubs/said"
said="$(cat "$stubs/said")"
case $said in
  "no job of this script that is still running matches %?/bin/kr-stub-quick"*)
    echo "  ok: a job that has ended is not signalled and the stop says so" ;;
  *) fail "a job that has ended was not left alone: $said" ;;
esac
rc=0
kill -TERM '%?/bin/kr-stub-quick' 2>/dev/null || rc=$?
if [ "$rc" -eq 0 ] || [ "$rc" -eq 1 ]; then
  echo "  ok: the shell answered $rc for the ended job, and the script went on"
else
  fail "the shell answered $rc for a job that has ended"
fi

# (3) A job the shell has removed from its table: the stop sends nothing and still succeeds.
jobs >/dev/null 2>&1 || true
end_own_job '%?/bin/kr-stub-quick' >"$stubs/said"
said="$(cat "$stubs/said")"
case $said in
  "no job of this script that is still running matches %?/bin/kr-stub-quick"*)
    echo "  ok: a job the table no longer holds is not signalled and the stop says so" ;;
  *) fail "a job the table no longer holds was not left alone: $said" ;;
esac
if jobs -rp | grep -q -x "$bystander"; then
  echo "  ok: the bystander stayed running through both"
else
  fail "the bystander job was reached by a stop that named another job"
fi
end_process "$bystander" "$bystander_started" "$sleep_program" >/dev/null
wait "$bystander" 2>/dev/null || true
rm -r -- "${stubs:?}"

if [ "$failed" -ne 0 ]; then
  exit 1
fi
echo "every record was honoured"
