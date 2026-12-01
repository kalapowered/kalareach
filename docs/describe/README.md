# Local session names and descriptions

Every KalaReach session has a name and a status. Most of the time that name comes from facts the
host already has: the repository you are in, the branch you are on, the directory, the application.
That part works on every host, with no model, no network and no account.

On top of that floor, a host can run a small language model locally to say what a session is *doing*
(`KalaReach pairing`, `Checks the code-entry flow and host approval screen`) instead of just where
it is. This document is about how that works, what it costs and what it deliberately cannot do.

## The floor: deterministic titles

A session's title is a pure function of metadata the host holds:

| What the host knows | The title |
| --- | --- |
| A repository and a branch | `kalareach (main)` |
| A repository | `kalareach` |
| A directory | `crates` |
| A foreground application | `nvim` |
| Nothing | `Session 4` |

The status beside it (starting, running, unreachable, awaiting approval, awaiting input, completed,
failed or closed) comes from the host's own lifecycle record. It is not text and it is never
produced by a model. A description cannot claim a test passed, invent an approval or mark a session
complete, because there is no function anywhere that turns generated text into a status.

## The model

The host runs one shared inference process and one mapped model per execution environment, never one
per session.

- **The default profile** is `openbmb/MiniCPM5-2B`, quantised to Q4\_K\_M, about 1.5 GiB on disk and
  about 2 GiB resident.
- **`HuggingFaceTB/SmolLM3-3B`** ships as a *candidate*, behind platform, resource and quality gates
  (all three, and a candidate profile that declared fewer is refused). It is not a fallback: memory
  pressure, a timeout and bad output never cause a switch to a larger model. The fallback is always
  deterministic metadata. The gates are checked again where a profile is mapped, so a candidate
  obtained some other way still cannot run without them.
- **Each WSL2 distribution** runs its own inference process, as a Linux host does. No native-host
  broker exists, and nothing goes to the Windows host for inference. If a broker is added, it may
  operate only after an explicit local data-access choice for that distribution and its Linux user.
- **Mobile** never runs a model to label a host session.
- Grouping machines together so you can see them in one list grants nothing: two environments in
  one group have their own mapping, their own context and their own transcripts.

### The profile

A model profile is not configuration. It is the statement a qualification was made against, and it
records the source model's repository and commit, the repository and commit the converted asset was
published at, the runtime, the verified size and SHA-256 of every asset, the tokenizer and
chat-template digests, the sampler values, that reasoning is off, that there is no tools or vision
component, zero GPU layers and the targets it declares as compatible.

Three things the profile is careful not to claim. The `converter_revision` is empty for both shipped
profiles, because neither publisher states which tool produced their GGUF; what binds the asset is
its digest, not a converter this product cannot see. The tokenizer and chat-template digests are the
*source* files' - the tokenizer inference uses is the one embedded in the asset, which the asset
digest pins. And the chat template is recorded rather than applied: this build sends the instruction
and the data section as a plain prompt, so the template digest is provenance for a profile's
identity rather than a description of what the runtime does with it.

There is one way to get a profile: a document plus a detached signature from a key the host accepts.
The profiles shipped here are compiled in beside their signatures and the public half of the key
that made them, and they are verified before use like any other. Against a document from outside the
binary that is worth what a signature is normally worth. Against the built-in documents it is worth
less: the anchor ships beside them, so replacing one means rebuilding, and a rebuild can carry a new
anchor. What it buys is one code path instead of two.

The profile-signing key is generated when a shipped profile changes: it signs both documents and is
not kept, and the build carries its public half until the next change. Changing a shipped profile
means generating a key, signing both documents again and committing the anchor with them, in one
change.

Assets are downloaded once, for the selected profile only, under a policy that states the exact byte
count before anything is fetched. A fetch is *admitted*; only a fetch whose files have been verified
against the recorded size and digest is *held*, so a download that was cancelled or produced the
wrong bytes leaves nothing behind and the next request fetches again. Replacing a mapped model
unloads the old one first, and a result that comes back from the old profile revision is refused
rather than shown.

## The model's files

The files of the selected profile are kept in `<state>/models/<profile>/<revision>/`, where the description process looks for them. A file named `held.json` in that directory says this host holds them: it names the profile, its revision, and each file with the size and digest it was checked against. At start the daemon takes the files as held when `held.json` is the selected profile's own and each file is there at the size the profile records. Without them nothing is loaded and nothing new is generated: a session shows the title it has from metadata, a pin or an earlier description, and describe reports `not_downloaded`. A new revision of a profile has a different directory, so the files of an older revision are never considered held for it. Once the new files are kept, and again at each daemon start that finds them held, the daemon removes the directories of the profile's other revisions.

Files are not fetched until the owner asks, and a fetch needs no account. The daemon fetches files from the addresses the profile names, using the proxy the daemon was started with; a daemon started over a configuration document it cannot use makes no fetch. It follows at most 5 redirects. It times out after 30 seconds if it cannot connect to a server, or after 60 seconds if the server does not answer or does not send a chunk of the body. It refuses a file if its declared length exceeds the size the profile records or if it receives more bytes in the body than that size, and it refuses to begin when the disk has less room than the files need plus 256 MiB. Each file is written as `<file>.partial` and checked by the description process, which compares it with the size and digest in its own signed catalogue. The daemon never tells it what to accept. Once a file passes, it is renamed to `<file>`, and the marker is written once every file is in place. Description processes launched solely for a check do not load the model and exit after checking the file.

If a fetch is cancelled or fails, the partial and every file of the profile it had already put in place are removed, so nothing of a profile is kept unless all of it is. Only one fetch can run at a time, and turning off descriptions cancels an in-progress fetch.

The process checks each file again at every load. A file it finds changed ends the load as `assets`. That is no failure of inference: it starts no restart delay and counts toward no pause. The host marks the files as not held and removes the marker, and setup shows nothing fetched, so fetching again recovers it. Once the files are held, they are not fetched again.

## The processor

On x86-64, the description process needs a processor with the x86-64-v3 instruction sets that compiled code uses: SSE4.2, POPCNT, AVX, AVX2, BMI1, BMI2, FMA, F16C, LZCNT and MOVBE. llama.cpp compiles its CPU code for them when the process is built, and a processor without one stops the process with an illegal instruction the first time it loads a model. Intel Core processors since the Haswell generation (2013) and AMD processors since Zen (2017) have all ten. Older processors, some Intel Pentium and Celeron models, and virtual machines whose hypervisor does not pass the instructions through do not. Other targets, such as ARM64, do not have this limitation.

The build fixes the set and never reads it from the machine that compiles. `.cargo/config.toml` forces the llama.cpp options for the six sets that have one on and the wider ones off. The compilers add the other four themselves, so the host checks them too. `kr-describe-model` refuses to build when a `target-cpu` flag, or a target feature wider than the set, would replace it. `kr-describe` refuses to build when the build itself enables one of the ten, because the standard library then answers every question about it with yes. `kr_describe::processor` lists the ten, and a test holds the pins and the list equal.

