#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""kr updates itself while everything is open.

open-work.sh starts this in a container, as that person. It installs the published kr, pairs the
phones, opens shells, editors and agents with something unfinished in each, lets kr update itself, and
looks at what became of all that.

    open_work.py stay|back

`stay` keeps the new kr. With `back` the new one fails while it is on trial, so that the old one returns
to what the new one has written.
"""

import contextlib
import fcntl
import json
import os
import signal
import subprocess
import sys
import time

from person import (
    AGENTS,
    GIVEN,
    HOME,
    PHONES,
    ROOT,
    Open,
    answering,
    buttons,
    computer,
    error,
    expect,
    failed,
    head,
    ids,
    install,
    installed,
    keys,
    lines,
    main_pid,
    main_runs,
    must,
    open_agent,
    pair,
    phone,
    processes,
    remember,
    say,
    screen,
    serve,
    type_line,
    update_state,
    wait,
    write,
)

WAY = sys.argv[1] if len(sys.argv) > 1 else "stay"


def open_everything():
    """Everything that is open on the computer."""
    for shell in ("zsh", "bash", "fish"):
        Open(shell, shell)
        Open(f"{shell}-job", shell).runs("sh ~/job.sh")
        # Their marks and aliases reach the phone with the first command.
        type_line(shell, "true")
    Open("typist", "zsh")
    type_line("typist", 'echo() { builtin echo "$@"; builtin echo "$@" >> ~/typed-zsh; }')
    Open("nano", "zsh").runs("nano notes.txt", "nano/")
    keys("nano", "-l", "written in nano, not saved")
    Open("vim", "bash").runs("vim plan.txt", "vim/")
    keys("vim", "-l", "iwritten in vim, not saved")
    keys("vim", "Escape")
    Open("less", "fish").runs("less long.txt", "less/")
    Open("python", "zsh").runs("python3", "python/")
    for agent in AGENTS:
        for part in ("idle", "asks", "busy", "question", "held", "stopped"):
            open_agent(agent, f"{agent}-{part}")
    say(f"{len(Open.every)} sessions are open")


def held(one):
    """The messages of phones that are held there."""
    return [row for row in one.rows() if row.get("held")]


def begin():
    """What isn't finished when the update comes."""
    first, second = PHONES[0], PHONES[-1]
    for shell in ("zsh", "bash", "fish"):
        phone(first, "say", Open.every[f"{shell}-job"].id, f"echo waited >> ~/waited-{shell}", "3")
    for agent in AGENTS:
        idle, asks, busy, question = (Open.every[f"{agent}-{part}"]
                                      for part in ("idle", "asks", "busy", "question"))
        phone(first, "say", idle.id, f"do run echo first >> ~/first-{agent}\ndo say FIRST", "5")
        expect(f"{agent}: a message from the phone is done", wait(lambda agent=agent: lines(f"first-{agent}"), 30))
        phone(second, "say", asks.id, f"do ask touch {HOME}/allowed-{asks.name}", "3")
        expect(f"{agent}: a permission is open", wait(asks.asks, 30), screen(asks.name))
        phone(first, "say", busy.id, "\n".join(["do run sh ~/until-go.sh"] * 9), "3")
        expect(f"{agent}: it works", wait(lambda busy=busy: busy.now()["state"]["is"] == "working", 30),
               busy.now().get("state"))
        said = phone(second, "say", busy.id, f"do run echo queued >> ~/queued-{agent}", "3")
        say(f"        what the phone says of the message that waits: {json.dumps(said)[-300:]}")
        # One that a Stop holds before the update, and one that a Stop is to hold after it.
        for part in ("held", "stopped"):
            one = Open.every[f"{agent}-{part}"]
            works = ["do run sh ~/until-go.sh 900"] if agent == "claude" else ["do run sh ~/until-go.sh"] * 9
            phone(first, "say", one.id, "\n".join(works), "3")
            wait(lambda one=one: one.now()["state"]["is"] == "working", 30)
            phone(second, "say", one.id, f"do run echo {part} >> ~/{part}-{agent}", "3")
        phone(first, "run", Open.every[f"{agent}-held"].id, f"{agent}/stop")
        expect(f"{agent}: Stop holds the message that waits", wait(
            lambda agent=agent: held(Open.every[f"{agent}-held"]), 20), Open.every[f"{agent}-held"].rows()[-4:])
        phone(first, "say", question.id, "do question Which fruit? Apple | Pear", "3")
        expect(f"{agent}: a question is open", wait(question.asks, 30), screen(question.name))


