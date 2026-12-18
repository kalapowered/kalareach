# Running a plugin component

`docs/plugins/README.md` says what a package is and what its component may do. This is the other
side of the same contract: where a component actually runs, what bounds it, and what happens when it
misbehaves.

A component runs in `kr-plugin-host`, one process for each environment, started when a binding first
needs one. A worker never links the engine. It asks the control daemon for the process, registers a
binding with it and keeps its own ledger, so a component that traps costs its binding and nothing
else.

```text
kr-controller ──start job──▶ service manager ──▶ kr-plugin-host ──▶ component instance
      │                                               ▲
      └──rendezvous, descriptor─────────────────────── │
                                                       │
kr-worker ──register, deliver, call, unbind ───────────┘
```

## Why a separate process

A worker owns a shell, a pseudo-terminal, an approval ledger and a person's session. A component is
vendor code compiled from a catalogue. Putting the second inside the first would make a trap in
somebody's arithmetic a risk to somebody's work.

The split has these consequences:

- a plugin-host crash invalidates rich bindings and kills no worker;
- no request is lost, because requests live in the worker's broker and were never in the other
  process;
- a control-daemon restart does not interrupt a binding, because the host is its own job;
- an environment whose shells never use a component has no plugin process at all.

The last one is worth stating plainly: nothing here starts until an application that uses a component
has been matched. An idle shell costs no engine, no instance, no compiled cache and no threads.

## The engine

The engine is Wasmtime 48.0.12, pinned to that exact release. The pin is part of the compiled-code
cache key rather than a convenience: an artefact is filed under the release that compiled it, and a
release reads only its own.

`wasmtime-wasi` is not linked. The linker holds four interfaces, all from the SDK's WIT package:

| Interface | What it offers |
| --- | --- |
| `source-events` | the immutable bytes behind a handle this call was given, and their provenance |
| `upstream` | facts about the bound execution, and no function that sends |
| `attachments` | completed attachment handles, never bytes, never an upload |
| `document` | nodes from the closed union, bounded per call |

There is no filesystem, network, process, environment, clock or random import to grant, because
there is nothing to grant it from.

## The import check

Before a component is instantiated, its own type is inspected and every import is compared with that
list. An import outside it is refused with the import named, so a publisher sees which one:

```text
the component imports wasi:filesystem/types@0.2.9, which is not one of the four plugin host
interfaces; a component has no filesystem, network, process, environment, clock or random access
```

The check runs on the compiled component, not on the manifest. A manifest says what a publisher
declared; the component type says what the code asks for.

### Building a component that passes it

This is not a formality, because the default way to build a Rust component does not pass.
`cargo build --target wasm32-wasip2` against the standard library produces a component that imports
`wasi:cli/environment`, `wasi:cli/exit`, `wasi:io/streams`, `wasi:clocks/monotonic-clock` and
several more, whether or not a line of the source calls them: they come from the standard library's
own start-up and panic paths.

A component that imports only the contract is `no_std` with `alloc`, and supplies four things of its
own: a global allocator, a panic handler, `cabi_realloc` and `memcmp`. The test components under
`fixtures/plugins/components/` are built that way, and `fixtures/plugins/components/support/` is the
twenty lines that supply them.

## What each call may spend

Each call has two bounds, measuring different things.

| Export | Elapsed deadline | Instruction allowance |
| --- | --- | --- |
| `bind` | none of its own; runs under the 30 s setup deadline | the setup allowance |
| `observe` | 10 ms | 10 × the fuel rate |
| `prepare-action` | 10 ms | 10 × the fuel rate |
| `decode-request` | 50 ms | 50 × the fuel rate |
| `encode-response` | 50 ms | 50 × the fuel rate |
| `snapshot` | 100 ms | 100 × the fuel rate |
| `checkpoint` | 100 ms | 100 × the fuel rate |
| `restore` | 100 ms | 100 × the fuel rate |

The deadline is enforced with Wasmtime's epoch interruption. A thread advances the engine's epoch
once a millisecond while a call is in flight, and sleeps when none is, so a host serving idle shells
has no thread waking a thousand times a second on its behalf. The counter tracks **elapsed time**
rather than the number of times that thread woke up: each pass advances the epoch to where the
monotonic clock says it should be, so a thread the scheduler kept waiting makes a deadline fire late
by the length of its own delay and never by more.

The instruction allowance is enforced with fuel. **Fuel is a work bound, not a measurement of
processor time.** The two are not competitors: the deadline is what stops an ordinary call that is
taking too long, and fuel is the ceiling on how much work one call can ever do, which holds even
when a loaded machine delivers the epoch late. The figure is 100 million units per millisecond of
deadline, measured rather than guessed: at 2 million per millisecond fuel was stopping calls that
were inside their deadline, at 20 million the two bounds were close enough that which one fired
depended on how busy the machine was, and at 100 million the deadline is reliably first while the
ceiling is still about an order of magnitude away rather than unreachable.

The failure says which bound ran out, and a fuel exhaustion is never described as a duration. A host
that could not start the epoch thread at all refuses to run a deadlined call rather than running one
it cannot bound, and reports that as its own failure rather than the component's.

### Per instance

| Bound | Value |
| --- | --- |
| Linear memory, across every memory the instance has | 64 MiB |
| Output per call, across the document and the returned value | 1 MiB |
| Largest single document node | 1 MiB less 8 KiB |
| Cost of one node before its contents | 64 bytes |
| Document nodes per call | 4096 |
| Linear memories | 8 |
| Tables | 32, of at most 100 000 elements each and 400 000 between them |
| Core instances | 64 |

Two of those are worth spelling out, because a looser reading of each would leave the bound doing
nothing.

**Per instance, not per memory.** A component may create several linear memories. A limiter that
checked each one against 64 MiB would let eight of them reach half a gigabyte between them, so the
limiter tracks the total across the store and refuses the growth that would take the total past the
bound. Table elements are counted the same way.

**One output budget, not one per kind.** A call's output is its document nodes *and* the value it
returned. A checkpoint, an encoded response and a decoded projection are all bytes the host holds
and the protocol carries; a budget that covered only the document would bound the smaller half. A
node also costs a fixed 64 bytes before its strings are counted, because a component that emitted
millions of empty nodes would otherwise emit them for nothing.

A node is bounded below the call budget because a control frame is 1 MiB including its envelope, so
a node that fitted the budget exactly would be a node the protocol could not carry. A component with
more to say emits more nodes, which is what the node union is for, and a document of many nodes is
sent as however many frames it takes rather than as one frame that would be refused. The value a
call returns is bounded the same way: a checkpoint the runtime admitted is a checkpoint one frame
can deliver.

A refused allocation is recorded rather than only returned, so the failure can name the resource. A
component that asked for a gigabyte and one that divided by zero both arrive as traps, and without
the record they would produce the same disabled reason. A refusal is recorded only when this host's
bound was the reason: a module whose own declared maximum is smaller is refused by that maximum, and
saying "over its bound of 67108864" about it would be untrue.

## The observation queue

Each binding has one bounded queue, 4 MiB. Offering an event to it never waits and never runs a
component: the producer hands over the bytes and carries on, whatever the component is doing. That
is the structural form of section 11's rule that PTY draining, terminal-query responses and the
presentation queues never wait for an observation callback.

Overflow is explicit. The oldest observations are evicted, a gap naming how many events and bytes
went is reported, and the component is asked for a fresh snapshot before anything it emits is
trusted again.

An authoritative native request is never evicted to make room for anything. If one cannot be
admitted even after every ordinary observation has gone, the admission is refused instead: the
broker still holds the request and its proven native path, and what is unavailable is the rich
interpretation of it rather than the request. A dropped request would be a decision nobody made.

The worker has a lane of its own in front of this queue, with the same bound and the same rules, so
that the terminal's read loop and the gateway's reader never wait for the connection to the host
either. `What a worker observes`, below, describes it.

## What happens to a document nobody is reading

Three bounded queues stand between a component and a worker that has stopped reading, and none of
them grows: the binding's own event channel, the connection's notice queue in the host, and the
client's notice queue in the worker. Each drops presentation and keeps the rest.

A component must not be blocked because a socket is slow, and a reader that has stopped reading must
not be able to make either process grow without bound. So a full queue means the oldest documents go,
the loss is reported as a gap with no events named, and the component is asked to rebuild its view,
which is the same answer a lost observation gets.

A fault and a disabled notice are never dropped: those two are the ones a reader cannot infer from
anything else. What keeps that from being a hole in the bound is that their text is clipped where it
is built and a connection holds a bounded number of bindings, each of which faults a bounded number
of times before it is disabled. The binding's thread does wait for room to report one, and it waits
for two seconds and no longer; after that it disables the binding itself, which is what the notice it
could not deliver would have asked for.

The binding's own channel is bounded in places: 256 of them, of which the last eight are the
must-arrive events' and presentation may not take them. The two the service keeps (one in the host
per connection, one in the worker's client) are bounded in bytes, and that bound covers the record
of what has already been dropped as well as what is waiting. In those two, losses coalesce into one
record per registration of a binding, so a reader that stopped reading cannot be given a backlog of
gaps either, and a document is dropped whole: every piece of it that is waiting goes together, and
the pieces of it that have not arrived yet are dropped as they arrive, whether they were dropped to
make room or refused for want of it. Half a document would tell a reader it had a whole one. The
queue remembers which documents went until their last piece has been accounted for or until their
registration goes. That record is counted rather than measured: past 256 unfinished ones the
connection ends, because forgetting one would mean delivering the end of a document without its
beginning. A fault and a disabling are never dropped; if even those will not fit once every document
has gone, the connection is over, because a connection whose reliable news cannot be delivered is
not one worth keeping open.

A document the host's queue dropped is one the component is asked to draw again, and the ask goes to
the binding the lost document belonged to, not always the binding whose document made room for
another. A document the *worker's* queue dropped is reported to the worker as a gap; asking for a
fresh one is then the worker's, because only the worker knows whether it still wants that binding's
presentation.

A document the host withholds because privacy mode stands is not one a queue dropped for want of room,
and no gap is owed for it while it is withheld (see "Privacy mode at the host").

