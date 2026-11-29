# Performance

Section 27 of the specification states ten performance targets, KR-PERF-001 to KR-PERF-010, and
states them for a reference host. This document defines that host and the two configurations the
targets are measured in, lists what takes each figure, and says how a run records a figure and which
host a platform's release figures come from.

## The reference host

A reference host has:

* at least four processors, counted as the processors the operating system makes available to the
  measuring process. Section 27 says CPU cores, and this count is of logical processors: a host
  with two cores and two hardware threads each passes it. A figure that is to stand for the
  reference host is taken on a host with four physical cores. The record does not show that. It
  holds the processor's model name and the count of logical processors, and it reads neither the
  physical cores nor the threads per core. The person who takes a reference figure reads that
  topology from the host itself (`lscpu` on Linux, `sysctl hw.physicalcpu hw.logicalcpu` on macOS)
  and states it beside the figure in the release acceptance record;
* at least 8 GiB of memory, as the operating system reports it (`MemTotal` on Linux, `hw.memsize` on
  macOS);
* its operating system and architecture recorded beside every figure taken on it;
* for a figure that waits on a durable write, as an attach does, a normal local disk, which this
  record reads as one that makes a durable write in at most 25 ms in the slowest tenth of a run of
  synced appends, read at both edges in the directory the host keeps its state in (on Linux; other
  platforms leave it unverified);
* nothing else running while a figure is taken.

`scripts/bench-all.sh` checks the last condition from ten seconds before each measurement until it
ends. Its reader of other work, `kr-perf-watch` in `tests/perf`, reads the whole machine every two
seconds: all processors' idle time, and every process with the processor time the operating system
charges to it. The run is the script and every process descended from it, which includes the
workers a measurement's daemon starts, and a process that was once the run's stays the run's after
it is reparented. Over any stretch between two readings, the processor time spent on anything but
the run is at most the processors' time less their idle time, less the least the run's processes
can have used. A five-second window can start anywhere between two readings, so the reader bounds
each window by the stretch of readings that covers it, and work that falls across a reading is
counted whole. One processor's worth or more in any five seconds makes the host busy, and so do a
reading that could not be taken, a count that went backwards, and a process table that does not
show the whole machine.

On Linux, where the kernel keeps each thread's own time (`/proc/<pid>/task/<tid>/schedstat`, in
nanoseconds), the reader also takes the run's processes' time thread by thread, beside each
process's clock ticks, which are the same counts summed and rounded down. It reads each thread's
time twice,
at least two clock ticks apart, and then its state and start. A thread counts over a stretch when it
was read at both ends of it, known by its identifier and start: one that ends inside the stretch
loses its time since the first reading, and one first read inside it counts nothing, so the sum can
fall short of what the run used but never exceed it. Each process counts the larger of that sum and
the least its whole time gives, so threads that start and end between readings, as a thread pool
made for each piece of work does, never leave the least below the process reading's. A thread of a
process that execs takes the process's first thread's identifier and start with its own earlier
time, so the first thread counts only where its process had one thread at the stretch's first
reading, or where another thread that started before that reading lives through the stretch, which
an exec would have ended. A kernel without the file, or one that prints zeros in it, is read process
by process, with that reading's allowance, and the record says which reading a figure used.