The daemon asks the processor which of them it has before it selects a profile. On a processor that lacks one, no profile is selected and the description process is never started. A session shows the title it has from metadata, a pin or an earlier description. `description.setup` answers `offered: false` and names the missing instruction sets in `unavailable`, for example "this processor lacks AVX2 and BMI2, which the description process needs". `description.download` refuses and gives the same reason, and `kr doctor` reports descriptions as not applicable, names the missing sets and suggests giving a virtual machine a CPU type that passes them through. No setting changes this.

## Setup

`description.setup` answers what descriptions offer on this host before anything is fetched. It says whether the host can run a model at all, whether the owner has enabled descriptions, the profile, its exact size in bytes, the addresses a fetch would reach, how a fetch is going, whether it can be cancelled, and what state inference is in and why it is paused. It never says a hosted account is needed, because none is. It is a read, served on the local socket and to a paired device whose grant carries host management.

There are two writes that change the host, `description.configure` and `description.download`, and neither is served to a paired device: description settings are changed on the host itself, and a paired device reads them as the host reports them. `description.configure` turns descriptions on or off and allows or forbids inference on battery. The settings are stored in the host's configuration document, and they apply at once. Turning descriptions off cancels any work in flight, including a fetch of the model's files. It also ends the description process. `description.download` starts a fetch of the selected profile's files or cancels the one that runs. Each answers with what setup shows afterwards, so a client sees the fetch running, or the failure that ended it, without asking again.

`kr host descriptions` is the command line for all three. `kr doctor` says whether this host generates descriptions and, when it does not, what it is waiting for.

## The budgets

Section 22's defaults, which are what a qualification is measured against:

| Budget | Value |
| --- | --- |
| CPU threads | 4 |
| Requests in flight | 1 |
| Context | 4,096 tokens |
| Output | 128 tokens |
| Context debounce | 2 s |
| Minimum per-session cooldown | 30 s |
| Process memory ceiling | 4 GiB |
| Execution deadline, after dequeue | 30 s |

The deadline starts at dequeue. A model loads before any job leaves the queue, under a five-minute
deadline of its own, so a slow load costs the queue's wait and never a job's thirty seconds. The
cold start is reported on its own.

The prompt has a bound of its own, counted in the model's tokens. A job's prompt may be what the window leaves beside the answer's bound, 3,968 tokens, or what the deadline leaves for reading it, whichever is less. The deadline is the smaller. Take 1 s of fixed cost and 12.8 s for a full answer of 128 tokens out of 30 s and 16.2 s are left, and at 55 tokens a second a prompt may be 891 tokens. The figures come from the selected profile on a 32-core x86-64 server at four threads under a load average of 20 to 40, where prompts were read at 61 to 69 tokens a second and each answer token took 70 to 85 ms, so the budget assumes a slower machine on both counts.

