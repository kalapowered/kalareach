# Client reference

What the shared native client library decides, and what it leaves to whoever is using it. The code
is `crates/kr-client`. It is the same library in the command line, the desktop and mobile
applications and anything else that talks to a host, which is why the decisions below are made once
here rather than five times in five clients.

It holds no authority. It carries requests to a host and answers back, and it knows which of its own
actions are unresolved. What it does hold is the screen a projected client draws and the cursors a
stream has reached, which are its copies of what the host told it, and the drafts on this device,
which are the person's own and were never the host's. Everything a request means belongs to the
host.

## Two ways in, one contract above them

| Path | What it is | Where it lives |
| --- | --- | --- |
| Local | A Unix socket or a Windows named pipe, with local peer authentication instead of a device proof | `kr-ipc`, wrapped by `ipc::IpcTransport` |
| Remote | An iroh connection with the `hello` and `kr-connect/1` proofs | `transport::NetworkTransport` |

`transport::ControlTransport` is the seam and it is narrow: send a control frame, read the next
control frame, end the connection. `session::Session` is written against that trait and nothing
else, so request correlation, action identifiers, receipts, cursors and the action window behave
identically whichever way a client connected. The command line is a local client; a paired device on
the far side of a relay runs the same code above the transport.

`IpcTransport::connect` opens a local connection and completes its handshake. `IpcTransport::over`
carries a session over a connection the caller opened and checked itself: the desktop application
reaches a session's own worker that way, once it has confirmed that the process answering is that
session's worker, and runs the same session above it.

A session ends when the control stream does, and also when the host refuses the connection itself:
an error answered with request identifier zero, which no request of the client carries, is the
host's word on the connection, on a local one as on a paired one. The session takes the first such
error, closes the connection without waiting for the host to, and answers every call, one waiting
and one made later, with that error in the form of a host's answer, with its code, retry category
and words, in place of a connection that ended. A later error with that identifier changes
nothing, and neither does an answer with it that succeeds. A client tells a refusal from an end by
that code, never by its words: a transient one, such as a host that cannot take another connection
from this device now, is asked again.

The same refusal answers a call whose own write fails after it arrived: the write fails because the
host closed the connection, and the call, a read or a mutation, gets the refusal and not the
transport's failure. A mutation is then not an outcome that is unknown, since the host refused the
connection and nothing was submitted on it. A caller that must tell the refusal of the connection
from a refusal of its own request asks the session for it (`Session::connection_refusal`), because
a request's refusal can carry the same code. A link that wraps the host's and declines to dial for a
limit of its own answers with `LinkError::Declined`, which is no refusal of the host's. A link
that presents a membership lease before it returns the session answers a connection the host
refused with `LinkError::ConnectionRefused`, which holds that refusal, and not with the failure of
presenting the lease.

A local host also answers a second hello, and a frame that is no request or mutation, with an error
of request identifier zero and leaves the connection open. A session sends neither, so none of these
reaches a session. A caller that sends such a frame through the transport and reads the answers with
a session now has its session end at that error, where before it went on.

## What a failure means

`retry` is one table over every error code section 23 requires. Each code has a step, which is what
happens to the request, and an action, which is the direct thing a user interface offers instead of
showing the code. The match is exhaustive, so a code added to the protocol has to be decided here rather
than reaching a client unclassified.

An automatic retry needs two things at once, and neither alone is enough:

- the **code** permits one, which means its retry category is `Transient`;
- the **request** is one of the three classes section 23 names: an idempotent read as the method
  registry marks it, a transfer chunk, or a request whose receipt proves it was never dispatched.

Everything else is `retry::RequestClass::Dispatchable`, including every mutation until its receipt
says otherwise. `Session::read` applies this itself for a read the registry marks idempotent, under
a bounded attempt count and jittered backoff, and the caller sees the last answer rather than each
attempt. `Session::mutate` never retries: the library cannot know whether the host dispatched a
mutation, so the decision goes back to the caller with `ClientError::decision`.

A host's `OUTCOME_UNKNOWN` answer to a mutation is not a refusal. `ClientError::OutcomeUnknown` carries it with the action's identifier, which the client recorded before sending, so the caller asks about that action and never sends it again.

A host's answer to a send is one of three kinds, and `HostWord::of` in `kr_client::error` tells them apart by the retry category of the code. A definite word is the host's own refusal in any category but `transient` and `outcome_unknown`: the action did not happen and will not. A refusal for now is a `transient` code, such as the `RESOURCE_UNAVAILABLE` a host answers with when the authority a request was decided under changed while it waited. Nothing took effect, and the same send may be tried again and may yet land. `OUTCOME_UNKNOWN` says the action may have happened.

A client that keeps a send, in a retry list, a record or a plan, settles it only on a definite word, on a result, or on an answer that says nothing was written. It keeps a send the host refused for now, and it keeps an unknown outcome unknown. `Session::mutate` leaves an action refused for now on the unresolved list, marked `SubmittedAction::refused_for_now`. The list keeps the newest 64 of these, which do not count toward the bound on unresolved actions, and `Session::mutate_continuing` sends one again under its own identifier, as it first went out, with the action window it first carried even when the host has issued a later one, because the host keys its record of the action by the request. Sent so, it is a question about the action as much as a try: a host that holds an answer for the action gives it, whatever has become of the window, and one that holds none cannot first-admit the request once its window has ended, so it refuses it in its definite word, which settles the send as not taken, and the caller is told the refusal. The library never composes the send anew under a later window for the caller, since replacing a window changes the request and is never an automatic retry: a caller that still wants the action sends a new request with `Session::mutate`. The window a send carried ends with its connection, and the record the session keeps (`Session::submitted_actions`) holds no request, so a send marked as refused for now is sent again on the next connection under its identifier, composed under that connection's window, or as a new request. The host performs an identifier at most once, and a service that keeps the refusals it decides, as the transfer service does, answers a send under the same identifier with the same refusal, so a client that asks again after such a refusal, as an upload's reservation does, asks under a new action. A client that never sends the action again, as an upload's reservation or a voice start does not, takes a send refused for now as not taken. An action sent with `Session::send` or `Session::repeat` stays until its caller settles it, whatever the answer was.

If the answer to an action is lost and the caller wants to ask the host what became of it, the library offers three calls. `Session::compose` builds the whole request, with the connection's current window and the host and actor it is for, and sends nothing, so the caller can write its own record first. `Session::send` sends the request for the first time, and only on the connection that composed it. `Session::repeat` sends the same request unchanged on another connection. If the host has a record of the action, it answers the repeat from that record before it checks the window. A window admits a request for the first time only on the connection it was issued to, so a repeat is never the first admission and the host performs the action at most once. A repeat is refused, and nothing is sent, if it is made on a connection that was issued the request's window, even for a request read back from a record, or if it is made to another host or as another actor. The library makes these refusals itself, and none of them is an answer from the host. An action sent this way stays in the unresolved book until the caller calls `Session::settle`, whatever the answer was, so every path that ends an attempt has to settle it or the book fills.

The `attempt` module is the state machine a client runs over these calls. An `Attempt` is written before its request is sent, and it holds the request whole. After a lost answer the request is repeated up to three times, each time on a connection opened for the purpose, and only a result closes the attempt that way. Then the host's state is read. A read that finds the grant closes the attempt as happened. A read that finds nothing counts only if it began after the window's validity plus thirty seconds had passed on a clock that cannot be stepped, started when the request was composed, and after a restart the whole period runs again. This is because the host may read a request long after it was sent, and a transaction that has passed the window's check holds the store's lock until it commits, which every read of the store waits for. If the grant a revocation named is absent, or if a redemption's offer and share are both absent, the attempt closes as unknown and never as not done. A kept refusal to a redemption's first send does not close it, because the paired door can replace a committed result with a refusal, so the shares the device holds decide. The store keeps one file for each attempt, in a directory for each host. A file of a later format, or one that does not match its name, is never sent, replaced or deleted.

The attempt count and the backoff are bounded so that retrying is not what makes a reconnect slow.
Section 27 gives a reconnect two seconds to a usable screen, and a restoration is idempotent reads,
which is exactly what this library retries. The most the delays can add to *one* read is 700
milliseconds, which `a_retry_cannot_spend_a_reconnects_budget` holds them to; each read has its own
budget, so a restoration that made several would have several. What the client's own half of a
restoration costs is measured rather than argued:
`a_reconnect_reaches_a_screen_a_terminal_can_draw_inside_the_budget` goes from an available
transport through the subscription to a painted 120x40 screen, once against a host that answers at
once and once against one that refuses the read first, and holds both inside the two seconds. It is
a necessary condition for the row and not the row's own measurement: it leaves out the attach that
precedes a subscription, and everything a real host spends answering.

| Code | Step | What a person is offered |
| --- | --- | --- |
| `OUTCOME_UNKNOWN` | Ask the host what became of the action | Check whether it went through |
| `RESYNC_REQUIRED` | Take a new snapshot and resume from its cursor | Refresh |
| `RATE_LIMITED`, `SERVICE_CAPACITY`, `QUOTA_EXCEEDED` | Wait the delay the host asked for, or the bounded backoff | Wait |
| Transient conditions | An eligible request is sent again | Wait |
| Authentication, pairing and schema failures | Stop | Pair again, sign in, or change a setting |
| Everything else | Stop | The host's own message |

`OUTCOME_UNKNOWN` never yields a retry, whatever class asks for one. Section 9 forbids dispatching
the identifier again, and inventing a new one would submit the same intent twice.

A connection that a relay stood in the way of is not reported as a host that did not answer.
`NetworkTransport::connect` returns `ClientError::Transport` holding
`TransportError::RelayRefused` when the attempt timed out without a connection while the relay
status showed a relay on the route turning this device away, or when the device had nothing but
refusing relays to try: it names the relay, carries what the relay said, and lists the kinds of path
that may still work. Its code comes from the kind token the relay's reason starts with: a spent
allowance is `QUOTA_EXCEEDED`, a relay that is stopping is `SERVICE_CAPACITY`, and a reason with no
known token is `RESOURCE_UNAVAILABLE`, like any other connection that could not be made. A device
whose only path is the relay learns this as soon as the relay refuses it; one that can take a direct
path learns it when its attempt ends without one, if the status still shows the refusal then. A
refusal counts only while the status shows it, because a relay that is being dialled again may have
admitted the device since. The transport reference has the rule, the token grammar and the
alternatives.

Two refusers know more than a code can carry. A managed service answers `PERMISSION_DENIED` both for
a caller that is not signed in and for an account that may not do this, so it classifies its own
refusal and `ClientError::Refused` carries the action. This device's draft store has its own answers
too: a draft that will not fit is not a reason to update the application.

## What a diagnostic may show

A failure, a line on standard error and a panic, from this library and from the command line, say
only a `shown::Shown`. A `Shown` is built from this program's own words (a `&'static str` written
in its source), from values with nothing in them to hide (`Plain`: numbers, identifiers that are
UUIDs or counters, and codes and states from a fixed vocabulary), and from what a reducer or a door
decided may be said. There is no way to make one from a `String`, so text that arrived from a
person, a file, a host or a service reaches a diagnostic only through one of those.

A reducer keeps what somebody diagnosing a fault needs and drops the rest. Where it says text that
arrived, the text is one of a closed list this build holds, or has a shape that cannot carry chosen
words: a UUID, eight or more hexadecimal digits, or decimal digits. A test of the characters alone is
not enough, because anything can be written in a shape made of letters. Three say more, each by a
contract of its own: `address` says a host's name, because which service or relay failed is what a
person acts on; `root` and `within` say a directory the program was configured with or derived,
which the caller vouches for; and the command line's `named` says a path the person typed, back to
them.

| Reducer | What it says |
| --- | --- |
| `address` | The scheme, the host and the port. An address with a user name or a password in it is not printed at all, and no path, query or fragment ever is |
| `cbor` | The KR-CBOR-1 rule the bytes broke and the offset where they broke it, never a key, a value or a decoder's message |
| `json` | The kind of fault, with its line and column |
| `io` | The kind of failure and the operating system's error number; a message a caller attached is dropped |
| `frame`, `ipc`, `transport`, `crypto` | Their own fixed words, with CBOR and input or output failures said as above |
| `pairing` | A pairing failure's own fixed words and numbers; what a rendezvous service, a store or a peer wrote is named by its kind, and a refusal by its code |
| `qr_payload` | The rule an invitation's QR payload broke, a member that failed by its name, and its size or version, never a mode it named or why a member failed |
| `task` | Whether a task panicked or was cancelled, never what a panic said |
| `route` | Each segment of a request path that is a word of the service adapters' own paths or an identifier, and a placeholder for any other |
| `collection` | A sync collection's kind, one of the protocol's, and its object's identifier |
| `terminfo` | A terminal type that is one of the terminfo names this build lists |
| `root`, `within` | A directory this program was configured with or derived, and a fixed name under one |
| `stored` | A file in a store, whose name is said only when it is one of the store's fixed names or an identifier with the store's own extensions |
| `host_path` | A path in this installation's tree: the configured runtime or state root whole, and below it only identifiers and the names the tree writes; outside it, a drive's letter but never a server's, a share's or a device's name |

A door passes text whole, because the value it takes was written to be shown to a person: a host's
refusal message (section 23 makes that plain text for a person, with no credentials in it), a
managed service's refusal, and a package's words about its controls. A host sentence goes through a
door too, and one that arrived from a document rather than being composed here is said by its class
and its length. The signal a closure record names is said when it is one of the names platforms
give signals, with the number a platform puts after one.

So an error holds text only as a `Shown`, and an input or output failure as an `IoFault`, which is
not itself an error and is never a `source()`. A `thiserror` message is one literal whose holes
name the variant's own fields, `Debug` is the same text as `Display`, and a hand-written `Error`
names no source, so walking a failure's chain finds nothing its rendering left out. `ClientError`
and `CliError` still carry the values other crates build and match (a host's `ProtocolError`, a
`TransportError`, an `IpcError`) and render each through its door or reducer.
`kr_client::error::refusal` is the one place a `ProtocolError` is made from text, and it takes a
`Shown`.

The command line reports every failure through one reporter, which writes the line on standard
error and the `--json` failure document. A usage mistake is said by its kind and by what the
command declares: the argument, the values it takes, a suggestion and the usage line, which names
the command `kr` however it was invoked. What was typed is never repeated, because an argument in
the wrong place can be a secret pasted into it.
`kr account show` says the service an account is signed in at as an address. While an owner device
confirms a pairing, the command says the verification value the new device should show, grouped in
fours as both devices show it and only when it is eight hexadecimal digits, and names the device by
its platform: the name a device gave itself is not repeated. When `kr new` starts a daemon that does
not answer, the failure names the process and the daemon's log, and repeats the log's last line only
when it is the daemon's own refusal of an environment another daemon holds.

A pairing attempt's failure says its kind and a detail that is a `Shown`, so it carries nothing a
host, a room or a store wrote and nothing an invitation carried. A room that could not be opened is
said by its stage, its origin as an address, the status it answered with, and a reason when the
reason is one this library gives; a failed link to a host is said by the host's own refusal, or by
its kind.

Two tests hold this. `crates/kr-client/tests/shown_rule.rs` reads both crates' sources as the
compiler does, with each literal's escapes decoded, each type named by its full path through the
file's imports, and only code that cannot compile without `test` left out. It names the file and
line of anything that could put other text in a rendering: a hand-written `Display`, a `Plain` claim
outside the two `shown.rs` files, an error field a rendering reaches that is none of the types
above, a formatted panic, an `unwrap` or `expect` in either call form, an assertion that prints what
it compares, a log line, standard error written outside the reporter, standard output named outside
the command line's writer, serde_json named there for more than its typed functions, a tool result
made there, a glob of the writer's module, a raw handle on standard output named anywhere but in the
three commands that own one, and source it cannot follow: a renamed import, a macro, a derive it
does not know, an attribute under `cfg_attr` that it reads, a `#[path]` or an `include!`. It holds
every `Debug` of the two crates as well: a derived one only over fields whose own `Debug` prints
nothing that arrived, found across every crate of the workspace, and one written by hand only
formatting what a `Shown` may hold. The marker tests plant one marker where input goes (each text
leaf, map key and other leaf of a stored file, malformed bytes, typed arguments, origins) and look
for it in every rendering that comes back, as text, as decimal and hexadecimal bytes, and in base64;
beside each, the same planting of another value is held to naming the fault's class and its place. A
service's answer that cannot be read is said through `json` or `cbor`, whose renderings carry none
of the answer by their types.

## What the command line prints

Standard output follows the same rule, with one addition: content the person asked a command for is
shown to them. `kr_cli::output` is the only writer. It writes a `Shown`, a `Line` composed from a
template of the program's own and parts that are each `Plain` or `Asked`, or a `--json` `Document`
built from those, numbers, switches, lists and other documents; nothing converts a string or a JSON
value into one. `Asked` is content that arrived and that the command was asked for, such as a
question's text, a repository's path or the name a paired device gave itself, and it names the
request that asked for it. It has no `Display` and no `Debug` and never becomes a `Shown`, so it
cannot reach standard error, a failure or a `Debug`. An asked location says only its scheme, host,
port and path, as they were written where that text reads back as the same place and as the URL
parser reads them otherwise; or an SCP host and path, or a local path, whose text holds none of the
characters that bring user information, a query or a fragment into a URL. Text written as a URL that
does not parse, and text none of those readings takes, is said as its class and its length.

The rest of what a command prints is decided by what it is:

- A value from the protocol's closed vocabulary, an identifier, a digest or a number is printed as
  the protocol encodes it. Only the writer's own file can claim a type is such a value, and a test
  holds every claim to the type's schema. An answer the host sends whole, such as
  `kr project list`'s, is printed leaf by leaf in its own shape, each text leaf by one of these
  rules.
- A Git revision, a file mode, a digest or a build identity that arrives as text is printed when it
  matches its grammar, and as a placeholder when it does not.
- A path goes through the reducers above: `host_path` for this installation's tree, `root` for one
  the command derived itself, `named` for one the person typed.
- The host's own sentences, which it composes only from its source's words, numbers, its own terms,
  identifiers it generated and the measure of anything else, are printed as the host wrote them,
  over the owner's own connection to the host. `kr doctor`'s report of this host's locations, of
  where each effective value came from and of each value is content the person asked for; a value
  is printed by its class: a word or a number as itself, a location by its shape, a path through
  `host_path`, and anything else as its class and its length.
- Any other text a host wrote is printed as its class and its length.

Three commands own standard output for a protocol or a terminal rather than for lines: the tool
server, `kr bridge --stdio` and the attach guard. They are the only callers of the writer's two raw
handles. The source test reads these rules by name in ordinary code, and its own documentation
writes down what it does not read, such as another crate's name for one of serde_json's types; the
writer is what stops such a value at standard output. The marker tests build values of each type a
command prints from that type's schema, with the marker in every text leaf and every alternative of
every choice built at least once, and find the marker only in the fields that hold asked content,
element by element, or the host's own sentences.

## Drafts

A draft is durable and belongs to this device. An attachment is only what is presenting it.

`drafts::DraftStore` holds drafts in a directory the caller chooses, owner-only where the platform
expresses that. `drafts::Associations` holds which attachment is presenting which draft, in memory,
and nothing else. They are separate because their lifetimes are: a draft outlives every connection a
client makes, and an association cannot outlive the connection that produced the attachment.

- A draft is one file, written to a temporary name, flushed, and renamed over its own. Every change
  takes an exclusive lock on the store and reading a draft takes a shared one, so reading a draft,
  comparing its revision and replacing it is one step against every other window and every other
  process. A second editor that lost the comparison is told so and overwrites nothing. Reading the
  note beside a draft takes the exclusive lock instead, because a note this build cannot read is
  removed rather than returned. The contents are flushed before the rename, and the directory entry
  afterwards, on every platform: every level the store creates has its own name flushed into the
  level above it, and a replacement or a removal flushes the directory it happened in. On Windows
  the entry is flushed through a handle on the directory that may add a file to it, which is what
  the operating system asks of a flush there.
- `Associations::connection_lost` clears every association and touches no draft. A `Session` does
  not own the associations and does not clear them: whoever holds both calls it when a connection
  ends, which is the same caller that binds a draft to a new attachment on reconnect.
- A changed application or binding revision marks the draft conflicted; a target that is gone marks
  it orphaned. Either way the text is kept and `Draft::submission` refuses until a caller retargets
  it explicitly. Rebinding is not retargeting: only a person decides whether text written for one
  agent still means what they wanted for the next.
- Nothing here submits. `Draft::submission` answers a question; `Associations::bind`,
  `Associations::connection_lost` and `Draft::rebind` answer with a state or an attachment. Sending
  a draft is the caller's own separate step.

