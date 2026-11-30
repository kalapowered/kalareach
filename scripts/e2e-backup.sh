#!/usr/bin/env bash
# The recovery bundle and settings sync against real services, leg by leg.
#
# The legs under `tests/integration/backup` hold the recovery module and the settings-sync client to
# the web service itself, and this is the one command that runs them and reports what they found.
# It prints the commit, the host, the time and the origin, then one line per leg, then what the run
# left behind.
#
# Given an HTTPS origin it runs the legs a deployment can answer: the recovery bundle written by one
# fresh installation and found by another that holds only the kit. The legs that need two services,
# a deployment restored from its export, or a retention window moved by the web repository's local
# driver are named as local only and are not run.
#
# Given a loopback origin, `http://127.0.0.1:<port>`, it runs every leg on this machine, against
# local deployments of the web service: the first on that port, the others on ports the system
# chooses. `KR_WEB_TREE` names a checkout of the web repository with its dependencies installed and
# its site built (`pnpm install --frozen-lockfile && pnpm build`), whose local restore driver,
# `infra/scripts/testing/local-restore.mjs`, starts, exports, prepares, restores and stops them. The
# restore leg is a source deployment, an export on its schedule, the source stopped, a target
# prepared from that export and restored on its own schedule, and a device's stores meeting each in
# turn. The revocation and multi-device legs share a deployment of their own: three installations
# that share one settings collection, one taken out while another is away, and two that change one
# setting from one revision. The retention leg is a deployment of its own: backup storage turned on, thirty-one generations
# kept as thirty, the objects of the one pushed out deleted, and the driver's `sweep` and `age` steps
# between three phases that read the storage status, so the seven days a tombstone is kept are
# shown without waiting for them. On macOS, keep the tree on the internal disk: the Workers it starts read it.
#
# The recovery bundle belongs to an account, so its legs present an account token beside every
# device's signature: one issued with backup.write for the device that writes the bundle, and one
# issued with backup.restore for the device that restores from the kit. KR_BACKUP_TOKENS names a
# file, readable by its owner alone, that holds both for each origin. A loopback run has each local
# deployment's development-only sign-in, the driver's `sign-in` command, write it; a run against a
# deployment is handed one, and without one its bundle leg does not run. No token is printed.
#
# What it sends, and what it leaves. Every key is made for the run and discarded with it, and every
# locator and identifier is drawn fresh. A local run's deployments, their storage and the device's
# stores live in one directory under TMPDIR, removed when the run ends and kept, and named, when a
# leg failed. Against a deployment a bundle stays where it was written, because no client operation
# removes a bundle: the closing lines say what each leg left there.
#
# Usage: KR_BACKUP_TOKENS=/path/to/tokens.json scripts/e2e-backup.sh https://example.invalid
#        KR_WEB_TREE=/path/to/kalareach-web scripts/e2e-backup.sh http://127.0.0.1:8805
#
# It exits 0 when every leg that applies to the origin passed, 1 when any failed or did not run,
# and 2 when it was given no usable origin, or a loopback origin without a usable web tree.
set -euo pipefail

export LC_ALL=C

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

# shellcheck source=scripts/lib/launcher-holder.sh
. "$root/scripts/lib/launcher-holder.sh"

suite=kr-backup-integration

origin="${1:-${KR_BACKUP_ORIGIN:-}}"
if [ -z "$origin" ]; then
  echo "usage: scripts/e2e-backup.sh <https origin | http://127.0.0.1:<port>>" >&2
  echo "       the origin may come from KR_BACKUP_ORIGIN instead" >&2
  exit 2
fi

# The same rules a gateway origin is held to, applied before the value reaches a log, a signed
# request or a directory name. Nothing below repeats a value that failed them.
case "$origin" in
  https://*)
    mode=deployment
    authority="${origin#https://}"
    ;;
  http://127.0.0.1:*)
    mode=local
    authority="${origin#http://}"
    port="${origin#http://127.0.0.1:}"
    if ! [[ "$port" =~ ^[1-9][0-9]{0,4}$ ]] || [ "$port" -gt 65535 ]; then
      echo "a loopback origin is http://127.0.0.1:<port>, with a port and nothing after it" >&2
      exit 2
    fi
    ;;
  *)
    echo "a deployment is reached over https://, and a local stack at http://127.0.0.1:<port>" >&2
    exit 2
    ;;
