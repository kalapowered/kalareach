#!/usr/bin/env bash
# shellcheck disable=SC2329
# Waits while a landing run (the core-ci workflow) is in progress, so that a scheduled run does not
# take the hosted macOS runners that the landing gate needs. The gate's ten macOS jobs queue behind
# whatever else holds the pool of five, and a night's report or baseline run holds up to three
# of them for hours.
#
#   scripts/wait-for-core-ci.sh                  wait, then go on (always exits 0 once it has begun)
#   scripts/wait-for-core-ci.sh --self-test      check the script's own decisions, every case
#   scripts/wait-for-core-ci.sh --self-test NAME check one case alone
#
# Only a run started by the schedule waits: a person who starts a run by hand wants it now. What
# it waits for is a landing run: a core-ci run started by a push (core-ci runs on pushes to main
# alone) or by hand. A run of a pull request never holds the night: the repository is public, and a
# third party's pull requests start runs of their own. A manual run holds, and so does one with its
# macOS jobs turned off, because the list of runs does not carry a run's inputs; such a run ends
# in hours, and a night's run that waits for it is late and not lost.
#
# The script asks the API for the runs of each status that is not finished and each landing event,
# one read for each pair, with the job's own token (`actions: read` and nothing more). It asks by
# status and not for the newest runs, so a landing run is found under any number of newer runs. The
# statuses are read in the order a run moves through them (requested, pending, waiting, queued, in
# progress), so a run that moves forward between two reads of one round meets a later read. A round
# that finds no run reads every pair once more before the script goes on. One run is enough to wait.
# A round reads up to nine pairs, so the rounds are three minutes apart: the job's token has 1,000
# reads an hour for the whole repository. The script never cancels, reruns or changes anything.
#
# Each read runs under `timeout -k`: the end signal after the read's limit (60 seconds) and the
# kill signal a few seconds after it (5), both cut to the time left before the bound, so a read that
# stalls, or ignores the end signal, cannot hold the script past its bound. Each sleep is cut to
# the time left. It prints why it waits, goes on when no run is in progress, and goes on at its
# bound (340 minutes, under the 360 at which GitHub ends a hosted job) whatever is still running. A
# read that fails five times in a row also goes on: a schedule is never held up by a fault in the
# wait. When the script waited or went on without a clean answer, it adds one line to the job's
# summary.
#
# Settings, all optional:
#   KR_WAIT_EVENT          what started the run (the workflow passes `github.event_name`)
#   KR_WAIT_WORKFLOW       the workflow file to watch (core-ci.yml)
#   KR_WAIT_MAX_SECONDS    the bound (20400)
#   KR_WAIT_POLL_SECONDS   the time between two rounds of reads (180)
#   KR_WAIT_READ_SECONDS   the time limit of one read (60)
#   KR_WAIT_KILL_SECONDS   the time from the end signal to the kill signal of one read (5)
#   KR_WAIT_MAX_FAILURES   failed reads in a row before it goes on (5)
#
# The self-test starts nothing but this bash: it replaces `gh`, `timeout` and `sleep` with
# functions of its own and the clock with one that the sleeps advance. It makes no file, reads none
# and calls no network. Its two cases of a stalled read wait two seconds and one second in a loop
# of bash itself. One case, `hard_end`, runs the real `timeout` on a child of its own that ignores
# the end signal, and so it signals that child: it runs only where KR_WAIT_SELF_TEST_HARD_END=1 is
# set (the build host), and is skipped, and said to be skipped, everywhere else.

set -uo pipefail

log=""
quiet=""
runs=""
read_error=""
summary_text=""
repository=""
workflow=""
own_run=""
max_wait=0
poll=1
read_limit=60
kill_grace=5
max_failures=1
started=0
now=0

# The statuses of a run that is not finished, in the order a run moves through them, and the
# events that start a landing run.
statuses="requested pending waiting queued in_progress"
events="push workflow_dispatch"

