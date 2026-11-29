#!/usr/bin/env bash
# Shows that the voice call scripts' judges fail a run that did not make or pass every required
# check, pass one that did, and call a run partial when a check that may go unmeasured did.
#
#   bash scripts/lib/voice-call-judge-check.sh
#
# It judges result files made here: a good one, one with a failing check, one whose failing check
# says " ok=1 " in its detail, one missing a required check, one that never says done, one that
# names another run, an empty one, one whose check that may go unmeasured did (partial), one whose
# check that must be measured did not, and one with a verdict that is not 0, 1 or 2. It judges the
# machine side's reports too: a good run, a run whose voice service never went away, a peer that
# heard nothing, a peer that heard nothing from a phone that could not send, and a lock screen that
# still offers a control after the end. It exits non-zero if any verdict is not the expected one.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
said="$(mktemp "${TMPDIR:-/tmp}/kr-judge-said.XXXXXX")"
say() { printf '%s\n' "$*" >>"$said"; }
# shellcheck source=scripts/lib/voice-call-judge.sh
. "$here/voice-call-judge.sh"

dir="$(mktemp -d "${TMPDIR:-/tmp}/kr-judge-check.XXXXXX")"
trap 'rm -rf "${dir:?}" "${said:?}"' EXIT
run=RUN1
required=("open" "a name with (parentheses) and 'quotes'" "the end is told" "audio reaches the call?")

good() {
    echo "run=$run"
    for name in "open" "a name with (parentheses) and 'quotes'" "the end is told" "audio reaches the call"; do
        echo "check=$name ok=1 detail=fine"
    done
    echo "done=1"
}

good >"$dir/good.txt"
good | sed "s/^check=open ok=1 detail=fine/check=open ok=0 detail=bad/" >"$dir/failing.txt"
good | sed "s/^check=open ok=1 detail=fine/check=open ok=0 detail=bad ok=1 detail=/" >"$dir/lying.txt"
good | grep -v "the end is told" >"$dir/short.txt"
good | grep -v '^done=1$' >"$dir/undone.txt"
good | sed "s/^run=$run\$/run=OTHER/" >"$dir/other.txt"
good | sed "s/^check=audio reaches the call ok=1 detail=fine/check=audio reaches the call ok=2 detail=no microphone/" >"$dir/partial.txt"
good | sed "s/^check=the end is told ok=1 detail=fine/check=the end is told ok=2 detail=not measured/" >"$dir/unmeasured-required.txt"
good | sed "s/^check=open ok=1 detail=fine/check=open ok=3 detail=odd/" >"$dir/odd.txt"
good | sed "s/^check=open ok=1 detail=fine/check=open ok=2 detail=fine ok=1/" >"$dir/lying-unmeasured.txt"
: >"$dir/empty.txt"

failed=0
expect() { # <file> <expected status>
    local status=0
    judge_voice_call_result "$dir/$1.txt" "$run" "${required[@]}" || status=$?
    if [ "$status" != "$2" ]; then
        echo "FAILED: $1 judged $status, expected $2"
        failed=1
    fi
}
expect good 0
expect failing 2
expect lying 2
expect short 2
expect undone 2
expect other 2
expect empty 2
expect partial 4
expect unmeasured-required 2
expect odd 2
expect lying-unmeasured 2