A notice names its binding and nothing else, and a worker can unbind an identifier and register it
again while the first registration's notices are still waiting. So the host's queue keeps, with each
notice and with each loss it records, the registration that produced it, and two registrations of
one identifier never share a record. Removing a binding takes out of the queue everything its
registration put there. The notice writer asks, while it holds the connection's writer, whether the
connection still stands behind the registration a notice came from, and writes nothing when it does
not. That covers a notice the writer had already taken off the queue. The report of a lost document
is checked a step earlier, before the writer is taken, because it also asks a component to draw
again, and it asks only the registration that suffered the loss. The host writes everything a
registration produced before it answers that registration's unbind, and nothing after, so the
worker's client empties its own queue of the binding's notices when it reads an answer that says a
binding was removed. It does so when it reads the answer, whether or not the caller that asked is
still waiting: a caller that gives up on an unbind after its request was written in full leaves the
host to carry it out, and a retry finds nothing to remove, while one that gives up before the
request was written sends nothing, and a retry finds the binding. That is exact for a worker,
which registers the identifier again only after the answer. A caller with a registration of the identifier under way when the unbind begins,
or one that starts one while it waits, could have the new registration's first notices written
before the answer, with nothing in a notice to tell them from the old ones, so its client keeps
what its queue holds. A registration is under way until the host has answered it, also when its
caller has stopped waiting. The wire does not say which registration wrote a notice, so at such an
overlap the client keeps the whole queue, the old registration's notices and loss records included,
until a later removal that nothing overlapped empties it, or the host refuses a registration while
the client counts none as live. A worker's next registration of the identifier is shown none of the
old one's.

A registration the host refuses may have written notices before it failed. The host takes what it
left in its own queue out, but the writer may have written a notice already, and the refusal is the
only word the client has that the registration it came from is gone. So the client empties its
queue of the identifier when it reads the refusal, unless it counts a registration of the
identifier as live or another registration of it is still waiting for its answer. It counts a
registration as live from the host's answer that it was registered, and counts none at the answer
to a removal that no registration overlapped, whatever that answer says, because the host holds
none then. After a removal that one overlapped it can count more than the host holds, which keeps
the queue until the next removal that nothing overlapped. When the connection ends the client drops
this account once the task that reads the connection has acted on the last answer it took: the
client refuses every request from then on and cannot be connected again.

A binding also holds a bounded number of unanswered calls. A caller whose deadline ran out has
stopped waiting, but its request is still on the binding's thread until that thread reaches it, and
the thread skips the ones whose callers have gone rather than spending a call's budget on an answer
nobody will read.

## Faults

Three faults within one minute disable the binding, with the reason a person reads.

A fault is a trap, an exhausted bound, a refused allocation, an attempt to emit past the output
budget, or a handle the call was not given. A component that returns `refused`, `unreadable`,
`not-permitted` or `exhausted` has *answered*: it read the input and declined, and that is never a
fault. Nor is a slow compilation, and nor is a caller's own deadline.

The window is measured on the machine's continuous clock, which counts a suspend. A laptop that
faults twice, sleeps for an hour and faults once more has faulted three times in an hour.

A trap is terminal for a component instance: the component model admits no further entry into one.
So a faulted instance is replaced from the component that is already compiled, `bind` runs again,
and the binding asks for a snapshot, because the replacement has no presentation state. That is what
makes the first two faults survivable rather than merely counted.

The replacement is told what the host holds *now*: the current binding revision, the current rights
and the attachments the draft holds, not the ones the binding was created with. It is bound to the
current revision too, because binding a replacement to a revision that has moved on would have it
presenting one execution's state against another's. And the snapshot comes before anything else is
delivered: the rest of an observation batch stops at the fault and resumes after the snapshot, so
nothing is interpreted against a document that no longer exists.

The snapshot obligation is a number rather than a flag. A snapshot that was already running when a
new gap appeared discharges the obligation it was asked for and not the new one, because it cannot
have seen what the new gap lost.

## Compilation

Compilation runs lazily, at binding preparation, on a background pool, under its own budget:

| Bound | Value |
| --- | --- |
| Largest component compiled | 16 MiB |
| Compilation budget | 30 s of the compiling thread's processor time |
| Concurrent compilations | 2 |
| Queued compilations | 8 |

A component past the size bound is refused before any work starts. A compile that has used more
than its budget of its own thread's processor time when it finishes has its result discarded and
reports the figure. A pool whose queue is full refuses the next request rather than starting a
hundred compiles.

No call deadline contains a compile. The two steps are separate in the API for that reason: a
component is compiled, and only then is an instance created and a call budget started. Instantiation
and `bind` run on the binding's own thread rather than a caller's, and the caller's own deadline
covers the whole preparation: the compile, the instantiation and `bind` together.

The work half of the budget is a threshold on accepting a result rather than a cap on the work.
Cranelift cannot be interrupted part way, so an over-budget compile has its result discarded and
reports the figure; what bounds the resources already spent is the size bound and the pool's fixed
threads and bounded queue.

The budget is counted in processor time and not on the clock. A pool thread runs at background
priority, so on a host that other work keeps busy it is off the processor for most of the time its
compile takes. A budget on the clock would refuse a component because the host was busy, the worker
would offer it again, and each offer would start the same compile over. A compile within its budget
is filed when it ends, even after the caller that asked for it stopped waiting, so the next offer
finds it. A caller's deadline stays on the clock, because a caller waits on the clock. Where a
platform does not say what a thread has used, the budget is held to the clock. Linux, Android and
Apple read the thread's CPU-time clock, and Windows reads its kernel and user time. The figure is
the compiling thread's alone, which is all of a compile's work because the engine is built without
Wasmtime's parallel compilation.

A request for a component that is already queued or being compiled waits for that compile and is
answered with its result, or with why there is none. The worker offers a component again after a
registration ran out its deadline, and on a busy host the compile that first offer started is still
going; a second compile of the same bytes would only share the processor time the first is getting.
The request takes no place in the queue and no thread, and it joins only a compile on the same
engine, into the same cache and under the same budget. As many requests as the queue holds may wait
for one compile; the next is refused as pressure, like a request for a full queue. A request that comes after a successful compile has ended finds its
result in the cache, when filing it succeeded; after a failed compile it compiles again.

Each pool thread lowers its own scheduling priority when it starts, through the platform's own
thread scheduling. What that means is the platform's answer, and a platform that declines is not a
failure, because the compile still runs off the hot path, which is the property the design is after.

## The compiled-code cache

Compiled machine code is filed under three things, all three necessary:

| Part | Why |
| --- | --- |
| the Wasm digest | different code compiles to different machine code |
| the engine's compatibility identity | a different engine expects a different artefact |
| the target | machine code for one instruction set is not machine code for another |

A component this process compiled or loaded once is kept in memory, up to thirty-two of them, so a
second binding of the same package neither compiles nor reads a file. For those, no question of
provenance arises at all. A component belongs to the engine that holds it and is served from memory
to that engine alone; an engine built the same way that asks for the same bytes loads the artefact
from disk instead.

For the rest, a serialised component is machine code. Reading one back is equivalent to loading a
shared library, and it is worth being exact about which question the manifest beside it answers.

**Which artefact is this?** The manifest answers that, and every answer is checked:

- the digest of the Wasm the caller is asking for, so an artefact filed under one component cannot
  be served for another;
- the engine's compatibility identity and the target, so an artefact another engine or another
  instruction set produced is refused rather than loaded and trusted;
- the artefact's own digest and length, checked against the bytes the host then hands to the
  engine: the same bytes, read once, not the file reopened afterwards;
- a marker saying a local compilation produced it, so an artefact that arrived any other way is a
  miss rather than a load.

**Could somebody put machine code here on purpose?** The manifest does not answer that, and no
manifest could: every field in it is one a writer of the directory could produce. What answers it is
the directory, which is the owner's own and nobody else's. A process that can write there runs as
this user and can replace the plugin host's own executable, so the cache is not where that boundary
is drawn and this host does not pretend otherwise.

What the checks do buy, on top of the directory, is that a *downloaded* artefact cannot become a
cache entry by accident or by being dropped in: a payload fetched from a catalogue has no manifest,
and one filed under a digest the caller did not verify is refused by name. Section 11's rule is that
a downloaded native-code cache is never deserialised as validated Wasm, and that is the rule these
checks keep.

An entry that fails any check is removed and the component is compiled again, because a refused
entry is a reason to recompile rather than a reason to refuse the binding.

## The service

One process for each environment, `kr-plugin-host`, started by the control daemon
through the same supervisor trait a worker is started through: a launchd job, a systemd transient
user service, or a detached process on a Unix host whose daemon found no service manager to use (on a
Mac, no graphical domain), or, on Windows, a
process the starter of the environment's scheduled task creates, in each case its own job outside
the daemon's kill tree.

The daemon starts it when a worker asks and not before. The request travels on the daemon's
rendezvous endpoint, after the hello a worker sends there, as a `PluginRuntimeWanted` frame naming
the session, and the answer is a `PluginRuntimeState`: running, or unavailable with a reason and how
long to leave before asking again. The daemon answers only the process it recorded for that
session, as the kernel names it now. A worker that sends the request before the daemon has recorded
it is told to ask again.

The daemon's holder for the runtime is idle, starting, running or failed. A request in idle first
looks at the descriptor a previous daemon published: a runtime that answers a challenge is kept,
one whose process has ended is retired, and one whose process is running and does not answer is
answered as unreachable for ten seconds. A descriptor whose content this build refuses (another
protocol, another environment, not a descriptor) is retired; one that cannot be read at all, a link
or a file another account could write, is left in place and answered as unreachable. Otherwise
the daemon starts one, every request that arrives meanwhile waits for that one attempt, and an
attempt that fails is answered from memory for ten seconds. At most five runtimes are started in
ten minutes. A runtime in running is judged by the kernel's account of its process, not by whether
a descriptor exists, and one the daemon did not start is adopted without a fence. Nothing here ends
a process: a runtime that has stopped answering stays until it ends.

### What proves which process is answering

There are four proofs, none of which substitutes for another:

| Proof | Who provides it | What it settles |
| --- | --- | --- |
| the owner-only runtime directory | the filesystem | another user cannot reach the socket |
| peer credentials | the kernel | the caller on the socket is this user |
| the rendezvous | the host, once at startup | this process is the one the launcher started |
| a verification challenge | the host, on demand | the process answering this endpoint is that one, now |

The host generates an Ed25519 keypair at startup and keeps the private half in memory for its whole
life. It is never written to disk, placed in an argument vector or put in an environment variable, so
nothing that is not that process can answer for it even with full access to the runtime directory.

The launcher records the process identity the service manager reported *before* the host connects,
and compares it with the connecting peer as the kernel names it, with what the claim says, and with
the boot this launcher is running in. A peer the kernel will not name is refused rather than taken on
the strength of a signature. Each launch also has a rendezvous address of its own, named after its
reservation, so a claim can never arrive on an address two launches meant.