The memory a resident model costs is accounted for item by item (weights, mapping overhead, the
key-value cache, other caches, batch buffers and the runtime's own allocations), because a 1.5 GiB
file is not a 1.5 GiB process. An owner may tighten the ceiling or the reserve, and never loosen
either.

## When inference runs, and when it does not

Before loading, the host checks that the model's cost plus a reserve of **at least the larger of 1
GiB or 20% of physical RAM** still fits in the memory it can see. A model that is already resident
is not free either: the key-value cache, the other caches and the batch buffers are built again for
every job, and that peak has to fit beside the reserve before the next job starts. If it does not,
the state is `resource_paused`, the reason is named, and the deterministic titles are unaffected.

- **Battery** pauses inference by default. A host that cannot read its own power source is treated
  as being on battery, because it has not been told otherwise. On Linux the kernel names each
  supply's type, and the host reads each type one way. A charger is mains when it is online: that is
  `Mains`, every `USB` kind, `BrickID` (Apple's) and `Wireless`. A `Battery` and a `UPS` are stores
  of charge, and a `UPS` that says it is online has not said the host is on mains. A host with no
  store of charge is on mains. One with a store of charge is on its battery when it lists a charger
  and none is online, and its source is unknown when it lists no charger at all, because a battery
  or a `UPS` alone does not say what the host runs from. A supply it will not describe, with no
  charger online, leaves the source unknown rather than mains, because that supply may be the
  battery: its type is missing, unreadable or empty, is the kernel's `Unknown` (a driver that was
  not told what its supply is), or is one this build has no name for. A battery that belongs to a
  peripheral (the kernel's scope `Device`, such as a wireless mouse or a phone on a cable) is not
  the host's power and is left out.
- **Thermal or memory pressure** pauses it even on mains. Heat is read from what each platform
  reports: the system's thermal pressure level on macOS, on Intel and on Apple silicon alike
  (nominal reads as cool, moderate as elevated, and heavy or beyond as critical; a level that is
  never posted reads as nominal), the passive limit of each thermal zone on Windows, and each
  thermal zone's temperature against the lowest trip point it declares on Linux. A platform that
  reports nothing leaves heat unread, and an unread signal does not pause. A zone a host lists and
  gives no usable reading of keeps the host from reading as cool, so its heat is unread unless
  another zone shows it, and the host does not pause for heat it does not know.
- When pressure clears, the host resumes on the next evaluation. Nothing is restarted: the queue
  keeps its positions, the sessions keep their titles, and no worker is touched.
- A host that cannot read a memory signal refuses to load rather than assuming the reserve holds.
- Turning descriptions off is one setting, and it stops admission and dispatch as well as unloading
  what is mapped.

The 4 GiB ceiling is the description process's, and it is checked against that process rather than
the profile's estimate. The daemon reads the process's resident set every second while it loads or
runs a job and ends it past the ceiling, and the process ends a job itself when it passes the
ceiling between tokens. A description whose job took the process past the ceiling stays published.
The process is ended after it, and inference pauses with `memory_pressure` until the next load may
happen. A job that held its process past the ceiling without ever finishing is ended by the daemon's
reading alone, publishes nothing, is not queued again, and pauses inference the same way. A job that
was already being stopped when the daemon ended its process for the ceiling, or whose session had
gone, ends as that made it instead: cancelled, or back in the queue with its place for a pause, to
run again once inference resumes and to fail if the ceiling ends it again with nothing stopping
it. A job the process itself ended at the ceiling between tokens fails whatever was stopping it. The
process's end pauses inference the same way in every case.

The first reading of a load or a job is due one reading period (one second) after it starts, and
each later one a period after the last, until the work answers. A process that passes the ceiling
while it works is therefore ended by the first reading taken after it did, and it can stay over the
ceiling for at most one period plus the time the daemon takes to run the turn that reads it, when
the platform gives the reading. A reading it does not give leaves the process alone until the next
one, and a platform that never gives one leaves only the process's own check, so on that platform
there is no bound. Nothing reads the process between jobs or while it checks a file. Where the
platform gives readings, the bound is in time and not in memory: the daemon does not bound how much
memory a process adds in that period. What keeps the growth small is the process's
own check between tokens, which looks at its resident set every eight tokens, and the admission of
a profile only when its itemised cost fits under the ceiling.

A case in `kr-describe-model` shows the sampler on the real process, with the real weights, on a
host that holds them. It sends the largest context the product admits to the description process
under the 4 GiB ceiling, so that the job is still running at the first reading, and reads the
process's resident set from outside until it is above the profile's itemised total. Then it sets
the owner's ceiling to that total, which still admits the profile. The sampler ends the process at
its next reading. The case takes that time from the driver's own schedule, checks that it is at most
one period after the change, and requires the first turn at or after it to end the process. Before
that turn it waits for the resident set to stand above the new ceiling, because a host under memory
pressure can take pages back from the process. The case gives up after one period, the wait between
its turns and a margin for a busy host, and that time decides nothing else. The job fails and is not
published or queued again, the process is gone, and the service reports `memory_pressure` and not a
pause at admission. The case does not show the shipped estimate to be right, and no reference figure
comes from it.

The service takes an owner's ceiling below 4 GiB and never one above it, and admits a profile only
when its itemised cost fits under whichever ceiling is in force. The owner writes the ceiling as a
number of bytes in the `description_budgets` member of the configuration document, and no command
sets it. A document that leaves it out or writes `null` takes the default, and a document that
holds a ceiling of 0 or above 4 GiB is refused whole when the host reads it. The process reports
`sampler` as the mechanism when it starts, on every platform.

On macOS and Linux no operating-system limit backs either figure: the daemon's reading and the
process's own check are the whole mechanism. On Windows the daemon also creates the process held,
puts it in a job object whose per-process limit on committed memory is the ceiling in force when the
process starts, and lets it run once that has been tried. A process the system took into the job
runs only behind the limit, so memory it commits as it starts is refused when it passes the limit.
The daemon counts the limit applied when the system reads it back as asked and does not say the
process is outside the job; a system that accepted the assignment and cannot answer the question of
membership leaves the limit in force and recording. When the limit is not applied, the process is
let run all the same. A start that fails or panics between creating the process and letting it run
ends and collects the process. The job also ends the process when the daemon lets go of it, so a
daemon that ends once the process is in the job leaves none that never ran either. One case remains:
a daemon that stops without unwinding in the few calls between the process's creation and its entry
into the job, or before it lets run a process the job did not take. The daemon may be killed from
outside, for instance, or ended by a fault or an abort on any of its threads; it leaves the process
behind. A commit past the limit is refused by the system. A runtime that cannot allocate ends, and
one that catches the failed allocation answers that its load or job failed and goes on. The daemon
asks the job when the process closes its end, when its frames stop short, and when it answers that a
load or a job failed. If the job recorded a refused commit, the daemon takes it that the process
ended for memory: the process is ended, inference pauses with `memory_pressure` as it does for a
reading past the ceiling, and the job is not retried, unless it was being stopped, which it ends
as. The answer of the load or the job in hand,
when it does not say that the load or the job failed, clears what the job recorded, so a refusal the
runtime got over does not count against a later end. The system posts the job's message inside the
refused call, so an answer written after that call finds it. But the message and the process's
frames reach the daemon by different routes, and nothing orders a refusal posted after the runtime
wrote an answer against the daemon's handling of that answer, so the daemon cannot tell it from a
refusal the runtime got over. Both are cleared when the daemon handles an answer that does not say
it failed, and the end that follows a refusal posted after such an answer was written and before the
daemon handled it reads as an ordinary end; a refusal posted after the daemon has handled the answer
stays recorded for the end it leads to. An answer for other work, a late or a repeated one, neither
clears nor uses it. Windows does not promise to deliver the job's message, so a refusal that was not
recorded reads as an ordinary end or an ordinary failure. On the build this was tried on (Windows
Server 2025, build 26100), a process that asked the system for memory four times, with nothing done
between the first two requests, a small commit kept for the third and given back for the fourth, was
refused all four and had only the first recorded. A later refusal may therefore leave no record, and
it reads as an ordinary failure. A failed job unloads the process and restarts inference, and the
next process may record a first refusal of its own. A failed load leaves the process in place with
no model, and the next load, after the restart delay, goes to it, so failures in a row can pause
inference as `inference_failed` and not as `memory_pressure`. The limit is on committed memory and
not on the resident set, so it does not count the weights a model maps for reading, and the daemon's
reading stays the measure of the resident set. A host that will not apply the limit says so on its
standard error and keeps the daemon's reading as the only ender.

CPU-only is two settings rather than one. Zero GPU layers keeps every layer's weights on the
processor; turning the library's *operation* offload off keeps the arithmetic there too, because the
scheduler would otherwise send a large enough matrix multiply to a registered backend even when its
weights are in host memory. Both are needed on Apple silicon, where the pinned binding compiles the
Metal backend in whether or not it is wanted: its manifest enables that feature for the target
rather than behind an option, so what makes this build CPU-only is the two settings rather than the
absence of the backend from the binary.

The description process runs in the background class each platform offers: its model thread on
Linux, and the whole process on macOS and Windows. It sets the class and reads it back from the
system, and what it reports when it starts is what the system holds, not what it asked for. A class
the system does not hold is reported as not applied, with the reason.

- **Linux:** the model thread takes `SCHED_BATCH`, niceness 19 and the idle I/O class. Threads it
  starts inherit all three. The model's files are read once, at load, and a resident model does no
  I/O after it, so the load is the only read the I/O class touches. The idle class serves a request
  after the requests of the other classes: the deadline scheduler (`mq-deadline`) serves an idle
  request once it has aged past a bound, ten seconds by default, and the budget fair queueing
  scheduler gives the idle class a bounded share. The best-effort class would not do, because
  under `mq-deadline` it has no levels and even its lowest level is the same as the owner's. A
  load that a busy disk delays past its deadline ends as a load that did not finish, and the
  session then shows the delayed or stale description that section 22 gives when demand exceeds
  capacity, so the cost falls on the description and not on the terminal. Under the `none`
  scheduler of most NVMe disks no I/O class has an effect: the class is kept and acts on nothing,
  so only the processor class lowers the model's share there. What the process reports is what the
  system holds, not that a disk obeys it.
- **macOS:** the whole process takes the darwin background policy (`setpriority` with
  `PRIO_DARWIN_PROCESS` and `PRIO_DARWIN_BG`) and the throttled disk policy, which delays its disk
  requests only while other processes' requests contend with them. The process reports the
  mechanism as `lowest_thread_priority`, the name this platform has always reported; on macOS it
  stands for the process's policy, which holds every thread at the lowest priority the scheduler
  gives, and not for the priority of one thread. The policy is read back from the kernel with
  `getpriority`. It is the process and not the model thread, because neither the lowest thread
  priority nor a quality-of-service class passes from a thread to the threads it starts, and the
  model runtime starts its compute threads from the thread that loads it. With the class on the
  model thread alone, `ps -M` showed that thread at priority 15 and the three decoding threads at
  the ordinary 31, each using 48 to 68 percent of a core. Under the process's policy the kernel
  holds every thread at the base priority 4, those that exist and those started later, and the
  control thread and the watchdog are in the class too.

  The policy has a price, and the deadline does not move for it. It runs the process at the
  lowest priority, which on Apple silicon Apple documents as running it on the efficiency cores
  (this guide did not measure that part). Measured with the real MiniCPM5-2B weights on one Mac,
  an M4 Pro (12 cores, macOS 26.6.2), that other work kept busy (load average 6 to 10, including
  builds that run in the same class), through the process's own pipes and with the same binary
  started with and without the class: a job of about 195 prompt tokens, four threads and an
  output limit of 128 tokens took 1.95 to 2.0 seconds in the ordinary class, and the load took 1.5
  to 2.3 seconds. In the background class 11 of 12 of the same jobs ended at the 30-second
  deadline, answered by the process itself at 30.1 to 30.8 seconds, and the twelfth took 29.2
  seconds (9.8 of them reading the prompt and 17.4 decoding). The load took about 7 seconds. An
  ordinary run came before each background run, so the weights were in the file cache, and what
  the throttled disk policy costs a cold read of them was not measured.

  The deadline stays the 30 seconds that section 22 fixes, and a job that misses it gives the
  delayed or stale description that section 22 prescribes when demand exceeds capacity, as on
  Linux and Windows. A miss is demand beyond what the host can serve, and the daemon does not
  treat it as a failure of the process:

  - At the job's deadline the daemon asks the process to stop the job. A process whose control
    thread says it has read the request is listening, and is given 30 seconds from the request
    to answer: twice the longest stop seen in the class (15 seconds), and a session's cooldown.
    The request is made at the deadline, or at the daemon's first look after it. The daemon reads
    a clock that counts the time a Mac sleeps and the process reads one that does not, so a
    daemon whose first look comes late after a sleep still gives the process that time from its
    request, and does not end it before it could answer. A sleep after the request still counts
    against the process: the first look after the wake ends a process whose answer has not
    arrived. The process holds one job at a time, so a stop that takes the whole bound delays
    the next job of every session by as much. The process's own watchdog gives a job whose stop
    it has read, a caller's cancellation included, 30 seconds after the deadline on its own
    clock, where other work is overdue two seconds after its deadline. The job answers as past
    its deadline, the model stays loaded, and no new load follows. A job cancelled before the
    process takes it in hand is held to the 30 seconds after its deadline as soon as it is in
    hand. The watchdog ends the process on a bound only if it still stands as the watchdog found
    it, so a stop that has given the job its bound by then is never missed; one that does so
    after the watchdog has decided to end the process comes too late, and the process ends as
    overdue. A process whose control thread has read neither the request nor a cancellation of
    the job is ended two seconds after the request, or two seconds after an earlier cancellation
    if that is sooner, and one that has read either and has not answered by the bound is ended
    then; each is a failure of inference. A cancellation of the job sent after the control
    thread has read the request to stop it is held to the same bound, and not to the two seconds
    a cancellation is given: that control thread has shown that it listens. The bound is about
    twice the longest stop seen, so a host busier than that one brings a stop to the bound.

    A job a caller cancelled before the service decided what it came to is never counted as a
    miss, whichever way it would have ended past its deadline. A pause the service has applied, a
    closed session, a change that made the description stale or a privacy fence on the session
    decides it when the process answers that it stopped, and then the job is no miss. When the
    daemon ends the process at the bound, or the process answers on its own that the deadline
    passed, the job ends past its deadline whatever else would have stopped it but a caller, and
    a job a pause had stopped is not queued again. A description that arrives after the deadline
    is a miss only when nothing else stopped the job: a pause that was applied, or descriptions
    turned off, put the job back in the queue, and a closed session, a change that made the
    description stale or a privacy fence reject it.
  - A job that misses its deadline makes the next job wait, one second after the first miss and
    twice as long after each one in a row, up to five minutes, until a description or a summary
    is published. A publication that the process made after passing its memory ceiling does not
    end it: the model is unloaded and inference pauses for memory instead.
    The cadence a client is shown does not count this wait. It does not by itself show the host
    as paused: `inference_failed` is for a process or a model that fails. No pause reason that
    exists names a busy host, so the wait shows only as the delayed description; a reason of its
    own waits for the next protocol cut.

  Measured on this Mac with the real weights, driven by the daemon's driver (the `inference` tests
  of `kr-describe-model`), while a build in the same class kept the machine busy, in two runs: the
  four largest contexts each ended at the deadline in both, and in the second the first job did too,
  and none of them ended the process or loaded the model again. The cases lasted 31 to 49 seconds,
  which includes a load and the waits between misses; the test's output gives no job time. From the
  first run's own times the longest job ran about 40 seconds and the others a fraction of a second
  past 30, so one job went past the old two-second grace, and the daemon, which would have ended the
  process there, did not. Before the stop was given time, the same cases on this Mac ended the
  process four times out of four in a run on a heavily loaded machine (load average 14) and two
  times out of four in one at load 6.5; each end but the last of the four was followed by a load of
  8.0 to 14.9 seconds, with no description published in the first of those runs. A cancellation was
  acknowledged in 5 ms and answered after 7.8 and 15 seconds. When the machine was not busy, the
  same cases published their descriptions in 9 to 22 seconds. No daemon in use was observed, and no
  measurement was taken on a Mac with its efficiency cores idle.

  The process's control thread and watchdog are in the class too, so the ends listed for Windows
  below can follow on a Mac whose efficiency cores stay busy for longer than a few seconds: a late
  acknowledgement of a cancellation, the watchdog's bound on one request, and a late `ready`. None
  of those three was seen in the runs above.

  A utility quality-of-service clamp gave 2.0 to 3.3 seconds in the first measurement, but only
  the process that starts the description process can set it, through an interface the system does
  not publish, so it is not used.
- **Windows:** the whole process takes the idle priority class and the very low I/O priority. It is
  the process and not the thread, because a thread that another thread starts begins at the normal
  priority, and the compute threads of the model runtime are started by the thread that loads it.
  Windows also keeps an I/O priority for each thread, and the thread that loads the model exists
  before the process's priority is set. On the Windows build this was tried on (Windows Server
  2025, build 26100), a thread that was waiting when the priority was lowered read the lowered
  value for itself, and this build does not rely on that: the process reports the I/O class as
  applied only when the system reads back very low for the process and for the model thread's own
  value.
  The idle class is served only when nothing else wants the processor, and the process's control
  thread and watchdog are in it too. When other work keeps every core busy for longer than a few
  seconds (Windows lifts a thread that has waited that long), the daemon can wait past its bound
  for the process to acknowledge a cancellation and ends a process that does not acknowledge in
  time, the process's own watchdog ends it when its control thread takes more than two seconds
  over one request, and the daemon ends it as silent at the start when its answer to the first
  message has not come within ten seconds of the start, a bound that the control thread's wait of
  up to five seconds for the model thread's report of its class takes from. Each of these ends
  a process that the daemon starts again after its restart delay, so a machine too busy to run
  the process gets fewer descriptions. When that wait ends first, the answer says the model
  thread did not report its class and keeps saying so for the life of the process, which reports
  less than the system holds and ends nothing. Windows also has a background
  mode for a process that lowers CPU, I/O and memory priority together, and this build does not
  use it. On Windows Server 2025 (build 26100) a process that enters it and writes 600 MB keeps a
  working set of 32 MB, with 683 MB committed, where a process with only the idle class, only the
  I/O priority or only the lowest memory priority keeps 694 MB. A model that must stay resident
  would fault its weights back in on every token, and the daemon's reading of the process would
  show 32 MB.