# The machine side's report of an outage run on each platform.
report() { # <name> <python expression editing `r`>
    python3 - "$dir/$1.json" "$2" <<'PY'
import json
import sys

out, edit = sys.argv[1], sys.argv[2]
sample = lambda seconds, **figures: {"seconds": seconds, "figures": figures}
r = {
    "creations": 1,
    "host_closes": 0,
    "control_tokens": ["Bearer t"],
    "control_commands": [],
    "token": "t",
    "went_down": True,
    "peer": {
        "relayed": 1,
        "answered": 1,
        "errors": [],
        "figures": [
            sample(1, packetsReceived=0, packetsSent=10, recorderStarted=True, errors=[],
                   lockScreen={"pauseOffered": True, "stopOffered": True, "playOffered": False, "toggleOffered": False, "title": "Kala Reach voice call", "rate": 1.0}),
            sample(9, packetsReceived=400, packetsSent=450, recorderStarted=True, errors=[],
                   lockScreen={"pauseOffered": False, "stopOffered": False, "playOffered": False, "toggleOffered": False, "title": None, "rate": None}),
        ],
    },
}
exec(edit)
json.dump(r, open(out, "w"))
PY
}
judge_report() { # <name> <platform> <expected status> [flags]
    local status=0 name=$1 platform=$2 want=$3
    shift 3
    python3 "$here/voice-call-host-judge.py" "$dir/$name.json" outage "$platform" "$@" >/dev/null || status=$?
    if [ "$status" != "$want" ]; then
        echo "FAILED: the report $name on $platform judged $status, expected $want"
        failed=1
    fi
}
report good "pass"
report never-down "r['went_down'] = False"
report deaf-peer "r['peer']['figures'] = [f for f in r['peer']['figures']]; [f['figures'].update(packetsReceived=3) for f in r['peer']['figures']]"
report lock-screen-stays "r['peer']['figures'][-1]['figures']['lockScreen']['pauseOffered'] = True"
report never-offered "[f['figures']['lockScreen'].update(pauseOffered=False, stopOffered=False, title=None, rate=None) for f in r['peer']['figures']]"
report never-offered-unheard "[f['figures']['lockScreen'].update(pauseOffered=False, stopOffered=False, title=None, rate=None) for f in r['peer']['figures']]; [f['figures'].update(packetsReceived=3) for f in r['peer']['figures']]"
report play-offered "r['peer']['figures'][0]['figures']['lockScreen']['playOffered'] = True"
report toggle-offered "r['peer']['figures'][0]['figures']['lockScreen']['toggleOffered'] = True"
report stop-not-offered "r['peer']['figures'][0]['figures']['lockScreen']['stopOffered'] = False"
report wrong-title "r['peer']['figures'][0]['figures']['lockScreen']['title'] = 'Someone else'"
report rate-against-pause "r['peer']['figures'][0]['figures']['lockScreen']['rate'] = 0"
report unanswered "r['peer']['answered'] = 0; r['peer']['errors'] = ['no connection to the peer']"
judge_report good android 0
judge_report good ios 0
judge_report never-down android 2
judge_report deaf-peer android 2
judge_report deaf-peer android 4 --send-unmeasured
judge_report lock-screen-stays ios 2
judge_report never-offered ios 2
judge_report play-offered ios 2
judge_report toggle-offered ios 2
judge_report stop-not-offered ios 2
judge_report wrong-title ios 2
judge_report rate-against-pause ios 2
judge_report never-offered-unheard ios 4 --send-unmeasured
judge_report unanswered android 2

# The machine side's report of a native-failure run. A run that was guarded passes only on a report that
# holds the guard's verdict, and it is `ok`: a report with no guard object, or a null one, is no evidence
# that the guard stood in front of the service. A plain run's report needs none.
native="r['host_closes'] = 1; r['control_commands'] = ['instructions', 'close']"
guard_ok="r['guard'] = {'verdict': 'ok', 'requested': [60], 'blocked': []}"
report native-plain "$native"
report native-guard-ok "$native; $guard_ok"
report native-guard-null "$native; r['guard'] = None"
report native-guard-text "$native; r['guard'] = 'ok'"
report native-guard-bad "$native; r['guard'] = {'verdict': 'the guard stopped a start: a reason', 'requested': [], 'blocked': ['a reason']}"
judge_native() { # <report name> <expected status> <the guard check's line, or none> [flags]
    local status=0 name=$1 want=$2 line=$3 said
    shift 3
    said=$(python3 "$here/voice-call-host-judge.py" "$dir/$name.json" native-failure android "$@" 2>&1) || status=$?
    if [ "$status" != "$want" ]; then
        echo "FAILED: the native-failure report $name ${*:-} judged $status, expected $want"
        failed=1
    fi
    case "$line" in
        none) ! grep -q -F "the guarded call was held" <<<"$said" || { echo "FAILED: the report $name was judged on a guard it does not hold"; failed=1; } ;;
        *) grep -q -F "$line" <<<"$said" || { echo "FAILED: the report $name ${*:-} did not say: $line"; failed=1; } ;;
    esac
}
guard_check="the guarded call was held and settled as the quote said"
judge_native native-plain 0 none
judge_native native-plain 2 "$guard_check ok=0" --guarded
judge_native native-guard-ok 0 "$guard_check ok=1"
judge_native native-guard-ok 0 "$guard_check ok=1" --guarded
judge_native native-guard-null 2 "$guard_check ok=0" --guarded
judge_native native-guard-text 2 "$guard_check ok=0" --guarded
judge_native native-guard-bad 2 "$guard_check ok=0"
judge_native native-guard-bad 2 "$guard_check ok=0" --guarded
# Only a native-failure run is guarded.
judge_report good android 2 --guarded

