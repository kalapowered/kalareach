#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""kr's main process dies between a handover and the word that comes back.

open-work.sh starts this in a container, as one person. In each round phones send everything at once:
a line to a shell at its prompt and to one that is busy, a line typed into the terminal, a tap on a
button, and to each agent a message, one more while it works, Send for one that is held, Allow, and the
answer to a question. In the middle of that the main process is killed, at the n-th write of one of its
threads, so that round by round every place between two writes has its turn. Then all of it is given
time, and each thing must have run once. It may also not have run at all, if the phone says so: a
message that wasn't sent, one that is held, a question that is still open. Where kr can't know whether
it ran, it has to say that.

    handover.py <first write> <last write> [<step>]
"""

import concurrent.futures
import contextlib
import json
import os
import signal
import subprocess
import sys
import time

import person
from person import (
    AGENTS,
    HOME,
    PHONES,
    Open,
    answering,
    ask,
    computer,
    expect,
    failed,
    head,
    install,
    lines,
    main_pid,
    must,
    open_agent,
    pair,
    phone,
    say,
    screen,
    serve,
    type_line,
    wait,
    write,
)

FIRST, LAST, STEP = (int(word) for word in [*sys.argv[1:3], *(sys.argv[3:4] or ["1"])])
# How long a phone stays with what it has sent, in seconds: longer than the ten after which it gives up
# what was typed into a terminal and says so, also where the computer is slow.
STAYS = "20"
STILL = "the phone still sends it"
# What a phone says of something that may have been done.
UNSURE = ("may not have", "Check before you try again")


def kill_at(write_):
    """Has the main process die at this write of one of its threads."""
    inject = f"inject=write,writev,sendto,rename:signal=KILL:when={write_}"
    log = open(f"{HOME}/strace.log", "w")
    calls = "trace=write,writev,sendto,rename"
    words = ["strace", "-f", "-s", "160", "-e", calls, "-e", inject, "-p", str(main_pid())]
    tracer = subprocess.Popen(words, stdout=log, stderr=log)
    if not wait(lambda: "attached" in open(f"{HOME}/strace.log").read(), 15, 0.05):
        raise SystemExit(f"FAILED: strace doesn't look at kr: {open(f'{HOME}/strace.log').read()}")
    return tracer


def writes():
    with open(f"{HOME}/strace.log") as log:
        return [line.strip()[:170] for line in log if "KILL" not in line and "attached" not in line]


class Handover:
    """One thing that goes from a phone to a program, which writes a line into a file for it."""

    def __init__(self, name, of, words, count=None):
        self.name, self.of, self.words = name, of, words
        self.count = count or (lambda number: lines(f"ran-{name}").count(str(number)))
        self.phone = f"{PHONES[len(Handover.every) % len(PHONES)]}-{len(Handover.every)}"
        Handover.every.append(self)

    every = []

    def hand_over(self, number):
        try:
            self.said = phone(self.phone, *self.words(number), seconds=90)
        except subprocess.TimeoutExpired:
            self.said = [{"error": "the phone never came to an end"}]

    def ran(self, number):
        return self.count(number) - self.before

    def told(self, number):
        """What a person sees of it when it hasn't run."""
        for one in self.said:
            # One that failed in an earlier round stays on the phone until somebody takes it away.
            if "unsent" in one and f"echo {number} " not in one["unsent"]:
                continue
            if "error" in one or "Failure" in str(one.get("unsent")):
                return f"the phone: {str(one.get('error') or one['unsent'])[-120:]}"
            # Without a picture of the terminal, a phone still has what was typed into it.
            if "unsent" in one or one.get("terminal") == "":
                return STILL
        for row in self.of.rows():
            if row["is"] == "said" and f"echo {number} " in row["text"]:
                if row["held"]:
                    return "held"
                if row["queued"]:
                    return "waits"
        if self.of.asks():
            return "still asks"
        return None