The deadline covers receiving and checking the claim, publishing the descriptor and acknowledging
it, not merely accepting a connection. Publication is the one step a timer cannot interrupt: a
write, a flush and a rename finish whether or not anybody is still waiting. So it is fenced as well
as bounded. Each launch takes its environment's publication turn, holds it from the check to the
rename, and writes nothing if a later launch has taken it; a publication this launcher gave up on
therefore cannot replace the descriptor its successor published. A peer that connects and then says
nothing does not hold a startup open, and a refused claim does not end the wait: the launcher keeps
listening until its deadline and reports the last refusal if nothing better arrives.

One reservation is one host, and the launcher keeps it that way by holding the reservation's own
endpoint for as long as the host it started is running. A second claim reaches that and nothing
else: it is accepted, dropped without a word, and counted, so two processes claiming one reservation
is something a host can see rather than infer. Giving the fence up is what a launcher does when the
host is gone, and the address becomes available again for the next launch.

The host binds the endpoint workers will use *before* it reports itself and holds that listener until
it serves. A bind, a release and a second bind would let another launch win the endpoint between
them, and the descriptor the daemon published would then name the process that lost. The host also
waits to be told its claim was accepted before it serves anybody: a host answering workers before the
daemon had accepted it would be serving as a process the daemon might still refuse.

On success the launcher publishes an owner-only descriptor in the environment's runtime directory,
in `plugin-host-3.json`, the file `kr-plugin-host/3` names. A worker reads the descriptor,
challenges the process behind the endpoint, and talks to that process directly. Nothing in the
descriptor is acted on before the challenge: a filename and a process identifier are hints.

A host also serves `kr-plugin-host/4` on a second endpoint, `p4.sock`, bound beside the first. Once the host serves, the launcher asks it on that endpoint for a `hello` and a challenge. It publishes `plugin-host-4.json` after the first descriptor, and only when the hello names `kr-plugin-host/4`, describes the process that made the claim and states the build of a plugin host, and the answer to the challenge verifies with the key of the claim for that endpoint. The file records the build as well. A host that cannot bind the second endpoint, or does not answer on it in that way, serves `kr-plugin-host/3` only, and the start succeeds without the file. A worker that finds no descriptor of the fourth protocol, or one it cannot verify, speaks the third.

### What a worker sends

The wire carries KR-CBOR-1 objects in the host's own length-delimited frames, one closed union in
each direction. Every request carries a number the response echoes, because the host also sends
document nodes, gaps, faults and disabled notices as they happen: a frame with a `reply_to` is
somebody's answer, and a frame without one is news.

| Request | What it does |
| --- | --- |
| `hello` | opens the connection, names the protocol and says which later requests the host answers |
| `verify` | asks the host to sign a fresh challenge |
| `register_binding` | compile the component, instantiate it, call `bind` |
| `event` | offer one scoped source event to the binding's queue |
| `snapshot` | ask the component for a fresh document |
| `prepare_action` | ask the component to turn an invoked control into a proposed effect |
| `checkpoint` | take the component's own resumable state |
| `restore` | restore it |
| `unbind` | remove the binding and its instance |
| `health` | ask what the host is doing: live bindings, this connection's own and its bound, the compiled components the cache holds and what they cost, the notice bytes waiting and the documents dropped |
| `decode` | ask the component to interpret one native request the broker retained |
| `encode` | ask the component to encode a decision the broker validated as the bytes of a response |
| `revise_facts` | replace the facts the component reads about its binding's bound execution |
| `revise_attachments` | replace the attachments the component reads the current draft as holding |
| `privacy` | tell the host whether privacy mode stands for the worker this connection serves |

A binding belongs to the connection that registered it. Another connection that has the identifier
finds no binding, which is the same answer it would get for one nobody ever registered, and a
connection that ends takes its own bindings and nobody else's, once whatever it had running has
finished.

The host settles what a registration, an unbind or a call into a binding is about when it reads the
request, and not when the request's task runs. A registration is the connection's from that moment,
so an unbind that arrives before the host has read or compiled the component is about it: the host
answers that a binding existed, and refuses the registration when it gets further. An unbind
removes the registration the connection held under the identifier when the request was read, so a
second unbind of an identifier that was registered again in the meantime finds nothing and leaves
the new registration alone. The answer says that a binding existed to the request that ended the
registration, and to no other request about it. A call (`snapshot`, `prepare_action`, `checkpoint`,
`restore`, `decode`, `encode`) is about the live binding the connection stood behind under the
identifier when the request was read. One read after an unbind of that binding is refused as a call
on a binding the connection does not hold, and one read before it is never carried out in a
registration made after it. An `event`, a `revise_facts` and a `revise_attachments`, which the
reading task answers, are judged the same way: read after an unbind of the binding, each is refused
as a request about a binding the connection does not hold, although the runtime holds the
registration until its removal has run.

A document travels as its own frames, chunked so each fits one, and every piece names the document it
belongs to; only the last is marked as the last. That is how a reader knows which notices go together
and when it has all of them, and a document that cannot be delivered whole is dropped whole rather
than leaving a reader with pieces it cannot tell are incomplete. A response carries no nodes: it
names the document number the call drew instead, or nothing at all when the call drew nothing.

An observation is answered on the task that read it, because it enters no component: it is a queue
push. Everything that can enter a component runs in a task of its own, so reading the next request
never waits for the last one to finish. A connection holds up to sixteen such calls at once and up
to sixty-four bindings; past either, the next request is refused rather than queued.

`prepare-action`, `decode` and `encode` are the rich calls this protocol carries. Each is answered by
what the component returned, as plain data, or by the fault it declared. A worker sends
`prepare-action` the invocation's token (the actor, the grant record, which is empty for the local
owner, the binding revision, the action and the hash of the parameters a person saw) and the arguments
in the order the action declares them, and is given back the plan the component proposed. It sends
`decode` the native request as the broker retained it, with the provenance it recorded and the
identifier the upstream gave, and is given back the identifier the component says the request has, its
class for the method, a one-line summary, the decisions it says are offered and the nodes that
present the request. It sends `encode` the broker's own record of a pending request, the decision it
validated and, where it still holds it, the request's source event, and is given back the bytes of a
response with the identifier of the request the component says it answers. A component sends nothing
in any of the three: the answer is a value, and the host has no way to put it anywhere but in the
reply.

`revise_facts` and `revise_attachments` do not enter a component. They are answered when the host has
accepted them, on the task that read them, and a revision is what the binding's next call reads: one
no call has yet seen is replaced by a later one, and a call already inside the component does not see
it. The facts are the ones registration carries, and the plugin they name is the one the binding
serves. A worker is not required to send either; the facts a binding is registered with are the ones
its component reads until a revision replaces them.

`privacy` is answered on the reading task as well, once the host holds what it was told (see "Privacy
mode at the host").

A worker and a host speak one protocol, which the host names in its `hello` answer and in its
descriptor (`kr-plugin-host/3`; the request that prepares an action came with the second protocol,
and the third has the requests the second has and the five that decode, encode, revise a binding's
facts and attachments and tell the host about privacy mode). A host of another protocol is refused at
the handshake, by name, because a host ends the connection, and every binding on it, over a request
it does not know. A host serves each of its protocols on an endpoint of its own, and every connection
on an endpoint speaks that endpoint's protocol.

### What is fixed with a protocol

Every frame of `kr-plugin-host/3` is closed before its first release, because nothing records the
frames of a released host protocol other than its name, and a request, a response or a notice
variant, or a member added to a record of one, would meet a worker or a host of the release before
that adopted it: it ends the connection, and every binding on it, over a frame it cannot read. A
change to a frame, or to one of the rules a host reads a request under, would need a new protocol, and no
release can make one today: a retained level must record this release's protocol name ([the support
window](../releases/support-window.md)). One frame was added after the release: the start failure
frame, which a host that could not start sends in place of its claim, on the rendezvous connection
only, to the launcher that started it. A launcher of release `0.78.0+66f10e25ea2d` or later reads it
as the host's reason and ends its wait; an earlier launcher keeps it as a refusal and waits for its
own deadline. The rules are these.

- The reading task answers `hello`, `verify`, `event`, `health`, `revise_facts`, `revise_attachments`
  and `privacy` without entering a component. The other requests that name a binding run in a task of
  their own and take a place from the connection's sixteen. A connection holds sixty-four bindings,
  and a request past either bound is refused and not queued.
- The own deadline of a `decode` or an `encode` is from 1 to 30,000 ms. The event of either is at
  most the largest document node a frame carries, has the provenance `native_protocol` and carries
  the identifier the upstream gave: an event that is a scrape, names no request or names one by an
  identifier over its bound is refused before any component runs. An `encode` names a decision among
  the request's offered decisions (at most 16, of at most 256 bytes), and its event, where it has
  one, is the source of the request being answered, with the same handle and identifier. A
  request's method is at most 256 bytes, and an identifier at most 1,538 bytes in the form the
  broker records it in, which is the upstream's own JSON value with the quotes of a string.
- Facts have strings of at most 1 KiB, at most 64 held rights and the plugin identifier the binding
  was registered with, and the facts of a registration are held to the same bounds. A draft's
  attachments are at most 64, with an identifier and a media type of at most 256 bytes and a name of
  at most 1 KiB.
- An answer to `encode` that names another request than the one it was asked about is refused by the
  host. The identifier a `decode` names is not: the host holds no record of requests, and the worker
  checks it against the request it holds.
- A refusal is `Refused` and disables no binding. An event offered to a binding the runtime has
  disabled is refused as a disabled binding's, and the worker stops offering it anything.
- A frame, an answer and a document node each fit one frame of a mebibyte, the envelope included.

### One host for every level

A host process serves the protocols of the program that runs, and publishes under the names each
protocol has: `kr-plugin-host/3` uses `p3.sock` and `plugin-host-3.json`, and `kr-plugin-host/4` uses
`p4.sock` and `plugin-host-4.json`. This release and the release before both speak
`kr-plugin-host/3`, so both find a host under its names, and the control daemon holds one plugin
runtime for the workers of every level it speaks to. A worker asks the daemon for the
runtime, and the daemon answers the same way for a worker of either release.

- The daemon looks for `plugin-host-4.json` first and `plugin-host-3.json` second, adopts the same
  host through either, and removes the descriptor of the fourth protocol before the third's.