esac
case "$authority" in
  '')
    echo "an origin names a host" >&2
    exit 2
    ;;
  *[/?#@]*)
    echo "an origin carries no path, query, fragment or user information" >&2
    exit 2
    ;;
esac
if [ -n "${authority//[]A-Za-z0-9.:[-]/}" ]; then
  echo "an origin is a host and an optional port in printable ASCII, and nothing else" >&2
  exit 2
fi

driver=""
if [ "$mode" = local ]; then
  tree="${KR_WEB_TREE:-}"
  if [ -z "$tree" ] || [ ! -f "$tree/infra/scripts/testing/local-restore.mjs" ]; then
    echo "a loopback run needs KR_WEB_TREE: a web checkout holding infra/scripts/testing/local-restore.mjs" >&2
    exit 2
  fi
  if [ ! -f "$tree/apps/site/dist/index.html" ] || [ ! -x "$tree/node_modules/.bin/wrangler" ]; then
    echo "the web tree is not installed and built: run pnpm install --frozen-lockfile and pnpm build there" >&2
    exit 2
  fi
  if ! command -v node >/dev/null 2>&1; then
    echo "a loopback run needs node, which runs the web tree's local restore driver" >&2
    exit 2
  fi
  driver="$tree/infra/scripts/testing/local-restore.mjs"
fi

# Section 27 puts every test artefact in one directory. This run takes a new directory of its own
# under it and writes one log per leg there, so a leg that failed leaves its whole output behind.
# shellcheck source=scripts/lib/artifacts-dir.sh
. "$root/scripts/lib/artifacts-dir.sh"
kr_artifacts_dir
artefacts="$kr_artifacts"
case "$artefacts" in
  /*) ;;
  *) artefacts="$PWD/$artefacts" ;;
esac
mkdir -p "$artefacts"
evidence="$(mktemp -d "$artefacts/backup-XXXXXX")"

echo "kalareach backup and recovery checkpoint"
echo "  commit: $(git rev-parse HEAD 2>/dev/null || echo 'not a checkout')"
echo "  host: $(uname -sr) $(uname -m)"
echo "  taken at: $(date -u '+%Y-%m-%dT%H:%M:%SZ')"
echo "  origin: $origin"
echo "  evidence: $evidence"
echo

# Built once, before anything is started or sent, so a build failure is not reported as a service
# that answered wrongly.
if ! { cargo test --locked --quiet -p "$suite" --no-run &&
  cargo test --locked --quiet -p kr-controller --test managed_storage --no-run; } >"$evidence/build.log" 2>&1; then
  echo "the legs did not build, so nothing was started or contacted; see $evidence/build.log" >&2
  exit 1
fi

passed=0
failed=0
missed=0
unfinished=()
left=()

# The local deployments and the device's stores, all in one directory this run made, and the device
# and inode that directory had right after it was made: it is removed only while it still has them.
run=""
run_identity=""
state=""
# Whether every local deployment this run started has been seen to stop.
stopped=1
cleanup() {
  local status=$? each
  if [ -n "$state" ] && [ -d "$state" ] &&
    ! node "$driver" stop --state "$state" >>"$evidence/driver.log" 2>&1; then
    stopped=0
  fi
  # A deployment's launcher is a job of this shell: it is ended, and seen gone, before anything is
  # removed, and a launcher that is still there counts as a deployment that did not stop.
  if ! launcher_end_all; then
    stopped=0
    echo "at the end of the run: $launcher_why" >>"$evidence/driver.log"
  fi
  for each in "$evidence"/launcher-*.log; do
    [ ! -f "$each" ] || cat "$each" >>"$evidence/driver.log"
  done
  if [ -n "$run" ] && [ -d "$run" ]; then
    if [ "$stopped" -eq 1 ] && [ "$failed" -eq 0 ] && [ "$missed" -eq 0 ] && [ "$status" -eq 0 ]; then
      if ! launcher_remove_own_folder "$run" "$run_identity"; then
        echo "the local run directory is not the folder this run made, so it was kept: $run"
        exit 1
      fi
    fi
    if [ -d "$run" ] && [ "$stopped" -eq 1 ]; then
      echo "the local run directory was kept for its evidence: $run"
    elif [ -d "$run" ]; then
      echo "a local deployment did not stop: its record and the run directory were kept: $run"
      exit 1
    fi
  fi
}
trap cleanup EXIT

# One step of the web tree's driver. Prints its one line of JSON; fails when the step did.
step() {
  node "$driver" "$@" --state "$state" 2>>"$evidence/driver.log" | tee -a "$evidence/driver.log" | tail -n 1
  return "${PIPESTATUS[0]}"
}

# Starts a deployment, `start` or `prepare`, as a job of this shell, which stays in the foreground
# for as long as the deployment serves; so this is never called inside `$(...)`. Sets `answer` to the
# line that names its origin, and fails when there is none.
start_deployment() { # <start|prepare> <name> <step arguments...>
  local verb="$1" name="$2"
  shift 2
  answer=""
  if launcher_start "$name" "$evidence/launcher-$name.log" "$evidence/driver.log" node "$driver" "$verb" --name "$name" "$@" --state "$state"; then
    answer="$launcher_answer"
    return 0
  fi
  echo "$launcher_why" >>"$evidence/driver.log"
  answer="$launcher_first"
  return 1
}

# Stops a deployment and waits until its launcher has ended. Fails when either did not.
stop_deployment() { # <name>
  local ok=0
  step stop --name "$1" >/dev/null || ok=1
  if ! launcher_end "$1"; then
    echo "$launcher_why" >>"$evidence/driver.log"
    ok=1
  fi
  return "$ok"
}

# One member of the JSON line a driver step printed.
member() {
  node -e 'let value; try { value = JSON.parse(process.argv[1])[process.argv[2]]; } catch { value = undefined; } process.stdout.write(value === undefined || value === null ? "" : String(value));' "$1" "$2"
}

# Runs one test of the suite and reports how it ended: 0 passed, 1 failed, 2 did not run.
run_test() {
  local group="$1"
  local test="$2"
  local log="$3"
  shift 3
  local rc=0
  env "$@" KR_REQUIRE_DEPLOYED_ORIGIN=1 \
    cargo test --locked -p "$suite" --test "$group" -- \
    --exact "$test" --nocapture --test-threads=1 >"$log" 2>&1 || rc=$?
  if [ "$rc" -ne 0 ]; then
    return 1
  fi
  if grep -q '^test result: ok\. 1 passed' "$log"; then
    return 0
  fi
  return 2
}

# Runs the daemon's own leg against a Worker on this machine: one ignored test of the controller's
# managed-storage suite, which a plain test run lists as ignored and never as passed. It reports as
# run_test does: 0 passed, 1 failed, 2 did not run.
run_daemon_test() {
  local test="$1"
  local log="$2"
  shift 2
  local rc=0
  env "$@" cargo test --locked -p kr-controller --test managed_storage -- \
    --ignored --exact "$test" --nocapture --test-threads=1 >"$log" 2>&1 || rc=$?
  if [ "$rc" -ne 0 ]; then
    return 1
  fi
  if grep -q '^test result: ok\. 1 passed' "$log"; then
    return 0
  fi
  return 2
}

# What a leg said it proved, from the line that names the origin it ran against.
proved() {
  local log="$1"
  local against="$2"
  local line
  while IFS= read -r line; do
    case "$line" in
      *" ($against)") line="${line#*: }"; printf '%s' "${line% (*)}"; return ;;
    esac
  done <"$log"
}

# Why a leg stopped, from its failure: the first line of the panic message.
reason() {
  local why
  why="$(sed -n '/panicked at/{n;p;q;}' "$1")"
  printf '%s' "${why:-it failed; its log says why}"
}

report() {
  local result="$1"
  local leg="$2"
  local what="$3"
  # A leg that sent nothing prints no line of what it proved, and a test that returned early still
  # ends as passed: an ok with nothing proved is a leg that did not run.
  if [ "$result" = ok ] && [ -z "${what//[; ]/}" ]; then
    result='NOT RUN'
    what="the leg printed no line of what it proved, so it may have sent nothing"
  fi
  case "$result" in
    ok) passed=$((passed + 1)) ;;
    FAILED) failed=$((failed + 1)); unfinished+=("$leg") ;;
    'NOT RUN') missed=$((missed + 1)); unfinished+=("$leg") ;;
  esac
  printf '  %-7s %-10s %s\n' "$result" "$leg" "$what"
}

# The bundle, at one service: the origin this run was given, with the account tokens the run holds.
bundle_leg() {
  local against="$1"
  local log="$evidence/bundle.log"
  local rc=0
  run_test bundle a_bundle_is_found_and_authenticated_with_only_the_kit_and_its_origin "$log" \
    KR_DEPLOYED_ORIGIN="$against" KR_BACKUP_TOKENS="$tokens" || rc=$?
  case "$rc" in
    0) report ok bundle "$(proved "$log" "$against")" ;;
    1) report FAILED bundle "$(reason "$log")" ;;
    *) report 'NOT RUN' bundle "the leg ran nothing" ;;
  esac
  if [ "$mode" = deployment ]; then
    # Nothing only when the leg itself says it sent nothing; anything less certain is reported as
    # whatever the leg could have left.
    if [ "$rc" -ne 0 ] && grep -q '(nothing was sent)' "$log"; then
      left+=("bundle: nothing, because the leg sent nothing")
    else
      left+=("bundle: as far as the leg got, one bundle collection at a locator made for the run, owned by the account whose tokens the run was given, and the receipts and spent nonces the service keeps; no client operation removes a bundle")
    fi
  fi
}

if [ "$mode" = deployment ]; then
  tokens="${KR_BACKUP_TOKENS:-}"
  if [ -n "$tokens" ] && [ -f "$tokens" ]; then
    bundle_leg "$origin"
  else
    report 'NOT RUN' bundle "no account tokens: KR_BACKUP_TOKENS names no file of this deployment's tokens"
    left+=("bundle: nothing, because the leg did not run")
  fi
  printf '  %-7s %-10s %s\n' '-' services "local only: needs two services on this machine"
  printf '  %-7s %-10s %s\n' '-' restore "local only: needs a deployment restored from its export on this machine"
  printf '  %-7s %-10s %s\n' '-' retention "local only: needs the driver to move a tombstone's window"
  printf '  %-7s %-10s %s\n' '-' history "local only: the daemon's own backup of a closed session, and the account's retention moved by the leg"
  printf '  %-7s %-10s %s\n' '-' revocation "local only: its devices and collections would stay on a deployment, since no client operation removes a shared collection's key records"
  printf '  %-7s %-10s %s\n' '-' multi-device "local only: as revocation"
else
  run="$(mktemp -d "${TMPDIR:-/tmp}/kr-e2e-backup-XXXXXX")"
  run_identity="$(launcher_identity "$run")"
  state="$run/web"
  # Each local deployment's account tokens, written by its development-only sign-in.
  tokens="$run/tokens.json"

  # The bundle, at a local deployment on the given port.
  first=""
  if start_deployment start first --port "$port"; then
    first="$(member "$answer" origin)"
  fi
  if [ "$first" != "$origin" ]; then
    first=""
    report FAILED bundle "no local deployment served on $origin; see $evidence/driver.log"
  elif ! step sign-in --name first --tokens "$tokens" >/dev/null; then
    report FAILED bundle "the local deployment on $origin signed no account in; see $evidence/driver.log"
  else
    bundle_leg "$first"
  fi

  # The bundle at two services, then, once the first is stopped, with only the second left.
  second=""
  if [ -n "$first" ] && start_deployment start second; then
    second="$(member "$answer" origin)"
  fi
  if [ -z "$first" ]; then
    report 'NOT RUN' services "the first local deployment did not serve"
  elif [ -z "$second" ]; then
    report FAILED services "a second local deployment did not serve; see $evidence/driver.log"
  elif ! step sign-in --name second --tokens "$tokens" >/dev/null; then
    report FAILED services "the second local deployment signed no account in; see $evidence/driver.log"
  else
    rc=0
    run_test bundle a_kit_naming_two_services_reads_the_bundle_at_either "$evidence/services-1.log" \
      KR_DEPLOYED_ORIGIN="$first" KR_BACKUP_SECOND_ORIGIN="$second" KR_BACKUP_RUN_DIR="$run/services" \
      KR_BACKUP_TOKENS="$tokens" || rc=$?
    if [ "$rc" -eq 1 ]; then
      report FAILED services "$(reason "$evidence/services-1.log")"
    elif [ "$rc" -ne 0 ]; then
      report 'NOT RUN' services "the leg ran nothing"
    elif ! stop_deployment first; then
      report FAILED services "the first local deployment did not stop, so its loss could not be shown"
    else
      rc=0
      run_test bundle with_one_service_gone_the_same_kit_still_reads_at_the_other "$evidence/services-2.log" \
        KR_DEPLOYED_ORIGIN="$first" KR_BACKUP_SECOND_ORIGIN="$second" KR_BACKUP_RUN_DIR="$run/services" \
        KR_BACKUP_TOKENS="$tokens" || rc=$?
      case "$rc" in
        0) report ok services "$(proved "$evidence/services-1.log" "$first"); $(proved "$evidence/services-2.log" "$second")" ;;
        1) report FAILED services "with the first service gone: $(reason "$evidence/services-2.log")" ;;
        *) report 'NOT RUN' services "the second half of the leg ran nothing" ;;
      esac
    fi
  fi
  stop_deployment first || stopped=0
  stop_deployment second || stopped=0

  # The retention rules: backup storage off until asked for, thirty daily snapshots kept, a deleted
  # object a tombstone for seven days, and the sweep that removes it. The driver moves the window.
  retention_failed=""
  retention=""
  if start_deployment start retention; then
    retention="$(member "$answer" origin)"
  else
    retention_failed="the retention deployment did not serve"
  fi
  if [ -z "$retention_failed" ] && ! step sign-in --name retention --tokens "$tokens" >/dev/null; then
    retention_failed="the retention deployment signed no account in; see $evidence/driver.log"
  fi
  retention_run=(KR_DEPLOYED_ORIGIN="$retention" KR_BACKUP_RUN_DIR="$run/retention" KR_BACKUP_TOKENS="$tokens")
  if [ -z "$retention_failed" ] && ! run_test retention thirty_daily_snapshots_are_kept_and_a_deleted_generation_is_a_tombstone \
    "$evidence/retention-1.log" "${retention_run[@]}"; then
    retention_failed="phase 1: $(reason "$evidence/retention-1.log")"
  fi
  if [ -z "$retention_failed" ]; then
    # A sweep inside the window, read from the index's own rows: the tombstones are still there.
    if answer="$(step sweep --name retention)" && [ -n "$(member "$answer" objects)" ]; then
      echo "$answer" >>"$evidence/retention-steps.log"
    else
      retention_failed="the sweep inside the window: $(member "$answer" error)"
    fi
  fi
  if [ -z "$retention_failed" ] && ! run_test retention a_sweep_inside_the_window_removes_nothing \
    "$evidence/retention-2.log" "${retention_run[@]}"; then
    retention_failed="phase 2: $(reason "$evidence/retention-2.log")"
  fi
  if [ -z "$retention_failed" ]; then
    if answer="$(step age --name retention --days 8)" && [ "$(member "$answer" aged)" != 0 ] &&
      [ -n "$(member "$answer" aged)" ]; then
      echo "$answer" >>"$evidence/retention-steps.log"
    else
      retention_failed="the window was not aged: it moved $(member "$answer" aged) tombstones"
    fi
  fi
  if [ -z "$retention_failed" ]; then
    if answer="$(step sweep --name retention)"; then
      echo "$answer" >>"$evidence/retention-steps.log"
    else
      retention_failed="the sweep after the window: $(member "$answer" error)"
    fi
  fi
  if [ -z "$retention_failed" ] && ! run_test retention after_the_window_the_sweep_removes_the_tombstone_and_its_charge_ends \
    "$evidence/retention-3.log" "${retention_run[@]}"; then
    retention_failed="phase 3: $(reason "$evidence/retention-3.log")"
  fi
  if [ -z "$retention_failed" ]; then
    report ok retention "$(proved "$evidence/retention-3.log" "$retention")"
  else
    report FAILED retention "$retention_failed"
  fi
  stop_deployment retention || stopped=0

  # The host's own history, through the daemon's production path: a closed session backed up by the
  # daemon, restored with only the kit through its relay, the generation recorded in the bundle, and
  # the generation pushed out of two daily snapshots deleted by the daemon.
  history=""
  history_failed=""
  if start_deployment start history; then
    history="$(member "$answer" origin)"
  else
    history_failed="the history deployment did not serve; see $evidence/driver.log"
  fi
  if [ -z "$history_failed" ] && ! step sign-in --name history --tokens "$tokens" >/dev/null; then
    history_failed="the history deployment signed no account in; see $evidence/driver.log"
  fi
  if [ -n "$history_failed" ]; then
    report 'NOT RUN' history "$history_failed"
  else
    rc=0
    run_daemon_test a_closed_sessions_history_is_backed_up_by_the_daemon_to_a_local_worker_and_restored_with_only_the_kit \
      "$evidence/history.log" KR_DEPLOYED_ORIGIN="$history" KR_BACKUP_TOKENS="$tokens" || rc=$?
    case "$rc" in
      0) report ok history "$(proved "$evidence/history.log" "$history")" ;;
      1) report FAILED history "$(reason "$evidence/history.log")" ;;
      *) report 'NOT RUN' history "the leg ran nothing" ;;
    esac
  fi
  stop_deployment history || stopped=0

  # Settings sync across devices, on a deployment of its own: three installations that share one
  # collection, one of them taken out while another is away; and two that change one setting.
  sync_failed=""
  sync=""
  if start_deployment start sync; then
    sync="$(member "$answer" origin)"
  else
    sync_failed="the settings-sync deployment did not serve; see $evidence/driver.log"
  fi
  sync_leg() {
    local leg="$1"
    local test="$2"
    local rc=0
    if [ -n "$sync_failed" ]; then
      report 'NOT RUN' "$leg" "$sync_failed"
      return
    fi
    run_test sync "$test" "$evidence/$leg.log" KR_DEPLOYED_ORIGIN="$sync" || rc=$?
    case "$rc" in
      0) report ok "$leg" "$(proved "$evidence/$leg.log" "$sync")" ;;
      1) report FAILED "$leg" "$(reason "$evidence/$leg.log")" ;;
      *) report 'NOT RUN' "$leg" "the leg ran nothing" ;;
    esac
  }
  sync_leg revocation a_device_taken_out_while_another_is_away_is_answered_as_missing_and_the_other_seals_again_under_the_new_epoch
  sync_leg multi-device two_devices_that_change_a_setting_from_one_revision_keep_both_and_neither_is_chosen_by_a_clock
  stop_deployment sync || stopped=0

  # The client across a restored deployment: a source, its export, a target restored from it.
  device="$run/device"
  restore_failed=""
  source=""
  if start_deployment start source; then
    source="$(member "$answer" origin)"
  else
    restore_failed="the source deployment did not serve"
  fi
  if [ -z "$restore_failed" ] && ! run_test restore a_device_makes_its_settings_drafts_and_membership_before_the_export \
    "$evidence/restore-1.log" KR_BACKUP_RUN_DIR="$device" KR_BACKUP_SOURCE_ORIGIN="$source"; then
    restore_failed="phase 1: $(reason "$evidence/restore-1.log")"
  fi
  export_id=""
  if [ -z "$restore_failed" ]; then
    expectations=()
    while IFS= read -r expected; do
      [ -n "$expected" ] && expectations+=(--expect "$expected")
    done <"$device/expected-objects.txt"
    if answer="$(step export --name source "${expectations[@]}")"; then
      export_id="$(member "$answer" export_id)"
    else
      restore_failed="the export: $(member "$answer" error)"
    fi
  fi
  if [ -z "$restore_failed" ] && ! run_test restore after_the_export_the_device_writes_on_and_a_copy_meets_the_source_unchanged \
    "$evidence/restore-2.log" KR_BACKUP_RUN_DIR="$device" KR_BACKUP_SOURCE_ORIGIN="$source"; then
    restore_failed="phase 2: $(reason "$evidence/restore-2.log")"
  fi
  target=""
  recovery=""
  if [ -z "$restore_failed" ]; then
    # The source goes out of service before its export is restored, as a replaced deployment does.
    if ! stop_deployment source; then
      stopped=0
      restore_failed="the source deployment did not stop, so no restore was attempted"
    elif start_deployment prepare target --from source --export "$export_id"; then
      target="$(member "$answer" origin)"
    else
      restore_failed="preparing the target: $(member "$answer" error)"
    fi
  fi
  if [ -z "$restore_failed" ]; then
    if answer="$(step restore --name target)"; then
      recovery="$(member "$answer" recovery_id)"
    else
      restore_failed="the restore: $(member "$answer" error)"
    fi
  fi
  if [ -z "$restore_failed" ] && ! run_test restore the_device_meets_the_deployment_restored_from_the_export \
    "$evidence/restore-3.log" KR_BACKUP_RUN_DIR="$device" KR_BACKUP_TARGET_ORIGIN="$target" \
    KR_BACKUP_RECOVERY_ID="$recovery"; then
    restore_failed="phase 3: $(reason "$evidence/restore-3.log")"
  fi
  if [ -z "$restore_failed" ]; then
    report ok restore "$(proved "$evidence/restore-3.log" "$target")"
  else
    report FAILED restore "$restore_failed"
  fi
  stop_deployment source || stopped=0
  stop_deployment target || stopped=0
fi

echo
total=$((passed + failed + missed))
echo "$total legs against $origin: $passed passed, $failed failed, $missed did not run"

if [ "$mode" = deployment ]; then
  echo
  echo "what these legs left on the deployment:"
  if [ "${#left[@]}" -ne 0 ]; then
    for what in "${left[@]}"; do
      echo "  $what"
    done
  fi
elif [ "$stopped" -eq 1 ]; then
  echo "every deployment this run started was stopped; nothing was sent anywhere but this machine"
else
  failed=$((failed + 1))
  echo "a local deployment this run started did not stop; see $evidence/driver.log"
fi

if [ "$failed" -eq 0 ] && [ "$missed" -eq 0 ]; then
  exit 0
fi
if [ "${#unfinished[@]}" -ne 0 ]; then
  echo
  echo "what to look at, in $evidence:"
  for what in "${unfinished[@]}"; do
    case "$what" in
      restore) echo "  restore-1.log, restore-2.log, restore-3.log and driver.log, as far as the leg got" ;;
      services) echo "  services-1.log and services-2.log, as far as the leg got" ;;
      retention) echo "  retention-1.log, retention-2.log, retention-3.log, retention-steps.log and driver.log, as far as the leg got" ;;
      history) echo "  history.log and driver.log, as far as the leg got" ;;
      revocation | multi-device) echo "  $what.log and driver.log, as far as the leg got" ;;
      *) echo "  $what.log" ;;
    esac
  done
fi
exit 1
