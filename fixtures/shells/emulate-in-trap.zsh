# A trap that runs a multi-argument `emulate` while an interrupted multi-argument `emulate` is still
# setting the options of its own array.
#
# Usage: zsh -f emulate-in-trap.zsh [interrupts [rounds]]
#
# Zsh runs the trap of a signal from the signal handler, on the stack of whatever the shell was
# doing, and `emulate` keeps the array it fills in a local of the builtin and in two statics that
# the scan of the option table reads. A trap that comes in the middle of that scan and runs its own
# `emulate` leaves the statics on a frame that has returned.
#
# Each round puts the options in the Bourne shell's state, then asks `emulate -L zsh -o
# extended_glob` for the Zsh state again and keeps every option it left. Another process signals
# this shell about once a millisecond, and the trap runs `emulate -L sh -o extended_glob`.
# A round has to leave the options the first round left, which is taken before the signals begin,
# whatever moment a signal arrives at. The script ends when the trap has run `interrupts` times
# (3000 by default) or after `rounds` rounds (1000000 by default), prints one line with the counts
# and exits 0 when no round left another state. A signal reaches the scan now and then, so a shell
# with the fault leaves another state in most runs of 3000 traps and not in every run.
#
# The sender runs with its input, output and errors on /dev/null, so a shell that ends early leaves
# no process that holds the pipes of whoever reads the shell's output.

zmodload zsh/parameter || exit 2

typeset -gi wanted=${1:-3000} cap=${2:-1000000} interrupts=0 misses=0 rounds=0
typeset -g snapshot expected first_miss=

TRAPUSR1() {
    emulate -L sh -o extended_glob
    interrupts=$((interrupts + 1))
}

round() {
    emulate -L sh
    emulate -L zsh -o extended_glob
    snapshot=${(@kv)options}
}

show_misses() {
    local -a want got
    local -i i
    want=(${=expected})
    got=(${=first_miss})
    for (( i = 1; i < $#want; i += 2 )); do
        [[ $want[i+1] == $got[i+1] ]] ||
            print -r -- "emulate-in-trap: $want[i] is $got[i+1], and the first round left it $want[i+1]"
    done
}

round
expected=$snapshot

/bin/sh -c 'while kill -USR1 "$1" 2> /dev/null; do sleep 0.001; done' sh $$ < /dev/null > /dev/null 2>&1 &
sender=$!
if (( sender < 2 )); then
    print -u2 -r -- 'emulate-in-trap: the sender did not start'
    exit 2
fi

while (( interrupts < wanted && rounds < cap )); do
    round
    (( rounds += 1 ))
    if [[ $snapshot != "$expected" ]]; then
        (( misses += 1 ))
        [[ -n $first_miss ]] || first_miss=$snapshot
    fi
done

kill -KILL $sender
while kill -0 $sender 2> /dev/null; do
    wait $sender 2> /dev/null
done

print -r -- "emulate-in-trap: rounds=$rounds interrupts=$interrupts misses=$misses"
[[ -z $first_miss ]] || show_misses
(( misses == 0 ))