say() {
  log+="$*"$'\n'
  if [ -z "$quiet" ]; then
    printf '%s\n' "$*"
  fi
}

# Whether a run started by this event waits: the schedule's does, a manual run's does not.
should_wait() {
  [ "$1" = schedule ]
}

# Sets `now` to the seconds since the wait began. A function that sets a variable and not one that
# prints, so that the self-test's clock can count the reads.
now_seconds() {
  now=$((SECONDS - started))
}

# One pass over every pair of status and event. Sets `runs` to the first landing run that is not
# finished, other than the run that asks, as "<id> <status> <event> <branch> <created>", and stops
# there, or leaves it empty when there is none. Returns 1 when the runs cannot be read, and sets
# `read_error`. Each read has the time limit `read_limit` and the kill signal `kill_grace` after
# it, both cut so that the read ends before the bound, and no read starts when under two seconds
# are left.
read_pass() {
  local status_name event_name text rc left limit grace line id event
  for status_name in $statuses; do
    for event_name in $events; do
      now_seconds
      left=$((max_wait - now))
      if [ "$left" -lt 2 ]; then
        read_error="the bound was reached before the reads were done"
        return 1
      fi
      limit=$read_limit
      if [ "$limit" -gt $((left - 1)) ]; then
        limit=$((left - 1))
      fi
      grace=$kill_grace
      if [ "$grace" -gt $((left - limit)) ]; then
        grace=$((left - limit))
      fi
      rc=0
      text="$(timeout -k "$grace" "$limit" gh api \
        "repos/${repository}/actions/workflows/${workflow}/runs?status=${status_name}&event=${event_name}&per_page=20" \
        --jq '.workflow_runs[] | "\(.id) \(.status) \(.event) \(.head_branch) \(.created_at)"' \
        2> /dev/null)" || rc=$?
      # 124 is the end signal's; 137 is the kill signal's, for a read that ignored the end signal.
      if [ "$rc" -eq 124 ] || [ "$rc" -eq 137 ]; then
        read_error="a read took more than $limit seconds"
        return 1
      fi
      if [ "$rc" -ne 0 ]; then
        read_error="gh api ended with status $rc"
        return 1
      fi
      while IFS= read -r line; do
        if [ -z "$line" ]; then
          continue
        fi
        read -r id _ event _ <<< "$line"
        # The read asked for one event; the check stands as a second guard against a pull request.
        if [ "$id" = "$own_run" ] || { [ "$event" != push ] && [ "$event" != workflow_dispatch ]; }; then
          continue
        fi
        runs="$line"
        return 0
      done <<< "$text"
    done
  done
  return 0
}

# A round of reads: one pass, and when it finds no run a second one, so that a run that was
# created or moved while the first pass went by is not missed. Sets `runs` as `read_pass` does.
read_runs() {
  local pass
  runs=""
  for pass in 1 2; do
    read_pass || return 1
    if [ -n "$runs" ]; then
      return 0
    fi
    if [ "$pass" = 1 ]; then
      say "no run found in the first reads: reading every state once more"
    fi
  done
  return 0
}

# "<n> minutes" for a count of seconds, rounded down.
minutes() {
  printf '%s minutes' "$(($1 / 60))"
}

# The run in `runs` as "<workflow> <id> (<event> on <branch>, <status>)".
describe_runs() {
  local id status event branch _
  read -r id status event branch _ <<< "$runs"
  printf '%s %s (%s on %s, %s)' "$workflow" "$id" "$event" "$branch" "$status"
}

