#!/usr/bin/env bash
# Waits while a landing run (the core-ci workflow) is in progress, so that a scheduled run does not
# take the hosted macOS runners that the landing gate needs. The gate's ten macOS jobs queue behind
# whatever else holds the pool of five, and a night's report or baseline run holds up to three
# of them for hours.
#
#   scripts/wait-for-core-ci.sh               wait, then go on (always exits 0 once it has begun)
#   scripts/wait-for-core-ci.sh --self-test   check the script's own decisions
#
# Only a run started by the schedule waits: a person who starts a run by hand wants it now. The
# script reads the repository's runs of the workflow with `gh api` and the job's own token, which
# needs `actions: read` and nothing more; it never cancels, reruns or changes anything. It prints
# why it waits, goes on when no run is in progress, and goes on at its bound (340 minutes, under
# the 360 at which GitHub ends a hosted job) whatever is still running. A read of the runs that
# fails five times in a row also goes on: a schedule is never held up by a fault in the wait.
# When the script waited or went on without a clean answer, it adds one line to the job's summary.
#
# Settings, all optional:
#   KR_WAIT_EVENT          what started the run (the workflow passes `github.event_name`)
#   KR_WAIT_WORKFLOW       the workflow file to watch (core-ci.yml)
#   KR_WAIT_MAX_SECONDS    the bound (20400)
#   KR_WAIT_POLL_SECONDS   the time between two reads (60)
#   KR_WAIT_MAX_FAILURES   failed reads in a row before it goes on (5)
#
# The self-test starts nothing but this bash: it replaces `gh` and `sleep` with functions of its
# own, makes no file and reads none, and calls no network.

set -uo pipefail

log=""
quiet=""
runs=""
read_error=""
waited=0
summary_text=""
repository=""
workflow=""
own_run=""
max_wait=0
poll=1
max_failures=1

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

# Sets `runs` to one line for each run of the workflow that is not finished, other than the run
# that asks: "<id> <status> <event> <branch> <created>". Returns 1 when the runs cannot be read.
read_runs() {
  local text status=0 line
  text="$(gh api "repos/${repository}/actions/workflows/${workflow}/runs?per_page=50" \
    --jq '.workflow_runs[] | select(.status != "completed") | "\(.id) \(.status) \(.event) \(.head_branch) \(.created_at)"' \
    2> /dev/null)" || status=$?
  if [ "$status" -ne 0 ]; then
    read_error="gh api ended with status $status"
    return 1
  fi
  runs=""
  while IFS= read -r line; do
    if [ -z "$line" ] || [ "${line%% *}" = "$own_run" ]; then
      continue
    fi
    runs+="$line"$'\n'
  done <<< "$text"
  return 0
}

# "<n> minutes" for a count of seconds, rounded down.
minutes() {
  printf '%s minutes' "$(($1 / 60))"
}

# The first run of `runs` as "<id> (<event> on <branch>, <status>)", and how many more there are.
describe_runs() {
  local first id status event branch _ count=0 line
  first="${runs%%$'\n'*}"
  read -r id status event branch _ <<< "$first"
  while IFS= read -r line; do
    if [ -n "$line" ]; then
      count=$((count + 1))
    fi
  done <<< "$runs"
  printf '%s %s (%s on %s, %s)' "$workflow" "$id" "$event" "$branch" "$status"
  if [ "$count" -gt 1 ]; then
    printf ' and %s more' "$((count - 1))"
  fi
}

# Waits until no run of the workflow is in progress, the bound is reached or the reads fail. Sets
# `summary_text` (empty when there was nothing to say) and `waited`. Always returns 0.
wait_for_core_ci() {
  local failures=0 polls=0 started=$SECONDS seen="" now
  waited=0
  summary_text=""
  while :; do
    if read_runs; then
      failures=0
      if [ -z "$runs" ]; then
        if [ -z "$seen" ]; then
          say "no $workflow run is in progress: going on"
        else
          say "no $workflow run is in progress any more after $(minutes "$waited"): going on"
          summary_text="The scheduled run waited $(minutes "$waited") for ${seen} to end, then went on."
        fi
        return 0
      fi
      now="$(describe_runs)"
      seen="$now"
      if [ "$polls" -eq 0 ] || [ $((polls % 10)) -eq 0 ]; then
        say "waiting for $now; waited $(minutes "$waited") of $(minutes "$max_wait")"
      fi
      if [ "$waited" -ge "$max_wait" ] || [ $((SECONDS - started)) -ge "$max_wait" ]; then
        say "the bound of $(minutes "$max_wait") is reached with $now still in progress: going on"
        summary_text="The scheduled run waited $(minutes "$waited") for ${seen}, which was still in progress at the bound of $(minutes "$max_wait"), and went on."
        return 0
      fi
    else
      failures=$((failures + 1))
      say "could not read the $workflow runs ($read_error): try $failures of $max_failures"
      if [ "$failures" -ge "$max_failures" ]; then
        say "going on without a clean answer"
        summary_text="The scheduled run could not read the $workflow runs ($read_error) in $max_failures tries and went on without waiting."
        return 0
      fi
      if [ "$waited" -ge "$max_wait" ] || [ $((SECONDS - started)) -ge "$max_wait" ]; then
        say "the bound of $(minutes "$max_wait") is reached: going on"
        summary_text="The scheduled run could not read the $workflow runs ($read_error) and went on at the bound of $(minutes "$max_wait")."
        return 0
      fi
    fi
    sleep "$poll"
    waited=$((waited + poll))
    polls=$((polls + 1))
  done
}