- When a host runs, the daemon adopts it. A host that a daemon of the other release started
  outlives an update and a rollback, because a host ends only with the login session, a restart of
  the machine or a crash.
- When none runs, which is the case after the host's crash and when a worker first needs a runtime
  after an update, the daemon starts the `kr-plugin-host` beside it, as a job of its own. It needs
  no release store, so a tree that is not installed in one starts a host in the same way. A host
  takes no hold on its release: after the store retires a release, a host that was started from it
  runs on from its open program.
- A host that survives an update or a rollback serves the sessions of both releases until it ends,
  so a change to the plugin host (a fix, its engine, its bounds or its component interface) reaches
  the sessions of the other release only after that.
- A host that a daemon or a rollback leaves behind stays until it ends, and costs memory only. An
  update or a rollback adopts the host that is still there.

The frames this release reads from or writes to a host that another release started are the claim
it presents to its launcher, the acknowledgement, the descriptor file, and the `hello` and `verify`
requests and their answers. They are recorded from the real program of the release before, under
`crates/kr-protocol/retained/<level>/plugin-host-frames.json`, and the protocol keeps no other
reader of an earlier version. A change to a released protocol would need a new name, which no release can make today (a
retained level must record this release's protocol name): a request, a response or notice variant,
or a member added to any record of it after a release exists would meet a host or a worker of that
release, which the level records by the protocol's name alone.

A component's bytes travel as a location rather than as a payload: a control frame is bounded at
1 MiB and a component may be sixteen times that. The worker sends the payload's path and the digest
it verified against the catalogue, and the host checks the file against that digest before compiling
anything. The path has to be inside the packages directory the host was started with; one outside it
is refused by name.

### What a worker observes

A worker offers a component the part of its session that the installation lets it see. Three things
have to hold: the binding's package ships a component, the binding holds the observation grant, and
the installation granted the stream. `broker.semantic_events` grants the connector's own upstream
frames and `terminal.stream` grants the terminal's output. The worker reads the grants for each
entry, so a stream the owner withdraws stops with the next entry. A component is offered nothing
before the worker has registered it and made it ready, and nothing once its rich capabilities are
disabled.

| Stream | Provenance | What the component is offered |
| --- | --- | --- |
| the connector's upstream frames | `native_protocol` | the bytes of a frame whose method the connector's table lists and does not class as credential or configuration access, to the bindings of the package whose table read the connection; a request the upstream is waiting on carries the identifier the upstream gave it |
| the terminal's output | `terminal_scrape` | each span as the owner's terminal receives it, in pieces of at most 256 KiB |

A frame whose method the table does not list is not offered, because nothing says it carries no
credential. The frames and replies of the native client, the broker's own record of what it read,
and process observation are not offered either.

The producers never call the runtime. The terminal's read loop and the gateway's reader push what
they have onto the worker's observation lane and carry on. The lane holds at most 4 MiB, counting the
entry being sent. An entry that does not fit pushes out the oldest ordinary entries until it does,
and the lane counts what it lost. A request the upstream is waiting on is never pushed out. If only
such requests remain, the new entry is refused and counted, and the broker still holds the request
in its ledger with its source frame.

One task of the link, the pump, takes entries in the order they were pushed. An upstream frame goes
as an `event` the pump waits to have answered, so the answer says whether the binding's queue took
it, and the wait is bounded by the client's five seconds. Terminal output goes as an `event` the pump
does not wait for: the client queues at most 256 of them and 4 MiB, a task of the client writes them,
and a full hand-off refuses the span at once. A runtime that does not answer is passed over for ten
seconds, then for twice as long after each failure up to two minutes, and each entry passed over is
counted. The two sources have no order between them, and each keeps the order it was pushed in.

Whatever a ready component does not get is a numbered loss: an entry the lane pushed out or refused,
one the pump passed over, one the host's queue refused. A request frame is the exception: the pump
asks the broker again before it offers one, and skips it, with no loss, when the request was
answered, taken by the native client, marked as sent, or left behind by its source while it waited.
What was pushed before a binding first became ready predates the binding's view and is not a loss.
What was pushed while the runtime was lost is counted for a binding that had been ready, and its
component is told when it starts again (see below); the worker owes the component no snapshot of
it. The pump offers a binding nothing while it owes the binding a snapshot, so a component is asked
for a fresh snapshot before anything later is handed to it. The snapshot waits, for up to a second,
until the client has written every event it was handed, an event being counted until its write is
over; if it has not, the binding is passed over and asked again after a wait that grows.
The snapshot request is then written after those events, and the runtime reads them in that order.
Whether the component has observed them when it answers is not claimed: the runtime queues an event
when it reads it, takes the queue in batches of sixteen and may answer a snapshot request between
two batches, so the snapshot is the view of what the component held when it ran, and each
observation after it draws the view again. The lane gives the pump what it lost together with the
entry it hands over, and what it lost is older than that entry, so the pump applies the loss, takes
the snapshot and then offers the entry. The lane loses ordinary entries before it loses a request
the upstream is waiting on, and refuses an entry larger than itself whatever waits, so something
lost after a request was pushed is newer than the request: each loss goes with the first entry newer
than it, or waits for one, and the request is offered before that loss is applied. A loss that
arrives while a snapshot runs has a number of its own and asks for another. A snapshot the component
answers or declines discharges its number. One that does not reach the component is asked for again
after a wait that doubles from one second to thirty.

The link keeps two more things. When a binding is registered again, after the runtime was replaced
for example, its component is a new instance with no state, unless the worker restores one it holds for the
binding (see "Replaying from a checkpoint" below). The worker takes a state from a component only
with the position it covers, because the state is opaque to the worker and a state of unknown
coverage cannot be made to hold exactly the requests the broker holds unresolved. The pump gives
the component, before anything else, each request the broker still holds as unanswered, once each,
in the order the broker recorded them. An approval's bytes
come from its decoder entry, which keeps the original whole, and any other request's from the frame
the broker retained; nothing is read from the terminal, the semantic log or a screen. A request is given
while it is pending, and while a rich answer holds it under a claim that nothing marks as sent,
since that claim can go back. A request that is answered, taken by the native client or by this
host, marked as sent, or recorded under an earlier generation is not given, and neither is one the
broker no longer holds the bytes of. A request given this way, or left out of it, is not offered again from the queue. A binding whose component decodes requests has the requests nobody decoded
queued to be decoded again when it is registered, up to the decode queue's own limit. A component
registered for the first time starts from the live point and is given nothing.

#### Replaying from a checkpoint

A host writes consumed positions only when every worker level its build retains speaks
`kr-plugin-host/4` (`replay_writer_open` in `kr-protocol`). Until then a worker that speaks the
fourth protocol asks for no position and keeps no window, and a worker on the third protocol is
as it was: a restarted component is rebuilt from the broker's requests, as above, and the words say
what was passed over. What follows is what a worker does on the fourth protocol to a host whose
writer is open.

The lane records what each ready binding would be offered, each entry under the handle it is
offered under: at most 64 upstream frames and 4 MiB of them, and at most 4 MiB of terminal output,
for one binding, and at most 8 MiB for the windows of all bindings together with the batch the
pump holds. When a budget is passed the oldest ordinary entry goes first, terminal output before an
upstream frame and a request the upstream waits on last. What the window does not hold is a hole,
which keeps the sequence numbers of the entries it covers: an entry that was evicted, that was too
large, that the lane lost or that was made or taken while privacy mode stood. An observation
that waits in the queue through a privacy change also leaves a hole, even if privacy mode is off
when the pump takes it. A binding keeps 64 holes; past that the two oldest of one source are
merged into one that covers both. The windows are dropped when the connection falls back to the
third protocol.

A binding that was offered something is asked for a checkpoint after two seconds without an offer,
and at least once a minute while offers go on, never while privacy mode stands. The worker holds the
state with the position it covers, which is the last upstream frame and the last piece of terminal
output the instance had consumed, and trims the window to that position. It holds at most 8 MiB of
state for all bindings, and none for a binding whose component was handed something made in privacy
mode.

When the runtime is lost and the binding registers again, the worker restores the state it holds
if it was taken from the same package and the same execution of its source, and if the window
holds every entry above the position with no hole. A new connection or a new registration does not
make the state stale. The pump then gives the component what the window holds above the position,
in the order the entries were produced, each piece by an `event` it waits to have answered, within
the room the host's queue reports. A request
that was answered since is not given. When the host reports that the instance consumed the last piece
sent, and the window holds nothing newer, the replay is done: the component's report says how many
upstream frames and pieces of terminal output were replayed and that the runtime confirmed it, and
the binding is offered what is pushed from then on.

A replay that does not hold ends at once, the binding is unbound and registered again as a new
instance, and the component is given the broker's requests as above. A replay does not hold when the
window lost or evicted an entry above the state, even one the replay had sent; when privacy mode
began or changed; when the host refused or dropped an event, or did not answer one; or when it has
not reported what was sent within five seconds and the time of one pass of sixteen events. The
report then says that the state could not be restored, or that it was restored and the replay was
cut short because events arrived faster than they could be sent, ended before it was confirmed or
was not confirmed by the runtime, and counts what was passed over as before. A connection that is lost
during a replay ends nothing: the state stays held, and the next registration restores it.

Every thirty seconds the link asks the runtime what it is doing. Two answers in a row that do not
come count as losing the runtime: the bindings are reported unavailable with the reason, and the link
asks the daemon for the runtime again. An event the client cannot write to the runtime within ten
seconds means the runtime has stopped reading, and the client's writer ends the connection, which
the link treats the same way.

A component's report carries how it was registered (compiled, with the time it took, or loaded from
the compiled-code cache), that it started again after the runtime was lost and what the worker gave
and passed over then, what it last missed, and its last fault, in the words the runtime gave. The
worker puts these words in the component's report, which it sends to the daemon with the admission
report; no screen shows the report yet. Of a restart it says, as counts and never as content, how many pending
requests the component was given and how many of those were already read as approvals, why any
could not be given, how many upstream frames and spans of terminal output the worker passed over
while the runtime was away (and how many bytes they held), how many observations the worker's queue dropped for
want of room, and how many requests were queued to be decoded again. A request the worker's queue
refused while the runtime was away is counted among the observations dropped, and is given from
the broker's records only if it is still unanswered and the baseline has room for it. The baseline
gives at most 64 requests and 4 MiB, and none too large for one event.