- **Other Unix systems:** the process asks for the lowest ordinary thread priority where the
  thread-priority library gives one, and reports a refusal where it does not. It sets no I/O class.

## The queue

At most one queued job per session. When a session changes again, the job's *content* is replaced
and its *position* is kept, so a session that changes every two seconds neither floods the queue
nor overtakes one that has been waiting longer.

Foreground and attention work goes first, but after at most three priority jobs the oldest waiting
ordinary job is served. That is the whole fairness bound, and it means a quiet session drains at one
in four however busy the host is.

The cadence is the measured service time multiplied by the number of eligible sessions, floored at
the thirty-second cooldown, and it is also when an ordinary session is described again: not before
the cadence has passed since its last job. So the cadence a client is shown is the one the queue
runs at, but for the wait after a job that passed its deadline, which the cadence does not count.
Foreground and attention work waits for the cooldown alone.

Thirty seconds is a *minimum*, not a promise: when demand exceeds
capacity, a client is shown how long its job has been queued, when it last succeeded, and whether
the description it is looking at is current, delayed or stale. There is no state that means
"probably current". A description is shown with the host's judgement of it, or as stale when the
host will not judge it. Until the host judges a new one, the session shows its metadata title.

Queue-wait and execution latency are published separately at 1, 5, 20 and 50 sessions. They answer
different questions: one is what fairness costs, the other is what the host costs. A single figure
would hide the difference.