# The machine side's report of a spoken-requests run: a good report of each leg passes, and a report
# with the wrong attach words, a wrong kind told of a delegation, a tainted call the model was not told
# of (or told of when the call was never tainted), or a delegation the leg did not make is refused.
delegating_report() { # <leg> <name> <python expression editing `attach`, `told` and `tainted`>
    python3 - "$here/voice-call-host-judge.py" "$dir/$2.json" "$1" "$3" <<'PY'
import importlib.util
import json
import sys

judge, out, leg, edit = sys.argv[1:5]
spec = importlib.util.spec_from_file_location("judge", judge)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
want = module.LEGS[leg]
words = {
    "performed": "The person's computer read it. It said: all quiet.",
    "refused": "Nothing was done on the person's computer: what was said could not be used as a request, so ask the person to say it again.",
    "tainted": "This call can no longer act on what the person says. Tell the person to start a new call.",
    "not_done": "Nothing was done on the person's computer: this version does not act on spoken requests.",
}
attach = "You can ask the person's computer to read for you." if want["attach"] == "can" else "You cannot act on the person's computer."
told = {delegation: list(kinds) for delegation, kinds in want["told"].items()}
tainted = want["tainted"]
exec(edit)
sent = [{"id": "i-0", "command": "instructions", "delegation": None, "content": attach}]
for delegation, kinds in told.items():
    for kind in kinds:
        sent.append({"id": "s-%s-%s" % (delegation, kind), "command": "instructions", "delegation": delegation, "content": words[kind]})
if tainted:
    sent.append({"id": "i-1", "command": "instructions", "delegation": None, "content": words["tainted"]})
r = {
    "creations": 1,
    "host_closes": 1,
    "control_tokens": ["Bearer t"],
    "control_commands": [],
    "token": "t",
    "control_sent": sent,
    "peer": {"relayed": 1, "answered": 1, "errors": [], "figures": []},
}
json.dump(r, open(out, "w"))
PY
}
judge_delegating() { # <name> <leg> <expected status>
    local status=0 name=$1 leg=$2 want=$3
    python3 "$here/voice-call-host-judge.py" "$dir/$name.json" delegating android "$leg" >/dev/null || status=$?
    if [ "$status" != "$want" ]; then
        echo "FAILED: the delegating report $name judged $status, expected $want"
        failed=1
    fi
}
for leg in production positive first_utterance mute gap dtx malformed late_fragment broker_disagrees; do
    delegating_report "$leg" "good-$leg" "pass"
    judge_delegating "good-$leg" "$leg" 0
    delegating_report "$leg" "words-$leg" "attach = 'You cannot act on the person\\'s computer.' if want['attach'] == 'can' else 'You can ask the person\\'s computer to read for you.'"
    judge_delegating "words-$leg" "$leg" 2
    delegating_report "$leg" "kind-$leg" "k = sorted(told)[-1]; told[k] = ['refused' if told[k][-1] != 'refused' else 'performed']"
    judge_delegating "kind-$leg" "$leg" 2
    delegating_report "$leg" "stray-$leg" "told['d-8'] = ['performed']"
    judge_delegating "stray-$leg" "$leg" 2
    if [ "$leg" = production ] || [ "$leg" = positive ] || [ "$leg" = first_utterance ] || [ "$leg" = broker_disagrees ]; then
        # No break in these calls: the model must never have been told that the call can no longer act.
        delegating_report "$leg" "tainted-told-$leg" "tainted = True"
    else
        delegating_report "$leg" "tainted-silent-$leg" "tainted = False"
    fi
done
for leg in production positive first_utterance broker_disagrees; do
    judge_delegating "tainted-told-$leg" "$leg" 2
done
for leg in mute gap dtx malformed late_fragment; do
    judge_delegating "tainted-silent-$leg" "$leg" 2
done