# Waits until no landing run is in progress, the bound is reached or the reads fail. Sets
# `summary_text` (empty when there was nothing to say). Always returns 0.
wait_for_core_ci() {
  local failures=0 polls=0 seen="" last_ok="" left pause
  started=$SECONDS
  summary_text=""
  while :; do
    now_seconds
    if [ "$now" -ge "$max_wait" ]; then
      say "the bound of $(minutes "$max_wait") is reached: going on"
      if [ "$last_ok" = 1 ]; then
        summary_text="The scheduled run waited $(minutes "$now") for ${seen}, which was still in progress at the bound of $(minutes "$max_wait"), and went on."
      elif [ "$last_ok" = 0 ]; then
        summary_text="The scheduled run could not read the $workflow runs ($read_error) and went on at the bound of $(minutes "$max_wait")."
      else
        summary_text="The scheduled run reached the bound of $(minutes "$max_wait") before its first read and went on."
      fi
      return 0
    fi
    if read_runs; then
      now_seconds
      failures=0
      last_ok=1
      if [ -z "$runs" ]; then
        if [ -z "$seen" ]; then
          say "no $workflow run is in progress: going on"
        else
          say "no $workflow run is in progress any more after $(minutes "$now"): going on"
          summary_text="The scheduled run waited $(minutes "$now") for ${seen} to end, then went on."
        fi
        return 0
      fi
      seen="$(describe_runs)"
      if [ "$polls" -eq 0 ] || [ $((polls % 10)) -eq 0 ]; then
        say "waiting for $seen; waited $(minutes "$now") of $(minutes "$max_wait")"
      fi
    else
      now_seconds
      last_ok=0
      failures=$((failures + 1))
      say "could not read the $workflow runs ($read_error): try $failures of $max_failures"
      if [ "$failures" -ge "$max_failures" ]; then
        say "going on without a clean answer"
        summary_text="The scheduled run could not read the $workflow runs ($read_error) in $max_failures tries and went on without waiting."
        return 0
      fi
    fi
    left=$((max_wait - now))
    pause=$poll
    if [ "$left" -lt "$pause" ]; then
      pause=$left
    fi
    if [ "$pause" -gt 0 ]; then
      sleep "$pause"
    fi
    polls=$((polls + 1))
  done
}

# The cases of the self-test, in the order they run. Each case prints one line, `ok: <name>` or,
# for each wrong answer, `FAIL: <name>: ...`; a case that cannot run here says `skipped: <name>`.
self_cases="no_run run_ends run_never_ends queued_manual_run sleeps_cut own_run pull_request \
pull_request_server_ignores_event many_newer_runs always_fails flaky_reads run_moves_forward \
second_pass stalled_read_bound stalled_reads_in_a_row hard_end should_wait"