def begin_drill():
    """A phone that has a terminal open all the while, and types into another one every two seconds."""
    log = open(f"{HOME}/drill", "w")
    words = ["drill", Open.every["zsh-job"].id, Open.every["typist"].id, "90"]
    name = f"{PHONES[0]}-open"
    return subprocess.Popen([f"{GIVEN}/phones/{PHONES[0]}", f"{HOME}/phones/{name}", *words],
                            stdout=log, stderr=log, env={**os.environ, "PHONE": f"Phone {name}"})


def end_drill(drill):
    drill.wait(150)
    said = []
    with open(f"{HOME}/drill") as file:
        for line in file:
            with contextlib.suppress(json.JSONDecodeError):
                said.append(json.loads(line))
    last = {key: value for one in said for key, value in one.items()}
    away = [one["at"] for one in said if "connected" in one]
    expect("the phone with an open terminal saw every line, in order, once",
           last.get("out of order or missing after") == [], last)
    ran, typed = lines("typed-zsh"), [f"K{n}" for n in range(last.get("typed", 0))]
    expect(f"the {len(typed)} lines that it typed ran once each, in order", typed and ran == typed, ran)
    say(f"        it lost the connection {max(0, len(away) // 2)} times; gaps {last.get('gaps')}")


def update(offered, new):
    """The main process finds the new version by itself, as it does every few hours."""
    os.symlink(f"{GIVEN}/dl/test.manifest", f"{offered}/test.manifest")
    started = time.time()
    os.kill(main_pid(), signal.SIGHUP)
    if not expect(f"kr {new} is installed and its main process answers", answering(new), update_state()):
        raise SystemExit(1)
    say(f"        {time.time() - started:.1f} s after the look began")


def newest():
    with open(f"{GIVEN}/dl/test.manifest") as file:
        return json.loads(file.read().split("\n", 1)[1])["version"]


def look():
    """Every session is as it was, for the computer and for each phone."""
    time.sleep(3)
    seen, new = buttons(), main_runs() == newest()
    for one in Open.every.values():
        now = one.now()
        if not expect(f"{one.name}: the session is there", now):
            continue
        for part in ("app", "kind", "front", "window", "folder"):
            # The line that waits there is held once, after the update from a version that didn't say
            # whether it had typed it. What a phone still has for that shell is refused then.
            if part == "front" and one.name.endswith("-job"):
                continue
            if now.get(part) != one.was.get(part):
                expect(f"{one.name}: its {part} is as before", False, [one.was.get(part), now.get(part)])
        running = processes(one.id)
        # An agent's own command ends by itself, and the next one begins.
        lost = [words for key, words in one.processes.items()
                if key not in running and "until-go" not in words]
        expect(f"{one.name}: the same {len(one.processes)} processes", not lost, lost)
        # A card for something that listens comes and goes with it, so it is looked at by itself.
        had, rows = ([row["id"] for row in rows if row["is"] != "link"] for rows in (one.had, one.rows()))
        expect(f"{one.name}: its conversation, {len(had)} rows", [row for row in rows if row in had] == had
               and len(set(rows)) == len(rows), [had, rows])
        # The old kr takes the port of any OpenCode in the folder for one.
        if new and (links := [row for row in one.rows() if row["is"] == "link"]):
            expect(f"{one.name}: no web app that nobody started", False, links)
        for name in PHONES:
            offers, before = ids(seen[name][one.name]), one.buttons[name]
            one.gone = [each for each in before if each not in offers]
            fresh = [each for each in offers if each not in before]
            expect(f"{one.name}: {len(offers)} buttons on {name}, before {len(before)}", offers,
                   seen[name][one.name])
            if one.gone or fresh:
                say(f"        gone {one.gone}, new {fresh}")


def talk(stage):
    """A message goes through, once, and one tap runs what the button says."""
    first, second = PHONES[0], PHONES[-1]
    word = f"said-{stage}"
    for name in ("zsh", "bash", "fish", "python", *(f"{agent}-idle" for agent in AGENTS)):
        text = f"echo {word} >> ~/said-{name}"
        if name == "python":
            text = f"with open('{HOME}/said-python', 'a') as f: print('{word}', file=f)\n"
        elif "-" in name:
            text = f"do run {text}"
        said = phone(second, "say", Open.every[name].id, text, "3")
        expect(f"{name}: a message from the phone runs",
               wait(lambda name=name: word in lines(f"said-{name}"), 30), [said, screen(name)])
    for shell in ("zsh", "bash", "fish"):
        ran = len(lines(f"alias-{shell}"))
        phone(first, "say", Open.every[shell].id, "hello", "3")
        wait(lambda shell=shell, ran=ran: len(lines(f"alias-{shell}")) > ran, 20)
        expect(f"{shell}: the person's alias runs once", len(lines(f"alias-{shell}")) == ran + 1, screen(shell))