def handovers():
    def says(one, text):
        return lambda number: ("say", one.id, text(number), STAYS)

    def apples(one):
        return lambda _: sum(row["is"] == "wrote" and "pple" in row["text"] for row in one.rows())

    prompt, busy, typed, tap = (Open(name, "zsh") for name in ("prompt", "busy", "typed", "tap"))
    Handover("prompt", prompt, says(prompt, lambda n: f"echo {n} >> ~/ran-prompt"))
    Handover("busy", busy, says(busy, lambda n: f"echo {n} >> ~/ran-busy"))
    Handover("typed", typed, lambda n: ("type", typed.id, f"echo {n} >> ~/ran-typed", STAYS))
    type_line("tap", "true")
    must("the alias's button", lambda: tap.button("alias/hello"), 30)
    Handover("tap", tap, lambda _: ("run", tap.id, "alias/hello"), lambda _: len(lines("alias-zsh")))
    for agent in AGENTS:
        for part in ("idle", "works"):
            one = open_agent(agent, f"{agent}-{part}")
            Handover(one.name, one, says(one, lambda n, name=one.name: f"do run echo {n} >> ~/ran-{name}"))
        asks, question = (open_agent(agent, f"{agent}-{part}") for part in ("asks", "question"))
        Handover(asks.name, asks, lambda _, one=asks: ("answer", one.card, "allow"))
        Handover(question.name, question, lambda _, one=question: ("answer", one.card, "choose", one.apple),
                 apples(question))
        held = open_agent(agent, f"{agent}-held")
        Handover(held.name, held, lambda _, one=held: ("run", one.id, "held/send", one.message))


def begin(number):
    """The computer as it is before everything is sent."""
    with contextlib.suppress(FileNotFoundError):
        os.remove(f"{HOME}/go")
    # It prints all the time, so nothing may wait for a pause before it is written down.
    type_line("busy", "while [ ! -e ~/go ]; do printf .; sleep 0.2; done")
    for agent in AGENTS:
        desk = {
            "works": "do run sh ~/until-go.sh",
            "asks": f"do ask touch /dev/null; echo {number} >> ~/ran-{agent}-asks",
            "question": "do question Which fruit? Apple | Pear",
        }
        for part in ("idle", "works", "held"):
            # A kill between a message's text and Enter leaves the text there, and the phone was told to look.
            person.keys(f"{agent}-{part}", "-N", "120", "BSpace")
        for part, text in desk.items():
            one = Open.every[f"{agent}-{part}"]
            person.keys(one.name, "-l", text)
            time.sleep(0.4)
            person.keys(one.name, "Enter")
    for agent in AGENTS:
        # What waits when the person stops an agent is held, until they tap Send.
        one = Open.every[f"{agent}-held"]
        type_line(one.name, "do run sh ~/until-go.sh")
        working = wait(lambda one=one: one.now()["state"]["is"] == "working", 40)
        phone(PHONES[0], "say", one.id, f"do run echo {number} >> ~/ran-{agent}-held", "4")
        phone(PHONES[0], "run", one.id, f"{agent}/stop")
        held = wait(lambda one=one: [row["id"] for row in one.rows() if row.get("held")], 40)
        if not working or not held:
            raise SystemExit(f"FAILED: {one.name} holds nothing\n{screen(one.name)}\n{one.rows()[-4:]}")
        one.message = held[-1]
    for agent in AGENTS:
        for part in ("asks", "question"):
            one = Open.every[f"{agent}-{part}"]
            if not (cards := wait(one.asks, 40)):
                cards = [card for card in ask({"to": "status"})["status"]["asks"] if card["session"] == one.id]
                raise SystemExit(f"FAILED: {one.name} asks nothing\n{screen(one.name)}\n{one.rows()[-4:]}\n{cards}")
            one.card = cards[0]["id"]
            if part == "question":
                choices = cards[0]["what"]["questions"][0]["choices"]
                one.apple = next(each["id"] for each in choices if "pple" in json.dumps(each))
        works = Open.every[f"{agent}-works"]
        if not wait(lambda works=works: works.now()["state"]["is"] == "working", 40):
            raise SystemExit(f"FAILED: {works.name} doesn't work\n{screen(works.name)}")
    wait(lambda: Open.every["busy"].now()["state"]["is"] == "working", 20)
    for each in Handover.every:
        each.before = each.count(number)