self_test() {
  local selected="${1:-}" names passed=0 skipped=0 failed=0 name
  local scenario="" own_run="777" real_clock=0 expected_limit="" expected_grace="" limit_max=60
  local honor_event=1 fake_extra=0 slept="" gone_id="" gone_at=999999 fail_until=0 ticks=0
  local moves_id="" moves_at=0 appear_id="" appear_at=0 current_case="" case_failed=0 case_skipped=0
  local -a fake_runs=()
  local landing="4001 in_progress push main 2026-01-01T00:00:00Z"
  quiet=1
  repository="owner/repository"
  workflow="core-ci.yml"
  names="$self_cases"
  if [ -n "$selected" ]; then
    case " $names " in
      *" $selected "*) names="$selected" ;;
      *)
        echo "no case $selected; the cases are: $names" >&2
        return 2
        ;;
    esac
  fi

  expect() {
    if [ "$2" != "$3" ]; then
      printf 'FAIL: %s: %s: expected [%s], got [%s]\n' "$current_case" "$1" "$2" "$3"
      case_failed=1
    fi
  }
  # The clock: the real seconds in the cases that stall a read, and the sleeps' own seconds in the
  # others, so that a night's bound passes in no time. `ticks` counts the readings of the clock;
  # the script reads it once at the top of a round, once before each read and once after the
  # round, and the cases that move a run between reads count on that.
  now_seconds() {
    ticks=$((ticks + 1))
    if [ "$real_clock" = 1 ]; then
      now=$((SECONDS - started + fake_extra))
    else
      now=$fake_extra
    fi
  }
  sleep() {
    slept+=" $1"
    fake_extra=$((fake_extra + $1))
  }
  # The stand-in for `timeout` takes the script's own form, `-k <grace> <limit> gh api ...`. It
  # refuses a limit over `limit_max` or under one (status 97), a limit other than `expected_limit`
  # when the case names one (97), and a grace other than `expected_grace` (96). A stalled read waits
  # its limit in a loop of bash itself and ends with status 124. In the case `hard_end` the
  # command is replaced by a child that ignores the end signal for eight seconds and the real
  # `timeout` is run on it with the script's own options.
  timeout() {
    local -a options=()
    local limit end
    while [ "$#" -gt 0 ] && [ "$1" != gh ]; do
      options+=("$1")
      shift
    done
    limit="${options[${#options[@]}-1]}"
    if [ "$limit" -gt "$limit_max" ] || [ "$limit" -lt 1 ]; then
      return 97
    fi
    if [ -n "$expected_limit" ] && [ "$limit" != "$expected_limit" ]; then
      return 97
    fi
    if [ -n "$expected_grace" ] && { [ "${options[0]}" != -k ] || [ "${options[1]}" != "$expected_grace" ]; }; then
      return 96
    fi
    case "$scenario" in
      stall)
        end=$((SECONDS + limit))
        while [ "$SECONDS" -lt "$end" ]; do :; done
        return 124
        ;;
      hard)
        # The program is bash's own text, expanded by the child and not here.
        # shellcheck disable=SC2016
        command timeout "${options[@]}" bash -c 'trap "" TERM; end=$((SECONDS + 8)); while [ "$SECONDS" -lt "$end" ]; do :; done'
        return $?
        ;;
    esac
    "$@"
  }
  # The stand-in for `gh` answers only the one read-only form the script uses: `api <path> --jq
  # <filter>`, the path being a workflow's runs read by a status. It answers as the API does: the
  # runs of that status (and of that event, when the read names one; `honor_event` 0 makes it
  # ignore the event, as a server that did not know it would), the newest first, one page of
  # `per_page`. A read with no status, and any other call, fails the case. A run can end at a time
  # (`gone_at`), be unseen until a count of readings of the clock (`appear_at`), or move to in
  # progress at one (`moves_at`).
  gh() {
    local query field want_status="" want_event="" per_page="" line id st ev rest printed=0
    local -a fields
    if [ "$#" -ne 4 ] || [ "$1" != api ] || [ "$3" != --jq ]; then
      return 64
    fi
    case "$2" in
      repos/owner/repository/actions/workflows/core-ci.yml/runs\?*) query="${2#*\?}" ;;
      *) return 65 ;;
    esac
    IFS='&' read -r -a fields <<< "$query"
    for field in "${fields[@]}"; do
      case "$field" in
        status=*) want_status="${field#status=}" ;;
        event=*) want_event="${field#event=}" ;;
        per_page=*) per_page="${field#per_page=}" ;;
      esac
    done
    if [ -z "$want_status" ] || [ -z "$per_page" ]; then
      return 66
    fi
    if [ "$now" -lt "$fail_until" ]; then
      return 1
    fi
    for line in ${fake_runs[@]+"${fake_runs[@]}"}; do
      read -r id st ev rest <<< "$line"
      if [ "$id" = "$moves_id" ] && [ "$ticks" -ge "$moves_at" ]; then
        st=in_progress
      fi
      if [ "$id" = "$appear_id" ] && [ "$ticks" -lt "$appear_at" ]; then
        continue
      fi
      if [ "$id" = "$gone_id" ] && [ "$now" -ge "$gone_at" ]; then
        continue
      fi
      if [ "$st" != "$want_status" ]; then
        continue
      fi
      if [ "$honor_event" = 1 ] && [ -n "$want_event" ] && [ "$ev" != "$want_event" ]; then
        continue
      fi
      if [ "$printed" -ge "$per_page" ]; then
        break
      fi
      printf '%s %s %s %s\n' "$id" "$st" "$ev" "$rest"
      printed=$((printed + 1))
    done
  }
  # The number of words in a list of sleeps.
  words() {
    # shellcheck disable=SC2086
    set -- $1
    echo "$#"
  }
  has_once_more() {
    case "$log" in
      *"reading every state once more"*) echo yes ;;
      *) echo no ;;
    esac
  }
  reset_case() {
    poll=60
    read_limit=60
    kill_grace=5
    max_wait=600
    max_failures=5
    scenario=none
    real_clock=0
    expected_limit=""
    expected_grace=""
    limit_max=60
    honor_event=1
    fake_runs=()
    gone_id=""
    gone_at=999999
    fail_until=0
    moves_id=""
    moves_at=0
    appear_id=""
    appear_at=0
    fake_extra=0
    slept=""
    ticks=0
    now=0
    log=""
    summary_text=""
  }
  run_case() {
    fake_extra=0
    slept=""
    ticks=0
    log=""
    wait_for_core_ci
  }

  case_no_run() {
    reset_case
    run_case
    expect "no wait" "0" "$(words "$slept")"
    expect "no summary line" "" "$summary_text"
  }
  case_run_ends() {
    reset_case
    fake_runs=("$landing")
    gone_id=4001 gone_at=300
    run_case
    expect "five waits" " 60 60 60 60 60" "$slept"
    expect "the summary says how long" \
      "The scheduled run waited 5 minutes for core-ci.yml 4001 (push on main, in_progress) to end, then went on." "$summary_text"
  }
  case_run_never_ends() {
    reset_case
    fake_runs=("$landing")
    run_case
    expect "ten waits to the bound" "10" "$(words "$slept")"
    expect "the summary names the bound" \
      "The scheduled run waited 10 minutes for core-ci.yml 4001 (push on main, in_progress), which was still in progress at the bound of 10 minutes, and went on." "$summary_text"
  }
  case_queued_manual_run() {
    reset_case
    fake_runs=("4002 queued workflow_dispatch main 2026-01-01T00:00:01Z")
    max_wait=120
    run_case
    expect "a queued manual run holds" " 60 60" "$slept"
  }
  case_sleeps_cut() {
    reset_case
    fake_runs=("$landing")
    max_wait=90
    run_case
    expect "each sleep is cut to the time that is left" " 60 30" "$slept"
  }
  case_own_run() {
    reset_case
    fake_runs=("777 in_progress push main 2026-01-01T00:00:00Z")
    run_case
    expect "the run that asks is never a reason to wait" "" "$slept"
  }
  case_pull_request() {
    reset_case
    fake_runs=("9001 in_progress pull_request feature 2026-01-01T00:00:00Z" "9002 queued pull_request feature 2026-01-01T00:00:00Z")
    run_case
    expect "a pull request run in progress or queued does not hold" "" "$slept"
  }
  case_pull_request_server_ignores_event() {
    reset_case
    fake_runs=("9001 in_progress pull_request feature 2026-01-01T00:00:00Z" "9002 queued pull_request feature 2026-01-01T00:00:00Z")
    honor_event=0
    run_case
    expect "a pull request run does not hold when the server ignores the event" "" "$slept"
  }
  # A landing run with sixty newer runs of pull requests in progress and sixty newer finished runs
  # above it: the newest fifty runs hold none of it, and a read by status finds it.
  case_many_newer_runs() {
    local number=0
    reset_case
    while [ "$number" -lt 60 ]; do
      fake_runs+=("$((9100 + number)) in_progress pull_request feature 2026-01-02T00:00:00Z")
      number=$((number + 1))
    done
    number=0
    while [ "$number" -lt 60 ]; do
      fake_runs+=("$((9200 + number)) completed push main 2026-01-02T00:00:00Z")
      number=$((number + 1))
    done
    fake_runs+=("$landing")
    gone_id=4001 gone_at=120
    run_case
    expect "a landing run under many newer runs holds" " 60 60" "$slept"
  }
  case_always_fails() {
    reset_case
    fake_runs=("$landing")
    fail_until=999999
    run_case
    expect "four waits, then it goes on" " 60 60 60 60" "$slept"
    expect "the summary says so" \
      "The scheduled run could not read the core-ci.yml runs (gh api ended with status 1) in 5 tries and went on without waiting." "$summary_text"
  }
  case_flaky_reads() {
    reset_case
    fail_until=120
    run_case
    expect "two failed reads, then a clean one: two waits, no summary line" " 60 60:" "$slept:$summary_text"
  }
  # A push run that is queued while the first reads of a round go by and in progress from the
  # third read on. The round reads the statuses in the order a run moves, in progress last, and so
  # meets it in the first pass: the log does not say that the round went over again. In the old
  # order, in progress first, the first pass misses it and only the second pass finds it. Every
  # read is preceded by one reading of the clock, and the round's first reading is the top's.
  case_run_moves_forward() {
    reset_case
    fake_runs=("4001 queued push main 2026-01-01T00:00:00Z")
    moves_id=4001 moves_at=4
    max_wait=120
    run_case
    expect "the run that moves forward holds" " 60 60" "$slept"
    expect "the first pass finds it: no second pass" "no" "$(has_once_more)"
  }
  # A run that the first pass cannot see (the tenth reading of the clock is the last of the first
  # pass) and the second can: the round reads every pair once more before it goes on.
  case_second_pass() {
    reset_case
    fake_runs=("$landing")
    appear_id=4001 appear_at=12
    max_wait=120
    run_case
    expect "a run seen only by the second pass holds" " 60 60" "$slept"
    expect "the round went over again" "yes" "$(has_once_more)"
  }
  # A read that stalls is cut to the time left before the bound: two seconds of three, with one
  # second for the kill signal. It ends at the bound, not after it.
  case_stalled_read_bound() {
    reset_case
    fake_runs=("$landing")
    scenario=stall real_clock=1 poll=1 read_limit=3 kill_grace=1 max_wait=3 max_failures=100
    expected_limit=2 expected_grace=1
    run_case
    expect "the summary names the cut limit and the bound" \
      "The scheduled run could not read the core-ci.yml runs (a read took more than 2 seconds) and went on at the bound of 0 minutes." "$summary_text"
    expect "a stalled read does not carry the script past its bound" "yes" "$([ "$now" -le $((max_wait + 1)) ] && echo yes || echo no)"
  }
  case_stalled_reads_in_a_row() {
    reset_case
    fake_runs=("$landing")
    scenario=stall real_clock=1 poll=1 read_limit=1 kill_grace=1 max_wait=100 max_failures=2
    expected_limit=1
    run_case
    expect "two stalled reads in a row: the script goes on and says so" \
      "The scheduled run could not read the core-ci.yml runs (a read took more than 1 seconds) in 2 tries and went on without waiting." "$summary_text"
  }
  # A read whose program ignores the end signal for eight seconds. The real `timeout` sends the end
  # signal after two seconds and the kill signal one second after it (three seconds of three), and
  # the script goes on at its bound. Without the kill signal the child ends by itself after eight
  # seconds and the script is long past its bound. It signals the case's own child and nothing else,
  # and runs only where KR_WAIT_SELF_TEST_HARD_END=1 is set.
  case_hard_end() {
    if [ "${KR_WAIT_SELF_TEST_HARD_END:-}" != 1 ]; then
      case_skipped=1
      return 0
    fi
    reset_case
    fake_runs=("$landing")
    scenario=hard real_clock=1 poll=1 read_limit=2 kill_grace=2 max_wait=3 max_failures=100
    expected_limit=2 expected_grace=1
    run_case
    expect "the summary names the cut limit and the bound" \
      "The scheduled run could not read the core-ci.yml runs (a read took more than 2 seconds) and went on at the bound of 0 minutes." "$summary_text"
    expect "a read that ignores the end signal does not carry the script past its bound" "yes" "$([ "$now" -le $((max_wait + 1)) ] && echo yes || echo no)"
  }
  case_should_wait() {
    expect "a scheduled run waits" "yes" "$(should_wait schedule && echo yes || echo no)"
    expect "a run started by hand does not wait" "no" "$(should_wait workflow_dispatch && echo yes || echo no)"
    expect "a run started by a push does not wait" "no" "$(should_wait push && echo yes || echo no)"
  }

  for name in $names; do
    current_case="$name"
    case_failed=0
    case_skipped=0
    "case_$name"
    if [ "$case_skipped" -eq 1 ]; then
      echo "skipped: $name (it signals its own child through timeout and runs where KR_WAIT_SELF_TEST_HARD_END=1 is set)"
      skipped=$((skipped + 1))
    elif [ "$case_failed" -eq 0 ]; then
      echo "ok: $name"
      passed=$((passed + 1))
    else
      failed=1
    fi
  done
  if [ "$failed" -ne 0 ]; then
    echo "wait-for-core-ci self-test: FAILED"
    return 1
  fi
  echo "wait-for-core-ci self-test: ok ($passed passed, $skipped skipped)"
}