def stops():
    """Stop on the phone holds what waited through the update, and no later message takes it along."""
    first, second = PHONES[0], PHONES[-1]
    for agent in AGENTS:
        one = Open.every[f"{agent}-stopped"]
        said = phone(second, "run", one.id, f"{agent}/stop")
        expect(f"{one.name}: Stop holds the message that waited", wait(lambda one=one: held(one), 20),
               [said, one.rows()[-4:]])
        phone(first, "say", one.id, f"do run echo after >> ~/after-{agent}", "5")
        expect(f"{one.name}: the next message runs", wait(lambda agent=agent: lines(f"after-{agent}"), 30),
               screen(one.name))
        time.sleep(3)
        expect(f"{one.name}: the stopped one doesn't run with it", not lines(f"stopped-{agent}"), screen(one.name))


def taps():
    first, second = PHONES[0], PHONES[-1]

    def tap(name, button, check, *value):
        said = phone(second, "run", Open.every[name].id, button, *value)
        expect(f"{name}: a tap on {button} does it", not error(said) and wait(check, 30),
               [said, screen(name)])

    # A changed file that was open all along is saved with a button that the phone had before.
    tap("nano", "nano/save", lambda: "written in nano, not saved" in lines("code/notes.txt"))
    tap("vim", "vim/save", lambda: "written in vim, not saved" in lines("code/plan.txt"))
    tap("less", "less/end", lambda: "line 2000 of" in screen("less"))
    tap("python", "python/help", lambda: "help>" in screen("python"))
    for agent in AGENTS:
        idle, button = Open.every[f"{agent}-idle"], f"{agent}/compact"
        does = next(each["does"] for each in idle.now()["commands"] if each["id"] == button)
        # Newer plugins ask first, and the phone makes the choice.
        choice = [does["choices"][0]["id"]] if does["is"] == "pick" else []
        tap(idle.name, button, lambda idle=idle: any(
            "ummar" in row.get("text", "") or "ompact" in row.get("text", "") for row in idle.rows()), *choice)
    # What an old phone still shows, and the new kr no longer has.
    for one in Open.every.values():
        for button in one.gone:
            said = phone(first, "run", one.id, button)
            say(f"        {one.name}: the old button {button} says {json.dumps(said)[:200]}")


def late():
    """What the person begins under the new version, also in what the old one left open."""
    first, second = PHONES[0], PHONES[-1]
    Open("late-zsh", "zsh")
    for agent in AGENTS:
        one = open_agent(agent, f"late-{agent}-asks")
        phone(first, "say", one.id, f"do ask touch {HOME}/allowed-{one.name}", "3")
        expect(f"{one.name}: a permission is open", wait(one.asks, 30), screen(one.name))
        phone(second, "say", Open.every[f"{agent}-busy"].id, f"do run echo late >> ~/queued-{agent}", "3")
    phone(first, "say", Open.every["zsh-job"].id, "echo late >> ~/waited-zsh", "3")


def send_held(one):
    """0.1.1923 doesn't write down whether it had typed a line that waits. So after the update from it
    such a line is held, and the person is told why and taps Send."""
    rows = held(one)
    if not rows:
        return
    words = [row["text"] for row in one.rows() if row["is"] == "note"]
    expect(f"{one.name}: the phone says why {len(rows)} lines are held", any(
        "may have run already" in text for text in words), words)
    must(f"{one.name} at its prompt", lambda: one.now()["state"]["is"] != "working", 60)
    for row in rows:
        said = phone(PHONES[0], "run", one.id, "held/send", row["id"])
        expect(f"{one.name}: Send on what is held", not error(said), said)