Privacy mode does not stop observation for live use. The runtime's words in a fault, and in the reason a component is disabled for, are withheld from the
report once privacy mode has been on at any time since the worker made the connection to the runtime
that carries them, and until it makes another. The connection decides it, not the notice: any
component on it may have been handed something while privacy mode stood, by an observation or an action, and its words can be made of what it was handed. So every notice about every
component on the connection is withheld, however many wait and however late each is read. A
connection made while privacy mode is on is withheld from its start, and so is one that a component
is handed something made in privacy mode on. The documents a component draws are read and dropped
by the worker, in privacy mode as at any other time, and the host does not send them in privacy mode
(see "Privacy mode at the host").

### Privacy mode at the host

The worker tells the host whether privacy mode stands, with a `privacy` request, and tells it again
each time that changes. It tells a new connection once, before it publishes the connection and before
it registers anything on it, so that the first document `bind` draws is judged by privacy mode as it
stands; after that one task of the link sends the changes, in the order they were made.

While the host holds that privacy mode stands on a connection, it writes no document notice on it,
and it sends the nodes that present a decoded request empty. A document is a component's drawing of
what it was handed, and in privacy mode no document crosses the boundary of the host's process or
waits in its queue for a reader that may not come. The host
answers a `privacy` request holding the connection's writer: it sets the flag, drops the documents
its queue holds and writes the answer, and its notice writer checks the flag holding the same writer
before it writes a document. So every document frame of a connection is before the answer in the
stream or is never written, whichever of the two tasks reached the writer first.

A document the host withholds is not one it lost for want of room, so nothing is owed for it while it
is withheld. A withheld piece of a document that is not its last is remembered as a dropped one is, so
that the rest of that document is dropped when it arrives after privacy mode has ended and a reader
is never given the end of a document it did not receive the start of. When privacy mode ends, one
loss of documents for each binding that had one withheld is reported as a gap, which tells a reader
that holds the start of a document that it lost the rest, and makes the host ask the component to
draw again. The component's drawing is then fresh and not a continuation.

What the host withholds is documents and presentation. A fault's detail, a disabling's reason, a decoded request's summary and decisions and a declared
fault's text still cross,
and the worker keeps none of them beyond what it uses: a summary is what a person is shown beside an
approval and is kept in the approvals ledger; the rest it withholds by the rules above, because it
has to for whatever was said before the host was told. The worker's state and the host's agree
eventually and not at one instant: a document drawn before the host has answered is as it was, read
and dropped by the worker, which keeps nothing.

## Where the broker fits

Nothing here decides whether an effect happens.

`prepare-action` returns a plan, `decode-request` returns a projection, and `encode-response`
returns bytes. In each case the broker then checks the actor, the grant, the binding revision and
the declared effect class, and claims and dispatches. Pending and dispatch state lives in the
worker's broker ledger, never in a component and never in the plugin host, which is why a
plugin-host crash cannot destroy an approval ledger.

A binding is the broker's, and it is made only from the plugin admissions the control daemon hands
the worker (`docs/plugins/catalogue.md`). What a binding may do is derived from the installation's
effective capabilities, never from what a caller describes: observation from
`broker.semantic_events`, `terminal.stream`, `terminal.transcript_tail` or `process.observe`;
upstream action from `upstream.action`; and the approval interpreter from `approval.decode`, with
the right to answer only where `approval.respond` is granted beside it. The decoding trust comes
from the admitted package's connector table, and the actions from its verified manifest's
declarations. A package with a component binds for its declarative parts, and the worker also
registers the component with the plugin runtime, as the component link of
`crates/kr-worker/src/plugin_runtime.rs` describes. The broker pins the component the admissions
named when the binding was made, so a binding that stays on a release after an upgrade registers
that release's component. The link reads which bindings want a component from the broker each time
round, registers those not yet registered, unbinds those that ended, were forgotten or lost their
rich capabilities, and reports where each component stands in the worker's report on its bindings:
pending, with the step it is at (asking the control daemon, connecting, registering), registered,
unavailable with the reason, or disabled. A binding the runtime refuses is offered again after half
a minute, and after twice that each time it is refused again, up to ten minutes. The link does not
reach the runtime before a wait the daemon asked for or a backoff has passed, however often the
broker's set changes meanwhile, except that a link nothing wants the runtime of any more forgets
the wait, and the next binding that wants a component asks at once; the daemon's bound on starts
is what holds a runtime that keeps ending. The host asks a component to write the answer to a
request the component read, and answers a request the connector's table read from the table, so a
package that ships a component and does not decode is never asked to encode; the worker's report on
its admissions names no part of a component as unused.

### An action a component prepares

An action whose implementation is `component` runs in two passes, so that the call to another
process never happens inside the boundary that revalidates an action and writes its dispatch marker.