self_test() {
  local failed=0 sleeps=0 scenario="" own_run="777"
  quiet=1
  repository="owner/repository"
  workflow="core-ci.yml"
  poll=60
  max_wait=600
  max_failures=5
  expect() {
    if [ "$2" != "$3" ]; then
      printf 'FAIL: %s: expected [%s], got [%s]\n' "$1" "$2" "$3"
      failed=1
    else
      printf 'ok: %s\n' "$1"
    fi
  }
  # The stand-in for `gh` answers only the one read-only form the script uses: `api <path> --jq
  # <filter>`, the path being a workflow's runs. Any other call fails, and so fails the case.
  gh() {
    if [ "$#" -ne 4 ] || [ "$1" != api ] || [ "$3" != --jq ]; then
      return 64
    fi
    case "$2" in
      repos/owner/repository/actions/workflows/core-ci.yml/runs\?per_page=50) ;;
      *) return 65 ;;
    esac
    case "$scenario" in
      none) ;;
      until300) if [ "$waited" -lt 300 ]; then printf '%s\n' "4001 in_progress push main 2026-01-01T00:00:00Z"; fi ;;
      always) printf '%s\n' "4001 in_progress push main 2026-01-01T00:00:00Z" "4002 queued workflow_dispatch proof/x 2026-01-01T00:00:01Z" ;;
      own) printf '%s\n' "777 in_progress schedule main 2026-01-01T00:00:00Z" ;;
      fail) return 1 ;;
      flaky) if [ "$waited" -lt 120 ]; then return 1; fi ;;
    esac
    return 0
  }
  sleep() {
    sleeps=$((sleeps + 1))
  }

  scenario=none sleeps=0
  wait_for_core_ci
  expect "no run: no wait" "0" "$sleeps"
  expect "no run: no summary line" "" "$summary_text"

  scenario=until300 sleeps=0
  wait_for_core_ci
  expect "a run that ends after 300 seconds: five waits" "5" "$sleeps"
  expect "a run that ends: the summary says how long" \
    "The scheduled run waited 5 minutes for core-ci.yml 4001 (push on main, in_progress) to end, then went on." "$summary_text"

  scenario=always sleeps=0
  wait_for_core_ci
  expect "a run that never ends: waits to the bound" "10" "$sleeps"
  expect "a run that never ends: the summary names the bound and the second run" \
    "The scheduled run waited 10 minutes for core-ci.yml 4001 (push on main, in_progress) and 1 more, which was still in progress at the bound of 10 minutes, and went on." "$summary_text"

  scenario=own sleeps=0
  wait_for_core_ci
  expect "the run that asks is never a reason to wait" "0" "$sleeps"

  scenario=fail sleeps=0
  wait_for_core_ci
  expect "a read that always fails: four waits, then it goes on" "4" "$sleeps"
  expect "a read that always fails: the summary says so" \
    "The scheduled run could not read the core-ci.yml runs (gh api ended with status 1) in 5 tries and went on without waiting." "$summary_text"

  scenario=flaky sleeps=0
  wait_for_core_ci
  expect "two failed reads, then a clean one: two waits, no summary line" "2:" "$sleeps:$summary_text"

  expect "a scheduled run waits" "yes" "$(should_wait schedule && echo yes || echo no)"
  expect "a run started by hand does not wait" "no" "$(should_wait workflow_dispatch && echo yes || echo no)"
  expect "a run started by a push does not wait" "no" "$(should_wait push && echo yes || echo no)"

  unset -f gh sleep expect
  if [ "$failed" -ne 0 ]; then
    echo "wait-for-core-ci self-test: FAILED"
    return 1
  fi
  echo "wait-for-core-ci self-test: ok"
}

main() {
  case "${1:-}" in
    --self-test)
      self_test
      return
      ;;
    "") ;;
    *)
      echo "usage: scripts/wait-for-core-ci.sh [--self-test]" >&2
      return 2
      ;;
  esac
  local event="${KR_WAIT_EVENT:-${GITHUB_EVENT_NAME:-}}"
  repository="${GITHUB_REPOSITORY:-}"
  workflow="${KR_WAIT_WORKFLOW:-core-ci.yml}"
  max_wait="${KR_WAIT_MAX_SECONDS:-20400}"
  poll="${KR_WAIT_POLL_SECONDS:-60}"
  max_failures="${KR_WAIT_MAX_FAILURES:-5}"
  own_run="${GITHUB_RUN_ID:-none}"
  local value
  for value in "$max_wait" "$poll" "$max_failures"; do
    case "$value" in
      '' | *[!0-9]*)
        echo "the settings KR_WAIT_MAX_SECONDS, KR_WAIT_POLL_SECONDS and KR_WAIT_MAX_FAILURES must be whole numbers" >&2
        return 2
        ;;
    esac
  done
  if [ "$poll" -lt 1 ] || [ "$max_failures" -lt 1 ] || [ -z "$repository" ]; then
    echo "KR_WAIT_POLL_SECONDS and KR_WAIT_MAX_FAILURES must be at least 1, and GITHUB_REPOSITORY must be set" >&2
    return 2
  fi
  if ! should_wait "$event"; then
    say "this run was started by '${event:-nothing}', not by the schedule: it does not wait"
    return 0
  fi
  wait_for_core_ci
  if [ -n "$summary_text" ] && [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    printf '%s\n' "$summary_text" >> "$GITHUB_STEP_SUMMARY"
  fi
  return 0
}

main "$@"