Every attempt is measured once, however it ended: published, refused, past its deadline, cancelled,
or cut short when its process ended. Each one occupied the process, so each counts toward the
service time the cadence is worked out from and toward both latency figures. A host that measured
only its successes would report a cadence it cannot keep.

## What goes into a description

The context revision advances on meaningful changes only: the working directory, the foreground
application, the selected thread, the task intent and completion. It does not advance on tokens,
spinners or keystrokes. Changes inside the debounce window collapse into one revision, and the
window starts at the *first* pending change, so a long active turn still reaches a new revision
every couple of seconds instead of waiting for a quiet moment that never arrives.

A change that settles while the session's job is running moves the revision on, so that job's
result, which describes the session as it was, is refused as a changed context. The job is cancelled
at once rather than left to finish, and the new revision is described once the session's cooldown
has passed. A change still inside its debounce when the answer arrives refuses nothing: the answer
is judged at the revision in force, and the change settles after it.

A session is superseded at most once in a row. While the job after a superseded one runs, the
session's changes wait for it, and they settle as one revision the moment it ends. In a long active
turn that never stops changing, then, at least every other job runs to its end rather than being
refused for a change; what it publishes, when its output is valid and nothing else stops it, is at
most one job behind the session, and the revision catches up as soon as it lands. Without that, a
host whose jobs take longer than the debounce would refuse every job the turn produced.

A job whose session closes, or opens again, before it ends describes a session that has gone. It is
stopped, what it produced is refused, it is never queued again, and it leaves no mark on the session
there now, whatever that session's epoch, binding and revision happen to be. A session opened again
also drops the job it had waiting in the queue, which was built from the context it had, the
semantic events it had recorded, and the retry an earlier failure had used.

The input is bounded directory and repository metadata plus recent authorised semantic events.
Raw keystrokes, hidden input, environment values, file bodies and whole histories are excluded, and
there is no setting that admits them.

Project text (a repository name, a branch, an intent somebody typed) is carried as data. It goes
inside a delimited section of the prompt that is labelled as data, and the output is constrained by
a grammar, so an instruction inside a branch name cannot change the shape of the answer or the
status shown beside it. Project text that spells one of the model's control tokens, such as
`<|im_end|>` or `/no_think`, reaches the model as the characters it is made of, never as the token.
Project text can still mislead a model about what a session is doing, and nothing here claims
otherwise.

## What fits in the prompt

The daemon sends the process the parts of the prompt: the revision and cursor interval the answer repeats, the session's facts and its recent events. The process adds the fixed instruction, counts tokens with the model's own tokenizer and makes the prompt fit its bound. It always keeps the instruction and the two provenance lines. After those it keeps parts in this order: the task intent, the directory and the repository, then the newest event, then the branch, the thread and the application, then the other events, newest first. Each is kept whole while the prompt fits. The first one that does not fit is cut to a run of its codepoints that does, and nothing after it is kept. The oldest events go first, and the same context under the same bound gives the same prompt every time.

A prompt is trimmed only when its session is large. The benchmark's ordinary sessions are 180 to 250 tokens and are never trimmed. Its largest context, with every field and every event at its bound, is 708 tokens in Latin text and fits whole. The same context in Arabic text is 1,768 tokens, in Hebrew 2,152 and in emoji 5,164, and each is trimmed to 891 tokens or just under. Some scripts cost more tokens than others, so a session with long Arabic events can be trimmed where a Latin one is not.

No job can be too large for a profile. Verifying a profile refuses a context window that cannot hold the instruction byte for byte, two framing tokens and the output bound, because in a byte-level vocabulary a prompt is never more tokens than it is bytes. A process handed one that cannot fit ends that job as `too_large`. That counts as no failure of inference: nothing restarts, and the model stays loaded.

## What comes out

Grammar-constrained JSON with four fields: a `title` of at most 64 Unicode codepoints, an
`activity_text` of at most 160, the source cursor interval it covers and the context revision it was
produced at.

The grammar admits every character that validation accepts except the quote and the backslash, which a string cannot hold bare, and no character that validation refuses. Its character class lists the characters it admits and does not name the ones it leaves out. llama.cpp refuses a token that ends inside a letter when no character that letter could finish is listed, and a class that named the bidirectional controls would refuse every token ending in the first byte of an Arabic or a Persian letter, so the model could not copy text in those scripts.

Every result is validated again before it is published, because a grammar is a constraint on
generation rather than a guarantee about a process. It is judged against what is in force when it
arrives, not when its job was sent. A result is refused when it is malformed, when it carries a
field this build does not know, when a control character reaches a field, when either bound is
exceeded, when the session has closed or its epoch is wrong, when the context or the binding has
changed since the job was admitted, when the model has since been remapped, when privacy mode's
generation has moved, or when a person has pinned the name. A result that arrives after descriptions
were turned off is not published either; its job keeps its place in the queue. Nothing is tidied
into acceptability.

A refusal costs nothing: the session keeps the title it had.

A model can run out of output tokens before it closes the object. If that happens inside the activity text, or inside the fields that repeat the revision and cursor interval after it, the process ends the answer so that the whole of it, counted in tokens, is within the output bound. It keeps the title as written, cuts the activity text back to the last boundary between characters a person sees, never inside a combining sequence or an emoji sequence and never ending in white space, closes the string, and writes the revision and the cursor interval from the prompt. The activity line may then be shorter than the model meant it to be, and the answer is validated like any other. If the model runs out inside the title, or the title leaves no room for any activity text, or the model had begun to repeat a number that is not the prompt's, nothing is changed: the answer is refused, and the session keeps the title it had.

## Summaries of what changed

`visit.changed` answers what changed in a session since a person's last visit. The changes are the host's own record, derived from host events, and a client that never asks for more loses nothing. When `summarise` is set on the request, it also asks the host's model to write a summary of these changes.

The interval of a `summarise` request is fixed when the request is made, and always runs from the first cursor that the person has not yet acknowledged to the cursor that the session's changes have reached. Reading a page of changes and reading this interval are done together, so that the interval starts where the page does. The first cursor moves only when the person acknowledges the visit.