def end(number):
    """Nothing is left over for the next round."""
    write("go", "")
    for one in Open.every.values():
        for card in wait_for_cards(one):
            ask({"to": "call", "call": {"do": "answer", "ask": card["id"], "answer": {"is": "deny"}}})
        for row in one.rows():
            if row["is"] == "said" and row["held"]:
                ask({"to": "call", "call": {"do": "run", "session": one.id, "front": one.now()["front"],
                                            "command": "held/delete", "value": row["id"]}})
    rest = ("idle", "finished")
    for one in Open.every.values():
        if not wait(lambda one=one: one.now()["state"]["is"] in rest, 60):
            say(f"        after round {number} {one.name} is {one.now()['state']}\n{screen(one.name)}")


def wait_for_cards(one):
    with contextlib.suppress(OSError):
        return one.asks()
    return []


def round_(number, version):
    begin(number)
    before = main_pid()
    with concurrent.futures.ThreadPoolExecutor(len(Handover.every)) as phones:
        # The test phone looks around for a second and a half before it sends, except for these.
        soon = [each for each in Handover.every if each.name.split("-")[-1] in ("tap", "asks", "held")]
        sent = [phones.submit(each.hand_over, number) for each in Handover.every if each not in soon]
        time.sleep(1.2)
        tracer = kill_at(number)
        sent += [phones.submit(each.hand_over, number) for each in soon]
        time.sleep(5)
        # A write that never came: then it is no place in particular.
        early = not os.path.exists(f"/proc/{before}")
        if not early:
            with contextlib.suppress(ProcessLookupError):
                os.kill(before, signal.SIGKILL)
        tracer.wait(20)
        concurrent.futures.wait(sent)
    if not wait(lambda: main_pid() != before and answering(version), 60):
        raise SystemExit(f"FAILED: kr didn't come back after write {number}")
    write("go", "")
    for each in Handover.every:
        wait(lambda each=each: each.ran(number), 12)
    time.sleep(2)
    wrong, not_run = [], []
    for each in Handover.every:
        ran, told = each.ran(number), each.told(number)
        if not ran and not told:
            # While the row says that it waits, a phone says no more until it has the word back.
            each.said = phone(each.phone, "items", each.of.id)
            told = each.told(number)
        if not ran and told:
            not_run.append(f"{each.name} not, {told}")
        if ran > 1:
            wrong.append(f"{each.name} ran {ran} times")
        elif not ran and not told:
            wrong.append(f"{each.name} was lost without a word: {each.said} {each.of.rows()[-3:]}")
        elif not ran and "doesn't wait" in told and each.of.asks():
            wrong.append(f"{each.name} still asks, and yet: {told}")
        # A phone that has gone without the word back hears it with its next connection.
        elif ran and told and told not in ("still asks", STILL) and not any(word in told for word in UNSURE):
            wrong.append(f"{each.name} ran, and yet: {told}")
    when = f"at write {number} of a thread, after {len(writes())} in all" if early else "after 5 s"
    expect(f"killed {when}: once, but {not_run}" if not_run else f"killed {when}: each once", not wrong,
           "\n    ".join([*wrong, "the last writes:", *writes()[-3:]]))
    end(number)


def main():
    serve()
    computer()
    version = install("new.gz")
    # Claude Code asks about the folder when it opens, and a phone has to answer.
    pair(PHONES[0])
    handovers()
    for each in Handover.every:
        pair(each.phone)
    count = len(Handover.every)
    head(f"kr {version} is killed at its writes {FIRST} to {LAST}, with {count} things on their way")
    for number in range(FIRST, LAST + 1, STEP):
        round_(number, version)
    # What a phone still had to send comes with its next connection, so all is counted once more.
    for each in Handover.every:
        ran = lines(f"ran-{each.name}")
        expect(f"{each.name}: {len(ran)} ran, none twice", len(set(ran)) == len(ran), ran)


# A test that broke off has shown nothing.
right = "It broke off"
try:
    main()
    right = "Nothing ran twice, and nothing was lost without a word"
finally:
    head(f"{len(failed)} rounds went wrong" if failed else right)