# An attempt of a leg is played again only when the recorder's own break is the only thing that failed
# in it: a complete result whose every failed check names the break, a host judge that gave a verdict,
# and no host check failed but the ones an early stop or the break itself makes fail (a delegation never
# answered or answered as a tainted call, and the taint told once). Anything else fails the leg at once,
# a wrong or doubled reply to a delegation included.
replay_result="$dir/replay-result.txt"
replay_log="$dir/replay-run.log"
replay_rc="$dir/replay-host.rc"
broke="check=the recorder delivered without a break before the leg began ok=0 detail=openings 1 breaks 2; the recorder broke by itself"
host() { printf '== [voice-call-device] host check=%s\n' "$1"; }
replay_case() { # <name> <expected status> <host judge status, or none> <host lines, one per line, or none> <result lines...>
    local name=$1 want=$2 rc=$3 hostlines=$4 status=0
    shift 4
    printf '%s\n' "$@" >"$replay_result"
    { host "the service created one call ok=1 detail=1"; [ "$hostlines" = none ] || printf '%s\n' "$hostlines"; } >"$replay_log"
    if [ "$rc" = none ]; then rm -f "$replay_rc"; else printf '%s\n' "$rc" >"$replay_rc"; fi
    leg_is_replayable "$replay_result" "$replay_log" "$replay_rc" || status=$?
    if [ "$status" != "$want" ]; then
        echo "FAILED: the replay case $name decided $status, expected $want"
        failed=1
    fi
}
never="$(host "the model was told what became of d-1 ok=0 detail=told nothing, expected performed")"
tainted="$(host "the model was told what became of d-0 ok=0 detail=told tainted, expected refused")"
once="$(host "the model was never told the call can no longer act ok=0 detail=1 times")"
attach="$(host "the model was told on attaching what the phone can do ok=0 detail=can-ask words 0, cannot-act words 1")"
doubled="$(host "the model was told what became of d-1 ok=0 detail=told performed,performed, expected performed")"
wrong="$(host "the model was told what became of d-1 ok=0 detail=told refused, expected performed")"
stray="$(host "the model was told of no delegation the leg did not make ok=0 detail=d-8")"
revoked="check=the host revoked the grant ok=0 detail=host revoked"
replay_case "the recorder's break alone, the host judged it failed" 0 2 "$never" "check=open ok=1 detail=fine" "$broke" "done=1"
replay_case "the break and its two consequences at the host" 0 2 "$tainted"$'\n'"$once" "$broke" "done=1"
replay_case "the break alone, the host judged it passed" 0 0 none "check=open ok=1 detail=fine" "$broke" "done=1"
replay_case "a break and a failed revocation" 1 2 "$never" "$broke" "$revoked" "done=1"
replay_case "a break and a result that never says done" 1 2 "$never" "check=open ok=1 detail=fine" "$broke"
replay_case "a break and a wrong word told on attaching" 1 2 "$attach" "$broke" "done=1"
replay_case "a break and a host that wrote no report" 1 none none "$broke" "done=1"
replay_case "a break and a host judge that stopped" 1 1 none "$broke" "done=1"
replay_case "a break and a doubled reply to a delegation" 1 2 "$doubled" "$broke" "done=1"
replay_case "a break and a wrong reply to a delegation" 1 2 "$wrong" "$broke" "done=1"
replay_case "a break and a stray delegation" 1 2 "$stray" "$broke" "done=1"
replay_case "a failure that is not a break" 1 2 none "check=open ok=0 detail=nothing" "done=1"
replay_case "no failure" 1 0 none "check=open ok=1 detail=fine" "done=1"

# An attempt whose application the system ended for the install of a package (the emulator's Play
# Store updating the WebView, which ends every application that shows one) is played again too: the
# result never says done, and the run log names the install as the reason the process ended. It is
# played again only when no check of the application failed before the end and the host judge gave a
# verdict; the process ending for any other reason, or for none that the system recorded, is the leg's.
ended="== [voice-call-device] the application's process ended before the result said done"
killed="am_kill : [0,4200,to.kala.reach,0,stop com.google.android.webview due to installPackageLI,140976]"
ended_case() { # <name> <expected status> <host judge status, or none> <run log lines, one per line> <result lines...>
    local name=$1 want=$2 rc=$3 lines=$4 status=0
    shift 4
    printf '%s\n' "$@" >"$replay_result"
    { host "the service created one call ok=1 detail=1"; printf '%s\n' "$lines"; } >"$replay_log"
    if [ "$rc" = none ]; then rm -f "$replay_rc"; else printf '%s\n' "$rc" >"$replay_rc"; fi
    leg_is_replayable "$replay_result" "$replay_log" "$replay_rc" || status=$?
    if [ "$status" != "$want" ]; then
        echo "FAILED: the replay case $name decided $status, expected $want"
        failed=1
    fi
}
ended_case "a process ended for a package install, nothing failed" 0 0 "$ended: $killed" "check=open ok=1 detail=fine"
ended_case "a process ended for a package install, the host judged it failed" 0 2 "$ended: $killed" "check=open ok=1 detail=fine"
ended_case "a process ended for a package install, no check made yet" 0 4 "$ended: $killed" "run=$run"
ended_case "a process ended for a package install after a failed check" 1 0 "$ended: $killed" "check=open ok=0 detail=nothing"
ended_case "a process ended for a package install, the host wrote no verdict" 1 none "$ended: $killed" "check=open ok=1 detail=fine"
ended_case "a process ended for a package install, the host judge stopped" 1 1 "$ended: $killed" "check=open ok=1 detail=fine"
ended_case "a process ended and the system recorded no reason" 1 0 "$ended" "check=open ok=1 detail=fine"
ended_case "a process ended for low memory" 1 0 "$ended: am_kill : [0,4200,to.kala.reach,0,empty #17,140976]" "check=open ok=1 detail=fine"
ended_case "a package install ended another process and this one stopped without a record" 1 0 "$ended
$killed" "check=open ok=1 detail=fine"
ended_case "a result that never says done and a process that was never reported ended" 1 0 "the result never says done" "check=open ok=1 detail=fine"