When the answer is sent, if the host has already written a summary for an interval starting at the same first cursor and ending at or before the head, it includes the most recent such summary alongside the changes (not within the changes themselves). This summary includes the interval it covers, the moments of its earliest and latest change, and the profile that wrote it. If the person asks again later, and a summary has been written by then, it will be included in that answer too. Asking again never restarts anything. If the most recent summary for this interval is younger than the cadence, it will not be written again. If it is older than this and ends short of the head, a new summary is written for the interval from the same first cursor to the head. It never summarises the tail alone, because the person has acknowledged nothing in between. The moments are the earliest and the latest of every change the log retains in the interval. The log holds changes in the order they were recorded, which is not always the order they happened in.

Writing a summary is a job (just like writing a description is), and is done by the same process that writes descriptions, admitted in the same way, and sessions have only one queue place for both kinds of job. If a request for one kind of job arrives while the other is waiting, it will be stored and become the session's next job, and will get the queue place when the first job is sent. If a request for the same kind of job arrives again, it will replace the one that's waiting, but be considered as old as the replaced one. Writing summaries are "priority" jobs, and so at most three of them can be ahead of a non-priority job (a description). If a summary is in progress and the session is changed again, the summary will not be stopped, because its result is of the interval it was asked for.

To write a summary, the host asks the process to write it using the most recent 64 changes in the interval. These changes are either taken from the host's own words for the change, or (if the change is from the session), read from the session's worker. No summary is asked for while the text of a change is absent for now and a later read may serve it. The text is absent for now when a closed session's journal cannot be brought forward yet, or its migration failed and the host still tries it (after ten tries the host finishes the session with gaps and stops waiting for its text), or privacy mode is on, or its cleanup of the closed session (the removal of what the session retained) is still owed. It is also absent for now when a live worker gives no answer within three seconds, its link ends first, or it cannot read its own journal; when the link the text was asked over no longer speaks for the session; and when the host follows a worker or a closure of the session and nothing serves its text at that moment. A summary written without that text would reach the head and never be written again, so the next read asks for it. A worker that answers is asked twice in one read, once for the page of changes and once for the summary. A worker that gave no usable answer to the page (no answer in time, a link that ended, or a refusal the next request may cure) is not asked again for the summary, so a silent worker costs the read one wait. A worker that stays silent leaves the interval without a summary until it answers. Text that no owner will ever serve does not hold a summary back. That covers a session closed over a worker this host could not account for, a journal that cannot be read, a worker that refuses the request in a way that repeats, and a session with no worker or closure that the host follows. The prompt also includes a count of how many earlier changes there are in the interval that are not included (because there are more than 64, or because the log doesn't remember them any more, or because the process has dropped the oldest it was given in order to fit the prompt within its limits). If this count is above zero, the instruction asks the model to say that the summary is of only the latest changes. The answer must be in a particular grammar, comprising a single summary of between 1 and 400 codepoints and a repeat of the interval. It will be validated and rejected for the same reasons as a description, except it cannot be rejected for being pinned or for moving the context revision.

The host keeps at most 8 summaries for each session, indexed by the session, interval, profile and privacy generation they were written under, and the oldest are removed first. These are only ever read under the profile the host selected and the generation in force. If privacy mode is enabled, the host will remove them all (as it does with generated descriptions), and won't answer with any while it is on.

A summary covers all the changes within its interval, and is written from them and from the session text they name. It is sent to the owner and to a paired device whose grant reaches every moment, as an owner's own device does, and to no device whose grant has a history bound, however early: the moments the log keeps are when the host observed each change, which does not date the text the change names, so a summary cannot be shown to stay inside a grant that begins after any of its sources. The daemon asks the host for no summary on behalf of a device whose grant has a bound.

On a local connection, a summary, and what a model wrote of a session in the answer to `session.describe`, leave the daemon only while the privacy state they were read under holds, so such an answer is checked before each write. If privacy mode has been turned on while the answer was held, and none of the answer has been written yet, the answer will be taken back and instead the same answer without the generated text will be written; for `visit.changed` that answer also carries none of the text read from the session's records. If the reader already has part of the answer, the answer will not be finished and the connection will be ended so that the reader has to ask again. An answer to a paired device is checked once, when the read ends, and privacy mode can be enabled between that check and the write.

## Pins

A pinned name is the one a person chose, and generated text never replaces one. Pins live in a small
store of their own beside the session journal, so they survive the session closing, the worker
exiting and the host restarting. Clearing a pin is an explicit action and the only thing that
removes one.

A pin is written through a connection of its own while descriptions are published through another,
so the store checks for a pin and writes a description in one statement. A pin that commits first
stops the write, and one that commits after it finds the description there and still wins, because
a pin is always shown first. A description stopped by a pin is not counted as a success.

The same store holds each generated description's provenance: which profile produced it, at which
revision, at which context revision, over which cursor interval and when.

## What voice context reads

Voice context carries what the daemon holds of a session. Each part has its own moment, because a grant's history bound is checked against the moment a thing was produced.

What a model wrote of a session is placed at the session's start, since it summarises the session from there. It is carried apart from the description and labelled as a local model's text, which may be wrong. A grant whose history begins after the session started is not shown it, and nothing says that it was held back. A grant with no lower bound reaches from its own start, and a session whose start is not known is shown none of it. Beside a pin the model's text is not read at all: the pinned name goes into the description instead.

The directory and the program the host observed carry the moment it observed them. That is the first time the host saw each one as it now stands. A page that repeats what the host holds moves nothing, and a change starts the moment again for that field alone. Until the host has observed a directory, the working directory is the one the session started in, stamped when it started, and the foreground is reported as unavailable.

The host cannot date what it finds on a new connection to a worker. A worker answers a new connection with the facts it kept from before, which were produced at a moment nothing in the host knows. A directory or program found that way is dated at the session's start, the earliest it can have been produced, so a grant whose history begins after the start is not shown it. The program counts as the active application only while its command runs: once the worker records how the command ended, it does not.

While privacy mode is on, nothing a model wrote and nothing the host observed is read. The host keeps each observation under the privacy generation it was captured under, so a read after privacy mode ends finds nothing from before it.

## Privacy mode

Privacy mode's generation is the environment's. The daemon takes the descriptions through the steps
below for every session it tracks at once, and each session's worker applies the generation to the
facts it records at its own moment, when it is told.

Enabling it records a generation, then, in order: raises the fence of every session's description
processing at once and cancels the job running for it, removes every generated description while
keeping the pins, and has the host forget what it holds in memory (its queue, its contexts and the
pages waiting for it), which takes back every queued job.

From the instant a session's fence goes up, its title comes from its pin or from deterministic
metadata (there is no window in which a generated title is still shown), and nothing more is
captured for it, so a change made while it was private cannot reach a job after privacy ends. A job
that was already running is counted as in flight, and the cleanup does not report complete until it
has finished or until a removal this host could not make has been made. Its answer, when it arrives,
is refused: publication happens under the same lock that raises the fence, re-checking the fence,
the cancellation token and the whole-job deadline inside it, so a fence raised from another thread
or a token that fired between generation and publication publishes nothing. The write itself goes
through the job's token, so a cancellation that arrives while the description is being written waits
for it and is told it was too late, rather than deleting the description an earlier, uncancelled job
left for that session. The job counts as running, and as in flight, until its outcome is complete,
the write included, so nobody is told a job is past cancelling before its description is in the
store.