main() {
  case "${1:-}" in
    --self-test)
      self_test "${2:-}"
      return
      ;;
    "") ;;
    *)
      echo "usage: scripts/wait-for-core-ci.sh [--self-test [case]]" >&2
      return 2
      ;;
  esac
  local event="${KR_WAIT_EVENT:-${GITHUB_EVENT_NAME:-}}"
  repository="${GITHUB_REPOSITORY:-}"
  workflow="${KR_WAIT_WORKFLOW:-core-ci.yml}"
  max_wait="${KR_WAIT_MAX_SECONDS:-20400}"
  poll="${KR_WAIT_POLL_SECONDS:-180}"
  read_limit="${KR_WAIT_READ_SECONDS:-60}"
  kill_grace="${KR_WAIT_KILL_SECONDS:-5}"
  max_failures="${KR_WAIT_MAX_FAILURES:-5}"
  own_run="${GITHUB_RUN_ID:-none}"
  local value
  for value in "$max_wait" "$poll" "$read_limit" "$kill_grace" "$max_failures"; do
    case "$value" in
      '' | *[!0-9]*)
        echo "the settings KR_WAIT_MAX_SECONDS, KR_WAIT_POLL_SECONDS, KR_WAIT_READ_SECONDS, KR_WAIT_KILL_SECONDS and KR_WAIT_MAX_FAILURES must be whole numbers" >&2
        return 2
        ;;
    esac
  done
  if [ "$poll" -lt 1 ] || [ "$read_limit" -lt 1 ] || [ "$kill_grace" -lt 1 ] || [ "$max_failures" -lt 1 ] || [ -z "$repository" ]; then
    echo "KR_WAIT_POLL_SECONDS, KR_WAIT_READ_SECONDS, KR_WAIT_KILL_SECONDS and KR_WAIT_MAX_FAILURES must be at least 1, and GITHUB_REPOSITORY must be set" >&2
    return 2
  fi
  if ! should_wait "$event"; then
    say "this run was started by '${event:-nothing}', not by the schedule: it does not wait"
    return 0
  fi
  if ! command -v timeout > /dev/null; then
    echo "the wait needs the timeout command to limit each read" >&2
    return 2
  fi
  wait_for_core_ci
  if [ -n "$summary_text" ] && [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    printf '%s\n' "$summary_text" >> "$GITHUB_STEP_SUMMARY"
  fi
  return 0
}

main "$@"