# The wait for the result: it ends when the result says done, and when the application's process has been
# gone at two looks in a row and the result still does not say done (it names the process and the
# system's record of why it ended), and otherwise at its limit. The commands it is given are answered
# here from `wait_done_at`, the look from which the result says done (0: never), and `wait_gone`, the
# looks at which the process is gone.
wait_polls="$dir/wait-polls"
wait_cues="$dir/wait-cues"
# shellcheck disable=SC2329 # called by name from `wait_for_result`
wait_reader() {
    local n
    n=$(($(cat "$wait_polls") + 1))
    echo "$n" >"$wait_polls"
    echo "run=$run"
    { [ "$wait_done_at" = 0 ] || [ "$n" -lt "$wait_done_at" ]; } || echo "done=1"
}
# shellcheck disable=SC2329 # called by name from `wait_for_result`
wait_alive() {
    case " $wait_gone " in *" $(cat "$wait_polls") "*) return 1 ;; esac
    return 0
}
# shellcheck disable=SC2329 # called by name from `wait_for_result`
wait_cue() { printf '%s\n' "$1" >>"$wait_cues"; }
# shellcheck disable=SC2329 # called by name from `wait_for_result`
wait_why() { echo "$killed"; }
wait_case() { # <name> <expected status> <limit> <most seconds it may take> <fewest seconds it may take> <said, or none>
    local name=$1 want=$2 limit=$3 most=$4 fewest=$5 words=$6 status=0 began=$SECONDS took
    echo 0 >"$wait_polls"
    : >"$wait_cues"
    : >"$said"
    wait_for_result "$limit" 1 wait_reader wait_alive wait_cue wait_why || status=$?
    took=$((SECONDS - began))
    if [ "$status" != "$want" ]; then
        echo "FAILED: the wait case $name ended $status, expected $want"
        failed=1
    fi
    if [ "$took" -gt "$most" ] || [ "$took" -lt "$fewest" ]; then
        echo "FAILED: the wait case $name took $took s, expected from $fewest to $most"
        failed=1
    fi
    case "$words" in
        none) ! grep -q "the application's process ended" "$said" || { echo "FAILED: the wait case $name said the process ended"; failed=1; } ;;
        *) grep -q -F "$words" "$said" || { echo "FAILED: the wait case $name did not say: $words"; failed=1; } ;;
    esac
}
all_looks="1 2 3 4 5 6 7 8 9 10"
wait_done_at=0 wait_gone="$all_looks"
wait_case "a process that is gone and a result that never says done" 5 8 3 0 "the application's process ended before the result said done: $killed"
wait_done_at=0 wait_gone=""
wait_case "a process that runs and a result that never says done" 1 3 5 3 none
if ! grep -q "^run=$run\$" "$wait_cues"; then
    echo "FAILED: the wait gave its cue no lines of the result"
    failed=1
fi
wait_done_at=3 wait_gone="1"
wait_case "a process gone at one look only" 0 8 4 1 none
wait_done_at=3 wait_gone="1 3"
wait_case "a process gone at two looks that are not in a row" 0 8 4 1 none
wait_done_at=1 wait_gone="$all_looks"
wait_case "a result that says done though the process is gone" 0 8 1 0 none

[ "$failed" = 0 ] && echo "the judges decide every case as they should"
exit "$failed"