Over each measurement the script also reads the share of the machine's time a hypervisor took,
where the platform keeps that count (the `steal` counter in Linux's `/proc/stat`), and a measurement
that lost more than 1% of its time falls short. It records the load average at both edges as well,
and decides nothing by it, because a one-minute average still carries the measurement before. The
four processors, the 8 GiB and the 1% are the figures that
`crates/kr-transport/tests/support/conditions.rs` holds, and every measurement's record reads its
host against them, so a record can name a shortfall of its own.

What the reader bounds is all the processor time the operating system does not charge to the run's
processes, so the kernel's own work counts as other work, even what the kernel does on the run's
behalf, which can only make a host read busier. A zero stolen share means the hypervisor reported no
loss, and a platform that keeps no such count leaves the condition unverified. And on Linux memory
as the operating system reports it (`MemTotal`) is a little less than the memory installed, so a
machine with exactly 8 GiB installed reads as short of the reference host; `hw.memsize` on macOS
reports the installed memory.

### What the reading assumes

The reader cannot see inside a kernel's accounting, so the bound rests on four things each kernel
does by design. They hold on the reference hosts, and the reader checks what it can. A figure is a
reference figure on these grounds only from a run on a host set aside for it, with nothing else
scheduled there.
Each assumption comes with an allowance, which the reader adds to the bound, and every conditions
section gives how much of its bound the allowances make up, rounded up. Section 27's figures are
far coarser than any of them: the gate itself allows one processor's worth, five processor-seconds,
in any five seconds.

| Assumption | Its bound | Why it holds on a reference host | What the reader checks | Allowance in each stretch between two readings |
| --- | --- | --- | --- | --- |
| Idle time is counted as it passes | Linux counts it exactly on a kernel that stops the clock tick on an idle processor; macOS brings an idle processor's count up to date when it is read | Distribution kernels for x86-64 and ARM64 are built for it, and those machines have the one-shot timers it needs | On Linux, `CONFIG_NO_HZ_COMMON` in the kernel's configuration and no `nohz=` that turns it off; a kernel that fails either is not read | Rounding to a hundredth of a second: 0.02 s on Linux (idle and waiting counts), a hundredth of a second and one 10 ms quantum per processor on macOS (0.24 s on twelve processors) |
| A running thread's charged time trails by little | At most one clock tick on Linux (1 ms at 1000 Hz), one 10 ms scheduling quantum on macOS | The clock tick, or the quantum's timer, brings the running thread's time up to date, and a quiet host holds interrupts off for microseconds | On Linux, the clock rate from the kernel's configuration, no processor that stops the tick while a thread runs (`nohz_full`), and whether the kernel keeps each thread's time: the reader's own thread's time in `/proc/thread-self/schedstat` is more than nothing | On Linux with each thread's time: for each of the run's threads, one tick where its state is running, and otherwise the lesser of one tick and how far its time moved between its two reads, which catches a thread still running as it goes to sleep; a process whose whole time counts more carries the whole reading's allowance instead. On Linux without it: for each of the run's processes, its threads times one tick and a further 0.02 s for rounding. On macOS: for each process, its running threads times one quantum |
| An idle count read without a lock is right at least once in three | A count taken just as a processor goes idle or wakes can drop that processor's current idle stretch (Linux) or count it twice (macOS) | It needs a wake-up to land within the few hundred nanoseconds between two reads of one processor's fields, three times over, on a quiet host | Nothing checks it: every count is taken three times, and the largest is kept where it starts a stretch and the smallest where it ends one | None |
| A process identifier and start name one process, and on Linux a thread identifier and start one thread | No identifier is given to a new process or thread within a hundredth of a second on Linux, which gives the start to that; macOS gives it to the microsecond | Both hand identifiers out in turn, Linux up to its `pid_max`, macOS up to 99,999, so one returns only after every other has been used, far longer than a hundredth of a second | That a process's identifier still names the same start after its threads are read, or its threads are not used; that a thread is not ending (`Z` or `X`) when its time is read, since an exec hands the ending first thread another thread's identifier | None |

## The two configurations

Section 27 measures an idle host and a host under stress. KR-PERF-001 and KR-PERF-003 are taken in
the idle configuration, and the stress run reports the same readings under stress, with the sum of
resident sizes as its memory figure, and checks
KR-PERF-007's slow observer. The other targets are taken on a host in its own state, as the table
below says.

### Idle: 20 live shells and 32 attached views

Twenty sessions, each a worker with its root shell in a pseudo-terminal, and thirty-two views
attached across them, each subscribed to output. No application runs. KR-PERF-003 is measured in
this configuration. KR-PERF-001 puts the same load on the host while it measures: nineteen live
shells and thirty-two views beside the session the keystrokes go to.

### The idle memory figure

KR-PERF-003's 500 MiB is the memory the daemon and the twenty idle sessions hold. A page that all
twenty workers map, the worker program's code above all, is one page of memory held once, and the
sum of the processes' resident sizes counts it twenty times. So on Linux the test reads what the
group holds from the kernel's page map, at the end of the five-minute window, and asserts that
against 512,000 KiB:

- A resident page that the kernel marks as a file page or as shared memory, of a mapping that has an
  inode, is identified by its device, path, inode and place in the file, and counted once for the
  whole group, whether or not a process outside the group maps it too. The path is in the key
  because a file system can give two files one inode number on one device; a file with two names
  counts twice, which can only raise the figure.
- Every other resident page (anonymous memory, a page of a private file mapping that a process has
  written, a shared page with no inode) is counted for each process that maps it. Pages shared
  through a fork, or merged by the kernel, are counted for each process, so the figure can only be
  above the physical set there.
- A page in swap is not resident, but it is counted for each process whose page map shows it, and
  the figure asserted includes it, so that a reading taken on a host that swaps does not read lower
  than the group's resident size on a host that does not. The `scan` line gives the pages present
  and the pages in swap for each class.
- A page the page map shows as present counts, including the zero page that a read of untouched
  memory maps, which the kernel's own resident size leaves out; the excess over the kernel's sizes
  is recorded on the `scan` line. A scan that finds
  fewer pages than a process's kernel resident size, by more than the larger of 64 KiB and one per
  cent, has lost pages: the reading is refused and the measurement fails with the process named.
  A scan inside that tolerance is accepted, and the sum of what each scan fell short of the
  kernel's size by is added to the figure asserted and printed on the `resident set` line, so a
  reading that misses pages never reads below what the group holds. The pages of an `anon_inode:` mapping, which belong to a kernel object and
  not to a file other processes share, are counted for each process.
- The root shell of each session is counted with the workers and the daemon.

The figure is exact for a group whose processes do not run during the read, since the reader reads
one process after another; the group here is the product's own idle processes, whose processor time
the same measurement bounds.

The reader runs in a child copy of the test's own program, because the daemon runs in the test
process and a reader inside it would put its own pages into the figure. It needs each process of
the group to stay dumpable by its own user, since the kernel shows a page map only to a reader that
may trace the process it describes; a process that cannot be read, has ended, or whose mappings keep
changing refuses the reading, and a refusal fails the measurement and names the process and what
failed.

The record keeps these lines: `resident` (the sum of the resident sizes, counting a shared page for
each process), `resident set` (the figure asserted; when the reading is refused, the reason, after
which the measurement fails), `by class` (the daemon, the session workers and the root shells, each
class's own figure beside the resident pages the scan counted for each of its processes, so a file
page two classes map counts once in each), `scan` (the pages present and the pages in swap for each
class, and the excess over the kernel's sizes), `worker program` (how much of the worker program
one worker holds resident, which the sum counts twenty times), `largest files`, `worker file` (the
size on disk of the program the daemon starts each worker from) and `growth watch` (the two figures
below against their recorded levels).

The sum stays recorded and has no alarm. It counts each worker's mapped pages of one program once
for each worker. Over 21 normal readings of builds whose worker program was nearly the same size
(35,022 to 35,101 KiB on disk, a span of 79 KiB) it spread 13,932 KiB, more than the old step of 10,240 KiB, and with its old
level the old alarm fired in 4 of 8 runs of one build and in 8 of 13 readings of one commit. A
newly set margin of 10,240 KiB would also pass the 25 normal readings; the two alarms below are
chosen because each points at the place of a growth.

Two figures carry an alarm that asks for a ruling when it rises. The session workers' held figure,
the first figure of the session workers on the `by class` line, is held to
`WORKERS_HELD_RECORDED_KIB` plus `WORKERS_HELD_ALARM_STEP_KIB`; it spans 1,076 KiB in 13 readings of
one commit and 1,284 KiB in 25 normal readings, and a growth of private memory in each worker shows
in it once for each worker. The worker program's size on disk, read from the file the daemon starts
each worker from, is held to `WORKER_SIZE_RECORDED_KIB` plus `WORKER_SIZE_ALARM_STEP_KIB`; the
`worker file` line prints that figure. Ordinary growth of the program reaches that step in time, on
purpose: someone then looks at what the program gained and moves the level by a ruling. The `worker
size` line that `scripts/performance.sh` prints before the case is read from the program the workspace
build leaves, which is another build of the same sources (227 KiB smaller than the file the case
starts, at the recorded commit), so its sections are that build's and not the case's. A figure past
its step fails the measurement with the words that a ruling is needed, names the `by class` and
`worker size` lines, and says that the alarm is not the requirement; the record gets an `alarm`
line. A low reading, which the kernel's reclaim of mapped pages gives, does not fire either alarm: a
reading is low when the memory the group holds is under 168,000 KiB, and a low reading stays out of
any mean that moves a level. Each level's comment in `crates/kr-worker/tests/performance.rs` carries
the date, the commit, the number of valid readings, their mean and their spread.

Neither alarm sees a growth in the daemon's class, which is the case's own process: 16 MiB more
heap there passes both alarms and the requirement. A growth of 1 MiB in file pages that every
worker maps goes unseen too: those pages count once in the held figure, which it raises by 1 MiB,
under that alarm's step, and twenty times in the sum, which it raises by 20 MiB. Neither growth is
in the records so far, and the recorded sum
line stays in the record so that a person can see it.

Where no reader of the held figure is available, which is macOS (it has no page map a process of
the same user can read, and the memory-object counts of `proc_pidinfo` describe the object and not
the process), the bound is asserted against the sum of the resident sizes. The sum is never below
what the group holds, so asserting it is stricter and not weaker. A sum over the bound fails the
measurement with words that say the figure is the sum, which counts a shared page once for each
process, and that Linux holds the bound to the figure that counts each page once; the record's
verdict says the figure is not shown on this host, and `scripts/bench-all.sh` lists that as a
shortfall and not as a missed target.

### Stress: 50 sessions with sustained output

Fifty sessions, each a shell whose foreground command writes terminal output at a steady rate the
way a build or an agent does, with a view on each that reads everything it is sent. Forty-nine write
32 KiB a second. One writes 512 KiB a second and also has an observer attached that reads nothing,
so the worker's send queue for that observer fills during the run. Beside them run a session that
echoes keystrokes, two probe sessions that differ only in whether their shell is running a command,
and the plugin host serving the fixture package `well-behaved`. The figures are taken over two
minutes, and memory and every view's progress are read every five seconds. The stress run is
`tests/perf/tests/stress.rs`.

## How each figure is taken

Every Rust measurement of `scripts/bench-all.sh` runs in a release build, and the companion's
runs under Vitest, one at a time.

With `KR_PERF_SETTLE_LOAD` set to a load, `scripts/performance.sh` starts each measurement only once
the one-minute load is under it, and fails without taking the figure if ten minutes pass first. The
load is waited out, not a host condition.

| Identifier | Target | Measured by | What is measured |
| --- | --- | --- | --- |
| KR-PERF-001 | p95 below 5 ms, p99 below 15 ms | `crates/kr-worker/benches/input_latency.rs` (`added_input_forwarding_latency`), and again in the stress run | 1,000 single-byte writes on the session's own local socket, each timed to the byte arriving back after the application echoed it. That includes the application's read and echo and the host's whole output path, which section 27 leaves out, so the figure is an upper bound on the added latency. A second reading, `remote_input_forwarding_latency` in `crates/kr-controller/tests/network_input.rs`, sends 1,000 single-byte writes from a paired device through the control daemon, once idle and once with each write sent right behind a viewport report on the device's own connection, and times each from the write to the application having the byte and to the application's echo reaching the device as output. Both include the device's link to the daemon, so both are recorded beside the local figure and assert nothing: section 27 states this bound for the local path. |
| KR-PERF-002 | recogniser deadline at most 25 ms | `input_latency.rs` (`paste_prefix_recogniser_deadline`) | Every proper prefix of both paste delimiters and a lone Escape, each alone and timed to the byte reaching the application, and a delimiter split across two writes, recognised once. The deadline the host is built with is checked against section 27's directly. Each hold's upper bound, the deadline and 15 ms for the path around it, and the split delimiter's time are asserted on every host that reads no shortfall against the reference host and is not a GitHub-hosted runner, a virtual machine on shared hardware that the run cannot see into; no run reads whether the process kept its processor for the whole of a hold. On any other host the holds are recorded, each measurement says in its verdict whether its figures were inside the target, which `scripts/bench-all.sh` counts as a missed target when they were not, and the missing condition is named; a hosted runner also waits up to five seconds for a held byte, not 200 ms, so that a hold the machine stretched is recorded with its figure. The deadline itself, each hold's lower bound and the recognition of a split delimiter with its payload kept are asserted on every host. A split delimiter's second write is sent after the answer to the first, so it can reach the recogniser after the first part's deadline, and the recogniser says whether it did. An offer that came late is recorded with how long the first part was held and is made again, up to twenty offers in all. A measurement none of whose offers came in time fails, and so does a first part forwarded before its deadline, or one that ran out of time and still completed the delimiter. A byte that does not arrive within the wait for a held byte fails the measurement on every host. Four more rounds follow, recorded and not asserted, with the instants of each acquisition of the session on a hold's path, each observation of its processes, the timer's wake, the steps of the output ingest and its write to the spool, the processor time and a sleeping thread's wakes. The holds are taken again, to the same bounds, while an attach and a detach loop on a second connection, each a journalled mutation, and again with each write sent right behind a viewport report on its own connection, with the order of the two answers recorded, and where the worker took the write against the report's hold of the session. Each of those two takes one more hold, a lone Escape written once a mutation (the loop's, or the report) is known to be stopped in its dispatch marker's commit with the session held; the mutation is let go once the byte has reached the application, and the answer to the write is read after that, so the only wait on the way is the wait for a held byte. The other holds meet a mutation, or are answered before their report, as the machine schedules them, and are recorded apart from that one, so that the figure always includes a keystroke that met a mutation holding the session, and one that did not wait for the report of its own connection. A paired device's lone Escape behind a stalled mutation or read on its own connection also reaches the application through the daemon without waiting for it (`network_input.rs`) |
| KR-PERF-003 | below 500 MiB and 1% of one core | `crates/kr-worker/tests/performance.rs` (`idle_resources_for_twenty_sessions_and_thirty_two_views`) | The idle configuration's daemon, workers and root shells: processor time over five minutes and memory at the end. The processor bound is asserted where the host meets the reference host's conditions, and elsewhere recorded with the shortfall named; the memory bound is asserted on every host, on Linux against what the group holds with each resident page counted once and elsewhere against the sum of the resident sizes (see "The idle memory figure"). The stress run reports the same readings under stress, which section 27 sets no bound on, and the whole product's memory with the plugin host serving, beside the host's own account of the compiled components it holds (their number, the artefact bytes they were made from, the live bindings) and the size of its compiled-code cache on disk, which the run asserts it read from the host while the host served |
| KR-PERF-004 | a usable 120x40 screen within 500 ms | `performance.rs` (`attach_to_a_usable_screen`) | Five attachments of each presentation, from the connection to a screen a person could look at. The worker makes three journal records durable before it answers an attach, so the 500 ms is asserted unless the disk's durable writes took longer than the reference host admits at either edge, which the record names as a missing condition |
| KR-PERF-005 | under 25 ms p95 above the path's round trip | `crates/kr-transport/tests/perf.rs` | Remote input over a real connection while a bulk transfer runs, less the path's own round trip. The target is asserted where the host meets the reference host's conditions, and elsewhere recorded with the shortfall named |
| KR-PERF-006 | usable state within two seconds | `crates/kr-transport/tests/perf.rs`, `crates/kr-client/tests/session.rs` and `crates/kr-controller/tests/network_reconnect_time.rs` | The transport's share is timed: reconnecting, the handshake, a stream and a 120x40 snapshot. The client's share is asserted inside the budget: the subscription through the client library and a painted 120x40 screen, plainly and after one refused read. A reconnect to a real daemon and worker is timed as well: a paired device that has been attached and has gone dials again and resumes the cursors the ended session carried, and the clock runs from the dial through the connection, the attach, the subscription from the carried position and the host's projection to a painted 120x40 screen. The budget is asserted where no condition of the reference host that a run can read is shown to fall short (an optimised build, four processors, 8 GiB, durable writes on the host's disk within the bound above, and at most 1% of the time taken by a hypervisor), and elsewhere the figure is recorded with the shortfall named; a debug build always lacks one, so the landing workflow's debug runs record the figure and cannot fail the case on the target, while the `macos-reference` job of the landing workflow runs the case in a release build on every push to main and every pull request, and that step fails when the reconnect takes two seconds or more or when a condition the host lacks leaves the target unasserted (the case's own waits for the host, pairing included, are each bounded as a whole at 120 seconds, and the harness's dial has a limit of its own) |
| KR-PERF-007 | drain 5 MiB/s without unbounded queues; slow observers resynchronise | `crates/kr-term/tests/perf.rs`, and the stress run | The engine's sustained rate on a plain and a scrolling stream, with every bound checked. Two figures against the history behind the screen: what one read costs behind a history at its bound against one behind an emptied history (at most four times as much), and how many rows a session reads over the same reads in each (at most twice as many). In the stress run, the observer that stops reading is told to resynchronise and receives output again once it resubscribes, and no other view goes an interval without output |
| KR-PERF-008 | one batch per animation frame; input stays responsive | `apps/companion/test/performance.test.tsx` and `apps/companion/e2e/performance.spec.ts` | Events folded into frames, a keystroke's cost against the size of the history while output streams, what a keystroke touches in the document, and how many nodes are drawn for a long history. In a real browser engine, the time from a key's event to the second animation frame after it, typed while twenty nodes a frame stream over a history of four thousand, recorded in frame periods of the page's own idle frames and against the same keys with a short history and nothing streaming. The case asserts only that every key arrived in order and was timed and that the stream was drawn meanwhile; the readings carry a verdict against reference bounds for a person who runs the spec on a reference host to read, and no run of `scripts/bench-all.sh` takes it |
| KR-PERF-009 | 4 GiB, four threads and 30 seconds per description | `scripts/bench-descriptions.sh` | The selected profile against real weights at 1, 5, 20 and 50 sessions, with the resource pause beside it |
| KR-PERF-010 | first audio and delegation latency recorded | none for the target; the stand-in figure is `crates/kr-controller/tests/voice_device.rs`, started by `scripts/e2e-voice-call-device.sh <ios\|android> outage` | The target's method is a paired phone with a connected media path to the voice provider, which a host cannot take. A phone reports the first audio played out, as an estimate: on Android the first buffer handed to the speaker side with a sample above a floor, on iOS the first reading of the connection's statistics in which the audio energy and the playout sample count both grew, in both cases while playback is on, unmuted and uninterrupted. The figure runs from the entry of the call's start in the application to the application's receipt of that news. The device script takes it on a simulator or an emulator against a stand-in voice service and a peer inside the application, and writes it to `kr-voice-first-audio.md` beside the machine's conditions as a figure that asserts nothing: it describes the application's own path, not what a person hears from the managed service. The voice service records, for each call, the time from creating it to releasing its answer and to its sideband being ready, which the web repository's voice tests check. Delegation latency is unavailable: no delegation reaches a host action in this version, and the fixed commentary calls no host. Left of the row: the budget, and interruption against cancellation |

The stress run reads processor time per process and adds it up by kind: the workers, the shells and
their programs, and the measurement's own process, which is the daemon and also every reading view's
client end. The adoption watch's cost while a command holds the terminal is the difference between
the two probe sessions' workers. The workers there hold no connectors, so the watch only reads the
terminal's foreground group, four times a second. The record also times one enumeration of a
foreground group's processes, the reading a worker that holds a connector makes on each of those
looks, and gives what fifty sessions would spend on it on that host.

## Running every measurement

```text
scripts/bench-all.sh [--reference-host] [--only <step>[,<step>...]]
```

`scripts/bench-all.sh` builds the release profile once and then runs each step this host can take:
`performance` (`scripts/performance.sh`, KR-PERF-001 to KR-PERF-004), `terminal`, `transport`,
`reconnect`, `reconnect_real`, `companion`, `companion_e2e`, `stress` and `descriptions`. The
descriptions step runs where the host can
hold KR-PERF-009's budget: four processors, mains power, and memory for the 4 GiB ceiling above the
reserve section 22 keeps free. Elsewhere the run says why it skipped the step. KR-PERF-010 is named
as not run, with its reason, and with a pointer to the stand-in figure the device script takes. The
script runs on macOS and Linux.

It exits with 0 when every measurement it ran met its target and recorded its figures. It exits with
1 when a target was missed, a measurement failed or recorded no figure, the run could not keep its
evidence, or, with `--reference-host`, the host did not meet a condition of the reference host. A
missed target is read from each record's own verdict as well as from the measurement's exit status,
because a measurement that does not assert its target on a host short of the reference host still
records whether the figure met it. With `--reference-host` it waits up to ten minutes before each
step for other work to stop, still takes and records every figure, and names each condition the
host did not meet.

A step that could not wait out other work is not started under `--reference-host`. The step ends
with status 125, its log holds the sentence `the step did not start: other work did not stay under
1.0 processors' worth for ten minutes`, with the readings, and the run names that sentence as the
step's problem. The step's conditions section then says the figure is not a reference figure.
Without `--reference-host` the step runs at whatever load it finds and records it.

| Step | Command it runs | Identifiers |
| --- | --- | --- |
| `performance` | `scripts/performance.sh` | KR-PERF-001 to KR-PERF-004 |
| `terminal` | `cargo test --locked --release -p kr-term --test perf` | KR-PERF-007 |
| `transport` | `cargo test --locked --release -p kr-transport --test perf` | KR-PERF-005, KR-PERF-006 |
| `reconnect` | the client's share of a reconnect, `kr-client`'s `session` suite | KR-PERF-006 |
| `reconnect_real` | `cargo test --locked --release -p kr-controller --test network_reconnect_time` | KR-PERF-006 |
| `companion` | the semantic display's `vitest` run | KR-PERF-008 |
| `companion_e2e` | `pnpm -C apps/companion e2e e2e/performance.spec.ts`, on both engines | KR-PERF-008 |
| `stress` | `cargo test --locked --release -p kr-perf --test stress -- --ignored --exact fifty_sessions_with_sustained_output` | KR-PERF-001, KR-PERF-003, KR-PERF-007 |
| `descriptions` | `scripts/bench-descriptions.sh` | KR-PERF-009 |

`reconnect_real` counts as run when its log holds a result line for exactly one test, passed or
failed: a case that failed its budget wrote its figure first, and the run reports that figure as a
missed target and not as a case that did not run. `companion_e2e` builds the two pages first and
runs the specification with `KR_E2E_PREBUILT=1`, so no figure is taken while a build runs. The
specification prints one reading for each engine, and the step reads the verdict at the end of each
line: a reading with no line, with no recognised verdict, or marked `(missed);` is named as a
problem of KR-PERF-008.

The `stress` step names its one measurement: the same file holds two cases that signal a process
and run only in a process namespace of their own, and a run of every ignored case would start them
beside the measurement.

With `KR_DESCRIBE_OFFLINE=1` the descriptions step uses a model file only as it stands. A file that
is missing, of the wrong size or of the wrong digest ends the step with status 2 and the sentence
`<file>: not held and verified, and this run is offline`, before anything is removed, fetched or
moved, so a measured run never changes its own weights.

### Two measurements taken by name

Two measurements can also be taken without the script.
KR-PERF-006's reconnect to a real daemon is
`cargo test --locked --release -p kr-controller --test network_reconnect_time -- --nocapture`. The
case is built for macOS and Linux only; on Windows the command runs no test and exits 0. A run
whose restored screen passes the case's checks records its figure, printed and written to
`kr-controller-reconnect.md` in the directory `KR_TEST_ARTIFACTS_DIR` names, in the form the records below take: the build, the operating system
and architecture, the processor, the processors, the memory, the load average and the host's speed
at both edges, the disk's durable writes on Linux, and the share of time a hypervisor took where
the platform accounts for it. It names each condition it reads that the host is shown to lack. It
asserts the two seconds only where none is lacking, which is a release build on a host that meets
the conditions it can read; "nothing else running" and four physical cores are not among them, so
a figure with no shortfall is a figure with no measured shortfall and not a certified
reference-host figure.
KR-PERF-008's responsiveness in a real browser is
`pnpm -C apps/companion e2e e2e/performance.spec.ts`: it prints each engine's reading with a verdict
and the host's operating system, architecture, processor, logical processors and memory, and
attaches the figures, with the engine and the host, to the run. It asserts no time of its own;
Playwright's limits still apply: 90 seconds for the case, which the spec sets, and 60 seconds for the
wait for the 4,000-node history to draw, which the spec sets; its other `expect`s wait for nothing.
The landing workflow runs both with its other tests, the reconnect case in a debug build. Its `macos-reference` job runs the reconnect case again in a release build, and that step fails where the reconnect takes two seconds or more or where a condition the host lacks leaves the two seconds unasserted.

## The records

Every measurement of `scripts/bench-all.sh` writes each figure under `KR_TEST_ARTIFACTS_DIR` as a
Markdown section headed by the identifier it measures, and does so before it asserts anything, so a run whose target failed
keeps the number. A run that asked for its evidence to be kept and could not write it fails, naming
where and why. The conformance report attaches each section to its identifier (see
[../conformance/README.md](../conformance/README.md)).

| File | Written by | Sections |
| --- | --- | --- |
| `kr-worker-input.md` | `input_latency.rs` | KR-PERF-001, KR-PERF-002 |
| `kr-worker-performance.md` | `performance.rs` | KR-PERF-003, KR-PERF-004 |
| `kr-transport-scheduling.md` | `crates/kr-transport/tests/perf.rs` | KR-PERF-005, KR-PERF-006 |
| `kr-controller-reconnect.md` | `crates/kr-controller/tests/network_reconnect_time.rs` | KR-PERF-006 |
| `kr-term-output-handling.md` | `crates/kr-term/tests/perf.rs` | KR-PERF-007 four times |
| `kr-perf-stress.md` | `tests/perf/tests/stress.rs` | KR-PERF-001, KR-PERF-003 twice, KR-PERF-007 |
| `bench-all.md` | `scripts/bench-all.sh` | KR-PERF-006's client share, KR-PERF-008, KR-PERF-009, KR-PERF-010, and one conditions section for each identifier the run measured |

A section written through `tests/perf/src/record.rs` starts with its host: the build, the operating system and architecture,
the processor, the processors and the memory against the reference host's, the load average entering
and leaving, the time a fixed piece of single-threaded work took entering and leaving (the host's
speed, so that a figure which reads high can be told from a host that ran slow; a window opened
inside another measurement's interval reads none and says so), the stolen share, for a figure that
waits on a durable write the disk's time for one, and which of those fall short. Other records give
less. The transport's two sections in `kr-transport-scheduling.md` give the build, the operating
system and architecture, the processor, the processors, the memory and the load average at one
edge, and read neither the speed nor the disk; the KR-PERF-005 section adds the stolen share, and
the KR-PERF-006 section does not. `kr-term-output-handling.md` gives the build, the operating
system and architecture, the processors and the processor, and reads no memory, load average,
speed, stolen share or shortfall. The sections of `bench-all.md` start with the step's figures and
not with a host block; its conditions sections, described next, give the host. For each identifier
the run measured, `bench-all.md` adds a conditions section. It gives each step that measured the identifier, with its
exit status, the load average at both edges, the other work over the ten seconds before the step and
through it (the bound on its busiest five seconds, how much of that the allowances make up, its
average, and whether the run's time was read from each thread's time or each process's) and the
stolen share over it, then the outcome, and whether the figures are reference figures. Figures are
reference figures only when the run was asked for them, the host met every condition it read, every
reading could be taken, no record of the step names a shortfall, and the run kept all of its
evidence. The conditions the script reads count logical processors, and a record names the processor's model
and says nothing of how its processors divide into cores, so whether four of them are four
physical cores is not shown by the record. The conditions sections are the last thing a run writes, and are published together in
one step, so a run that could not keep its evidence leaves none that calls its figures reference
figures.

## Where release figures come from

A platform's release figures come from a reference host of that platform: an Apple silicon Mac or an
Intel Mac for macOS, an x86-64 or an ARM64 Linux machine for Linux, and a Windows 11 machine on
x86-64 or ARM64 for Windows, each meeting the definition above with nothing else running. On macOS
and Linux the figures are those of a `scripts/bench-all.sh --reference-host` run that met every
condition. KR-PERF-006's reconnect to a real daemon is the `reconnect_real` step of that script, or the
by-name command above run on the same reference host. On Windows the figures come from the same
suites, run on the Windows 11 host, less that reconnect measurement, which is not built there.

The four-processor Linux runners that continuous integration uses meet the definition's count of
processors, and their figures count as Linux x86-64 figures only where the runner's four processors
are four physical cores. The record does not show that: a hosted runner records a processor model
name, which does not say how the runner's processors divide into cores. No step of the landing
workflow reads the topology, and no job of it runs `scripts/bench-all.sh --reference-host`, so no
hosted runner's figure counts as a release figure on the record alone; it would count once the
runner's topology is read and stated beside the figure in the release acceptance record and the
figure comes from such a run, and a runner whose four processors are two cores with two hardware
threads each records its figures and none of them is a release figure. The macOS runners it uses are
`macos-15`, with three processors, below the reference host's four, so its figures are recorded and
none of them is a release figure, and `macos-reference`'s `macos-15-intel`, which the workflow treats
as a four-processor host and whose topology no step reads either. Its job runs
`scripts/performance.sh` and the whole reconnect in a release build, and not a `--reference-host`
run of `scripts/bench-all.sh`, so its figures are recorded and none of them is a release figure
either.