`drafts::DraftSync` is the optional half. It publishes through `services::SyncBackupService` under
compare and swap on the position this device last saw, which is kept beside the draft and is *not*
the draft's own revision: a draft edited three times offline is at revision four and has still only
been published once. What goes to the service is the record the store holds, read together with that
note under one hold of the lock, so a caller cannot publish text this device does not have and
cannot send an older revision against a position another publisher has just advanced. A note that
already names a later write stands, so an answer that arrives late does not undo what a fetch
has already learnt, and so does a note naming the same place in the service's order under another
name, which is a second history rather than a later write. Both compare places within one history
of the collection; a collection put back from an archive is followed instead (see
[A collection put back](#a-collection-put-back)). A refused comparison is an answer rather
than a failure: what the service holds comes down **beside** the local draft under a fresh identity,
never over it, and the person chooses. Reconnecting never replaces their text.

`DraftSync` takes the device's `sync::SyncStore`, the one the settings client keeps its records in,
and a draft publication is accounted for and settled there by the same rules as a setting.

- Each publication keeps one request record, written before the call leaves and replaced whole at
  every step, so a device that stops anywhere comes back to one account of it. Admitting it and
  making the first attempt are one step, under the hold the privacy fence is decided in, so no
  draft sits between the two for a cancellation to find. `SyncClient::outstanding` counts a draft
  that left without an answer, and `SyncClient::exported` names it.
- A publication has one request identity, chosen when it is admitted. Publishing the same revision
  again while the answer is unknown presents that identity with the same bytes and the same
  comparison, and the service answers from its receipt if an earlier attempt ran. The record keeps
  the earliest and the latest instant any attempt was signed at, which is what a fence carries. A
  later attempt is a replay only while the service is sure to hold that receipt still, so an
  identity is presented again only while every attempt under it is signed within one freshness
  window of every other. Section 9 keeps a receipt for thirty days from the reading that admitted
  its attempt, and a replay inside that span could then run twice only if the service's clock went
  back by nearly all of those thirty days, which is what the service's cutoff below closes. Past
  the span, the first publication keeps its own account and publishing again is new work under a
  new identity. So it is once the collection has been put back since the first attempt, and once
  the service has refused an attempt as signed before its cutoff: the identity is never presented
  again. Nothing makes an attempt by itself, and an attempt under an identity whose call is still
  out is refused rather than sent beside it.
- `DraftSync::reconcile_unsettled` settles a publication whose answer was lost the way the settings
  client settles its own. It asks about the request's identity: an applied receipt moves the note
  beside the draft unless the note already names a later write, and a refused one brings the other
  content down beside the draft. While the generation that admitted it is in force, a publication
  the service holds no receipt for stays counted. Once privacy mode has moved past that generation,
  the settings client's cleanup fences it with the two recorded instants and settles it too,
  leaving no account where the service says nothing ran and keeping the account where it cannot
  say so. The note is written in the draft store before the record that ends the request, so a stop
  between the two leaves the request counted and the next pass writes the same note again.
- A refusal names the copy the service kept of this device's write on the copy that comes down
  beside the draft, as `Draft::retained`. `DraftSync::resolve` records the person's choice about
  that copy: it takes the copy out of the draft store and drops the one copy on the service that
  answers it. The choice is recorded before the service is asked, so a service that cannot be told
  hears of it from `SyncClient::finish_resolutions` later. A refusal whose other content never came
  down is listed in `exported` as deletable, and `SyncClient::drop_kept_copy` drops it. An
  application that holds no client for a store at the moment, as a desktop companion does between
  its passes, lists the same copies from the store with `sync::kept_copies`, which pairs each entry
  with the `SyncConflictId` that `drop_kept_copy` takes and asks the service nothing, and
  `sync::unreadable_records` lists beside them the records the store holds that this build cannot
  read, which may account for a copy that left and which nothing can describe or drop. A copy whose
  drop was chosen and not yet confirmed stays in that list until the service says it is gone;
  `finish_resolutions` is what asks again, since `drop_kept_copy` of a copy already chosen records
  nothing and returns none.
- While privacy mode is on, no draft is published and none is fetched. An answer that comes back for
  work from an earlier generation is `drafts::Published::Discarded`, or a late result for a fetch.
  The account of what left stays, and no note moves and no copy comes down.

Sealing goes through `drafts::DraftSealer`. `sync::CollectionSealer` is the implementation this
crate carries; a client that seals differently supplies its own.

## Uploads

`uploads::Upload` is one upload's plan: the content, the layout the host chose and the chunks the
host has acknowledged. `uploads::send` drives it. The reservation, the status reads and the
publication go on the session, and every chunk goes on the transfer's attachment-chunk lane, a
`chunks::ChunkLane` that `chunks::ChunkRoute` opens once the transfer is reserved. A route is
`ChunkRoute::local` for a host on this machine and `ChunkRoute::network` for a paired host.

`send` borrows the plan for as long as it runs, so a screen reads the upload from the
`watch::Sender<Progress>` it is given: the stage (`Starting`, `Sending`, `Resuming`, `Publishing`,
`Published`), how many chunks the host has acknowledged, and how many the layout has. `Resuming`
stands from a lane that failed, or a window the host refused, until the next chunk is acknowledged.
Dropping the `send` future abandons the upload: a chunk call under way resets its stream, and a lane
idle between calls ends its stream cleanly. The transfer stays with the host until `uploads::cancel`
releases it.

No chunk travels on a control connection, whatever its size. A control frame holds at most 1 MiB and
a full chunk is 1 MiB of data plus its metadata, so section 23 gives chunks a stream kind of their
own, with room for 1 MiB of data and 4 KiB of metadata, and says a control stream cannot select that
bound. On this machine the lane is a second connection to the environment's controller, at the
address `kr-ipc` names beside the control endpoint (`EnvironmentPaths::attachment_chunk_endpoint`).
It says hello like any local client and keeps the action window the host gives that connection,
adopting each renewal. A lane carries one transfer and refuses a chunk of another before it sends
anything.

- A lane that drops or will not open, a chunk the host refuses with a transient code, and a chunk
  the host answers `OUTCOME_UNKNOWN` are retried as `RequestClass::TransferChunk`. The budget is
  three retries, and progress the host confirms restores it. Before it sends again the driver reads `upload.status` and gives the plan the host's
  bitmap, so a chunk the host stored after its answer was lost is not sent twice, and the upload
  keeps its identifier.
- The plan stays with the caller. Calling `send` again with a plan that already holds a transfer
  starts from `upload.status`, which is how a lost `upload.finish` reply or a dropped session is
  settled without a second file.
- The plan records a reservation as asked for before `upload.begin` leaves, and only a definite
  answer clears that: the host's result, its refusal, or a receipt saying the reservation never
  took effect. A lost reply, an answer saying the outcome is unknown, any other receipt with no
  result and a call abandoned part way all leave the plan refusing to reserve again. Nobody knows
  whether the host holds a transfer for it, so uploading the same file a second time is the
  person's decision.
- A lane has a reader of its own for as long as it lives, as a session does. It applies each window
  the host renews the moment it arrives, ends the lane at an answer to a call the lane never made,
  and when it stops, a write the host is no longer reading stops with it. The host renews a window
  when half its validity has passed, so a call carries the newest window while the lane received it
  less than half its validity ago, and otherwise waits for the renewal; a lane whose window runs
  out with no renewal has lost its connection, and the upload opens another. The lane cannot see
  the host's clock, though: a pause before it read a window, or a suspension its clock does not
  count, can leave it holding a window the host has let expire. The host refuses a chunk under
  such a window with `PERMISSION_DENIED`, so the upload sends a chunk refused that way once more on
  a new lane, whose window the host has just issued, and stops at a second refusal in a row.
- `ChunkLane::read_chunk` hands back a downloaded chunk only when it is exactly the chunk
  `download.begin` described: its index, its length and its digest. Checking the whole file and
  writing it to a destination belong to whoever publishes the download.

### A paired host

A paired host takes a transfer's chunks on a data stream of the control connection, of kind
`attachment_chunks`, one stream for each transfer. Before it reserves or opens anything,
`ChunkRoute::network` asks the host which streams it takes from a device (`transfer.streams`). The
read is not signalled, so a refusal of it does not start the review of the connection's rights. A
host of an earlier build refuses the method as one it does not list, `PERMISSION_DENIED` with "the
method is not available", and a host that does not list `attachment_chunks` answers without it.
Both become `UNSUPPORTED_CAPABILITY`, "this host does not accept an attachment stream from a device;
update it". Any other refusal is returned as it is. A session whose transport has no data streams,
such as one to a host on this machine, is refused `INVALID_ARGUMENT` before the host is asked
anything.

A lane there is one stream, opened with a header that names the connection, the environment and
the transfer, and used one frame at a time: the chunk, then its answer on the same stream. The
stream runs under the connection's registration, grant and windows, so a chunk carries the window
the control connection's reader last received, chosen by the rule a local lane uses, and its
request identifier comes from the session's counter, so none repeats one the connection has used.
The route remembers a window the host refused as not permitted, and the lane that replaces the
failed one waits for a window with another identifier; if none arrives before the refused one would
have expired, the lane has none (`NoActionWindow`) and the driver goes on as for any failed lane.
The lane opens its stream for a call after it has that window, and not when the caller asks for
the lane: a wait for a window can last as long as a window's validity, and a host resets a stream
that stands idle for less, so a stream held through the wait would be dead when the chunk went on
it. A lane that waits holds no stream and none of the connection's four transfer slots: one that
has carried a chunk finishes its stream before the wait, between two calls, so the host reads a
clean end, and opens another for the call once it has its window. The failures of an open come
back from the call that makes it. A lane waits for a window only while it holds no stream, so that
wait learns that the connection ended from `StreamOpener::revoked()`, which resolves when the
connection's streams are revoked; a lane that holds a stream sees the connection end in its own
call.
The lane asks the transport whether this device ended the connection, as a sign-out does, before
each chunk and on every way out of a call or a wait, and stops with the reason the transport
recorded. `uploads::send` gives that reason in place of `ConnectionEnded` when a call finds the
connection ended. A reservation or a finish that was sent and not answered when the connection ended
stays `SubmissionUncertain` with its action, whatever ended the connection, and the caller asks the
transport for the reason as well. A finish the host answered unknown whose status read then fails ends
the send with the host's answer, `OutcomeUnknown` with its action. A sign-out that closes the
connection while a status read is being written gives the transport's error for that write and not the
reason; that is so of the first status read of a plan that holds a transfer and of the one after a
chunk's failure, and of no other call: during a chunk's write the sign-out gives the reason, and
during a finish's write `SubmissionUncertain`. The reason is what the transport records when it is
asked, so a sign-out that comes just after the network ended the connection is given as the reason,
here as at the lane's check.

The client bounds every wait on the host, because its stream registry holds no deadlines. The open
of the stream, which waits for the host's stream credit while it holds one of the connection's four
transfer slots and then writes the header, has thirty seconds. A chunk has two minutes from the
start of its write to the end of its answer: the write ends when the connection has buffered the
frame, so that bound covers the frame's travel and the host's turn together, and a link slower than
about nine kibibytes a second cannot carry a chunk in it. A bound that passes ends the lane, whose
stream is reset and dropped at once, so the slot is free whether or not the caller still holds the
lane, and the driver reads `upload.status` as it does after any lane that failed. A host that
gives no credit, or reads a chunk and never answers, costs each attempt one bound; the attempts
are the driver's three retries, and the upload ends with the last failure when they are spent. The
wait for a window ends with the connection: a connection that is lost during it ends the wait,
whether or not the lane has opened its stream.

A chunk the host answers `OUTCOME_UNKNOWN` is neither sent nor unsent. The driver reads
`upload.status` and sends exactly the chunks the bitmap lacks, as it does after a lost answer, and a
refused stream, such as one for an upload that has expired, ends the same way: the status read says
what became of the upload, and the header is not sent again blindly.

### A session's pictures

`Session::read_session_images` reads one page of the pictures a host lists for a session
(`session.images`). It takes the session and the cursor of the page before, or none for the first
page, and answers `SessionImagesRead::Served` with the host's page. The read is not signalled, so a
refusal of it does not start the review of the connection's rights. A host of an earlier build
refuses the method as one it does not list, `PERMISSION_DENIED` with "the method is not available",
and that one refusal answers `SessionImagesRead::NotServed`, so a caller can tell the person that
the host needs an update. Any other refusal comes back as the host's own, `PERMISSION_DENIED` in
other words included, since that is a right the connection lost; so does any other failure of the
connection. The host decides every page again for the session the request names, so a cursor taken
from another session's list discloses nothing there, and a caller that wants the list read afresh
asks for the first page again.

## Settings sync

`sync` is the other half of what a synchronisation service carries. Drafts travel through
`drafts::DraftSync`; settings and a client's own position travel through `sync::SyncClient`, under
the same compare-and-swap discipline and the same sealing seam, and both keep their request records
in one `sync::SyncStore`.

- A publication sends the object the store holds against the position the note beside it names,
  which is never the object's own revision. A revision is a fresh 128-bit value for every write
  rather than a counter, so an object removed and written again never passes through a revision it
  has already had. The fence check, the object, its note and the sealing happen under one hold of
  the store's lock, so the generation the work is admitted under is the one that was in force when
  its ciphertext was made.
- A position is where an object stands on the service: the name the service gave one write, and
  where that write falls in the collection's order. The order is the service's to state, and this
  client compares two answers by it and by nothing else. A device that numbered answers as they
  arrived would put a reply delayed behind another device's write after the write that superseded
  it, and would then compare against a place the object had already left. An object nothing has
  written yet has no position at all, so a first publication compares against nothing rather than
  against a place that stands for emptiness.
- Removing an object takes a place in that order too, and leaves no write for a name to belong to,
  so the removal's position carries the place and no revision. An object that is not there is
  therefore distinguishable from one that has never been there: the note keeps where the removal
  fell, the comparison after it names no object, and the write that follows carries on from the
  removal rather than starting the order again. An answer behind that place is still a service that
  has gone back, and a write claiming the removal's own place is still two histories.
- A refused comparison is an answer. What the service holds comes down as a `ConflictCopy` **beside**
  this device's own object, which is untouched, and the person chooses. Nothing here resolves a
  conflict, and nothing compares timestamps to do it: an object carries when it was written because
  a person choosing wants to know, not because it decides anything. Copies are bounded at section
  20's limit and the oldest goes first, so a device that never resolves them cannot spend somebody's
  storage without bound and the newest refusal is always the one that is kept.
- The service keeps a copy of the refused write as well, for the same reason, and once one object
  holds as many unresolved copies as the service keeps, a write of it that loses its comparison is
  refused outright rather than kept. So the person's choice goes to both places. A copy kept after a
  refusal names the copy the service kept of that refused write, and `SyncClient::resolve` takes the
  copy out of this device's store and drops that one copy from the service. Another refused write of
  the same object is another version the person has not decided about, and it stays where it is.
  The choice is recorded before the service is asked, so a service that cannot be asked leaves it
  recorded, a restart keeps it, and `SyncClient::finish_resolutions` asks again. A copy the service
  kept with nothing on this device to choose about, because the other content could not be brought
  down or the copy here was pruned, is named in `exported` as deletable, and
  `SyncClient::drop_kept_copy` drops it when the person asks for exactly that. None of this sends
  content, so privacy mode does not stop it.
- `SyncClient::gated` and `DraftSync::gated` give the client a `sync::PublishGate`, which the caller
  closes while it must hold back everything the client sends. This is what a caller does while a
  device is being taken out of a shared collection. The client checks the gate before reading or
  sealing any content, as well as before recording anything, so a refusal leaves no account and no
  held bytes behind. Once a send has passed the gate, it is on its way and the gate cannot call it
  back.
- `SyncClient::fetch` applies nothing. It brings the other device's object back, keeps it as a copy
  when this device holds another revision, and writes the note. Putting a chosen object in place is
  the caller's own step through `SyncStore::put_object`. Whether there is a choice to keep is
  decided against what this device holds when the answer is applied, inside the hold that writes
  the copy, because a window that stored its own content while the call was out has given the
  person two versions to choose between.
- Host grants and revocation state have one host authority, and this client cannot reach it.
  `SyncBody` has a variant for settings and one for a client's position and no others, a setting is
  text or a number or a switch, and the client holds no handle to any authority store. Text is text,
  so the narrow value type is not a claim that nothing authority-shaped can be written into a
  setting; what holds is that nothing here reads a setting as authority and there is no code path
  from this module to one. A draft is refused before the service is asked and named for the draft
  store, so there is one way to write a draft on this device and nothing on either path submits
  one.
- A note naming a write a reset or replaced service no longer holds does not resolve itself.
  `SyncStore::forget_checkpoint` is the explicit recovery, and nothing does it automatically,
  because a note that looks stale and is not is a note whose object another device has just written.
  Within one history of the collection, two answers are provably wrong rather than merely
  surprising, and the refusal says which: a service answering with a write sequence *below* the one
  the note names has gone back behind what this device already saw, and one answering with another
  name for the same place in the order holds a history that forked. A collection put back from an
  archive is neither: its answers name another history, and this client follows it (see
  [A collection put back](#a-collection-put-back)). One this device could not reach at all is
  reported as it came, because absence and unreachability are not the same answer.
- Everything this device knows about one publication is in one record, named by the request's own
  identity, and every step of that request replaces the whole of it: admitted, sent, and then what
  the service answered. A device that stops part way through a settlement comes back to one record
  saying where the request had got to, so an account of what left this device can never name one
  request twice, whatever the timing. What a settled request still owes the store, the object's
  publication record, is written from that record afterwards, and a device that stops between the
  two finishes the step the next time anything reads.
- An answer this device cannot make sense of leaves the work outstanding. Only an accepted write
  and a refused comparison say what became of a publication; anything else, including an abandoned
  call and a restart, leaves a durable record saying it was sent. What the object holds afterwards
  does not settle it: that is a fact about the object rather than about any one write of it. What
  does settle it is the request's own identity. Every exchange carries the request's own
  identifier, the service records the reply it gave that identity, and
  `SyncClient::reconcile_unsettled` asks for it back: an applied write settles as an accepted one
  and moves the checkpoint, and a refused one settles as a write that did not replace the object
  and brings the other device's content down beside this device's own. A refusal is not a claim
  that the service kept nothing. A service that stores the rejected write as a copy of its own
  names that copy, and `exported` reports it, because the ciphertext is on the service whatever
  the comparison decided.
- A service that holds no receipt for a request says so, and that settles nothing. A request still
  on its way, one that never arrived and a receipt past its thirty-day retention look the same from
  here, and none of them says the write did not land, so nothing is retried: section 23 allows an
  automatic retry only where a receipt proves no dispatch. While the generation that admitted the
  work is the one in force, the work stays counted and the next reconciliation asks again. Once
  privacy mode has moved past that generation no answer to it could ever be published, and waiting
  for a receipt that may never exist would leave a barrier nothing could lift, so this client asks
  the service to **fence** the request instead. A fence ends it: either the service had already
  decided the request, and that answer settles it, or it records that the request will never run and
  refuses anything that arrives under that identity afterwards. Only applied, refused and fenced
  release the barrier. A service that cannot be asked, for either call, leaves the work counted, so
  a cleanup reports what is still outstanding rather than assuming it is finished.
- Two answers can claim one place in one history of the service's order, which is a service whose
  history forked rather than a later state of this one. The object's own publication record can
  name only one of them, so the request that lost keeps its own record as the account of the
  ciphertext that left under it, and `exported` names both. Which of the two it is is decided in
  the same replacement that ends the request, and never again: deciding it later would leave a
  stop between the two, and a publication that moved the object's record on in between would make
  the account look like ordinary older news and drop it. A publication or a fetch that meets the
  same disagreement in its note is told, because the note is compared inside the hold that writes
  it and the next comparison may never meet it: the service can reach a later write, which follows
  from either history. A reconciliation counts them instead of refusing, because it is ending a
  barrier rather than answering one caller. `SyncStore::forget_checkpoint` is the recovery, and
  nothing does it automatically.
- A write takes the next place in the order after the one it replaced, so an accepted answer at that
  place or behind it, in the same history, is not a later state of the history the request was
  made against. The settlement records such a write as one that went into another history, never
  as applied: the request's own record keeps the account of what left, no note moves and no
  publication record claims it, and the caller is told which it was, a service that went back (a
  smaller write sequence) or two histories claiming one place (the same one). Only a write's own
  answer is held to this; a read may name the very place this device already holds, which is the
  same write said again.
- An answer this device cannot read is declined rather than guessed at. A place in the order counts
  from one, and a write that produced content is named by a revision, so a position with neither is
  the removal of the object and not somewhere a write of it landed. This client publishes writes and
  never removals: an accepted answer at a removal's place, a fetch that carries content at one, and
  anything at nought are all refused, and the work stays counted rather than being settled from an
  answer that cannot be about it.
- A fence always ends the request, because nothing executes under a fenced identity, so the barrier
  releases either way. Whether anything ever *ran* under the identity is a second question, and the
  **service** answers it rather than this device working it out. The fence carries the two instants
  the request's own record holds: when this device first signed the content away, and when it last
  did. The service admits a request only within its freshness window of the instant it carries, so
  a receipt of anything that ran under this identity would bear an instant no earlier than the
  first of those two less one window; the service keeps a mark of how far back it has swept its own
  receipts, and it answers that nothing ran exactly when it holds no receipt for the identity and
  has swept nothing that old. The newest instant keeps the fence itself alive: the service holds the
  fence until nothing this device signed can still become fresh, so no attempt can outlive the fence
  that ended it, however wrong this device's clock was when it signed.
- Where the service says nothing ran, nothing of the request is anywhere and its record goes. Where
  it cannot say so, the ciphertext may be on the service, and the record stays as the account of
  what left with no content in it. `exported` names it, and deleting it because nobody could tell
  which had happened would hide an upload rather than undo one. This device compares no instants to
  reach that: every fact in the answer is the service's, and a device putting its own clock against
  the service's could be wrong in the direction that deletes the account of an upload that happened.
- A dispatch has one owner, and the store is what records it. Sending takes an exclusive lock on the
  request itself, and anything that wants to decide what became of that request claims the same lock
  first, so two windows of the application over one store cannot each conclude about the other's
  live call. A service writes its receipt when it commits the write, so a request still on the wire
  looks exactly like one that never arrived, and the device making the call is the only thing that
  can tell the two apart. A claim that succeeds because the owner is gone permits **asking** the
  service and never concluding: what settles a request is the answer, not the absence of an owner.
- An identity another request has already worn answers for that request, and the service refuses
  the exchange rather than running it. That ends this request too: the payload did not execute and
  never will under that identity, so the work goes and nothing asks about the identity again.
  Settling this payload from somebody else's receipt would move the note to a revision this content
  never produced, and one sealing per piece of work is what makes the refusal safe to read that
  way: every attempt sends the same bytes, so an identity refused for carrying different content is
  refused for content this device never sent under it.
- A service keeps a receipt for thirty days and no longer, so it keeps a cutoff too: it refuses,
  running nothing and recording nothing, an attempt signed so long ago that the receipt of an
  earlier run of the same request could be gone, which a service clock gone back would otherwise
  admit as a first run. An exchange reads that refusal as an answer about the attempt
  (`SyncExchanged::SignedBeforeCutoff`), and the caller is told `SyncError::SignedBeforeCutoff`.
  Nothing is attempted under the identity again, signed now or otherwise, and the record stays as
  the account of what left, since an earlier attempt may have run. The cutoff only rises, so where
  every attempt the record names was signed no later than the refused one, none of them can ever
  run and the request ends at once. Where one was signed later, which only a clock corrected
  backwards between two attempts produces, it could still be on its way, so the request stays
  counted and the next reconciliation fences it at once, whatever the generation; the account
  stays whatever that fence says. Publishing again is new work under an identity of its own.
  Every other request, a comparison and so a fetch, a resolution, a status query, a fence, a read
  of key records and the offer of one, is signed when it is sent, or, for an offer, at an instant
  its caller recorded and sends only while it is fresh. The service checks freshness first, so the
  refusal of one of these says that the collection's cutoff runs ahead of the clocks, which
  nothing on this device can correct. The caller is told `CLOCK_UNTRUSTED` with the action to
  wait, and a message that nothing ran and nothing was recorded. Nothing sends or signs the
  request again by itself, and asking again can succeed only once the cutoff falls behind the
  clocks. Its status and its fence settle an offer refused this way, as they settle any offer
  whose answer never came.

`sync::StorageFeature` names the three parts of what section 18 offers: encrypted settings sync,
which is this module; history backups; and recovery material, which is what a restore without
another device needs. The last two are optional, which is what sections 18 and 20 call them, and
each part carries what a person does without it.

### A collection put back

A service restored from an archive puts every collection back as the archive held it, under a
recovery identity of its own (`services::SyncRecoveryId`). Every answer names that identity: beside
each place in a collection's order it states, and on an answer that states none, a refusal about an
object the collection never held, a status query that finds no receipt, a fence. A deployment never
put back names none. An answer without the member is declined as unreadable. Places compare only
within one history, so a place under another identity is a collection put back, never a service
that went back or forked.

- Every stored position keeps its history: a note, a request's comparison, a publication record, a
  conflict copy, and the recovery bundle's write record. A record stored before histories were
  recorded names none, which is how this client read the collection then, and a record in a
  history never put back is written without the member, so either reads as it always did.
- The store keeps, for each object, the history it reads the object's collection in and every
  history it has seen that collection put back from, and each request records the history its
  attempts were made in. Every call carries the history that was current when it left, and every
  answer is read against it, under the store's lock. An answer in the current history is read as
  above. An answer in a new history, to a call that left in the current one, is the collection put
  back: the new history becomes current and the old one never is again, and the note moves to the
  place the answer names, or goes where the answer says the restored collection holds nothing of
  the object. The object itself is never replaced. An answer from a history the collection was put
  back from, or from a new one to a call that left before the history this device reads now, moves
  nothing: an applied write is recorded as one that went into another history, its record the
  account of what left, and the caller is told `SyncError::UnfollowedHistory`.
- Nothing this device wrote is written again automatically. A write the restore lost keeps its
  account, and the next fetch or publication brings what the restored collection holds down
  beside this device's own content where the two differ, for the person to choose; both versions
  stay readable.
- A request attempted in a history the collection has since been put back from is never attempted
  again. Where the current history holds no receipt of it, a reconciliation fences it at once,
  whatever the privacy generation, and the account stays, since a restored collection's fence
  cannot say for thirty days that anything signed before the restore never ran. A draft
  publication is attempted again only in the history its attempts were made in. A draft whose
  collection was put back stays the person's own: what the restored collection holds comes down
  beside it, and nothing is submitted.
- A read of several pages, a comparison, an inventory or the key records, holds every page to one
  history, and a read that meets a restore between its pages is declined and asked again.
- A fetch that finds the collection holding no object is an answer too, and it names the history
  that holds none (`services::SyncFetched::Absent`). The store reads it under its lock as it reads
  a refusal that names no place. In a new history, to a call that left in the current one, the
  collection was put back without the object: the new history becomes current and the note goes,
  so the next publication compares against nothing, and a draft publication attempted in the
  replaced history is never attempted again. In the current history the history stays where it
  is, and only a note still naming a place in a history the collection was put back from goes.
  Either way the caller is told the object is not held (`UNKNOWN_SESSION`). From a history the collection was put
  back from, or from a new one answering a call that left before this device moved on, nothing
  moves and the caller is told `SyncError::UnfollowedHistory`. An answer that arrives after
  privacy mode moved past its generation writes nothing, the history included. The recovery bundle
  store refuses a locator that holds no bundle in another history than the one it read the bundle
  in, as it refuses a bundle put back (`RecoveryError::BundlePutBackEmpty`), before anything is
  compared.

### The key a collection is sealed under

The service holds ciphertext and no keys, so the key is the device's. It is not one of the device's
own four keypairs: those identify the device, and this one is shared by every device permitted to
read the collection. `sync::CollectionKeys` is where a sealer gets it, named by the collection and
by the key epoch, because section 20 requires a mutable shared collection to be re-keyed when the
set of devices that may read it changes, and a device keeps the key of an epoch it still has
objects from beside the key it writes under.

A key that is not held is an error. Nothing in that interface makes one: a key drawn in place of a
missing one would seal content the other devices cannot read, and from the device that drew it
would look exactly like success.

| Implementation | Where the key is |
| --- | --- |
| `sync::StoredCollectionKeys` | The device's own secret store, through `kr_crypto::store::StoreSelection`: the operating system's credential store, or the owner-only directory section 10 offers in its place, whose directory is 0700 and whose files are 0600 |
| `sync::MemoryCollectionKeys` | This process, for a demonstration or a bench. Keys are put in deliberately and reach no store |

`sync::CollectionSealer` is the sealing itself: `kr-sync-object/1` authenticated encryption, padded
to section 20's declared size buckets, producing the sealed object the service stores. It asks for
the key on every call, so a key that has been withdrawn stops working at the next call rather than
at the next restart.

### Who holds a collection's key

A settings collection two or more devices share lives in the namespace of the device that started
it, its home. Its members are the devices its signed key record names, each with the epoch's key
wrapped to its stored-envelope key (`kr_protocol::collection_keys`). `sync::membership` is one
member's side of that record: `SyncMembership` checks the records the service keeps, stores the
key it is given, and issues the next record when the owner adds or removes a device or a host
reports one revoked.

A device gets a collection key only by opening its own wrap in a record it accepted; a restore never
brings one back (see [Settings after a restore](#settings-after-a-restore)). It accepts a
record when its own entry names both of its keys; the record follows the one it holds, link by
link, each signed by an issuer the record before it named; one of its hosts reports the issuer
paired and able to manage it, with the same stored-envelope key, and nothing it recorded from a
host or a verified authority feed reports the issuer revoked (the issuer of the record that opened
the epoch passes the same test); the signature verifies; and the key it opens is the one it
already holds for that epoch, or, for a new epoch, one that differs from every key it holds and
every key it opened from an earlier record since it joined. It never accepts a record carrying a
key it withdrew: the key of a record it sent since it joined that never applied.

Adding a device and joining a collection each widen who reads a person's settings, so each is a
plan (`Plan`) the owner confirms: "share settings with *name*" on a member, with the recipient's
keys taken from its hosts' reports and nowhere else, and "join settings shared by *name*" on the
device that joins. A plan is consumed once; one swapped, cancelled, reused or expired is refused.
Removing a device needs no new confirmation, and neither does removing a device a host reports
revoked. A member never removes itself.

Removing a device gives the members that stay a freshly drawn key at the next epoch; the removed
device has no wrap of it. What it held already stays with it: a rotation takes nothing back, and
no retroactive secrecy is claimed. A record that leaves this device out ends its membership, even
when a later record lists it again: it forgets the collection's keys and reads the collection
again only after the owner confirms a join on it. So does a service that answers the collection
as absent, or with a chain this device cannot follow; that answer is recorded at once.

A host this device is paired with that did not answer, or will not list its devices to it, is
said so in the answers (`HostAnswers::silent`). The host that did not answer may be the one that lists a device, so a
device that this device's hosts vouched for at an earlier answer, and that no answering host
mentions, is not taken out for it, and the next epoch's key is wrapped to it as before
(`RecordedAnswers::retains`). Nothing is accepted, opened or added on silence: a record's issuer,
the device that opened an epoch, a device to add and the issuer of a key to open must each be listed
by a host that answered (`RecordedAnswers::passes`). A record whose issuer this device's hosts
vouched for and only a silent host lists waits for that host. It is neither accepted nor refused,
its issuer is not taken out for it, and this device builds nothing over it or over any record on top
of it, since a record built from the installed one would wrap the next key to a device the waiting
record took out. A device an answering host mentions is judged by what that host
says, silent hosts or not: one it lists without the right to manage the host, with other keys, or as
revoked is not kept. A join waits while a host is silent (`MembershipError::HostSilent`): a device
the collection lists that only that host lists has not been vouched for yet, and the first answers a
joining device records would take it out.

A collection put back from an archive names its history on every key-record answer, and the
membership file records the history its records were read in: the one its first record applied
in, for a collection this device starts; the one of the chain a join verified; and none for a
collection never put back. An answer from another history changes nothing until this device reads
the collection again there, in the same step: the record at its head and the records after it,
both in that history. Its own head found there, with the same bytes, proves that the records up to
it are the ones it holds, since each names the digest of the one before it, and the device follows
the collection there. Missing, or another record in its place, the head is one the archive did not
keep, and a record the restore lost may have removed a device, so this device is out at once, as for
a chain it cannot follow, and reads the collection again only after the owner confirms a join; a
candidate it dispatched is settled first, as always. Two reads answered from two histories record
nothing (`MembershipError::PutBackWhileRead`), and the step is asked again. A membership listing
entry is news to this device when it names another history, whatever its revision, or a later
revision in the same one (`MembershipListing::names_news`): a reason to refresh, and nothing more.

Every record this device issues takes the next epoch and a freshly drawn key, an addition
included. It wraps the key in use only for the devices its installed record lists, so a record
that is sent and never applies, whose wraps a service could still hand out, carries no key anybody
writes with. A new member reads the settings once a member seals them again under the new epoch.
Records another member issues at an unchanged epoch, which only add members, are accepted as
before. A service can still hand out the wraps of such a record, and another member could carry
its key into a record of its own, so when a record this device sent settles without applying, the
write that settles it withdraws its key: no record carrying that key is accepted, whoever issued
it, and the device rotates away from one as from any record it refuses. The withdrawn keys last as
long as the membership; a new join starts with none.

The membership file keeps ten facts: the join record, the installed record, the head, the host
answers, the pending removals, at most one pending addition, at most one candidate record with its
request identity and dispatch mark, the keys withdrawn since the join, whether a join awaits the
owner, and the outcomes not yet shown; and beside them the history its records were read in.
`SyncMembership::step` runs one row of the reconciler at a time and makes at most one durable
write, so a restart resumes where the file says; the module documentation has the rows.
Publication into the collection is open only while no removal is pending, no candidate stands, no
join awaits the owner and the newest record this device has is the one it installed
(`SyncMembership::publishes`). A candidate is sent once, after its dispatch mark is written; an
answer that is lost is settled by the request's status and then its fence, and where the service
no longer holds the receipt, by the record after the candidate's base. A dispatched candidate
leaves the file only through that settlement. A device that is out still settles it first, by
status and fence, sending nothing and moving no head, and only then forgets the collection's keys;
a join or a new collection waits for both, so nothing it sent can still run in the membership that
follows. A change is reported done only at a head fetched after the change was recorded.

The file is replaced whole: written to a temporary name, flushed, renamed over the old one, and the
directory entry flushed too, so a write the reconciler has returned from survives a power loss. On
Windows the entry is flushed through a handle on the directory that may add a file to it, which is
what the operating system asks of a flush there. A crash of the process alone loses nothing on
either platform.

Two limits are stated rather than closed:

* A device revoked at a host but not yet removed by a record this device accepted is still a
  member. A device that has not received a revocation cannot act on it, and a hostile service can
  hold a removal back; it can deny service, but it cannot keep a key an honest member rotated away
  from it.
* A member that passes the host check and reuses key bytes where this device cannot see them, in an
  epoch it was not a member of or one from before its current join. Such a member could as well
  hand the key, or the settings themselves, to a removed device.

The reconciler's exhaustive test runs a bounded model of its world over the reconciler itself: every
reachable combination of the file's facts under the owner's changes, other members' records (a
faulty one among them, which may carry the key of any record this device sent), host and feed
revocations, lost requests and answers, expired receipts, a service that answers as if the
collection were gone, and crashes, with every state checked against the invariants and every state
settling once events stop. Its nine configurations run with
`cargo test --release -p kr-client --lib membership::exhaustive -- --ignored`; the two smallest,
and one run for each rule the test can weaken, run with the rest of the suite. Its service is never
put back; what a device does with a collection put back is tested over the same reconciler by the
scripted tests under "A collection put back" in `crates/kr-client/tests/membership.rs`.

### Privacy mode

The host records a privacy generation and drives every subsystem through the same four steps. This
client is one of those subsystems, in plain methods that take the generation as a number, because a
client never depends on a host crate:

| Method | What it does |
| --- | --- |
| `fence` | Stops production at the generation. A publication after it is refused. |
| `cancel_undispatched` | Discards the ciphertext of every request that was admitted and never sent, reconciles what had already been dispatched and counts whatever the service could not account for. It reports what that reconciliation established as well as the total. |
| `remove_retained` | Removes the conflict copies, the checkpoints and the work that never left, and reports the bytes and records it actually deleted. It reconciles afterwards, so the ciphertext of a request nothing can account for goes as well. Work admitted under a later generation is another cleanup's. A draft's note and the copies kept beside a draft are the draft store's, and this leaves them where they are. |
| `reconcile_unsettled` | Asks the service what became of every dispatch this device has no answer for, under the identity each request carried, and settles it. A service that cannot be asked leaves the work counted rather than failing the step. A draft publication is settled here once privacy mode has moved past the generation that admitted it; before that it is the draft half's, through `DraftSync::reconcile_unsettled`, and this counts it as unresolved. |
| `outstanding` | How many dispatched publications, settings and drafts alike, have no settled outcome, read from the durable records rather than from what is running. An abandoned call, a failed connection and a restart all leave one counted, and a record this build cannot read counts too. Cleanup is complete when it is nought, and it reaches nought after a lost answer because the two cleanup steps reconcile before they measure. |
| `kept` | What stays, and why: the device's own settings, the labels the person pinned, and the record of what has already been published. |
| `exported` | What has already left, shown rather than claimed to be erased: a write the service accepted after the fence, a refused write the service kept a copy of, a dispatch nothing has established the outcome of, and a request ended too late for a receipt to say whether it ran. Suppressing a result does not undo an upload. A copy the service kept of a refused write is the one entry marked deletable, because the service drops such a copy when asked and `drop_kept_copy` is the asking; nothing else is, because this client publishes writes and offers no operation that removes a published object. |
| `accepts_result` | A result is published only under the generation in force. An answer to work admitted earlier is discarded and moves nothing. |
| `resume` | Turns production back on under a generation of its own. It reconstructs nothing that was omitted. |

A pinned label is kept until the person clears it. `publish` does not filter anything on the way out,
because what goes to the service is the record on disk; while privacy mode is on it refuses the whole
publication, so no pinned label leaves, and the device's own copy keeps the labels, so turning
privacy mode off has nothing to reconstruct.

A publication that has left cannot be taken back. It is recorded as dispatched before the call
leaves, so a cancellation counts it rather than discarding it and a restart does not take it back as
though it had never gone; its answer is then refused by the generation rule instead of published.
What ends such a request is an answer about the request itself, and a cleanup is complete only when
every one of them has one.

## Controls

The document node union, the control model and the visibility grammar are the package contract's, in
`kr-plugin-sdk`. `controls` is the client's half of the same contract.

- `controls::read_document` turns what arrived into things this build can draw. A node kind it does
  not know becomes an unsupported-content block that names the kind and carries nothing else: no
  source, no stylesheet, no module, no address and no markup. It offers no control, so a newer
  package cannot reach an action through a node an older client cannot read.
- `controls::evaluate` decides visibility from a state a caller supplies. Absent is not false: a
  client that has not been told whether the person holds the input lease does not know, and a
  control whose visibility turns on that is hidden and says which fact was missing. Guessing false
  would, under a `not`, show a control the package meant to hide. A predicate outside the grammar's
  depth and width bounds is hidden and reported.
- `controls::invoke` produces the invocation: the control, its revision and the registered action it
  names. A hidden or disabled control produces none.

Hiding is a courtesy either way, and it is a client-side one. The invocation `controls::invoke`
produces is the client's own value, and `plugin.action.invoke` carries neither the control nor its
revision, so this host cannot recheck the condition against the control the person saw. What it
checks when the call arrives is the action's registration, its class's rights, the grant, the
revision of the binding the caller saw, the draft and the resource ([the plugin
reference](../plugins/README.md#controls)). A control this client shows that it should not
have is a control whose action runs when those checks pass.

## Pairing

`pairing` is the side of pairing that runs on the device being added, and on an owner device when it
answers its hosts. kr-pairing holds the state machines and the proofs and no transport; this module
runs the candidate's half over the transport a host serves. A front end builds one `Pairing` from
its parts (the device's keys, its attempt budget and clock, how it opens a room, how it reaches a
host, and its records of paired hosts) and calls `pair_by_code`, `pair_directly` or `resume`.
Progress arrives on a `watch` channel as `AttemptState`, and an attempt that fails ends as a
`PairingFailure`. The ending also says how the attempt was made and, for a code, which service it
went through, so a front end names that service and asks for a direct invitation to be pasted again
rather than for a code. Neither carries a secret, a key, a transcript, a challenge or a proof, so a
front end can hand them to a screen as they are.

A code goes through one room socket. The device sends the four locator characters, and nothing else,
to the rendezvous service it is set to use, at `/api/pair/room/<locator>/candidate`, directly and
over TLS checked against the platform's trust (see `services::http` below). A host opens its end of
the room the same way, through the proxy its configuration selects when it selects one: the socket is
then an HTTP `CONNECT` tunnel with the room's TLS inside it, so the proxy sees where the socket goes
and nothing that travels on it. kr-pairing charges the attempt budget before that lookup, so a service
that cannot be reached still costs a try. The exchange then moves to iroh, to the endpoint the
host's authenticated bundle pinned, and `pair.finish` is sent only once the device has checked that
the live peer is that endpoint. A direct invitation goes to `pair.redeem` under the same check, and
no proof leaves the device for any other peer.

A device with no lease with a host cannot be carried by a managed relay. So when it dials a host, it requests a pairing admission from the managed service (`services::admission`). `IrohLink::admitted_by` gives the link a `PairingAdmissions`. These `PairingAdmissions` contain the service origin and a `ManagedPairingAdmission` that signs with the devices authorisation key. The device will send one request for each relay whose host is the host of the service origin or a subdomain thereof, among the relays in the network configuration of the invitation (at most 3). It will never name a relay that is not the managed service’s own to the service. Each request will be sent in a separate task. The dial will wait for at most two seconds for all of the requests to complete, but will continue even if not all of them complete in time. Once a late answer is available it is kept and will be used for the next attempt.

Results are cached per relay and host. Admissions are stored until 30 seconds before their end time. Refusal is stored for the amount of time suggested or 60 seconds, whichever is greater, and a dial that starts after the suggested time, or after 20 seconds when none was suggested, asks again. Answers that indicate that the pair needs no admission are stored for 60 seconds. Answer that indicate that the relay is not managed are stored for 10 minutes. When a dial is left in doubt (including one canceled by route timeout), a later dial asks again after 20 seconds, at most 3 times. A service that answers 404, or refuses the request or the caller, is left alone for 10 minutes. While a service is left alone, every refusal that stands is kept until that time ends, including one that a request already on its way brings back, so a failed dial is still explained by it and is not reported as an unreachable host. A longer delay that the service named keeps the refusal longer. If the device attempts to request an admission 3 times and does not make a connection, it will wait for 10 minutes from the time of the last request to request again, and a refusal from the service stands as the reason until then. If the service is either spent or unreachable, it will not block dialing.

While the release gate is closed (the signed release matrix lists no tier for this build), a dial for the service's relay sends no request, makes no count of asks and leaves the entry as it was. The cache reads the gate at each dial and at each report and keeps no verdict. A skew is therefore reported as soon as it is found, whatever the service's delay, the asks used up or a request on its way, and it is gone as soon as it is cleared. An admission that the cache holds and that has not ended, or an answer that says the pair needs none or that the relay is not the service's, stays the service's word until it ends, and the report says nothing of a skew until then. A closed gate makes no ask, so nothing renews a not-managed answer: after its 10 minutes a lost dial through that relay is reported as a skew. If a skew appears between the cache's look and the request, the request's own check withholds it: nothing is sent, and that outcome is the only thing the cache takes for the gate's refusal, whatever the gate reads when the cache keeps it, so a refusal or a failure of the service that lands while the gate is closed is kept as it would be with the gate open, with the delay it names. The cache counts a withheld request as an ask that failed, except that an admission it holds stays the service's word and a dial asks again 20 seconds after the failure, in the admission's last 30 seconds too. When the count was the third with no connection, the next ask waits 10 minutes, and a stop of requests holds the ask back as it does for any other ask. A renewal that fails at the service replaces the admission, as at any other time.

If the first dial attempt of a route fails with `host_unreachable`, and the relay for that route has a cached negative admission, the dial error for the route is changed to `relay_capacity`. This indicates that the managed relay does not have capacity for the device to pair, but other paths such as the host's own network or a direct invitation may still work. Only the first dial attempt of the direct and code routes asks whether the relay refused for lack of capacity, not subsequent failures.

If the release gate is closed when that first dial attempt fails, the dial error is `release_skew` instead, whether or not a refusal is cached, unless an admission or an answer that needs none still stands: that is the service's word until it ends, and the error stays `host_unreachable`. It holds no wait. It lists the paths that the signed release matrix names and this client knows, in this client's own words: a direct connection between the devices, a relay that the host's owner runs, and a discovery server that the host's owner runs. The dial itself still runs after a skew, so the person sees the error when the route's own deadline ends the dial.

Every host is reached through one dialling endpoint. `EndpointPool` binds it at the first request
with the device's one transport key, an empty relay map and no relay or discovery service of its own.
A host enters the endpoint when the device first dials it. Its Pkarr resolver and DNS origin are
registered under the host's endpoint identity, and an address lookup is asked about the identity of
the host that owns it and about no other. For a host that a paired record names
(`HostLink::connect_paired_transport`) the host's relays go into the relay map at that first dial,
so the map holds the relays of the hosts the run has dialled and no others. A host that a pairing
invitation names (`HostLink::dial`) enters with its lookups only: its relays stay out of the map
until the pairing completes and the device dials the host as a paired host. So does the host of a
recovery, the connect that a device makes as the identity derived for it before any record holds
that identity: its credentials name no pairing, the dial enters the host with its lookups only, and
the pool keeps no pairing for it, so a recovery that does not complete leaves nothing behind for the
forget of a later pairing with the host to miss. The pool refuses the recovery when the person
forgot that identity. Dialling a host again with the same services changes nothing, and a changed
configuration for the same identity replaces what that identity had.

A key holds one endpoint on a relay at a time, and with one endpoint for every host that holds by
construction. No request for one host refuses, closes or restarts the connection of another, and a
pairing attempt, an owner's review, a visit and a push registration do not hold the endpoint. The
requests of one host wait for each other while the host is introduced: a dial holds the host's own
lock until its introduction ends. Requests for different hosts share two waits: the device lock,
which a first bind and a close hold, and the transport's turn at the relay map.
`HostLink::forget_host` takes a host the person forgot out of the endpoint:
its lookups, and each relay that no other host names. A connection to that host that is open stays
open until whoever holds it closes it. The pool marks the forgotten pairing by the identity its host
gave the device and refuses a dial under that pairing. Each introduction of a host and each removal
of one holds that host's own lock, which a dial takes before it decides, so the two never overlap: a
visit that began before the forget either finishes its introduction first, and the forget then takes
the host out, or waits for the forget and is refused. A caller that stops waiting leaves nothing
behind that the forget does not remove. A forget waits for the introduction of its own host and
for those two shared waits, and not for another host's lock. A new pairing with the same
host has an identity of its own and is not refused, and the host stays in the endpoint until the
last pairing that introduced it is forgotten. The pool
closes its endpoint only when `EndpointPool::close`
is called and when the run ends. `close` waits until the endpoint has finished closing, so that no
second endpoint holds the key beside it, for a caller that awaits it to its end; a caller that drops
it part way leaves the endpoint closing, and the next request binds another beside it. The next
request after a close binds a new endpoint and introduces its host again.

The verification value is computed here, from the transcript, and grouped `f3c1 46fd` by the
function the host and the command line use. The device shows it only once the host's answer to
`pair.finish` names the same value; an answer naming another ends the attempt as `host_mismatch`,
and nothing is shown.

`invitation` reads the one invitation text there is: unpadded base64url over the canonical KR-CBOR-1
payload, the text a QR code carries. The older JSON forms are not invitations. A code payload that
names a service other than the one the device is set to use says so, and a front end asks the person
before it opens any connection there.

Every wait has an end. A code attempt may recover an answer it lost until the invitation's five
minutes and one more have passed; a direct one until the invitation's own expiry and one more
minute. Each wait for the host inside that is bounded as well, so a host that stops answering ends
the attempt instead of holding it open: as `timed_out` during the exchange, and as
`approval_unknown` once the host may already have added the device, because then nothing the device
can see says whether it did. A refusal is read from what the host sent, never from what the
transport concluded about the connection. An attempt still waiting for its owner is kept in
`paired`, and `resume` takes it up after a restart; a device the host committed while it was away
finds its record and confirms that instead.

While it waits for the owner, the device asks `pair.status` every three seconds. A host answers an
unpaired connection four times in any ten seconds and sixteen times in all, and ends it a minute
after it answered the connection's handshake. So the device counts its questions the way the host
does, counts that minute from before its offer went, which is never later than the host, waits when
the window is full, and asks nothing on a connection after its last call, ten seconds before the
host ends it. From four questions before the end, by count or by time, it opens a fresh connection
before each question, asks there, and changes to it once it has answered. A host that commits the
device tells only the connection that carried its proof what it became, so the old connection is
then the only place to learn it without the recovery below. The device keeps its last question
there while fresh connections fail, and asks it at the last call. A question that would leave the host's window no room at the
call is kept for the call instead, so the window always has room for the last question when the call
comes. The device waits at most ten seconds for an answer, so from ten seconds before the call it
asks nothing there but the kept question. Every other step it takes before the call ends by then,
its pause after an answer included, and the kept question does not wait for that pause: the device
is free when the call comes. A look for a fresh connection takes time, so after one that fails the
device plans its next step again from when the look ended. A device that is late for the call all
the same, by more than a second, lets the connection go instead of asking a question the host may no
longer be there to answer. Ten seconds before the attempt's own deadline every answer is final, and
from then on the device asks the connection it holds at its usual pace and looks for no other. A
host that refuses a question with `PERMISSION_DENIED`, as it refuses every question that a fresh
connection of an endpoint it has paired asks, may have committed the device on another
connection, so the device then connects as the identity derived for it (from the invitation's
identifier and its own authorisation key), which the host answers only for a device that proves that
key, and asks `pair.status` there. It writes the host's record only when the host answers on that
connection. A recovery that reaches no host leaves the attempt waiting, after a rest that grows with
each recovery lost in a row, until the deadline; it ends by the cutoff of the question the held
connection keeps, so that question is still asked. A refusal of the connect with a code that permits
no retry ends the attempt as `approval_unknown`, and no refusal of `pair.status` does, because
none is the host's word about the commitment. A commit made after the last question on the last
connection opened before it, while no new connection opens, is one the device cannot learn of by
itself, and the attempt ends as `approval_unknown`. A
change of connection is not a lost connection, and the device does not show it as one. A host that
turns a question away as too soon keeps the connection. It counts the questions it refuses as well,
so the device waits twice as long after each refusal in a row, however long that grows, up to the
attempt's own deadline and the connection's last call.

`owner` is the owner device's half. It reads `owner.confirmation.pending` over the device's
authorised session, checks each challenge against what it would authorise, and describes it in one
line: what, on which host, and for how long. A challenge whose display does not match its digest is
marked as one this device cannot check, and nothing is signed for it. The platform's ceremony is a
trait the application implements, and names itself as a `CeremonyKind` (Touch ID, Face ID, the
password or passcode, Windows Hello, a phone's strong biometric or screen lock, or none); it is
asked with that line and the challenge's remaining lifetime, and only a confirmation inside that lifetime is signed, on `owner_device_presence`, and
completed. Only the host's own definite refusal makes a review "not confirmed". A host that says
nothing for ten seconds, one that replies that it does not know what came of the answer or that it
cannot take it now (a transient code), or a connection that ends after the answer went, may still
have taken it: the device asks what the host lists, and the review is "confirmed" when the challenge
is listed as answered and "unknown" otherwise.

## Managed services

`services` holds one trait per managed service section 17 names (account login, relay leases, push,
encrypted sync and backup, managed inference), and `ServiceClients` holds one optional
implementation of each. Encrypted sync and backup holds three clients: a device's settings sync, and
the managed storage and backup manifest clients a host uploads its backups through. It counts as
configured when any of the three is held.

`services::account` is the account sign-in: the authorisation request a
system browser is handed (S256 PKCE, a fresh state and nonce, the registered redirect byte for
byte), the checks on what comes back (the redirect, one of each parameter, the state, the issuer,
then a code used once), the exchange with its ID token checks, and `SignedInAccount`, which keeps
the grant in a secure store under one lock across refreshes, sign-outs and restarts, revokes on
sign-out, and is the `AccountTokenSource` every managed resource asks for a token with the scope it
needs. `services::relay` is the relay-lease client, because a lease is the one
managed resource a client cannot do without and still use a relay at all, and `services::voice` is
the voice broker. `services::authority` carries the durable authority feed, where a remote owner
publishes a signed revocation request and the host that owns the feed acknowledges what it applied,
`services::mailbox` carries the encrypted mailbox, `services::sync` carries settings sync,
`services::storage` carries managed storage and `services::backup` the backup manifest. All five sign
through `services::signed`, which is the one credential every method of the section 23 `Services`
group is proven by: the gateway origin, the method, a fresh nonce, the time and the digest of the
canonical request body.

`services::machines` is the account's list of computers. `MachineService` publishes this computer's
own listing, reads the list and removes an entry. The service is not trusted for admission: a list
never admits a device, and pairing does. The answer `PublishState::Listed` is the service's word. It
does not prove that this grant's entry stands in the list, because a publish that a later sign-in
superseded is answered `listed` with nothing changed. The host's `machine-listing` check in
`kr doctor` says the last result the service confirmed for the sign-in the host holds now, and what
the host itself knows (no sign-in is held, or a sign-out is not settled with the service); before
that sign-in's first answer it does not apply.

The three routes of `services::machines` carry the account's token in two ways. The list and the
remove carry the token and no signature. A publish carries the token and the host's signature over
its body. The service's metadata document, which names the scopes the service offers, is read with
no credential at all. Every path, name, bound and shape of those three routes is in one file of the
module, `wire`. The metadata document's address is the one address of the contract that is not
there: `services::account` reads it, and `wire` takes from it only the list of offered scopes.

A queue of revocations that holds one entry naming a client this build does not know cannot be
read, and the error does not say which entry it is. While the queue cannot be read, four things
fail with a storage error: recovery, a send, a sign-out, and a sign-in that replaces another. The
one that failed sends nothing and changes nothing. In an application a token is still handed out
from the stored grant, and a refresh that the service refuses with a token left over fails too,
because that token needs the queue. The computer's host settles the queue once in each run of the
daemon. If that fails, it tries again at the next request for a token, the next sign-in that is
finishing, the next sign-out, or the next look at the sign-ins held, so on a computer each of those
fails until the queue can be read. Once the queue is settled, a request for a token does not settle
it again in that run, and neither does a look at the sign-ins held. However, if the host commits
changes and the store cannot determine if the commit succeeded, then it does settle the queue
again. The queue itself is not that settlement. Each sign-out sends it again, and so does a
sign-in that replaces another, a refresh that the service refuses with a token left over, and a
sign-in that was turned away. Each look at the sign-ins held reads it.

`SignedInAccount` signs in as one of three clients, `Mobile`, `Desktop` and `Host`, and revokes a
grant as the client the grant was issued to. While a sign-out has asked for the account's lock and
has not finished with it, a call that would start a token refresh is refused with
`ResourceUnavailable`. A token that is still fresh is handed out as before, and a refresh that has
begun runs on, so that the sign-out ends the token that refresh stored.

`services::push` is the push gateway's client. `signed_push_request` is the one place a push request
is built and signed, for whichever side sends it: the installation's key signs the registration and
issue calls, and the host's key signs renewal and revocation. The daemon's senders and a phone's
installation both build through it, so their requests cannot differ. `InstallationSigner` signs a
managed-service request and the answer to a registration challenge, and refuses a statement under any
other domain. `PushService` is the push slot of `ServiceClients`, and `PushGateway` implements it. It
is what an installation calls: `propose` sends a registration token and says whether the gateway sent
its challenge, `answer` presents the signed answer and activates the binding, and `issue` asks for a
delivery credential scoped to one host. The credential comes back once, and a rendering of it or of
the request that asked for it carries none of it. A phone's receiver does not use this client. It
reaches the same builder through one Rust function and reads only the installation's authorisation key
from its store (`kr_crypto::store::load_authorisation_key`).

A request for something an account owns, rather than the key that asks, carries a second
authorisation beside that credential. `signed::AccountAuthorisation` names a token source and the
scope the resource reads; the token the source holds at that moment is taken before the request is
signed and travels as its `authorization` header, and the signature covers none of it. The same
call says whether a request that went unanswered ever left this device: `Unanswered::NotSent` for
everything refused before the transport is given the request (a body it cannot write, a token its
source will not give, a credential it cannot make or that falls outside the service's clock window,
a request larger than the method admits), and `Unanswered::Sent` for everything after, an answer it
cannot read included. An authorisation made for one purpose asks for that purpose alone:
`AuthorisationRequest::asking` asks the identity and refresh scopes and the resources its caller
names, so a device restoring from a recovery kit asks for `backup.restore` and nothing else, while
`AuthorisationRequest::new` is the application's own sign-in and asks for what it always has. That
sign-in never asks for `backup.write`. `AuthorisationRequest::with_recovery_backup` does, with every
scope the application's sign-in asks for before it, because the grant it leads to replaces the one
the device holds: it is the second authorisation the person makes when they turn recovery-enabled
backup on, and the sign-in the application makes again while backup stays on.

A gateway in front of a managed service answers 502 or 504 when the service's answer did not reach
it, and it can do that after passing the request on. Such an answer, with no envelope of the
service's (for the account service, no OAuth error of its own), says nothing about what the service
did, so every client reads it by whether its request may have run. Where it may have, the answer is
`OUTCOME_UNKNOWN`, or for a voice start the unknown creation it already has a state for, and nothing
sends the request again by itself. Where sending it again is safe, the answer stays
`UPSTREAM_UNAVAILABLE`, which an idempotent read may retry. The account service's code exchange and
refresh may have run: a code is spent once, and a refresh token rotates on every use and revokes its
family when a rotated token is presented again. A refresh whose answer was lost after the service
rotated the token therefore ends the sign-in: the device still holds the spent token, its next
refresh presents it, the service revokes the family, and the person signs in again. Nothing short of
that recovers, because the new token was only in the lost answer. A voice start may have started a
call, and a relay lease request may have issued and installed a lease. Of what `services::signed`
carries, which it decides for each request from its method and the body its signature covers, a
storage deletion, an authority-feed change and a settings-sync exchange that names no request
identity may have run and are not safe to send again: the service keeps a deletion's first target
only for the signature that asked for it, a delegation has nothing to tell a repeat from a later
change, and an exchange no receipt can settle would be a second write. Everything else it carries is
safe to send again, because it is a read, an authority-feed read included, or the service answers a
repeat of each of its operations without a second effect: a delivery by its envelope identifier, a
settings-sync request by its identity, a manifest by its generation, an upload part by its number.
So are a revocation, the identity and usage reads, the voice terms and closing a voice call.

A request that is safe to send again goes once more when the service asks for it. The service
answers `SERVICE_UNAVAILABLE`, which this client reports as `SERVICE_CAPACITY`, with a delay, when it
did not carry a request out or did not finish answering it in time, and either way the same request
may come again. When that delay is at most `retry::MAX_AUTOMATIC_DELAY`, `services::signed` waits it
and sends the request once more, signed afresh with a nonce of its own, at the same instant when the
caller stated one. The second answer is the answer, whatever it is: its data, a refusal, or a second
`SERVICE_CAPACITY` with its own delay for the caller to act on. There is never a third send, a
request that is not safe to send again is never sent again, and every other refusal is the answer
at once. A caller that holds every question it asks to the delays a service names (the host's storage,
backup manifest and authority feed clients) builds its clients with `leaving_delays_to_the_caller`, and then the
first answer, delay included, is the answer.

A caller of `services::relay` finds out what became of a lease request whose outcome is unknown
before it asks for anything else. Three answers leave it unknown: one that went missing, a success
the client cannot read, and the service's own `INTERNAL`, which the service can answer after it
reserved bytes and installed a lease. The caller sends the same request again, with the same signer,
payer, pair, direction and cumulative ceiling: a pair that already holds a lease on a live
reservation is answered with that lease and no more bytes held, a first request that issued nothing
is answered with a new lease, and either can be refused. The caller then uses the lease it is given
or ends it. A revocation whose answer went missing, or that the service failed while it handled, is
asked again as it was, because a repeated revocation finishes whatever the first did not. Its answer
names the settlement as it stands, or none when the relay confirmed the revocation and the charge is
not known yet; asking again learns the charge.

A mailbox is addressed by the identifier of the recipient's stored-envelope public key, and every
paired peer of that recipient knows that key, because it is what they seal to. So possession of the
private half is what distinguishes the recipient: the first read of an unclaimed mailbox is
answered with an ephemeral X25519 challenge, and `MailboxClient::read_as` answers it from the
recipient's own key pair and reads once more. What leaves the device is one value bound to that
challenge, that mailbox and nothing else; the private key stays where it was. The claim settles on
the key that answered, so a mailbox is read and acknowledged by one device and a peer that knows
the public key is refused rather than served.

`services::mailbox` seals nothing and opens nothing: `kr_crypto::envelope` produces and opens
envelopes, and `services::mailbox` carries them. Everything outside the box stays untrusted on the
way back. The routing record selects a sender's key out of the paired set rather than supplying one,
the fields outside the box are held to the fields inside it, an identifier already accepted is
refused by the reader's own replay ledger, an item whose envelope the client cannot decode (a
routing record that names a payload kind this release does not know) is dropped and acknowledged
with its page, and the bytes a mailbox counts are the declared size bucket rather than the length of
the plaintext padded into it.

`mailbox_reader` applies those rules in one place, for the host's reader and the companion's.
`read_mailbox` makes one pass for a reader that implements `Reading`. Each pass takes the senders
the reader has paired with and the identifiers it has accepted from the reader's own records, then
reads the mailbox page by page. It opens each item against the clock at that item, and it writes each
accepted identifier down before it does anything with the item. It acknowledges a page to the
service only when every accepted item on the page is on record. When a write fails, the pass ends
with that page unacknowledged, and the items accepted before the failure have already been handed
to the reader, so a failure on a later item does not lose them. A pass reads at most 16 pages. The
reader keeps its own storage, transport and wait, and honours the delay a service asks for.

`services::authority` also seals the announcement a caller places beside a feed change
(`FeedAnnouncement::sealed_for`). Its payload is empty, and it expires 55 minutes after it is sealed.
The service declines an announcement that expires more than an hour after the service's own clock:
it commits the change, places no announcement, and reports the announcement as declined beside the
change. It admits a signed request whose time is up to five minutes ahead of that clock. An expiry
of 55 minutes therefore stays within the service's bound for any sender whose request the service
admits, as long as the sender seals the announcement on the clock that signs the request, no later
than it signs it.

`services::http` is the exchange underneath them: `HttpService` addresses one gateway origin, which
it compares as a parsed scheme, host and port before it makes contact, and refuses an address that
carries credentials or that uses plain HTTP anywhere but loopback. Certificate and hostname
verification stay on. Connect, read and total deadlines are finite and the total one covers reading
the answer, so a call either has an answer or a failure. The read deadline runs from the start of
the request, connection included, until the answer's head arrives, and then over each read of the
body. An answer is read under the bound its
operation states, measured as the bytes arrive rather than from the length the sender claimed, and
an answer past it is refused rather than truncated. It follows no redirect, keeps no cookie and asks
for no compression. It goes through the proxy its caller names, or directly, and never through one
the environment names: a host passes the `network.proxy_url` its configuration document selected
when the daemon started, and a device, which has no such document, passes none. `client_builder`
starts the other HTTP clients the product builds, such as the host's fetches from plugin
repositories, on the same two rules, and leaves their deadlines to them.

The certificates these clients trust are the platform's (`platform_tls`), and the room socket and the
host's mail submission verify with the same configuration. On macOS, Windows, iOS and Android it is
the operating system's own verifier, whose trust settings a person manages there. On Linux it is the
distribution's certificate store, read from the places distributions keep it: the first bundle that
exists among `/etc/ssl/certs/ca-certificates.crt`, `/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem`
and the others the platform verifier's own probe looks for, and every file in `/etc/ssl/certs`,
`/etc/pki/tls/certs` and `/etc/security/certificates`. `SSL_CERT_FILE` and `SSL_CERT_DIR` are not
read. While either is set, the platform verifier would trust only what it names, and an inherited
variable would then decide who can answer for a service. So an authority given only through one of
them is not trusted until it is installed in the system store, with `update-ca-certificates` or
`update-ca-trust` for example, and `kr doctor` says the same. The network endpoint is not one of
these clients: it verifies its relays and Pkarr servers against the public anchors and any relay
trust anchors its configuration names (see the transport guide).

The service sees one request at most for one dispatch, which is what keeps a request identity and
its receipt simple. The transport never sends again a request that may have reached the service:
`retry` decides whether to ask again, with the failure's class in view. Connections are pooled, so
several service clients over one gateway are one set of connections rather than one each, and a
pooled connection can be taken away between one request and the next; the HTTP library may open a
new connection for a request of which it has written no byte, which is not the request arriving
twice, because it never arrived. For the same reason a connection that could not be established,
because the connect deadline ran out or the connection was refused, reset or closed while it was
being established, is tried once more on a new one, within what is left of the total deadline. A
certificate or TLS protocol failure and a name that does not resolve would be the same the second
time, so they are not tried again.

A failure the connector itself reported (an address that could not be resolved, a connection
refused, a handshake that failed, an establishment that ran past its deadline) says the request was
not carried out, because none of it had been written. Every other failure says the outcome is
unknown, and that includes this client's own total deadline running out while the connection was
still being established: saying "unknown" about something that never left is the safe direction, and
saying "no effect" about something that may have arrived is not.

Beside the class, every failure of an exchange names the phase it happened in: the connection being
established, the request on its way to the service, the answer arriving. That is what makes a
deadline legible, because "it did not finish in time" leaves a caller guessing which deadline ran
out and how much the service had already seen. The phase is also what a client shows a person while
a call is in flight: `ExchangeProgress` is told when an exchange starts and when the answer's head
has arrived, it carries the phase and nothing else, and a transport nobody asked reports nothing.

Nothing that travelled is written down. The transport emits no diagnostics of its own, and in
`services` the bytes of a request or an answer, a credential, a signature and a header value are
held only in types that write their own `Debug`: what a rendering carries is the operation, the
class and the length.

`services::json` is the one reader of what a service answers. Every service client here reads an
answer through it, and so does the host where it reads the gateway's answers itself. It refuses an
answer in which any object names one member twice, at any depth and whatever the member, before
anything reads a member of it, and it compares names as the strings they decode to, so `"a"` and
`"\u0061"` are one name. Such an answer says two things at once: one reader would keep the first
value and another the last, and neither is an answer the service gave. The envelope that
`services::signed` reads is closed too: `ok` with `data`, or `ok` with `error`, and no other member
beside them. A refused answer is treated as any answer its client cannot read. Where the status
decides that, as it does for the signed calls and relay leases, a refused success is an unknown
outcome that nothing retries by itself. The failure names the rule the answer broke and where,
never what the answer held.

`services::SyncBackupService` is the sync and backup trait: a compare-and-exchange over opaque
bytes where every exchange names the request as well as the object. An exchange is answered with
`Applied`, carrying the position the service put the write at, or with `Refused`, because a refusal
is an answer and not a failure, and `Refused` names what the service kept of the rejected write.
`request_status` answers about that request afterwards, from the receipt and never from what the
collection holds now, adding `Unknown` for a request the service holds no receipt for and `Fenced`
for one it will never execute. `fence_request` is how a caller reaches that last answer: it never
says it does not know, so a request can always be ended. It carries the earliest and the latest
instant an attempt was signed at, and it answers whether anything ever ran under the identity.
The service is what states that, from records only it holds, and the caller does no arithmetic of
its own. Every exchange is signed with the instant its caller states rather than one the
implementation reads, because those are the instants the fence presents afterwards. `resolve` drops
the copy the service kept of one refused write once the person has chosen, and answers a copy that
is already gone the same way, so asking again is safe. `compare_exchange_dispatched` is the exchange
for a caller that records a write before it sends it: it answers `SyncDispatch::NotSent` for a
request refused before anything left, which can never run, and an implementation that cannot tell
counts every failure as possibly sent.

The trait states what an implementation owes. The order is the service's: every applied write takes
the next place in its collection's order, from a counter the service keeps, because numbers assigned
as answers arrive describe the order they arrived in. A receipt is history, so an applied receipt
names the position that write produced however far the object has moved since. A position is absent
only when nothing has ever been there, and a position with no revision is a removal. A fence ends a
request, which is what lets a cleanup finish. And a fence says nothing ran only where the service
can establish that no receipt of a run has ever been removed, keeping the fence itself until
nothing the caller signed can become fresh again.

`services::sync` is settings sync's client, `ManagedSyncService`, the implementation of that trait
this crate carries. It speaks the eight members of `sync.compare_exchange` over `services::signed`:
an exchange, a comparison, a resolution, the status of a request identity, a fence of one, a read
of a collection's key records, the offer of the record that follows its newest, and the list of
shared collections that name this installation.

- It keeps nothing. Every position, receipt and statement about whether a request ran is passed
  through as the service stated it, including a removal's place and a place of nought, which the
  caller declines. An answer that leaves out what the contract requires, such as a status or fence
  answer without `never_ran`, a fence answered `unknown`, or an answer about another request
  identity, is an unknown outcome rather than a guess.
- An exchange is signed at the instant its caller recorded for the attempt, never at a reading of
  its own, and an attempt outside the service's freshness window by this device's clock is refused
  before it is sent. The body is a function of what the caller passed, so the same attempt made twice
  is one document: the service answers a retry from its receipt only when nothing its digest covers
  has changed.
- This crate names a collection for one object's kind and identity, with `sync::sync_collection`
  or `drafts::draft_collection`, and the service's collection is named by the object's own
  identity, scoped by the service to the installation key that signs. A name neither function makes
  is refused before anything is sent, and so is a sealed object the service would refuse for its
  structure, a fence whose instants are out of order, and a counter past the largest the service
  compares exactly.
- `REQUEST_FENCED` is reported as the refusal of that identity with nothing for a person to do,
  `ID_CONFLICT` as a reused identity and `INVALID_ARGUMENT` as a value this client should not have
  sent. Where a shared collection's two refusals reach a caller as errors, `COLLECTION_ABSENT` is
  an unknown object and `KEY_EPOCH_RETIRED` a view to bring up to date. A fetch reads the object
  through a comparison for its kind, and a collection holding none is reported as such.
- The owner's recovery bundle is the fourth kind, `recovery_bundle`, named by
  `recovery::bundle_collection` for its kind and the kit's locator. Its four requests, an exchange,
  a read, the status of a request identity and a fence, name the locator instead of a collection
  and a home, because the service keeps one collection at each locator for the whole origin. Each
  carries the account token `ManagedSyncService::presenting` names beside the signature:
  `backup.write` for a device that writes the bundle, `backup.restore` for one restoring from the
  kit. A client that presents no account sends none of them. The bundle travels as a
  `SealedRecoveryBundle`, its stream and nothing else, of at most 128 KiB, which fits the request
  every member shares. A longer one, a locator that is not a canonical identifier and a resolution
  (a bundle keeps no copies) are refused before anything is sent, and a bundle named among a
  collection's objects or copies is an answer about something else.
- An answer may carry members this client does not read, because the service and this client are
  deployed on their own schedules; every member it does read is required and typed. A sealed object
  and a key record are the exceptions and stay closed schemas. One path carries every member, and a
  comparison page holds sixty-four objects and sixty-four copies, so
  `services::managed_response_limits` gives that path a bound of its own.

A collection two or more devices share is named by a `sync::membership::CollectionRef`: the
installation that started it, its home, and the collection. The `_shared` calls address one:
`exchange_shared`, `status_shared`, `fence_shared`, `compare_shared` and `resolve_shared`. Every one
names the home, every write names the key epoch its object is sealed under, and the per-object
name this crate gives an object names it inside the collection. A write, its status query and its
fence answer with `services::Keyed`, which adds the two answers a shared collection gives beside
the usual ones:

- `Retired`, for a write sealed under an epoch the collection has retired. Nothing was stored or
  held, the refusal names the collection's epoch and revision, and it is the request's receipt, so
  a status query and a fence answer the same. It ends the attempt that met it and says nothing of an
  earlier one.
- `Absent`, for a collection that does not exist or whose newest key record does not list this
  installation; the service answers both the same way. A member removed after it sent a request
  is still answered about that request.

A comparison and a resolution answer nothing for such a collection, and otherwise the comparison
and the resolution the unshared calls give.

`sync::SharedCollectionService` is how a settings client writes into a collection a key record has
claimed. `SyncClient` and `DraftSync` are written in terms of `SyncBackupService`, which is a
service to read and write a single object, identified by its kind and identity. This adaptor allows
that interface to be used to talk to a collection a key record has claimed, which the interface
cannot reach by itself because all requests name a home and writes name an epoch. This adaptor is
for one collection and one epoch. Writes to this using a different (retired) epoch will fail with
`ResyncRequired` and queries of sync status or fencing for such a write will indicate the request
was fenced and didn't run. Talking to a collection that doesn't list this installation will produce
`UnknownSession` errors. The sealer returned by `SharedCollectionService::sealer` will always write
under the epoch it was given, so that what a client seals and what it asks the service to write are
for one epoch. The sealer also opens what an earlier epoch sealed, down to a floor the caller sets,
using the key of the epoch the object was sealed under. The floor is the sealer's own epoch unless
the caller lowers it with `believing_from`, so a caller that says nothing reads nothing older. A
device taken out of a collection keeps every key it held, and anything sealed under those keys could
have come from it, so a caller raises the floor to the epoch of the last time a device was taken out
and lowers it no further. An object sealed before the floor is refused by name as
`HostNotConfigured` without trying a key, and it is believed again once a member seals it under a
later epoch. The service says which epoch an object was sealed under, and
`SharedCollectionService::last_sealed_under` hands that to the caller, to decide whether to seal the
object again and never to choose a key. `SharedCollectionService::last_found_at` says where the
service held the object it last found, whether or not it was opened, so that a caller who decides to
write over an object it does not believe compares against the place it stands at. That caller says
which writes it went over: the object it publishes carries, in `SyncObject::went_over`, the stretch
of the order it went over, every write after the place the caller last read up to the one it
replaced. Every object made from that one, or chosen beside it, carries the stretch on, and none is
dropped. A device whose note stands in a stretch holds a write the caller never read. It keeps the
object it meets as a copy beside its own for the person to choose, where a device that holds none
follows it. So a write that a member holds is not replaced without that member's person choosing,
and a write that no member holds, such as the last one of a device taken out, is offered to nobody. A device that
holds no key for an epoch at or after the floor is told so by name, instead of getting the
authentication failure that a tampered ciphertext gets. An object sealed under a later epoch than
the client was built for is refused by name instead of failing to open. The epoch a client writes
under never comes from the service.

An object can be removed from a collection a key record has claimed.
`SyncBackupService::compare_remove` is an exchange that carries no object. It compares against the
revision the caller last saw. A removal that holds takes a place in the object's order of writes, so
the answer is a position with no revision, and the object stops counting against the 256 objects a
collection may hold. A removal that loses its comparison keeps nothing, because it carries no
content. A service of one object that is never removed, such as the recovery bundle's, refuses it by
default.

`DraftSync::remove` uses it for a draft that was sent or thrown away. `DraftStore::remove_at` hands
back the note that went with the draft, and the caller removes the draft from the service against
the position in that note. Each call is a new request, and asking again after a lost answer finds
the object already gone, so nothing of a removal is recorded in the store. Like a publication, it is
refused while privacy mode is on. A removal stores nothing, so the service takes no hold against the
settings-sync allowance for it, and a principal whose allowance is spent can still make one.

An answer names where the collection's key records stood, `services::KeyHead`, when the service
named it: a write and a comparison in a collection a key record has claimed, and a status query or
fence about a receipt that recorded it. A status query about an identity nothing was recorded for,
a fence that has just been made and a resolution name none. A device holding an older record than a named head knows to fetch the ones
after it. The epoch is part of what a write asks, so a retry names the epoch the first attempt named
and is answered from the receipt, whatever the collection's epoch has become; a write under a new
identity and the retired epoch meets the refusal. For a collection only its home writes, neither
answer can be the service's, and both stay errors.

The service answers a comparison sixty-four objects at a time and names every object the
collection holds. `compare_shared` takes what the reader holds, each object at the revision it
holds it at, which the service leaves out, and follows the pages until nothing the collection names
is missing. It reads each page whole and folds them into one answer: the objects the reader lacks,
and the objects it named that the collection no longer holds, each with the place its removal
took. What a later page says of an object replaces what an earlier page said, so an object removed
between two pages comes back removed, and one written again after that comes back as the object.
Each request names every object the reader holds once, and after the first page only those the
collection lists, which keeps it within what the service reads. It stops at a page that brings
nothing while something is missing, at an object a page brought that the collection stops listing
without any page saying it went, and after `MAX_COMPARISON_PAGES` pages of a collection that keeps
moving.

`ManagedSyncService` is also the membership's `KeyRecordService`. A read of key records names the
home and follows every page to the newest, handing the records over as the service answered them,
because whether they form a chain is for the reader to establish; it stops following a page that
does not move on, and at `MAX_KEY_RECORDS_READ` records. The offer of a record carries its request
identity, its home and the record exactly as it was signed. A record the service would refuse for
its collection, its home, its structure or a revision or epoch past what the service compares
exactly never leaves the device. Its status and fence read the receipt of the offer, and one that
names a write is an answer about another request. `memberships` lists the shared collections whose
newest record names this installation, page by page, from an index that can be behind and admits
nobody.

`inventory` reads what a shared collection holds, each with the epoch it is sealed under: every
object, and its copies of refused writes, page by page. A collection keeps copies until a person
chooses about them, including copies of objects it no longer holds, so their number has no bound
this client can state, and each page carries the copies' content. A read therefore stops at the
number of pages its caller gives it, at least one, and names the cursor it stopped at; the caller
continues from there, handing back what it has, until the read reaches the end. That is what a member reads before
it forgets an old epoch's key, and only a read that reached the end can show that nothing is sealed
under one.

`services::storage` is managed storage's client, `ManagedStorageService`, the `StorageService` this
crate carries, and `services::backup` is the backup manifest's, `ManagedBackupManifestService`, its
`BackupManifestService`. Backup storage belongs to an account, and an installation's own entitlement
holds none, so every storage request and every publication carries the account token for
`backup.write` beside its signature, and names the installation the signing key derives, which binds
the two proofs to one caller. A client given no account sends none of them, and neither does one whose
sign-in was not granted `backup.write`: its token source refuses, and nothing leaves the device. An
enrolment and a fetch spend nothing and carry no token.

- Backup storage is off until `set_retention` turns it on, decided against the revision a status read
  names, and turning it off deletes nothing. A change decided against a revision the record has left
  changes nothing, and its answer is `RetentionAnswer::Stale`, carrying the retention as it stands,
  which a caller shows and decides again against. A change sent again after its answer was lost
  meets that answer too when the first one moved the record on, and the answer then carries what the
  first one left, unless another change has landed since. A lost change that asked for what an
  existing record already held moved nothing, so its repeat is answered as `RetentionAnswer::Done`
  again, with `changed` false, while the record stays at that revision. An account's first change
  always writes its record, at revision 1, even a change to off, so its repeat meets
  `RetentionAnswer::Stale`. A `CONFLICT` that does not carry the retention as the contract states
  it, and one from any other method, reaches a caller as `DRAFT_CONFLICT`, a view to refresh.
- An upload is created before any content leaves, and it is answered with its part table: every part
  8 MiB but the last, one table for one total, which this client holds to its own arithmetic. A part's
  body is its ciphertext, and its signed request travels in the `kr-service-request` header beside
  it, naming its length and SHA-256; a read is answered with the ciphertext itself. `upload_parts`
  sends the parts after the last one acknowledged, in order, and tells its caller of each
  acknowledgement before the next part leaves, so a transfer that stopped goes on at the next part and
  sends no acknowledged part again. A part sent again after its answer was lost is answered as the part
  it is, and a completion asked for again is answered with the result it already gave.
- A refusal is an answer about the work, `ArchiveAnswer`, only where its code means that in every use
  the service makes of it: `CollectionDeleted`, a collection its owner deleted from the account
  console, which takes no upload and no publication again, so backing up again means enrolling a new
  collection; and `UploadGone`, an upload the service holds none of. `FORBIDDEN` about an upload also
  answers a pair of proofs the service could not bind that time, and `INVALID_REQUEST` a body cut short
  on its way, and the upload takes the next part after either, so both stay the errors the service
  named; an upload is ended by asking the service to abandon it, whose answer says it is over. Where
  `COLLECTION_DELETED` reaches a caller as an error it is a change of configuration, with a message
  that says to enrol a new collection, and never an update. A service with no room for a part now,
  `SERVICE_UNAVAILABLE`, is capacity to wait for, with the delay it names. An upload that would spend
  an account's storage without the account's proof is answered `QUOTA_EXHAUSTED`, with a message that
  says where backup storage comes from; the ledger's own `PAYMENT_REQUIRED` never reaches a client.
- A publication is signed by the writer the collection's owner enrolled and carried by that writer's
  own key, and an enrolment is carried by the owner's. The same publication sent again is answered as a
  duplicate, and other content for a generation already published is refused. A fetch answers with the
  publication exactly as it was published, or with nothing when the service holds no such generation,
  or none as new as the checkpoint presented.
- A read answers with up to 8 MiB of ciphertext, and a fetch with a whole publication, which for a
  descriptor at its bound is past the bound an ordinary answer is read under, so
  `services::managed_response_limits` gives each path a bound of its own.

One thing calls the storage and backup manifest clients: the host's outbox uploader,
`kr_controller::backup::uploader`, which the daemon runs from the `ServiceClients` it builds when it
starts, with the storage and backup manifest slots filled when its configuration selects a storage
origin (`kr_controller::backup::runtime`).

The relay-lease client has one caller: the daemon's lease keeper, `kr_controller::relay_leases`,
which `docs/host/README.md` describes. The daemon builds that client, the storage and backup manifest
clients and the managed inference broker together, into the one `ServiceClients` it holds, with a view
of the account service client its sign-in keeps for itself, and `kr doctor` reads
`ServiceClients::availability` from it for the `managed-services` check. The clients of the authority
feed, the mailbox and delivery are built where those start, from their own configuration.

`services::organisation` is the client of an organisation's service, for a member's device. It asks for
the membership lease the organisation signed for the signed-in account and the device's authorisation
key (`POST /api/account/organisations/{id}/lease`, with the account's token for the
`organisation.lease` scope), and reads the chain of keys that signs the organisation's leases (`GET
.../policy-authority`). A request the service turns back as `UNAUTHENTICATED` is not sent again by the
client: the keeper that asks through it sends it once more under a renewed token (`Token::Renewed`,
which asks `SignedInAccount::token_marked` to replace the token), because a token can end in transit
or on a clock that runs behind the service's. `ServiceClients::membership_leases` is the slot
for it and counts under account login; the companion's lease desk builds its client from the account
signed in on the device.

`organisation::LeaseKeeper` uses it. It presents the lease to the host with `membership.present` as
the first thing on a connection made through `HostLink::connect_paired`, a visit's included, because
the host refuses a device whose grant answers to an organisation every other method until it holds a lease, and no
lease survives a host's restart. The application's own connection to the host keeps the lease: it
asks again on the interval the service advises, held between one and five minutes, so a renewal
reaches the host before the lease it replaces ends. A lease signed by a key revision the keeper has
not carried before travels with the chain of keys.

The keeper holds the lease the host last took, and counts its life from when it arrived. A connection
made beside the application's own (the pairing's confirmation, an owner's confirmation, the settings
listing, a visit) presents that lease again while it lasts as long as the first refresh of the
connection that keeps it and a margin, and the service is asked for another only when none is held,
the application's own refresh is due, or the host refuses the one that is, as a host does that
restarted or whose clock has passed the lease's end. A connection that is kept beside the
application's own, as the inbox keeps its visits to the hosts it is not using, presents the lease
again with `Presentation::IfDue`, which sends nothing until the lease the host holds is due to be
replaced and then asks the service for a new one, because nothing refreshes the lease of a host that
is not in use and the host refuses a connection once the lease it holds has ended; a presentation is
an action the host records and never removes, so one at each use would write a row on the host for
each. A renewal that does not come off is no failure of the connection while the lease the host
holds still lasts: the service did not answer or named a delay, the chain of keys could not be
read, or the host refused the new lease for a cause the keeper waits out (for example
`not_yet_valid`, `clock_untrusted` or `issued_before_activation`). The keeper keeps the lease the
host took until the host takes the new one, and sends nothing, to the service or to the host, until
what the failure held against the service is over. A host that refuses a read on such a connection as not permitted may have lost the lease
before this device's clock said it was due, and the inbox presents the lease the device holds
(`Presentation::First`, which asks for a new one if the host refuses it) and reads once more, when
the refusal says the host holds no lease it will answer under (`organisation::lease_is_refused`), and
not for any other refusal, which a presentation does not mend. The standing links the companion opens to a
host's sessions use `connect_paired_transport`, present nothing, and rely on the lease the
application's own connection keeps; they serve the person only while the keeper of their sign-in
holds a lease the host took, and a request made before then ends the link (see the next
paragraph). The companion keeps one keeper for each host, and makes another
when the organisation, the device's key or the account signed in differs, or when the person has
signed in since, so that nothing held against the earlier sign-in is held against the later.

A keeper belongs to the account that was signed in when it was made. The lease client asks which
account is signed in before the keeper asks for a lease or for the chain of keys and again before it
presents a lease, and asks only under the token of the account it was made for, so a lease that
arrives after the account changed is not presented (`LeaseStop::AccountChanged`), and a refresh
that begins after a sign-out does not begin (`SignIn`).

Every connection to such a host belongs to the sign-in in force when it was opened, and the link
binds it: `IrohLink` makes each connection to a paired host through `connect_paired_transport` and passes
the dial to `MembershipPresenter::bind`. The main connection,
a visit, a session link, a terminal view, the owner watcher's session and a push run's line are
all connections of that kind, and each ends at once when the account signs out, another account
signs in, or the same account signs in again; none is opened while no account is signed in (an account store that cannot be read is told as `Unreachable`, whose words name the organisation's service though the cause is on the device). The
end is decided from the status the account publishes, asked at every send and at every frame read,
so a call made after a sign-out has returned reaches nothing and a frame read after it is not
handed on. The reason is kept before the connection is closed: `SignIn` or `AccountChanged` for the
account, and for a connection that presents no lease of its own, the keeper's stop (below).
`ControlTransport::ended_by_this_device` gives it to whoever finds the connection closed: the
application's connection state, a link's `reconnecting`, a terminal view's ending, the inbox's
refusal and the push run's stop. A pass of the inbox asks once, at its end, whether its connection
ended, and publishes nothing it read if it did; the answer waits for the slowest host, so it asks
again of each host it read as it returns and leaves out a host whose connection ended meanwhile. A
failed session list fails the pass instead of leaving the rows without numbers, and only the host's
own refusal of the list does that. A connection that presents no lease of its own (a link, a view)
serves the person only while the keeper of its sign-in holds a lease the host took
(`LeaseKeeper::took_a_lease`): the host binds a device to the first account that presents a lease,
so a link opened after a switch to an account whose lease the host refuses is ended with the
keeper's held stop and not served on the lease of the account before. Such a link ends with the
stop the keeper holds against the service for as long as it holds one (`NotAMember`, `Refused`,
`TokenRefused`, `Unusable`, `Unreachable` or `Later`). With none held it ends with
`LeaseStop::Presenting`, whose words say the device is still presenting its lease: before the
application's connection has had the host take the lease of a new sign-in (after a start, a sign-in
or a switch), and once a held stop's time has run out, though the host may still refuse the lease.
It opens again once the host has taken the lease. The binding hears what the account object
publishes. A change another process of the application makes in the shared store of a desktop, and
one whose status could not be read when it was published, are not heard: the old account's sessions
then end at the keeper's next request, and at the latest when the lease ends, up to fifteen minutes.

The keeper reads a refusal by the rule name the host ends its message with, and by the code the
service answers. A lease that has ended, that the host installed before its restart, or that a newer
lease replaced is dropped and a new one asked for at once. A lease the service has only just signed
and the host refuses that way is not asked for again at once: the host's clock or records differ
from the service's, and a new lease would be refused the same way, so the keeper waits and tries up
to three times, then stops and names the rule. A service that is down, a host clock in doubt and a
delay the service names are waited out. While a lease is kept, the keeper begins no wait of less
than a minute and sends the service at most one lease request after each wait. While it waits, no
connection asks the service either, for a lease or for the chain of keys. A delay that outlasts the
lease the host holds ends the keeper with `LeaseStop::Later` when that lease ends. A delay of more
than five seconds is not waited out inside a connection: the connection ends with `LeaseStop::Later`
and the delay. A first presentation takes ten seconds at the most, which is less than a request that names a
delay, the wait and the request after it can take, so a service that is slow and then names a delay
ends the presentation as unreachable; a caller may give it less (a visit and a listing give ten
seconds for the dial, the presentation and the reads together). A request its caller gives up on
counts as one the service did not answer: the keeper sends none for a minute after it, the request
for the chain of keys that a presentation already under way makes after its lease included, and the
request that replaces a token the service turned back, which the keeper makes after it has looked at
the hold again. A request already sent is not recalled, so the hold covers what is asked after the
caller gave up, and not the answer to a request that was already on its way or one whose token was
being refreshed when the hold began. The hold is against the service only: a connection
presents the lease the keeper holds whatever is held, and one that has none is told the stop, except
that a kept connection whose renewal did not come off (`Presentation::IfDue`) sends the host nothing
either while the hold lasts and the lease the host holds does. A chain the host does not accept is
tried three times before the keeper stops, because nothing says whether time mends it. The keeper stops,
and says why (`LeaseStop`), when no account is signed in (`SignIn`), when the service no longer takes
the sign-in (`TokenRefused`), when the account is not a member, or when the host refuses the lease
for a reason only an administrator can change. A visit that stops this way shows the reason in the
inbox, as the host having refused, and not as a host out of contact.

A stop is remembered, so that a device the organisation removed does not send a request at every
reconnect: the service allows an account a hundred and twenty lease requests an hour, shared with its
other devices. After a stop that an administrator mends (`NotAMember`, `Refused`, `Unusable`) a
connection fails at once with the same stop and sends nothing for five minutes; after `TokenRefused`
or `Unreachable` for a minute; after `Later` for the delay the service named, an hour at most. The
words of a held `Later` give the time that is left. `SignIn`, `AccountChanged` and the end of a
connection are not remembered: the first two made no request that a later one would repeat, and the
third needs none.

A personal grant on an exclusively managed host needs a lease too and names no organisation, so the
keeper does not serve it. The host's local owner presents with `kr organisation present`.

A field left `None` is a service this client does not use, and nothing degrades. Direct connections,
local sessions, drafts, plugins, local descriptions and user-operated alternatives need none of
them. `ServiceClients::availability` reports every service in one shape. A service with no
implementation is named along with what to do instead; a service with one is reported as configured,
which is the only thing a client can know without asking, because `NullService` is configured and
answers nothing and whether a call succeeds is what the call says. It explains and nothing more: no
code path consults it before doing local work, and a client that deleted every field would lose the
managed resources and keep the product.

`services::NullService` implements the traits of account login, relay leases, membership leases,
push, sync and backup, managed storage, the backup manifest and managed voice by saying so. It
exists so a caller can hold a service client unconditionally and get an accurate answer rather than
a silent default. `KeyRecordService`, `SharedSyncService` and `PairingAdmissionService` have no
null client, so a null client cannot stand where a `SharedSyncService` is asked for.

`services::SharedSyncService` is everything settings sync and recovery's bundle store ask of the
sync service: `SyncBackupService` and `KeyRecordService`, the six `_shared` calls for a collection
several installations share (`compare_shared`, `exchange_shared`, `remove_shared`,
`status_shared`, `fence_shared`, `resolve_shared`) and `memberships`. It also has `origin`, which
names the service the client asks, as the other clients' `origin` methods do. Neither settings sync
nor recovery's bundle store reads it through the trait, because each keeps the origin of its own
record; a fork's client returns the origin of the service it reaches. `ManagedSyncService`
implements it, and `SharedCollectionService` takes it, so an implementation a fork supplies in its
place receives every call of those. `AccountSource`, the restore source for a device that holds the
account, makes its own clients and is not a slot of `ServiceClients`.

Each process fills its own slots of `ServiceClients` and reports availability from them. The
daemon builds its set in `crates/kr-controller/src/service/clients.rs`, its carrier, relay lease
keeper and voice actions use those clients, and it reports with `ServiceClients::availability`.
Each use in the companion takes its client from the place that decides it. Its account sheet takes
the account's client, asks the sync, push and voice factories for a client each (a factory may
answer with a client a desk holds), puts them into a `ServiceClients` and reports
`ServiceClients::availability_of` for each
([the companion's guide](../companion/README.md#the-managed-services-the-application-holds)). In
both, a fork replaces a slot by supplying its implementation of the trait where the process makes
that client.

### The release matrix

`services::matrix` reads the signed release matrix that `GET /api/release-matrix` publishes. A
reply is accepted only when its schema version is 1; its first tier is the compatible one, its
alternatives and tiers are not empty, its window is positive, and every range is three numbers with
the minimum not above the maximum; its revision is a decimal counter of at most 18 digits; and its
signature verifies under the build's pinned key over the bytes the client rebuilds, field by field,
in the order the service signs them. The notes, the `serve` answer and the published key are read
as data and never trusted. Each failed rule is a `Refusal` class and none of them is a verdict
about a build.

`HeldMatrix` keeps the newest accepted copy. A higher revision replaces it, the same revision with
the same signed bytes refreshes the read time and the build that read it, and a lower revision, or
the same revision over other bytes, is refused with the copy untouched. The pins also carry the
first revision a build reads, `PRODUCTION_FIRST_REVISION` for the managed service. A host with no
copy takes the first verified reply it reads, so a service rolled back to a revision that lists no
build of this product would close its lease gate. A reply below the first revision is refused as
`Refusal::BelowFirst`, whether or not a copy is held, and a kept copy below it is no copy.
`Document::serve` chooses the first tier, in the signed order, whose client range holds the build's
package version. A build in no tier gets a `RouteError`: `UNSUPPORTED_CAPABILITY`, the revision, and
the signed alternatives this client knows, each in its own words, with `direct` left out for a host
that only uses relays.

`ReleaseGate` is what the managed relay lease service and the pairing admission ask before they
send a request that takes a new lease (`gated_by`). It is closed only for a skew that a verified
copy of that origin, read by this build, found. The lease service's refusal is a
`ClientError::Refused` with `UNSUPPORTED_CAPABILITY` and the action `Update`; the admission
request's is the outcome `Asked::Withheld`, which the cache keeps as a request that failed. Nothing
leaves the host in either case. A request that names a lease the host holds, a revocation and the
payer sign-in are never gated. A missing, unverified, older or other-build copy leaves the gate
open. The pairing admission is gated twice. The cache
(`PairingAdmissions::gated_by`) makes no ask for the service's relay while the gate is closed and
reports a lost dial as `release_skew`; the request (`ManagedPairingAdmission::gated_by`) checks the
gate again before it is sent. `check_release` asks the same question of a release: whether the
published, verified matrix serves a package version. The host's daemon and the companion read the
matrix through one reader in the client crate (`services::matrix::reader`).

### What a deployment answers

Every other suite here checks this client against something this repository wrote: a mock, a
loopback server, a service half running inside the test. `tests/integration/sync` checks it against
a deployment. It seals a real envelope, signs a real credential, sends it to the origin it is given,
and holds the answer to the rules sections 9, 10, 20 and 24 state. Three groups of legs run there:
the mailbox, where an envelope is delivered, claimed, read, opened and acknowledged, and a routing
record, an unpaired sender, a replayed identifier, a repeated acknowledgement, a declared size
bucket and a credential for another gateway each get the answer the rules require; the durable
authority feed, where a published revocation is retained until every enrolled host has finished with
it, a revision follows the one already accepted, an acknowledgement names a revision that applied
the request, a synchronisation stays owed until one happens, and an unreachable feed is stale rather
than empty; and settings sync, where the client, its store and its sealing are the product's own and
only the collection key is made for the run.

In the settings-sync legs a lost comparison keeps both versions, readable through a comparison with
its copies, until the person's choice leaves no copy on either side, and no clock decides anything;
a write against a stale revision is refused and kept as a copy; a draft is stored as a draft and
nothing submits it; a client fenced by privacy mode sends nothing and keeps its pinned labels out of
what it would publish; a sealed object the service refuses for its structure is refused here first;
an answer lost on its way back settles from the receipt, and the write is applied once; a fence of an
identity that never arrived says nothing ran and refuses what comes after; and a setting is stored in
a declared bucket and never in the clear. The service derives a collection from the installation key
that signs, so the two devices of a leg are two client stores under one run key: the legs prove the
conflict and resolution rules, and they say nothing about two installations sharing a collection.

Two variables decide what those legs do. `KR_DEPLOYED_ORIGIN` names the origin; without it every leg
prints why it did nothing and returns, so an ordinary `cargo test --workspace` stays offline and
passes. `KR_REQUIRE_DEPLOYED_ORIGIN=1` turns that absence into a failure, which is how a run that
was promised a deployment finds out that it did not get one.

`scripts/e2e-deployment.sh https://example.invalid` is the command to run once a deployment is live.
It refuses anything but an HTTPS origin and refuses one carrying credentials, prints the commit, the
host, the time and the origin, runs each leg in a process of its own, and prints one line per leg
saying what that leg proved. It exits non-zero when any leg failed or did not run, because a report
that named a deployment and then ran nothing against it has proved nothing. One log per leg is left
under the directory `KR_TEST_ARTIFACTS_DIR` names, so a leg that failed keeps its whole output and
not the line the report had room for.

This is what such a run sends, and what it leaves. Every key is made when a leg starts and
discarded when it ends: a fresh authorisation key signs, and the identifiers the legs publish are
drawn for that run alone, so a leg touches nothing that was not made for it. No account is created
and nothing is bought. Each leg gives back what it took before it reports: a host removes itself
from the feed it enrolled in, a mailbox is emptied and acknowledged, and a collection has every
request identity the leg presented fenced, every copy resolved and every object removed under
comparison, whether the leg passed or failed. A leg that could not is named in the report's closing
lines, and what it left is the deployment's to end. A durable authority record is retained until it
is acknowledged, refused or removed, so that one does not lapse on its own and a run that reports it
is reporting something that needs a hand. Settings sync keeps some things by its own rules, which no
client may remove: each request identity's receipt for thirty days, a record of each removed
object's place in the order with no content in it, spent nonces, and the ledger's record of the
installation a run's key made. The service's directory keeps an entry for each mailbox, ledger,
collection and feed that a run's keys made, and the billing rows of their principals, and nothing
removes them: each run of the legs against a deployment adds a batch of them.

The landing workflow runs `scripts/e2e-deployment.sh` and the checkpoint's pairing leg against the
production origin at a push to main and at a manual run that sets the `deployment_legs` input. A
pull request's run and a manual run that does not set it leave them out and write nothing to that
deployment.

## Recovery

`recovery` holds the owner's half of section 20's recovery material: the kit that carries the seed,
the bundle at its stable locator, and what a fresh restore may put back.

### The kit

The kit is one document, printed for a person to type and carried in a QR code's byte mode for a
camera to read. They are the same bytes, so what a scanner reads is what a person could have typed.
It names the format and cryptographic profile version, the seed and its checksum, every configured
service origin and the stable opaque bundle locator, because a seed with no way to find the
encrypted bundle is not a complete kit.

The seed is grouped Crockford base32: no `I`, `L`, `O` or `U`, so the letters a hand-written kit is
misread as are not in the alphabet, and reading maps `I` and `L` to `1` and `O` to `0` because that
is what somebody who wrote them down meant. The checksum catches what the alphabet does not, and it
is checked before anything is derived, so a mistyped kit fails as a mistyped kit rather than as an
authentication failure that looks like a hostile service. The rendered document is built into a
buffer reserved at its exact final size inside `Zeroizing`, so no reallocation leaves a copy of the
seed behind.

### The bundle

`BundleStore` reads and writes the bundle through `services::SyncBackupService`, which is a
compare-and-swap over opaque bytes at the locator; `bundle_collection` names the collection for the
bundle's kind and the locator, and a managed service is reached through `services::sync` with the
account's token beside every request. A new kit's locator is drawn with `fresh_locator`, a random
identifier in its one spelling.

**A writer is declared recovery-enabled only after its bundle has landed.** `enable_writer` commits
the updated bundle and then returns `WriterEnabled`, whose fields are private and which this crate
builds nowhere else: a caller that holds one holds evidence the commit happened, at the origin and
locator the evidence names. A rotation adds the replacement key and **keeps** the rotated-out one,
because the bundle is the only place a restore takes a writer key from and dropping it would leave
every archive it had already signed unverifiable. `retire_writer` is the separate, deliberate step
that drops a key once no retained archive needs it.

**A host's backups are covered by the kit only if the host was set up under its recipient.**
`recovery::cover_host_archive` is the one function that does both halves, in this order: it reads
the host's status (`HostBackups`, implemented over a session by `SessionHost`); it leaves the host
alone, with nothing sent to the service, when the host selects no service or another than the
bundle's, holds no usable sign-in (a host already set up under this recovery is checked for that
first, since naming its archive in the bundle is a write too), has a setup that has not ended, or
was set up under another kit and a replacement was not asked for; it commits the bundle naming the archive, the producer and the
writer in one write (`ArchiveEntries`); it reads the sealed bytes as the service now holds them (`BundleStore::sealed_as_committed`,
a conflict if another device wrote since); and it sends the host this computer's recipient and
those bytes, which the host accepts only if they are what is at the locator. `HostCover::Covered`
comes back only after the host answered that it is set up. A host that did not say how the setup
ended is `RecoveryError::HostOutcomeUnknown`, and a repeat reads the host's status and finds the
setup if it landed. A host that declines, or refuses the call outright, has recorded nothing, and
the archive the bundle was made to name is taken out of the bundle again (`ArchiveEntries::withdraw`,
one more write: the host's writer and producer stay, being its own keys); a setup whose answer was
lost keeps its entry until a repeat settles it. A replacement is a new archive under the new
recipient; the earlier archive keeps what the host published and is not in the new bundle.

A setup under this computer's recovery is told from one under another by the recipient's public key
that `backup.status` carries for it, and not by the fingerprint, which is 40 bits of that key: enough
for a person to tell one kit from another and not to prove that two recipients are one.

**The bundle also names the producers.** A key wrap is a `crypto_box` between the producer's
stored-envelope key and the recipient's, and opening one needs the producer's public key; the
descriptor carries only an identifier, which is a hash. `enable_producer` puts it in the bundle, and
a restore takes it from there, because taking it from the archive would be taking key material from
something untrusted.

**A lost comparison is a conflict, not a failure.** Another device that wrote first leaves this one
with `BundleConflict`, its bundle's revision put back where it was, and the obvious next step:
read again and apply the change to what is actually there. The conflict names the copy the service
kept of the refused write, where it kept one, because what a service holds is ciphertext this
device sent and an owner is shown a retained artefact rather than told it does not exist.

**The locator names one collection for the whole origin, owned by the account whose first write
applied there.** A device holding only the kit reaches it with the locator and its account, and
another account is answered as if nothing were there. The locator's secrecy covers its first claim
only: once one service has seen it, a claim at a second service, or at one put back from an archive
that held no bundle, can be taken by another account that writes there first. That denies the owner
the bundle at that service. It cannot forge one, because only the seed derives the key.

**The bundle is the owner's kit-opened record, and it settles itself by reading.** Section 20 says
what it holds: collection locators, trusted backup-writer signing public keys and generation
checkpoints, and the bundle may also carry the owner device's saved settings as one opaque member.
None of that is session content, so it is not one of the content-bearing outboxes privacy mode fences, and a
write of it is not cancelled or deleted when privacy mode is enabled: a deleted bundle is a restore
that cannot verify an archive the owner still holds. The settings-sync outbox keeps a full account
of every request it dispatches, content included, because its work is session content under a
privacy generation; the bundle needs none of that. It writes directly and reads to find out what
happened. What the store keeps is one record of the last write it sent, and the record holds only
what settling and recognising that write take: where the bundle is, the place the write compared
against, the identity and instant it went out under, the digest of the encrypted bundle it sent, and
what is known of what became of it. It never holds the bundle, its ciphertext or a key.

Each write carries an identity of its own and the instant of the call, which is what the service
signs with and measures freshness against. Nothing is ever resent on its own, so each attempt is its
own request. When an answer does not come back, `commit` says exactly that, `BundleOutcomeUnknown`,
and the store writes nothing further until that write is over. A second write made in the meantime
would compare against a place the first one may be about to leave, and its refusal would be reported
as another device's conflict when what it had met was this device's own write.

The one exception is a write that never left this device. A bundle sealed past the 128 KiB a
service keeps is refused before anything is recorded (`BundleTooLarge`). For the rest the service
client says whether a refused request left (`SyncDispatch::NotSent`): one refused for want of an
account token, for a signing instant outside the service's window or for a locator the service
cannot address can never run, so `commit` puts back the record the call found, reports
`BundleNotSent`, and the next write goes out. A migration whose destination write is refused that
way leaves both locations and both stores as they were. A record the disk will not take back
reads, after a restart, as a write outstanding, and `end_lost_write` ends it once the service can
be asked: a fence, and a read after it where the fence cannot say the write never ran. Everything
after the request left stays unknown, a fault with no envelope included.

Two things end it. A read that finds the very bytes this device sent, which the record's digest
establishes, settles the write as applied: it landed, and it cannot land twice, because a service
answers a repeated identity from the receipt it already holds. The bytes and not the bundle inside
them, because every encryption starts from a fresh random header: another device writing an equal
bundle at the same instant still writes other bytes. A read that finds another bundle
settles nothing, and says so: it has established what is at the locator, not that a request still
in flight cannot land after it. For that the request has to be ended, and only the service can end
it, so `end_lost_write` asks the service to fence the identity. Nothing executes under it from that
moment, and the fence answers with whatever the service had already decided, which is how a write
whose answer was lost but which did apply is recognised without writing again. The receipt names
the place it landed, and a store that has not already read that place or a later one reads the
bundle back and holds it to the record's digest. Other bytes at the receipt's place mean two
histories, so the store refuses them instead of adopting them.
Fencing here is not a privacy operation and ends nothing else: it is how a caller makes one request
over when no answer to it ever came back. `writer_enabled` is the matching half for the
declaration: the evidence that a writer's bundle has landed comes from the authenticated bundle at
the locator, so a lost answer costs a read rather than another write.

**A lost write outlives the process that sent it.** `BundleStore::open` takes the directory where
the device keeps its recovery state, and each record lives there under a name derived from its
bundle's location, so one directory serves every bundle the device writes. The record is written and
flushed before the write leaves, and the write does not leave if that fails. It stays until the next
write replaces it, and what is learned about the write, an answer or a settlement, is written into
it as well. A store opened over it after a restart takes the write up. One whose answer never came
back and which nothing settled starts unsettled, as if the answer had just been lost, and the store
writes nothing until a read finds the write's bytes or `end_lost_write` fences its identity. Its
reads are held to the place the write compared against, because the bundle had reached that place
before the write went out, and the write's own bytes count only at a place past it, whatever the
store knows of the write. The record also outlives an answer, because `complete_migration` needs it:
a migration whose destination answered is not complete until the bundle has been read back there,
and a destination store opened after a restart finishes it from the record. A record this build
cannot read is refused rather than set aside, since it may be the only account of a write that can
still land. An open store holds a lock beside its record, so a second store for the same bundle on
the device, in this process or another, gets `BundleStoreInUse` instead of writing a record over the
first one's. A restore opens no store at all, because it only reads.

**An answer this device cannot read is declined rather than guessed at.** A place in the order
counts from one and a write that produced content is named by a revision, so a removal's place and
nought are not where a write of the bundle can be. A place behind one this device has already read
is a service that has gone back, and one place under two names is a history that forked. So is one
place read twice with different content: a place names one content, so the store refuses the second
reading and keeps the bundle it authenticated there. A place in another history than the one the
store holds is refused before any place in it is compared (`RecoveryError::BundlePutBack`): after a
restore, a place further on need not hold what this device wrote before it. An applied
write is held to one thing more: it has to move the bundle on, because every applied write takes
the next place in the order, so an answer that stands still is a service saying it wrote and did
not write. A read of that same place is ordinary, which is why the two are checked apart. Each is
its own refusal, and none of them becomes the position the next write compares against. The way out
is the plain one: read the bundle from a store with no history of its own, and judge what comes
back.

**Where the bundle is stored is part of its key.** The encryption key mixes the seed with the
origin and the locator, so a bundle served from somewhere else does not authenticate. A migration
is therefore a deliberate re-encryption rather than a copy: `migrate` is given the destination's own
service client, writes the bundle there, reads it back from *that* service, checks that what came
back is what went in, and only then produces the updated kit and the record. The updated kit names
the destination and nothing else, because a kit's origins share one locator and an origin left
behind would point at a bundle this migration did not move. An owner with several services migrates
each one and keeps the kit each migration produced.

The copy at the old location stays there, because this seam publishes and fetches and does not
delete, and because removing a bundle before its owner has the new kit in hand would be a migration
that lost what it was moving. `MigrationRecord::describe` says exactly that: keep the updated kit
and destroy the old one, which still opens the superseded copy.

**Everything that can be checked is checked before anything is written.** The kit has to be the one
this bundle belongs to (this origin, this locator, this recovery seed), and the bundle at the old
location is read again and has to be the one the caller is holding, so a write another device made
in between is a conflict rather than a migration that silently moves an older writer set. A kit that
names another seed is refused outright, because the updated kit is built from the seed and handing
back a kit the owner's existing archives were never wrapped for would be losing them. The kit the
migration would hand back is rendered before the write as well: a destination whose locator cannot
be printed, or whose kit is larger than a scannable code, is a bundle moved somewhere its owner
could keep no kit for.

Reading the old location again is a freshness check, not only an authentication one. Authentication
says who could have written the ciphertext and never how long ago, so a service that serves a
revision this device has already seen superseded is serving a replay. The revision this store knew
is held against what comes back, and a source that has gone backwards is a conflict rather than a
migration that drops the writers enrolled in between.

What cannot be checked first is the write itself, so a migration is **not** atomic and does not
claim to be: a destination that takes the bundle and then fails to serve it back leaves the new
location populated while this store stays where it was. The caller's bundle is untouched in that
case, which is what makes reading the old location again and trying once more a valid retry rather
than a revision it can never commit. The destination object has to be cleared before that retry can
succeed, and there is no operation here that clears it.

A migration checks the destination store before it reads the old location. When both would refuse,
because the destination store has read a bundle there and the old location has moved on, the caller
gets `DestinationHoldsABundle`: no retry gets past that refusal, while reading the old location
again clears the conflict.

The other failure is a destination whose answer never came back, and `complete_migration` finishes
that one. The migration reported `BundleOutcomeUnknown` and its write may have landed, but migrating
again cannot finish it: the destination store will not write while that write is outstanding, and it
refuses once it has read the bundle there. Completion writes nothing. It asks the service about the
identity the destination's write went out under, which also ends that write, and it treats the
bundle at the destination as the migration's own only when two answers agree. The service must not
say the write was refused or never ran, and the bytes read back must be the ones the write sent, at
the place the service's receipt names. The place alone never decides it, because another writer's
bundle can sit at the very place this write would have taken, and an equal bundle does not either:
once the service no longer holds a receipt, the bytes are all that still name the write. Then it
checks what a migration checks, including that the old location still holds the bundle that was
moved, and hands back the record and the updated kit. Ask again and it answers the same way. A write
that never landed gives `MigrationDidNotLand` when nothing can be read at the destination, and the
move can then be made again, since nothing will land under that write's identity later.

### A fresh restore

A restore obtains service access through the configured retrieval policy (a managed account or a
service the owner runs) and then authenticates the bundle with the kit. They are two different
things, and the cryptography is what makes them different: the ciphertext that access reaches opens
only under the owner's own seed, so signing in gets a restore to the bytes and no further.
`ServiceAccess` is what the policy gave the device: the reader it reaches one origin through. Under
a managed account that is a `ManagedSyncService` presenting a token from an authorisation made for
the restore alone (`backup.restore`, with the identity and refresh scopes); under a service the
owner runs it presents the credential the owner's own deployment issued. `FreshRestore::open_bundle`
reads only through it and refuses before the policy has given access, and the service decides what
the reader reaches: a reader it does not admit reads nothing, so holding a `ServiceAccess` proves
nothing by itself.

Substituting the origin or the locator fails authentication. A kit will not even build a context
for an origin it does not name, and a bundle written at one origin does not open under the key
another derives. It does not fall back to anything, and in particular it does not fall back to a
writer key an archive supplied: `TrustedMaterial` carries the writers the bundle named, and nothing
in a restore reads a writer key out of an archive at all.

What a restore puts back is decided by `kr_crypto::backup`'s table, so a device and a host give the
same answer: session data, device configuration and generation checkpoints come back, and reusable
endpoint and control-signing private keys, the notification extension's preview key, the recovery
seed, a settings collection's key, this host's grant and revocation authority and any grant that
had been revoked do not, each with its reason rather than as a silent omission.

The table classifies material a caller names. It is the decision, not the gate: the archive layer
below it carries opaque bytes, so a caller that wrote a private key into a member object and never
asked the table about it would get that object back. The gate is each export and import path
asking the table for every kind it carries; the settings path below is one. A restored device
still has no host access either way: it requires fresh owner-authorised pairing, and it never
creates remote-control authority.

### A restore to files

`recovery::FilesRestore::prepare` is the restore run by `kr backup restore`. Given a parsed kit, a source from which to obtain the backup data, which archive to restore (needed only when the bundle holds several), and the checkpoints that the hosts this computer paired with gave it, it performs a series of checks on the kit, bundle, publication and manifest. If all the checks pass, it returns a `PreparedRestore`, which is proof that all the checks passed. At this point, no data has been written, and the only object that has been read is the manifest.

The `RestoreSource` trait defines the interface between a restore and the source of ciphertext and public records. It provides, first, a way of finding out which service this host reaches and whether it may be asked. Second, a way of fetching the sealed bundle at a given locator. Third, a way of fetching the newest generation of an archive, constrained by a checkpoint. Fourth, a way of fetching a range of a stored object, up to a maximum size of 512 KiB. A restore source does not hold the seed, the kit, or any plaintext data. For the `kr backup restore` command, this is the relay of the control daemon. In tests, it is often a custom implementation which provides whatever data is needed for that test. The restore does not trust any data from the source until it has been checked.

The checks are made in a fixed order. First, the checkpoints that the paired hosts gave this computer are read; if they cannot be read the restore stops before anything is derived or asked (`RestoreError::PairingCheckpointsUnreadable`). Second, the checksum of the kit is checked, before anything is derived or asked. Third, the service configured in the host has to be one of the services listed in the kit, and the bundle key is derived from the kit's own spelling of that origin. Fourth, the bundle is opened using the seed, and every writer and producer the restore trusts is taken from it, and the bundle's checkpoints are one of the two places a checkpoint can come from; the other is what the paired hosts gave this computer, which counts only for an archive that host produces. Fifth, there has to be exactly one authenticated entry in the bundle for the chosen archive and the configured service. Sixth, the newest generation of the archive is fetched, held to the bundle's own checkpoint for it and to nothing else, since no paired host's checkpoint is known to count until the publication names its producer. A service that holds nothing as new as the bundle's checkpoint is asked once more without it, so that an older generation it holds back is named; one that holds nothing stops the restore with that reason, and there is no fallback to an older, genuine generation. Seventh, the publication is verified before any object is read: that it is well-formed, that its writer is one the bundle names and the identifier is that writer's own key's, that it bears that writer's signature, and that it is for the chosen archive. Only then is its producer read, the one key that wrapped its manifest key (none when the descriptor holds no wrap or names two senders), and the floor is made once, from the bundle's checkpoints and the checkpoints of that producer that paired hosts gave this computer. The declared length of the manifest is within its bound, and the generation is admissible against that floor; the same floor then opens the archive and judges an older generation a person names. Eighth, the manifest is opened, using the trusted writers from the bundle and the one trusted producer.

`FilesRestore::prepare` takes the one older generation a person may name (`accept_older`). Held to the bundle's checkpoint, a service that holds only an older generation answers nothing; the restore then asks again without the checkpoint, verifies what the service holds as it verifies any publication, and names it in `RestoreError::OlderThanTheCheckpoint` together with the generation the bundle's checkpoint records. A paired host's checkpoint holds an older generation back as `RestoreError::Publication` with `PublicationRefusal::Generation`, one variant whichever ask found it, and the standing's source (`CheckpointSource::Pairing`) carries the host's endpoint as data. A name for the generation the service holds restores it (`GenerationStanding::OlderAccepted`), unless the bundle's own checkpoint for that generation names another manifest: then it is refused as a substitution, and the refusal names the bundle (`GenerationStanding::Substituted`); a name for any other generation refuses as before, and a name for an archive that has no checkpoint, in the bundle or in what the paired hosts gave, is `RestoreError::NoCheckpointToAcceptPast`. A name given when the service holds a generation the checkpoint accepts without one, the checkpoint's own or a newer one, is `RestoreError::NamedGenerationNotHeld`: the word covers the one older generation it names and nothing else, so the plan's standing and its digest differ from a restore without the word only when it was needed.

The checkpoints the paired hosts gave this computer reach a restore as one value, `pairing::checkpoint::Held`, which the caller reads once and passes to `FilesRestore::prepare` and `FilesRestore::archives`; the library reads nothing else and never writes to them. A caller that has no store of paired hosts, as `kr backup restore` has none on a host, passes `Held::Absent`, and its restore is held to the bundle's checkpoint alone: the command restores under the bundle's own record only and does not use what a host reported. `Held::Unreadable` refuses both the restore and the list with `RestoreError::PairingCheckpointsUnreadable`, before the service is asked, and is never read as no checkpoints. For one archive at one service the floor is the highest generation among every checkpoint the bundle records for the archive and the checkpoints that paired hosts gave for it and that name the publication's producer, with its source, which names the host's endpoint for a host's checkpoint; equal checkpoints are the bundle's. A paired host's checkpoint counts only for an archive that host produces: each entry names the host's endpoint and the producer key, the publication names its producer once the writer's signature has verified, and only the entries of that producer count. Of those, the highest generation holds, and at one generation the smaller manifest hash, then the smaller endpoint, so the order the file keeps the entries in decides nothing. A publication with no producer, an archive whose producer no entry names and a viewer pairing, which makes no entry, are held to the bundle's floor alone, and a host that was forgotten keeps its entries, which still hold its own archive. Two checkpoints at the floor's generation that name different manifests are a disagreement, whether they are the bundle's and a paired host's (`RestoreError::PairingCheckpointDisagrees`) or two in the bundle (`RestoreError::BundleCheckpointsDisagree`), the first naming the host's endpoint: only that generation is refused, a generation below the floor is a replay under either, and one above it restores. A paired host's checkpoint is the one entry that the order above picks, so a disagreement with the bundle needs that entry's manifest to differ. The bundle's checkpoints stay the only set a restore records into, so a checkpoint a host gave is never copied into the bundle. `RestorePlan::pairing` and `Candidate::pairing` (`PairingStanding`) say what the paired hosts' checkpoints hold for the archive's producer, or that a host owes one; a publication that fails its signature, and a service that holds none, name no producer. The plan's digest does not cover `RestorePlan::pairing`.

`FilesRestore::archives` lists the archives the bundle names at the service, each with the newest generation the service holds, verified as a restore verifies one and without reading an object. An archive is asked for held to the bundle's checkpoint for it, and to no paired host's. A service that answers nothing is asked again without it, as a restore asks: one that holds only an older generation is `CandidateState::HeldBack`, with both generations and the source of the checkpoint, which names the host's endpoint when a host's checkpoint holds it back, and one that holds nothing is `CandidateState::Nothing`. A service at the generation two checkpoints name differently is `CandidateState::CheckpointsDisagree`, with the host's endpoint, and one that offers another manifest for the generation a paired host reported, where the bundle says nothing against it, is `CandidateState::HostNamesAnother`. An offline export is one file of ciphertext: `PreparedRestore::export` copies the bundle as the service sealed it, the publication this restore verified, the encrypted manifest and every object the signed manifest names, each object checked against the manifest's hash on the way in (an archive over `MAX_EXPORT_BYTES`, 256 MiB of ciphertext, is `RestoreError::TooLargeToExport`: an archive can reach 1.5 GiB, the file is read whole into memory, and such an archive restores from the service only, so with the service gone it has no offline copy until the export is streamed), and `FilesRestore::export_bundle` copies the bundle alone after it has authenticated under the kit. `OfflineExport` is canonical KR-CBOR-1 with a format line (`OFFLINE_EXPORT_FORMAT`), which a reader of another format refuses by name, and the bundle, the manifest and the members in it stay as the service holds them, encrypted. What is in the clear is what the service holds in the clear: the service's origin as the kit spells it, the archive's identifier, and the publication and descriptor's public metadata (the generation, the writer's identifier and signature, the instants, the identifiers, lengths and hashes of the objects, and the identifiers of the sender's key and of each recipient's key in the manifest's key wraps, which tell an observer which exports were made for one recovery recipient). `ExportSource` is a `RestoreSource` over such a file, so a restore from it runs every check a restore from the service runs; held to a checkpoint the bundle records, a file with an older generation answers nothing, as a service does. `AccountSource` is the `RestoreSource` for a device that holds the account: it reads the bundle, the newest publication and the objects from the service with the device's signature and the account's token.

A caller that shows a person which host holds an archive back is given the host as data and finds its name itself. The library's sentences hold no host name: the host is the endpoint in `CheckpointSource::Pairing`, in `CandidateState::HeldBack`, `CandidateState::CheckpointsDisagree`, `CandidateState::HostNamesAnother` and in the restore errors that carry it, and `Held::Read` lists every host of `hosts.json` by endpoint and name, read together with the entries, so that the caller looks the host up by endpoint, never by name or by the declared device identifier. A host that the list no longer holds is still named by its endpoint, and its entry still holds. The companion's list of archives shows each such host by its name as text and by its mark, and says which of three forms of the host's name applies (a name, no name, no longer listed); `docs/pairing/README.md` states the mark and what a checkpoint does not stop.

`PreparedRestore::record_checkpoint` is the step after the files. It reads the bundle again through the restore's source, holds the read to the place the first read found, authenticates and opens it, changes only this archive's checkpoint with `recovery::advance_checkpoint`, moves the revision on by one and writes it through a `BundleWriter` at the place it read. Every read is held to the strongest bundle this restore has read so far, the first read and each attempt before it: a bundle of an older revision than the newest read (`RecoveryError::BundleWentBackToAnOlderRevision`), or one that records an older generation than the highest read for any archive, not only the one restored, or none (`RecoveryError::CheckpointWentBack`), writes nothing. So a restore of an older generation the person accepted, and a service that answers a retry with an older authentic bundle than one an earlier attempt read, never lower a checkpoint the restore saw or drop what a newer revision added. A writer that answers a conflict makes it read and merge again, up to four attempts; an answer that was lost does the same, and so does a refusal for now, because the next read either finds the checkpoint recorded or finds the bundle where the lost write compared, and a request that arrives late then compares against a place the bundle has left and changes nothing. Only the service's definite word ends the step, and `HostWord` tells it from the others, as it does everywhere a send is settled. No counter is kept anywhere. For the `kr backup restore` command the writer is the relay of the control daemon (`backup.bundle.write`). A failure of this step never undoes the restore.

After these checks, a `RestorePlan` is constructed, classifying each member of the manifest by its name. If a member has a name which does not fit the naming convention, it is refused. A refused kind carries the reason from the table, and a member over its bound is refused along with the number that broke it. A digest of the restore plan, over a domain string, the environment, the destination, the service, the archive, the generation, the manifest hash, the time the writer signed it, the writer, the standing, the bundle revision and the decision on each member, is the thing the user confirms, so a confirmation is for the plan that was shown. `PreparedRestore::member` reads the ciphertext of one admitted member, using ranges, checks that it has the length and the hash given in the manifest, requires its final authenticated record, and returns the plaintext as a whole, to be written to a filename determined by its role and number. None of the filenames come from the archive. `RestoreError` says why a restore stopped, in words which carry nothing the service sent.

### Settings after a restore

The recovery bundle may carry the owner device's settings as one member, `RecoveryBundle::device_settings`, which the settings restore reads and `BundleStore::save_settings` decodes to compare it with what the device chose. Section 20 ¶10's list of what the bundle holds is not exclusive, and the member is not session content: it holds the values a person chose on the device and grants nothing. The bundle's schema version stays the same, and a bundle that holds no member encodes to the bytes it always did (`a_bundle_with_no_settings_member_encodes_as_it_did_and_one_with_it_round_trips` in `crates/kr-protocol/src/vectors.rs`, against the `recovery_bundle` vector in `fixtures/service/services.json`).

`kr backup restore`, `PreparedRestore::record_checkpoint`, a host's cover and `ArchiveEntries::commit` read and write the member's bytes as they are and never decode them, so a member that no build can read fails the settings restore and nothing else. A bundle that holds the member can be read from 0.79: a 0.78 `kr` or companion opens the bundle, refuses the member it has no name for, and says the bundle did not authenticate, on every read of the bundle and not only a restore. In `read_bundle`, from 0.79, `RecoveryError::BundleNotAuthentic` means a decryption failure only (`migrate` still returns it when the bundle read back at the new location is not the one it wrote). A bundle that opened and holds what the build does not read is `RecoveryError::BundleNeedsANewerKr`, whose sentence is "Your recovery bundle opened, but this version of KalaReach cannot read it. A later version may have written it. Update KalaReach, then try again."

The member is a canonical map of `values` and `pad` (`DeviceSettings`, `encode_member` and `decode_member`). `values` holds each setting by its name, as text, a number or a switch, and nothing else: no object identifier, revision, device identifier, note of where an object stood on the sync service, key or label. `pad` is zero bytes that bring the encoded member to a multiple of `DEVICE_SETTINGS_BUCKET_BYTES` (1 KiB), because the sealed bundle has no size bucket of its own and "dark", "light" and "system" would otherwise differ by a byte. The encoded member is at most `MAX_DEVICE_SETTINGS_BYTES` (8 KiB), checked when it is written and when it is read, and each side asks the table whether device configuration may be backed up or restored.

Privacy mode does not stop the member. It is not session content, so it follows the colour mode's rule: it is saved whether privacy mode is on or off. The bundle's own write path takes no privacy state.

One policy holds for every write of the bundle, `BundleStore::commit`, `PreparedRestore::record_checkpoint` and the first bundle of `prepare_setup` alike. The service keeps a sealed bundle up to 128 KiB, and what a restore verifies archives with is worth more than the settings. A settings write (`BundleStore::set_settings`) is refused with `RecoveryError::SettingsDoNotFit` when the member is over its cap or the sealed bundle would leave less than `TRUST_ROOM_BYTES` (8 KiB) of room. A write of a writer, a producer, a collection or a checkpoint that would not fit with the member is sealed without it, and `BundleStore::settings_dropped` or `CheckpointRecorded::WrittenWithoutSettings` says so; one that does not fit without the member either is `RecoveryError::BundleTooLarge`.

`BundleStore::save_settings` takes what the caller read from the device's settings file for this call, reads the bundle, compares the member with it, and writes only when they differ, by the bundle's own compare-and-swap; the caller's value is kept across the reads that follow a conflict. It reads again after a conflict, three times in all, and returns the last conflict after that. While a write of the bundle is open it is `RecoveryError::BundleWriteUnsettled`, because the open write may have changed what the bundle holds. A file that was read with nothing chosen in it clears the member. A file that could not be read (`LocalSettings::Unreadable`) is not a choice of nothing: the member stays and the call is `RecoveryError::SettingsUnusable`. `BundleStore::remove_settings` takes the member out alone: it ends an outstanding write first, reads the bundle and writes it with the member cleared, so the collections, the writers, the producers and the checkpoints leave byte for byte as they were. A removal whose answer never came back is `RecoveryError::BundleOutcomeUnknown` and stays unsettled until it is ended.

`FilesRestore::settings` reads the member with the kit alone, from the service or from an export file (`ExportSource`, which needs no account and no network). It authenticates the bundle under the key the kit and the origin derive, decodes only the member and answers `SavedSettings`: the settings and the instant the bundle was last written, or `SavedSettings::NoneSaved` for a bundle that holds none. An unreadable member is `RecoveryError::SettingsUnusable`. The bundle's instant moves with every writer and checkpoint write and does not date a change to the settings, so a newer save cannot be proven.

A restore gives back the settings as values. It never gives back:

* a settings collection's key, at any epoch. The recovery seed opens the bundle, so a key inside
  it would be a way into the collection for anybody holding the seed;
* the collection's key records, or the old device's membership of the collection. Who may read the
  collection is authority, and restored settings cannot overwrite authority;
* a note of where the settings stood on the sync service. The restored device is a new
  installation, so the note would describe a place its copy never reached; its first publication
  compares against nothing and learns from the service where the settings stand.

This library returns the values and writes nothing on the device. Putting them there is the application's step, which is to replace nothing the device already chose, since choosing between two versions of the settings is the person's, not the last writer's; no code applies that rule yet.

The companion saves the member in one step, `Recovery::save_settings` in `apps/companion/src-tauri/src/recovery/saving.rs`. The step takes the recovery lock, ends any write whose answer was lost (a cover's too, and the first write of all), and only then stops if the writer's level is closed (below) or the person turned saving off (`settings_stopped` in the recovery record); then it reads the bundle, compares the member with the settings file and writes with the bundle's compare-and-swap. An unknown outcome of the step's own write is ended at once, and the line says "saved" only after a write the service confirmed or a read that shows the same settings. Every trigger goes through the step: the start, a change to the settings once they have been quiet for 30 seconds, a recovery step that reached the service, a turn-on or a removal whose answer was lost, the person's "Save them again", and the end of the window after a step that failed. They share one monotonic deadline per process that only moves forward, checked and moved under the lock, so the step writes at most once in ten minutes; a conflict is read again three times and then waits for the next window. A change to the settings takes the line away until a step has ended after the change, a change made while a save runs included, and the page is told so that the card reads recovery again. The page is also told, on `kr://recovery`, each time a step that ran by itself ended.

The step writes no member while the oldest retained level (`kr_protocol::retained::RETAINED_WORKER_LEVELS`) is below 0.79, because once any device writes the member every older build fails every read of the bundle, and devices of one account update on their own schedules. The gate opens by itself when the oldest level a release retains is 0.79 or later. It binds the writing of the member only. A step ends a write whose answer was lost whatever the level, since that fences a request and reads a bundle and writes no member, so the person settles only what the service cannot be asked about. The gate does not bind what the person does: the page shows no saving line while it is closed, but what the bundle stores is listed (a member that a later build wrote shows as the row "Settings saved with your recovery bundle"), the person's removal of it works, and a restore reads it.

The person removes the saved settings through the retained flow's three commands, with the reference `settings-saved` and a native dialog the page cannot answer (its default button, Return, does nothing). The removal turns saving off before anything is sent, takes the member out alone (`BundleStore::remove_settings`: the collections, writers, producers and checkpoints stay as they were), and reports a removal whose answer was lost as unconfirmed: the settings stay listed until the service confirms it, and the next step ends the write before anything else. A bundle that holds no member lists no row and refuses the removal. `recovery_resume_settings` turns saving on again. A device that is signed out is told to sign in to the service the record names wherever a record exists (the continuation of a turn-on, a settle, a cover, a read of the bundle, the removal of the saved settings); only a first turn-on, which has no record, is told to sign in before turning recovery on.

A device that has not turned recovery on restores with `recovery_restore_settings`. The page names only whether the bundle is an exported file. Native code raises the open panels (the kit, then the file), reads the kit and the file from the paths they return, and clears the kit when it is dropped; the page is told what the restore came to and no path, locator or key. A kit whose service is not the one the device is signed in to is refused before anything is sent, and an exported file needs no account and no network. The colour mode is put back through the settings file's own compare-and-swap (`LocalSettings::replace_colour_mode`), so a device that has chosen already, or whose file cannot be read, is told so and left as it was. A member that decodes and holds only values this build does not read is "unusable", and an empty one is "none saved". A restore that puts the colour mode back tells the window as any other change to the settings does, so the window shows it at once. A restore from the account that cannot use the account says to sign in to the kit's service, or to sign in again to allow the read, and then to restore again; an export path that is no regular file says so in `kr backup restore`'s words.

So a restored device syncs nothing until it is a member again, exactly as a new device would be.
The owner pairs it with a host again under a grant that manages the host, a member shares the
collection with it, and the owner confirms the join on the restored device. Its keys are new, since
no reusable key is backed up, so the records that listed the device it replaces give it nothing. The
lost device is revoked at the host and a member rotates it out. With no member left, the owner starts
a new collection on the restored device, with the restored settings.

The seed comes from the kit or from a device's secure store. Those are the two, and a service is
not one of them, so an account password reset returns an account and nothing else.

## Requirement rows

| Row | What this library does for it |
| --- | --- |
| KR-REQ-04.23 | The local path is a socket and the remote path is iroh, behind one seam, so a caller chooses a host rather than a transport |
| KR-REQ-04.19 | The JSON representation as this library reads it: every managed-service answer goes through `services::json`, which refuses one that names a member twice at any depth, two spellings of one name included (`a_text_that_names_a_member_twice_is_refused_at_any_depth`), and a walk of the service modules fails when one of them decodes answer text any other way (`nothing_but_this_reader_decodes_the_text_of_an_answer`, both in `crates/kr-client/src/services/json.rs`). Each client is held to it: `a_success_that_names_its_recovery_twice_is_not_one_this_client_reads`, `a_lease_answer_that_names_a_member_twice_is_an_unknown_outcome`, `a_session_answer_that_names_a_member_twice_is_not_a_call_this_client_reads`, `a_refusal_that_names_its_reason_twice_is_not_one_this_client_reads`, `a_token_answer_that_names_its_access_token_twice_is_refused` and `an_id_token_that_names_its_subject_twice_is_refused_and_hands_back_its_refresh_token`. The envelope `services::signed` reads carries nothing beside `ok` and its `data` or `error` (`an_envelope_that_carries_any_other_member_is_not_one_this_client_reads`) |
| KR-REQ-10.23 | A code pairs through the product client and a room, with the budget on disk, and the committed device reads its own `pair.status` over its authorised connection (`a_device_pairs_by_code_through_the_product_client` in `crates/kr-controller/tests/pairing_client.rs`, and through a room behind TLS in `a_device_pairs_through_a_room_behind_tls`). A host's confirmation tag with one bit flipped ends the attempt ambiguous before anything is trusted (`a_host_tag_that_does_not_verify_ends_the_attempt_before_anything_is_trusted`) |
| KR-REQ-10.27 | The candidate's room socket, its TLS verification and its frames (`crates/kr-client/tests/pairing_room.rs`), what each way a room can fail is called (`crates/kr-client/tests/pairing_failures.rs`), and `pair.finish` bound to the peer the connection authenticated (`the_finish_is_bound_to_the_endpoint_the_client_authenticated`) |
| KR-REQ-10.36 | `a_device_pairs_directly_through_the_product_client`: a direct invitation redeemed over iroh and committed. In `a_direct_redemption_proves_nothing_to_the_wrong_host_and_shows_no_wrong_value`, a secret with one bit flipped is refused and locks nothing, and no proof goes to a host the invitation did not pin. `a_device_waits_inside_the_hosts_request_budget_for_an_owner_who_takes_their_time` waits for the owner until the host has answered it more times than one unpaired connection allows in all, inside the budget a host serves an unpaired connection by |
| KR-REQ-10.37 | The value both devices show is computed on the device and shown grouped only when the host's answer agrees (`a_finish_answered_with_another_value_shows_no_value`, `a_direct_redemption_proves_nothing_to_the_wrong_host_and_shows_no_wrong_value`). A device that was committed while its connection was silent learns it by connecting as the identity derived for it (`a_permission_denied_status_refusal_starts_one_recovery_that_ends_paired` in `crates/kr-client/src/pairing/candidate.rs`, `a_device_committed_while_its_connection_is_silent_recovers_as_the_device_it_became` in `crates/kr-controller/tests/pairing_client.rs`), and the host tells a committed result only to the connection that proved the candidate (`a_second_connection_of_the_candidate_is_not_told_it_is_committed`, `a_second_connection_that_repeats_the_redemption_is_refused_once_the_owner_approves` in `crates/kr-controller/tests/pairing_methods.rs`) |
| KR-REQ-10.38 | One invitation format: what `pair.invite` issues reads back in this reader in both modes (`the_hosts_invitation_reads_back_in_the_companion_reader`), and `crates/kr-client/tests/pairing_invitation.rs` reads the payloads `fixtures/pairing/codes.json` publishes and refuses everything else |
| KR-REQ-10.46 | `services::authority` carries the durable authority feed, and the seven legs in `tests/integration/sync/tests/authority.rs` hold a live deployment and this client's feed record to the retention, validation, revision, acknowledgement and staleness rules together; the companion's publisher signs a request, publishes it, and reads a real host's acknowledgement back in `apps/companion/src-tauri/tests/revocation.rs` |
| KR-REQ-10.47 | `sync::StoredCollectionKeys` keeps a collection key in the operating system's credential store, or in the owner-only directory section 10 offers in its place. The `crates/kr-client/src/sync/keys.rs` tests check that directory on Unix, directory and files both, which is where those modes mean something; the credential store itself is `a_key_kept_in_the_platform_store_is_read_back_from_it_and_taken_away_again`, which writes one item named for the run and takes it away again. An ordinary run leaves it out as ignored, and a run that includes it with `--ignored` also sets `KR_TEST_PLATFORM_SECRET_STORE=1`, without which it fails before it writes, because on a person's own machine that store is their login keyring |
| KR-REQ-11.46 | The controls a client offers, and what each one does to a session |
| KR-PERF-006 | The client's own share of a reconnect: it holds no work of its own between a host's answer and a screen a terminal can draw. What the attach and the host spend is theirs |
| KR-REQ-17.14 | A session, a draft and a control need no managed service, and none of them changes when one is configured. A fork's client in each of the five places receives each call, and availability only explains (`a_fork_replaces_every_service_client_and_availability_only_explains_it`). In the companion, settings sync with a draft's publication, its bringing down and its removal, and its members, recovery's bundle store, the push desk and the voice call close reach their services through the clients they are given (`settings_sync_talks_to_the_service_client_it_was_given_at_the_origin_its_record_names`, and after the setting changes `a_choice_between_versions_and_a_dropped_copy_go_to_the_service_the_record_names`, `a_computer_taken_out_reads_its_offers_and_joins_at_the_service_its_record_names`, `a_record_put_right_goes_on_naming_the_service_it_was_made_at`, `asking_again_for_a_kept_copy_to_go_asks_the_service_the_record_names`, `a_step_finishes_a_copy_drop_the_service_could_not_be_reached_for_at_the_service_the_record_names`, `a_settings_write_whose_answer_was_lost_is_settled_at_the_service_the_record_names`, `a_draft_whose_answer_was_lost_is_settled_at_the_service_the_record_names`, `content_that_says_what_this_computer_says_is_let_go_at_the_service_the_record_names`, `the_first_object_is_asked_for_and_made_at_the_service_the_record_names`, `a_refused_sealing_is_followed_and_its_copy_dropped_at_the_service_the_record_names`, `a_following_that_stopped_after_a_refused_sealing_is_finished_at_the_service_the_record_names`, `a_draft_publication_that_never_arrived_is_fenced_at_the_service_the_record_names`, `a_draft_of_another_device_comes_down_through_the_client_at_the_service_the_record_names`, `a_kept_copy_of_a_draft_is_dropped_through_the_client_at_the_service_the_record_names`, `a_removal_found_by_asking_the_service_goes_through_the_client_the_record_names` and `a_removal_for_no_host_goes_through_the_client_at_the_service_the_record_names`; `recovery_asks_its_clients_for_the_service_its_record_names`, and with the account at another service or only the setting changed `a_record_is_refused_to_an_account_signed_in_elsewhere_whatever_the_setting_names`, `a_record_is_read_and_covered_at_its_own_service_when_the_setting_names_another`, `recovery_goes_on_with_an_unkept_record_at_its_own_service_when_the_setting_names_another`, `turning_recovery_on_adopts_an_earlier_write_at_the_records_service_when_the_setting_names_another`, `a_lost_write_is_settled_and_the_host_covered_at_the_records_service_when_the_setting_names_another` and `a_replacement_cover_goes_through_the_clients_at_the_records_service_when_the_setting_names_another`; `the_push_desk_talks_to_the_gateway_client_it_was_given`, for the registration and for telling the host of a choice afterwards, `a_gateway_factory_that_cannot_make_its_client_is_reported_as_none_configured` for a factory that fails, and `a_device_runs_reissue_asks_the_client_the_factory_makes_for_the_gateway_the_desk_talks_to` for a device run's reissue; `a_call_the_host_cannot_be_told_about_is_closed_at_the_service_over_its_own_route`), and the account's client receives the code exchange (`the_desktop_hands_the_ceremony_to_the_browser_at_the_fixed_origin`), and the account sheet reports which services it holds a client of, leaving out one whose factory cannot make its client (`the_application_reports_the_managed_services_it_holds_a_client_of`, and for managed inference `a_call_the_host_cannot_be_told_about_is_closed_at_the_service_over_its_own_route`) |
| KR-REQ-17.40 | The report of an exhausted relay: a new connection that a relay on its route turned this device away from fails as that refusal, with the relay's kind of refusal, its words and what may still work, while established and direct connections carry on (`an_exhausted_relay_is_the_reported_reason_a_new_connection_fails` in `crates/kr-controller/tests/network.rs`; each kind, the route and the direct paths in `crates/kr-transport/tests/relay_refusal.rs`) |
| KR-REQ-23.57 | The retry rules: which classes of request may be retried automatically, and what a person is offered for the rest. A gateway's 502 or 504 on a request that may have run is an unknown outcome and is never sent again: `kr_req_23_57_a_gateway_that_lost_an_exchange_or_a_refresh_leaves_its_outcome_unknown` for the account service's code exchange and refresh, `kr_req_23_57_a_gateway_that_lost_a_starts_answer_leaves_the_creation_unknown` for a voice start, and `kr_req_23_57_a_gateway_that_lost_a_deletion_or_an_authority_request_leaves_its_outcome_unknown` for the signed calls that are not safe to send again, each with the service's own refusal on a 502 and the calls that are safe to send again as its controls. A request safe to send again goes once more when the service answers `SERVICE_UNAVAILABLE` with a delay it waits: `kr_req_23_57_a_request_safe_to_repeat_goes_once_more_after_the_delay_the_service_stated`, `kr_req_23_57_a_second_answer_that_the_service_is_unavailable_is_the_answer` and `kr_req_23_57_a_request_sent_once_more_keeps_the_instant_its_caller_stated`, with `kr_req_23_57_a_request_not_safe_to_repeat_is_never_sent_again`, `kr_req_23_57_an_answer_that_is_not_the_services_request_to_send_again_is_the_answer` and `kr_req_23_57_a_lost_answer_means_what_the_request_allows` as its controls, and against a deployment `kr_req_23_57_a_delivery_the_mailbox_finished_late_goes_once_more_and_is_stored_once` and `kr_req_23_57_a_delivery_the_mailbox_finished_late_twice_comes_back_as_that_answer` in `tests/integration/sync`. The service's own `OUTCOME_UNKNOWN` (504), which it answers when nothing can settle whether an authority-feed change or a settings-sync exchange without a request identity took effect, is that outcome for every request: sent once, never again, with the person asked to check whether it went through, in `kr_req_23_57_an_unknown_outcome_is_sent_once_and_asks_the_person_to_check_it` |
| KR-REQ-23.21 | A chunk never shares the control connection: it travels on its transfer's attachment-chunk lane at the attachment bound, under that connection's own window (`a_full_chunk_travels_on_the_lane_under_the_window_the_host_renewed` and `a_lane_refuses_another_transfers_chunk_before_sending_it` in `crates/kr-client/tests/chunks.rs`). On a paired host the same chunk travels on a data stream of kind `attachment_chunks` beside the control stream, never on it, after the host said it takes one: `an_upload_goes_on_a_stream_after_the_host_said_it_takes_one`, `a_stream_the_client_reset_is_replaced_and_only_the_rest_is_sent`, `the_refused_windows_marker_survives_the_lanes_replacement` and `a_lane_that_waits_for_a_window_holds_no_stream_for_the_host_to_reset` in `crates/kr-client/tests/network_chunks.rs` |
| KR-REQ-14.12 | An upload whose lane drops resumes from `upload.status` under its identifier and sends only what the host is missing (`the_driver_resumes_from_the_status_bitmap_after_its_lane_drops`); a plan that holds a transfer starts from status and publishes nothing twice (`a_plan_that_holds_a_transfer_starts_from_status`); a reservation without a definite answer is never made again, whether its reply was lost, the host could not report it, a receipt alone settled it or the call was abandoned (`an_uncertain_reservation_is_never_reserved_again` and the tests beside it), all in `crates/kr-client/tests/chunks.rs`. Against the controller itself: `an_upload_resumes_from_status_after_its_chunk_connection_drops` in `apps/companion/src-tauri/tests/transfers.rs` |
| KR-REQ-14.16 | The client's check of each downloaded chunk: bytes that do not match their descriptor, and a descriptor other than the one `download.begin` gave, are refused (`a_downloaded_chunk_that_is_not_the_one_described_is_refused` in `crates/kr-client/tests/chunks.rs`) |
| KR-REQ-12.31 | The companion's drop goes through this library's upload: four full chunks and a remainder reach a verified handle whose bytes read back chunk by chunk and whole, against the controller on the same machine (`a_dropped_file_of_several_full_chunks_reaches_a_verified_handle` in `apps/companion/src-tauri/tests/transfers.rs`) |
| KR-REQ-26.14 | No inherited variable chooses what this library's clients trust or which proxy they go through. The service client and the room socket refuse a server that only a store named by `SSL_CERT_FILE`, `SSL_CERT_DIR` or both vouches for, as they do with neither set (`no_certificate_variable_chooses_what_a_client_trusts` in `crates/kr-client/tests/trust_store.rs`); a client from `client_builder` reaches its server directly while the proxy variables name another (`no_proxy_variable_moves_a_client_this_product_builds`), and the service client goes through the proxy its caller names and not around it (`crates/kr-client/tests/proxy_selection.rs`); a host's room socket opens through its proxy as a tunnel, and a proxy that refuses or cannot be reached ends the attempt (`crates/kr-client/tests/pairing_room.rs`) |
| KR-REQ-24.13 | A draft outlives its attachment, its connection and another device's write, and is never replaced by remote content. A draft settled after its answer was lost is still never submitted, and neither is a draft whose collection was put back, which is kept beside the restored one (`a_draft_outlives_its_attachment_its_connection_and_another_devices_write` and `a_draft_whose_collection_was_put_back_is_kept_beside_and_never_submitted` in `crates/kr-client/tests/session.rs`). A draft publication whose collection was put back from an archive that held no draft is never attempted again under its identity (`a_draft_whose_collection_was_put_back_empty_is_never_attempted_again_under_its_identity`), while a collection that holds nothing in the history this device reads moves nothing (`an_empty_collection_in_the_history_this_device_reads_moves_nothing`), both in `crates/kr-client/tests/sync.rs` |
| KR-REQ-20.13 | Per-object revisions and compare-and-swap writes, a lost comparison kept beside rather than resolved by a clock, the person's choice leaving no copy on the device or the service, the settlement of a write whose answer was lost through the request's own identity, for a draft as for a setting, the closed kind set that no restore can reach host authority through, and drafts that stay drafts. Across a restore: a note in one history meets its collection put back in another and follows it, while a service that went back within one history is still refused (`a_note_in_one_history_meets_its_collection_put_back_in_another_and_follows_it`, `a_service_that_went_back_in_its_own_history_is_still_refused`); a fetch from a collection put back keeps both versions and writes nothing away (`a_fetch_from_a_collection_put_back_keeps_both_versions_and_writes_nothing_away`); an answer from a history the collection was put back from moves nothing (`an_answer_from_a_history_the_collection_was_put_back_from_moves_nothing`), all in `crates/kr-client/tests/sync.rs`; and every answer's recovery identity is read and required, once (`every_answer_names_the_history_its_places_are_in` and `a_success_that_names_its_recovery_twice_is_not_one_this_client_reads` in `crates/kr-client/src/services/sync/tests.rs`). A fetch that finds its collection put back empty follows it into the history the restore began and frees the next publication (`a_fetch_that_finds_its_collection_put_back_empty_follows_it_and_frees_the_next_publication`), and an empty collection moves nothing in a history already put back from or for a fetch made before the device moved on, and takes a note left in the history it replaced (`an_empty_collection_in_a_history_already_put_back_from_moves_nothing`, `an_empty_collection_answering_a_fetch_made_before_the_device_moved_on_moves_nothing` and `an_empty_collection_in_the_history_this_device_reads_takes_a_note_left_in_the_one_it_replaced`), all in `crates/kr-client/tests/sync.rs`; a locator put back without its bundle is refused as a bundle put back (`a_locator_put_back_without_its_bundle_is_refused_as_a_bundle_put_back` in `crates/kr-client/tests/recovery.rs`). The legs in `tests/integration/sync/tests/sync.rs` hold a live deployment to the same rules through `services::sync`, with two client stores under one installation, and hold a deployment never put back to naming no history, a fetch of an object never published included (`kr_req_20_13_a_fetch_of_an_object_never_published_answers_its_absence_under_no_history`); in a claimed collection, through `sync::SharedCollectionService`: `a_refused_write_in_a_claimed_collection_keeps_the_other_devices_settings_for_the_person` and `settings_written_into_a_claimed_collection_are_read_back_sealed_under_its_key` in `crates/kr-client/tests/shared_settings.rs`, and, through the companion's commands, `a_change_on_both_sides_is_kept_for_the_person_and_nothing_picks_between_them`, `keeping_what_another_device_wrote_takes_it_as_this_computers_own`, `a_choice_made_while_the_first_read_is_out_does_not_replace_what_the_other_device_wrote`, `a_step_that_stopped_before_taking_what_was_read_does_not_let_the_next_choice_replace_it` and `a_check_that_finds_nothing_new_writes_nothing_and_a_later_change_is_still_followed` in `apps/companion/src-tauri/tests/settings.rs` |
| §24 privacy | The fence, the cancellation, the removal, the pinned-label rule, a publication in flight when privacy mode is enabled, a draft's as well as a setting's, work whose caller walked away staying outstanding, and the settlement of a dispatch whose answer was lost: applied, refused, and a request the service holds no receipt for, which stays counted under the generation in force and is ended at the service once privacy mode has moved past it, keeping the account of what left wherever the service cannot establish that nothing ran. Across a restore, a request attempted before its collection was put back is ended at once with its account kept (`a_request_attempted_before_its_collection_was_put_back_is_ended_at_once_and_keeps_its_account`), and a refusal before the service's cutoff ends the attempt with its account kept and holds the barrier while an attempt signed later could still run (`a_refusal_before_the_cutoff_holds_the_barrier_while_an_attempt_signed_later_is_on_its_way`). A client fenced by privacy mode sends a live deployment nothing (`kr_req_24_28_a_client_fenced_by_privacy_mode_publishes_nothing_and_keeps_its_pinned_labels`). Turning the generation on is the host's, and this client is one subsystem of it |
| KR-REQ-24.28 | The settings-sync client's part. An empty collection whose answer arrives after privacy mode fenced the generation it was asked under writes nothing, not even the history it names: a setting's fetch and a draft's are told the result is late, and a publication whose refusal was settled before the fence is told its result was discarded (`an_empty_collection_read_after_privacy_mode_moved_on_writes_nothing` in `crates/kr-client/tests/sync.rs`). A draft publication in a collection put back empty is ended with its account kept (`a_draft_whose_collection_was_put_back_empty_is_never_attempted_again_under_its_identity`), and a client fenced by privacy mode sends a live deployment nothing (`kr_req_24_28_a_client_fenced_by_privacy_mode_publishes_nothing_and_keeps_its_pinned_labels`). The rest of the row, the work in flight and what privacy mode reports, is the host's and its workers' |
| KR-REQ-18.05 | The encrypted settings sync part only: the service holds ciphertext in a declared size bucket and never a setting, against a live deployment as well as the suite's own service (`kr_req_18_05_a_setting_is_stored_sealed_in_a_declared_bucket`), and the feature names its three parts and which of them are optional. A device receives a collection key only through its own wrap in a record it accepted, and only after its hosts committed its pairing and the owner confirmed the addition and the join (`a_production_device_receives_its_key_through_its_own_wrap_and_keeps_it_in_its_store`, `nothing_is_sealed_to_a_device_its_host_has_not_committed` in `crates/kr-client/tests/membership.rs`, against the suite's own service and hosts). Across a restore, a device follows a collection put back only from the head it holds and is otherwise out until the owner confirms a join (`a_collection_put_back_without_the_head_this_device_holds_leaves_it_out_until_a_join`, with its control `an_older_revision_in_the_same_history_leaves_the_head_standing`, in the same file). The backup part, for a device's settings: they go to the service as one member of the recovery bundle, sealed under the key the kit derives, and the member is padded to a 1 KiB bucket, so the encoded member has one length for every colour mode and the service holds ciphertext and never a setting (the sealed bundle's own length also holds the trust entries, so it is not a bucket), and privacy mode does not stop them, as it does not stop the colour mode's sync (`the_member_is_padded_to_a_1_kib_bucket_and_holds_only_what_it_was_given` in `crates/kr-client/tests/settings_member.rs`, which measures the encoded member and not a sealed bundle; the bundle's write path takes no privacy state, which `bundle.rs` states; the companion's step has no input for privacy mode either, its inputs being the settings file, the account and the bundle, and `a_colour_change_beside_hosts_in_privacy_mode_is_saved_with_the_bundle` in `apps/companion/src-tauri/tests/recovery.rs` runs it with settings sync on and a draft for a host in privacy mode kept on the device, and shows that the colour mode still reaches the bundle). Backing up session history is the host's |
| KR-REQ-20.11 | The sync-collection half: removing a device gives the members that stay a fresh key at the next epoch that the removed device has no wrap of, and publication stays fenced until that record is installed (`removing_a_device_gives_the_rest_a_key_it_cannot_open`, `every_new_epoch_has_a_freshly_drawn_key`, `publication_stays_fenced_from_a_recorded_removal_until_its_record_is_installed`, `a_host_that_did_not_answer_takes_no_member_out_but_one_that_did_can` in `crates/kr-client/tests/membership.rs`) |
| KR-REQ-20.14 | `a_kit_round_trips_through_its_printable_and_scanned_forms`, `the_printed_kit_is_the_document_the_fixture_publishes`, `a_mistyped_kit_fails_on_its_checksum_before_anything_is_derived`, `a_kit_read_by_hand_forgives_the_letters_the_alphabet_leaves_out` and `a_kit_value_whose_spacing_would_change_when_read_is_refused` in `crates/kr-client/tests/recovery.rs`, with `fixtures/crypto/kdf.json` and `fixtures/crypto/recovery-kit.json` |
| KR-REQ-20.15 | `a_writer_is_declared_recovery_enabled_only_after_its_bundle_has_landed`, `a_writer_whose_bundle_did_not_commit_is_not_declared` and `rotating_a_writers_key_replaces_it_in_one_commit` in `crates/kr-client/tests/recovery.rs`. They establish the ordering and the writers the bundle holds. A host's writer is named recovery-enabled only for a host this computer's kit opens (`recovery::cover_host_archive`): `the_kit_of_a_computer_that_covers_the_host_opens_what_the_host_makes_after_it`, `a_host_set_up_under_another_kit_is_covered_only_by_a_replacement_asked_for` and `a_setup_whose_answer_was_lost_is_found_by_the_next_try_which_sends_nothing` in `crates/kr-controller/tests/managed_storage.rs` (a real daemon), and `the_host_is_named_in_the_bundle_before_it_is_set_up_under_this_computers_recovery`, `a_host_that_cannot_be_covered_as_it_stands_is_left_alone_and_nothing_is_declared` and `a_write_whose_answer_was_lost_blocks_the_next_until_it_is_settled` in `apps/companion/src-tauri/tests/recovery.rs`. That case runs both conditions of a lost write: with the sync service unavailable at the start, the write stays lost across the restart and blocks the next until the person settles it; with it available, the start step ends the write with no action by the person, whether the writer's level is open or closed. `a_lost_first_write_is_ended_by_the_start_with_no_action_by_the_person` shows the same for the first write of all. `settling_with_nothing_outstanding_is_read_as_settled` adds that settling with nothing to settle is read as settled. The declaration to a *service* is the collection's enrolment record, and the writer the retention legs use is enrolled only after the bundle naming it has landed (`Generations::enable` in `tests/integration/backup/src/generations.rs`: `the_producer_enrols_its_writer_only_after_the_bundle_naming_it_has_landed` reads the bundle the sync service held when the writer was enrolled and finds the writer, the producer and the collection in it, and `a_bundle_that_does_not_land_enrols_no_writer` shows that a refused bundle enrols nothing, both in `tests/integration/backup/tests/generations.rs`). Through the managed client, against a service kept to the managed service's contract, a writer is declared only once its bundle has landed at the locator (`a_bundle_is_written_and_read_at_its_locator_with_the_account_token_beside_every_request` in `crates/kr-client/src/services/sync/tests/bundle.rs`) |
| KR-REQ-20.16 | `a_restore_with_only_the_kit_reaches_the_archive_and_trusts_only_the_bundles_writers` in `crates/kr-client/tests/recovery.rs`, which drops every producer value before the restore and takes the producer key out of the authenticated bundle; through the managed client, a bundle served under another locator or read as another origin's, or under another seed's kit, trusts no writer (`a_bundle_served_under_another_locator_or_origin_fails_authentication` in `crates/kr-client/src/services/sync/tests/bundle.rs`) |
| KR-REQ-20.17 | The table's answers: `the_material_table_refuses_a_reusable_key_and_a_revoked_grant` and `the_admitted_set_is_data_and_configuration_and_the_limits_still_require_owner_pairing` in `crates/kr-client/tests/recovery.rs`. The settings part, through the member that asks the table: `a_collection_key_is_neither_backed_up_nor_restored`, `a_restore_returns_settings_without_a_key_a_membership_or_a_sync_checkpoint` and `a_restored_device_joins_only_after_a_fresh_authorisation` in `crates/kr-client/tests/membership.rs`, which carry the settings through a recovery bundle only the seed opens. A new device holding only the kit brings the settings back as values through `FilesRestore::settings`, from the service or from an export file (`a_restore_with_only_the_kit_returns_the_settings_member_and_nothing_that_grants` and `a_restore_from_an_export_file_returns_the_settings_with_no_account_and_no_network` in `crates/kr-client/tests/settings_member.rs`). In the companion, the step that saves the member: `turning_recovery_on_writes_the_settings_in_the_first_bundle`, `a_step_writes_a_changed_setting_once_and_an_unchanged_one_not_at_all`, `a_colour_change_rewrites_the_member_and_three_quick_changes_make_one_write`, `every_trigger_shares_one_deadline_and_a_change_in_the_window_stays_scheduled`, `a_settings_file_that_cannot_be_read_keeps_what_the_bundle_holds` and, for the writer's level, `nothing_writes_the_settings_member_while_the_oldest_retained_level_cannot_read_it`, `the_loop_writes_no_settings_while_the_oldest_retained_level_cannot_read_the_member` and `the_first_bundle_carries_the_member_only_when_the_oldest_retained_level_reads_it`, each with both sides of the gate. The removal: `removing_the_settings_from_the_bundle_stops_a_pending_step_from_writing_them_back_and_resume_starts_it_again`, `a_removal_whose_answer_is_lost_stays_unconfirmed_until_a_step_ends_it`, `nothing_is_asked_about_settings_the_bundle_does_not_hold` and `a_closed_gate_still_lists_and_removes_a_member_a_later_build_wrote_and_lists_none_otherwise`. The restore: `a_restore_puts_the_colour_mode_back_on_a_fresh_device_and_replaces_nothing_on_one_that_chose_a_mode`, `a_restore_from_an_export_file_needs_no_account_and_no_network`, `closing_either_panel_reads_nothing_and_changes_nothing`, `a_kit_or_export_file_that_is_not_one_is_refused_in_words`, `a_kit_for_another_service_than_the_one_signed_in_is_refused_before_anything_is_sent` and `a_bundle_with_no_saved_settings_restores_none_and_an_unusable_one_says_so`, all in `apps/companion/src-tauri/tests/recovery.rs`. The third item, the reusable endpoint and control private keys left out of every path that carries backup or recovery material and a restore that refuses revoked authority, is shown at the paths named below, each by a case that says what it reads, and is not shown at the library's bundle migration. The host's own generation: `a_generation_the_host_makes_holds_none_of_the_private_keys_the_host_keeps` in `crates/kr-controller/tests/managed_storage.rs` looks for the host's 13 keys (nine seeds and the four X25519 private keys made from them) in the descriptor, the whole manifest object with its member key wraps (counted, one for each member and for the archive's one recipient, so none is unused, and the keys they seal read), each member, the publication as the service holds it and every request the daemon sent (each body, the content beside it and the token). `kr backup setup`: `what_setup_shows_and_sends_holds_none_of_the_private_keys_the_host_keeps` in `crates/kr-cli/tests/backup_setup.rs` looks for the same 13 keys in the kit, the seed the kit gives (decoded from the kit's grouped base32, which the scan does not look for), the terminal's whole transcript, the parameters of the call to the daemon, the bundle opened with the kit and every request to the service (each body, the content beside it and the token). The settings member: `the_member_and_the_settings_a_restore_returns_hold_none_of_the_private_keys_the_device_keeps` in `crates/kr-client/tests/settings_member.rs` looks for the device's six private keys (four seeds and the two X25519 private keys made from them) in the member as encoded, the bundle as a restore opens it, the settings a restore returns once they are encoded again and written as text, and the sealed bundle the service holds, with a control that plants each key in a setting's value in each form. It shows that the format adds no key; it does not show that a producer keeps keys out of the settings it saves, because no code under test gets the keys, and the scan of what the companion saves belongs where the companion makes the settings. The companion: `the_kit_the_qr_code_and_the_bundle_export_hold_none_of_the_keys_this_computer_keeps` in `apps/companion/src-tauri/tests/recovery.rs` looks for the computer's keys in the kit file, the QR code, the seeds the kit file and the QR code give (decoded from the kit's base32), the parameters of the setup call sent to a covered host, the sealed bundle in that setup and in the bundle export (each equal to the service's bundle and opened with the kit), the export of a published archive, the cover view sent to the page and every request the service was sent in the case. The library's archive export: `an_archive_exports_as_one_file_that_restores_with_only_the_kit` in `crates/kr-client/tests/files_restore.rs` compares the file with the service's bytes object by object, checks each member object once, and checks the file's format, origin and archive. The refusal of an endpoint key, a control key and a revoked grant by name has no form for the settings, since no member of the bundle can be called a key; it stays with `the_material_table_refuses_a_reusable_key_and_a_revoked_grant` in `crates/kr-client/tests/recovery.rs` and the `kr backup restore` cases below. The two restores of `kr backup restore` (`a_fresh_host_restores_a_backup_from_the_kit_alone_and_changes_nothing_of_its_own` and `a_restore_from_an_export_file_needs_no_service_and_no_sign_in` in `crates/kr-cli/tests/backup_restore.rs`) name the five refused members by object and reason. The write-back of a restore's checkpoint: `a_restore_records_the_generation_it_verified_in_the_bundle` in `crates/kr-cli/tests/backup_restore.rs` looks for the host's keys in the preview's and the restore's output (each with `--json` and without it), the bundle the service holds after the restore and every request to the service. The device's configuration put back by `kr backup restore --apply-configuration`: `a_restore_applies_the_devices_configuration_and_nothing_that_restricts_or_redirects_it` in `crates/kr-cli/tests/backup_restore.rs` and `putting_the_devices_configuration_back_moves_nothing_that_restricts_or_redirects_the_host` in `crates/kr-protocol/src/hostinfo.rs`, which read what the configuration may set and carry no key. The migration of the bundle between services (`BundleStore::migrate` in `crates/kr-client/src/recovery/bundle.rs`) re-encrypts the bundle under the destination's key, writes it through the same `commit` as the bundles read above and makes an updated kit; no case scans the moved bundle, so the item is not shown there. The member the companion's step writes: `the_saved_settings_and_everything_that_carries_them_hold_none_of_the_keys_this_computer_keeps` in `apps/companion/src-tauri/tests/recovery.rs` turns recovery on, changes the colour mode and runs a step, then looks for the computer's six keys in the member as the service holds it, the bundle opened with the kit, the sealed bundle at the service, the offline export, the settings file a restore from the account and one from the export file wrote, each restore's answer, what the page was told and every request the service was sent; its controls put each key in a setting's value in each form through the library's own encoder and find it in the member, and read the colour in the member and in the settings file and the sealed bundle in the export and in the requests. Each scan looks for a key as bytes, in hexadecimal of either case, in either base64 alphabet at any offset and as a list of numbers. Not read: the migrated bundle; the parts of a request the stand-in does not keep (its headers other than the token, a query on its path, the signature block, any member of the signed document other than its body, and the authentication requests, which the stand-in answers before it keeps a record); a key in a binary list of integers, split, reversed or otherwise transformed; the stored bytes of encrypted objects other than as the ciphertext sent; what an archive's members hold when the case makes them (the companion's export of a published archive); and `recovery_cover_host` itself, which needs a connection to a host, so the companion's case sends the cover view through a command it registers over a host double |
| KR-REQ-20.18 | `a_migration_produces_an_updated_kit_and_a_verified_record` and `one_kit_serves_several_services` in `crates/kr-client/tests/recovery.rs`. The offline-export half is `an_archive_exports_as_one_file_that_restores_with_only_the_kit`, `an_export_that_is_not_what_it_claims_is_refused_by_name` and `the_bundle_exports_alone_and_the_archives_it_names_are_listed` in `crates/kr-client/tests/files_restore.rs`, over `OfflineExport`: the encrypted bundle and one archive's ciphertext in one canonical document, which restores without a service (they replace the earlier library case `the_encrypted_bundle_and_selected_archives_export_offline`, which no product path called). Through the product: `a_restore_from_an_export_file_needs_no_service_and_no_sign_in`, `a_restore_from_a_file_is_confirmed_apart_from_one_that_records_a_generation` and `a_kit_that_names_several_services_restores_from_the_one_this_host_is_configured_for` in `crates/kr-cli/tests/backup_restore.rs` (real `kr`), `an_archive_the_host_made_exports_as_a_file_that_the_kit_alone_restores` in `crates/kr-controller/tests/managed_storage.rs` (a real daemon), and, in the companion, `the_kit_saved_as_a_qr_code_scans_back_to_the_kit_and_is_private` (the file is rendered as an SVG and decoded) and `the_bundle_exports_alone_as_a_private_file_of_ciphertext` in `apps/companion/src-tauri/tests/recovery.rs`. The bundle's path to a managed service: its locator and the claim a first write makes, the race between two writers and a lost write ended under a new token (`two_writers_of_one_account_race_and_one_is_told_the_bundle_moved_on`, `competing_first_claims_leave_one_owner_and_every_other_account_meets_an_absent_bundle`, `a_first_write_that_did_not_apply_claims_nothing`, `a_fence_made_before_the_claim_survives_it`, `a_lost_write_is_ended_under_a_new_token_and_after_a_restart`), and a write that never left (`a_write_refused_before_it_was_sent_leaves_the_store_as_it_was_and_the_next_write_goes_out`, `a_migration_refused_before_it_was_sent_leaves_both_locations_as_they_were`, `a_bundle_over_its_bound_is_refused_before_anything_is_recorded_or_sent`), all in `crates/kr-client/src/services/sync/tests/bundle.rs`, with `a_write_refused_before_it_was_sent_is_reported_so_and_leaves_the_store_as_it_was` and `a_record_the_disk_would_not_take_back_leaves_an_unsent_write_a_restart_ends` in `crates/kr-client/tests/recovery.rs` |
| KR-REQ-20.19 | `service_access_alone_does_not_decrypt_the_bundle` and `substituting_the_origin_or_the_locator_fails_authentication` in `crates/kr-client/tests/recovery.rs`. Through the managed client: a device with only the kit reads the bundle through the access its policy gave it and reaches nothing without it (`a_device_with_only_the_kit_reads_the_bundle_through_the_access_its_policy_gives_it`), and a service put back without the bundle is refused as a bundle put back (`a_service_put_back_without_the_bundle_is_refused_as_a_bundle_put_back`), in `crates/kr-client/src/services/sync/tests/bundle.rs`; the restore's own authorisation holds a token for `backup.restore` and for no other resource (`a_restore_authorisation_holds_a_token_for_its_scope_and_for_no_other` in `crates/kr-client/src/services/account.rs`) |
| KR-REQ-20.12 | The client's half of a generation's publication: the writer's signature over the descriptor, carried by the writer's own key with the account token beside it; the same publication sent again answered as a duplicate and other content for a generation already published refused; a fetch that answers with the publication exactly as it was published, and with nothing for a generation the service does not hold (`the_backup_manifest_enrols_publishes_and_fetches_as_the_service_answers` and `a_publication_sent_again_is_a_duplicate_and_other_content_for_it_is_refused` in `crates/kr-client/tests/storage.rs`). A generation the producer of the retention legs published is fetched and opened with the kit's seed against the writer and the producer that the restored bundle names, which the case reads from a restore's trusted material and not from the producer's own keys (`the_producer_makes_generations_the_service_chains_and_a_restore_opens` in `tests/integration/backup/tests/generations.rs`) |
| KR-REQ-20.22 | The client's part: backup storage is off until it is turned on, against the revision a status read names; a status read reports what is stored, what is deleted and not yet removed, what open uploads hold and the retention recorded for the account; and a deletion is a tombstone the service still charges until it removes the ciphertext (`each_storage_method_is_answered_as_the_service_answers_it` and `each_storage_method_meets_a_refusal_the_service_sends` in `crates/kr-client/tests/storage.rs`). The service records how many daily snapshots a producer keeps, removes a deleted object's ciphertext after seven days and publishes the provider's bound |