Descriptions are produced, stored and shown on this host. None of them is uploaded, so there is no
copy elsewhere for privacy mode to offer a separate deletion of.

## The description process

The model runs in a process of its own, `kr-describe-inference`, one per execution environment. The
control daemon starts it as its own child the first time work is due, in the directory the daemon
names and with no environment beyond what the daemon gives it. The two talk over the child's
standard input and output, and when the daemon goes, the child's input ends, and it cancels its job
and exits. On Windows the job the child is put in also ends it when the daemon's last handle to the
job closes, so a process created held, which has not read its input, goes with the daemon, and a
running one may go before it has cancelled; the one window that leaves a process behind is
described with the memory limit.

They speak section 23's frame, a four-byte length and one KR-CBOR-1 object, through the protocol's
own codec. The daemon says hello, and the process answers with its build, its target, its start
identity and the background class it runs under; the daemon speaks only to a process of its own
release. After that the daemon sends a load, then jobs one at a time, and cancellations, and every
answer names the work it answers. An answer for work nobody is waiting for is dropped and counted.

The daemon holds the process to its bounds, and ends it outright when it breaks one:

| Bound | Limit |
| --- | --- |
| Answering hello | 10 s |
| A load | its own deadline of five minutes, and 2 s more |
| A job | its thirty seconds from dequeue, which is when the daemon asks the process to stop it; 2 s after that request, or 30 s after it for a process whose control thread has said it read the request or a cancellation of the job |
| Answering a cancellation | 2 s, unless the control thread has said it read the request to stop that job |
| The resident set, read every second during a load or a job | 4 GiB |