def finish(waited):
    """What wasn't finished comes to its end. `waited` is what then has run in each shell and agent."""
    first, second = PHONES[0], PHONES[-1]
    asks = [one for one in Open.every.values() if one.name.endswith("-asks")]
    questions = [one for one in Open.every.values() if one.name.endswith("-question")]
    for name in PHONES:
        seen = [one.get("session") for one in phone(name, "asks")]
        missing = [one.name for one in asks + questions if one.id not in seen]
        expect(f"{len(asks)} permissions and {len(questions)} questions are on {name}", not missing, missing)
    for one in asks:
        cards = one.asks()
        said = phone(first, "answer", cards[0]["id"], "allow") if cards else [{"error": "no card"}]
        expect(f"{one.name}: Allow on the phone lets it run", not error(said) and wait(
            lambda one=one: os.path.exists(f"{HOME}/allowed-{one.name}"), 30), [said, one.rows()[-3:], screen(one.name)])
        expect(f"{one.name}: the card goes", wait(lambda one=one: not one.asks(), 20), one.asks())
    for one in questions:
        cards = one.asks()
        said = [{"error": "no card"}]
        if cards:
            choices = cards[0]["what"]["questions"][0]["choices"]
            choice = next(each["id"] for each in choices if "pple" in json.dumps(each))
            said = phone(second, "answer", cards[0]["id"], "choose", choice)
        expect(f"{one.name}: the answer to its question arrives", not error(said) and wait(lambda one=one: any(
            row["is"] == "wrote" and "pple" in row["text"] for row in one.rows()), 30), [said, screen(one.name)])
    for agent in AGENTS:
        for part in ("held", "stopped"):
            one = Open.every[f"{agent}-{part}"]
            rows = held(one)
            said = phone(second, "run", one.id, "held/send", rows[-1]["id"]) if rows else "nothing is held"
            expect(f"{one.name}: Send on the held message runs it", rows and not error(said) and wait(
                lambda agent=agent, part=part: lines(f"{part}-{agent}"), 30), [said, one.rows()[-4:]])
    write("go", "")
    for name in ("zsh", "bash", "fish", *AGENTS):
        file, one = (f"queued-{name}", f"{name}-busy") if name in AGENTS else (f"waited-{name}", f"{name}-job")
        ran, wanted = lambda file=file: lines(file), waited[name]
        if WAY == "stay" and name not in AGENTS:
            # The held line runs once the person sends it, and the ones after it don't wait for that.
            send_held(Open.every[one])
            ran, wanted = lambda file=file: sorted(lines(file)), sorted(wanted)
        wait(lambda ran=ran, wanted=wanted: len(ran()) >= len(wanted), 60)
        expect(f"{one}: what waited has run, once, in its order", ran() == wanted,
               [lines(file), Open.every[one].rows()[-3:], screen(one)])
    for one in Open.every.values():
        def waits(one=one):
            return [row for row in one.rows() if row.get("queued") and not row["held"]]

        expect(f"{one.name}: nothing says that it still waits", wait(lambda: not waits(), 10), waits())


def once():
    """Whatever ran wrote a line of its own, so each stands there once."""
    time.sleep(5)
    for name in sorted(os.listdir(HOME)):
        if name.split("-")[0] in ("said", "waited", "queued", "first", "held", "stopped", "after"):
            found = lines(name)
            expect(f"{name}: {found}, none twice", len(set(found)) == len(found))


def go_back(old, new, trial):
    """The new version dies three times while it is on trial, and the one before returns."""
    for death in range(3):
        dies = main_pid()
        os.kill(dies, signal.SIGKILL)
        if not death:
            trial.close()
        if death < 2 and not wait(lambda dies=dies: main_pid() != dies and answering(new), 60):
            raise SystemExit("FAILED: no new main process after the last one was killed")
    if not expect(f"after three deaths kr {old} is back and answers", answering(old), update_state()):
        raise SystemExit(1)
    expect(f"kr {new} is noted as bad", new in update_state()["bad"], update_state())
    os.kill(main_pid(), signal.SIGHUP)
    time.sleep(10)
    expect(f"kr {old} stays when it looks again", installed() == old and answering(old), update_state())


def main():
    offered = serve()
    computer()
    head("The published version, and what is open in it")
    old = install("old.gz")
    for name in PHONES:
        pair(name)
    pair(f"{PHONES[0]}-open")
    open_everything()
    begin()
    remember()

    new = newest()
    head(f"{old} updates itself to {new}, with a phone at an open terminal")
    drill = begin_drill()
    time.sleep(10)
    update(offered, new)
    if WAY == "back":
        # The new version stays on trial for as long as somebody else has this lock.
        trial = open(os.path.join(ROOT, "update.lock"), "r+")
        fcntl.flock(trial, fcntl.LOCK_EX)
    end_drill(drill)
    head(f"On {new}")
    look()
    talk("new")
    stops()
    late()
    waited = {name: ["queued" if name in AGENTS else "waited"] for name in ("zsh", "bash", "fish", *AGENTS)}
    for name in ("zsh", *AGENTS):
        waited[name].append("late")

    if WAY == "back":
        remember()
        head(f"{new} fails, and {old} returns")
        go_back(old, new, trial)
        head(f"On {old} again")
        look()
        talk("old")
        # After a main process was killed, only the person sends what waited for a shell.
        waited |= {name: [] for name in ("zsh", "bash", "fish")}
    else:
        head("A fresh pairing of each phone that is out")
        for name in PHONES:
            if pair(f"{name}-fresh"):
                seen = {one["session"] for one in phone(f"{name}-fresh", "list") if "session" in one}
                expect(f"{name}-fresh sees every session", {one.id for one in Open.every.values()} <= seen)
        expect("its trial is over", wait(lambda: update_state()["trial"] is None, 90), update_state())
    finish(waited)
    taps()
    once()


# A test that broke off has shown nothing.
right = "It broke off"
try:
    main()
    right = "Everything is right"
finally:
    head(f"{len(failed)} failed" if failed else right)
    for one in failed:
        print("  " + one)