How far the plan reaches is the connector table's. The host writes a plan only as an operation the
table spells, which today is a cancellation (`operations.turn_cancel`): an action declared as a
prompt, an attachment or a method of its own is refused as `UNSUPPORTED_CAPABILITY` before the
marker, a plan for another operation than the declared one is refused as `INVALID_ARGUMENT`, a
package's action is refused on a Claude Code channel, and only one connector table in the bundled
generation declares operations, the Codex 0.4.0 table (`prompt_submit`, `turn_steer` and
`turn_cancel`), so each other bundled cancellation action is refused as
`UNSUPPORTED_CAPABILITY` ([Agent methods](../host/README.md#agent-methods)).

1. The first pass is the admission. The request goes through everything any mutation goes through
   up to the receipt's `accepted` state: the envelope, the action window, the limits, the rights of
   the action's class, and the arguments read against the parameters the action declares. It also
   needs the binding's component to be registered with the runtime. The receipt then stays
   `accepted` while the component is asked. A repeat of the
   request is answered with that receipt, a cancellation rejects it, a revocation fences it, and the
   worker's outstanding-action limit counts it.
2. The component is asked outside every lock of the worker, on a task of its own, bounded by the
   action's accepted deadline and a few seconds. The connection goes on serving the same client
   meanwhile. A component that declines with a fault rejects the action with `INVALID_ARGUMENT`.
   A component that is still being registered, a runtime that is gone, a component that traps and a
   component that does not answer in time reject it with `RESOURCE_UNAVAILABLE`: a new request, with
   a new action identifier, can succeed (a component that keeps trapping is disabled by the runtime,
   and then the code is `UNSUPPORTED_CAPABILITY`). A repeat with the same identifier is answered
   with the rejected receipt.
3. The second pass is the ordinary pipeline with the plan in hand. It takes the dispatch barrier and
   the session, checks the authority the connection holds, and then reads the receipt: an action
   that was cancelled or fenced is answered with the receipt it has. Then it checks the authority
   revision the daemon validated the action under and the action's deadline. Only then are the
   binding, the declaration and the grant checked again, the invocation admitted, a token issued and
   spent, and the plan validated against it. A package that registered the action again while it
   was prepared has declared a different action, and the plan prepared for the first is carried by
   no route of the second. A plan the broker refuses rejects the receipt: nothing was dispatched,
   so it is `rejected` and not `refused` or `unknown`. A plan it accepts is the permit the dispatch
   marker precedes, and the receipt then follows the upstream's answer as any operation's does.

The component is asked after the request is accepted, so an action it prepares can reach the
upstream after a request the same client sent later. A client that needs the order waits for the
action's answer before it sends the next request. The arguments of every action that a component
prepares or that answers a pending request are read against its declared parameters; the arguments
of an action the host carries out itself by answering with its receipt, which is what a `presentation` action is, are read by no one.

What the component proposes is a proposal. The worker builds the effect it validates from the
invocation and the declaration, never from the component's words: the plan must be for the action
invoked, of the class the declaration implies, with the arguments the component was given, and its
operation must be the one the action declared. A plan that fills in fields of a routed method, or
names a method other than the one the action goes out as, is refused by name, because what leaves
is the invocation's own validated arguments. A component is therefore a veto, and a chooser of the
one operation its action declared.

The broker lives in `crates/kr-worker/src/broker`. Its way to a component is the plugin host,
through the client in `crates/kr-plugin-service`: register a binding, offer events to its queue,
make a call, ask for a snapshot, unbind. `docs/host/README.md` has its whole contract; from this side
the order is what counts:

1. The broker records the opaque native request **before** it forwards it, and forwards it whether
   or not any component is healthy.
2. A component's `decode-request` returns a proposal. Which decoder reads a request is decided once it
   is recorded and forwarded, and never before: the connector's table interprets it at once when no
   binding of the package whose table the connection reads, trusted to decode the method, ships a
   component; when one does, the component decodes it and the table does not. A package that ships a
   component and relies on its table for approvals therefore has opaque approvals unless its
   component decodes, so a component that only draws must still return the request's identifier, the
   table's decisions and no summary. The choice reads no component's state. The request is queued, at
   most thirty-two for all bindings and eight for one, and a task of the link asks the components, at
   most four at once and one for a binding. A request whose component is being registered waits for
   it, which a session's first approval does when the component has to be compiled; one whose
   component is unavailable, disabled or gone, and one the queue could not take, stays recorded and
   opaque for the terminal to answer, and is not decoded later if the component registers later. The
   terminal's own answer waits for none of this.
   What comes back is believed no further than the broker can check. The identifier must be the
   request's own, every decision must be one the connector's table maps for it and none twice, the
   decisions carry the table's labels and never the component's, and the summary is carried whole or
   the proposal is refused, since a shortened sentence can say something the component did not. The
   component's class for the method and the nodes it presents the request with are carried and
   unused: the table classifies a method, and a person answers an approval and not a component's
   drawing of one. The broker then checks the binding's approval-interpreter grant, the
   decoding-trust record that names *this* package at *this* digest, the method that record covers,
   the projection's schema version and decision count, that the request is still pending (a native
   answer given while the component decoded wins), the source frame's generation, and that this
   source event has not already produced an interpretation. Only then does the request become
   something a person can answer, with the decoder's package and the request's bytes in the ledger and
   the component's summary, which an invitation to share the approval shows as what it asks, in place
   of the request.
   A component that faults, runs out its deadline, declines or answers what it was not asked leaves
   the request as it was, and the binding's report counts it by kind and never in the component's
   words.
3. A component's `encode-response` returns bytes. The broker rechecks the resource's own state and
   deadline, the instance, the source generation and the decoder's right to answer, checks the
   decision against the ones the request actually offered, commits the dispatch marker, and only
   then may the answer go.

The encode step is joined up for a request a component read. The answer a person gives to it, by
`agent.approval.respond` or by the package's answering action, is in two passes, as the preparation
of an action is. The first checks what can be checked before the component is asked (the resource,
the caller's grant, the decoder's trust, the binding's revision, the decision against the ones the
request offered and the deadline) and returns the broker's own record of the request. The component
is then asked outside the broker's lock and outside the session's boundary, with the receipt still
`accepted`. The second pass hands its bytes back, and the broker checks everything again under its
lock, adopts the bytes only if they are an answer to the request, claims the resource and reserves
its one transmission there. A native answer given while the component worked has resolved the
request, and the caller is told `QUESTION_RESOLVED`.

The bytes are data. They are adopted only if they are one JSON object within the frame bound that
names no member twice and no method, carry the table's result member and not its error member, hold
no line break where the connection's framing forbids one, and carry at the table's response
identifier member the request's own identifier as a JSON value of the same type: `"11"` is not `11`.
The bytes that pass are the bytes written. The table does not stand in for a component that fails,
runs out its deadline, declines, or returns bytes the broker refuses: that answer is not written,
the receipt is rejected and not refused, the terminal can still answer, and the binding's report
counts the answers not written by kind and never in the component's words. The third fault within a
minute disables the binding, as for any call, though a fault the component declares itself is not
counted. The request's privacy state is kept with it, so the
runtime's words stay withheld when a component is handed it again to encode it, whatever privacy mode is by then. A bridge
channel's answer is the host's, written from the validated decision, whoever read the request.

A component that is faulted, disabled or slow changes none of step 1. That is the whole of the
separation: rich meaning is a thing the broker asks for, and the native path does not wait for the
answer.

Offering an event never waits at all. Every call carries the caller's own deadline and returns when
it runs out, so nothing on the terminal path can end up behind a component. `unbind` is the one that
blocks: it waits for the binding's thread so that a caller knows the instance has stopped before it
drops what the instance was using, and the wait is bounded because the call the thread is finishing
is bounded. The plugin host runs it off its executor for that reason.

Dropping the *last* handle signals the thread rather than waiting for it, which is what makes a
handle safe to drop anywhere. Dropping one a caller holds stops nothing on its own: the runtime
holds a handle of its own until the binding is unbound or its owner goes, and only the last one to
go signals the thread.

### An action that offers an attachment

No connector installed from a package carries this offer today: the host's frame for it is kept
until a connector table can spell an attachment, and a package's table is compiled to a closed table
that lists only what it spells. What follows describes the offer as the worker prepares it.

An action that offers an attachment from a draft is a component action that also names a draft. The
action's package must declare that it offers attachments by uploading them to the upstream. That's
the only way a worker can offer an attachment. The action must declare exactly one parameter of kind
`attachment_handle`, which will be the identifier of the transfer. Since the worker needs to read
the draft from the control daemon, there are two more possible refusals before it asks the component
to handle the action. The worker must have a daemon to ask, and a place must be free for the report
of the offer, because it keeps at most 256 reports waiting for the daemon.

The preparation runs in a fixed order: read, ask, compare, claim.

1. The worker reads what the draft holds and checks it against the package's declaration. The draft
   is for this application instance, the attachment is bound to it, and its size, media type (exact,
   or by a `type/*` family) and destination are what the package declares. What the control daemon
   owns it decides when it claims the binding: that the draft is open, that the binding is
   `recorded` and is a typed submission, and that the draft holds no more attachments than the
   package accepts.
2. The component is asked for its plan.
3. The plan is compared with the invocation: it must offer the attachment that the invocation names,
   and no other.
4. The worker reads the action's receipt again. An action that was cancelled or fenced in the
   meantime claims nothing.
5. The worker claims the binding, at the attempt step 1 read, so that a binding bound again since
   is refused. This is the last thing it does, so that it doesn't claim the binding until it has
   done everything else that might refuse the action.

One bound covers all of it, from the read of the draft to the claim: five seconds, or the action's
accepted deadline if that is sooner.

From the point that it claims the binding, the worker is responsible for reporting the result of the
action to the daemon, regardless of how the action ends. If the upstream acknowledges the request,
the worker reports `accepted_by_agent`, with the upstream request and turn as evidence. If the
upstream refuses the request, or the action is rejected after the claim, it reports `failed`. If the
action reaches the dispatch marker without ever being answered, it reports `unknown`, and a later
offer of the same attachment from the same draft names the earlier action it supersedes, as any
action on a subject with an uncertain outcome does. A claim that the daemon was asked for and did
not answer is settled by a report that the offer failed, made once the claim's deadline has passed,
because until then the daemon may still commit it. The worker keeps these reports in memory until it
can deliver them, and uses a task to keep asking the daemon until it either records the report or
refuses it. A worker that ends first is a closed session, and the closure fails every offer in
flight, so nothing needs to survive the worker.

An attachment to an upstream is referenced by a worker both via its identifiers and the grant which
gives access to the attachment file. It is never referenced by its name. The grant's path ends in
the transfer's identifier in hexadecimal and, at most, one extension from a closed list that the
storage keeps. For instance, an uploaded file `shot.PNG` is staged with the extension `.png`, a file
`page.html` is staged with the extension `.html`, but a file `tool.exe`, a file `shot.png.exe` or a
file without an extension keeps none. As a consequence, a name with spaces, quotes or non-ASCII
letters, one that looks like a relative path, a WSL path or a Windows drive path, reaches the
upstream as none of those. Also note that there is no check whatsoever that the extension matches
the media type declared by the uploader, which means that if the receiving party needs to ensure
that the media type is correct, it needs to read the file.

The request names the attachment in these members of its parameters:

| Member | Holds |
| --- | --- |
| `attachment.transfer_id` | the transfer's identifier |
| `attachment.media_type` | the media type the upload declared |
| `attachment.byte_len` | the exact size of the file, in bytes, as a JSON number |
| `attachment.content_digest` | the SHA-256 digest of the file's bytes, as unpadded base64url |
| `attachment.read_grant.path` | the path on the environment's host that the grant lets the receiver read |
| `attachment.read_grant.expires_at_ms` | when the grant expires, as a JSON number of UTC milliseconds since the Unix epoch |
| `attachment.read_grant.environment_id` | the environment the grant is valid in |

A receiver of such a request is expected to open the path, confirm that the file there has the
stated size and digest, and only then acknowledge the request. There is no way for the host to know
if the receiver does this. A receiver that finds the file is not what the request says refuses with
the invalid-parameters error (-32602), and the offer then fails with the draft and the upload kept
for a retry. The same holds for the other reserved errors that say a request was not acted on: parse
error (-32700), invalid request (-32600) and method not found (-32601). The worker records any other
error from the upstream as an unknown outcome, because such an error does not prove that nothing
happened, so the next offer of the attachment names the action it supersedes.

`accepted_by_agent` therefore records that the receiver of this typed request acknowledged it after
the file named by the grant was available to it. It does not record that the agent used or
understood the file. How the path becomes something a particular vendor's agent understands is the
connector's contract with its bridge, and this host does not define it.

## The generation that ships with the host

A fresh installation has no repository and may have no network. It still has to recognise an
application, present it and activate a package.
The host is built with a single signed catalogue generation. The generation, its metadata, its
index and its packages form a bundle in the host. The default bundle in `bundled-plugins/`
contains 9 packages and its lock file is `bundled-plugins.lock`. Building the controller with
`tester-trust` causes only two agent packages, Claude Code and Codex, to be embedded in the
controller from `bundled-plugins-tester/`. The lock file is `bundled-plugins-tester.lock`.

The lock is the evidence beside the bytes. It carries the digest and exact length of every metadata
file, of the index and of every manifest and payload, the SDK and WIT ranges each manifest declares,
the highest trust root the generation ships, and the repository, commit, generation and tree address
the copy was made from. The bundle holds every root from version 1 to the highest, and
`metadata/root.json` is the same bytes as the highest, so a host that adopted an earlier root can
follow the chain. Targets keep their plain names, because the root says the generation does not name
them by digest.

The default build requires `bundled_files.rs` and `seed_trust.rs` in
`crates/kr-plugin-catalogue/src/`. `bundled_files.rs` lists each file with `include_bytes!`, and
`seed_trust.rs` holds the root key identifiers a build trusts and the official repository's
addresses. `scripts/sync-bundled-plugins.sh` generates both files. It generates
`bundled_files_tester.rs` and `seed_trust_tester.rs` for the tester bundle. Use `--verify` for the
default bundle and `--verify --flavour tester` for the tester bundle to verify these generated
files.

The two checks happen at different times, on purpose. Making the copy checks the whole TUF chain,
with expiry enforced, through the catalogue tool the plugin repository publishes: root, timestamp,
snapshot, targets, and every target's digest and length. Using the copy checks every byte against
the digest and length the lock names, in `SeedBundle`, when the host reads the bundle in. A host
with no repository cannot re-run a chain against a network it has not got, so what it can do is
recompute the digest of every byte it is about to use and refuse anything that is not what the lock
names. A bundle whose files do not match its lock is not a bundle: a byte changed after the lock, a
file the lock does not name, a root missing from the chain and a manifest that disagrees with its
lock are each refused, and nothing is seeded from it.

### Seeding

At each start a release controller will attempt to seed the catalogue with the bundle before
binding any local endpoints. A build with debug assertions enabled will also trust the development
keys which can be derived by anyone. Such a build will only attempt to seed the catalogue when
invoked with the `--seed` option.
A request that arrives sooner on the network endpoint
waits for the catalogue until the seed ends. A seed that fails, or does nothing, does not stop the
daemon. The doctor's catalogue check says what it skipped and why, and where the generation in use
came from; a pin, a removed repository or a repository of the owner's that holds the same root are
the owner's choices and raise no warning.

The build trusts the highest root in the bundle only if its root role names at least one key and
all its key ids belong to a single set the build trusts. For a production or tester root, the root
role must also meet that set’s threshold. As the production set is empty, a production controller
will report its refusal to trust the bundle at each start and will not write anything for the
bundle. A tester controller will trust [the tester catalogue](#the-tester-catalogue) and will seed
with its bundle.

When the seed enrols the official repository under a trusted root, it does so with
`https://tester-catalogue.invalid/metadata/` and `https://tester-catalogue.invalid/targets/` for
the tester root and with `https://plugins.reach.kala.to/metadata/` and
`https://plugins.reach.kala.to/targets/` for any other trusted root. The host will not attempt any
network synchronisations or fetches for the tester enrolment even if a proxy is answering on the
reserved addresses. Both kinds of seed enrolment use the configured budgets and the default
capability ceiling, with no full offline mirror.
It leaves alone an enrolment of the owner's own: where a repository already trusts a
root of the bundled lineage, or one named `official` is enrolled with other keys, the seed enrols
nothing and records that it declined. The repository the seed does enrol is never refused a
publisher's name that another repository's root holds, so an owner's own enrolment of a repository
under another root that lists a shipped publisher is the one refused, at its next sync and its next
install ([Enrolment comes first](catalogue.md#enrolment-comes-first)). It then activates the generation through the ordinary update
client over a transport made of the bundle's own bytes, so no network is asked. Expiry is waived for
that one generation, which the host reports as expired when it is; a later sync enforces expiry as
it does for any repository, and the client's own trust checkpoint still refuses a clock that went
back. Every root the client reaches along a chain of rotations is one the build trusts before it is
kept.

Last, the seed installs each bundled package once: enabled, with an empty grant, under an authority
of its own, from the bundle's own bytes. A later start finishes the packages an earlier one did not
reach, installs the packages a newer bundle adds, and activates a newer bundled generation after the
host is updated; a release that generation revokes loses the native bridge it had applied, as it
would after any synchronisation. It grants nothing, so nothing was confirmed by an owner and
no prompt was shown. Every capability past the repository's default ceiling stays
permission-required, and no native bridge is applied for a package whose grant lacks
`native_bridge.install`.

What the seed leaves alone is as much of its work. A store that holds the bundle's generation number
with another index keeps the index it holds, pinned or not, and the seed's outcome says so with the
number and both digests. It never replaces an installation that is already
there, whatever repository it came from and in whatever state, and it records that it left it.
An uninstall records the decision atomically, even before seeding. Upgrades can recover
removals from retired releases. If a decision is missing, the controller checks applied
removal receipts. Without evidence, the seed can reinstall with an empty grant.
Removing the repository the seed made keeps the record that it made it, so the seed
never enrols again. A pin on the repository stops the sync and not the installs. A store a network
sync has moved past the bundle gets any package it lacks from the active index and the bundle's
bytes; where that index no longer lists the package at the bundle's digest, or lists it revoked, the
package is skipped, reported and tried again at the next start.

A payload the bundle carries is served from the bundle's bytes whenever a repository's accepted
generation pins it by digest, and the bytes are checked against the digest and length that
generation signed. Reclamation therefore cannot strand an offline install of a bundled package. Where the host decides
that a payload cannot be had, it says so before it makes room for it: a seeded installation is
refused for a payload the bundle does not carry, and a host with no transport for its repository's
address is refused for one that is neither cached nor in the bundle, so nothing is evicted for a
package that cannot arrive. A cached file counts only when its bytes are the ones its name says.

### The tester catalogue

A build can trust one more signing root beside the production and the development roots: the tester
root, which signs the two agent packages that a tester build carries. A build knows the tester set
only when it is built with the feature `tester-trust`. Without the feature no tester key is compiled
and the mark below is never written. With the feature the build compiles the tester root's key
identifier. The tester bundle that the root signed is the only bundle such a build embeds and seeds
from. A production build never trusts the tester root automatically. An owner's own enrolment of a
repository stays the owner's act: the host does not read an enrolment's name, kind or address to
decide that it belongs to the tester catalogue.

**The mark.** The first time a seed enrols a trusted tester root the enrolment transaction marks the
enrolment with `tester`, increasing the format from 2 to 3 if it was 2. When the host
creates a new catalogue with proof of environment allocation, it records the pending claim at format
4, even before the enrolment takes place. An older release that cannot understand the new catalogue
format will refuse the new format, leaving the catalogue, sessions and pairings unchanged.
A shared catalogue needs at least format 3 to record a removal for one environment.
The same minimum applies when the seed records that it installed a package or left an
existing installation unchanged for that environment.
The tester mark stays when its enrolment is removed, so what came
through that enrolment stays left out; only a change of root deletes it.
If the catalogue records tester lineage for an enrolment but its mark is missing or damaged,
the host refuses its packages even on a tester build. The owner can still disable or remove them.

Only the first bundle enrolment can initiate package history for a seed. The seed records each
untouched installation when it installs the package. If the owner subsequently changes or removes
the package then the proof that the package is untouched expires, even if the owner later reverses
the decision. Similarly if the repository pin, ceiling, budget or root changes then the seed will
stop tracking all packages for the enrolment. However if the seed syncs with the repository without
changing any of those settings then it will retain the proof. Subsequent bundles can add further
packages to the same enrolment while the history remains intact.

If every prior receipt is complete and shows a definite refusal with no effect, the first enrolment is still
eligible. An uncertain outcome rules it out.

The checkpoint only controls automatic setup offers but the offer does not grant anything. If
the host cannot verify the checkpoint against the file at the state root, it can lose setup
offers permanently. The host can still start and seed packages with empty grants and the owner
can still manage these packages and withdraw their permissions.

`kr backup restore` exports files to a folder of your choice, without touching the grants. If
you replace `catalogue.sqlite3` yourself with an older copy, withdrawn grants and native bridges
can be restored even without any offer. Please review the permissions and revoke them again if
necessary.

If the host cannot update or remove the external file, a previous version of the catalogue may
still match this file before the next open of the current catalogue retries cleanup. Restoring
both files together could also restore a previous offer. The host is not able to detect all
manipulations of these files.

A recorded removal blocks setup and automatic reinstallation in that environment, even if the
seed marker disappears.

The catalogue check in ordinary `kr doctor` output can say
“The owner removed the tester repository.” It shows this notice at most once, even if it
affects multiple packages. No repair
is needed for this in itself, although the presence of other problems may still cause warnings
to be emitted.

This is only displayed for an enabled installation from the official tester repository that the
host seeded. It also requires that the build supports this plugin identifier, and that it is
allowed by the organisation's policy. To show this, the host must see both the tester mark and
the removal record, and they must match the installation's enrolment key exactly. It must also
find that the enrolment is no longer present. Missing metadata alone proves nothing.

If an installation or retired release still uses the key, removal and root rotation record
`tester_origin:<EnrolmentKey>=1`. This blocks admission until the last reference ends.
The removal notice requires all three records to agree.

If the catalogue is format 3, there must be no setup records present. If it is format 4, the
retired tester history must be intact and consistent with the environment and the original
enrolment key. Similarly if the root has been changed, the host must have evidence of what the
original key was. Missing or contradictory evidence cannot replace a trust warning with a
removal notice.

Removing a tester repository removes the authenticated catalogue generation. Note that this
message can still appear if the pin has changed since the repository was removed. The notice
does not establish that the installed release matches the pin. The host still refuses the
package, gives it an empty grant cap and marks its bindings to end at the next admission
boundary once their open work finishes. It still requires the full pin check before admitting a
tester package.

**What a build leaves out.** A build does not honour the mark where it knows no tester set, where
its set does not permit the enrolment's root, and, in a build that has a tester set, for an
enrolment that the development seed made under a root the build does not permit. Admission leaves
out every release of such an enrolment, installed, retired or live, from its first pass, whether or
not a seed has run: the reason is the standing of its enrolment, the cap is empty and the release
ends at the next boundary. At the daemon's start, before the first pass and before any seed, the
admission revision rises when what the build honours has changed, so a worker that outlived the
daemon is sent the admissions again. The worker takes the grant away when it applies the round,
and the binding ends at its next boundary; the session goes on by the terminal route.

If the host finds a removal record without the corresponding seed mark, it can still refuse the
package. That record alone cannot establish a deliberate tester removal.

**What is refused.** No repository sync runs for a marked enrolment, or for any enrolment whose
present root names a key of the tester set that the build knows: not over the network, not from a
file address, and not for a second enrolment. The refusal is made inside the sync, before
reachability is checked and before a transport is chosen, and again at the commit; it reads no
enrolment's name, kind, addresses or pin, so none of them turns it off. No payload is fetched from
outside the build's own cut: an install, the preparation of a confirmation, an enable and an
application's start take a tester package's payload from the store or the cut's own bundle, or not
at all. The seeded enrolment names addresses that nobody serves, hosts under `.invalid`, which
RFC 6761 reserves so that resolvers refuse them. A local override or a proxy can still answer for
one, so the name is no barrier: the refusals of this section are. A successor root is never followed from a repository;
a numbered root that a later cut's bundle carries is followed only where the build permits it, as
the seed decides. Each refusal says why: the tester catalogue changes only with a new KalaReach
release.

**The pin.** A tester package is held to the pin that the build makes from the entries of the tester
bundle's signed index. Where the bundle's lock does not name exactly those entries, or the lock or
the index names a package twice, the build knows no tester set. The check compares the package's
identifier, version and manifest digest, then the complete build records of its index entry as an
unordered set of typed values, before any filter by platform. A record that is absent refuses, and
so does one the pin does not name. The seed, the install and admission each hold the package to it,
and at admission a package that differs gets an empty cap and an end at the next boundary.

When a new bundle changes the version of a package that was installed from a tester repository,
the seed will not remove the old installation. If the host still trusts the enrolled tester
repository and its active index offers the pinned release, the user can request installation of
that release with confirmation, although the version currently installed will not match the pin.
Nothing is replaced automatically.

**The change of root.** A build that carries a tester root that it permits replaces a marked
enrolment whose root it does not permit (a cut with a new tester root, after a lost or copied key),
before the seed checks its own bundle. First every installation of that enrolment is disabled, those
the owner installed by hand too, with its grant kept in the disabled record and never carried to the
new root; the caps of its retired releases are emptied; and the revision rises. Then the enrolment
is removed, with the seed's records of it and of the packages it installed; the owner's own record of
a removal stays. A record of its own keeps the old key's tester origin for as long as an installation
or a retired release of that key exists, so that nothing of the old root reads as the owner's and no
build honours it: enabling the old installation gives an empty cap and an end at the next boundary.
The same start seeds the new bundle. A restart between the two steps finds the enrolment still marked
and not trusted with nothing left to disable, and goes on. The old installation is not what an
install from the new root is compared with, so every grant is asked again. The doctor says what was
disabled and that a confirmed install of each agent from the new catalogue, and then an enable (the
new installation takes the old one's disabled state), restores it, from the start that did it until
the daemon's next start. A build with no tester set replaces nothing: the admission rule above acts
alone.

### While an index cannot be read

If the index of a catalogue is missing or damaged, it will not cause the terminal to close,
though it may interrupt a plugin. If an approval is pending, check the application's prompt in
the terminal. You can answer there if you have permission to send terminal input. An older
worker can clear a revocation warning while the request is still unanswered.

The controller will not send any package for which it cannot read or verify the current index,
but it will send the state of each affected installed or reported live release to running
workers. It checks the worker's reply on that connection. It will only mark the revocation as
unknown if the connection uses the current protocol level and the worker explicitly advertises
`plugin.unknown-revocation/1`. This allows two workers running at the same protocol level to
respond differently.

If the worker supports unknown revocations, it will apply the grant cap for the package as
recorded, which may remove permissions if the host recorded a withdrawal before the index was
damaged, but will not grant any permissions. (After a move or upgrade, the grant cap for a live
retired release will be taken from the record of the original enrolment, keyed on the exact hash
of the package. If it was retired without leaving a record, the grant cap will be empty.)

The worker will also retain the decision and warning about revocation for the binding while its
status is unknown. This means that a change in revocation policy will not take effect for that
release until the revocation status is known. A disable, a removal or exclusion of the package
from the organisation's adapter allowlist empties the cap and marks the binding to end.
For a package subject to a tester pin, the controller checks whether the package's identity,
version and manifest digest match the build's tester pin. If not, the controller sends an
empty grant cap and instructs the worker to close the binding at the next boundary. The worker
complies. A matching identity alone cannot validate the package's signed build records. A
build that rejects the enrolment skips its index and orders an empty cap and an end
independently.

If the older worker does not support unknown revocations, it marks the affected bindings to end
under every policy. It applies the recorded grant cap for that exact release and repository
enrolment. Each binding keeps only the permissions it already held that the cap still allows.
The exclusions and missing retirement records described above still give an empty cap.

Even if the policy is Disable at the next admission, observation can stop. The worker will refuse
new plugin actions and rich approval responses through that binding, and will also close the
binding at the next admission boundary where no work it admitted is outstanding.

The worker may send a plugin action if it has already validated the action plan, or an approval
response it has already admitted. It will check that it still has all of the required grants
and, for a response, the authority to answer before transmission. Withdrawing a required
permission can stop unsent work. The action counts as open work from the time the worker spends
the token, even though it has not yet validated the action plan. If the binding is marked to end
before validation, the worker can refuse the action without sending it.

(Closing a binding does not respond to or cancel a pending request. After it closes, a prompt can
still be delivered over a native transport authorised separately. This does not restore the
plugin's permissions.)

The controller will not send any packages, even from readable catalogues, in a partial update to
an older worker, so that they cannot take over an application in that update. It will however send
the state of installed and reported live releases from readable catalogues, including known
revocations. A new worker has no bindings at launch. Its initial snapshot may include packages
from readable catalogues, though it will exclude the affected releases.

Before launch, the controller can pick the initial snapshot for a second time, within the
original time limit. If the snapshot is found to be out of date at the final check just before
the launch specification is sent, the controller sends an empty snapshot and removes command
integrations from the launch spec. The terminal can still be launched, and the worker may
receive later package updates, but its command integrations will remain frozen for the
duration of the session. In this case, the doctor's catalogue check will report a warning
while the controller retains the launch note, but not include its text.

A complete snapshot may be taken even if the old index is not repaired (for example, the plugin
was moved to another repository, and the last binding to the old repository was closed). Once no
installation or worker report in that environment requires the old index, the controller may
admit a package that matches the application from a readable catalogue. The worker can then
create a new binding, with its own grants.

On a worker that receives the readable packages, a package that was previously tied with another
package or ranked lower can now win. The worker may bind that package to an unbound application
with a profile once no launch holds the application. Restoring the index will not break the
binding, even if two packages again claim the same command.

If no admitted package declares a typed attachment path while any release is withheld, the host
will report that it is unable to determine whether the path is declared. This response will not
be saved. A damaged package copy alone leaves the snapshot complete. If only that package
declared the path, the host keeps the refusal for the same action. To try again after repairing
the package, you will need to initiate a new action.

If the controller has a cached copy of a complete snapshot, the damage to an index may not be
noticed until the admission revision changes, or until the set of releases reported by the
workers changes.
Whenever the controller publishes a partial snapshot, it schedules a further check for each
registered worker, even for those that are still responding to an earlier update. This ensures
that if the worker answered an obsolete update or the connection failed, the controller will
keep trying every 30s until the worker acknowledges a current, complete snapshot, even if the
admission revision doesn't change. There is no fixed recovery time. The
controller must calculate a new snapshot within the size limits and deliver it to the worker.

Damage to the catalogue records may also cause the update to fail entirely, even if you are
disabling a package from a different repository. This will happen if the host is unable to read
the row for a package installation in any environment, an owner's enrolment record or a seeded
enrolment record in a build with no tester set. If the host cannot read the record of a marked
tester enrolment it rejects that enrolment. Note that these precautions are not designed to
prevent deliberate tampering with the store.

### Granting a seeded bridge

The first grant of a capability to a package that asks for a native bridge goes through
`plugin.install` of the installed release, with the owner's confirmation. That is where the owner is
shown the publisher's own statement of what the bridge does and the host's notice that it runs
outside the plugin sandbox. `plugin.grant` does not widen an installation whose release asks for
`native_bridge.install`: it refuses, names `plugin.install`, and spends no confirmation. Narrowing
stays allowed.

A release that asks for `command_integration.launch` is granted that capability the same way.
`plugin.grant` does not add it to an installed release: it refuses, names `plugin.install`, and
spends no confirmation, because the install is where the owner is shown the host's exact reading of
what the integration does. Narrowing stays allowed, and so does adding another capability, unless
the release asks for a native bridge, which refuses every addition.

This has a cost, and it is stated here. An installation of a package that asks for capabilities past
the repository's ceiling has to be granted all of them at once, so a seeded bridge package gets
every capability it asks for beyond the ceiling in one confirmed install. A partial grant comes only
from narrowing afterwards, and adding one capability back takes all of them again through
`plugin.install`.

### What the bundle does not promise

As the bundle contains only a single generation, which is pinned to a specific commit, the
controller will not attempt to obtain updates for it. For non-tester enrolments, a request to
synchronise uses the address of the repository in the enrolment. For the tester catalogue, the
generation comes from the host release. A signature under the development lineage’s root says the
bytes are the ones that root’s keys signed, and says nothing about who may run them. Anyone can
sign with the development keys and they are trusted only for builds with debug assertions enabled.
The package's capability requests, its grants and its
repository ceiling are applied to it exactly as they are to anything installed.

### Changing what is bundled

`scripts/sync-bundled-plugins.sh` makes the copy. It takes the plugin repository checkout and the
commit to pin (the lock's own commit by default), exports that commit into a private directory of
its own, verifies the chain there, resolves each payload by the digest the verified metadata pins,
and stages the whole bundle beside the published one. The packages it bundles are listed at the top
of the script. It refuses a checkout that is not at the pin, a link anywhere in the exported
generation, an unsafe path, two names that are one file, a payload that is not the exact length the
metadata pinned, roots that do not run from version 1 without a gap, an index that differs from
the one the lock on disk records while the generation number is the same (a number names one index,
so the plugin repository publishes a change as the next number), and a bundle already published that
the lock on disk does not describe. It executes nothing out of a package, and it holds a
directory lock so two runs cannot publish at once. The trust a build commits (the production root
key identifiers, which stay empty until the production root exists, and the development lineage's)
is written at the top of the script too.

Publishing is three renames: the published bundle moves aside, the staged bundle takes its name, and
the new lock replaces the old one. Each is a rename, so the published name holds a whole bundle
before and after every step and never a mixture of two. It is not a single atomic replacement: POSIX
has no directory swap, so between the first two renames the name is absent. The two generated Rust
files follow, each written by a rename of a file beside it.

What an interruption leaves depends on what kind it was. A failure, a `SIGINT` or a `SIGTERM` runs
the script's own cleanup. If nothing was published, it puts the previous bundle back and drops the
new lock. If the bundle was published and the lock was not, it leaves the new bundle, the previous
one and the new lock all on disk and prints where each is, because guessing which a person wanted
would be worse than telling them. Once the lock is installed the previous bundle is no longer
anything, and cleanup removes it.

A `SIGKILL` or a power cut runs nothing, and cleanup can itself fail on a full disk. What is on disk
then is whichever renames had happened, under names that say what they are: a
`.bundled-plugins.retiring.` directory beside the bundle is the bundle that was published before,
and a dotted pending lock beside `bundled-plugins.lock` is the one that was about to replace it.
`--verify` says whether the bundle and the lock agree, which is the question worth answering; it
does not replay what the run was doing.

`scripts/sync-bundled-plugins.sh --verify` is the offline half. It recomputes every digest under
`bundled-plugins/` against the lock and reports any drift, including a file, a directory or a whole
package that is there and is not in the lock. It checks that the roots run from version 1, that the
highest is the one `root.json` holds and the lock names, that the keys of every shipped root are all
development keys or all production keys this build commits, that the index is within the default
metadata budget, and that the generation and production time the lock names are the index's. It
runs the release scan's own checks over every bundled file, so a private key, a key seed or a
credential is refused whatever the file is called. It regenerates the two Rust files and reports any
difference.
`--verify --release` requires a production root and refuses the tester bundle. It fails for the
default bundle because the production key set is empty. No workflow runs it yet.
`--generate` writes the two Rust files from the bundle on disk. None of them reaches a network,
builds anything or needs the plugin repository, which is why `--verify` runs in continuous
integration.

## Capability ceiling and installation grants

Section 11 establishes the repository ceiling to bound what packages can do without explicit
permission. When evaluating what a requested capability requires, the SDK's stricter rule governs:
the capabilities `terminal.input`, `filesystem.read`, `network.outbound`, `approval.decode`, and
`approval.respond` require an explicit installation grant even where an explicit repository grant
exists.

| Capability | Requirement |
| --- | --- |
| `metadata.match`, `presentation.declarative`, `broker.semantic_events` | Within default ceiling (enrolment already permits) |
| `terminal.stream`, `terminal.transcript_tail`, `process.observe`, `upstream.action` | Explicit repository or installation grant |
| `terminal.input`, `filesystem.read`, `network.outbound`, `approval.decode`, `approval.respond` | Explicit installation grant required (repository ceiling cannot satisfy) |
| `native_bridge.install`, `command_integration.launch`, `launch.probe` | Confirmed installation grant (owner confirmation of that exact release, on every release) |

The specification's "package or repository grant" names the ceiling's source, and the stricter check
never grants more than either. An increase over what the previous installation held also requires an
installation grant.