The process holds itself to them as well, so no end depends on the daemon alone. Its watchdog ends
it when its control thread has spent two seconds on one request (the wait at the first message for
the model thread's report of its class is not counted), which is a daemon that stopped
reading its answers, and when a load or a job runs two seconds past its deadline (a job whose stop it has read, 30 seconds). The daemon passes
its own start identity when it starts the process, and once a second the watchdog asks whether that
daemon is still running: a control thread stuck inside a read never sees its input end, and the
process still goes when its daemon does. The daemon reads its identity afresh for every start, and a
daemon that cannot read it starts no process at all; the load ends as failed and the next start
tries again after the restart delay. Before its first
load it takes the environment's lock, `describe-inference.lock` in the runtime directory, and keeps
it until it exits, so a process a replacement daemon starts loads nothing until the old one has
gone.

A process loads one model in its life. Unloading a model ends the process, whatever the reason: an
idle host, a pause, descriptions turned off, or a failure. The next load starts a new one.

The daemon starts the two threads that carry a process's frames before it starts the process, so a
thread the system will not create leaves no process behind; the load ends as failed, and the next
start waits out the restart delay. Once the process is running, anything that fails on the way to
the handshake kills it and collects it.

## The host in the daemon

The description service is owned by one of the threads in the control daemon. That thread also owns the process it drives and a store connection of its own. The rest of the daemon reaches that thread through a handle: the links to the workers hand it facts, the controller tells it when a session opens or closes, the owner's settings arrive as messages, and `session.describe` reads a snapshot the thread publishes after each turn. Nothing runs on a keystroke's path. A keystroke, a resize and a terminal query reach no fact, and facts reach the thread only as pages a worker chose to send.

Each session has a link. The control daemon opens a connection to the session's worker for descriptions, checks the worker, and keeps one request held there. The request asks for the facts past the revision the daemon has read, and the worker holds it for up to five minutes until something changes. The request includes the latest privacy generation number that the worker reported, so a worker whose privacy mode moved answers at once and the daemon never waits on a generation it has not been told. A link that fails is made again after a delay. The delay is doubled each time, starting from half a second and increasing up to five minutes. A worker from an older build refuses the role and is asked again, quietly, until it is replaced.

A page of facts is applied under privacy mode's admission at the generation it was captured under, and dropped when none admits it. A job is registered as in flight under the same admission. Either the job is sent before privacy mode is published, in which case the change finds it and cancels it, or the job is never sent. A result is published under the admission too. When privacy mode is enabled, the thread that enabled it raises the fence of each session and deletes the rows in the store at once. The memory the service holds, which is its queue, its contexts and the pages waiting for the host, is cleared by a purge the host answers within two seconds. A purge that takes longer is reported as unavailable, and privacy mode's change is not complete until it has finished. A host that does not run owes privacy mode nothing.

The host reads the memory, power and thermal conditions of the machine every ten seconds, on a thread of its own, because reading the state of the platform can start a program. A reading more than a minute old says nothing: every signal is then unqualified, and the policy pauses rather than trusting the last answer.

Power and heat come from the facility each platform documents. On macOS, power comes from `pmset -g ps` and heat from the system's thermal pressure level, which Intel and Apple silicon Macs both post: nominal reads as cool, moderate as elevated, and heavy or beyond as critical. A level that is never posted reads as nominal, because the system gives the same state for a name nobody posts as for a cool machine, so a Mac that never posts one reads as cool and not as unread. On Linux, power comes from the kernel's power-supply class and heat from each thermal zone against the lowest trip point it declares above zero, among its first eight. The reader does not read a trip point's type, so a zone that declares only a critical point is read against that point, and in a zone whose lowest trip point is a fan's step, the step reads as the zone's limit. A zone whose temperature cannot be read, as when the device it belongs to is down, or that has no trip point above zero to read it against, is a zone the host listed and gave no usable reading of, and is handled as on Windows below. On Windows, power comes from the system's power-status call, which puts a machine with no battery on mains, and heat from the passive limit of each thermal zone's performance counters, the share of the processors' top speed the platform allows because of heat. The worst zone that was read decides there. On both, a zone that was listed and gave no usable reading keeps the host from reading as nominal, so heat is unqualified unless another zone shows it, and a machine that lists no zone says nothing about heat. Unqualified heat does not pause. A platform with no reader says nothing about either: the policy treats that as battery for power and does not pause for heat.

The description process is a child of the control daemon. It is located next to the executable of the worker. It is started when work is first due.

## What a worker records

A description is built from facts the session itself produced, and each session's worker keeps them in one small record. The record holds:

- the last component of the directory the newest command ran in;
- the repository that directory is inside, and its branch;
- the program the newest command ran, and whether it succeeded or failed once it ended;
- the last prompt an agent in the session was given;
- the thread the agent selected;
- the eight most recent events, newest first.

Each field with text is truncated to 120 characters and stripped of control characters. Each time the record changes, its revision moves. The record also carries the privacy generation it was captured under.

Keystrokes, application outputs and query answers are never recorded. The record is captured only in the places where the worker already decides that something happened: a command block the shell integration reported, a prompt the worker admitted, an observation an admitted bridge sent. Those hooks are not called from the input, resize or query paths. The command line, and consequently its arguments, is never recorded. The program's name comes from the shell's own resolution of the command: the Zsh and Bash packages ask the worker before each command a line starts, and when the shell's search found a file, the name is the last part of the command as it was typed. A word the shell did not resolve to a file, such as a token pasted at the prompt, names no program, and neither does a shell that does not ask. The first command of a line that the shell resolved names the program for the whole line.

The repository is read from the nearest `.git` in the command's directory or above it. This is done on a thread of its own, so the hook that reported the command never waits for it. The walk stops after 64 directories, reads at most 4 KiB of `HEAD`, and opens only regular files, so a pipe named `.git` opens nothing. When a command ends, the worker reads the directory the shell is in from the operating system, which means a `cd` is described at the next prompt with nothing more typed.

While privacy mode is on, nothing is captured. Enabling it clears the record in the same step as every other subsystem's fence, and turning it off starts an empty record under the new generation.

## Lifecycle and failure

The model stays loaded while there is work and sessions to justify it, and a host with no sessions
at all unloads after fifteen minutes.

A load is cancelled when its reason goes: descriptions turned off, a pause, or no work left for it.
A job is cancelled when privacy mode fences its session, when its session closes or opens again,
when a change to the session settles, when a pause arrives, or when a caller cancels it, and a job
stopped for a pause keeps its place in the queue, unless the job ended past its deadline. A
cancellation and a passed deadline publish nothing.

A process that exits, breaks the wire or is ended for breaking a bound takes the model with it and
nothing else. The store, the pins, the provenance, every session and every deterministic title
survive. The job it was running is queued again once, with its aging position, unless the daemon
ended the process for passing its deadline or its memory ceiling, or the process exited or broke
the wire while the system had refused it memory, which the daemon reads as the ceiling; those end
the job past its deadline or failed (a process that ends itself for passing its deadline reads as
one that exited or broke the wire, and the job is queued again), and if the next process fails it
as well it is not retried, however many pauses come between. A job already being stopped when the
daemon ended the process for its memory ceiling or read its end as the ceiling, or whose session had
gone, ends as the stop or the session made it and not failed. A job a caller or
privacy mode cancelled is never queued again, even when its process ends before the cancellation is
answered, and even when a pause had already stopped it: a retry would run it under a new token that
nobody had cancelled. The service's handle on the running job is the one way to cancel it from
outside, and the job's token never leaves the service. The moment the service decides what a job
that did not finish comes to is the moment a cancellation stops counting, so a cancellation that
comes first is honoured, and one that comes after finds nothing running and says so. The next load
waits a second after the first failure, twice as long after each failure that follows, up to five
minutes, and a published description or summary resets the wait, unless the process passed its
memory ceiling to produce it: the delay that follows is the memory pressure's.

The runtime is a crate of its own, `kr-describe-model`, built on the description service in
`kr-describe`, which holds no model: a process that links the service alone, as the control daemon
does, has no inference library anywhere in its dependency graph.

## Measuring it

`scripts/bench-descriptions.sh` runs the real model against real weights, in the description process
the product ships. It downloads the selected profile's assets once into a cache on local storage,
and `kr-describe-bench` verifies every size and digest before it starts that process. The run is
pinned to four processors where the platform has `taskset` and held to the profile's four threads
elsewhere, states the hardware beside every figure, and reports:

- cold-start load time, as the service counts it from its request for the load to the answer, so
  that the start of the process, its handshake and its own check of the weights' digest are in it;
- the declared itemised resident cost beside the description process's measured resident set;
- queue-wait and execution latency at 1, 5, 20 and 50 sessions, separately;
- how many descriptions were produced, how many passed the deadline and how many were refused;
- the resource-paused case, driven on the same host that has just been publishing.

The last one is measured that way because section 22 forbids passing the active-contention case by
keeping inference switched off, so the pause is measured beside real production rather than instead
of it.

The benchmark drives that process the way the control daemon does. It starts `kr-describe-inference`
(the script passes the one it built, as `--inference`), links the verified weights where the daemon
places them, and runs the service through the daemon's own driver. The process puts itself in the
background class, as it does under the daemon, and the benchmark never does. The terminal workload
for the contention case runs in the benchmark's own process. On macOS and Windows the class is the
whole process's, so a workload in the model's process would run in the class with the model, and the
contention figure would be of a terminal at background priority beside a model at the same
priority. Start the benchmark outside the class: a process started under `taskpolicy -b` is in it,
and so is everything that process starts.

Each figure of the model's memory and processor use is of the description process alone, which
holds the runtime and the model and none of the harness, and each line says so. The benchmark reads
them from outside the process, no oftener than `sysinfo` computes processor use over. A first job
loads the model and is not recorded, so the passes run against a loaded model and the cold start is
reported apart; the load runs while the workload runs. After a job that misses its deadline the
service holds the next one back, and the benchmark waits for it as the daemon does, up to six
minutes, so one miss does not end a pass. The latencies are the service's own account of each job.
The workload's own processor use is read before the process starts. Whole-product RSS and CPU are
not measured here at all, because the controller, the workers and the shared services are not
running beside the two processes; the release matrix measures them.

A budget the run misses is named as a qualification target that was not met and the run exits
non-zero, after it has measured everything else it can still measure: a benchmark that stopped at
the first breach would answer one question by withholding the rest. A process the service ended for
its memory ceiling, or a model it unloaded for memory pressure, is named the same way, so a breach
the samples missed still counts. A host whose resource policy pauses inference before the model
loads ends the run at once with that reason, since nothing can be measured there.

`cargo test -p kr-describe` never downloads weights. It starts a stub description process, the same
serving code over a model that answers from the prompt, and drives it over real pipes, so the rules
(fairness, rejection, unloading, privacy) and the process's bounds are tested in seconds. `cargo
test -p kr-describe-model` runs the real process with the real weights where the benchmark's cache
holds them, including a job it is told to cancel, which the model has to stop itself, and says so
where it does not. On macOS it also starts the benchmark and reads from outside the kernel's
priority of every thread of the benchmark's process, where the terminal workload runs, and of the
description process it started. Neither can answer whether the text is any good, and
that is what the benchmark is for.

One real-weights case covers the memory ceiling on the real process. It sends the largest context
the product admits to the description process under the 4 GiB ceiling, reads the process's resident
set from outside until it is above the profile's itemised total, and then sets the owner's ceiling
to that total. The sampler ends the process at its next reading, which the case takes from the
driver's schedule. The case gives up after one period, the wait between its turns and a margin for
a busy host, and that time decides nothing else. The job fails with nothing published, and the
service reports memory pressure. The case shows the sampler's decision on the real process and does
not show the shipped estimate to be right. The figures it prints belong to the host it ran on, and
no reference figure comes from it.

## The qualification matrix

The matrix covers useful titles, unsupported claims, stability, grammar, multilingual names,
malicious project text, long active turns, rapid directory changes, cold start, memory, CPU
contention, cancellation, queue fairness and stale-result rejection, across the required host
architectures.

Each case names what stands behind it: a named test, on the targets the suite has been run on, or no
run at all, with its owner named (`scripts/bench-descriptions.sh`). Each also names what its
evidence does **not** cover, because a test against a deterministic runtime proves a rule and not
the model, the library or the machine. A case is never recorded as evidence on a target nothing has
run on, and the cases that need real weights stay outstanding until a benchmark run is recorded
against a commit and a target. `Matrix::gaps` is that list, and it is a method rather than a comment
so a report that prints the matrix prints the gaps with it. `kr-describe-bench --matrix` prints the
matrix and its gaps and exits with a failure while any case has nothing run behind it.

The smoke results reported on 13 September are preserved as reported. They have not been
reproduced, the scripts and raw outputs behind them were not supplied, and they qualify no profile
and no reference host.
